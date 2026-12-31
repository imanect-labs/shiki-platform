//! 承認ゲート＋ツール実行（Task 5.6）。[`crate::agent`] のループから切り出した補助。
//!
//! `authorize` が実行前ゲート（安全ツール/事前許可は素通し・破壊系/egress は承認待ち）を担い、
//! `execute_tool` が dispatch、`emit_tool_events` が結果/引用/成果物イベントの外部化を担う。

use std::collections::HashMap;
use std::sync::Arc;

use authz::AuthContext;
use tracing::Instrument;

use crate::agent::PendingCall;
use crate::approval::{ApprovalDecision, Approver};
use crate::event::{AgentError, AgentEvent, EventSink};
use crate::profile::AgentOptions;
use crate::tool::{Prepared, Tool, ToolOutcome};

/// 承認ゲートの判定結果。
pub(crate) enum Authz {
    /// 実行してよい（安全ツール・事前許可・承認済み）。
    Proceed,
    /// 実行しない。観測テキストをモデルへ戻す（未許可・却下）。
    Reject(String),
    /// 承認待ち中にキャンセルされた（run を停止する）。
    Cancel,
}

/// ツール実行前の承認ゲート（Task 5.6）。
///
/// 安全ツール（`requires_confirmation()==false`）と事前許可済みは即 `Proceed`。破壊系は `approver`
/// があれば承認要求を発火して決定を待ち（承認→Proceed／却下→Reject／キャンセル→Cancel）、
/// approver が無ければ「確認が必要」を観測へ戻す（Chat プロファイル互換）。
pub(crate) async fn authorize(
    tool_map: &HashMap<&str, &Arc<dyn Tool>>,
    call: &PendingCall,
    opts: &AgentOptions,
    approver: Option<&dyn Approver>,
    sink: &mut dyn EventSink,
) -> Result<Authz, AgentError> {
    // 承認ゲートに掛かるか（ツール属性）と、現在ポリシで事前許可されているかを分けて見る。
    if !is_gated(tool_map, call, opts) {
        return Ok(Authz::Proceed);
    }
    // 実行中モードトグル（#350）: approver が現在ポリシを返すなら、run 開始時のスナップショット
    // （opts.approval）ではなくそれで判定する（各呼び出し直前に問い直す＝緩和も厳格化も即時反映）。
    let refreshed = match approver {
        Some(a) => a.current_policy().await,
        None => None,
    };
    let policy = refreshed.as_ref().unwrap_or(&opts.approval);
    if policy.is_pre_authorized(&call.name) {
        return Ok(Authz::Proceed);
    }
    let Some(approver) = approver else {
        return Ok(Authz::Reject(format!(
            "tool '{}' requires explicit confirmation and was not executed",
            call.name
        )));
    };

    sink.emit(AgentEvent::ApprovalRequested {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        reason: "破壊的/権限/高コストな操作のため承認が必要です".to_string(),
    })
    .await?;
    let decision = approver.decide(&call.id, &call.name, &call.input).await;
    sink.emit(AgentEvent::ApprovalResolved {
        tool_call_id: call.id.clone(),
        approved: decision == ApprovalDecision::Approved,
    })
    .await?;
    Ok(match decision {
        ApprovalDecision::Approved => Authz::Proceed,
        ApprovalDecision::Rejected => Authz::Reject(format!(
            "操作 '{}' はユーザーに却下されました（実行していません）。",
            call.name
        )),
        ApprovalDecision::Cancelled => Authz::Cancel,
    })
}

/// 承認の前の検査（[`Tool::prepare`]）を通す。
///
/// 通れば承認と実行に使う呼び出しを返す（確定した入力があれば差し替える）。落ちたら `Err` に
/// モデルへ返す観測を入れる。未知のツールは素通しし、[`execute_tool`] が unknown にする。
pub(crate) async fn prepare(
    tool_map: &HashMap<&str, &Arc<dyn Tool>>,
    ctx: &AuthContext,
    call: &PendingCall,
    trace_id: Option<&str>,
) -> Result<PendingCall, ToolOutcome> {
    let Some(tool) = tool_map.get(call.name.as_str()) else {
        return Ok(call.clone());
    };
    let leave_span = |kind: &'static str| {
        // 検査で止めた呼び出しは [`execute_tool`] を通らないので、同じ形の span をここで 1 つ残す。
        let _ = tracing::info_span!(
            "gen_ai.execute_tool",
            "otel.name" = format!("execute_tool {}", tool.name()),
            "gen_ai.operation.name" = "execute_tool",
            "gen_ai.tool.name" = tool.name(),
            "gen_ai.tool.call.id" = call.id.as_str(),
            "otel.status_code" = "ERROR",
            "error.type" = kind,
        )
        .entered();
    };
    match tool.prepare(ctx, &call.input, trace_id).await {
        Ok(Prepared::AsIs) => Ok(call.clone()),
        Ok(Prepared::Ready(input)) => Ok(PendingCall {
            input,
            ..call.clone()
        }),
        Ok(Prepared::Refused(outcome)) => {
            leave_span("tool_error");
            Err(*outcome)
        }
        Err(e) => {
            leave_span("tool_failed");
            Err(ToolOutcome::error(format!(
                "tool '{}' failed: {e}",
                call.name
            )))
        }
    }
}

/// この呼び出しが**承認ゲートの対象か**（ツール属性だけで決まる・await 不要・#349）。
///
/// 未知ツールは `execute_tool` 側で unknown エラーにするため素通し。
/// egress（ネットワーク）ツールは `requires_confirmation=false` だが、**自律版では承認ゲート対象**
/// にする（Task 5.6「egress は承認ゲート」）。Chat 版は従来どおり素通し（承認者が無いため）。
///
/// **事前許可（ApprovalPolicy）は見ない。** ポリシは実行中に変わり得る（#350 のモードトグル）ため、
/// 並列化の可否をポリシで決めると「判定時は許可・実行時は要承認」のすり抜けが生まれる。
/// 並列に回してよいのは「**どのポリシでもゲートに掛からない**」呼び出しだけに限る。
pub(crate) fn is_gated(
    tool_map: &HashMap<&str, &Arc<dyn Tool>>,
    call: &PendingCall,
    opts: &AgentOptions,
) -> bool {
    let is_egress = matches!(
        crate::vocab::ToolName::parse(&call.name),
        Some(
            crate::vocab::ToolName::WebFetch
                | crate::vocab::ToolName::WebSearch
                // 取得は web_fetch と同じ egress（docs/agent/web-translate.md §5）。
                | crate::vocab::ToolName::WebTranslate
                // 公開 Web を開く（docs/agent/browser.md §6.1）。範囲外の操作はツールが拒否する。
                | crate::vocab::ToolName::Browser
        )
    );
    tool_map
        .get(call.name.as_str())
        .is_some_and(|t| t.requires_confirmation())
        || (opts.profile.is_autonomous() && is_egress)
}

/// 1 ツール呼び出しを実行する（未知は観測エラーへ・確認は [`authorize`] 済み前提）。
///
/// 全ツール呼び出しの単一の実行点なので（検査で止めた呼び出しだけは [`prepare`] が残す）、ここで GenAI semconv の `execute_tool` span を付ける
/// （各ツール実装には付けない）。属性はツール名・呼び出し ID・結果の成否だけで、**入力・出力の
/// 本文は載せない**。ツール名は登録済みのツールと照合できたときだけ載せる（モデルが返した
/// 未知の名前をそのまま外へ出さない）。
pub(crate) async fn execute_tool(
    tool_map: &HashMap<&str, &Arc<dyn Tool>>,
    ctx: &AuthContext,
    call: &PendingCall,
    trace_id: Option<&str>,
) -> ToolOutcome {
    let span = tracing::info_span!(
        "gen_ai.execute_tool",
        "otel.name" = "execute_tool",
        "gen_ai.operation.name" = "execute_tool",
        "gen_ai.tool.name" = tracing::field::Empty,
        "gen_ai.tool.call.id" = call.id.as_str(),
        "otel.status_code" = tracing::field::Empty,
        "error.type" = tracing::field::Empty,
    );
    let Some(tool) = tool_map.get(call.name.as_str()) else {
        span.record("otel.status_code", "ERROR");
        span.record("error.type", "unknown_tool");
        // 使えるツールを並べる（小さいモデルは名前を言い換えがち。正しい名前で呼び直せるように）。
        let mut names: Vec<&str> = tool_map.keys().copied().collect();
        names.sort_unstable();
        return ToolOutcome::error(format!(
            "unknown tool: {}. 使えるツール: {}",
            call.name,
            names.join(", ")
        ));
    };
    span.record("otel.name", format!("execute_tool {}", tool.name()));
    span.record("gen_ai.tool.name", tool.name());
    let res = tool
        .call(ctx, call.input.clone(), trace_id)
        .instrument(span.clone())
        .await;
    // 例外での失敗は `tool_failed`、ツールが失敗を結果として返した（観測エラー）ものは `tool_error`。
    let (outcome, error_type) = match res {
        Ok(o) => {
            let kind = o.is_error.then_some("tool_error");
            (o, kind)
        }
        Err(e) => (
            ToolOutcome::error(format!("tool '{}' failed: {e}", call.name)),
            Some("tool_failed"),
        ),
    };
    if let Some(kind) = error_type {
        span.record("otel.status_code", "ERROR");
        span.record("error.type", kind);
    }
    outcome
}

/// 下書きペイロードへ AI 指定の保存先を足す（無ければそのまま・#942）。
fn with_parent(mut draft: serde_json::Value, parent_id: Option<&str>) -> serde_json::Value {
    if let (Some(id), Some(obj)) = (parent_id, draft.as_object_mut()) {
        obj.insert(
            "parent_id".into(),
            serde_json::Value::String(id.to_string()),
        );
    }
    draft
}

/// ツール結果イベント（結果・引用・成果物）を外部化する。
pub(crate) async fn emit_tool_events(
    sink: &mut dyn EventSink,
    call: &PendingCall,
    outcome: &ToolOutcome,
) -> Result<(), AgentError> {
    sink.emit(AgentEvent::ToolResult {
        tool_call_id: call.id.clone(),
        ok: !outcome.is_error,
        content: outcome.content.clone(),
    })
    .await?;
    if let Some((report_id, rev)) = &outcome.bug_report_draft {
        sink.emit(AgentEvent::BugReportDraft {
            report_id: report_id.clone(),
            rev: *rev,
        })
        .await?;
    }
    if let Some(receipt) = &outcome.help_search_receipt {
        sink.emit(AgentEvent::HelpSearchReceipt {
            tool_call_id: call.id.clone(),
            receipt: receipt.clone(),
        })
        .await?;
    }
    for cite in &outcome.help_citations {
        sink.emit(AgentEvent::HelpCitation(cite.clone())).await?;
    }
    for cite in &outcome.citations {
        sink.emit(AgentEvent::Citation(cite.clone())).await?;
    }
    for artifact in &outcome.artifacts {
        sink.emit(AgentEvent::Artifact {
            tool_call_id: call.id.clone(),
            artifact: artifact.clone(),
        })
        .await?;
    }
    for workflow in &outcome.workflow_refs {
        sink.emit(AgentEvent::WorkflowRef {
            workflow: workflow.clone(),
        })
        .await?;
    }
    for note in &outcome.note_refs {
        sink.emit(AgentEvent::NoteRef { note: note.clone() })
            .await?;
    }
    for draft in &outcome.note_drafts {
        sink.emit(AgentEvent::NoteDraft {
            draft: draft.clone(),
        })
        .await?;
    }
    for translation in &outcome.translations {
        sink.emit(AgentEvent::Translation {
            translation: translation.clone(),
        })
        .await?;
    }
    for draft in &outcome.slide_drafts {
        sink.emit(AgentEvent::SlideDraft {
            draft: with_parent(
                serde_json::json!({ "name": draft.name, "content": draft.content }),
                draft.parent_id.as_deref(),
            ),
        })
        .await?;
    }
    for draft in &outcome.csv_drafts {
        sink.emit(AgentEvent::CsvDraft {
            draft: with_parent(
                serde_json::json!({ "name": draft.name, "csv": draft.csv }),
                draft.parent_id.as_deref(),
            ),
        })
        .await?;
    }
    for draft in &outcome.skill_drafts {
        sink.emit(AgentEvent::SkillDraft {
            draft: draft.clone(),
        })
        .await?;
    }
    for document in &outcome.document_refs {
        sink.emit(AgentEvent::DocumentRef {
            document: document.clone(),
        })
        .await?;
    }
    for item in &outcome.builder_refs {
        sink.emit(AgentEvent::BuilderRef { item: item.clone() })
            .await?;
    }
    for skill in &outcome.skill_invocations {
        sink.emit(AgentEvent::SkillInvoked {
            skill: skill.clone(),
        })
        .await?;
    }
    // サブエージェント委譲の記録（#391）。監査・再現性のため run イベントへ残す
    // （SkillInvoked と同じく message.content へは projection しない）。
    // **`tool_call_id` はここで足す**: ツール自身は自分の呼び出し id を知らないが、UI は
    // どの委譲行の詳細かを一意に決めたい（名前での FIFO 突き合わせにしない）。
    for subagent in &outcome.subagent_runs {
        let mut subagent = subagent.clone();
        if let Some(obj) = subagent.as_object_mut() {
            obj.insert(
                "tool_call_id".to_string(),
                serde_json::Value::String(call.id.clone()),
            );
        }
        sink.emit(AgentEvent::SubagentRun { subagent }).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../llm-gateway/src/telemetry/capture.rs"]
mod capture;

#[cfg(test)]
mod tests {
    use super::{emit_tool_events, with_parent, PendingCall};
    use crate::event::{AgentError, AgentEvent, EventSink};
    use crate::tool::ToolOutcome;

    /// 届いたイベントを並べて持つだけのシンク。
    #[derive(Default)]
    struct Recorder(Vec<AgentEvent>);

    #[async_trait::async_trait]
    impl EventSink for Recorder {
        async fn emit(&mut self, event: AgentEvent) -> Result<(), AgentError> {
            self.0.push(event);
            Ok(())
        }
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    /// builder_refs は中身を変えずに、結果の後へ 1 件ずつ BuilderRef として流れる（D-204）。
    /// ドライブの文書の参照（document_refs）とは混ざらない。
    #[tokio::test]
    async fn builder_refs_become_builder_ref_events() {
        let call = PendingCall {
            id: "call-1".into(),
            name: "emit_workflow".into(),
            input: serde_json::json!({}),
        };
        let mut outcome = ToolOutcome::ok("作りました");
        let table =
            serde_json::json!({ "kind": "data_table", "id": "t-1", "name": "顧客", "version": 1 });
        let view =
            serde_json::json!({ "kind": "data_view", "id": "v-1", "name": "今月", "version": 3 });
        outcome.builder_refs = vec![table.clone(), view.clone()];
        let mut sink = Recorder::default();
        emit_tool_events(&mut sink, &call, &outcome).await.unwrap();
        assert!(matches!(
            &sink.0[0],
            AgentEvent::ToolResult { ok: true, .. }
        ));
        let refs: Vec<&serde_json::Value> = sink
            .0
            .iter()
            .filter_map(|e| match e {
                AgentEvent::BuilderRef { item } => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(refs, [&table, &view]);
        assert!(!sink
            .0
            .iter()
            .any(|e| matches!(e, AgentEvent::DocumentRef { .. })));
    }

    /// 保存先は指定があるときだけ下書きペイロードへ足す（無ければ形を変えない・#942）。
    #[test]
    fn with_parent_adds_only_when_present() {
        let base = serde_json::json!({ "name": "売上", "csv": "a\n1\n" });
        assert_eq!(with_parent(base.clone(), None), base);
        let out = with_parent(base, Some("root"));
        assert_eq!(out["parent_id"], "root");
        assert_eq!(out["name"], "売上");
    }

    mod spans {
        use std::collections::HashMap;
        use std::sync::Arc;

        use super::super::capture::Captured;
        use super::super::execute_tool;
        use crate::agent::PendingCall;
        use crate::tool::{Tool, ToolError, ToolOutcome};
        use authz::AuthContext;

        struct Echo {
            mode: &'static str,
        }

        #[async_trait::async_trait]
        impl Tool for Echo {
            fn name(&self) -> &str {
                "doc_search"
            }
            fn description(&self) -> &str {
                "d"
            }
            fn input_schema(&self) -> serde_json::Value {
                serde_json::json!({})
            }
            async fn call(
                &self,
                _ctx: &AuthContext,
                _input: serde_json::Value,
                _trace_id: Option<&str>,
            ) -> Result<ToolOutcome, ToolError> {
                tracing::info!("inside tool");
                match self.mode {
                    "ok" => Ok(ToolOutcome::ok("社外秘の結果")),
                    "observed" => Ok(ToolOutcome::error("社外秘の失敗")),
                    _ => Err(ToolError::Unavailable("社外秘の障害".into())),
                }
            }
        }

        fn ctx() -> AuthContext {
            AuthContext::new(
                authz::Principal {
                    kind: authz::PrincipalKind::User,
                    id: "u".into(),
                    email: None,
                    groups: vec![],
                    roles: vec![],
                    tenant_id: Some("t".into()),
                },
                "acme".into(),
                authz::TenantId::parse("t").unwrap(),
            )
        }

        async fn run(mode: &'static str, name: &str) -> Captured {
            let cap = Captured::default();
            let _g = cap.guard();
            let tool: Arc<dyn Tool> = Arc::new(Echo { mode });
            let mut map: HashMap<&str, &Arc<dyn Tool>> = HashMap::new();
            map.insert("doc_search", &tool);
            let call = PendingCall {
                id: "call_1".into(),
                name: name.into(),
                input: serde_json::json!({ "query": "社外秘の検索語" }),
            };
            let parent = tracing::info_span!("agent.step");
            let _p = parent.enter();
            let _ = execute_tool(&map, &ctx(), &call, None).await;
            drop(_p);
            cap
        }

        #[tokio::test]
        async fn tool_call_gets_execute_tool_span_without_content() {
            let cap = run("ok", "doc_search").await;
            let s = cap.span("gen_ai.execute_tool");
            assert!(s.closed);
            assert_eq!(s.parent.as_deref(), Some("agent.step"));
            assert_eq!(s.field("otel.name"), "execute_tool doc_search");
            assert_eq!(s.field("gen_ai.operation.name"), "execute_tool");
            assert_eq!(s.field("gen_ai.tool.name"), "doc_search");
            assert_eq!(s.field("gen_ai.tool.call.id"), "call_1");
            assert!(!s.fields.contains_key("otel.status_code"));
            // ツールの中の処理（RAG 検索など）はこの span の子になる。
            assert_eq!(s.events, vec!["inside tool".to_string()]);
            assert!(!cap.all_values().iter().any(|v| v.contains("社外秘")));
        }

        #[tokio::test]
        async fn observed_error_and_failure_are_distinguished() {
            let s = run("observed", "doc_search")
                .await
                .span("gen_ai.execute_tool");
            assert_eq!(s.field("otel.status_code"), "ERROR");
            assert_eq!(s.field("error.type"), "tool_error");
            let cap = run("fail", "doc_search").await;
            let s = cap.span("gen_ai.execute_tool");
            assert_eq!(s.field("error.type"), "tool_failed");
            assert!(!cap.all_values().iter().any(|v| v.contains("社外秘")));
        }

        #[tokio::test]
        async fn unknown_tool_name_is_not_recorded() {
            let cap = run("ok", "モデルが作った名前").await;
            let s = cap.span("gen_ai.execute_tool");
            assert_eq!(s.field("error.type"), "unknown_tool");
            assert_eq!(s.field("otel.name"), "execute_tool");
            assert!(!s.fields.contains_key("gen_ai.tool.name"));
            assert!(!cap
                .all_values()
                .iter()
                .any(|v| v.contains("モデルが作った")));
        }
    }
}
