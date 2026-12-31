use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use redb::backends::FileBackend;
use redb::{ReadableDatabase, ReadableTableMetadata, StorageBackend};

use crate::error::{Damage, Error, Result};
use crate::format::{self, Place, Step};
use crate::tx::{self, Tx};
use crate::types::{Begin, Binding, Digest, Kind, Limits, Operation, OperationId, Outcome, Record};

/// redb が中身を覚えておく量の上限。常駐するアプリの中で動くので小さくする。
const CACHE_BYTES: usize = 8 * 1024 * 1024;
/// 開くときに消す、期間を過ぎた記録の上限。残りは操作を足すたびに消す。
const PRUNE_ON_OPEN: usize = 10_000;
/// 上限を超えているとき、1 回の書き込みで消す件数。
const PRUNE_WHEN_OVER: usize = 4096;

/// 開いている台帳。同時に開けるのは 1 つだけ。複数のスレッドから使ってよく、書き込みは 1 つずつ順に行う。
pub struct Ledger {
    db: redb::Database,
    path: PathBuf,
    identity: Identity,
    limits: Limits,
    run: u64,
    /// 書き込みを、確定を重ね終えるまで 1 つずつにする。
    writer: Mutex<()>,
    /// 確定を重ねている間、読み取りを待たせる。1 回目の確定だけが済んだ状態を見せない（[`format::commit_twice`]）。
    committing: RwLock<()>,
    /// 確定に失敗した。残ったかどうか分からないので、開き直すまで読み書きしない。
    failed: AtomicBool,
}

impl fmt::Debug for Ledger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ledger(..)")
    }
}

/// 台帳に残っている量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub operations: u64,
    pub unsettled: u64,
    pub queued: u64,
    pub records: u64,
    /// 残した内容の大きさの合計（見積もり）。
    pub bytes: u64,
}

impl Ledger {
    /// 新しい台帳を作って開く。同じ場所に何かあれば [`Error::AlreadyExists`]。
    ///
    /// 作りかけの台帳が `path` に現れることは無い。途中で落ちたら、何も無いか、空の台帳ができているかのどちらか。
    /// 作ろうとして [`Error::AlreadyExists`] なら [`Ledger::open`] を使う。落ちた時点によっては、一時ファイル
    /// （`.outpost-ledger-` で始まる名前）が隣に残る。
    pub fn create(path: &Path, binding: &Binding, limits: Limits) -> Result<Self> {
        Self::create_with(path, binding, format::STEPS)?;
        Self::open(path, binding, limits)
    }

    pub(crate) fn create_with(path: &Path, binding: &Binding, steps: &[Step]) -> Result<()> {
        let dir = format::parent(path);
        let file = format::temp_file(dir)?;
        let db = database(FileBackend::new(file.reopen()?))?;
        format::initialize(&db, binding, steps)?;
        db.close()?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(|e| e.error)?;
        format::sync_dir(dir)
    }

    /// 今ある台帳を開く。無い・壊れている・束ねた相手が違う・新しすぎる・使用中なら断り、作り直さない。
    ///
    /// 全体を検査するので、大きさに応じた時間がかかる。
    pub fn open(path: &Path, binding: &Binding, limits: Limits) -> Result<Self> {
        let file = open_file(path)?;
        let place = Place {
            path,
            file: file.try_clone()?,
        };
        Self::open_with(
            FileBackend::new(file),
            &place,
            binding,
            limits,
            format::STEPS,
            now_ms(),
        )
    }

    fn open_with(
        backend: impl StorageBackend,
        place: &Place<'_>,
        binding: &Binding,
        limits: Limits,
        steps: &[Step],
        now: u64,
    ) -> Result<Self> {
        let db = database(backend)?;
        format::verify(&db, place, binding, steps)?;
        let mut ledger = Self {
            db,
            path: place.path.to_owned(),
            identity: Identity::of(&place.file)?,
            limits,
            run: 0,
            writer: Mutex::new(()),
            committing: RwLock::new(()),
            failed: AtomicBool::new(false),
        };
        ledger.run = ledger.write(now, |tx| {
            tx.prune(PRUNE_ON_OPEN)?;
            tx.start_run()
        })?;
        Ok(ledger)
    }

    /// 台帳を閉じる。捨てる（drop）だけでも閉じるが、そのときの失敗は分からない。
    pub fn close(self) -> Result<()> {
        Ok(self.db.close()?)
    }

    /// 操作を未決着として登録する。[`Begin::New`] が返ったときに限り、効果を適用してよい。
    pub fn begin(&self, id: &OperationId, kind: &Kind, digest: &Digest) -> Result<Begin> {
        self.register(now_ms(), |tx| tx.begin(id, kind, digest))
    }

    /// 操作の終わりを記録する。同じ終わりをもう一度書いてもよい。
    pub fn finish(
        &self,
        id: &OperationId,
        outcome: Outcome,
        result: Option<&Digest>,
    ) -> Result<()> {
        self.write(now_ms(), |tx| tx.finish(id, outcome, result))
    }

    /// 送る待ち行列の最後に積む。[`Tx::enqueue`] を参照。
    pub fn enqueue(&self, id: &OperationId, kind: &Kind, digest: &Digest) -> Result<Begin> {
        self.register(now_ms(), |tx| tx.enqueue(id, kind, digest))
    }

    /// 次に送るものを、積んだ順に最大 `limit` 件返す。[`Tx::send_next`] を参照。
    pub fn send_next(&self, limit: usize) -> Result<Vec<Operation>> {
        self.write(now_ms(), |tx| tx.send_next(limit))
    }

    /// 送ったが届いたと分かっていないものを、もう一度最初から送るようにする。つなぎ直したときに呼ぶ。
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "関数の名前で渡すと、寿命の型が合わずコンパイルできない"
    )]
    pub fn resend_unacknowledged(&self) -> Result<()> {
        self.write(now_ms(), |tx| tx.resend_unacknowledged())
    }

    /// 複数の書き込みを、全部残るか全部残らないかの 1 回にまとめる。`f` がエラーを返せば何も残らない。
    ///
    /// `f` の中で操作そのものをしてはいけない。`f` の中で [`Begin::New`] を受け取っても、この関数が `Ok` を返すまで
    /// 記録は残っていない。
    ///
    /// 上限を下げた後などで超えていて、期間を過ぎた記録を消せば空くときは、`f` の中の登録が
    /// [`Error::CleanUpRequired`] になる。[`Ledger::clean_up`] を呼んでから、やり直す。`f` の中から同じ台帳の書き込みを呼ぶと、終わらないか panic する。
    pub fn update<T, E: From<Error>>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        self.write(now_ms(), f)
    }

    /// 上限を超えていれば、期間を過ぎた記録を 1 回につき 4096 件まで消す。まだ残っていれば `true` を返す。
    ///
    /// [`Ledger::begin`] と [`Ledger::enqueue`] は、要るときに自分で行う。[`Ledger::update`] が
    /// [`Error::CleanUpRequired`] になったときと、手の空いたときに呼ぶ。
    pub fn clean_up(&self) -> Result<bool> {
        self.clean_up_at(now_ms())
    }

    fn clean_up_at(&self, now: u64) -> Result<bool> {
        self.write(now, |tx| {
            if tx.is_over_limit()? {
                tx.prune(PRUNE_WHEN_OVER)?;
            }
            Ok(tx.is_over_limit()? && tx.has_expired()?)
        })
    }

    /// 登録する。掃除が要ると分かったときだけ、空くまで掃除してやり直す。記録のある ID は、掃除の前に見つかる。
    fn register(&self, now: u64, f: impl Fn(&mut Tx<'_>) -> Result<Begin>) -> Result<Begin> {
        loop {
            match self.write(now, &f) {
                // 1 回ごとに確定して、ほかの書き込みに譲る。消すものが無くなれば、この結果にはならない。
                Err(Error::CleanUpRequired) => self.clean_up_at(now)?,
                other => return other,
            };
        }
    }

    fn write<T, E: From<Error>>(
        &self,
        now: u64,
        f: impl FnOnce(&mut Tx<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        // 守るデータは無く、`f` が panic しても書きかけは捨てられるので、そのまま続けてよい。
        let _writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let txn = format::begin_write(&self.db)?;
        // 順番を待つ間に前の書き込みが失敗したかもしれないので、始めた後に見る。
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::ReopenRequired.into());
        }
        self.check_present()?;
        let mut tx = Tx::new(&txn, &self.limits, self.run, now)?;
        let value = f(&mut tx)?;
        let changed = tx.flush()?;
        self.check_present()?;
        // 何も変えていなければ、ディスクを待たない。
        if changed {
            self.commit(txn)?;
            self.check_present()?;
        }
        Ok(value)
    }

    fn commit(&self, txn: redb::WriteTransaction) -> Result<()> {
        let _committing = self
            .committing
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        format::commit_twice(&self.db, txn).inspect_err(|_| {
            self.failed.store(true, Ordering::Release);
        })
    }

    /// 読み取りを始める。確定を重ねる途中なら、終わるまで待つ。
    fn read(&self) -> Result<redb::ReadTransaction> {
        let _committed = self
            .committing
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::ReopenRequired);
        }
        Ok(self.db.begin_read()?)
    }

    /// 開いている間にファイルが消された・置き換えられたら、書いても次に開いたときに残っていない。
    fn check_present(&self) -> Result<()> {
        if Identity::at(&self.path)? == self.identity {
            Ok(())
        } else {
            Err(Error::Missing)
        }
    }

    /// 決着していない操作の一覧（送る待ち行列は含まない）。件数は [`Limits::max_unsettled`] まで。
    pub fn unsettled(&self) -> Result<Vec<Operation>> {
        let txn = self.read()?;
        tx::unsettled(
            &txn.open_table(format::UNSETTLED)?,
            &txn.open_table(format::OPERATIONS)?,
            self.run,
        )
    }

    /// 記録のある操作を 1 つ返す。
    pub fn operation(&self, id: &OperationId) -> Result<Option<Operation>> {
        let txn = self.read()?;
        tx::operation(&txn.open_table(format::OPERATIONS)?, id.as_str(), self.run)
    }

    /// 製品ごとの記録を 1 つ返す。
    pub fn record(&self, key: &[u8]) -> Result<Option<Record>> {
        let txn = self.read()?;
        tx::record(&txn.open_table(format::RECORDS)?, key)
    }

    /// `prefix` で始まる製品ごとの記録を、鍵の順に最大 `limit` 件返す。続きは、最後の鍵を `after` に渡す。
    pub fn records(
        &self,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> Result<Vec<Record>> {
        let txn = self.read()?;
        tx::records(&txn.open_table(format::RECORDS)?, prefix, after, limit)
    }

    pub fn usage(&self) -> Result<Usage> {
        let txn = self.read()?;
        Ok(Usage {
            operations: txn.open_table(format::OPERATIONS)?.len()?,
            unsettled: txn.open_table(format::UNSETTLED)?.len()?,
            queued: txn.open_table(format::QUEUE)?.len()?,
            records: txn.open_table(format::RECORDS)?.len()?,
            bytes: format::meta(&txn.open_table(format::META)?, format::BYTES_KEY)?,
        })
    }
}

fn open_file(path: &Path) -> Result<File> {
    if !fs::metadata(path)?.is_file() {
        return Err(Error::Damaged(Damage::NotALedger));
    }
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    // redb は空のファイルを新しいデータベースにする。渡す前に断る。
    if file.metadata()?.len() == 0 {
        return Err(Error::Damaged(Damage::Empty));
    }
    Ok(file)
}

fn database(backend: impl StorageBackend) -> Result<redb::Database> {
    // 壊れたファイルで redb が panic しても、アプリごと落とさず「壊れている」と返す。
    panic::catch_unwind(AssertUnwindSafe(|| {
        redb::Builder::new()
            .set_cache_size(CACHE_BYTES)
            .set_check_integrity_on_open(true)
            .create_with_backend(backend)
    }))
    .map_err(|_| Error::Damaged(Damage::Corrupted))?
    .map_err(Error::from)
}

/// 開いたファイルと、今その場所にあるファイルが同じかを比べるための印。
#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct Identity(u64, u64);

#[cfg(unix)]
impl Identity {
    fn new(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(meta.dev(), meta.ino())
    }

    fn of(file: &File) -> Result<Self> {
        Ok(Self::new(&file.metadata()?))
    }

    fn at(path: &Path) -> Result<Self> {
        Ok(Self::new(&fs::metadata(path)?))
    }
}

#[cfg(windows)]
#[derive(PartialEq, Eq)]
struct Identity(same_file::Handle);

#[cfg(windows)]
impl Identity {
    fn of(file: &File) -> Result<Self> {
        Ok(Self(same_file::Handle::from_file(file.try_clone()?)?))
    }

    fn at(path: &Path) -> Result<Self> {
        Ok(Self(same_file::Handle::from_path(path)?))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests;
