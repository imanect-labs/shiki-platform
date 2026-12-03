//! 同じ文脈で生成をやり直す（再生・#52 の 3/3）。
//!
//! 回答の文脈の控え（[`crate::store::ContextSnapshot`]・チャンク ID だけ）を固定し、モデルや
//! システムプロンプトだけを替えて生成し直す。検索の揺れと切り離して、生成の改善を比べるため。
//!
//! - **本人の会話だけ。** 控えの読み出し（[`ChatStore::context_snapshot`]）が持ち主本人に絞る。
//!   共有の閲覧者・管理者・他テナントは、存在を明かさないよう一律 [`ChatError::NotFound`]。
//! - チャンクは**現在の権限で読み直す**（[`rag::SearchService::reread_chunks`]・pre-filter ＋
//!   post-filter ＋ hydrate）。読めない・消えたチャンクは使わず、件数と「再現不可」を返す。
//! - 文脈テキストの組み立ては doc_search と共有する（[`agent_core::doc_context`]・古典注入と
//!   同じ書式・番号は [`agent_core::CitationLedger`]）。
//! - 会話の履歴は通常の生成と同じく、対象の回答の**祖先**だけ（別の枝の発話は混ぜない）。
//! - モデルは通常の投稿と同じく組織の設定で解決する（選択の禁止・許可リスト・Auto）。出力の
//!   上限はチャットの設定値。生成は llm-gateway 経由。**結果はスレッドに保存しない**
//!   （応答で返すだけ）。会計は通常どおり記録する。

use authz::AuthContext;
use llm_gateway::{
    GenerateRequest, GenerationRecord, LlmGateway, Message as LlmMessage, ModelChoice, Role,
    StreamDelta, Usage,
};
use uuid::Uuid;

use crate::error::ChatError;
use crate::model::{ContentBlock, Message, Role as ChatRole};
use crate::store::{ChatStore, SnapshotEntry};

/// 再生の指定（どちらも省略なら当時と同じ既定で生成する）。
#[derive(Debug, Clone, Default)]
pub struct RegenerateRequest {
    /// 論理モデル名（省略時は組織の既定・Auto の振り先）。組織が選択を禁じている・許可して
    /// いないモデルは [`ChatError::Invalid`]。
    pub model: Option<String>,
    /// システムプロンプト（省略時は呼び出し側が渡す既定）。文脈は常にこの後ろに付ける。
    pub system_prompt: Option<String>,
}

/// 再生の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct RegenerateOutcome {
    /// 生成した回答（スレッドには保存していない）。
    pub answer: String,
    /// 生成に使った論理モデル名。
    pub model: String,
    /// 文脈に入れたチャンク ID（控えの順・当時複数回入ったチャンクはその回数だけ並ぶ）。
    pub used_chunk_ids: Vec<Uuid>,
    /// 読めない・消えたため使わなかった（控えの）チャンクの数。
    pub dropped_count: usize,
    /// 当時、文脈長の都合で畳まれていたため入れなかったチャンクの数（再現不可には数えない）。
    pub folded_count: usize,
    /// 当時の**チャンクの集合と並び**を欠けなく再現できたか（`dropped_count == 0`）。関連度の
    /// 表記は控えに無いため、この判定には含まない。
    pub reproducible: bool,
    pub usage: Usage,
}

/// 控え → 読み直すチャンク ID。
///
/// 畳まれた（切られた）チャンクは当時モデルが丸ごとは読んでいないので入れない（件数は返す）。
/// ID として読めないもの（壊れた行）は使えなかった件数に入れる。
pub(crate) struct RereadPlan {
    /// 文脈に並べる順（控えの position 順。同じチャンクが複数回入っていればその回数だけ）。
    pub order: Vec<Uuid>,
    /// 読み直す ID（重複なし）。
    pub ids: Vec<Uuid>,
    pub invalid: usize,
    pub folded: usize,
}

pub(crate) fn plan(entries: &[SnapshotEntry]) -> RereadPlan {
    let mut sorted: Vec<&SnapshotEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.position);
    let mut out = RereadPlan {
        order: Vec::new(),
        ids: Vec::new(),
        invalid: 0,
        folded: 0,
    };
    for e in sorted {
        if e.folded {
            out.folded += 1;
        } else if let Ok(id) = Uuid::parse_str(&e.chunk_id) {
            out.order.push(id);
            if !out.ids.contains(&id) {
                out.ids.push(id);
            }
        } else {
            out.invalid += 1;
        }
    }
    out
}

/// 当時と版が違うチャンクは「当時の文脈」ではないので落とす（チャンク ID は再索引で変わるが、
/// 念のため版でも確かめる）。
fn same_version(entries: &[SnapshotEntry], r: &rag::SearchResult) -> bool {
    let id = r.chunk_id.to_string();
    entries
        .iter()
        .filter(|e| e.chunk_id == id)
        .all(|e| e.version.is_none_or(|v| v == r.version))
}

/// 読み直した結果を控えの並び（重複込み）に戻す。戻り値は（並べた結果, 使えなかった件数）。
fn arrange(
    plan: &RereadPlan,
    entries: &[SnapshotEntry],
    results: Vec<rag::SearchResult>,
) -> (Vec<rag::SearchResult>, usize) {
    let by_id: std::collections::HashMap<Uuid, rag::SearchResult> = results
        .into_iter()
        .filter(|r| same_version(entries, r))
        .map(|r| (r.chunk_id, r))
        .collect();
    let mut out = Vec::with_capacity(plan.order.len());
    let mut missing = plan.invalid;
    for id in &plan.order {
        match by_id.get(id) {
            Some(r) => out.push(r.clone()),
            None => missing += 1,
        }
    }
    (out, missing)
}

/// 対象の回答より前の会話（祖先だけ）→ モデルへ送る履歴。本文のテキストだけを使う。
/// 最後が user の発話でなければ（答える質問が無い）`None`。
pub(crate) fn history_before(path: &[Message], message_id: Uuid) -> Option<Vec<LlmMessage>> {
    let end = path.iter().position(|m| m.id == message_id)?;
    let history: Vec<LlmMessage> = path[..end]
        .iter()
        .filter_map(|m| {
            let role = match m.role {
                ChatRole::User => Role::User,
                ChatRole::Assistant => Role::Assistant,
                _ => return None,
            };
            let text = m
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            (!text.trim().is_empty()).then(|| LlmMessage::text(role, text))
        })
        .collect();
    matches!(history.last(), Some(m) if m.role == Role::User).then_some(history)
}

/// システムプロンプト＋文脈（古典注入と同じ見出し）。
pub(crate) fn system_with_context(prompt: &str, context_text: &str) -> String {
    format!("{prompt}\n\n# 参考（社内文書検索の結果）\n{context_text}")
}

/// 権限なしも「無い」と同じにする（存在を明かさない）。
fn hide_forbidden(e: ChatError) -> ChatError {
    match e {
        ChatError::Forbidden => ChatError::NotFound,
        other => other,
    }
}

/// 生成のやり直しに使う依存。
pub struct Regenerator<'a> {
    pub store: &'a ChatStore,
    pub search: &'a rag::SearchService,
    pub gateway: &'a LlmGateway,
    /// 指定が無いときのシステムプロンプト（チャットの設定と同じもの）。
    pub default_system_prompt: &'a str,
    /// 出力の上限（チャットの設定と同じもの）。
    pub max_tokens: Option<u32>,
}

impl Regenerator<'_> {
    /// 本人の回答 `message_id` を、当時の文脈で生成し直す。
    pub async fn run(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
        req: &RegenerateRequest,
        trace_id: Option<&str>,
    ) -> Result<RegenerateOutcome, ChatError> {
        let snapshot = self
            .store
            .context_snapshot(ctx, thread_id, message_id, trace_id)
            .await
            .map_err(hide_forbidden)?
            .ok_or(ChatError::NotFound)?;
        let path = self
            .store
            .get_message_path(ctx, thread_id, message_id, trace_id)
            .await
            .map_err(hide_forbidden)?;
        let history = history_before(&path, message_id).ok_or(ChatError::NotFound)?;
        let (model, effort) = self.resolve_model(ctx, req.model.as_deref()).await?;

        let plan = plan(&snapshot.entries);
        let reread = self
            .search
            .reread_chunks(
                ctx,
                &plan.ids,
                rag::AuditTrail::for_answer(trace_id, thread_id, message_id),
            )
            .await
            .map_err(|e| ChatError::Unavailable(format!("reread chunks: {e}")))?;
        let (results, dropped_count) = arrange(&plan, &snapshot.entries, reread.results);

        // 文脈の組み立ては doc_search と共有（番号は 1 から振る・古典注入と同じ）。
        let mut doc = agent_core::doc_context(&results);
        agent_core::CitationLedger::default().number(&mut doc.citations, &mut doc.context_text);
        let prompt = req
            .system_prompt
            .as_deref()
            .unwrap_or(self.default_system_prompt);
        let system = if results.is_empty() {
            prompt.to_string()
        } else {
            system_with_context(prompt, &doc.context_text)
        };

        let (answer, usage) = self
            .generate(ctx, &model, effort, system, history, trace_id)
            .await?;
        Ok(RegenerateOutcome {
            answer,
            model,
            used_chunk_ids: results.iter().map(|r| r.chunk_id).collect(),
            dropped_count,
            folded_count: plan.folded,
            reproducible: dropped_count == 0,
            usage,
        })
    }

    /// モデルの指定を組織の設定で解決する（通常の投稿と同じ `resolve_choice`）。
    async fn resolve_model(
        &self,
        ctx: &AuthContext,
        model: Option<&str>,
    ) -> Result<(String, Option<llm_gateway::Effort>), ChatError> {
        let choice = ModelChoice {
            model: model.map(str::to_string),
            effort: None,
        };
        match self
            .gateway
            .resolve_choice(ctx, &choice)
            .await
            .map_err(|e| ChatError::Internal(format!("tenant llm settings: {e}")))?
        {
            Ok(r) => Ok((r.model, r.effort)),
            Err(e) => Err(ChatError::Invalid(e.to_string())),
        }
    }

    /// llm-gateway で 1 往復生成し、会計を記録する。
    async fn generate(
        &self,
        ctx: &AuthContext,
        model: &str,
        effort: Option<llm_gateway::Effort>,
        system: String,
        history: Vec<LlmMessage>,
        trace_id: Option<&str>,
    ) -> Result<(String, Usage), ChatError> {
        use futures::StreamExt as _;

        // 会計・計装のプレビューは通常チャットと同じ扱い（最後の質問・回答の先頭）。
        let question = history
            .last()
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        llm_gateway::Block::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .unwrap_or_default();
        let req = GenerateRequest {
            model: Some(model.to_string()),
            system: Some(system),
            messages: history,
            tools: Vec::new(),
            effort,
            max_tokens: self.max_tokens,
            temperature: None,
            session_id: None,
            response_format: None,
        };
        let started_at = chrono::Utc::now();
        let mut stream = self
            .gateway
            .stream(ctx, req)
            .await
            .map_err(ChatError::from_llm)?;
        let mut answer = String::new();
        let mut usage = Usage::default();
        while let Some(delta) = stream.next().await {
            match delta.map_err(ChatError::from_llm)? {
                StreamDelta::TextDelta { text } => answer.push_str(&text),
                StreamDelta::Done { usage: u, .. } => usage = u,
                _ => {}
            }
        }
        drop(stream);
        self.gateway
            .record_generation(
                ctx,
                &GenerationRecord {
                    idempotency_key: format!("regenerate:{}", Uuid::new_v4()),
                    model: model.to_string(),
                    usage,
                    trace_id: trace_id.map(str::to_string),
                    input_preview: question.chars().take(2000).collect(),
                    output_preview: answer.chars().take(2000).collect(),
                    app_id: None,
                    source: llm_gateway::UsageSource::Chat,
                    first_in_trace: true,
                    started_at: Some(started_at),
                },
            )
            .await;
        Ok((answer, usage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(chunk: &str, position: u32, folded: bool, version: Option<i64>) -> SnapshotEntry {
        SnapshotEntry {
            chunk_id: chunk.into(),
            file_id: "f".into(),
            version,
            position,
            search_round: 1,
            folded,
        }
    }

    #[test]
    fn plan_keeps_snapshot_order_and_skips_folded_and_broken_ids() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        // 保存の順がばらばらでも、文脈内の並び順（position）で読み直す。
        let entries = vec![
            entry(&c.to_string(), 3, false, None),
            entry(&a.to_string(), 1, false, Some(1)),
            entry("not-a-uuid", 2, false, None),
            entry(&b.to_string(), 4, true, None),
            entry(&a.to_string(), 5, false, Some(1)),
        ];
        let p = plan(&entries);
        assert_eq!(
            p.order,
            vec![a, c, a],
            "position 順・複数回入ったものはその回数だけ"
        );
        assert_eq!(p.ids, vec![a, c], "読み直しは重複なし");
        assert_eq!(p.invalid, 1);
        assert_eq!(p.folded, 1);
    }

    fn found(id: Uuid, version: i64) -> rag::SearchResult {
        rag::SearchResult {
            chunk_id: id,
            file_id: Uuid::nil(),
            file_name: "a".into(),
            folder_id: None,
            page: None,
            heading_path: Vec::new(),
            content: id.to_string(),
            parent_content: None,
            score: 0.0,
            rerank_score: 0.0,
            relevance: rag::Relevance::Medium,
            version,
            anchor: None,
            quote: None,
            boxes: Vec::new(),
        }
    }

    #[test]
    fn arrange_restores_snapshot_order_with_repeats_and_counts_missing() {
        let (a, b, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let entries = vec![
            entry(&a.to_string(), 1, false, Some(1)),
            entry(&gone.to_string(), 2, false, None),
            entry(&b.to_string(), 3, false, Some(5)),
            entry(&a.to_string(), 4, false, Some(1)),
            entry("broken", 5, false, None),
        ];
        let p = plan(&entries);
        // b は版が変わっていた（当時の文脈ではない）。
        let (got, missing) = arrange(&p, &entries, vec![found(b, 6), found(a, 1)]);
        let ids: Vec<Uuid> = got.iter().map(|r| r.chunk_id).collect();
        assert_eq!(
            ids,
            vec![a, a],
            "控えの並びに戻し、2 回入った a は 2 回並ぶ"
        );
        assert_eq!(missing, 3, "消えた・版違い・壊れた ID");
    }

    fn msg(id: Uuid, role: ChatRole, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "role": role,
            "content": [
                { "type": "text", "text": text },
                { "type": "thinking", "text": "思考は送らない" },
            ],
            "agent_mode": false,
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .expect("Message を組み立てる")
    }

    #[test]
    fn history_is_the_ancestors_before_the_answer() {
        let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
        let path = vec![
            msg(ids[0], ChatRole::User, "規程は？"),
            msg(ids[1], ChatRole::Assistant, "第 5 条です"),
            msg(ids[2], ChatRole::User, "それの例外は？"),
            msg(ids[3], ChatRole::Assistant, "当時の回答"),
        ];
        let h = history_before(&path, ids[3]).expect("最後が質問");
        let got: Vec<(Role, String)> = h
            .iter()
            .map(|m| {
                let text = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        llm_gateway::Block::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<String>();
                (m.role, text)
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (Role::User, "規程は？".to_string()),
                (Role::Assistant, "第 5 条です".to_string()),
                (Role::User, "それの例外は？".to_string()),
            ],
            "対象の回答自身は入れず、前の往復は入れる"
        );
        // 答える質問が無い（対象が user の発話・経路に無い）なら None。
        assert!(history_before(&path, ids[2]).is_none());
        assert!(history_before(&path, Uuid::new_v4()).is_none());
    }

    #[test]
    fn version_mismatch_is_not_the_same_context() {
        let id = Uuid::new_v4();
        let r = |version| rag::SearchResult {
            chunk_id: id,
            file_id: Uuid::nil(),
            file_name: "a".into(),
            folder_id: None,
            page: None,
            heading_path: Vec::new(),
            content: "x".into(),
            parent_content: None,
            score: 0.0,
            rerank_score: 0.0,
            relevance: rag::Relevance::Medium,
            version,
            anchor: None,
            quote: None,
            boxes: Vec::new(),
        };
        let entries = vec![entry(&id.to_string(), 1, false, Some(2))];
        assert!(same_version(&entries, &r(2)));
        assert!(!same_version(&entries, &r(3)));
        // 版を持たない控え（旧索引）は版で落とさない。
        assert!(same_version(
            &[entry(&id.to_string(), 1, false, None)],
            &r(9)
        ));
    }

    #[test]
    fn context_follows_the_prompt() {
        let s = system_with_context("指示", "検索結果 1 件");
        assert!(s.starts_with("指示\n\n# 参考（社内文書検索の結果）\n"));
        assert!(s.ends_with("検索結果 1 件"));
    }
}
