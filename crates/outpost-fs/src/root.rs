use std::fmt;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::error::{Error, Limit, Result};
use crate::path::RelPath;
use crate::policy::{classify, judge, Allowed, EntryKind, Facts, FileId, Limits};
use crate::sys;

/// 許可したフォルダ。
///
/// 開いている間はフォルダのハンドルを持ち続け、操作のたびに、最初に渡されたパスが今も同じフォルダを指すかを
/// 確かめる。複製は同じハンドルを共有する。
#[derive(Clone)]
pub struct Root {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    handle: File,
    id: FileId,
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
        let handle = sys::open_root(&path)?;
        let facts = sys::facts(&handle)?;
        if judge(&facts, facts.id.volume)? != Allowed::Dir {
            return Err(Error::NotADirectory);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                handle,
                id: facts.id,
                limits,
            }),
        })
    }

    pub fn metadata(&self, path: &RelPath) -> Result<Meta> {
        let (facts, allowed) = self.inner.probe(path)?;
        self.inner.confirm(path, facts.id)?;
        Ok(Meta::new(&facts, allowed))
    }

    /// ファイルを読み取り用に開く。
    pub fn open_file(&self, path: &RelPath) -> Result<OpenFile> {
        let (parent, name) = self.inner.parent_of(path)?.ok_or(Error::NotAFile)?;
        let parent = parent.as_ref().unwrap_or(&self.inner.handle);
        // 開く前に調べる。パイプで待たされる、読むだけでダウンロードが始まる、といった副作用を避けるため。
        let before = sys::probe(parent, name)?;
        self.inner.expect(&before, Allowed::File)?;
        // 調べてから開くまでに差し替えられるので、判定は開いたハンドルでやり直す。
        let handle = sys::open_file(parent, name)?;
        let facts = sys::facts(&handle)?;
        self.inner.expect(&facts, Allowed::File)?;
        self.inner.confirm(path, facts.id)?;
        Ok(OpenFile {
            root: self.clone(),
            path: path.clone(),
            handle,
            meta: Meta::new(&facts, Allowed::File),
        })
    }

    /// フォルダの中を、[`Limits::page_entries`] 件ずつ返す一覧を始める。
    pub fn list(&self, path: &RelPath) -> Result<Listing> {
        let handle = match self.inner.parent_of(path)? {
            None => sys::open_list(&self.inner.handle, None)?,
            Some((parent, name)) => {
                let parent = parent.as_ref().unwrap_or(&self.inner.handle);
                self.inner
                    .expect(&sys::probe(parent, name)?, Allowed::Dir)?;
                sys::open_list(parent, Some(name))?
            }
        };
        let facts = sys::facts(&handle)?;
        self.inner.expect(&facts, Allowed::Dir)?;
        self.inner.confirm(path, facts.id)?;
        Ok(Listing {
            root: self.clone(),
            path: path.clone(),
            id: facts.id,
            reader: sys::DirReader::new(handle)?,
            returned: 0,
            finished: false,
            failed: None,
        })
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

    /// 最後の要素の 1 つ手前までを、1 段ずつ開く。
    ///
    /// 親のハンドル（`None` は許可したフォルダそのもの）と、最後の要素の名前を返す。`path` が許可した
    /// フォルダそのものなら `None`。
    fn parent_of<'p>(&self, path: &'p RelPath) -> Result<Option<(Option<File>, &'p str)>> {
        self.check_root()?;
        let Some((last, parents)) = path.components().split_last() else {
            return Ok(None);
        };
        let mut current: Option<File> = None;
        for name in parents {
            let parent = current.as_ref().unwrap_or(&self.handle);
            self.expect(&sys::probe(parent, name)?, Allowed::Dir)?;
            let next = sys::open_dir(parent, name)?;
            self.expect(&sys::facts(&next)?, Allowed::Dir)?;
            current = Some(next);
        }
        Ok(Some((current, last)))
    }

    fn probe(&self, path: &RelPath) -> Result<(Facts, Allowed)> {
        let facts = match self.parent_of(path)? {
            None => sys::facts(&self.handle)?,
            Some((parent, name)) => sys::probe(parent.as_ref().unwrap_or(&self.handle), name)?,
        };
        let allowed = self.judge(&facts)?;
        Ok((facts, allowed))
    }

    /// もう一度たどって、`id` に着くか。
    ///
    /// ハンドルを開いた後に途中のフォルダごと外へ移されると、同じハンドルが外の中身を返すようになる。
    /// 返す直前にここを通し、読んだ実体が今も許可したフォルダの中にあると確かめる。
    fn confirm(&self, path: &RelPath, id: FileId) -> Result<()> {
        match self.probe(path) {
            Ok((facts, _)) if facts.id == id => Ok(()),
            Ok(_) | Err(Error::NotFound | Error::Link | Error::NotADirectory) => {
                Err(Error::Changed)
            }
            Err(other) => Err(other),
        }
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
        // 読んでいる間に、外と同じ実体になっていないか・外へ移されていないか。
        root.expect(&sys::facts(&self.handle)?, Allowed::File)?;
        root.confirm(&self.path, self.meta.id)?;
        Ok(buf)
    }
}

/// 一覧の 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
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
        let root = &self.root.inner;
        let mut entries = Vec::new();
        while !self.finished && entries.len() < root.limits.page_entries.max(1) {
            let Some(raw) = self.reader.next_entry()? else {
                self.finished = true;
                break;
            };
            if self.returned == root.limits.max_dir_entries {
                return Err(Error::LimitExceeded(Limit::DirEntries));
            }
            self.returned += 1;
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
        root.confirm(&self.path, self.id)?;
        Ok(Page {
            entries,
            has_more: !self.finished,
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
