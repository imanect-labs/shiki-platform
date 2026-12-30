//! 台帳: 最後に PC と Drive が一致したときの記録と、操作が 1 つ終わるたびの書き換え。

use std::collections::{BTreeMap, BTreeSet};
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
    pub entries: BTreeMap<DriveId, LedgerEntry>,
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
}

/// PC に置いている途中のもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arriving {
    /// 置く内容。フォルダなら `None`。
    pub digest: Option<Digest>,
    /// 台帳に無かったものを、初めて置いている（両側が一致したことは、まだ一度も無い）。
    pub first: bool,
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
    /// 初めて同期するときの、空の台帳。
    pub fn new(root_id: FileId, mode: Mode) -> Self {
        Self {
            root_id,
            mode,
            entries: BTreeMap::new(),
        }
    }

    pub(crate) fn is_consistent(&self) -> bool {
        let mut file_ids = BTreeSet::new();
        is_tree(self.entries.values().map(|e| (&e.path, e.kind())))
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
            Action::CreatePcFolder { source, to } => (source, &to.path, None),
            _ => return Ok(()),
        };
        let first = self
            .entries
            .get(&target.id)
            .is_none_or(|e| e.arriving.is_some_and(|a| a.first));
        if self.entries.contains_key(&target.id) {
            self.relocate(&target.id, path)?;
        } else {
            let version = self.version(&target.id, target.version)?;
            let entry = LedgerEntry {
                digest,
                ..folder_entry(path, version, None)
            };
            self.entries.insert(target.id.clone(), entry);
        }
        self.entry(&target.id)?.arriving = Some(Arriving { digest, first });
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
                if let Some(old) = replaces {
                    self.entries.remove(old).ok_or(CommitError)?;
                }
                let entry = folder_entry(&source.path, *version, Some(&source.file_id));
                self.put(id.clone(), entry);
            }
            (Action::MoveOnDrive { item, to, on_pc }, Receipt::MovedOnDrive { version }) => {
                self.relocate(&item.id, &to.path)?;
                let entry = self.entry(&item.id)?;
                entry.version = *version;
                if let PcTarget::Folder(folder) = on_pc {
                    entry.file_id = Some(folder.file_id.clone());
                }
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
            (Action::CreatePcFolder { source, to }, Receipt::PutOnPc { file_id }) => {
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
                self.entries.remove(&target.id).ok_or(CommitError)?;
            }
            (
                Action::TrashOnPc { gone, .. }
                | Action::PurgeFromPc { lost: gone, .. }
                | Action::PurgeBackups { lost: gone },
                Receipt::Done,
            ) => {
                self.entries.remove(&gone.id).ok_or(CommitError)?;
            }
            (Action::ForgetInLedger { id }, Receipt::Done) => {
                self.entries.remove(id).ok_or(CommitError)?;
            }
            (Action::RecordInLedger(record), Receipt::Done) => self.record(record)?,
            (Action::MarkMissingInLedger { id }, Receipt::Done) => {
                self.entry(id)?.missing_since_one_way = true;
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
    /// どこにあるかは、今書いたほうが新しい）。残すと、次の判断が 2 つの項目を取り違える。
    fn put(&mut self, id: DriveId, entry: LedgerEntry) {
        for (other, stale) in &mut self.entries {
            if *other != id && stale.file_id.is_some() && stale.file_id == entry.file_id {
                stale.file_id = None;
            }
        }
        self.entries.insert(id, entry);
    }

    fn record(&mut self, record: &Record) -> Result<(), CommitError> {
        let version = self.version(&record.id, record.version)?;
        if let Some(old) = &record.replaces {
            self.relocate(old, &record.path)?;
            self.entries.remove(old);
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
        };
        self.put(record.id.clone(), entry);
        Ok(())
    }

    /// パスを変える。フォルダなら、中のものも一緒に付け替える。
    fn relocate(&mut self, id: &DriveId, to: &RelPath) -> Result<(), CommitError> {
        let entry = self.entry(id)?;
        entry.missing_since_one_way = false;
        if entry.path == *to {
            return Ok(());
        }
        let is_folder = entry.kind() == ItemKind::Folder;
        let from = std::mem::replace(&mut entry.path, to.clone());
        if is_folder {
            for (other, entry) in &mut self.entries {
                if let Some(path) = entry.path.rebased(&from, to).filter(|_| other != id) {
                    entry.path = path;
                }
            }
        }
        Ok(())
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
    }
}
