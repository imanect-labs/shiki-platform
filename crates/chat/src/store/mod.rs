//! `ChatStore` — チャットの単一チョークポイント（`&AuthContext` 経由・PgPool 内包）。
//!
//! - [`threads`]: thread/message CRUD・線形取得・ReBAC 共有。
//! - [`runs`]: 接続非依存生成（Task 3.11）の generation_run / generation_event 操作
//!   （claim/lease/fencing/append/replay/cancel/sweep）と SSE 用イベントストリーム。
//!
//! 生成の真実のソースは append-only な `generation_event(run_id, seq)`。Redis pub/sub は
//! **best-effort の起床通知**で、正しさは常に DB replay が担保する（取りこぼしても DB で補填）。

mod answer_images;
mod approval;
mod autonomous;
mod branches;
mod compaction;
mod context_snapshot;
mod custom_instructions;
mod feedback;
mod feedback_expected;
mod message_view;
mod pending_approvals;
mod post;
mod preferences;
mod reaper;
mod retrieval_signal;
mod runs;
mod shared_with_me;
mod sharing;
mod stream;
mod thread_manage;
mod thread_pins;
mod threads;
/// 会話の AI の試運転の台帳（`workflow_trial_run`・T04）。
mod trial_runs;
mod ui_actions;
mod ui_runs;
mod yui_actions;

pub use compaction::{AppliedCompaction, CompactionInput, NewCompaction};
pub(crate) use context_snapshot::SnapshotBuilder;
pub use context_snapshot::{ContextSnapshot, SnapshotEntry};
pub use feedback::{MessageFeedback, FEEDBACK_CATEGORIES};
pub use post::{BranchTarget, PostResult};
pub use retrieval_signal::AnswerRetrievalSignal;
pub use runs::{ClaimedRun, CurrentRun, RunContext, CHAT_GENERATION_QUEUE};
pub use shared_with_me::{
    SharedThread, SharedThreadPage, SHARED_THREAD_SCAN_AFTER_SQL, SHARED_THREAD_SCAN_FIRST_SQL,
};
pub use thread_manage::{MAX_PINNED, MAX_THREAD_TITLE_CHARS};
pub use threads::ThreadOrigin;
pub(crate) use trial_runs::{TrialKey, TrialRow, STALE_RESERVATION_SECS};
pub use yui_actions::{YuiActionRequest, YuiAppDraft};

use std::sync::Arc;

use authz::AuthzClient;
use durable::RedisPubSub;
use sqlx::PgPool;
use storage::audit::AuditRecorder;

use crate::ChatError;

/// チャットのデータチョークポイント。全公開メソッドは第一引数に `&AuthContext` を取り、
/// 内部で OpenFGA authz と監査を行う（アンビエント権限の排除）。
///
/// Clone は安価（PgPool / Arc / ConnectionManager は共有ハンドル）。SSE ストリームの
/// バックグラウンドタスクへクローンを渡すために `Clone`。
#[derive(Clone)]
pub struct ChatStore {
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
    audit: AuditRecorder,
    redis: Option<RedisPubSub>,
    /// 実行主体でない閲覧者の配信で、会話の閲覧権限を問い直す間隔（既定は 1 秒・[`Self::with_viewer_recheck`]）。
    viewer_recheck: std::time::Duration,
}

impl ChatStore {
    /// 接続プール（同じクレートの別モジュールが、ストアの範囲外の表を引くとき用）。
    pub(crate) fn pool(&self) -> &PgPool {
        &self.db
    }

    /// ストアを構築する。`redis_url` があれば pub/sub を有効化する（無ければ DB replay のみで動作）。
    pub async fn connect(
        db: PgPool,
        authz: Arc<dyn AuthzClient>,
        redis_url: Option<&str>,
    ) -> Result<Self, ChatError> {
        let audit = AuditRecorder::new(db.clone());
        let redis = match redis_url {
            Some(url) => Some(
                RedisPubSub::connect(url)
                    .await
                    .map_err(|e| ChatError::Internal(format!("redis connect: {e}")))?,
            ),
            None => None,
        };
        Ok(ChatStore {
            db,
            authz,
            audit,
            redis,
            viewer_recheck: message_view::VIEWER_RECHECK,
        })
    }

    /// 実行主体でない閲覧者の配信で、会話の閲覧権限を問い直す間隔を差し替える（既定は 1 秒・PIT-84・D-214）。
    ///
    /// 試験が実時間に頼らずに「間隔の中では問い直さない」（長い間隔）と「過ぎたら問い直す」（`Duration::ZERO`）を
    /// 組むための口。サーバーは既定のまま使う。
    #[must_use]
    pub fn with_viewer_recheck(mut self, every: std::time::Duration) -> Self {
        self.viewer_recheck = every;
        self
    }

    /// 生成イベントを Redis へ publish する（best-effort・失敗は警告のみ）。
    async fn publish_event(&self, run_id: uuid::Uuid, payload: &str) {
        let Some(r) = &self.redis else {
            return;
        };
        r.publish_best_effort(&run_channel(run_id), payload).await;
    }
}

/// run ごとの Redis pub/sub チャネル名。
fn run_channel(run_id: uuid::Uuid) -> String {
    format!("chat:run:{run_id}")
}
