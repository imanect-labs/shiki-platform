//! PC 側の検索索引のうち、全文検索の部分（docs/shiki-desktop.md §4.2.1）。
//!
//! 呼ぶ側が抽出した本文を登録し、検索でファイルと位置を引く。ファイルを読む・
//! 本文を抽出する・変更を見張る・通信することは、ここではしない。使い方と測った結果は docs/desktop/local-index.md。
//!
//! # 守ること
//!
//! - **返す内容は、必ず確認済みにする。** 本文・抜粋・ファイル名を返す公開の関数は [`DesktopIndex::search`] だけで、
//!   返す前に、フォルダの許可と原本の digest を [`SourceCheck`] に聞く。確かめられないものは返さない。
//! - **削除はファイルにも及ぶ。** Tantivy の削除は印を付けるだけなので、区分を書き直してファイルからも消す
//!   （[`DesktopIndex::remove_folder`] は戻ったとき、1 ファイルの削除と入れ替えは
//!   [`Config::erase_delay`] の後の [`DesktopIndex::maintain`] で）。
//! - **自分では直さない。** 索引は原本から復元できるので、壊れた・版が違うときはエラーで返す。呼ぶ側が
//!   [`DesktopIndex::remove_folder`] の後に入れ直す。
//! - **エラーと Debug に、本文・検索語・パスを出さない。** このクレート自身はログを出さない。
//!
//! # ロック
//!
//! 取る順は「書き込み口 → フォルダの表 → フォルダの中身」。呼ぶ側の [`SourceCheck`] は、どのロックも持たずに呼ぶ。

mod batch;
mod directory;
mod error;
mod lock;
mod schema;
mod search;
mod snippet;
mod store;
mod types;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use tantivy::IndexWriter;

use batch::Writer;
pub use error::{IndexError, Result};
use store::{OpenIndex, Store};
pub use types::{
    Config, Digest, Excerpt, FolderId, Hit, Location, Passage, RelPath, SearchOutcome,
    SearchRequest, SearchTarget, SourceCheck, SourceFile, WriteState, MAX_FILE_BYTES, MAX_HITS,
    MAX_PASSAGE_BYTES, MAX_PATH_BYTES, MAX_QUERY_CHARS,
};

/// 開いている 1 フォルダ。
struct Folder {
    id: FolderId,
    /// 消したら `None`（ファイルを閉じてから消すため、持っている側が残っていても中身は手放す）。
    state: RwLock<Option<OpenIndex>>,
    /// 消した内容がファイルに残っていれば、それを消す時刻。
    erase_at: Mutex<Option<Instant>>,
}

impl Folder {
    fn is_removed(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    }

    fn with<T>(&self, f: impl FnOnce(&OpenIndex) -> Result<T>) -> Result<T> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        f(state.as_ref().ok_or(IndexError::NotIndexed(self.id))?)
    }

    /// 書いた後の後始末。読み手を開き直し、消した内容が残っていれば、`delay` の後に消すことにする
    /// （もう決まっていれば、早めも遅らせもしない）。
    fn after_write(&self, config: &Config) -> Result<()> {
        let reloaded = self.with(OpenIndex::reload);
        // 読み直しに失敗しても、消す予定は必ず付ける。
        reloaded.and(self.schedule_erase(config.erase_delay))
    }

    fn schedule_erase(&self, delay: Duration) -> Result<()> {
        // 調べられないときは、残っているものとして扱う。
        let left = self.with(OpenIndex::has_leftovers);
        let mut at = lock(&self.erase_at);
        *at = match left {
            Ok(false) => None,
            // 足せないほど長い `delay` は「自動では消さない」になる。
            _ => at.or_else(|| Instant::now().checked_add(delay)),
        };
        left.map(drop)
    }
}

/// PC 側の全文検索の索引。複数のスレッドから使える。
///
/// 閉じるときは [`commit`](Self::commit) を呼ぶ。呼ばずに捨てると、溜めている分は失われる。
pub struct DesktopIndex {
    config: Config,
    writer: Mutex<Writer>,
    folders: Mutex<HashMap<FolderId, Arc<Folder>>>,
    /// 前のプロセスの消し残しを、全フォルダについて調べたか。
    leftovers_checked: AtomicBool,
    /// 上で調べたときに、壊れているか版が違って開けなかったフォルダ。消した本文が残っているかもしれないので、消される
    /// まで `maintain` が知らせ続ける。
    unusable: Mutex<BTreeMap<FolderId, IndexError>>,
    /// 置き場所のロックを持つ。フィールドは宣言の順に捨てられるので、最後に置く。先に放すと、書き込みのスレッドが
    /// 終わる前に、別のプロセスが同じ場所を開けてしまう。
    store: Store,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // 途中で panic した操作の結果は、溜めた分を捨てる・開き直すで回復できる。
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DesktopIndex {
    /// 置き場所を開く。無ければ作る。前に落ちたときの作りかけ・消しかけは片付ける。
    ///
    /// `root` はこの索引だけが使うディレクトリにする。本文が入るので、OS の利用者本人だけが読める場所に置き、
    /// バックアップと同期の対象から外す。Unix では 0700 にするが、Windows では親の設定を引き継ぐので、
    /// 利用者専用の場所を渡す。
    ///
    /// # Errors
    /// 別のプロセスが使っている、ファイルを操作できない。
    pub fn open(root: &Path, config: Config) -> Result<Self> {
        let store = Store::open(root)?;
        // 消せないものが残っていても、使えなくはしない。`maintain` がやり直して知らせる。
        drop(store.sweep());
        Ok(Self {
            store,
            config,
            writer: Mutex::new(Writer::default()),
            folders: Mutex::new(HashMap::new()),
            leftovers_checked: AtomicBool::new(false),
            unusable: Mutex::new(BTreeMap::new()),
        })
    }

    /// 索引のあるフォルダ。許可を外したまま残っているものを見つけて消すために使う。
    ///
    /// # Errors
    /// 置き場所を読めない。
    pub fn folders(&self) -> Result<Vec<FolderId>> {
        self.store.folders()
    }

    /// ファイルを入れる。同じパスのものがあれば入れ替える。フォルダの索引が無ければ作る。
    ///
    /// # Errors
    /// 失敗したら、このフォルダに溜めていた分は捨てる。最後に [`WriteState::Committed`] が返った後の分を入れ直す
    /// （入力の上限を超えたときだけは、何も捨てない）。溜めるのは同時に 1 フォルダ分なので、別のフォルダに溜めていた
    /// 分を先に書こうとして失敗したときも、ここでエラーになる。
    pub fn put(&self, folder: FolderId, file: &SourceFile) -> Result<WriteState> {
        let bytes = file.weight()?;
        self.write(folder, bytes, true, |index, writer| {
            writer.delete_term(index.fields.key(&file.path));
            for doc in index.fields.documents(file) {
                writer
                    .add_document(doc)
                    .map_err(IndexError::engine("書き込み", folder))?;
            }
            Ok(())
        })
    }

    /// ファイルを消す。無ければ何もしない。
    ///
    /// # Errors
    /// [`put`](Self::put) と同じ。
    pub fn remove(&self, folder: FolderId, path: &RelPath) -> Result<WriteState> {
        self.write(folder, 0, false, |index, writer| {
            writer.delete_term(index.fields.key(path));
            Ok(())
        })
    }

    fn write(
        &self,
        folder: FolderId,
        bytes: usize,
        create: bool,
        op: impl FnOnce(&OpenIndex, &IndexWriter) -> Result<()>,
    ) -> Result<WriteState> {
        let mut writer = lock(&self.writer);
        writer.report_loss()?;
        let result = self.write_locked(&mut writer, folder, bytes, create, op);
        if result.is_err() {
            // この失敗は、いま入れた側に返す。もう一度は伝えない。
            drop(writer.report_loss());
        }
        result
    }

    fn write_locked(
        &self,
        writer: &mut Writer,
        folder: FolderId,
        bytes: usize,
        create: bool,
        op: impl FnOnce(&OpenIndex, &IndexWriter) -> Result<()>,
    ) -> Result<WriteState> {
        if !writer.is_open_for(folder) {
            writer.finish(&self.config)?;
            let folder = match self.folder(folder, create) {
                // 索引の無いフォルダからの削除。することが無い。ほかの操作の失敗をここに混ぜないよう、開くときだけ見る。
                Err(IndexError::NotIndexed(_)) if !create => return Ok(WriteState::Committed),
                other => other?,
            };
            // フォルダの作成を確定できていなければ、書けたと返さない。
            self.store.sync_root()?;
            writer.open(folder, &self.config)?;
        }
        writer.stage(bytes, op)?;
        if writer.is_due(&self.config) {
            writer.commit(&self.config)?;
            return Ok(WriteState::Committed);
        }
        Ok(WriteState::Pending)
    }

    /// 溜めた分をすぐに書く。
    ///
    /// # Errors
    /// 書けなかった。溜めた分は捨てる。[`maintain`](Self::maintain) など、ほかの操作のついでに書こうとして失うことも
    /// あり、そのときは、次に呼んだ `put`・`remove`・`commit` がその失敗を返す。
    pub fn commit(&self) -> Result<()> {
        let mut writer = lock(&self.writer);
        writer.report_loss()?;
        let result = writer.finish(&self.config);
        drop(writer.report_loss());
        result
    }

    /// 時間の来た仕事をする。呼ぶ側が、数秒おきに呼ぶ（このクレートは自分のタイマーを持たない）。
    ///
    /// 溜めてから [`Config::batch_delay`] が過ぎた分を書き、消してから [`Config::erase_delay`] が過ぎた内容を
    /// ファイルからも消す。最初の 1 回は、全フォルダを開いて前のプロセスの消し残しを調べ、その場で消す。
    ///
    /// # Errors
    /// 書けなかった、消し切れなかった、壊れているか版が違って消した内容を調べられないフォルダがある（最初の失敗を返す。
    /// [`IndexError::needs_rebuild`] なら、そのフォルダを [`remove_folder`](Self::remove_folder) で消すまで返し続ける）。失敗しても、ほかの仕事は済ませてある。消し残しは、次に
    /// 呼んだときにやり直す。
    pub fn maintain(&self) -> Result<()> {
        let mut writer = lock(&self.writer);
        let mut result = self.store.sweep();
        if writer.is_overdue(&self.config) {
            result = result.and(writer.finish(&self.config));
        }
        if !self.leftovers_checked.load(Ordering::Relaxed) {
            let checked = self.open_all();
            self.leftovers_checked
                .store(checked.is_ok(), Ordering::Relaxed);
            result = result.and(checked);
        }
        let open: Vec<_> = lock(&self.folders).values().cloned().collect();
        for folder in open {
            if lock(&folder.erase_at).is_some_and(|t| t <= Instant::now()) {
                if writer.is_open_for(folder.id) {
                    result = result.and(writer.finish(&self.config));
                }
                result = result.and(self.erase(&folder));
            }
        }
        match lock(&self.unusable).values().next() {
            Some(e) => result.and(Err(e.clone())),
            None => result,
        }
    }

    /// すべてのフォルダを開く。壊れた・版の違うフォルダは、何度試しても開けないので、覚えておいて先へ進む。
    fn open_all(&self) -> Result<()> {
        let mut result = Ok(());
        for id in self.store.folders()? {
            match self.folder(id, false) {
                Ok(_) => {}
                Err(e) if e.needs_rebuild() => {
                    lock(&self.unusable).insert(id, e);
                }
                Err(e) => result = result.and(Err(e)),
            }
        }
        result
    }

    /// 消した・入れ替えた内容を、すべてのフォルダのファイルから今すぐ消す。
    ///
    /// # Errors
    /// 書けない、開けない・消し切れないフォルダがあった（最初の失敗を返す）。ほかのフォルダは消し終えている。
    pub fn erase_deleted(&self) -> Result<()> {
        let mut writer = lock(&self.writer);
        let mut result = writer.finish(&self.config).and(self.store.sweep());
        for id in self.store.folders()? {
            let erased = self.folder(id, false).and_then(|f| self.erase(&f));
            result = result.and(erased);
        }
        result
    }

    /// 書き込み口を持ったまま（ほかに書いているものが無い状態で）呼ぶ。
    fn erase(&self, folder: &Folder) -> Result<()> {
        let mut state = folder.state.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = state.as_mut() {
            index.erase_deleted(&self.config)?;
        }
        *lock(&folder.erase_at) = None;
        Ok(())
    }

    /// フォルダの索引をまるごと消す。戻ったとき、ファイルにも残っていない。壊れた索引・版の違う索引にも使える。
    ///
    /// 許可を外したとき、作り直すときに呼ぶ。作り直すには、この後に [`put`](Self::put) で全部入れ直す。
    ///
    /// # Errors
    /// 消し切れなかった（別のソフトがファイルを開いているなど）。`Ok` が返るまで、時間をおいて呼び直す。
    pub fn remove_folder(&self, folder: FolderId) -> Result<()> {
        self.remove_locked(&mut lock(&self.writer), folder)
    }

    fn remove_locked(&self, writer: &mut Writer, folder: FolderId) -> Result<()> {
        if writer.is_open_for(folder) {
            writer.discard();
        }
        // 表を持ったまま消す（並んだ検索が、消している途中のものを開き直さないように）。
        let mut open = lock(&self.folders);
        if let Some(f) = open.remove(&folder) {
            *f.state.write().unwrap_or_else(PoisonError::into_inner) = None;
        }
        self.store.remove(folder)?;
        lock(&self.unusable).remove(&folder);
        Ok(())
    }

    /// すべてのフォルダの索引を消す。アカウントの切り替え、端末の失効、全部の作り直しで使う。
    ///
    /// # Errors
    /// 消し切れないフォルダがあった。ほかのフォルダは消し終えている。
    pub fn remove_all(&self) -> Result<()> {
        let mut writer = lock(&self.writer);
        let mut result = Ok(());
        for id in self.store.folders()? {
            result = result.and(self.remove_locked(&mut writer, id));
        }
        result.and(self.store.sweep())
    }

    /// 壊れていないかを、索引のファイルを全部読んで確かめる。フォルダを初めて開くときにも同じ検査をする。
    ///
    /// # Errors
    /// 壊れている、版が違う、索引が無い。
    pub fn verify(&self, folder: FolderId) -> Result<()> {
        // 書き込み中は、裏のマージで古いファイルが消えて「足りない」に見えるので、書き終えてから、止めたまま見る。
        let mut writer = lock(&self.writer);
        writer.finish(&self.config)?;
        self.folder(folder, false)?.with(OpenIndex::verify)
    }

    /// 検索する。フォルダの許可と原本の digest を `check` に聞き、確かめられたものだけを返す。
    ///
    /// 返すファイルは最後に 1 つずつ確かめるので、確かめた後、結果が戻るまでの間に原本が変わることは防げない。中身を
    /// 使う直前にも守りたいときは、[`Hit::digest`] と原本を比べる。
    ///
    /// # Errors
    /// 検索語が長すぎる、索引を読めない。フォルダを開けないだけなら [`SearchOutcome::unavailable`] に入れ、
    /// ほかのフォルダの結果を返す。
    pub fn search(
        &self,
        request: &SearchRequest<'_>,
        check: &dyn SourceCheck,
    ) -> Result<SearchOutcome> {
        let mut ids = request.folders.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut outcome = SearchOutcome::default();
        let mut open = Vec::new();
        for id in ids {
            if !check.folder_allowed(id) {
                continue;
            }
            match self.folder(id, false) {
                Ok(f) => open.push(f),
                Err(e) => outcome.unavailable.push((id, e)),
            }
        }
        search::run(&open, request, check, outcome)
    }

    /// 開いているフォルダを返す。まだなら開く（`create` なら、無いときに作る）。
    fn folder(&self, id: FolderId, create: bool) -> Result<Arc<Folder>> {
        // 表のロックの中で開く。同じフォルダを 2 つ開かない。
        let mut open = lock(&self.folders);
        if let Some(f) = open.get(&id) {
            return Ok(Arc::clone(f));
        }
        let index = match self.store.open_folder(id) {
            Err(IndexError::NotIndexed(_)) if create => self.store.create_folder(id)?,
            other => other?,
        };
        let folder = Arc::new(Folder {
            id,
            state: RwLock::new(Some(index)),
            erase_at: Mutex::new(None),
        });
        // 前のプロセスの消し残し。いつ消したものか分からないので、次の機会にすぐ消す。
        folder.schedule_erase(Duration::ZERO)?;
        open.insert(id, Arc::clone(&folder));
        Ok(folder)
    }
}
