//! 大きなファイルと件数の多いフォルダで、メモリが増え続けないこと。
//!
//! このバイナリのテストは 1 本だけにする（ほかのテストの確保が混ざらないように）。
#![allow(unsafe_code, clippy::expect_used, clippy::print_stdout)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::{self, File};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use common::{rel, Sandbox};
use shiki_outpost_fs::{Error, Limit, Limits, RelPath, Root};

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: 確保と解放は System にそのまま任せ、大きさを数えるだけ。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(now, Ordering::Relaxed);
        // SAFETY: 呼び出し元の約束をそのまま引き継ぐ。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: 呼び出し元の約束をそのまま引き継ぐ。
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `work` の間に、始めより最大で何バイト増えたか。
fn peak_of(work: impl FnOnce()) -> usize {
    let before = CURRENT.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    work();
    PEAK.load(Ordering::Relaxed).saturating_sub(before)
}

fn count_entries(root: &Root, dir: &RelPath) -> usize {
    let mut listing = root.list(dir).expect("一覧");
    let mut count = 0;
    loop {
        let page = listing.next_page().expect("ページ");
        count += page.entries.len();
        if !page.has_more {
            return count;
        }
    }
}

#[test]
fn memory_does_not_grow_with_file_size_or_entry_count() {
    const MIB: usize = 1024 * 1024;
    let sb = Sandbox::new();
    let root = sb.root();

    // 512 MiB のファイルを、1 MiB ずつ最後まで読む。
    let size = 512 * MIB;
    let big = File::create(sb.allowed.join("big")).expect("big");
    big.set_len(size as u64).expect("大きさ");
    drop(big);
    let file = root.open_file(&rel("big")).expect("開く");
    let too_large = Limits::default().max_read_bytes + 1;
    assert_eq!(
        file.read_range(0, too_large),
        Err(Error::LimitExceeded(Limit::ReadBytes))
    );
    let peak = peak_of(|| {
        let mut offset = 0;
        loop {
            let chunk = file.read_range(offset, MIB).expect("読む");
            if chunk.is_empty() {
                break;
            }
            offset += chunk.len() as u64;
        }
        assert_eq!(offset, size as u64);
    });
    println!("memory: 512 MiB を 1 MiB ずつ読んだ間の増加は最大 {peak} バイト");
    assert!(peak < 2 * MIB, "読み取りのメモリが増えた: {peak}");

    // 1,000 件と 10,000 件で、一覧のメモリが変わらない。
    let peaks = [1_000, 10_000].map(|count| {
        let dir = sb.allowed.join(format!("n{count}"));
        fs::create_dir(&dir).expect("フォルダ");
        for i in 0..count {
            File::create(dir.join(format!("ファイル{i:05}.txt"))).expect("ファイル");
        }
        let path = rel(&format!("n{count}"));
        let start = Instant::now();
        let peak = peak_of(|| assert_eq!(count_entries(&root, &path), count));
        println!(
            "memory: {count} 件の一覧は {:?}・増加は最大 {peak} バイト",
            start.elapsed()
        );
        peak
    });
    assert!(
        peaks[1] < peaks[0] + 64 * 1024,
        "件数に応じて一覧のメモリが増えた: {peaks:?}"
    );
}
