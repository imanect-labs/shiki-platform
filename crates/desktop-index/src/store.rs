//! 置き場所（ディレクトリ）の扱い。フォルダごとに 1 つのディレクトリを持つ。
//!
//! ```text
//! <root>/lock          … 1 つのプロセスだけが使うためのロック
//! <root>/<フォルダの id>/  … 索引。`format` に版の印
//! <root>/new-…/        … 作りかけ（作り切ってから名前を変える）
//! <root>/old-…/        … 消している途中（名前を変えてから消す）
//! ```

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tantivy::directory::ManagedDirectory;
use tantivy::indexer::IndexWriterOptions;
use tantivy::{Index, IndexReader, IndexSettings, IndexWriter, ReloadPolicy};
use uuid::Uuid;

use crate::directory::{PrivateDirectory, META_FILE};
use crate::error::{IndexError, Result};
use crate::lock::FileLock;
use crate::schema::{self, Fields};
use crate::types::{Config, FolderId};

const LOCK_FILE: &str = "lock";
const FORMAT_FILE: &str = "format";
const NEW_PREFIX: &str = "new-";
const OLD_PREFIX: &str = "old-";

pub(crate) struct Store {
    root: PathBuf,
    /// 持っている間、ほかのプロセスは開けない。
    _lock: FileLock,
    /// `root` の中の作成・改名・削除を、まだディスクに確定していないかもしれない。同期に成功するまで真のままにし、
    /// 次の操作でやり直す。前のプロセスが確定する前に終わったかもしれないので、開いたときは真。
    unsynced: AtomicBool,
}

impl Store {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        // ロックのファイルは、置き場所を作ったことを確定した後に作る。無ければ、確定の前に失敗したか落ちている。
        let confirmed = root.join(LOCK_FILE).exists();
        create_private_dir(root)?;
        if !confirmed {
            sync_ancestors(root)?;
        }
        let lock = FileLock::try_acquire(&root.join(LOCK_FILE))
            .map_err(IndexError::io("ロックの取得"))?
            .ok_or(IndexError::InUse)?;
        Ok(Self {
            root: root.to_owned(),
            _lock: lock,
            unsynced: AtomicBool::new(true),
        })
    }

    fn dir(&self, folder: FolderId) -> PathBuf {
        self.root.join(folder.to_string())
    }

    /// ディレクトリの名前の一覧。
    fn names(&self) -> Result<Vec<String>> {
        let op = "置き場所の一覧";
        fs::read_dir(&self.root)
            .map_err(IndexError::io(op))?
            .map(|e| Ok(e.map_err(IndexError::io(op))?.file_name()))
            .filter_map(|n| n.map(|n| n.into_string().ok()).transpose())
            .collect()
    }

    pub(crate) fn folders(&self) -> Result<Vec<FolderId>> {
        let mut out: Vec<_> = self
            .names()?
            .iter()
            .filter_map(|n| {
                Uuid::try_parse(n)
                    .ok()
                    .map(FolderId)
                    .filter(|f| f.to_string() == *n)
            })
            .collect();
        out.sort_unstable();
        Ok(out)
    }

    /// `root` の中の変更をディスクに確定する。確定済みなら何もしない。
    pub(crate) fn sync_root(&self) -> Result<()> {
        if self.unsynced.load(Ordering::Relaxed) {
            sync_dir(&self.root)?;
            self.unsynced.store(false, Ordering::Relaxed);
        }
        Ok(())
    }

    /// 前に落ちたときの作りかけ・消しかけを片付ける。
    pub(crate) fn sweep(&self) -> Result<()> {
        let mut result = Ok(());
        for name in self.names()? {
            if name.starts_with(NEW_PREFIX) || name.starts_with(OLD_PREFIX) {
                self.unsynced.store(true, Ordering::Relaxed);
                result = result.and(erase_dir(&self.root.join(name)));
            }
        }
        // 消したことを確定してから返す。直後に電源が落ちても、消した本文が戻らない。
        result.and(self.sync_root())
    }

    /// 索引をまるごと消す。中身が壊れていても消せる。無ければ何もしない。
    pub(crate) fn remove(&self, folder: FolderId) -> Result<()> {
        let old = self.root.join(format!("{OLD_PREFIX}{}", Uuid::new_v4()));
        self.unsynced.store(true, Ordering::Relaxed);
        // 先に名前を変える。途中で落ちても、消しかけの索引を開くことがない。
        match fs::rename(self.dir(folder), &old) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // 使用中のファイルがあると名前を変えられない OS がある。
            Err(_) => return Err(IndexError::EraseIncomplete),
        }
        self.sync_root()?;
        // 前に消し切れなかった分も、ここでやり直す（呼び直したときに、残っているのに成功と返さない）。
        self.sweep()
    }

    /// 開く。無ければ [`IndexError::NotIndexed`]。壊れていないかを、全部のファイルを読んで確かめる。
    pub(crate) fn open_folder(&self, folder: FolderId) -> Result<OpenIndex> {
        let dir = self.dir(folder);
        if !dir.is_dir() {
            return Err(IndexError::NotIndexed(folder));
        }
        match fs::read(dir.join(FORMAT_FILE)) {
            Ok(found) if found == schema::stamp().as_bytes() => {}
            Ok(found) if found.starts_with(b"shiki-desktop-index ") => {
                return Err(IndexError::VersionMismatch(folder))
            }
            Ok(_) => return Err(IndexError::Corrupt(folder)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(IndexError::Corrupt(folder))
            }
            Err(e) => return Err(IndexError::io("索引を開く処理")(e)),
        }
        OpenIndex::open(folder, dir)
    }

    pub(crate) fn create_folder(&self, folder: FolderId) -> Result<OpenIndex> {
        let op = "索引の作成";
        let tmp = self.root.join(format!("{NEW_PREFIX}{}", Uuid::new_v4()));
        create_private_dir(&tmp)?;
        File::create(tmp.join(FORMAT_FILE))
            .and_then(|mut f| {
                f.write_all(schema::stamp().as_bytes())?;
                f.sync_all()
            })
            .map_err(IndexError::io(op))?;
        let settings = IndexSettings {
            // 保存する本文の圧縮に、別のスレッドを使わない（スレッドの数を設定どおりにする）。
            docstore_compress_dedicated_thread: false,
            ..IndexSettings::default()
        };
        let engine = || IndexError::engine(op, folder);
        let mmap = PrivateDirectory::open(&tmp).map_err(|e| engine()(e.into()))?;
        // 開いたまま名前を変えられない OS があるので、作ったら閉じて開き直す。
        drop(Index::create(mmap, schema::schema().0, settings).map_err(engine())?);
        self.unsynced.store(true, Ordering::Relaxed);
        fs::rename(&tmp, self.dir(folder)).map_err(IndexError::io(op))?;
        self.sync_root()?;
        self.open_folder(folder)
    }
}

/// 開いている 1 フォルダの索引。
pub(crate) struct OpenIndex {
    pub(crate) folder: FolderId,
    dir: PathBuf,
    index: Index,
    pub(crate) reader: IndexReader,
    pub(crate) fields: Fields,
}

impl OpenIndex {
    fn open(folder: FolderId, dir: PathBuf) -> Result<Self> {
        let engine = || IndexError::engine("索引を開く処理", folder);
        let directory = PrivateDirectory::open(&dir).map_err(|e| engine()(e.into()))?;
        let index = Index::open(directory).map_err(engine())?;
        let (schema, fields) = schema::schema();
        if index.schema() != schema {
            return Err(IndexError::VersionMismatch(folder));
        }
        schema::register_tokenizers(&index)?;
        verify(folder, &index)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(engine())?;
        Ok(Self {
            folder,
            dir,
            index,
            reader,
            fields,
        })
    }

    pub(crate) fn verify(&self) -> Result<()> {
        verify(self.folder, &self.index)
    }

    pub(crate) fn writer(&self, config: &Config) -> Result<IndexWriter> {
        let (threads, memory) = config.writer_shape();
        let options = IndexWriterOptions::builder()
            .num_worker_threads(threads)
            .memory_budget_per_thread(memory)
            .num_merge_threads(1)
            .build();
        self.index
            .writer_with_options(options)
            .map_err(IndexError::engine("書き込みの準備", self.folder))
    }

    pub(crate) fn reload(&self) -> Result<()> {
        self.reader
            .reload()
            .map_err(IndexError::engine("索引の読み直し", self.folder))
    }

    /// 消した印の付いた文書が残っているか、使っていないファイルが残っているか。
    pub(crate) fn has_leftovers(&self) -> Result<bool> {
        Ok(self.has_deleted_docs()? || !self.unused_files()?.is_empty())
    }

    fn has_deleted_docs(&self) -> Result<bool> {
        let metas = self
            .index
            .searchable_segment_metas()
            .map_err(IndexError::engine("索引の確認", self.folder))?;
        Ok(metas.iter().any(tantivy::SegmentMeta::has_deletes))
    }

    /// 今の索引が使っていないファイル（管理用のファイルを除く）。
    fn unused_files(&self) -> Result<Vec<PathBuf>> {
        let op = "索引の確認";
        let metas = self
            .index
            .searchable_segment_metas()
            .map_err(IndexError::engine(op, self.folder))?;
        let used: HashSet<PathBuf> = metas
            .iter()
            .flat_map(tantivy::SegmentMeta::list_files)
            .collect();
        let mut unused = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(IndexError::io(op))? {
            let name = PathBuf::from(entry.map_err(IndexError::io(op))?.file_name());
            let known = [
                FORMAT_FILE,
                META_FILE,
                ".managed.json",
                ".tantivy-writer.lock",
                ".tantivy-meta.lock",
            ];
            if !used.contains(&name) && !known.iter().any(|k| name == Path::new(k)) {
                unused.push(name);
            }
        }
        Ok(unused)
    }

    /// 消した印の付いた文書を含む区分を書き直し、要らなくなったファイルを消す。
    ///
    /// `&mut self` は、検索が古いファイルを開いたままでないことの保証（Windows では、開いているファイルを消せない）。
    pub(crate) fn erase_deleted(&mut self, config: &Config) -> Result<()> {
        let op = "消した内容の消去";
        let engine = || IndexError::engine(op, self.folder);
        if self.has_deleted_docs()? {
            let mut writer = self.writer(config)?;
            // 裏のマージと取り合わないよう、書き直しはここで選んだものだけにする。
            writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
            let dirty: Vec<_> = self
                .index
                .searchable_segment_metas()
                .map_err(engine())?
                .iter()
                .filter(|m| m.has_deletes())
                .map(tantivy::SegmentMeta::id)
                .collect();
            writer.merge(&dirty).wait().map_err(engine())?;
            // 読み手が古いファイルを開いたままだと、名前が消えても中身がディスクに残る。
            self.reload()?;
            writer.garbage_collect_files().wait().map_err(engine())?;
            writer.wait_merging_threads().map_err(engine())?;
        }
        self.reload()?;
        // 途中で落ちたときの書きかけなど、索引の管理から外れたファイルも消す。
        for name in self.unused_files()? {
            match fs::remove_file(self.dir.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(IndexError::EraseIncomplete),
            }
        }
        sync_dir(&self.dir)?;
        if self.has_leftovers()? {
            return Err(IndexError::EraseIncomplete);
        }
        Ok(())
    }
}

/// ファイルが揃っていて、書いたときの検査値と合うか。
fn verify(folder: FolderId, index: &Index) -> Result<()> {
    let engine = || IndexError::engine("索引の検査", folder);
    // validate_checksum は、管理の一覧に無いファイルを黙って飛ばす。先に、一覧に揃っているかを見る。
    let directory: &ManagedDirectory = index.directory();
    let managed = directory.list_managed_files();
    for meta in index.searchable_segment_metas().map_err(engine())? {
        let missing = tantivy::index::SegmentComponent::iterator()
            .filter(|c| !matches!(c, tantivy::index::SegmentComponent::TempStore))
            .filter(|c| {
                !matches!(c, tantivy::index::SegmentComponent::Delete) || meta.has_deletes()
            })
            .any(|c| !managed.contains(&meta.relative_path(*c)));
        if missing {
            return Err(IndexError::Corrupt(folder));
        }
    }
    let damaged = index.validate_checksum().map_err(engine())?;
    if damaged.is_empty() {
        Ok(())
    } else {
        Err(IndexError::Corrupt(folder))
    }
}

/// 本人だけが読めるディレクトリを作る。既にあれば権限を絞る。
///
/// Windows では親の ACL を引き継ぐ。利用者専用の場所（`%LOCALAPPDATA%` の下など）を渡すのは呼ぶ側の役目。
fn create_private_dir(dir: &Path) -> Result<()> {
    let op = "置き場所の作成";
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(IndexError::io(op))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(IndexError::io(op))?;
    }
    Ok(())
}

fn erase_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(IndexError::EraseIncomplete),
    }
}

/// 作った置き場所そのものが、電源断で消えないようにする。どこから上を新しく作ったかは、失敗した後には分からないので、
/// 同じディスクの上位をすべて同期する。
fn sync_ancestors(root: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let op = "置き場所の確定";
        let device = |d: &Path| Ok(fs::metadata(d).map_err(IndexError::io(op))?.dev());
        let root = fs::canonicalize(root).map_err(IndexError::io(op))?;
        let own = device(&root)?;
        for dir in root.ancestors().skip(1) {
            if device(dir)? != own {
                break;
            }
            match sync_dir(dir) {
                // 読めないディレクトリは、このプロセスが作ったものではない。
                Ok(())
                | Err(IndexError::Io {
                    kind: io::ErrorKind::PermissionDenied,
                    ..
                }) => {}
                Err(e) => return Err(e),
            }
        }
    }
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

/// 名前の変更・削除をディスクに確定する。Windows ではディレクトリを開けないので何もしない。
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(all(test, unix))]
    tests::on_sync(dir)?;
    #[cfg(unix)]
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(IndexError::io("ディレクトリの確定"))?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{DesktopIndex, Digest, Location, Passage, RelPath, SourceFile};

    #[derive(Default)]
    struct Syncs {
        /// このディレクトリの次の同期を失敗させる。
        fail: Option<PathBuf>,
        done: Vec<PathBuf>,
    }

    thread_local! {
        static SYNCS: RefCell<Syncs> = RefCell::default();
    }

    pub(super) fn on_sync(dir: &Path) -> Result<()> {
        SYNCS.with_borrow_mut(|s| {
            if s.fail.take_if(|d| d == dir).is_some() {
                return Err(IndexError::Internal {
                    op: "同期（試験）"
                });
            }
            s.done.push(dir.to_owned());
            Ok(())
        })
    }

    fn fail_next(dir: &Path) {
        SYNCS.with_borrow_mut(|s| {
            s.fail = Some(dir.to_owned());
            s.done.clear();
        });
    }

    fn synced(dir: &Path) -> bool {
        SYNCS.with_borrow(|s| s.done.iter().any(|d| d == dir))
    }

    const A: FolderId = FolderId(Uuid::from_u128(1));

    fn source() -> SourceFile {
        let location = Location {
            page: None,
            start: 0,
            end: 2,
        };
        SourceFile {
            path: RelPath::parse("a.txt").unwrap(),
            digest: Digest([0; 32]),
            passages: vec![Passage {
                location,
                text: "売上".into(),
            }],
        }
    }

    fn setup() -> (tempfile::TempDir, PathBuf, DesktopIndex) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let index = DesktopIndex::open(&root, Config::default()).unwrap();
        index.put(A, &source()).unwrap();
        index.commit().unwrap();
        (tmp, root, index)
    }

    type Operation = fn(&DesktopIndex) -> Result<()>;

    /// 同期に失敗した操作は、呼び直すと、消すものが残っていなくても同期してから成功を返す。
    #[test]
    fn failed_sync_is_retried_until_it_succeeds() {
        let operations: [Operation; 2] = [|i| i.remove_folder(A), DesktopIndex::remove_all];
        for operation in operations {
            let (_tmp, root, index) = setup();
            fail_next(&root);
            assert!(operation(&index).is_err());
            operation(&index).unwrap();
            assert!(synced(&root));
        }
    }

    /// 消しかけを消した後の同期に失敗したら、その名前がもう無くても、次の仕事が同期する。
    #[test]
    fn failed_sync_after_sweeping_is_retried() {
        let operations: [Operation; 2] = [DesktopIndex::maintain, DesktopIndex::erase_deleted];
        for operation in operations {
            let (_tmp, root, index) = setup();
            drop(index);
            let old = root.join("old-x");
            fs::create_dir(&old).unwrap();
            fail_next(&root);
            // 開くときの掃除の失敗では、使えなくしない。
            let index = DesktopIndex::open(&root, Config::default()).unwrap();
            assert!(!old.exists() && !synced(&root));
            operation(&index).unwrap();
            assert!(synced(&root));

            fs::create_dir(&old).unwrap();
            fail_next(&root);
            assert!(operation(&index).is_err());
            assert!(!old.exists() && !synced(&root));
            operation(&index).unwrap();
            assert!(synced(&root));
        }
    }

    /// 新しいフォルダの作成を確定できていないうちは、書けたと返さない。
    #[test]
    fn writes_wait_until_the_new_folder_is_synced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let index = DesktopIndex::open(&root, Config::default()).unwrap();
        fail_next(&root);
        assert!(index.put(A, &source()).is_err());
        assert!(!synced(&root));
        index.put(A, &source()).unwrap();
        index.commit().unwrap();
        assert!(synced(&root));
    }

    /// 置き場所を作った後の同期に失敗したら、置き場所が残っていても、開き直すときに同期する。
    #[test]
    fn creating_the_root_is_synced_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("one/two");
        for parent in [base.join("one"), base.clone()] {
            fail_next(&parent);
            assert!(DesktopIndex::open(&root, Config::default()).is_err());
            assert!(root.exists());
        }
        fail_next(Path::new("なし"));
        DesktopIndex::open(&root, Config::default()).unwrap();
        assert!(synced(&base.join("one")) && synced(&base));
    }
}
