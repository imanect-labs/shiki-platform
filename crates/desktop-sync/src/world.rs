//! 3 つの一覧を突き合わせて、「同じもの」を 1 つの項目にまとめる（§5.3 の対応付け）。

use std::collections::{HashMap, HashSet};

use crate::input::{
    Access, Digest, DriveContent, DriveId, DriveItem, DriveListing, FileId, Gone, ItemKind, Mode,
    PcContent, PcItem, PcListing,
};
use crate::ledger::{Arriving, Ledger, LedgerEntry, Origin};
use crate::names::{is_os_managed, is_temporary, name_problem};
use crate::plan::{ExpectedVersion, HoldReason};
use crate::tree::{Tree, ROOT, UNOWNED};

/// PC・Drive・台帳を突き合わせた 1 項目。
#[derive(Debug)]
pub(crate) struct Entity {
    pub(crate) kind: ItemKind,
    pub(crate) record: Option<Recorded>,
    pub(crate) pc: Option<OnPc>,
    pub(crate) drive: OnDrive,
    pub(crate) state: State,
}

/// 台帳の側。
#[derive(Debug, Clone)]
pub(crate) struct Recorded {
    pub(crate) node: usize,
    pub(crate) id: DriveId,
    pub(crate) version: ExpectedVersion,
    /// この計画の中で PC に置いたものは、まだ分からない。
    pub(crate) file_id: Option<FileId>,
    pub(crate) digest: Option<Digest>,
    pub(crate) missing: bool,
    pub(crate) coming: Coming,
    /// 権限を失った後、前の版の退避を消してある。
    pub(crate) backups_purged: bool,
    pub(crate) origin: Origin,
}

/// PC に置いている途中だったか。途中なら、PC に無くても、本人が消したとはみなさない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coming {
    No,
    Placing,
    /// 入っているフォルダごと戻している途中。
    WithFolder,
}

/// PC の側。
#[derive(Debug, Clone)]
pub(crate) struct OnPc {
    pub(crate) node: usize,
    /// この計画の中で PC に置いたものは、まだ分からない。
    pub(crate) file_id: Option<FileId>,
    pub(crate) content: PcContent,
}

/// Drive の側。
#[derive(Debug, Clone)]
pub(crate) enum OnDrive {
    /// Drive に出したことが無い。
    Never,
    At(DriveAt),
    Deleted,
    AccessLost,
    Unknown,
}

#[derive(Debug, Clone)]
pub(crate) struct DriveAt {
    pub(crate) node: usize,
    /// この計画の中で Drive に作ったものは、まだ分からない。
    pub(crate) id: Option<DriveId>,
    pub(crate) version: ExpectedVersion,
    pub(crate) access: Access,
    pub(crate) content: DriveContent,
}

/// 判断の進み具合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Pending,
    /// 両側にあるか、もう何もすることが無い。
    Settled,
    /// 片方に無いので、最後に消す。中に入れるものができたら、消さずに作り直す。
    Removing,
    /// 消し終わった。
    Removed,
    Held(HoldReason),
}

impl Entity {
    /// 一方向では、元から PC にあったものは、Drive の権限を失っても消さない（PC のものが原本のため）。
    pub(crate) fn stays_without_access(&self, mode: Mode) -> bool {
        mode == Mode::OneWay
            && matches!(self.drive, OnDrive::AccessLost)
            && self.pc.is_some()
            && self.record.as_ref().is_some_and(|r| r.origin == Origin::Pc)
    }

    pub(crate) fn drive_at(&self) -> Option<&DriveAt> {
        match &self.drive {
            OnDrive::At(at) => Some(at),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct World {
    pub(crate) entities: Vec<Entity>,
    pub(crate) pc: Tree,
    pub(crate) drive: Tree,
    pub(crate) ledger: Tree,
}

/// 突き合わせの途中の持ち物。
struct Matcher<'a> {
    world: World,
    pc_items: Vec<&'a PcItem>,
    drive_items: Vec<&'a DriveItem>,
    /// ファイル ID → PC の木の番号。同じ ID が 2 つ以上あれば、どれとも決められないので `None`。
    by_file_id: HashMap<&'a FileId, Option<usize>>,
    /// ファイル ID → それを台帳に持つ項目。
    ledger_owner: HashMap<&'a FileId, usize>,
    /// PC に置いている途中だった項目と、その内容。
    arriving: HashMap<usize, Arriving>,
    /// 権限を失った（かもしれない）ファイルが、動かされたものかもしれない内容と、保留の理由。
    strayed: HashMap<Digest, HoldReason>,
}

impl World {
    pub(crate) fn build(ledger: &Ledger, pc: &PcListing, drive: &DriveListing, mode: Mode) -> Self {
        let mut entries: Vec<_> = ledger.entries().iter().collect();
        entries.sort_by_cached_key(|(_, e)| (e.path.depth(), &e.path));
        let mut pc_items: Vec<_> = pc.items.iter().collect();
        pc_items.sort_by_cached_key(|i| (i.path.depth(), &i.path));
        let mut drive_items: Vec<_> = drive.items.iter().collect();
        drive_items.sort_by_cached_key(|i| (i.path.depth(), &i.path));
        // 親の見えない項目は、どこにあるかが決まらないので、分からないものとして扱う。
        let mut folders = HashSet::new();
        drive_items.retain(|item| {
            let placed = item.path.parent().is_none_or(|p| folders.contains(p));
            if placed && item.content == DriveContent::Folder {
                folders.insert(item.path.as_str());
            }
            placed
        });

        let world = World {
            entities: vec![root_entity(drive, &pc.root_id)],
            pc: Tree::build(pc_items.iter().map(|i| &i.path)),
            drive: Tree::build(drive_items.iter().map(|i| &i.path)),
            ledger: Tree::build(entries.iter().map(|(_, e)| &e.path)),
        };
        let mut by_file_id = HashMap::new();
        for (index, item) in pc_items.iter().enumerate() {
            by_file_id
                .entry(&item.file_id)
                .and_modify(|node| *node = None)
                .or_insert(Some(index + 1));
        }
        // 台帳では、同じファイル ID を 2 つの項目が持つことは無い（[`Ledger::is_consistent`]）。
        let ledger_owner = entries
            .iter()
            .enumerate()
            .filter_map(|(i, (_, e))| Some((e.file_id.as_ref()?, i + 1)))
            .collect();
        let arriving = entries
            .iter()
            .enumerate()
            .filter_map(|(i, (_, e))| Some((i + 1, e.arriving?)))
            .collect();
        let mut matcher = Matcher {
            world,
            pc_items,
            drive_items,
            by_file_id,
            ledger_owner,
            arriving,
            strayed: HashMap::new(),
        };
        matcher.add_ledger_entries(&entries, drive);
        matcher.match_pc_with_ledger(&entries);
        matcher.untangle_lost_files();
        matcher.find_strayed_files();
        matcher.pair_drive_with_pc(&entries);
        matcher.add_rest_of_pc();
        matcher.ignore_os_managed_files();
        let mut world = matcher.world;
        world.hold_untouchable(mode, ledger.mode);
        world.hold_names_differing_only_in_case();
        world
    }

    /// 最初から触らないと決まるものを保留にする。
    fn hold_untouchable(&mut self, mode: Mode, ledger_mode: Mode) {
        for index in 1..self.entities.len() {
            let entity = &self.entities[index];
            if entity.state != State::Pending {
                continue;
            }
            if let Some(reason) = self.untouchable(entity, mode, ledger_mode) {
                self.entities[index].state = State::Held(reason);
            }
        }
    }

    fn untouchable(&self, entity: &Entity, mode: Mode, ledger_mode: Mode) -> Option<HoldReason> {
        if entity
            .pc
            .as_ref()
            .is_some_and(|pc| pc.content == PcContent::Link)
        {
            return Some(HoldReason::Link);
        }
        let on_pc = entity.pc.as_ref().map(|pc| self.pc.name(pc.node));
        let on_drive = entity.drive_at().map(|at| self.drive.name(at.node));
        // Drive に無くなったものは、名前に関わらず、消すか本人に知らせる（一時ファイルの名前に変えた編集を、黙って
        // 残さない）。
        let gone = matches!(entity.drive, OnDrive::Deleted | OnDrive::AccessLost);
        for name in on_pc.into_iter().chain(on_drive).filter(|_| !gone) {
            if is_temporary(name) {
                return Some(HoldReason::Temporary);
            }
            if let Some(problem) = name_problem(name) {
                return Some(HoldReason::BadName(problem));
            }
        }
        if matches!(entity.drive, OnDrive::Unknown) {
            return Some(HoldReason::DriveStateUnknown);
        }
        // 一方向の間の PC の削除は、Drive に伝えない。双方向に切り替えた最初の回も、それまでの削除とみなす（§5.5）。
        let marked = entity.record.as_ref().is_some_and(|r| r.missing);
        if entity.drive_at().is_some()
            && (marked && entity.pc.is_none() || Self::is_old_deletion(entity, mode, ledger_mode))
        {
            return Some(match mode {
                Mode::OneWay => HoldReason::DeletionNotSent,
                Mode::TwoWay => HoldReason::ChooseForOldDeletion,
            });
        }
        None
    }

    /// 一方向の間に（双方向に切り替えた最初の回なら、それまでに）PC で消えたか。まだ印は付いていない。
    pub(crate) fn is_old_deletion(entity: &Entity, mode: Mode, ledger_mode: Mode) -> bool {
        // 本人に聞いているものは、どちらの項目が PC にあるとみなすかが次の回に入れ替わりうるので、両方に付ける。
        let asked = entity.state == State::Held(HoldReason::AnotherFileInItsPlace);
        (entity.pc.is_none() || asked)
            && entity
                .record
                .as_ref()
                .is_some_and(|r| !r.missing && r.coming == Coming::No)
            && matches!(entity.drive, OnDrive::At(_) | OnDrive::Unknown)
            && (mode == Mode::OneWay || ledger_mode == Mode::OneWay)
    }

    /// 同じフォルダに、大文字と小文字だけが違う名前が並んでいたら、すでに両側で落ち着いているものだけを残し、
    /// ほかは保留にする。どちらを PC に置くかを選ばない（選ぶと、途中で止まったときに結果が変わる）。
    fn hold_names_differing_only_in_case(&mut self) {
        let held: Vec<_> = (1..self.entities.len())
            .filter(|index| self.entities[*index].state == State::Pending)
            .filter(|index| self.has_sibling_differing_only_in_case(*index))
            .filter(|index| !self.is_at_rest(*index))
            .collect();
        for index in held {
            self.entities[index].state = State::Held(HoldReason::NameTaken);
        }
    }

    fn has_sibling_differing_only_in_case(&self, index: usize) -> bool {
        let entity = &self.entities[index];
        let crowded =
            |tree: &Tree, node: usize| tree.in_slot(tree.parent(node), tree.name(node)).len() > 1;
        entity
            .pc
            .as_ref()
            .is_some_and(|pc| crowded(&self.pc, pc.node))
            || entity
                .drive_at()
                .is_some_and(|at| crowded(&self.drive, at.node))
    }

    /// 台帳に書いた場所に、両側ともある。
    fn is_at_rest(&self, index: usize) -> bool {
        let entity = &self.entities[index];
        let (Some(record), Some(pc), Some(at)) = (&entity.record, &entity.pc, entity.drive_at())
        else {
            return false;
        };
        let place =
            |tree: &Tree, node: usize| (tree.owner(tree.parent(node)), tree.name(node).to_owned());
        let last = place(&self.ledger, record.node);
        place(&self.pc, pc.node) == last && place(&self.drive, at.node) == last
    }
}

impl<'a> Matcher<'a> {
    /// 同じファイルが、PC の 2 か所以上に見えているか（ハードリンク）。
    fn is_hard_link(&self, node: usize) -> bool {
        self.by_file_id.get(&self.pc_items[node - 1].file_id) == Some(&None)
    }

    /// ハードリンクは、リンクと同じく同期しない。
    fn hold_as_link(&mut self, index: usize) {
        let entity = &mut self.world.entities[index];
        entity.state = State::Held(if matches!(entity.drive, OnDrive::AccessLost) {
            HoldReason::AccessLostWithUnsentEdit
        } else {
            HoldReason::Link
        });
    }

    fn ignore_os_managed_files(&mut self) {
        for (index, item) in self.pc_items.iter().enumerate() {
            let owner = &self.world.entities[self.world.pc.owner(index + 1)];
            let is_file = pc_kind(&item.content) == Some(ItemKind::File);
            let own = owner.record.is_none() && !self.is_hard_link(index + 1);
            if is_file && own && is_os_managed(item.path.name()) {
                self.world.pc.ignore(index + 1);
            }
        }
    }

    fn add_ledger_entries(&mut self, entries: &[(&DriveId, &LedgerEntry)], drive: &DriveListing) {
        let nodes: HashMap<_, _> = self
            .drive_items
            .iter()
            .enumerate()
            .map(|(i, item)| (&item.id, i + 1))
            .collect();
        for (index, (id, entry)) in entries.iter().enumerate() {
            let owner = index + 1;
            self.world.ledger.set_owner(owner, owner);
            let on_drive = match (nodes.get(id), drive.gone.get(id)) {
                (Some(node), _) => {
                    self.world.drive.set_owner(*node, owner);
                    OnDrive::At(drive_at(*node, self.drive_items[node - 1]))
                }
                (None, Some(Gone::Deleted)) => OnDrive::Deleted,
                (None, Some(Gone::AccessLost)) => OnDrive::AccessLost,
                (None, None) => OnDrive::Unknown,
            };
            let same_kind = match &on_drive {
                OnDrive::At(at) => drive_kind(&at.content) == entry.kind(),
                _ => true,
            };
            self.world.entities.push(Entity {
                kind: entry.kind(),
                record: Some(Recorded {
                    node: owner,
                    id: (*id).clone(),
                    version: ExpectedVersion::Exact(entry.version),
                    file_id: entry.file_id.clone(),
                    digest: entry.digest,
                    missing: entry.missing_since_one_way,
                    coming: match (entry.restoring, &entry.arriving) {
                        (true, _) => Coming::WithFolder,
                        (false, Some(_)) => Coming::Placing,
                        (false, None) => Coming::No,
                    },
                    backups_purged: entry.backups_purged,
                    origin: entry.origin,
                }),
                pc: None,
                drive: on_drive,
                state: if same_kind {
                    State::Pending
                } else {
                    State::Held(HoldReason::KindChanged)
                },
            });
        }
    }

    /// 台帳の項目に当たる PC の項目を探す。親が先。**相対パスを先に見て**、無いときだけファイル ID で探す。
    fn match_pc_with_ledger(&mut self, entries: &[(&DriveId, &'a LedgerEntry)]) {
        for (index, (_, entry)) in entries.iter().enumerate() {
            let owner = index + 1;
            let parent = self.world.ledger.owner(self.world.ledger.parent(owner));
            // 親が PC で動いていたら、動いた先の中を見る。
            let expected = self.world.entities[parent]
                .pc
                .as_ref()
                .and_then(|pc| self.world.pc.child(pc.node, entry.path.name()));
            match expected {
                Some(node) => self.match_same_path(owner, node, entry),
                None => self.match_moved(owner, entry.file_id.as_ref(), entry.kind()),
            }
        }
    }

    fn match_same_path(&mut self, owner: usize, node: usize, entry: &LedgerEntry) {
        let holder = self.world.pc.owner(node);
        if holder != UNOWNED {
            // 別の項目が、動いた先としてここにいる。
            self.hold_both(owner, holder);
            return;
        }
        let item = self.pc_items[node - 1];
        self.take(owner, node);
        if pc_kind(&item.content) != Some(entry.kind()) {
            self.world.entities[owner].state = State::Held(HoldReason::KindChanged);
            return;
        }
        // ファイル ID が変わっただけなら、置き換えて保存された同じファイル。台帳の別のファイルの ID なら、
        // 改名で別のファイルがここへ来たのかもしれないので、本人に聞く。
        match self.ledger_owner.get(&item.file_id) {
            // まだ置いていなかったものは、台帳に無いのと同じに扱う（[`Self::ask_if_not_arrived`]）。
            _ if self.never_arrived(owner) => {}
            Some(other) if entry.file_id.as_ref() != Some(&item.file_id) => {
                self.hold_both(owner, *other);
            }
            _ => {}
        }
    }

    fn match_moved(&mut self, owner: usize, file_id: Option<&FileId>, kind: ItemKind) {
        let Some(file_id) = file_id else {
            return;
        };
        let node = match self.by_file_id.get(file_id) {
            Some(Some(node)) => *node,
            Some(None) => return self.hold_as_link(owner),
            None => return,
        };
        if pc_kind(&self.pc_items[node - 1].content) != Some(kind) {
            return;
        }
        match self.world.pc.owner(node) {
            UNOWNED => self.take(owner, node),
            holder => self.hold_both(owner, holder),
        }
    }

    /// 権限を失ったものと、改名や作り直しが重なったとき。
    fn untangle_lost_files(&mut self) {
        for index in 1..self.world.entities.len() {
            let entity = &self.world.entities[index];
            let Some(record) = entity.record.as_ref() else {
                continue;
            };
            // 台帳のファイル ID が別の項目のものになった後（[`Ledger`] の `put`）。ここにあるのは、本人が置き直したものかも
            // しれない。
            if record.file_id.is_none()
                && !self.arriving.contains_key(&index)
                && matches!(entity.drive, OnDrive::AccessLost)
                && entity.pc.is_some()
                && entity.state == State::Pending
            {
                self.world.entities[index].state =
                    State::Held(HoldReason::AccessLostWithUnsentEdit);
                continue;
            }
            let original = record
                .file_id
                .as_ref()
                .and_then(|id| self.by_file_id.get(id))
                .copied()
                .flatten();
            let (true, Some(node)) = (matches!(entity.drive, OnDrive::AccessLost), original) else {
                continue;
            };
            if entity.pc.as_ref().is_some_and(|pc| pc.node != node) {
                // 元のファイルが別の場所に残っている。どれが元のもので、どれが本人の新しい編集かを決められない。
                if entity.state == State::Pending {
                    self.world.entities[index].state =
                        State::Held(HoldReason::AccessLostWithUnsentEdit);
                }
                continue;
            }
            let content = self.pc_items[node - 1].content;
            let unchanged = record.digest.is_some_and(|d| content == PcContent::File(d));
            let holder = self.world.pc.owner(node);
            let from_file = self
                .world
                .entities
                .get(holder)
                .is_some_and(|h| h.kind == ItemKind::File);
            if entity.pc.is_none() && unchanged && from_file {
                // 改名で、台帳の別のファイルの場所へ来ている。中身は送ったものと同じなので、聞かずに消せる。
                self.world.entities[holder].pc = None;
                self.world.entities[index].state = State::Pending;
                self.take(index, node);
                self.release_from_place_of(index);
                // もともとここにあったものは、改名で動いたか、PC で消えている。
                self.world.entities[holder].state = State::Pending;
                let file_id = self.world.entities[holder]
                    .record
                    .as_ref()
                    .and_then(|r| r.file_id.clone());
                self.match_moved(holder, file_id.as_ref(), ItemKind::File);
            }
        }
    }

    /// 権限を失った（かもしれない）ファイルが台帳の場所に無いのに、同じ内容のものが別の場所にあれば、動かされたそれかも
    /// しれない。置いた直後やファイル ID を書き直した直後に止まると、ファイル ID では追えない。消しも送りもせず、本人に
    /// 知らせる。
    fn find_strayed_files(&mut self) {
        let mut waiting = Vec::new();
        for (owner, entity) in self.world.entities.iter().enumerate() {
            let reason = match entity.drive {
                OnDrive::AccessLost => HoldReason::AccessLostWithUnsentEdit,
                OnDrive::Unknown => HoldReason::DriveStateUnknown,
                _ => continue,
            };
            let here = entity.pc.as_ref().map(|pc| pc.content);
            let agreed = entity.record.as_ref().and_then(|r| r.digest);
            let arriving = self.arriving.get(&owner).and_then(|a| a.digest);
            for digest in [agreed, arriving].into_iter().flatten() {
                if here != Some(PcContent::File(digest)) {
                    waiting.push((owner, digest, reason));
                }
            }
        }
        if waiting.is_empty() {
            return;
        }
        let mut places: HashMap<Digest, Vec<usize>> = HashMap::new();
        for (index, item) in self.pc_items.iter().enumerate() {
            if let PcContent::File(digest) = item.content {
                places.entry(digest).or_default().push(index + 1);
            }
        }
        for (owner, digest, reason) in waiting {
            let mut found = false;
            for node in places.get(&digest).into_iter().flatten() {
                let holder = self.world.pc.owner(*node);
                if holder == UNOWNED {
                    found = true;
                } else if self.would_send(holder, digest) {
                    // 台帳の別のファイルの場所へ動かされている。その更新として送らない。
                    found = true;
                    self.world.entities[holder].state = State::Held(reason);
                }
            }
            if found {
                self.strayed.insert(digest, reason);
                self.world.entities[owner].state = State::Held(reason);
            }
        }
    }

    /// 台帳の項目 `index` の場所にあるこの内容が、本人の編集として送られうるか（最後に一致した内容でも、Drive の今の
    /// 内容でもない）。
    fn would_send(&self, index: usize, digest: Digest) -> bool {
        let entity = &self.world.entities[index];
        let agreed = entity.record.as_ref().and_then(|r| r.digest);
        let on_drive = entity.drive_at().map(|at| at.content);
        agreed != Some(digest)
            && !matches!(on_drive, Some(DriveContent::File { digest: d, .. }) if d == digest)
    }

    /// 権限を失って消す `index` の元の場所へ、改名で来ていたもの。場所が空くので、もう聞かなくてよい。
    fn release_from_place_of(&mut self, index: usize) {
        let tree = &self.world.ledger;
        let (parent, name) = (tree.owner(tree.parent(index)), tree.name(index));
        let there = self.world.entities[parent].pc.as_ref();
        let Some(node) = there.and_then(|pc| self.world.pc.child(pc.node, name)) else {
            return;
        };
        if let Some(entity) = self.world.entities.get_mut(self.world.pc.owner(node)) {
            if entity.state == State::Held(HoldReason::AnotherFileInItsPlace) {
                entity.state = State::Pending;
            }
        }
    }

    /// 本人に聞いている項目のファイル ID を持つか。答えが出るまで、新しいファイルとしても競合としても送らない。
    fn asked(&self, node: usize) -> Option<State> {
        let item = self.pc_items[node - 1];
        if let PcContent::File(digest) = item.content {
            if let Some(reason) = self.strayed.get(&digest) {
                return Some(State::Held(*reason));
            }
        }
        let owner = self.ledger_owner.get(&item.file_id)?;
        if matches!(self.world.entities[*owner].drive, OnDrive::Unknown) {
            return Some(State::Held(HoldReason::DriveStateUnknown));
        }
        match self.world.entities[*owner].state {
            held @ State::Held(HoldReason::AccessLostWithUnsentEdit | HoldReason::Link) => {
                Some(held)
            }
            State::Held(HoldReason::AnotherFileInItsPlace | HoldReason::KindChanged) => {
                Some(State::Held(HoldReason::AnotherFileInItsPlace))
            }
            _ => None,
        }
    }

    fn hold_both(&mut self, a: usize, b: usize) {
        for index in [a, b] {
            self.world.entities[index].state = State::Held(HoldReason::AnotherFileInItsPlace);
        }
    }

    fn take(&mut self, owner: usize, node: usize) {
        let item = self.pc_items[node - 1];
        self.world.pc.set_owner(node, owner);
        let entity = &mut self.world.entities[owner];
        entity.pc = Some(on_pc(node, item));
        // 置いた直後に止まっていたら、置いた内容が最後に一致した内容になる。
        if let (Some(record), Some(arriving)) = (&mut entity.record, self.arriving.get(&owner)) {
            let here = match item.content {
                PcContent::File(digest) => Some(digest),
                _ => None,
            };
            if here.is_some() && here == arriving.digest {
                record.digest = here;
            } else if arriving.first {
                // まだ置いていなかった。前に一致した内容は無いので、PC にあるのは本人の別の内容。
                record.digest = None;
            }
        }
        if self.changed_while_replacing(owner, item.content) {
            // 権限を失っていれば、送っていない編集として残す（前の版の退避は消す）。
            let lost = matches!(self.world.entities[owner].drive, OnDrive::AccessLost);
            self.world.entities[owner].state = State::Held(if lost {
                HoldReason::AccessLostWithUnsentEdit
            } else {
                HoldReason::ChangedWhileReplacing
            });
        }
        if self.is_hard_link(node) {
            self.hold_as_link(owner);
        }
    }

    /// Drive の項目を上から見て、同じ場所にある PC の項目と組にする。
    fn pair_drive_with_pc(&mut self, entries: &[(&DriveId, &'a LedgerEntry)]) {
        let mut found: HashSet<usize> = HashSet::new();
        let mut depth = 0;
        for node in 1..self.world.drive.len() {
            let item = self.drive_items[node - 1];
            if item.path.depth() > depth {
                depth = item.path.depth();
                self.match_inside(&mut found, entries);
            }
            let parent = self.world.drive.owner(self.world.drive.parent(node));
            let pc_node = self.world.entities[parent]
                .pc
                .as_ref()
                .and_then(|pc| self.world.pc.child(pc.node, item.path.name()));
            let kind = drive_kind(&item.content);
            let same_kind =
                pc_node.filter(|n| pc_kind(&self.pc_items[n - 1].content) == Some(kind));
            let owner = self.world.drive.owner(node);
            if owner != UNOWNED {
                if self.adopt_put_back(owner, same_kind) && kind == ItemKind::Folder {
                    found.insert(owner);
                }
                self.ask_if_not_arrived(owner);
                continue;
            }
            if self.adopt_remade_folder(node, same_kind.filter(|_| kind == ItemKind::Folder)) {
                continue;
            }
            let index = self.world.entities.len();
            self.world.drive.set_owner(node, index);
            self.world.entities.push(Entity {
                kind,
                record: None,
                pc: None,
                drive: OnDrive::At(drive_at(node, item)),
                state: State::Pending,
            });
            if let Some(pc_node) = same_kind.filter(|n| self.world.pc.owner(*n) == UNOWNED) {
                self.take(index, pc_node);
                if let Some(state) = self.asked(pc_node) {
                    self.world.entities[index].state = state;
                }
            }
        }
        self.match_inside(&mut found, entries);
    }

    /// PC に置き直されていたと分かったフォルダ（`found`）の中を、相対パスで対応付け直す。
    fn match_inside(
        &mut self,
        found: &mut HashSet<usize>,
        entries: &[(&DriveId, &'a LedgerEntry)],
    ) {
        if found.is_empty() {
            return;
        }
        for (index, (_, entry)) in entries.iter().enumerate() {
            let owner = index + 1;
            let parent = self.world.ledger.owner(self.world.ledger.parent(owner));
            let entity = &self.world.entities[owner];
            if !found.contains(&parent) || entity.pc.is_some() || entity.state != State::Pending {
                continue;
            }
            let folder = self.world.entities[parent].pc.as_ref();
            let node = folder.and_then(|pc| self.world.pc.child(pc.node, entry.path.name()));
            if let Some(node) = node {
                self.match_same_path(owner, node, entry);
                found.insert(owner);
            }
        }
        found.clear();
    }

    /// 置き始めたところで止まり、PC にあるのが、置く前の内容でも置く内容でもないか。Drive の今の内容と同じなら、
    /// どちらを残すかを聞くまでもない。
    fn changed_while_replacing(&self, owner: usize, content: PcContent) -> bool {
        let (Some(arriving), PcContent::File(here)) = (self.arriving.get(&owner), content) else {
            return false;
        };
        let known = [arriving.digest, arriving.replaced].contains(&Some(here));
        match &self.world.entities[owner].drive {
            OnDrive::At(at) => {
                matches!(at.content, DriveContent::File { digest, .. } if !known && digest != here)
            }
            // Drive で消えているか権限を失っていても、PC のものを消す前に聞く。
            OnDrive::Deleted | OnDrive::AccessLost => !known,
            _ => false,
        }
    }

    /// 初めて置き始めたところで止まり、PC にあるのは本人の別のファイルか。
    fn never_arrived(&self, owner: usize) -> bool {
        let record = self.world.entities[owner].record.as_ref();
        self.arriving
            .get(&owner)
            .is_some_and(|a| a.first && a.digest.is_some())
            && record.is_some_and(|r| r.digest.is_none())
    }

    fn ask_if_not_arrived(&mut self, owner: usize) {
        let node = self.world.entities[owner].pc.as_ref().map(|pc| pc.node);
        if let Some(node) = node.filter(|_| self.never_arrived(owner)) {
            if let Some(state) = self.asked(node) {
                self.world.entities[owner].state = state;
            }
        }
    }

    /// PC に無いと思ったものが、Drive の今の場所に同じ内容で置いてあれば、それとみなす（PC に置いた直後に止まり、
    /// 台帳に書けなかったとき）。
    fn adopt_put_back(&mut self, owner: usize, pc_node: Option<usize>) -> bool {
        let entity = &self.world.entities[owner];
        let Some(node) = pc_node.filter(|n| self.world.pc.owner(*n) == UNOWNED) else {
            return false;
        };
        if entity.pc.is_some() || entity.state != State::Pending {
            return false;
        }
        let same = match (
            self.pc_items[node - 1].content,
            entity.drive_at().map(|at| at.content),
        ) {
            (PcContent::Folder, _) => true,
            (PcContent::File(here), Some(DriveContent::File { digest, .. })) => here == digest,
            _ => false,
        };
        if same {
            self.take(owner, node);
        }
        same
    }

    /// Drive で消えたフォルダと同じ場所に、新しいフォルダができていれば、作り直されたものとみなす。
    fn adopt_remade_folder(&mut self, node: usize, pc_node: Option<usize>) -> bool {
        let owner = pc_node.map_or(UNOWNED, |n| self.world.pc.owner(n));
        if owner == UNOWNED {
            return false;
        }
        let entity = &mut self.world.entities[owner];
        if entity.state != State::Pending || !matches!(entity.drive, OnDrive::Deleted) {
            return false;
        }
        entity.drive = OnDrive::At(drive_at(node, self.drive_items[node - 1]));
        self.world.drive.set_owner(node, owner);
        true
    }

    /// 残った PC の項目は、PC で新しくできたもの。
    fn add_rest_of_pc(&mut self) {
        for node in 1..self.world.pc.len() {
            if self.world.pc.owner(node) != UNOWNED {
                continue;
            }
            let item = self.pc_items[node - 1];
            let state = self.asked(node).unwrap_or(State::Pending);
            let index = self.world.entities.len();
            self.world.entities.push(Entity {
                kind: pc_kind(&item.content).unwrap_or(ItemKind::File),
                record: None,
                pc: None,
                drive: OnDrive::Never,
                state,
            });
            self.take(index, node);
        }
    }
}

fn root_entity(listing: &DriveListing, file_id: &FileId) -> Entity {
    let drive = DriveAt {
        node: ROOT,
        id: Some(listing.root_id.clone()),
        version: ExpectedVersion::Exact(crate::input::Version(0)),
        access: listing.root_access,
        content: DriveContent::Folder,
    };
    let pc = OnPc {
        node: ROOT,
        file_id: Some(file_id.clone()),
        content: PcContent::Folder,
    };
    Entity {
        kind: ItemKind::Folder,
        record: None,
        pc: Some(pc),
        drive: OnDrive::At(drive),
        state: State::Settled,
    }
}

fn on_pc(node: usize, item: &PcItem) -> OnPc {
    OnPc {
        node,
        file_id: Some(item.file_id.clone()),
        content: item.content,
    }
}

fn drive_at(node: usize, item: &DriveItem) -> DriveAt {
    DriveAt {
        node,
        id: Some(item.id.clone()),
        version: ExpectedVersion::Exact(item.version),
        access: item.access,
        content: item.content,
    }
}

/// リンクは `None`（どちらの種類とも一致しない）。
fn pc_kind(content: &PcContent) -> Option<ItemKind> {
    match content {
        PcContent::Folder => Some(ItemKind::Folder),
        PcContent::File(_) | PcContent::Changing | PcContent::Unreadable => Some(ItemKind::File),
        PcContent::Link => None,
    }
}

fn drive_kind(content: &DriveContent) -> ItemKind {
    match content {
        DriveContent::Folder => ItemKind::Folder,
        DriveContent::File { .. } | DriveContent::Collaborative => ItemKind::File,
    }
}
