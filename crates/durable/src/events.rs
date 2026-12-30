//! append-only イベントログ（`(キー, seq)` 単調 seq・exactly-once・fencing ゲート）。

use serde::de::DeserializeOwned;
use sqlx::types::Json;
use sqlx::PgExecutor;

use crate::spec::{assert_ident, bind_key, EventTableSpec, Key, RunTableSpec};

/// 採番カウンタ列名。イベントログを持つドメインでは必須（設定漏れはプログラミングエラー）。
fn event_seq_column(run: &RunTableSpec) -> &'static str {
    // 設定漏れはプログラミングエラー。`assert_ident` と同じく**リリースでも**落として、
    // 不正な SQL を組ませない（silently seq が壊れる方が高くつく）。
    let col = run.event_seq_column.unwrap_or_default();
    assert!(
        !col.is_empty(),
        "イベントを追記するドメインは RunTableSpec::event_seq_column が必要: {}",
        run.table
    );
    col
}

/// ステータスの並びを SQL の `IN` の中身にする（識別子の形だけを通す）。
fn quoted(statuses: &[&'static str]) -> String {
    statuses
        .iter()
        .map(|s| {
            assert_ident(s);
            format!("'{s}'")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// イベントを append-only で追記する（単調 seq・exactly-once）。
///
/// **fencing 一致（＝現リース保持ワーカー）時のみ**追記する（ゾンビ書込拒否）。
/// fencing 不一致は seq を返さず `None`（呼び出し側はリース喪失として停止する）。
/// Redis への publish は呼び出し側が seq 確定後に行う（DB=truth・Redis=best-effort）。
pub async fn append_event<'e>(
    exec: impl PgExecutor<'e>,
    run: &RunTableSpec,
    ev: &EventTableSpec,
    key: &Key<'_>,
    kind: &str,
    payload: &serde_json::Value,
    fencing_token: i64,
) -> Result<Option<i64>, sqlx::Error> {
    append_event_while(exec, run, ev, key, kind, payload, fencing_token, &[]).await
}

/// [`append_event`] に、run 行のステータスが `open_statuses` のどれかであることも求める（空なら問わない）。
///
/// 採番は run 行を書き換えるので、終わった run の行を動かしたくないドメインはこちらを使う。
#[allow(clippy::too_many_arguments)] // append_event の引数＋状態。
pub async fn append_event_while<'e>(
    exec: impl PgExecutor<'e>,
    run: &RunTableSpec,
    ev: &EventTableSpec,
    key: &Key<'_>,
    kind: &str,
    payload: &serde_json::Value,
    fencing_token: i64,
    open_statuses: &[&'static str],
) -> Result<Option<i64>, sqlx::Error> {
    run.validate();
    ev.validate();
    let open = if open_statuses.is_empty() {
        String::new()
    } else {
        format!(" AND {} IN ({})", run.status_column, quoted(open_statuses))
    };
    let n = key.len();
    // run 行から写す列（chat の tenant_id 等）は採番と同じ RETURNING で取る（親の正本を写す・#815）。
    let (copied_cols, copied_vals, copied_ret) = ev.copied_column_sql(key);
    // seq は run 行のカウンタを `UPDATE ... RETURNING` で採る（`max(seq)+1` を数えない）。
    // 同じ UPDATE が行ロックと採番を兼ねるので、並行追記でも seq は重複しない。
    // 詳細は `RunTableSpec::event_seq_column` のコメント。
    let sql = format!(
        "WITH bumped AS (UPDATE {run_table} SET {ctr} = {ctr} + 1 \
                         WHERE {pred} AND {fencing} = ${f}{open} RETURNING {ctr} AS next_seq{copied_ret}) \
         INSERT INTO {evt} ({key_cols}{copied_cols}, {seq}, {kind_col}, {payload_col}) \
         SELECT {key_vals}{copied_vals}, bumped.next_seq, ${k}, ${p} FROM bumped \
         RETURNING {seq}",
        evt = ev.table,
        key_cols = key.column_list(),
        seq = ev.seq_column,
        kind_col = ev.kind_column,
        payload_col = ev.payload_column,
        key_vals = key.placeholders(),
        pred = key.predicate(),
        ctr = event_seq_column(run),
        k = n + 1,
        p = n + 2,
        fencing = run.fencing_column,
        run_table = run.table,
        f = n + 3,
    );
    bind_key!(sqlx::query_scalar::<_, i64>(&sql), key)
        .bind(kind)
        .bind(Json(payload))
        .bind(fencing_token)
        .fetch_optional(exec)
        .await
}

/// fencing を無視してイベントを追記する（強制失敗・sweeper 用の backstop）。
///
/// run 行のステータスが `allowed_statuses`（例: `["queued", "running"]`）のときのみ
/// 追記する（既に端末状態なら `None` で no-op）。
pub async fn append_event_unfenced<'e>(
    exec: impl PgExecutor<'e>,
    run: &RunTableSpec,
    ev: &EventTableSpec,
    key: &Key<'_>,
    kind: &str,
    payload: &serde_json::Value,
    allowed_statuses: &[&'static str],
) -> Result<Option<i64>, sqlx::Error> {
    run.validate();
    ev.validate();
    let statuses = quoted(allowed_statuses);
    let n = key.len();
    let (copied_cols, copied_vals, copied_ret) = ev.copied_column_sql(key);
    let sql = format!(
        "WITH bumped AS (UPDATE {run_table} SET {ctr} = {ctr} + 1 \
                         WHERE {pred} AND {status} IN ({statuses}) RETURNING {ctr} AS next_seq{copied_ret}) \
         INSERT INTO {evt} ({key_cols}{copied_cols}, {seq}, {kind_col}, {payload_col}) \
         SELECT {key_vals}{copied_vals}, bumped.next_seq, ${k}, ${p} FROM bumped \
         RETURNING {seq}",
        evt = ev.table,
        key_cols = key.column_list(),
        seq = ev.seq_column,
        kind_col = ev.kind_column,
        payload_col = ev.payload_column,
        key_vals = key.placeholders(),
        pred = key.predicate(),
        ctr = event_seq_column(run),
        k = n + 1,
        p = n + 2,
        run_table = run.table,
        status = run.status_column,
    );
    bind_key!(sqlx::query_scalar::<_, i64>(&sql), key)
        .bind(kind)
        .bind(Json(payload))
        .fetch_optional(exec)
        .await
}

/// `from_seq` より後のイベントを seq 順に replay する（真実のソース・SSE の補填/復元）。
pub async fn replay_events<'e, T>(
    exec: impl PgExecutor<'e>,
    ev: &EventTableSpec,
    key: &Key<'_>,
    from_seq: i64,
) -> Result<Vec<(i64, T)>, sqlx::Error>
where
    T: DeserializeOwned + Send + Unpin + 'static,
{
    ev.validate();
    let n = key.len();
    let sql = format!(
        "SELECT {seq}, {payload} FROM {evt} \
         WHERE {pred} AND {seq} > ${s} ORDER BY {seq}",
        seq = ev.seq_column,
        payload = ev.payload_column,
        evt = ev.table,
        pred = key.predicate(),
        s = n + 1,
    );
    let rows: Vec<(i64, Json<T>)> = bind_key!(sqlx::query_as(&sql), key)
        .bind(from_seq)
        .fetch_all(exec)
        .await?;
    Ok(rows.into_iter().map(|(seq, p)| (seq, p.0)).collect())
}
