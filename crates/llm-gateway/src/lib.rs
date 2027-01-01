//! shiki-llm-gateway — 自作 in-process LLM ゲートウェイ（単一チョークポイント）。
//!
//! 設計の正本: docs/design.md §4.5、docs/roadmap/phase-3.md Task 3.2、PIT-9（内部正規形）。
//!
//! - **内部正規形＝中立 content-block**（[`model`]・PIT-9 確定形）。text/thinking/tool_use/
//!   tool_result を一級市民に持ち、OpenAI 互換・Anthropic はアダプタ側で相互変換する。
//! - **プロバイダは OpenAI 互換ファースト**（APIキーで動く openai-compat＝vLLM もこれで賄う）。
//!   `LlmProvider` トレイトで Anthropic / Gemini / 複数 openai-compat を後から差し替え可能。
//! - **チョークポイント責務**（[`gateway::LlmGateway`]）: トークン会計（tenant_id+org・冪等キー・
//!   金額クリティカル）・Langfuse 計装（trace_id 起点）・リトライ/タイムアウト。別プロセス化しない。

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

pub mod accounting;
pub mod chatgpt;
pub mod config;
pub mod decision;
pub mod gateway;
pub mod health;
pub mod langfuse;
pub mod langfuse_store;
pub mod limits;
pub mod model;
pub mod provider;
pub mod providers;
mod retry;
pub mod structured;
mod telemetry;
pub mod tenant;
pub mod tool_loading;
pub mod usage_report;

pub use chatgpt::{
    ChatGptAccount, ChatGptConnection, ChatGptError, ChatGptModel, ChatGptSettings, ChatGptStatus,
    CHATGPT_PROVIDER_ID,
};
pub use config::{
    AutoConfig, DecisionTuning, GatewayConfig, LangfuseConfig, LlmTimeouts, Modality, ModelCatalog,
    ModelEntry, ProviderConfig, ProviderKind, ProviderLimit, UsageLimitsConfig,
    DEFAULT_PROVIDER_ID,
};
pub use decision::cache::{Decided, DecisionCache};
pub use decision::{
    decide_error_kind, Answer, ChoiceOption, DecideCall, DecideErrorKind, DecideFailure,
    DecideRequest, DecideResponse, DecisionMethod, DecisionProvider, Question, QuestionKind,
};
pub use gateway::TraceGate;
pub use gateway::{
    GenerationRecord, LlmGateway, ProviderInfo, UsageSource, WorkflowEditorSettings,
};
pub use model::{
    Block, Effort, GenerateRequest, ImageData, Message, ResponseFormat, Role, StopReason,
    StreamDelta, ToolDef, Usage,
};
pub use provider::{DeltaStream, LlmError, LlmProvider};
pub use structured::StructuredOutputMode;
pub use tenant::{
    ChoiceError, ModelChoice, ResolvedChoice, SettingsError, SettingsPatch, TenantLlmSettings,
    AUTO_MODEL, MODEL_CHOICE_DISABLED, MODEL_UNAVAILABLE, NO_MODEL,
};
/// 前のターンの作業記録（chat の履歴が user 発話の前に別ブロックで足す）の先頭の印。
///
/// 書式は chat が持つ。ここに置くのは、決定的 stub がこのブロックを利用者の発話として
/// 読まない（`search:` 等の先頭一致の駆動を崩さない）ために参照するから。
pub const WORK_LOG_MARK: &str = "[システムが付けた記録]";

/// 圧縮（コンパクション）の要約ブロックの先頭の目印（agent-core の圧縮が付ける）。
///
/// 要約は利用者メッセージの中に独立したテキストブロックとして入るが、利用者の発話ではない。
/// スタブプロバイダが「最後の利用者の発話」を読むときに除くため、ここに置く。
pub const SUMMARY_MARK: &str = "［これまでの作業の要約（文脈を空けるため自動で圧縮）］";
/// 本文が出力上限で切れたとき、続きを書かせる催促（agent-core が足す user 発話）の先頭の印。
///
/// 文言は agent-core が持つ。ここに置くのは、決定的 stub がこの発話を見分けて続きを返すため。
pub const CONTINUATION_MARK: &str = "[出力上限で中断]";
/// 応答が**思考だけで**出力上限に達したとき、思考を短くして手を進めさせる催促の印
/// （agent-core が最後のツール結果か user 発話へ書き足す）。置き場所の理由は [`CONTINUATION_MARK`] と同じ。
pub const THINKING_EXHAUSTED_MARK: &str = "[思考で出力上限]";
pub use usage_report::{UsageBreakdown, UsageDay, UsageFilter, UsageReport, UsageTotals};
