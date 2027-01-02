//! llm-gateway の**中立 content-block 正規形**（PIT-9 の確定形）。
//!
//! 内部型はプロバイダ非依存の block 列（`text` / `thinking` / `tool_use` / `tool_result`）で、
//! OpenAI 互換・Anthropic・Gemium はアダプタ側で相互変換する。Claude の tool_use / thinking を
//! 一級市民として持ち、最良モデルの機能を最小公倍数で削らない。`effort` も正規形に持ち、
//! 各アダプタが reasoning パラメータへ翻訳する（design §4.5）。

use serde::{Deserialize, Serialize};

/// LLM メッセージの役割。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// 中立 content-block。プロバイダ非依存の会話素片。
///
/// 直列化の形は [`BlockWire`]（作業記録だけが違う）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "BlockWire", into = "BlockWire")]
pub enum Block {
    /// 本文テキスト。
    Text { text: String },
    /// 前のターンの作業記録（ツールの呼び出しと結果の抜粋・chat の履歴が足す）。発話ではない。
    ///
    /// 発話の本文と取り違えないための種別で、書式は chat が持つ。プロバイダへは本文として送る
    /// （送る直前に [`GenerateRequest::lower_work_logs`] で [`Block::Text`] にする）。
    /// 保存の形は `text` のまま（`work_log: true` を添える）。種別を知らない版も本文として読め、
    /// 更新の途中や前の版へ戻したときも、保存した run をステップ境界から続けられる。
    WorkLog { text: String },
    /// 認可済みの添付画像。URLではなく、上限を確認した画像のbase64実体を渡す。
    Image {
        media_type: String,
        /// 呼び出し元が再読込するための参照。プロバイダへは送信しない。
        source_id: String,
        /// 実体は永続化せず、再開時に現在の権限で再読込する。
        data: ImageData,
    },
    /// 思考（extended thinking）。
    Thinking { text: String },
    /// モデルのツール呼び出し。
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// ツール実行結果（次ターンの入力として渡す）。
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        /// この結果で**読み込んだ遅延ツール**の名前（`tool_search` の結果・空が通常）。
        ///
        /// 非空のとき、プロバイダは参照をネイティブに表す（Anthropic の `tool_reference`）か、
        /// 当該ツールを以降の `tools` へ加えて名前を示す（OpenAI 互換）。`content` はどちらも
        /// できない場合（参照先が `tools` に無い等）のフォールバック表示。
        tool_references: Vec<String>,
    },
    /// プロバイダ固有の不透明な推論アイテム（OpenAI Responses の暗号化された reasoning 等）。
    /// 同じプロバイダへの次のツールのターンでそのまま送り返すためだけに持つ。中身は読まず、
    /// `provider` が一致しないアダプタは送らない（表示用の思考は [`Block::Thinking`]）。
    Reasoning {
        provider: String,
        item: serde_json::Value,
    },
}

/// [`Block`] の直列化の形（チェックポイント・ミニアプリの AI 呼び出し）。
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BlockWire {
    Text {
        text: String,
        /// [`Block::WorkLog`] の印。知らない版は読み飛ばす。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        work_log: bool,
    },
    Image {
        media_type: String,
        source_id: String,
        #[serde(skip)]
        data: ImageData,
    },
    Thinking {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_references: Vec<String>,
    },
    Reasoning {
        provider: String,
        item: serde_json::Value,
    },
}

impl From<BlockWire> for Block {
    fn from(w: BlockWire) -> Self {
        match w {
            BlockWire::Text {
                text,
                work_log: true,
            } => Block::WorkLog { text },
            BlockWire::Text {
                text,
                work_log: false,
            } => Block::Text { text },
            BlockWire::Image {
                media_type,
                source_id,
                data,
            } => Block::Image {
                media_type,
                source_id,
                data,
            },
            BlockWire::Thinking { text } => Block::Thinking { text },
            BlockWire::ToolUse { id, name, input } => Block::ToolUse { id, name, input },
            BlockWire::ToolResult {
                tool_use_id,
                content,
                is_error,
                tool_references,
            } => Block::ToolResult {
                tool_use_id,
                content,
                is_error,
                tool_references,
            },
            BlockWire::Reasoning { provider, item } => Block::Reasoning { provider, item },
        }
    }
}

impl From<Block> for BlockWire {
    fn from(b: Block) -> Self {
        match b {
            Block::Text { text } => BlockWire::Text {
                text,
                work_log: false,
            },
            Block::WorkLog { text } => BlockWire::Text {
                text,
                work_log: true,
            },
            Block::Image {
                media_type,
                source_id,
                data,
            } => BlockWire::Image {
                media_type,
                source_id,
                data,
            },
            Block::Thinking { text } => BlockWire::Thinking { text },
            Block::ToolUse { id, name, input } => BlockWire::ToolUse { id, name, input },
            Block::ToolResult {
                tool_use_id,
                content,
                is_error,
                tool_references,
            } => BlockWire::ToolResult {
                tool_use_id,
                content,
                is_error,
                tool_references,
            },
            Block::Reasoning { provider, item } => BlockWire::Reasoning { provider, item },
        }
    }
}

/// 画像実体はプロバイダ送信にだけ使い、Debug・チェックポイントへは出さない。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ImageData(pub std::sync::Arc<str>);

impl std::fmt::Debug for ImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[image data]")
    }
}

impl Block {
    /// 参照なしのツール結果（通常のツールはこれ）。
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Block::ToolResult {
            tool_use_id: tool_use_id.into(),
            content: content.into(),
            is_error,
            tool_references: Vec::new(),
        }
    }
}

/// 1 メッセージ（role ＋ block 列）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
}

impl Message {
    /// 単一テキストメッセージのショートカット。
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Message {
            role,
            content: vec![Block::Text { text: text.into() }],
        }
    }
}

/// ツール定義（モデルに提示する）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema（input）。
    pub input_schema: serde_json::Value,
    /// 遅延ロード（tool search で見つかるまで定義をモデルの文脈に載せない）。
    ///
    /// 定義そのものは毎回 `tools` に含める（検索結果の参照を展開するのに要る）。文脈へ
    /// 載るのは非遅延のものと、履歴中の [`Block::ToolResult::tool_references`] が指すものだけ。
    /// 写し方はアダプタが決める（[`crate::tool_loading`]）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub defer_loading: bool,
}

impl GenerateRequest {
    /// 作業記録を本文のブロックに変える。アダプタは作業記録を知らなくてよい
    /// （ゲートウェイがプロバイダへ渡す前に 1 度だけ呼ぶ）。
    pub(crate) fn lower_work_logs(&mut self) {
        for b in self.messages.iter_mut().flat_map(|m| &mut m.content) {
            if let Block::WorkLog { text } = b {
                *b = Block::Text {
                    text: std::mem::take(text),
                };
            }
        }
    }
}

impl ToolDef {
    /// 非遅延のツール定義。
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: serde_json::Value,
    ) -> Self {
        ToolDef {
            name: name.into(),
            description: description.into(),
            input_schema,
            defer_loading: false,
        }
    }
}

/// 思考強度の正規化（3 段階）。各アダプタが reasoning budget / thinking へ翻訳する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }

    /// 文字列から読む（`low` / `medium` / `high`・未知は `None`）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            _ => None,
        }
    }
}

/// 応答の形の指定（構造化出力・GAP-13）。プロバイダ差は gateway とアダプタが吸収する。
///
/// どう効かせるか（プロバイダの制約付きデコードに写すか、system の指示に落とすか）はカタログの
/// [`StructuredOutputMode`](crate::structured::StructuredOutputMode) で決まり、gateway の `stream` が
/// アダプタへ渡す前に整える（[`crate::structured::apply_mode`]）。**どのモードでも出力は検証されて
/// いない文字列として返る**ので、呼び出し側が本文をパースしてスキーマで検証する（正しさの正はそちら）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    /// JSON Schema に合う JSON オブジェクトを本文で返させる。`name` は OpenAI 互換の
    /// `json_schema.name`（Anthropic は使わない）。根は object（呼び出し側が保存時に検査する）。
    JsonSchema {
        name: String,
        schema: serde_json::Value,
    },
    /// JSON オブジェクトであることだけを求める（スキーマなし）。
    JsonObject,
}

/// 生成リクエスト（中立形）。プロバイダ差はアダプタが吸収する。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerateRequest {
    /// 論理モデル名（カタログ内・アダプタが実 ID へ写す）。空ならプロバイダ既定。
    #[serde(default)]
    pub model: Option<String>,
    /// トップレベル system プロンプト（Anthropic の top-level system 相当）。
    #[serde(default)]
    pub system: Option<String>,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// 温度（未指定はプロバイダ既定）。
    #[serde(default)]
    pub temperature: Option<f32>,
    /// 会話（スレッド）ごとに安定した ID。プロバイダのルーティングとプロンプトキャッシュの
    /// 手がかりにだけ使う（認可・課金には使わない）。使わないプロバイダは無視する。
    #[serde(default)]
    pub session_id: Option<String>,
    /// 応答の形（構造化出力）。`None` は自由な本文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
}

impl GenerateRequest {
    /// 最小構成（messages のみ）のリクエストを作る。
    pub fn new(messages: Vec<Message>) -> Self {
        GenerateRequest {
            model: None,
            system: None,
            messages,
            tools: Vec::new(),
            effort: None,
            max_tokens: None,
            temperature: None,
            session_id: None,
            response_format: None,
        }
    }
}

/// トークン使用量（会計の素）。
///
/// **`prompt_tokens` はキャッシュ分を含む入力トークンの総数**（OpenAI 互換の `prompt_tokens`・
/// Responses の `input_tokens` と同じ定義）。Anthropic の `input_tokens` はキャッシュの読み出し・
/// 書き込みを含まないので、アダプタが足し合わせてこの定義に揃える（#581）。
/// `cache_read_tokens` / `cache_write_tokens` は `prompt_tokens` の内訳で、残り
/// （[`Self::uncached_prompt_tokens`]）が定価の入力になる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// `prompt_tokens` のうちプロンプトキャッシュから読み出した分。
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// `prompt_tokens` のうちプロンプトキャッシュへ書き込んだ分（Anthropic・OpenRouter が報告する）。
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    /// キャッシュを使わなかった（定価の）入力トークン数。
    ///
    /// 内訳の合計が総数を超える矛盾した報告でも負にしない（0 で止める）。
    #[must_use]
    pub const fn uncached_prompt_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_sub(
            self.cache_read_tokens
                .saturating_add(self.cache_write_tokens),
        )
    }

    /// 内訳を総数の内側へ収めたもの（読み出し → 書き込みの順に、残りの入力で頭打ちにする）。
    ///
    /// プロバイダが内訳の合計 ＞ 総数という矛盾した値を返しても、会計の行（`prompt_tokens` ≧
    /// 内訳の合計）と金額を過大にしない。整合した報告はそのまま返る。
    #[must_use]
    pub fn normalized(self) -> Self {
        let read = self.cache_read_tokens.min(self.prompt_tokens);
        let write = self
            .cache_write_tokens
            .min(self.prompt_tokens.saturating_sub(read));
        Usage {
            cache_read_tokens: read,
            cache_write_tokens: write,
            ..self
        }
    }
}

/// 停止理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// 自然終了。
    EndTurn,
    /// ツール呼び出しで停止（ループ継続点）。
    ToolUse,
    /// max_tokens 到達。
    MaxTokens,
    /// プロバイダの安全分類器などによる拒否（Anthropic の `stop_reason: "refusal"`・OpenAI 互換の
    /// `refusal`／`finish_reason: "content_filter"`）。本文は求めた形に合わないことがある。
    Refusal,
    /// その他/未知。
    Other,
}

/// ストリーミングの差分イベント（中立形）。アダプタが各プロバイダの SSE から写す。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamDelta {
    /// 本文テキストの差分。
    TextDelta { text: String },
    /// 思考テキストの差分。
    ThinkingDelta { text: String },
    /// ツール呼び出し開始（id/name 確定）。
    ToolUseStart { id: String, name: String },
    /// ツール入力 JSON の差分（部分 JSON 文字列）。
    ToolUseInputDelta { id: String, partial_json: String },
    /// ツール呼び出し完了（累積した入力 JSON）。
    ToolUseStop {
        id: String,
        input: serde_json::Value,
    },
    /// プロバイダ固有の不透明な推論アイテム（[`Block::Reasoning`] として履歴へ積む）。
    ReasoningItem {
        provider: String,
        item: serde_json::Value,
    },
    /// ストリーム完了（停止理由＋使用量）。
    Done {
        stop_reason: StopReason,
        usage: Usage,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 種別を知らない版の型（`type` と `text` だけを読む）でも、作業記録を本文として読める。
    #[test]
    fn work_logs_are_stored_as_text_older_readers_understand() {
        #[derive(Deserialize, PartialEq, Debug)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum OldBlock {
            Text { text: String },
        }
        let log = Block::WorkLog {
            text: "記録".into(),
        };
        let json = serde_json::to_value(&log).expect("直列化");
        assert_eq!(
            json,
            serde_json::json!({"type": "text", "text": "記録", "work_log": true})
        );
        assert_eq!(
            serde_json::from_value::<OldBlock>(json.clone()).expect("旧版の型で読む"),
            OldBlock::Text {
                text: "記録".into()
            }
        );
        assert_eq!(serde_json::from_value::<Block>(json).expect("復元"), log);
    }

    /// 作業記録のほかは、直列化の形が今までと同じ。
    #[test]
    fn other_blocks_keep_their_stored_form() {
        for json in [
            serde_json::json!({"type": "text", "text": "a"}),
            serde_json::json!({"type": "image", "media_type": "image/png", "source_id": "s"}),
            serde_json::json!({"type": "thinking", "text": "a"}),
            serde_json::json!({"type": "tool_use", "id": "i", "name": "n", "input": {"a": 1}}),
            serde_json::json!({"type": "tool_result", "tool_use_id": "i", "content": "c", "is_error": true}),
            serde_json::json!({"type": "tool_result", "tool_use_id": "i", "content": "c", "is_error": false, "tool_references": ["t"]}),
            serde_json::json!({"type": "reasoning", "provider": "p", "item": {"a": 1}}),
        ] {
            let block: Block = serde_json::from_value(json.clone()).expect("読む");
            assert_eq!(serde_json::to_value(&block).expect("書く"), json);
        }
        // 省ける欄が無くても読める。
        let block: Block = serde_json::from_value(
            serde_json::json!({"type": "tool_result", "tool_use_id": "i", "content": "c"}),
        )
        .expect("読む");
        assert_eq!(block, Block::tool_result("i", "c", false));
    }

    #[test]
    fn work_logs_are_sent_as_text_in_place() {
        let mut req = GenerateRequest::new(vec![Message {
            role: Role::User,
            content: vec![
                Block::WorkLog {
                    text: "記録".into(),
                },
                Block::Text {
                    text: "続けて".into(),
                },
            ],
        }]);
        req.lower_work_logs();
        assert_eq!(
            req.messages[0].content,
            [
                Block::Text {
                    text: "記録".into()
                },
                Block::Text {
                    text: "続けて".into()
                },
            ]
        );
    }
}
