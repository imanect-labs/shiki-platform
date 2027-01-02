//! 索引の作り直し: `rag_chunk` の本文から 1 文書ずつ索引を作る。
//!
//! 取り込みと並んで動くので、埋め込みを待つ間に文書が更新・移動・削除され得る。書く直前に文書のロック
//! （[`node_lock`]）を取って読み直し、読んだときから変わっていれば書かずに読み直す。

use std::sync::Arc;

use authz::TenantId;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::{postpone, run_context, Run, MAX_ATTEMPTS};
use crate::embedding::EmbedInput;
use crate::error::RagError;
use crate::pipeline::indexer::{compute_authz_tags, replace_fulltext};
use crate::pipeline::{node_lock, PipelineDeps};
use crate::store::{self, StoredChunk};
use crate::vector_store::ChunkPoint;

/// 埋め込みを待つ間に文書が変わったときに読み直す回数。
const MAX_REREADS: usize = 5;
/// やり直しの対象として覚えておく、失敗した文書の数。
pub(super) const MAX_FAILED_NODES: i64 = 10_000;

/// 1 文書の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeOutcome {
    Written,
    /// 索引に入れないもの（消した・ごみ箱にある・システム領域）。
    Skipped,
}

/// 文書の `rag_chunk` の版を見分ける値（同じ版の取り込み直しでも `created_at` が変わる）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct Signature {
    org: String,
    version: i64,
    chunks: i64,
    created_at: DateTime<Utc>,
}

/// 次の 1 文書を作り直して、続きの位置を進める。残りが無ければ突き合わせへ移る。
pub(super) async fn step(
    deps: &Arc<PipelineDeps>,
    run: &Run,
    tenant: &TenantId,
) -> Result<(), RagError> {
    // 削除中・削除済みのテナントには書かない（撤去と並行して索引を作り直させない・SAAS.2）。
    let next: Option<Uuid> = if deps
        .indexer_storage
        .tenant_is_active(&run.tenant_id)
        .await?
    {
        // querylint: allow(scope/missing-predicate) 索引の境界はテナントで、テナントの全組織をまとめて作り直す
        sqlx::query_scalar(
            "select node_id from rag_chunk \
             where tenant_id = $1 and node_id > $2 and ($3::uuid[] is null or node_id = any($3)) \
             order by node_id limit 1",
        )
        .bind(&run.tenant_id)
        .bind(run.after_node.unwrap_or(Uuid::nil()))
        .bind(&run.only_nodes)
        .fetch_optional(&deps.pool)
        .await?
    } else {
        None
    };
    let Some(node_id) = next else {
        sqlx::query(
            "update rag_index_run set phase = 'verify', next_at = now(), updated_at = now() \
             where tenant_id = $1 and id = $2 and phase = 'rebuild'",
        )
        .bind(&run.tenant_id)
        .bind(run.id)
        .execute(&deps.pool)
        .await?;
        return Ok(());
    };
    match rebuild_node(deps, run, tenant, node_id).await {
        Ok(outcome) => advance(deps, run, node_id, Some(outcome), None).await,
        Err(e) if e.is_transient() && run.attempts + 1 < MAX_ATTEMPTS => {
            postpone(deps, run, &e).await?;
            Err(e)
        }
        // 使い切ったら失敗に数えて次の文書へ進む（1 件で全体を止めない）。
        Err(e) => {
            tracing::warn!(%node_id, kind = e.kind(), error = %e,
                "索引の作り直し: 文書を失敗に数えて次へ進みます");
            advance(deps, run, node_id, None, Some(e.kind())).await
        }
    }
}

/// 1 文書の索引を `rag_chunk` から作り直す。
async fn rebuild_node(
    deps: &Arc<PipelineDeps>,
    run: &Run,
    tenant: &TenantId,
    node_id: Uuid,
) -> Result<NodeOutcome, RagError> {
    for _ in 0..MAX_REREADS {
        let Some(before) = signature(deps, run, node_id).await? else {
            return Ok(NodeOutcome::Skipped);
        };
        let ctx = run_context(run, tenant, &before.org);
        ensure_same_model(deps, run, node_id).await?;
        let chunks: Vec<_> = store::chunks_for_node(&deps.pool, &ctx, node_id)
            .await?
            .into_iter()
            .filter(|c| c.kind != "parent")
            .collect();
        let texts: Vec<String> = chunks.iter().map(StoredChunk::searchable_text).collect();
        let embedded =
            crate::telemetry::embed(deps.embedder.as_ref(), &ctx, EmbedInput::Document, &texts)
                .await?;
        if embedded.vectors.len() != chunks.len() {
            return Err(RagError::Worker(format!(
                "埋め込み応答数の不一致: 期待 {} 実際 {}",
                chunks.len(),
                embedded.vectors.len()
            )));
        }

        let _guard = node_lock::lock(node_id).await;
        if signature(deps, run, node_id).await?.as_ref() != Some(&before) {
            continue;
        }
        // 権限のタグはいまのフォルダ構造から決める。
        let tags = compute_authz_tags(deps, &ctx, node_id).await?;
        let points: Vec<ChunkPoint> = chunks
            .iter()
            .zip(embedded.vectors)
            .map(|(c, vector)| ChunkPoint {
                chunk_id: c.id,
                node_id,
                version: c.version,
                vector,
                authz_tags: tags.clone(),
            })
            .collect();
        if points.is_empty() {
            deps.vector.delete_node(&ctx, node_id).await?;
        } else {
            deps.vector.ensure_ready(embedded.dimension).await?;
            deps.vector.upsert(&ctx, &points).await?;
            deps.vector
                .delete_stale_versions(&ctx, node_id, before.version)
                .await?;
        }
        let docs = chunks
            .iter()
            .zip(texts)
            .map(|(c, text)| (c.id, c.version, text))
            .collect();
        replace_fulltext(deps, &ctx, node_id, docs, tags).await?;
        // リーダーが替わった直後など、別のプロセスの取り込みと重なったときの備え。書いている間に変わっていたら書き直す。
        if signature(deps, run, node_id).await?.as_ref() == Some(&before) {
            return Ok(NodeOutcome::Written);
        }
    }
    Err(RagError::Source(
        "作り直しの間に文書が変わり続けています".into(),
    ))
}

/// 索引に入れる文書の、いまの `rag_chunk` の版（入れないものと、行が無いものは `None`）。
async fn signature(
    deps: &PipelineDeps,
    run: &Run,
    node_id: Uuid,
) -> Result<Option<Signature>, RagError> {
    // querylint: allow(scope/missing-predicate) 文書の組織はここで node から引いて決める（node_id は同じテナントのもの）
    Ok(sqlx::query_as(
        "select n.org, max(c.version) as version, count(*) as chunks, \
                max(c.created_at) as created_at \
         from rag_chunk c join node n on n.id = c.node_id and n.tenant_id = c.tenant_id \
         where c.tenant_id = $1 and c.node_id = $2 and n.deleted_at is null and not n.system \
         group by n.org",
    )
    .bind(&run.tenant_id)
    .bind(node_id)
    .fetch_optional(&deps.pool)
    .await?)
}

/// 本文を取り込んだときの埋め込みのモデルが、いまの設定と同じかを確かめる（モデルの入れ替えはここではしない）。
async fn ensure_same_model(deps: &PipelineDeps, run: &Run, node_id: Uuid) -> Result<(), RagError> {
    let expected = deps.embedder.model_version();
    // querylint: allow(scope/missing-predicate) 索引の境界はテナントで、テナントの全組織をまとめて作り直す
    let other: Option<String> = sqlx::query_scalar(
        "select embedding_model_version from rag_chunk \
         where tenant_id = $1 and node_id = $2 and embedding_model_version <> $3 limit 1",
    )
    .bind(&run.tenant_id)
    .bind(node_id)
    .bind(expected)
    .fetch_optional(&deps.pool)
    .await?;
    match other {
        None => Ok(()),
        Some(actual) => Err(RagError::EmbeddingVersionMismatch {
            expected: expected.to_string(),
            actual,
        }),
    }
}

/// 続きの位置と件数を進める。位置が読んだときのままのときだけ書く（リーダーが替わって 2 つが重なっても二重に数えない）。
async fn advance(
    deps: &PipelineDeps,
    run: &Run,
    node_id: Uuid,
    outcome: Option<NodeOutcome>,
    error: Option<&str>,
) -> Result<(), RagError> {
    sqlx::query(
        "update rag_index_run set after_node = $3, attempts = 0, \
             nodes_done = nodes_done + $5::int, nodes_skipped = nodes_skipped + $6::int, \
             nodes_failed = nodes_failed + $7::int, \
             failed_nodes = case when $7::int = 1 and nodes_failed < $9 \
                                 then array_append(failed_nodes, $3) else failed_nodes end, \
             last_error = coalesce($8, last_error), next_at = now(), updated_at = now() \
         where tenant_id = $1 and id = $2 and phase = 'rebuild' \
           and after_node is not distinct from $4",
    )
    .bind(&run.tenant_id)
    .bind(run.id)
    .bind(node_id)
    .bind(run.after_node)
    .bind(i32::from(outcome == Some(NodeOutcome::Written)))
    .bind(i32::from(outcome == Some(NodeOutcome::Skipped)))
    .bind(i32::from(outcome.is_none()))
    .bind(error)
    .bind(MAX_FAILED_NODES)
    .execute(&deps.pool)
    .await?;
    Ok(())
}
