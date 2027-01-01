//! でたらめな操作の列で、いつも成り立つべきことを試す。
//!
//! 件数は `PROPTEST_CASES` で増やせる（既定は 1 つのテストにつき 2000 件）。

#![allow(clippy::unwrap_used)] // 見つけたい食い違いは、その場で落とす。

mod common;

use std::collections::BTreeSet;

use common::{Returned, World, NO_LIMIT};
use desktop_sync::{
    decide, Access, Action, DeletionLimits, Digest, DriveContent, DriveSnapshot, Input, Ledger,
    LedgerSource, Mode, PcContent, PcSnapshot,
};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

/// 名前がよくぶつかるように、少ない種類から選ぶ。
const NAMES: [&str; 10] = [
    ".DS_Store",
    "a",
    "b",
    "A",
    "c.txt",
    "d",
    "a.txt",
    "~$c.txt",
    "x.tmp",
    "q?",
];

/// 本人やほかの人の操作。数はその時点の一覧から選ぶための番号。できない操作は飛ばす。
#[derive(Debug, Clone)]
enum Op {
    PcNew(usize, usize),
    PcEdit(usize),
    PcSaveByReplacing(usize),
    PcMkdir(usize, usize),
    PcDelete(usize),
    PcMove(usize, usize, usize),
    PcSwap(usize, usize),
    /// フォルダを別の名前にして、同じ名前の空のフォルダを作る。
    PcReplaceFolder(usize, usize),
    PcHardLink(usize, usize, usize),
    PcBusy(usize),
    DriveNew(usize, usize),
    DriveEdit(usize),
    DriveMkdir(usize, usize),
    DriveNote(usize, usize),
    DriveDelete(usize),
    DriveTrashAndRestore(usize),
    DriveMove(usize, usize, usize),
    DriveSwap(usize, usize),
    DriveReplaceFolder(usize, usize),
    DriveViewOnly(usize),
    DriveCoEdit(usize),
    DriveLoseAccess(usize),
    /// これだけの権限を失う（フォルダなら、中のものは見えたまま）。
    DriveLoseOnly(usize),
    DriveRegainAccess(usize),
    /// PC の内容と同じものを、Drive の同じパスに置く。
    SameOnBoth(usize),
    /// PC と Drive で同じ改名をする。
    MoveOnBoth(usize, usize, usize),
    SwitchMode,
    /// 同期の途中で止まる（続きは、ほかの操作の後になる）。
    StopPartway(usize, bool),
}

fn op() -> impl Strategy<Value = Op> {
    let n = || 0..64usize;
    prop_oneof![
        5 => (n(), n()).prop_map(|(a, b)| Op::PcNew(a, b)),
        4 => n().prop_map(Op::PcEdit),
        2 => n().prop_map(Op::PcSaveByReplacing),
        4 => (n(), n()).prop_map(|(a, b)| Op::PcMkdir(a, b)),
        3 => n().prop_map(Op::PcDelete),
        5 => (n(), n(), n()).prop_map(|(a, b, c)| Op::PcMove(a, b, c)),
        1 => (n(), n()).prop_map(|(a, b)| Op::PcSwap(a, b)),
        1 => (n(), n()).prop_map(|(a, b)| Op::PcReplaceFolder(a, b)),
        1 => (n(), n(), n()).prop_map(|(a, b, c)| Op::PcHardLink(a, b, c)),
        1 => n().prop_map(Op::PcBusy),
        5 => (n(), n()).prop_map(|(a, b)| Op::DriveNew(a, b)),
        4 => n().prop_map(Op::DriveEdit),
        4 => (n(), n()).prop_map(|(a, b)| Op::DriveMkdir(a, b)),
        1 => (n(), n()).prop_map(|(a, b)| Op::DriveNote(a, b)),
        3 => n().prop_map(Op::DriveDelete),
        1 => n().prop_map(Op::DriveTrashAndRestore),
        5 => (n(), n(), n()).prop_map(|(a, b, c)| Op::DriveMove(a, b, c)),
        1 => (n(), n()).prop_map(|(a, b)| Op::DriveSwap(a, b)),
        1 => (n(), n()).prop_map(|(a, b)| Op::DriveReplaceFolder(a, b)),
        1 => n().prop_map(Op::DriveViewOnly),
        1 => n().prop_map(Op::DriveCoEdit),
        1 => n().prop_map(Op::DriveLoseAccess),
        1 => n().prop_map(Op::DriveLoseOnly),
        1 => n().prop_map(Op::DriveRegainAccess),
        2 => n().prop_map(Op::SameOnBoth),
        2 => (n(), n(), n()).prop_map(|(a, b, c)| Op::MoveOnBoth(a, b, c)),
        1 => Just(Op::SwitchMode),
        2 => (n(), any::<bool>()).prop_map(|(a, b)| Op::StopPartway(a, b)),
    ]
}

/// 操作をいくつかして同期する、の繰り返し。最後の組は同期せずに残す。
fn rounds() -> impl Strategy<Value = Vec<Vec<Op>>> {
    prop::collection::vec(prop::collection::vec(op(), 0..10), 1..5)
}

fn pick<T: Clone>(items: &[T], n: usize) -> Option<T> {
    (!items.is_empty()).then(|| items[n % items.len()].clone())
}

fn join(folder: &str, name: usize) -> String {
    let name = NAMES[name % NAMES.len()];
    if folder.is_empty() {
        name.into()
    } else {
        format!("{folder}/{name}")
    }
}

/// 根を含む、作ったり動かしたりする先のフォルダ。
fn folder(mut folders: Vec<String>, n: usize) -> String {
    folders.push(String::new());
    pick(&folders, n).unwrap()
}

impl World {
    fn pc_paths(&self, wanted: impl Fn(PcContent) -> bool) -> Vec<String> {
        self.pc
            .iter()
            .filter(|(_, n)| wanted(n.content))
            .map(|(p, _)| p.clone())
            .collect()
    }

    fn pc_folder(&self, n: usize) -> String {
        folder(self.pc_paths(|c| c == PcContent::Folder), n)
    }

    fn pc_file(&self, n: usize) -> Option<String> {
        pick(&self.pc_paths(|c| matches!(c, PcContent::File(_))), n)
    }

    fn drive_paths(&self, wanted: impl Fn(DriveContent) -> bool) -> Vec<String> {
        let visible = self
            .drive
            .values()
            .filter(|n| !n.hidden && wanted(n.content));
        let mut paths: Vec<_> = visible.map(|n| n.path.clone()).collect();
        paths.sort();
        paths
    }

    fn drive_folder(&self, n: usize) -> String {
        folder(self.drive_paths(|c| c == DriveContent::Folder), n)
    }

    fn drive_file(&self, n: usize) -> Option<String> {
        pick(
            &self.drive_paths(|c| matches!(c, DriveContent::File { .. })),
            n,
        )
    }

    fn can_move(from: &str, to: &str) -> bool {
        !format!("{to}/").starts_with(&format!("{from}/"))
    }

    fn act(&mut self, op: &Op) {
        self.try_act(op);
    }

    #[allow(clippy::too_many_lines)] // 操作ごとの短い分岐が並ぶだけ。
    fn try_act(&mut self, op: &Op) -> Option<()> {
        match *op {
            Op::PcNew(at, name) => {
                let p = join(&self.pc_folder(at), name);
                self.pc_free(&p, None).then(|| self.pc_write(&p))?;
            }
            Op::PcEdit(n) => {
                let p = self.pc_file(n)?;
                self.pc_write(&p);
            }
            Op::PcSaveByReplacing(n) => {
                let p = self.pc_file(n)?;
                self.pc_save_by_replacing(&p);
            }
            Op::PcMkdir(at, name) => {
                let p = join(&self.pc_folder(at), name);
                self.pc_free(&p, None).then(|| self.pc_mkdir(&p))?;
            }
            Op::PcDelete(n) => {
                let p = pick(&self.pc_paths(|_| true), n)?;
                self.pc_delete(&p);
            }
            Op::PcMove(n, at, name) => {
                let from = pick(&self.pc_paths(|_| true), n)?;
                let to = join(&self.pc_folder(at), name);
                let free = self.pc_free(&to, Some(&from)) && Self::can_move(&from, &to);
                free.then(|| self.pc_move(&from, &to))?;
            }
            Op::PcSwap(a, b) => {
                let (a, b) = (self.pc_file(a)?, self.pc_file(b)?);
                let (x, y) = (self.pc[&a].clone(), self.pc[&b].clone());
                // 管理用のファイルの名前になったものは、本人の内容として数えない。
                for (p, node) in [(&a, &y), (&b, &x)] {
                    if let (true, PcContent::File(d)) = (p.ends_with(".DS_Store"), node.content) {
                        self.written_on_pc.remove(&d);
                    }
                }
                for node in [&x, &y] {
                    self.placed.remove(&node.file_id);
                }
                self.pc.insert(a, y);
                self.pc.insert(b, x);
            }
            Op::PcReplaceFolder(n, name) => {
                let from = pick(&self.pc_paths(|c| c == PcContent::Folder), n)?;
                let to = join(from.rsplit_once('/').map_or("", |(p, _)| p), name);
                self.pc_free(&to, None).then(|| {
                    self.pc_move(&from, &to);
                    self.pc_mkdir(&from);
                })?;
            }
            Op::PcHardLink(n, at, name) => {
                let from = self.pc_file(n)?;
                let to = join(&self.pc_folder(at), name);
                // 管理用のファイルの名前へは作らない（本人の内容なのに、消えてよいものに見えてしまう）。
                if to.ends_with(".DS_Store") {
                    return None;
                }
                let node = self.pc[&from].clone();
                let file_id = node.file_id;
                self.pc_free(&to, None).then(|| self.pc.insert(to, node))?;
                // 本人が別の場所に写したものは、権限を失っても回収できない（§5.4）。
                self.own_copies.insert(file_id);
            }
            Op::PcBusy(n) => {
                let p = self.pc_file(n)?;
                let digest = self.pc_digest(&p)?;
                self.written_on_pc.remove(&digest);
                self.pc.get_mut(&p)?.content = PcContent::Changing;
            }
            Op::DriveNew(at, name) => {
                let p = join(&self.drive_folder(at), name);
                self.drive_free(&p).then(|| self.drive_write(&p))?;
            }
            Op::DriveEdit(n) => {
                let p = self.drive_file(n)?;
                self.drive_write(&p);
            }
            Op::DriveMkdir(at, name) => {
                let p = join(&self.drive_folder(at), name);
                self.drive_free(&p).then(|| self.drive_mkdir(&p))?;
            }
            Op::DriveNote(at, name) => {
                let p = join(&self.drive_folder(at), name);
                self.drive_free(&p).then(|| self.drive_note(&p))?;
            }
            Op::DriveDelete(n) => {
                let p = pick(&self.drive_paths(|_| true), n)?;
                self.drive_delete(&p);
            }
            Op::DriveTrashAndRestore(n) => {
                let p = pick(&self.drive_paths(|_| true), n)?;
                self.drive_trash_and_restore(&p);
            }
            Op::DriveMove(n, at, name) => {
                let from = pick(&self.drive_paths(|_| true), n)?;
                let to = join(&self.drive_folder(at), name);
                let free = self.drive_free(&to) && Self::can_move(&from, &to);
                free.then(|| self.drive_move(&from, &to))?;
            }
            Op::DriveSwap(a, b) => {
                let (a, b) = (self.drive_file(a)?, self.drive_file(b)?);
                let (x, y) = (self.drive_id(&a)?, self.drive_id(&b)?);
                self.drive.get_mut(&x)?.path = b;
                self.drive.get_mut(&y)?.path = a;
            }
            Op::DriveReplaceFolder(n, name) => {
                let from = pick(&self.drive_paths(|c| c == DriveContent::Folder), n)?;
                let to = join(from.rsplit_once('/').map_or("", |(p, _)| p), name);
                self.drive_free(&to).then(|| {
                    self.drive_move(&from, &to);
                    self.drive_free(&from).then(|| self.drive_mkdir(&from))
                })?;
            }
            Op::DriveViewOnly(n) => {
                let p = pick(&self.drive_paths(|_| true), n)?;
                self.drive_at(&p).access = Access::ViewOnly;
            }
            Op::DriveCoEdit(n) => {
                let p = self.drive_file(n)?;
                self.drive_co_edit(&p, n % 2 == 0);
            }
            Op::DriveLoseAccess(n) => {
                let p = pick(&self.drive_paths(|_| true), n)?;
                self.drive_lose_access(&p);
            }
            Op::DriveLoseOnly(n) => {
                let p = pick(&self.drive_paths(|_| true), n)?;
                self.lost_after_plan.extend(self.drive_id(&p));
                self.drive_at(&p).hidden = true;
            }
            Op::DriveRegainAccess(n) => {
                let hidden: Vec<_> = self.drive.iter().filter(|(_, d)| d.hidden).collect();
                let (id, path) = pick(&hidden, n).map(|(id, d)| (id.clone(), d.path.clone()))?;
                // 親が見えないうちは、中のものだけを見せる。
                let taken = self.drive.values().any(|d| d.path == path && !d.hidden);
                (!taken).then(|| self.drive.get_mut(&id).map(|d| d.hidden = false))?;
            }
            Op::SameOnBoth(n) => {
                let p = self.pc_file(n)?;
                let digest = self.pc_digest(&p)?;
                (self.drive_free(&p) || self.drive_digest(&p).is_some())
                    .then(|| self.drive_put(&p, digest))?;
                // 同じ内容を、本人も Drive に置いた。
                self.own_copies.insert(self.pc[&p].file_id);
            }
            Op::MoveOnBoth(n, at, name) => {
                let from = pick(&self.pc_paths(|_| true), n)?;
                let to = join(&self.pc_folder(at), name);
                let free = self.pc_free(&to, None)
                    && self.drive_free(&to)
                    && self.drive_id(&from).is_some()
                    && Self::can_move(&from, &to);
                free.then(|| {
                    self.pc_move(&from, &to);
                    self.drive_move(&from, &to);
                })?;
            }
            Op::StopPartway(stop, unwritten) => self.run_until(stop, unwritten),
            Op::SwitchMode => {
                self.mode = match self.mode {
                    Mode::OneWay => Mode::TwoWay,
                    Mode::TwoWay => Mode::OneWay,
                };
            }
        }
        Some(())
    }

    /// 最後の組の操作までして、同期していない状態を作る。
    fn after(rounds: &[Vec<Op>], mode: Mode) -> Self {
        let mut world = World::new(mode);
        for (n, ops) in rounds.iter().enumerate() {
            if n > 0 {
                world.sync();
            }
            for op in ops {
                world.act(op);
            }
        }
        world
    }

    /// 前に一致した後で、どちらかの側に書かれた内容。
    fn unsynced(&self) -> BTreeSet<Digest> {
        // PC に置いた（置き始めた）内容は、Drive から来たもの。
        let entries = self.ledger.entries().values();
        let synced = entries.flat_map(|e| [e.digest, e.arriving.and_then(|a| a.digest)]);
        let synced: BTreeSet<_> = synced.flatten().collect();
        &self.live() - &synced
    }

    /// 今、どこかのファイルの中身になっている内容（前の版とごみ箱は含まない）。
    fn live(&self) -> BTreeSet<Digest> {
        let user_files = self.pc.iter().filter(|(p, _)| !p.ends_with(".DS_Store"));
        let pc = user_files.filter_map(|(_, n)| match n.content {
            PcContent::File(digest) => Some(digest),
            _ => None,
        });
        let drive = self.drive.values().filter_map(|n| match n.content {
            DriveContent::File { digest, .. } => Some(digest),
            _ => None,
        });
        pc.chain(drive).collect()
    }

    /// 途中で止まる。`unwritten` なら、最後の操作は終わったのに台帳に書けていない。
    fn run_until(&mut self, stop: usize, unwritten: bool) {
        let steps = self.plan().steps;
        let stop = if steps.is_empty() {
            0
        } else {
            stop % (steps.len() + 1)
        };
        let (done, rest) = steps.split_at(stop);
        let mut returned = self.run(done);
        if let Some(step) = rest.first().filter(|_| unwritten) {
            // 置き始めたことだけを書いて止まる場合と、終わった直後に止まる場合。
            if stop % 2 == 0 {
                self.ledger.prepare(&step.action).unwrap();
            } else {
                self.execute(step, stop, &mut returned).unwrap();
            }
        }
    }
}

fn mode() -> impl Strategy<Value = Mode> {
    prop_oneof![1 => Just(Mode::OneWay), 3 => Just(Mode::TwoWay)]
}

/// ふだんは種を決めて回し、CI の結果が日によって変わらないようにする。`PROPTEST_CASES` を渡すと、毎回違う種で回る。
fn config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok());
    ProptestConfig {
        cases: cases.unwrap_or(2000),
        rng_seed: if cases.is_some() {
            RngSeed::Random
        } else {
            RngSeed::Fixed(2026)
        },
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..Default::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// 同期の前にどちらかの側にあった新しい内容は、同期の後も、いずれかのファイルの中身になっている。（条件が全部そろっていることは `run` が、
    /// 実行した後にすることが 0 件になることは `sync` が確かめる。）
    #[test]
    fn written_content_survives_and_second_plan_is_empty(rounds in rounds(), mode in mode()) {
        let mut world = World::after(&rounds, mode);
        let written = world.unsynced();
        world.sync();
        let lost: Vec<_> = written.difference(&world.live()).copied().collect();
        prop_assert!(lost.is_empty(), "消えた: {lost:?}\n{world:#?}");
    }

    /// 中断と再開を挟んだ世界と、挟まない世界が、同じ姿に行き着く。
    #[test]
    fn stopping_anywhere_and_retrying_gives_the_same_result(
        rounds in rounds(),
        mode in mode(),
        stops in prop::collection::vec((0..64usize, any::<bool>()), 1..4),
    ) {
        let mut straight = World::after(&rounds, mode);
        let mut stopped = straight.clone();
        straight.sync();
        for (stop, unwritten) in stops {
            stopped.run_until(stop, unwritten);
        }
        stopped.sync();
        prop_assert_eq!(straight.pc_view(), stopped.pc_view());
        prop_assert_eq!(straight.drive_view(), stopped.drive_view());
    }

    /// 実行の途中で本人やほかの人が触っても、条件が外れて止まるだけで、PC で書いた内容は失われない。
    #[test]
    fn touching_files_while_running_loses_nothing(
        rounds in rounds(),
        mode in mode(),
        meanwhile in prop::collection::vec((0..8usize, op()), 0..12),
    ) {
        let mut world = World::after(&rounds, mode);
        let mut meanwhile = meanwhile.into_iter();
        let mut next = meanwhile.next();
        'plan: while next.is_some() {
            let mut returned = Returned::default();
            let mut touched = false;
            world.lost_after_plan.clear();
            for (number, step) in world.plan().steps.iter().enumerate() {
                if let Some((_, op)) = next.take_if(|(after, _)| *after <= number) {
                    if matches!(op, Op::StopPartway(..) | Op::SwitchMode) {
                        // ここで止まり、判断からやり直す（モードを変えたときも）。
                        if matches!(op, Op::SwitchMode) {
                            world.act(&op);
                        }
                        next = meanwhile.next();
                        continue 'plan;
                    }
                    world.act(&op);
                    touched = true;
                    next = meanwhile.next();
                }
                match world.execute(step, number, &mut returned) {
                    Ok(receipt) => world.ledger.commit(&step.action, &receipt).unwrap(),
                    Err(why) => {
                        prop_assert!(touched, "だれも触っていないのに条件が外れた: {why}");
                        continue 'plan;
                    }
                }
                world.check_nothing_lost(step);
            }
            if let Some((_, op)) = next.take() {
                world.act(&op);
                next = meanwhile.next();
            }
        }
        world.sync();
    }

    /// 一方向の計画は、Drive のものを消さず、PC にも手を付けない（権限を失ったものを除く）。
    #[test]
    fn one_way_never_deletes_on_drive(rounds in rounds()) {
        let mut world = World::after(&rounds, Mode::TwoWay);
        world.mode = Mode::OneWay;
        for step in world.plan().steps {
            let touches = matches!(
                step.action,
                Action::TrashOnDrive { .. } | Action::TrashOnPc { .. } | Action::PlaceOnPc { .. }
                    | Action::ReplaceOnPc { .. } | Action::CreatePcFolder { .. }
                    | Action::CopyOnPc { .. } | Action::MoveOnPc { .. }
            );
            prop_assert!(!touches, "{step:?}");
        }
    }

    /// 一方向の間に PC で消えたものは、双方向にした最初の回も、その後も、Drive から消えない。
    #[test]
    fn deletions_made_while_one_way_never_reach_drive(
        rounds in rounds(),
        deletions in prop::collection::vec(0..64usize, 1..6),
        planned_before_switching in any::<bool>(),
        stop in 0..64usize,
    ) {
        let mut world = World::after(&rounds, Mode::OneWay);
        world.mode = Mode::OneWay;
        world.sync();
        for n in deletions {
            world.act(&Op::PcDelete(n));
        }
        if planned_before_switching {
            world.sync();
        }
        let before = world.drive_view();
        world.mode = Mode::TwoWay;
        world.run_until(stop, true);
        world.sync();
        world.sync();
        let after = world.drive_view();
        // 双方向になって、PC の改名は Drive に届く。ここでは消えていないことだけを件数で見る。
        prop_assert!(after.len() >= before.len(), "{before:?}\n{after:?}");
    }

    /// 一覧や台帳が欠けていれば、することは 1 件も無い。
    #[test]
    fn incomplete_input_plans_nothing(rounds in rounds(), mode in mode()) {
        let world = World::after(&rounds, mode);
        let (pc, drive) = world.snapshots();
        let (PcSnapshot::Listed(pc_list), DriveSnapshot::Listed(drive_list)) = (&pc, &drive) else {
            unreachable!()
        };
        let mut cut_pc = pc_list.clone();
        cut_pc.complete = false;
        cut_pc.items.clear();
        let mut other_root = pc_list.clone();
        other_root.root_id = desktop_sync::FileId("別のドライブ".into());
        let mut cut_drive = drive_list.clone();
        cut_drive.complete = false;
        cut_drive.items.clear();
        let loaded = LedgerSource::Loaded(&world.ledger);
        for (ledger, pc, drive) in [
            (LedgerSource::Missing, &pc, &drive),
            (LedgerSource::Unreadable, &pc, &drive),
            (loaded, &PcSnapshot::FolderMissing, &drive),
            (loaded, &PcSnapshot::Listed(cut_pc), &drive),
            (loaded, &PcSnapshot::Listed(other_root), &drive),
            (loaded, &pc, &DriveSnapshot::FolderMissing),
            (loaded, &pc, &DriveSnapshot::Listed(cut_drive)),
        ] {
            let plan = decide(&Input {
                ledger, pc, drive, mode: world.mode, limits: NO_LIMIT, naming: &common::naming(),
            });
            prop_assert!(plan.halt.is_some() && plan.steps.is_empty());
        }
    }

    /// 台帳を作り直しても（空の台帳から始めても）、何も消えない。
    #[test]
    fn starting_over_with_an_empty_ledger_deletes_nothing(rounds in rounds(), mode in mode()) {
        let mut world = World::after(&rounds, mode);
        world.ledger = Ledger::new(world.ledger.root_id.clone(), world.mode);
        world.backups.clear();
        // 台帳が無ければ、Drive から来た内容かどうかは分からない。
        world.written_on_drive.clear();
        let written = world.live();
        let plan = world.sync();
        let deletes = |a: &Action| matches!(
            a,
            Action::TrashOnDrive { .. } | Action::TrashOnPc { .. } | Action::PurgeFromPc { .. }
        );
        prop_assert!(!plan.steps.iter().any(|s| deletes(&s.action)));
        prop_assert!(written.is_subset(&world.live()));
    }

    /// しきい値を超えて止めるときは、ごみ箱への削除を出さない。超えないときは、しきい値が無いときと同じ。
    #[test]
    fn too_many_deletions_stop_everything(rounds in rounds(), max_count in 0..4usize) {
        let mut world = World::after(&rounds, Mode::TwoWay);
        world.mode = Mode::TwoWay;
        let free = world.plan();
        let trash = |a: &Action| matches!(a, Action::TrashOnDrive { .. } | Action::TrashOnPc { .. });
        let deletions = free.steps.iter().filter(|s| trash(&s.action)).count();
        world.limits = DeletionLimits { max_count, ..NO_LIMIT };
        let plan = world.plan();
        if deletions > max_count {
            prop_assert!(plan.halt.is_some());
            let only_purges = plan.steps.iter().all(|s| matches!(
                s.action, Action::PurgeFromPc { .. } | Action::PurgeBackups { .. }
                    | Action::RecordFileIdInLedger { .. }
            ));
            prop_assert!(only_purges, "{:#?}", plan.steps);
            world.run(&plan.steps);
        } else {
            prop_assert_eq!(plan, free);
        }
    }
}
