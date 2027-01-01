//! 1 万件で判断し、時間とメモリを出す。判断の中身（件数）はいつも確かめ、時間は環境で変わるので表示だけにする。
//!
//! 測るときは `cargo test --release -p shiki-desktop-sync --test ten_thousand -- --nocapture --test-threads=1`。

#![allow(clippy::print_stderr, clippy::unwrap_used)] // 測った値を出す。食い違いは、その場で落とす。

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use common::{digest, naming, path, NO_LIMIT};
use desktop_sync::{
    decide, Access, Action, DriveContent, DriveId, DriveItem, DriveListing, DriveSnapshot, FileId,
    Input, Ledger, LedgerEntry, LedgerSource, Mode, Origin, PcContent, PcItem, PcListing,
    PcSnapshot, Plan, Receipt, Version,
};

const FOLDERS: usize = 200;
const FILES: usize = 9_800;

#[derive(Clone)]
struct Listings {
    entries: BTreeMap<DriveId, LedgerEntry>,
    pc: PcListing,
    drive: DriveListing,
}

/// 200 のフォルダ（10 ずつの入れ子）と 9,800 のファイル。両側と台帳が一致している。
fn synced() -> Listings {
    let folder = |n: usize| match n {
        0..20 => format!("部署{n:03}"),
        _ => format!("部署{:03}/案件{n:03}", n % 20),
    };
    let folders = (0..FOLDERS).map(|n| (folder(n), None));
    let files = (0..FILES).map(|n| {
        let name = format!("{}/見積と提案の資料 {n:05}.docx", folder(n % FOLDERS));
        (name, Some(digest(n as u64)))
    });
    let mut entries = BTreeMap::new();
    let (mut pc, mut drive) = (Vec::new(), Vec::new());
    for (n, (name, digest)) in folders.chain(files).enumerate() {
        let id = DriveId(format!("3f2504e0-4f89-41d3-9a0c-{n:012}").into());
        let file_id = FileId(format!("7f3a:{n:016x}").into());
        let entry = LedgerEntry {
            path: path(&name),
            version: Version(1),
            file_id: Some(file_id.clone()),
            digest,
            missing_since_one_way: false,
            arriving: None,
            backups_purged: false,
            restoring: false,
            origin: Origin::Pc,
        };
        entries.insert(id.clone(), entry);
        let content = digest.map_or(PcContent::Folder, PcContent::File);
        pc.push(PcItem {
            path: path(&name),
            file_id,
            content,
        });
        let content = digest.map_or(DriveContent::Folder, |digest| DriveContent::File {
            digest,
            co_editing: false,
        });
        drive.push(DriveItem {
            id,
            path: path(&name),
            version: Version(1),
            access: Access::Edit,
            content,
        });
    }
    Listings {
        entries,
        pc: PcListing {
            root_id: FileId("root".into()),
            items: pc,
            complete: true,
        },
        drive: DriveListing {
            root_id: DriveId("root".into()),
            root_access: Access::Edit,
            items: drive,
            gone: BTreeMap::new(),
            refused: BTreeSet::new(),
            complete: true,
        },
    }
}

/// いちばん多く使ったときのメモリ（KiB）。Linux の外では測らない。
fn peak_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn measure(name: &str, listings: Listings) -> Plan {
    let Listings { entries, pc, drive } = listings;
    let mut ledger = Ledger::from_entries(FileId("root".into()), Mode::TwoWay, entries);
    let (pc, drive) = (PcSnapshot::Listed(pc), DriveSnapshot::Listed(drive));
    // いちばん多く使ったときの記録を、今の量に戻す（できない環境では、始めからの最大になる）。
    let reset = std::fs::write("/proc/self/clear_refs", "5").is_ok();
    let before = peak_memory();
    let start = Instant::now();
    let plan = decide(&Input {
        ledger: LedgerSource::Loaded(&ledger),
        pc: &pc,
        drive: &drive,
        mode: Mode::TwoWay,
        limits: NO_LIMIT,
        naming: &naming(),
    });
    let time = start.elapsed();
    let memory = peak_memory()
        .zip(before)
        .map(|(after, before)| after.saturating_sub(before)); // 並べて動く別のテストが記録を戻すと、減ることがある。
    eprintln!(
        "{name}: {time:.1?}、増えたメモリの最大 {memory:?} KiB（戻せた: {reset}）、すること {} 件",
        plan.steps.len()
    );
    let start = Instant::now();
    for (n, step) in plan.steps.iter().enumerate() {
        ledger.prepare(&step.action).unwrap();
        ledger
            .commit(&step.action, &receipt(&step.action, n))
            .unwrap();
    }
    eprintln!("{name}: 台帳に全部書く {:.1?}", start.elapsed());
    plan
}

/// 操作が全部うまくいったときの結果。
fn receipt(action: &Action, n: usize) -> Receipt {
    let id = DriveId(format!("new-{n:08}").into());
    let file_id = FileId(format!("new-{n:08}").into());
    let version = Version(100);
    match action {
        Action::SendNew { .. } => Receipt::SentNew {
            id,
            version,
            file_id,
        },
        Action::SendUpdate { .. } => Receipt::SentUpdate { version, file_id },
        Action::CreateDriveFolder { .. } => Receipt::CreatedDriveFolder { id, version },
        Action::MoveOnDrive { .. } => Receipt::MovedOnDrive { version },
        Action::PlaceOnPc { .. } | Action::ReplaceOnPc { .. } | Action::CreatePcFolder { .. } => {
            Receipt::PutOnPc { file_id }
        }
        _ => Receipt::Done,
    }
}

#[test]
fn nothing_changed() {
    let plan = measure("変更なし", synced());
    assert_eq!((plan.steps.len(), plan.held.len()), (0, 0));
}

#[test]
fn first_sync_sends_everything() {
    let mut listings = synced();
    listings.entries.clear();
    listings.drive.items.clear();
    let plan = measure("初めての同期（全部送る）", listings);
    assert_eq!((plan.steps.len(), plan.held.len()), (FOLDERS + FILES, 0));
}

#[test]
fn every_file_conflicts() {
    let mut listings = synced();
    for (n, item) in listings.pc.items.iter_mut().enumerate().skip(FOLDERS) {
        item.content = PcContent::File(digest(1_000_000 + n as u64));
    }
    for (n, item) in listings.drive.items.iter_mut().enumerate().skip(FOLDERS) {
        let digest = digest(2_000_000 + n as u64);
        item.content = DriveContent::File {
            digest,
            co_editing: false,
        };
        item.version = Version(2);
    }
    let plan = measure("全部のファイルが競合", listings);
    // コピーを作る・置き換える・コピーを送る。
    assert_eq!((plan.steps.len(), plan.held.len()), (FILES * 3, 0));
}

#[test]
fn every_file_conflicts_with_the_same_content() {
    // 空のファイルやひな形など、PC の内容が全部同じ。
    let mut listings = synced();
    listings.entries.clear();
    for item in listings.pc.items.iter_mut().skip(FOLDERS) {
        item.content = PcContent::File(digest(9_999_999));
    }
    let plan = measure("全部が同じ内容で競合", listings);
    assert_eq!(
        (plan.steps.len(), plan.held.len()),
        (FOLDERS + FILES * 3, 0)
    );
}

#[test]
fn long_names_that_shorten_to_the_same_name() {
    // 1 つのフォルダの長い名前が全部競合し、コピーの名前を短くすると、番号のほかは同じになる。
    let mut listings = synced();
    listings.entries.clear();
    let items = listings
        .pc
        .items
        .iter_mut()
        .zip(&mut listings.drive.items)
        .enumerate();
    for (n, (pc, drive)) in items.skip(FOLDERS) {
        let long = path(&format!("部署000/{}{n:05}.txt", "長".repeat(80)));
        (pc.path, drive.path) = (long.clone(), long);
        pc.content = PcContent::File(digest(1_000_000 + n as u64));
    }
    let plan = measure("長い名前が全部競合", listings);
    assert_eq!(
        (plan.steps.len(), plan.held.len()),
        (FOLDERS + FILES * 3, 0)
    );
}

#[test]
fn resuming_after_half_of_the_copies_were_made() {
    // 上の場面で、半分のファイルのコピーを作ったところで止まり、やり直す。
    let mut listings = synced();
    listings.entries.clear();
    let mut copies = Vec::new();
    for (n, item) in listings.pc.items.iter_mut().enumerate().skip(FOLDERS) {
        item.content = PcContent::File(digest(9_999_999));
        if n % 2 == 0 {
            let name = item
                .path
                .as_str()
                .replace(".docx", "（机 の競合 2026-12-30）.docx");
            let file_id = FileId(format!("copy:{n:016x}").into());
            copies.push(PcItem {
                path: path(&name),
                file_id,
                content: item.content,
            });
        }
    }
    let made = copies.len();
    listings.pc.items.extend(copies);
    let plan = measure("半分のコピーを作ったところからの再開", listings);
    assert_eq!(
        (plan.steps.len(), plan.held.len()),
        (FOLDERS + FILES * 3 - made, 0)
    );
}

#[test]
fn resuming_with_long_names_and_the_same_content() {
    // 共通のひな形の長い名前で、見分ける番号は名前の途中にある。半分のコピーを作ったところからやり直す。
    let mut listings = synced();
    listings.entries.clear();
    let items = listings
        .pc
        .items
        .iter_mut()
        .zip(&mut listings.drive.items)
        .enumerate();
    for (n, (pc, drive)) in items.skip(FOLDERS) {
        let (before, after) = ("共通のひな形の名前".repeat(3), "後ろの長い説明".repeat(9));
        let long = path(&format!("部署000/{before}{n:05}{after}.txt"));
        (pc.path, drive.path) = (long.clone(), long);
        pc.content = PcContent::File(digest(9_999_999));
    }
    let first = measure("長い名前・同じ内容で競合", listings.clone());
    let copies = first.steps.iter().filter_map(|s| match &s.action {
        Action::CopyOnPc { to, .. } => Some(to.path().clone()),
        _ => None,
    });
    let copies: Vec<_> = copies.step_by(2).collect();
    assert_eq!(copies.len(), FILES / 2);
    for (n, path) in copies.into_iter().enumerate() {
        let file_id = FileId(format!("copy:{n:016x}").into());
        let content = PcContent::File(digest(9_999_999));
        listings.pc.items.push(PcItem {
            path,
            file_id,
            content,
        });
    }
    let plan = measure("長い名前・同じ内容での再開", listings);
    assert_eq!(
        (plan.steps.len(), plan.held.len()),
        (FOLDERS + FILES * 3 - FILES / 2, 0)
    );
}

#[test]
fn every_top_folder_renamed_on_drive() {
    let mut listings = synced();
    for (n, item) in listings.drive.items.iter_mut().enumerate() {
        item.path = path(&format!("旧{}", item.path));
        if n < 20 {
            item.version = Version(2);
        }
    }
    let plan = measure("いちばん上のフォルダを全部改名", listings);
    // フォルダの改名は、中の件数に関わらず 1 回の移動になる。
    assert_eq!((plan.steps.len(), plan.held.len()), (20, 0));
}

#[test]
fn everything_deleted_on_pc() {
    let mut listings = synced();
    listings.pc.items.clear();
    let plan = measure("PC で全部削除", listings);
    assert_eq!((plan.steps.len(), plan.held.len()), (FOLDERS + FILES, 0));
}

#[test]
fn every_name_shifted_on_drive() {
    // 1 つのフォルダの全部のファイルが、次の番号の名前にずれた（前のものがどくのを順に待つ）。
    let mut listings = synced();
    let name = |n: usize| path(&format!("{n:05}"));
    let shifted = |n: usize| if n < FOLDERS { None } else { Some(n) };
    listings
        .entries
        .values_mut()
        .enumerate()
        .for_each(|(n, e)| {
            if let Some(n) = shifted(n) {
                e.path = name(n);
            }
        });
    for (n, item) in listings.pc.items.iter_mut().enumerate().skip(FOLDERS) {
        item.path = name(n);
    }
    for (n, item) in listings.drive.items.iter_mut().enumerate().skip(FOLDERS) {
        item.path = name(n + 1);
        item.version = Version(2);
    }
    let plan = measure("全部の名前が 1 つずつずれた", listings);
    assert_eq!((plan.steps.len(), plan.held.len()), (FILES, 0));
}
