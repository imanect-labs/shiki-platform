//! 会話の手動の圧縮（コンパクション）の記録（`thread_compaction`・migration 0128）。
//!
//! 要約そのものは agent-core（[`agent_core::compaction_manual`]）が作る。ここは、要約に回す
//! 会話の取り出し（編集権限・生成中でないこと）、要約の保存、次のターンの履歴で使う要約の
//! 引き当て（生成対象の祖先にある最も新しい記録）を受け持つ。

use authz::{AuthContext, Relation};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use uuid::Uuid;

use super::threads::map_db;
use super::ChatStore;
use crate::error::ChatError;
use crate::model::Message;

/// 要約に回す会話（表示中の枝・前回の要約より後）。
#[derive(Debug)]
pub struct CompactionInput {
    /// 要約がどこまでを覆うか（表示中の枝の最後のメッセージ）。
    pub through_message_id: Uuid,
    /// 前回の要約（経路上にあれば）。
    pub previous: Option<String>,
    /// 前回の要約より後のメッセージ（古い順）。
    pub messages: Vec<Message>,
}

/// 保存する要約。
#[derive(Debug)]
pub struct NewCompaction<'a> {
    pub through_message_id: Uuid,
    pub summary: &'a str,
    pub model: &'a str,
}

/// 経路上の要約（次のターンの履歴に差し込む）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedCompaction {
    pub through_message_id: Uuid,
    pub summary: String,
}

impl ChatStore {
    /// 圧縮の材料を取り出す（編集権限・生成中は拒否）。
    ///
    /// 生成中（待機・実行・承認待ち）の run があれば `Invalid`。生成の途中で履歴の形を変えると、
    /// 走っている run と次の run で前提が食い違う。
    pub async fn compaction_input(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<CompactionInput, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Editor,
            AuditAction::ThreadCompact,
            trace_id,
        )
        .await?;
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM generation_run \
             WHERE thread_id = $1 AND tenant_id = $2 \
               AND status IN ('queued', 'running', 'waiting_approval'))",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_one(&self.db)
        .await
        .map_err(map_db)?;
        if busy {
            return Err(ChatError::Invalid(
                "回答の生成中は会話を圧縮できません。生成が終わってからもう一度お試しください"
                    .into(),
            ));
        }
        let path = self
            .messages_on_path(ctx, thread_id, None, trace_id)
            .await?;
        let Some(last) = path.last() else {
            return Err(ChatError::Invalid("圧縮する会話がありません".into()));
        };
        let through_message_id = last.id;
        let ids: Vec<Uuid> = path.iter().map(|m| m.id).collect();
        let applied = self.compaction_on_path(ctx, thread_id, &ids).await?;
        let (previous, messages) = split_after(path, applied);
        Ok(CompactionInput {
            through_message_id,
            previous,
            messages,
        })
    }

    /// 要約を保存し、監査に残す。
    pub async fn save_compaction(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        new: NewCompaction<'_>,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        // 保存の直前にも権限を見直す（要約の生成中に共有を外された場合）。
        self.require_thread(
            ctx,
            thread_id,
            Relation::Editor,
            AuditAction::ThreadCompact,
            trace_id,
        )
        .await?;
        sqlx::query(
            "INSERT INTO thread_compaction \
               (tenant_id, org, thread_id, through_message_id, summary, model, created_by) \
             SELECT $1, $2, $3, m.id, $5, $6, $7 FROM message m \
             WHERE m.id = $4 AND m.thread_id = $3 AND m.tenant_id = $1",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(thread_id)
        .bind(new.through_message_id)
        .bind(new.summary)
        .bind(new.model)
        .bind(&ctx.principal().id)
        .execute(&self.db)
        .await
        .map_err(map_db)
        .and_then(|r| {
            if r.rows_affected() == 0 {
                Err(ChatError::NotFound)
            } else {
                Ok(())
            }
        })?;
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::ThreadCompact,
                    object_type: "thread",
                    object_id: &thread_id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({
                        "through_message_id": new.through_message_id,
                        "model": new.model,
                    }),
                },
            )
            .await
            .map_err(|e| ChatError::Internal(format!("audit: {e}")))?;
        Ok(())
    }

    /// 経路（根から順の id）上にある最も新しい要約。認可は呼び出し側（経路を引いた時点）で済んで
    /// いること。
    pub(crate) async fn compaction_on_path(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        path: &[Uuid],
    ) -> Result<Option<AppliedCompaction>, ChatError> {
        if path.is_empty() {
            return Ok(None);
        }
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT through_message_id, summary FROM thread_compaction \
             WHERE tenant_id = $1 AND thread_id = $2 AND through_message_id = ANY($3) \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(thread_id)
        .bind(path)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.map(|(through_message_id, summary)| AppliedCompaction {
            through_message_id,
            summary,
        }))
    }
}

/// 経路を、要約（あれば）とその後ろのメッセージに分ける。
pub(crate) fn split_after(
    path: Vec<Message>,
    applied: Option<AppliedCompaction>,
) -> (Option<String>, Vec<Message>) {
    let Some(applied) = applied else {
        return (None, path);
    };
    match path.iter().position(|m| m.id == applied.through_message_id) {
        Some(at) => (
            Some(applied.summary),
            path.into_iter().skip(at + 1).collect(),
        ),
        None => (None, path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContentBlock, Role};

    fn msg(id: u128, role: Role) -> Message {
        Message {
            id: Uuid::from_u128(id),
            role,
            content: vec![ContentBlock::Text {
                text: format!("m{id}"),
            }],
            agent_mode: false,
            parent_id: None,
            sibling_ids: Vec::new(),
            invoked_actions: Vec::new(),
            bound_actions: Vec::new(),
            ui_runs: Vec::new(),
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn split_after_drops_messages_up_to_the_summary() {
        let path = vec![
            msg(1, Role::User),
            msg(2, Role::Assistant),
            msg(3, Role::User),
        ];
        let applied = AppliedCompaction {
            through_message_id: Uuid::from_u128(2),
            summary: "要約".into(),
        };
        let (prev, rest) = split_after(path, Some(applied));
        assert_eq!(prev.as_deref(), Some("要約"));
        assert_eq!(
            rest.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![Uuid::from_u128(3)]
        );
    }

    #[test]
    fn split_after_without_summary_keeps_everything() {
        let path = vec![msg(1, Role::User), msg(2, Role::Assistant)];
        let (prev, rest) = split_after(path, None);
        assert!(prev.is_none());
        assert_eq!(rest.len(), 2);
    }

    #[test]
    fn summary_off_the_path_is_ignored() {
        let path = vec![msg(1, Role::User), msg(2, Role::Assistant)];
        let applied = AppliedCompaction {
            through_message_id: Uuid::from_u128(9),
            summary: "別の枝".into(),
        };
        let (prev, rest) = split_after(path, Some(applied));
        assert!(prev.is_none());
        assert_eq!(rest.len(), 2);
    }
}
