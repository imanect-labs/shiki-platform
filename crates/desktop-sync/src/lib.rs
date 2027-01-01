//! Shiki Desktop の同期エンジンのうち、三者比較（台帳・PC・Drive）から実行計画を作る部分。規則の正は
//! `docs/shiki-desktop.md` の §5.3〜§5.5。
//!
//! 入出力を持たない純粋な関数だけを置く。入口は [`decide`] で、[`Input`] から [`Plan`] を作る。一覧の取得、計画の実行、
//! 台帳の保存は、このクレートを使う側が行う。
//!
//! 使う側の流れ:
//!
//! 1. 台帳・PC の一覧・Drive の一覧をそろえて [`decide`] を呼ぶ。
//! 2. [`Plan::halt`] があれば、全体を止めて本人に知らせる。**そのときも、返された `steps` は 3 のとおり実行する**
//!    （[`Halt::TooManyDeletions`] では、権限を失ったものを消す操作だけが残っている。やめると、見せてはいけない内容が残る）。
//! 3. [`Plan::steps`] を上から順に実行する。**実行の直前に、操作が持つ条件を確かめる。** 外れていたら、そこでやめて
//!    1 に戻る。パスは、一覧を取ったのと同じフォルダ（`root_id`）からたどる。フォルダそのものが差し替わっていないかも、
//!    操作ごとに確かめる。1 つごとに、実行する前に [`Ledger::prepare`]、終わったら [`Ledger::commit`] で台帳に書いて保存する。
//!    実行している間にモードを変えたときも、そこでやめて 1 に戻る（残りは、前のモードの規則で決めたもの）。
//! 4. [`Plan::held`] を、理由に応じて画面に出す（[`HoldReason::attention`]）。
//!
//! # 使う側の責任
//!
//! - 一覧は、見えたものを全部渡す。読めなかったフォルダがあれば `complete: false` にする。落とすと削除とみなされる。
//! - Drive に「同じ名前がある」「フォルダが空でない」と断られたら、そのパスを [`DriveListing::refused`] に入れて判断し直す。
//! - PC の変化が落ち着くのを待つ。待っている間のファイルは [`PcContent::Changing`] で渡す。
//! - PC のファイルを置き換える・消す前に、今の内容を退避する（[`Action::PurgeFromPc`] を除く）。
//! - 返り値と `Debug` の出力は、ファイルの名前とパスを含む（中身は含まない）。運用のログには理由の型だけを載せる。

mod actions;
mod input;
mod ledger;
mod names;
mod path;
mod plan;
mod planner;
mod settle;
mod tree;
mod world;

use std::collections::BTreeSet;

pub use input::{
    Access, DeletionLimits, Digest, DriveContent, DriveId, DriveItem, DriveListing, DriveSnapshot,
    FileId, Gone, Input, ItemKind, LedgerSource, Mode, PcContent, PcItem, PcListing, PcSnapshot,
    Version,
};
pub use ledger::{Arriving, CommitError, Ledger, LedgerEntry, Origin, Receipt};
pub use names::{is_os_managed, is_temporary, name_problem, CopyNaming, Date, NameProblem};
pub use path::{InvalidPath, RelPath};
pub use plan::{
    Action, Attention, DriveFile, DriveFolderVersion, DriveGone, DriveIdleFile, DriveTarget,
    DriveVacant, ExpectedVersion, Halt, Held, HoldReason, OldDeletionChoice, ParentFolder, PcFile,
    PcFolder, PcMissing, PcTarget, PcVacant, Plan, Record, Removal, Step, StepReason,
};

/// 何をするかを決める。同じ入力には、いつも同じ答えを返す。
pub fn decide(input: &Input<'_>) -> Plan {
    if let (DriveSnapshot::AccessLost, LedgerSource::Loaded(ledger)) = (input.drive, input.ledger) {
        let gone = ledger
            .entries()
            .keys()
            .map(|id| (id.clone(), Gone::AccessLost))
            .collect();
        let drive = DriveSnapshot::Listed(DriveListing {
            // 中の全部の権限が無いので、ここへ置く操作は出ない。
            root_id: DriveId("".into()),
            root_access: Access::ViewOnly,
            items: Vec::new(),
            gone,
            refused: BTreeSet::new(),
            complete: true,
        });
        return decide(&Input {
            drive: &drive,
            ..*input
        });
    }
    match check(input) {
        Ok((ledger, pc, drive)) => {
            let world = world::World::build(ledger, pc, drive, input.mode);
            let planner = planner::Planner::new(world, input.mode, input.naming, &drive.refused);
            planner.run(ledger.mode, input.limits)
        }
        Err(halt) => Plan::halted(halt),
    }
}

/// 判断してよい入力か。1 つでも欠けていれば、何もしない（無いことを削除とみなさない）。
fn check<'a>(input: &Input<'a>) -> Result<(&'a Ledger, &'a PcListing, &'a DriveListing), Halt> {
    let ledger = match input.ledger {
        LedgerSource::Missing => return Err(Halt::LedgerMissing),
        LedgerSource::Unreadable => return Err(Halt::LedgerUnreadable),
        LedgerSource::Loaded(ledger) => ledger,
    };
    let PcSnapshot::Listed(pc) = input.pc else {
        return Err(Halt::PcFolderMissing);
    };
    let DriveSnapshot::Listed(drive) = input.drive else {
        return Err(Halt::DriveFolderMissing);
    };
    if pc.root_id != ledger.root_id {
        return Err(Halt::PcFolderReplaced);
    }
    if !pc.complete {
        return Err(Halt::PcListingIncomplete);
    }
    if !drive.complete {
        return Err(Halt::DriveListingIncomplete);
    }
    if !ledger.is_consistent() {
        return Err(Halt::LedgerBroken);
    }
    if !input::listings_are_consistent(pc, drive) {
        return Err(Halt::ListingBroken);
    }
    Ok((ledger, pc, drive))
}
