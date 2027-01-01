//! rag_chunk / rag_ingest_job の永続化（本文の正本・Task 2.2/2.8）。
//!
//! Qdrant / Tantivy には ID＋検索用データのみを持たせ、本文と authz_tags の正本は
//! Postgres の `rag_chunk` が持つ。move（タグ再評価）・全文の再投入・検索の
//! ハイドレーションはここを読む。

use std::collections::HashSet;

use authz::AuthContext;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::error::RagError;
use crate::quality::{QualitySignal, VersionQuality};
use crate::search_types::DocChunk;
use crate::types::{Chunk, ChunkKind, ParsedBlock};

/// rag_chunk の 1 行（ハイドレーション・再投入用）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StoredChunk {
    pub id: Uuid,
    pub node_id: Uuid,
    pub version: i64,
    pub parent_id: Option<Uuid>,
    pub kind: String,
    pub page: Option<i32>,
    pub heading_path: Vec<String>,
    pub content: String,
    pub authz_tags: Vec<String>,
}

impl StoredChunk {
    /// 全文索引・埋め込みに使う検索用テキスト（`Chunk::searchable_text` と同じ規約）。
    pub fn searchable_text(&self) -> String {
        if self.heading_path.is_empty() {
            self.content.clone()
        } else {
            format!("{}\n{}", self.heading_path.join(" > "), self.content)
        }
    }
}

/// 1 文の INSERT に載せる行数の上限。
///
/// Postgres のバインド引数は 1 文あたり 65535 個までで、rag_chunk は 1 行が 21 個を使うので
/// 上限は約 3100 行（doc_block は 11 個）。余裕を見てここで切る。
const INSERT_BATCH_ROWS: usize = 1000;

/// ノードのチャンクを差し替える（旧版含む全行 DELETE → 新版 INSERT・単一 Tx）。
///
/// 同じトランザクションで、この版のブロック列（`doc_block`）も書く。ブロック列は版ごとに
/// 残す（古い版を引用した会話の出典パネル用・#508）。
///
/// 決定的 chunk_id と合わせ、同一版の再実行も冪等になる。
#[allow(clippy::too_many_arguments)] // 対象ノード・版・チャンク・ブロック・タグ・モデル版は本質的。
pub async fn replace_chunks(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
    chunks: &[Chunk],
    blocks: &[ParsedBlock],
    authz_tags: &[String],
    embedding_model_version: &str,
) -> Result<(), RagError> {
    replace_chunks_with_quality(
        pool,
        ctx,
        node_id,
        version,
        chunks,
        blocks,
        authz_tags,
        embedding_model_version,
        None,
    )
    .await
}

/// [`replace_chunks`] と同じ差し替えに、版の解析品質（#44）の upsert を**同じトランザクション**で足す。
///
/// 品質の行だけ・チャンクだけが書かれた中途半端な状態を残さない（どちらかが失敗すれば両方戻る）。
#[allow(clippy::too_many_arguments)] // replace_chunks の引数＋品質。
pub async fn replace_chunks_with_quality(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
    chunks: &[Chunk],
    blocks: &[ParsedBlock],
    authz_tags: &[String],
    embedding_model_version: &str,
    quality: Option<(&VersionQuality, &[QualitySignal])>,
) -> Result<(), RagError> {
    let mut tx = pool.begin().await?;
    sqlx::query("delete from rag_chunk where tenant_id = $1 and node_id = $2")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .execute(&mut *tx)
        .await?;
    replace_blocks(&mut tx, ctx, node_id, version, blocks).await?;
    // 1 行 1 クエリで回さない。チャンク数は文書長に比例し、空行を持たない大きな
    // text/plain では数万行に達する（PIT-67）。往復ぶんだけトランザクションが伸び、
    // その間 delete で取った行ロックを握り続けることになる。
    for batch in chunks.chunks(INSERT_BATCH_ROWS) {
        let mut qb = sqlx::QueryBuilder::new(
            "insert into rag_chunk \
                 (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, \
                  heading_path, content, char_count, authz_tags, embedding_model_version, \
                  block_start, off_start, block_end, off_end, quote_prefix, quote_suffix, boxes) ",
        );
        qb.push_values(batch, |mut row, chunk| {
            // 埋め込み対象（leaf/table）にのみ model version を刻む（PIT-8）。
            let model_version = match chunk.kind {
                ChunkKind::Parent => None,
                ChunkKind::Leaf | ChunkKind::Table => Some(embedding_model_version),
            };
            row.push_bind(chunk.id)
                .push_bind(ctx.tenant_id())
                .push_bind(ctx.org())
                .push_bind(node_id)
                .push_bind(version)
                .push_bind(chunk.parent_id)
                .push_bind(chunk.kind.as_str())
                .push_bind(chunk.ordinal)
                .push_bind(chunk.page)
                .push_bind(&chunk.heading_path)
                .push_bind(&chunk.content)
                .push_bind(i32::try_from(chunk.content.chars().count()).unwrap_or(i32::MAX))
                .push_bind(authz_tags)
                .push_bind(model_version)
                .push_bind(chunk.anchor.map(|a| a.block_start))
                .push_bind(chunk.anchor.map(|a| a.off_start))
                .push_bind(chunk.anchor.map(|a| a.block_end))
                .push_bind(chunk.anchor.map(|a| a.off_end))
                .push_bind(&chunk.quote_prefix)
                .push_bind(&chunk.quote_suffix)
                .push_bind(sqlx::types::Json(&chunk.boxes));
        });
        // 同一 (node, version) の重複ジョブが並行実行されても衝突しない（決定的 ID
        // かつ内容も決定的なので do nothing で同値。at-least-once 配信の並行冪等性）。
        qb.push(" on conflict (id) do nothing returning id");
        let inserted: Vec<(Uuid,)> = qb.build_query_as().fetch_all(&mut *tx).await?;
        if inserted.len() < batch.len() {
            ensure_skipped_are_own(&mut tx, ctx, node_id, batch).await?;
        }
    }
    // 品質の行は最後に書く。delete_node と同じ rag_chunk → doc_block → rag_parse_quality の順で
    // ロックを取り、同じノードの取り込みと削除が並行してもロック順が逆にならない（デッドロックしない）。
    if let Some((quality, signals)) = quality {
        write_parse_quality(&mut tx, ctx, node_id, version, quality, signals).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// `do nothing` で入らなかった行が、すべて**同じテナント・同じノード**の既存行であることを確かめる。
///
/// 同ノード同版の並行ジョブ（先行 Tx が同じ決定的 ID を入れた）なら同値なので問題ない。
/// 別ノード／別テナントの行と ID が衝突していたら、黙って欠落させず恒久エラーにする
/// （chunk_id = uuid5(node_id, "{version}/{ordinal}") で node.id は大域 PK のため正常系では
/// 起きない・#817）。挿入が全件通ったバッチでは呼ばれない（定常経路のコストは増えない）。
async fn ensure_skipped_are_own(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &AuthContext,
    node_id: Uuid,
    batch: &[Chunk],
) -> Result<(), RagError> {
    let ids: Vec<Uuid> = batch.iter().map(|c| c.id).collect();
    let (foreign,): (i64,) = sqlx::query_as(
        "select count(*) from rag_chunk \
         where id = any($1) and (tenant_id <> $2 or node_id <> $3)",
    )
    .bind(&ids)
    .bind(ctx.tenant_id())
    .bind(node_id)
    .fetch_one(&mut **tx)
    .await?;
    if foreign > 0 {
        tracing::error!(
            %node_id,
            tenant_id = %ctx.tenant_id(),
            foreign,
            "chunk_id が別ノード/別テナントの既存行と衝突（取り込みを拒否）"
        );
        return Err(RagError::ChunkIdConflict {
            node_id,
            count: foreign,
        });
    }
    Ok(())
}

/// ブロック列を残す版の数（ノードごと・新しい順）。
///
/// ノートは編集中に数十秒ごとに版を作るので、全版を残すと本文の写しが際限なく増える。
/// これより古い版を引用した会話は、引用自身が持つ抜粋（snippet）での表示に落ちる。
pub const KEEP_BLOCK_VERSIONS: i64 = 20;

/// この版のブロック列を書き直す（同じ版の再インジェストでも同じ内容になる）。
async fn replace_blocks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
    blocks: &[ParsedBlock],
) -> Result<(), RagError> {
    sqlx::query("delete from doc_block where tenant_id = $1 and node_id = $2 and version = $3")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .bind(version)
        .execute(&mut **tx)
        .await?;
    let numbered: Vec<(i32, &ParsedBlock)> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (i32::try_from(i).unwrap_or(i32::MAX), b))
        .collect();
    for batch in numbered.chunks(INSERT_BATCH_ROWS) {
        let mut qb = sqlx::QueryBuilder::new(
            "insert into doc_block \
                 (tenant_id, org, node_id, version, ordinal, type, level, text, list_marker, \
                  page, prov) ",
        );
        qb.push_values(batch, |mut row, (ordinal, block)| {
            row.push_bind(ctx.tenant_id())
                .push_bind(ctx.org())
                .push_bind(node_id)
                .push_bind(version)
                .push_bind(*ordinal)
                .push_bind(block.block_type.as_str())
                .push_bind(block.level.and_then(|l| i32::try_from(l).ok()))
                .push_bind(&block.text)
                .push_bind(&block.list_marker)
                .push_bind(block.page)
                .push_bind(sqlx::types::Json(&block.prov));
        });
        qb.push(" on conflict do nothing");
        qb.build().execute(&mut **tx).await?;
    }
    // 古い版のブロック列を捨てる（直近 KEEP_BLOCK_VERSIONS 版だけ残す）。
    sqlx::query(
        "delete from doc_block where tenant_id = $1 and node_id = $2 and version < ( \
             select min(version) from ( \
                 select distinct version from doc_block \
                 where tenant_id = $1 and node_id = $2 \
                 order by version desc limit $3 \
             ) recent \
         )",
    )
    .bind(ctx.tenant_id())
    .bind(node_id)
    .bind(KEEP_BLOCK_VERSIONS)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// move: authz_tags を再評価して全行更新する（本文・ベクタは触らない）。
pub async fn update_tags(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    authz_tags: &[String],
) -> Result<(), RagError> {
    sqlx::query("update rag_chunk set authz_tags = $3 where tenant_id = $1 and node_id = $2")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .bind(authz_tags)
        .execute(pool)
        .await?;
    Ok(())
}

/// delete: ノードの全チャンク行と、全版のブロック列を削除する。
pub async fn delete_node(pool: &PgPool, ctx: &AuthContext, node_id: Uuid) -> Result<(), RagError> {
    let mut tx = pool.begin().await?;
    sqlx::query("delete from rag_chunk where tenant_id = $1 and node_id = $2")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from doc_block where tenant_id = $1 and node_id = $2")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from rag_parse_quality where tenant_id = $1 and node_id = $2")
        .bind(ctx.tenant_id())
        .bind(node_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// 版の解析品質を upsert する（同じ版の再取り込みは上書き・#44）。
///
/// 本文は持たない（[`VersionQuality`] は数値とラベルだけ・signals は固定の語彙）。
/// 呼び出しは [`replace_chunks_with_quality`] のトランザクションの中だけ。
async fn write_parse_quality(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
    quality: &VersionQuality,
    signals: &[QualitySignal],
) -> Result<(), RagError> {
    let names: Vec<&str> = signals.iter().map(|s| s.as_str()).collect();
    sqlx::query(
        "insert into rag_parse_quality (tenant_id, node_id, version, metrics, signals) \
         values ($1, $2, $3, $4, $5) \
         on conflict (tenant_id, node_id, version) do update \
         set metrics = excluded.metrics, signals = excluded.signals, created_at = now()",
    )
    .bind(ctx.tenant_id())
    .bind(node_id)
    .bind(version)
    .bind(sqlx::types::Json(quality))
    .bind(&names)
    .execute(conn)
    .await?;
    Ok(())
}

/// 保存済みの版の解析品質（1 行）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StoredParseQuality {
    pub version: i64,
    pub metrics: serde_json::Value,
    pub signals: Vec<String>,
}

/// ノードの版の解析品質（その版の行が無ければ `None`）。
pub async fn parse_quality(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
) -> Result<Option<StoredParseQuality>, RagError> {
    let row = sqlx::query_as::<_, StoredParseQuality>(
        "select version, metrics, signals from rag_parse_quality \
         where tenant_id = $1 and node_id = $2 and version = $3",
    )
    .bind(ctx.tenant_id())
    .bind(node_id)
    .bind(version)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// 版のチャンク列の窓の指定（[`chunks_window`]）。
#[derive(Debug, Clone, Copy)]
pub struct ChunkWindow {
    /// 先頭の ordinal。
    pub from: i32,
    /// 返す件数の上限。
    pub limit: i64,
    /// 先頭（ordinal = `from`）のチャンクだけ、本文をこの文字位置から返す（長いチャンクの続き）。
    pub content_offset: i32,
    /// 1 チャンクで返す本文の上限（文字）。
    pub max_content_chars: i32,
    /// 見出しの文脈の段数の上限と、1 段の上限（文字）。
    pub max_headings: i32,
    pub max_heading_chars: i32,
    /// 1 回で返す本文＋見出しの合計の上限（文字）。先頭の 1 件は必ず返す。
    pub budget_chars: i64,
}

#[derive(sqlx::FromRow)]
struct WindowRow {
    #[sqlx(flatten)]
    chunk: DocChunk,
    next_from: Option<i32>,
}

/// 版のチャンク列の窓（ordinal 順）と、続きがあれば次に `from` へ渡す ordinal。
///
/// **最初から窓の行・窓の本文だけを読む。** 件数・本文と見出しの合計の上限は SQL の中で決め
/// （まず `char_count` と見出しの長さだけで窓を決め、残った行の本文だけを切り詰めて読む）、
/// 上限を超える本文を DB から取り出さない。`unique (node_id, version, ordinal)` の索引に乗る。
/// tenant_id と org で必ず絞る。認可（ファイルの viewer）は呼び出し側が StorageService で済ませていること。
pub async fn chunks_window(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
    version: i64,
    w: ChunkWindow,
) -> Result<(Vec<DocChunk>, Option<i32>), RagError> {
    let rows = sqlx::query_as::<_, WindowRow>(
        "with w as ( \
             select ordinal, \
                    greatest(char_count - case when ordinal = $5 then $7 else 0 end, 0) as rest, \
                    (select coalesce(sum(least(char_length(h), $9)), 0) \
                       from unnest(heading_path[1:$10]) as h) as hlen \
             from rag_chunk \
             where tenant_id = $1 and org = $2 and node_id = $3 and version = $4 and ordinal >= $5 \
             order by ordinal limit $6 + 1 \
         ), k as ( \
             select ordinal, row_number() over (order by ordinal) as rn, \
                    sum(least(rest, $8) + hlen) over (order by ordinal) as run \
             from w \
         ), sel as ( \
             select ordinal, (rn = 1 or run <= $11) and rn <= $6 as keep from k \
         ) \
         select c.ordinal, c.id, c.parent_id, c.kind, c.page, \
                array(select left(t.h, $9) \
                        from unnest(c.heading_path[1:$10]) with ordinality as t(h, i) \
                       order by t.i) as heading_path, \
                substr(c.content, (case when c.ordinal = $5 then $7 else 0 end) + 1, $8) as content, \
                c.char_count, \
                (case when c.ordinal = $5 then $7 else 0 end) as content_offset, \
                c.char_count > (case when c.ordinal = $5 then $7 else 0 end) + $8 \
                    as content_truncated, \
                (select min(ordinal) from sel where not keep) as next_from \
         from rag_chunk c join sel on sel.ordinal = c.ordinal and sel.keep \
         where c.tenant_id = $1 and c.org = $2 and c.node_id = $3 and c.version = $4 \
         order by c.ordinal",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node_id)
    .bind(version)
    .bind(w.from.max(0))
    .bind(w.limit.max(1))
    .bind(w.content_offset.max(0))
    .bind(w.max_content_chars.max(1))
    .bind(w.max_heading_chars.max(1))
    .bind(w.max_headings.max(0))
    .bind(w.budget_chars.max(1))
    .fetch_all(pool)
    .await?;
    let next_from = rows.first().and_then(|r| r.next_from);
    Ok((rows.into_iter().map(|r| r.chunk).collect(), next_from))
}

/// ノードの全チャンク行（move 時の全文再投入用・ordinal 順）。
pub async fn chunks_for_node(
    pool: &PgPool,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<Vec<StoredChunk>, RagError> {
    let rows = sqlx::query_as::<_, StoredChunk>(
        "select id, node_id, version, parent_id, kind, page, heading_path, content, authz_tags \
         from rag_chunk where tenant_id = $1 and node_id = $2 order by ordinal",
    )
    .bind(ctx.tenant_id())
    .bind(node_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// 渡したチャンク ID のうち、いま `rag_chunk` に残っているものを返す（診断の生存確認・#52）。
///
/// 再索引（`replace_chunks`）はノードの旧版の行を消して新しい決定的 ID で入れ直すので、当時の
/// 文脈の控えにある ID が無ければ、その文脈はもう組み立て直せない。**tenant_id で絞り、渡した
/// ID の行の `id` だけを引く**（本文・全件は読まない）。別テナントの行は残っていても返さない。
pub async fn existing_chunk_ids(
    pool: &PgPool,
    ctx: &AuthContext,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, RagError> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<(Uuid,)> =
        sqlx::query_as("select id from rag_chunk where tenant_id = $1 and id = any($2)")
            .bind(ctx.tenant_id())
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// テナント消去（SAAS.2）: rag_chunk / doc_block / rag_parse_quality / rag_ingest_job を破棄する。
pub async fn purge_tenant(conn: &mut PgConnection, tenant_id: &str) -> Result<u64, RagError> {
    let chunks = sqlx::query("delete from rag_chunk where tenant_id = $1")
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let blocks = sqlx::query("delete from doc_block where tenant_id = $1")
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let quality = sqlx::query("delete from rag_parse_quality where tenant_id = $1")
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let jobs = sqlx::query("delete from rag_ingest_job where tenant_id = $1")
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    // まとめての取り込みの進み具合（D-126）。
    let backfills = sqlx::query("delete from rag_backfill where tenant_id = $1")
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    let index_runs = sqlx::query("delete from rag_index_run where tenant_id = $1")
        .bind(tenant_id)
        .execute(conn)
        .await?
        .rows_affected();
    Ok(chunks + blocks + quality + jobs + backfills + index_runs)
}
