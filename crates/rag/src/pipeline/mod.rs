//! インジェスト・パイプライン（Task 2.8/2.9）。
//!
//! storage の outbox（Task 1.8）→ jobq（`rag_ingest` キュー）→ consumer
//! （parse → chunk → embed → Qdrant/Tantivy/rag_chunk）の配線。取り込みの記録が無いファイルのまとめての
//! 取り込み（[`backfill`]・D-126）も、リーダーが outbox へ少しずつ積む。索引の作り直しと突き合わせ（[`index_run`]）も
//! リーダーが進める。
//!
//! # リーダー選出（advisory lock）
//!
//! Tantivy の IndexWriter は index あたり単一プロセスの制約があるため、relay/consumer は
//! **Postgres advisory lock を獲得した 1 プロセスだけ**が動かす。将来レプリカを増やしても
//! ライタ二重起動が構造的に起きない。ロック接続が切れたら自動で再獲得を試みる
//! （その間、待機プロセスが昇格する）。

pub mod backfill;
pub mod consumer;
pub mod index_run;
pub mod indexer;
pub mod job_state;
mod node_lock;
pub mod relay;
mod streak;
mod text_source;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use storage::IndexerStorage;
use uuid::Uuid;

use crate::config::RagConfig;
use crate::embedding::EmbeddingProvider;
use crate::fulltext::FulltextIndex;
use crate::parser::DocumentParser;
use crate::vector_store::VectorStore;

/// パイプラインの常駐ループのログの target（障害通知はこの target とメッセージで名寄せする）。
const LOG_TARGET: &str = module_path!();

/// RAG インジェストのキュー名。
pub const RAG_INGEST_QUEUE: &str = "rag_ingest";

/// パイプラインのリーダー選出に使う advisory lock キー（プロジェクト内で一意）。
const PIPELINE_LOCK_KEY: i64 = 0x7368_696b_695f_7261; // "shiki_ra"

/// jobq に載せるインジェストメッセージ。
///
/// `tenant_id` は job_queue の第一級カラムが正本だが、メッセージにも必須で持たせて
/// consumer 側で突合する（design §4.3: インジェスト経路の tenant_id 必須化）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestMessage {
    pub tenant_id: String,
    pub org: String,
    pub node_id: Uuid,
    pub version: i64,
    pub op: String,
    pub actor: String,
}

/// パイプラインの依存束。全てトレイト裏（テストはフェイク注入）。
pub struct PipelineDeps {
    pub pool: PgPool,
    pub config: RagConfig,
    pub parser: Arc<dyn DocumentParser>,
    pub embedder: Arc<dyn EmbeddingProvider>,
    pub vector: Arc<dyn VectorStore>,
    pub fulltext: Arc<dyn FulltextIndex>,
    pub indexer_storage: Arc<IndexerStorage>,
}

/// relay ＋ consumer をバックグラウンド起動する（shiki-server の main から呼ぶ）。
///
/// 返した JoinHandle は保持不要（プロセス生存中は動き続ける）。
pub fn spawn_pipeline(deps: PipelineDeps) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let deps = Arc::new(deps);
        // outbox の GC に「processed_at の ack を待て」と伝える（3 回目の検証 3-D-1）。GC は ack
        // コンシューマが登録されているときだけ processed_at を待つ（RAG 無効の配備で outbox を
        // 無制限に増やさない）。relay が claim を始める前に登録する。GC の初回は起動の 1 分後。
        register_ack_consumer(&deps.pool).await;
        // 失敗の数え方はリーダーの交代（ロック接続の切断からの再選出）をまたいで持ち越す。交代のたびに
        // 数え直すと、交代をまたいで続く障害が WARN に留まる。
        let mut streaks = streak::LoopStreaks::new();
        loop {
            match run_as_leader(&deps, &mut streaks).await {
                Ok(()) => {
                    // run_as_leader はエラー時のみ返る想定。念のため小休止して再試行。
                }
                Err(e) => {
                    tracing::warn!(error = %e, "RAG パイプラインが停止しました。再起動します");
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    })
}

/// `processed_at` の ack コンシューマとして登録する（成功するまで再試行）。
async fn register_ack_consumer(pool: &sqlx::PgPool) {
    let mut backoff = std::time::Duration::from_secs(1);
    loop {
        let res = match pool.acquire().await {
            Ok(mut conn) => {
                storage::event::register_ack_consumer(&mut conn, storage::event::RAG_ACK_CONSUMER)
                    .await
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        };
        match res {
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(error = %e, "outbox の ack コンシューマの登録に失敗（再試行）");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(std::time::Duration::from_secs(30));
            }
        }
    }
}

/// advisory lock を獲得できたら relay/consumer ループを回す（リーダー）。
/// 獲得できなければ待機（スタンバイ）として戻る。
async fn run_as_leader(
    deps: &Arc<PipelineDeps>,
    streaks: &mut streak::LoopStreaks,
) -> Result<(), crate::error::RagError> {
    // ロックは専用接続に紐づく（接続が生きている間だけ保持される）。
    let mut lock_conn = deps.pool.acquire().await?;
    let acquired: bool = sqlx::query_scalar("select pg_try_advisory_lock($1)")
        .bind(PIPELINE_LOCK_KEY)
        .fetch_one(&mut *lock_conn)
        .await?;
    if !acquired {
        tracing::debug!("RAG パイプライン: 他プロセスがリーダーのため待機");
        return Ok(());
    }
    tracing::info!("RAG パイプライン: リーダーとして relay/consumer を開始");

    let streak::LoopStreaks {
        relay: relay_streak,
        consume: consume_streak,
        backfill: backfill_streak,
        index_run: index_run_streak,
    } = streaks;
    let relay_deps = Arc::clone(deps);
    let consume_deps = Arc::clone(deps);
    let relay_loop = async move {
        let interval = std::time::Duration::from_millis(relay_deps.config.relay_poll_ms);
        loop {
            relay_streak.observe(&relay::relay_once(&relay_deps.pool, &relay_deps.config).await);
            tokio::time::sleep(interval).await;
        }
    };
    let consume_loop = async move {
        let idle = std::time::Duration::from_millis(consume_deps.config.relay_poll_ms);
        loop {
            let result = consumer::consume_once(&consume_deps).await;
            consume_streak.observe(&result);
            // バッチが満杯だった場合は待たずに続けて取りに行く。
            if !matches!(result, Ok(n) if n >= consume_deps.config.consumer_concurrency) {
                tokio::time::sleep(idle).await;
            }
        }
    };

    // 取り込みの記録が無いファイルのまとめての取り込み（D-126）。リーダーだけが少しずつ outbox へ積む。
    let backfill_deps = Arc::clone(deps);
    let backfill_loop = async move {
        loop {
            let result = backfill::step_once(&backfill_deps).await;
            backfill_streak.observe(&result);
            let pause = match result {
                Ok(backfill::StepOutcome::Advanced { done: false, .. }) => backfill::BUSY,
                _ => backfill::IDLE,
            };
            tokio::time::sleep(pause).await;
        }
    };

    // 索引の作り直しと突き合わせ。1 文書・1 ページずつ進め、取り込みと検索に埋め込みの余力を残す。
    let index_run_deps = Arc::clone(deps);
    let index_run_loop = async move {
        loop {
            let result = index_run::step_once(&index_run_deps).await;
            index_run_streak.observe(&result);
            if !matches!(result, Ok(index_run::StepOutcome::Advanced)) {
                tokio::time::sleep(index_run::IDLE).await;
            }
        }
    };

    // どれも無限ループ。ロック接続の死活を監視し、切れたら返ってリーダー再選出へ。
    // 接続が生きたまま抜ける経路（select の他アーム完了）ではロック解放のため接続を返す。
    let health_loop = async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            if sqlx::query_scalar::<_, i32>("select 1")
                .fetch_one(&mut *lock_conn)
                .await
                .is_err()
            {
                // 接続死亡＝サーバ側でロックは自動解放済み。
                return None;
            }
        }
        #[allow(unreachable_code)]
        Some(lock_conn)
    };

    let mut lock_conn = tokio::select! {
        () = relay_loop => None,
        () = consume_loop => None,
        () = backfill_loop => None,
        () = index_run_loop => None,
        conn = health_loop => conn,
    };
    // 接続がまだ生きている経路では advisory lock を明示解放する（sqlx は pool 返却時に
    // セッション状態をリセットしないため、返すだけではロックが残る）。
    if let Some(conn) = lock_conn.as_deref_mut() {
        let _ = sqlx::query("select pg_advisory_unlock($1)")
            .bind(PIPELINE_LOCK_KEY)
            .execute(conn)
            .await;
    }
    Ok(())
}
