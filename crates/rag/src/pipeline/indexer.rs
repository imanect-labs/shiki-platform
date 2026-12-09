//! 1 インジェスト・ジョブの実処理（Task 2.8/2.9）。
//!
//! op ごとの索引整合:
//! - `create` / `update` / `restore` / `reindex`: parse → chunk → embed → rag_chunk 差替え →
//!   Qdrant upsert（＋旧版掃除）→ Tantivy 差替え。`reindex` は取り込み直しの依頼（内容は変わらない・
//!   いまの内容のバージョン・D-126）。
//! - `move`: authz_tags 再評価のみ（rag_chunk 更新・Qdrant payload 再書込・Tantivy 再投入。
//!   再パース/再埋め込みはしない）。
//! - `rename`: no-op（ファイル名は検索ハイドレーション時に node JOIN で現在値を返す）。
//! - `delete`: 全索引＋rag_chunk から除去。
//!
//! 冪等性: `(tenant_id, node_id, version, op)` を rag_ingest_job の一意キーとし、
//! 成功/スキップ済みのジョブは再配信されても再処理しない。stale イベント
//! （より新しい内容のバージョンがある・[`storage::CONTENT_VERSION_SQL`]）は skipped として捨てる。

use std::sync::Arc;

use authz::{AuthContext, Principal};
use uuid::Uuid;

use super::job_state::{begin_job, finish_job};
use super::text_source::{is_text_type, text_for_worker, TextForWorker};
use super::{IngestMessage, PipelineDeps};
use crate::chunker::{chunk_document, ChunkParams};
use crate::embedding::EmbedInput;
use crate::error::RagError;
use crate::fulltext::FulltextDoc;
use crate::parser::{ParseRequest, ParseSource};
use crate::quality::{QualitySignal, VersionQuality};
use crate::search_types::IngestSkip;
use crate::store;
use crate::types::ChunkKind;
use crate::vector_store::ChunkPoint;

/// パース対象の MIME（worker の対応形式と対にする）。取り込めるかの判定は [`parsable_type`] の 1 か所。
const SUPPORTED_TYPES: &[&str] = &[
    "application/pdf",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    // shiki スライド（Task 11.1）。worker 側はスライド順テキスト抽出の軽量経路。
    "application/vnd.shiki.slide+json",
    "text/html",
    "text/markdown",
    "text/csv",
    "text/plain",
];

/// 一太郎の文書（トラックJTD）。ブラウザーは MIME を付けない（`application/octet-stream`）ので名前の `.jtd` で
/// 判定し、取り込みの中だけで使う種類名にする。worker は一太郎を読めないので、取り込みのときにプロセス内で
/// Word（.docx）に変換して渡す（変換の防御は `jtd::convert_to_docx`）。
pub const JTD_TYPE: &str = "application/x-js-taro";
/// Word の MIME（一太郎を変換して worker に渡すときの種類）。
const DOCX_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// 取り込める種類なら、パラメーターを除いた小文字の MIME（取り込めない種類・種類が無いなら `None`）。
///
/// 取り込み（[`handle`]）と、索引にまだ本文が無い理由の判定（[`crate::SearchService::index_state`]）が使う。
/// MIME はブラウザーが付けた値をそのまま保存しているので、Excel を入れた Windows のブラウザーが `.csv` に付ける
/// `application/vnd.ms-excel` は、名前が `.csv` で終わるときだけ CSV（`text/csv`）として扱う（中身が文章で
/// なければ、取り込みの文字コードの判定で断る・D-118）。本物の `.xls` は取り込まない。一太郎は MIME が付かない
/// ので、名前が `.jtd` で終わるものを [`JTD_TYPE`] として扱う（一太郎でなければ取り込みの変換で断る）。
#[must_use]
pub fn parsable_type(content_type: Option<&str>, file_name: &str) -> Option<String> {
    let base = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if SUPPORTED_TYPES.contains(&base.as_str()) {
        return Some(base);
    }
    let named = |extension: &str| {
        file_name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case(extension))
    };
    if named("jtd") {
        return Some(JTD_TYPE.to_string());
    }
    (base == "application/vnd.ms-excel" && named("csv")).then(|| "text/csv".to_string())
}

/// 形式・大きさで取り込みの対象外になるか（対象なら `None`）。
///
/// 取り込みの判定とチャンク一覧 API（「解析前」と「対象外」の見分け）で同じ判定（[`parsable_type`]）を使う。
#[must_use]
pub fn ingest_skip(
    content_type: Option<&str>,
    file_name: &str,
    size_bytes: Option<i64>,
    max_parse_bytes: i64,
) -> Option<IngestSkip> {
    if parsable_type(content_type, file_name).is_none() {
        return Some(IngestSkip::UnsupportedType);
    }
    if size_bytes.unwrap_or(0) > max_parse_bytes {
        return Some(IngestSkip::TooLarge);
    }
    None
}

/// ジョブの結果（ログ・rag_ingest_job の status に対応）。
#[derive(Debug)]
pub enum IndexOutcome {
    Indexed {
        chunks: usize,
    },
    Retagged,
    Deleted,
    /// フォルダイベントを子孫ファイルの個別ジョブへ展開した。
    FannedOut {
        files: usize,
    },
    Skipped(&'static str),
}

impl std::fmt::Display for IndexOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IndexOutcome::Indexed { chunks } => write!(f, "indexed({chunks} chunks)"),
            IndexOutcome::Retagged => write!(f, "retagged"),
            IndexOutcome::Deleted => write!(f, "deleted"),
            IndexOutcome::FannedOut { files } => write!(f, "fanned-out({files} files)"),
            IndexOutcome::Skipped(reason) => write!(f, "skipped({reason})"),
        }
    }
}

/// イベント由来の認可コンテキスト（actor/org/tenant）。識別子構築（`ns()`）の起点。
///
/// キューのメッセージは信頼しない。tenant_id は文字ポリシーを通し、違反は恒久エラーにする。
fn event_context(message: &IngestMessage) -> Result<AuthContext, RagError> {
    let tenant = authz::TenantId::parse(message.tenant_id.as_str())
        .map_err(|e| RagError::InvalidTenant(e.to_string()))?;
    Ok(AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: message.actor.clone(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(message.tenant_id.clone()),
        },
        message.org.clone(),
        tenant,
    ))
}

/// ジョブ本体。冪等判定 → op 分岐 → rag_ingest_job へ結果記録。
pub async fn handle(
    deps: &Arc<PipelineDeps>,
    message: &IngestMessage,
    trace_id: Option<&str>,
) -> Result<IndexOutcome, RagError> {
    if begin_job(&deps.pool, message, trace_id).await? {
        return Ok(IndexOutcome::Skipped("already-processed"));
    }

    let ctx = event_context(message)?;
    // 削除中/削除済みテナントへの書き戻しを fail-closed で止める（purge と並行して
    // claim 済みジョブが rag_chunk/Qdrant/Tantivy を復活させない・SAAS.2）。
    if !deps
        .indexer_storage
        .tenant_is_active(ctx.tenant_id())
        .await?
    {
        let outcome = IndexOutcome::Skipped("tenant-deleting");
        finish_job(&deps.pool, message, "skipped", None).await?;
        return Ok(outcome);
    }
    // storage はフォルダ操作でもフォルダ 1 件のイベントしか発行しないため、
    // フォルダの move/delete/restore は子孫ファイルの個別ジョブへ展開する。
    let is_folder = deps
        .indexer_storage
        .node_snapshot(ctx.tenant_id(), message.node_id)
        .await?
        .is_some_and(|s| s.kind == "folder");
    let result = match (message.op.as_str(), is_folder) {
        ("move" | "delete" | "restore", true) => fan_out_folder(deps, &ctx, message).await,
        // 取り込み直し（`reindex`・D-126）は、いまの内容のバージョンで作成・更新と同じに取り込む。
        ("create" | "update" | "restore" | "reindex", _) => index_node(deps, &ctx, message).await,
        ("move", _) => retag_node(deps, &ctx, message).await,
        ("rename", _) => Ok(IndexOutcome::Skipped("rename-noop")),
        ("delete", _) => remove_node(deps, &ctx, message).await,
        _ => Ok(IndexOutcome::Skipped("unknown-op")),
    };

    match &result {
        Ok(outcome) => {
            let status = match outcome {
                IndexOutcome::Skipped(_) => "skipped",
                _ => "succeeded",
            };
            finish_job(&deps.pool, message, status, None).await?;
        }
        Err(e) => {
            finish_job(&deps.pool, message, "failed", Some(&e.to_string())).await?;
        }
    }
    result
}

/// worker に渡す本文（一太郎として読めないなら `None`。変換が時間切れなら再試行する誤り）。
///
/// 文章のファイルは、文字コードを決めて UTF-8 にしたバイト列を渡す（worker に判定を持たせない・D-118）。
/// 一太郎はプロセス内で Word に変換したバイト列を渡す（worker は一太郎を読めない・トラックJTD）。
/// ほかの種類（PDF・Office など）は、worker が内部向け・短 TTL の presigned GET で原本を読む。
async fn body_for_worker(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    base_type: &str,
    blob_sha256: &str,
) -> Result<Option<TextForWorker>, RagError> {
    let is_jtd = base_type == JTD_TYPE;
    if !is_jtd && !is_text_type(base_type) {
        return Ok(Some(TextForWorker::Original));
    }
    let bytes = deps
        .indexer_storage
        .read_blob(ctx.tenant_id(), ctx.org(), blob_sha256)
        .await?;
    if !is_jtd {
        return text_for_worker(&bytes, base_type, deps.config.max_parse_bytes).map(Some);
    }
    match jtd::convert_to_docx(bytes).await {
        Ok(docx) => Ok(Some(TextForWorker::Converted(docx))),
        // 混雑で枠を待つうちに時間切れになっても起きる。読めない文書と同じに扱うと、正常な文書が
        // 取り込まれないまま処理済みになるので、再試行させる。
        Err(jtd::JtdError::TimedOut) => Err(RagError::ConvertTimedOut),
        Err(error) => {
            tracing::info!(%error, "rag: 一太郎の文書を読み取れないので取り込みません");
            Ok(None)
        }
    }
}

/// create/update/restore: parse → chunk → embed → 3 系統（DB/Qdrant/Tantivy）差替え。
async fn index_node(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    message: &IngestMessage,
) -> Result<IndexOutcome, RagError> {
    let Some(snapshot) = deps
        .indexer_storage
        .node_snapshot(ctx.tenant_id(), message.node_id)
        .await?
    else {
        return Ok(IndexOutcome::Skipped("node-missing"));
    };
    if snapshot.deleted {
        return Ok(IndexOutcome::Skipped("node-deleted"));
    }
    if snapshot.kind != "file" {
        return Ok(IndexOutcome::Skipped("folder"));
    }
    // stale イベント: このジョブより新しい内容がある（更新が続いた）なら、新しい内容のイベントに任せる。
    // 比べるのは内容のバージョン（`node.version` ではない）。名前の変更・移動は `node.version` を進めるが取り込み
    // 直さない（rename は no-op・move は retag）ので、`node.version` と比べると、取り込みより先に名前を変えた
    // ファイルが二度と取り込まれない。ごみ箱から戻したジョブは戻したときの `node.version`（内容のバージョン以上）。
    if message.version < snapshot.content_version {
        return Ok(IndexOutcome::Skipped("superseded"));
    }
    let Some(base_type) = parsable_type(snapshot.content_type.as_deref(), &snapshot.name) else {
        return Ok(IndexOutcome::Skipped("unsupported-type"));
    };
    if snapshot.size_bytes.unwrap_or(0) > deps.config.max_parse_bytes {
        return Ok(IndexOutcome::Skipped("too-large"));
    }
    let Some(blob_sha256) = snapshot.blob_sha256.as_deref() else {
        return Ok(IndexOutcome::Skipped("no-blob"));
    };

    let Some(text) = body_for_worker(deps, ctx, &base_type, blob_sha256).await? else {
        return Ok(IndexOutcome::Skipped("unreadable-jtd"));
    };
    let source_url;
    let source = match &text {
        TextForWorker::Utf8(body) | TextForWorker::Converted(body) => ParseSource::Bytes(body),
        TextForWorker::Original => {
            source_url = deps
                .indexer_storage
                .presign_internal_get(ctx.tenant_id(), ctx.org(), blob_sha256)
                .await?;
            ParseSource::Url(&source_url)
        }
    };
    let parse_type = if base_type == JTD_TYPE {
        DOCX_TYPE
    } else {
        base_type.as_str()
    };
    let parsed = crate::telemetry::parse(
        deps.parser.as_ref(),
        ctx,
        ParseRequest {
            source,
            content_type: parse_type,
            file_name: &snapshot.name,
        },
    )
    .await?;

    // chunk（決定的 ID）＋ authz_tags（構造タグ: file 自身＋祖先フォルダ・PIT-1 (b)）。
    let chunk_params = ChunkParams::default();
    let chunks = chunk_document(
        message.node_id,
        message.version,
        &parsed.blocks,
        &chunk_params,
    );
    let authz_tags = compute_authz_tags(deps, ctx, message.node_id).await?;

    // embed（leaf/table のみ）。版突合ガードは EmbeddingProvider 実装内。
    let embeddable: Vec<_> = chunks
        .iter()
        .filter(|c| c.kind != ChunkKind::Parent)
        .collect();
    // searchable_text() は本文の String を新規に作る。埋め込みと Tantivy で 2 度呼ぶと
    // 文書全文ぶんの確保が二重に走るので、1 度だけ作って使い回す。
    let texts: Vec<String> = embeddable.iter().map(|c| c.searchable_text()).collect();
    let embedded =
        crate::telemetry::embed(deps.embedder.as_ref(), ctx, EmbedInput::Document, &texts).await?;
    if embedded.vectors.len() != embeddable.len() {
        return Err(RagError::Worker(format!(
            "埋め込み応答数の不一致: 期待 {} 実際 {}",
            embeddable.len(),
            embedded.vectors.len()
        )));
    }

    // 差替え: rag_chunk（正本）→ Qdrant → Tantivy。
    // 途中失敗はジョブ再試行で全段やり直し（決定的 ID により冪等）。
    // 版の解析品質（#44）はチャンクと同じトランザクションで書く（片方だけ残さない）。
    let quality = VersionQuality::new(parsed.quality, &chunks, chunk_params.max_leaf_chars);
    let signals = quality.signals();
    store::replace_chunks_with_quality(
        &deps.pool,
        ctx,
        message.node_id,
        message.version,
        &chunks,
        &parsed.blocks,
        &authz_tags,
        deps.embedder.model_version(),
        Some((&quality, &signals)),
    )
    .await?;
    count_quality_signals(&signals);

    let points: Vec<ChunkPoint> = embeddable
        .iter()
        .zip(embedded.vectors)
        .map(|(chunk, vector)| ChunkPoint {
            chunk_id: chunk.id,
            node_id: message.node_id,
            version: message.version,
            vector,
            authz_tags: authz_tags.clone(),
        })
        .collect();
    if points.is_empty() {
        // 見出しのみ等で埋め込み対象ゼロ: dimension=0 の collection 初期化を避け、
        // 旧版の残骸だけ掃除する（未インジェストなら 404 no-op）。
        deps.vector.delete_node(ctx, message.node_id).await?;
    } else {
        deps.vector.ensure_ready(embedded.dimension).await?;
        deps.vector.upsert(ctx, &points).await?;
        deps.vector
            .delete_stale_versions(ctx, message.node_id, message.version)
            .await?;
    }

    replace_fulltext(
        deps,
        ctx,
        message.node_id,
        embeddable
            .iter()
            .map(|c| c.id)
            .zip(texts)
            .map(|(id, text)| (id, message.version, text))
            .collect(),
        authz_tags,
    )
    .await?;

    Ok(IndexOutcome::Indexed {
        chunks: chunks.len(),
    })
}

/// 閾値を超えた信号ごとに `rag.ingest.parse_quality{signal}` を 1 増やす（#44）。
///
/// 保存（チャンクと同じトランザクション）が成功した後にだけ呼ぶ。ジョブの再試行で同じ版が
/// 再び成功すればまた増えるが、「怪しい文書の取り込みがあった」ことを見る用途なので許容する。
fn count_quality_signals(signals: &[QualitySignal]) {
    if signals.is_empty() {
        return;
    }
    let counter = opentelemetry::global::meter("shiki.rag")
        .u64_counter("rag.ingest.parse_quality")
        .with_description("閾値を超えた解析品質の信号（版の取り込みごと）")
        .build();
    for signal in signals {
        counter.add(
            1,
            &[opentelemetry::KeyValue::new("signal", signal.as_str())],
        );
    }
}

/// フォルダの move/delete/restore を子孫ファイルの個別ジョブへ展開する。
///
/// 1 フォルダ＝1 ジョブで巨大サブツリーを処理せず、ファイル単位のジョブに分割して
/// jobq の vt/リトライ/冪等（(tenant, node, version, op)）へ乗せる。展開先の version は
/// 各ファイルの現行版（フォルダ操作で子の version は変わらないため、同一フォルダの
/// 再操作は展開先ジョブの冪等キーで自然に重複排除される）。
async fn fan_out_folder(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    message: &IngestMessage,
) -> Result<IndexOutcome, RagError> {
    let files = deps
        .indexer_storage
        .descendant_files(ctx.tenant_id(), message.node_id)
        .await?;
    if files.is_empty() {
        return Ok(IndexOutcome::Skipped("empty-folder"));
    }
    let mut tx = deps.pool.begin().await?;
    for (file_id, version) in &files {
        let child = IngestMessage {
            tenant_id: message.tenant_id.clone(),
            org: message.org.clone(),
            node_id: *file_id,
            version: *version,
            op: message.op.clone(),
            actor: message.actor.clone(),
        };
        jobq::enqueue_on(
            &mut tx,
            jobq::NewJob {
                queue: super::RAG_INGEST_QUEUE,
                tenant_id: &message.tenant_id,
                payload: &serde_json::to_value(&child)?,
                trace_id: None,
                max_attempts: deps.config.job_max_attempts,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(IndexOutcome::FannedOut { files: files.len() })
}

/// move: authz_tags の再評価のみ（Task 2.9）。
async fn retag_node(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    message: &IngestMessage,
) -> Result<IndexOutcome, RagError> {
    let Some(snapshot) = deps
        .indexer_storage
        .node_snapshot(ctx.tenant_id(), message.node_id)
        .await?
    else {
        return Ok(IndexOutcome::Skipped("node-missing"));
    };
    if snapshot.deleted || snapshot.kind != "file" {
        return Ok(IndexOutcome::Skipped("not-indexable"));
    }

    let authz_tags = compute_authz_tags(deps, ctx, message.node_id).await?;
    store::update_tags(&deps.pool, ctx, message.node_id, &authz_tags).await?;
    deps.vector
        .set_authz_tags(ctx, message.node_id, &authz_tags)
        .await?;

    // Tantivy は payload 更新ができないため rag_chunk（正本）から再投入する。
    let stored = store::chunks_for_node(&deps.pool, ctx, message.node_id).await?;
    let docs: Vec<(Uuid, i64, String)> = stored
        .iter()
        .filter(|c| c.kind != "parent")
        .map(|c| (c.id, c.version, c.searchable_text()))
        .collect();
    replace_fulltext(deps, ctx, message.node_id, docs, authz_tags).await?;
    Ok(IndexOutcome::Retagged)
}

/// delete: 全索引から除去（Task 2.9）。
async fn remove_node(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    message: &IngestMessage,
) -> Result<IndexOutcome, RagError> {
    // 復元後に遅延到着した古い delete イベントを無視する（生きている索引を消さない）。
    // 削除→復元で node.version は必ず進むため、「現行版が新しく・生存中」なら stale。
    if let Some(snapshot) = deps
        .indexer_storage
        .node_snapshot(ctx.tenant_id(), message.node_id)
        .await?
    {
        if !snapshot.deleted && snapshot.version > message.version {
            return Ok(IndexOutcome::Skipped("superseded"));
        }
    }
    deps.vector.delete_node(ctx, message.node_id).await?;
    let deps2 = Arc::clone(deps);
    let ctx2 = ctx.clone();
    let node_id = message.node_id;
    tokio::task::spawn_blocking(move || deps2.fulltext.delete_node(&ctx2, node_id))
        .await
        .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))??;
    store::delete_node(&deps.pool, ctx, message.node_id).await?;
    Ok(IndexOutcome::Deleted)
}

/// authz_tags = file 自身 ＋ 祖先フォルダ群（名前空間化のまま・PIT-1 (b)）。
async fn compute_authz_tags(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<Vec<String>, RagError> {
    let ancestors = deps
        .indexer_storage
        .ancestor_folder_ids(ctx.tenant_id(), node_id)
        .await?;
    let mut tags = Vec::with_capacity(ancestors.len() + 1);
    tags.push(ctx.ns().file(&node_id.to_string()).as_str().to_string());
    for folder in ancestors {
        tags.push(ctx.ns().folder(&folder.to_string()).as_str().to_string());
    }
    Ok(tags)
}

/// Tantivy 差替え（同期 API のため spawn_blocking）。
async fn replace_fulltext(
    deps: &Arc<PipelineDeps>,
    ctx: &AuthContext,
    node_id: Uuid,
    docs: Vec<(Uuid, i64, String)>,
    authz_tags: Vec<String>,
) -> Result<(), RagError> {
    let deps2 = Arc::clone(deps);
    let ctx2 = ctx.clone();
    tokio::task::spawn_blocking(move || {
        let fulltext_docs: Vec<FulltextDoc<'_>> = docs
            .iter()
            .map(|(chunk_id, version, text)| FulltextDoc {
                chunk_id: *chunk_id,
                node_id,
                version: *version,
                text,
                authz_tags: &authz_tags,
            })
            .collect();
        deps2.fulltext.replace_node(&ctx2, node_id, &fulltext_docs)
    })
    .await
    .map_err(|e| RagError::Fulltext(format!("spawn_blocking: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Excel を入れた Windows のブラウザーが `.csv` に付ける MIME は、名前が `.csv` のときだけ CSV として取り込む
    /// （本物の `.xls` は取り込まない・D-118）。
    #[test]
    fn ms_excel_csv_is_parsed_as_csv() {
        let ms_excel = Some("application/vnd.ms-excel");
        assert_eq!(
            parsable_type(ms_excel, "経費.csv").as_deref(),
            Some("text/csv")
        );
        assert_eq!(
            parsable_type(ms_excel, "経費.CSV").as_deref(),
            Some("text/csv")
        );
        assert_eq!(parsable_type(ms_excel, "経費.xls"), None);
        assert_eq!(parsable_type(ms_excel, ".csv"), None);
        assert_eq!(
            parsable_type(Some("text/csv; charset=shift_jis"), "a.csv").as_deref(),
            Some("text/csv")
        );
        assert_eq!(parsable_type(Some("image/png"), "a.csv"), None);
        assert_eq!(parsable_type(None, "a.csv"), None);
    }

    /// 一太郎は MIME に依らず名前の `.jtd` で取り込む（ブラウザーは `application/octet-stream` を付ける）。
    #[test]
    fn jtd_is_recognised_by_its_name() {
        for content_type in [None, Some("application/octet-stream"), Some("")] {
            assert_eq!(
                parsable_type(content_type, "申請書.jtd").as_deref(),
                Some(JTD_TYPE)
            );
        }
        assert_eq!(parsable_type(None, "OLD.JTD").as_deref(), Some(JTD_TYPE));
        assert_eq!(parsable_type(None, ".jtd"), None);
        assert_eq!(parsable_type(None, "申請書.jtdx"), None);
    }

    /// 一太郎の変換の時間切れは混雑でも起きるので、取り込まないまま終わらせず再試行する。
    #[test]
    fn jtd_timeout_is_retried() {
        let error = RagError::ConvertTimedOut;
        assert!(error.is_transient());
        assert_eq!(error.kind(), "convert_timed_out");
        assert_eq!(error.document_rejection_code(), None);
    }

    #[test]
    fn ingest_skip_matches_supported_types_and_size_limit() {
        assert_eq!(
            ingest_skip(Some("application/pdf"), "a.pdf", Some(10), 100),
            None
        );
        assert_eq!(
            ingest_skip(Some("Text/Plain; charset=utf-8"), "a.txt", None, 100),
            None,
            "パラメータ・大小文字は無視する"
        );
        assert_eq!(
            ingest_skip(Some("image/png"), "a.png", Some(10), 100),
            Some(IngestSkip::UnsupportedType)
        );
        assert_eq!(
            ingest_skip(None, "a", Some(10), 100),
            Some(IngestSkip::UnsupportedType)
        );
        assert_eq!(
            ingest_skip(Some("application/pdf"), "a.pdf", Some(101), 100),
            Some(IngestSkip::TooLarge)
        );
    }

    /// 信号が無ければ何もせず、あれば信号ごとに記録する（グローバルの meter は既定で no-op）。
    #[test]
    fn count_quality_signals_accepts_every_signal() {
        count_quality_signals(&[]);
        count_quality_signals(&QualitySignal::ALL);
    }
}
