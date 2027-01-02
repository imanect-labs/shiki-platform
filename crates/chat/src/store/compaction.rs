//! 会話の手動の圧縮（コンパクション）の記録（`thread_compaction`・migration 0133）。
//!
//! 要約そのものは agent-core（[`agent_core::compaction_manual`]）が作る。ここは、要約に回す
//! 会話の取り出し（編集権限・生成中でないこと）、要約の保存、次のターンの履歴で使う要約の
//! 引き当て（生成対象の祖先にある、いま使える最も新しい記録）を受け持つ。使えるかどうかは、作った
//! ときではなく使うときの共有の状態で決める（[`ChatStore::compaction_on_path`]・PIT-84）。

use authz::{AuthContext, Relation};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use uuid::Uuid;

use super::sharing::AudienceOnce;
use super::threads::map_db;
use super::ChatStore;
use crate::error::ChatError;
use crate::model::Message;

/// 要約に回す会話（表示中の枝・前回の要約より後）。
#[derive(Debug)]
pub struct CompactionInput {
    /// 要約がどこまでを覆うか（表示中の枝の最後のメッセージ）。
    pub through_message_id: Uuid,
    /// 前回の要約（経路上に、いま使えるものがあれば）。
    pub previous: Option<AppliedCompaction>,
    /// 前回の要約より後のメッセージ（古い順）。
    pub messages: Vec<Message>,
    /// 作業記録に結果の本文を載せてよいか（共有の相手がいない）。`previous` を選んだのと同じ判定。
    pub with_results: bool,
}

/// 保存する要約。
#[derive(Debug)]
pub struct NewCompaction<'a> {
    pub through_message_id: Uuid,
    pub summary: &'a str,
    pub model: &'a str,
    /// ツールの結果を含みうるか（[`AppliedCompaction::includes_results`] と同じ）。
    pub includes_results: Option<bool>,
}

/// 経路上の要約（次のターンの履歴に差し込む）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedCompaction {
    pub through_message_id: Uuid,
    pub summary: String,
    /// ツールの結果を含みうるか。結果の本文を載せてよい状態で作ったか、そうした要約を引き継いだら
    /// `Some(true)`（実際に結果があったかは問わない）。`None` は不明（印を足す前の行か、それを引き継いだもの）。
    pub includes_results: Option<bool>,
}

/// 新しい要約の印を決める。`with_results` は今回の材料に結果の本文を載せてよい状態か
/// （実際に結果があったかは問わない）、`previous` は引き継ぐ要約。
///
/// 前の要約の中身は新しい要約に引き継がれるので、前が「含む」か「不明」なら同じ印にする。
pub(crate) fn includes_results(
    with_results: bool,
    previous: Option<&AppliedCompaction>,
) -> Option<bool> {
    if with_results {
        return Some(true);
    }
    previous.map_or(Some(false), |p| p.includes_results)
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
        if self.thread_busy(ctx, thread_id).await? {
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
        let audience = AudienceOnce::default();
        let applied = self
            .compaction_on_path(ctx, thread_id, &ids, &audience)
            .await?;
        let with_results = !audience.is_shared(self, ctx, thread_id).await;
        let (previous, messages) = split_after(path, applied);
        Ok(CompactionInput {
            through_message_id,
            previous,
            messages,
            with_results,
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
        // 監査を先に残す（監査に失敗したら保存しない・要約は次の回答に使われる操作なので）。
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
        // 生成中でないことを、生成の開始と排他して確かめる（要約を待つ間に回答の生成が始まったら
        // 保存しない・走っている run と次の run で前提が食い違わないように）。発話の投稿は同じ
        // トランザクションでスレッドの行を更新してから run を積む（`post::touch_live_thread`）ので、
        // ここで同じ行をロックすれば投稿と直列になり、続く INSERT は投稿が積んだ run を必ず見る。
        let mut tx = self.db.begin().await.map_err(map_db)?;
        let live: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM thread WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        if live.is_none() {
            return Err(ChatError::NotFound);
        }
        // org-sql: allow(権限を確かめた会話の id で引く。会話の行と同じく tenant と会話で絞る)
        let inserted = sqlx::query(
            "INSERT INTO thread_compaction \
               (tenant_id, org, thread_id, through_message_id, summary, model, created_by, \
                includes_results) \
             SELECT $1, $2, $3, m.id, $5, $6, $7, $8 FROM message m \
             WHERE m.id = $4 AND m.thread_id = $3 AND m.tenant_id = $1 \
               AND NOT EXISTS (SELECT 1 FROM generation_run r \
                 WHERE r.thread_id = $3 AND r.tenant_id = $1 \
                   AND r.status IN ('queued', 'running', 'waiting_approval'))",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(thread_id)
        .bind(new.through_message_id)
        .bind(new.summary)
        .bind(new.model)
        .bind(&ctx.principal().id)
        .bind(new.includes_results)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?
        .rows_affected();
        tx.commit().await.map_err(map_db)?;
        if inserted == 0 {
            return Err(if self.thread_busy(ctx, thread_id).await? {
                ChatError::Invalid(
                    "要約している間に回答の生成が始まったため、圧縮を保存しませんでした。\
                     生成が終わってからもう一度お試しください"
                        .into(),
                )
            } else {
                ChatError::NotFound
            });
        }
        Ok(())
    }

    /// 圧縮を始める印を付ける（同じ会話で同時に 2 つ要約しない・要約の二重課金を防ぐ）。
    ///
    /// 印が付いていれば `Invalid`。終わったら成否によらず [`Self::end_compaction`] で外す。
    /// 外し損ねた印は 10 分で失効する（プロセスが落ちても圧縮できなくならない）。
    pub async fn begin_compaction(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<(), ChatError> {
        let claimed = sqlx::query(
            "UPDATE thread SET compaction_started_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
               AND (compaction_started_at IS NULL \
                    OR compaction_started_at < now() - interval '10 minutes')",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .execute(&self.db)
        .await
        .map_err(map_db)?
        .rows_affected();
        if claimed == 0 {
            return Err(ChatError::Invalid(
                "この会話はいま圧縮しています。終わってからもう一度お試しください".into(),
            ));
        }
        Ok(())
    }

    /// 圧縮の印を外す。
    pub async fn end_compaction(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<(), ChatError> {
        sqlx::query(
            "UPDATE thread SET compaction_started_at = NULL WHERE id = $1 AND tenant_id = $2",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .execute(&self.db)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    /// 生成中（待機・実行・承認待ち）の run があるか。
    async fn thread_busy(&self, ctx: &AuthContext, thread_id: Uuid) -> Result<bool, ChatError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM generation_run \
             WHERE thread_id = $1 AND tenant_id = $2 \
               AND status IN ('queued', 'running', 'waiting_approval'))",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_one(&self.db)
        .await
        .map_err(map_db)
    }

    /// 経路（根から順の id）上にある、いま使える最も新しい要約。認可は呼び出し側（経路を引いた時点）で
    /// 済んでいること。
    ///
    /// 共有の相手がいる会話（読めないときも・[`Self::thread_audience`]）では、ツールの結果を含まないと
    /// 分かっている要約だけを使い、ほかは飛ばす（作業記録と同じ扱い・PIT-84）。行は消さないので、共有を
    /// やめればまた使える。要約が無いか、最も新しいものが含まないと分かっていれば、共有は問い合わせない。
    /// 同じ入力に載せる作業記録にも、渡した `audience` の判定を使うこと。
    pub(crate) async fn compaction_on_path(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        path: &[Uuid],
        audience: &AudienceOnce,
    ) -> Result<Option<AppliedCompaction>, ChatError> {
        let latest = self.latest_compaction(ctx, thread_id, path, false).await?;
        match latest {
            Some(c)
                if c.includes_results != Some(false)
                    && audience.is_shared(self, ctx, thread_id).await =>
            {
                self.latest_compaction(ctx, thread_id, path, true).await
            }
            other => Ok(other),
        }
    }

    /// 経路上の最も新しい要約を引く。`without_results` なら、ツールの結果を含まないと分かっているものに限る。
    async fn latest_compaction(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        path: &[Uuid],
        without_results: bool,
    ) -> Result<Option<AppliedCompaction>, ChatError> {
        if path.is_empty() {
            return Ok(None);
        }
        // org-sql: allow(権限を確かめた会話の id で引く。会話の行と同じく tenant と会話で絞る)
        let row: Option<(Uuid, String, Option<bool>)> = sqlx::query_as(
            "SELECT through_message_id, summary, includes_results FROM thread_compaction \
             WHERE tenant_id = $1 AND thread_id = $2 AND through_message_id = ANY($3) \
               AND (NOT $4 OR includes_results IS FALSE) \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(thread_id)
        .bind(path)
        .bind(without_results)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.map(
            |(through_message_id, summary, includes_results)| AppliedCompaction {
                through_message_id,
                summary,
                includes_results,
            },
        ))
    }
}

/// 経路を、要約（あれば）とその後ろのメッセージに分ける。
pub(crate) fn split_after(
    path: Vec<Message>,
    applied: Option<AppliedCompaction>,
) -> (Option<AppliedCompaction>, Vec<Message>) {
    let Some(applied) = applied else {
        return (None, path);
    };
    match path.iter().position(|m| m.id == applied.through_message_id) {
        Some(at) => (Some(applied), path.into_iter().skip(at + 1).collect()),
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
            stop_reason: None,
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
            includes_results: Some(false),
        };
        let (prev, rest) = split_after(path, Some(applied));
        assert_eq!(prev.map(|p| p.summary).as_deref(), Some("要約"));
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
            includes_results: Some(false),
        };
        let (prev, rest) = split_after(path, Some(applied));
        assert!(prev.is_none());
        assert_eq!(rest.len(), 2);
    }

    #[test]
    fn mark_inherits_the_previous_summary() {
        let prev = |mark| AppliedCompaction {
            through_message_id: Uuid::from_u128(1),
            summary: "要約".into(),
            includes_results: mark,
        };
        // 結果を載せてよい状態で作ったら、前によらず「含む」。
        assert_eq!(includes_results(true, None), Some(true));
        assert_eq!(includes_results(true, Some(&prev(None))), Some(true));
        // 載せない状態なら、引き継いだ要約の印に従う。
        assert_eq!(includes_results(false, None), Some(false));
        for mark in [Some(false), Some(true), None] {
            assert_eq!(includes_results(false, Some(&prev(mark))), mark);
        }
    }
}
