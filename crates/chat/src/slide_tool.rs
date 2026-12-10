//! AI スライド共同編集ツール（slide.read / slide.edit・Task 11.3・design §4.8.3）。
//!
//! エージェントは**共同編集参加者**としてスライド（Yjs）を編集する。人間と同じ
//! `editor@file` 権限で判定し（confused-deputy 回避・昇格しない）、編集は共有 Yjs
//! ドキュメントへ適用されて人間の並行編集と収束する（排他なし）。HTML 入力は
//! collab 側適用時に必ずサニタイズされる（PIT-40 第1層）。

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use agent_core::{SlideDraft, Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use collab::CollabHub;
use serde::Deserialize;
use storage::StorageService;
use uuid::Uuid;

use crate::slide_templates::{design_guidance, is_known_theme, unknown_classes, THEMES};
use crate::slide_values::{value_unit_problems, ValueUnitProblem};

/// AI の HTML に語彙に無いクラスがあれば差し戻す。語彙に無いクラスには描画の CSS が当たらず、
/// 作った部品（例 `div.funnel`）が素の文字の縦並びに崩れて、下端からもはみ出す（モデルに組み直させる）。
fn reject_unknown_classes<'a>(htmls: impl IntoIterator<Item = &'a str>) -> Result<(), ToolError> {
    let mut unknown: Vec<String> = Vec::new();
    for class in htmls.into_iter().flat_map(unknown_classes) {
        if !unknown.contains(&class) {
            unknown.push(class);
        }
    }
    if unknown.is_empty() {
        return Ok(());
    }
    // 閉じない引用符などで長い値が来ても、エラーに本文を丸ごと載せない（1 つ 40 字・10 個まで）。
    const MAX_SHOWN: usize = 10;
    const MAX_CHARS: usize = 40;
    let mut shown: Vec<String> = unknown
        .iter()
        .take(MAX_SHOWN)
        .map(|class| match class.char_indices().nth(MAX_CHARS) {
            Some((at, _)) => format!("{}…", &class[..at]),
            None => class.clone(),
        })
        .collect();
    if unknown.len() > MAX_SHOWN {
        shown.push(format!("ほか {} 個", unknown.len() - MAX_SHOWN));
    }
    Err(ToolError::Invalid(format!(
        "スライドの指針に無いクラスがあります: {}。指針のクラスだけで組み直してください\
         （合う部品が無ければ table・hbars・steps・cols などで表します）。",
        shown.join(", ")
    )))
}

/// スライドごとの単位の書き方の誤り。左はどのスライドか（「2 枚目」など、差し戻しの文言に添える）。
type LabeledProblems = Vec<(String, ValueUnitProblem)>;

fn value_problems<'a>(htmls: impl IntoIterator<Item = (String, &'a str)>) -> LabeledProblems {
    htmls
        .into_iter()
        .flat_map(|(label, html)| {
            value_unit_problems(html)
                .into_iter()
                .map(move |problem| (label.clone(), problem))
        })
        .collect()
}

/// 編集の誤りのうち、編集前のデッキ（正規化 JSON）に無かったものだけを残す。人が作ったスライドの移動
/// （削除と挿入）・複製・書き戻しは、エディタで置いた単位の無い値をそのまま運ぶので差し戻さない。
/// 値の文字ごとに数え、デッキにある数を越えた分だけを新しい誤りとする。
fn new_problems(found: LabeledProblems, deck_json: &str) -> LabeledProblems {
    let deck: serde_json::Value = serde_json::from_str(deck_json).unwrap_or_default();
    let mut existing: HashMap<ValueUnitProblem, usize> = HashMap::new();
    for html in deck["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slide| slide["html"].as_str())
    {
        for problem in value_unit_problems(html) {
            *existing.entry(problem).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|(_, problem)| match existing.get_mut(problem) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// 数値のカードとグラフの値の単位の書き方が誤っていれば差し戻す。`unit` の無い `stat-value` は単位まで数字の
/// 大きさで組まれてカードの幅を越えて折れ、「万」「億」だけの単位は何を数えた数かが読めない。
fn reject_value_units(problems: LabeledProblems) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 5;
    const MAX_CHARS: usize = 20;
    let short = |label: &str, text: &str| match text.char_indices().nth(MAX_CHARS) {
        Some((at, _)) => format!("{label}の「{}…」", &text[..at]),
        None => format!("{label}の「{text}」"),
    };
    let (mut no_unit, mut no_number, mut split, mut bare) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (label, problem) in problems {
        match problem {
            ValueUnitProblem::NoUnit(text) => no_unit.push(short(&label, &text)),
            ValueUnitProblem::NoNumber(text) => no_number.push(short(&label, &text)),
            ValueUnitProblem::SplitUnit(text) => split.push(short(&label, &text)),
            ValueUnitProblem::BareMagnitude { value, unit } => {
                bare.push(format!("{}（単位が「{unit}」）", short(&label, &value)));
            }
        }
    }
    let list = |items: &[String]| {
        let shown = items[..items.len().min(MAX_SHOWN)].join("・");
        if items.len() > MAX_SHOWN {
            format!("{shown} ほか {} 個", items.len() - MAX_SHOWN)
        } else {
            shown
        }
    };
    let mut msgs = Vec::new();
    if !no_unit.is_empty() {
        msgs.push(format!(
            "単位（span.unit）が無いか空の stat-value があります: {}。数字と <span class=\"unit\">単位</span> で書いてください\
             （時間は 1 つの単位にまとめる。例 1時間30分 なら 90<span class=\"unit\">分</span>。\
             数で表せない内容は stat-value にせず、見出しや本文に書きます）。",
            list(&no_unit)
        ));
    }
    if !no_number.is_empty() {
        msgs.push(format!(
            "数字の無い stat-value があります: {}。数で表せない内容は stat-value にせず、見出しや本文に書きます。",
            list(&no_number)
        ));
    }
    if !split.is_empty() {
        msgs.push(format!(
            "unit を 2 つ以上持つ値があります: {}。単位は 1 つにまとめてください\
             （1時間30分 なら 90<span class=\"unit\">分</span>）。",
            list(&split)
        ));
    }
    if !bare.is_empty() {
        msgs.push(format!(
            "単位が桁だけの値があります: {}。何を数えた数かまで 1 つの unit に入れてください\
             （<span class=\"unit\">万件</span>・<span class=\"unit\">億円</span>。億と万を混ぜず、百万・千万は万・億に直します）。",
            list(&bare)
        ));
    }
    if msgs.is_empty() {
        Ok(())
    } else {
        Err(ToolError::Invalid(msgs.join("")))
    }
}

/// 編集の操作のうち、スライドの本文を書くもの（追加・挿入・置換）の HTML。
fn op_html(op: &collab::slide::SlideEditOp) -> Option<&str> {
    match op {
        collab::slide::SlideEditOp::AppendSlide { html, .. }
        | collab::slide::SlideEditOp::InsertSlideAfter { html, .. }
        | collab::slide::SlideEditOp::ReplaceSlide { html, .. } => Some(html),
        // 本文の HTML を持たない操作。HTML を持つ操作を足したら、上へ並べて検査に通す。
        collab::slide::SlideEditOp::RemoveSlide { .. }
        | collab::slide::SlideEditOp::SetNotes { .. }
        | collab::slide::SlideEditOp::SetBackground { .. }
        | collab::slide::SlideEditOp::SetMeta { .. } => None,
    }
}

/// collab のエラーを**モデルが読む error 観測**へ写す（fail-closed・存在秘匿）。
fn denied_outcome(err: &collab::CollabError) -> ToolOutcome {
    use collab::CollabError as CE;
    let msg = match err {
        // 権限なしと未検出は同一メッセージに畳む（存在秘匿・API 層の 404 統一と同じ契約）。
        CE::Forbidden(_)
        | CE::Authz(_)
        | CE::NotFound(_)
        | CE::Storage(storage::StorageError::Forbidden | storage::StorageError::NotFound) => {
            "指定されたスライドにアクセスできません（存在しないか、権限がありません）。"
        }
        _ => "スライド編集に失敗しました。",
    };
    ToolOutcome::error(msg)
}

/// スライドの現在内容（正規化 JSON）を読むツール（編集前の把握に使う）。
pub struct SlideReadTool {
    collab: Arc<CollabHub>,
    storage: Arc<StorageService>,
}

impl SlideReadTool {
    pub fn new(collab: Arc<CollabHub>, storage: Arc<StorageService>) -> Self {
        SlideReadTool { collab, storage }
    }
}

#[derive(Debug, Deserialize)]
struct ReadInput {
    /// 対象スライド（.slide ファイル）の ID。
    node_id: Uuid,
}

#[async_trait::async_trait]
impl Tool for SlideReadTool {
    fn name(&self) -> &str {
        ToolName::SlideRead.as_str()
    }
    fn description(&self) -> &'static str {
        "スライド（.slide ファイル）の現在の内容を正規化 JSON で読み取る（各スライドの\
         id・本文 HTML・スピーカーノート・メタデータ）。slide.edit で編集する前に、\
         スライド構成と id を把握するために使う。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "node_id": { "type": "string", "format": "uuid", "description": "スライドのノード ID" }
            },
            "required": ["node_id"]
        })
    }

    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: ReadInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        let node = match self
            .storage
            .get_metadata(ctx, input.node_id, trace_id)
            .await
        {
            Ok(node) => node,
            Err(e) => return Ok(denied_outcome(&collab::CollabError::Storage(e))),
        };
        match self.collab.read_slide_json(ctx, &node).await {
            Ok(json) => Ok(ToolOutcome::ok(format!(
                "# スライド「{}」の現在の内容（正規化 JSON）\n\n```json\n{json}```",
                node.name
            ))),
            Err(e) => Ok(denied_outcome(&e)),
        }
    }
}

/// スライドを共同編集参加者として編集するツール。
pub struct SlideEditTool {
    collab: Arc<CollabHub>,
    storage: Arc<StorageService>,
}

impl SlideEditTool {
    pub fn new(collab: Arc<CollabHub>, storage: Arc<StorageService>) -> Self {
        SlideEditTool { collab, storage }
    }
}

#[derive(Debug, Deserialize)]
struct EditInput {
    /// 対象スライド（.slide ファイル）の ID。
    node_id: Uuid,
    /// 編集操作列（順に適用）。
    ops: Vec<collab::slide::SlideEditOp>,
}

#[async_trait::async_trait]
impl Tool for SlideEditTool {
    fn name(&self) -> &str {
        ToolName::SlideEdit.as_str()
    }
    fn description(&self) -> &'static str {
        // テーマカタログ＋デザイン指針を焼き込む（閉集合の語彙・design §4.8.3）。
        static DESC: LazyLock<String> = LazyLock::new(|| {
            format!(
                "スライド（.slide ファイル）を共同編集参加者として編集する。人間が編集中でも安全に\
                 同時編集できる（CRDT で収束）。操作: append_slide（末尾に追加）/ insert_slide_after\
                 （指定 id の直後に挿入）/ replace_slide（本文 HTML 置換）/ remove_slide / set_notes\
                 （スピーカーノート）/ set_background（{{\"color\":\"#rrggbb\"}}）/ set_meta（title・\
                 theme_id・footer（全スライド共通のフッター文言）・page_numbers（\"off\" で\
                 ページ番号を消す）等）。編集前に slide.read で構成と id を確認すること。{}",
                design_guidance()
            )
        });
        DESC.as_str()
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "node_id": { "type": "string", "format": "uuid", "description": "スライドのノード ID" },
                "ops": {
                    "type": "array",
                    "description": "編集操作列（順に適用）",
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": {
                                "type": "string",
                                "enum": ["append_slide", "insert_slide_after", "replace_slide",
                                          "remove_slide", "set_notes", "set_background", "set_meta"]
                            },
                            "slide_id": { "type": "string", "description": "対象スライド id（append_slide/set_meta 以外で必須）" },
                            "html": { "type": "string", "description": "スライド本文 HTML（append_slide/insert_slide_after/replace_slide・最上位は <section class=\"layout-…\">）" },
                            "notes": { "type": "string", "description": "スピーカーノート（set_notes・追加系では任意）" },
                            "bg": { "type": "object", "description": "背景指定（set_background・例 {\"color\":\"#ffffff\"}）" },
                            "key": { "type": "string", "description": "プロパティ名（set_meta・title/theme_id/tags/任意）" },
                            "value": { "type": "string", "description": "プロパティ値（set_meta）" }
                        },
                        "required": ["op"]
                    }
                }
            },
            "required": ["node_id", "ops"]
        })
    }

    /// 破壊的（既存スライドを書き換え得る）ため確認対象。承認ゲートの対象になる。
    fn requires_confirmation(&self) -> bool {
        true
    }

    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: EditInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        if input.ops.is_empty() {
            return Err(ToolError::Invalid("ops が空です".into()));
        }
        reject_unknown_classes(input.ops.iter().filter_map(op_html))?;
        let units = value_problems(input.ops.iter().enumerate().filter_map(|(i, op)| {
            op_html(op).map(|html| (format!("ops の {} 番目", i + 1), html))
        }));
        let node = match self
            .storage
            .get_metadata(ctx, input.node_id, trace_id)
            .await
        {
            Ok(node) => node,
            Err(e) => return Ok(denied_outcome(&collab::CollabError::Storage(e))),
        };
        if !units.is_empty() {
            // 誤りがあるときだけ編集前のデッキを読み、元から無かった誤りだけを差し戻す。
            let deck = match self.collab.read_slide_json(ctx, &node).await {
                Ok(json) => json,
                Err(e) => return Ok(denied_outcome(&e)),
            };
            reject_value_units(new_problems(units, &deck))?;
        }
        let report = match self
            .collab
            .apply_ai_slide_edit(ctx, &node, &input.ops)
            .await
        {
            Ok(report) => report,
            Err(e) => return Ok(denied_outcome(&e)),
        };

        use std::fmt::Write as _;
        let mut content = format!(
            "スライド「{}」を編集しました（{} 件適用）。",
            node.name, report.applied
        );
        if !report.skipped.is_empty() {
            let _ = write!(
                content,
                "\n次の操作は対象が見つからずスキップしました: {}",
                report.skipped.join(", ")
            );
        }
        let outcome = if report.applied == 0 {
            ToolOutcome::error(content)
        } else {
            ToolOutcome::ok(content)
        };
        Ok(outcome)
    }
}

/// AI 生成スライドを**下書き**として用意するツール（slide_draft カード化・Task 11.3）。
///
/// 「パワポ/スライドを作って」等の依頼に対し、スライド一式を**下書き**として返す（この時点では
/// StorageService へは作らない）。フロントは下書きスライド画面を開き、ユーザーがそこで AI と
/// 内容を詰めてから「ドライブに保存」を押して初めてスライドを実体化する（save_note と同型の
/// 下書き確定型・issue #282 の状態機械をスライドへ展開）。
///
/// 下書きは**会話内で name をキーに識別**する: 同じ name で呼び直すと同じ下書きが更新され、
/// 別 name なら別の下書きになる。ストレージ書込を伴わないため確認ゲートは不要（確定は UI の
/// 保存ボタンが担う・fail-closed はそちら）。HTML はこの時点でサニタイズし、「サニタイズ済みが
/// 正規形」を下書きにも保証する（PIT-40 第1層）。
///
/// ツール一式は run ごとに作るので、この run で作った下書きを名前ごとに覚えておける。
/// `append` はそれに数枚ずつ足す（1 回の呼び出しで全枚数を書くと出力上限を超え、20 枚 ×
/// 長いノートは作り切れずに利用者へ続きを聞き返していた・プレビュー検証 S5）。
pub struct SaveSlideTool {
    drafts: Mutex<HashMap<String, collab::slide::SlideDoc>>,
}

impl SaveSlideTool {
    pub fn new() -> Self {
        SaveSlideTool {
            drafts: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for SaveSlideTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
struct SaveSlideInput {
    /// スライド名（`.slide` は自動付与）。下書きの識別キーも兼ねる。
    name: String,
    /// スライド列（先頭が表紙）。
    slides: Vec<SaveSlideItem>,
    /// テーマ（カタログの閉集合・省略可）。
    #[serde(default)]
    theme_id: Option<String>,
    /// 保存先フォルダ（保存ダイアログの初期値にするだけ・確定は人・#942）。
    /// `"root"` はルートへ戻す指定、省略は前回の指定を保つ。
    #[serde(default, deserialize_with = "crate::drive_tool::de_draft_parent")]
    parent_id: Option<String>,
    /// true なら、この run で同じ name に作った下書きの末尾へ slides を足す。
    #[serde(default)]
    append: bool,
}

#[derive(Debug, Deserialize)]
struct SaveSlideItem {
    /// スライド本文 HTML（基本要素サブセット・サーバ側でサニタイズされる）。
    html: String,
    /// スピーカーノート（任意）。
    #[serde(default)]
    notes: Option<String>,
}

#[async_trait::async_trait]
impl Tool for SaveSlideTool {
    fn name(&self) -> &str {
        ToolName::SaveSlide.as_str()
    }
    fn description(&self) -> &'static str {
        static DESC: LazyLock<String> = LazyLock::new(|| {
            format!(
                "会話で生成したスライド一式を新しいスライドの下書きとして用意する。ユーザーが\
                 「パワポを作って」「スライドにして」等と依頼したときに使う。呼ぶと下書きスライド\
                 画面が開き、ユーザーはそこで内容を確認・編集してから自分で「ドライブに保存」して\
                 確定する（このツールは保存しない）。内容を直す場合は**同じ name で呼び直す**と\
                 同じ下書きが更新される。別のスライドを同時に作る場合は別の name で呼ぶ。\
                 保存先を指定されたら drive.find でフォルダ id を調べて parent_id に渡す\
                 （保存画面の保存先の初期値になる）。**枚数が多い・ノートが長いときは**、最初の\
                 呼び出しで数枚作り、続きは同じ name・append=true で数枚ずつ足す（1 回は 5 枚程度\
                 まで。ノート（発表原稿）が長いときは 2〜3 枚ずつ。全枚数を 1 回で書くと出力上限で\
                 切れる。原稿は思考の中で下書きせず、呼び出しの引数に直接書く）。利用者に続きを確認せず、依頼の\
                 枚数まで足し切る。{}",
                design_guidance()
            )
        });
        DESC.as_str()
    }
    fn input_schema(&self) -> serde_json::Value {
        let theme_ids: Vec<&str> = THEMES.iter().map(|t| t.id.as_str()).collect();
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "スライド名（.slide は自動付与）。同じ name で呼び直すと同じ下書きを更新する" },
                "slides": {
                    "type": "array",
                    "description": "スライド列（先頭が表紙）",
                    "items": {
                        "type": "object",
                        "properties": {
                            "html": { "type": "string", "description": "スライド本文 HTML（1280×720 前提・最上位は <section class=\"layout-…\">・指針のクラス語彙だけで組み style で色を書かない）" },
                            "notes": { "type": "string", "description": "スピーカーノート（任意）" }
                        },
                        "required": ["html"]
                    }
                },
                "theme_id": { "type": "string", "enum": theme_ids, "description": "テーマ（省略可・カタログの閉集合）" },
                "parent_id": { "type": "string", "description": "保存先フォルダの id（保存画面の初期値になる）。ルートに戻すときは \"root\"。省略すると前回の指定のまま" },
                "append": { "type": "boolean", "description": "true なら、この会話の実行中に同じ name で作った下書きの末尾へ slides を追加する（数枚ずつ作るとき）" }
            },
            "required": ["name", "slides"]
        })
    }
    /// 下書きは StorageService へ書かない（確定は UI の保存ボタン）。承認ゲートは不要。
    fn requires_confirmation(&self) -> bool {
        false
    }

    async fn call(
        &self,
        _ctx: &AuthContext,
        input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: SaveSlideInput = serde_json::from_value(input)
            .map_err(|e| ToolError::Invalid(format!("入力が不正です: {e}")))?;
        let name = input.name.trim();
        if name.is_empty() {
            return Err(ToolError::Invalid("スライド名を指定してください".into()));
        }
        if input.slides.is_empty() {
            return Err(ToolError::Invalid(
                "slides が空です（1 枚以上指定してください）".into(),
            ));
        }
        // テーマは閉集合で照合する（未知はモデルへ差し戻して自己修正させる・fail-closed）。
        if let Some(theme) = input.theme_id.as_deref() {
            if !is_known_theme(theme) {
                let ids: Vec<&str> = THEMES.iter().map(|t| t.id.as_str()).collect();
                return Err(ToolError::Invalid(format!(
                    "未知の theme_id です: {theme}（利用可能: {}）",
                    ids.join(", ")
                )));
            }
        }
        reject_unknown_classes(input.slides.iter().map(|s| s.html.as_str()))?;
        reject_value_units(value_problems(
            input
                .slides
                .iter()
                .enumerate()
                .map(|(i, s)| (format!("{} 枚目", i + 1), s.html.as_str())),
        ))?;
        // 表示名は .slide を落として持つ（下書きカード/画面のタイトル用）。保存時に付与する。
        let display_name = name.strip_suffix(".slide").unwrap_or(name);
        // 下書き本文もサニタイズする（「サニタイズ済みが正規形」を下書きにも保証・PIT-40）。
        let new_slides: Vec<collab::slide::Slide> = input
            .slides
            .into_iter()
            .map(|s| collab::slide::Slide {
                id: Uuid::new_v4().to_string(),
                html: collab::slide::sanitize_html(&s.html),
                notes: s.notes.unwrap_or_default(),
                bg: None,
                hidden: false,
            })
            .collect();
        let added = new_slides.len();
        let mut drafts = self
            .drafts
            .lock()
            .map_err(|_| ToolError::Internal("下書きの状態が壊れています".into()))?;
        let doc = if input.append {
            // 先に作った下書きが無いのに追記だけ出すと、前半の無い下書きで上書きしてしまう
            // （run の再開などで状態が消えた場合）。黙って作らず、全枚数での作り直しを促す。
            let Some(prev) = drafts.get_mut(display_name) else {
                return Err(ToolError::Invalid(format!(
                    "この実行で先に作った下書き「{display_name}」が見つからないため追加できません。\
                     append を付けずに、全スライドを指定して呼び直してください。"
                )));
            };
            prev.slides.extend(new_slides);
            if let Some(theme) = input.theme_id {
                prev.meta.extra.insert("theme_id".into(), theme);
            }
            prev.clone()
        } else {
            let mut meta = collab::note::NoteMeta {
                title: Some(display_name.to_string()),
                ..Default::default()
            };
            if let Some(theme) = input.theme_id {
                meta.extra.insert("theme_id".into(), theme);
            }
            let doc = collab::slide::SlideDoc {
                meta,
                slides: new_slides,
            };
            drafts.insert(display_name.to_string(), doc.clone());
            doc
        };
        drop(drafts);
        let count = doc.slides.len();
        let content = doc.to_json();
        let message = if input.append {
            format!(
                "下書きスライド「{display_name}」に {added} 枚追加しました（計 {count} 枚）。\
                 依頼の枚数に届いていなければ、同じ name・append=true で続きを追加してください。"
            )
        } else {
            format!(
                "下書きスライド「{display_name}」を用意しました（{count} 枚）。画面で内容を確認・\
                 編集し、「ドライブに保存」で確定してください。"
            )
        };
        let mut outcome = ToolOutcome::ok(message);
        outcome.slide_drafts.push(SlideDraft {
            name: display_name.to_string(),
            content,
            parent_id: input.parent_id,
        });
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    //! error 写像（`denied_outcome`）と入力デシリアライズの純関数部分を検証する。
    //! hub 経由の適用・認可は crates/collab/tests/slide_ai_edit_it.rs が担う。
    use super::*;

    fn slides_in(outcome: &ToolOutcome) -> Vec<(String, String)> {
        let doc =
            collab::slide::SlideDoc::from_json(&outcome.slide_drafts[0].content).expect("json");
        doc.slides.into_iter().map(|s| (s.html, s.notes)).collect()
    }

    /// 数枚ずつ作れる: append は同じ run の下書きの末尾へ足し、全枚数の下書きを出す（S5）。
    #[tokio::test]
    async fn appendは同じ実行の下書きに足して全枚数を出す() {
        let tool = SaveSlideTool::new();
        let first = tool
            .call(
                &ctx(),
                serde_json::json!({"name": "研修", "slides": [{"html": "<h1>1</h1>", "notes": "n1"}]}),
                None,
            )
            .await
            .expect("first");
        assert_eq!(slides_in(&first).len(), 1);
        let more = tool
            .call(
                &ctx(),
                serde_json::json!({"name": "研修", "append": true,
                    "slides": [{"html": "<h1>2</h1>"}, {"html": "<h1>3</h1>", "notes": "n3"}]}),
                None,
            )
            .await
            .expect("append");
        let got = slides_in(&more);
        assert_eq!(got.len(), 3);
        assert!(got[0].0.contains('1') && got[0].1 == "n1");
        assert!(got[2].0.contains('3') && got[2].1 == "n3");
        assert!(
            more.content.contains("2 枚追加") && more.content.contains("計 3 枚"),
            "{}",
            more.content
        );
        // append なしで呼び直すと置き換え（従来どおり）。
        let replaced = tool
            .call(
                &ctx(),
                serde_json::json!({"name": "研修", "slides": [{"html": "<h1>x</h1>"}]}),
                None,
            )
            .await
            .expect("replace");
        assert_eq!(slides_in(&replaced).len(), 1);
    }

    /// 先に作った下書きが無い append は作らない（前半の無い下書きで上書きしない）。
    #[tokio::test]
    async fn 先の下書きが無いappendは拒否する() {
        let tool = SaveSlideTool::new();
        let err = tool
            .call(
                &ctx(),
                serde_json::json!({"name": "研修", "append": true, "slides": [{"html": "<h1>2</h1>"}]}),
                None,
            )
            .await
            .expect_err("no base draft");
        assert!(matches!(err, ToolError::Invalid(m) if m.contains("全スライドを指定して")));
    }

    #[test]
    fn denied_outcomeは権限と存在を秘匿して畳む() {
        use collab::CollabError as CE;
        // Forbidden と NotFound が**同一メッセージ**であること（応答文からスライドの
        // 存在有無を判別させない・存在秘匿の契約）。
        let forbidden = denied_outcome(&CE::Forbidden("x".into())).content;
        let not_found = denied_outcome(&CE::NotFound("x".into())).content;
        assert_eq!(forbidden, not_found);
        assert_eq!(
            denied_outcome(&CE::Storage(storage::StorageError::Forbidden)).content,
            denied_outcome(&CE::Storage(storage::StorageError::NotFound)).content
        );
        assert!(forbidden.contains("アクセスできません"));
        assert!(denied_outcome(&CE::InvalidUpdate("x".into()))
            .content
            .contains("失敗しました"));
        assert!(denied_outcome(&CE::Forbidden("x".into())).is_error);
    }

    #[test]
    fn edit入力はopsのタグ付きenumでデシリアライズできる() {
        let input: EditInput = serde_json::from_value(serde_json::json!({
            "node_id": "0190f9a0-0000-7000-8000-000000000000",
            "ops": [
                { "op": "append_slide", "html": "<h2>追加</h2>", "notes": "メモ" },
                { "op": "replace_slide", "slide_id": "s1", "html": "<h1>置換</h1>" },
                { "op": "set_meta", "key": "title", "value": "提案書" }
            ]
        }))
        .expect("deserialize");
        assert_eq!(input.ops.len(), 3);
        assert!(matches!(
            input.ops[0],
            collab::slide::SlideEditOp::AppendSlide { .. }
        ));
        assert!(matches!(
            input.ops[1],
            collab::slide::SlideEditOp::ReplaceSlide { .. }
        ));
    }

    fn ctx() -> authz::AuthContext {
        authz::AuthContext::new(
            authz::Principal {
                kind: authz::PrincipalKind::User,
                id: "alice".into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: None,
            },
            "acme".into(),
            authz::TenantId::parse("default").unwrap(),
        )
    }

    /// save_slide は保存せず下書き（slide_draft）を出す・確認ゲートは不要（Task 11.3）。
    /// content は正規化スライド JSON で、HTML はサニタイズ済み・theme_id がメタに載る。
    #[tokio::test]
    async fn save_slideは書き込まず下書きを出しhtmlをサニタイズする() {
        let tool = SaveSlideTool::new();
        assert!(!tool.requires_confirmation(), "下書きは確認ゲート不要");
        let out = tool
            .call(
                &ctx(),
                serde_json::json!({
                    "name": "提案書.slide",
                    "theme_id": "warm",
                    "slides": [
                        { "html": "<h1>表紙</h1><script>alert(1)</script>", "notes": "挨拶" },
                        { "html": "<h2>本題</h2>" }
                    ]
                }),
                None,
            )
            .await
            .expect("call");
        assert!(!out.is_error);
        assert!(out.artifacts.is_empty(), "保存はしない（成果物を出さない）");
        assert_eq!(out.slide_drafts.len(), 1, "下書きを 1 件出す");
        let draft = &out.slide_drafts[0];
        assert_eq!(draft.name, "提案書", ".slide を落として持つ");
        let doc = collab::slide::SlideDoc::from_json(&draft.content).expect("正規化 JSON");
        assert_eq!(doc.slides.len(), 2);
        assert!(!doc.slides[0].html.contains("script"), "サニタイズ済み");
        assert!(doc.slides[0].html.contains("表紙"));
        assert_eq!(doc.slides[0].notes, "挨拶");
        assert_eq!(doc.meta.title.as_deref(), Some("提案書"));
        assert_eq!(
            doc.meta.extra.get("theme_id").map(String::as_str),
            Some("warm")
        );
    }

    /// 空名・空 slides・未知 theme_id は Invalid（モデルに自己修正を促す・fail-closed）。
    #[tokio::test]
    async fn save_slideは不正入力を拒否する() {
        let tool = SaveSlideTool::new();
        for input in [
            serde_json::json!({ "name": " ", "slides": [{ "html": "<h1>x</h1>" }] }),
            serde_json::json!({ "name": "a", "slides": [] }),
            serde_json::json!({ "name": "a", "theme_id": "bogus", "slides": [{ "html": "<h1>x</h1>" }] }),
        ] {
            let err = tool.call(&ctx(), input, None).await;
            assert!(matches!(err, Err(ToolError::Invalid(_))));
        }
    }

    /// 指針に無いクラス（作った部品）を使った下書きは、クラスの名前を挙げて差し戻す（素の文字に崩れるため）。
    #[tokio::test]
    async fn save_slideは指針に無いクラスを差し戻す() {
        let tool = SaveSlideTool::new();
        let funnel = r#"<section class="layout-content"><h2>歩留まり</h2><div class="funnel"><div class="funnel-stage"><p class="funnel-label">応募</p></div><div class="funnel-stage"></div></div></section>"#;
        let err = tool
            .call(
                &ctx(),
                serde_json::json!({ "name": "採用", "slides": [
                    { "html": "<section class=\"layout-title\"><h1>表紙</h1></section>" },
                    { "html": funnel }
                ] }),
                None,
            )
            .await;
        assert!(
            matches!(&err, Err(ToolError::Invalid(m)) if m.contains("funnel, funnel-stage, funnel-label") && m.contains("組み直して")),
            "{err:?}"
        );
        // 単位の無い数値のカードも、保存の前に差し戻す。
        let err = tool
            .call(
                &ctx(),
                serde_json::json!({ "name": "採用", "slides": [
                    { "html": "<section class=\"layout-content\"><div class=\"cols\"><div class=\"card\"><p class=\"stat-value\">2時間</p></div></div></section>" }
                ] }),
                None,
            )
            .await;
        assert!(
            matches!(&err, Err(ToolError::Invalid(m)) if m.contains("「2時間」")),
            "{err:?}"
        );
        // 語彙の内側だけなら通る。
        let ok = tool
            .call(
                &ctx(),
                serde_json::json!({ "name": "採用", "slides": [
                    { "html": "<section class=\"layout-content\"><div class=\"hbars\"><div class=\"hbar dim\"><div class=\"hbar-fill w-42\"></div></div></div></section>" }
                ] }),
                None,
            )
            .await;
        assert!(ok.is_ok(), "{ok:?}");
    }

    /// 編集の操作でも、本文を書く操作（追加・挿入・置換）の HTML を同じ規則で差し戻す。
    #[test]
    fn 編集の本文も指針に無いクラスを差し戻す() {
        let ops: Vec<collab::slide::SlideEditOp> = serde_json::from_value(serde_json::json!([
            { "op": "set_notes", "slide_id": "s1", "notes": "class=\"x\"" },
            { "op": "replace_slide", "slide_id": "s1", "html": "<div class=\"cols\"></div>" },
            { "op": "append_slide", "html": "<div class=\"kpi-grid\"></div>" }
        ]))
        .expect("ops");
        let err = reject_unknown_classes(ops.iter().filter_map(op_html));
        assert!(
            matches!(&err, Err(ToolError::Invalid(m)) if m.contains("kpi-grid") && !m.contains(": x")),
            "{err:?}"
        );
    }

    /// エディタの写真のレイアウトを書き戻す編集は通し、長い値や多数のクラスはエラーに丸ごと載せない。
    #[test]
    fn 写真のレイアウトは通し_差し戻しの文は短く切る() {
        let photo = r#"<section class="layout-photo"><div><h2>見出し</h2></div><div class="image-slot"></div></section>"#;
        assert!(reject_unknown_classes([photo]).is_ok());
        let cover = r#"<section class="layout-cover"><div class="image-slot"></div><div class="cover-text"><h1>x</h1></div></section>"#;
        assert!(reject_unknown_classes([cover]).is_ok());

        let long = format!("<div class=\"cols{}\"></div>", "あ".repeat(200));
        let Err(ToolError::Invalid(m)) = reject_unknown_classes([long.as_str()]) else {
            panic!("差し戻されない");
        };
        assert!(m.contains(&format!("cols{}…", "あ".repeat(36))), "{m}");
        assert!(!m.contains(&"あ".repeat(37)), "{m}");

        let many: String = (0..12).map(|n| format!("<p class=\"x{n}\"></p>")).collect();
        let Err(ToolError::Invalid(m)) = reject_unknown_classes([many.as_str()]) else {
            panic!("差し戻されない");
        };
        assert!(m.contains("x9, ほか 2 個"), "{m}");
        assert!(!m.contains("x10"), "{m}");
    }

    fn labeled(htmls: &[&str]) -> LabeledProblems {
        value_problems(
            htmls
                .iter()
                .enumerate()
                .map(|(i, html)| (format!("{} 枚目", i + 1), *html)),
        )
    }

    /// 単位の無い数値のカード・数字の無いカード・分けた単位・桁だけの単位を、何枚目かを添えて差し戻す。
    #[test]
    fn 数値の単位の誤りを差し戻す() {
        let ok = r#"<p class="stat-value">90<span class="unit">分</span></p><p class="hbar-value">3<span class="unit">億円</span></p>"#;
        assert!(reject_value_units(labeled(&[ok])).is_ok());

        let no_unit = r#"<p class="stat-value">1時間30分</p>"#;
        let bare = r#"<p class="chart-value">7.5<span class="unit">万</span></p>"#;
        let other = r#"<p class="stat-value"><span class="unit">完了</span></p><p class="stat-value">2<span class="unit">分</span>30<span class="unit">秒</span></p>"#;
        let Err(ToolError::Invalid(m)) = reject_value_units(labeled(&[no_unit, bare, other]))
        else {
            panic!("差し戻されない");
        };
        assert!(
            m.contains("1 枚目の「1時間30分」") && m.contains("2 枚目の「7.5万」（単位が「万」）"),
            "{m}"
        );
        assert!(m.contains("<span class=\"unit\">万件</span>"), "{m}");
        assert!(
            m.contains("数字の無い stat-value があります: 3 枚目の「完了」"),
            "{m}"
        );
        assert!(
            m.contains("unit を 2 つ以上持つ値があります: 3 枚目の「2分30秒」"),
            "{m}"
        );

        let many: String = (0..7)
            .map(|n| format!("<p class=\"stat-value\">{n}</p>"))
            .collect();
        let long = format!("<p class=\"stat-value\">{}</p>", "あ".repeat(30));
        let Err(ToolError::Invalid(m)) =
            reject_value_units(labeled(&[many.as_str(), long.as_str()]))
        else {
            panic!("差し戻されない");
        };
        assert!(m.contains("1 枚目の「4」 ほか 3 個"), "{m}");
        assert!(!m.contains("「5」"), "{m}");
        let Err(ToolError::Invalid(m)) = reject_value_units(labeled(&[long.as_str()])) else {
            panic!("差し戻されない");
        };
        assert!(m.contains(&format!("「{}…」", "あ".repeat(20))), "{m}");
        assert!(!m.contains(&"あ".repeat(21)), "{m}");
    }

    /// 編集は、編集前のデッキに無かった誤りだけを差し戻す。人が置いた単位の無い値を運ぶ移動・複製・書き戻しは通す。
    #[test]
    fn 編集はデッキに無かった単位の誤りだけを差し戻す() {
        let human = r#"<section class="layout-content"><div class="cols"><div class="card"><p class="stat-value">100%</p></div></div></section>"#;
        let deck = serde_json::json!({
            "version": 1,
            "meta": {},
            "slides": [{ "id": "s1", "html": human }, { "id": "s2", "html": "<p>x</p>" }]
        })
        .to_string();
        let ops: Vec<collab::slide::SlideEditOp> = serde_json::from_value(serde_json::json!([
            { "op": "remove_slide", "slide_id": "s1" },
            { "op": "insert_slide_after", "slide_id": "s2", "html": human },
            { "op": "set_notes", "slide_id": "s2", "notes": "n" }
        ]))
        .expect("ops");
        let found = value_problems(
            ops.iter()
                .enumerate()
                .filter_map(|(i, op)| op_html(op).map(|h| (format!("ops の {} 番目", i + 1), h))),
        );
        assert_eq!(found.len(), 1);
        assert!(new_problems(found.clone(), &deck).is_empty());

        // 置換で新しく書いた誤りは差し戻し、人のスライドの複製（追加）は通す。
        let ops: Vec<collab::slide::SlideEditOp> = serde_json::from_value(serde_json::json!([
            { "op": "replace_slide", "slide_id": "s2", "html": r#"<p class="stat-value">4時間35分</p>"# },
            { "op": "append_slide", "html": human }
        ]))
        .expect("ops");
        let found = value_problems(
            ops.iter()
                .enumerate()
                .filter_map(|(i, op)| op_html(op).map(|h| (format!("ops の {} 番目", i + 1), h))),
        );
        let left = new_problems(found, &deck);
        assert_eq!(
            left,
            [(
                "ops の 1 番目".to_string(),
                ValueUnitProblem::NoUnit("4時間35分".into())
            )]
        );
        let Err(ToolError::Invalid(m)) = reject_value_units(left) else {
            panic!("差し戻されない");
        };
        assert!(m.contains("ops の 1 番目の「4時間35分」"), "{m}");

        // デッキが読めない形でも、見つけた誤りはそのまま差し戻す（fail-closed）。
        let found = labeled(&[human]);
        assert_eq!(new_problems(found, "not json").len(), 1);
    }

    /// description にテーマカタログ（閉集合）とデザイン指針が焼き込まれる（design §4.8.3）。
    #[test]
    fn ツールdescriptionにテーマ語彙が載る() {
        let save = SaveSlideTool::new();
        for t in THEMES.iter() {
            assert!(Tool::description(&save).contains(&t.id));
        }
        assert!(Tool::description(&save).contains("1280×720"));
        assert!(Tool::description(&save).contains("保存しない"));
    }
}
