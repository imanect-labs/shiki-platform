//! 承認ゲートの永続化（Task 5.6/5.10）。
//!
//! 破壊系ツールの承認要求は agent-core が SSE で出す。ここでは **run を waiting_approval にし**、
//! **承認/却下を `run_approval` に記録**し（誰が・いつ・どのツール呼び出しを）、待機中ワーカーが
//! 決定を**ポーリングで拾う**ための最小 API を提供する。決定は監査（`agent.approval.decision`）へ流す。

#[allow(clippy::wildcard_imports)]
use super::*;
use storage::audit::AuditAction;

use authz::{AuthContext, Relation};
use serde_json::json;
use storage::audit::{record_on, AuditEntry, Chain, Decision};
use uuid::Uuid;

use crate::model::RunStatus;
use crate::ChatError;

/// 承認の照合に使う run の列（actor・承認待ちのツール呼び出し・run の trace_id）。
type RunApprovalRow = (
    String,
    Option<sqlx::types::Json<serde_json::Value>>,
    Option<String>,
);

/// sqlx エラー → ChatError（他 store ファイルと同型の局所ヘルパ）。
fn map_db(e: &sqlx::Error) -> ChatError {
    ChatError::Internal(format!("db: {e}"))
}

impl ChatStore {
    /// ユーザーの承認/却下を記録する（API 経由・thread editor 権限）。
    ///
    /// 1 つの承認要求に 1 決定（先勝ち・二重承認を拒否）。同じ tool_call_id でも別の要求なら、前の決定を置き換える。
    /// 判定は監査へ記録する。
    /// 戻り `true` = 今回の決定が採用された、`false` = 既に決定済み（competing）。
    #[allow(clippy::too_many_arguments)] // ctx＋thread/run/tool_call/tool_name/approved/trace は本質的。
    pub async fn submit_approval(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        run_id: Uuid,
        tool_call_id: &str,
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
        // 破壊系ツールは run の **actor 権限**で実行される。承認者 ≠ actor だと、共有 thread の
        // 別編集者が他人の権限での破壊操作を承認できてしまう（confused-deputy）。
        // よって**承認は run の actor 本人に限定**する（起案者が自分の権限使用を確認する）。
        // 監査の trace_id は承認 POST のものではなく **run の trace_id** を使う（同じ trace_id で
        // 生成〜承認の判定を突き合わせられるように・#666）。run に無い（NULL）ときだけリクエストの値。
        // 照合から決定の保存まで run の行をロックする（間に別のワーカーが取り直して、違う要求に差し替わらないように）。
        let mut tx = self.db.begin().await.map_err(|e| map_db(&e))?;
        let row: Option<RunApprovalRow> = sqlx::query_as(
            "SELECT actor, pending_approval, trace_id FROM generation_run \
             WHERE run_id = $1 AND thread_id = $2 AND tenant_id = $3 AND org = $4 FOR UPDATE",
        )
        .bind(run_id)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_db(&e))?;
        let (pending, run_trace_id) = match row {
            None => return Err(ChatError::NotFound),
            Some((a, _, _)) if a != ctx.principal().id => return Err(ChatError::Forbidden),
            Some((_, p, t)) => (p.map(|j| j.0), t),
        };
        let audit_trace_id = run_trace_id.as_deref().or(trace_id);
        // 承認待ちのツール呼び出し（承認要求を出す前に run へ永続化済み）と照合する。承認待ちでない run・
        // 別の呼び出しの id への決定は記録しない（記録しても誰も拾わず、run は進まないまま残る・検証 C-P1-3）。
        // 監査・台帳のツール名はクライアントの申告ではなく run 側の値を使う。
        let pending_name = pending
            .as_ref()
            .filter(|p| p.get("tool_call_id").and_then(|v| v.as_str()) == Some(tool_call_id))
            .and_then(|p| {
                p.get("tool_name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            });
        let Some(tool_name) = pending_name else {
            // 先勝ちで既に決定済み（承認待ちが消えた直後の二重送信）は no-op として受ける。
            let decided: Option<String> = sqlx::query_scalar(
                "SELECT decision FROM run_approval \
                  WHERE run_id = $1 AND tool_call_id = $2 AND tenant_id = $3",
            )
            .bind(run_id)
            .bind(tool_call_id)
            .bind(ctx.tenant_id())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| map_db(&e))?;
            if decided.is_some() {
                return Ok(false);
            }
            return Err(ChatError::Invalid(
                "承認待ちのツール呼び出しではありません（承認要求の tool_call_id を指定してください）"
                    .into(),
            ));
        };
        // 申告のツール名が承認待ちと違う決定は記録しない（利用者が見た承認要求と別のものを承認したことに
        // なり得る・監査の記録が誤る・3 回目の検証 3-B-4）。
        if claimed_tool_name != tool_name {
            tracing::info!(claimed = claimed_tool_name, actual = %tool_name, "承認の申告ツール名が承認待ちと異なる（400）");
            return Err(ChatError::Invalid(
                "承認待ちのツール呼び出しとツール名が一致しません（承認要求の tool_name を指定してください）"
                    .into(),
            ));
        }
        let tool_name = tool_name.as_str();
        let decision = if approved { "approved" } else { "rejected" };
        // 台帳の INSERT と監査を**同じトランザクション**で確定する。別々だと監査だけ失敗したときに
        // 決定だけが残り（ワーカーは台帳を読んで再開する）、再送は既決扱いで監査を補えない。
        // 同じ tool_call_id の前の決定は、別の承認要求（`request_id` が違う）のものなら置き換える（id を使い回す
        // プロバイダがある。前の決定は監査ログに残る）。同じ要求への 2 回目の決定は、これまでどおり先勝ち。
        // querylint: allow(scope/conflict-target) run_id は全体で一意で、上で run の行をテナントと組織で確かめてロックしてある
        let inserted = sqlx::query(
            "INSERT INTO run_approval \
                 (run_id, org, tenant_id, tool_call_id, tool_name, decision, decided_by, request_id) \
             SELECT $1, $8, $7, $3, $4, $5, $6, (pending_approval->>'request_id')::uuid \
             FROM generation_run \
             WHERE run_id = $1 AND thread_id = $2 AND tenant_id = $7 AND org = $8 \
             ON CONFLICT (run_id, tool_call_id) DO UPDATE SET \
                 tool_name = EXCLUDED.tool_name, decision = EXCLUDED.decision, \
                 decided_by = EXCLUDED.decided_by, decided_at = now(), \
                 request_id = EXCLUDED.request_id \
             WHERE run_approval.request_id IS DISTINCT FROM EXCLUDED.request_id",
        )
        .bind(run_id)
        .bind(thread_id)
        .bind(tool_call_id)
        .bind(tool_name)
        .bind(decision)
        .bind(&ctx.principal().id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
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
                trace_id: audit_trace_id,
                metadata: json!({
                    "tool_call_id": tool_call_id,
                    "tool_name": tool_name,
                    "decision": decision,
                    "accepted": inserted.rows_affected() == 1,
                }),
            },
            Chain::No,
        )
        .await
        .map_err(|e| ChatError::Internal(format!("approval audit: {e}")))?;
        tx.commit().await.map_err(|e| map_db(&e))?;
        Ok(inserted.rows_affected() == 1)
    }

    /// いま待っている承認要求への決定を引く（待機中ワーカーのポーリング用・`Some(approved)`）。
    ///
    /// run に記録されている要求（`request_id`）への決定だけを返す。同じ tool_call_id でも、前の要求への決定
    /// （取り直しの前・前のステップ）は使わない。リースを失ったワーカーには返さない。
    ///
    /// ローリング更新の間に `request_id` を書かない前の版の API が受けた決定は、この要求を出した後の、同じツールへの
    /// ものに限って使う（使わないと、利用者が決めたのに時間切れまで待つ）。
    pub async fn poll_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        tool_call_id: &str,
    ) -> Result<Option<bool>, ChatError> {
        let d: Option<String> = sqlx::query_scalar(
            // tenant-sql: allow(ワーカー内部の run_id で承認をポーリング)
            // org-sql: allow(ワーカー内部の run_id で承認をポーリング)
            "SELECT a.decision FROM run_approval a \
             JOIN generation_run r ON r.tenant_id = a.tenant_id AND r.run_id = a.run_id \
             WHERE a.run_id = $1 AND a.tool_call_id = $3 AND r.fencing_token = $2 \
               AND r.pending_approval->>'tool_call_id' = $3 \
               AND (a.request_id IS NOT DISTINCT FROM (r.pending_approval->>'request_id')::uuid \
                    OR (a.request_id IS NULL \
                        AND a.tool_name = r.pending_approval->>'tool_name' \
                        AND a.decided_at >= (r.pending_approval->>'issued_at')::timestamptz))",
        )
        .bind(run_id)
        .bind(fencing_token)
        .bind(tool_call_id)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(d.map(|s| s == "approved"))
    }

    /// 新しい承認要求を run に記録する（承認要求の SSE を出す前・fencing 一致時のみ）。
    ///
    /// 要求ごとに `request_id` を発行し、決定（`run_approval`）をこれで照合する。tool_call_id は、id を使い回す
    /// プロバイダや、取り直したワーカーの生成し直しで、別の呼び出しと重なり得る。
    ///
    /// 別のワーカーが、未決のまま待っていた run を取り直し、同じツールの承認を求め直したときは、
    /// [`Self::set_run_status_fenced`] の印（`waiting_xid`）と最初に求めた時刻を引き継ぐ（起案者から見て続いている
    /// 1 回の承認待ちとみなし、通知を増やさない）。別のツールになったときと、前の要求が決定済みのとき（その決定は
    /// 新しい要求には効かない）は引き継がず、もう一度知らせる。
    pub async fn set_pending_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        tool_call_id: &str,
        tool_name: &str,
    ) -> Result<bool, ChatError> {
        self.write_pending_approval(run_id, fencing_token, tool_call_id, tool_name, false)
            .await
    }

    /// 待ち始める直前に、承認要求の記録があることを確かめる（approver 用）。直前に [`Self::set_pending_approval`] が
    /// 書いた同じ要求（同じワーカー・呼び出し・ツールで、まだ待っていない）なら残し、無ければ記録する。間に届いた
    /// 決定を失わないため、同じ要求の `request_id` は変えない。
    pub async fn ensure_pending_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        tool_call_id: &str,
        tool_name: &str,
    ) -> Result<bool, ChatError> {
        self.write_pending_approval(run_id, fencing_token, tool_call_id, tool_name, true)
            .await
    }

    async fn write_pending_approval(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        tool_call_id: &str,
        tool_name: &str,
        keep_same: bool,
    ) -> Result<bool, ChatError> {
        let updated = sqlx::query(
            // tenant-sql: allow(fencing 付きの内部 run_id で更新)
            // org-sql: allow(fencing 付きの内部 run_id で更新)
            "UPDATE generation_run r SET updated_at = now(), pending_approval = CASE \
                 WHEN $4 AND r.pending_approval->'fencing' = $3->'fencing' \
                      AND r.pending_approval->'tool_call_id' = $3->'tool_call_id' \
                      AND r.pending_approval->'tool_name' = $3->'tool_name' \
                      AND NOT r.pending_approval ? 'waited' THEN r.pending_approval \
                 WHEN r.pending_approval ? 'waiting_xid' \
                      AND r.pending_approval->'tool_name' = $3->'tool_name' \
                      AND r.pending_approval->'fencing' IS DISTINCT FROM $3->'fencing' \
                      AND NOT EXISTS ( \
                          SELECT 1 FROM run_approval a \
                          WHERE a.tenant_id = r.tenant_id AND a.run_id = r.run_id \
                            AND a.tool_call_id = r.pending_approval->>'tool_call_id' \
                            AND a.request_id IS NOT DISTINCT FROM \
                                (r.pending_approval->>'request_id')::uuid) \
                     THEN $3 || jsonb_build_object( \
                              'issued_at', clock_timestamp(), \
                              'waiting_xid', r.pending_approval->'waiting_xid', \
                              'requested_at', r.pending_approval->'requested_at') \
                 ELSE $3 || jsonb_build_object('issued_at', clock_timestamp()) END \
             WHERE r.run_id = $1 AND r.fencing_token = $2 \
               AND r.status IN ('running', 'waiting_approval')",
        )
        .bind(run_id)
        .bind(fencing_token)
        .bind(sqlx::types::Json(json!({
            "tool_call_id": tool_call_id,
            "tool_name": tool_name,
            "requested_at": chrono::Utc::now(),
            "request_id": Uuid::new_v4(),
            "fencing": fencing_token,
        })))
        .bind(keep_same)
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
            // org-sql: allow(fencing 付きの内部 run_id で更新)
            "UPDATE generation_run SET pending_approval = NULL \
             WHERE run_id = $1 AND fencing_token = $2 AND pending_approval IS NOT NULL \
               AND status IN ('running', 'waiting_approval')",
        )
        .bind(run_id)
        .bind(fencing_token)
        .execute(&self.db)
        .await
        .map_err(|e| map_db(&e))?;
        Ok(updated.rows_affected() == 1)
    }

    /// 承認待ちのツール呼び出し（`(tool_call_id, tool_name)`・無ければ `None`）。
    pub async fn pending_approval(
        &self,
        run_id: Uuid,
    ) -> Result<Option<(String, String)>, ChatError> {
        let p: Option<Option<sqlx::types::Json<serde_json::Value>>> =
            // tenant-sql: allow(テスト用・内部 run_id で照会（HTTP から呼ばないこと）)
            sqlx::query_scalar("SELECT pending_approval FROM generation_run WHERE run_id = $1")
                .bind(run_id)
                .fetch_optional(&self.db)
                .await
                .map_err(|e| map_db(&e))?;
        Ok(p.flatten().and_then(|j| {
            let id = j.0.get("tool_call_id")?.as_str()?.to_string();
            let name = j.0.get("tool_name")?.as_str()?.to_string();
            Some((id, name))
        }))
    }

    /// run の status を fencing 一致時のみ更新する（waiting_approval ⇄ running）。
    ///
    /// 承認待ちに入るときは、その Tx の番号を承認待ちの記録に残す（`waiting_xid`・前のワーカーから引き継いだ番号が
    /// あればそのまま）。この要求で待ち始めたこと（`waited`）も残し、[`Self::set_pending_approval`] が、待った後の記録を
    /// 次の要求に使い回さないようにする。
    /// 待っている間も run の行はハートビートで書き換わるので、いつ待ちに入ったかは行の xmin からは分からない
    /// （[`super::pending_approvals`]）。
    /// 戻り `true` = 更新された、`false` = fencing 不一致（ゾンビ）で no-op。
    pub async fn set_run_status_fenced(
        &self,
        run_id: Uuid,
        fencing_token: i64,
        status: RunStatus,
    ) -> Result<bool, ChatError> {
        let updated = sqlx::query(
            // tenant-sql: allow(fencing 付きの内部 run_id で状態更新)
            // org-sql: allow(fencing 付きの内部 run_id で状態更新)
            "UPDATE generation_run SET status = $3, updated_at = now(), pending_approval = \
                 CASE WHEN $3 = 'waiting_approval' \
                      THEN jsonb_build_object('waiting_xid', pg_current_xact_id()::text) \
                           || pending_approval || jsonb_build_object('waited', true) \
                      ELSE pending_approval END \
             WHERE run_id = $1 AND fencing_token = $2 \
               AND status IN ('running', 'waiting_approval')",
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
