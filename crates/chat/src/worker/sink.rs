//! `WorkerSink` — agent-core / 古典生成のイベントを永続化＋projection する [`EventSink`]。
//!
//! 各イベントを `generation_event` へ append（真実のソース・fencing 一致時のみ）＋Redis publish し、
//! 同時に `message.content` の projection（[`ContentBlock`] 列）を組み立てる。ツールや思考、
//! 引用は content block として順序保存し、確定時に message へ書き戻す。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agent_core::{AgentError, AgentEvent, Checkpoint, EventSink};
use uuid::Uuid;

use super::stream_map::to_stream_kind;
use crate::model::{ContentBlock, StreamEventKind};
use crate::store::{ChatStore, SnapshotBuilder};

/// durable 保存するチェックポイントの封筒（#351）。
///
/// agent-core の [`Checkpoint`]（ステップ境界の状態）に、**その境界までに追記済みの
/// `generation_event` の最大 seq** を添える。resume 時の projection 再構築（seed）はこの seq
/// までに限定する — 中断ステップの途中イベント（部分テキスト・実行済みツール呼出）は
/// チェックポイントに含まれず当該ステップごと再生成されるため、seed に混ぜると二重になる。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct CheckpointEnvelope {
    /// projection seed の上限 seq（この境界までのイベントだけが確定済み）。
    pub(crate) event_seq: i64,
    pub(crate) checkpoint: Checkpoint,
}

/// 生成イベントの受け口（1 run 分）。
pub(crate) struct WorkerSink {
    store: ChatStore,
    /// run のテナント（イベントログの読み戻しを tenant でも絞る・#815）。
    tenant_id: String,
    run_id: Uuid,
    fencing_token: i64,
    cancel: Arc<AtomicBool>,
    /// message.content の projection（イベント順に組み立て）。
    content: Vec<ContentBlock>,
    /// リース喪失（fencing 不一致）を検知したか。
    lost_lease: bool,
    /// ステップ境界のチェックポイントを durable run 行へ永続化するか（#351）。
    ///
    /// 自律 run と再開した run は最初から。通常の会話は、作成系の道具（[`super::builder_tools::CHECKPOINT_ON`]）の
    /// 呼び出しを受けた時点で立てる（R1）。立てたら run の終わりまで下ろさない。
    persist_checkpoints: bool,
    help: Option<(Arc<shiki_bug_report::BugReportService>, authz::AuthContext)>,
    /// この sink が追記した最新の `generation_event` seq（チェックポイント封筒の境界）。
    last_seq: i64,
    /// 回答の文脈の控え（渡したチャンクの ID・版・順序・検索の回）。projection と同じ写像で組む。
    snapshot: SnapshotBuilder,
    /// この回答の社内文書検索の記録器（取りこぼし信号・#40）。doc_search ツールと古典の事前検索が足す。
    retrieval: Arc<agent_core::RetrievalRecorder>,
    /// takeover / 承認後の再開で、イベントログから続きを組み直したか。再開前の検索は記録器に
    /// 無いので、取りこぼし信号は残さない（誤った判定を残さない）。
    resumed: bool,
}

impl WorkerSink {
    pub(crate) fn new(
        store: ChatStore,
        tenant_id: &str,
        run_id: Uuid,
        fencing_token: i64,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        WorkerSink {
            store,
            tenant_id: tenant_id.to_string(),
            run_id,
            fencing_token,
            cancel,
            content: Vec::new(),
            lost_lease: false,
            persist_checkpoints: false,
            help: None,
            last_seq: 0,
            snapshot: SnapshotBuilder::default(),
            retrieval: agent_core::RetrievalRecorder::shared(),
            resumed: false,
        }
    }

    pub(crate) fn with_help(
        mut self,
        help: Option<Arc<shiki_bug_report::BugReportService>>,
        ctx: &authz::AuthContext,
    ) -> Self {
        self.help = help.map(|service| (service, ctx.clone()));
        self
    }
    /// チェックポイント永続化を最初から有効化する（自律 run・再開した run・#351）。
    #[must_use]
    pub(crate) fn with_checkpoints(mut self, enabled: bool) -> Self {
        self.persist_checkpoints = enabled;
        self
    }

    /// projection として確定した content を取り出す。
    pub(crate) fn content(&self) -> &[ContentBlock] {
        &self.content
    }

    /// 回答の文脈の控え（確定時に保存する）。
    pub(crate) fn snapshot(&self) -> &SnapshotBuilder {
        &self.snapshot
    }

    /// この回答の検索の記録器（ツール・古典注入へ渡す）。
    pub(crate) fn retrieval(&self) -> &Arc<agent_core::RetrievalRecorder> {
        &self.retrieval
    }

    /// 再開した run か（再開前の検索が記録器に無い）。
    pub(crate) fn resumed(&self) -> bool {
        self.resumed
    }

    /// 剪定で畳まれたツール結果（呼び出し ID）を控えに反映する（run の最終履歴から）。
    pub(crate) fn mark_folded_in(&mut self, messages: &[llm_gateway::Message]) {
        self.snapshot
            .mark_folded(&agent_core::context::folded_tool_results(messages));
    }

    /// リースを失ったか（ゾンビ化）。
    pub(crate) fn lost_lease(&self) -> bool {
        self.lost_lease
    }

    /// チェックポイント再開の前に、既存イベントログから content projection を再構築する（#351）。
    ///
    /// takeover した run はチェックポイント（ステップ境界）から**続きだけ**を生成するため、
    /// これ無しでは finalize の projection が takeover 前のテキスト/ツール結果を失う。
    /// `up_to_seq`＝チェックポイント境界までに限定する（中断ステップの途中イベントは当該ステップ
    /// ごと再生成されるため、混ぜると二重になる）。写像はライブ経路と同一の [`Self::accumulate`]。
    pub(crate) async fn seed_from_log(&mut self, up_to_seq: i64) -> Result<(), crate::ChatError> {
        self.resumed = true;
        for ev in self
            .store
            .replay_events(&self.tenant_id, self.run_id, 0)
            .await?
        {
            if ev.seq > up_to_seq {
                break; // replay は seq 昇順
            }
            self.accumulate(&ev.event);
        }
        // 境界 seq を引き継ぐ: 新規 append が 0 件のまま次の checkpoint 保存に至っても
        // event_seq が 0 に退行しない（seed 上限の後退防止・#351）。
        self.last_seq = self.last_seq.max(up_to_seq);
        Ok(())
    }

    /// SSE イベントを content projection へ畳み込む（テキスト/思考は連続分を結合）。
    ///
    /// ライブ生成（emit）と replay 再構築（seed_from_log）が同じ写像を通る（二重実装しない）。
    /// projection しない種別（plan/予算/承認/office ライブ編集/status 等）はここで落とす
    /// （進捗はライブ SSE 側・履歴再生で二重 paste しない・#328）。
    fn accumulate(&mut self, kind: &StreamEventKind) {
        // 回答の文脈の控えも同じ写像で組む（ライブ生成と takeover の再構築で同じ）。
        self.snapshot.observe(kind);
        match kind {
            StreamEventKind::Token { text } => match self.content.last_mut() {
                Some(ContentBlock::Text { text: acc }) => acc.push_str(text),
                _ => self.content.push(ContentBlock::Text { text: text.clone() }),
            },
            StreamEventKind::Thinking { text } => match self.content.last_mut() {
                Some(ContentBlock::Thinking { text: acc }) => acc.push_str(text),
                _ => self
                    .content
                    .push(ContentBlock::Thinking { text: text.clone() }),
            },
            StreamEventKind::ToolCall {
                id,
                name,
                input,
                step,
                ..
            } => {
                self.content.push(ContentBlock::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    step: *step,
                });
            }
            StreamEventKind::ToolResult {
                tool_call_id,
                content,
                ok,
            } => {
                self.content.push(ContentBlock::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    content: content.clone(),
                    ok: *ok,
                });
            }
            StreamEventKind::HelpCaseRef { case_id } => {
                self.content.push(ContentBlock::HelpCaseRef {
                    case_id: case_id.clone(),
                });
            }
            StreamEventKind::BugReportDraft { report_id, rev } => {
                self.content.push(ContentBlock::BugReportDraft {
                    report_id: report_id.clone(),
                    rev: *rev,
                });
            }
            StreamEventKind::FeatureRequestDraft { report_id } => {
                let block = ContentBlock::FeatureRequestDraft {
                    report_id: report_id.clone(),
                };
                // 1 回の回答に出すフォームは 1 つ（再開した run の呼び直しで同じ下書きが届く）。
                if !self.content.contains(&block) {
                    self.content.push(block);
                }
            }
            StreamEventKind::HelpCitation(c) => {
                self.content.push(ContentBlock::HelpCitation(c.clone()));
            }
            StreamEventKind::Citation(c) => {
                self.content.push(ContentBlock::Citation(c.clone()));
            }
            // code_interpreter の保存済み成果物（Task 4.11）。
            StreamEventKind::FileRef { node_id, name } => {
                self.content.push(ContentBlock::FileRef {
                    node_id: node_id.clone(),
                    name: name.clone(),
                });
            }
            // 保存パイプライン通過済みの参照のみが emit_workflow から届く（Task 10.13）。
            StreamEventKind::WorkflowRef { workflow } => {
                self.content.push(ContentBlock::WorkflowRef {
                    workflow: workflow.clone(),
                });
            }
            // StorageService へ作成済みのノート参照のみが save_note から届く（Task 11P.5）。
            StreamEventKind::NoteRef { note } => {
                self.content
                    .push(ContentBlock::NoteRef { note: note.clone() });
            }
            // 未保存の下書き（ノート/スライド/CSV/Word・下書き確定型）。履歴からも下書きへ
            // 辿れるよう content block に残す（開き直しの seed・確定は UI 保存・#282/#332）。
            StreamEventKind::NoteDraft { draft } => {
                self.content.push(ContentBlock::NoteDraft {
                    draft: draft.clone(),
                });
            }
            // ページの訳文（web_translate）。表示と開き直しのために content に残す。
            // 履歴の組み立て（history.rs）では本文を戻さず 1 行の要約にする。
            StreamEventKind::Translation { translation } => {
                self.content.push(ContentBlock::Translation {
                    translation: translation.clone(),
                });
            }
            StreamEventKind::SlideDraft { draft } => {
                self.content.push(ContentBlock::SlideDraft {
                    draft: draft.clone(),
                });
            }
            StreamEventKind::CsvDraft { draft } => {
                self.content.push(ContentBlock::CsvDraft {
                    draft: draft.clone(),
                });
            }
            StreamEventKind::SkillDraft { draft } => {
                self.content.push(ContentBlock::SkillDraft {
                    draft: draft.clone(),
                });
            }
            // AI が作成/編集した文書への参照（#381）。成果物への導線として履歴に残す。
            StreamEventKind::DocumentRef { document } => {
                self.content.push(ContentBlock::DocumentRef {
                    document: document.clone(),
                });
            }
            // 作ったテーブル・ビュー・アプリ・ワークフローへの参照（D-204）。カードと次のターンの文脈に残す。
            StreamEventKind::BuilderRef { item } => {
                self.content
                    .push(ContentBlock::BuilderRef { item: item.clone() });
            }
            // レガシー（#381 で廃止）。新規発火は無いが replay 経路の網羅性のため残す。
            StreamEventKind::DocumentDraft { draft } => {
                self.content.push(ContentBlock::DocumentDraft {
                    draft: draft.clone(),
                });
            }
            // 進捗/端末イベントは projection しない。skill 発動記録は instructions が
            // tool_result block として既に履歴に残るため（#344・完全な列は generation_event
            // 側が監査・再現性を担う）除外する。
            // （旧 office_live_edit の SSE 注入イベントは #352 で廃止＝この列から消えた）
            StreamEventKind::SkillInvoked { .. }
            | StreamEventKind::SubagentRun { .. }
            | StreamEventKind::Plan { .. }
            | StreamEventKind::BudgetWarning { .. }
            | StreamEventKind::ApprovalRequested { .. }
            | StreamEventKind::ApprovalResolved { .. }
            | StreamEventKind::FailureRecovery { .. }
            | StreamEventKind::ContextUsage { .. }
            | StreamEventKind::ThreadTitle { .. }
            | StreamEventKind::Status { .. }
            | StreamEventKind::Error { .. }
            | StreamEventKind::Done { .. } => {}
        }
    }
}

/// 入力が報告・要望の本文になる道具か。本文は本人だけが読む下書きにだけ残し、記録・配信には載せない。
fn drafts_report(name: &str) -> bool {
    name == agent_core::ToolName::BugReportDraft.as_str()
        || name == agent_core::ToolName::FeatureRequestDraft.as_str()
}

/// チェックポイントの会話履歴から、報告・要望の本文（道具の入力）を落とす。
fn redact_report_inputs(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_report_inputs),
        serde_json::Value::Object(map) => {
            let report = map
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(drafts_report);
            if report {
                if let Some(input) = map.get_mut("input") {
                    *input = serde_json::json!({});
                }
            }
            map.values_mut().for_each(redact_report_inputs);
        }
        _ => {}
    }
}

#[async_trait::async_trait]
impl EventSink for WorkerSink {
    async fn emit(&mut self, event: AgentEvent) -> Result<(), AgentError> {
        let event = if let AgentEvent::HelpSearchReceipt {
            tool_call_id,
            receipt,
        } = event
        {
            let Some((service, ctx)) = &self.help else {
                return Ok(());
            };
            let result = service
                .record_help_receipt(
                    ctx,
                    &shiki_bug_report::HelpRun {
                        run_id: self.run_id,
                        fencing: self.fencing_token,
                    },
                    &tool_call_id,
                    shiki_bug_report::HelpReceipt {
                        hit_count: receipt.hit_count,
                        corpus_versions: receipt.corpus_versions,
                        chunk_ids: receipt.chunk_ids,
                    },
                )
                .await;
            // 証拠保存失敗時はカードを出さない。検索回答自体は失わない。
            let Ok(id) = result else {
                return Ok(());
            };
            AgentEvent::HelpCaseRef {
                case_id: id.to_string(),
            }
        } else {
            event
        };

        // 承認要求は、SSE で利用者に見せる前に承認待ちのツール呼び出しを run へ永続化する（承認 API が
        // 照合する・画面の再読込後も引ける・検証 C-P1-3）。
        let event = match event {
            AgentEvent::ToolCall { id, name, step, .. } if drafts_report(&name) => {
                AgentEvent::ToolCall {
                    id,
                    name,
                    step,
                    input: serde_json::json!({}),
                }
            }
            other => other,
        };
        if let AgentEvent::ApprovalRequested {
            tool_call_id, name, ..
        } = &event
        {
            match self
                .store
                .set_pending_approval(self.run_id, self.fencing_token, tool_call_id, name)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    self.lost_lease = true;
                    return Err(AgentError::Sink("lease lost (fencing mismatch)".into()));
                }
                Err(e) => return Err(AgentError::Sink(e.to_string())),
            }
        }
        let kind = to_stream_kind(&event);
        match self
            .store
            .append_stream_event(self.run_id, self.fencing_token, &kind)
            .await
        {
            Ok(Some(seq)) => self.last_seq = seq,
            Ok(None) => {
                // fencing 不一致＝リース喪失（別ワーカーが takeover）。ゾンビ書込を止める。
                self.lost_lease = true;
                return Err(AgentError::Sink("lease lost (fencing mismatch)".into()));
            }
            Err(e) => return Err(AgentError::Sink(e.to_string())),
        }
        self.accumulate(&kind);
        // 作成系の道具の呼び出しを受けたら、このステップの終わりからチェックポイントを保存する（R1）。
        // 429 などで run を頭からやり直すと、作成や試運転が二重に走るため。
        if let AgentEvent::ToolCall { name, .. } = &event {
            if !self.persist_checkpoints && super::builder_tools::starts_checkpoints(name) {
                tracing::info!(run_id = %self.run_id, tool = %name,
                    "作成系の道具を呼んだので、ステップ境界のチェックポイントの保存を始める");
                self.persist_checkpoints = true;
            }
        }
        Ok(())
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// ステップ境界のチェックポイントを durable run 行へ保存する（保存を有効にした run だけ・#351）。
    ///
    /// fencing 不一致はリース喪失としてループを止める（ゾンビ書込防止）。一時的な DB エラーは
    /// warn のみで続行する（best-effort: 次の境界で再保存され、resume は一つ前の境界へ戻るだけ。
    /// 副作用の収束は版管理と冪等キーが担う）。
    async fn save_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<(), AgentError> {
        if !self.persist_checkpoints {
            return Ok(());
        }
        // 封筒に「この境界までの event seq」を添える（resume 時の projection seed の上限・#351）。
        let mut value = serde_json::json!({
            "event_seq": self.last_seq,
            "checkpoint": checkpoint,
        });
        redact_report_inputs(&mut value);
        match self
            .store
            .save_checkpoint(self.run_id, self.fencing_token, &value)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.lost_lease = true;
                Err(AgentError::Sink("lease lost (fencing mismatch)".into()))
            }
            Err(e) => {
                tracing::warn!(run_id = %self.run_id, error = %e, "checkpoint 保存に失敗（次の境界で再試行）");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 道具が組んだ参照カード（D-204）は SSE の builder_ref になり、そのまま content の builder_ref ブロックに残る。
    #[tokio::test]
    async fn builder_ref_event_maps_to_sse_and_projection() {
        let item = crate::builder_obs::BuilderRef::new(
            crate::builder_obs::BuilderKind::DataTable,
            Uuid::new_v4(),
            "顧客",
            1,
        )
        .to_value();
        let kind = to_stream_kind(&AgentEvent::BuilderRef { item: item.clone() });
        assert_eq!(kind.tag(), "builder_ref");
        // DB に触れない sink（projection だけを見る）。
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://shiki@127.0.0.1:1/none")
            .unwrap();
        let store = ChatStore::connect(pool, Arc::new(NoAuthz), None)
            .await
            .unwrap();
        let mut sink = WorkerSink::new(store, "t", Uuid::new_v4(), 1, Arc::default());
        sink.accumulate(&kind);
        assert_eq!(sink.content(), [ContentBlock::BuilderRef { item }]);
    }

    /// 問われない認可（projection のテストは認可を呼ばない）。
    struct NoAuthz;

    #[async_trait::async_trait]
    impl authz::AuthzClient for NoAuthz {
        async fn check(
            &self,
            _: &authz::Subject,
            _: authz::Relation,
            _: &authz::FgaObject,
            _: authz::Consistency,
        ) -> Result<bool, authz::AuthzError> {
            Ok(false)
        }
        async fn write_tuple(
            &self,
            _: &authz::Subject,
            _: authz::Relation,
            _: &authz::FgaObject,
        ) -> Result<bool, authz::AuthzError> {
            Ok(false)
        }
        async fn delete_tuple(
            &self,
            _: &authz::Subject,
            _: authz::Relation,
            _: &authz::FgaObject,
        ) -> Result<bool, authz::AuthzError> {
            Ok(false)
        }
        async fn read_tuples(
            &self,
            _: &authz::FgaObject,
            _: Option<authz::Relation>,
        ) -> Result<Vec<authz::ReadTupleKey>, authz::AuthzError> {
            Ok(vec![])
        }
        async fn list_objects(
            &self,
            _: &authz::Subject,
            _: authz::Relation,
            _: authz::ObjectType,
        ) -> Result<Vec<String>, authz::AuthzError> {
            Ok(vec![])
        }
        async fn delete_object_tuples(
            &self,
            _: &authz::FgaObject,
        ) -> Result<u32, authz::AuthzError> {
            Ok(0)
        }
        async fn read_subject_objects(
            &self,
            _: &authz::Subject,
            _: authz::ObjectType,
        ) -> Result<Vec<String>, authz::AuthzError> {
            Ok(vec![])
        }
    }

    #[test]
    fn checkpoints_drop_report_inputs_but_keep_other_tools() {
        let block = |name: &str| llm_gateway::Block::ToolUse {
            id: "c1".into(),
            name: name.into(),
            input: serde_json::json!({"title": "本文"}),
        };
        for (name, kept) in [
            ("feature_request_draft", false),
            ("bug_report_draft", false),
            ("emit_workflow", true),
        ] {
            let mut value = serde_json::json!({"checkpoint": {"messages": [
                {"role": "assistant", "content": [serde_json::to_value(block(name)).unwrap()]}
            ]}});
            redact_report_inputs(&mut value);
            assert_eq!(value.to_string().contains("本文"), kept, "{name}");
        }
    }

    #[test]
    fn agent_events_build_the_context_snapshot() {
        // ループが流す順（呼び出し → 結果 → 引用）を、SSE への写像（to_stream_kind）経由で控えへ。
        let cite = |chunk: &str| agent_core::Citation {
            cite_id: 0,
            node_id: format!("file-{chunk}"),
            chunk_id: chunk.into(),
            snippet: "本文".into(),
            page: None,
            heading_path: Vec::new(),
            score: 1.0,
            version: Some(7),
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            web: None,
        };
        let call = |id: &str, name: &str| AgentEvent::ToolCall {
            id: id.into(),
            name: name.into(),
            input: serde_json::json!({}),
            step: 0,
        };
        let result = |id: &str| AgentEvent::ToolResult {
            tool_call_id: id.into(),
            ok: true,
            content: String::new(),
        };
        let events = [
            call("s1", "doc_search"),
            result("s1"),
            AgentEvent::Citation(cite("c1")),
            call("sub", "subagent"),
            result("sub"),
            AgentEvent::Citation(cite("c-child")),
            call("s2", "doc_search"),
            result("s2"),
            AgentEvent::Citation(cite("c2")),
        ];
        let mut b = SnapshotBuilder::default();
        for ev in &events {
            b.observe(&to_stream_kind(ev));
        }
        let got: Vec<String> = b
            .entries()
            .iter()
            .map(|e| {
                format!(
                    "{}:{}:{:?}:{}:{}",
                    e.chunk_id, e.file_id, e.version, e.position, e.search_round
                )
            })
            .collect();
        // 子エージェントの引用は入らず、子の呼び出しは検索の回にも数えない。
        assert_eq!(
            got,
            vec!["c1:file-c1:Some(7):1:1", "c2:file-c2:Some(7):2:2"]
        );
    }

    #[test]
    fn artifact_event_maps_to_file_ref() {
        // AgentEvent::Artifact → SSE file_ref（node_id/name を保持）。
        let ev = AgentEvent::Artifact {
            tool_call_id: "call-1".into(),
            artifact: agent_core::ArtifactRef {
                node_id: "n1".into(),
                name: "result.csv".into(),
            },
        };
        match to_stream_kind(&ev) {
            StreamEventKind::FileRef { node_id, name } => {
                assert_eq!(node_id, "n1");
                assert_eq!(name, "result.csv");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn budget_warning_maps_to_sse() {
        // 予算警告は SSE `budget_warning` へ写る（ライブ配信・Task 5.9）。
        let ev = AgentEvent::BudgetWarning {
            kind: agent_core::BudgetKind::Tokens,
            used: 8,
            limit: 10,
        };
        match to_stream_kind(&ev) {
            StreamEventKind::BudgetWarning { kind, used, limit } => {
                assert_eq!(kind, "tokens");
                assert_eq!((used, limit), (8, 10));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn slide_draft_event_maps_to_sse_and_projection() {
        // AgentEvent::SlideDraft → SSE slide_draft（履歴 projection でも残る・Task 11.3）。
        let draft = serde_json::json!({ "name": "提案書", "content": "{\"version\":1}" });
        let ev = AgentEvent::SlideDraft {
            draft: draft.clone(),
        };
        match to_stream_kind(&ev) {
            StreamEventKind::SlideDraft { draft: d } => assert_eq!(d, draft),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn csv_draft_event_maps_to_sse_and_projection() {
        // AgentEvent::CsvDraft → SSE csv_draft（履歴 projection でも残る・Task 11.11）。
        let draft = serde_json::json!({ "name": "売上一覧", "csv": "a,b\n1,2\n" });
        let ev = AgentEvent::CsvDraft {
            draft: draft.clone(),
        };
        match to_stream_kind(&ev) {
            StreamEventKind::CsvDraft { draft: d } => assert_eq!(d, draft),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn skill_draft_event_maps_to_sse_and_projection() {
        // AgentEvent::SkillDraft → SSE skill_draft（履歴 projection でも残る・#919）。
        let draft = serde_json::json!({ "name": "expense", "skill": { "description": "d" } });
        let ev = AgentEvent::SkillDraft {
            draft: draft.clone(),
        };
        let kind = to_stream_kind(&ev);
        assert_eq!(kind.tag(), "skill_draft");
        match kind {
            StreamEventKind::SkillDraft { draft: d } => assert_eq!(d, draft),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn translation_event_maps_to_sse() {
        // AgentEvent::Translation → SSE translation（content の translation ブロックへ写る）。
        let translation = serde_json::json!({ "source_url": "https://e.x/a", "markdown": "訳" });
        let kind = to_stream_kind(&AgentEvent::Translation {
            translation: translation.clone(),
        });
        assert_eq!(kind.tag(), "translation");
        match kind {
            StreamEventKind::Translation { translation: t } => assert_eq!(t, translation),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn plan_updated_maps_to_sse_subtasks() {
        let mut plan = agent_core::Plan::default();
        plan.revise(vec![agent_core::plan::SubtaskInput {
            title: "調査".into(),
            status: Some("doing".into()),
        }]);
        match to_stream_kind(&AgentEvent::PlanUpdated(plan)) {
            StreamEventKind::Plan { subtasks } => {
                assert_eq!(subtasks.len(), 1);
                assert_eq!(subtasks[0].status, "doing");
                assert_eq!(subtasks[0].title, "調査");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
