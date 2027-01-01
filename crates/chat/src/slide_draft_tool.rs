//! AI 生成スライドの**下書き**（`save_slide`・slide_draft カード・Task 11.3・design §4.8.3）。
//!
//! 下書きは StorageService へ書かない（確定は画面の保存）。同じ会話で前に作った下書きは履歴から戻し、
//! 1 枚だけの差し替え・追加・削除を、ほかのスライドに触れずに行う。

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use agent_core::{SlideDraft, Tool, ToolError, ToolName, ToolOutcome};
use authz::AuthContext;
use collab::slide::{sanitize_html, Slide, SlideDoc};
use serde::Deserialize;
use uuid::Uuid;

use crate::model::ContentBlock;
use crate::slide_code::{code_problems, reject_code_lines};
use crate::slide_gantt::{gantt_marks, gantt_problems};
use crate::slide_layout::{check, design_of, Design, Problem};
use crate::slide_pre::{pre_problems_of, reject_pre_problems};
use crate::slide_table_num::{reject_table_num, table_num_problems_of};
use crate::slide_templates::{
    free_guidance, is_known_theme, theme_background, theme_guidance, theme_list, THEMES,
};
use crate::slide_tool::{
    count_return, layout_leftover, layout_rejection, mixed_design, reject_gantt_marks,
    reject_gantt_scales, reject_unknown_classes,
};
use crate::slide_values::{reject_value_units, value_problems};

/// この会話の下書きの棚（`save_slide` と `slide.read` が共有する・run ごとに作る）。
#[derive(Default)]
pub struct DraftShelf(Mutex<HashMap<String, SlideDoc>>);

/// 下書きの名前（`.slide` は落とす）。
fn display_name(name: &str) -> &str {
    let name = name.trim();
    name.strip_suffix(".slide").unwrap_or(name)
}

impl DraftShelf {
    /// 会話の履歴にある下書き（slide_draft の payload・古い順）から棚を作る。読めないものは捨てる。
    pub fn from_history<'a>(drafts: impl IntoIterator<Item = &'a serde_json::Value>) -> Self {
        let mut shelf = HashMap::new();
        for draft in drafts {
            let (Some(name), Some(content)) = (draft["name"].as_str(), draft["content"].as_str())
            else {
                continue;
            };
            if let Ok(doc) = SlideDoc::from_json(content) {
                shelf.insert(display_name(name).to_string(), doc);
            }
        }
        DraftShelf(Mutex::new(shelf))
    }

    pub fn get(&self, name: &str) -> Option<SlideDoc> {
        let drafts = self.0.lock().ok()?;
        drafts.get(display_name(name)).cloned()
    }

    fn draft(&self, name: &str) -> Result<Option<SlideDoc>, ToolError> {
        Ok(self.0.lock().map_err(|_| broken())?.get(name).cloned())
    }

    fn put(&self, name: &str, doc: SlideDoc) -> Result<(), ToolError> {
        let mut drafts = self.0.lock().map_err(|_| broken())?;
        drafts.insert(name.to_string(), doc);
        Ok(())
    }
}

fn broken() -> ToolError {
    ToolError::Internal("下書きの状態が壊れています".into())
}

/// 会話の履歴に載せる下書きの文。本文まで `max_chars` に収まればそのまま、超えれば目次だけにして、
/// 要る枚を `slide.read` で読ませる。
/// 同じ発話の後ろ（`later`）で更新した下書きは載せない。
pub(crate) fn history_text(
    draft: &serde_json::Value,
    later: &[ContentBlock],
    max_chars: usize,
) -> Option<String> {
    let name = draft["name"].as_str().unwrap_or_default();
    let replaced = later
        .iter()
        .any(|b| matches!(b, ContentBlock::SlideDraft { draft } if draft["name"] == name));
    (!replaced).then(|| draft_text(name, draft, max_chars))
}

fn draft_text(name: &str, draft: &serde_json::Value, max_chars: usize) -> String {
    use std::fmt::Write as _;
    const MAX_LISTED: usize = 60;
    let doc = draft["content"]
        .as_str()
        .and_then(|content| SlideDoc::from_json(content).ok());
    let Some(doc) = doc else {
        return format!(
            "[作成中の下書きスライド: {name}（未保存。中身を読めない。直すには同じ name「{name}」で、全スライドを指定して save_slide）]"
        );
    };
    let count = doc.slides.len();
    let mut out = format!(
        "[作成中の下書きスライド: {name}（未保存・全 {count} 枚。直すには同じ name「{name}」で save_slide に、直す枚だけを number 付きで渡す。"
    );
    let full = serde_json::to_string(&doc.slides).unwrap_or_default();
    if full.chars().count() <= max_chars {
        let _ = write!(out, "現在のスライド JSON:\n{full}\n）]");
        return out;
    }
    let _ = write!(
        out,
        "中身は slide.read に draft_name「{name}」と slides（番号）を渡して、要る枚だけ読む。目次:"
    );
    for (i, slide) in doc.slides.iter().take(MAX_LISTED).enumerate() {
        let how = match design_of(&slide.html) {
            Design::Free => "自由なデザイン",
            Design::Theme => "テーマ",
        };
        let text: String = heading(&slide.html).chars().take(40).collect();
        let _ = write!(
            out,
            "\n{}. {text}（{how}・{} 字）",
            i + 1,
            slide.html.chars().count()
        );
    }
    if count > MAX_LISTED {
        let _ = write!(out, "\nほか {} 枚", count - MAX_LISTED);
    }
    out.push_str("\n）]");
    out
}

/// スライドの見出し（h1・h2 の文字。無ければ本文の頭）。
fn heading(html: &str) -> String {
    for tag in ["h1", "h2"] {
        let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
        let found = html.find(&open).and_then(|at| {
            let rest = &html[at..];
            Some(&rest[..rest.find(&close)?])
        });
        if let Some(found) = found {
            return crate::slide_values::text_of(&found.replace("<br>", " "));
        }
    }
    crate::slide_values::text_of(html)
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
/// `append` は下書きに数枚ずつ足す（1 回の呼び出しで全枚数を書くと出力上限を超え、20 枚 ×
/// 長いノートは作り切れずに利用者へ続きを聞き返していた・プレビュー検証 S5）。
#[derive(Default)]
pub struct SaveSlideTool {
    drafts: Arc<DraftShelf>,
    /// 崩れを理由に差し戻した回数（下書きの名前と、受け取ろうとした最初の枚の番号ごと）。
    returns: Mutex<HashMap<(String, usize), u8>>,
}

impl SaveSlideTool {
    pub fn new(drafts: Arc<DraftShelf>) -> Self {
        SaveSlideTool {
            drafts,
            returns: Mutex::default(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct SaveSlideInput {
    /// スライド名（`.slide` は自動付与）。下書きの識別キーも兼ねる。
    name: String,
    /// スライド列（先頭が表紙）。
    #[serde(default)]
    slides: Vec<SaveSlideItem>,
    /// テーマ（カタログの閉集合・省略すると自由なデザイン）。
    #[serde(default)]
    theme_id: Option<String>,
    /// 保存先フォルダ（保存ダイアログの初期値にするだけ・確定は人・#942）。
    /// `"root"` はルートへ戻す指定、省略は前回の指定を保つ。
    #[serde(default, deserialize_with = "crate::drive_tool::de_draft_parent")]
    parent_id: Option<String>,
    /// true なら、この会話で同じ name に作った下書きの末尾へ slides を足す。
    #[serde(default)]
    append: bool,
    /// 今の下書きを捨てて、全部を作り直す。
    #[serde(default)]
    rebuild: bool,
    /// 下書きから消すスライドの番号（1 始まり・消す前の番号）。
    #[serde(default)]
    remove: Vec<usize>,
}

#[derive(Debug, Deserialize)]
struct SaveSlideItem {
    /// スライド本文 HTML（基本要素サブセット・サーバ側でサニタイズされる）。
    html: String,
    /// スピーカーノート（任意）。
    #[serde(default)]
    notes: Option<String>,
    /// 地の色（`#rrggbb`・任意）。
    #[serde(default)]
    bg: Option<String>,
    /// 今の下書きの何枚目を差し替えるか。
    #[serde(default)]
    number: Option<usize>,
    /// 今の下書きの何枚目の後ろへ入れるか（0 で先頭）。
    #[serde(default)]
    after: Option<usize>,
}

/// 書き換えた後の下書きと、書き換えた所。
struct Planned {
    doc: SlideDoc,
    /// 新しい本文を持つスライドの id（渡された順）。
    written: Vec<String>,
    removed: Vec<String>,
    /// 一部だけの変更か（画面は、ほかのスライドの手の編集を残す）。
    partial: bool,
}

fn background(item: &SaveSlideItem) -> Option<serde_json::Value> {
    let bg = item.bg.as_deref()?.trim();
    (!bg.is_empty()).then(|| serde_json::json!({ "color": bg }))
}

fn new_slide(item: &SaveSlideItem) -> Slide {
    Slide {
        id: Uuid::new_v4().to_string(),
        html: sanitize_html(&item.html),
        notes: item.notes.clone().unwrap_or_default(),
        bg: background(item),
        hidden: false,
    }
}

impl SaveSlideInput {
    fn validate(&self) -> Result<(), ToolError> {
        // テーマは閉集合で照合する（未知はモデルへ差し戻して自己修正させる・fail-closed）。
        if let Some(theme) = self.theme_id.as_deref().filter(|t| !is_known_theme(t)) {
            let ids: Vec<&str> = THEMES.iter().map(|t| t.id.as_str()).collect();
            return Err(ToolError::Invalid(format!(
                "未知の theme_id です: {theme}（利用可能: {}）",
                ids.join(", ")
            )));
        }
        for bg in self.slides.iter().filter_map(|s| s.bg.as_deref()) {
            let hex = bg.trim().strip_prefix('#').unwrap_or("");
            let ok = matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
            if !ok && !bg.trim().is_empty() {
                let shown: String = bg.chars().take(20).collect();
                return Err(ToolError::Invalid(format!(
                    "bg は #rrggbb で指定してください: {shown}"
                )));
            }
        }
        let htmls = || self.slides.iter().map(|s| s.html.as_str());
        reject_unknown_classes(htmls())?;
        reject_gantt_scales(&gantt_problems(htmls()))?;
        reject_gantt_marks(&gantt_marks(htmls()))?;
        let labeled = || htmls().enumerate().map(|(i, html)| (item_label(i), html));
        reject_value_units(value_problems(labeled()))?;
        reject_code_lines(&code_problems(labeled()))?;
        reject_pre_problems(&pre_problems_of(labeled()))?;
        // 列の右寄せは、テーマでは num のクラス、自由なデザインでは style で書く。
        let themed = labeled().filter(|(_, html)| design_of(html) == Design::Theme);
        reject_table_num(&table_num_problems_of(themed))
    }

    /// 渡されたスライドを今の下書きに当てはめる。
    fn plan(&self, name: &str, prev: Option<SlideDoc>) -> Result<Planned, ToolError> {
        let placed = self
            .slides
            .iter()
            .filter(|s| s.number.is_some() || s.after.is_some())
            .count();
        let edits = placed > 0 || !self.remove.is_empty();
        if !edits && !self.append {
            return self.create(name, prev);
        }
        // 先に作った下書きが無いのに変更だけ出すと、前半の無い下書きで上書きしてしまう。黙って作らず、
        // 全枚数での作り直しを促す。
        let Some(mut doc) = prev else {
            return Err(ToolError::Invalid(format!(
                "この会話で先に作った下書き「{name}」が見つからないため変更できません。\
                 直前の呼び出しが差し戻されたなら、先にそれを直して送ってください。初めて作るなら、\
                 append・number・after・remove を付けずに、全スライドを指定して呼び直してください。"
            )));
        };
        if edits && (self.append || placed < self.slides.len()) {
            return Err(ToolError::Invalid(
                "一部だけを直すときは、append を付けず、slides のすべてに number（差し替える番号）か \
                 after（その番号の後ろへ入れる）を付けてください。"
                    .into(),
            ));
        }
        let count = doc.slides.len();
        let used: Vec<Design> = doc.slides.iter().map(|s| design_of(&s.html)).collect();
        for s in &self.slides {
            let design = design_of(&s.html);
            if !used.is_empty() && !used.contains(&design) {
                return Err(ToolError::Invalid(mixed_design(design)));
            }
        }
        if let Some(theme) = &self.theme_id {
            doc.meta.extra.insert("theme_id".into(), theme.clone());
        }
        let mut written = Vec::new();
        let mut inserts: Vec<(usize, Slide)> = Vec::new();
        let range = |n: usize, low: usize| {
            if n < low || n > count {
                return Err(ToolError::Invalid(format!(
                    "{n} 枚目はありません（今の下書きは {count} 枚）。"
                )));
            }
            Ok(n)
        };
        for s in &self.slides {
            if let Some(n) = s.number {
                let slide = &mut doc.slides[range(n, 1)? - 1];
                slide.html = sanitize_html(&s.html);
                if let Some(notes) = &s.notes {
                    slide.notes.clone_from(notes);
                }
                if s.bg.is_some() {
                    slide.bg = background(s);
                }
                written.push(slide.id.clone());
            } else {
                let slide = new_slide(s);
                written.push(slide.id.clone());
                inserts.push((range(s.after.unwrap_or(count), 0)?, slide));
            }
        }
        let removed: Vec<String> = self
            .remove
            .iter()
            .map(|n| Ok(doc.slides[range(*n, 1)? - 1].id.clone()))
            .collect::<Result<_, ToolError>>()?;
        // 番号は変える前の下書きで数えるので、後ろから入れる（同じ場所へは渡された順に並ぶ）。
        inserts.sort_by_key(|(at, _)| *at);
        for (at, slide) in inserts.into_iter().rev() {
            doc.slides.insert(at, slide);
        }
        doc.slides.retain(|s| !removed.contains(&s.id));
        if doc.slides.is_empty() {
            return Err(ToolError::Invalid(
                "スライドが 1 枚も残りません。1 枚以上は残してください。".into(),
            ));
        }
        Ok(Planned {
            doc,
            written,
            removed,
            partial: true,
        })
    }

    fn create(&self, name: &str, prev: Option<SlideDoc>) -> Result<Planned, ToolError> {
        // 番号を付けずに一部だけを送ると、ほかの枚が黙って消える。今より枚数の少ない下書きは、作り直すと
        // 言われたときだけ受け取る。
        let now = prev.map_or(0, |doc| doc.slides.len());
        if now > self.slides.len() && !self.rebuild {
            return Err(ToolError::Invalid(format!(
                "下書き「{name}」はもう作ってあり、今 {now} 枚あります。このまま受け取ると全部が置き換わります。\
                 一部を直すなら、直す枚だけを slides に入れて number（何枚目か）を付けてください（ほかの枚はそのまま残る。\
                 中身は slide.read に draft_name を渡して読む）。続きを足すなら append=true、全部を作り直すなら \
                 rebuild=true を付けてください。"
            )));
        }
        let designs: Vec<Design> = self.slides.iter().map(|s| design_of(&s.html)).collect();
        let free = designs.contains(&Design::Free);
        if free && designs.contains(&Design::Theme) {
            return Err(ToolError::Invalid(
                "自由なデザイン（layout-free と style）と、テーマ（クラス）のスライドが混ざっています。\
                 どちらか 1 つの作り方で、全部のスライドを書いてください。"
                    .into(),
            ));
        }
        let mut meta = collab::note::NoteMeta {
            title: Some(name.to_string()),
            ..Default::default()
        };
        // 自由なデザインにテーマは効かないので、付いていても持たせない（結果の文で伝える）。
        if let Some(theme) = self.theme_id.as_ref().filter(|_| !free) {
            meta.extra.insert("theme_id".into(), theme.clone());
        }
        if free {
            // 自由なデザインの下端には自動のページ番号を重ねない（公式テンプレートと同じ・画面で入れ直せる）。
            meta.extra.insert("page_numbers".into(), "off".into());
        }
        let slides: Vec<Slide> = self.slides.iter().map(new_slide).collect();
        Ok(Planned {
            written: slides.iter().map(|s| s.id.clone()).collect(),
            doc: SlideDoc { meta, slides },
            removed: Vec::new(),
            partial: false,
        })
    }
}

fn item_label(i: usize) -> String {
    format!("slides の {} 枚目", i + 1)
}

/// 自由なデザインのスライドの崩れ（`label` はスライドの呼び名）と、調べていない部品の数。
fn layout_problems<'a>(
    doc: &SlideDoc,
    slides: impl IntoIterator<Item = (String, &'a Slide)>,
) -> (Vec<(String, Problem)>, usize) {
    let theme_bg = theme_background(doc.meta.extra.get("theme_id").map(String::as_str));
    let mut out = Vec::new();
    let mut unchecked = 0;
    for (label, slide) in slides {
        if design_of(&slide.html) != Design::Free {
            continue;
        }
        let bg = slide.bg.as_ref().and_then(|bg| bg["color"].as_str());
        let report = check(&slide.html, bg, theme_bg);
        unchecked += report.unchecked;
        out.extend(report.problems.into_iter().map(|p| (label.clone(), p)));
    }
    (out, unchecked)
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
                 確定する（このツールは保存しない）。別のスライドを同時に作る場合は別の name で呼ぶ。\
                 保存先を指定されたら drive.find でフォルダ id を調べて parent_id に渡す\
                 （保存画面の保存先の初期値になる）。**枚数が多い・ノートが長いときは**、最初の\
                 呼び出しで数枚作り、続きは同じ name・append=true で数枚ずつ足す（1 回は 3 枚\
                 まで。ノート（発表原稿）が長いときは 2 枚ずつ。全枚数を 1 回で書くと出力上限で\
                 切れる。原稿は思考の中で下書きせず、呼び出しの引数に直接書く）。利用者に続きを確認せず、依頼の\
                 枚数まで足し切る。\n\
                 **作り方は 2 つ**: 何も言われなければ、下の「スライドの作り方」で自由にデザインする（theme_id を付けない）。\
                 「テーマで」「〇〇のテーマで」と頼まれたときだけテーマで作る。テーマの書き方は下に無いので、先に \
                 theme_id だけを付けて（slides を付けずに）呼ぶと返る。テーマ: {}。\n\
                 **下書きを直すときは、直す枚だけを送る**: 同じ name で、slides に直す枚だけを入れて number（何枚目か）を\
                 付ける。送らなかった枚はそのまま残る。途中へ足すなら after、消すなら remove。今の中身は slide.read に \
                 draft_name を渡して読む。作り方は今のスライドに合わせる。全部を作り直すときだけ rebuild=true を付ける。\
                 \n\n{}",
                theme_list(),
                free_guidance()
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
                    "description": "スライド列（先頭が表紙）。下書きの一部を直すときは、直す枚だけを入れて number か after を付ける",
                    "items": {
                        "type": "object",
                        "properties": {
                            "html": { "type": "string", "description": "スライド本文 HTML（1280×720・最上位は <section class=\"layout-free\"> 1 つ。テーマで作るときだけ <section class=\"layout-…\"> とクラス）" },
                            "bg": { "type": "string", "description": "スライドの地の色（#rrggbb・自由なデザインでは必ず付ける）" },
                            "notes": { "type": "string", "description": "スピーカーノート（任意）" },
                            "number": { "type": "integer", "minimum": 1, "description": "今の下書きの何枚目を差し替えるか（一部を直すとき）" },
                            "after": { "type": "integer", "minimum": 0, "description": "今の下書きの何枚目の後ろへ入れるか（0 で先頭）" }
                        },
                        "required": ["html"]
                    }
                },
                "theme_id": { "type": "string", "enum": theme_ids, "description": "テーマ（テーマで作ると頼まれたときだけ。slides なしで渡すと、テーマの書き方が返る）" },
                "parent_id": { "type": "string", "description": "保存先フォルダの id（保存画面の初期値になる）。ルートに戻すときは \"root\"。省略すると前回の指定のまま" },
                "append": { "type": "boolean", "description": "true なら、この会話で同じ name で作った下書きの末尾へ slides を追加する（数枚ずつ作るとき）" },
                "remove": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "description": "今の下書きから消すスライドの番号" },
                "rebuild": { "type": "boolean", "description": "true なら、今ある同じ name の下書きを捨てて、全部を作り直す" }
            },
            "required": ["name"]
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
        // 表示名は .slide を落として持つ（下書きカード/画面のタイトル用）。保存時に付与する。
        let name = display_name(&input.name);
        if name.is_empty() {
            return Err(ToolError::Invalid("スライド名を指定してください".into()));
        }
        input.validate()?;
        if input.slides.is_empty() && input.remove.is_empty() {
            return match &input.theme_id {
                Some(_) => Ok(ToolOutcome::ok(format!(
                    "まだ下書きは作っていません。次の書き方で slides を作り、theme_id を付けて呼び直してください。\n{}",
                    theme_guidance()
                ))),
                None => Err(ToolError::Invalid(
                    "slides が空です（1 枚以上指定してください）".into(),
                )),
            };
        }
        let planned = input.plan(name, self.drafts.draft(name)?)?;
        let Planned { doc, written, .. } = &planned;
        let at = |id: &String| doc.slides.iter().position(|s| &s.id == id);
        let fresh = written
            .iter()
            .enumerate()
            .filter_map(|(i, id)| Some((item_label(i), &doc.slides[at(id)?])));
        let (found, unchecked) = layout_problems(doc, fresh);
        let key = (
            name.to_string(),
            written.first().and_then(at).unwrap_or_default(),
        );
        {
            let mut returns = self.returns.lock().map_err(|_| broken())?;
            if !found.is_empty() && count_return(&mut returns, key.clone()) {
                return Err(layout_rejection(&found));
            }
            returns.remove(&key);
        }
        self.drafts.put(name, doc.clone())?;
        let count = doc.slides.len();
        let mut message = if input.append {
            format!(
                "下書きスライド「{name}」に {} 枚追加しました（計 {count} 枚）。\
                 依頼の枚数に届いていなければ、同じ name・append=true で続きを追加してください。",
                written.len()
            )
        } else if planned.partial {
            format!(
                "下書きスライド「{name}」を直しました（書き換え・追加 {} 枚、削除 {} 枚、計 {count} 枚）。\
                 ほかのスライドはそのままです。",
                written.len(),
                planned.removed.len()
            )
        } else {
            format!(
                "下書きスライド「{name}」を用意しました（{count} 枚）。画面で内容を確認・\
                 編集し、「ドライブに保存」で確定してください。"
            )
        };
        if input.theme_id.is_some() && !doc.meta.extra.contains_key("theme_id") {
            message.push_str(
                "\n自由なデザインで受け取ったので、theme_id は使っていません。利用者がテーマを頼んでいたなら、\
                 slides を付けずに theme_id だけで呼んで書き方を読み、rebuild=true で作り直してください。",
            );
        }
        // 残った崩れは、デッキ全体を今の番号で数え直して伝える（前の呼び出しで残った分も含む）。
        let all = doc
            .slides
            .iter()
            .enumerate()
            .map(|(i, s)| (format!("{} 枚目", i + 1), s));
        let (left, _) = layout_problems(doc, all);
        if !left.is_empty() {
            message.push_str(&layout_leftover(&left));
        }
        if unchecked > 0 {
            use std::fmt::Write as _;
            let _ = write!(
                message,
                "\nグラフなどの部品 {unchecked} 個は、配置を調べていません。"
            );
        }
        let mut outcome = ToolOutcome::ok(message);
        outcome.slide_drafts.push(SlideDraft {
            name: name.to_string(),
            content: doc.to_json(),
            parent_id: input.parent_id,
            changed: planned.partial.then(|| {
                let mut ids = planned.written.clone();
                ids.extend(planned.removed.iter().cloned());
                ids
            }),
            issues: left
                .iter()
                .map(|(label, p)| format!("{label}: {}", p.detail))
                .collect(),
        });
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests;
