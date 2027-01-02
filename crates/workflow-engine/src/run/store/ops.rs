//! run のキャンセル・再開操作（Task 10.14・engine.md §9.3/§11.4）。
//!
//! - **キャンセル**（v1 = step 境界検知）: `cancel_requested` を立て、実行中でない step を即
//!   cancelled 化（ドレイン）。実行中 step は完走後の checkpoint（finalize）で run が
//!   `cancelled` に落ちる。長時間オペの即時中断は v1 非対応（UI に注記・過約束しない）。
//! - **再開**（resume）: failed run の未処理失敗 step を ready に戻し、失敗ドレインで
//!   cancelled になった未実行 step を pending に復元して再前進する。成功済み checkpoint は
//!   そのまま（再実行しない・冪等キーは attempt 非依存＝engine.md §7）。

use authz::AuthContext;
use serde_json::Value;
use storage::audit::AuditAction;
use uuid::Uuid;

use crate::run::failure::{failure_code, resume_hint};
use crate::run::outcome::ResumeHint;
use crate::vocab::RunEventKind;

use super::advance::advance_downstream;
use super::outcome::FAILURE_CODE_COLUMNS;
use super::{append_event, audit, map_db, RunStore, RunStoreError};

/// キャンセル要求の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// 受理（ドレインは即時または後続 tick で完了）。
    Requested,
    /// 取り消しを受け付け済みで、まだ終わっていない（新しくは何も変わらない）。
    AlreadyRequested,
    /// 既に terminal（キャンセル不要）。
    AlreadyTerminal(String),
    /// run が存在しない（存在秘匿は呼び出し側）。
    NotFound,
}

/// 再開の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeOutcome {
    /// 再開した（worker が未完 step から続行する）。
    Resumed,
    /// failed でない run は再開できない。
    NotFailed(String),
    /// 再開しても同じ結果になる失敗か、実行の期限を過ぎた run なので再開しない（D-116・BUG-138）。勧め方と理由は
    /// 実行履歴の詳細の `resume` と同じ単一定義（[`crate::run::failure::resume_hint`]）で決める。
    NotResumable(ResumeHint),
    /// run が存在しない。
    NotFound,
}

impl RunStore {
    /// キャンセルを要求し、実行中でない step を即ドレインする（workflow_id 束縛・存在秘匿）。
    ///
    /// 新しく受け付けたときだけ、操作した人（`ctx`）を監査に残す。
    pub async fn request_cancel(
        &self,
        ctx: &AuthContext,
        workflow_id: Uuid,
        run_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<CancelOutcome, RunStoreError> {
        let tenant_id = ctx.tenant_id();
        let mut tx = self.db.begin().await.map_err(map_db)?;
        // org-sql: allow(ワークフローの editor か起動した本人かを API で確かめ済み。(tenant_id, run_id) が主キー)
        let row: Option<(String, bool)> = sqlx::query_as(
            "SELECT status, cancel_requested FROM workflow_run \
             WHERE tenant_id = $1 AND workflow_id = $2 AND run_id = $3 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let Some((status, already_requested)) = row else {
            return Ok(CancelOutcome::NotFound);
        };
        if !matches!(status.as_str(), "queued" | "running") {
            return Ok(CancelOutcome::AlreadyTerminal(status));
        }
        if already_requested {
            // ここでは何も変えない。残りのドレインは scheduler の tick（[`Self::drain_cancel_requested`]）が進める。
            return Ok(CancelOutcome::AlreadyRequested);
        }
        sqlx::query(
            "UPDATE workflow_run SET cancel_requested = true, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2",
        )
        .bind(tenant_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        drain_one(&mut tx, tenant_id, run_id).await?;
        let action = AuditAction::WorkflowRunCancel;
        audit::record_operation(&mut tx, ctx, action, workflow_id, run_id, trace_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(CancelOutcome::Requested)
    }

    /// cancel_requested な run のドレインを進める（scheduler tick から・リーダーのみ）。
    ///
    /// 実行中 step が完走/リース失効した後の取りこぼし（API 直後のドレインで running が
    /// 残ったケース）をここで回収する。戻り値 = terminal 化した run 数。
    pub async fn drain_cancel_requested(
        &self,
        tenant_scope: Option<&str>,
    ) -> Result<usize, RunStoreError> {
        let runs: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, run_id FROM workflow_run \
             WHERE cancel_requested AND status IN ('queued', 'running') \
               AND (($1::text IS NULL) OR (tenant_id = $1)) LIMIT 64",
        )
        .bind(tenant_scope)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let mut drained = 0usize;
        for (tenant, run_id) in runs {
            let mut tx = self.db.begin().await.map_err(map_db)?;
            if drain_one(&mut tx, &tenant, run_id).await? {
                drained += 1;
            }
            tx.commit().await.map_err(map_db)?;
        }
        Ok(drained)
    }

    /// run の実行主体（principal, principal_kind, trigger_kind）を返す（操作権限判定用の軽量クエリ）。
    pub async fn run_principal(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<(String, String, String)>, RunStoreError> {
        sqlx::query_as(
            "SELECT principal, principal_kind, trigger_kind FROM workflow_run \
             WHERE tenant_id = $1 AND workflow_id = $2 AND run_id = $3",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(run_id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)
    }

    /// run にピンされた IR の declared_scopes を返す（resume の委譲再検査用・fail-closed 材料）。
    pub async fn run_declared_scopes(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<Vec<String>>, RunStoreError> {
        let row: Option<(Value,)> = sqlx::query_as(
            "SELECT COALESCE(ir_snapshot->'declared_scopes', '[]'::jsonb) FROM workflow_run \
             WHERE tenant_id = $1 AND workflow_id = $2 AND run_id = $3",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(run_id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.map(|(v,)| {
            v.as_array().map_or_else(Vec::new, |a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(ToString::to_string))
                    .collect()
            })
        }))
    }

    /// failed run を失敗 step から再開する（成功済み checkpoint は再利用・engine.md §11.4）。
    pub async fn resume_failed(
        &self,
        ctx: &AuthContext,
        workflow_id: Uuid,
        run_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<ResumeOutcome, RunStoreError> {
        let tenant_id = ctx.tenant_id();
        let mut tx = self.db.begin().await.map_err(map_db)?;
        type Row = (
            String,
            sqlx::types::Json<Value>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        // 失敗の理由の code は実行履歴の詳細と同じ式で引く（run 行のロックの中で決める・画面の出し分けと同じ定義）。
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT r.status, r.ir_snapshot, r.fail_reason, {FAILURE_CODE_COLUMNS} \
             FROM workflow_run r \
             WHERE r.tenant_id = $1 AND r.workflow_id = $2 AND r.run_id = $3 FOR UPDATE OF r"
        ))
        .bind(tenant_id)
        .bind(workflow_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let Some((status, ir_snapshot, fail_reason, step_code, item_code)) = row else {
            return Ok(ResumeOutcome::NotFound);
        };
        if status != "failed" {
            return Ok(ResumeOutcome::NotFailed(status));
        }
        // 再開しても同じ結果になる失敗・実行の期限を過ぎた run は、step を戻さずに断る（画面がボタンを出さないのと
        // 同じ定義・D-116）。期限を過ぎた run を戻すと、期限を延ばさないまま失敗した step が動き、書き込みが走って
        // からまた期限で止まりうる。
        let hint = resume_hint(
            failure_code(step_code.as_deref(), item_code.as_deref()),
            fail_reason.as_deref(),
        );
        if !hint.offer {
            return Ok(ResumeOutcome::NotResumable(hint));
        }
        // readiness 再計算は run 開始時と同じくピン済み ir_snapshot のグラフで行う。
        let ir = crate::ir::WorkflowIr::from_json(&ir_snapshot.0)
            .map_err(|e| RunStoreError::Internal(format!("ir_snapshot: {e}")))?;
        let graph = crate::run::graph::RunGraph::build(&ir);
        // 未処理失敗 step（error ポート解決済みは除外 = taken_ports 空）を ready に戻す。
        // attempt は据え置き（リトライ上限の消費分は履歴として残す）。
        // 取り込み待ちの上限を過ぎて失敗した step も、再開すると待ち直す（待ち始めた時刻を消す・D-125）。
        // 拾い直しの回数（BUG-215）も数え直す（上限で止めた step を再開したら、また上限まで拾い直せる）。
        sqlx::query(
            "UPDATE step_execution SET status = 'ready', next_retry_at = now(), \
                 lease_owner = NULL, lease_expires_at = NULL, wait_code = NULL, \
                 wait_since = NULL, lease_reclaims = 0, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2 AND status = 'failed' \
               AND taken_ports = '{}'",
        )
        .bind(tenant_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        // 失敗ドレインで cancelled になった**未 claim** step を pending に復元（readiness は下で再計算）。
        // 「未 claim」の判定は `fencing_token = 0`。claim は必ず fencing を +1 する一方、`attempt` は
        // 試行の消費だけを数える（rate_limited の順番待ちや claim 自体では増えない）ので、attempt=0 は
        // 「一度も claim されていない」を意味しない（#438）。
        sqlx::query(
            "UPDATE step_execution SET status = 'pending', wait_code = NULL, wait_since = NULL, \
                 lease_reclaims = 0, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2 AND status = 'cancelled' AND fencing_token = 0",
        )
        .bind(tenant_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        // claim 済みで中断された step（fencing_token>0）は ready に戻すが、**旧リース分の猶予**を置く
        //（失敗直後の resume で、まだ実行中かもしれない元 worker と二重実行しない・Codex P1。
        // 元 worker の checkpoint は fencing で無害化されるが、外部副作用の同時併走を避ける）。
        //
        // 猶予は固定値ではなく `lease_secs` から導出する。固定 35 秒だと `lease_secs` を既定の
        // 30 から 120 等へ上げた構成で猶予がリースより短くなり、旧 worker がリースを保持したまま
        // 別 worker が再 claim できてしまう（#446）。
        //
        // **起算は resume 時刻ではなく step が cancelled になった時刻**（`updated_at`）。旧 worker の
        // リースは cancel 時点から最大 `lease_secs` しか残らないので、now() 起算にすると「翌日に
        // resume を押したら旧 worker はとうに死んでいるのに `lease_secs` 秒待たされる」という
        // 死に時間になる（`lease_secs` を上げた構成ほど長い）。`greatest` で下限を now() に
        // クランプするので、期限が既に過ぎていれば即時 ready になる。
        // SET 式は同一 UPDATE 内でも**旧行**の値を見るため、`updated_at = now()` の併記と両立する。
        sqlx::query(
            "UPDATE step_execution SET status = 'ready', \
                 next_retry_at = greatest(now(), updated_at + ($3 || ' seconds')::interval), \
                 lease_owner = NULL, lease_expires_at = NULL, wait_code = NULL, wait_since = NULL, \
                 lease_reclaims = 0, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2 AND status = 'cancelled' AND fencing_token > 0",
        )
        .bind(tenant_id)
        .bind(run_id)
        .bind(self.resume_grace_secs())
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "UPDATE workflow_run SET status = 'running', finished_at = NULL, \
                 fail_reason = NULL, cancel_requested = false, updated_at = now() \
             WHERE tenant_id = $1 AND run_id = $2",
        )
        .bind(tenant_id)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        // pending → ready の再計算（成功済み checkpoint を前提に前進）。
        advance_downstream(&mut tx, tenant_id, run_id, &graph).await?;
        append_event(
            &mut tx,
            tenant_id,
            run_id,
            RunEventKind::RunResumed,
            &Value::Null,
        )
        .await?;
        let action = AuditAction::WorkflowRunResume;
        audit::record_operation(&mut tx, ctx, action, workflow_id, run_id, trace_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(ResumeOutcome::Resumed)
    }
}

/// その場でドレインする run の上限（[`cancel_runs_within`]・1 つの Tx を長くしない）。残りは取り消しを求めた印
/// （`cancel_requested`）だけ付け、scheduler の tick（[`RunStore::drain_cancel_requested`]）がドレインする。印の付いた
/// run は claim されず（新しい step を始めない）、受信箱にも出ない。
const INLINE_DRAIN_MAX: usize = 100;

/// ワークフローの動いている run（`queued`・`running`）の取り消しを求め、実行中でない step をその場でドレインする
/// （呼び出し側 Tx・[`RunStore::request_cancel`] と同じ経路。保留中の承認の取り下げ・待ちの購読の消し込みを含む）。
///
/// `principal_kind` を渡すと、その実行主体の種類の run だけ（自動実行の `workflow`・BUG-131）。`None` はすべての run
/// （ワークフローを消したとき・BUG-128）。返すのは取り消しを求めた run（実行中の step があれば、完走後に cancelled
/// になる）。
pub(crate) async fn cancel_runs_within(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: &str,
    workflow_id: Uuid,
    principal_kind: Option<&str>,
) -> Result<Vec<Uuid>, RunStoreError> {
    let runs: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE workflow_run SET cancel_requested = true, updated_at = now() \
         WHERE tenant_id = $1 AND workflow_id = $2 AND status IN ('queued', 'running') \
           AND ($3::text IS NULL OR principal_kind = $3) \
         RETURNING run_id",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(principal_kind)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    for run_id in runs.iter().take(INLINE_DRAIN_MAX) {
        drain_one(tx, tenant_id, *run_id).await?;
    }
    Ok(runs)
}

/// 1 run のドレイン: 実行中でない step を cancelled 化し、running が残らなければ run を
/// terminal（cancelled）化する。戻り値 = run を terminal 化したか。
pub(super) async fn drain_one(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: &str,
    run_id: Uuid,
) -> Result<bool, RunStoreError> {
    // 候補選定〜本 TX の間に resume 等で状態が変わり得るため、行ロックの上で
    // cancel_requested を**再検証**する（stale ドレインが再開済み run を殺さない・Codex P1）。
    let still_requested: bool = sqlx::query_scalar(
        "SELECT cancel_requested FROM workflow_run \
         WHERE tenant_id = $1 AND run_id = $2 AND status IN ('queued', 'running') FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?
    .unwrap_or(false);
    if !still_requested {
        return Ok(false);
    }
    // 実行中（リース有効）以外を cancelled 化（v1 = step 境界検知・engine.md §9.3）。
    // **リース失効した running**（worker 死亡）も対象にする — claim は cancel_requested run を
    // 除外するため takeover は起きず、ここで回収しないと run が永久に cancelling で残る（Codex P1）。
    sqlx::query(
        "UPDATE step_execution SET status = 'cancelled', lease_owner = NULL, \
             lease_expires_at = NULL, wake_at = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND run_id = $2 \
           AND (status IN ('pending', 'ready', 'waiting_timer', 'waiting_event', 'waiting_map') \
                OR (status = 'running' AND lease_expires_at < now()))",
    )
    .bind(tenant_id)
    .bind(run_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    // wait 購読の消し込み（イベント/timeout 起床の再発火防止・run 失敗時ドレインと同じ）。
    sqlx::query(
        "UPDATE wait_subscription SET fired = true \
         WHERE tenant_id = $1 AND run_id = $2 AND NOT fired",
    )
    .bind(tenant_id)
    .bind(run_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    // 保留中の承認は取り消す（受信箱から消える・GAP-08）。
    super::approval::cancel_pending(tx, tenant_id, run_id).await?;
    // running（リース有効）が残っていれば完走待ち（checkpoint 側 finalize が cancelled 化する）。
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM step_execution \
         WHERE tenant_id = $1 AND run_id = $2 AND status = 'running' \
           AND lease_expires_at >= now()",
    )
    .bind(tenant_id)
    .bind(run_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db)?;
    if running > 0 {
        return Ok(false);
    }
    // run_timeout 起因のドレインは failed（ユーザーキャンセルと区別する・engine.md §5.3）。
    let timeout: bool = sqlx::query_scalar(
        "SELECT COALESCE(fail_reason = 'run_timeout', false) FROM workflow_run \
         WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(tenant_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?
    .unwrap_or(false);
    let (final_status, kind) = if timeout {
        ("failed", RunEventKind::RunFailed)
    } else {
        ("cancelled", RunEventKind::RunCancelled)
    };
    let updated = sqlx::query(
        "UPDATE workflow_run SET status = $3, finished_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND run_id = $2 AND status IN ('queued', 'running')",
    )
    .bind(tenant_id)
    .bind(run_id)
    .bind(final_status)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    if updated.rows_affected() > 0 {
        append_event(tx, tenant_id, run_id, kind, &Value::Null).await?;
        return Ok(true);
    }
    Ok(false)
}
