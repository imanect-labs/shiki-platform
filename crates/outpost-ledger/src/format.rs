//! 台帳のファイルの形と版。

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use redb::{ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction};

use crate::error::{Damage, Error, Result};
use crate::private_file;
use crate::types::Binding;

/// 操作 1 件。順に、種類・内容の digest・状態（[`raw`]）・始めた時刻・始めた起動の番号・決着した時刻・
/// 結果の digest・送る順番・送ろうとした回数。
pub(crate) type Row<'a> = (
    &'a str,
    [u8; 32],
    u8,
    u64,
    u64,
    u64,
    Option<[u8; 32]>,
    u64,
    u32,
);

/// 版・起動の番号などの数。版を読む前に開くので、この表の形と `VERSION_KEY` は、版が上がっても変えない。
pub(crate) const META: TableDefinition<'_, &str, u64> = TableDefinition::new("outpost_ledger.meta");
pub(crate) const BINDING: TableDefinition<'_, &str, [u8; 32]> =
    TableDefinition::new("outpost_ledger.binding");
pub(crate) const OPERATIONS: TableDefinition<'_, &str, Row<'static>> =
    TableDefinition::new("outpost_ledger.operations");
/// 決着していない操作の ID（送る待ち行列は含まない）。
pub(crate) const UNSETTLED: TableDefinition<'_, &str, ()> =
    TableDefinition::new("outpost_ledger.unsettled");
/// 決着した操作の ID を、古い順に引く。
pub(crate) const SETTLED: TableDefinition<'_, (u64, &str), ()> =
    TableDefinition::new("outpost_ledger.settled");
/// 送る順番 → 操作の ID。
pub(crate) const QUEUE: TableDefinition<'_, u64, &str> =
    TableDefinition::new("outpost_ledger.queue");
pub(crate) const RECORDS: TableDefinition<'_, &[u8], &[u8]> =
    TableDefinition::new("outpost_ledger.records");

const VERSION_KEY: &str = "version";
pub(crate) const RUN_KEY: &str = "run";
pub(crate) const NEXT_SEQ_KEY: &str = "next_seq";
pub(crate) const SEND_CURSOR_KEY: &str = "send_cursor";
pub(crate) const BYTES_KEY: &str = "bytes";

/// ファイルに書く状態の値。
pub(crate) mod raw {
    pub(crate) const STARTED: u8 = 0;
    pub(crate) const UNKNOWN: u8 = 1;
    pub(crate) const DONE: u8 = 2;
    pub(crate) const NOT_DONE: u8 = 3;
    pub(crate) const QUEUED: u8 = 4;
}

/// 版を 1 つ上げる手順。
pub(crate) type Step = fn(&WriteTransaction) -> Result<()>;

/// 版を上げる手順。`STEPS[i]` は版 `i + 1` を `i + 2` にする。表の形を変えたら、ここに足す。
pub(crate) const STEPS: &[Step] = &[];

fn version_of(steps: &[Step]) -> u64 {
    steps.len() as u64 + 1
}

/// 全部の書き込みをここから始める。
///
/// 2 段階の確定にする理由: redb の既定（1 段階）は、最新の記録が検査に通らないと 1 つ前の状態へ黙って戻る。
/// 台帳でそれが起きると「始めた」を忘れるので、戻らずに壊れていると返る方を使う。
/// 応答する書き込みは、これに加えて [`commit_twice`] で確定する。
pub(crate) fn begin_write(db: &redb::Database) -> Result<WriteTransaction> {
    let mut txn = db.begin_write()?;
    txn.set_two_phase_commit(true);
    Ok(txn)
}

/// 確定し、中身の変わらない確定をもう 1 回重ねる。
///
/// redb は最新の 2 つの状態を持ち、どちらが最新かを、検査の値の無い 1 ビットで選ぶ。落ちた後にそのビットが壊れると、
/// 1 つ前の状態で開いてしまう。重ねておけば、どちらを選んでも、応答した書き込みが入っている。
///
/// 2 回目が終わるまで、1 回目の中身を応答に使ってはいけない。呼ぶ側が、ほかの読み書きを待たせる。
pub(crate) fn commit_twice(db: &redb::Database, txn: WriteTransaction) -> Result<()> {
    txn.commit()?;
    begin_write(db)?.commit()?;
    Ok(())
}

/// 開こうとしている台帳の場所と、排他を共有するファイル。
pub(crate) struct Place<'a> {
    pub(crate) path: &'a Path,
    pub(crate) file: File,
}

/// 新しいファイルに、空の台帳を書く。
pub(crate) fn initialize(db: &redb::Database, binding: &Binding, steps: &[Step]) -> Result<()> {
    let txn = begin_write(db)?;
    {
        let mut meta = txn.open_table(META)?;
        meta.insert(VERSION_KEY, version_of(steps))?;
        for key in [RUN_KEY, NEXT_SEQ_KEY, SEND_CURSOR_KEY, BYTES_KEY] {
            meta.insert(key, 0)?;
        }
        let mut table = txn.open_table(BINDING)?;
        for (field, hash) in &binding.fields {
            table.insert(field.key(), hash)?;
        }
        txn.open_table(OPERATIONS)?;
        txn.open_table(UNSETTLED)?;
        txn.open_table(SETTLED)?;
        txn.open_table(QUEUE)?;
        txn.open_table(RECORDS)?;
    }
    txn.commit()?;
    Ok(())
}

/// 版と束ねた相手を確かめ、古ければ写しを残してから上げる。
pub(crate) fn verify(
    db: &redb::Database,
    place: &Place<'_>,
    binding: &Binding,
    steps: &[Step],
) -> Result<()> {
    let version = {
        let txn = db.begin_read()?;
        let found = meta(&txn.open_table(META)?, VERSION_KEY)?;
        if found > version_of(steps) {
            return Err(Error::TooNew { found });
        }
        let table = txn.open_table(BINDING)?;
        for (field, hash) in &binding.fields {
            let stored = table.get(field.key())?.map(|v| v.value());
            if stored != Some(*hash) {
                return Err(Error::WrongBinding(*field));
            }
        }
        found
    };
    let done = usize::try_from(version)
        .ok()
        .and_then(|v| v.checked_sub(1))
        .ok_or(Error::Damaged(Damage::Corrupted))?;
    let pending = steps.get(done..).unwrap_or_default();
    if pending.is_empty() {
        return Ok(());
    }
    backup(place, version)?;
    let txn = begin_write(db)?;
    for step in pending {
        step(&txn)?;
    }
    txn.open_table(META)?
        .insert(VERSION_KEY, version_of(steps))?;
    txn.commit()?;
    Ok(())
}

/// 1 つの版について残す写しの上限。上げるのに失敗し続けても、写しでディスクを埋めない。
const MAX_BACKUPS: u32 = 10;

/// 版を上げる前の写しの名前。`<台帳>.v<版>.bak`、2 つ目からは `<台帳>.v<版>.2.bak`。
pub(crate) fn backup_path(path: &Path, version: u64, number: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(match number {
        1 => format!(".v{version}.bak"),
        n => format!(".v{version}.{n}.bak"),
    });
    name.into()
}

/// 版を上げる前の写しを、隣に残す。同じ名前のファイルがあれば、中身を問わず残し、次の番号を使う。
/// [`MAX_BACKUPS`] まで埋まっていたら [`Error::AlreadyExists`] を返し、版を上げない。
///
/// 開いたのと同じファイルから読む。Windows では redb の排他が効いていて、別に開き直すと読めない。
fn backup(place: &Place<'_>, version: u64) -> Result<()> {
    let dir = parent(place.path);
    let mut copy = temp_file(dir)?;
    let mut file = &place.file;
    file.seek(SeekFrom::Start(0))?;
    io::copy(&mut file, &mut copy)?;
    copy.as_file().sync_all()?;
    for number in 1..=MAX_BACKUPS {
        match copy.persist_noclobber(backup_path(place.path, version, number)) {
            Ok(_) => return sync_dir(dir),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => copy = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    Err(Error::AlreadyExists)
}

/// 置き場所と同じフォルダの、本人だけが読み書きできる一時ファイル。
pub(crate) fn temp_file(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".outpost-ledger-")
        .make_in(dir, private_file::create_new)
}

pub(crate) fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// ファイルの名前が残るまで待つ。
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// 標準の関数ではフォルダを同期できない（docs/outpost-ledger-evidence.md）。
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "Unix と同じ形にそろえる")]
pub(crate) fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

pub(crate) fn meta(table: &impl ReadableTable<&'static str, u64>, key: &str) -> Result<u64> {
    Ok(table
        .get(key)?
        .ok_or(Error::Damaged(Damage::Corrupted))?
        .value())
}
