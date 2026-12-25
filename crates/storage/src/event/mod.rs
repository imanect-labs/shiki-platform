//! 書込イベント発行（Task 1.8）。
//!
//! create/update/delete/move 等の書込ごとに**ドメインイベント**（node_id, version, op,
//! org, actor）を `storage_event_outbox` へ発行する。発行は各 [`StorageService`] 書込
//! メソッドの**既存トランザクションに相乗り**し（[`emit_on`]）、メタ書込と原子的にコミット
//! される（outbox パターン＝書込とイベントの整合を担保）。
//!
//! 購読側（Phase 2 ingestion）は [`claim`] → 処理 → [`mark_processed`] の順で **at-least-once**
//! に消費する（commit 前にクラッシュすればロールバックで再配信される）。jobq への relay・
//! DLQ・リトライは消費者がいる Phase 2（Task 2.8）で配線する。FUSE 経由の書込（Phase 4）も
//! StorageService を通るため、この経路に自動で乗る。
//!
//! **モジュール構成**:
//! - 本モジュール: 発行（[`emit_on`]）・`processed_at` 経路の消費（[`claim`]/[`mark_processed`]）・
//!   読み取り専用のライブテール（[`latest_event_id`]/[`peek_app_events_after`]）。
//! - [`delivery`]: per-consumer 配送台帳（P10-A0）。
//! - [`ack`]: `processed_at` で ack するコンシューマ（RAG の relay）の登録（GC が `processed_at` を待つかの正本）。
//! - [`gc`]: GC と滞留観測（#413）。バックグラウンド実行は [`crate::outbox_gc`]。
//! - [`stream`]: 購読ストリームの配信位置（`delivery_seq`・Phase 15 Task 15.6）。
//!
//! [`StorageService`]: crate::service::StorageService

mod ack;
mod delivery;
mod gc;
mod origin;
mod stream;

pub use ack::{ack_consumers, register_ack_consumer, unregister_ack_consumer, RAG_ACK_CONSUMER};
pub use delivery::{
    claim_probe, claim_table_undelivered, claim_undelivered, claim_undelivered_after,
    claim_undelivered_hinted, mark_delivered, register_consumer, register_consumer_on_pool,
    registered_consumers, unregister_consumer, ClaimHints, ClaimLock, ClaimPlan, ClaimProbe,
    CLAIM_FULL_SWEEP_INTERVAL, CLAIM_SWEEP_INTERVAL,
};
pub use gc::{
    gc_delivered, gc_delivered_registered, outbox_backlog, ConsumerLag, HeadBlocker, OutboxBacklog,
    DEFAULT_GC_BATCH,
};
pub use origin::{write_origins, WriteOrigin, ORIGIN_RUN_KEY};
pub use stream::{
    lock_consumer_seq, mark_delivered_seq, private_payloads, stream_bounds, stream_entries_after,
    undelivered_table_events, StreamBounds, StreamEntry,
};

use authz::AuthContext;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// 書込操作の種別。購読側は `op` で再索引の挙動を切り替える
/// （create/update→再パース、move/rename→authz_tags 再評価、delete→索引除去、restore→再索引）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOp {
    Create,
    Update,
    Rename,
    Move,
    Delete,
    Restore,
    /// 社内文書の検索への取り込み直しの依頼（内容もメタも変わらない・D-126・GAP-51）。
    ///
    /// 取り込みの記録が無いファイル（検索を有効にする前に置いた・前の版の不具合で取り込みを飛ばした）と、取り込みに
    /// 失敗したファイルを、いまの内容のバージョンで取り込み直す。積むのは社内文書の検索（`rag`）で、読むのも取り込みの
    /// relay だけ。ほかの consumer（ワークフローのきっかけ・ミニアプリの関数・購読）は `op` を許可した値で絞るので、
    /// このイベントは読み飛ばす（ファイルの保存のきっかけにならない）。
    Reindex,
}

impl WriteOp {
    pub fn as_str(self) -> &'static str {
        match self {
            WriteOp::Create => "create",
            WriteOp::Update => "update",
            WriteOp::Rename => "rename",
            WriteOp::Move => "move",
            WriteOp::Delete => "delete",
            WriteOp::Restore => "restore",
            WriteOp::Reindex => "reindex",
        }
    }
}

/// 発行する 1 件の書込イベント（正規化フィールド）。
///
/// `(node_id, version)` が購読側の冪等キー。`payload` には kind・blob_sha256・親の変化など
/// 消費者の利便/冪等に要る詳細を入れる（org/tenant_id/actor は `AuthContext` から束ねる）。
pub struct WriteEvent {
    pub node_id: Uuid,
    pub version: i64,
    pub op: WriteOp,
    pub payload: Value,
}

/// 既存トランザクション上で 1 件発行する（書込と同一 txn で原子的に outbox へ入れる）。
///
/// consumer 非公開部には書込の由来の run の印だけを載せる（[`origin`]・run の書込でなければ `null`）。
pub async fn emit_on(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    event: WriteEvent,
    trace_id: Option<&str>,
) -> Result<(), StorageError> {
    let payload_str = event.payload.to_string();
    let private_str = origin::with_origin(ctx, None).to_string();
    // 書込んだリクエストの context。relay がインジェストのジョブへ運ぶ（crates/jobq の trace）。
    let traceparent = jobq::current_traceparent(trace_id);
    sqlx::query(
        "INSERT INTO storage_event_outbox \
         (org, tenant_id, node_id, version, op, actor, trace_id, payload, private_payload, \
          traceparent) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::jsonb, $9::jsonb, $10)",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(event.node_id)
    .bind(event.version)
    .bind(event.op.as_str())
    .bind(&ctx.principal().id)
    .bind(trace_id)
    .bind(&payload_str)
    .bind(&private_str)
    .bind(traceparent)
    .execute(conn)
    .await?;
    Ok(())
}

/// 既存トランザクション上で複数件を 1 文で発行する（一括書込・各件に consumer 非公開の材料を添える）。
///
/// `private_payload` は `storage_event_outbox.private_payload` へ入り、**汎用の consumer
/// （[`claim`] / [`claim_undelivered`] / [`peek_app_events_after`]）は読まない**。購読ストリームの
/// before 判定の旧値など、外へ出してはならない材料だけを置く（Phase 15 Task 15.6）。書込の由来の run の印は
/// ここで必ず足す（[`origin`]・材料の無い件も印だけの非公開部を持つ）。
pub async fn emit_many_on(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    events: &[(WriteEvent, Option<Value>)],
    trace_id: Option<&str>,
) -> Result<(), StorageError> {
    if events.is_empty() {
        return Ok(());
    }
    let mut node_ids = Vec::with_capacity(events.len());
    let mut versions = Vec::with_capacity(events.len());
    let mut ops = Vec::with_capacity(events.len());
    let mut payloads = Vec::with_capacity(events.len());
    let mut privates: Vec<String> = Vec::with_capacity(events.len());
    for (e, p) in events {
        node_ids.push(e.node_id);
        versions.push(e.version);
        ops.push(e.op.as_str().to_string());
        payloads.push(e.payload.to_string());
        privates.push(origin::with_origin(ctx, p.as_ref()).to_string());
    }
    let traceparent = jobq::current_traceparent(trace_id);
    sqlx::query(
        "INSERT INTO storage_event_outbox \
         (org, tenant_id, node_id, version, op, actor, trace_id, payload, private_payload, \
          traceparent) \
         SELECT $1, $2, e.node_id, e.version, e.op, $3, $4, e.payload::jsonb, e.private::jsonb, \
                $10 \
         FROM unnest($5::uuid[], $6::int8[], $7::text[], $8::text[], $9::text[]) \
              WITH ORDINALITY AS e(node_id, version, op, payload, private, ord) \
         ORDER BY e.ord",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(&ctx.principal().id)
    .bind(trace_id)
    .bind(&node_ids)
    .bind(&versions)
    .bind(&ops)
    .bind(&payloads)
    .bind(&privates)
    .bind(traceparent)
    .execute(conn)
    .await?;
    Ok(())
}

/// outbox から取り出した未処理イベント（購読側 DTO）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEvent {
    pub id: i64,
    pub org: String,
    pub tenant_id: String,
    pub node_id: Uuid,
    pub version: i64,
    pub op: String,
    pub actor: String,
    pub trace_id: Option<String>,
    /// 書込んだリクエストの W3C `traceparent`。[`claim`] だけが読む（他の経路では `None`）。
    pub traceparent: Option<String>,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    /// 対象ノードが**システム領域**か（#392・`node.system`）。
    ///
    /// 索引消費者（`shiki_rag` の relay）はこれが true のイベントを **rag_ingest へ流さない**
    /// （使い捨ての作業メモを社内検索に載せない）。outbox 自体は忠実なログのままにしておき、
    /// 「索引すべきか」の判断は索引側に置く（他の consumer の挙動を変えない）。
    pub system: bool,
}

/// [`claim`] と [`claim_tenant`] の SQL（`$1` は件数・`$filter` は未処理の条件に足す絞り込み）。
macro_rules! claim_sql {
    ($filter:literal) => {
        concat!(
            "SELECT o.id, o.org, o.tenant_id, o.node_id, o.version, o.op, o.actor, o.trace_id, \
                    o.traceparent, o.payload, o.created_at, coalesce(n.system, false) AS system \
             FROM storage_event_outbox o \
             LEFT JOIN node n ON n.id = o.node_id \
             WHERE o.processed_at IS NULL ",
            $filter,
            "ORDER BY o.id \
             FOR NO KEY UPDATE OF o SKIP LOCKED \
             LIMIT $1"
        )
    };
}

/// 未処理イベントを FIFO で `limit` 件まで取り出す（**呼び出し側の txn 上で**）。
///
/// `FOR NO KEY UPDATE SKIP LOCKED` で同時消費者が同じ行を二重に掴まないようにする（`FOR UPDATE` にすると、
/// 台帳コンシューマの [`ClaimLock::Serialized`] の claim がこの行を飛ばして配送が遅れる）。掴んだ行は
/// 同一 txn 内で処理 → [`mark_processed`] → commit する。commit 前に失敗すればロックが解放され
/// **未処理のまま再配信**される（at-least-once）。
pub async fn claim(conn: &mut PgConnection, limit: i64) -> Result<Vec<OutboxEvent>, StorageError> {
    let rows: Vec<OutboxRow> = sqlx::query_as(claim_sql!(""))
        .bind(limit)
        .fetch_all(conn)
        .await?;
    Ok(rows.into_iter().map(OutboxRow::into_event).collect())
}

/// [`claim`] を 1 テナントのイベントに絞る（ほかのテナントの未処理のイベントは掴まない）。
///
/// 本番の消費者は全テナントを [`claim`] で流す。これは、共有のデータベースで relay を自分で回す結合テストが、
/// ほかのテストのテナントのイベントを処理済みにしないために使う（BUG-159）。
pub async fn claim_tenant(
    conn: &mut PgConnection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<OutboxEvent>, StorageError> {
    let rows: Vec<OutboxRow> = sqlx::query_as(claim_sql!("AND o.tenant_id = $2 "))
        .bind(limit)
        .bind(tenant_id)
        .fetch_all(conn)
        .await?;
    Ok(rows.into_iter().map(OutboxRow::into_event).collect())
}

/// 処理済みイベントを ack する（`processed_at` を立てる・[`claim`] と同一 txn 内で呼ぶ）。
pub async fn mark_processed(conn: &mut PgConnection, ids: &[i64]) -> Result<(), StorageError> {
    if ids.is_empty() {
        return Ok(());
    }
    // tenant-sql: allow(outbox リレーの処理済み ack（claim と同じ txn）)
    sqlx::query("UPDATE storage_event_outbox SET processed_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 読み取り専用の覗き見（app-gateway `events.subscribe`・Task 9.8）。
//
// 配送状態（processed_at / outbox_delivery）に一切触れない**ライブテール**用。SSE 購読者は
// 接続時点のカーソル（[`latest_event_id`]）から [`peek_app_events_after`] をポーリングする。
// 耐久配送ではない（GC 済みイベントは見えない）——B2 関数トリガの at-least-once 消費は
// [`claim_undelivered`]（配送台帳）を使うこと。
// ---------------------------------------------------------------------------

/// テナント内 outbox の現在の最大 id（SSE 購読の開始カーソル）。イベントが無ければ 0。
pub async fn latest_event_id(pool: &sqlx::PgPool, tenant_id: &str) -> Result<i64, StorageError> {
    let (id,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(MAX(id), 0) FROM storage_event_outbox WHERE tenant_id = $1",
    )
    .bind(tenant_id)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// `after_id` より後の**アプリ向けドメインイベント**（`payload.event_type` 付き）を id 順に返す。
///
/// storage の生の書込イベント（file create 等・event_type なし）は含めない（ノード可視性の
/// 再検証なしにアプリへ流さない）。呼び出し側がテーブル束縛等の追加フィルタを行う。
///
/// レコード変更（`data.record.changed`・構造化データの `stream::outbox` が積む）も SQL 側で除く。
/// ライブテールはこれを流さない（購読者ごとの行述語・マスクを評価する専用の配信だけが流す）ので、
/// 取得してから捨てると、取込が 1 行ごとに積む大量の変更の後ろでアプリ向けイベントが `limit` 件ずつ
/// しか進まず大きく遅れる。
/// 部分索引 `storage_event_outbox_app_event_idx` の述語と同じ形で書く。
pub async fn peek_app_events_after(
    pool: &sqlx::PgPool,
    tenant_id: &str,
    after_id: i64,
    limit: i64,
) -> Result<Vec<OutboxEvent>, StorageError> {
    let rows: Vec<OutboxRow> = sqlx::query_as(
        "SELECT o.id, o.org, o.tenant_id, o.node_id, o.version, o.op, o.actor, o.trace_id, \
                o.payload, o.created_at, coalesce(n.system, false) AS system \
         FROM storage_event_outbox o \
         LEFT JOIN node n ON n.id = o.node_id \
         WHERE o.tenant_id = $1 AND o.id > $2 AND o.payload ? 'event_type' \
           AND o.payload ->> 'event_type' <> 'data.record.changed' \
         ORDER BY o.id LIMIT $3",
    )
    .bind(tenant_id)
    .bind(after_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(OutboxRow::into_event).collect())
}

/// テーブル（`record_id` を渡せばその行）のデータ変更のイベント（`data.record.changed` と
/// `data.record.transitioned`）のうち、位置が `after_id` より後で版が `after_version` より後のものを id 順に
/// 最大 `limit` 件読む（読み取り専用・配送状態に触れない・配送済みかを問わない）。
///
/// ワークフローの wait(event) の受付の突合（BUG-42）が、購読の commit より先に配送された変更を引き直すのに
/// 使う。保持期間の GC で消えたイベントは返らない。event_type / table_id は列に写してある（migration 0115・
/// #1074）。2 種とも索引 `storage_event_outbox_table_change_idx`（tenant_id, payload_table_id, payload_event_type, id）
/// を id の順にたどれるよう、列の `=` で引く（RLS の下でも jsonb の取り出しは索引の条件に使えない）。
#[allow(clippy::too_many_arguments)]
pub async fn data_change_events_after(
    conn: &mut PgConnection,
    tenant_id: &str,
    table_id: Uuid,
    record_id: Option<Uuid>,
    after_id: i64,
    after_version: i64,
    limit: i64,
) -> Result<Vec<OutboxEvent>, StorageError> {
    const COLS: &str =
        "o.id, o.org, o.tenant_id, o.node_id, o.version, o.op, o.actor, o.trace_id, \
                        o.payload, o.created_at";
    const MATCH: &str = "o.tenant_id = $1 AND o.payload_table_id = $2 \
                         AND ($3::text IS NULL OR o.payload ->> 'record_id' = $3) \
                         AND o.id > $4 AND o.version > $5";
    // tenant-sql: allow(tenant 条件は MATCH の o.tenant_id = $1 にあり format! で差し込む・字句の誤検知)
    let sql = format!(
        "SELECT * FROM ( \
           (SELECT {COLS} FROM storage_event_outbox o \
             WHERE o.payload_event_type = 'data.record.changed' AND {MATCH} \
             ORDER BY o.id LIMIT $6) \
           UNION ALL \
           (SELECT {COLS} FROM storage_event_outbox o \
             WHERE o.payload_event_type = 'data.record.transitioned' AND {MATCH} \
             ORDER BY o.id LIMIT $6) \
         ) e ORDER BY e.id LIMIT $6"
    );
    let rows: Vec<OutboxRow> = sqlx::query_as(&sql)
        .bind(tenant_id)
        .bind(table_id.hyphenated().to_string())
        .bind(record_id.map(|r| r.hyphenated().to_string()))
        .bind(after_id)
        .bind(after_version)
        .bind(limit.max(0))
        .fetch_all(conn)
        .await?;
    Ok(rows.into_iter().map(OutboxRow::into_event).collect())
}

#[derive(sqlx::FromRow)]
struct OutboxRow {
    id: i64,
    org: String,
    tenant_id: String,
    node_id: Uuid,
    version: i64,
    op: String,
    actor: String,
    trace_id: Option<String>,
    /// 共有の行構造体なので既定 `None`（[`claim`] だけが列を選ぶ。`system` と同じ理由）。
    #[sqlx(default)]
    traceparent: Option<String>,
    payload: Value,
    created_at: DateTime<Utc>,
    /// `#[sqlx(default)]`: **この行構造体は 3 つのクエリで共有される**
    /// （本モジュールの [`claim`]・[`peek_app_events_after`]、および
    /// [`delivery::claim_undelivered`]）。列を足し忘れたクエリがあると `query_as` は実行時に
    /// 失敗し、その経路の機能が丸ごと止まる（app-gateway の SSE が無音になる形で実際に踏んだ）。
    /// 既定 false へ落とすことで、最悪でも「system 判定が付かない＝従来どおり索引する」に留める。
    /// 判定を必要とする経路（rag の relay）が読むクエリには必ず列を入れること。
    #[sqlx(default)]
    system: bool,
}

impl OutboxRow {
    fn into_event(self) -> OutboxEvent {
        OutboxEvent {
            id: self.id,
            org: self.org,
            tenant_id: self.tenant_id,
            node_id: self.node_id,
            version: self.version,
            op: self.op,
            actor: self.actor,
            trace_id: self.trace_id,
            traceparent: self.traceparent,
            payload: self.payload,
            created_at: self.created_at,
            system: self.system,
        }
    }
}
