//! 1 万件で判断し、時間とメモリを出す。判断の中身（件数）はいつも確かめ、時間は環境で変わるので表示だけにする。
//!
//! 測るときは `cargo test --release -p shiki-desktop-sync --test ten_thousand -- --nocapture --test-threads=1`。

#![allow(clippy::print_stderr)] // 測った値を出す。

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use common::{digest, naming, path, NO_LIMIT};
use desktop_sync::{
    decide, Access, DriveContent, DriveId, DriveItem, DriveListing, DriveSnapshot, FileId, Input,
    Ledger, LedgerEntry, LedgerSource, Mode, PcContent, PcItem, PcListing, PcSnapshot, Plan,
    Version,
};

const FOLDERS: usize = 200;
const FILES: usize = 9_800;

struct Listings {
    ledger: Ledger,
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
    let mut ledger = Ledger::new(FileId("root".into()), Mode::TwoWay);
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
        };
        ledger.entries.insert(id.clone(), entry);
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
        ledger,
        pc: PcListing {
            root_id: FileId("root".into()),
            items: pc,
            complete: true,
        },
        drive: DriveListing {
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
    let Listings { ledger, pc, drive } = listings;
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
        .map(|(after, before)| after - before);
    eprintln!(
        "{name}: {time:.1?}、増えたメモリの最大 {memory:?} KiB（戻せた: {reset}）、すること {} 件",
        plan.steps.len()
    );
    plan
}

#[test]
fn nothing_changed() {
    let plan = measure("変更なし", synced());
    assert_eq!((plan.steps.len(), plan.held.len()), (0, 0));
}

#[test]
fn first_sync_sends_everything() {
    let mut listings = synced();
    listings.ledger.entries.clear();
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
    listings.ledger.entries.clear();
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
        .ledger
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
