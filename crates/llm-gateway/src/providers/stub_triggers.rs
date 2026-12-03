//! スタブプロバイダの決定的ツール駆動（ドキュメント下書き/編集の e2e 用）。
//!
//! `StubProvider` の本体（[`super::stub`]）から切り出した、既知プレフィックス/選択デリミタに
//! 応じて 1 回だけツールを呼ぶロジック。実 LLM 無しで chat run・承認ゲート・Yjs 反映まで
//! パイプライン全体を決定的に叩くための入口（issue #282 / #328 / Task 11.3・11.10）。

use super::stub_stream::{text_stream, tool_call_stream};
use crate::model::{Block, GenerateRequest, Role};
use crate::provider::DeltaStream;

/// `echosystem:` … 受け取った system プロンプトをそのまま本文で返す（system の組み立て＝
/// 今日の日付などが実際にモデルへ届くことの検証・#546）。
pub(super) fn echo_system_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    user_text.starts_with("echosystem:").then(|| {
        let system = req.system.as_deref().unwrap_or_default();
        text_stream(&format!("system: {system}"), prompt_tokens)
    })
}

/// `echoeffort:` … 受け取った思考の深さ（`low` / `medium` / `high`・無ければ `none`）を本文で返す（ワークフローの
/// ノードの思考の深さの解決〔組織の設定に従うときは使わない〕が実際にモデルへ届く値になることの検証・D-75）。
pub(super) fn echo_effort_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    user_text.starts_with("echoeffort:").then(|| {
        let effort = req.effort.map_or("none", crate::model::Effort::as_str);
        text_stream(&format!("effort: {effort}"), prompt_tokens)
    })
}

/// 要約の依頼（agent-core の圧縮・要約係の system）に、記録の中に `stub:short-summary` があれば
/// 短い固定の要約を返す（手動の圧縮の e2e・結合テストで「要約が会話より短くなる」場合を作る）。
/// 合図が無ければ従来どおり依頼文をそのまま返す（縮まない圧縮の検証が依存している）。
pub(super) fn short_summary_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let summarizer = req
        .system
        .as_deref()
        .is_some_and(|s| s.starts_with("あなたは作業記録の要約係です"));
    (summarizer && user_text.contains("stub:short-summary")).then(|| {
        text_stream(
            "## 目標と制約\n利用者の依頼を続ける（stub の短い要約）。\n\n## 確認済みの事実\nなし\n\n## 未完了の作業\nなし",
            prompt_tokens,
        )
    })
}

/// `<conversation>` で包んだ発話（会話の自動タイトル・chat の worker/title.rs）には、包みの中の
/// 最初の空でない行を返す（「回答: 」を付けない）。付けると、画面のどこにでもタイトルとして
/// 「回答:」が出て、本文の回答を探す e2e が履歴の行に当たってしまう。
pub(super) fn conversation_title_call(user_text: &str, prompt_tokens: u64) -> Option<DeltaStream> {
    let inner = user_text
        .strip_prefix("<conversation>")?
        .trim_end()
        .strip_suffix("</conversation>")?;
    let first = inner.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(text_stream(first, prompt_tokens))
}

/// tool search の決定的駆動 `toolsearch:<query>`（遅延ツールの検索→読み込み→呼び出しの e2e）。
///
/// 1 ターン目に `tool_search` を `{query}` で呼び、直前の観測が読み込み参照を持てば
/// その**先頭のツール**を空入力で 1 回呼ぶ。それ以外（参照なし・呼び出し後）は `None`
/// （通常の本文応答へ落ちる）。
pub(super) fn tool_search_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let query = user_text.strip_prefix("toolsearch:")?.trim();
    let last = req.messages.last()?;
    if last.role == Role::User {
        let t = req.tools.iter().find(|t| t.name == "tool_search")?;
        return Some(tool_call_stream(
            t.name.clone(),
            serde_json::json!({ "query": query }),
            prompt_tokens,
        ));
    }
    let loaded = last.content.iter().find_map(|b| match b {
        Block::ToolResult {
            tool_references, ..
        } => tool_references.first(),
        _ => None,
    })?;
    let t = req.tools.iter().find(|t| &t.name == loaded)?;
    Some(tool_call_stream(
        t.name.clone(),
        serde_json::json!({}),
        prompt_tokens,
    ))
}

/// `echohistory:` … 受け取ったメッセージの本文（Text）とツールの結果（ToolResult）を、届いた順に改行でつないで返す
/// （次の回答の文脈に何が渡るか＝共有の相手が話しかけたときに、前の発話者の道具の結果が入らないことの検証・PIT-84・
/// D-214）。system・思考・ツールの呼び出しは返さない（system は `echosystem:` で見る）。
pub(super) fn echo_history_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    user_text.starts_with("echohistory:").then(|| {
        let parts: Vec<&str> = req
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                Block::Text { text } | Block::ToolResult { content: text, .. } => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        text_stream(&parts.join("\n"), prompt_tokens)
    })
}

/// `<ツール名> <入力 JSON>` を読む（入力が無い・読めなければ `{}`）。
fn tool_and_input(rest: &str) -> (&str, serde_json::Value) {
    let (name, raw) = rest.split_once(char::is_whitespace).unwrap_or((rest, "{}"));
    let input = serde_json::from_str(raw.trim()).unwrap_or_else(|_| serde_json::json!({}));
    (name, input)
}

/// 汎用の決定的呼び出し `calltool:<ツール名> <入力 JSON>`（Task 15.7）。
///
/// LLM が出す入力をそのまま与えて、ツールの提示・実行・観測の経路を実 LLM 無しで通す e2e 用。
/// 提示に無いツールなら呼ばない（`None`＝本文の応答へ落ちる・「提示しない」ことの検証に使える）。
pub(super) fn generic_tool_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let (name, input) = tool_and_input(user_text.strip_prefix("calltool:")?.trim());
    let t = req.tools.iter().find(|t| t.name == name)?;
    Some(tool_call_stream(t.name.clone(), input, prompt_tokens))
}

/// `echotool:<ツール名> <入力 JSON>` … 1 ターン目にそのツールを呼び、結果が返ったら、その本文をそのまま回答の本文で
/// 返す（モデルが観測を回答に写したときに、本人の回答・共有の相手の画面・相手の次の回答の文脈のどこまで届くかの
/// 検証・PIT-84・D-214）。
///
/// 段は最後のメッセージの役割で決める（[`fix_workflow_call`] と同じ）。最後が User ならツールを呼び、提示に無い
/// ツールなら呼ばない（`None`＝本文の応答へ落ちる）。そうでなければ直前のツールの結果を返す（誤りの結果もそのまま）。
/// `calltool:` は 2 ターン目に「回答: 〜」を返して観測を写さないので、写す場合はこちらを使う。
pub(super) fn echo_tool_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let rest = user_text.strip_prefix("echotool:")?.trim();
    if req.messages.last()?.role == Role::User {
        let (name, input) = tool_and_input(rest);
        let t = req.tools.iter().find(|t| t.name == name)?;
        return Some(tool_call_stream(t.name.clone(), input, prompt_tokens));
    }
    let (_, content, _) = last_tool_result(req)?;
    Some(text_stream(content, prompt_tokens))
}

/// 既存のワークフローを直す決定的駆動 `fixwf:<語>`（新しい会話から「〜を直して」と頼む・GAP-31 の e2e）。
///
/// `list_workflows` で語を探し、当たった先頭の id を `read_workflow` で読み、読んだ IR の説明（`description`）を
/// 書き換えて、読んだ版を `expected_version` にして `emit_workflow` で新しい版として保存し、最後に本文で返す。段は
/// 直前のツールの名前と結果で決める（当たらない・読めない・保存できないときは、その観測を本文で返す）。提示に無い
/// ツールなら呼ばない。
pub(super) fn fix_workflow_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let query = user_text.strip_prefix("fixwf:")?.trim();
    let call = |tool: &str, input: serde_json::Value| {
        req.tools
            .iter()
            .find(|t| t.name == tool)
            .map(|t| tool_call_stream(t.name.clone(), input, prompt_tokens))
    };
    if req.messages.last()?.role == Role::User {
        return call("list_workflows", serde_json::json!({ "query": query }));
    }
    let (tool, content, is_error) = last_tool_result(req)?;
    if is_error {
        return Some(text_stream(
            &format!("直せませんでした: {content}"),
            prompt_tokens,
        ));
    }
    match tool {
        "list_workflows" => match first_listed_id(content) {
            Some(id) => call("read_workflow", serde_json::json!({ "workflow_id": id })),
            None => Some(text_stream(content, prompt_tokens)),
        },
        "read_workflow" => {
            // 結果の末尾には予算の残量（`\n\n[予算] …`・#1176）が付くので、先頭の JSON だけを読む。
            let read: serde_json::Value = serde_json::Deserializer::from_str(content)
                .into_iter()
                .next()?
                .ok()?;
            let mut ir = read.get("ir")?.clone();
            ir["description"] = serde_json::json!(format!("AI が直しました（{query}）"));
            call(
                "emit_workflow",
                serde_json::json!({
                    "workflow_id": read.get("id")?,
                    "expected_version": read.get("version")?,
                    "ir": ir,
                }),
            )
        }
        _ => Some(text_stream("ワークフローを直しました。", prompt_tokens)),
    }
}

/// 直前のツールの結果（呼んだツールの名前・本文・誤りか）。
fn last_tool_result(req: &GenerateRequest) -> Option<(&str, &str, bool)> {
    let (use_id, content, is_error) = req.messages.iter().rev().find_map(|m| {
        m.content.iter().rev().find_map(|b| match b {
            Block::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some((tool_use_id.as_str(), content.as_str(), *is_error)),
            _ => None,
        })
    })?;
    let name = req.messages.iter().rev().find_map(|m| {
        m.content.iter().find_map(|b| match b {
            Block::ToolUse { id, name, .. } if id == use_id => Some(name.as_str()),
            _ => None,
        })
    })?;
    Some((name, content, is_error))
}

/// `list_workflows` の観測の先頭の `id: <UUID>`。
fn first_listed_id(content: &str) -> Option<&str> {
    let at = content.find("id: ")? + "id: ".len();
    let id = content.get(at..at + 36)?;
    uuid::Uuid::parse_str(id).ok().map(|_| id)
}

/// スキルのツールの決定的駆動: `useskill:<name>` → skill（カタログ引き・#344）、
/// `saveskill:<name>` → save_skill（下書きスキル・固定の説明/指示文/使うツール・#919）。
fn skill_tool_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let call = |tool: &str, input: serde_json::Value| {
        req.tools
            .iter()
            .find(|t| t.name == tool)
            .map(|t| tool_call_stream(t.name.clone(), input, prompt_tokens))
    };
    if let Some(name) = user_text.strip_prefix("useskill:").map(str::trim) {
        // カタログ掲載名を指定して instructions を読み込む。
        return call("skill", serde_json::json!({ "name": name }));
    }
    // スキルエディタからの発話は先頭に編集中のスキル（選択コンテキスト）が付くので、
    // 依頼は最後の行で見る。
    let last_line = user_text.lines().last().unwrap_or_default().trim();
    if let Some(name) = last_line.strip_prefix("saveskill:").map(str::trim) {
        return call(
            "save_skill",
            serde_json::json!({
                "name": name,
                "description": "経費精算の質問に社内規程を根拠に答える",
                "instructions": "# 経費精算アシスタント\n\nあなたは経費規程に詳しいアシスタントです。\n\n\
                                 - 規程を doc_search で探し、根拠を示して答える\n\
                                 - 規程に無いことは推測せず、経理部への確認を勧める\n",
                "allowed_tools": ["doc_search", "doc_read"],
                "few_shot": [{ "user": "交通費は何日以内に申請？", "assistant": "規程では 30 日以内です。" }]
            }),
        );
    }
    None
}

/// ドキュメント下書き/編集ツールの決定的駆動（issue #282 / Task 11.3 の e2e）。
/// `savenote:<name>` → save_note（下書き）、`docembed:<node_id>` → document.embed（```ui の bar）、
/// `saveslide:<name>` → save_slide（下書きスライド・固定 3 枚）、
/// `savecsv:<name>` → save_csv（下書き CSV・固定 3 列×3 行）、
/// `savedoc:<name>` → save_document（新規 Word 文書・承認ゲート＋Collabora 必須・#381）、
/// `savesheet:<name>` → save_sheet（新規 Excel ブック・承認ゲート＋Collabora 必須・#381）。
pub(super) fn note_tool_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let call = |tool: &str, input: serde_json::Value| {
        req.tools
            .iter()
            .find(|t| t.name == tool)
            .map(|t| tool_call_stream(t.name.clone(), input, prompt_tokens))
    };
    if let Some(stream) = skill_tool_call(req, user_text, prompt_tokens) {
        return Some(stream);
    }
    if let Some(name) = user_text.strip_prefix("savenote:").map(str::trim) {
        return call(
            "save_note",
            serde_json::json!({ "name": name, "markdown": format!("# {name}\n\nAI が用意した下書き本文。\n") }),
        );
    }
    if let Some(id) = user_text.strip_prefix("docembed:").map(str::trim) {
        return call(
            "document.embed",
            serde_json::json!({ "node_id": id, "source": "bar 月別の売上\n4月 | 120\n5月 | 150" }),
        );
    }
    if let Some(name) = user_text.strip_prefix("savedoc:").map(str::trim) {
        // 太字/リンク/ネスト箇条書きを含める（Collabora 側で Word 書式になることの e2e 素材）。
        return call(
            "save_document",
            serde_json::json!({
                "name": name,
                "markdown": format!(
                    "# {name}\n\n**重要**な提案です。詳細は[こちら](https://example.com)。\n\n\
                     - 背景\n  - 補足\n- 提案\n"
                ),
            }),
        );
    }
    if let Some(name) = user_text.strip_prefix("savesheet:").map(str::trim) {
        return call(
            "save_sheet",
            serde_json::json!({
                "name": name,
                "rows": [["商品", "数量", "単価"], ["りんご", 10, 120], ["みかん", 24, 80]]
            }),
        );
    }
    if let Some(name) = user_text.strip_prefix("savecsv:").map(str::trim) {
        return call(
            "save_csv",
            serde_json::json!({
                "name": name,
                "csv": "商品,数量,単価\nりんご,10,120\nみかん,24,80\nぶどう,3,540\n"
            }),
        );
    }
    if let Some(name) = user_text.strip_prefix("saveslide:").map(str::trim) {
        return call(
            "save_slide",
            serde_json::json!({
                "name": name,
                "theme_id": "plain",
                "slides": [
                    { "html": format!("<section class=\"layout-title\"><div class=\"accent-bar\"></div><h1>{name}</h1><p class=\"lead\">AI が用意した下書きスライド</p></section>"), "notes": "表紙の挨拶" },
                    { "html": "<section class=\"layout-content\"><h2>アジェンダ</h2><ul><li>背景</li><li>提案</li><li>次の一歩</li></ul></section>" },
                    { "html": "<section class=\"layout-center\"><h1>まとめ</h1><p class=\"lead\">ご清聴ありがとうございました。</p></section>" }
                ]
            }),
        );
    }
    // ノートの選択（node_id 付き）＋編集の依頼キーワードがあれば document.edit を呼ぶ。
    // モックの生成結果として整形テキストを末尾へ追記する（AI 編集パイプラインは本物を通す）。
    if let Some(node_id) = selection_node_id(user_text, "note_selection") {
        if wants_edit(user_text) {
            return call(
                "document.edit",
                serde_json::json!({
                    "node_id": node_id,
                    "ops": [{ "op": "append", "markdown": MOCK_NOTE_EDIT_MD }],
                }),
            );
        }
    }
    // スライドの選択（node_id ＋ locator の slide_id 付き）＋編集キーワード → slide.edit。
    // 表示中スライドを ReplaceSlide で丸ごと差し替え、GrapesJS キャンバスへのライブ反映
    // （observeDeep → slide:load → setComponents）を実パイプラインで検証する（#328・Task 11.10）。
    if let (Some(node_id), Some(slide_id)) = (
        selection_node_id(user_text, "slide_selection"),
        selection_locator_field(user_text, "slide_selection", "slide_id"),
    ) {
        if wants_edit(user_text) {
            return call(
                "slide.edit",
                serde_json::json!({
                    "node_id": node_id,
                    "ops": [{ "op": "replace_slide", "slide_id": slide_id, "html": MOCK_SLIDE_EDIT_HTML }],
                }),
            );
        }
    }
    // Office 文書のファイルレベル編集（office.edit）: `officeedit:<node_id>` プレフィックスで
    // 明示駆動する。docx を対象に append_markdown を 1 件適用し、承認 → worker `/edit` → 保存分岐
    // （非ロック=新バージョン／ロック中=提案バージョン）を実パイプラインで叩く（Task 11.8）。
    // 選択→AI（開いているセッション）は office.live_edit を使うため、明示プレフィックスで分離する。
    if let Some(node_id) = user_text.strip_prefix("officeedit:").map(str::trim) {
        return call(
            "office.edit",
            serde_json::json!({
                "node_id": node_id,
                "ops": [{ "op": "append_markdown", "markdown": MOCK_OFFICE_EDIT_MD }],
            }),
        );
    }
    // Office 表計算のライブセル編集（office.live_edit set_cells）: `officecells:<node_id>` で
    // 明示駆動する。開いている xlsx セッションへ AI が headless 参加してセル矩形を貼り込む
    // （文書を閉じていても実行でき、新バージョンとして保存される・issue #352）。
    if let Some(node_id) = user_text.strip_prefix("officecells:").map(str::trim) {
        return call(
            "office.live_edit",
            serde_json::json!({
                "node_id": node_id,
                "ops": [{
                    "op": "set_cells",
                    "anchor": "A1",
                    // 売上は**桁区切りが要る大きさ**にしてある（#385）。既定の列幅のままだと
                    // Calc が指数表記へ縮退する値なので、貼り込み後の書式・列幅調整が
                    // 効いているかを e2e/デモでそのまま目視できる。
                    "rows": [
                        ["商品", "売上", "前年比"],
                        ["りんご", 12_800_000, "+18%"],
                        ["みかん", 9_400_000, "+6%"],
                        ["合計", 22_200_000, "+12%"],
                    ],
                }],
            }),
        );
    }
    // Office 文書の選択（office_selection・node_id 付き）＋編集キーワード → office.live_edit。
    // 選択本文をアンカー（replace_text.find）に使い、AI の headless 参加（CoolWSD 接続 →
    // 自 view で検索・照合 → paste → save）を実パイプラインで叩く（issue #352）。
    if let Some(node_id) = selection_node_id(user_text, "office_selection") {
        if wants_edit(user_text) {
            let find = selection_excerpt(user_text, "office_selection").unwrap_or_default();
            return call(
                "office.live_edit",
                serde_json::json!({
                    "node_id": node_id,
                    "ops": [{ "op": "replace_text", "find": find, "html": MOCK_OFFICE_LIVE_HTML }],
                }),
            );
        }
    }
    None
}

/// モック AI が追記する整形テキスト（決定的）。
const MOCK_NOTE_EDIT_MD: &str = "\n## サマリー\n\n- 全社売上は前年同期比 +18%。新規顧客の獲得が牽引。\n- 既存顧客の継続率も 92% → 95% へ改善。\n\n## 課題と次アクション\n\n- 西日本エリアが横ばい（競合の価格施策の影響）。\n- 来期は単価改善とチャネル戦略の見直しを実施する。\n";

/// モック AI が表示中スライドへ差し替える決定的な本文 HTML（e2e が `data-ai-edited` で検出）。
const MOCK_SLIDE_EDIT_HTML: &str =
    "<section class=\"layout-content\" data-ai-edited=\"1\"><h2>AI が改訂したスライド</h2>\
     <p class=\"lead\">選択範囲を踏まえて要点を整理しました。</p><ul><li>結論を先頭に</li><li>数値の根拠を明示</li></ul></section>";

/// ノートの提案モード（#886）: `notesuggest:<node_id>` で、語句の差し替えと節の削除を提案として
/// 入れる（消す側は削除の提案の印・入れる側は提案の印。承認/棄却を E2E で確かめる）。
pub(super) fn note_suggest_call(
    req: &GenerateRequest,
    user_text: &str,
    prompt_tokens: u64,
) -> Option<DeltaStream> {
    let node_id = user_text.strip_prefix("notesuggest:")?.trim();
    let tool = req.tools.iter().find(|t| t.name == "document.edit")?;
    let input = serde_json::json!({
        "node_id": node_id,
        "mode": "suggest",
        "ops": [
            { "op": "replace_text", "find": "売上は12%増", "replace": "売上は14%増" },
            { "op": "delete_section", "heading": "参考" }
        ],
    });
    Some(tool_call_stream(tool.name.clone(), input, prompt_tokens))
}

/// モック AI が Office 文書（docx）へ追記する決定的な Markdown（officeedit: プレフィックス）。
const MOCK_OFFICE_EDIT_MD: &str = "## AI による追記\n\n選択範囲を踏まえて要点を整理しました。";

/// モック AI が開いているセッションの選択範囲へライブ注入する決定的な HTML（e2e が本文で検出）。
const MOCK_OFFICE_LIVE_HTML: &str = "<p>AI が置き換えた本文です。</p>";

/// 依頼テキストに編集意図のキーワードが含まれるか（要約・質問だけの依頼と区別する）。
///
/// 判定は**ユーザーの指示部分のみ**を対象にする。注入済み `<selection>…</selection>` の中身は
/// データ（選択本文）であり指示ではないため、そこに含まれる「整理」「編集」等で誤起動しては
/// ならない（選択した本文にたまたま編集語があり、ユーザーは質問だけ、というケースを弾く）。
fn wants_edit(user_text: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "整えて",
        "整理",
        "書き直",
        "追記",
        "追加",
        "編集",
        "直して",
        "リライト",
        "まとめて",
    ];
    let instruction = strip_selection_blocks(user_text);
    KEYWORDS.iter().any(|k| instruction.contains(k))
}

/// `<selection …>…</selection>` ブロックを全て取り除き、ユーザーの指示部分だけを残す。
fn strip_selection_blocks(text: &str) -> String {
    const CLOSE: &str = "</selection>";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<selection") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find(CLOSE) else {
            // 閉じタグが無い＝残りは全て選択ブロック内（指示ではない）とみなし捨てる。
            rest = "";
            break;
        };
        rest = &rest[start + end + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

/// 注入された選択デリミタ `<selection kind="<kind>" node_id="UUID" ...>` から node_id を取る。
/// 選択デリミタの本文（excerpt）を取り出す（office.live_edit の replace_text.find 用）。
///
/// history.rs の織り込み形 `<selection kind="..." ...>\n{excerpt}\n</selection>` 前提。
fn selection_excerpt(user_text: &str, kind: &str) -> Option<String> {
    let marker = format!("kind=\"{kind}\"");
    let start = user_text.find(&marker)?;
    let after = &user_text[start..];
    let body_start = after.find('>')? + 1;
    let body = &after[body_start..];
    let body_end = body.find("</selection>")?;
    Some(body[..body_end].trim().to_string())
}

fn selection_node_id(user_text: &str, kind: &str) -> Option<String> {
    let marker = format!("kind=\"{kind}\"");
    let start = user_text.find(&marker)?;
    let after = &user_text[start..];
    let id_start = after.find("node_id=\"")? + "node_id=\"".len();
    let id = &after[id_start..];
    let end = id.find('"')?;
    let candidate = &id[..end];
    // UUID 形（36 文字・ハイフン 4 本）の緩い検証。
    if candidate.len() == 36 && candidate.matches('-').count() == 4 {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// 選択デリミタの `locator={...}`（JSON）から指定フィールドの文字列値を取る
/// （例: slide_selection の `"slide_id":"UUID"`）。history.rs は locator を
/// serde_json の compact Display で織り込むためキーは `"field":"value"` 形になる。
fn selection_locator_field(user_text: &str, kind: &str, field: &str) -> Option<String> {
    let marker = format!("kind=\"{kind}\"");
    let start = user_text.find(&marker)?;
    let after = &user_text[start..];
    let needle = format!("\"{field}\":\"");
    let val_start = after.find(&needle)? + needle.len();
    let rest = &after[val_start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_selection_extracts_node_and_slide_id() {
        // history.rs が織り込む形（node_id 属性 ＋ locator の compact JSON）。
        let text = "ユーザーは次の選択範囲を参照しています。\n\
            <selection kind=\"slide_selection\" node_id=\"11111111-2222-3333-4444-555555555555\" \
            locator={\"slide_id\":\"abcdef01-2345-6789-abcd-ef0123456789\"}>\n<h1>表紙</h1>\n</selection>\n\
            このスライドを書き直して";
        assert_eq!(
            selection_node_id(text, "slide_selection").as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(
            selection_locator_field(text, "slide_selection", "slide_id").as_deref(),
            Some("abcdef01-2345-6789-abcd-ef0123456789")
        );
        assert!(wants_edit(text));
    }

    #[test]
    fn office_selection_extracts_node_id() {
        let text = "<selection kind=\"office_selection\" node_id=\"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\" \
            locator={}>選択本文</selection>\nこの部分を丁寧に書き直して";
        assert_eq!(
            selection_node_id(text, "office_selection").as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert!(wants_edit(text));
    }

    #[test]
    fn note_selection_without_edit_keyword_is_ignored() {
        let text =
            "<selection kind=\"note_selection\" node_id=\"11111111-2222-3333-4444-555555555555\" \
            locator={}>本文</selection>\nこれは何を意味しますか？";
        // 編集キーワードが無ければ document.edit を呼ばない（質問は編集しない）。
        assert!(!wants_edit(text));
    }

    #[test]
    fn edit_keyword_inside_selection_does_not_trigger() {
        // 選択本文（データ）に「整理」「編集」があっても、指示が質問だけなら編集を起動しない。
        let text = "<selection kind=\"slide_selection\" \
            node_id=\"11111111-2222-3333-4444-555555555555\" \
            locator={\"slide_id\":\"abcdef01-2345-6789-abcd-ef0123456789\"}>\
            この章では在庫の整理と編集の手順を説明します。</selection>\n\
            この内容は正しいですか？";
        assert!(!wants_edit(text), "選択本文内のキーワードでは起動しない");
        // 指示側に編集語があれば起動する（対照）。
        let with_intent = format!("{text}\nこのスライドを書き直して");
        assert!(wants_edit(&with_intent));
    }
}

#[cfg(test)]
mod conversation_title_tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn returns_first_line_inside_conversation_tags() {
        let mut s = conversation_title_call(
            "<conversation>\n\n  経費の締め日は？\n次の行\n</conversation>",
            1,
        )
        .expect("包みがあれば応答する");
        let mut out = String::new();
        while let Some(Ok(d)) = s.next().await {
            if let crate::model::StreamDelta::TextDelta { text } = d {
                out.push_str(&text);
            }
        }
        assert_eq!(out.trim(), "経費の締め日は？");
        assert!(conversation_title_call("経費の締め日は？", 1).is_none());
    }
}

/// `echotool:`・`echohistory:`（PIT-84・D-214 の結合テストの駆動）と、既存の駆動とぶつからないこと。
#[cfg(test)]
mod echo_tests {
    use futures::StreamExt;

    use super::super::stub::StubProvider;
    use super::*;
    use crate::model::{Message, StopReason, StreamDelta, ToolDef};
    use crate::provider::LlmProvider;

    /// 流れた本文・呼んだツール（名前と入力）・止まった理由。
    #[derive(Debug, Default)]
    struct Seen {
        text: String,
        calls: Vec<(String, serde_json::Value)>,
        stop: Option<StopReason>,
    }

    async fn drain(mut s: DeltaStream) -> Seen {
        let mut seen = Seen::default();
        let mut names = std::collections::HashMap::new();
        while let Some(ev) = s.next().await {
            match ev.unwrap() {
                StreamDelta::TextDelta { text } => seen.text.push_str(&text),
                StreamDelta::ToolUseStart { id, name } => {
                    names.insert(id, name);
                }
                StreamDelta::ToolUseStop { id, input } => {
                    seen.calls
                        .push((names.remove(&id).unwrap_or_default(), input));
                }
                StreamDelta::Done { stop_reason, .. } => seen.stop = Some(stop_reason),
                _ => {}
            }
        }
        seen
    }

    /// スタブの本体（どの駆動が先に拾うかまで含めて）に流す。
    async fn stub(req: &GenerateRequest) -> Seen {
        drain(StubProvider::new().stream(req).await.unwrap()).await
    }

    fn tools(req: &mut GenerateRequest, names: &[&str]) {
        for name in names {
            req.tools
                .push(ToolDef::new(*name, "d", serde_json::json!({})));
        }
    }

    /// 1 ターン目のツールの呼び出しと、その結果（`id` で結ぶ）を足す。
    fn with_result(req: &mut GenerateRequest, tool: &str, content: &str, is_error: bool) {
        req.messages.push(Message {
            role: Role::Assistant,
            content: vec![Block::ToolUse {
                id: "c1".into(),
                name: tool.into(),
                input: serde_json::json!({}),
            }],
        });
        req.messages.push(Message {
            role: Role::Tool,
            content: vec![Block::tool_result("c1", content, is_error)],
        });
    }

    /// echotool は 1 ターン目に渡した入力でツールを呼び、結果が返ったらその本文をそのまま返す（改行も保つ）。
    #[tokio::test]
    async fn echotool_calls_the_tool_then_returns_its_result() {
        let text = r#"echotool:try_workflow {"workflow_id":"w1","version":2}"#;
        let mut req = GenerateRequest::new(vec![Message::text(Role::User, text)]);
        tools(&mut req, &["doc_search", "try_workflow"]);
        let first = stub(&req).await;
        assert_eq!(
            first.calls,
            vec![(
                "try_workflow".to_string(),
                serde_json::json!({ "workflow_id": "w1", "version": 2 })
            )]
        );
        assert_eq!(first.stop, Some(StopReason::ToolUse));
        assert!(first.text.is_empty(), "{}", first.text);

        with_result(
            &mut req,
            "try_workflow",
            "試運転: 失敗 / run: r\n画面: /workflows/w1",
            false,
        );
        let second = stub(&req).await;
        assert!(second.calls.is_empty(), "{:?}", second.calls);
        assert_eq!(second.text, "試運転: 失敗 / run: r\n画面: /workflows/w1");
        assert_eq!(second.stop, Some(StopReason::EndTurn));

        // 誤りの結果もそのまま返す（回答に写るものを確かめる駆動なので、言い換えない）。
        let mut failed = GenerateRequest::new(vec![Message::text(Role::User, text)]);
        tools(&mut failed, &["try_workflow"]);
        with_result(&mut failed, "try_workflow", "v9 はありません。", true);
        assert_eq!(stub(&failed).await.text, "v9 はありません。");
    }

    /// 提示に無いツールは呼ばず、本文の応答へ落ちる（calltool: と同じ）。
    #[tokio::test]
    async fn echotool_does_not_call_a_tool_that_is_not_offered() {
        let text = "echotool:try_workflow {}";
        let mut req = GenerateRequest::new(vec![Message::text(Role::User, text)]);
        tools(&mut req, &["doc_search"]);
        assert!(echo_tool_call(&req, text, 1).is_none());
        let seen = stub(&req).await;
        assert!(seen.calls.is_empty(), "{:?}", seen.calls);
        assert_eq!(seen.text, format!("回答: {text}"));
    }

    /// echohistory は受け取った本文とツールの結果を、届いた順に改行でつないで返す。system・思考・呼び出しは返さない。
    /// ツールが提示されていても呼ばない。
    #[tokio::test]
    async fn echohistory_returns_texts_and_tool_results() {
        let mut req = GenerateRequest::new(vec![
            Message::text(Role::User, "前の発話"),
            Message {
                role: Role::Assistant,
                content: vec![
                    Block::Thinking {
                        text: "思考の本文".into(),
                    },
                    Block::Text {
                        text: "前の回答".into(),
                    },
                ],
            },
        ]);
        req.system = Some("system の本文".into());
        with_result(&mut req, "doc_search", "結果の本文", false);
        req.messages.push(Message::text(Role::User, "echohistory:"));
        tools(&mut req, &["doc_search", "try_workflow"]);
        let seen = stub(&req).await;
        assert!(seen.calls.is_empty(), "{:?}", seen.calls);
        assert_eq!(seen.text, "前の発話\n前の回答\n結果の本文\nechohistory:");
        for absent in ["system の本文", "思考の本文"] {
            assert!(!seen.text.contains(absent), "{absent}: {}", seen.text);
        }
        assert!(echo_history_call(&req, "前の発話", 1).is_none());
    }

    /// 新しい接頭辞は、既存の駆動の拾い方を変えない（calltool: の 2 ターン目の門・search: の tool_trigger・
    /// fixwf: の段・echosystem:）。接頭辞が文の途中にあるだけなら拾わない。
    #[tokio::test]
    async fn echo_prefixes_leave_other_drivers_alone() {
        // calltool: は 2 ターン目に呼び直さず「回答: 〜」で終える（has_tool_result の門）。
        let call = r#"calltool:try_workflow {"workflow_id":"w1","version":1}"#;
        let mut req = GenerateRequest::new(vec![Message::text(Role::User, call)]);
        tools(&mut req, &["try_workflow"]);
        assert_eq!(stub(&req).await.calls.len(), 1);
        with_result(&mut req, "try_workflow", "観測", false);
        let after = stub(&req).await;
        assert!(after.calls.is_empty(), "{:?}", after.calls);
        assert_eq!(after.text, format!("回答: {call}"));

        // search: は対応するツールを呼ぶ。
        let mut search = GenerateRequest::new(vec![Message::text(Role::User, "search: 経費")]);
        tools(&mut search, &["try_workflow", "doc_search"]);
        let seen = stub(&search).await;
        assert_eq!(seen.calls.len(), 1);
        assert_eq!(seen.calls[0].0, "doc_search");

        // fixwf: は list_workflows から始める。
        let mut fix = GenerateRequest::new(vec![Message::text(Role::User, "fixwf:経費")]);
        tools(
            &mut fix,
            &["list_workflows", "read_workflow", "emit_workflow"],
        );
        let seen = stub(&fix).await;
        assert_eq!(
            seen.calls,
            vec![(
                "list_workflows".to_string(),
                serde_json::json!({ "query": "経費" })
            )]
        );

        // echosystem: は system を返す。
        let mut system = GenerateRequest::new(vec![Message::text(Role::User, "echosystem:")]);
        system.system = Some("今日は 2026-11-12".into());
        assert_eq!(stub(&system).await.text, "system: 今日は 2026-11-12");

        // 接頭辞が文の途中にあるだけなら、どちらも拾わない。
        for text in ["説明 echotool:try_workflow {}", "説明 echohistory:"] {
            let mut req = GenerateRequest::new(vec![Message::text(Role::User, text)]);
            tools(&mut req, &["try_workflow"]);
            let seen = stub(&req).await;
            assert!(seen.calls.is_empty(), "{text}: {:?}", seen.calls);
            assert_eq!(seen.text, format!("回答: {text}"));
        }
    }
}
