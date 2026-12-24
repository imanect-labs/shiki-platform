//! テンプレート（スライド・ノート・テーブル）。
//!
//! 同梱の形は `content/templates/<id>/template.json`（説明）と本文（スライドは `body.html`・ノートは `body.md`・
//! テーブルは `template.json` の `table`）。スライドの本文は `<!-- slide -->` の行で 1 枚ずつに分け、
//! `<!-- slide bg=base -->` で地の色の名前（必須）、`<!-- notes: … -->` で話す内容を書く。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::search::matches_query;
use crate::theme::{self, Palette, Theme};
use crate::{CatalogError, PUBLISHER};

/// テンプレートの形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateFormat {
    /// スライド（.slide・16:9）。
    Slide,
    /// ノート（.md）。
    Note,
    /// テーブル（構造化データ）。
    Table,
}

impl TemplateFormat {
    /// 絞り込みの値（`slide`・`note`・`table`）を読む。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "slide" => Some(Self::Slide),
            "note" => Some(Self::Note),
            "table" => Some(Self::Table),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Slide => "スライド",
            Self::Note => "ノート",
            Self::Table => "テーブル",
        }
    }
}

/// `template.json` の形。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TemplateMeta {
    pub id: String,
    pub format: TemplateFormat,
    pub title: String,
    pub summary: String,
    pub description: String,
    pub category: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 作るときのファイル名・テーブル名の既定。
    pub file_name: String,
    /// 選んだ後に出す「こんな頼み方ができます」。
    #[serde(default)]
    pub prompts: Vec<String>,
    /// テーブルの形と見本の行（format=table のとき）。
    #[serde(default)]
    pub table: Option<TableSpec>,
    /// 選べる配色（format=slide のとき・先頭が既定）。
    #[serde(default)]
    pub palettes: Vec<Palette>,
    /// 配色の見本に並べる色の名前（format=slide のとき）。
    #[serde(default)]
    pub swatch: Vec<String>,
}

/// テーブルの形と見本の行。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TableSpec {
    /// `POST /data/tables` の `schema` にそのまま渡す形。
    pub schema: serde_json::Value,
    /// 見本の行（列の key → 値）。プレビューに出し、作るときに入れるかを選べる。
    #[serde(default)]
    pub sample_rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

/// スライドの 1 枚（配色を当てる前）。
#[derive(Debug, Clone)]
pub(crate) struct RawSlide {
    pub html: String,
    pub notes: String,
    /// 地の色の名前（`palettes` の色の名前）。
    pub bg: String,
}

/// 同梱のテンプレート 1 件（読み込み済み）。
#[derive(Debug, Clone)]
pub struct Template {
    pub(crate) meta: TemplateMeta,
    pub(crate) slides: Vec<RawSlide>,
    pub(crate) markdown: String,
}

/// 一覧のプレビュー（実物の 1 ページ目）。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TemplatePreview {
    /// スライドの 1 枚目（配色を当てた HTML と地の色）。
    Slide { html: String, bg: String },
    /// ノートの冒頭。
    Note { markdown: String },
    /// テーブルの列の表示名と見本の行（表示用の文字列）。
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// 一覧の 1 件。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TemplateSummary {
    pub id: String,
    pub format: TemplateFormat,
    pub title: String,
    pub summary: String,
    pub category: String,
    pub tags: Vec<String>,
    /// 提供元（imanect）。
    pub publisher: &'static str,
    /// スライドの枚数（ノート・テーブルは 1）。
    pub page_count: usize,
    /// 選べる配色（スライドだけ・ほかは空）。
    pub themes: Vec<Theme>,
    pub preview: TemplatePreview,
    /// 選んだ後に出す「こんな頼み方ができます」。
    pub prompts: Vec<String>,
}

/// スライドの 1 枚（配色を当てた後・`POST /slides` の `content.slides` の形）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SlidePage {
    pub id: String,
    pub html: String,
    pub notes: String,
    #[schema(value_type = Object)]
    pub bg: serde_json::Value,
}

/// 作るときの本文。
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TemplateBody {
    /// `POST /slides` の `content` にそのまま渡す正規化 JSON（`version`・`meta`・`slides`）。
    Slide {
        #[schema(value_type = Object)]
        content: serde_json::Value,
        slides: Vec<SlidePage>,
    },
    /// `POST /notes` の `markdown`。
    Note { markdown: String },
    /// `POST /data/tables` の `schema` と見本の行。
    Table {
        #[schema(value_type = Object)]
        schema: serde_json::Value,
        #[schema(value_type = Vec<Object>)]
        sample_rows: Vec<serde_json::Map<String, serde_json::Value>>,
    },
}

/// 詳細（作るための本文つき）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TemplateDetail {
    #[serde(flatten)]
    pub summary: TemplateSummary,
    pub description: String,
    /// 作るときの名前の既定。
    pub file_name: String,
    /// 当てた配色（スライドだけ）。
    pub theme: Option<String>,
    pub body: TemplateBody,
}

/// ノートのプレビューに出す行数の上限。
const NOTE_PREVIEW_LINES: usize = 40;
/// テーブルのプレビューに出す行数の上限。
const TABLE_PREVIEW_ROWS: usize = 6;

impl Template {
    /// 同梱の説明と本文から読み込む（形の誤りは [`CatalogError`]）。
    pub(crate) fn load(meta_json: &str, body: &str) -> Result<Self, CatalogError> {
        let meta: TemplateMeta = serde_json::from_str(meta_json)
            .map_err(|e| CatalogError::Invalid(format!("template.json: {e}")))?;
        let id = meta.id.clone();
        let bad = |m: &str| CatalogError::Invalid(format!("{id}: {m}"));
        let (slides, markdown) = match meta.format {
            TemplateFormat::Slide => (split_slides(body), String::new()),
            TemplateFormat::Note => (Vec::new(), body.trim().to_string()),
            TemplateFormat::Table => (Vec::new(), String::new()),
        };
        match meta.format {
            TemplateFormat::Slide if slides.is_empty() => return Err(bad("スライドがありません")),
            TemplateFormat::Note if markdown.is_empty() => return Err(bad("本文がありません")),
            TemplateFormat::Table if meta.table.is_none() => {
                return Err(bad("テーブルの形がありません"))
            }
            _ => {}
        }
        if meta.format == TemplateFormat::Slide {
            let mut used = meta.swatch.clone();
            for (i, s) in slides.iter().enumerate() {
                if s.bg.is_empty() {
                    return Err(bad(&format!("{} 枚目に地の色（bg=）がありません", i + 1)));
                }
                used.push(s.bg.clone());
                used.extend(theme::tokens_in(&s.html));
            }
            if let Some(e) = theme::palettes_error(&meta.palettes, &used) {
                return Err(bad(&e));
            }
        } else if !meta.palettes.is_empty() || !meta.swatch.is_empty() {
            return Err(bad("配色はスライドだけに書けます"));
        }
        Ok(Template {
            meta,
            slides,
            markdown,
        })
    }

    pub fn id(&self) -> &str {
        &self.meta.id
    }

    pub fn format(&self) -> TemplateFormat {
        self.meta.format
    }

    /// 検索語に合うか（題・説明・分類・タグ・形式の名前）。
    pub fn matches(&self, q: &str) -> bool {
        let m = &self.meta;
        let mut fields: Vec<&str> = vec![
            &m.title,
            &m.summary,
            &m.description,
            &m.category,
            self.meta.format.label(),
        ];
        fields.extend(m.tags.iter().map(String::as_str));
        matches_query(&fields, q)
    }

    /// ID の配色（知らない ID と `None` は既定＝先頭）。スライドのほかは `None`。
    fn palette(&self, id: Option<&str>) -> Option<&Palette> {
        let palettes = &self.meta.palettes;
        id.and_then(|id| palettes.iter().find(|p| p.id == id))
            .or_else(|| palettes.first())
    }

    /// 1 枚に配色を当てた HTML と地の色。
    fn painted(slide: &RawSlide, palette: Option<&Palette>) -> (String, String) {
        match palette {
            Some(p) => (
                p.apply(&slide.html),
                p.color(&slide.bg).unwrap_or_default().to_string(),
            ),
            None => (slide.html.clone(), String::new()),
        }
    }

    /// 一覧の 1 件（スライドは既定の配色で 1 枚目を見せる）。
    pub fn summary(&self) -> TemplateSummary {
        let preview = match self.meta.format {
            TemplateFormat::Slide => {
                let (html, bg) = Self::painted(&self.slides[0], self.palette(None));
                TemplatePreview::Slide { html, bg }
            }
            TemplateFormat::Note => TemplatePreview::Note {
                markdown: self
                    .markdown
                    .lines()
                    .take(NOTE_PREVIEW_LINES)
                    .collect::<Vec<_>>()
                    .join("\n"),
            },
            TemplateFormat::Table => {
                let (columns, rows) = self.table_preview();
                TemplatePreview::Table { columns, rows }
            }
        };
        TemplateSummary {
            id: self.meta.id.clone(),
            format: self.meta.format,
            title: self.meta.title.clone(),
            summary: self.meta.summary.clone(),
            category: self.meta.category.clone(),
            tags: self.meta.tags.clone(),
            publisher: PUBLISHER,
            page_count: self.slides.len().max(1),
            themes: self
                .meta
                .palettes
                .iter()
                .map(|p| p.theme(&self.meta.swatch))
                .collect(),
            preview,
            prompts: self.meta.prompts.clone(),
        }
    }

    /// 詳細（スライドは `theme` の配色を当てる・知らない配色は既定）。
    pub fn detail(&self, theme_id: Option<&str>) -> TemplateDetail {
        let mut summary = self.summary();
        let (theme, body) = match self.meta.format {
            TemplateFormat::Slide => {
                let palette = self.palette(theme_id);
                let slides: Vec<SlidePage> = self
                    .slides
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let (html, bg) = Self::painted(s, palette);
                        SlidePage {
                            id: format!("s{}", i + 1),
                            html,
                            notes: s.notes.clone(),
                            bg: serde_json::json!({ "color": bg }),
                        }
                    })
                    .collect();
                if let Some(first) = slides.first() {
                    summary.preview = TemplatePreview::Slide {
                        html: first.html.clone(),
                        bg: first.bg["color"].as_str().unwrap_or_default().to_string(),
                    };
                }
                // 全面をデザインしたページなので、エディタのページ番号は切っておく（要るときはエディタで出せる）。
                let content = serde_json::json!({
                    "version": 1,
                    "meta": {
                        "theme_id": palette.map(|p| p.base_theme.as_str()),
                        "page_numbers": "off",
                    },
                    "slides": slides,
                });
                (
                    palette.map(|p| p.id.clone()),
                    TemplateBody::Slide { content, slides },
                )
            }
            TemplateFormat::Note => (
                None,
                TemplateBody::Note {
                    markdown: self.markdown.clone(),
                },
            ),
            TemplateFormat::Table => {
                let spec = self.meta.table.clone().unwrap_or(TableSpec {
                    schema: serde_json::json!({ "fields": [] }),
                    sample_rows: Vec::new(),
                });
                (
                    None,
                    TemplateBody::Table {
                        schema: spec.schema,
                        sample_rows: spec.sample_rows,
                    },
                )
            }
        };
        TemplateDetail {
            summary,
            description: self.meta.description.clone(),
            file_name: self.meta.file_name.clone(),
            theme,
            body,
        }
    }

    /// テーブルの列の表示名と、見本の行を表示用の文字列にしたもの。
    fn table_preview(&self) -> (Vec<String>, Vec<Vec<String>>) {
        let Some(spec) = &self.meta.table else {
            return (Vec::new(), Vec::new());
        };
        let fields: Vec<(String, String)> = spec.schema["fields"]
            .as_array()
            .map(|fs| {
                fs.iter()
                    .filter_map(|f| {
                        let key = f["key"].as_str()?.to_string();
                        let name = f["display_name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map_or_else(|| key.clone(), str::to_string);
                        Some((key, name))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let columns = fields.iter().map(|(_, n)| n.clone()).collect();
        let rows = spec
            .sample_rows
            .iter()
            .take(TABLE_PREVIEW_ROWS)
            .map(|row| {
                fields
                    .iter()
                    .map(|(k, _)| row.get(k).map(display_value).unwrap_or_default())
                    .collect()
            })
            .collect();
        (columns, rows)
    }
}

/// 見本の値を表示用の文字列にする（数は 3 桁区切り・配列は「、」でつなぐ）。
fn display_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => group_thousands(i),
            None => n.to_string(),
        },
        serde_json::Value::Bool(b) => if *b { "✓" } else { "" }.to_string(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(display_value)
            .collect::<Vec<_>>()
            .join("、"),
        serde_json::Value::Object(_) => v.to_string(),
    }
}

/// 整数を 3 桁ごとに区切る。
fn group_thousands(i: i64) -> String {
    let digits = i.unsigned_abs().to_string();
    let mut out = String::new();
    for (n, ch) in digits.chars().enumerate() {
        if n > 0 && (digits.len() - n).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if i < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// スライドの本文を `<!-- slide … -->` の行で 1 枚ずつに分ける。
pub(crate) fn split_slides(body: &str) -> Vec<RawSlide> {
    let mut slides = Vec::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("<!-- slide")
            .and_then(|r| r.strip_suffix("-->"))
        {
            if let Some((bg, lines)) = current.take() {
                slides.push(finish_slide(bg, &lines));
            }
            let bg = rest
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix("bg="))
                .unwrap_or_default()
                .to_string();
            current = Some((bg, Vec::new()));
            continue;
        }
        if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    if let Some((bg, lines)) = current.take() {
        slides.push(finish_slide(bg, &lines));
    }
    slides
}

/// 1 枚分の行から、話す内容（`<!-- notes: … -->`）を取り出して HTML を組む。
fn finish_slide(bg: String, lines: &[&str]) -> RawSlide {
    let mut notes = Vec::new();
    let mut html = Vec::new();
    for line in lines {
        let t = line.trim();
        if let Some(n) = t
            .strip_prefix("<!-- notes:")
            .and_then(|r| r.strip_suffix("-->"))
        {
            notes.push(n.trim().to_string());
        } else if !t.is_empty() {
            html.push(t);
        }
    }
    RawSlide {
        html: html.join(""),
        notes: notes.join("\n"),
        bg,
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    const SLIDE_META: &str = r##"{"id":"t","format":"slide","title":"題","summary":"要約","description":"説明",
        "category":"営業","tags":["提案"],"file_name":"提案書","prompts":["p"],"swatch":["main"],
        "palettes":[{"id":"navy","name":"紺","base_theme":"plain","colors":{"base":"#ffffff","main":"#1c2a4a"}},
                    {"id":"sakura","name":"桜","base_theme":"warm","colors":{"base":"#fffdfc","main":"#8a3b4c"}}]}"##;

    const NOTE_META: &str = r#"{"id":"n","format":"note","title":"題","summary":"要約","description":"説明",
        "category":"営業","tags":["提案"],"file_name":"企画書","prompts":["p"]}"#;

    #[test]
    fn splits_slides_with_bg_and_notes() {
        let body = "<!-- slide bg=main -->\n<div style=\"color:{{base}}\">表紙</div>\n<!-- notes: 挨拶する -->\n\n<!-- slide -->\n<h2>2 枚目</h2>\n";
        let slides = split_slides(body);
        assert_eq!(slides.len(), 2);
        assert_eq!(slides[0].bg, "main");
        assert_eq!(slides[0].notes, "挨拶する");
        assert_eq!(slides[0].html, "<div style=\"color:{{base}}\">表紙</div>");
        assert_eq!(slides[1].bg, "");
        assert_eq!(slides[1].html, "<h2>2 枚目</h2>");
        assert!(split_slides("no markers").is_empty());
    }

    #[test]
    fn slide_detail_applies_theme_and_builds_content() {
        let t = Template::load(
            SLIDE_META,
            "<!-- slide bg=main -->\n<p style=\"color:{{base}}\">x</p>",
        )
        .unwrap();
        let d = t.detail(Some("sakura"));
        assert_eq!(d.theme.as_deref(), Some("sakura"));
        let TemplateBody::Slide { content, slides } = &d.body else {
            panic!("slide")
        };
        assert_eq!(content["version"], 1);
        assert_eq!(content["meta"]["theme_id"], "warm");
        assert_eq!(content["meta"]["page_numbers"], "off");
        assert_eq!(slides[0].bg["color"], "#8a3b4c");
        assert!(slides[0].html.contains("#fffdfc"));
        let swatches: Vec<_> = d.summary.themes.iter().map(|t| &t.swatch[0]).collect();
        assert_eq!(swatches, ["#1c2a4a", "#8a3b4c"]);
        // 知らない配色と指定なしは、先頭の配色。
        assert_eq!(t.detail(Some("nope")).theme.as_deref(), Some("navy"));
        assert_eq!(t.detail(None).theme.as_deref(), Some("navy"));
        assert!(matches!(&d.summary.preview, TemplatePreview::Slide { bg, .. } if bg == "#8a3b4c"));
        // 一覧は既定の配色。
        assert!(
            matches!(t.summary().preview, TemplatePreview::Slide { ref bg, .. } if bg == "#1c2a4a")
        );
    }

    #[test]
    fn load_rejects_missing_bodies() {
        assert!(Template::load(SLIDE_META, "").is_err());
        let note = SLIDE_META.replace("\"slide\"", "\"note\"");
        assert!(Template::load(&note, "  ").is_err());
        let table = SLIDE_META.replace("\"slide\"", "\"table\"");
        assert!(Template::load(&table, "").is_err());
        assert!(Template::load("{", "").is_err());
        // 地の色が無い・配色に無い色の名前を使うスライドは読み込まない。
        assert!(Template::load(SLIDE_META, "<!-- slide -->\n<p>x</p>").is_err());
        assert!(Template::load(SLIDE_META, "<!-- slide bg=base -->\n<p>{{nope}}</p>").is_err());
        let e = Template::load(SLIDE_META, "<!-- slide -->\n<p>x</p>").unwrap_err();
        assert!(e.to_string().contains("1 枚目に地の色"), "{e}");
        // 配色はスライドだけ（ノート・テーブルに書いたら止める）。
        let e = Template::load(&note, "本文").unwrap_err();
        assert!(e.to_string().contains("スライドだけ"), "{e}");
    }

    #[test]
    fn note_and_table_previews() {
        let note = NOTE_META;
        let t = Template::load(note, "# 見出し\n本文").unwrap();
        assert!(
            matches!(t.summary().preview, TemplatePreview::Note { ref markdown } if markdown.starts_with("# 見出し"))
        );
        assert!(t.summary().themes.is_empty());
        assert!(matches!(
            t.detail(Some("sakura")).body,
            TemplateBody::Note { .. }
        ));
        assert_eq!(t.detail(None).theme, None);

        let table = NOTE_META.replace(
            "\"prompts\":[\"p\"]",
            r#""prompts":[],"table":{"schema":{"fields":[{"key":"name","display_name":"名前","type":"text"},{"key":"amount","type":"number"},{"key":"tags","type":"multi_select"}]},
               "sample_rows":[{"name":"A社","amount":1200000,"tags":["新規","重点"]},{"name":"B社"}]}"#,
        ).replace("\"note\"", "\"table\"");
        let t = Template::load(&table, "").unwrap();
        let TemplatePreview::Table { columns, rows } = t.summary().preview else {
            panic!("table")
        };
        assert_eq!(columns, vec!["名前", "amount", "tags"]);
        assert_eq!(rows[0], vec!["A社", "1,200,000", "新規、重点"]);
        assert_eq!(rows[1], vec!["B社", "", ""]);
        assert!(
            matches!(t.detail(None).body, TemplateBody::Table { ref sample_rows, .. } if sample_rows.len() == 2)
        );
    }

    #[test]
    fn display_values() {
        assert_eq!(display_value(&serde_json::json!(null)), "");
        assert_eq!(display_value(&serde_json::json!(true)), "✓");
        assert_eq!(display_value(&serde_json::json!(false)), "");
        assert_eq!(display_value(&serde_json::json!(1.5)), "1.5");
        assert_eq!(display_value(&serde_json::json!(-1_234_567)), "-1,234,567");
        assert_eq!(display_value(&serde_json::json!(999)), "999");
        assert_eq!(display_value(&serde_json::json!({"a":1})), "{\"a\":1}");
    }

    #[test]
    fn matches_title_tags_and_format() {
        let t = Template::load(SLIDE_META, "<!-- slide bg=base -->\n<p>x</p>").unwrap();
        assert!(t.matches("提案"));
        assert!(t.matches("スライド 営業"));
        assert!(!t.matches("予算"));
        assert_eq!(TemplateFormat::parse("note"), Some(TemplateFormat::Note));
        assert_eq!(TemplateFormat::parse("x"), None);
    }
}
