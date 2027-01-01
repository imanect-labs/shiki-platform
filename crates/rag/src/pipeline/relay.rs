//! outbox → jobq relay（Task 2.8）。
//!
//! storage_event_outbox（耐久イベントログ・fan-out 点）から未処理イベントを claim し、
//! `rag_ingest` キューへコピーして mark_processed する。**全体が単一トランザクション**
//! なので、同一 Postgres 内で exactly-once（クラッシュしてもロールバックで再配信）。

use jobq::NewJob;
use sqlx::PgPool;

use super::{IngestMessage, RAG_INGEST_QUEUE};
use crate::config::RagConfig;
use crate::error::RagError;

/// 1 バッチで claim するイベント数。
const RELAY_BATCH: i64 = 64;

/// outbox を 1 バッチ処理する。転送した件数を返す。
pub async fn relay_once(pool: &PgPool, config: &RagConfig) -> Result<usize, RagError> {
    relay_batch(pool, config, None).await
}

/// [`relay_once`] を 1 テナントの outbox に絞る（ほかのテナントの未処理のイベントは処理済みにしない）。
///
/// 本番の relay は全テナントを [`relay_once`] で流す。これは、共有のデータベースで relay を自分で回す結合テストが、
/// ほかのテストのテナントのイベントに触れないために使う（BUG-159）。
pub async fn relay_tenant_once(
    pool: &PgPool,
    config: &RagConfig,
    tenant_id: &str,
) -> Result<usize, RagError> {
    relay_batch(pool, config, Some(tenant_id)).await
}

async fn relay_batch(
    pool: &PgPool,
    config: &RagConfig,
    tenant_id: Option<&str>,
) -> Result<usize, RagError> {
    let mut tx = pool.begin().await?;
    let events = match tenant_id {
        Some(t) => storage::event::claim_tenant(&mut tx, t, RELAY_BATCH).await?,
        None => storage::event::claim(&mut tx, RELAY_BATCH).await?,
    };
    if events.is_empty() {
        return Ok(0);
    }

    let mut ids = Vec::with_capacity(events.len());
    let mut skipped_system = 0usize;
    for event in &events {
        // システム領域（#392・`node.system`）は索引しない。自律エージェントの使い捨ての作業メモ
        // （brief / outline / notes 等）を社内検索に載せないため、**enqueue せず ack だけする**
        // （ジョブを作ってから捨てるより安い・op を問わず一律に効く）。outbox 自体は忠実な
        // ログのままなので、他の consumer（miniapp-functions / workflow）には影響しない。
        if event.system {
            ids.push(event.id);
            skipped_system += 1;
            continue;
        }
        // ドメインイベント（`payload.event_type` 付き: 構造化データのレコード変更・FSM 遷移・アプリの
        // ライフサイクル）はストレージノードの書込ではない（`node_id` はノードを指さない）。索引する
        // ものが無いので enqueue せず ack だけする（レコード変更ごとに空振りの取込ジョブを作らない・
        // Phase 15 Task 15.6）。
        if event.payload.get("event_type").is_some() {
            ids.push(event.id);
            continue;
        }
        // 自身だけを消したフォルダの delete（`subtree_count` が 1）は、索引から除くファイルが無い。中に残るのは先に
        // ゴミ箱へ入ったものだけで、それぞれの delete が済ませるので、展開させずに ack だけする。
        if event.op == "delete"
            && event.payload.get("kind").and_then(|k| k.as_str()) == Some("folder")
            && event
                .payload
                .get("subtree_count")
                .and_then(serde_json::Value::as_u64)
                == Some(1)
        {
            ids.push(event.id);
            continue;
        }
        let message = IngestMessage {
            tenant_id: event.tenant_id.clone(),
            org: event.org.clone(),
            node_id: event.node_id,
            version: event.version,
            op: event.op.clone(),
            actor: event.actor.clone(),
        };
        let payload = serde_json::to_value(&message)?;
        // 書込んだリクエストの context を引き継ぐ（relay のループの span ではなく）。
        jobq::continue_trace(
            event.traceparent.as_deref(),
            jobq::enqueue_on(
                &mut tx,
                NewJob {
                    queue: RAG_INGEST_QUEUE,
                    tenant_id: &event.tenant_id,
                    payload: &payload,
                    trace_id: event.trace_id.as_deref(),
                    max_attempts: config.job_max_attempts,
                },
            ),
        )
        .await?;
        ids.push(event.id);
    }
    storage::event::mark_processed(&mut tx, &ids).await?;
    tx.commit().await?;
    tracing::debug!(
        count = ids.len(),
        skipped_system,
        "outbox → rag_ingest へ relay"
    );
    Ok(ids.len())
}
