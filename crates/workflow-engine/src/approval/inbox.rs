//! 承認の受信箱の台帳の照会と、判断に添えるコメントの台帳（API が使う・GAP-08）。
//!
//! ここは台帳（「誰の受信箱に出すか」）だけを引く。**行が本人に見えるか・今の状態が停止時の状態か**は、API が
//! 承認者本人の `AuthContext` で data のチョークポイントを通して読み直して判定する（二段の 2 段目）。担当者で
//! あることは権限の正ではない（判断は FSM の遷移が actor 述語で改めて認可する）。
//!
//! 受信箱に出すのは、台帳が保留中で、run が実行中で、step が承認を待っている（waiting_event）ものだけ。
//! 期限（承認の期限と run の期限の早い方）を過ぎたものも出さない（回収の tick を待たずに隠す）。取り消しを求めた
//! run（`cancel_requested`・ワークフローの削除など）のものも、ドレインを待たずに出さず、判断も受け付けない（BUG-128）。

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::PgPool;
use uuid::Uuid;

use super::decision_gate::{self, DecisionGate, DecisionHold, Refused};
use super::ApprovalChoiceSpec;
use crate::ir::params::ApprovalDecisionKind;
use crate::run::RunStoreError;

/// 受信箱の 1 件（台帳の行・行の値は持たない）。
#[derive(Debug, Clone)]
pub struct ApprovalRow {
    pub approval_id: Uuid,
    pub workflow_id: Uuid,
    pub run_id: Uuid,
    pub table_id: Uuid,
    pub record_id: Uuid,
    pub title: String,
    pub instructions: Option<String>,
    pub show_fields: Vec<String>,
    pub choices: Vec<ApprovalChoiceSpec>,
    pub from_state: String,
    pub suspend_rev: i64,
    /// 判断の期限（承認の期限と run の期限の早い方・どちらも無ければ None）。
    pub deadline: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// 台帳の status。
    pub status: String,
    /// いま判断を受け付けるか（保留中・run が実行中・step が待機中・期限前）。
    pub decidable: bool,
}

impl ApprovalRow {
    /// 判断の種別の選択肢。
    #[must_use]
    pub fn choice(&self, kind: ApprovalDecisionKind) -> Option<&ApprovalChoiceSpec> {
        self.choices.iter().find(|c| c.kind == kind)
    }
}

/// 承認を待っているレコードの、いまの状態から判断の行き先への 1 組と、その数（[`ApprovalStore::pending_moves`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMove {
    /// 承認を始めたときのレコードの状態。
    pub from: String,
    /// 判断で進める状態。
    pub to: String,
    /// この組で判断を待っている承認の数。
    pub count: i64,
}

/// 受信箱の keyset（新しい順・作成時刻と承認 id）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxCursor {
    pub created_at: DateTime<Utc>,
    pub approval_id: Uuid,
}

impl InboxCursor {
    /// URL に載せる形（`<RFC3339>_<uuid>`）。
    #[must_use]
    pub fn encode(&self) -> String {
        format!(
            "{}_{}",
            self.created_at
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            self.approval_id
        )
    }

    /// [`Self::encode`] の逆（形が合わなければ None）。
    #[must_use]
    pub fn decode(s: &str) -> Option<Self> {
        let (ts, id) = s.rsplit_once('_')?;
        Some(InboxCursor {
            created_at: DateTime::parse_from_rfc3339(ts).ok()?.with_timezone(&Utc),
            approval_id: Uuid::parse_str(id).ok()?,
        })
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    approval_id: Uuid,
    workflow_id: Uuid,
    run_id: Uuid,
    table_id: Uuid,
    record_id: Uuid,
    title: String,
    instructions: Option<String>,
    show_fields: Vec<String>,
    decisions: Json<Value>,
    from_state: String,
    suspend_rev: i64,
    deadline: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    status: String,
    decidable: bool,
}

impl From<Row> for ApprovalRow {
    fn from(r: Row) -> Self {
        ApprovalRow {
            approval_id: r.approval_id,
            workflow_id: r.workflow_id,
            run_id: r.run_id,
            table_id: r.table_id,
            record_id: r.record_id,
            title: r.title,
            instructions: r.instructions,
            show_fields: r.show_fields,
            choices: serde_json::from_value(r.decisions.0).unwrap_or_default(),
            from_state: r.from_state,
            suspend_rev: r.suspend_rev,
            deadline: r.deadline,
            created_at: r.created_at,
            status: r.status,
            decidable: r.decidable,
        }
    }
}

/// 判断の受付が、台帳の行を持つほかの更新（relay の突合の印・起床・期限・取消）を待つ上限（続けて重なっても合計）。
///
/// 接続を 1 本持ったまま待つので短くする（待つのは枠を取った受付だけ・同じ承認の別の受付は待たずに断る）。
const ROW_WAIT: Duration = Duration::from_millis(500);

/// 台帳の列（受信箱と 1 件の取得で共通）。期限は承認と run の早い方。
const COLUMNS: &str = "a.approval_id, a.workflow_id, a.run_id, a.table_id, a.record_id, a.title, \
     a.instructions, a.show_fields, a.decisions, a.from_state, a.suspend_rev, \
     CASE WHEN a.deadline IS NULL THEN r.timeout_at \
          WHEN r.timeout_at IS NULL THEN a.deadline \
          ELSE least(a.deadline, r.timeout_at) END AS deadline, \
     a.created_at, a.status, \
     COALESCE(a.status = 'pending' AND r.status = 'running' AND NOT r.cancel_requested \
      AND s.status = 'waiting_event' \
      AND (a.deadline IS NULL OR a.deadline > now()) \
      AND (r.timeout_at IS NULL OR r.timeout_at > now()), false) AS decidable";

/// 担当者（本人・所属ロール）の述語（別名 `a`・$3 = 本人の id・$4 = 所属ロールの配列）。
const ASSIGNED: &str = "EXISTS (SELECT 1 FROM workflow_approval_assignee x \
     WHERE x.tenant_id = a.tenant_id AND x.approval_id = a.approval_id \
       AND ((x.kind = 'user' AND x.subject = $3) OR (x.kind = 'role' AND x.subject = ANY($4))))";

/// 受信箱に出す承認の FROM と WHERE（一覧・件数・知らせで同じ条件）。
/// $1 = テナント・$2 = 組織・$3 = 本人・$4 = 所属ロール。
fn waiting_from() -> String {
    format!(
        "FROM workflow_approval a \
         JOIN workflow_run r ON r.tenant_id = a.tenant_id AND r.run_id = a.run_id \
         JOIN step_execution s ON s.tenant_id = a.tenant_id AND s.run_id = a.run_id \
                              AND s.step_path = a.step_path \
         WHERE a.tenant_id = $1 AND a.org = $2 AND a.status = 'pending' \
           AND r.status = 'running' AND NOT r.cancel_requested AND s.status = 'waiting_event' \
           AND (a.deadline IS NULL OR a.deadline > now()) \
           AND (r.timeout_at IS NULL OR r.timeout_at > now()) \
           AND {ASSIGNED}"
    )
}

/// 受信箱の一覧と件数の FROM 以降（[`ApprovalStore::inbox`] と [`ApprovalStore::inbox_keys`]・新しい順）。
/// [`waiting_from`] の引数に続けて、$5/$6 = 続きの位置・$7 = 件数。
fn inbox_from() -> String {
    format!(
        "{} \
           AND ($5::timestamptz IS NULL OR (a.created_at, a.approval_id) < ($5, $6)) \
         ORDER BY a.created_at DESC, a.approval_id DESC LIMIT $7",
        waiting_from()
    )
}

/// 受信箱の件数を数える台帳の 1 件（[`ApprovalStore::inbox_keys`]・行の値も台帳の中身も持たない）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ApprovalKey {
    pub approval_id: Uuid,
    pub table_id: Uuid,
    pub record_id: Uuid,
    /// 承認を始めたときのレコードの状態（今の状態がこれのときだけ数える）。
    pub from_state: String,
    pub created_at: DateTime<Utc>,
}

/// 受信箱の台帳（API が承認者本人の権限で行を読み直して出す・[`super`]）。
#[derive(Clone)]
pub struct ApprovalStore {
    db: PgPool,
    /// 判断の受付の同時実行の枠（プールの上限より十分小さく抑える・[`decision_gate`]）。
    decisions: Arc<DecisionGate>,
    /// 台帳の行のロックを待つ上限。
    row_wait: Duration,
}

#[allow(clippy::needless_pass_by_value)]
fn map_db(e: sqlx::Error) -> RunStoreError {
    RunStoreError::Internal(format!("db: {e}"))
}

impl ApprovalStore {
    #[must_use]
    pub fn new(db: PgPool) -> Self {
        let slots = decision_gate::slots_for(db.options().get_max_connections());
        ApprovalStore {
            db,
            decisions: Arc::new(DecisionGate::new(slots)),
            row_wait: ROW_WAIT,
        }
    }

    /// 本人（`user`）か所属ロール（`roles`）宛ての、いま判断できる承認（新しい順・`after` より古いもの）。
    pub async fn inbox(
        &self,
        tenant_id: &str,
        org: &str,
        user: &str,
        roles: &[String],
        after: Option<InboxCursor>,
        limit: i64,
    ) -> Result<Vec<ApprovalRow>, RunStoreError> {
        let sql = format!("SELECT {COLUMNS} {}", inbox_from());
        let rows: Vec<Row> = sqlx::query_as(&sql)
            .bind(tenant_id)
            .bind(org)
            .bind(user)
            .bind(roles)
            .bind(after.map(|c| c.created_at))
            .bind(after.map_or(Uuid::nil(), |c| c.approval_id))
            .bind(limit)
            .fetch_all(&self.db)
            .await
            .map_err(map_db)?;
        Ok(rows.into_iter().map(ApprovalRow::from).collect())
    }

    /// [`Self::inbox`] と同じ承認の、数えるのに要る列だけ（受信箱の件数・BUG-43）。題・選択肢・出す列などの
    /// 台帳の中身は運ばない。
    pub async fn inbox_keys(
        &self,
        tenant_id: &str,
        org: &str,
        user: &str,
        roles: &[String],
        after: Option<InboxCursor>,
        limit: i64,
    ) -> Result<Vec<ApprovalKey>, RunStoreError> {
        let sql = format!(
            "SELECT a.approval_id, a.table_id, a.record_id, a.from_state, a.created_at {}",
            inbox_from()
        );
        sqlx::query_as(&sql)
            .bind(tenant_id)
            .bind(org)
            .bind(user)
            .bind(roles)
            .bind(after.map(|c| c.created_at))
            .bind(after.map_or(Uuid::nil(), |c| c.approval_id))
            .bind(limit)
            .fetch_all(&self.db)
            .await
            .map_err(map_db)
    }

    /// 範囲の中で本人か所属ロール宛てに始まった、いま判断できる承認（古い順・`after` より後・自分あての通知）。
    ///
    /// 台帳の行は待っている間も書き換わる（突合の印など）ので、担当者の行で見分ける。担当者の行は承認の停止と同じ
    /// Tx で入れ直され、その後は書き換わらない（再実行で待ち直した承認は、新しい承認として載る）。返す `created_at` も
    /// 担当者の行のもの（その回の待ち始め。台帳の `created_at` は最初の回のまま）。
    pub async fn arrived_keys(
        &self,
        ctx: &authz::AuthContext,
        roles: &[String],
        window: &storage::CommitWindow,
        after: Option<InboxCursor>,
        limit: i64,
    ) -> Result<Vec<ApprovalKey>, RunStoreError> {
        let sql = format!(
            "SELECT w.approval_id, w.table_id, w.record_id, w.from_state, w.created_at FROM ( \
                 SELECT a.approval_id, a.table_id, a.record_id, a.from_state, \
                        (SELECT max(n.created_at) FROM workflow_approval_assignee n \
                         WHERE n.tenant_id = a.tenant_id AND n.approval_id = a.approval_id \
                           AND shiki_committed_between( \
                                   n.xmin, $5::pg_snapshot, $6::pg_snapshot)) AS created_at \
                 {}) w \
             WHERE w.created_at IS NOT NULL \
               AND ($7::timestamptz IS NULL OR (w.created_at, w.approval_id) > ($7, $8)) \
             ORDER BY w.created_at, w.approval_id LIMIT $9",
            waiting_from()
        );
        // querylint: allow(injection/format-sql) 差し込むのは定数の FROM と WHERE（waiting_from）だけ
        sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(&ctx.principal().id)
            .bind(roles)
            .bind(&window.after)
            .bind(&window.upto)
            .bind(after.map(|c| c.created_at))
            .bind(after.map(|c| c.approval_id))
            .bind(limit)
            .fetch_all(&self.db)
            .await
            .map_err(map_db)
    }

    /// 本人か所属ロール宛ての承認 1 件（保留中でなくても返す・担当者でなければ None）。
    pub async fn get_assigned(
        &self,
        tenant_id: &str,
        org: &str,
        user: &str,
        roles: &[String],
        approval_id: Uuid,
    ) -> Result<Option<ApprovalRow>, RunStoreError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM workflow_approval a \
             JOIN workflow_run r ON r.tenant_id = a.tenant_id AND r.run_id = a.run_id \
             LEFT JOIN step_execution s ON s.tenant_id = a.tenant_id AND s.run_id = a.run_id \
                                       AND s.step_path = a.step_path \
             WHERE a.tenant_id = $1 AND a.org = $2 AND a.approval_id = $5 AND {ASSIGNED}"
        );
        let row: Option<Row> = sqlx::query_as(&sql)
            .bind(tenant_id)
            .bind(org)
            .bind(user)
            .bind(roles)
            .bind(approval_id)
            .fetch_optional(&self.db)
            .await
            .map_err(map_db)?;
        Ok(row.map(ApprovalRow::from))
    }

    /// 承認の担当のロール（ローカル id・重ねない・名前の順に `limit` 件まで）。`approval_id` があればその承認の、
    /// 無ければ保留中の承認の担当のロール。
    ///
    /// 所属ロールの実効集合（ListObjects）が応答の上限で切れた人の受信箱の材料（BUG-161）: 担当のロールの
    /// うち本人が所属するものを、呼び出し側が OpenFGA に 1 つずつ確かめる（ここは候補を出すだけで、権限の正ではない）。
    pub async fn assignee_roles(
        &self,
        tenant_id: &str,
        org: &str,
        approval_id: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<String>, RunStoreError> {
        sqlx::query_scalar(
            "SELECT DISTINCT x.subject FROM workflow_approval_assignee x \
             JOIN workflow_approval a ON a.tenant_id = x.tenant_id AND a.approval_id = x.approval_id \
             WHERE x.tenant_id = $1 AND a.org = $2 AND x.kind = 'role' \
               AND (CASE WHEN $3::uuid IS NULL THEN a.status = 'pending' ELSE a.approval_id = $3 END) \
             ORDER BY x.subject LIMIT $4",
        )
        .bind(tenant_id)
        .bind(org)
        .bind(approval_id)
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)
    }

    /// テーブルの承認を待っているものの、いまの状態から判断の行き先への組ごとの数（状態の進め方の画面・GAP-44）。
    ///
    /// 状態の進め方を変えて、承認を待っているレコードが判断できなくなるか（その組の進め方が無くなるか）を、保存の前に
    /// 確かめる材料。数だけを返す（どのワークフロー・どのレコードかは返さない）。取り消しを求めた run・終わった run の
    /// 承認は数えない。並びは（いまの状態, 行き先）の文字列の順。
    pub async fn pending_moves(
        &self,
        tenant_id: &str,
        table_id: Uuid,
    ) -> Result<Vec<PendingMove>, RunStoreError> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT a.from_state, d.choice->>'to' AS to_state, count(DISTINCT a.approval_id)::bigint \
             FROM workflow_approval a \
             JOIN workflow_run r ON r.tenant_id = a.tenant_id AND r.run_id = a.run_id \
             CROSS JOIN LATERAL jsonb_array_elements(a.decisions) AS d(choice) \
             WHERE a.tenant_id = $1 AND a.table_id = $2 AND a.status = 'pending' \
               AND r.status IN ('queued', 'running') AND NOT r.cancel_requested \
               AND d.choice->>'to' IS NOT NULL \
             GROUP BY 1, 2",
        )
        .bind(tenant_id)
        .bind(table_id)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        // 並びは DB の照合順序に依らず、文字列の並び（UTF-8 のバイト順）で決める。
        let mut out: Vec<PendingMove> = rows
            .into_iter()
            .map(|(from, to, count)| PendingMove { from, to, count })
            .collect();
        out.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
        Ok(out)
    }

    /// 台帳の行のロックを待つ上限を変える（結合テスト用。既定は [`ROW_WAIT`]）。
    #[doc(hidden)]
    #[must_use]
    pub fn with_row_wait(mut self, wait: Duration) -> Self {
        self.row_wait = wait;
        self
    }

    /// 判断の受付を始める（判断 API・承認者本人の遷移の前）。台帳の行を `FOR UPDATE` でロックした Tx を返す。
    ///
    /// コメントは [`DecisionTx::put_comment`] でこの Tx に置き、遷移に成功したら [`DecisionTx::accept`]、
    /// 失敗したら [`DecisionTx::rollback`] する（落としても取り消される）。置く → 遷移 → 失敗なら外す、の 3 手が
    /// 1 つの Tx に入るので、遷移に失敗した判断・要求の取り消しのコメントは残らない（BUG-47）。起床（relay・
    /// 期限・突合）は台帳の行をロックしてからコメントを読むので、遷移と同時に起きても commit を待って拾う。
    ///
    /// 受付は同時実行の枠（プロセス内・プールの上限の 4 分の 1）を接続を取る前に取り、接続を持たずに待つ。待ち切れ
    /// なければ [`DecisionStart::Crowded`]（受付の 2 本目の接続を待つ間に、プールを使い切らない）。同じ承認の別の受付が
    /// 進んでいれば（このプロセスは枠の印・別のプロセスは advisory lock で見分ける）、待たずに [`DecisionStart::Busy`]。
    /// 受付でない更新（relay の突合の印・起床・期限・取消）が台帳の行を持っていれば、終わるのを短く待つ
    /// （[`ROW_WAIT`]・待ち切れなければ [`DecisionStart::Busy`]）。どれも行を持つのは短い Tx で、待たずに断ると、
    /// ほかに判断している人がいないのに「判断中」になる。台帳の行が無い・決まった・取り消された・別の判断を受け付け
    /// 済み・期限を過ぎた（承認の期限と run の期限の早い方・いまの時刻で）なら [`DecisionStart::Closed`]（遷移しない）。
    pub async fn begin_decision(
        &self,
        tenant_id: &str,
        approval_id: Uuid,
    ) -> Result<DecisionStart, RunStoreError> {
        let hold = match self.decisions.enter(tenant_id, approval_id).await {
            Ok(h) => h,
            Err(Refused::Busy) => return Ok(DecisionStart::Busy),
            Err(Refused::Crowded) => return Ok(DecisionStart::Crowded),
        };
        let mut tx = self.db.begin().await.map_err(map_db)?;
        // 別のプロセスの受付（遷移の間ずっと持つ）がいれば、待たずに「判断中」。この鍵を取るのは受付だけ。続く行の
        // ロックを待つ上限もここで決める（元の値を控え、行のロックを取ったら戻す）。
        let (statement_timeout, _, alone): (String, String, bool) = sqlx::query_as(
            "SELECT current_setting('statement_timeout'), set_config('statement_timeout', $3, true), \
                    pg_try_advisory_xact_lock(hashtextextended($1 || ':' || $2, 161))",
        )
        .bind(tenant_id)
        .bind(approval_id.to_string())
        .bind(format!("{}ms", self.row_wait.as_millis()))
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        if !alone {
            return Ok(DecisionStart::Busy);
        }
        // 受付でない短い更新が行を持っていれば、終わるのを待つ。上限は文全体に掛ける（`lock_timeout` は待ちごとに
        // 数え直すので、突合の印と取消のように更新が続けて重なると、合計が上限を超える）。
        // org-sql: allow(担当か（org を含む）は呼び出し側が get_assigned で確かめた後。主キーの 1 行)
        let locked = sqlx::query_scalar::<_, Uuid>(
            "SELECT approval_id FROM workflow_approval \
             WHERE tenant_id = $1 AND approval_id = $2 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(approval_id)
        .fetch_optional(&mut *tx)
        .await;
        match locked {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(DecisionStart::Closed { expired: false }),
            Err(e) if wait_expired(&e) => return Ok(DecisionStart::Busy),
            Err(e) => return Err(map_db(e)),
        }
        // 上限は行のロックを取るまでに限る。残すと、遷移が済んだ後の確定（[`DecisionTx::accept`]）まで短い待ちで打ち
        // 切られ、受け付けた判断とコメントを失う。
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(&statement_timeout)
            .execute(&mut *tx)
            .await
            .map_err(map_db)?;
        // ロックを取ってから、いま判断できるかを確かめ直す（別の文なので、API が判断できるかを確かめた後に確定した
        // 起床・期限切れも見える）。
        // 期限は**いまの時刻**（`clock_timestamp()`・Tx の開始時刻ではない）で決める。ここで期限前なら、遷移と
        // 受け付けた判断の記録（[`DecisionTx::accept`]）を同じ Tx で commit するまで、承認の期限の回収はこの行の
        // ロックを待ち、受け付けた判断で決める（BUG-45）。run の期限の回収（`expire_run_timeouts`）は run 全体を
        // 止めるので、受け付けた判断の後に run の期限が来れば、行は判断の状態・run は時間切れと分かれ得る。
        let state: Option<(String, bool, bool, bool)> = sqlx::query_as(
            "SELECT a.status, a.accepted IS NOT NULL, \
                    COALESCE(r.status = 'running' AND NOT r.cancel_requested \
                             AND s.status = 'waiting_event', false), \
                    COALESCE(a.deadline <= clock_timestamp(), false) \
                      OR COALESCE(r.timeout_at <= clock_timestamp(), false) \
             FROM workflow_approval a \
             JOIN workflow_run r ON r.tenant_id = a.tenant_id AND r.run_id = a.run_id \
             LEFT JOIN step_execution s ON s.tenant_id = a.tenant_id AND s.run_id = a.run_id \
                                       AND s.step_path = a.step_path \
             WHERE a.tenant_id = $1 AND a.approval_id = $2",
        )
        .bind(tenant_id)
        .bind(approval_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let Some((status, accepted, waiting, past)) = state else {
            return Ok(DecisionStart::Closed { expired: false });
        };
        if status != "pending" || accepted || !waiting {
            return Ok(DecisionStart::Closed {
                expired: status == "expired",
            });
        }
        if past {
            return Ok(DecisionStart::Closed { expired: true });
        }
        Ok(DecisionStart::Open(DecisionTx {
            tx,
            tenant_id: tenant_id.to_string(),
            approval_id,
            _hold: hold,
        }))
    }
}

/// 判断 API が期限内に受け付けた判断（遷移は済み・起床の前・台帳の `accepted`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedDecision {
    pub kind: ApprovalDecisionKind,
    /// 判断で進めた状態。
    pub to: String,
    /// 判断した人（遷移した承認者本人）。
    pub by: String,
    /// 遷移の後の rev。
    pub rev: i64,
    /// 遷移の時刻。
    pub at: DateTime<Utc>,
}

/// [`ApprovalStore::begin_decision`] の結果。
pub enum DecisionStart {
    /// 受け付けられる（台帳の行をロックした）。
    Open(DecisionTx),
    /// 別の担当者の判断が進んでいる（または、ほかの更新が台帳の行を [`ROW_WAIT`] より長く持っている）。
    Busy,
    /// 判断の受付が混み合っていて、枠が空かなかった（しばらくしてから再試行できる）。
    Crowded,
    /// もう判断できない（台帳の行が無い・決まった・取り消された。`expired` は期限を過ぎたから）。
    Closed { expired: bool },
}

/// 判断の受付の Tx（台帳の行のロックと受付の枠を持つ・[`ApprovalStore::begin_decision`]）。
pub struct DecisionTx {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    tenant_id: String,
    approval_id: Uuid,
    /// 受付の枠（確定・取り消し・drop で返す）。
    _hold: DecisionHold,
}

impl DecisionTx {
    /// 判断に添えるコメントを、遷移の後の rev（`rev`）と作者の鍵で置く（commit するまで誰にも見えない）。
    ///
    /// 同じ人が同じ rev に置いたもの（取り消し前の置き残し）は書き換える。
    pub async fn put_comment(
        &mut self,
        rev: i64,
        author: &str,
        decision: ApprovalDecisionKind,
        body: &str,
    ) -> Result<(), RunStoreError> {
        sqlx::query(
            "INSERT INTO workflow_approval_comment (tenant_id, approval_id, rev, author, decision, body) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (tenant_id, approval_id, rev, author) DO UPDATE SET \
               decision = EXCLUDED.decision, body = EXCLUDED.body, created_at = now()",
        )
        .bind(&self.tenant_id)
        .bind(self.approval_id)
        .bind(rev)
        .bind(author)
        .bind(decision.as_str())
        .bind(body)
        .execute(&mut *self.tx)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    /// 遷移に成功した判断を確定する: 受け付けた判断を台帳に記録して commit する（コメントを見えるようにし、
    /// 台帳の行のロックを外す）。期限の回収は、記録された判断があれば期限切れにせず、この判断で決める（BUG-45）。
    pub async fn accept(mut self, accepted: &AcceptedDecision) -> Result<(), RunStoreError> {
        let value = serde_json::to_value(accepted)
            .map_err(|e| RunStoreError::Internal(format!("approval accepted: {e}")))?;
        sqlx::query(
            "UPDATE workflow_approval SET accepted = $3, updated_at = now() \
             WHERE tenant_id = $1 AND approval_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(self.approval_id)
        .bind(Json(&value))
        .execute(&mut *self.tx)
        .await
        .map_err(map_db)?;
        self.tx.commit().await.map_err(map_db)
    }

    /// 遷移に失敗した判断を取り消す（置いたコメントを残さない）。
    pub async fn rollback(self) -> Result<(), RunStoreError> {
        self.tx.rollback().await.map_err(map_db)
    }
}

/// 行のロックを上限まで待っても取れなかった（`statement_timeout`・SQLSTATE 57014。DB 側に短い `lock_timeout` が設定
/// されていれば 55P03）。
fn wait_expired(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if matches!(d.code().as_deref(), Some("57014" | "55P03")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips() {
        let c = InboxCursor {
            created_at: DateTime::parse_from_rfc3339("2026-10-26T01:02:03.123456Z")
                .unwrap_or_default()
                .with_timezone(&Utc),
            approval_id: Uuid::new_v4(),
        };
        assert_eq!(InboxCursor::decode(&c.encode()), Some(c));
        assert_eq!(InboxCursor::decode("nope"), None);
    }
}
