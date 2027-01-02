//! 頭の中の PC と Drive。操作の条件を本当に確かめてから実行し、本人の操作も受け付ける。
//!
//! 判断の部品とは別に書いてある（同じ勘違いを両方に入れないため）。

// テストのファイルごとに、使うものが違う。
#![allow(dead_code)]
// テストの道具なので、食い違ったらその場で落とす。
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use desktop_sync::{
    decide, Access, Action, CopyNaming, Date, DeletionLimits, Digest, DriveContent, DriveFile,
    DriveId, DriveIdleFile, DriveItem, DriveListing, DriveSnapshot, DriveTarget, DriveVacant,
    ExpectedVersion, FileId, Gone, HoldReason, Input, ItemKind, Ledger, LedgerSource, Mode,
    ParentFolder, PcContent, PcItem, PcListing, PcSnapshot, PcTarget, PcVacant, Plan, Receipt,
    RelPath, Removal, Step, Version,
};

pub(crate) const NO_LIMIT: DeletionLimits = DeletionLimits {
    max_count: usize::MAX,
    max_percent: 100,
    percent_applies_from: 0,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PcNode {
    pub(crate) file_id: u64,
    pub(crate) content: PcContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DriveNode {
    pub(crate) path: String,
    pub(crate) version: i64,
    pub(crate) access: Access,
    pub(crate) content: DriveContent,
    /// 本人が見る権限を失っている。
    pub(crate) hidden: bool,
}

/// 操作の番号 → Drive が返した版と、作ったフォルダの ID。
#[derive(Debug, Default)]
pub(crate) struct Returned {
    pub(crate) versions: BTreeMap<usize, i64>,
    pub(crate) drive_ids: BTreeMap<usize, DriveId>,
    pub(crate) file_ids: BTreeMap<usize, FileId>,
}

impl Returned {
    fn version(&self, want: ExpectedVersion) -> i64 {
        match want {
            ExpectedVersion::Exact(version) => version.0,
            ExpectedVersion::ReturnedByStep(step) => self.versions[&step],
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct World {
    pub(crate) pc: BTreeMap<String, PcNode>,
    pub(crate) drive: BTreeMap<DriveId, DriveNode>,
    pub(crate) root_access: Access,
    pub(crate) ledger: Ledger,
    pub(crate) mode: Mode,
    pub(crate) limits: DeletionLimits,
    /// アプリが前の版を退避してある項目。
    pub(crate) backups: BTreeSet<DriveId>,
    /// 判断した後で、本人が見る権限を失った項目。
    pub(crate) lost_after_plan: BTreeSet<DriveId>,
    /// ほかの人が Drive で書いた内容。
    pub(crate) written_on_drive: BTreeSet<Digest>,
    /// 元から PC にあり、同期エンジンが Drive に作った項目。
    pub(crate) from_pc: BTreeSet<DriveId>,
    /// 同期エンジンが PC に置き、本人が動かしていないもののファイル ID。
    pub(crate) placed: BTreeSet<u64>,
    /// 本人が別の場所に写したもの（写したとみなせるもの）のファイル ID。中身が権限を失ったものと同じでも、本人のファイル。
    pub(crate) own_copies: BTreeSet<u64>,
    pub(crate) pc_root: String,
    pub(crate) drive_root: String,
    /// Drive が一度でも持った内容（前の版とごみ箱に残る）。
    pub(crate) drive_history: BTreeSet<Digest>,
    /// 本人が PC で書き、まだ自分で消しても上書きしてもいない内容。
    pub(crate) written_on_pc: BTreeSet<Digest>,
    next: u64,
}

pub(crate) fn digest(n: u64) -> Digest {
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(&n.to_be_bytes());
    Digest(bytes)
}

pub(crate) fn path(p: &str) -> RelPath {
    RelPath::parse(p).unwrap()
}

pub(crate) fn naming() -> CopyNaming {
    CopyNaming {
        pc_name: "机".into(),
        date: Date {
            year: 2026,
            month: 12,
            day: 30,
        },
    }
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn is_under(p: &str, folder: &str) -> bool {
    p.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn file(digest: Digest) -> DriveContent {
    DriveContent::File {
        digest,
        co_editing: false,
    }
}

impl World {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            pc: BTreeMap::new(),
            drive: BTreeMap::new(),
            root_access: Access::Edit,
            ledger: Ledger::new(FileId("root".into()), mode),
            mode,
            limits: NO_LIMIT,
            backups: BTreeSet::new(),
            lost_after_plan: BTreeSet::new(),
            written_on_drive: BTreeSet::new(),
            placed: BTreeSet::new(),
            own_copies: BTreeSet::new(),
            pc_root: "root".into(),
            drive_root: "drive-root".into(),
            from_pc: BTreeSet::new(),
            drive_history: BTreeSet::new(),
            written_on_pc: BTreeSet::new(),
            next: 1,
        }
    }

    pub(crate) fn fresh(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    // ---- 本人の操作（PC） ----

    /// PC のこのパスに置けるか（親があり、大文字と小文字だけが違うものも無い。`moving` 自身は数えない）。
    pub(crate) fn pc_free(&self, p: &str, moving: Option<&str>) -> bool {
        let folder = parent(p);
        let has_parent = folder.is_empty()
            || self
                .pc
                .get(folder)
                .is_some_and(|n| n.content == PcContent::Folder);
        let clash = self
            .pc
            .keys()
            .any(|k| k.to_lowercase() == p.to_lowercase() && Some(k.as_str()) != moving);
        has_parent && !clash
    }

    pub(crate) fn pc_write(&mut self, p: &str) -> Digest {
        let content = digest(self.fresh());
        self.pc_put(p, content);
        content
    }

    /// 上書き（同じファイル ID）か、新しく作る。
    pub(crate) fn pc_put(&mut self, p: &str, content: Digest) {
        let id = if let Some(old) = self.pc.get(p) {
            old.file_id
        } else {
            assert!(self.pc_free(p, None), "PC に置けない: {p}");
            self.fresh()
        };
        self.pc.insert(
            p.into(),
            PcNode {
                file_id: id,
                content: PcContent::File(content),
            },
        );
        // OS の管理用のファイルは、本人が書いたものではない。
        if !p.ends_with(".DS_Store") {
            self.written_on_pc.insert(content);
        }
        self.forget_unheld();
    }

    /// Word などの保存: 一時ファイルに書き、元の名前に置き換える（ファイル ID が変わる）。
    pub(crate) fn pc_save_by_replacing(&mut self, p: &str) -> Digest {
        self.pc.remove(p).unwrap();
        self.pc_write(p)
    }

    pub(crate) fn pc_mkdir(&mut self, p: &str) {
        assert!(self.pc_free(p, None), "PC に置けない: {p}");
        let file_id = self.fresh();
        self.pc.insert(
            p.into(),
            PcNode {
                file_id,
                content: PcContent::Folder,
            },
        );
    }

    pub(crate) fn pc_delete(&mut self, p: &str) {
        self.pc.retain(|k, _| k != p && !is_under(k, p));
        self.forget_unheld();
    }

    pub(crate) fn pc_move(&mut self, from: &str, to: &str) {
        assert!(
            self.pc_free(to, Some(from)) && !is_under(to, from),
            "動かせない: {from} → {to}"
        );
        let moved: Vec<_> = self
            .pc
            .keys()
            .filter(|k| *k == from || is_under(k, from))
            .cloned()
            .collect();
        for old in moved {
            let node = self.pc.remove(&old).unwrap();
            if let (true, PcContent::File(digest)) = (to.ends_with(".DS_Store"), node.content) {
                self.written_on_pc.remove(&digest);
            }
            self.placed.remove(&node.file_id);
            self.pc.insert(format!("{to}{}", &old[from.len()..]), node);
        }
    }

    fn pc_digests(&self) -> BTreeSet<Digest> {
        let content = |n: &PcNode| match n.content {
            PcContent::File(digest) => Some(digest),
            _ => None,
        };
        self.pc.values().filter_map(content).collect()
    }

    /// 本人が自分で上書き・削除した内容は、残っていなくてよい。
    fn forget_unheld(&mut self) {
        let here = self.pc_digests();
        self.written_on_pc
            .retain(|d| here.contains(d) || self.drive_history.contains(d));
    }

    // ---- 本人やほかの人の操作（Drive） ----

    pub(crate) fn drive_id(&self, p: &str) -> Option<DriveId> {
        self.drive
            .iter()
            .find(|(_, n)| n.path == p && !n.hidden)
            .map(|(id, _)| id.clone())
    }

    pub(crate) fn drive_at(&mut self, p: &str) -> &mut DriveNode {
        let id = self
            .drive_id(p)
            .unwrap_or_else(|| panic!("Drive に無い: {p}"));
        self.drive.get_mut(&id).unwrap()
    }

    pub(crate) fn drive_free(&self, p: &str) -> bool {
        let folder = parent(p);
        let is_folder = |id: DriveId| self.drive[&id].content == DriveContent::Folder;
        (folder.is_empty() || self.drive_id(folder).is_some_and(is_folder))
            && !self.drive.values().any(|n| n.path == p)
    }

    fn drive_add(&mut self, p: &str, content: DriveContent) -> (DriveId, Version) {
        assert!(self.drive_free(p), "Drive に置けない: {p}");
        let id = DriveId(format!("d{}", self.fresh()).into());
        let node = DriveNode {
            path: p.into(),
            version: 1,
            access: Access::Edit,
            content,
            hidden: false,
        };
        self.drive.insert(id.clone(), node);
        if let DriveContent::File { digest, .. } = content {
            self.drive_history.insert(digest);
        }
        (id, Version(1))
    }

    pub(crate) fn drive_write(&mut self, p: &str) -> Digest {
        let content = digest(self.fresh());
        self.written_on_drive.insert(content);
        self.drive_put(p, content);
        content
    }

    pub(crate) fn drive_put(&mut self, p: &str, content: Digest) {
        if self.drive_id(p).is_none() {
            self.drive_add(p, file(content));
            return;
        }
        self.drive_history.insert(content);
        let node = self.drive_at(p);
        let co_editing = matches!(
            node.content,
            DriveContent::File {
                co_editing: true,
                ..
            }
        );
        node.content = DriveContent::File {
            digest: content,
            co_editing,
        };
        node.version += 1;
    }

    pub(crate) fn drive_note(&mut self, p: &str) {
        self.drive_add(p, DriveContent::Collaborative);
    }

    pub(crate) fn drive_mkdir(&mut self, p: &str) {
        self.drive_add(p, DriveContent::Folder);
    }

    pub(crate) fn drive_co_edit(&mut self, p: &str, on: bool) {
        if let DriveContent::File { co_editing, .. } = &mut self.drive_at(p).content {
            *co_editing = on;
        }
    }

    pub(crate) fn drive_delete(&mut self, p: &str) {
        // 見えないものも、入っているフォルダと一緒に消える。
        self.drive
            .retain(|_, n| (n.path != p || n.hidden) && !is_under(&n.path, p));
    }

    /// ごみ箱に入れて、すぐに戻す。内容も場所も同じまま、版だけが進む。
    pub(crate) fn drive_trash_and_restore(&mut self, p: &str) {
        for node in self.drive.values_mut() {
            if (node.path == p && !node.hidden) || is_under(&node.path, p) {
                node.version += 2;
            }
        }
    }

    pub(crate) fn drive_move(&mut self, from: &str, to: &str) {
        assert!(
            self.drive_free(to) && !is_under(to, from),
            "動かせない: {from} → {to}"
        );
        for node in self.drive.values_mut() {
            if node.path == from && !node.hidden {
                node.path = to.into();
                node.version += 1;
            } else if is_under(&node.path, from) {
                node.path = format!("{to}{}", &node.path[from.len()..]);
            }
        }
    }

    /// 本人が、これとこの中を見る権限を失う。
    pub(crate) fn drive_lose_access(&mut self, p: &str) {
        for (id, node) in &mut self.drive {
            if node.path == p || is_under(&node.path, p) {
                node.hidden = true;
                self.lost_after_plan.insert(id.clone());
            }
        }
    }

    // ---- 判断と実行 ----

    pub(crate) fn snapshots(&self) -> (PcSnapshot, DriveSnapshot) {
        let items = self.pc.iter().map(|(p, n)| PcItem {
            path: path(p),
            file_id: FileId(n.file_id.to_string().into()),
            content: n.content,
        });
        let pc = PcListing {
            root_id: FileId(self.pc_root.as_str().into()),
            items: items.collect(),
            complete: true,
        };
        let items = self
            .drive
            .iter()
            .filter(|(_, n)| !n.hidden)
            .map(|(id, n)| DriveItem {
                id: id.clone(),
                path: path(&n.path),
                version: Version(n.version),
                access: n.access,
                content: n.content,
            });
        let gone = self
            .ledger
            .entries()
            .keys()
            .filter_map(|id| match self.drive.get(id) {
                None => Some((id.clone(), Gone::Deleted)),
                Some(n) if n.hidden => Some((id.clone(), Gone::AccessLost)),
                Some(_) => None,
            });
        // 見えない項目の場所と、それが入っているフォルダ。
        let hidden = self.drive.values().filter(|n| n.hidden);
        let refused = hidden
            .flat_map(|n| [n.path.as_str(), parent(&n.path)])
            .filter(|p| !p.is_empty())
            .map(path);
        let drive = DriveListing {
            root_id: DriveId(self.drive_root.as_str().into()),
            root_access: self.root_access,
            items: items.collect(),
            gone: gone.collect(),
            refused: refused.collect(),
            complete: true,
        };
        (PcSnapshot::Listed(pc), DriveSnapshot::Listed(drive))
    }

    pub(crate) fn plan(&self) -> Plan {
        let (pc, drive) = self.snapshots();
        decide(&Input {
            ledger: LedgerSource::Loaded(&self.ledger),
            pc: &pc,
            drive: &drive,
            mode: self.mode,
            limits: self.limits,
            naming: &naming(),
        })
    }

    /// 1 回判断して全部実行し、もう一度判断してすることが無いのを確かめる。
    pub(crate) fn sync(&mut self) -> Plan {
        let plan = self.plan();
        assert_eq!(plan.halt, None);
        self.run(&plan.steps);
        let again = self.plan();
        assert_eq!(
            again.steps,
            vec![],
            "2 回目にすることが残った\n1 回目: {plan:#?}\n{self:#?}"
        );
        // 権限を失ったファイルの前の版は、退避にも残さない。
        let kept = self
            .backups
            .iter()
            .find(|id| self.drive.get(id).is_some_and(|n| n.hidden));
        assert_eq!(kept, None, "退避が残った\n{plan:#?}\n{self:#?}");
        plan
    }

    pub(crate) fn run(&mut self, steps: &[Step]) -> Returned {
        self.lost_after_plan.clear();
        let mut returned = Returned::default();
        for (number, step) in steps.iter().enumerate() {
            let receipt = self
                .execute(step, number, &mut returned)
                .unwrap_or_else(|why| {
                    panic!("{number} 番の条件が外れた: {why}\n{steps:#?}\n{self:#?}")
                });
            self.ledger.commit(&step.action, &receipt).unwrap();
            self.check_nothing_lost(step);
        }
        returned
    }

    /// 本人が PC で書いた内容は、いつでも PC か Drive（前の版とごみ箱を含む）にある。
    pub(crate) fn check_nothing_lost(&self, after: &Step) {
        let here = self.pc_digests();
        for content in &self.written_on_pc {
            assert!(
                here.contains(content) || self.drive_history.contains(content),
                "書いた内容が消えた: {after:#?}\n{self:#?}"
            );
        }
    }

    /// 条件を確かめて 1 つ実行する。
    pub(crate) fn execute(
        &mut self,
        step: &Step,
        number: usize,
        returned: &mut Returned,
    ) -> Result<Receipt, String> {
        self.ledger.prepare(&step.action).unwrap();
        let receipt = self.apply(&step.action, returned)?;
        let version = match &receipt {
            Receipt::SentNew { version, .. }
            | Receipt::SentUpdate { version, .. }
            | Receipt::CreatedDriveFolder { version, .. }
            | Receipt::MovedOnDrive { version } => Some(version.0),
            _ => None,
        };
        returned.versions.extend(version.map(|v| (number, v)));
        match &receipt {
            Receipt::CreatedDriveFolder { id, .. } => {
                returned.drive_ids.insert(number, id.clone());
            }
            Receipt::PutOnPc { file_id } => {
                returned.file_ids.insert(number, file_id.clone());
            }
            _ => {}
        }
        Ok(receipt)
    }

    #[allow(clippy::too_many_lines)] // 操作ごとの短い分岐が並ぶだけ。
    fn apply(&mut self, action: &Action, returned: &Returned) -> Result<Receipt, String> {
        match action {
            Action::SendNew { source, to } => {
                let file_id = self.check_pc_file(source.path(), source.digest())?;
                self.check_can_add(to, returned)?;
                self.check_not_lost(source.digest(), &file_id);
                let (id, version) = self.drive_add(to.path().as_str(), file(source.digest()));
                self.from_pc.insert(id.clone());
                Ok(Receipt::SentNew {
                    id,
                    version,
                    file_id,
                })
            }
            Action::SendUpdate { source, onto } => {
                let file_id = self.check_pc_file(source.path(), source.digest())?;
                self.check_idle(onto, returned)?;
                self.check_not_lost(source.digest(), &file_id);
                self.check_editable(onto.target().id())?;
                self.drive_put(onto.target().path().as_str(), source.digest());
                Ok(Receipt::SentUpdate {
                    version: self.version(onto.target().id()),
                    file_id,
                })
            }
            Action::CreateDriveFolder {
                source,
                to,
                replaces,
            } => {
                self.check_pc(&PcTarget::Folder(source.clone()))?;
                self.check_can_add(to, returned)?;
                let (id, version) = self.drive_add(to.path().as_str(), DriveContent::Folder);
                if replaces
                    .as_ref()
                    .is_none_or(|old| self.from_pc.contains(old))
                {
                    self.from_pc.insert(id.clone());
                }
                Ok(Receipt::CreatedDriveFolder { id, version })
            }
            Action::MoveOnDrive { item, to, on_pc } => {
                self.check_drive(item, returned)?;
                self.check_editable(item.id())?;
                self.check_pc(on_pc)?;
                // Drive は、拡張子の変わる改名を断る。
                let extension = |p: &RelPath| {
                    let ext = p.name().rsplit_once('.').map(|(_, e)| e.to_lowercase());
                    ext.filter(|e| !e.is_empty())
                };
                if item.kind() == ItemKind::File && extension(item.path()) != extension(to.path()) {
                    return Err("拡張子は変えられない".into());
                }
                self.check_can_add(to, returned)?;
                if is_under(to.path().as_str(), item.path().as_str()) {
                    return Err("自分の中へは動かせない".into());
                }
                self.drive_move(item.path().as_str(), to.path().as_str());
                Ok(Receipt::MovedOnDrive {
                    version: self.version(item.id()),
                })
            }
            Action::TrashOnDrive {
                item,
                missing_on_pc,
                inside,
            } => {
                if self.pc.contains_key(missing_on_pc.path().as_str()) {
                    return Err("PC に戻っている".into());
                }
                let folder = missing_on_pc.folder_path().map_or("", RelPath::as_str);
                assert!(folder.is_empty() || is_under(missing_on_pc.path().as_str(), folder));
                self.check_pc_folder(folder, missing_on_pc.folder(), returned)?;
                for folder in inside {
                    let version = returned.version(folder.version());
                    let here = self.drive.get(folder.id());
                    if here.is_none_or(|n| n.hidden || n.version != version) {
                        return Err(format!("入っているフォルダが変わった: {here:?}"));
                    }
                }
                let target = match item {
                    Removal::File(file) => {
                        self.check_idle(file, returned)?;
                        file.target()
                    }
                    Removal::EmptyFolder(folder) => {
                        self.check_drive(folder, returned)?;
                        folder
                    }
                };
                self.check_editable(target.id())?;
                let folder = target.path().as_str();
                if self.drive.values().any(|n| is_under(&n.path, folder)) {
                    return Err("空でない".into());
                }
                self.drive.remove(target.id());
                Ok(Receipt::Done)
            }
            Action::PlaceOnPc { source, to } => {
                self.check_drive_file(source, returned)?;
                self.check_pc_free(to, None, returned)?;
                self.forget_origin(source.target().id());
                Ok(self.put_on_pc(to.path().as_str(), PcContent::File(source.digest())))
            }
            Action::ReplaceOnPc { source, over, copy } => {
                if let Some(copy) = copy {
                    self.check_pc_file(copy.path(), copy.digest())?;
                }
                self.check_drive_file(source, returned)?;
                self.check_pc_file(over.path(), over.digest())?;
                self.forget_origin(source.target().id());
                self.backups.insert(source.target().id().clone());
                Ok(self.put_on_pc(over.path().as_str(), PcContent::File(source.digest())))
            }
            Action::CreatePcFolder { source, to, .. } => {
                self.check_drive(source, returned)?;
                self.check_pc_free(to, None, returned)?;
                self.forget_origin(source.id());
                Ok(self.put_on_pc(to.path().as_str(), PcContent::Folder))
            }
            Action::CopyOnPc { source, to } => {
                let from = self.check_pc_file(source.path(), source.digest())?;
                self.check_pc_free(to, None, returned)?;
                let content = PcContent::File(source.digest());
                let file_id = self.fresh();
                self.placed.insert(file_id);
                if self.is_own_copy(&from) {
                    self.own_copies.insert(file_id);
                }
                self.pc
                    .insert(to.path().as_str().into(), PcNode { file_id, content });
                Ok(Receipt::Done)
            }
            Action::MoveOnPc { item, to, on_drive } => {
                self.check_pc(item)?;
                self.check_drive(on_drive, returned)?;
                self.check_pc_free(to, Some(item.path().as_str()), returned)?;
                if is_under(to.path().as_str(), item.path().as_str()) {
                    return Err("自分の中へは動かせない".into());
                }
                let placed = self.placed.clone();
                self.pc_move(item.path().as_str(), to.path().as_str());
                self.placed = placed;
                Ok(Receipt::Done)
            }
            Action::TrashOnPc { item, gone } => {
                if self.drive.contains_key(gone.id()) {
                    return Err("Drive に戻っている".into());
                }
                self.remove_from_pc(item)
            }
            Action::PurgeFromPc { item, lost } => {
                if !self.drive.get(lost.id()).is_some_and(|n| n.hidden) {
                    return Err("権限を失っていない".into());
                }
                assert!(
                    self.mode == Mode::TwoWay || !self.from_pc.contains(lost.id()),
                    "一方向で、PC の原本を消した: {item:?}\n{self:#?}"
                );
                self.backups.remove(lost.id());
                self.remove_from_pc(item)
            }
            Action::PurgeBackups { lost, .. } => {
                self.backups.remove(lost.id());
                let lost = self.drive.get(lost.id()).is_some_and(|n| n.hidden);
                lost.then_some(Receipt::Done)
                    .ok_or("権限を失っていない".into())
            }
            Action::RecordInLedger(_)
            | Action::RecordFileIdInLedger { .. }
            | Action::MarkRestoringInLedger { .. }
            | Action::ForgetInLedger { .. }
            | Action::MarkMissingInLedger { .. }
            | Action::SetLedgerMode { .. } => Ok(Receipt::Done),
        }
    }

    /// 送ったことを台帳に書けないうちに PC で消えるか入れ替わり、Drive の版を初めて置くことになったら、元から PC にあった
    /// とはみなさない。
    fn forget_origin(&mut self, id: &DriveId) {
        let entry = self.ledger.entries().get(id);
        if entry.is_some_and(|e| e.arriving.is_some_and(|a| a.first)) {
            self.from_pc.remove(id);
        }
    }

    fn is_own_copy(&self, file_id: &FileId) -> bool {
        file_id
            .0
            .parse()
            .is_ok_and(|id| self.own_copies.contains(&id))
    }

    /// ほかの人が書き、本人が見る権限を失った内容を、本人のファイルとして送り返さない。
    fn check_not_lost(&self, sent: Digest, file_id: &FileId) {
        let mut holders = self.drive.iter().filter(
            |(_, n)| matches!(n.content, DriveContent::File { digest, .. } if digest == sent),
        );
        let lost = holders.clone().count() > 0
            && holders.all(|(id, n)| n.hidden && !self.lost_after_plan.contains(id));
        assert!(
            !(lost && self.written_on_drive.contains(&sent) && !self.is_own_copy(file_id)),
            "送り返した: {sent:?}\n{self:#?}"
        );
    }

    fn remove_from_pc(
        &mut self,
        item: &Removal<desktop_sync::PcFile, desktop_sync::PcFolder>,
    ) -> Result<Receipt, String> {
        let p = match item {
            Removal::File(source) => {
                self.check_pc_file(source.path(), source.digest())?;
                source.path().as_str()
            }
            Removal::EmptyFolder(folder) => {
                self.check_pc(&PcTarget::Folder(folder.clone()))?;
                folder.path().as_str()
            }
        };
        let ds = format!("{p}/.DS_Store");
        if self.pc.keys().any(|k| is_under(k, p) && *k != ds) {
            return Err("空でない".into());
        }
        self.pc.remove(&ds);
        self.pc.remove(p);
        Ok(Receipt::Done)
    }

    fn put_on_pc(&mut self, p: &str, content: PcContent) -> Receipt {
        // 同じ内容を本人が別の場所へ動かしてあれば、本人が写したのと同じこと。権限を失っても回収できない（§5.4）。同期
        // エンジンが置いたままのものは、本人が写したことにならない。
        let moved = self.pc.iter().filter(|(other, n)| {
            *other != p && n.content == content && !self.placed.contains(&n.file_id)
        });
        let moved: Vec<_> = moved.map(|(_, n)| n.file_id).collect();
        if matches!(content, PcContent::File(_)) {
            self.own_copies.extend(moved);
        }
        let file_id = self.fresh();
        self.placed.insert(file_id);
        self.pc.insert(p.into(), PcNode { file_id, content });
        Receipt::PutOnPc {
            file_id: FileId(file_id.to_string().into()),
        }
    }

    fn version(&self, id: &DriveId) -> Version {
        Version(self.drive[id].version)
    }

    fn check_pc_file(&self, at: &RelPath, digest: Digest) -> Result<FileId, String> {
        match self.pc.get(at.as_str()) {
            Some(n) if n.content == PcContent::File(digest) => {
                Ok(FileId(n.file_id.to_string().into()))
            }
            other => Err(format!("PC の {at} が違う: {other:?}")),
        }
    }

    fn check_pc(&self, target: &PcTarget) -> Result<(), String> {
        match target {
            PcTarget::File(source) => self.check_pc_file(source.path(), source.digest()).map(drop),
            PcTarget::Folder(folder) => match self.pc.get(folder.path().as_str()) {
                Some(n)
                    if n.content == PcContent::Folder
                        && *n.file_id.to_string() == *folder.file_id().0 =>
                {
                    Ok(())
                }
                other => Err(format!("PC の {} が違う: {other:?}", folder.path())),
            },
        }
    }

    /// PC のこのパス（空なら、同期するフォルダそのもの）が、このフォルダか。
    fn check_pc_folder(
        &self,
        p: &str,
        want: &ParentFolder<FileId>,
        returned: &Returned,
    ) -> Result<(), String> {
        let want = match want {
            ParentFolder::Existing(id) => id,
            ParentFolder::CreatedByStep(step) => &returned.file_ids[step],
        };
        let here = match p {
            "" => Some(self.pc_root.clone()),
            _ => self.pc.get(p).map(|n| n.file_id.to_string()),
        };
        (here.as_deref() == Some(&*want.0))
            .then_some(())
            .ok_or(format!("PC の {p} は親が違う: {here:?}"))
    }

    fn check_pc_free(
        &self,
        to: &PcVacant,
        moving: Option<&str>,
        returned: &Returned,
    ) -> Result<(), String> {
        let p = to.path().as_str();
        self.check_pc_folder(parent(p), to.parent(), returned)?;
        self.pc_free(p, moving)
            .then_some(())
            .ok_or(format!("PC の {p} に置けない"))
    }

    fn check_can_add(&self, to: &DriveVacant, returned: &Returned) -> Result<(), String> {
        let p = to.path().as_str();
        let folder = parent(p);
        let want = match to.parent() {
            ParentFolder::Existing(id) => id,
            ParentFolder::CreatedByStep(step) => &returned.drive_ids[step],
        };
        let here = match folder {
            "" => Some(DriveId(self.drive_root.as_str().into())),
            _ => self.drive_id(folder),
        };
        if here.as_ref() != Some(want) {
            return Err(format!("Drive の {p} の親が違う: {here:?}"));
        }
        let access = match self.drive_id(folder) {
            Some(id) => self.drive[&id].access,
            None => self.root_access,
        };
        (self.drive_free(p) && access == Access::Edit)
            .then_some(())
            .ok_or(format!("Drive の {p} に置けない"))
    }

    fn check_editable(&self, id: &DriveId) -> Result<(), String> {
        let editable = self.drive[id].access == Access::Edit;
        editable.then_some(()).ok_or("編集できない".into())
    }

    fn check_drive(&self, want: &DriveTarget, returned: &Returned) -> Result<(), String> {
        let version = returned.version(want.version());
        let kind = |n: &DriveNode| match n.content {
            DriveContent::Folder => ItemKind::Folder,
            _ => ItemKind::File,
        };
        match self.drive.get(want.id()) {
            Some(n)
                if !n.hidden
                    && n.path == want.path().as_str()
                    && n.version == version
                    && kind(n) == want.kind() =>
            {
                Ok(())
            }
            other => Err(format!("Drive の {want:?} が違う: {other:?}")),
        }
    }

    fn check_idle(&self, want: &DriveIdleFile, returned: &Returned) -> Result<(), String> {
        self.check_drive(want.target(), returned)?;
        match self.drive[want.target().id()].content {
            DriveContent::File {
                co_editing: true, ..
            } => Err("共同編集中".into()),
            _ => Ok(()),
        }
    }

    fn check_drive_file(&self, want: &DriveFile, returned: &Returned) -> Result<(), String> {
        self.check_drive(want.target(), returned)?;
        match self.drive[want.target().id()].content {
            DriveContent::File { digest, .. } if digest == want.digest() => Ok(()),
            other => Err(format!("中身が違う: {other:?}")),
        }
    }

    // ---- 見比べる ----

    pub(crate) fn pc_view(&self) -> BTreeMap<String, PcContent> {
        self.pc
            .iter()
            .map(|(p, n)| (p.clone(), n.content))
            .collect()
    }

    pub(crate) fn drive_view(&self) -> BTreeMap<String, Option<Digest>> {
        let digest = |n: &DriveNode| match n.content {
            DriveContent::File { digest, .. } => Some(digest),
            _ => None,
        };
        let visible = self.drive.values().filter(|n| !n.hidden);
        visible.map(|n| (n.path.clone(), digest(n))).collect()
    }

    /// 両側が同じ中身か。
    pub(crate) fn assert_same_on_both(&self) {
        let pc: BTreeMap<_, _> = self
            .pc_view()
            .into_iter()
            .map(|(p, c)| {
                (
                    p,
                    if let PcContent::File(d) = c {
                        Some(d)
                    } else {
                        None
                    },
                )
            })
            .collect();
        assert_eq!(pc, self.drive_view());
    }

    pub(crate) fn pc_digest(&self, p: &str) -> Option<Digest> {
        match self.pc.get(p)?.content {
            PcContent::File(digest) => Some(digest),
            _ => None,
        }
    }

    pub(crate) fn drive_digest(&self, p: &str) -> Option<Digest> {
        self.drive_view().get(p).copied().flatten()
    }
}

/// 保留になったもの（パスと理由）。
pub(crate) fn held(plan: &Plan) -> Vec<(&str, HoldReason)> {
    plan.held
        .iter()
        .map(|h| (h.path.as_str(), h.reason))
        .collect()
}
