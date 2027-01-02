//! AI スライド共同編集ツール（slide.read / slide.edit・Task 11.3・design §4.8.3）。
//!
//! エージェントは**共同編集参加者**としてスライド（Yjs）を編集する。人間と同じ
//! `editor@file` 権限で判定し（confused-deputy 回避・昇格しない）、編集は共有 Yjs
//! ドキュメントへ適用されて人間の並行編集と収束する（排他なし）。HTML 入力は
//! collab 側適用時に必ずサニタイズされる（PIT-40 第1層）。

use std::sync::{Arc, LazyLock};

use agent_core::{Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use collab::CollabHub;
use serde::Deserialize;
use storage::StorageService;
use uuid::Uuid;

use crate::slide_code::{code_problems, new_code_problems, reject_code_lines};
use crate::slide_draft_tool::DraftShelf;
use crate::slide_gantt::{
    gantt_marks, gantt_problems, new_gantt_mark_problems, new_gantt_problems,
};
use crate::slide_layout::{self, design_of, Design, Problem};
use crate::slide_pre::{new_pre_problems, pre_problems_of, reject_pre_problems};
use crate::slide_table_num::{new_table_num_problems, reject_table_num, table_num_problems_of};
use crate::slide_templates::{edit_guidance, theme_background, theme_guidance, unknown_classes};
use crate::slide_values::{new_problems, reject_value_units, value_problems};

/// AI の HTML に語彙に無いクラスがあれば差し戻す。語彙に無いクラスには描画の CSS が当たらず、
/// 作った部品（例 `div.funnel`）が素の文字の縦並びに崩れて、下端からもはみ出す（モデルに組み直させる）。
pub(crate) fn reject_unknown_classes<'a>(
    htmls: impl IntoIterator<Item = &'a str>,
) -> Result<(), ToolError> {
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

/// 工程表の目盛りの時期の列の長さが混ざっていれば差し戻す。列の幅は同じなので、表す期間の違う列が混ざると
/// 棒の長さで期間を比べられない。
pub(crate) fn reject_gantt_scales(problems: &[String]) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 3;
    const MAX_CHARS: usize = 80;
    if problems.is_empty() {
        return Ok(());
    }
    let mut shown: Vec<String> = problems
        .iter()
        .take(MAX_SHOWN)
        .map(|cells| match cells.char_indices().nth(MAX_CHARS) {
            Some((at, _)) => format!("「{}…」", &cells[..at]),
            None => format!("「{cells}」"),
        })
        .collect();
    if problems.len() > MAX_SHOWN {
        shown.push(format!("ほか {} 個", problems.len() - MAX_SHOWN));
    }
    Err(ToolError::Invalid(format!(
        "工程表の目盛りの時期の列の数（span）か、1 列の表す期間がそろっていません: {}。時期のセルはどれも同じ span で同じ長さの期間にしてください\
         （4〜6月の隣に 7〜10月を置かない。12 列に収まるなら 1カ月 1 列にし、収まらなければ 2カ月・3カ月・半年のどれかで 1 列にする。棒の始まりと終わりは目盛りの区切りにそろえる）。",
        shown.join("、")
    )))
}

/// 工程表の期限の印が、字の月と違う時期の列に乗っていれば差し戻す。菱形は置いた列の終わりに描くので、
/// 期限の月の後ろの列に置くと、図が字より 1 列あとの時期を指す。直す列が分かれば from-N を添える。
pub(crate) fn reject_gantt_marks(problems: &[String]) -> Result<(), ToolError> {
    const MAX_SHOWN: usize = 3;
    const MAX_CHARS: usize = 80;
    if problems.is_empty() {
        return Ok(());
    }
    let mut shown: Vec<String> = problems
        .iter()
        .take(MAX_SHOWN)
        .map(|p| match p.char_indices().nth(MAX_CHARS) {
            Some((at, _)) => format!("{}…", &p[..at]),
            None => p.clone(),
        })
        .collect();
    if problems.len() > MAX_SHOWN {
        shown.push(format!("ほか {} 個", problems.len() - MAX_SHOWN));
    }
    Err(ToolError::Invalid(format!(
        "工程表の期限の印（gantt-mark）が、字の月と違う時期の列に置かれています: {}。\
         菱形は from/span で置いた最後の列の終わりに描くので、期限の月の列に from-N span-1 で置いてください\
         （月の初めの期限は前の月の列）。目盛りに期限の月の列が無ければ、目盛りの列を期限の月まで書き直してください。",
        shown.join("、")
    )))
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

/// スライドの現在内容を読むツール（編集前の把握に使う）。ドライブのスライドと、この会話の未保存の下書きを読む。
pub struct SlideReadTool {
    /// ドライブのスライドを読む口（配線の無い構成では下書きだけを読む）。
    files: Option<(Arc<CollabHub>, Arc<StorageService>)>,
    drafts: Arc<DraftShelf>,
}

impl SlideReadTool {
    pub fn new(
        files: Option<(Arc<CollabHub>, Arc<StorageService>)>,
        drafts: Arc<DraftShelf>,
    ) -> Self {
        SlideReadTool { files, drafts }
    }
}

#[derive(Debug, Deserialize)]
struct ReadInput {
    /// 対象スライド（.slide ファイル）の ID。
    #[serde(default)]
    node_id: Option<Uuid>,
    /// この会話の下書きの名前。
    #[serde(default)]
    draft_name: Option<String>,
    /// 読む枚の番号（1 始まり・省略で全部）。
    #[serde(default)]
    slides: Vec<usize>,
    /// テーマの書き方を添える（自由なデザインのスライドをテーマで作り直すとき）。
    #[serde(default)]
    theme_guide: bool,
}

/// 読んだスライドをモデルに渡す文にする。テーマのスライドが入っていれば、直すのに要る語彙を添える。
fn render_deck(name: &str, json: &str, only: &[usize], theme_guide: bool) -> ToolOutcome {
    let mut deck: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let count = deck["slides"].as_array().map_or(0, Vec::len);
    if let Some(bad) = only.iter().find(|n| **n == 0 || **n > count) {
        return ToolOutcome::error(format!("{bad} 枚目はありません（全 {count} 枚）。"));
    }
    let mut themed = false;
    let mut picked = Vec::new();
    for (i, slide) in deck["slides"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if !only.is_empty() && !only.contains(&(i + 1)) {
            continue;
        }
        themed |= design_of(slide["html"].as_str().unwrap_or_default()) == Design::Theme;
        if let Some(slide) = slide.as_object_mut() {
            slide.insert("number".into(), (i + 1).into());
        }
        picked.push(slide.take());
    }
    let partial = picked.len() < count;
    deck["slides"] = picked.into();
    let json = serde_json::to_string_pretty(&deck).unwrap_or_default();
    let part = if partial {
        format!("（全 {count} 枚のうち {} 枚）", only.len())
    } else {
        String::new()
    };
    let how = match (themed, theme_guide) {
        (true, _) => {
            "\n\nテーマで作られたスライドがある。そのスライドは style を書かず、次の語彙で直す。\n"
        }
        (false, true) => "\n\n",
        (false, false) => {
            "\n\nどのスライドも自由なデザイン（位置と見た目を style に書く）。同じ書き方のまま直す。"
        }
    };
    let guide = if themed || theme_guide {
        theme_guidance()
    } else {
        ""
    };
    ToolOutcome::ok(format!(
        "# スライド「{name}」の現在の内容{part}（正規化 JSON）\n\n```json\n{json}\n```{how}{guide}"
    ))
}

#[async_trait::async_trait]
impl Tool for SlideReadTool {
    fn name(&self) -> &str {
        ToolName::SlideRead.as_str()
    }
    fn description(&self) -> &'static str {
        "スライドの現在の内容を正規化 JSON で読み取る（各スライドの番号・id・本文 HTML・\
         スピーカーノート・地の色・メタデータ）。ドライブの .slide ファイルは node_id で、この会話の\
         未保存の下書きは draft_name で読む。枚数が多いときは slides に番号を渡して要る枚だけを読む。\
         slide.edit や save_slide で直す前に使う。テーマで作られたスライドには、直すのに要る語彙も返る。"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "node_id": { "type": "string", "format": "uuid", "description": "スライドのノード ID（ドライブのファイル）" },
                "draft_name": { "type": "string", "description": "この会話の下書きスライドの名前（node_id の代わり）" },
                "slides": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "description": "読むスライドの番号（1 始まり・省略で全部）" },
                "theme_guide": { "type": "boolean", "description": "true なら、テーマの書き方を添える（自由なデザインのスライドをテーマで作り直すとき）" }
            }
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
        if let Some(name) = input.draft_name.as_deref() {
            return Ok(match self.drafts.get(name) {
                Some(doc) => render_deck(name, &doc.to_json(), &input.slides, input.theme_guide),
                None => ToolOutcome::error(format!("この会話に下書き「{name}」はありません。")),
            });
        }
        let Some(node_id) = input.node_id else {
            return Err(ToolError::Invalid(
                "node_id か draft_name を指定してください".into(),
            ));
        };
        let not_found =
            || denied_outcome(&collab::CollabError::NotFound(format!("slide {node_id}")));
        let Some((collab, storage)) = &self.files else {
            return Ok(not_found());
        };
        let node = match storage.get_metadata(ctx, node_id, trace_id).await {
            Ok(node) => node,
            Err(e) => return Ok(denied_outcome(&collab::CollabError::Storage(e))),
        };
        match collab.read_slide_json(ctx, &node).await {
            Ok(json) => Ok(render_deck(
                &node.name,
                &json,
                &input.slides,
                input.theme_guide,
            )),
            Err(e) => Ok(denied_outcome(&e)),
        }
    }
}

/// 崩れを理由にした差し戻しの上限（同じ対象につき）。超えたら受け取り、残りを利用者に伝えさせる。
pub(crate) const MAX_LAYOUT_RETURNS: u8 = 2;

/// 崩れの差し戻しの文。
pub(crate) fn layout_rejection(problems: &[(String, Problem)]) -> ToolError {
    ToolError::Invalid(format!(
        "スライドの崩れが {} 件見つかりました。**すべてまとめて直し**、同じ呼び出しをもう一度送ってください。\n{}\n直し方: {}。",
        problems.len(),
        slide_layout::describe(problems),
        slide_layout::advices(problems)
    ))
}

/// 直しきれずに残った崩れを、利用者への返事で伝えさせる文。
pub(crate) fn layout_leftover(problems: &[(String, Problem)]) -> String {
    format!(
        "\n次の崩れが残っています。利用者への返事で、何枚目の何が崩れているかを必ず伝えてください。\n{}",
        slide_layout::describe(problems)
    )
}

/// 編集の前のデッキ。
struct Before {
    meta: serde_json::Value,
    slides: Vec<serde_json::Value>,
}

impl Before {
    fn parse(json: &str) -> Self {
        let mut deck: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        Before {
            meta: deck["meta"].take(),
            slides: deck["slides"].as_array().cloned().unwrap_or_default(),
        }
    }

    fn html(slide: &serde_json::Value) -> &str {
        slide["html"].as_str().unwrap_or_default()
    }

    /// 足す・差し替えるスライドの作り方が、デッキに無い作り方なら差し戻す（1 つのデッキで勝手に混ぜない）。
    fn reject_mixed(&self, ops: &[collab::slide::SlideEditOp]) -> Result<(), ToolError> {
        // 全部を作り直す編集では、前の作り方に合わせなくてよい。
        let touched = ops
            .iter()
            .filter(|op| {
                matches!(
                    op,
                    collab::slide::SlideEditOp::ReplaceSlide { .. }
                        | collab::slide::SlideEditOp::RemoveSlide { .. }
                )
            })
            .count();
        if self.slides.is_empty() || touched >= self.slides.len() {
            return Ok(());
        }
        let used: Vec<Design> = self
            .slides
            .iter()
            .map(|s| design_of(Self::html(s)))
            .collect();
        for design in ops.iter().filter_map(op_html).map(design_of) {
            if !used.contains(&design) {
                return Err(ToolError::Invalid(mixed_design(design)));
            }
        }
        Ok(())
    }

    /// 編集で新しくできる崩れ（自由なデザインのスライドだけ・編集の前からあった崩れは除く）。
    fn new_layout_problems(&self, ops: &[collab::slide::SlideEditOp]) -> Vec<(String, Problem)> {
        use collab::slide::SlideEditOp as Op;
        let theme_bg = theme_background(self.meta["theme_id"].as_str());
        let mut out = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            let Some(html) = op_html(op) else { continue };
            let clean = collab::slide::sanitize_html(html);
            if design_of(&clean) != Design::Free {
                continue;
            }
            let (old, bg) = match op {
                Op::ReplaceSlide { slide_id, .. } => {
                    let old = self
                        .slides
                        .iter()
                        .find(|s| s["id"].as_str() == Some(slide_id));
                    let set = ops.iter().rev().find_map(|op| match op {
                        Op::SetBackground { slide_id: id, bg } if id == slide_id => {
                            bg["color"].as_str()
                        }
                        _ => None,
                    });
                    (old, set.or(old.and_then(|s| s["bg"]["color"].as_str())))
                }
                Op::AppendSlide { bg, .. } | Op::InsertSlideAfter { bg, .. } => {
                    (None, bg.as_ref().and_then(|bg| bg["color"].as_str()))
                }
                _ => (None, None),
            };
            let mut found = slide_layout::check(&clean, bg, theme_bg).problems;
            if let Some(old) = old.filter(|s| design_of(Self::html(s)) == Design::Free) {
                let before =
                    slide_layout::check(Self::html(old), old["bg"]["color"].as_str(), theme_bg);
                found = slide_layout::new_only(found, &before.problems);
            }
            let label = format!("ops の {} 番目", i + 1);
            out.extend(found.into_iter().map(|p| (label.clone(), p)));
        }
        out
    }
}

/// デッキに無い作り方のスライドを混ぜようとしたときの文。
pub(crate) fn mixed_design(new: Design) -> String {
    let (deck, fix) = match new {
        Design::Free => (
            "テーマ",
            "style を書かず、テーマのクラスで書いてください（書き方は slide.read で読むと返る）",
        ),
        Design::Theme => (
            "自由なデザイン",
            "最上位を <section class=\"layout-free\"> にし、ほかのスライドと同じ書き方で位置と見た目を style に書いてください",
        ),
    };
    format!(
        "このデッキは{deck}で作られています。作り方を混ぜずに、{fix}。作り方ごと変えるなら、全部のスライドを作り直してください。"
    )
}

/// スライドを共同編集参加者として編集するツール。
pub struct SlideEditTool {
    collab: Arc<CollabHub>,
    storage: Arc<StorageService>,
    /// 崩れを理由に差し戻した回数（ファイルごと・この実行の中）。
    returns: std::sync::Mutex<std::collections::HashMap<Uuid, u8>>,
}

impl SlideEditTool {
    pub fn new(collab: Arc<CollabHub>, storage: Arc<StorageService>) -> Self {
        SlideEditTool {
            collab,
            storage,
            returns: std::sync::Mutex::default(),
        }
    }
}

impl SlideEditTool {
    /// 崩れを理由にまだ差し戻してよいか（よければ 1 回と数える）。
    fn may_return(&self, node_id: Uuid) -> bool {
        let Ok(mut returns) = self.returns.lock() else {
            return false;
        };
        count_return(&mut returns, node_id)
    }

    /// 受け取ったら数え直す（次の編集の崩れは別に数える）。
    fn settle(&self, node_id: Uuid) {
        if let Ok(mut returns) = self.returns.lock() {
            returns.remove(&node_id);
        }
    }
}

/// 崩れの差し戻しを 1 回数え、まだ差し戻してよければ true。
pub(crate) fn count_return<K: Eq + std::hash::Hash>(
    returns: &mut std::collections::HashMap<K, u8>,
    key: K,
) -> bool {
    let n = returns.entry(key).or_default();
    *n = n.saturating_add(1);
    *n <= MAX_LAYOUT_RETURNS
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
                 ページ番号を消す）等）。編集前に slide.read で構成と id を確認すること。\
                 **今のスライドの作り方に合わせて直す**: テーマのスライド（最上位が layout-content など）は\
                 slide.read が返す語彙のクラスで書き、style を書かない。位置と見た目を style に書いた\
                 スライド（layout-free・テンプレートから作ったもの）は、元の HTML を写して要る所だけを\
                 変える。1 つのデッキに 2 つの作り方を混ぜない。足すスライドの地の色は bg に渡す。\
                 \n\n以下の「スライドの作り方」は自由なデザインのスライドに、「内容の書き方」は両方に使う。\n{}",
                edit_guidance()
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
                            "html": { "type": "string", "description": "スライド本文 HTML（append_slide/insert_slide_after/replace_slide・最上位は <section> 1 つ）" },
                            "notes": { "type": "string", "description": "スピーカーノート（set_notes・追加系では任意）" },
                            "bg": { "type": "object", "description": "地の色（set_background・append_slide・insert_slide_after。例 {\"color\":\"#ffffff\"}）" },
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
        let gantt = gantt_problems(input.ops.iter().filter_map(op_html));
        let marks = gantt_marks(input.ops.iter().filter_map(op_html));
        let labeled = || {
            input.ops.iter().enumerate().filter_map(|(i, op)| {
                op_html(op).map(|html| (format!("ops の {} 番目", i + 1), html))
            })
        };
        let units = value_problems(labeled());
        let pres = pre_problems_of(labeled());
        let code = code_problems(labeled());
        let themed = labeled().filter(|(_, html)| design_of(html) == Design::Theme);
        let nums = table_num_problems_of(themed);
        let node = match self
            .storage
            .get_metadata(ctx, input.node_id, trace_id)
            .await
        {
            Ok(node) => node,
            Err(e) => return Ok(denied_outcome(&collab::CollabError::Storage(e))),
        };
        let mut leftover = Vec::new();
        if input.ops.iter().any(|op| op_html(op).is_some()) {
            // 編集前のデッキを読み、元から無かった誤りだけを差し戻す。
            let deck = match self.collab.read_slide_json(ctx, &node).await {
                Ok(json) => json,
                Err(e) => return Ok(denied_outcome(&e)),
            };
            reject_gantt_scales(&new_gantt_problems(gantt, &deck))?;
            reject_gantt_marks(&new_gantt_mark_problems(marks, &deck))?;
            reject_value_units(new_problems(units, &deck))?;
            reject_code_lines(&new_code_problems(code, &deck))?;
            reject_table_num(&new_table_num_problems(nums, &deck))?;
            // コードの問題は、置き換える操作だけをそのスライドの元の問題と比べる（足す操作は比べない）。
            let replaced = input
                .ops
                .iter()
                .enumerate()
                .filter_map(|(i, op)| match op {
                    collab::slide::SlideEditOp::ReplaceSlide { slide_id, .. } => {
                        Some((format!("ops の {} 番目", i + 1), slide_id.clone()))
                    }
                    _ => None,
                })
                .collect();
            reject_pre_problems(&new_pre_problems(pres, &replaced, &deck))?;
            let before = Before::parse(&deck);
            before.reject_mixed(&input.ops)?;
            leftover = before.new_layout_problems(&input.ops);
            if !leftover.is_empty() && self.may_return(input.node_id) {
                return Err(layout_rejection(&leftover));
            }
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
        self.settle(input.node_id);
        if !leftover.is_empty() {
            content.push_str(&layout_leftover(&leftover));
        }
        let outcome = if report.applied == 0 {
            ToolOutcome::error(content)
        } else {
            ToolOutcome::ok(content)
        };
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    //! error 写像（`denied_outcome`）と入力デシリアライズの純関数部分を検証する。
    //! hub 経由の適用・認可は crates/collab/tests/slide_ai_edit_it.rs が担う。
    use super::*;

    /// 工程表の目盛りの長さの混ざりを差し戻し、そろった目盛りは通す。閉じ忘れた p も描画と同じく読む。
    /// 置換の操作も検査し、編集前のデッキに元からある目盛りだけは通す。
    #[test]
    fn 工程表の目盛りの長さの混ざりを差し戻す() {
        let bad = r#"<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">4〜6月</p><p class="from-4 span-4">7〜10月</p></div></div>"#;
        let Err(ToolError::Invalid(m)) = reject_gantt_scales(&gantt_problems([bad])) else {
            panic!("差し戻されない");
        };
        assert!(
            m.contains("「4〜6月（3列・3カ月）・7〜10月（4列・4カ月）」"),
            "{m}"
        );
        let many = bad.repeat(5);
        let Err(ToolError::Invalid(m)) = reject_gantt_scales(&gantt_problems([many.as_str()]))
        else {
            panic!("差し戻されない");
        };
        assert!(m.contains("、ほか 2 個"), "{m}");
        let ok = bad.replace("span-4", "span-3").replace("7〜10月", "7〜9月");
        assert!(reject_gantt_scales(&gantt_problems([ok.as_str()])).is_ok());
        let unclosed = bad.replace("</p><p class=\"from-4", "<p class=\"from-4");
        assert_eq!(gantt_problems([unclosed.as_str()]).len(), 1, "{unclosed}");

        let long = format!(
            r#"<div class="gantt"><div class="gantt-row gantt-scale">{}<p class="from-12 span-2">翌年の上期から下期の初めまで</p></div></div>"#,
            r#"<p class="from-1">四月から始まる最初の月の作業期間</p>"#.repeat(3)
        );
        let Err(ToolError::Invalid(m)) = reject_gantt_scales(&gantt_problems([long.as_str()]))
        else {
            panic!("差し戻されない");
        };
        assert!(m.contains("…」"), "{m}");

        let ops: Vec<collab::slide::SlideEditOp> = serde_json::from_value(serde_json::json!([
            { "op": "replace_slide", "slide_id": "s1", "html": bad },
            { "op": "insert_slide_after", "slide_id": "s1", "html": ok }
        ]))
        .expect("ops");
        let found = gantt_problems(ops.iter().filter_map(op_html));
        assert_eq!(found.len(), 1);
        let empty = r#"{"slides":[{"html":"<h2>x</h2>"}]}"#;
        assert_eq!(new_gantt_problems(found.clone(), empty).len(), 1);
        let deck = serde_json::json!({ "slides": [{ "html": bad }] }).to_string();
        assert!(new_gantt_problems(found.clone(), &deck).is_empty());
        assert_eq!(new_gantt_problems(found, "not json").len(), 1);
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

    /// 工程表の期限の印が字の月と違う列に乗っていれば差し戻し、合っていれば通す。編集では、元のデッキに
    /// あった食い違いは差し戻さない。
    #[test]
    fn 工程表の期限の印の列の食い違いを差し戻す() {
        let gantt = |mark: &str| {
            format!(
                r#"<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1">5月</p><p class="from-2">6月</p><p class="from-3">7月</p></div><div class="gantt-row"><p class="gantt-label">期限</p>{mark}</div></div>"#
            )
        };
        let bad = gantt(r#"<p class="gantt-mark from-3 span-1">完了 6月末</p>"#);
        let Err(ToolError::Invalid(m)) =
            reject_gantt_marks(&gantt_marks([bad.as_str(), bad.as_str()]))
        else {
            panic!("差し戻されない");
        };
        assert!(
            m.contains("「完了 6月末」は7月の列。6月の列は from-2 span-1、「完了 6月末」は7月の列"),
            "{m}"
        );
        let many = bad.repeat(4);
        let Err(ToolError::Invalid(m)) = reject_gantt_marks(&gantt_marks([many.as_str()])) else {
            panic!("差し戻されない");
        };
        assert!(m.contains("、ほか 1 個"), "{m}");
        let ok = gantt(r#"<p class="gantt-mark from-2 span-1">完了 6月末</p>"#);
        assert!(reject_gantt_marks(&gantt_marks([ok.as_str()])).is_ok());
        // 編集: 元のデッキにある食い違いは残し、新しく足した分だけを差し戻す。
        let deck = serde_json::json!({ "slides": [{ "html": bad }] }).to_string();
        assert!(new_gantt_mark_problems(gantt_marks([bad.as_str()]), &deck).is_empty());
        assert_eq!(
            new_gantt_mark_problems(gantt_marks([bad.as_str(), bad.as_str()]), &deck).len(),
            1
        );
        assert_eq!(
            new_gantt_mark_problems(gantt_marks([bad.as_str()]), "not json").len(),
            1
        );
    }

    fn deck(slides: &serde_json::Value) -> Before {
        Before::parse(&serde_json::json!({"version": 1, "meta": {}, "slides": slides}).to_string())
    }

    fn ops(json: serde_json::Value) -> Vec<collab::slide::SlideEditOp> {
        serde_json::from_value(json).expect("ops")
    }

    /// 公式テンプレートから作ったスライドは、文字の差し替えだけで差し戻さず、新しくできた崩れは差し戻す。
    #[test]
    fn 公式テンプレートのスライドを直せる() {
        use store_catalog::{Catalog, TemplateBody, TemplateFormat};
        let catalog = Catalog::bundled();
        let mut edited = 0;
        for t in catalog.templates(Some(TemplateFormat::Slide), "") {
            let detail = catalog.template(&t.id, None).expect("template");
            let TemplateBody::Slide { content, .. } = detail.body else {
                continue;
            };
            let before = deck(&content["slides"]);
            for slide in &before.slides {
                let html = Before::html(slide);
                // 1 つ目の見出しの文字を、同じ長さの別の文字（かなはかな・漢字は漢字）に差し替える。
                let Some(at) = html
                    .find("<h")
                    .and_then(|h| Some(h + html[h..].find('>')? + 1))
                else {
                    continue;
                };
                let end = at + html[at..].find('<').expect("閉じタグ");
                let text: String = html[at..end]
                    .chars()
                    .map(|c| match c {
                        '\u{3041}'..='\u{3096}' => 'あ',
                        '\u{4e00}'..='\u{9fff}' => '新',
                        c => c,
                    })
                    .collect();
                let html = format!("{}{text}{}", &html[..at], &html[end..]);
                let edit = ops(
                    serde_json::json!([{"op": "replace_slide", "slide_id": slide["id"], "html": html}]),
                );
                assert!(before.reject_mixed(&edit).is_ok());
                let found = before.new_layout_problems(&edit);
                assert!(found.is_empty(), "{}: {found:?}", t.id);
                edited += 1;
            }
        }
        assert!(edited > 20, "{edited}");
    }

    #[test]
    fn 編集の前からあった崩れでは差し戻さない() {
        let html = |size: i32, top: i32, text: &str| {
            format!(
                r#"<section class="layout-free"><p style="position:absolute;left:80px;top:{top}px;width:400px;font-size:{size}px;color:#ffffff">{text}</p></section>"#
            )
        };
        let before = deck(&serde_json::json!([
            {"id": "a", "html": html(12, 80, "注記"), "bg": {"color": "#102030"}},
            {"id": "b", "html": "<section class=\"layout-content\"><h2>見出し</h2></section>"}
        ]));
        let found =
            |op: serde_json::Value| before.new_layout_problems(&ops(serde_json::json!([op])));
        assert!(found(serde_json::json!({"op": "replace_slide", "slide_id": "a", "html": html(12, 80, "注記を変えた")})).is_empty());
        let out = found(
            serde_json::json!({"op": "replace_slide", "slide_id": "a", "html": html(24, 710, "注記")}),
        );
        assert!(out.len() == 1 && out[0].0 == "ops の 1 番目", "{out:?}");
        // 足すスライドは、渡した地の色で対比を見る（白い字は、地の指定が無ければ読めない）。
        let add = |bg: serde_json::Value| {
            found(serde_json::json!({"op": "append_slide", "html": html(24, 80, "追加"), "bg": bg}))
        };
        assert!(add(serde_json::json!({"color": "#102030"})).is_empty());
        assert_eq!(add(serde_json::Value::Null).len(), 1);
        // 地を変える操作が同じ編集にあれば、変えた後の地で見る。
        let out = before.new_layout_problems(&ops(serde_json::json!([
            {"op": "replace_slide", "slide_id": "a", "html": html(24, 80, "注記")},
            {"op": "set_background", "slide_id": "a", "bg": {"color": "#fafafa"}}
        ])));
        assert_eq!(out.len(), 1);
        assert!(found(serde_json::json!({"op": "remove_slide", "slide_id": "a"})).is_empty());
    }

    /// デッキに無い作り方は混ぜず、全部を作り直すときだけ変えられる。
    #[test]
    fn 作り方の違うスライドを混ぜない() {
        let themed = "<section class=\"layout-content\"><h2>見出し</h2></section>";
        let free = "<section class=\"layout-free\"></section>";
        let before =
            deck(&serde_json::json!([{"id": "a", "html": themed}, {"id": "b", "html": themed}]));
        let mix = |json| before.reject_mixed(&ops(json));
        let Err(ToolError::Invalid(m)) =
            mix(serde_json::json!([{"op": "append_slide", "html": free}]))
        else {
            panic!("差し戻されない");
        };
        assert!(m.contains("テーマで作られて"), "{m}");
        assert!(mix(serde_json::json!([{"op": "append_slide", "html": themed}])).is_ok());
        assert!(mix(serde_json::json!([
            {"op": "replace_slide", "slide_id": "a", "html": free},
            {"op": "replace_slide", "slide_id": "b", "html": free}
        ]))
        .is_ok());
    }

    /// 読み取りは要る枚だけを返し、テーマのスライドには語彙を、自由なデザインには書き方の案内を添える。
    #[test]
    fn 読み取りは要る枚だけと作り方を返す() {
        let json = serde_json::json!({"version": 1, "slides": [
            {"id": "a", "html": "<section class=\"layout-free\"><h2>一枚目</h2></section>"},
            {"id": "b", "html": "<section class=\"layout-free\"><h2>二枚目</h2></section>"},
            {"id": "c", "html": "<section class=\"layout-content\"><h2>三枚目</h2></section>"}
        ]})
        .to_string();
        let out = render_deck("研修", &json, &[2], false).content;
        assert!(
            out.contains("二枚目") && !out.contains("一枚目") && out.contains("\"number\": 2"),
            "{out}"
        );
        assert!(out.contains("全 3 枚のうち 1 枚") && !out.contains("stat-value"));
        assert!(render_deck("研修", &json, &[2], true)
            .content
            .contains("stat-value"));
        assert!(render_deck("研修", &json, &[], false)
            .content
            .contains("stat-value"));
        assert!(render_deck("研修", &json, &[4], false).is_error);
    }

    #[test]
    fn 差し戻しは二回まで数える() {
        let mut returns = std::collections::HashMap::new();
        let n: Vec<bool> = (0..4).map(|_| count_return(&mut returns, 1)).collect();
        assert_eq!(n, [true, true, false, false]);
    }
}
