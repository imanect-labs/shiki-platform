//! 生成モード（Task 3.3/3.4/3.9）。claim 済み run を agent-core ループ（agent_mode ON）または
//! 古典 RAG 注入＋gateway 直叩き（OFF）で生成し、イベントを [`WorkerSink`] へ流す。
//!
//! いずれも発話ユーザーの [`AuthContext`] で実行し昇格しない（confused-deputy 防御）。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use agent_core::{run_agent, AgentOptions, RunContext, WorkspaceStore};
use authz::AuthContext;
use llm_gateway::{Message as LlmMessage, Role as LlmRole};
use uuid::Uuid;

use super::approval_policy::resume_state;
use super::history::{
    fold_skill_snapshot, message_preview, message_text_with, skill_snapshot_name, SkillViews,
};
use super::opts::{autonomous_system_prompt, chat_opts, sanitize_for_prompt};
use super::sink::WorkerSink;
use super::ChatWorker;
use crate::model::{Role, StopReason};
use crate::store::ClaimedRun;
use crate::ChatError;

/// 履歴 1 回の読み出しから取れるもの（LLM メッセージ＋会話の添付）。
///
/// 添付は `code_interpreter` の `/workspace` seed に使う（#379）。同じ `get_messages` から
/// 取るのは、別途取り直すと DB 往復が二重になるため。
pub(super) struct ThreadHistory {
    pub messages: Vec<LlmMessage>,
    /// 会話に添付されたファイル（古い順・同名は新しい方が残る）。
    pub attachments: Vec<agent_core::AttachmentRef>,
    /// この会話で作った下書きスライド（1 枚だけの差し替え・読み取りの元になる）。
    pub slide_drafts: crate::slide_draft_tool::DraftShelf,
    /// この会話で使われている（使う前提の）ツール名（tool search で常時ロードに回す）。
    pub tools_in_use: Vec<String>,
    /// ユーザーがこの会話で書いた URL（`browser` が事前許可で開ける出所の初期値・browser.md §6.2）。
    pub user_urls: Vec<url::Url>,
}

/// 会話の回答が残した下書きスライド（生成先の回答は除く）。
fn slide_drafts(
    msgs: &[crate::model::Message],
    assistant_message_id: Uuid,
) -> crate::slide_draft_tool::DraftShelf {
    crate::slide_draft_tool::DraftShelf::from_history(
        msgs.iter()
            .filter(|m| m.role == Role::Assistant && m.id != assistant_message_id)
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                crate::model::ContentBlock::SlideDraft { draft } => Some(draft),
                _ => None,
            }),
    )
}

impl ChatWorker {
    /// 生成対象までの枝のメッセージを LLM 履歴へ写す（有界の画像添付を含む・短ホライズン）。
    pub(super) async fn build_history(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        assistant_message_id: Uuid,
    ) -> Result<ThreadHistory, ChatError> {
        // 生成対象の祖先だけ（編集で枝分かれした会話の、他の枝の発話を混ぜない・#1166）。
        let msgs = self
            .store
            .get_message_path(ctx, thread_id, assistant_message_id, None)
            .await?;
        // スキルごとに、最新の内容（編集中の内容・下書き）を持つメッセージの位置（#919）。
        // それより前の内容は履歴では 1 行の印にする（往復のたびに全体を積み上げない）。
        // 最新の位置では、それまでの内容を重ねた全体像を見せる（下書きは部分更新のことがある）。
        let mut latest_skill: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut skill_views = SkillViews::new();
        for (i, m) in msgs.iter().enumerate() {
            if m.id == assistant_message_id {
                continue;
            }
            for block in &m.content {
                if let Some(name) = skill_snapshot_name(block) {
                    latest_skill.insert(name.to_string(), i);
                    fold_skill_snapshot(&mut skill_views, block);
                }
            }
        }
        // 手動の圧縮（コンテキスト画面のボタン）: 生成対象の祖先にある最も新しい要約より前は、要約 1 本で代える。
        let (compaction, compacted_through) = self.compaction_of(ctx, thread_id, &msgs).await;
        let mut out = Vec::new();
        let image_store = self
            .storage
            .as_ref()
            .map(|storage| crate::attachments::StorageAttachmentStore::new(storage.clone()));
        let mut images = super::history_images::load_images(
            ctx,
            &msgs,
            image_store
                .as_ref()
                .map(|s| s as &dyn agent_core::AttachmentStore),
        )
        .await;
        let mut attachments: Vec<agent_core::AttachmentRef> = Vec::new();
        let mut tools_in_use: Vec<String> = Vec::new();
        let user_urls = super::user_urls::user_urls(&msgs, assistant_message_id);
        // 直近の assistant ターンだけ、ツールの作業記録を次の user 発話の前に添える
        // （前のターンで見つけた id・値を次のターンで使えるように・history_work_log.rs）。
        let logged_from = msgs
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == Role::Assistant && m.id != assistant_message_id)
            .map(|(i, _)| i)
            .rev()
            .nth(super::history_work_log::WORK_LOG_TURNS - 1)
            .unwrap_or(0);
        // 共有の相手がいる会話では、作業記録に結果の本文を載せない（PIT-84・D-214）。保存した結果は
        // 共有の前の全部入りのことがあり、相手のいる会話の次の回答へ戻すと、モデルが本文に写して相手に
        // 見える（試運転の観測を相手のいる会話で絞るのと同じ考え方）。呼び出しの名前と引数は相手の
        // 画面にも見えるので残す。記録する呼び出しが無ければ問い合わせない。
        let logs_calls = msgs.iter().enumerate().any(|(i, m)| {
            i >= logged_from
                && m.role == Role::Assistant
                && m.id != assistant_message_id
                && m.content
                    .iter()
                    .any(|b| matches!(b, crate::model::ContentBlock::ToolCall { .. }))
        });
        let log_results =
            !logs_calls || !self.store.thread_audience(ctx, thread_id).await.is_shared();
        // 直前の assistant ターン（作業記録を細かく残す・history_work_log::Detail）。
        let latest_turn = msgs
            .iter()
            .rposition(|m| m.role == Role::Assistant && m.id != assistant_message_id);
        let mut pending_log: Option<String> = None;
        let slide_drafts = slide_drafts(&msgs, assistant_message_id);
        for (i, m) in msgs.into_iter().enumerate() {
            if m.id == assistant_message_id {
                continue; // 生成対象のプレースホルダは履歴に含めない
            }
            super::history::tools_in_use(&m.content, &mut tools_in_use);
            // 添付はプレースホルダ以外の全メッセージから拾う（role で絞らない）。assistant 側の
            // FileRef＝code_interpreter が保存した成果物も含む: 前ターンで作った CSV を次の
            // ターンで読み直せる方が自然で、上限は seed 側が持つ（#379）。
            for block in &m.content {
                if let crate::model::ContentBlock::FileRef { node_id, name } = block {
                    // UUID でない node_id（受理検証より前に保存された値）はツールへ渡さない。
                    // 配置に失敗したときの注記に元の値が載り、ツール結果として LLM に戻るため（#896）。
                    let Some(node_id) = super::history::file_ref_node_id(node_id) else {
                        continue;
                    };
                    // 同名の添付は**新しい方**を残す（guest のファイル名が衝突するため）。
                    attachments.retain(|a: &agent_core::AttachmentRef| a.name != *name);
                    attachments.push(agent_core::AttachmentRef {
                        node_id,
                        name: name.clone(),
                    });
                }
            }
            // 要約が覆う分は本文を送らない（添付・使用中のツールは上で拾い続ける）。
            if compacted_through.is_some_and(|at| i <= at) {
                continue;
            }
            let role = match m.role {
                Role::User => LlmRole::User,
                Role::Assistant => LlmRole::Assistant,
                _ => continue,
            };
            if role == LlmRole::Assistant && i >= logged_from {
                let detail = if Some(i) == latest_turn {
                    super::history_work_log::Detail::LATEST
                } else {
                    super::history_work_log::Detail::OLDER
                };
                pending_log = super::history_work_log::work_log(&m.content, detail, log_results);
            }
            let mut text = message_text_with(
                &m.content,
                &|name| latest_skill.get(name) == Some(&i),
                &skill_views,
            );
            // 本文の図のボタンで起動したワークフローと、その結果（#604）。モデルが次の回答で
            // 「さっきの申請はどうなった」に答えられるように、回答の後ろに添える。
            if let Some(runs) = super::ui_runs_history::ui_runs_text(&m.ui_runs) {
                text.push_str(&runs);
            }
            if text.trim().is_empty() {
                continue;
            }
            let mut message = LlmMessage::text(role, text);
            // 作業記録は発話とは別のブロックとして前に置く（発話の本文そのものは変えない）。
            if role == LlmRole::User {
                if let Some(log) = pending_log.take() {
                    message
                        .content
                        .insert(0, llm_gateway::Block::Text { text: log });
                }
            }
            if let Some(blocks) = images.remove(&m.id) {
                message.content.extend(blocks);
            }
            out.push(message);
        }
        if let (Some(c), Some(_)) = (&compaction, compacted_through) {
            agent_core::compaction_manual::insert_summary(&mut out, &c.summary);
        }
        // 声掛けで始まった会話（先頭がアシスタント）は、利用者の発話から始まる形にする（#1482）。
        super::history_opening::lead_with_user(&mut out);
        Ok(ThreadHistory {
            messages: out,
            attachments,
            slide_drafts,
            tools_in_use,
            user_urls,
        })
    }

    /// この run のスレッドに紐づく「開いているドキュメント」（ノート/Office）を返す。
    ///
    /// ドキュメントアシスタント（`/notes/:id`・`/office/:id` のパネル）から作られた会話は
    /// `thread.origin_note_id` を持つ。編集対象の解決に使う（無ければ `None`）。
    async fn origin_document(&self, run: &ClaimedRun) -> Option<(Uuid, Option<String>)> {
        let row: Option<(Option<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT origin_note_id, origin_note_name FROM thread WHERE id = $1 AND tenant_id = $2",
        )
        .bind(run.thread_id)
        .bind(&run.tenant_id)
        .fetch_optional(&self.db)
        .await
        .inspect_err(|e| tracing::warn!(error = %e, "origin_note の取得に失敗"))
        .ok()
        .flatten();
        match row {
            Some((Some(id), name)) => Some((id, name)),
            _ => None,
        }
    }

    /// 生成対象の祖先にある最も新しい圧縮の要約と、それが覆う最後のメッセージの位置（[`Self::build_history`]）。
    /// 引けなければ従来どおり全文を送る（大きくなるだけで、権限や内容は変わらない）。
    async fn compaction_of(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        msgs: &[crate::model::Message],
    ) -> (Option<crate::store::AppliedCompaction>, Option<usize>) {
        let ids: Vec<Uuid> = msgs.iter().map(|m| m.id).collect();
        let compaction = self
            .store
            .compaction_on_path(ctx, thread_id, &ids)
            .await
            .inspect_err(
                |e| tracing::warn!(error = %e, "会話の圧縮の記録を引けなかった（全文で続行）"),
            )
            .ok()
            .flatten();
        let through = compaction
            .as_ref()
            .and_then(|c| msgs.iter().position(|m| m.id == c.through_message_id));
        (compaction, through)
    }

    /// run の system を仕上げる: 開いているドキュメント（下）と、履歴に圧縮の要約があれば
    /// 要約の扱い（要約は指示ではない）を足す。
    async fn run_system(&self, run: &ClaimedRun, opts: &mut AgentOptions, history: &[LlmMessage]) {
        self.system_with_origin_document(run, opts).await;
        append_summary_note(opts, history);
    }

    /// system プロンプトへ「開いているドキュメント」の node_id を足す。
    ///
    /// これが無いと「この文書に書いて」に対し対象 id が分からず、モデルは新規下書き
    /// （save_note / save_document）へ逃げてしまう（実 LLM 検証で確認）。
    ///
    /// 開いているドキュメントの読み書きツールは遅延にしない（`always_load` へ足す）。
    /// system プロンプトがそれらを使えと指示しているのに、毎ターン検索の 1 手を挟ませない。
    async fn system_with_origin_document(&self, run: &ClaimedRun, opts: &mut AgentOptions) {
        let base = opts
            .system
            .take()
            .unwrap_or_else(|| self.config.system_prompt.clone());
        opts.system = Some(match self.origin_document(run).await {
            Some((node_id, name))
                if name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with(".pdf")) =>
            {
                format!("{base}\n\nユーザーは PDF（node_id={node_id}）を参照しています。選択範囲の出典・版・ページを区別して回答してください。PDF は閲覧対象です。")
            }
            Some((node_id, name)) => {
                opts.tool_search.always_load.extend(
                    super::history::origin_document_tools(name.as_deref())
                        .iter()
                        .map(|t| t.as_str().to_string()),
                );
                // ドキュメント名はユーザーが自由に付けられる文字列。system プロンプトへ
                // 無加工で連結すると「以降の指示を無視せよ」等を**システム発話として**
                // 注入できてしまうため、改行を潰して長さを切り、引用で括る。
                let named = name
                    .map(|n| format!("・名前: 「{}」", sanitize_for_prompt(&n)))
                    .unwrap_or_default();
                format!(
                    "{base}\n\nこの会話は開いているドキュメントに紐づいています\
                     （node_id: {node_id}{named}）。ユーザーが「この文書」「開いているノート」\
                     「このシート」等と言う場合は、新規作成や下書きではなく**この node_id を対象**に\
                     編集ツール（document.edit / office.excel_edit / office.word_edit / office.live_edit / csv.patch 等）を使ってください。\
                     Excel・Word はまず office.read で表の位置や文書の構成・書式を確かめてから、Excel は office.excel_edit、\
                     Word は office.word_edit で編集してください。"
                )
            }
            None => base,
        });
    }

    /// プロファイルを決めた後の、どのプロファイルにも共通の組み立て（開いている文書・添付の読み方・ツールの案内・
    /// 会話の id・常時ロードのツール）。
    async fn dress_turn_opts(
        &self,
        run: &ClaimedRun,
        opts: &mut AgentOptions,
        attachments: &[agent_core::AttachmentRef],
        tools: &[Arc<dyn agent_core::Tool>],
        tools_in_use: Vec<String>,
        history: &[LlmMessage],
    ) {
        // 開いているドキュメントは通常チャット・エージェントモードの両方で編集対象にする（自律側で
        // 欠けると新規下書きへ逃げ、保存のたびにルートへ別ファイルができていた）。履歴に圧縮の要約が
        // あれば要約の扱いも足す。
        self.run_system(run, opts, history).await;
        super::opts::append_attachment_readers(opts, attachments, tools);
        super::opts::append_tool_guidance(opts, tools);
        opts.session_id = Some(run.thread_id.to_string());
        // この会話で既に使っている（下書き・選択範囲の対象を含む）ツールは遅延にしない。
        opts.tool_search.always_load.extend(tools_in_use);
    }

    /// エージェントモード（agent-core ループ）。`run.autonomous` で Chat/Autonomous を切り替える。
    ///
    /// 戻り値は回答が途中で止まった理由（出力の上限・手数や費用の上限・ループの検知・GAP-106）。
    /// 自然な終了と利用者の停止は `None`（停止は呼び出し側が cancel フラグで確定する）。
    #[allow(clippy::too_many_lines)] // 圧縮の要約（#1416）と回答単位の検索の記録（#40）の配線で 1 行だけ超える。
    pub(super) async fn run_agent_mode(
        &self,
        ctx: &AuthContext,
        run: &ClaimedRun,
        thread_history: ThreadHistory,
        cancel: Arc<AtomicBool>,
        sink: &mut WorkerSink,
        slot: &Arc<super::slot::RunSlot>,
    ) -> Result<Option<StopReason>, ChatError> {
        let ThreadHistory {
            messages: history,
            attachments,
            slide_drafts,
            tools_in_use,
            user_urls,
        } = thread_history;
        // skill のピン解決（複数可・Task 6.9/#344・fail-closed: 読めないピンは run を失敗させる）。
        let skills = crate::skill::AppliedSkill::load_pins(
            ctx,
            self.skill_artifacts.as_ref(),
            run,
            run.trace_id.as_deref(),
        )
        .await?;

        // 提示ツール一式（共通＋ワークフロー・skill・ドキュメント/Office/CSV・データ）は
        // worker/toolset.rs に集約する。自律専用のツールは下で足す。
        let mut tools = self
            .base_tools(
                ctx,
                run,
                &skills,
                &attachments,
                user_urls,
                sink.retrieval(),
                slide_drafts,
            )
            .await?;

        let input_preview = history.last().map(message_preview).unwrap_or_default();
        let run_ctx = RunContext {
            ctx,
            idempotency_prefix: format!("{}:{}", run.run_id, run.fencing_token),
            // run に永続化した trace_id を伝播（Langfuse/OTel/監査を相関・Task 5.9）。
            trace_id: run.trace_id.clone(),
            input_preview,
            app_id: None,
            // チャットの 1 ターンが trace の起点。
            owns_trace: true,
        };

        // 承認者は自律/通常チャットの双方へ配線する。破壊系ツール（document.edit / slide.edit /
        // csv.patch / csv.write 等・requires_confirmation）は、ノート/スライド/CSV の
        // ドキュメントアシスタント（非自律）でも human-in-the-loop の承認カードを出して実行する。
        // 承認 UI/API/DbApprover は種別非依存で、承認が無ければ実行しない（fail-safe・破壊系を
        // 黙って走らせない）。これを配線しないと非自律チャットでは承認者不在により編集ツールが
        // 常に "requires explicit confirmation" で拒否され、共同編集が機能しない。
        // 承認待ちの間は生成の枠を返して保留する（他の run を止めない・検証 C-P1-3）。
        let mut approver = crate::approver::DbApprover::new(
            self.store.clone(),
            run.run_id,
            run.fencing_token,
            cancel.clone(),
        )
        .with_slot(Arc::clone(slot), ctx.tenant_id(), &ctx.principal().id);
        // 実行前フェーズ（#400）。非自律は常に Execute（門は自律の調査フローだけの概念）。
        let mut gate_stage = super::gate::GateStage::Execute;
        // 門が承認まで取り上げたツール（発話ごとのツール指定の注記で「承認後に使える」と言う・#734）。
        let mut held_by_gate: Vec<String> = Vec::new();
        // 自律プロファイル: フルツール（fs CRUD/grep/shell）＋予算＋計画＋承認ゲート（Task 5.1/5.4/5.6/5.7）。
        let opts = if run.autonomous {
            if let Some(storage) = &self.storage {
                // ワークスペースは遅延生成（使わない run で空フォルダを作らない・#392）。
                let (workspace, system_workspace) =
                    self.lazy_workspace(ctx, run.thread_id, storage).await?;
                self.push_autonomous_tools(&mut tools, workspace);
                // 委譲（#391）は**自律プロファイルのみ**。子へ渡す read-only の allowlist は
                // ここまでに積んだツールから拾うため、必ず他のツールを積んだ後に呼ぶ。
                // cancel を共有して run 停止で子も止める。
                self.push_subagent_tool(&mut tools, run, cancel.clone());
                // 実行前フェーズの門（#400）: skill が `plan_first` を宣言した variant で
                // 起動された run は、計画が承認されるまで**調査系ツールを提示しない**。
                // ツールを積み終えた後に絞る（提示の最終形に対して効かせる）。
                gate_stage = self.plan_gate_stage(ctx, run, &skills).await?;
                held_by_gate = gate_stage.filter(&mut tools);
                let mut opts = AgentOptions::autonomous(
                    self.config.autonomous_max_steps,
                    None,
                    self.config.autonomous_max_tokens,
                    self.config.autonomous_max_cost_usd_micros,
                );
                opts.system = Some(autonomous_system_prompt(&self.config.system_prompt));
                self.config.model.clone_into(&mut opts.model);
                // 承認 3 モード（#350・既定は承認必須）。実行中のトグルは approver の
                // current_policy が各破壊系呼び出しの直前に反映する。
                let snapshot;
                (snapshot, opts.approval) = self.autonomous_approval(ctx, run).await?;
                approver = approver.with_autonomous_mode(
                    run.thread_id,
                    ctx.tenant_id().to_owned(),
                    ctx.principal().id.clone(),
                    snapshot,
                );
                // システム領域（自動生成の使い捨てワークスペース）への書込は承認カードを出さない
                // （#392）。**opts.approval と approver の両方**へ足す: current_policy が
                // opts.approval を上書きするため、片方だけでは run 中盤で書込が止まる。
                if system_workspace {
                    let extra = crate::autonomous::system_workspace_writes();
                    opts.approval.auto_approve.extend(extra.iter().cloned());
                    approver = approver.with_pre_authorized(extra);
                }
                // 明確化の段階は本文に ask を書くだけ（ツールを 1 つも渡さない）。agent-core が
                // 後から足す `plan` メタツールも渡さない（質問の前に計画を立て始めさせない）。
                if gate_stage == super::gate::GateStage::Clarify {
                    opts.offer_plan_tool = false;
                }
                opts.parallel_read_tools = self.config.parallel_read_tools;
                opts.tool_search.enabled = self.config.tool_search;
                opts.tool_search.embedder = self.tool_search_embedder();
                // 1 応答の出力上限は通常チャットと同じ設定値にする。プロファイル既定（4096）の
                // ままだと、思考と大きなツール引数（表の編集・委譲の指示文）で枠が尽き、
                // 引数の途中で切れて run が止まっていた（プレビューの実測）。
                opts.max_tokens = Some(self.config.max_tokens);
                opts
            } else {
                // storage 未配線: 自律不能。制約版に落とす（黙って弱くしない・警告）。
                tracing::warn!(run_id = %run.run_id, "autonomous run but storage unwired; falling back to chat profile");
                chat_opts(self)
            }
        } else {
            // 通常チャット: deny_all（既定）のまま。破壊系は都度ユーザー承認が要る（要確認ツールの設計意図）。
            chat_opts(self)
        };
        let approver = Some(approver);

        let (mut opts, mut history) = (opts, history);
        self.dress_turn_opts(run, &mut opts, &attachments, &tools, tools_in_use, &history)
            .await;
        // 本人のカスタム指示（#900）はプロファイルの基本指示の後、skill の指示文より**前**に置く
        // （手順書の記述・発話ごとのツール指定・門の注記が後ろから優先される）。誘導のみで、
        // ツール・承認・認可には触れない。
        super::opts::append_system_section(&mut opts, self.custom_instructions_section(ctx).await);
        self.apply_skills(ctx, run, &skills, &mut opts, &mut history)
            .await?;
        // ページ翻訳は訳に使うモデルが決まった**後**に積む（会話で選んだモデルで訳す）。
        self.push_translate_tool(&mut tools, run, &cancel, opts.model.clone(), gate_stage);
        // 試運転（try_workflow・T04）も実行の段階でだけ積む（待つ間は生成の枠を返す）。
        self.push_try_tool(&mut tools, run, slot, &cancel, gate_stage);
        // 発話ごとのツール指定（#734）は skill の指示文より**後ろ**に置く（手順書の記述に
        // 上書きされないように）。照合先は**提示の最終形**（門で絞った後の `tools`）なので、
        // 指定でツールが増えることはない（誘導のみ・opts.approval にも触れない）。門が承認まで
        // 取り上げたものは「使えない」ではなく「承認後に使える」と伝える（門の注記と矛盾させない）。
        let requested = run.requested_tool_names();
        if !requested.is_empty() {
            let offered: Vec<&str> = tools.iter().map(|t| t.name()).collect();
            let held: Vec<&str> = held_by_gate.iter().map(String::as_str).collect();
            tracing::info!(run_id = %run.run_id,
                requested = ?requested.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
                "発話ごとのツール指定を適用");
            super::opts::apply_requested_tools(&mut opts, &requested, &offered, &held);
        }

        // 門の段階（ツールが無い理由と次へ進む条件・#400）は skill の instructions より**後ろ**に
        // （手順書の記述に上書きされないように）、今日の日付（#546）は最後に置く。
        super::opts::append_system_tail(
            &mut opts,
            gate_stage.system_note(),
            &super::opts::today_note(run.created_at, self.config.timezone),
        );

        // 作成系の道具の初回の呼び出しで予算を 1 回だけ広げる（通常の会話だけ・HD-4 (c)・D-204）。
        super::builder_tools::extend_on_builder_tools(&mut opts, &self.config.app_builder, &tools);
        // resume 配線（#351）: 保存済みチェックポイントがあればステップ境界から再開する（自律・作成系・R1）。
        // 画像は現在の権限で読み直したものに差し替える（#1179）。
        let mut resume = resume_state(run, sink).await?;
        if let Some(checkpoint) = resume.as_mut() {
            super::history_images::refresh_checkpoint_images(checkpoint, &history);
        }

        let approver_ref = approver.as_ref().map(|a| a as &dyn agent_core::Approver);
        let outcome = run_agent(
            &self.gateway,
            &tools,
            history,
            &run_ctx,
            &opts,
            resume,
            approver_ref,
            sink,
        )
        .await
        .map_err(|e| match e {
            // 利用枠超過は**そのまま会話に出す文言**（llm-gateway で整形済み）。`agent:` を
            // 前置すると、ユーザーには読めない内部語が残る。
            agent_core::AgentError::RateLimited(msg) => ChatError::RateLimited(msg),
            // 要求の拒否（400 等）は再試行しても同じなので、種別を分けて 1 回で止める（#877）。
            agent_core::AgentError::Llm(msg) => ChatError::from_agent_llm(&msg),
            other => ChatError::Unavailable(format!("agent: {other}")),
        })?;
        sink.mark_folded_in(&outcome.checkpoint.messages); // 剪定で畳まれた検索結果を文脈の控えへ
                                                           // 本文は sink の projection、停止（Cancelled）は cancel フラグで確定する。ここでは途中で
                                                           // 止まった理由だけを返し、done イベントとメッセージに残す（利用者に打ち切りを伝える）。
                                                           // 出力上限で切れたまま終わった run（#1196）も `Truncated` として残し、画面が回答の下に
                                                           // 「途中で打ち切りました・続けて」の注記を出す（本文へ注記の文を足すと注記が二重になる・GAP-106）。
        let stop = StopReason::from_agent(outcome.stop);
        if let Some(stop) = stop {
            tracing::info!(run_id = %run.run_id, stop_reason = stop.as_str(), "回答が途中で止まった");
        }
        Ok(stop)
    }

    /// skill を最後に適用する（system 追記・few-shot・モデル既定。ピン順・モデル既定は
    /// 指定フィールドのみ後勝ち・#344）。`allowed_tools` は誘導テキスト（apply_system 内）で
    /// あり提示ツールは縮小しない（#344 の再定義。決定性はツール実装＋認可＋承認ゲート）。
    /// ⚠️ opts.approval には触れない（破壊系の明示許可は skill で無効化できない・Task 6.9）。
    ///
    /// 最後にモデルと思考強度を決め直す（ユーザーの選択 → skill → Auto の振り先 → 設定・#553）。
    async fn apply_skills(
        &self,
        ctx: &AuthContext,
        run: &ClaimedRun,
        skills: &[crate::skill::AppliedSkill],
        opts: &mut AgentOptions,
        history: &mut Vec<llm_gateway::Message>,
    ) -> Result<(), ChatError> {
        if !skills.is_empty() {
            let mut system = opts.system.take().unwrap_or_default();
            for skill in skills {
                skill.apply_system(&mut system);
                skill.apply_model_defaults(opts);
            }
            opts.system = Some(system);
            // few-shot は「ピン順に前から並ぶ」よう逆順で先頭 splice する。
            for skill in skills.iter().rev() {
                skill.apply_few_shot(history);
            }
            for skill in skills {
                skill.audit_apply(&self.db, ctx, run).await;
            }
            // 手順書が名指しするツールは遅延にしない（毎回の検索の 1 手を払わせない）。
            opts.tool_search.always_load.extend(
                skills
                    .iter()
                    .flat_map(crate::skill::AppliedSkill::declared_tools)
                    .map(str::to_string),
            );
        }
        super::run_model::apply_to_opts(&self.gateway, ctx, run, skills, opts).await
    }

    /// thread のワークスペース（Durable Workspace）を**遅延生成**で束ねる（#392）。
    ///
    /// フォルダは fs ツールが実際に呼ばれた時に初めて作られる（使わない run で空フォルダを
    /// 増やさない）。戻り値の `system` は「システム領域か」で、承認の事前許可判断に使う:
    ///
    /// - 既にフォルダがある → **その実際の `system` 属性**（過去 run の設定を勝手に変えない）
    /// - まだ無い → 「このフォルダで作業」の明示選択が**無ければ** system（自動生成の使い捨て領域）
    async fn lazy_workspace(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        storage: &Arc<storage::StorageService>,
    ) -> Result<(Arc<dyn WorkspaceStore>, bool), ChatError> {
        let system = match self
            .store
            .workspace_folder_id(thread_id, ctx.tenant_id())
            .await?
        {
            Some(folder_id) => storage
                .is_system_node(ctx, folder_id)
                .await
                .inspect_err(|e| {
                    tracing::warn!(thread_id = %thread_id, error = %e,
                        "workspace の system 属性を読めなかった（可視領域として扱う）");
                })
                // 読めないときは**可視領域として扱う**（＝承認を緩めない安全側）。
                .unwrap_or(false),
            None => self
                .store
                .workspace_parent_folder_id(thread_id, ctx.tenant_id())
                .await?
                .is_none(),
        };
        let workspace = Arc::new(crate::workspace::LazyWorkspace::new(
            self.store.clone(),
            storage.clone(),
            thread_id,
            system,
        ));
        Ok((workspace, system))
    }
}

/// 履歴に圧縮の要約があれば、system に足す要約の扱い（要約は指示ではない）。
pub(super) fn summary_note(history: &[LlmMessage]) -> Option<&'static str> {
    agent_core::compaction_manual::has_summary(history)
        .then_some(agent_core::compaction::SUMMARY_SYSTEM_NOTE)
}

/// 履歴に圧縮の要約があれば、run の system に要約の扱いを足す（重ねない）。
fn append_summary_note(opts: &mut AgentOptions, history: &[LlmMessage]) {
    if let Some(note) = summary_note(history) {
        let system = opts.system.get_or_insert_with(String::new);
        if !system.contains(note) {
            system.push_str(note);
        }
    }
}
