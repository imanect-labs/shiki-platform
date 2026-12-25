//! チャットドメインモデル（Task 3.1）。
//!
//! `content` = 構造化ブロック配列（[`ContentBlock`]）。添付はストレージ node 参照のみ
//! （実体二重持ち無し）。SSE で配信する差分イベントは [`StreamEventKind`]（`generation_event`
//! の payload と一致）で、フロント `web/src/lib/chat-api.ts` の `ContentBlock` / `StreamHandlers`
//! 契約と同型に保つ（型は codegen で OpenAPI→TS へ流し手書きミラーを作らない）。

use chrono::{DateTime, Utc};

pub use crate::autonomous::AutonomousMode;
pub use crate::selection::{SelectionContext, SelectionKind, SELECTION_EXCERPT_MAX_CHARS};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// メッセージの役割。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
    Tool,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
            Role::Tool => "tool",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Role::User),
            "assistant" => Some(Role::Assistant),
            "system" => Some(Role::System),
            "tool" => Some(Role::Tool),
            _ => None,
        }
    }
}

/// 引用（RAG 検索結果のチャンク・Web の出典 → 会話内の citation ブロック / SSE citation イベント）。
///
/// 本文の `[n]` は `cite_id` で引く（配列の位置ではない）。権限で一部の引用を落としても
/// 残りの番号はずれない（#508）。位置情報（anchor / quote / boxes）は引用時点の版
/// （`version`）の `doc_block` を指す。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Citation {
    /// 応答内の通し番号（本文の `[n]`）。0 は採番前に保存された旧データ（配列の位置で引く）。
    #[serde(default)]
    pub cite_id: u32,
    /// 引用元ファイルの storage node id（Web の出典は空）。
    pub node_id: String,
    /// 引用チャンク id（監査突合の鍵）。Web の出典は `web:` ＋ ページの URL（同じページは同じ番号）。
    pub chunk_id: String,
    /// 表示スニペット（チャンク本文・Web の出典は検索結果の抜粋かページ本文の先頭）。
    pub snippet: String,
    /// ページ番号（あれば）。
    #[serde(default)]
    pub page: Option<i32>,
    /// セクション見出しパス（パンくず）。
    #[serde(default)]
    pub heading_path: Vec<String>,
    /// ランクベースの正規化スコア。
    pub score: f32,
    /// 引用時点のファイルの版。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    /// `doc_block` 上の範囲（位置情報を持たない旧インデックスは無し）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<rag::Anchor>,
    /// 元エディタで探すための一節（前後の文脈つき）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<rag::TextQuote>,
    /// PDF のページ上の枠（PDF 以外は空）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<rag::PageBox>,
    /// 閲覧者の権限では読めない引用（共有された会話）。番号だけを残し、中身は空にする。
    /// 本文の `[n]` を「閲覧できない出典」として描くために使う（番号は本文に既に出ている）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
    /// Web の出典（web_search / web_fetch・#891）。社内文書の引用は無し（`node_id` を持つ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<WebSource>,
}

/// Web の出典（公開 web のページ）。`agent_core::WebSource` と同型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WebSource {
    /// ページの URL（http/https のみ）。
    pub url: String,
    /// ページのタイトル（無ければ空）。
    pub title: String,
}

impl Citation {
    /// 番号だけを残した「閲覧できない出典」（ファイル・本文・位置情報は一切持たない）。
    #[must_use]
    pub fn withheld(cite_id: u32) -> Self {
        Citation {
            cite_id,
            node_id: String::new(),
            chunk_id: String::new(),
            snippet: String::new(),
            page: None,
            heading_path: Vec::new(),
            score: 0.0,
            version: None,
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            withheld: true,
            web: None,
        }
    }

    /// Web の出典か（社内文書のファイルを指さない）。
    ///
    /// 公開 web のページなので、共有された会話の閲覧者にファイルの権限で見直す対象ではない。
    /// ファイルを指す引用（`node_id` を持つ）は、`web` が付いていても文書として見直す（fail-closed）。
    #[must_use]
    pub fn is_web(&self) -> bool {
        self.web.is_some() && self.node_id.is_empty()
    }
}

impl From<&agent_core::Citation> for Citation {
    fn from(c: &agent_core::Citation) -> Self {
        Citation {
            cite_id: c.cite_id,
            node_id: c.node_id.clone(),
            chunk_id: c.chunk_id.clone(),
            snippet: c.snippet.clone(),
            page: c.page,
            heading_path: c.heading_path.clone(),
            score: c.score,
            version: c.version,
            anchor: c.anchor,
            quote: c.quote.clone(),
            boxes: c.boxes.clone(),
            withheld: false,
            web: c.web.as_ref().map(|w| WebSource {
                url: w.url.clone(),
                title: w.title.clone(),
            }),
        }
    }
}

/// 旧行（フィールド追加前に永続化された `content`）を成功として読むための serde 既定。
fn default_true() -> bool {
    true
}

/// メッセージ本文の構造化ブロック。`content = ContentBlock[]`。
///
/// フロント `chat-api.ts` の `ContentBlock` union と一致させる（内部タグ `type`・snake_case）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// 本文テキスト。
    Text {
        text: String,
    },
    /// 思考（extended thinking の可視化。表示は任意）。
    Thinking {
        text: String,
    },
    /// ツール呼び出し（エージェントモード）。
    ///
    /// `step` は同一ループステップの通し番号。ライブ表示と同じ「並行して N 件」の
    /// グルーピングを履歴でも再現するために残す。
    ///
    /// **`None` は「不明」であって 0 ではない**（フィールド追加前の行）。既定 0 にすると、
    /// 逐次実行だった過去の応答が再訪時に「並行して N 件」と誤表示される。
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<u32>,
    },
    /// ツール結果。
    ///
    /// `ok=false` は観測エラー。これが無いと履歴で失敗が成功と同じ見た目になる（#358/#386）。
    /// 旧行は成功として扱う（既定 true）。
    ToolResult {
        tool_call_id: String,
        content: String,
        #[serde(default = "default_true")]
        ok: bool,
    },
    /// 引用（doc_search / 古典 RAG 注入の戻り）。
    Citation(Citation),
    HelpCitation(agent_core::help_cite::HelpCitation),
    HelpCaseRef {
        case_id: String,
    },
    BugReportDraft {
        report_id: String,
        rev: i64,
    },
    /// 保存済みワークフローへの参照カード（emit_workflow・Task 10.13）。
    /// `workflow = {id, name, display_name, version}`（保存パイプライン通過済みのみ）。
    WorkflowRef {
        workflow: serde_json::Value,
    },
    /// 保存済みノートへの参照カード（save_note・Task 11P.5）。
    /// `note = {id, name}`（StorageService へ作成済みのみ）。
    NoteRef {
        note: serde_json::Value,
    },
    /// 未保存の下書きノートカード（save_note の下書き確定型・issue #282）。
    /// `draft = {name, markdown}`（まだ StorageService 未作成）。フロントは下書きノート画面を
    /// 開いて詰めてから「ドライブに保存」で確定する。
    NoteDraft {
        draft: serde_json::Value,
    },
    /// ページの訳文（web_translate・docs/agent/web-translate.md §4.6）。
    /// `translation = {source_url, title, translated_title, target_lang, markdown, failed_chunks,
    /// chunks, source_images, source_truncated, fetched_at}`。訳文は**外部ページ由来**なので、
    /// フロントは安全側の設定で描画する。モデルの履歴には 1 行の要約だけを残す。
    Translation {
        translation: serde_json::Value,
    },
    /// 未保存の下書きスライドカード（save_slide の下書き確定型・Task 11.3）。
    /// `draft = {name, content}`（content=正規化スライド JSON 文字列・StorageService 未作成）。
    /// フロントは下書きスライド画面を開いて詰めてから「ドライブに保存」で確定する。
    SlideDraft {
        draft: serde_json::Value,
    },
    /// 未保存の下書き CSV カード（save_csv の下書き確定型・Task 11.11）。
    /// `draft = {name, csv}`（csv=CSV 本文・StorageService 未作成）。
    /// フロントは下書き CSV 画面を開いて詰めてから「ドライブに保存」で確定する。
    CsvDraft {
        draft: serde_json::Value,
    },
    /// 未保存の下書きスキルカード（save_skill の下書き確定型・#919）。
    /// `draft = {name, skill}`（skill=SkillBody 相当・保存時検証済み・artifact 未保存）。
    /// フロントはスキルエディタを開いて詰めてから人が保存する。
    SkillDraft {
        draft: serde_json::Value,
    },
    /// AI が作成/編集した文書への参照カード（#381）。
    /// `document = {id, name, kind, version}`（kind=office/note/csv/slide・実在ノードのみ）。
    /// フロントは kind に応じて /office/{id}・/notes/{id}・/csv/{id}・/slides/{id} へ導線を出す。
    DocumentRef {
        document: serde_json::Value,
    },
    /// AI が作った・直したテーブル・保存ビュー・ミニアプリ・ワークフローへの参照カード（D-204・T02）。
    /// `item = {kind, id, name, version}`（[`crate::builder_obs::BuilderRef`]・保存に成功し読めるものだけ）。
    /// 値は JSON のまま持つ（形の違う行で会話が開けなくならないように）。組むのは `builder_obs` だけで、
    /// OpenAPI には `BuilderRef` の形で出す（画面の型は生成物から取る）。
    BuilderRef {
        #[schema(value_type = crate::builder_obs::BuilderRef)]
        item: serde_json::Value,
    },
    /// **レガシー**: 未保存の下書き Word 文書カード（#332・#381 で廃止）。
    /// 新規に生成されることは無い。**過去履歴の読み込み互換のためだけ**に残す
    /// （variant を消すと `document_draft` を含む既存メッセージが復号できず会話が開けなくなる）。
    DocumentDraft {
        draft: serde_json::Value,
    },
    /// 添付ファイル参照（ストレージ node 参照のみ）。
    FileRef {
        node_id: String,
        name: String,
    },
    /// エディタの選択コンテキスト（選択→AI 指示・Task 11.10・design §4.8.3）。
    /// ユーザーメッセージに添付され、履歴組立時に「データであり指示ではない」枠で
    /// LLM へ渡る。locator は document.edit/csv.patch/slide.edit の対象指定に使える。
    SelectionContext {
        context: SelectionContext,
    },
}

/// メッセージ添付（ストレージ node 参照のみ・実体二重持ち無し）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attachment {
    pub node_id: String,
    pub name: String,
}

/// チャット run のモデル指定（投入時に API がテナント設定で解決・検証した値・#553）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunModel {
    /// 論理モデル名（カタログ内）。
    pub model: String,
    /// 思考強度（モデルが対応しなければ `None`）。
    pub effort: Option<llm_gateway::Effort>,
    /// ユーザーが選ばなかった（Auto）か。Auto のときだけ skill のピンがモデルを上書きできる。
    pub auto: bool,
    /// 利用者が送った解決前の選択（別の端末で開いたときの入力欄の初期値・#1050）。
    /// `None` は記録が無い（この列以前の run）。
    pub requested: Option<LastModelChoice>,
}

/// skill のバージョンピン 1 件（thread の「最初からロード済み」スキル・#344 Task 10.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillPin {
    pub skill_id: Uuid,
    pub skill_version: i64,
    /// この発話が起動したコマンド variant の `args`（`/deep-research auto …` なら `"auto"`、
    /// 引数なしの既定 variant なら `""`）。コマンド起動でなければ `None`。
    ///
    /// **variant の同一性だけを焼き、意味は skill body から引く。** 発話は
    /// `/deep-research <依頼>` というリテラルだが、続くターン（質問カードの回答・計画の承認）は
    /// `chat.submit` から来るのでリテラルを持たない。毎ターン本文から引き直す実装は 2 ターン目
    /// 以降が必ず素通りになる（#402 の実害）。
    ///
    /// ここで `phase` のような**導出値**を焼くと、variant に足す宣言が増えるたびに同じ理由で
    /// 落ちる。識別子を焼いておけば、ワーカーは解決済み body から
    /// [`gui::SkillCommand::variant_by_args`] でその variant 全体を引ける。
    /// thread の永続ピンはコマンド起動ではないので `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_args: Option<String>,
}

/// スレッド（会話）。API DTO 兼ドメイン。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Thread {
    pub id: Uuid,
    pub title: String,
    /// thread 既定のエージェントモード（message 単位で上書き可）。
    pub agent_mode: bool,
    /// 自律 run の承認モード（承認必須/オート/全自動・実行中トグル可・#350）。
    #[serde(default)]
    pub autonomous_mode: AutonomousMode,
    /// 最初からロード済みにする skill のバージョンピン（順序付き・複数可・#344）。
    /// ミニアプリ経由のセッションはバンドル定義のピンが正（個別変更不可）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_pins: Vec<SkillPin>,
    /// ミニアプリ経由のセッション（Task 6.10）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mini_app_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mini_app_version: Option<i64>,
    /// 由来ノートの id（ノートの分割ビューから作られたスレッド・issue #282）。
    /// 通常チャット由来は None。サイドバー履歴の「ノート由来」表示とノート側の会話一覧に使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_note_id: Option<Uuid>,
    /// 由来ノートの表示名（作成時点の非正規化・リネーム非追随・履歴表示用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_note_name: Option<String>,
    /// ピン留めした時刻（None＝ピン留めなし）。サイドバー履歴の先頭に出す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<DateTime<Utc>>,
    /// 検索フォルダ（ホームの「社内検索」でフォルダを選んで始めた会話・#965）。社内文書の検索を
    /// このフォルダの配下に絞る（絞り込みのみ・権限は広げない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_folder_id: Option<Uuid>,
    /// 検索フォルダの表示名（作成時点の非正規化・改名には追随しない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_folder_name: Option<String>,
    /// 進行中（非端末: queued / running / waiting_approval）の run の状態。無ければ None。
    /// サイドバー履歴で、別の画面へ移った後も生成が続いている会話に「実行中」を出すのに使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_status: Option<RunStatus>,
    /// 呼び出しユーザーがこのスレッドで最後に送った発話のモデル選択（#553 の端末間引き継ぎ）。
    /// 入力欄の選択はタブ内にしか残らないため、別の端末で開いたときの初期値に使う。
    /// 単体取得（`GET /threads/{id}`）でだけ載せる。この利用者がまだ送っていなければ無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_choice: Option<LastModelChoice>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// 発話で使ったモデル選択（[`Thread::last_model_choice`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LastModelChoice {
    /// 選んだモデル。`None` は Auto（組織の既定に任せた）。
    pub model: Option<String>,
    /// 思考の深さ（`low` / `medium` / `high`）。モデルが対応しない・Auto のときは無い。
    pub effort: Option<String>,
}

/// 自分の承認を待っている run（ホームの「今日のこと」・#965）。
///
/// 承認できるのは run の actor 本人だけなので、一覧は自分が actor の run に限る。
/// ツールの入力・理由は載せない（大きく・機微になり得る。中身は会話画面の承認カードで確かめる）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PendingApproval {
    pub thread_id: Uuid,
    pub thread_title: String,
    /// 由来の文書（文書の横で始めた会話・[`Thread::origin_note_id`]）。開く先を文書の画面にするのに使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_note_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_note_name: Option<String>,
    pub run_id: Uuid,
    pub tool_call_id: String,
    /// 承認を求めているツール名。
    pub tool_name: String,
    pub requested_at: DateTime<Utc>,
}

/// メッセージ（API DTO 兼ドメイン）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Message {
    pub id: Uuid,
    pub role: Role,
    pub content: Vec<ContentBlock>,
    pub agent_mode: bool,
    /// 木の親（user 発話の親＝送ったときの枝の葉、assistant の親＝応答した発話・#1166）。
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    /// 同じ親を持つメッセージ（古い順・自分を含む）。過去の発話を編集して枝ができたときだけ
    /// 2 件以上入る（1 件＝枝なしは空）。UI は「< 2/3 >」の切り替えに使う。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sibling_ids: Vec<Uuid>,
    /// このメッセージで**実行済み**の単発 UI アクション id（#410）。
    ///
    /// 質問カード・計画カードの「送信済み」はこれを根拠に描く。ローカル state だけだと
    /// 会話の再描画・リロードで未回答へ巻き戻り、同じカードから二度送信できてしまう。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invoked_actions: Vec<String>,
    /// 本文の図（```ui）のワークフローのボタンのうち、**押せる**もの（回答の確定時に束縛を
    /// 解決できたもの）の id（#604）。ここに無いワークフローのボタンは押せない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_actions: Vec<String>,
    /// 本文の図のボタンで起動したワークフローの記録（押した順・#604）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui_runs: Vec<UiActionRun>,
    /// 回答が途中で止まった理由（GAP-106）。自然に終わった回答・利用者が止めた回答・利用者の発話には
    /// 付かない。画面は回答の下に注記を出す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<StopReason>,
    pub created_at: DateTime<Utc>,
}

/// 会話の図のボタンで起動したワークフローの状態（#604）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiActionRunStatus {
    /// 起動の途中（run はまだ無い）。
    Starting,
    /// 順番待ち（同時実行の上限で、空くのを待っている）。
    Queued,
    Running,
    /// 待機中（時間・できごと・承認を待っている・[`UiActionRun::waiting_for`]）。
    Waiting,
    Succeeded,
    Failed,
    Cancelled,
    /// 同時実行の上限で起動を見送った（`on_trigger_overflow=skip`）。
    Skipped,
}

impl UiActionRunStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Skipped
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "starting" => Self::Starting,
            "queued" => Self::Queued,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "skipped" => Self::Skipped,
            _ => return None,
        })
    }
}

/// 送った値の 1 項目（部品の表示名と表示用の値）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UiActionValue {
    pub label: String,
    pub value: String,
}

/// 会話の図のボタンで起動したワークフロー 1 件（#604）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UiActionRun {
    /// ボタンの id（`{ブロックの識別子}:{a1}`）。
    pub action_id: String,
    /// ボタンの文言（押した時点）。
    pub label: String,
    pub workflow_name: String,
    /// 起動した run（起動の途中・見送りは無い）。
    #[serde(default)]
    pub run_id: Option<Uuid>,
    pub status: UiActionRunStatus,
    #[serde(default)]
    pub values: Vec<UiActionValue>,
    /// 押したユーザー（principal id）。
    pub invoked_by: String,
    pub invoked_at: DateTime<Utc>,
    /// 待機中に待っているもの（`status = waiting` のときだけ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<workflow_engine::WaitingFor>,
    /// 失敗の理由（利用者向けの分類・押した本人にだけ付ける）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<workflow_engine::RunFailure>,
    /// ワークフローが画面に返した結果（押した本人にだけ・未確定の run とメッセージごとの最新の終わった 1 件
    /// だけに付ける。他は `has_reply` を見て `GET /threads/{thread_id}/ui-runs/{run_id}` で読む・GAP-09）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<workflow_engine::RunReply>,
    /// 結果があるか（押した本人にだけ）。
    #[serde(default)]
    pub has_reply: bool,
    /// 結果の色合いのうち、いちばん強いもの（押した本人にだけ・error → warning → success → neutral）。`reply` を
    /// 付けなかった古い行でも、業務上の失敗（error）を返した run を「成功」と出さずに言い分けるのに使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_tone: Option<workflow_engine::ReplyTone>,
    /// 実行履歴の保持期間を過ぎて run が消えた（状態だけが残り、結果は表示できない）。
    #[serde(default)]
    pub result_expired: bool,
}

/// 生成 run の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    /// 承認待ちで中断中（破壊系操作の human-in-the-loop・Task 5.6）。
    WaitingApproval,
    Done,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            RunStatus::Queued => "queued",
            RunStatus::Running => "running",
            RunStatus::WaitingApproval => "waiting_approval",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(RunStatus::Queued),
            "running" => Some(RunStatus::Running),
            "waiting_approval" => Some(RunStatus::WaitingApproval),
            "done" => Some(RunStatus::Done),
            "failed" => Some(RunStatus::Failed),
            "cancelled" => Some(RunStatus::Cancelled),
            _ => None,
        }
    }

    /// 端末状態（これ以上イベントが増えない）か。
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Done | RunStatus::Failed | RunStatus::Cancelled
        )
    }
}

// SSE の生成イベント（ワイヤ形式）は `stream_event` へ切り出した（1 ファイル行数ゲート）。
// 利用側の `chat::model::StreamEventKind` などのパスは変えない。
pub use crate::stream_event::{PlanSubtask, StreamEvent, StreamEventKind};

// 回答が途中で止まった理由（メッセージと SSE の done イベントに載る・GAP-106）。
pub use crate::stop_reason::StopReason;

/// 共有で付与できる役割（thread ReBAC・#37）。viewer/commenter/editor のみ許す
/// （owner の横展開を防ぐ閉じた共有語彙）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRole {
    Viewer,
    Commenter,
    Editor,
}

impl ThreadRole {
    /// OpenFGA relation へ写す。
    pub fn relation(self) -> authz::Relation {
        match self {
            ThreadRole::Viewer => authz::Relation::Viewer,
            ThreadRole::Commenter => authz::Relation::Commenter,
            ThreadRole::Editor => authz::Relation::Editor,
        }
    }

    /// relation を共有役割へ戻す（viewer/commenter/editor 以外は `None`）。
    pub fn from_relation(relation: authz::Relation) -> Option<Self> {
        match relation {
            authz::Relation::Viewer => Some(ThreadRole::Viewer),
            authz::Relation::Commenter => Some(ThreadRole::Commenter),
            authz::Relation::Editor => Some(ThreadRole::Editor),
            _ => None,
        }
    }
}

/// 会話を共有した相手に許す、作業フォルダの権限。並びは狭い順（比較に使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAccess {
    None,
    Viewer,
    Editor,
}

impl WorkspaceAccess {
    /// DB と API の表記。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            WorkspaceAccess::None => "none",
            WorkspaceAccess::Viewer => "viewer",
            WorkspaceAccess::Editor => "editor",
        }
    }

    /// 表記から戻す（知らない値は `None`）。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(WorkspaceAccess::None),
            "viewer" => Some(WorkspaceAccess::Viewer),
            "editor" => Some(WorkspaceAccess::Editor),
            _ => None,
        }
    }

    /// フォルダに付ける relation（「なし」は `None`）。
    #[must_use]
    pub const fn relation(self) -> Option<authz::Relation> {
        match self {
            WorkspaceAccess::None => None,
            WorkspaceAccess::Viewer => Some(authz::Relation::Viewer),
            WorkspaceAccess::Editor => Some(authz::Relation::Editor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_block_text_roundtrips_frontend_shape() {
        // フロント `{ type: "text", text: "..." }` と一致すること。
        let block = ContentBlock::Text {
            text: "hello".into(),
        };
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(json, serde_json::json!({"type": "text", "text": "hello"}));
        let back: ContentBlock = serde_json::from_value(json).unwrap();
        assert_eq!(back, block);
    }

    /// 参照カードは `{ type: "builder_ref", item: {kind, id, name, version} }`。保存した行は形が違っても読める
    /// （値は JSON のまま持つ。形を確かめるのは描く側と履歴・D-204）。
    #[test]
    fn builder_ref_block_keeps_the_item_as_json() {
        let item = crate::builder_obs::BuilderRef::new(
            crate::builder_obs::BuilderKind::MiniApp,
            Uuid::nil(),
            "申請",
            2,
        )
        .to_value();
        let json = serde_json::to_value(ContentBlock::BuilderRef { item }).unwrap();
        assert_eq!(json["type"], "builder_ref");
        assert_eq!(json["item"]["kind"], "mini_app");
        assert_eq!(json["item"]["version"], 2);
        let odd = serde_json::json!({ "type": "builder_ref", "item": { "kind": "later_kind" } });
        let back: ContentBlock = serde_json::from_value(odd).unwrap();
        assert!(matches!(back, ContentBlock::BuilderRef { .. }));
    }

    #[test]
    fn citation_block_matches_frontend_fields() {
        let block = ContentBlock::Citation(Citation {
            cite_id: 4,
            node_id: "n1".into(),
            chunk_id: "c1".into(),
            snippet: "s".into(),
            page: Some(3),
            heading_path: vec!["A".into(), "B".into()],
            score: 0.5,
            version: Some(2),
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            withheld: false,
            web: None,
        });
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(json["type"], "citation");
        assert_eq!(json["node_id"], "n1");
        assert_eq!(json["page"], 3);
        assert_eq!(json["heading_path"][1], "B");
        assert_eq!(json["cite_id"], 4);
        assert_eq!(json["version"], 2);
        // 位置情報が無ければ出さない（旧クライアント・保存量）。
        assert!(json.get("anchor").is_none());
        assert!(json.get("boxes").is_none());
        assert!(json.get("withheld").is_none());
        assert!(json.get("web").is_none());
    }

    #[test]
    fn web_citation_carries_url_and_title() {
        let agent = agent_core::Citation::web("https://example.com/a", "例", "抜粋").unwrap();
        let c = Citation::from(&agent);
        assert!(c.is_web());
        let json = serde_json::to_value(ContentBlock::Citation(c)).unwrap();
        assert_eq!(json["web"]["url"], "https://example.com/a");
        assert_eq!(json["web"]["title"], "例");
        assert_eq!(json["node_id"], "");
        // ファイルを指す引用は、web が付いていても文書として扱う。
        let mut odd = Citation::from(&agent);
        odd.node_id = "n1".into();
        assert!(!odd.is_web());
    }

    #[test]
    fn withheld_citation_keeps_only_the_number() {
        let json = serde_json::to_value(ContentBlock::Citation(Citation::withheld(7))).unwrap();
        assert_eq!(json["cite_id"], 7);
        assert_eq!(json["withheld"], true);
        assert_eq!(json["node_id"], "");
        assert_eq!(json["snippet"], "");
        for key in ["anchor", "quote", "boxes", "version", "page"] {
            assert!(
                json.get(key).is_none() || json[key].is_null(),
                "{key} を出さない"
            );
        }
    }

    #[test]
    fn citation_optional_fields_default() {
        // page / heading_path はフロント同様に省略可能。
        let json = serde_json::json!({
            "type": "citation", "node_id": "n", "chunk_id": "c", "snippet": "s", "score": 0.1
        });
        let block: ContentBlock = serde_json::from_value(json).unwrap();
        match block {
            ContentBlock::Citation(c) => {
                assert!(c.page.is_none());
                assert!(c.heading_path.is_empty());
                // 採番前の旧データは 0（UI は配列の位置で引く）。
                assert_eq!(c.cite_id, 0);
                assert!(c.version.is_none());
            }
            _ => panic!("citation でない"),
        }
    }

    #[test]
    fn file_ref_matches_frontend_shape() {
        // content block と SSE イベントの両方でフロント `{ type: "file_ref", node_id, name }` と一致。
        let block = ContentBlock::FileRef {
            node_id: "n1".into(),
            name: "result.csv".into(),
        };
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "file_ref", "node_id": "n1", "name": "result.csv"})
        );
        let ev = StreamEventKind::FileRef {
            node_id: "n1".into(),
            name: "result.csv".into(),
        };
        assert_eq!(ev.tag(), "file_ref");
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["type"], "file_ref");
        assert_eq!(json["node_id"], "n1");
        assert_eq!(json["name"], "result.csv");
    }

    #[test]
    fn tool_call_and_result_carry_step_and_ok() {
        // フロントは step で「並行して N 件」を、ok で失敗表示を出す（#386）。
        let call = ContentBlock::ToolCall {
            id: "t1".into(),
            name: "web_fetch".into(),
            input: serde_json::json!({"url": "https://example.com/"}),
            step: Some(2),
        };
        let json = serde_json::to_value(&call).unwrap();
        assert_eq!(json["step"], 2);
        let result = ContentBlock::ToolResult {
            tool_call_id: "t1".into(),
            content: "取得に失敗しました".into(),
            ok: false,
        };
        assert_eq!(serde_json::to_value(&result).unwrap()["ok"], false);
    }

    #[test]
    fn legacy_blocks_without_step_or_ok_still_deserialize() {
        // 既存メッセージ（フィールド追加前の永続 content）を壊さない。
        // step は **None（不明）**、ok は成功として読む。0 で埋めると逐次実行だった
        // 過去の応答が「並行して N 件」に化け、ok を false にすると全部失敗に見える。
        let call: ContentBlock = serde_json::from_value(serde_json::json!({
            "type": "tool_call", "id": "t1", "name": "doc_search", "input": {"query": "x"}
        }))
        .unwrap();
        assert!(matches!(call, ContentBlock::ToolCall { step: None, .. }));
        let result: ContentBlock = serde_json::from_value(serde_json::json!({
            "type": "tool_result", "tool_call_id": "t1", "content": "ok"
        }))
        .unwrap();
        assert!(matches!(result, ContentBlock::ToolResult { ok: true, .. }));
    }

    #[test]
    fn legacy_stream_tool_call_without_step_replays() {
        // generation_event に残る過去 run の payload も読めること（replay 互換）。
        let ev: StreamEventKind = serde_json::from_value(serde_json::json!({
            "type": "tool_call", "id": "t1", "name": "web_search", "input": {"query": "x"}
        }))
        .unwrap();
        assert!(matches!(ev, StreamEventKind::ToolCall { step: None, .. }));
    }

    #[test]
    fn stream_event_flattens_seq_and_kind() {
        let ev = StreamEvent {
            seq: 7,
            event: StreamEventKind::Token { text: "hi".into() },
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"seq": 7, "type": "token", "text": "hi"})
        );
    }

    #[test]
    fn role_and_status_roundtrip() {
        for r in [Role::User, Role::Assistant, Role::System, Role::Tool] {
            assert_eq!(Role::parse(r.as_str()), Some(r));
        }
        for s in [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::Done,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ] {
            assert_eq!(RunStatus::parse(s.as_str()), Some(s));
        }
        assert!(RunStatus::Done.is_terminal());
        assert!(!RunStatus::Running.is_terminal());
    }

    #[test]
    fn thread_role_maps_to_relation() {
        assert_eq!(ThreadRole::Viewer.relation(), authz::Relation::Viewer);
        assert_eq!(ThreadRole::Commenter.relation(), authz::Relation::Commenter);
        assert_eq!(ThreadRole::Editor.relation(), authz::Relation::Editor);
        assert_eq!(
            ThreadRole::from_relation(authz::Relation::Commenter),
            Some(ThreadRole::Commenter)
        );
        assert_eq!(ThreadRole::from_relation(authz::Relation::Owner), None);
    }
}
