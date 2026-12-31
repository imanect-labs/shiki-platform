//! 台帳: 最後に PC と Drive が一致したときの記録と、操作が 1 つ終わるたびの書き換え。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use crate::input::{is_tree, Digest, DriveId, FileId, ItemKind, Mode, Version};
use crate::path::RelPath;
use crate::plan::{Action, ExpectedVersion, PcTarget, Record, Removal};

/// 1 組のフォルダの台帳。保存と読み込みは呼び出し側が行う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ledger {
    /// 同期するフォルダそのもののファイル ID。
    pub root_id: FileId,
    /// 最後に判断を終えたときのモード。
    pub mode: Mode,
    entries: BTreeMap<DriveId, LedgerEntry>,
    /// パスの順の索引。フォルダの中のものを、全体を見ずに探す。
    by_path: BTreeSet<(RelPath, DriveId)>,
    /// ファイル ID → それを持つ項目。
    by_file_id: HashMap<FileId, DriveId>,
    /// 読み込んだ項目に、同じ Drive の ID が 2 つ以上あった。どちらが正しいか分からないので、判断に使わない。
    has_duplicate_ids: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub path: RelPath,
    pub version: Version,
    /// 台帳の中で重ならない。PC に置いた後まだ確かめていないか、別の項目のものと分かったら `None`。
    pub file_id: Option<FileId>,
    /// ファイルなら、一致したときの内容。フォルダなら `None`。
    pub digest: Option<Digest>,
    /// 一方向の間に PC で消えた。双方向にしても、本人が選ぶまで Drive に伝えない。
    pub missing_since_one_way: bool,
    /// Drive から PC に置き始めたが、終わったことをまだ書いていない（[`Ledger::prepare`]）。
    pub arriving: Option<Arriving>,
    /// 権限を失った後、アプリが残した前の版の退避を消してある。新しく置き換えたら（退避ができたら）戻す。
    pub backups_purged: bool,
    /// 入っているフォルダが Drive で変わったので、PC に戻している途中。PC に無くても、本人が消したとはみなさない。
    pub restoring: bool,
    pub origin: Origin,
}

/// 同期の対象になったときに、どちら側にあったか。その後の更新や改名では変わらない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 元から PC にあった（両側に同じものがあったときも）。一方向では、権限を失っても PC から消さない。
    Pc,
    /// Drive にあったものを PC に置いた。PC の同じ場所に別の内容があり、それを別名で残して置いたときも含む。
    Drive,
}

/// PC に置いている途中のもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arriving {
    /// 置く内容。フォルダなら `None`。
    pub digest: Option<Digest>,
    /// 台帳に無かったものを、初めて置いている（両側が一致したことは、まだ一度も無い）。
    pub first: bool,
    /// 置き換えるなら、その前に PC にあった内容。止まった後に PC にあるのが、これでも `digest` でもなければ、本人が
    /// その間に変えたので、進めずに本人に聞く（§4.3）。
    pub replaced: Option<Digest>,
}

impl LedgerEntry {
    pub fn kind(&self) -> ItemKind {
        if self.digest.is_some() {
            ItemKind::File
        } else {
            ItemKind::Folder
        }
    }
}

/// 操作を実行して分かったこと。操作ごとに要るものが違う（[`Ledger::commit`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Receipt {
    /// 下のどれでもない操作。
    Done,
    /// [`Action::SendNew`]。`file_id` は、送ったファイルを読んだときのもの。
    SentNew {
        id: DriveId,
        version: Version,
        file_id: FileId,
    },
    /// [`Action::SendUpdate`]。
    SentUpdate { version: Version, file_id: FileId },
    /// [`Action::CreateDriveFolder`]。
    CreatedDriveFolder { id: DriveId, version: Version },
    /// [`Action::MoveOnDrive`]。
    MovedOnDrive { version: Version },
    /// [`Action::PlaceOnPc`]・[`Action::ReplaceOnPc`]・[`Action::CreatePcFolder`]。PC に置いたもののファイル ID。
    PutOnPc { file_id: FileId },
}

/// 操作と結果の組み合わせが合わないか、台帳に無い項目への操作だった。台帳は変えていない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitError;

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("操作の結果を台帳に書けません")
    }
}

impl std::error::Error for CommitError {}

impl Ledger {
    /// 初めて同期するときの、空の台帳。前の台帳を失って作り直すときは、アプリが残した前の版の退避も、どのファイルの
    /// ものか分からなくなるので、呼び出し側で片付ける（権限を失っても、ここからは消す操作を出せない）。空の台帳では、PC に
    /// あるものを全部本人のファイルとみなす。前に Drive から来て権限を失ったものも送ることになるので、本人に確かめてから使う。
    pub fn new(root_id: FileId, mode: Mode) -> Self {
        Self {
            root_id,
            mode,
            entries: BTreeMap::new(),
            by_path: BTreeSet::new(),
            by_file_id: HashMap::new(),
            has_duplicate_ids: false,
        }
    }

    /// 保存してあった項目から作る。中身の食い違いは、判断のときに見つけて止める（[`crate::Halt::LedgerBroken`]）。
    pub fn from_entries(
        root_id: FileId,
        mode: Mode,
        entries: impl IntoIterator<Item = (DriveId, LedgerEntry)>,
    ) -> Self {
        let mut ledger = Self::new(root_id, mode);
        for (id, entry) in entries {
            ledger.has_duplicate_ids |= ledger.entries.contains_key(&id);
            ledger.insert(id, entry);
        }
        ledger
    }

    pub fn entries(&self) -> &BTreeMap<DriveId, LedgerEntry> {
        &self.entries
    }

    pub(crate) fn is_consistent(&self) -> bool {
        let mut file_ids = BTreeSet::new();
        !self.has_duplicate_ids
            && is_tree(self.entries.values().map(|e| (&e.path, e.kind())))
            && self
                .entries
                .values()
                .filter_map(|e| e.file_id.as_ref())
                .all(|id| file_ids.insert(id))
    }

    /// 操作を**実行する直前に**呼び、台帳を保存してから実行する。Drive から PC に置く操作なら、置き始めたことを書く
    /// （§5.3 の `prepared`）。置いた直後に止まり、次までに Drive で消えたり権限を失ったりしても、本人が作ったファイルと
    /// 取り違えて Drive に送り返さないようにするため。ほかの操作では何も変えない。
    pub fn prepare(&mut self, action: &Action) -> Result<(), CommitError> {
        let (target, path, digest) = match action {
            Action::PlaceOnPc { source, to } => (&source.target, &to.path, Some(source.digest)),
            Action::ReplaceOnPc { source, over, .. } => {
                (&source.target, &over.path, Some(source.digest))
            }
            Action::CreatePcFolder { source, to, .. } => (source, &to.path, None),
            _ => return Ok(()),
        };
        // 前に置いたものが、書く前に止まっただけで PC に届いていたら、それが最後に一致した内容になる。
        if let (Action::ReplaceOnPc { over, .. }, Some(entry)) =
            (action, self.entries.get_mut(&target.id))
        {
            if entry
                .arriving
                .is_some_and(|a| a.digest == Some(over.digest))
            {
                entry.digest = Some(over.digest);
                entry.arriving = None;
            }
        }
        let replaced = match action {
            Action::ReplaceOnPc { over, .. } => Some(over.digest),
            _ => None,
        };
        let first = match self.entries.get(&target.id) {
            Some(entry) => entry.arriving.is_some_and(|a| a.first),
            None => true,
        };
        if self.entries.contains_key(&target.id) {
            self.relocate(&target.id, path)?;
        } else {
            let version = self.version(&target.id, target.version)?;
            let entry = LedgerEntry {
                digest,
                origin: Origin::Drive,
                ..folder_entry(path, version, None)
            };
            self.insert(target.id.clone(), entry);
        }
        let entry = self.entry(&target.id)?;
        entry.arriving = Some(Arriving {
            digest,
            first,
            replaced,
        });
        entry.backups_purged = false;
        if matches!(
            action,
            Action::CreatePcFolder {
                with_contents: true,
                ..
            }
        ) {
            // 途中で止まっても、中のものだけを「PC で消された」とみなさないように、まとめて印を付ける。
            let path = entry.path.clone();
            for inner in self.inside(&path) {
                self.entry(&inner)?.restoring = true;
            }
        }
        Ok(())
    }

    /// 終わった操作 1 つを台帳に書く。**実行した順に、1 つずつ**呼ぶ。書く前に止まっても、次の判断が
    /// 今の姿から続きを決める。
    pub fn commit(&mut self, action: &Action, receipt: &Receipt) -> Result<(), CommitError> {
        match (action, receipt) {
            (
                Action::SendNew { source, .. },
                Receipt::SentNew {
                    id,
                    version,
                    file_id,
                },
            ) => {
                let entry = file_entry(&source.path, *version, file_id, source.digest);
                self.put(id.clone(), entry);
            }
            (Action::SendUpdate { source, onto }, Receipt::SentUpdate { version, file_id }) => {
                let entry = file_entry(&source.path, *version, file_id, source.digest);
                self.entry(&onto.target.id)?;
                self.put(onto.target.id.clone(), entry);
            }
            (
                Action::CreateDriveFolder {
                    source, replaces, ..
                },
                Receipt::CreatedDriveFolder { id, version },
            ) => {
                let mut entry = folder_entry(&source.path, *version, Some(&source.file_id));
                if let Some(old) = replaces {
                    entry.origin = self.entry(old)?.origin;
                    self.remove(old)?;
                }
                self.put(id.clone(), entry);
            }
            (Action::MoveOnDrive { item, to, on_pc }, Receipt::MovedOnDrive { version }) => {
                self.relocate(&item.id, &to.path)?;
                let mut entry = self.entry(&item.id)?.clone();
                entry.version = *version;
                if let PcTarget::Folder(folder) = on_pc {
                    entry.file_id = Some(folder.file_id.clone());
                }
                self.put(item.id.clone(), entry);
            }
            (Action::PlaceOnPc { source, to }, Receipt::PutOnPc { file_id }) => {
                let version = self.version(&source.target.id, source.target.version)?;
                let entry = file_entry(&to.path, version, file_id, source.digest);
                self.put(source.target.id.clone(), entry);
            }
            (Action::ReplaceOnPc { source, over, .. }, Receipt::PutOnPc { file_id }) => {
                let version = self.version(&source.target.id, source.target.version)?;
                let entry = file_entry(&over.path, version, file_id, source.digest);
                self.put(source.target.id.clone(), entry);
            }
            (Action::CreatePcFolder { source, to, .. }, Receipt::PutOnPc { file_id }) => {
                let version = self.version(&source.id, source.version)?;
                if self.entries.contains_key(&source.id) {
                    self.relocate(&source.id, &to.path)?;
                }
                let entry = folder_entry(&to.path, version, Some(file_id));
                self.put(source.id.clone(), entry);
            }
            (Action::MoveOnPc { to, on_drive, .. }, Receipt::Done) => {
                let version = self.version(&on_drive.id, on_drive.version)?;
                self.relocate(&on_drive.id, &to.path)?;
                self.entry(&on_drive.id)?.version = version;
            }
            (Action::TrashOnDrive { item, .. }, Receipt::Done) => {
                let target = match item {
                    Removal::File(file) => &file.target,
                    Removal::EmptyFolder(folder) => folder,
                };
                self.remove(&target.id)?;
            }
            (
                Action::TrashOnPc { gone, .. }
                | Action::PurgeFromPc { lost: gone, .. }
                | Action::PurgeBackups {
                    lost: gone,
                    still_held: false,
                },
                Receipt::Done,
            ) => {
                self.remove(&gone.id)?;
            }
            (
                Action::PurgeBackups {
                    lost,
                    still_held: true,
                },
                Receipt::Done,
            ) => {
                self.entry(&lost.id)?.backups_purged = true;
            }
            (Action::ForgetInLedger { id }, Receipt::Done) => {
                self.remove(id)?;
            }
            (Action::RecordInLedger(record), Receipt::Done) => self.record(record)?,
            (Action::MarkMissingInLedger { id }, Receipt::Done) => {
                self.entry(id)?.missing_since_one_way = true;
            }
            (Action::MarkRestoringInLedger { id }, Receipt::Done) => {
                self.entry(id)?.restoring = true;
            }
            (Action::RecordFileIdInLedger { id, file_id }, Receipt::Done) => {
                let mut entry = self.entry(id)?.clone();
                entry.file_id = Some(file_id.clone());
                self.put(id.clone(), entry);
            }
            (Action::SetLedgerMode { mode }, Receipt::Done) => self.mode = *mode,
            (Action::CopyOnPc { .. }, Receipt::Done) => {}
            _ => return Err(CommitError),
        }
        Ok(())
    }

    fn entry(&mut self, id: &DriveId) -> Result<&mut LedgerEntry, CommitError> {
        self.entries.get_mut(id).ok_or(CommitError)
    }

    /// 前の操作が返した版は、その操作を書いたときに台帳へ入っている。
    fn version(&self, id: &DriveId, expected: ExpectedVersion) -> Result<Version, CommitError> {
        match expected {
            ExpectedVersion::Exact(version) => Ok(version),
            ExpectedVersion::ReturnedByStep(_) => {
                self.entries.get(id).map(|e| e.version).ok_or(CommitError)
            }
        }
    }

    /// 項目を書く。ほかの項目が同じファイル ID を持っていたら、そちらは古くなっているので消す（その ID のファイルが
    /// どこにあるかは、今書いたほうが新しい）。残すと、次の判断が 2 つの項目を取り違える。出どころは、前の記録のまま。
    fn put(&mut self, id: DriveId, mut entry: LedgerEntry) {
        if let Some(old) = self.entries.get(&id) {
            entry.origin = old.origin;
        }
        let holder = entry.file_id.as_ref().and_then(|f| self.by_file_id.get(f));
        if let Some(stale) = holder.filter(|h| **h != id).cloned() {
            if let Some(stale) = self.entries.get_mut(&stale) {
                stale.file_id = None;
            }
        }
        self.insert(id, entry);
    }

    fn insert(&mut self, id: DriveId, entry: LedgerEntry) {
        self.unlist(&id);
        self.by_path.insert((entry.path.clone(), id.clone()));
        if let Some(file_id) = &entry.file_id {
            self.by_file_id.insert(file_id.clone(), id.clone());
        }
        self.entries.insert(id, entry);
    }

    fn remove(&mut self, id: &DriveId) -> Result<(), CommitError> {
        self.unlist(id);
        self.entries.remove(id).map(drop).ok_or(CommitError)
    }

    /// 索引から外す。
    fn unlist(&mut self, id: &DriveId) {
        let Some(entry) = self.entries.get(id) else {
            return;
        };
        self.by_path.remove(&(entry.path.clone(), id.clone()));
        if let Some(file_id) = &entry.file_id {
            if self.by_file_id.get(file_id) == Some(id) {
                self.by_file_id.remove(file_id);
            }
        }
    }

    fn record(&mut self, record: &Record) -> Result<(), CommitError> {
        let version = self.version(&record.id, record.version)?;
        // 作り直されたフォルダは、前の ID のものの出どころを引き継ぐ。
        let known = record.replaces.as_ref().unwrap_or(&record.id);
        let origin = self.entries.get(known).map_or(Origin::Pc, |e| e.origin);
        if let Some(old) = &record.replaces {
            self.relocate(old, &record.path)?;
            self.remove(old)?;
        } else if self.entries.contains_key(&record.id) {
            self.relocate(&record.id, &record.path)?;
        }
        let entry = LedgerEntry {
            path: record.path.clone(),
            version,
            file_id: Some(record.file_id.clone()),
            digest: record.digest,
            missing_since_one_way: false,
            arriving: None,
            backups_purged: false,
            restoring: false,
            origin,
        };
        self.put(record.id.clone(), entry);
        Ok(())
    }

    /// パスを変える。フォルダなら、中のものも一緒に付け替える。
    fn relocate(&mut self, id: &DriveId, to: &RelPath) -> Result<(), CommitError> {
        let entry = self.entry(id)?;
        entry.missing_since_one_way = false;
        entry.restoring = false;
        if entry.kind() == ItemKind::Folder {
            entry.arriving = None;
        }
        if entry.path == *to {
            return Ok(());
        }
        let is_folder = entry.kind() == ItemKind::Folder;
        let from = entry.path.clone();
        self.set_path(id, to.clone());
        if is_folder {
            let inside = self.inside(&from);
            for inner in inside.iter().filter(|inner| *inner != id) {
                let path = self
                    .entries
                    .get(inner)
                    .and_then(|e| e.path.rebased(&from, to));
                if let Some(path) = path {
                    self.set_path(inner, path);
                }
            }
        }
        Ok(())
    }

    /// このフォルダの下にある項目の全部。
    fn inside(&self, folder: &RelPath) -> Vec<DriveId> {
        let start = folder.start_of_contents();
        self.by_path
            .range((start.clone(), DriveId("".into()))..)
            .take_while(|(path, _)| path.as_str().starts_with(start.as_str()))
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn set_path(&mut self, id: &DriveId, path: RelPath) {
        if let Some(entry) = self.entries.get_mut(id) {
            let old = std::mem::replace(&mut entry.path, path.clone());
            self.by_path.remove(&(old, id.clone()));
            self.by_path.insert((path, id.clone()));
        }
    }
}

fn file_entry(path: &RelPath, version: Version, file_id: &FileId, digest: Digest) -> LedgerEntry {
    LedgerEntry {
        digest: Some(digest),
        ..folder_entry(path, version, Some(file_id))
    }
}

fn folder_entry(path: &RelPath, version: Version, file_id: Option<&FileId>) -> LedgerEntry {
    LedgerEntry {
        path: path.clone(),
        version,
        file_id: file_id.cloned(),
        digest: None,
        missing_since_one_way: false,
        arriving: None,
        backups_purged: false,
        restoring: false,
        origin: Origin::Pc,
    }
}
