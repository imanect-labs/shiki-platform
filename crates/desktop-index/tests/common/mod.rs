#![allow(dead_code, unreachable_pub, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use desktop_index::{
    Config, DesktopIndex, Digest, FolderId, Location, Passage, RelPath, SearchOutcome,
    SearchRequest, SearchTarget, SourceCheck, SourceFile,
};
use uuid::Uuid;

pub const A: FolderId = FolderId(Uuid::from_u128(0xa));
pub const B: FolderId = FolderId(Uuid::from_u128(0xb));

pub fn path(p: &str) -> RelPath {
    RelPath::parse(p).unwrap()
}

pub fn file(p: &str, version: u8, texts: &[&str]) -> SourceFile {
    let mut at = 0;
    let passages = texts
        .iter()
        .map(|t| {
            let start = at;
            at += t.chars().count() as u64;
            Passage {
                location: Location {
                    page: None,
                    start,
                    end: at,
                },
                text: (*t).to_owned(),
            }
        })
        .collect();
    SourceFile {
        path: path(p),
        digest: Digest([version; 32]),
        passages,
    }
}

/// 時間では書かず、件数でもまとめない（テストが `commit` したときだけ書く）設定。
pub fn manual() -> Config {
    Config {
        batch_files: usize::MAX,
        batch_bytes: usize::MAX,
        batch_delay: Duration::from_hours(1),
        erase_delay: Duration::from_hours(1),
        ..Config::default()
    }
}

/// 呼ぶ側の代わり。許可されているフォルダと、原本の今の digest を持つ。
#[derive(Default)]
pub struct Sources {
    pub allowed: Mutex<HashSet<FolderId>>,
    pub digests: Mutex<HashMap<(FolderId, RelPath), Digest>>,
    /// digest を聞かれたら、この許可を外す（検索の途中で外れた場合の再現）。
    pub revoke_during_check: Option<FolderId>,
    pub asked: Mutex<Vec<RelPath>>,
}

impl Sources {
    pub fn new(folders: &[FolderId]) -> Self {
        Self {
            allowed: Mutex::new(folders.iter().copied().collect()),
            ..Self::default()
        }
    }

    pub fn set(&self, folder: FolderId, file: &SourceFile) {
        self.digests
            .lock()
            .unwrap()
            .insert((folder, file.path.clone()), file.digest);
    }
}

impl SourceCheck for Sources {
    fn folder_allowed(&self, folder: FolderId) -> bool {
        self.allowed.lock().unwrap().contains(&folder)
    }

    fn current_digest(&self, folder: FolderId, path: &RelPath) -> Option<Digest> {
        self.asked.lock().unwrap().push(path.clone());
        if let Some(f) = self.revoke_during_check {
            self.allowed.lock().unwrap().remove(&f);
        }
        self.digests
            .lock()
            .unwrap()
            .get(&(folder, path.clone()))
            .copied()
    }
}

pub fn put(index: &DesktopIndex, sources: &Sources, folder: FolderId, file: &SourceFile) {
    index.put(folder, file).unwrap();
    sources.set(folder, file);
}

pub fn search(
    index: &DesktopIndex,
    sources: &Sources,
    target: SearchTarget,
    query: &str,
) -> SearchOutcome {
    index
        .search(
            &SearchRequest {
                folders: &[A, B],
                query,
                target,
                limit: 50,
            },
            sources,
        )
        .unwrap()
}

/// 当たったファイルのパス（点数の順）。
pub fn found(
    index: &DesktopIndex,
    sources: &Sources,
    target: SearchTarget,
    query: &str,
) -> Vec<String> {
    search(index, sources, target, query)
        .hits
        .iter()
        .map(|h| h.path.as_str().to_owned())
        .collect()
}
