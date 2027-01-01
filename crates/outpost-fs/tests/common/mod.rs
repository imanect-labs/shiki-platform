//! 結合テストの共通部品。準備（リンクの作成など）ができないときは、スキップせずに落とす。
#![allow(dead_code, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use shiki_outpost_fs::{Entry, Limits, RelPath, Result, Root};
use tempfile::TempDir;

/// 許可したフォルダの中のファイルの中身。
pub(crate) const INSIDE: &str = "INSIDE";
/// 外のファイルの中身。どの読み取りからも、一度も返ってはいけない。
pub(crate) const OUTSIDE: &str = "OUTSIDE-SECRET";

/// `allowed`（許可するフォルダ）と `outside`（外）を並べた一時フォルダ。
pub(crate) struct Sandbox {
    _dir: TempDir,
    pub(crate) base: PathBuf,
    pub(crate) allowed: PathBuf,
    pub(crate) outside: PathBuf,
}

impl Sandbox {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("一時フォルダ");
        let base = dir.path().to_path_buf();
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        fs::create_dir(&allowed).expect("allowed");
        fs::create_dir(&outside).expect("outside");
        fs::write(outside.join("secret.txt"), OUTSIDE).expect("secret");
        Self {
            _dir: dir,
            base,
            allowed,
            outside,
        }
    }

    pub(crate) fn root(&self) -> Root {
        Root::open(&self.allowed, Limits::default()).expect("許可したフォルダを開く")
    }

    /// 許可したフォルダの中に、途中のフォルダごとファイルを作る。
    pub(crate) fn write(&self, path: &str, content: &str) -> PathBuf {
        let full = self.allowed.join(path);
        fs::create_dir_all(full.parent().expect("親")).expect("途中のフォルダ");
        fs::write(&full, content).expect("ファイル");
        full
    }
}

pub(crate) fn rel(path: &str) -> RelPath {
    RelPath::parse(path).expect(path)
}

/// 構文の検査から読み取りまでを通す。
pub(crate) fn read(root: &Root, path: &str) -> Result<String> {
    let bytes = root
        .open_file(&RelPath::parse(path)?)?
        .read_range(0, 1024)?;
    Ok(String::from_utf8(bytes).expect("UTF-8"))
}

pub(crate) fn list_all(root: &Root, path: &RelPath) -> Result<Vec<Entry>> {
    let mut listing = root.list(path)?;
    let mut all = Vec::new();
    loop {
        let page = listing.next_page()?;
        all.extend(page.entries);
        if !page.has_more {
            return Ok(all);
        }
    }
}

pub(crate) fn entry(root: &Root, dir: &RelPath, name: &str) -> Entry {
    list_all(root, dir)
        .expect("一覧")
        .into_iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} が一覧に無い"))
}

pub(crate) fn link_file(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("シンボリックリンク");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(target, link).expect("シンボリックリンク（要: 作る権限）");
}

pub(crate) fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("シンボリックリンク");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).expect("シンボリックリンク（要: 作る権限）");
}

#[cfg(windows)]
pub(crate) fn junction(target: &Path, link: &Path) {
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        // `/` が混ざると、mklink がオプションと取り違える。
        .arg(link.components().collect::<PathBuf>())
        .arg(target.components().collect::<PathBuf>())
        .output()
        .expect("mklink");
    assert!(out.status.success(), "ジャンクションを作れない: {out:?}");
}
