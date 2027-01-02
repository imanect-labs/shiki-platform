//! チャット生成ワーカー（Task 3.11）。jobq を消費し、claim した run を生成して確定する。
//!
//! - **専用レーン**: jobq の `chat_generation` キューのみ消費（ワークフロー/ingestion と同居させない）。
//! - **claim＋リース＋fencing**: [`ChatStore::claim_run`] で running 化し、ハートビートでリース延長。
//!   fencing 不一致の追記は拒否（クラッシュ takeover＋ゾンビ書込拒否）。
//! - **モード分岐**: agent_mode ON=agent-core ループ（doc_search 等）／OFF=古典 RAG 注入＋gateway 直。
//! - **AuthContext 伝播**: run に保存した発話ユーザーで生成し昇格しない（confused-deputy 防御）。
//! - **協調キャンセル**: ユーザー明示停止（cancel_requested）のみ。ページ離脱はキャンセルしない。

mod approval_policy;
/// 作成系の道具と、予算の拡張・チェックポイントの保存の条件（T03・D-204・R1）。
mod builder_tools;
/// 古典 RAG 注入経路（generate.rs から分割）。
mod classic;
/// ワーカーの設定と依存束（mod.rs から分割・行数規約）。
mod config;
mod gate;
mod generate;
pub(crate) mod history;
mod history_images;
mod history_opening;
pub(crate) mod history_work_log;
/// 生成ジョブの可視期限のハートビート（接続を待ちの間に持たない）。
mod job_lease;
/// 実行オプション/system プロンプト（generate.rs から分割）。
mod opts;
mod run_model;
mod user_urls;
pub use opts::parse_timezone;
mod bug_report_tool;
mod retrieval_signal;
pub use retrieval_signal::{record_answer_signal, SUSPECTED_MISS_METRIC};
mod search_marks;
mod search_scope;
mod sink;
/// 生成の枠と承認待ちの保留（検証 C-P1-3）。
pub mod slot;
mod stream_map;
/// 会話の自動タイトル（本文と並行して最初の発話から付ける）。
mod title;
mod toolset;
/// 記録済みスレッド → 剪定再生のステップ列（#532・`context-replay` CLI が使う）。
pub mod trajectory;
mod translation_line;
/// 図のボタンで起動した記録を、履歴に添える文にする（history から分けた）。
mod ui_runs_history;
/// ```ui ブロック（Yui）の図の書き方（#530）。
mod yui;
/// ```ui の種類の早見と、種類ごとの書き方を返す `ui_reference`（`@imanect/yui/guide` から生成）。
mod yui_reference;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use authz::{AuthContext, Principal};
use llm_gateway::LlmGateway;
use rag::SearchService;
use sqlx::PgPool;
use tracing::Instrument;
use uuid::Uuid;

use crate::model::{ContentBlock, RunStatus, StreamEventKind};
use crate::store::{ChatStore, ClaimedRun, CHAT_GENERATION_QUEUE};
use crate::ChatError;
pub use config::{AppBuilderConfig, TryWaitLimits, WorkerConfig, WorkerDeps};
use sink::WorkerSink;
pub use yui::with_yui_guide;

/// 順番待ちのジョブを見直す間隔。先行 run の完了はイベントで通知されないため短くポーリングする
/// （`defer` は attempts を消費しないので、何度見直しても DLQ には影響しない）。
const QUEUE_WAIT_POLL: Duration = Duration::from_secs(2);

/// チャット生成ワーカー。複数タスクで並行消費できる（各タスクが claim ループを回す）。
#[derive(Clone)]
pub struct ChatWorker {
    db: PgPool,
    store: ChatStore,
    gateway: LlmGateway,
    search: Option<Arc<SearchService>>,
    bug_report: Option<Arc<shiki_bug_report::BugReportService>>,
    help_search: Option<Arc<rag::help::HelpSearchService>>,
    /// サンドボックス（code_interpreter 用）。未配線なら code_interpreter ツールを提示しない。
    sandbox: Option<Arc<dyn agent_core::Sandbox>>,
    /// 成果物の保存先（code_interpreter が /workspace のファイルを保存する・Task 4.11）。
    artifacts: Option<Arc<dyn agent_core::ArtifactStore>>,
    /// web 検索プロバイダ。未配線なら web_search / web_fetch ツールを提示しない。
    web_search: Option<Arc<dyn websearch::SearchProvider>>,
    /// 文書パーサ（web_fetch の PDF/Office 経路・#405）。
    parser: Option<Arc<dyn rag::DocumentParser>>,
    /// StorageService（自律プロファイルのワークスペース）。
    storage: Option<Arc<storage::StorageService>>,
    /// 図のボタンのワークフロー名の解決（#604）。
    workflow_resolver: Option<Arc<gui::WorkflowResolver>>,
    /// skill / ミニアプリのピン解決（Task 6.9）。
    skill_artifacts: Option<Arc<artifact::ArtifactStore>>,
    /// skill カタログ源（skill ツール・#344）。
    skill_catalog: Option<Arc<dyn crate::skill_catalog::SkillCatalogSource>>,
    /// ワークフロー IR ストア（emit_workflow / read_workflow・Task 10.13）。
    workflow_store: Option<Arc<workflow_engine::WorkflowStore>>,
    /// カタログ源（保存 API と同一実装を注入・Task 10.13）。
    workflow_catalog: Option<Arc<dyn crate::workflow_tool::WorkflowCatalogSource>>,
    /// 本人に見えるワークフローの検索（search_workflows）。未配線なら提示しない。
    workflow_directory: Option<Arc<dyn crate::workflow_search_tool::WorkflowDirectory>>,
    /// ノート共同編集ハブ（document.edit / document.read・Task 11P.4）。
    collab: Option<Arc<collab::CollabHub>>,
    /// CSV クエリ/パッチサービス（Task 11P.9）。
    tabular: Option<Arc<tabular::TabularService>>,
    /// AI Office 編集（office.edit・Task 11.8）。
    office: Option<Arc<office::OfficeEditor>>,
    /// AI ライブ編集（office.live_edit・CoolWSD headless 参加・issue #352）。
    office_live: Option<Arc<office::live::LiveEditor>>,
    /// Office の新規作成（save_document / save_sheet・#381）。
    office_creator: Option<Arc<office::OfficeCreator>>,
    /// Excel・Word のレイアウト編集エンジン（office.read / office.excel_edit / office.word_edit・#725）。
    office_engine: Option<Arc<office::engine::OfficeEngine>>,
    /// 見本の pptx から作る（pptx.template_read / pptx.create・§4.8）。未配線なら提示しない。
    pptx: Option<Arc<office::pptx::PptxComposer>>,
    /// 構造化データ（data_query / data_schema / data_record_write・Task 15.7）。未配線なら提示しない。
    data: Option<data::DataStore>,
    /// テーブルを作る・直す道具（data_table_create / data_table_update・T05）の状態の進め方のストア。
    /// `data` と揃ったときだけ提示する。
    data_fsm: Option<Arc<data::FsmStore>>,
    /// 状態の進め方の「部署」を名前で引くディレクトリ（無ければ部署は列でしか指定できない）。
    role_directory: Option<Arc<dyn crate::data_table_tool::roles::RoleDirectory>>,
    /// ワークフローの承認待ち（状態の進め方を変えて判断できなくなる変更を断る材料）。
    pending_approvals: Option<Arc<dyn crate::data_table_tool::PendingApprovals>>,
    /// 試運転（try_workflow・T04）の起動の入口。`workflow_store` と `try_runs` が揃ったときだけ提示する。
    try_launcher: Option<Arc<workflow_engine::WorkflowRunLauncher>>,
    /// 試運転の run の要約（try_workflow・T04）。
    try_runs: Option<Arc<workflow_engine::RunStore>>,
    config: Arc<WorkerConfig>,
}

impl ChatWorker {
    pub fn new(db: PgPool, store: ChatStore, deps: WorkerDeps, config: WorkerConfig) -> Self {
        let WorkerDeps {
            gateway,
            search,
            sandbox,
            artifacts,
            web_search,
            parser,
            storage,
            workflow_resolver,
            skill_artifacts,
            skill_catalog,
            workflow_store,
            workflow_catalog,
            collab,
            tabular,
            office,
            office_live,
            office_creator,
            office_engine,
        } = deps;
        ChatWorker {
            db,
            store,
            gateway,
            search,
            sandbox,
            artifacts,
            web_search,
            parser,
            storage,
            workflow_resolver,
            skill_artifacts,
            skill_catalog,
            workflow_store,
            workflow_catalog,
            workflow_directory: None,
            collab,
            tabular,
            office,
            office_live,
            office_creator,
            office_engine,
            pptx: None,
            data: None,
            data_fsm: None,
            role_directory: None,
            pending_approvals: None,
            try_launcher: None,
            try_runs: None,
            bug_report: None,
            help_search: None,
            config: Arc::new(config),
        }
    }

    #[must_use]
    pub fn with_bug_report(
        mut self,
        service: Option<Arc<shiki_bug_report::BugReportService>>,
    ) -> Self {
        self.bug_report = service;
        self
    }

    /// 同梱ヘルプがある構成でだけ専用ツールを提示する。
    #[must_use]
    pub fn with_help_search(mut self, help: Option<Arc<rag::help::HelpSearchService>>) -> Self {
        self.help_search = help;
        self
    }

    /// 見本の pptx から作る道具（pptx.template_read / pptx.create）を配線する。`tabular` と揃ったときだけ提示する。
    #[must_use]
    pub fn with_pptx(mut self, pptx: Option<Arc<office::pptx::PptxComposer>>) -> Self {
        self.pptx = pptx;
        self
    }

    /// 構造化データのツール（data_query / data_schema / data_record_write）を配線する（Task 15.7）。
    ///
    /// `WorkerDeps` に足すと全呼び出し箇所が壊れるため、追加の依存は builder で受ける。
    #[must_use]
    pub fn with_data(mut self, data: data::DataStore) -> Self {
        self.data = Some(data);
        self
    }

    /// テーブルを作る・直す道具（data_table_create / data_table_update・T05）を配線する。`with_data` と揃ったときだけ
    /// 提示する。`roles` は状態の進め方の「部署」を名前で引くディレクトリ、`pending` はワークフローの承認待ち。
    #[must_use]
    pub fn with_data_tables(
        mut self,
        fsm: Arc<data::FsmStore>,
        roles: Option<Arc<dyn crate::data_table_tool::roles::RoleDirectory>>,
        pending: Option<Arc<dyn crate::data_table_tool::PendingApprovals>>,
    ) -> Self {
        self.data_fsm = Some(fsm);
        self.role_directory = roles;
        self.pending_approvals = pending;
        self
    }

    /// 本人に見えるワークフローの検索（search_workflows）を配線する。
    ///
    /// 図のボタンの `-> workflow 名前` に実在する名前を書かせるための読み取り専用ツール。
    /// 認可（ワークフロー一覧 API と同じ所有∪共有）は注入する実装が担う。
    #[must_use]
    pub fn with_workflow_directory(
        mut self,
        directory: Arc<dyn crate::workflow_search_tool::WorkflowDirectory>,
    ) -> Self {
        self.workflow_directory = Some(directory);
        self
    }

    /// 試運転（try_workflow・T04）の起動の入口と run の要約を配線する。
    ///
    /// ワークフローの実行時（`workflow.enabled`）が組んだものを渡す。未配線なら try_workflow を提示しない
    /// （`WorkerDeps` は変えない・[`Self::with_data`] と同じ理由）。
    #[must_use]
    pub fn with_workflow_tries(
        mut self,
        launcher: Arc<workflow_engine::WorkflowRunLauncher>,
        runs: Arc<workflow_engine::RunStore>,
    ) -> Self {
        self.try_launcher = Some(launcher);
        self.try_runs = Some(runs);
        self
    }

    /// 同時に生成する run が `concurrency` 本のワーカーと sweeper を起動する。
    ///
    /// 枠（`concurrency`）はセマフォで持ち、承認待ちの run は枠を返して保留する（[`slot`]）。タスクは
    /// 枠＋保留の上限＋1 ぶん起動し（[`slot::worker_tasks`]）、各タスクは枠を取ってからジョブを取る。
    /// 保留の上限（プロセス全体・ユーザーごと）を超える承認要求は待たずに却下する。
    pub fn spawn(self, concurrency: usize) -> Vec<tokio::task::JoinHandle<()>> {
        let mut handles = Vec::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
        let limits = slot::ParkLimits::standard();
        for i in 0..slot::worker_tasks(concurrency) {
            let w = self.clone();
            let slots = Arc::clone(&slots);
            let limits = Arc::clone(&limits);
            handles.push(tokio::spawn(
                async move { w.run_loop(i, slots, limits).await },
            ));
        }
        // 孤児回収 sweeper（backstop）。
        let sweeper = self.clone();
        handles.push(tokio::spawn(async move { sweeper.run_sweeper().await }));
        handles
    }

    /// jobq 消費ループ（枠を取ってからジョブを取る）。
    async fn run_loop(
        self,
        worker_index: usize,
        slots: Arc<tokio::sync::Semaphore>,
        limits: Arc<slot::ParkLimits>,
    ) {
        let worker_id = format!("chat-worker-{worker_index}");
        loop {
            let Ok(permit) = Arc::clone(&slots).acquire_owned().await else {
                return; // セマフォが閉じた（終了）
            };
            let slot = slot::RunSlot::new(Arc::clone(&slots), Arc::clone(&limits), permit);
            let r = self.claim_and_process(&worker_id, &slot).await;
            drop(slot); // 処理を終えたら枠を返す（保留中に返していれば何もしない）
            match r {
                Ok(true) => {}                                                     // 1 件処理した
                Ok(false) => tokio::time::sleep(Duration::from_millis(300)).await, // 空
                Err(e) => {
                    tracing::error!(error = %e, "chat worker loop error");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    /// jobq の 1 文ぶんだけ接続を借りる。
    ///
    /// **プール接続を長い待ち（承認待ち・LLM のストリーミング・ツールの実行）を跨いで持たない。**
    /// 以前は claim に使った接続を ack まで握っていたため、承認待ちの run が `max_connections` 件
    /// 溜まるとプールが尽き、他のユーザーのチャット・データの配信・承認の送信までが止まった。
    async fn jobq_conn(&self) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, ChatError> {
        self.db
            .acquire()
            .await
            .map_err(|e| ChatError::Internal(format!("acquire: {e}")))
    }

    /// jobq から 1 件 claim して処理する。処理したら true。
    async fn claim_and_process(
        &self,
        worker_id: &str,
        slot: &Arc<slot::RunSlot>,
    ) -> Result<bool, ChatError> {
        // 可視期限は短く取り、処理中は [`job_lease::JobLease`] が延ばし続ける（クラッシュ時は
        // 期限のうちに再配信される）。
        let vt = job_lease::job_visibility(self.config.lease_secs);
        let jobs = {
            let mut conn = self.jobq_conn().await?;
            jobq::claim(&mut conn, CHAT_GENERATION_QUEUE, vt, 1)
                .await
                .map_err(|e| ChatError::Internal(format!("jobq claim: {e}")))?
        };
        let Some(job) = jobs.into_iter().next() else {
            return Ok(false);
        };
        let run_id = job
            .payload
            .get("run_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let Some(run_id) = run_id else {
            // 壊れた payload は恒久エラー→DLQ。
            let mut conn = self.jobq_conn().await?;
            let _ = jobq::kill(&mut conn, job.id, "invalid payload: missing run_id").await;
            return Ok(true);
        };

        // 1 スレッド 1 本ずつ直列に生成する。先行 run が終わるまでこのジョブは**失敗ではなく
        // 順番待ち**として戻す（`defer` は attempts を消費しないので DLQ へ落ちない）。
        // 生成中でも発話を受け付けられるのはこの直列化が前提（キューはサーバが持つ）。
        if self.store.blocked_by_earlier_run(run_id).await? {
            let mut conn = self.jobq_conn().await?;
            jobq::defer(&mut conn, job.id, QUEUE_WAIT_POLL)
                .await
                .map_err(|e| ChatError::Internal(format!("jobq defer: {e}")))?;
            return Ok(true);
        }

        let last_attempt = job.attempts >= job.max_attempts;
        // 初回はユーザーが待っている生成なので、発話を受けたリクエストのトレースの**子**にする。
        // 再試行（バックオフ後）はリンクにして、元のリクエストのトレースを何十分も伸ばさない
        // （順番待ちの先送りは attempts を消費しないので初回のまま。先送りでは span を作らない）。
        let span = job.span(jobq::JobSpanLink::parent_unless_retry(job.attempts));
        // 生成の間（承認待ちを含む）ジョブを再配信させない。接続は拍ごとに借りるだけ。
        let lease = job_lease::JobLease::start(self.db.clone(), job.id, vt);
        let result = self
            .process_run(run_id, worker_id, slot)
            .instrument(span.clone())
            .await;
        drop(lease);
        match result {
            Ok(RunOutcome::HeldElsewhere { lease_left }) => {
                // 別のワーカーが有効なリースを持つ未完了の run。ack すると、持ち主が失敗して
                // リースの解放にも失敗していたとき、run を続ける者がいなくなる（後続の発話も止まる）。
                // 持ち主のリースが切れるまで先送りし、持ち主が終えていればその後の配信で ack、
                // 切れていれば取り直す。数秒ごとに見直さない（承認待ちは 30 分続き得る）。
                let mut conn = self.jobq_conn().await?;
                jobq::defer(
                    &mut conn,
                    job.id,
                    held_lease_defer(lease_left, self.config.lease_secs),
                )
                .await
                .map_err(|e| ChatError::Internal(format!("jobq defer: {e}")))?;
            }
            Ok(RunOutcome::Settled) => {
                let mut conn = self.jobq_conn().await?;
                jobq::ack(&mut conn, job.id)
                    .await
                    .map_err(|e| ChatError::Internal(format!("jobq ack: {e}")))?;
            }
            Err(e) => {
                // 再試行しても同じ結果になる失敗（プロバイダが要求を拒否した等）は、残りの試行を
                // 待たずに確定する。再試行の間は「生成中」に見え続けるため（#877）。
                let give_up = last_attempt || !e.is_retryable();
                tracing::warn!(parent: &span, error = %e, run_id = %run_id, last_attempt, give_up,
                    "generation failed");
                // 確定するなら run を failed 化し UI に反映（DLQ 行き）。会話には定型文だけを
                // 出し、上流の生エラー（プロバイダ JSON・URL 等）は last_error と tracing に留める。
                if give_up {
                    let _ = self
                        .store
                        .force_fail_run(run_id, &e.user_message(), &e.to_string())
                        .await;
                }
                let mut conn = self.jobq_conn().await?;
                if e.is_retryable() {
                    let backoff = jobq::backoff_for(job.attempts);
                    let _ = jobq::fail(&mut conn, job.id, &e.to_string(), backoff).await;
                } else {
                    let _ = jobq::kill(&mut conn, job.id, &e.to_string()).await;
                }
            }
        }
        Ok(true)
    }

    /// 本文なしで run を終端状態に確定する（終端イベントは finalize と同一 TX）。
    async fn finalize_empty(
        &self,
        run_id: Uuid,
        fencing: i64,
        status: RunStatus,
        last_error: Option<&str>,
    ) -> Result<bool, ChatError> {
        self.store
            .finalize_run(
                run_id,
                fencing,
                status,
                &[],
                last_error,
                Some(&StreamEventKind::Status { status }),
            )
            .await
    }

    /// 1 run を生成する（claim→モード分岐→確定）。
    ///
    /// claim できなかったとき、run が終わっていれば [`RunOutcome::Settled`]（ジョブは ack）、
    /// 別のワーカーが有効なリースを持つ未完了の run なら [`RunOutcome::HeldElsewhere`]（ジョブは先送り）。
    ///
    /// claim の後で失敗したら、確定せずに**リースを手放して**から返す。呼び出し側はジョブを
    /// backoff 後に再配信する（[`jobq::fail`]）が、そのときリースが残っていると `claim_run` が
    /// 取れずにジョブが ack され、run は `running` のまま誰にも続けられない。同じスレッドの後続の
    /// 発話も先行 run 待ちで止まり、孤児回収（リースの数倍の猶予）まで動かない。
    async fn process_run(
        &self,
        run_id: Uuid,
        worker_id: &str,
        slot: &Arc<slot::RunSlot>,
    ) -> Result<RunOutcome, ChatError> {
        let Some(run) = self
            .store
            .claim_run(run_id, worker_id, self.config.lease_secs)
            .await?
        else {
            // 既に終わっている（ack してよい）か、別のワーカーが有効なリースを持っている（先送り）。
            return Ok(match self.store.held_lease_remaining(run_id).await? {
                Some(lease_left) => RunOutcome::HeldElsewhere { lease_left },
                None => RunOutcome::Settled,
            });
        };
        let fencing = run.fencing_token;
        let result = self.process_claimed(run, slot).await;
        if let Err(e) = &result {
            // 手放せなくても（DB 障害）リースは延長が止まって期限で切れる。再試行の取り直しが
            // 遅れるだけなので、元の失敗を返す。
            if let Err(release) = self.store.release_run_lease(run_id, fencing).await {
                tracing::warn!(run_id = %run_id, error = %release, cause = %e,
                    "失敗した run のリースを手放せなかった（再配信は先送りされ、期限切れで取り直す）");
            }
        }
        result.map(|()| RunOutcome::Settled)
    }

    /// claim 済みの run を生成して確定する（失敗時のリースの扱いは [`Self::process_run`]）。
    async fn process_claimed(
        &self,
        run: ClaimedRun,
        slot: &Arc<slot::RunSlot>,
    ) -> Result<(), ChatError> {
        let run_id = run.run_id;
        let fencing = run.fencing_token;
        // run 行の tenant_id が文字ポリシーに反するなら、文脈を組まずに失敗で確定する
        // （再試行しても直らない・リース切れで同じ run を取り直し続けない）。
        let Some(ctx) = build_ctx(&run) else {
            tracing::error!(%run_id, "run の tenant_id が文字ポリシーに反する（失敗で確定）");
            self.finalize_empty(
                run_id,
                fencing,
                RunStatus::Failed,
                Some("tenant_id が不正です"),
            )
            .await?;
            return Ok(());
        };

        // 明示停止済みなら即キャンセル確定（終端イベントは finalize と同一 TX）。
        // 再試行待ちの間に停止された回答も、前の試行の検索に回の番号だけ付ける。
        if run.cancel_requested {
            if self
                .finalize_empty(run_id, fencing, RunStatus::Cancelled, None)
                .await?
            {
                self.mark_answer_searches(&ctx, &run, &[], false, None);
            }
            return Ok(());
        }

        // resume する run（自律 run と、作成系の道具を呼んでチェックポイントを書いた通常の会話）は、
        // チェックポイント境界より後に残る**破棄 attempt のイベント**を先に削除する（SSE replay の二重表示防止・#351）。この後に積む Status(Running) 以降が
        // 新 attempt の行になる。削除に失敗したまま続行すると、以後の checkpoint の event_seq が
        // 破棄行を包含し、次の takeover の seed（projection 再構築）へ部分出力が混入して
        // message.content の真実まで壊れるため、**続行せず Err で job retry へ回す**。
        // 一から作り直す試行は、前の（捨てた）試行の検索を回に数えない。チェックポイントから再開する
        // 試行は、境界までの検索が回答に残るので全部数える。
        let searches_since = approval_policy::restore_checkpoint(&run)
            .is_none()
            .then(std::time::SystemTime::now);
        if let Some(envelope) = approval_policy::restore_checkpoint(&run) {
            if let Err(e) = self
                .store
                .prune_events_after(run_id, fencing, envelope.event_seq)
                .await
            {
                tracing::warn!(run_id = %run_id, error = %e, "破棄イベントの削除に失敗（retry へ）");
                return Err(e);
            }
        }

        // ハートビート（リース延長＋cancel 検知）。共有フラグでキャンセルを伝える。
        let cancel = Arc::new(AtomicBool::new(false));
        // 確定（束縛の解決と最終トランザクション）が終わるまでリースを延ばし続ける。止めるのは
        // この関数を抜けるとき（Drop）。束縛の解決で時間がかかってもリースを失わない。
        let _hb = HeartbeatGuard(spawn_heartbeat(
            self.store.clone(),
            run_id,
            fencing,
            self.config.lease_secs,
            cancel.clone(),
        ));

        // 生成開始（running）。
        let _ = self
            .store
            .append_stream_event(
                run_id,
                fencing,
                &StreamEventKind::Status {
                    status: RunStatus::Running,
                },
            )
            .await;

        // 自動タイトルは本文と並行して付ける（タイトルが仮のスレッドだけ・失敗しても生成は続く）。
        let title_task = self.spawn_title_task(&ctx, &run);

        let history = self
            .build_history(&ctx, run.thread_id, run.message_id)
            .await?;
        // 自律 run はステップ境界のチェックポイントを durable run 行へ永続化する（resume・#351）。
        // 通常の会話は、作成系の道具（emit_workflow・try_workflow など）を呼んだステップの終わりから保存を
        // 始める（sink が呼び出しを見て立てる・R1）。チェックポイントから再開した run は、最初から保存する
        // （再開の後に作成系の道具を呼ばなくても、次の境界の状態を失わない）。
        let mut worker_sink = WorkerSink::new(
            self.store.clone(),
            &run.tenant_id,
            run_id,
            fencing,
            cancel.clone(),
        )
        .with_checkpoints(run.autonomous || run.checkpoint.is_some())
        .with_help(self.bug_report.clone(), &ctx);

        // 既定では非自律チャットも agent-core ループ（Chat プロファイル）を通す＝モデルが
        // ツール発火を裁量する（挨拶等は検索しない・generative UI も通常チャットで出る。issue #102）。
        // `classic_rag=true` の運用でのみ旧・無条件 RAG 注入経路を使う（後方互換フォールバック）。
        // ただし明示的なエージェントモード run（agent_mode）と自律 run はループを維持する
        // （classic_rag はあくまで「未指定の通常チャット」の既定を旧挙動に戻すだけ）。
        let use_classic = self.config.classic_rag && !run.autonomous && !run.agent_mode;
        let gen_result = if use_classic {
            // 古典経路はツールを持たない＝添付 seed の対象外（messages だけ渡す）。
            self.run_classic_mode(&ctx, &run, history.messages, &mut worker_sink)
                .await
        } else {
            self.run_agent_mode(&ctx, &run, history, cancel.clone(), &mut worker_sink, slot)
                .await
        };

        // リースを失っていたら（別ワーカー takeover）確定しない。
        if worker_sink.lost_lease() {
            return Ok(());
        }
        // `done` を積むと購読が閉じるので、タイトルのイベントはその前に済ませる。
        // 停止（ユーザーの停止・削除）の確定はタイトルを待たない。
        if gen_result.is_ok() && !cancel.load(Ordering::Relaxed) {
            title_task.finish().await;
        }

        let content: Vec<ContentBlock> = worker_sink.content().to_vec();
        let cancelled = cancel.load(Ordering::Relaxed);
        // 本文の図のワークフローのボタンを、回答した主体の権限で解決して版を固定する（#604）。
        let ui_bindings = if gen_result.is_ok() {
            self.yui_bindings(&ctx, &content).await
        } else {
            Vec::new()
        };

        let snapshot = worker_sink.snapshot();
        let snapshot = Some((snapshot.entries(), snapshot.truncated_count()));
        // 生成失敗→retry のため確定しない（リース失効で takeover・最終試行で force_fail）。
        let stop_reason = gen_result?;
        // 途中で止まった理由（GAP-106）は done イベントに載せ、確定がメッセージにも同じ値を残す。
        let (status, terminal) = if cancelled {
            let status = RunStatus::Cancelled;
            (status, StreamEventKind::Status { status })
        } else {
            let message_id = run.message_id;
            (
                RunStatus::Done,
                StreamEventKind::Done {
                    message_id,
                    stop_reason,
                },
            )
        };
        let finalized = self
            .store
            .finalize_run_with_ui(
                run_id,
                fencing,
                status,
                &content,
                None,
                Some(&terminal),
                &ui_bindings,
                snapshot,
            )
            .await?;
        // 確定した回答の検索に「検索し直し」「引用されなかった」の印を付ける。停止した回答は
        // 本文が途中なので、検索の回だけ付ける。
        if finalized {
            self.mark_answer_searches(&ctx, &run, &content, !cancelled, searches_since);
        }
        // 取りこぼし信号（#40）は done で確定した回答だけ（停止した回答は本文が途中）。書き込みは待たない。
        self.leave_retrieval_signal(finalized && !cancelled, &ctx, &run, &worker_sink, &content);
        Ok(())
    }

    /// 孤児回収 sweeper（定期）。
    async fn run_sweeper(self) {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            // リースの数倍を grace に（生きたワーカーを誤って failed 化しない）。
            let grace = self.config.lease_secs * 4;
            if let Err(e) = self.store.reap_orphaned_runs(grace).await {
                tracing::warn!(error = %e, "orphan sweeper error");
            }
        }
    }
}

/// run 行から発話ユーザーの [`AuthContext`] を再構築する（昇格しない）。
/// tenant_id が文字ポリシーに反するなら `None`（DB の値も信用しない）。
fn build_ctx(run: &ClaimedRun) -> Option<AuthContext> {
    let tenant = authz::TenantId::parse(run.tenant_id.as_str()).ok()?;
    Some(AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: run.actor.clone(),
            email: None,
            groups: Vec::new(),
            roles: Vec::new(),
            tenant_id: Some(run.tenant_id.clone()),
        },
        run.org.clone(),
        tenant,
    ))
}

/// [`ChatWorker::process_run`] の結果（ジョブを ack するか先送りするか）。
#[derive(Debug, Clone, Copy, PartialEq)]
enum RunOutcome {
    /// 確定した・既に終わっていた（ジョブは ack）。
    Settled,
    /// 別のワーカーが有効なリースを持つ未完了の run（ジョブは先送り・リースが切れたら取り直す）。
    /// `lease_left` は持ち主のリースの残り秒数。
    HeldElsewhere { lease_left: f64 },
}

/// 別のワーカーがリースを持つ run のジョブを、どれだけ先送りするか。
///
/// 持ち主のリースが切れる少し後（＋1 秒）。短すぎる見直し（順番待ちの間隔）を下限に、リースの
/// 長さを上限にする（時計のずれや異常な値で長く寝かせない）。
fn held_lease_defer(lease_left: f64, lease_secs: i64) -> Duration {
    let upper = Duration::from_secs(u64::try_from(lease_secs).unwrap_or(0)).max(QUEUE_WAIT_POLL);
    let wanted = Duration::try_from_secs_f64(lease_left.max(0.0) + 1.0).unwrap_or(upper);
    wanted.clamp(QUEUE_WAIT_POLL, upper)
}

/// ハートビートを、持ち主が抜けるときに止める。
struct HeartbeatGuard(tokio::task::JoinHandle<()>);

impl Drop for HeartbeatGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// ハートビートタスク（リース延長＋cancel 検知）。リース喪失/キャンセルで cancel フラグを立てる。
fn spawn_heartbeat(
    store: ChatStore,
    run_id: Uuid,
    fencing: i64,
    lease_secs: i64,
    cancel: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // リースの約 1/3 間隔で延長。
        let interval = Duration::from_secs(u64::try_from((lease_secs / 3).max(2)).unwrap_or(10));
        loop {
            tokio::time::sleep(interval).await;
            match store.heartbeat(run_id, fencing, lease_secs).await {
                Ok(Some(cancel_requested)) => {
                    if cancel_requested {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                // fencing 不一致 or 非 running → リース喪失。生成を止める。
                Ok(None) => {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                Err(e) => tracing::warn!(error = %e, "heartbeat error"),
            }
        }
    })
}

#[cfg(test)]
mod held_lease_tests {
    use super::*;

    #[test]
    fn held_lease_is_deferred_until_the_lease_ends_within_bounds() {
        // 残りの少し後まで寝かせる（数秒ごとに見直さない）。
        assert_eq!(held_lease_defer(20.0, 30), Duration::from_secs(21));
        // 切れかけ・切れている・負の値は、順番待ちの間隔を下限にする。
        assert_eq!(held_lease_defer(0.0, 30), QUEUE_WAIT_POLL);
        assert_eq!(held_lease_defer(-5.0, 30), QUEUE_WAIT_POLL);
        // リースの長さを上限にする（時計のずれ・異常な値で長く寝かせない）。
        assert_eq!(held_lease_defer(3_600.0, 30), Duration::from_secs(30));
        // 読めない値は切れているとみなし、すぐ見直す（長く寝かせない側に倒す）。
        assert_eq!(held_lease_defer(f64::NAN, 30), QUEUE_WAIT_POLL);
        assert_eq!(held_lease_defer(10.0, 0), QUEUE_WAIT_POLL);
    }
}
