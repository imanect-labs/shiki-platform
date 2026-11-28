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
//! - 生成は llm-gateway 経由（組織の許可モデル・利用上限の判定を通る）。**結果はスレッドに
//!   保存しない**（応答で返すだけ）。会計は通常どおり記録する。

use authz::AuthContext;
use llm_gateway::{
    GenerateRequest, GenerationRecord, LlmGateway, Message as LlmMessage, StreamDelta, Usage,
};
use uuid::Uuid;

use crate::error::ChatError;
use crate::store::{ChatStore, SnapshotEntry};

/// 再生の指定（どちらも省略なら当時と同じ既定で生成する）。
#[derive(Debug, Clone, Default)]
pub struct RegenerateRequest {
    /// 論理モデル名（省略時は既定モデル）。組織が許可していないモデルは gateway が拒否する。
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
    /// 文脈に入れたチャンク ID（控えの順）。
    pub used_chunk_ids: Vec<Uuid>,
    /// 読めない・消えたため使わなかったチャンクの数。
    pub dropped_count: usize,
    /// 当時、文脈長の都合で畳まれていたため入れなかったチャンクの数（再現不可には数えない）。
    pub folded_count: usize,
    /// 当時の文脈を欠けなく再現できたか（`dropped_count == 0`）。
    pub reproducible: bool,
    pub usage: Usage,
}

/// 控え → 読み直すチャンク ID（控えの順）。
///
/// 畳まれた（切られた）チャンクは当時モデルが丸ごとは読んでいないので入れない（件数は返す）。
/// ID として読めないもの（壊れた行）は使えなかった件数に入れる。
pub(crate) struct RereadPlan {
    pub ids: Vec<Uuid>,
    pub invalid: usize,
    pub folded: usize,
}

pub(crate) fn plan(entries: &[SnapshotEntry]) -> RereadPlan {
    let mut sorted: Vec<&SnapshotEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.position);
    let mut out = RereadPlan {
        ids: Vec::new(),
        invalid: 0,
        folded: 0,
    };
    for e in sorted {
        if e.folded {
            out.folded += 1;
        } else if let Ok(id) = Uuid::parse_str(&e.chunk_id) {
            // 同じチャンクが別の回にも入っていたら 1 回だけ渡す（読み直しも重複を畳む）。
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

/// システムプロンプト＋文脈（古典注入と同じ見出し）。
pub(crate) fn system_with_context(prompt: &str, context_text: &str) -> String {
    format!("{prompt}\n\n# 参考（社内文書検索の結果）\n{context_text}")
}

/// 生成のやり直しに使う依存。
pub struct Regenerator<'a> {
    pub store: &'a ChatStore,
    pub search: &'a rag::SearchService,
    pub gateway: &'a LlmGateway,
    /// 指定が無いときのシステムプロンプト（チャットの設定と同じもの）。
    pub default_system_prompt: &'a str,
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
        // 持ち主本人でなければ、権限なしも「無い」と同じ 404 にする（存在を明かさない）。
        let snapshot = match self
            .store
            .context_snapshot(ctx, thread_id, message_id, trace_id)
            .await
        {
            Ok(Some(s)) => s,
            Ok(None) | Err(ChatError::Forbidden | ChatError::NotFound) => {
                return Err(ChatError::NotFound)
            }
            Err(e) => return Err(e),
        };
        let question = self
            .store
            .answer_question(ctx, thread_id, message_id)
            .await?
            .filter(|q| !q.trim().is_empty())
            .ok_or(ChatError::NotFound)?;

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
        let before = reread.results.len();
        let results: Vec<rag::SearchResult> = reread
            .results
            .into_iter()
            .filter(|r| same_version(&snapshot.entries, r))
            .collect();
        let dropped_count = plan.invalid + reread.dropped + (before - results.len());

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

        let model = req
            .model
            .clone()
            .unwrap_or_else(|| self.gateway.default_model().to_string());
        let (answer, usage) = self
            .generate(ctx, &model, system, &question, trace_id)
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

    /// llm-gateway で 1 往復生成し、会計を記録する。
    async fn generate(
        &self,
        ctx: &AuthContext,
        model: &str,
        system: String,
        question: &str,
        trace_id: Option<&str>,
    ) -> Result<(String, Usage), ChatError> {
        use futures::StreamExt as _;

        let req = GenerateRequest {
            model: Some(model.to_string()),
            system: Some(system),
            messages: vec![LlmMessage::text(llm_gateway::Role::User, question)],
            tools: Vec::new(),
            effort: None,
            max_tokens: None,
            temperature: None,
            session_id: None,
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
        assert_eq!(p.ids, vec![a, c], "position 順・重複は最初の 1 件");
        assert_eq!(p.invalid, 1);
        assert_eq!(p.folded, 1);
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
