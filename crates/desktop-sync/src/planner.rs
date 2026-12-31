//! 判断の全体の進め方。
//!
//! 1. 権限を失ったファイルを消す（一方向では、元から PC にあったものを除く）。
//! 2. 作る・送る・動かすを、決められるものから順に決める。親や置き先が片付いていなければ待たせ、片付いたら起こす。
//! 3. 削除を**最後に**決める（追加してから削除）。削除で置き先が空いたら 2 に戻る。
//! 4. 最後まで待ったままのもの（互いに相手の場所を待っているもの）は、触らずに返す。

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::input::{DeletionLimits, Digest, DriveContent, ItemKind, Mode, PcContent};
use crate::names::{keys_of_copy, keys_of_original, CopyKey, CopyKind, CopyNaming};
use crate::path::RelPath;
use crate::plan::{Action, Halt, Held, HoldReason, Plan, Step, StepReason};
use crate::settle::{Place, Stop};
use crate::tree::{Tree, ROOT};
use crate::world::{Coming, Entity, OnDrive, State, World};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    Pc,
    Drive,
    Ledger,
}

/// 何を待っているか。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Wait {
    /// この項目が片付くこと。
    Settled(usize),
    /// この場所が空くこと。
    Slot(Side, usize, Box<str>),
}

/// 内容・入っているフォルダ・元の名前から引く、別名のコピー。
#[derive(Default)]
struct Copies {
    by_key: HashMap<(Digest, usize, CopyKey), Vec<usize>>,
    /// 短くしてあるコピーの、本体の長さ。
    shortened: BTreeSet<usize>,
}

pub(crate) struct Planner<'a> {
    pub(crate) world: World,
    pub(crate) mode: Mode,
    pub(crate) naming: &'a CopyNaming,
    /// Drive に断られた場所（親の番号と名前）。親のフォルダが動いたら、一緒に動く。
    refused: HashSet<(usize, Box<str>)>,
    pub(crate) steps: Vec<Step>,
    queue: VecDeque<usize>,
    waiting: HashMap<Wait, Vec<usize>>,
    /// 内容・フォルダ・元の名前 → PC にある別名のコピー。競合が 1 件でもあったときに作る。
    copies: Option<Copies>,
    /// この計画で、中身ごと PC に戻したフォルダ。
    pub(crate) restored: HashSet<usize>,
    /// 台帳の項目が、判断を始めたときに入っていたフォルダ。
    first_parents: Vec<usize>,
    /// この計画で作ったフォルダと、作った操作の番号。
    pub(crate) created: HashMap<(Side, usize), usize>,
    /// フォルダと、番号を付けない別名 → 次に試す番号。長い名前を短くすると、別のファイルのコピーと同じ名前になる。
    pub(crate) next_number: HashMap<(usize, String), usize>,
}

impl<'a> Planner<'a> {
    pub(crate) fn new(
        world: World,
        mode: Mode,
        naming: &'a CopyNaming,
        refused: &'a BTreeSet<RelPath>,
    ) -> Self {
        let place = |path: &RelPath| {
            let mut parent = ROOT;
            for part in path.parent().iter().flat_map(|p| p.split('/')) {
                parent = world.drive.child(parent, part)?;
            }
            Some((parent, path.name().into()))
        };
        let refused = refused.iter().filter_map(place).collect();
        let ledger = &world.ledger;
        let first_parents = (0..ledger.len())
            .map(|node| ledger.owner(ledger.parent(node)))
            .collect();
        Self {
            world,
            mode,
            naming,
            refused,
            steps: Vec::new(),
            queue: VecDeque::new(),
            waiting: HashMap::new(),
            copies: None,
            restored: HashSet::new(),
            first_parents,
            created: HashMap::new(),
            next_number: HashMap::new(),
        }
    }

    pub(crate) fn run(mut self, ledger_mode: Mode, limits: DeletionLimits) -> Plan {
        let total = self
            .world
            .entities
            .iter()
            .filter(|e| e.record.is_some())
            .count();
        self.purge_lost_files();
        let mut lost = self
            .folders_from_the_bottom(|e| matches!(e.drive, OnDrive::AccessLost) && e.pc.is_some());
        for index in &lost {
            self.world.entities[*index].state = State::Removing;
        }
        self.remove_empty_folders(&mut lost);
        let purges = self.steps.len();
        self.mark_missing(ledger_mode);
        self.mark_restoring(ledger_mode);

        self.queue = (1..self.world.entities.len()).collect();
        self.settle_all();
        let mut folders = Vec::new();
        loop {
            let before = self.steps.len();
            self.remove_files();
            if folders.is_empty() {
                folders = self.folders_from_the_bottom(|_| true);
            }
            self.remove_empty_folders(&mut folders);
            if self.steps.len() == before {
                break;
            }
            self.settle_all();
        }
        self.hold_waiting();
        if ledger_mode != self.mode {
            self.push(
                Action::SetLedgerMode { mode: self.mode },
                StepReason::ModeChanged,
            );
        }

        let deletions = self.steps.iter().filter(|s| is_deletion(&s.action)).count();
        let held = self.held();
        let mut plan = Plan {
            steps: self.steps,
            held,
            halt: None,
        };
        if limits.exceeded(deletions, total) {
            plan.steps.truncate(purges);
            plan.halt = Some(Halt::TooManyDeletions { deletions, total });
        }
        plan
    }

    pub(crate) fn push(&mut self, action: Action, reason: StepReason) {
        self.steps.push(Step { action, reason });
    }

    pub(crate) fn enqueue(&mut self, index: usize) {
        self.queue.push_back(index);
    }

    fn settle_all(&mut self) {
        while let Some(index) = self.queue.pop_front() {
            if self.world.entities[index].state != State::Pending {
                continue;
            }
            match self.settle(index) {
                Ok(state) => self.finish(index, state),
                Err(Stop::Hold(reason)) => self.finish(index, State::Held(reason)),
                Err(Stop::Wait(wait)) => self.waiting.entry(wait).or_default().push(index),
            }
        }
    }

    fn finish(&mut self, index: usize, state: State) {
        self.world.entities[index].state = state;
        self.wake(&Wait::Settled(index));
    }

    fn wake(&mut self, wait: &Wait) {
        if let Some(waiting) = self.waiting.remove(wait) {
            self.queue.extend(waiting);
        }
    }

    /// 権限を失ったファイルを消す（一方向では、元から PC にあったものを除く）。大量の削除で止まるときも消すので、ほかの操作に頼らないように最初に出す。
    fn purge_lost_files(&mut self) {
        for index in 1..self.world.entities.len() {
            let entity = &self.world.entities[index];
            let uncertain = matches!(
                entity.state,
                State::Held(
                    HoldReason::AnotherFileInItsPlace
                        | HoldReason::KindChanged
                        | HoldReason::AccessLostWithUnsentEdit
                )
            );
            if entity.kind != ItemKind::File || !matches!(entity.drive, OnDrive::AccessLost) {
                continue;
            }
            let last = entity.record.as_ref().and_then(|r| r.digest);
            let here = entity.pc.as_ref().map(|pc| pc.content);
            let unchanged =
                last.is_some_and(|last| here.is_none_or(|here| here == PcContent::File(last)));
            if unchanged && !uncertain && !entity.stays_without_access(self.mode) {
                self.remove(index);
            } else {
                self.purge_backups(index);
            }
        }
    }

    /// 一方向の間の削除に印を付ける。**ほかの理由で保留になっているものにも付ける**（付けずに双方向にすると、保留が
    /// 解けたときに、新しい削除に見えてしまう）。
    fn mark_missing(&mut self, ledger_mode: Mode) {
        for index in 1..self.world.entities.len() {
            let entity = &self.world.entities[index];
            if !World::is_old_deletion(entity, self.mode, ledger_mode) {
                continue;
            }
            if let Some(id) = entity.record.as_ref().map(|r| r.id.clone()) {
                self.push(
                    Action::MarkMissingInLedger { id },
                    StepReason::OneWayDeletion,
                );
            }
        }
    }

    /// PC で消されていても、入っていたフォルダが Drive で変わっていれば（上のフォルダを含む）、更新を優先して PC に戻す。
    /// フォルダを動かした後で止まると、変わっていたことが分からなくなるので、**動かす前に**印を付ける。
    fn mark_restoring(&mut self, ledger_mode: Mode) {
        if self.mode == Mode::OneWay {
            return;
        }
        // 台帳の項目は上から並んでいて、項目の番号と台帳の木の番号は同じ。
        let mut inside_changed = vec![false; self.world.ledger.len()];
        for index in 1..inside_changed.len() {
            let parent = self.world.ledger.owner(self.world.ledger.parent(index));
            inside_changed[index] = inside_changed[parent] || self.folder_changed_on_drive(parent);
            let entity = &self.world.entities[index];
            // 入っていたフォルダも PC に無ければ、そのフォルダと一緒に戻る。
            if !inside_changed[index]
                || entity.pc.is_some()
                || entity.drive_at().is_none()
                || self.world.entities[parent].pc.is_none()
                || World::is_old_deletion(entity, self.mode, ledger_mode)
            {
                continue;
            }
            let Some(record) = &mut self.world.entities[index].record else {
                continue;
            };
            if record.missing || record.coming != Coming::No {
                continue;
            }
            record.coming = Coming::WithFolder;
            let id = record.id.clone();
            self.push(
                Action::MarkRestoringInLedger { id },
                StepReason::RestoredOnPc,
            );
        }
    }

    /// この計画で中身ごと戻すフォルダに入っていたか。台帳に「戻す途中」の印が付くので（[`crate::Ledger::prepare`]）、
    /// PC で外へ動かしてあったものは、台帳を書き直して印を消す。
    pub(crate) fn was_inside_restored(&self, index: usize) -> bool {
        let mut at = index;
        while !self.restored.is_empty() && at != ROOT {
            at = self.first_parents.get(at).copied().unwrap_or(ROOT);
            if self.restored.contains(&at) {
                return true;
            }
        }
        false
    }

    /// 両側にあるフォルダが、Drive で動かされたか、復元などで版だけ進んでいるか。PC でも同じ場所にあるときは、この部品が
    /// Drive で動かした直後に止まった場合と見分けられないので、変わったとみなさない。
    fn folder_changed_on_drive(&self, index: usize) -> bool {
        let entity = &self.world.entities[index];
        let (Some(at), Some(record)) = (entity.drive_at(), &entity.record) else {
            return false;
        };
        let there = self.place(Side::Drive, at.node);
        if self.recorded_place(index).as_ref() == Some(&there) {
            return record.version != at.version;
        }
        let here = entity.pc.as_ref().map(|pc| self.place(Side::Pc, pc.node));
        here != Some(there)
    }

    fn remove_files(&mut self) {
        for index in 1..self.world.entities.len() {
            let entity = &self.world.entities[index];
            if entity.state == State::Removing && entity.kind == ItemKind::File {
                self.remove(index);
            }
        }
    }

    /// 消すフォルダの候補を、深いものから並べる。
    fn folders_from_the_bottom(&self, wanted: impl Fn(&Entity) -> bool) -> Vec<usize> {
        let mut folders: Vec<_> = (1..self.world.entities.len())
            .filter(|index| {
                let entity = &self.world.entities[*index];
                let open = !matches!(entity.state, State::Held(_) | State::Removed);
                entity.kind == ItemKind::Folder && open && wanted(entity)
            })
            .collect();
        folders.sort_by_cached_key(|index| std::cmp::Reverse(self.depth(*index)));
        folders
    }

    fn depth(&self, index: usize) -> usize {
        let entity = &self.world.entities[index];
        let depth = |tree: &Tree, node: usize| tree.path(node).depth();
        let on_pc = entity.pc.as_ref().map(|pc| depth(&self.world.pc, pc.node));
        let on_drive = entity
            .drive_at()
            .map(|at| depth(&self.world.drive, at.node));
        let in_ledger = entity
            .record
            .as_ref()
            .map(|r| depth(&self.world.ledger, r.node));
        on_pc.max(on_drive).max(in_ledger).unwrap_or(0)
    }

    /// どの側でも空のフォルダを消す。まだ決まっていないものは次の回に回す。
    fn remove_empty_folders(&mut self, folders: &mut Vec<usize>) {
        let mut rest = Vec::new();
        for index in std::mem::take(folders) {
            let entity = &self.world.entities[index];
            let empty = entity
                .pc
                .as_ref()
                .is_none_or(|pc| self.world.pc.is_empty(pc.node))
                && entity.drive_at().is_none_or(|at| {
                    self.world.drive.is_empty(at.node)
                        && !self.is_refused(
                            self.world.drive.parent(at.node),
                            self.world.drive.name(at.node),
                        )
                })
                && entity
                    .record
                    .as_ref()
                    .is_none_or(|r| self.world.ledger.is_empty(r.node));
            if entity.stays_without_access(self.mode) {
                continue;
            }
            if entity.state == State::Removing && empty {
                self.remove(index);
            } else if matches!(entity.state, State::Pending | State::Removing) {
                rest.push(index);
            }
        }
        *folders = rest;
    }

    /// 最後まで待ったままのもの。
    fn hold_waiting(&mut self) {
        let waiting: Vec<_> = std::mem::take(&mut self.waiting).into_iter().collect();
        for (wait, indexes) in waiting {
            let reason = match wait {
                Wait::Settled(_) => HoldReason::ParentHeld,
                Wait::Slot(..) => HoldReason::NameTaken,
            };
            for index in indexes {
                self.world.entities[index].state = State::Held(reason);
            }
        }
    }

    fn held(&self) -> Vec<Held> {
        let mut held = Vec::new();
        for entity in &self.world.entities[1..] {
            let reason = match entity.state {
                State::Held(reason) => reason,
                State::Removing if entity.stays_without_access(self.mode) => {
                    HoldReason::AccessLostInOneWay
                }
                State::Removing => HoldReason::FolderNotEmpty,
                State::Pending | State::Settled | State::Removed => continue,
            };
            // OS の管理用のファイルは、入っていたフォルダと一緒に消える。
            let parent = entity
                .pc
                .as_ref()
                .map(|pc| self.world.pc.owner(self.world.pc.parent(pc.node)));
            if parent.is_some_and(|p| self.world.entities[p].state == State::Removed) {
                continue;
            }
            let path = match (&entity.pc, entity.drive_at(), &entity.record) {
                (Some(pc), _, _) => self.world.pc.path(pc.node),
                (_, Some(at), _) => self.world.drive.path(at.node),
                (_, _, Some(record)) => self.world.ledger.path(record.node),
                (None, None, None) => continue,
            };
            let on_drive = entity.drive_at().and_then(|at| at.id.clone());
            let drive_id = on_drive.or_else(|| entity.record.as_ref().map(|r| r.id.clone()));
            held.push(Held {
                path,
                kind: entity.kind,
                drive_id,
                reason,
            });
        }
        held
    }

    /// PC の別名のコピー（この計画で作るものを含む）のうち、`original` のコピーで、この内容でありうるものから、`wanted` が
    /// 選ぶもの。
    pub(crate) fn find_in_copies<T>(
        &mut self,
        digest: Digest,
        original: &Place,
        kind: CopyKind,
        wanted: impl Fn(&Self, usize) -> Option<T>,
    ) -> Option<T> {
        let copies = self.copies.take().unwrap_or_else(|| self.index_copies());
        let found = keys_of_original(&original.name, kind, copies.shortened.iter().copied())
            .into_iter()
            .filter_map(|key| copies.by_key.get(&(digest, original.parent, key)))
            .flatten()
            .find_map(|index| wanted(self, *index));
        self.copies = Some(copies);
        found
    }

    fn index_copies(&self) -> Copies {
        let mut copies = Copies::default();
        for index in 1..self.world.entities.len() {
            self.add_to(&mut copies, index);
        }
        copies
    }

    /// この計画で作ったコピーも、同じ内容で同じ名前に短くなるほかのファイルから使えるようにする（途中で止まって、
    /// やり直したときと、作るコピーの数が変わらないように）。
    pub(crate) fn remember_copy(&mut self, index: usize) {
        if let Some(mut copies) = self.copies.take() {
            self.add_to(&mut copies, index);
            self.copies = Some(copies);
        }
    }

    fn add_to(&self, copies: &mut Copies, index: usize) {
        let entity = &self.world.entities[index];
        let Some((pc, PcContent::File(digest))) = entity.pc.as_ref().map(|pc| (pc, pc.content))
        else {
            return;
        };
        // 使えないと分かっているものは入れない（使えない候補ばかりを、競合のたびに見直さないように）。
        let usable = match &entity.drive {
            OnDrive::Never => true,
            OnDrive::At(at) => {
                matches!(at.content, DriveContent::File { digest: d, .. } if d == digest)
            }
            _ => false,
        };
        if !usable {
            return;
        }
        let parent = self.world.pc.owner(self.world.pc.parent(pc.node));
        for key in keys_of_copy(self.world.pc.name(pc.node)) {
            if key.shortened {
                copies.shortened.insert(key.head_len());
            }
            let place = (digest, parent, key);
            copies.by_key.entry(place).or_default().push(index);
        }
    }

    pub(crate) fn tree(&self, side: Side) -> &Tree {
        match side {
            Side::Pc => &self.world.pc,
            Side::Drive => &self.world.drive,
            Side::Ledger => &self.world.ledger,
        }
    }

    fn tree_mut(&mut self, side: Side) -> &mut Tree {
        match side {
            Side::Pc => &mut self.world.pc,
            Side::Drive => &mut self.world.drive,
            Side::Ledger => &mut self.world.ledger,
        }
    }

    /// その項目の、その側での番号。
    pub(crate) fn node(&self, side: Side, index: usize) -> Option<usize> {
        let entity = &self.world.entities[index];
        match side {
            _ if index == ROOT => Some(ROOT),
            Side::Pc => entity.pc.as_ref().map(|pc| pc.node),
            Side::Drive => entity.drive_at().map(|at| at.node),
            Side::Ledger => entity.record.as_ref().map(|r| r.node),
        }
    }

    pub(crate) fn place(&self, side: Side, node: usize) -> Place {
        let tree = self.tree(side);
        Place {
            parent: tree.owner(tree.parent(node)),
            name: tree.name(node).into(),
        }
    }

    pub(crate) fn recorded_place(&self, index: usize) -> Option<Place> {
        self.node(Side::Ledger, index)
            .map(|node| self.place(Side::Ledger, node))
    }

    /// その場所に、`index` 以外のものが無いこと。親がその側に無ければ、これから作るので空いている。
    pub(crate) fn slot_is_free(&self, side: Side, at: &Place, index: usize) -> Result<(), Stop> {
        let Some(parent) = self.node(side, at.parent) else {
            return Ok(());
        };
        let tree = self.tree(side);
        match tree
            .in_slot(parent, &at.name)
            .iter()
            .find(|n| tree.owner(**n) != index)
        {
            Some(node) => {
                let (parent, name) = tree.slot_of(*node);
                Err(Stop::Wait(Wait::Slot(side, parent, name)))
            }
            None if side == Side::Drive && self.is_refused(parent, &at.name) => {
                Err(Stop::Hold(HoldReason::NameTaken))
            }
            None => Ok(()),
        }
    }

    fn is_refused(&self, parent: usize, name: &str) -> bool {
        !self.refused.is_empty() && self.refused.contains(&(parent, name.into()))
    }

    /// `folder` から上へたどり、その側に無いフォルダを上から順に返す。作れないものがあれば、作らずに止める。
    pub(crate) fn missing_folders(&self, side: Side, folder: usize) -> Result<Vec<usize>, Stop> {
        let mut missing = Vec::new();
        let mut at = folder;
        while self.node(side, at).is_none() {
            // 理由の分からないフォルダは作り直さない。
            let entity = &self.world.entities[at];
            if side == Side::Drive && matches!(entity.drive, OnDrive::AccessLost) {
                return Err(Stop::Hold(HoldReason::AccessLostWithUnsentEdit));
            }
            let known = side == Side::Pc || matches!(entity.drive, OnDrive::Deleted);
            if entity.state != State::Removing || !known {
                return Err(Stop::Hold(HoldReason::ParentHeld));
            }
            missing.push(at);
            at = self.folder_above(side, at);
        }
        if let Some(first) = missing.last() {
            let node = self.node(other(side), *first).unwrap_or(ROOT);
            self.slot_is_free(side, &self.place(other(side), node), *first)?;
        }
        missing.reverse();
        Ok(missing)
    }

    /// `side` に無いフォルダを作るときの親。もう片方の側での親と同じにする。
    pub(crate) fn folder_above(&self, side: Side, folder: usize) -> usize {
        let node = self.node(other(side), folder).unwrap_or(ROOT);
        self.place(other(side), node).parent
    }

    /// 木の中で動かし、空いた場所を待っていたものを起こす。
    pub(crate) fn relocate(&mut self, side: Side, node: usize, parent: usize, name: &str) {
        let (old_parent, old_name) = self.tree(side).slot_of(node);
        self.tree_mut(side).relocate(node, parent, name);
        self.wake(&Wait::Slot(side, old_parent, old_name));
    }

    pub(crate) fn add_node(
        &mut self,
        side: Side,
        parent: usize,
        name: &str,
        owner: usize,
    ) -> usize {
        self.tree_mut(side).add(parent, name, owner)
    }

    pub(crate) fn detach(&mut self, side: Side, node: usize) {
        let (parent, name) = self.tree(side).slot_of(node);
        self.tree_mut(side).detach(node);
        self.wake(&Wait::Slot(side, parent, name));
    }
}

fn other(side: Side) -> Side {
    match side {
        Side::Pc => Side::Drive,
        Side::Drive | Side::Ledger => Side::Pc,
    }
}

fn is_deletion(action: &Action) -> bool {
    matches!(
        action,
        Action::TrashOnDrive { .. } | Action::TrashOnPc { .. }
    )
}
