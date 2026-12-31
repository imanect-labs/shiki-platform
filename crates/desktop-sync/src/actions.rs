//! 決めたことを操作にして積み、同じことを木にも当てる。条件は、**その操作の番が来たときの姿**で作る。

use crate::input::{Access, Digest, DriveContent, FileId, ItemKind, PcContent};
use crate::ledger::Origin;
use crate::names::{is_copy_of, CopyKind};
use crate::path::RelPath;
use crate::plan::{
    Action, DriveFile, DriveFolderVersion, DriveGone, DriveIdleFile, DriveTarget, DriveVacant,
    ExpectedVersion, ParentFolder, PcFile, PcFolder, PcMissing, PcTarget, PcVacant, Record,
    Removal, StepReason,
};
use crate::planner::{Planner, Side};
use crate::settle::Place;
use crate::tree::ROOT;
use crate::world::{Coming, DriveAt, Entity, OnDrive, OnPc, Recorded, State};

// 下の `else { return }` は、どれも起きない。一覧から来た項目は ID を必ず持ち、この計画の中で作った項目には
// 続きの操作を出さない（出すのは、置いた・作った後に何もすることが無いものだけ）。
impl Planner<'_> {
    /// `missing_folders` が返したフォルダを、上から作る。
    pub(crate) fn create_folders(&mut self, side: Side, folders: &[usize]) {
        for folder in folders {
            match side {
                Side::Pc => self.create_pc_folder(*folder, StepReason::NeededByContents, false),
                _ => self.create_drive_folder(*folder, StepReason::NeededByContents),
            }
            self.world.entities[*folder].state = State::Settled;
        }
    }

    pub(crate) fn create_drive_folder(&mut self, index: usize, reason: StepReason) {
        let Some(PcTarget::Folder(source)) = self.pc_target(index) else {
            return;
        };
        let Some(to) = self.same_place_on_drive(index) else {
            return;
        };
        let replaces = self.world.entities[index]
            .record
            .as_ref()
            .map(|r| r.id.clone());
        self.push(
            Action::CreateDriveFolder {
                source,
                to,
                replaces,
            },
            reason,
        );
        self.now_on_drive(index, DriveContent::Folder);
    }

    pub(crate) fn send_new(&mut self, index: usize) {
        let Some(PcTarget::File(source)) = self.pc_target(index) else {
            return;
        };
        let digest = source.digest;
        let Some(to) = self.same_place_on_drive(index) else {
            return;
        };
        self.push(Action::SendNew { source, to }, StepReason::NewOnPc);
        self.now_on_drive(
            index,
            DriveContent::File {
                digest,
                co_editing: false,
            },
        );
    }

    pub(crate) fn send_update(&mut self, index: usize) {
        let Some(PcTarget::File(source)) = self.pc_target(index) else {
            return;
        };
        let Some(onto) = self.drive_target(index) else {
            return;
        };
        let onto = DriveIdleFile { target: onto };
        let digest = source.digest;
        self.push(Action::SendUpdate { source, onto }, StepReason::ChangedOnPc);
        self.set_version_from_last_step(index);
        if let OnDrive::At(at) = &mut self.world.entities[index].drive {
            at.content = DriveContent::File {
                digest,
                co_editing: false,
            };
        }
        self.remember(index);
    }

    pub(crate) fn move_on_drive(&mut self, index: usize, to: &Place) {
        let Some(item) = self.drive_target(index) else {
            return;
        };
        let Some(on_pc) = self.pc_target(index) else {
            return;
        };
        let (Some(node), Some(parent), Some(vacant)) = (
            self.node(Side::Drive, index),
            self.node(Side::Drive, to.parent),
            self.vacant_on_drive(to),
        ) else {
            return;
        };
        self.push(
            Action::MoveOnDrive {
                item,
                to: vacant,
                on_pc,
            },
            StepReason::RenamedOnPc,
        );
        self.relocate(Side::Drive, node, parent, &to.name);
        self.set_version_from_last_step(index);
        self.record_place(index, to);
    }

    pub(crate) fn move_on_pc(&mut self, index: usize, to: &Place, reason: StepReason) {
        let Some(item) = self.pc_target(index) else {
            return;
        };
        let Some(on_drive) = self.drive_target(index) else {
            return;
        };
        let (Some(node), Some(parent), Some(vacant)) = (
            self.node(Side::Pc, index),
            self.node(Side::Pc, to.parent),
            self.vacant_on_pc(to),
        ) else {
            return;
        };
        let version = on_drive.version;
        self.push(
            Action::MoveOnPc {
                item,
                to: vacant,
                on_drive,
            },
            reason,
        );
        self.relocate(Side::Pc, node, parent, &to.name);
        self.record_place(index, to);
        if let Some(record) = &mut self.world.entities[index].record {
            record.version = version;
        }
    }

    pub(crate) fn place_on_pc(&mut self, index: usize, reason: StepReason) {
        let Some(source) = self.drive_file(index) else {
            return;
        };
        let digest = source.digest;
        let Some(to) = self.same_place_on_pc(index) else {
            return;
        };
        self.push(Action::PlaceOnPc { source, to }, reason);
        self.now_on_pc(index, PcContent::File(digest));
    }

    pub(crate) fn create_pc_folder(
        &mut self,
        index: usize,
        reason: StepReason,
        with_contents: bool,
    ) {
        let Some(source) = self.drive_target(index) else {
            return;
        };
        let Some(to) = self.same_place_on_pc(index) else {
            return;
        };
        self.push(
            Action::CreatePcFolder {
                source,
                to,
                with_contents,
            },
            reason,
        );
        self.now_on_pc(index, PcContent::Folder);
        if with_contents {
            self.restored.insert(index);
        }
    }

    pub(crate) fn replace_on_pc(&mut self, index: usize, copy: Option<PcFile>, reason: StepReason) {
        let Some(source) = self.drive_file(index) else {
            return;
        };
        let Some(PcTarget::File(over)) = self.pc_target(index) else {
            return;
        };
        let digest = source.digest;
        self.push(Action::ReplaceOnPc { source, over, copy }, reason);
        if let Some(pc) = &mut self.world.entities[index].pc {
            pc.content = PcContent::File(digest);
            pc.file_id = None;
        }
        self.remember(index);
    }

    /// PC の編集を、同じフォルダに別名で残す。前に作りかけたコピーがあれば、それを使う。残したコピーを返す。
    pub(crate) fn keep_copy_on_pc(&mut self, index: usize, reason: StepReason) -> Option<PcFile> {
        let Some(PcTarget::File(source)) = self.pc_target(index) else {
            return None;
        };
        let node = self.node(Side::Pc, index)?;
        let place = self.place(Side::Pc, node);
        let digest = source.digest;
        let kind = match reason {
            StepReason::ViewOnly => CopyKind::KeptOnPc,
            _ => CopyKind::Conflict,
        };
        if let Some(copy) = self.find_copy(digest, &place, kind) {
            return Some(PcFile {
                path: self.tree(Side::Pc).path(copy),
                digest,
            });
        }
        let first = (place.parent, self.naming.name(&place.name, kind, 1));
        // このファイル自身の、台帳に残った前の場所は、空いているとみなす（このあと書き直す）。
        let mut number = self.next_number.get(&first).copied().unwrap_or(1);
        let name = loop {
            let name = self.naming.name(&place.name, kind, number);
            let at = Place {
                parent: place.parent,
                name: name.as_str().into(),
            };
            let free = [Side::Pc, Side::Drive, Side::Ledger]
                .iter()
                .all(|side| self.slot_is_free(*side, &at, index).is_ok());
            if free {
                break name;
            }
            number += 1;
        };
        self.next_number.insert(first, number + 1);
        let parent = self.tree(Side::Pc).parent(node);
        let to = self.vacant_on_pc(&Place {
            parent: place.parent,
            name: name.as_str().into(),
        })?;
        let path = to.path.clone();
        self.push(Action::CopyOnPc { source, to }, reason);

        // コピーは、PC で新しくできたファイルとして続きを決める。
        let copy = self.world.entities.len();
        let node = self.add_node(Side::Pc, parent, &name, copy);
        self.world.entities.push(Entity {
            kind: ItemKind::File,
            record: None,
            pc: Some(OnPc {
                node,
                file_id: None,
                content: PcContent::File(digest),
            }),
            drive: OnDrive::Never,
            state: State::Pending,
        });
        self.enqueue(copy);
        self.remember_copy(copy);
        Some(PcFile { path, digest })
    }

    /// 同じ内容で、このあと消えない、このファイルの競合のコピー（PC の木の番号）。
    fn find_copy(&mut self, digest: Digest, original: &Place, kind: CopyKind) -> Option<usize> {
        self.find_in_copies(digest, original, kind, |planner, index| {
            let entity = &planner.world.entities[index];
            let stays = match &entity.drive {
                OnDrive::Never => entity.state != State::Removed,
                OnDrive::At(at) => {
                    matches!(at.content, DriveContent::File { digest: d, .. } if d == digest)
                }
                _ => false,
            };
            let pc = entity
                .pc
                .as_ref()
                .filter(|pc| pc.content == PcContent::File(digest))?;
            let place = planner.place(Side::Pc, pc.node);
            let same =
                place.parent == original.parent && is_copy_of(&place.name, &original.name, kind);
            (stays && same).then_some(pc.node)
        })
    }

    /// 台帳と違うファイル ID になっているものは、PC で動かす・消す前に、今のファイル ID を台帳に書く。直後に
    /// 止まっても、次の判断が、動かした先を追え、前のファイル ID を持つ別のものを取り違えないように。
    pub(crate) fn refresh_file_id(&mut self, index: usize) {
        let entity = &self.world.entities[index];
        let Some(record) = &entity.record else { return };
        let Some(file_id) = entity.pc.as_ref().and_then(|pc| pc.file_id.clone()) else {
            return;
        };
        // 前に一致した内容が分からないファイルは、台帳に書ける形にならない。
        let unknown = entity.kind == ItemKind::File && record.digest.is_none();
        if unknown || record.file_id.as_ref() == Some(&file_id) {
            return;
        }
        // 置いている途中で止まっていたら、その記録は残す（続けて止まっても、本人がその間に変えたことが分かるように）。
        let action = Action::RecordFileIdInLedger {
            id: record.id.clone(),
            file_id: file_id.clone(),
        };
        self.push(action, StepReason::SavedByReplacing);
        if let Some(record) = &mut self.world.entities[index].record {
            record.file_id = Some(file_id);
        }
    }

    /// 両側は一致しているが、台帳が今の姿と違えば書き直す。
    pub(crate) fn record_if_stale(&mut self, index: usize) {
        let Some(node) = self.node(Side::Pc, index) else {
            return;
        };
        let here = self.place(Side::Pc, node);
        let entity = &self.world.entities[index];
        let (Some(pc), Some(at)) = (&entity.pc, entity.drive_at()) else {
            return;
        };
        let (Some(id), Some(file_id)) = (at.id.clone(), pc.file_id.clone()) else {
            return;
        };
        let digest = file_digest(pc);
        let fresh = entity.record.as_ref().is_some_and(|r| {
            r.id == id
                && r.version == at.version
                && r.file_id.as_ref() == Some(&file_id)
                && r.digest == digest
                && !r.missing
                && r.coming == Coming::No
        });
        if fresh && self.recorded_place(index) == Some(here) && !self.was_inside_restored(index) {
            return;
        }
        let old = entity.record.as_ref().map(|r| r.id.clone());
        let record = Record {
            path: self.tree(Side::Pc).path(node),
            version: at.version,
            file_id,
            digest,
            replaces: old.filter(|old| *old != id),
            id,
        };
        self.push(Action::RecordInLedger(record), StepReason::AlreadySame);
        self.remember(index);
    }

    /// 権限を失ったが、ファイルは消さずに残すとき。前の版の退避だけを、1 回だけ消す。
    pub(crate) fn purge_backups(&mut self, index: usize) {
        let Some(record) = &mut self.world.entities[index].record else {
            return;
        };
        if std::mem::replace(&mut record.backups_purged, true) {
            return;
        }
        let lost = DriveGone {
            id: record.id.clone(),
        };
        self.push(
            Action::PurgeBackups {
                lost,
                still_held: true,
            },
            StepReason::AccessLost,
        );
    }

    /// 片方にしか無い（または、どちらにも無い）ものを消す。フォルダは空になっていること。
    pub(crate) fn remove(&mut self, index: usize) {
        self.refresh_file_id(index);
        let entity = &self.world.entities[index];
        let Some(id) = entity.record.as_ref().map(|r| r.id.clone()) else {
            return;
        };
        let is_file = entity.kind == ItemKind::File;
        let (action, reason) = match (self.pc_target(index), self.drive_target(index)) {
            (Some(item), None) => {
                let item = match item {
                    PcTarget::File(file) => Removal::File(file),
                    PcTarget::Folder(folder) => Removal::EmptyFolder(folder),
                };
                if matches!(entity.drive, OnDrive::AccessLost) {
                    (
                        Action::PurgeFromPc {
                            item,
                            lost: DriveGone { id },
                        },
                        StepReason::AccessLost,
                    )
                } else {
                    (
                        Action::TrashOnPc {
                            item,
                            gone: DriveGone { id },
                        },
                        StepReason::DeletedOnDrive,
                    )
                }
            }
            (None, Some(target)) => {
                let above = self.folders_above_on_drive(index);
                let Some(missing_on_pc) = self.missing_on_pc(&target.path, &above) else {
                    return;
                };
                let inside = self.folder_versions(&above);
                let item = if is_file {
                    Removal::File(DriveIdleFile { target })
                } else {
                    Removal::EmptyFolder(target)
                };
                (
                    Action::TrashOnDrive {
                        item,
                        missing_on_pc,
                        inside,
                    },
                    StepReason::DeletedOnPc,
                )
            }
            (None, None) if is_file && matches!(entity.drive, OnDrive::AccessLost) => (
                Action::PurgeBackups {
                    lost: DriveGone { id },
                    still_held: false,
                },
                StepReason::AccessLost,
            ),
            (None, None) => (Action::ForgetInLedger { id }, StepReason::DeletedOnBoth),
            (Some(_), Some(_)) => return,
        };
        self.push(action, reason);
        for side in [Side::Pc, Side::Drive, Side::Ledger] {
            if let Some(node) = self.node(side, index) {
                self.detach(side, node);
            }
        }
        self.world.entities[index].state = State::Removed;
    }

    /// Drive で入っているフォルダの全部。近いものから、同期するフォルダそのものまで。
    fn folders_above_on_drive(&self, index: usize) -> Vec<usize> {
        let mut above = Vec::new();
        let mut at = index;
        while at != ROOT {
            at = self
                .node(Side::Drive, at)
                .map_or(ROOT, |node| self.place(Side::Drive, node).parent);
            above.push(at);
        }
        above
    }

    /// 消すものは、もとから Drive にあるので、入っているフォルダも、この計画で作ったものではない（ID が必ずある）。
    fn folder_versions(&self, above: &[usize]) -> Vec<DriveFolderVersion> {
        let folders = above.iter().filter(|folder| **folder != ROOT);
        let version = |at: &DriveAt| {
            Some(DriveFolderVersion {
                id: at.id.clone()?,
                version: at.version,
            })
        };
        folders
            .filter_map(|folder| version(self.world.entities[*folder].drive_at()?))
            .collect()
    }

    fn missing_on_pc(&self, path: &RelPath, above: &[usize]) -> Option<PcMissing> {
        let nearest = above
            .iter()
            .copied()
            .find(|folder| self.node(Side::Pc, *folder).is_some())?;
        let folder_path = (nearest != ROOT)
            .then(|| self.node(Side::Pc, nearest))
            .flatten()
            .map(|node| self.tree(Side::Pc).path(node));
        Some(PcMissing {
            path: path.clone(),
            folder_path,
            folder: self.pc_folder(nearest)?,
        })
    }

    fn pc_folder(&self, folder: usize) -> Option<ParentFolder<FileId>> {
        Some(match &self.world.entities[folder].pc.as_ref()?.file_id {
            Some(id) => ParentFolder::Existing(id.clone()),
            None => ParentFolder::CreatedByStep(*self.created.get(&(Side::Pc, folder))?),
        })
    }

    fn vacant_on_pc(&self, at: &Place) -> Option<PcVacant> {
        let folder = self.world.entities[at.parent].pc.as_ref()?;
        let parent = self.pc_folder(at.parent)?;
        let path = self.tree(Side::Pc).path_with(folder.node, &at.name);
        Some(PcVacant { path, parent })
    }

    fn vacant_on_drive(&self, at: &Place) -> Option<DriveVacant> {
        let folder = self.world.entities[at.parent].drive_at()?;
        let parent = match &folder.id {
            Some(id) => ParentFolder::Existing(id.clone()),
            None => ParentFolder::CreatedByStep(*self.created.get(&(Side::Drive, at.parent))?),
        };
        let path = self.tree(Side::Drive).path_with(folder.node, &at.name);
        Some(DriveVacant { path, parent })
    }

    /// PC にあるものを、Drive の同じ場所に置くときの置き先。
    fn same_place_on_drive(&self, index: usize) -> Option<DriveVacant> {
        self.vacant_on_drive(&self.place(Side::Pc, self.node(Side::Pc, index)?))
    }

    /// Drive にあるものを、PC の同じ場所に置くときの置き先。
    fn same_place_on_pc(&self, index: usize) -> Option<PcVacant> {
        self.vacant_on_pc(&self.place(Side::Drive, self.node(Side::Drive, index)?))
    }

    fn pc_target(&self, index: usize) -> Option<PcTarget> {
        let pc = self.world.entities[index].pc.as_ref()?;
        let path = self.tree(Side::Pc).path(pc.node);
        match pc.content {
            PcContent::File(digest) => Some(PcTarget::File(PcFile { path, digest })),
            PcContent::Folder => Some(PcTarget::Folder(PcFolder {
                path,
                file_id: pc.file_id.clone()?,
            })),
            _ => None,
        }
    }

    fn drive_target(&self, index: usize) -> Option<DriveTarget> {
        let entity = &self.world.entities[index];
        let at = entity.drive_at()?;
        Some(DriveTarget {
            id: at.id.clone()?,
            path: self.tree(Side::Drive).path(at.node),
            kind: entity.kind,
            version: at.version,
        })
    }

    fn drive_file(&self, index: usize) -> Option<DriveFile> {
        match self.world.entities[index].drive_at()?.content {
            DriveContent::File { digest, .. } => Some(DriveFile {
                target: self.drive_target(index)?,
                digest,
            }),
            _ => None,
        }
    }

    /// PC と同じ場所に、Drive の項目ができた。
    fn now_on_drive(&mut self, index: usize, content: DriveContent) {
        let Some(node) = self.node(Side::Pc, index) else {
            return;
        };
        let place = self.place(Side::Pc, node);
        let Some(parent) = self.node(Side::Drive, place.parent) else {
            return;
        };
        let node = self.add_node(Side::Drive, parent, &place.name, index);
        self.remember_created(Side::Drive, index);
        self.world.entities[index].drive = OnDrive::At(DriveAt {
            node,
            id: None,
            version: ExpectedVersion::ReturnedByStep(self.steps.len() - 1),
            access: Access::Edit,
            content,
        });
        self.remember(index);
    }

    /// Drive と同じ場所に、PC の項目ができた。
    fn now_on_pc(&mut self, index: usize, content: PcContent) {
        let Some(node) = self.node(Side::Drive, index) else {
            return;
        };
        let place = self.place(Side::Drive, node);
        let Some(parent) = self.node(Side::Pc, place.parent) else {
            return;
        };
        let node = self.add_node(Side::Pc, parent, &place.name, index);
        self.remember_created(Side::Pc, index);
        self.world.entities[index].pc = Some(OnPc {
            node,
            file_id: None,
            content,
        });
        self.remember(index);
    }

    /// 直前の操作で作ったフォルダを、中に置くものの条件に使えるようにする。
    fn remember_created(&mut self, side: Side, index: usize) {
        if self.world.entities[index].kind == ItemKind::Folder {
            self.created.insert((side, index), self.steps.len() - 1);
        }
    }

    fn set_version_from_last_step(&mut self, index: usize) {
        let step = self.steps.len() - 1;
        if let OnDrive::At(at) = &mut self.world.entities[index].drive {
            at.version = ExpectedVersion::ReturnedByStep(step);
            if let Some(record) = &mut self.world.entities[index].record {
                record.version = ExpectedVersion::ReturnedByStep(step);
            }
        }
    }

    /// 台帳の木の中で動かす。
    fn record_place(&mut self, index: usize, to: &Place) {
        let Some(parent) = self.node(Side::Ledger, to.parent) else {
            return;
        };
        if let Some(node) = self.node(Side::Ledger, index) {
            self.relocate(Side::Ledger, node, parent, &to.name);
        }
        let is_folder = self.world.entities[index].kind == ItemKind::Folder;
        if let Some(record) = &mut self.world.entities[index].record {
            record.missing = false;
            // ファイルは、置き始めの記録が残っているかもしれないので、最後に台帳を書き直す。
            record.coming = match record.coming {
                Coming::No => Coming::No,
                _ if is_folder => Coming::No,
                _ => Coming::Placing,
            };
        }
    }

    /// 両側がそろった今の姿を、台帳の側に写す。
    fn remember(&mut self, index: usize) {
        let Some(node) = self.node(Side::Pc, index) else {
            return;
        };
        let place = self.place(Side::Pc, node);
        let Some(parent) = self.node(Side::Ledger, place.parent) else {
            return;
        };
        let node = match self.node(Side::Ledger, index) {
            Some(node) => {
                self.relocate(Side::Ledger, node, parent, &place.name);
                node
            }
            None => self.add_node(Side::Ledger, parent, &place.name, index),
        };
        let entity = &mut self.world.entities[index];
        let (Some(pc), OnDrive::At(at)) = (&entity.pc, &entity.drive) else {
            return;
        };
        let id = at
            .id
            .clone()
            .or_else(|| entity.record.as_ref().map(|r| r.id.clone()));
        let origin = entity.record.as_ref().map_or(Origin::Pc, |r| r.origin);
        entity.record = Some(Recorded {
            node,
            // 新しく作ったものの ID はまだ無い。この計画の中では、もう使わない。
            id: id.unwrap_or_else(|| crate::input::DriveId("".into())),
            version: at.version,
            file_id: pc.file_id.clone(),
            digest: file_digest(pc),
            missing: false,
            coming: Coming::No,
            backups_purged: false,
            origin,
        });
    }
}

fn file_digest(pc: &OnPc) -> Option<Digest> {
    match pc.content {
        PcContent::File(digest) => Some(digest),
        _ => None,
    }
}
