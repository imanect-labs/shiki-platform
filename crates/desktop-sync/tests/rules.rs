//! 名前の付いた場面のテスト。前半は docs/shiki-desktop.md §5.3 の表の 8 行。

#![allow(clippy::panic, clippy::unwrap_used)] // 形が違ったら、その場で落とす。

mod common;

use std::collections::BTreeSet;

use common::{held, Returned, World};
use desktop_sync::{
    decide, Access, Action, Attention, DeletionLimits, DriveSnapshot, FileId, Halt, HoldReason,
    Input, Ledger, LedgerSource, Mode, NameProblem, OldDeletionChoice, PcContent, PcSnapshot, Plan,
    RelPath, StepReason,
};

const KEPT: &str = "a（机 の未送信の編集 2026-12-30）.txt";
const COPY: &str = "a（机 の競合 2026-12-30）.txt";

/// 双方向で、両側に `a.txt` がある。
fn synced() -> World {
    let mut world = World::new(Mode::TwoWay);
    world.pc_write("a.txt");
    world.sync();
    world
}

fn reasons(plan: &Plan) -> Vec<StepReason> {
    plan.steps.iter().map(|s| s.reason).collect()
}

fn count(plan: &Plan, wanted: impl Fn(&Action) -> bool) -> usize {
    plan.steps.iter().filter(|s| wanted(&s.action)).count()
}

// ---- §5.3 の表 ----

#[test]
fn row1_changed_on_drive_only_is_applied_to_pc() {
    let mut world = synced();
    let new = world.drive_write("a.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::ChangedOnDrive]);
    assert_eq!(world.pc_digest("a.txt"), Some(new));
}

#[test]
fn row2_changed_on_pc_only_is_sent_with_base_version() {
    let mut world = synced();
    let new = world.pc_write("a.txt");
    let version = world.drive_at("a.txt").version;
    let plan = world.sync();
    let [step] = plan.steps.as_slice() else {
        panic!("{plan:#?}")
    };
    let Action::SendUpdate { onto, source } = &step.action else {
        panic!("{step:#?}")
    };
    assert_eq!(
        onto.target().version(),
        desktop_sync::ExpectedVersion::Exact(desktop_sync::Version(version))
    );
    assert_eq!(
        (source.digest(), step.reason),
        (new, StepReason::ChangedOnPc)
    );
    assert_eq!(world.drive_digest("a.txt"), Some(new));
}

#[test]
fn row3_same_change_on_both_is_only_recorded() {
    let mut world = synced();
    let new = world.pc_write("a.txt");
    world.drive_put("a.txt", new);
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::AlreadySame]);
    world.assert_same_on_both();
}

#[test]
fn row4_different_changes_keep_drive_under_the_name_and_pc_as_a_copy() {
    let mut world = synced();
    let mine = world.pc_write("a.txt");
    let theirs = world.drive_write("a.txt");
    world.sync();
    assert_eq!(world.pc_digest("a.txt"), Some(theirs));
    assert_eq!(world.pc_digest(COPY), Some(mine));
    // コピーは Drive にも送る。
    world.assert_same_on_both();
}

#[test]
fn row5_deleted_on_pc_moves_drive_to_trash() {
    let mut world = synced();
    world.pc_delete("a.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::DeletedOnPc]);
    assert!(world.drive_view().is_empty());
}

#[test]
fn row6_deleted_on_drive_moves_pc_to_trash() {
    let mut world = synced();
    world.drive_delete("a.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::DeletedOnDrive]);
    assert!(world.pc.is_empty());
}

#[test]
fn row7_deleted_on_pc_but_changed_on_drive_comes_back() {
    let mut world = synced();
    world.pc_delete("a.txt");
    let new = world.drive_write("a.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::RestoredOnPc]);
    assert_eq!(world.pc_digest("a.txt"), Some(new));
}

#[test]
fn row8_changed_on_pc_but_deleted_on_drive_asks_and_keeps_the_edit() {
    let mut world = synced();
    let mine = world.pc_write("a.txt");
    world.drive_delete("a.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert_eq!(
        held(&plan),
        [("a.txt", HoldReason::ChangedOnPcButDeletedOnDrive)]
    );
    assert_eq!(plan.held[0].reason.attention(), Attention::Ask);
    assert_eq!(world.pc_digest("a.txt"), Some(mine));
}

// ---- 対応付け ----

#[test]
fn word_style_save_is_an_update_of_the_same_file() {
    let mut world = synced();
    let id = world.drive_id("a.txt");
    let new = world.pc_save_by_replacing("a.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::ChangedOnPc]);
    // Drive の項目は同じまま（共有の設定と版の履歴を引き継ぐ）。
    assert_eq!(
        (world.drive_id("a.txt"), world.drive_digest("a.txt")),
        (id, Some(new))
    );
}

#[test]
fn word_save_seen_halfway_is_not_a_rename_or_deletion() {
    // 元のファイルが一時ファイルの名前に変わり、まだ新しいファイルができていない瞬間。
    let mut world = synced();
    world.pc_move("a.txt", "~WRL0001.tmp");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert_eq!(held(&plan), [("~WRL0001.tmp", HoldReason::Temporary)]);
    assert_eq!(plan.held[0].reason.attention(), Attention::Quiet);
}

#[test]
fn renamed_file_from_the_ledger_never_becomes_a_new_version_of_another() {
    // 共有中の a.txt を消し、非公開の b.txt を a.txt に改名した。
    let mut world = synced();
    world.pc_write("b.txt");
    world.sync();
    let drive = world.drive_view();
    world.pc_delete("a.txt");
    world.pc_move("b.txt", "a.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let asked = HoldReason::AnotherFileInItsPlace;
    assert_eq!(held(&plan), [("a.txt", asked), ("b.txt", asked)]);
    assert_eq!(world.drive_view(), drive);
}

#[test]
fn swapped_names_ask_instead_of_updating() {
    let mut world = synced();
    world.pc_write("b.txt");
    world.sync();
    let drive = world.drive_view();
    world.pc_move("a.txt", "x");
    world.pc_move("b.txt", "a.txt");
    world.pc_move("x", "b.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert!(plan
        .held
        .iter()
        .all(|h| h.reason == HoldReason::AnotherFileInItsPlace));
    assert_eq!((plan.held.len(), world.drive_view()), (2, drive));
}

#[test]
fn a_file_id_belongs_to_only_one_entry_of_the_ledger() {
    // a.txt は Drive で先に変わって保留のまま、PC では置き換えて保存され、元のファイルは b.txt として残っている。
    let mut world = World::new(Mode::OneWay);
    world.pc_write("a.txt");
    world.sync();
    world.drive_write("a.txt");
    world.pc_move("a.txt", "b.txt");
    world.pc_write("a.txt");
    world.sync();
    let id = |world: &World, p: &str| world.ledger.entries()[&world.drive_id(p).unwrap()].clone();
    assert_eq!(id(&world, "a.txt").file_id, None);
    assert!(id(&world, "b.txt").file_id.is_some());

    // 重なった台帳は、食い違っているとみなす。
    let same = id(&world, "b.txt").file_id;
    let a = world.drive_id("a.txt").unwrap();
    let mut entries = world.ledger.entries().clone();
    entries.get_mut(&a).unwrap().file_id = same;
    world.ledger = Ledger::from_entries(FileId("root".into()), Mode::OneWay, entries);
    assert_eq!(world.plan().halt, Some(Halt::LedgerBroken));
}

#[test]
fn files_being_asked_about_remember_a_one_way_deletion() {
    // 一方向で a.txt を消し、b.txt を a.txt に改名した。どちらも、双方向にした後で Drive から消してはいけない。
    let mut world = World::new(Mode::OneWay);
    world.pc_write("a.txt");
    world.pc_write("b.txt");
    world.sync();
    world.pc_delete("a.txt");
    world.pc_move("b.txt", "a.txt");
    world.sync();
    assert!(world
        .ledger
        .entries()
        .values()
        .all(|e| e.missing_since_one_way));
    world.mode = Mode::TwoWay;
    world.sync();
    world.pc_delete("a.txt");
    let plan = world.sync();
    assert_eq!(
        (plan.old_deletions().count(), world.drive_view().len()),
        (2, 2)
    );
}

#[test]
fn names_swapped_on_drive_are_left_alone() {
    let mut world = synced();
    world.pc_write("b.txt");
    world.sync();
    let pc = world.pc_view();
    world.drive_move("a.txt", "x");
    world.drive_move("b.txt", "a.txt");
    world.drive_move("x", "b.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert_eq!(
        held(&plan),
        [
            ("a.txt", HoldReason::NameTaken),
            ("b.txt", HoldReason::NameTaken)
        ]
    );
    assert_eq!(world.pc_view(), pc);
}

#[test]
fn renamed_and_edited_on_pc_keeps_the_same_drive_item() {
    let mut world = synced();
    let id = world.drive_id("a.txt");
    world.pc_move("a.txt", "b.txt");
    let new = world.pc_write("b.txt");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::RenamedOnPc, StepReason::ChangedOnPc]
    );
    assert_eq!(
        (world.drive_id("b.txt"), world.drive_digest("b.txt")),
        (id, Some(new))
    );
}

#[test]
fn folder_rename_is_one_move_whatever_it_contains() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_mkdir("d/e");
    for n in 0..20 {
        world.pc_write(&format!("d/e/{n}.txt"));
    }
    world.sync();
    world.pc_move("d", "資料");
    let edited = world.pc_write("資料/e/3.txt");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::RenamedOnPc, StepReason::ChangedOnPc]
    );
    assert_eq!(world.drive_digest("資料/e/3.txt"), Some(edited));

    world.drive_move("資料", "d");
    assert_eq!(reasons(&world.sync()), [StepReason::RenamedOnDrive]);
    world.assert_same_on_both();
}

#[test]
fn folder_replaced_and_renamed_the_same_way_on_both_keeps_its_contents() {
    // 別のディスクを経由して動かしたなど、フォルダも中のファイルも、ファイル ID が変わっている。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.sync();
    world.drive_move("d", "e");
    world.pc_delete("d");
    world.pc_mkdir("e");
    let mine = world.pc_write("e/a.txt");
    let id = world.drive_id("e/a.txt");
    let plan = world.sync();
    assert_eq!(
        count(&plan, |a| matches!(a, Action::TrashOnDrive { .. })),
        0
    );
    assert_eq!(
        (world.drive_id("e/a.txt"), world.drive_digest("e/a.txt")),
        (id, Some(mine))
    );
}

#[test]
fn renamed_differently_on_both_sides_follows_drive() {
    let mut world = synced();
    world.pc_move("a.txt", "pc.txt");
    world.drive_move("a.txt", "drive.txt");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::RenamedOnDrive]);
    assert!(world.pc_digest("drive.txt").is_some());
}

#[test]
fn uncertain_rename_adds_before_deleting() {
    // 別のディスクを経由した移動など、ファイル ID が変わった改名。
    let mut world = synced();
    let content = world.pc_digest("a.txt").unwrap();
    world.pc_delete("a.txt");
    world.pc_put("b.txt", content);
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::NewOnPc, StepReason::DeletedOnPc]
    );
}

#[test]
fn hard_links_are_left_alone_until_only_one_is_left() {
    let mut world = synced();
    let drive = world.drive_view();
    let node = world.pc["a.txt"].clone();
    world.pc.insert("b.txt".into(), node.clone());
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let link = HoldReason::Link;
    assert_eq!(held(&plan), [("a.txt", link), ("b.txt", link)]);

    // 元の名前が消えても、どれが元のものかは決まらない。削除とはみなさない。
    world.pc_delete("a.txt");
    world.pc.insert("c.txt".into(), node);
    assert_eq!(world.sync().steps, []);
    assert_eq!(world.drive_view(), drive);

    world.pc_delete("c.txt");
    assert_eq!(reasons(&world.sync()), [StepReason::RenamedOnPc]);
    world.assert_same_on_both();
}

#[test]
fn replaced_on_drive_under_the_same_name_makes_room_first() {
    // Drive で a.txt を old.txt に改名し、新しい a.txt を置いた。
    let mut world = synced();
    world.drive_move("a.txt", "old.txt");
    world.drive_write("a.txt");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::RenamedOnDrive, StepReason::NewOnDrive]
    );
    world.assert_same_on_both();
}

#[test]
fn a_new_file_waits_for_the_deletion_of_a_name_differing_only_in_case() {
    let mut world = synced();
    world.pc_delete("a.txt");
    world.pc_write("A.txt");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::DeletedOnPc, StepReason::NewOnPc]
    );
    world.assert_same_on_both();
}

#[test]
fn file_replaced_by_a_folder_asks() {
    let mut world = synced();
    world.pc_delete("a.txt");
    world.pc_mkdir("a.txt");
    world.pc_write("a.txt/b.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let want = [
        ("a.txt", HoldReason::KindChanged),
        ("a.txt/b.txt", HoldReason::ParentHeld),
    ];
    assert_eq!(held(&plan), want);
}

/// `wanted` の操作が終わった直後に止まり、台帳に書けなかったことにする。
fn stop_right_after(world: &mut World, wanted: impl Fn(&Action) -> bool) {
    let steps = world.plan().steps;
    let at = steps.iter().position(|s| wanted(&s.action)).unwrap();
    world.run(&steps[..at]);
    world
        .execute(&steps[at], at, &mut Returned::default())
        .unwrap();
}

#[test]
fn stopping_while_removing_a_remade_folder_does_not_confuse_it_with_the_renamed_one() {
    // 片付けるフォルダを、PC では改名し、元の名前で空のフォルダを作り直していた。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.sync();
    world.pc_move("d", "e");
    world.pc_mkdir("d");
    world.pc_write("e/a.txt");
    let mut lost = world.clone();
    world.drive_delete("d");
    stop_right_after(&mut world, |a| matches!(a, Action::TrashOnPc { .. }));
    assert_eq!(world.sync().held, []);
    world.assert_same_on_both();
    assert_eq!(world.pc.keys().collect::<Vec<_>>(), ["e", "e/a.txt"]);

    // 権限を失ったのなら、どちらも消さず、送り直しもしない。
    lost.drive_lose_access("d");
    let plan = lost.sync();
    let asked = HoldReason::AccessLostWithUnsentEdit;
    assert_eq!(plan.steps, []);
    assert_eq!(
        held(&plan),
        [
            ("d", asked),
            ("e", asked),
            ("e/a.txt", HoldReason::ParentHeld)
        ]
    );
}

#[test]
fn stopping_after_remaking_a_folder_on_drive_continues_with_it() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.sync();
    world.drive_delete("d");
    world.pc_write("d/new.txt");
    stop_right_after(&mut world, |a| {
        matches!(a, Action::CreateDriveFolder { .. })
    });
    assert_eq!(world.sync().held, []);
    world.assert_same_on_both();
    assert_eq!(world.pc.len(), 2);
}

// ---- 競合 ----

#[test]
fn two_pcs_editing_the_same_version_both_survive() {
    // 1 台目が先に送り、2 台目は同じ版から編集していた。
    let mut second = synced();
    let from_first = second.drive_write("a.txt");
    let from_second = second.pc_write("a.txt");
    second.sync();
    let drive = second.drive_view();
    assert_eq!(drive["a.txt"], Some(from_first));
    assert_eq!(drive[COPY], Some(from_second));
}

#[test]
fn copy_gets_a_number_when_the_name_is_taken() {
    let mut world = synced();
    world.pc_write(COPY);
    let mine = world.pc_write("a.txt");
    world.drive_write("a.txt");
    world.sync();
    assert_eq!(
        world.pc_digest("a（机 の競合 2026-12-30 2）.txt"),
        Some(mine)
    );
}

#[test]
fn stopping_after_the_copy_does_not_make_a_second_one() {
    let mut world = synced();
    world.pc_write("a.txt");
    world.drive_write("a.txt");
    let plan = world.plan();
    assert!(matches!(plan.steps[0].action, Action::CopyOnPc { .. }));
    world.run(&plan.steps[..1]);
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::CopyOnPc { .. })), 0);
    assert_eq!(world.pc.len(), 2);
}

#[test]
fn files_shortened_to_the_same_copy_name_share_one_copy() {
    // 長い名前のコピーは短くなって同じ名前になる。同じ内容なら 1 つで足り、途中で止まっても数は変わらない。
    let mut world = World::new(Mode::TwoWay);
    let same = common::digest(1_000);
    for n in 0..3 {
        let name = format!("{}{n}.txt", "長".repeat(80));
        world.pc_put(&name, same);
        world.drive_write(&name);
    }
    let mut stopped = world.clone();
    let copies = |plan: &Plan| count(plan, |a| matches!(a, Action::CopyOnPc { .. }));
    assert_eq!(copies(&world.sync()), 1);
    assert_eq!(world.pc.len(), 4);
    let steps = stopped.plan().steps;
    stopped.run(&steps[..2]);
    assert_eq!(copies(&stopped.sync()), 0);
    assert_eq!(stopped.pc_view(), world.pc_view());
}

#[test]
fn copy_name_left_in_the_ledger_by_the_same_file_is_reused() {
    // 前のコピーが Drive で元の名前に戻され、PC でも動かした直後に止まった。台帳にはコピーの名前が残っている。
    let mut world = World::new(Mode::TwoWay);
    world.pc_write(COPY);
    world.sync();
    world.drive_move(COPY, "a.txt");
    world.drive_write("a.txt");
    world.pc_write(COPY);
    stop_right_after(&mut world, |a| matches!(a, Action::MoveOnPc { .. }));
    let mine = world.pc_digest("a.txt");
    world.sync();
    assert_eq!(world.pc_digest(COPY), mine);
    assert_eq!(world.pc.len(), 2);
}

#[test]
fn original_is_not_replaced_once_its_copy_was_rewritten() {
    let mut world = synced();
    let mine = world.pc_write("a.txt");
    world.drive_write("a.txt");
    let steps = world.plan().steps;
    let replace = steps
        .iter()
        .position(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
    let replace = replace.unwrap();
    world.run(&steps[..replace]);
    // 置き換える直前に、本人がコピーのほうを書き換えた。編集は元の名前にしか残っていない。
    world.pc_write(COPY);
    assert!(world
        .execute(&steps[replace], replace, &mut Returned::default())
        .is_err());
    world.sync();
    assert_eq!(
        world.pc_digest("a（机 の競合 2026-12-30 2）.txt"),
        Some(mine)
    );
}

#[test]
fn co_edited_file_is_never_overwritten_by_pc() {
    let mut world = synced();
    let theirs = world.drive_digest("a.txt");
    let mine = world.pc_write("a.txt");
    world.drive_co_edit("a.txt", true);
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::SendUpdate { .. })), 0);
    assert_eq!(plan.steps[0].reason, StepReason::CoEditing);
    assert_eq!(
        (world.drive_digest("a.txt"), world.drive_digest(COPY)),
        (theirs, Some(mine))
    );
}

#[test]
fn view_only_file_flows_to_pc_only() {
    // フォルダには追加できるが、このファイルは閲覧だけ。
    let mut world = synced();
    world.drive_at("a.txt").access = Access::ViewOnly;
    let theirs = world.drive_digest("a.txt");

    // 編集は別名のコピーとして PC に残り、Drive には送らない。
    let mine = world.pc_write("a.txt");
    let plan = world.sync();
    assert_eq!(plan.steps[0].reason, StepReason::ViewOnly);
    assert_eq!(
        (world.pc_digest("a.txt"), world.pc_digest(KEPT)),
        (theirs, Some(mine))
    );
    assert_eq!(held(&world.plan()), [(KEPT, HoldReason::KeptOnPc)]);
    assert_eq!(world.drive_view().len(), 1);

    // 改名と削除は元に戻す。
    world.pc_move("a.txt", "b.txt");
    assert_eq!(reasons(&world.sync()), [StepReason::ViewOnly]);
    world.pc_delete("a.txt");
    assert_eq!(reasons(&world.sync()), [StepReason::RestoredOnPc]);
    assert_eq!(world.pc_digest("a.txt"), theirs);
}

#[test]
fn edit_of_a_view_only_file_stays_on_pc_even_if_drive_changed_too() {
    // 台帳にあるファイルの両側が変わった場合と、初めての照合で同じ名前の別の内容があった場合。
    for first_time in [false, true] {
        let mut world = if first_time {
            World::new(Mode::TwoWay)
        } else {
            synced()
        };
        let mine = world.pc_write("a.txt");
        let theirs = world.drive_write("a.txt");
        world.drive_at("a.txt").access = Access::ViewOnly;
        let plan = world.sync();
        assert_eq!(count(&plan, |a| matches!(a, Action::SendNew { .. })), 0);
        assert_eq!(held(&plan), [(KEPT, HoldReason::KeptOnPc)]);
        assert_eq!(world.pc_digest(KEPT), Some(mine));
        assert_eq!(world.pc_digest("a.txt"), Some(theirs));
        assert_eq!(world.drive_view().len(), 1);
    }
}

#[test]
fn unsent_copy_is_not_sent_even_if_drive_gets_the_same_name() {
    let mut world = synced();
    world.drive_at("a.txt").access = Access::ViewOnly;
    let mine = world.pc_write("a.txt");
    world.sync();
    // 同じ名前の編集できるファイルが、別の内容でも同じ内容でも、対応付けない。
    for same in [false, true] {
        let mut world = world.clone();
        if same {
            world.drive_put(KEPT, mine);
        } else {
            world.drive_write(KEPT);
        }
        let plan = world.sync();
        assert_eq!(
            (plan.steps.len(), held(&plan)),
            (0, vec![(KEPT, HoldReason::KeptOnPc)])
        );
        assert_eq!(world.pc_digest(KEPT), Some(mine));
    }
}

#[test]
fn restored_on_drive_wins_over_an_old_deletion_on_pc() {
    // PC で消した後、Drive ではごみ箱から戻された。内容も場所も同じで、版だけが進んでいる。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.sync();
    world.pc_delete("d");
    world.drive_trash_and_restore("d");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::RestoredOnPc, StepReason::RestoredOnPc]
    );
    world.assert_same_on_both();
    assert_eq!(world.pc.len(), 2);
}

#[test]
fn folder_renamed_on_drive_comes_back_with_its_contents() {
    // PC でフォルダごと消し、Drive ではそのフォルダが改名されていた。中のファイルの版は進んでいない。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_mkdir("d/e");
    world.pc_write("d/a.txt");
    world.pc_write("d/e/b.txt");
    world.sync();
    world.pc_delete("d");
    world.drive_move("d", "f");
    let mut stopped = world.clone();
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::RestoredOnPc; 4]);
    world.assert_same_on_both();
    assert_eq!(world.pc.len(), 4);
    // フォルダだけ戻したところで止まっても、中のファイルを消された扱いにしない。
    let steps = stopped.plan().steps;
    stopped.run(&steps[..1]);
    stopped.sync();
    assert_eq!(stopped.drive_view(), world.drive_view());
    stopped.assert_same_on_both();
}

#[test]
fn deleted_inside_a_folder_changed_on_drive_comes_back() {
    // フォルダは PC に残したまま、中のファイルとフォルダを消した。Drive ではそのフォルダが改名か、復元されていた。
    for renamed in [true, false] {
        let mut world = World::new(Mode::TwoWay);
        for folder in ["d", "d/e", "d/k"] {
            world.pc_mkdir(folder);
        }
        for file in ["d/a.txt", "d/e/b.txt", "d/k/c.txt", "d/k/kept.txt"] {
            world.pc_write(file);
        }
        world.sync();
        for gone in ["d/a.txt", "d/e", "d/k/c.txt"] {
            world.pc_delete(gone);
        }
        if renamed {
            world.drive_move("d", "f");
        } else {
            // 復元で版が進むのは、フォルダだけの場合もある。
            world.drive_at("d").version += 2;
        }
        let there = world.drive_view();
        let steps = world.plan().steps;
        // どこで止まっても、中のものを「PC で消された」とみなさない。
        for stop in 0..=steps.len() {
            let mut world = world.clone();
            world.run(&steps[..stop]);
            world.sync();
            assert_eq!(world.drive_view(), there, "{stop}: {steps:#?}");
            world.assert_same_on_both();
        }
    }
}

#[test]
fn moved_out_of_a_folder_that_comes_back_is_not_left_marked() {
    // 中のフォルダを外へ動かしてから、元のフォルダを消した。Drive では、元のフォルダが復元されていた。
    let mut world = World::new(Mode::TwoWay);
    for folder in ["d", "d/e", "d/e/k"] {
        world.pc_mkdir(folder);
    }
    world.pc_write("d/e/a.txt");
    world.sync();
    world.pc_move("d/e", "x");
    world.pc_delete("d");
    world.drive_at("d").version += 2;
    world.sync();
    world.assert_same_on_both();
    assert!(world.ledger.entries().values().all(|e| !e.restoring));
    // 戻す途中の印が残っていると、後で消したものが戻ってしまう。
    world.pc_delete("x/a.txt");
    world.sync();
    assert_eq!(world.drive_digest("x/a.txt"), None);
    assert_eq!(world.drive.len(), 3);
}

#[test]
fn deleted_inside_a_folder_renamed_on_pc_is_still_deleted() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.pc_write("d/b.txt");
    world.sync();
    world.pc_move("d", "f");
    world.pc_delete("f/a.txt");
    let steps = world.plan().steps;
    // Drive で動かした直後に止まっても、ほかの人の変更とは取り違えない。
    let mut stopped = world.clone();
    stopped
        .execute(&steps[0], 0, &mut Returned::default())
        .unwrap();
    for mut world in [world, stopped] {
        world.sync();
        assert_eq!(world.drive.len(), 2);
        world.assert_same_on_both();
    }
}

#[test]
fn nothing_goes_into_another_folder_of_the_same_name() {
    // 計画した後で、置き先の親が、同じ名前の別のフォルダに差し替わる。
    type Setup = fn(&mut World);
    let on_drive: [Setup; 3] = [
        |w| {
            w.pc_write("d/new.txt");
        },
        |w| w.pc_mkdir("d/new"),
        |w| w.pc_move("a.txt", "d/a.txt"),
    ];
    let on_pc: [Setup; 4] = [
        |w| {
            w.drive_write("d/new.txt");
        },
        |w| w.drive_mkdir("d/new"),
        |w| w.drive_move("a.txt", "d/a.txt"),
        |w| {
            w.pc_write("d/b.txt");
            w.drive_write("d/b.txt");
        },
    ];
    let cases = on_drive.map(|c| (true, c)).into_iter();
    for (drive_side, change) in cases.chain(on_pc.map(|c| (false, c))) {
        let mut world = synced();
        world.pc_mkdir("d");
        world.pc_write("d/b.txt");
        world.sync();
        change(&mut world);
        let steps = world.plan().steps;
        if drive_side {
            world.drive_move("d", "x");
            world.drive_mkdir("d");
        } else {
            world.pc_move("d", "x");
            world.pc_mkdir("d");
            // コピーの元になるファイルまで、同じパスに同じ内容で置かれていても。
            if let Some(content) = world.pc_digest("x/b.txt") {
                world.pc_put("d/b.txt", content);
            }
        }
        let done = world.execute(&steps[0], 0, &mut Returned::default());
        assert!(
            done.is_err_and(|why| why.contains("親が違う")),
            "{steps:#?}"
        );
    }
}

#[test]
fn nothing_goes_into_a_replaced_sync_folder() {
    // 計画した後で、同期するフォルダそのものが、同じ名前の別のフォルダに差し替わる。
    let mut world = synced();
    world.pc_mkdir("d");
    world.pc_write("d/b.txt");
    world.pc_write("x.txt");
    world.pc_write("gone.txt");
    world.sync();
    world.pc_write("new.txt");
    world.pc_mkdir("new");
    world.pc_move("d/b.txt", "b.txt");
    world.drive_write("theirs.txt");
    world.drive_mkdir("theirs");
    world.drive_move("a.txt", "a2.txt");
    world.pc_write("x.txt");
    world.drive_write("x.txt");
    world.pc_delete("gone.txt");
    let steps = world.plan().steps;
    let mut checked = BTreeSet::new();
    for (number, step) in steps.iter().enumerate() {
        let mut world = world.clone();
        let mut returned = world.run(&steps[..number]);
        match step.action {
            Action::SendNew { .. }
            | Action::CreateDriveFolder { .. }
            | Action::MoveOnDrive { .. } => world.drive_root = "別のフォルダ".into(),
            Action::PlaceOnPc { .. }
            | Action::CreatePcFolder { .. }
            | Action::MoveOnPc { .. }
            | Action::CopyOnPc { .. }
            | Action::TrashOnDrive { .. } => world.pc_root = "別のフォルダ".into(),
            _ => continue,
        }
        let kind = format!("{:?}", step.action);
        checked.insert(kind.split(' ').next().map(String::from));
        let done = world.execute(step, number, &mut returned);
        assert!(done.is_err_and(|why| why.contains("親が違う")), "{step:#?}");
    }
    // 置き先のある 7 種類と、Drive での削除。
    assert_eq!(checked.len(), 8, "{checked:?}");
}

#[test]
fn deletion_is_not_sent_once_the_folder_around_it_changed() {
    type Change = fn(&mut World);
    let changes: [(Change, &str); 3] = [
        // PC でフォルダごと動かし、消したものを戻した。
        (
            |w| {
                w.pc_move("d", "e");
                w.pc_write("e/a.txt");
                w.pc_write("e/s/b.txt");
                if w.pc_free("e/k", None) {
                    w.pc_mkdir("e/k");
                }
            },
            "親が違う",
        ),
        // Drive で、入っているフォルダを改名して、元に戻した。
        (
            |w| {
                w.drive_move("d", "e");
                w.drive_move("e", "d");
            },
            "入っているフォルダが変わった",
        ),
        // 1 つ上のフォルダが、Drive で動いて戻った。
        (
            |w| {
                w.drive_at("d").version += 2;
            },
            "入っているフォルダが変わった",
        ),
    ];
    for (change, why) in changes {
        for gone in ["d/a.txt", "d/k", "d/s/b.txt"] {
            let mut world = World::new(Mode::TwoWay);
            for folder in ["d", "d/k", "d/s"] {
                world.pc_mkdir(folder);
            }
            world.pc_write("d/a.txt");
            world.pc_write("d/s/b.txt");
            world.sync();
            world.pc_delete(gone);
            let steps = world.plan().steps;
            assert!(matches!(steps[0].action, Action::TrashOnDrive { .. }));
            change(&mut world);
            let done = world.execute(&steps[0], 0, &mut Returned::default());
            assert!(done.is_err_and(|e| e.contains(why)), "{gone}: {steps:#?}");
            // 一覧を取り直せば、Drive のものは消えない。
            world.sync();
            world.assert_same_on_both();
            assert_eq!(world.drive.len(), 5);
        }
    }
}

#[test]
fn new_folder_made_by_the_plan_is_named_as_the_parent() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.drive_mkdir("e");
    world.drive_write("e/b.txt");
    world.pc_write("c.txt");
    let steps = world.plan().steps;
    let mut parents = BTreeSet::new();
    for step in &steps {
        parents.insert(match &step.action {
            Action::SendNew { to, .. } | Action::CreateDriveFolder { to, .. } => {
                format!("{:?}", to.parent())
            }
            Action::PlaceOnPc { to, .. } | Action::CreatePcFolder { to, .. } => {
                format!("{:?}", to.parent())
            }
            other => unreachable!("{other:?}"),
        });
    }
    let roots = parents.iter().filter(|p| p.contains("root"));
    assert_eq!(roots.count(), 2, "{parents:?}");
    let by_step = parents.iter().filter(|p| p.starts_with("CreatedByStep"));
    assert_eq!(by_step.count(), 2, "{parents:?}");
    world.sync();
    world.assert_same_on_both();
}

#[test]
fn extension_change_is_held_and_the_rest_goes_on() {
    let mut world = synced();
    world.pc_write("b.txt");
    world.sync();
    world.pc_move("a.txt", "a.md");
    world.pc_move("b.txt", "c.TXT");
    let new = world.pc_write("new.txt");
    let plan = world.sync();
    assert_eq!(held(&plan), [("a.md", HoldReason::ExtensionChanged)]);
    assert_eq!(world.drive_digest("new.txt"), Some(new));
    assert!(world.drive_digest("c.TXT").is_some() && world.drive_digest("a.txt").is_some());
}

#[test]
fn a_third_content_after_an_interrupted_replacement_asks() {
    for placing in [false, true] {
        let mut world = if placing {
            World::new(Mode::TwoWay)
        } else {
            synced()
        };
        world.drive_write("a.txt");
        let steps = world.plan().steps;
        world.ledger.prepare(&steps[0].action).unwrap();
        // 置き換える前に止まり、その間に本人が別の内容を保存した。
        let mine = world.pc_write("a.txt");
        let theirs = world.drive_digest("a.txt");
        let plan = world.sync();
        assert_eq!(plan.steps, []);
        assert_eq!(held(&plan), [("a.txt", HoldReason::ChangedWhileReplacing)]);
        assert_eq!(plan.held[0].reason.attention(), Attention::Ask);
        assert_eq!(
            (world.pc_digest("a.txt"), world.drive_digest("a.txt")),
            (Some(mine), theirs)
        );
        // 本人が Drive の内容にそろえれば、ふつうの同期に戻る。
        world.pc_put("a.txt", theirs.unwrap());
        assert_eq!(world.sync().held, []);
        world.assert_same_on_both();
    }
}

#[test]
fn a_third_content_after_an_interrupted_replacement_survives_losing_access() {
    // 競合で置き換え始めたところで止まり、本人が前に一致した内容に戻し、その後で権限を失った。
    for moved in [false, true] {
        let mut world = synced();
        let agreed = world.pc_digest("a.txt").unwrap();
        world.pc_write("b.txt");
        world.sync();
        world.pc_write("a.txt");
        world.drive_write("a.txt");
        let steps = world.plan().steps;
        let replace = steps
            .iter()
            .position(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
        let replace = replace.unwrap();
        world.run(&steps[..replace]);
        world.ledger.prepare(&steps[replace].action).unwrap();
        world.backups.insert(world.drive_id("a.txt").unwrap());
        world.pc_put("a.txt", agreed);
        world.drive_lose_access("a.txt");
        let mut want = ("a.txt", HoldReason::AccessLostWithUnsentEdit);
        if moved {
            // 台帳の別のファイルの場所へ動かされていれば、どちらなのかを聞く。
            world.pc_delete("b.txt");
            world.pc_move("a.txt", "b.txt");
            want = ("b.txt", HoldReason::AnotherFileInItsPlace);
        }
        let plan = world.sync();
        assert_eq!(count(&plan, |a| matches!(a, Action::PurgeFromPc { .. })), 0);
        assert!(held(&plan).contains(&want));
        assert_eq!(world.pc_digest(want.0), Some(agreed));
        assert!(world.backups.is_empty());
    }
}

#[test]
fn a_third_content_after_stopping_twice_still_asks() {
    // 置き換え始めたところで止まり、本人が同じ内容を保存し直し（ファイル ID が変わる）、Drive では改名された。
    let mut world = synced();
    let agreed = world.pc_digest("a.txt").unwrap();
    world.drive_write("a.txt");
    let steps = world.plan().steps;
    world.ledger.prepare(&steps[0].action).unwrap();
    world.pc_delete("a.txt");
    world.pc_put("a.txt", agreed);
    world.drive_move("a.txt", "b.txt");
    let steps = world.plan().steps;
    let replace = steps
        .iter()
        .position(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
    let replace = replace.unwrap();
    assert!(matches!(
        steps[0].action,
        Action::RecordFileIdInLedger { .. }
    ));
    // やり直しの途中でもう一度止まり、その間に別の内容が保存された。
    for stop in 0..=replace {
        let mut world = world.clone();
        world.run(&steps[..stop]);
        let name = if world.pc_digest("a.txt").is_some() {
            "a.txt"
        } else {
            "b.txt"
        };
        let mine = world.pc_write(name);
        let plan = world.sync();
        assert_eq!(held(&plan), [(name, HoldReason::ChangedWhileReplacing)]);
        assert_eq!(world.pc_digest(name), Some(mine));
        assert_eq!(world.drive.len(), 1);
    }
}

#[test]
fn a_third_content_after_an_interrupted_replacement_is_not_trashed_with_drive() {
    // 競合で置き換え始めたところで止まり、本人が PC を前に一致した内容に戻し、Drive では消された。
    let mut world = synced();
    let agreed = world.pc_digest("a.txt").unwrap();
    world.pc_write("a.txt");
    world.drive_write("a.txt");
    let steps = world.plan().steps;
    let replace = steps
        .iter()
        .position(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
    let replace = replace.unwrap();
    world.run(&steps[..replace]);
    world.ledger.prepare(&steps[replace].action).unwrap();
    world.pc_put("a.txt", agreed);
    world.drive_delete("a.txt");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::TrashOnPc { .. })), 0);
    assert!(held(&plan).contains(&("a.txt", HoldReason::ChangedWhileReplacing)));
    assert_eq!(world.pc_digest("a.txt"), Some(agreed));
}

#[test]
fn placed_file_moved_over_another_is_not_sent_as_its_update_after_losing_access() {
    // 置いた直後に止まり、本人がそれを、同期済みの別のファイルの場所へ動かした。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("shared");
    world.pc_write("shared/b.txt");
    world.sync();
    let before = world.drive_digest("shared/b.txt");
    world.drive_write("a.txt");
    stop_right_after(&mut world, |a| matches!(a, Action::PlaceOnPc { .. }));
    world.pc_delete("shared/b.txt");
    world.pc_move("a.txt", "shared/b.txt");
    world.drive_lose_access("a.txt");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::SendUpdate { .. })), 0);
    assert_eq!(world.drive_digest("shared/b.txt"), before);
    assert!(held(&plan).contains(&("shared/b.txt", HoldReason::AccessLostWithUnsentEdit)));
}

#[test]
fn one_way_stops_where_drive_restored_the_file() {
    let mut world = World::new(Mode::OneWay);
    for name in ["edited", "renamed", "same"] {
        world.pc_write(name);
    }
    world.sync();
    for name in ["edited", "renamed", "same"] {
        world.drive_trash_and_restore(name);
    }
    world.pc_write("edited");
    world.pc_move("renamed", "renamed2");
    let plan = world.sync();
    // 両側が同じものは、新しい版を台帳に書くだけ。
    assert_eq!(reasons(&plan), [StepReason::AlreadySame]);
    let first = HoldReason::ChangedOnDriveFirst;
    assert_eq!(held(&plan), [("edited", first), ("renamed2", first)]);
}

// ---- 同期しないもの ----

#[test]
fn unusable_names_are_reported_not_renamed() {
    let mut world = World::new(Mode::TwoWay);
    world.drive_mkdir("会議: 12 月");
    world.drive_write("会議: 12 月/a.txt");
    world.drive_write("a.txt");
    world.drive_write("A.txt");
    world.pc_write("con");
    world.pc_write("~$見積.xlsx");
    world.pc_mkdir("link");
    world.pc.get_mut("link").unwrap().content = PcContent::Link;
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let mut held = held(&plan);
    held.sort_unstable();
    let want = [
        ("A.txt", HoldReason::NameTaken),
        ("a.txt", HoldReason::NameTaken),
        ("con", HoldReason::BadName(NameProblem::ReservedName)),
        ("link", HoldReason::Link),
        ("~$見積.xlsx", HoldReason::Temporary),
        (
            "会議: 12 月",
            HoldReason::BadName(NameProblem::ForbiddenCharacter),
        ),
        ("会議: 12 月/a.txt", HoldReason::ParentHeld),
    ];
    assert_eq!(held, want);
}

#[test]
fn collaborative_notes_are_not_synced_yet() {
    let mut world = World::new(Mode::TwoWay);
    world.drive_note("議事録");
    let plan = world.sync();
    assert_eq!(held(&plan), [("議事録", HoldReason::UnsupportedKind)]);
    assert_eq!(plan.held[0].reason.attention(), Attention::Tell);
    assert!(world.pc.is_empty());
}

#[test]
fn files_still_changing_or_unreadable_are_left_for_next_time() {
    for (content, reason) in [
        (PcContent::Changing, HoldReason::Changing),
        (PcContent::Unreadable, HoldReason::Unreadable),
    ] {
        let mut world = synced();
        world.pc.get_mut("a.txt").unwrap().content = content;
        world.pc_write("new.txt");
        world.pc.get_mut("new.txt").unwrap().content = content;
        world.drive_write("a.txt");
        let plan = world.sync();
        assert_eq!(
            (plan.steps.len(), held(&plan)),
            (0, vec![("a.txt", reason), ("new.txt", reason)])
        );
        world.drive_delete("a.txt");
        assert_eq!(world.sync().steps, []);
    }
}

// ---- フォルダの削除 ----

#[test]
fn deleted_folder_is_removed_from_the_bottom_and_only_when_empty() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_mkdir("d/e");
    world.pc_write("d/e/a.txt");
    world.sync();
    // PC でフォルダごと消した間に、Drive では中に新しいファイルができた。
    world.pc_delete("d");
    world.drive_write("d/new.txt");
    let plan = world.sync();
    let want = [
        StepReason::NeededByContents,
        StepReason::NewOnDrive,
        StepReason::DeletedOnPc,
        StepReason::DeletedOnPc,
    ];
    assert_eq!(reasons(&plan), want);
    world.assert_same_on_both();
    assert_eq!(world.pc.keys().collect::<Vec<_>>(), ["d", "d/new.txt"]);
}

#[test]
fn folder_deleted_on_drive_is_remade_for_a_new_file_on_pc() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.sync();
    world.drive_delete("d");
    let new = world.pc_write("d/new.txt");
    world.sync();
    assert_eq!(world.drive_digest("d/new.txt"), Some(new));
    world.assert_same_on_both();
    assert_eq!(world.pc.len(), 2);
}

#[test]
fn folder_with_leftovers_stays() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.sync();
    world.pc_write("d/~$a.docx");
    world.drive_delete("d");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let want = [
        ("d", HoldReason::FolderNotEmpty),
        ("d/~$a.docx", HoldReason::Temporary),
    ];
    assert_eq!(held(&plan), want);
}

#[test]
fn folders_moved_into_each_other_are_left_alone() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("a");
    world.pc_mkdir("b");
    world.sync();
    world.pc_move("a", "b/a");
    world.drive_move("b", "a/b");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert_eq!(plan.held.len(), 2);
}

// ---- 止める条件 ----

fn with_files(n: usize) -> World {
    let mut world = World::new(Mode::TwoWay);
    for n in 0..n {
        world.pc_write(&format!("{n}.txt"));
    }
    world.sync();
    world.limits = DeletionLimits::default();
    world
}

#[test]
fn too_many_deletions_halt_on_either_side() {
    let mut world = with_files(20);
    for n in 0..10 {
        world.pc_delete(&format!("{n}.txt"));
    }
    world.pc_write("new.txt");
    let plan = world.plan();
    assert_eq!(
        plan.halt,
        Some(Halt::TooManyDeletions {
            deletions: 10,
            total: 20
        })
    );
    assert_eq!(plan.steps, []);
    // 本人が確かめて、しきい値を上げれば進む。
    world.limits = common::NO_LIMIT;
    assert_eq!(
        count(&world.sync(), |a| matches!(a, Action::TrashOnDrive { .. })),
        10
    );

    let mut world = with_files(20);
    for n in 0..10 {
        world.drive_delete(&format!("{n}.txt"));
    }
    assert_eq!(
        world.plan().halt,
        Some(Halt::TooManyDeletions {
            deletions: 10,
            total: 20
        })
    );

    let mut world = with_files(20);
    for n in 0..9 {
        world.pc_delete(&format!("{n}.txt"));
    }
    assert_eq!(world.plan().halt, None);
}

#[test]
fn missing_folder_is_never_a_deletion() {
    let world = with_files(3);
    let (pc, drive) = world.snapshots();
    let halt = |ledger, pc: &PcSnapshot, drive: &DriveSnapshot| {
        let plan = decide(&Input {
            ledger,
            pc,
            drive,
            mode: Mode::TwoWay,
            limits: common::NO_LIMIT,
            naming: &common::naming(),
        });
        assert_eq!((plan.steps, plan.held), (vec![], vec![]));
        plan.halt
    };
    let loaded = LedgerSource::Loaded(&world.ledger);
    let (PcSnapshot::Listed(pc_list), DriveSnapshot::Listed(drive_list)) = (&pc, &drive) else {
        unreachable!()
    };
    assert_eq!(
        halt(LedgerSource::Missing, &pc, &drive),
        Some(Halt::LedgerMissing)
    );
    assert_eq!(
        halt(LedgerSource::Unreadable, &pc, &drive),
        Some(Halt::LedgerUnreadable)
    );
    assert_eq!(
        halt(loaded, &PcSnapshot::FolderMissing, &drive),
        Some(Halt::PcFolderMissing)
    );
    assert_eq!(
        halt(loaded, &pc, &DriveSnapshot::FolderMissing),
        Some(Halt::DriveFolderMissing)
    );

    let mut list = pc_list.clone();
    list.complete = false;
    let want = Some(Halt::PcListingIncomplete);
    assert_eq!(halt(loaded, &PcSnapshot::Listed(list), &drive), want);
    // 別のドライブが同じ場所に現れた（空のフォルダに見える）。
    let mut list = pc_list.clone();
    list.root_id = FileId("別".into());
    list.items.clear();
    let want = Some(Halt::PcFolderReplaced);
    assert_eq!(halt(loaded, &PcSnapshot::Listed(list), &drive), want);
    let mut list = drive_list.clone();
    list.complete = false;
    let want = Some(Halt::DriveListingIncomplete);
    assert_eq!(halt(loaded, &pc, &DriveSnapshot::Listed(list)), want);

    // 台帳に同じ Drive の ID が 2 つある。後のもので上書きして、続けたりしない。
    let mut twice: Vec<_> = world.ledger.entries().clone().into_iter().collect();
    let (id, mut entry) = twice[0].clone();
    entry.path = RelPath::parse("別の名前.txt").unwrap();
    twice.push((id, entry));
    let twice = Ledger::from_entries(FileId("root".into()), Mode::TwoWay, twice);
    assert_eq!(
        halt(LedgerSource::Loaded(&twice), &pc, &drive),
        Some(Halt::LedgerBroken)
    );

    // 食い違った一覧や台帳も、推測で進めない。
    let mut list = pc_list.clone();
    list.items.push(list.items[0].clone());
    assert_eq!(
        halt(loaded, &PcSnapshot::Listed(list), &drive),
        Some(Halt::ListingBroken)
    );
    let mut list = drive_list.clone();
    list.items[1].id = list.items[0].id.clone();
    assert_eq!(
        halt(loaded, &pc, &DriveSnapshot::Listed(list)),
        Some(Halt::ListingBroken)
    );
    let mut entries = world.ledger.entries().clone();
    entries.values_mut().next().unwrap().path = RelPath::parse("無い/a.txt").unwrap();
    let broken = Ledger::from_entries(FileId("root".into()), Mode::TwoWay, entries);
    assert_eq!(
        halt(LedgerSource::Loaded(&broken), &pc, &drive),
        Some(Halt::LedgerBroken)
    );
}

#[test]
fn unexplained_absence_on_drive_is_not_a_deletion() {
    let world = with_files(1);
    let (pc, drive) = world.snapshots();
    let DriveSnapshot::Listed(mut list) = drive else {
        unreachable!()
    };
    list.items.clear();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&world.ledger),
        pc: &pc,
        drive: &DriveSnapshot::Listed(list),
        mode: Mode::TwoWay,
        limits: common::NO_LIMIT,
        naming: &common::naming(),
    });
    assert_eq!(plan.steps, []);
    assert_eq!(held(&plan), [("0.txt", HoldReason::DriveStateUnknown)]);
}

// ---- 一方向と、双方向への切り替え ----

#[test]
fn one_way_sends_changes_and_stops_where_drive_moved_first() {
    assert_eq!(Mode::default(), Mode::OneWay);
    let mut world = World::new(Mode::OneWay);
    world.pc_mkdir("d");
    for name in [
        "d/edit", "d/rename", "d/theirs", "d/both", "d/moved", "d/gone", "d/view", "d/co",
    ] {
        world.pc_write(name);
    }
    world.sync();
    world.assert_same_on_both();

    let edited = world.pc_write("d/edit");
    world.pc_move("d/rename", "renamed");
    world.drive_write("d/theirs");
    world.pc_write("d/both");
    world.drive_write("d/both");
    world.drive_move("d/moved", "d/moved2");
    world.drive_delete("d/gone");
    world.pc_write("d/view");
    world.drive_at("d/view").access = Access::ViewOnly;
    world.pc_write("d/co");
    world.drive_co_edit("d/co", true);
    world.drive_write("only-drive");
    world.pc_write("same-name");
    world.drive_write("same-name");
    let pc = world.pc_view();
    let plan = world.sync();
    assert_eq!(world.pc_view(), pc);
    assert_eq!(world.drive_digest("d/edit"), Some(edited));
    assert!(world.drive_digest("renamed").is_some());
    let mut held = held(&plan);
    held.sort_unstable();
    let want = [
        ("d/both", HoldReason::ChangedOnDriveFirst),
        ("d/co", HoldReason::CoEditing),
        ("d/gone", HoldReason::ChangedOnDriveFirst),
        ("d/moved", HoldReason::ChangedOnDriveFirst),
        ("d/theirs", HoldReason::ChangedOnDriveFirst),
        ("d/view", HoldReason::ViewOnly),
        ("only-drive", HoldReason::OnlyOnDrive),
        ("same-name", HoldReason::DifferentFileOnDrive),
    ];
    assert_eq!(held, want);
}

#[test]
fn one_way_does_not_rename_a_view_only_file() {
    let mut world = World::new(Mode::OneWay);
    world.pc_write("a.txt");
    world.sync();
    world.drive_at("a.txt").access = Access::ViewOnly;
    world.pc_move("a.txt", "b.txt");
    let plan = world.sync();
    assert_eq!(
        (plan.steps.len(), held(&plan)),
        (0, vec![("b.txt", HoldReason::ViewOnly)])
    );
}

#[test]
fn old_deletions_become_a_list_to_choose_from() {
    let mut world = World::new(Mode::OneWay);
    for name in ["a", "b", "c"] {
        world.pc_write(name);
    }
    world.sync();
    world.pc_delete("a");
    let plan = world.sync();
    assert_eq!(reasons(&plan), [StepReason::OneWayDeletion]);
    assert_eq!(held(&plan), [("a", HoldReason::DeletionNotSent)]);

    // b は、アプリが動いていない間に消え、次に動いたときには双方向になっていた。
    world.pc_delete("b");
    world.mode = Mode::TwoWay;
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::OneWayDeletion, StepReason::ModeChanged]
    );
    let list: Vec<_> = plan.old_deletions().map(|h| h.path.as_str()).collect();
    assert_eq!(list, ["a", "b"]);
    assert_eq!(OldDeletionChoice::ALL.len(), 3);
    assert_eq!(world.drive_view().len(), 3);

    // 切り替えた後の削除は伝える。前のものは、選ぶまで残る。本人が PC に戻せば、ふつうの同期に戻る。
    world.pc_delete("c");
    let content = world.drive_digest("a").unwrap();
    world.pc_put("a", content);
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::AlreadySame, StepReason::DeletedOnPc]
    );
    assert_eq!(
        world.drive_view().into_keys().collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn deletion_before_switching_is_remembered_even_if_drive_was_unclear() {
    // 双方向にした最初の回に、Drive での状態が分からなかった。
    let mut world = World::new(Mode::OneWay);
    world.pc_write("a.txt");
    world.sync();
    world.pc_delete("a.txt");
    world.mode = Mode::TwoWay;
    let (pc, drive) = world.snapshots();
    let DriveSnapshot::Listed(mut list) = drive else {
        unreachable!()
    };
    list.items.clear();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&world.ledger),
        pc: &pc,
        drive: &DriveSnapshot::Listed(list),
        mode: Mode::TwoWay,
        limits: common::NO_LIMIT,
        naming: &common::naming(),
    });
    world.run(&plan.steps);
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert_eq!(held(&plan), [("a.txt", HoldReason::ChooseForOldDeletion)]);
}

// ---- 権限を失ったファイル（§5.4） ----

#[test]
fn lost_access_purges_without_trash_even_when_halted() {
    let mut world = with_files(20);
    world.pc_mkdir("secret");
    world.pc_write("secret/a.txt");
    world.pc_write("secret/edited.txt");
    world.sync();
    let mine = world.pc_write("secret/edited.txt");
    world.drive_lose_access("secret");
    for n in 0..15 {
        world.pc_delete(&format!("{n}.txt"));
    }
    let plan = world.plan();
    assert!(matches!(
        plan.halt,
        Some(Halt::TooManyDeletions { deletions: 15, .. })
    ));
    // 変えていないファイルは消し、編集したファイルは、前の版の退避だけを消す。
    assert_eq!(
        reasons(&plan),
        [StepReason::AccessLost, StepReason::AccessLost]
    );
    let backups = |a: &Action| {
        matches!(
            a,
            Action::PurgeBackups {
                still_held: true,
                ..
            }
        )
    };
    assert_eq!(count(&plan, backups), 1);
    assert_eq!(count(&plan, |a| matches!(a, Action::PurgeFromPc { .. })), 1);
    world.run(&plan.steps);
    assert_eq!(world.pc_digest("secret/a.txt"), None);
    // 送っていない編集は消さずに知らせる。新しいファイルとして送り直しもしない。
    assert_eq!(world.pc_digest("secret/edited.txt"), Some(mine));
    let plan = world.plan();
    let want = ("secret/edited.txt", HoldReason::AccessLostWithUnsentEdit);
    assert!(held(&plan).contains(&want), "{:#?}", plan.held);

    // 本人が片付ければ、フォルダも消え、台帳からも外れる。
    world.pc_delete("secret/edited.txt");
    world.limits = common::NO_LIMIT;
    world.sync();
    assert!(!world.pc.contains_key("secret"));
    assert!(world
        .ledger
        .entries()
        .values()
        .all(|e| !e.path.as_str().starts_with("secret")));
}

#[test]
fn new_files_are_not_sent_into_a_folder_whose_access_is_lost() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.sync();
    world.drive_lose_access("d");
    world.pc_write("d/new.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    let want = [
        ("d", HoldReason::FolderNotEmpty),
        ("d/new.txt", HoldReason::AccessLostWithUnsentEdit),
    ];
    assert_eq!(held(&plan), want);
}

#[test]
fn one_way_keeps_what_was_on_pc_when_access_is_lost() {
    // 全体の権限を失ったときも、しきい値に関わらず、元から PC にあったものは残る。
    let mut world = World::new(Mode::OneWay);
    world.pc_mkdir("d");
    world.pc_mkdir("d/empty");
    let mine = world.pc_write("d/a.txt");
    world.pc_write("d/edited.txt");
    world.sync();
    let before = world.clone();
    world.drive_lose_access("d");
    let edit = world.pc_write("d/edited.txt");
    world.pc_write("d/new.txt");
    let plan = world.sync();
    let kept = HoldReason::AccessLostInOneWay;
    let unsent = HoldReason::AccessLostWithUnsentEdit;
    let mut reasons = held(&plan);
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        [
            ("d", kept),
            ("d/a.txt", kept),
            ("d/edited.txt", unsent),
            ("d/empty", kept),
            ("d/new.txt", unsent)
        ]
    );
    assert_eq!(kept.attention(), Attention::Tell);
    assert_eq!(world.pc_digest("d/a.txt"), Some(mine));
    assert_eq!(world.pc_digest("d/edited.txt"), Some(edit));
    assert_eq!(world.pc.len(), 5);
    // 権限が戻れば、ふつうの同期に戻る。
    for node in world.drive.values_mut() {
        node.hidden = false;
    }
    assert_eq!(world.sync().held, []);
    world.assert_same_on_both();

    let (pc, _) = before.snapshots();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&before.ledger),
        pc: &pc,
        drive: &DriveSnapshot::AccessLost,
        mode: Mode::OneWay,
        limits: DeletionLimits::default(),
        naming: &common::naming(),
    });
    let purges = count(&plan, |a| matches!(a, Action::PurgeFromPc { .. }));
    assert_eq!((purges, plan.held.len(), plan.halt), (0, 4, None));
}

#[test]
fn one_way_still_purges_what_came_from_drive() {
    // 双方向のときに Drive から来たものは、更新や改名をはさんで一方向に戻しても、元から PC にあったことにはならない。
    let mut world = World::new(Mode::TwoWay);
    world.drive_mkdir("d");
    world.drive_write("d/theirs.txt");
    world.sync();
    world.pc_write("d/theirs.txt");
    world.pc_move("d/theirs.txt", "d/renamed.txt");
    let mine = world.pc_write("d/mine.txt");
    world.sync();
    // 元から PC にあったものは、Drive の版に置き換わっても、そのまま。
    let updated = world.drive_write("d/mine.txt");
    world.sync();
    assert_ne!(mine, updated);
    world.mode = Mode::OneWay;
    world.sync();
    world.drive_lose_access("d");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::PurgeFromPc { .. })), 1);
    assert_eq!(world.pc_digest("d/renamed.txt"), None);
    assert_eq!(world.pc_digest("d/mine.txt"), Some(updated));
    assert!(held(&plan).contains(&("d/mine.txt", HoldReason::AccessLostInOneWay)));
}

#[test]
fn folder_made_in_place_of_a_lost_one_is_kept_every_time() {
    // 権限を失ったフォルダは、両側で別の名前に変わったフォルダの場所へ動き、元の場所には本人が同じ名前で作り直した。
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("mine");
    world.drive_mkdir("other");
    world.sync();
    world.pc_delete("other");
    world.pc_move("mine", "other");
    world.pc_mkdir("mine");
    world.drive_lose_access("mine");
    world.pc_move("other", "moved");
    world.drive_move("other", "moved");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::PurgeFromPc { .. })), 0);
    // 元のフォルダのファイル ID が台帳から消えた後も、本人のフォルダを消さない。
    assert_eq!(world.sync().held, plan.held);
    assert!(world.pc.contains_key("mine"));
}

#[test]
fn losing_access_to_the_whole_folder_purges_everything_but_unsent_work() {
    let mut world = with_files(3);
    let mine = world.pc_write("1.txt");
    world.pc_delete("2.txt");
    let (pc, _) = world.snapshots();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&world.ledger),
        pc: &pc,
        drive: &DriveSnapshot::AccessLost,
        mode: Mode::TwoWay,
        limits: DeletionLimits::default(),
        naming: &common::naming(),
    });
    // PC から消えていたもの（2.txt）と、編集を残すもの（1.txt）も、前の版の退避を消す。
    let backups = |held: bool| {
        count(
            &plan,
            |a| matches!(a, Action::PurgeBackups { still_held, .. } if *still_held == held),
        )
    };
    assert_eq!((backups(false), backups(true)), (1, 1));
    assert_eq!(count(&plan, |a| matches!(a, Action::PurgeFromPc { .. })), 1);
    assert_eq!((plan.steps.len(), plan.halt), (3, None));
    assert_eq!(
        held(&plan),
        [("1.txt", HoldReason::AccessLostWithUnsentEdit)]
    );
    assert_eq!(world.pc_digest("1.txt"), Some(mine));
}

#[test]
fn os_managed_leftovers_do_not_keep_a_deleted_folder() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    world.pc_write("d/a.txt");
    world.sync();
    world.pc_write("d/.DS_Store");
    world.drive_delete("d");
    assert_eq!(world.sync().held, []);
    assert!(world.pc.is_empty());
}

#[test]
fn opening_for_co_editing_after_the_plan_stops_the_update() {
    let mut world = synced();
    world.pc_write("a.txt");
    let steps = world.plan().steps;
    world.drive_co_edit("a.txt", true);
    assert!(world
        .execute(&steps[0], 0, &mut Returned::default())
        .is_err());
}

#[test]
fn file_placed_just_before_stopping_is_never_sent_back_as_new() {
    // Drive から置いた・置き換えた直後に止まり、次までに Drive で消えるか、権限を失った。
    for replacing in [false, true] {
        for lost in [false, true] {
            let mut world = if replacing {
                synced()
            } else {
                World::new(Mode::TwoWay)
            };
            world.drive_write("a.txt");
            stop_right_after(&mut world, |a| {
                matches!(a, Action::PlaceOnPc { .. } | Action::ReplaceOnPc { .. })
            });
            if lost {
                world.drive_lose_access("a.txt");
            } else {
                world.drive_delete("a.txt");
            }
            let plan = world.sync();
            let want = if lost {
                StepReason::AccessLost
            } else {
                StepReason::DeletedOnDrive
            };
            // 権限を失ったときは消す前に、新しいファイル ID を書く。
            assert_eq!(plan.steps.last().map(|s| s.reason), Some(want));
            assert_eq!(
                (world.pc.len(), world.drive_view().len(), plan.held.len()),
                (0, 0, 0)
            );
        }
    }
}

/// Drive の更新を PC に置いた直後と、次の更新を置き始めたところで、2 回続けて止まった。
fn stopped_twice(replacing: bool, back: bool) -> World {
    let mut world = if replacing {
        synced()
    } else {
        World::new(Mode::TwoWay)
    };
    let old = world.drive_digest("a.txt");
    world.drive_write("a.txt");
    stop_right_after(&mut world, |a| {
        matches!(a, Action::PlaceOnPc { .. } | Action::ReplaceOnPc { .. })
    });
    match old.filter(|_| back) {
        Some(old) => world.drive_put("a.txt", old),
        None => drop(world.drive_write("a.txt")),
    }
    let steps = world.plan().steps;
    let next = steps
        .iter()
        .find(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
    world.ledger.prepare(&next.unwrap().action).unwrap();
    world
}

#[test]
fn stopping_twice_does_not_take_a_placed_file_for_an_edit() {
    for (replacing, back) in [(false, false), (true, false), (true, true)] {
        let mut world = stopped_twice(replacing, back);
        let theirs = world.drive_digest("a.txt");
        let plan = world.sync();
        assert_eq!(
            reasons(&plan),
            [StepReason::ChangedOnDrive],
            "{replacing} {back}"
        );
        assert_eq!(
            (world.pc_digest("a.txt"), world.drive_digest("a.txt")),
            (theirs, theirs)
        );

        let mut world = stopped_twice(replacing, back);
        world.drive_lose_access("a.txt");
        assert_eq!(world.sync().held, []);
        assert!(world.pc.is_empty());
    }
}

#[test]
fn placed_file_renamed_before_it_was_recorded_is_not_sent_after_losing_access() {
    let mut world = World::new(Mode::TwoWay);
    world.drive_write("a.txt");
    stop_right_after(&mut world, |a| matches!(a, Action::PlaceOnPc { .. }));
    world.pc_move("a.txt", "b.txt");
    world.drive_lose_access("a.txt");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::SendNew { .. })), 0);
    assert!(held(&plan).contains(&("b.txt", HoldReason::AccessLostWithUnsentEdit)));
}

#[test]
fn original_moved_away_is_not_sent_after_its_file_id_was_rewritten() {
    // 本人が a.txt を q.txt に動かし、a.txt を新しく作った。計画の途中で、台帳のファイル ID が新しい a.txt のものに
    // 変わったところで止まり、権限を失った。q.txt の中身は、権限を失った内容のまま。
    let mut world = synced();
    world.pc_move("a.txt", "q.txt");
    world.pc_write("a.txt");
    let id = world.drive_id("a.txt").unwrap();
    let mut entries = world.ledger.entries().clone();
    let new = FileId(world.pc["a.txt"].file_id.to_string().into());
    entries.get_mut(&id).unwrap().file_id = Some(new);
    world.ledger = Ledger::from_entries(FileId("root".into()), Mode::TwoWay, entries);
    world.drive_lose_access("a.txt");
    let plan = world.sync();
    assert_eq!(count(&plan, |a| matches!(a, Action::SendNew { .. })), 0);
    let asked = HoldReason::AccessLostWithUnsentEdit;
    assert_eq!(held(&plan), [("a.txt", asked), ("q.txt", asked)]);
}

#[test]
fn file_whose_drive_state_is_unknown_is_not_sent_from_another_place() {
    let mut world = synced();
    world.pc_move("a.txt", "q.txt");
    world.pc_write("q.txt");
    world.pc_write("a.txt");
    let (pc, drive) = world.snapshots();
    let DriveSnapshot::Listed(mut list) = drive else {
        unreachable!()
    };
    list.items.clear();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&world.ledger),
        pc: &pc,
        drive: &DriveSnapshot::Listed(list),
        mode: Mode::TwoWay,
        limits: common::NO_LIMIT,
        naming: &common::naming(),
    });
    let unknown = HoldReason::DriveStateUnknown;
    assert_eq!(
        (plan.steps.len(), held(&plan)),
        (0, vec![("a.txt", unknown), ("q.txt", unknown)])
    );
}

#[test]
fn unsent_edit_under_a_temporary_name_is_still_reported() {
    for lost in [false, true] {
        let mut world = synced();
        world.pc_move("a.txt", "a.tmp");
        world.pc_write("a.tmp");
        let want = if lost {
            world.drive_lose_access("a.txt");
            HoldReason::AccessLostWithUnsentEdit
        } else {
            world.drive_delete("a.txt");
            HoldReason::ChangedOnPcButDeletedOnDrive
        };
        assert_eq!(held(&world.sync()), [("a.tmp", want)]);
    }
}

#[test]
fn file_that_never_arrived_is_not_a_deletion() {
    let mut world = World::new(Mode::TwoWay);
    world.drive_write("a.txt");
    let steps = world.plan().steps;
    world.ledger.prepare(&steps[0].action).unwrap();
    let plan = world.sync();
    assert!(matches!(plan.steps[0].action, Action::PlaceOnPc { .. }));
    world.assert_same_on_both();
}

#[test]
fn conflict_that_stopped_before_replacing_is_still_a_conflict() {
    // 両側で同じ名前の別のファイルができ、置き換え始めたことだけを台帳に書いて止まった。
    let mut world = World::new(Mode::TwoWay);
    let mine = world.pc_write("a.txt");
    let theirs = world.drive_write("a.txt");
    let steps = world.plan().steps;
    let replace = steps
        .iter()
        .position(|s| matches!(s.action, Action::ReplaceOnPc { .. }));
    let replace = replace.unwrap();
    world.run(&steps[..replace]);
    world.ledger.prepare(&steps[replace].action).unwrap();
    world.sync();
    // PC の内容を、Drive の内容の更新として送らない。
    assert_eq!(world.drive_digest("a.txt"), Some(theirs));
    assert_eq!(world.drive_digest(COPY), Some(mine));
    assert_eq!(world.pc.len(), 2);
}

#[test]
fn name_freed_by_a_purge_no_longer_needs_an_answer() {
    // s.txt は a.txt の場所へ、b.txt は s.txt の場所へ改名した後、Drive で動かされた s.txt の権限を失った。
    let mut world = synced();
    world.pc_write("b.txt");
    world.pc_write("s.txt");
    world.sync();
    world.pc_delete("a.txt");
    world.pc_move("s.txt", "a.txt");
    world.pc_move("b.txt", "s.txt");
    world.drive_move("s.txt", "z.txt");
    world.drive_lose_access("z.txt");
    let plan = world.sync();
    assert_eq!(plan.steps[0].reason, StepReason::AccessLost);
    assert_eq!(world.pc.keys().collect::<Vec<_>>(), ["s.txt"]);
    world.assert_same_on_both();
}

#[test]
fn child_whose_parent_is_invisible_does_not_stop_the_rest() {
    let mut world = World::new(Mode::TwoWay);
    world.pc_mkdir("d");
    for name in ["d/a.txt", "d/b.txt", "e.txt"] {
        world.pc_write(name);
    }
    world.sync();
    // d の権限を失ったが、d/a.txt だけは個別に共有されている。
    world.drive_lose_access("d");
    world
        .drive
        .values_mut()
        .find(|n| n.path == "d/a.txt")
        .unwrap()
        .hidden = false;
    let new = world.pc_write("e.txt");
    let plan = world.sync();
    assert_eq!(world.drive_digest("e.txt"), Some(new));
    assert!(!world.pc.contains_key("d/b.txt"));
    assert!(held(&plan).contains(&("d/a.txt", HoldReason::DriveStateUnknown)));
}

#[test]
fn name_refused_by_drive_is_held_and_the_rest_goes_on() {
    // 見えない「a.txt」がすでに Drive にあり、作ろうとして断られた。
    let mut world = World::new(Mode::TwoWay);
    world.drive_write("a.txt");
    world.drive_lose_access("a.txt");
    world.pc_write("a.txt");
    let new = world.pc_write("b.txt");
    let plan = world.sync();
    assert_eq!(held(&plan), [("a.txt", HoldReason::NameTaken)]);
    assert_eq!(world.drive_digest("b.txt"), Some(new));
}

#[test]
fn file_without_access_is_purged_even_after_taking_another_name() {
    let mut world = synced();
    world.pc_write("s.txt");
    world.sync();
    world.pc_delete("a.txt");
    world.pc_move("s.txt", "a.txt");
    world.drive_lose_access("s.txt");
    let plan = world.sync();
    assert_eq!(
        reasons(&plan),
        [StepReason::AccessLost, StepReason::DeletedOnPc]
    );
    assert!(world.pc.is_empty());
}

#[test]
fn file_being_asked_about_is_not_sent_through_a_conflict() {
    let mut world = synced();
    world.pc_write("b.txt");
    world.pc_mkdir("p");
    world.sync();
    world.pc_move("a.txt", "p/x.txt");
    world.pc_move("b.txt", "a.txt");
    world.drive_write("p/x.txt");
    let plan = world.sync();
    assert_eq!(plan.steps, []);
    assert!(held(&plan).contains(&("p/x.txt", HoldReason::AnotherFileInItsPlace)));
}

#[test]
fn backups_are_purged_even_if_an_unsent_edit_is_kept() {
    // Drive の更新で置き換えた（前の版を退避した）後に、PC で編集し、権限を失った。
    let mut world = synced();
    world.drive_write("a.txt");
    world.sync();
    let id = world.drive_id("a.txt").unwrap();
    assert!(world.backups.contains(&id));
    let mine = world.pc_write("a.txt");
    world.drive_lose_access("a.txt");
    let plan = world.sync();
    let [step] = plan.steps.as_slice() else {
        panic!("{plan:#?}")
    };
    assert!(matches!(
        step.action,
        Action::PurgeBackups {
            still_held: true,
            ..
        }
    ));
    assert!(world.backups.is_empty());
    // 編集は残し、続きも追える（送り直さない）。
    assert_eq!(world.pc_digest("a.txt"), Some(mine));
    assert!(world.ledger.entries().contains_key(&id));
    let asked = [("a.txt", HoldReason::AccessLostWithUnsentEdit)];
    assert_eq!(held(&world.sync()), asked);

    // 権限が戻って新しい退避ができ、また失ったら、もう一度消す。
    world.drive.get_mut(&id).unwrap().hidden = false;
    world.drive_write("a.txt");
    world.sync();
    assert!(world.backups.contains(&id));
    world.pc_write("a.txt");
    world.drive_lose_access("a.txt");
    world.sync();
    assert!(world.backups.is_empty());
}

// ---- 台帳への書き込み ----

#[test]
fn commit_refuses_a_receipt_of_another_action() {
    let mut world = synced();
    world.pc_write("a.txt");
    let plan = world.plan();
    let mut ledger = world.ledger.clone();
    let error = ledger
        .commit(&plan.steps[0].action, &desktop_sync::Receipt::Done)
        .unwrap_err();
    assert_eq!(error.to_string(), "操作の結果を台帳に書けません");
    assert_eq!(ledger, world.ledger);

    // 台帳に無い項目への操作。
    let mut empty = Ledger::new(FileId("root".into()), Mode::TwoWay);
    world.pc_delete("a.txt");
    let trash = &world.plan().steps[0];
    assert!(empty
        .commit(&trash.action, &desktop_sync::Receipt::Done)
        .is_err());
}
