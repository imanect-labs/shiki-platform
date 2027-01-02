//! `Tool` トレイト（ツールセット非依存の差し込み点）と関連型。
//!
//! agent-core は LLM↔ツールのループだけを担い、具体ツール（doc_search 等）はこのトレイト裏で
//! 差す。Phase 4/5 でフルツール（shell/CRUD）化するときも同じコアを使う。

use authz::AuthContext;
use serde::{Deserialize, Serialize};

/// ツール実行の引用（doc_search のチャンク・web_search / web_fetch のページ。UI の citation ブロックへ）。
/// フロント `chat-api.ts` / `chat::Citation` と同型のフィールドを持つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Citation {
    /// 応答内の通し番号（本文の `[n]`）。ループの [`crate::cite::CitationLedger`] が振る。
    /// 0 は未採番（ツールが返した直後・旧データ）。
    #[serde(default)]
    pub cite_id: u32,
    pub node_id: String,
    pub chunk_id: String,
    pub snippet: String,
    #[serde(default)]
    pub page: Option<i32>,
    #[serde(default)]
    pub heading_path: Vec<String>,
    pub score: f32,
    /// 引用時点のファイルの版（`doc_block` を引く鍵・#508）。
    #[serde(default)]
    pub version: Option<i64>,
    /// `doc_block` 上の範囲。位置情報を持たない旧インデックスは None。
    #[serde(default)]
    pub anchor: Option<rag::Anchor>,
    /// 元エディタで探すための一節。
    #[serde(default)]
    pub quote: Option<rag::TextQuote>,
    /// PDF のページ上の枠（PDF 以外は空）。
    #[serde(default)]
    pub boxes: Vec<rag::PageBox>,
    /// Web の出典（web_search / web_fetch）。社内文書の引用は None（`node_id` を持つ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<WebSource>,
}

/// Web の出典（公開 web のページ）。社内文書と同じ台帳で番号を振る（#891）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSource {
    /// ページの URL（http/https のみ・断片は落とす）。
    pub url: String,
    /// ページのタイトル（取得先が付けた値。無ければ空）。
    pub title: String,
}

/// 抜粋の上限（文字）。取得したページは丸ごと持たない（UI のカードに出す分だけ）。
const WEB_SNIPPET_MAX_CHARS: usize = 400;

impl Citation {
    /// Web のページを指す引用（番号は未採番。ループの台帳が振る）。
    ///
    /// http/https 以外の URL は引用にしない（`javascript:` 等を UI のリンクにさせない）。
    /// 同じページは検索結果でも取得でも同じ引用（`chunk_id`）になり、同じ番号を使い回す。
    #[must_use]
    pub fn web(url: &str, title: &str, snippet: &str) -> Option<Self> {
        let mut parsed = url::Url::parse(url.trim()).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return None;
        }
        parsed.set_fragment(None);
        let url = parsed.to_string();
        let snippet = snippet.trim();
        let snippet = match snippet.char_indices().nth(WEB_SNIPPET_MAX_CHARS) {
            Some((at, _)) => format!("{}…", &snippet[..at]),
            None => snippet.to_string(),
        };
        Some(Citation {
            cite_id: 0,
            node_id: String::new(),
            chunk_id: format!("web:{url}"),
            snippet,
            page: None,
            heading_path: Vec::new(),
            score: 0.0,
            version: None,
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            web: Some(WebSource {
                url,
                title: title.trim().to_string(),
            }),
        })
    }
}

/// ツール実行のエラー。
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// 呼び出し不正（入力パース失敗・必須欠落）。
    #[error("invalid tool input: {0}")]
    Invalid(String),
    /// 依存サービス（RAG 等）の一時障害。
    #[error("tool unavailable: {0}")]
    Unavailable(String),
    /// 内部エラー。
    #[error("tool internal error: {0}")]
    Internal(String),
}

/// ツールが保存した成果物への参照（ストレージ node 参照のみ・実体二重持ち無し）。
/// chat 側で `ContentBlock::FileRef` / SSE `file_ref` イベントへ写す（Task 4.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    /// 保存先の storage node id。
    pub node_id: String,
    /// 表示ファイル名。
    pub name: String,
}

/// 未保存の下書きスライド（save_slide の下書き確定型・Task 11.3）。
/// `content` は正規化スライド JSON（`{version, meta, slides}`）を文字列で持つ
/// （note_drafts の `{name, markdown}` と同型のキー＝name 識別・chat 側で slide_draft ブロックへ写る）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlideDraft {
    /// 下書き名（`.slide` なし・会話内の識別キー兼表示名）。
    pub name: String,
    /// 正規化スライド JSON 文字列（サニタイズ済みが正規形・PIT-40）。
    pub content: String,
    /// AI が指定した保存先フォルダの id か `"root"`（保存ダイアログの初期値にするだけ・
    /// 確定は人・#942）。`None` は指定なし（前回の指定を保つ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// 未保存の下書き CSV（save_csv の下書き確定型・Task 11.11）。
/// `csv` は CSV 本文（ヘッダ行＋データ行）を文字列で持つ（note_drafts の `{name, markdown}` と
/// 同型のキー＝name 識別・chat 側で csv_draft ブロックへ写る）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvDraft {
    /// 下書き名（`.csv` なし・会話内の識別キー兼表示名）。
    pub name: String,
    /// CSV 本文（ヘッダ行＋データ行）。
    pub csv: String,
    /// AI が指定した保存先フォルダの id か `"root"`（保存ダイアログの初期値にするだけ・
    /// 確定は人・#942）。`None` は指定なし（前回の指定を保つ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// 実検索の成功直後だけ発行する内部証拠。本文・クエリは含めない。
#[derive(Debug, Clone, PartialEq)]
pub struct HelpSearchReceipt {
    pub hit_count: u32,
    pub corpus_versions: Vec<String>,
    pub chunk_ids: Vec<String>,
}

/// ツール実行結果。`content` はモデルへ返すテキスト、`citations` は UI 引用へ。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    /// モデルが読む観測テキスト（tool_result の content）。
    pub content: String,
    /// UI へ流す引用（doc_search のみ・他ツールは空）。
    pub citations: Vec<Citation>,
    pub bug_report_draft: Option<(String, i64)>,
    pub help_search_receipt: Option<HelpSearchReceipt>,
    pub help_citations: Vec<crate::help_cite::HelpCitation>,
    /// ツールが保存した成果物（code_interpreter のみ・他ツールは空）。
    pub artifacts: Vec<ArtifactRef>,
    /// 保存済みワークフローへの参照（emit_workflow のみ・Task 10.13）。
    /// `{id, name, display_name, version}` の JSON。**保存パイプライン（V1〜V7）を通過し
    /// artifact 化されたもののみ**を入れること（chat 側で workflow_ref ブロックへ写る）。
    pub workflow_refs: Vec<serde_json::Value>,
    /// 保存済みノートへの参照（save_note のみ・Task 11P.5）。
    /// `{id, name}` の JSON。**StorageService へ作成済みのノードのみ**を入れること
    /// （chat 側で note_ref ブロックへ写る）。
    pub note_refs: Vec<serde_json::Value>,
    /// 未保存の下書きノート（save_note の下書き確定型・issue #282）。
    /// `{name, markdown}` の JSON。**まだ StorageService へ作成していない**下書き本文を入れる
    /// （chat 側で note_draft ブロックへ写り、フロントが下書きノート画面で詰めてから確定保存する）。
    pub note_drafts: Vec<serde_json::Value>,
    /// 未保存の下書きスライド（save_slide の下書き確定型・Task 11.3）。
    /// **まだ StorageService へ作成していない**下書きスライドを入れる（chat 側で slide_draft
    /// ブロックへ写り、フロントが下書きスライド画面で詰めてから「ドライブに保存」で確定する）。
    pub slide_drafts: Vec<SlideDraft>,
    /// 未保存の下書き CSV（save_csv の下書き確定型・Task 11.11）。
    /// **まだ StorageService へ作成していない**下書き CSV を入れる（chat 側で csv_draft
    /// ブロックへ写り、フロントが下書き CSV 画面で詰めてから「ドライブに保存」で確定する）。
    pub csv_drafts: Vec<CsvDraft>,
    /// 未保存の下書きスキル（save_skill の下書き確定型・#919）。
    /// `{name, skill}` の JSON（skill = SkillBody 相当・保存時検証を通したもの）。**まだ artifact
    /// として保存していない**下書きを入れる（chat 側で skill_draft ブロックへ写り、フロントが
    /// スキルエディタで詰めてから人が保存する）。
    pub skill_drafts: Vec<serde_json::Value>,
    /// AI が作成/編集した文書への参照（#381）。
    /// `{id, name, kind, version}` の JSON。**StorageService へ作成済み/編集済みのノードのみ**
    /// を入れる（chat 側で document_ref ブロックへ写り、成果物への導線カードになる）。
    /// 作成系（save_document / save_sheet）と編集系（office.* / document.edit / csv.patch）が共有する。
    pub document_refs: Vec<serde_json::Value>,
    /// AI が作った・直したテーブル・保存ビュー・ミニアプリ・ワークフローへの参照（D-204・T02）。
    /// `{kind, id, name, version}` の JSON（kind は chat の `BuilderKind`・chat の `builder_obs` が組む）。
    /// **保存に成功し、発話ユーザーが読めるものだけ**を入れる（chat 側で builder_ref ブロックへ写り、
    /// 参照カードになる）。ドライブのノードはここへ入れない（[`Self::document_refs`] の契約）。
    pub builder_refs: Vec<serde_json::Value>,
    /// skill ツールの発動記録（skill のみ・他ツールは空・#344 Task 10.11）。
    /// `{skill_id, skill_version, name}` の JSON。**発話ユーザー権限で解決に成功した**発動のみ
    /// を入れる（run イベントへ append され「何をいつ適用したか」の完全な列が残る＝監査・再現性）。
    pub skill_invocations: Vec<serde_json::Value>,
    /// サブエージェント委譲の記録（`subagent` のみ・他ツールは空・#391）。
    /// `{objective, boundary, steps, tool_calls, tokens}` の JSON。**監査と再現性のため**に
    /// run イベントへ append される（`message.content` へは projection しない＝親の履歴を汚さない）。
    pub subagent_runs: Vec<serde_json::Value>,
    /// ページの訳文（`web_translate` のみ・設計メモ web-translate §4.6）。
    /// `{source_url, title, target_lang, markdown, failed_chunks, …}` の JSON。chat 側で
    /// translation ブロックへ写り、**訳文はモデルの履歴へ戻さない**（履歴には 1 行の要約だけ）。
    pub translations: Vec<serde_json::Value>,
    /// ツールの内側で起きた LLM 消費（`subagent`・`web_translate`・#391）。
    /// ループが親の [`Spent`](crate::budget::Spent) へ `add_external` で積む。
    pub usage: Option<ToolUsage>,
    /// 実行がエラーだったか（tool_result.is_error）。
    pub is_error: bool,
}

/// ツール内部で起きた LLM 消費（親の予算へ積む・#391）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToolUsage {
    /// 課金の累計（親のコスト会計へ積む）。
    pub tokens: u64,
    /// 新規ぶんの累計（親の**上限判定**へ積む・`Spent::fresh_tokens`）。
    pub fresh_tokens: u64,
    pub cost_usd_micros: i64,
}

impl ToolOutcome {
    /// 通常の成功結果。
    pub fn ok(content: impl Into<String>) -> Self {
        ToolOutcome {
            content: content.into(),
            citations: Vec::new(),
            bug_report_draft: None,
            help_search_receipt: None,
            help_citations: Vec::new(),
            artifacts: Vec::new(),
            workflow_refs: Vec::new(),
            note_refs: Vec::new(),
            note_drafts: Vec::new(),
            slide_drafts: Vec::new(),
            csv_drafts: Vec::new(),
            skill_drafts: Vec::new(),
            document_refs: Vec::new(),
            builder_refs: Vec::new(),
            skill_invocations: Vec::new(),
            subagent_runs: Vec::new(),
            translations: Vec::new(),
            usage: None,
            is_error: false,
        }
    }

    /// エラー結果（モデルに観測させて回復させる）。
    pub fn error(content: impl Into<String>) -> Self {
        ToolOutcome {
            content: content.into(),
            citations: Vec::new(),
            bug_report_draft: None,
            help_search_receipt: None,
            help_citations: Vec::new(),
            artifacts: Vec::new(),
            workflow_refs: Vec::new(),
            note_refs: Vec::new(),
            note_drafts: Vec::new(),
            slide_drafts: Vec::new(),
            csv_drafts: Vec::new(),
            skill_drafts: Vec::new(),
            document_refs: Vec::new(),
            builder_refs: Vec::new(),
            skill_invocations: Vec::new(),
            subagent_runs: Vec::new(),
            translations: Vec::new(),
            usage: None,
            is_error: true,
        }
    }
}

/// ツール成果物の保存先（差し替え点）。
///
/// 実装は shiki-server 側で `StorageService::write_file_internal` に配線する（発話ユーザーの
/// `AuthContext` で保存＝confused-deputy 回避）。agent-core はストレージ実装に依存せず、
/// テストではフェイクを差す。
#[async_trait::async_trait]
pub trait ArtifactStore: Send + Sync {
    /// バイト列を発話ユーザー権限で保存し、参照を返す。
    async fn save(
        &self,
        ctx: &AuthContext,
        name: &str,
        bytes: Vec<u8>,
        content_type: &str,
        trace_id: Option<&str>,
    ) -> Result<ArtifactRef, ToolError>;
}

/// 会話に添付されたファイル 1 件（storage node 参照のみ・実体二重持ち無し）。
///
/// chat の `ContentBlock::FileRef` と同型。`code_interpreter` はこれを guest の
/// `/workspace/<name>` へ seed する（#379）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRef {
    /// storage node id。
    pub node_id: String,
    /// 表示ファイル名（guest 上のファイル名にもなる）。
    pub name: String,
}

/// 添付ファイルの実体取得（差し替え点・#379）。
///
/// 実装は shiki-server 側で `StorageService`（認可・監査の単一チョークポイント）へ配線する。
/// 読み取りは**発話ユーザーの `AuthContext`** で行い昇格しない（confused-deputy 回避）。
#[async_trait::async_trait]
pub trait AttachmentStore: Send + Sync {
    /// 添付の実体を読む。`max_bytes` を超えるものは [`ToolError::Invalid`] で断る
    /// （サンドボックスへの巨大コピーを実体取得**前**に構造的に防ぐ）。
    async fn read(
        &self,
        ctx: &AuthContext,
        node_id: &str,
        max_bytes: u64,
        trace_id: Option<&str>,
    ) -> Result<Vec<u8>, ToolError>;
}

/// 承認の前の検査の結果（[`Tool::prepare`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    /// モデルの入力のまま進める（検査しないツールの既定）。
    AsIs,
    /// 検査に通った。承認要求にも実行にも、モデルの入力の代わりに**確定した入力**を使う
    /// （承認する人が見た中身と、実行する中身が同じになる）。
    Ready(serde_json::Value),
    /// 検査に落ちた。承認を求めず、実行もせず、この結果をモデルへ返して直させる。
    Refused(Box<ToolOutcome>),
}

/// ツール（LLM に提示し、モデルが自律的に呼ぶ）。
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    /// ツール名（LLM のツール定義 name）。
    fn name(&self) -> &str;
    /// 説明（モデルが呼び出し判断に使う）。
    fn description(&self) -> &str;
    /// 入力 JSON Schema。
    fn input_schema(&self) -> serde_json::Value;

    /// **破壊的/権限/高コスト系**なら true（明示許可が要る・Task 3.9）。
    /// 既定は false（doc_search 等の安全なツール）。true のツールは確認なしに実行されない。
    fn requires_confirmation(&self) -> bool {
        false
    }

    /// **冪等・副作用なしの read** なら true（issue #349）。
    ///
    /// true のツールだけが同一ステップ内で**有界並列**に実行される（deep research の
    /// 検索→複数取得のファンアウトが直列にならない）。既定は false の**オプトイン**:
    /// 「確認不要 ＝ 並列にしてよい」ではない（承認不要でも副作用を持つツールはある）ため、
    /// 並列化の可否は各ツールが自分で表明する。
    fn is_read_only(&self) -> bool {
        false
    }

    /// 承認を求める**前に**中身を検査し、実行に使う入力を確定する。既定は何もしない。
    ///
    /// 承認ゲートの対象になる呼び出しを含む逐次経路で、承認の要否を決める前に必ず 1 回呼ぶ
    /// （事前許可で承認を飛ばすモードでも検査は飛ばさない）。並列に回す読み取り
    /// （[`Self::is_read_only`]）では呼ばない。
    ///
    /// **副作用を持たせない**こと（まだ誰も承認していない）。権限は [`Self::call`] でも改めて確かめる
    /// （承認を待つ間に共有が外れることがある）。
    async fn prepare(
        &self,
        _ctx: &AuthContext,
        _input: &serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<Prepared, ToolError> {
        Ok(Prepared::AsIs)
    }

    /// 呼び出しユーザーの権限（`ctx`）で実行する。confused-deputy を避けるため、
    /// ツールは常に発話ユーザーの `AuthContext` で権限判定する（昇格しない）。
    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError>;
}
