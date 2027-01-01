use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::error::{Error, Limit, Result};
use crate::path::RelPath;
use crate::policy::{classify, judge, Allowed, Class, EntryKind, Facts, FileId, Limits};
use crate::sys;
use crate::trail::{Trail, ATTEMPTS, SETTLE};

/// 許可したフォルダ。
///
/// 開いている間はフォルダのハンドルを持ち続け、操作のたびに、最初に渡されたパスが今も同じフォルダを指すかを
/// 確かめる。複製は同じハンドルを共有する。
#[derive(Clone)]
pub struct Root {
    inner: Arc<Inner>,
}

struct Inner {
    /// 渡されたパス。上のフォルダにリンクを含むことがある。
    path: PathBuf,
    /// リンクを解いたパス。
    real: PathBuf,
    /// `real` の道筋で、確かめ始めるフォルダと、そこから許可したフォルダまでの名前。
    top: PathBuf,
    names: Vec<OsString>,
    handle: File,
    id: FileId,
    /// 許可したフォルダの上の段にある、別のボリューム（macOS の `/` など）。種類を確かめたハンドルごと持つ。
    /// 開いている間は、その番号が別のボリュームに使い回されない。
    other_volumes: Vec<(u64, File)>,
    limits: Limits,
}

impl fmt::Debug for Root {
    // 絶対パスをログに出さない。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Root").finish_non_exhaustive()
    }
}

/// ファイル・フォルダの情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    /// ファイルの大きさ（バイト）。フォルダでは 0。
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub id: FileId,
}

impl Meta {
    fn new(facts: &Facts, allowed: Allowed) -> Self {
        let is_dir = allowed == Allowed::Dir;
        Self {
            is_dir,
            size: if is_dir { 0 } else { facts.size },
            modified: facts.modified,
            id: facts.id,
        }
    }
}

impl Root {
    /// 許可するフォルダを、絶対パスで開く。フォルダそのものがリンクなら断る。
    pub fn open(path: &Path, limits: Limits) -> Result<Self> {
        let path = normalize_root(path)?;
        let _no_download = sys::NoDownload::new()?;
        let handle = sys::open_root(&path)?;
        let facts = sys::facts(&handle)?;
        if judge(&facts, facts.id.volume)? != Allowed::Dir {
            return Err(Error::NotADirectory);
        }
        let real = sys::real_path(&path)?;
        sys::refuse_blocking_mounts(&real)?;
        sys::check_filesystem(&handle)?;
        let (top, names) = sys::steps_to(&real);
        let mut inner = Inner {
            path,
            real,
            top,
            names,
            handle,
            id: facts.id,
            other_volumes: Vec::new(),
            limits,
        };
        inner.verify_other_volumes()?;
        // 操作のたびに要る条件を、ここで確かめる。開けたのに何も読めない、を防ぐ。
        inner.walk_to_root()?;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    pub fn metadata(&self, path: &RelPath) -> Result<Meta> {
        self.inner.guarded(path, None, Repeat::Yes, |trail| {
            let facts = trail.leaf();
            Ok(Meta::new(facts, self.inner.judge(facts)?))
        })
    }

    /// ファイルを読み取り用に開く。
    pub fn open_file(&self, path: &RelPath) -> Result<OpenFile> {
        let Some(name) = path.components().last() else {
            return Err(Error::NotAFile);
        };
        let (handle, facts) = self.inner.guarded(path, None, Repeat::Yes, |trail| {
            // 開く前に調べる。パイプで待たされる、読むだけでダウンロードが始まる、といった副作用を避けるため。
            self.inner.expect(trail.leaf(), Allowed::File)?;
            // 調べてから開くまでに差し替えられるので、判定は開いたハンドルでやり直す。
            let handle = sys::open_file(trail.parent(&self.inner.handle), name)?;
            let facts = sys::facts(&handle)?;
            self.inner.expect(&facts, Allowed::File)?;
            same_item(trail.leaf(), &facts)?;
            Ok((handle, facts))
        })?;
        Ok(OpenFile {
            root: self.clone(),
            path: path.clone(),
            handle,
            meta: Meta::new(&facts, Allowed::File),
        })
    }

    /// フォルダの中を、[`Limits::page_entries`] 件ずつ返す一覧を始める。
    pub fn list(&self, path: &RelPath) -> Result<Listing> {
        let name = path.components().last().map(String::as_str);
        let (reader, id) = self.inner.guarded(path, None, Repeat::Yes, |trail| {
            self.inner.expect(trail.leaf(), Allowed::Dir)?;
            let handle = sys::open_list(trail.parent(&self.inner.handle), name)?;
            let facts = sys::facts(&handle)?;
            self.inner.expect(&facts, Allowed::Dir)?;
            same_item(trail.leaf(), &facts)?;
            Ok((sys::DirReader::new(handle)?, facts.id))
        })?;
        Ok(Listing {
            root: self.clone(),
            path: path.clone(),
            id,
            reader,
            returned: 0,
            finished: false,
            failed: None,
        })
    }
}

/// 途中で動きがあったときに、やり直せる処理か。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Yes,
    No,
}

fn same_item(a: &Facts, b: &Facts) -> Result<()> {
    if a.id == b.id {
        Ok(())
    } else {
        Err(Error::Changed)
    }
}

/// 一度は着けた場所に着けなくなったのは、「無い」のではなく「途中で動いた」。
fn moved(error: Error) -> Error {
    match error {
        Error::NotFound | Error::Link | Error::NotADirectory => Error::Changed,
        other => other,
    }
}

impl Inner {
    /// 最初に渡されたパスが、今も同じフォルダを指しているか。
    fn check_root(&self) -> Result<()> {
        let now = sys::open_root(&self.path)
            .and_then(|handle| sys::facts(&handle))
            .map_err(|e| match e {
                Error::NotFound | Error::Link | Error::NotADirectory => Error::RootUnavailable,
                other => other,
            })?;
        if now.id == self.id {
            Ok(())
        } else {
            Err(Error::RootUnavailable)
        }
    }

    fn judge(&self, facts: &Facts) -> Result<Allowed> {
        judge(facts, self.id.volume)
    }

    fn expect(&self, facts: &Facts, want: Allowed) -> Result<()> {
        match (self.judge(facts)?, want) {
            (Allowed::File, Allowed::Dir) => Err(Error::NotADirectory),
            (Allowed::Dir, Allowed::File) => Err(Error::NotAFile),
            _ => Ok(()),
        }
    }

    /// 許可したフォルダまでの各段を、上から順に、**親のハンドルから**リンクをたどらずに開いて `visit` に渡す。
    ///
    /// 段ごとに絶対パスで調べ直すと、間に差し替えられたとき、別の道筋を混ぜて見ることになる。
    fn each_step(&self, mut visit: impl FnMut(&File) -> Result<()>) -> Result<()> {
        let mut dir = sys::open_top(&self.top)?;
        visit(&dir)?;
        for name in &self.names {
            #[cfg(test)]
            tests::between_steps();
            dir = sys::open_step(&dir, name)?;
            visit(&dir)?;
        }
        Ok(())
    }

    /// 上の段にある別のボリュームも、確かめたファイルシステムかを調べる。
    ///
    /// 種類はボリュームごとに決まるので、ボリュームの番号と一緒に、**同じハンドルから**取る。道筋をたどるときは、
    /// ここで確かめた番号だけを通す（`step`）。
    fn verify_other_volumes(&mut self) -> Result<()> {
        let mut others: Vec<(u64, File)> = Vec::new();
        self.each_step(|dir| {
            let volume = sys::facts(dir)?.id.volume;
            if volume != self.id.volume && others.iter().all(|(v, _)| *v != volume) {
                sys::check_filesystem(dir)?;
                others.push((volume, dir.try_clone().map_err(|e| sys::from_io(&e))?));
            }
            Ok(())
        })?;
        self.other_volumes = others;
        Ok(())
    }

    fn is_verified(&self, volume: u64) -> bool {
        volume == self.id.volume || self.other_volumes.iter().any(|(v, _)| *v == volume)
    }

    /// 許可したフォルダまでの 1 段。
    fn step(&self, dir: &File) -> Result<Facts> {
        let facts = sys::facts(dir)?;
        if facts.class == Class::Dir && self.is_verified(facts.id.volume) {
            Ok(facts)
        } else {
            Err(Error::RootUnavailable)
        }
    }

    /// 許可したフォルダまでの道筋。
    ///
    /// 許可したフォルダ自身や、その上のフォルダが外へ移されて戻された場合も、見つけられるようにする。
    fn walk_to_root(&self) -> Result<Trail> {
        self.check_root()?;
        let mut trail: Option<Trail> = None;
        self.each_step(|dir| match trail.as_mut() {
            None => {
                trail = Some(Trail::start(|| self.step(dir))?);
                Ok(())
            }
            Some(trail) => trail.pass(|| self.step(dir)),
        })
        .map_err(|e| match e {
            Error::NotFound | Error::Link | Error::NotADirectory => Error::RootUnavailable,
            other => other,
        })?;
        match trail {
            Some(trail) if trail.leaf().id == self.id => Ok(trail),
            _ => Err(Error::RootUnavailable),
        }
    }

    /// 許可したフォルダから `path` まで、1 段ずつたどる。最後の要素は、開かずに調べるだけ。
    fn walk(&self, path: &RelPath) -> Result<Trail> {
        let mut trail = self.walk_to_root()?;
        let Some((last, parents)) = path.components().split_last() else {
            return Ok(trail);
        };
        for name in parents {
            let parent = trail.parent(&self.handle);
            self.expect(&sys::probe(parent, name)?, Allowed::Dir)?;
            let dir = sys::open_dir(parent, name)?;
            trail.enter(dir, |dir| {
                let facts = sys::facts(dir)?;
                self.expect(&facts, Allowed::Dir)?;
                Ok(facts)
            })?;
        }
        trail.finish(|parent| {
            let facts = sys::probe(parent.unwrap_or(&self.handle), last)?;
            self.judge(&facts)?;
            Ok(facts)
        })?;
        Ok(trail)
    }

    /// `work` の間ずっと、`path` が許可したフォルダの中の同じ実体を指していたときだけ、結果を返す。
    ///
    /// ハンドルを開いた後に、途中のフォルダごと外へ移されると、同じハンドルが外の中身を返す。元の場所へ
    /// 戻されると、後から見ても同じ実体なので、番号を比べるだけでは分からない。そこで `work` の前と後に
    /// たどり、間に移動が無かったことを [`Trail::unmoved_until`] で確かめる。分からなければ結果を捨てる。
    ///
    /// `id` は、前に開いた実体。今もそこにあるかを、`work` の前に確かめる。
    fn guarded<T>(
        &self,
        path: &RelPath,
        id: Option<FileId>,
        repeat: Repeat,
        mut work: impl FnMut(&Trail) -> Result<T>,
    ) -> Result<T> {
        let _no_download = sys::NoDownload::new()?;
        sys::refuse_blocking_mounts(&self.real)?;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(SETTLE);
            }
            let before = self
                .walk(path)
                .map_err(|e| if id.is_some() { moved(e) } else { e })?;
            if id.is_some_and(|id| id != before.leaf().id) {
                return Err(Error::Changed);
            }
            if !before.is_settled() {
                continue;
            }
            let value = work(&before)?;
            let after = self.walk(path).map_err(moved)?;
            if !before.same_items(&after) {
                return Err(Error::Changed);
            }
            if before.unmoved_until(&after) {
                return Ok(value);
            }
            if repeat == Repeat::No {
                break;
            }
        }
        Err(Error::Changed)
    }
}

/// 読み取り用に開いたファイル。
pub struct OpenFile {
    root: Root,
    path: RelPath,
    handle: File,
    meta: Meta,
}

impl fmt::Debug for OpenFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenFile")
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

impl OpenFile {
    /// 開いたときの情報。
    pub fn metadata(&self) -> Meta {
        self.meta
    }

    /// `offset` から最大 `len` バイトを読む。ファイルの終わりに達したら、短く（空も含む）返す。
    ///
    /// 開いた後に、ファイルが移動・置き換えされていたら [`Error::Changed`]。開き直せば、新しいものを読める。
    pub fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let root = &self.root.inner;
        if len > root.limits.max_read_bytes {
            return Err(Error::LimitExceeded(Limit::ReadBytes));
        }
        root.guarded(&self.path, Some(self.meta.id), Repeat::Yes, |_| {
            let before = sys::facts(&self.handle)?;
            root.expect(&before, Allowed::File)?;
            let rest = usize::try_from(before.size.saturating_sub(offset)).unwrap_or(usize::MAX);
            let mut buf = vec![0; len.min(rest)];
            let mut filled = 0;
            while filled < buf.len() {
                let n = sys::read_at(&self.handle, &mut buf[filled..], offset + filled as u64)?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            buf.truncate(filled);
            // 読んでいる間に、外からも参照されるようになっていないか。
            root.expect(&sys::facts(&self.handle)?, Allowed::File)?;
            Ok(buf)
        })
    }
}

/// 一覧の 1 件。`Debug` には名前を出さない（ログに漏らさないため）。
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    /// ディスク上の名前。正規化（NFC / NFD）も、大文字・小文字も変えない。
    pub name: String,
    /// 名前が Unicode として正しくなく、置き換え文字を入れた。この名前では開けない。
    pub name_is_lossy: bool,
    pub kind: EntryKind,
    /// ファイルの大きさ（バイト）。ファイル以外では 0。
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("kind", &self.kind)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// 続きがあるかもしれない。`true` でも、次のページが空のことはある。
    pub has_more: bool,
}

/// 進行中の一覧。順番は OS 任せで、並べ替えない（全件をメモリに載せないため）。
pub struct Listing {
    root: Root,
    path: RelPath,
    id: FileId,
    reader: sys::DirReader,
    returned: usize,
    finished: bool,
    failed: Option<Error>,
}

impl fmt::Debug for Listing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listing")
            .field("returned", &self.returned)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Listing {
    /// 次のページを返す。
    ///
    /// 一度失敗したら、以後も同じ理由で失敗する。読み進めた分は戻せず、続けると、抜けのある一覧を
    /// 最後まで読めたように見せてしまうため。やり直すときは [`Root::list`] から始める。
    pub fn next_page(&mut self) -> Result<Page> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let page = self.read_page();
        self.failed = page.as_ref().err().copied();
        page
    }

    fn read_page(&mut self) -> Result<Page> {
        let Self {
            root,
            path,
            id,
            reader,
            returned,
            finished,
            ..
        } = self;
        let root = &root.inner;
        // 読み進めた分は戻せないので、やり直さない。
        root.guarded(path, Some(*id), Repeat::No, |_| {
            let mut entries = Vec::new();
            while !*finished && entries.len() < root.limits.page_entries.max(1) {
                let Some(raw) = reader.next_entry()? else {
                    *finished = true;
                    break;
                };
                if *returned == root.limits.max_dir_entries {
                    return Err(Error::LimitExceeded(Limit::DirEntries));
                }
                *returned += 1;
                let volume = raw.volume.map(|own| (root.id.volume, own));
                let kind = classify(raw.class, raw.not_downloaded, volume);
                let has_size = matches!(kind, EntryKind::File | EntryKind::NotDownloaded);
                entries.push(Entry {
                    name: raw.name,
                    name_is_lossy: raw.name_is_lossy,
                    kind,
                    size: if has_size { raw.size } else { 0 },
                    modified: raw.modified,
                });
            }
            Ok(Page {
                entries,
                has_more: !*finished,
            })
        })
    }
}

/// 許可するフォルダのパスを、末尾の区切りや `.` を落とした形にする。
///
/// 末尾に `/` が残っていると、リンクをたどらない指定をしても OS がリンクをたどる。
fn normalize_root(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Error::InvalidRoot);
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(Error::InvalidRoot),
            // ネットワーク共有は、リンクの解決がサーバー側で起きるので、確かめるまで許さない。
            Component::Prefix(prefix) if !sys::is_local_disk(prefix.kind()) => {
                return Err(Error::InvalidRoot)
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
