//! ワークフロー語彙の単一ソース（Single Source of Truth・Task 10.1a）。
//!
//! ノード type・スコープ・イベント source・run イベント種を Rust enum で**閉じた集合**として
//! 定義し、`#[derive(TS)]` で TypeScript 型を生成する。保存時検証 V3 はこの閉集合
//! （の Stage で有効な部分集合）へ IR を照合し、ハルシネーション境界を貫く。
//!
//! authz の `vocab.rs`（Relation/ObjectType）と同型の設計。enum は将来ノードを含む
//! **全語彙を先行定義**し（issue #180・serde 名＝IR/TS 表現を先に確定して後方互換性を固定）、
//! 現ステージで有効化する部分集合は `available_stage_a()` が返す。
//! 未実装 variant の IR は V3 が「Stage A では未対応」として保存を拒否する。

mod agent_tool;
mod catalog;
mod event_catalog;
mod node_type;
mod run_info;
mod scope;

pub use agent_tool::{
    agent_tool_catalog, AgentTool, AgentToolCatalogEntry, AGENT_DURATION_RANGE_SEC,
    DEFAULT_AGENT_DURATION_SEC, DEFAULT_AGENT_STEPS, DEFAULT_READ_WINDOW_CHARS, MAX_AGENT_STEPS,
    MAX_CODE_BYTES, MAX_CODE_STDOUT_BYTES, MAX_CONTEXT_BYTES, MAX_EGRESS_HOSTS,
    MAX_INSTRUCTION_BYTES, MAX_QUERY_CHARS, MAX_READ_WINDOW_CHARS, MAX_SEARCH_SNIPPET_CHARS,
    MAX_SEARCH_TOP_K, MAX_TOOL_RESULT_CHARS, MAX_URL_CHARS, MAX_WEB_RESULTS,
};
pub use catalog::{
    approval_ports, node_catalog, step_cache, step_timeout_limits, IdempotencyClass,
    NodeCatalogEntry, NodeCategory, OutputField, PortRule,
};
pub(crate) use catalog::{label_ja, output_port_rule};
pub use event_catalog::{
    event_catalog, payload_fields, DataChangePayload, EventCatalogEntry, EventPayloadField,
    StorageWritePayload, WebhookPayload, MAX_DATA_PAYLOAD_BYTES,
};
pub use node_type::NodeType;
pub use run_info::{run_info, started_by, RunInfoField, RUN_INFO_FIELDS, RUN_INFO_TIMEZONE};
pub use scope::Scope;

/// 「ファイルを読む」が PDF・Office の本文を読む字数の上限（D-111）。超えた分は結果に入れず、`truncated` を true に
/// する。文章のファイルの中身は切らない。画面の注記もこの値から出す（`workflow-catalog.ts` に書き出す）。
///
/// 10 万字は、日本語の A4 でおよそ 100 ページ分。後ろの「AI に聞く」に渡しても、一度に読める量に収まる大きさにした。
pub const STORAGE_READ_MAX_DOCUMENT_CHARS: u32 = 100_000;

/// 「フォルダ一覧」（storage.list・script の `Shiki.storage.list`・AI エージェントの道具）が一度に返す件数の上限
/// （BUG-180）。多いときは名前の順で先頭のこの件数だけを返し、結果の `truncated` を true にする（黙って切らない・
/// BUG-149 の `data.list_tables` と同じ）。画面の注記もこの値から出す（`workflow-catalog.ts` に書き出す）。
pub const STORAGE_LIST_MAX_ITEMS: usize = 100;

/// 「フォルダ一覧」の続きの位置（`cursor`・前の結果の `next_cursor`）の字数の上限（D-131）。続きの位置は API が作る
/// 不透明な暗号文で、これより長い値は読めない位置として断る（AI エージェントの道具の入力の上限にも使う）。
pub const STORAGE_LIST_MAX_CURSOR_CHARS: usize = 4_096;

/// variant と serde/IR 名の対応を単一定義から生成する（as_str/parse の乖離を構造的に防ぐ）。
macro_rules! vocab_enum {
    (
        $(#[$attr:meta])*
        $vis:vis enum $enum_name:ident {
            $( $(#[$vattr:meta])* $variant:ident => $name:literal, )+
        }
    ) => {
        $(#[$attr])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash,
            serde::Serialize, serde::Deserialize, ts_rs::TS,
        )]
        #[ts(export)]
        $vis enum $enum_name {
            $( $(#[$vattr])* #[serde(rename = $name)] $variant, )+
        }

        impl $enum_name {
            /// serde/IR/DB/TS で共通の文字列表現（ドット表記）。
            $vis const fn as_str(self) -> &'static str {
                match self { $( Self::$variant => $name, )+ }
            }

            /// 文字列から閉集合へ（未知は None）。
            $vis fn parse(s: &str) -> Option<Self> {
                match s { $( $name => Some(Self::$variant), )+ _ => None }
            }

            /// 全 variant（カタログ列挙・roundtrip テスト用）。
            $vis const ALL: &'static [$enum_name] = &[ $( Self::$variant, )+ ];
        }
    };
}
pub(crate) use vocab_enum;

vocab_enum! {
    /// イベントトリガの source 閉集合（Stage A は storage.write とデータ変更の 3 種が有効）。
    pub enum EventSource {
        StorageWrite => "storage.write",
        DataRecordCreated => "data.record.created",
        DataRecordUpdated => "data.record.updated",
        DataTransition => "data.transition",
        // ---- 将来予約（issue #180）----
        /// event.publish ノードが発行するカスタムイベントの購読。
        EventCustom => "event.custom",
        /// 外部システムからの webhook 受信（受け口・署名・冪等の正は engine.md §5.7・GAP-21）。
        WebhookReceived => "webhook.received",
    }
}

impl EventSource {
    /// Stage A で有効な source（storage.write とデータ変更の 3 種・GAP-07 を前倒し・D-1。外部からの呼び出し・GAP-21）。
    pub fn available_stage_a(self) -> bool {
        matches!(
            self,
            EventSource::StorageWrite
                | EventSource::DataRecordCreated
                | EventSource::DataRecordUpdated
                | EventSource::DataTransition
                | EventSource::WebhookReceived
        )
    }

    /// wait(event) で待てる source か（トリガで使える source のうち、外部からの呼び出しを除く）。
    ///
    /// 実行の途中で外部の呼び出しを待つ形はまだ無い（#1476）。`webhook.received` は受け口がトリガを起こすだけで、
    /// 待っている run へは届けない（ir.md §6.5）。
    pub fn waitable(self) -> bool {
        self.available_stage_a() && self != EventSource::WebhookReceived
    }

    /// データ変更の source か（scope は `{ "table": "<uuid>" }`・見え方は data の `change_event_view`）。
    pub fn is_data(self) -> bool {
        matches!(
            self,
            EventSource::DataRecordCreated
                | EventSource::DataRecordUpdated
                | EventSource::DataTransition
        )
    }
}

vocab_enum! {
    /// run_event の種（engine.md §3.3・resume を含む）。DB の run_event.kind に書く値と一致。
    pub enum RunEventKind {
        RunStarted => "run.started",
        StepReady => "step.ready",
        StepStarted => "step.started",
        StepSucceeded => "step.succeeded",
        StepFailed => "step.failed",
        StepRetrying => "step.retrying",
        StepSkipped => "step.skipped",
        StepWaiting => "step.waiting",
        StepWoken => "step.woken",
        RunSucceeded => "run.succeeded",
        RunFailed => "run.failed",
        RunCancelled => "run.cancelled",
        /// 失敗 step からの再開（engine.md §11.4・Task 10.14）。
        RunResumed => "run.resumed",
    }
}

/// ノード type が要求するスコープ（scope_ceiling 交差・能力ゲートウェイが検証）。
///
/// 能力ノードの type 名は能力 API（HostCall api）名と同一文字列に揃えてあるため、
/// 対応表は [`Scope::for_api`] に単一化し、ここは委譲のみ（対応表の重複を持たない）。
/// 制御ノード・transform.*・debug.log・llm/ai/agent/script/skill 系が `None` になる
/// 理由は [`Scope::for_api`] のドキュメントを参照。
pub fn required_scope(node: NodeType) -> Option<Scope> {
    Scope::for_api(node.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_vocab() {
        for n in NodeType::ALL {
            assert_eq!(NodeType::parse(n.as_str()), Some(*n));
        }
        for s in Scope::ALL {
            assert_eq!(Scope::parse(s.as_str()), Some(*s));
        }
        for e in EventSource::ALL {
            assert_eq!(EventSource::parse(e.as_str()), Some(*e));
        }
        assert_eq!(NodeType::parse("bogus.node"), None);
        assert_eq!(Scope::parse("bogus.scope"), None);
    }

    #[test]
    fn scope_stage_a_subset() {
        assert!(Scope::StorageRead.available_stage_a());
        assert!(Scope::DataRead.available_stage_a());
        assert!(Scope::DataWrite.available_stage_a());
        // 人へのお知らせ（承認の依頼を含む）は human.approval のために解禁した（D-25）。
        assert!(Scope::NotifySend.available_stage_a());
        assert!(!Scope::SheetRead.available_stage_a());
        // エージェントの道具（doc.read・code.run）のために解禁した（D-29・BUG-6）。ノードは予約のまま。
        assert!(Scope::DocRead.available_stage_a());
        assert!(Scope::SandboxExec.available_stage_a());
        assert!(!NodeType::SandboxExec.available_stage_a());
        assert!(!NodeType::DocRead.available_stage_a());
    }

    #[test]
    fn event_source_stage_a() {
        assert!(EventSource::StorageWrite.available_stage_a());
        assert!(EventSource::DataRecordCreated.available_stage_a());
        assert!(EventSource::DataRecordUpdated.available_stage_a());
        assert!(EventSource::DataTransition.available_stage_a());
        assert!(EventSource::DataTransition.is_data());
        assert!(!EventSource::StorageWrite.is_data());
        assert!(!EventSource::EventCustom.available_stage_a());
        assert!(EventSource::WebhookReceived.available_stage_a());
        assert!(!EventSource::WebhookReceived.waitable());
        assert!(EventSource::StorageWrite.waitable());
        assert!(EventSource::DataTransition.waitable());
    }

    #[test]
    fn required_scope_mapping() {
        assert_eq!(
            required_scope(NodeType::StorageWrite),
            Some(Scope::StorageWrite)
        );
        assert_eq!(required_scope(NodeType::RagSearch), Some(Scope::RagQuery));
        assert_eq!(required_scope(NodeType::DataQuery), Some(Scope::DataRead));
        for nt in [
            NodeType::DataRecordCreate,
            NodeType::DataRecordUpdate,
            NodeType::DataRecordUpsert,
            NodeType::DataRecordDelete,
            NodeType::DataTransition,
            NodeType::DataBulkUpsert,
        ] {
            assert_eq!(
                required_scope(nt),
                Some(Scope::DataWrite),
                "{}",
                nt.as_str()
            );
        }
        // script の Shiki.data.*（HostCall api 名）も同じ表で引く（未マップは fail-closed で拒否）。
        assert_eq!(Scope::for_api("data.list_tables"), Some(Scope::DataRead));
        assert_eq!(Scope::for_api("data.create"), Some(Scope::DataWrite));
        assert_eq!(Scope::for_api("data.update"), Some(Scope::DataWrite));
        assert_eq!(
            required_scope(NodeType::HumanApproval),
            Some(Scope::NotifySend)
        );
        assert_eq!(
            required_scope(NodeType::WorkflowCall),
            Some(Scope::WorkflowStart)
        );
        assert_eq!(
            required_scope(NodeType::SandboxExec),
            Some(Scope::SandboxExec)
        );
        assert_eq!(required_scope(NodeType::ControlBranch), None);
        assert_eq!(required_scope(NodeType::ScriptRun), None);
        assert_eq!(required_scope(NodeType::TransformTemplate), None);
        assert_eq!(required_scope(NodeType::AiOcr), None);
    }

    #[test]
    fn serde_snake_dotted() {
        assert_eq!(
            serde_json::to_string(&NodeType::StorageWrite).unwrap(),
            "\"storage.write\""
        );
        let n: NodeType = serde_json::from_str("\"control.map\"").unwrap();
        assert_eq!(n, NodeType::ControlMap);
        assert!(serde_json::from_str::<NodeType>("\"unknown\"").is_err());
        assert_eq!(
            serde_json::to_string(&RunEventKind::RunStarted).unwrap(),
            "\"run.started\""
        );
    }
}
