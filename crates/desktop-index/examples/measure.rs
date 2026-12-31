//! 架空の業務文書で、索引を作る時間・メモリ・大きさ・検索の時間を測る（docs/desktop/local-index.md）。CI では回さない。
//!
//! ```bash
//! cargo run --release -p shiki-desktop-index --example measure -- [ファイル数=10000] [メモリの上限 MB=20] [まとめる件数=200] [フォルダの数=1]
//! ```
#![allow(clippy::unwrap_used, clippy::print_stdout, clippy::cast_precision_loss)]

use std::path::Path;
use std::time::{Duration, Instant};

use desktop_index::{
    Config, DesktopIndex, Digest, FolderId, Location, Passage, RelPath, SearchRequest,
    SearchTarget, SourceCheck, SourceFile,
};
use uuid::Uuid;

/// ファイルを、番号の順に `count` 個のフォルダへ均等に分ける。
fn folder(i: usize, files: usize, count: usize) -> FolderId {
    FolderId(Uuid::from_u128((i * count / files) as u128 + 1))
}
const PASSAGE_CHARS: usize = 600;

/// 決まった種から始まる乱数（xorshift）。毎回同じ文書になる。
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[self.below(words.len())]
    }
}

const PLACES: &[&str] = &[
    "東京",
    "大阪",
    "名古屋",
    "福岡",
    "札幌",
    "仙台",
    "広島",
    "京都",
    "横浜",
    "神戸",
];
const SUBJECTS: &[&str] = &[
    "売上", "在庫", "予算", "契約", "見積", "納期", "品質", "人員", "設備", "請求", "物流", "研修",
    "監査", "保守", "障害", "仕様", "調達", "与信", "広告", "採用",
];
const VERBS: &[&str] = &[
    "確認した",
    "見直した",
    "報告した",
    "承認した",
    "延期した",
    "集計した",
    "検討した",
    "修正した",
];
const REASONS: &[&str] = &[
    "担当者の変更に伴い",
    "前年同期と比べて",
    "顧客からの要望を受けて",
    "規程の改定により",
    "定例会議の決定に従い",
    "システムの更新に合わせて",
];
const KINDS: &[&str] = &["報告書", "議事録", "見積書", "手順書", "契約書", "計画書"];

/// 1 ファイル。500〜8,000 字（平均はおよそ 3,000 字）を 600 字ほどのまとまりに分ける。
fn document(i: usize) -> SourceFile {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15 ^ (i as u64 + 1).wrapping_mul(0x2545_f491_4f6c_dd1d));
    let target = 500 + r.below(7500) * (1 + r.below(3)) / 4;
    let mut passages = Vec::new();
    let mut at = 0u64;
    while (at as usize) < target {
        let mut text = String::new();
        let mut chars = 0;
        while chars < PASSAGE_CHARS {
            let s = format!(
                "{}、{}支店の{}と{}について{}。管理番号は{}-{:05}、金額は{},000円である。",
                r.pick(REASONS),
                r.pick(PLACES),
                r.pick(SUBJECTS),
                r.pick(SUBJECTS),
                r.pick(VERBS),
                r.pick(&["A", "B", "K", "S"]),
                r.below(100_000),
                1 + r.below(9999)
            );
            chars += s.chars().count();
            text.push_str(&s);
        }
        let end = at + chars as u64;
        passages.push(Passage {
            location: Location {
                page: None,
                start: at,
                end,
            },
            text,
        });
        at = end;
    }
    let name = format!(
        "{}/{}/{}_{}_{i:05}.docx",
        r.pick(PLACES),
        2020 + r.below(7),
        r.pick(SUBJECTS),
        r.pick(KINDS)
    );
    SourceFile {
        path: RelPath::parse(&name).unwrap(),
        digest: Digest([1; 32]),
        passages,
    }
}

/// 確かめにかかる時間を含めずに測るため、すぐに答える。
struct Always;

impl SourceCheck for Always {
    fn folder_allowed(&self, _: FolderId) -> bool {
        true
    }
    fn current_digest(&self, _: FolderId, _: &RelPath) -> Option<Digest> {
        Some(Digest([1; 32]))
    }
}

/// メモリの最大（Linux だけ・MB）。`VmHWM` は実メモリ全体、`RssAnon` は今の、ファイルに紐づかない分。
fn memory_mb(key: &str) -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        .map_or(f64::NAN, |kb| kb / 1024.0)
}

/// 自分のプロセスが使った CPU 時間（Linux だけ・秒）。
fn cpu_secs() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let ticks: f64 = stat
        .rsplit(") ")
        .next()
        .unwrap_or("")
        .split(' ')
        .skip(11)
        .take(2)
        .filter_map(|t| t.parse::<f64>().ok())
        .sum();
    ticks / 100.0
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let meta = e.metadata().unwrap();
        total += if meta.is_dir() {
            dir_bytes(&e.path())
        } else {
            meta.len()
        };
    }
    total
}

fn dir_mb(dir: &Path) -> f64 {
    dir_bytes(dir) as f64 / 1e6
}

fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let (start, cpu) = (Instant::now(), cpu_secs());
    let out = f();
    println!(
        "{what}: {:.2} 秒（CPU {:.2} 秒・今の匿名メモリ {:.0} MB・最大の実メモリ {:.0} MB）",
        start.elapsed().as_secs_f64(),
        cpu_secs() - cpu,
        memory_mb("RssAnon"),
        memory_mb("VmHWM")
    );
    out
}

fn search_times(
    index: &DesktopIndex,
    folders: &[FolderId],
    label: &str,
    target: SearchTarget,
    queries: &[&str],
) {
    let mut times = Vec::new();
    let mut hits = 0;
    for _ in 0..50 {
        for query in queries {
            let start = Instant::now();
            let out = index
                .search(
                    &SearchRequest {
                        folders,
                        query,
                        target,
                        limit: 20,
                    },
                    &Always,
                )
                .unwrap();
            times.push(start.elapsed());
            hits += out.hits.len();
        }
    }
    times.sort_unstable();
    let ms = |t: Duration| t.as_secs_f64() * 1000.0;
    println!(
        "{label}: 中央値 {:.2} ms・95% {:.2} ms・最大 {:.2} ms（{} 回・平均 {:.1} 件）",
        ms(times[times.len() / 2]),
        ms(times[times.len() * 95 / 100]),
        ms(times[times.len() - 1]),
        times.len(),
        hits as f64 / times.len() as f64
    );
}

fn main() {
    let arg = |n, default| {
        std::env::args()
            .nth(n)
            .map_or(default, |a| a.parse::<usize>().unwrap())
    };
    let (files, memory, batch, count) = (arg(1, 10_000), arg(2, 20), arg(3, 200), arg(4, 1));
    let folders: Vec<_> = (0..count)
        .map(|f| folder(f * files / count, files, count))
        .collect();
    let config = Config {
        writer_memory_bytes: memory * 1_000_000,
        batch_files: batch,
        ..Config::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let (chars, passages) = timed("文書を作るだけ", || {
        (0..files).map(document).fold((0, 0), |(c, p), d| {
            let n: usize = d.passages.iter().map(|x| x.text.chars().count()).sum();
            (c + n, p + d.passages.len())
        })
    });
    println!(
        "{files} 件・{passages} まとまり・{:.1} 百万字（1 件平均 {} 字）・メモリの上限 {memory} MB・{batch} 件ずつ・{count} フォルダ",
        chars as f64 / 1e6,
        chars / files
    );

    let index = DesktopIndex::open(dir.path(), config).unwrap();
    timed(
        "索引を作る（文書を作る時間を含む）",
        || {
            for i in 0..files {
                index.put(folder(i, files, count), &document(i)).unwrap();
            }
            index.commit().unwrap();
        },
    );
    println!("索引の大きさ: {:.1} MB", dir_mb(dir.path()));

    let text = [
        "売上",
        "東京支店の在庫",
        "契約の延期について教えて",
        "管理番号",
    ];
    let name = ["見積", "福岡", "売上 報告書", "00123"];
    search_times(&index, &folders, "本文の検索", SearchTarget::Text, &text);
    search_times(
        &index,
        &folders,
        "ファイル名の検索",
        SearchTarget::FileName,
        &name,
    );

    timed("100 件を入れ替えて書く", || {
        for i in 0..100 {
            let i = i * files / 100;
            index.put(folder(i, files, count), &document(i)).unwrap();
        }
        index.commit().unwrap();
    });
    timed("消した内容をファイルから消す", || {
        index.erase_deleted().unwrap();
    });
    println!("索引の大きさ: {:.1} MB", dir_mb(dir.path()));
    timed("壊れていないかの検査", || {
        for f in &folders {
            index.verify(*f).unwrap();
        }
    });
    drop(index);
    let index = DesktopIndex::open(dir.path(), config).unwrap();
    timed("開き直して、最初の検索を含む 50 回", || {
        search_times(
            &index,
            &folders,
            "  1 回ごと",
            SearchTarget::Text,
            &text[..1],
        );
    });
    timed("フォルダを消す", || {
        for f in &folders {
            index.remove_folder(*f).unwrap();
        }
    });
}
