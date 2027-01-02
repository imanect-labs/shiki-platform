//! shiki-agent-core — LLM↔ツールのループ（制約版）＋`Tool` トレイト。
//!
//! 設計の正本: docs/design.md §4.4、docs/roadmap/phase-3.md（Task 3.3/3.4/3.9）。
//!
//! - **ツールセット非依存**（[`Tool`] トレイトで差す）。Phase 3 は短ホライズン・安全ツールのみ
//!   （doc_search）。同じコアを Phase 4/5 でフルツール化できる構造。
//! - **エージェントモード時のみ作動**: 通常チャット（agent_mode OFF）は chat が llm-gateway を
//!   直叩きし、[`tools::run_doc_search`] を古典 RAG 注入に再利用する（ツールループ無し）。
//! - **ツール自動選択ポリシ**（Task 3.9）: 全ツール提示＋モデル自動選択。破壊/権限/高コスト系
//!   （`requires_confirmation()`）は事前許可が無ければ実行しない。
//! - **confused-deputy 防御**: ツールは常に発話ユーザーの `AuthContext` で権限判定する（昇格しない）。

// #[cfg(test)] は本番のみ厳格化する lint を許容する。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::pedantic
    )
)]

pub mod agent;
/// 元に戻せる圧縮をループにつなぐ。
pub(crate) mod agent_archive;
/// 圧縮の実行（会計・イベント）。
mod agent_compact;
/// 自律版の作業の作法と、最後の操作・未完了の計画の確かめ。
mod agent_completion;
pub(crate) mod agent_gate;
/// 予算超過でループを畳む直前の着地。
mod agent_land;
/// ステップ境界でモデルへ渡す観測（残り予算・空応答の催促）の組み立て。
mod agent_observation;
/// ツール呼び出しの回収・修復の配線と、結果への注記。
mod agent_repair;
pub(crate) mod agent_tools;
pub mod approval;
/// 元に戻せる圧縮（文脈から外した原本の保存先と読み戻しのメタツール）。
pub mod archive;
pub mod budget;
/// ツール呼び出しの回収・修復（小さいモデル向け）。
pub(crate) mod call_repair;
pub mod checkpoint;
pub mod cite;
/// LLM 要約によるコンテキスト圧縮。
pub mod compaction;
/// 要約係の LLM 呼び出し（自動・手動の圧縮で共有）。
pub(crate) mod compaction_llm;
/// 利用者の操作による会話の圧縮。
pub mod compaction_manual;
pub mod context;
pub mod context_replay;
pub mod context_usage;
pub mod event;
pub mod help_cite;
pub mod loop_detect;
pub mod plan;
pub mod profile;
/// 1 ステップのツール結果の総量の上限。
pub(crate) mod result_budget;
/// 回答単位の検索の結果（ゼロ件・少数件）と Langfuse の trace に付ける印。
pub mod retrieval_outcome;
/// 回答単位の検索の記録器と取りこぼし（suspected miss）の判定。
pub mod retrieval_signal;
pub mod tool;
/// tool search（遅延ツールを検索して読み込む `tool_search` メタツール）。
mod tool_search;
pub mod tools;
pub mod vocab;
pub mod workspace;

pub use agent::{run_agent, AgentStop, RunContext};
pub use approval::{ApprovalDecision, ApprovalPolicy, Approver};
pub use archive::{ArchiveKind, ArchivedItem, ContextArchive, InMemoryArchive};
pub use budget::{Budget, BudgetCheck, BudgetExtension, BudgetKind, Spent};
pub use checkpoint::Checkpoint;
pub use cite::CitationLedger;
pub use compaction::CompactionOptions;
pub use context_usage::{ContextCategory, ContextCategoryUsage, ContextUsage};
pub use event::{
    await_unless_cancelled, next_unless_cancelled, AgentError, AgentEvent, EventSink, NextDelta,
    RecoveryAction,
};
pub use plan::{Plan, Subtask, SubtaskStatus};
pub use profile::{
    AgentOptions, AgentOutcome, AgentProfile, HarnessAids, PreviewFilter, ToolSearchOptions,
    DEFAULT_PARALLEL_READ_TOOLS, DEFAULT_TOOL_SEARCH_MIN_DEFERRED_TOKENS,
};
pub use retrieval_signal::{
    cited_chunk_ids, judge, MissReason, RetrievalRecorder, RetrievalVerdict, SearchRecord,
    SearchSlot,
};
pub use tool::{
    ArtifactRef, ArtifactStore, AttachmentRef, AttachmentStore, Citation, CsvDraft, SlideDraft,
    Tool, ToolError, ToolOutcome, ToolUsage, WebSource,
};
pub use tool_search::CatalogSearch;
pub use tools::document_envelope;
pub use tools::{
    doc_context, run_doc_search, BrowserTool, CodeInterpreterTool, DocSearchResult, DocSearchTool,
    FsAppendTool, FsDeleteTool, FsEditTool, FsListTool, FsReadTool, FsWriteTool, GrepTool,
    QuoteCheckTool, ShellTool, SubagentLimits, SubagentTool, TranslateLimits, WebFetchTool,
    WebSearchTool, WebTranslateTool, MAX_NARROW_IDS,
};
pub use vocab::{MetaToolName, ToolLoading, ToolName, USER_SELECTABLE_TOOLS};
pub use workspace::{WorkspaceEntry, WorkspaceStore, WorkspaceWrite};
// サンドボックス契約を再輸出（chat は agent-core 経由で code_interpreter を配線する）。
// `SandboxBackend` は admin ポリシーで隔離ティアを選ぶ導線で chat 側が渡す。
pub use sandbox_client::egress_proxy::EgressProxy;
pub use sandbox_client::{Sandbox, SandboxBackend};

pub use tools::HelpSearchTool;
