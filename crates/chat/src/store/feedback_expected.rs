//! 👎「見つからなかった」で本人が選んだ「出てほしかった文書」と診断の結果。
//!
//! 残すのは file_id・診断の段階・順位・スコアと trace_id だけ（FR-16 の既定＝メタデータのみ）。
//! 質問の本文は [`ChatStore::expected_question`] がサーバ側で読んで診断に渡すだけで、保存しない
//! （`message_feedback_expected` に列が無い）。行は自分の評価（`message_feedback`）に従属する。

use std::collections::HashSet;

use authz::{AuthContext, CheckTuple, Consistency, Relation};
use rag::{FileDiagnosis, MissStage};
use storage::audit::AuditAction;
use uuid::Uuid;

use crate::error::ChatError;

use super::threads::map_db;
use super::ChatStore;

impl ChatStore {
    /// 期待した文書を診断するための質問（その回答の直前のユーザー発話のテキスト）を読む。
    ///
    /// - 本人がスレッドを閲覧できること（viewer）。
    /// - 本人がこの回答に 👎「見つからなかった」を付けていること（無ければ 400）。
    pub async fn expected_question(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<String, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Viewer,
            AuditAction::ThreadFeedback,
            trace_id,
        )
        .await?;
        let category: Option<Option<String>> = sqlx::query_scalar(
            "SELECT f.category FROM message_feedback f \
             WHERE f.tenant_id = $1 AND f.org = $2 AND f.thread_id = $3 \
               AND f.message_id = $4 AND f.user_id = $5",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(thread_id)
        .bind(message_id)
        .bind(&ctx.principal().id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        if category.flatten().as_deref() != Some("not_found") {
            return Err(ChatError::Invalid(
                "先に「見つからなかった」で 👎 を付けてください".into(),
            ));
        }
        // 回答の親（ユーザー発話）のテキストブロックだけを繋ぐ。範囲は AuthContext から。
        let question: Option<Option<String>> = sqlx::query_scalar(
            "SELECT (SELECT string_agg(b ->> 'text', ' ') \
                       FROM jsonb_array_elements(u.content) b WHERE b ->> 'type' = 'text') \
             FROM message m JOIN message u \
               ON u.id = m.parent_id AND u.tenant_id = m.tenant_id AND u.thread_id = m.thread_id \
             WHERE m.id = $1 AND m.thread_id = $2 AND m.tenant_id = $3 AND m.org = $4 \
               AND m.role = 'assistant' AND u.role = 'user'",
        )
        .bind(message_id)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        let question = question.flatten().unwrap_or_default();
        let question = question.trim();
        if question.is_empty() {
            return Err(ChatError::Invalid("この回答の質問が見つかりません".into()));
        }
        Ok(question.to_string())
    }

    /// 診断の結果を保存する（この回答への自分の分を置き換える）。
    ///
    /// 呼び出し側は [`Self::expected_question`] で権限と評価を確かめてから診断を走らせる。ここでも
    /// 自分の 👎「見つからなかった」が残っていることを同じトランザクションで確かめる（診断の間に
    /// 取り消し・付け直しされた場合に、宙に浮いた行を作らない）。
    pub async fn save_expected(
        &self,
        ctx: &AuthContext,
        message_id: Uuid,
        trace_id: Option<&str>,
        results: &[FileDiagnosis],
    ) -> Result<(), ChatError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        let thread: Option<Uuid> = sqlx::query_scalar(
            "SELECT thread_id FROM message_feedback \
             WHERE tenant_id = $1 AND org = $2 AND message_id = $3 AND user_id = $4 \
               AND category = 'not_found' FOR UPDATE",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(message_id)
        .bind(&ctx.principal().id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let Some(thread_id) = thread else {
            return Err(ChatError::Invalid(
                "「見つからなかった」の評価が取り消されました".into(),
            ));
        };
        sqlx::query(
            "DELETE FROM message_feedback_expected \
             WHERE tenant_id = $1 AND message_id = $2 AND user_id = $3",
        )
        .bind(ctx.tenant_id())
        .bind(message_id)
        .bind(&ctx.principal().id)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        for r in results {
            sqlx::query(
                "INSERT INTO message_feedback_expected \
                 (tenant_id, org, message_id, user_id, file_id, trace_id, stage, \
                  dense_rank, keyword_rank, rerank_rank, score) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(message_id)
            .bind(&ctx.principal().id)
            .bind(r.file_id)
            .bind(trace_id)
            .bind(r.stage.as_str())
            .bind(r.dense_rank.map(rank_i32))
            .bind(r.keyword_rank.map(rank_i32))
            .bind(r.rerank_rank.map(rank_i32))
            .bind(r.score)
            .execute(&mut *tx)
            .await
            .map_err(map_db)?;
        }
        let ids = serde_json::json!({ "message_id": message_id, "op": "expected" });
        let action = AuditAction::ThreadFeedback;
        super::audit_log::record_done(&mut tx, ctx, action, thread_id, ids, trace_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(())
    }

    /// このスレッドで自分が残した診断の結果（回答ごと）。呼び出し側がスレッドの viewer を確かめ済みの
    /// 前提で、[`Self::my_feedback`] からだけ呼ぶ。
    ///
    /// **文書の閲覧権限は今の時点で確かめ直す。** 選んだ後に権限が剥奪された・削除された・別組織へ
    /// 移った文書は返さない（file_id と診断の結果から、もう読めない文書の存在を知らせない）。
    /// 判定に失敗したら何も返さない（fail-closed）。
    pub(super) async fn my_expected(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<Vec<(Uuid, FileDiagnosis)>, ChatError> {
        type Row = (
            Uuid,
            Uuid,
            String,
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<f32>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT e.message_id, e.file_id, e.stage, e.dense_rank, e.keyword_rank, \
                    e.rerank_rank, e.score \
             FROM message_feedback_expected e \
             JOIN message_feedback f ON f.tenant_id = e.tenant_id \
               AND f.message_id = e.message_id AND f.user_id = e.user_id \
             JOIN node n ON n.tenant_id = e.tenant_id AND n.id = e.file_id \
               AND n.org = $4 AND n.kind = 'file' AND n.deleted_at IS NULL \
             WHERE e.tenant_id = $1 AND f.thread_id = $2 AND e.user_id = $3 \
             ORDER BY e.message_id, e.created_at, e.file_id",
        )
        .bind(ctx.tenant_id())
        .bind(thread_id)
        .bind(&ctx.principal().id)
        .bind(ctx.org())
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let readable = self.readable_files(ctx, rows.iter().map(|r| r.1)).await;
        Ok(rows
            .into_iter()
            .filter(|(_, file_id, ..)| readable.contains(file_id))
            .filter_map(|(m, file_id, stage, dense, keyword, rerank, score)| {
                Some((
                    m,
                    FileDiagnosis {
                        file_id,
                        stage: MissStage::parse(&stage)?,
                        dense_rank: dense.and_then(|v| u32::try_from(v).ok()),
                        keyword_rank: keyword.and_then(|v| u32::try_from(v).ok()),
                        rerank_rank: rerank.and_then(|v| u32::try_from(v).ok()),
                        score,
                    },
                ))
            })
            .collect())
    }
}

impl ChatStore {
    /// 行に出てくる文書のうち、本人が今 viewer を持つもの（OpenFGA・HigherConsistency）。
    /// 判定に失敗したら空（何も返さない）。
    async fn readable_files(
        &self,
        ctx: &AuthContext,
        files: impl Iterator<Item = Uuid>,
    ) -> HashSet<Uuid> {
        let mut files: Vec<Uuid> = files.collect();
        files.sort_unstable();
        files.dedup();
        if files.is_empty() {
            return HashSet::new();
        }
        let subject = ctx.subject();
        let items: Vec<CheckTuple> = files
            .iter()
            .map(|f| CheckTuple {
                subject: subject.clone(),
                relation: Relation::Viewer,
                object: ctx.ns().file(&f.to_string()),
            })
            .collect();
        match self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await
        {
            Ok(allowed) if allowed.len() == files.len() => files
                .into_iter()
                .zip(allowed)
                .filter_map(|(f, ok)| ok.then_some(f))
                .collect(),
            Ok(_) | Err(_) => {
                tracing::warn!("期待した文書の閲覧権限を確かめられない: 診断の結果を返さない");
                HashSet::new()
            }
        }
    }
}

/// 順位（1 始まり・最大でも取得の上限程度）を列の型へ。
fn rank_i32(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}
