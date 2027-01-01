//! 承認ゲートの永続化（Task 5.6/5.10）。
//!
//! 破壊系ツールの承認要求は agent-core が SSE で出す。ここでは **run を waiting_approval にし**、
//! **承認/却下を `run_approval_decision` に記録**し（誰が・いつ・どのツール呼び出しを）、待機中ワーカーが
//! 決定を**ポーリングで拾う**ための最小 API を提供する。決定は監査（`agent.approval.decision`）へ流す。

#[allow(clippy::wildcard_imports)]
use super::*;
use storage::audit::AuditAction;

use authz::{AuthContext, Relation, TenantId};
use serde_json::json;
use storage::audit::{record_on, AuditEntry, Chain, Decision};
use storage::db_tenant::begin_tenant_tx;
use uuid::Uuid;

use crate::issued_approval::{IssuedApproval, RecordedDecision};
use crate::model::RunStatus;
use crate::ChatError;

/// 承認の照合に使う run の列（行ロックの下で読む）。
#[derive(sqlx::FromRow)]
struct LockedRun {
    actor: String,
    status: String,
    fencing_token: i64,
    cancel_requested: bool,
    /// 持ち主のリースが生きているか（切れていれば、決定を待つワーカーはもういない）。
    leased: bool,
    pending_approval: Option<sqlx::types::Json<serde_json::Value>>,
    trace_id: Option<String>,
}

impl LockedRun {
    /// `approval_id` への決定をいま待っているなら、その要求。
    ///
    /// 要求を出した試行（`fencing_token`）が今の持ち主でなければ、待っているワーカーはもういない。
    /// 要求は状態が承認待ちに変わる直前に画面へ届くので、`running` でも受け付ける。
    fn waiting_for(&self, approval_id: Uuid) -> Option<IssuedApproval> {
        if self.cancel_requested
            || !self.leased
            || !matches!(self.status.as_str(), "running" | "waiting_approval")
        {
            return None;
        }
        let pending = &self.pending_approval.as_ref()?.0;
        if pending
            .get("fencing_token")
            .and_then(serde_json::Value::as_i64)
            != Some(self.fencing_token)
        {
            return None;
        }
        // 期限の無い・読めない記録は受け付けない（読めなければ None）。
        serde_json::from_value::<IssuedApproval>(pending.clone())
            .ok()
            .filter(|p| p.approval_id == approval_id && !p.expired())
    }
}

/// sqlx エラー → ChatError（他 store ファイルと同型の局所ヘルパ）。
fn map_db(e: &sqlx::Error) -> ChatError {
    ChatError::Internal(format!("db: {e}"))
}

impl ChatStore {
    /// ユーザーの承認/却下を記録する（API 経由・thread editor 権限）。
    ///
    /// 承認要求の ID（`approval_id`）で 1 決定に潰す（先勝ち・二重承認を拒否）。判定は監査へ記録する。
    /// 戻り `true` = 今回の決定が採用された、`false` = 既に決定済み（competing）。未決のまま失効した要求は 400。
    #[allow(clippy::too_many_arguments)] // ctx＋thread/run/approval_id/tool_name/approved/trace は本質的。
    pub async fn submit_approval(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        run_id: Uuid,
        approval_id: Uuid,
        claimed_tool_name: &str,
        approved: bool,
        trace_id: Option<&str>,
    ) -> Result<bool, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Editor,
            AuditAction::AgentApprovalDecide,
            trace_id,
        )
        .await?;
        // 照合・台帳の INSERT・監査を、run 行のロックの下の **1 つのトランザクション**で確定する。照合してから
        // 書くまでの間に要求が失効・交代することも、監査だけ失敗して決定だけが残ることも無い。
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant())
            .await
            .map_err(|e| map_db(&e))?;
        // 破壊系ツールは run の **actor 権限**で実行される。承認者 ≠ actor だと、共有 thread の
        // 別編集者が他人の権限での破壊操作を承認できてしまう（confused-deputy）。
        // よって**承認は run の actor 本人に限定**する（起案者が自分の権限使用を確認する）。
        // 監査の trace_id は承認 POST のものではなく **run の trace_id** を使う（同じ trace_id で
        // 生成〜承認の判定を突き合わせられるように・#666）。run に無い（NULL）ときだけリクエストの値。
        let run: LockedRun = sqlx::query_as(
            "SELECT actor, status, fencing_token, cancel_requested, pending_approval, \
                    trace_id, coalesce(lease_until > clock_timestamp(), false) AS leased \
             FROM generation_run \
             WHERE run_id = $1 AND thread_id = $2 AND tenant_id = $3 AND org = $4 FOR UPDATE",
        )
        .bind(run_id)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_db(&e))?
        .ok_or(ChatError::NotFound)?;
        if run.actor != ctx.principal().id {
            return Err(ChatError::Forbidden);
        }
        // 既に決定済みの要求への再送（二重送信）は no-op として受ける。
        let decided: Option<String> = sqlx::query_scalar(
            "SELECT decision FROM run_approval_decision \
              WHERE run_id = $1 AND approval_id = $2 AND tenant_id = $3 AND org = $4",
        )
        .bind(run_id)
        .bind(approval_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_db(&e))?;
        if decided.is_some() {
            return Ok(false);
        }
        // いま決定を待っている要求（承認要求を出す前に run へ永続化済み）と ID で照合する。承認待ちでない run・
        // 別の承認要求の ID への決定は記録しない（記録しても誰も拾わず、run は進まないまま残る・検証 C-P1-3）。
        // 監査・台帳のツール名・呼び出し id・入力のハッシュはクライアントの申告ではなく run 側の値を使う。
        let Some(pending) = run.waiting_for(approval_id) else {
            return Err(ChatError::Invalid(
                "承認待ちの操作ではありません（承認要求の approval_id を指定してください）".into(),
            ));
        };
        // 申告のツール名が承認待ちと違う決定は記録しない（利用者が見た承認要求と別のものを承認したことに
        // なり得る・監査の記録が誤る・3 回目の検証 3-B-4）。
        if claimed_tool_name != pending.tool_name {
            tracing::info!(claimed = claimed_tool_name, actual = %pending.tool_name, "承認の申告ツール名が承認待ちと異なる（400）");
            return Err(ChatError::Invalid(
                "承認待ちのツール呼び出しとツール名が一致しません（承認要求の tool_name を指定してください）"
                    .into(),
            ));
        }
        let decision = if approved { "approved" } else { "rejected" };
        sqlx::query(
            "INSERT INTO run_approval_decision \
                 (tenant_id, org, run_id, approval_id, tool_call_id, tool_name, input_sha256, \
                  decision, decided_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(run_id)
        .bind(approval_id)
        .bind(&pending.tool_call_id)
        .bind(&pending.tool_name)
        .bind(&pending.input_sha256)
        .bind(decision)
        .bind(&ctx.principal().id)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db(&e))?;
        // 承認/却下は誰が・何を許可したかを必ず監査へ（NFR-6・trace_id 相関）。
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::AgentApprovalDecision,
                object_type: "generation_run",
                object_id: &run_id.to_string(),
                decision: Decision::Allow,
                trace_id: run.trace_id.as_deref().or(trace_id),
                metadata: json!({
                    "approval_id": approval_id,
                    "tool_call_id": pending.tool_call_id,
                    "tool_name": pending.tool_name,
                    "input_sha256": pending.input_sha256,
                    "decision": decision,
                    "accepted": true,
                }),
            },
            Chain::No,
        )
        .await
        .map_err(|e| ChatError::Internal(format!("approval audit: {e}")))?;
        tx.commit().await.map_err(|e| map_db(&e))?;
        Ok(true)
    }

    /// 承認要求への決定を引く（待機中ワーカーのポーリング用）。承認したときの対象も返す
    /// （呼び出し側が [`RecordedDecision::approves`] で突き合わせる）。
    pub async fn poll_approval(
        &self,
        tenant: &TenantId,
        run_id: Uuid,
        approval_id: Uuid,
    ) -> Result<Option<RecordedDecision>, ChatError> {
        let mut tx = begin_tenant_tx(&self.db, tenant)
            .await
            .map_err(|e| map_db(&e))?;
        let d: Option<(String, String, String)> = sqlx::query_as(
            // org-sql: allow(claim 済みの run の決定を台帳の主キーで引く)
            "SELECT decision, tool_name, input_sha256 FROM run_approval_decision \
             WHERE tenant_id = $1 AND run_id = $2 AND approval_id = $3",
        )
        .bind(tenant.as_str())
        .bind(run_id)
        .bind(approval_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_db(&e))?;
        tx.commit().await.map_err(|e| map_db(&e))?;
        Ok(
            d.map(|(decision, tool_name, input_sha256)| RecordedDecision {
                approved: decision == "approved",
                tool_name,
                input_sha256,
            }),
        )
    }

    /// 発行した承認要求を run に記録する（承認要求の SSE を出す前・fencing 一致時のみ）。
    pub async fn set_pending_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        request: &IssuedApproval,
    ) -> Result<bool, ChatError> {
        let mut pending = serde_json::to_value(request)
            .map_err(|e| ChatError::Internal(format!("pending approval: {e}")))?;
        pending["fencing_token"] = json!(fencing_token);
        let updated = sqlx::query(
            // tenant-sql: allow(fencing 付きの内部 run_id で更新)
            "UPDATE generation_run SET pending_approval = $3, updated_at = now() \
             WHERE run_id = $1 AND fencing_token = $2",
        )
        .bind(run_id)
        .bind(fencing_token)
        .bind(sqlx::types::Json(pending))
        .execute(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(updated.rows_affected() == 1)
    }

    /// 承認待ちのツール呼び出しの記録を消す（決定を拾って再開するとき・fencing 一致時のみ）。
    pub async fn clear_pending_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
    ) -> Result<bool, ChatError> {
        let updated = sqlx::query(
            // tenant-sql: allow(fencing 付きの内部 run_id で更新)
            "UPDATE generation_run SET pending_approval = NULL \
             WHERE run_id = $1 AND fencing_token = $2 AND pending_approval IS NOT NULL",
        )
        .bind(run_id)
        .bind(fencing_token)
        .execute(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(updated.rows_affected() == 1)
    }

    /// 承認待ちの要求（無ければ `None`。`approval_id` を持たない旧い記録も `None`）。
    pub async fn pending_approval(
        &self,
        run_id: Uuid,
    ) -> Result<Option<IssuedApproval>, ChatError> {
        let p: Option<Option<sqlx::types::Json<serde_json::Value>>> =
            // tenant-sql: allow(テスト用・内部 run_id で照会（HTTP から呼ばないこと）)
            sqlx::query_scalar("SELECT pending_approval FROM generation_run WHERE run_id = $1")
                .bind(run_id)
                .fetch_optional(&self.db)
                .await
                .map_err(|e| map_db(&e))?;
        Ok(p.flatten().and_then(|j| serde_json::from_value(j.0).ok()))
    }

    /// run の status を fencing 一致時のみ更新する（waiting_approval ⇄ running）。
    /// 戻り `true` = 更新された、`false` = fencing 不一致（ゾンビ）で no-op。
    pub async fn set_run_status_fenced(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        status: RunStatus,
    ) -> Result<bool, ChatError> {
        let updated = sqlx::query(
            // tenant-sql: allow(fencing 付きの内部 run_id で状態更新)
            "UPDATE generation_run SET status = $3, updated_at = now() \
             WHERE run_id = $1 AND fencing_token = $2",
        )
        .bind(run_id)
        .bind(fencing_token)
        .bind(status.as_str())
        .execute(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(updated.rows_affected() == 1)
    }

    /// thread のワークスペースフォルダ id を引く（未設定なら `None`）。
    pub async fn workspace_folder_id(
        &self,
        thread_id: Uuid,
        tenant_id: &str,
    ) -> Result<Option<Uuid>, ChatError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT workspace_folder_id FROM thread WHERE id = $1 AND tenant_id = $2",
        )
        .bind(thread_id)
        .bind(tenant_id)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| map_db(&e))?
        .flatten();
        Ok(id)
    }

    /// thread のワークスペース作成先の親フォルダ id を引く（未設定なら `None`＝Drive 直下）。
    /// 「親を選んで配下に新規作成」を選んだときだけ設定される（Phase 6 UX・0030）。
    pub async fn workspace_parent_folder_id(
        &self,
        thread_id: Uuid,
        tenant_id: &str,
    ) -> Result<Option<Uuid>, ChatError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT workspace_parent_folder_id FROM thread WHERE id = $1 AND tenant_id = $2",
        )
        .bind(thread_id)
        .bind(tenant_id)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| map_db(&e))?
        .flatten();
        Ok(id)
    }

    /// スレッド作成時にワークスペースの場所を設定する（Phase 6 UX・0030）。
    ///
    /// `folder_id`（既存フォルダをワークスペースにする）と `parent_folder_id`（配下に新規作成する
    /// 親）はどちらか一方のみ渡す想定（両 None は Drive 直下＝現行挙動）。認可はルート層が本人 ctx で
    /// 検証済み（`require_folder_editor`）。owner 本人のスレッドにのみ設定する。
    pub async fn set_thread_workspace(
        &self,
        thread_id: Uuid,
        tenant_id: &str,
        folder_id: Option<Uuid>,
        parent_folder_id: Option<Uuid>,
    ) -> Result<(), ChatError> {
        sqlx::query(
            "UPDATE thread SET workspace_folder_id = $3, workspace_parent_folder_id = $4 \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(thread_id)
        .bind(tenant_id)
        .bind(folder_id)
        .bind(parent_folder_id)
        .execute(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(())
    }

    /// thread のワークスペースフォルダ id を **未設定時のみ** 設定する（並行 run の二重設定を防ぐ）。
    /// 戻り値は確定した id（自分の設定 or 既に他が設定した値）。
    pub async fn set_workspace_folder_if_absent(
        &self,
        thread_id: Uuid,
        tenant_id: &str,
        folder_id: Uuid,
    ) -> Result<Uuid, ChatError> {
        let current: Option<Uuid> = sqlx::query_scalar(
            "UPDATE thread SET workspace_folder_id = $3 \
             WHERE id = $1 AND tenant_id = $2 AND workspace_folder_id IS NULL \
             RETURNING workspace_folder_id",
        )
        .bind(thread_id)
        .bind(tenant_id)
        .bind(folder_id)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| map_db(&e))?
        .flatten();
        match current {
            Some(id) => Ok(id),
            // 競合で既に設定済み → 既存値を読み直す。
            None => Ok(self
                .workspace_folder_id(thread_id, tenant_id)
                .await?
                .unwrap_or(folder_id)),
        }
    }

    /// キャンセル要求が立っているか（承認待ちワーカーが待機を打ち切る判定）。
    pub async fn is_cancel_requested(&self, run_id: Uuid) -> Result<bool, ChatError> {
        let c: Option<bool> =
            // tenant-sql: allow(ワーカー内部の run_id でキャンセル確認)
            sqlx::query_scalar("SELECT cancel_requested FROM generation_run WHERE run_id = $1")
                .bind(run_id)
                .fetch_optional(&self.db)
                .await
                .map_err(|e| map_db(&e))?;
        Ok(c.unwrap_or(false))
    }
}

impl ChatStore {
    /// 生成対象（`leaf`）に至る枝の回答の本文のうち、```ui ブロックを含みうる text ブロック
    /// （実行前フェーズの門・#400）。
    ///
    /// **枝は生成対象の祖先に限る**（#1166）。発話の編集で分かれた別の枝で出した質問・計画を
    /// 根拠に、この枝の実行段階を開けない（履歴と同じく、見えていない枝を材料にしない）。
    ///
    /// 戻り値は `(メッセージ id, 本文)` を会話の順に並べたもの。ask・plan の有無は呼び出し側が
    /// `yui::extract_action_blocks` で読む（ボタンの経路と同じく、text ブロックごとに読む）。
    /// フェンスの無いブロックは jsonb の段階で落とす（全件取得 → フィルタをしない）。
    pub async fn fenced_answer_texts(
        &self,
        thread_id: uuid::Uuid,
        tenant_id: &str,
        leaf: uuid::Uuid,
    ) -> Result<Vec<(uuid::Uuid, String)>, crate::ChatError> {
        sqlx::query_as(
            "WITH RECURSIVE path(id, parent_id, depth) AS ( \
                 SELECT id, parent_id, 0 FROM message \
                  WHERE id = $3 AND thread_id = $1 AND tenant_id = $2 \
                 UNION ALL \
                 SELECT p.id, p.parent_id, c.depth + 1 FROM message p JOIN path c ON p.id = c.parent_id \
                  WHERE p.thread_id = $1 AND p.tenant_id = $2 AND c.depth < 10000) \
             SELECT m.id, b.value->>'text' \
             FROM message m JOIN path ON path.id = m.id, \
                  jsonb_array_elements(m.content) WITH ORDINALITY AS b(value, ord) \
             WHERE m.thread_id = $1 AND m.tenant_id = $2 AND m.role = 'assistant' \
               AND b.value->>'type' = 'text' AND b.value->>'text' ~ '(```|~~~)' \
             ORDER BY m.created_at, m.id, b.ord",
        )
        .bind(thread_id)
        .bind(tenant_id)
        .bind(leaf)
        .fetch_all(&self.db)
        .await
        .map_err(|e| crate::ChatError::Internal(format!("回答の本文の取得に失敗: {e}")))
    }
}
