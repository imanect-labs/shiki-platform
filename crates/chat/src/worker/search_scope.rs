//! 会話の社内文書検索に課す範囲（会話の検索フォルダ・#965）。
//!
//! **絞り込みだけ**で、権限は広げない（検索結果はこれまでどおり可読集合の pre-filter と OpenFGA の
//! post-filter を通る）。検索フォルダは、モデルの指定（`folder_ids` / `file_ids`）と**交差前のまま**
//! 別々に課す。先に交差を 1 つへまとめると、その後にフォルダが移動されたとき制約が失われる。
//! doc_search（[`rag::SearchService::search_narrowed_within`]）と doc_read が、検索・読み出しのたびに
//! 検索フォルダの内側かを検索時点の木で確かめる（索引のタグが古くても範囲を外れない）。
//!
//! skill が参考にするフォルダはここに入らない。制限ではなく手がかりで、指示文と一緒にモデルへ
//! 伝える（[`crate::skill_places`]）。

use std::sync::Arc;

use rag::SearchScope;

use super::ChatWorker;
use crate::store::ClaimedRun;
use crate::ChatError;

impl ChatWorker {
    /// この run の doc_search / doc_read に課す範囲（検索フォルダを選んでいなければ空 = 全可読範囲）。
    pub(super) async fn search_folder(&self, run: &ClaimedRun) -> Result<SearchScope, ChatError> {
        let folder = self
            .store
            .thread_search_folder(&run.tenant_id, run.thread_id)
            .await?;
        Ok(SearchScope {
            folders: folder.into_iter().collect(),
            files: Vec::new(),
        })
    }

    /// skill が参考にする場所の名前を引くストレージ。社内文書の検索が無い構成では `None`
    /// （渡す先のツールが無いので案内しない）。
    pub(super) fn places_storage(&self) -> Option<&Arc<storage::StorageService>> {
        self.search.as_ref().and(self.storage.as_ref())
    }
}
