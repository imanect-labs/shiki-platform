//! 読んだ結果の形。サーバーのブラウザ（`crates/browser`）の形（docs/agent/browser.md §4）に、見た目をそろえる。

use std::fmt::{self, Write as _};
use std::str::FromStr;

/// 部品の番号（`d3.12` = 世代 3 の 12 番目）。読み直すたびに世代が進み、古い番号は使えなくなる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RefId {
    pub generation: u32,
    pub index: u32,
}

impl fmt::Display for RefId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "d{}.{}", self.generation, self.index)
    }
}

/// 番号の文字列が読めなかった。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefParseError;

impl fmt::Display for RefParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("番号の形式が不正です（例: d3.12）")
    }
}

impl std::error::Error for RefParseError {}

impl FromStr for RefId {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim().trim_start_matches('[').trim_end_matches(']');
        let (generation, index) = s
            .strip_prefix('d')
            .and_then(|s| s.split_once('.'))
            .ok_or(RefParseError)?;
        Ok(Self {
            generation: generation.parse().map_err(|_| RefParseError)?,
            index: index.parse().map_err(|_| RefParseError)?,
        })
    }
}

/// どこまで読むか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Depth {
    /// ボタン・メニュー・タブ・チェック・入力欄の、名前と状態だけ。表のセル・一覧の項目・本文・入力した値・
    /// 窓の題名は返さない。
    Names,
    /// 上に、文と値を足す。
    Contents,
}

/// 部品の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Button,
    MenuItem,
    Tab,
    Checkbox,
    Radio,
    TextBox,
    /// パスワードの欄。どの深さでも値は読まない。
    Password,
    ComboBox,
    Slider,
    // ここから下は `Depth::Contents` だけで返す。
    Link,
    ListItem,
    TreeItem,
    ColumnHeader,
    Cell,
    Text,
    Document,
    /// 入れ物など。返さない。
    Other,
}

impl Kind {
    /// 「名前だけ」で返してよい種類。ここに無いものは返さない。
    pub(crate) fn is_control(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::MenuItem
                | Self::Tab
                | Self::Checkbox
                | Self::Radio
                | Self::TextBox
                | Self::Password
                | Self::ComboBox
                | Self::Slider
        )
    }

    /// 一覧・木・表の中の 1 件。
    pub(crate) fn is_item(self) -> bool {
        matches!(self, Self::ListItem | Self::TreeItem | Self::Cell)
    }

    fn word(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::MenuItem => "menuitem",
            Self::Tab => "tab",
            Self::Checkbox => "checkbox",
            Self::Radio => "radio",
            Self::TextBox | Self::Password => "textbox",
            Self::ComboBox => "combobox",
            Self::Slider => "slider",
            Self::Link => "link",
            Self::ListItem => "listitem",
            Self::TreeItem => "treeitem",
            Self::ColumnHeader => "columnheader",
            Self::Cell => "cell",
            Self::Text => "text",
            Self::Document => "document",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Checked {
    On,
    Off,
    Mixed,
}

/// できる操作の種類。このクレートは操作しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Actions {
    pub press: bool,
    pub toggle: bool,
    pub select: bool,
    pub expand: bool,
    pub set_value: bool,
}

impl Actions {
    pub(crate) fn any(self) -> bool {
        self.press || self.toggle || self.select || self.expand || self.set_value
    }
}

/// 画面での位置。Windows は拡大率を掛けた後の実際の画素、macOS はポイント。どちらも主画面の左上が原点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 部品 1 つ。`Debug` には名前と値を出さない（ログに画面の文が残らないようにする）。
#[derive(Clone, PartialEq, Eq)]
pub struct Element {
    pub id: RefId,
    pub kind: Kind,
    /// 相手のアプリが決めた文字＝信頼しない。
    pub name: String,
    /// 名前を伏せた（窓の題名を含む、開いている文書の名前がタブに出ている、など）。
    pub withheld: bool,
    /// 入力欄の値や文。`Depth::Contents` だけ。
    pub value: Option<String>,
    pub enabled: bool,
    pub checked: Option<Checked>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub rect: Option<Rect>,
    pub actions: Actions,
}

impl fmt::Debug for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Element")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("enabled", &self.enabled)
            .field("rect", &self.rect)
            .finish_non_exhaustive()
    }
}

impl Element {
    /// 番号を除いて同じか。
    #[must_use]
    pub fn same_content(&self, other: &Self) -> bool {
        Self {
            id: other.id,
            ..self.clone()
        } == *other
    }

    pub(crate) fn line(&self) -> String {
        let mut out = String::new();
        let name = quote(&self.name);
        // 文は操作の相手にならないので、番号を付けずに短くする。引用符で囲み、番号付きの部品に見せかけられなくする。
        if self.kind == Kind::Text {
            return name;
        }
        // String への書き込みは失敗しない。
        let _ = write!(out, "[{} {} ", self.id, self.kind.word());
        out.push_str(if self.withheld {
            "(名前は伏せた)"
        } else {
            &name
        });
        if self.kind == Kind::Password {
            out.push_str(" type=password");
        }
        if let Some(value) = &self.value {
            let _ = write!(out, " value={}", quote(value));
        }
        if let Some(checked) = self.checked {
            out.push_str(match checked {
                Checked::On => " checked=true",
                Checked::Off => " checked=false",
                Checked::Mixed => " checked=mixed",
            });
        }
        if let Some(selected) = self.selected {
            let _ = write!(out, " selected={selected}");
        }
        if let Some(expanded) = self.expanded {
            let _ = write!(out, " expanded={expanded}");
        }
        if !self.enabled {
            out.push_str(" disabled");
        }
        out.push(']');
        out
    }
}

/// 途中までしか読めていないときの、最後の行。
const END: &str = "（途中まで）\n";
pub(crate) const END_CHARS: usize = 7;

pub(crate) fn title_line(title: &str) -> String {
    format!("# {}\n", quote(title))
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// 空白をまとめ、見えない制御文字を除き、長すぎる分を切る。
pub(crate) fn tidy(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            gap = count > 0;
            continue;
        }
        // 文字の向きを変える文字は、読み手に別の並びで見せるために使える。
        if matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        {
            continue;
        }
        if count + usize::from(gap) >= max {
            out.push('…');
            break;
        }
        if gap {
            out.push(' ');
            count += 1;
            gap = false;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// 途中までしか読めなかった理由。どれも `false` なら、最後まで読めた。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Incomplete {
    /// 部品の数の上限。
    pub elements: bool,
    /// 文字数の上限。
    pub chars: bool,
    /// 深さの上限。
    pub depth: bool,
    /// 時間の上限。
    pub time: bool,
    /// 読んでいる間に部品が消えた、または一部を読めなかった。
    pub missing: bool,
}

impl Incomplete {
    #[must_use]
    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// 読んだ結果。`Debug` には部品の名前と画面の文を出さない。
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u32,
    pub depth: Depth,
    /// 窓の題名。`Depth::Contents` だけ。
    pub title: Option<String>,
    /// 画面の並び順。
    pub elements: Vec<Element>,
    /// 「名前だけ」のために中を返さなかった、一覧の項目・表のセルの数。
    pub omitted: usize,
    pub incomplete: Incomplete,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("generation", &self.generation)
            .field("depth", &self.depth)
            .field("elements", &self.elements.len())
            .field("incomplete", &self.incomplete)
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    /// 番号に対応する部品。世代が違えば無い。
    #[must_use]
    pub fn element(&self, id: RefId) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    /// 番号を振った文字。1 行に 1 つ。
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        if let Some(title) = &self.title {
            out.push_str(&title_line(title));
        }
        for element in &self.elements {
            out.push_str(&element.line());
            out.push('\n');
        }
        if self.incomplete.any() {
            out.push_str(END);
        }
        out
    }

    /// 世代と番号を除いて、並び順も含めて同じか。
    #[must_use]
    pub fn same_content(&self, other: &Self) -> bool {
        self.depth == other.depth
            && self.title == other.title
            && self.omitted == other.omitted
            && self.incomplete == other.incomplete
            && self.elements.len() == other.elements.len()
            && self
                .elements
                .iter()
                .zip(&other.elements)
                .all(|(a, b)| a.same_content(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_round_trip() {
        let id = RefId {
            generation: 3,
            index: 12,
        };
        assert_eq!(id.to_string(), "d3.12");
        assert_eq!("[d3.12]".parse(), Ok(id));
        for bad in ["", "t3.12", "d3", "d.1", "d1.x"] {
            assert_eq!(bad.parse::<RefId>(), Err(RefParseError), "{bad}");
        }
    }

    #[test]
    fn tidy_cuts_and_cleans() {
        assert_eq!(tidy("  a \r\n\t b\u{0}c\u{202e}d ", 10), "a b cd");
        assert_eq!(tidy("abcdef", 3), "abc…");
        assert_eq!(tidy("abc", 3), "abc");
        assert_eq!(tidy("ab cd", 3), "ab…");
        assert_eq!(END.chars().count(), END_CHARS);
    }
}
