//! スライドのテンプレートの配色（紺・桜・新緑・白）。
//!
//! テンプレートの HTML は色を直接書かず、`{{primary}}` のような色の名前で書く。作るとき・見るときに選んだ配色の色へ
//! 置き換える。名前の一覧は [`TOKENS`] だけ（知らない名前はテストで止める）。

use serde::Serialize;
use utoipa::ToSchema;

/// 配色で置き換える色の名前。
pub const TOKENS: &[&str] = &[
    "primary",
    "on_primary",
    "accent",
    "soft",
    "paper",
    "ink",
    "muted",
    "line",
];

/// 既定の配色（指定が無い・知らない配色のとき）。
pub const DEFAULT_THEME: &str = "navy";

/// 1 つの配色。
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct Theme {
    pub id: &'static str,
    /// 表示名（紺・桜・新緑・白）。
    pub name: &'static str,
    /// 主色（見出しの帯・表紙）。
    pub primary: &'static str,
    /// 主色の上の文字。
    pub on_primary: &'static str,
    /// 差し色（強調・グラフ）。
    pub accent: &'static str,
    /// 淡い面（カード・表の見出し）。
    pub soft: &'static str,
    /// 紙（スライドの地）。
    pub paper: &'static str,
    /// 本文の文字。
    pub ink: &'static str,
    /// 補足の文字。
    pub muted: &'static str,
    /// 罫線。
    pub line: &'static str,
}

impl Theme {
    /// 色の名前の値（知らない名前は `None`）。
    pub fn color(&self, token: &str) -> Option<&'static str> {
        Some(match token {
            "primary" => self.primary,
            "on_primary" => self.on_primary,
            "accent" => self.accent,
            "soft" => self.soft,
            "paper" => self.paper,
            "ink" => self.ink,
            "muted" => self.muted,
            "line" => self.line,
            _ => return None,
        })
    }
}

/// 選べる配色（表示順）。
pub const THEMES: &[Theme] = &[
    Theme {
        id: "navy",
        name: "紺",
        primary: "#1c2a4a",
        on_primary: "#ffffff",
        accent: "#c8963e",
        soft: "#eef1f7",
        paper: "#ffffff",
        ink: "#1c2333",
        muted: "#5f6b7d",
        line: "#d5dbe6",
    },
    Theme {
        id: "sakura",
        name: "桜",
        primary: "#8a3b4c",
        on_primary: "#ffffff",
        accent: "#d4888f",
        soft: "#fbf0f1",
        paper: "#fffdfc",
        ink: "#2e1f23",
        muted: "#7d6a6e",
        line: "#ecd7da",
    },
    Theme {
        id: "shinryoku",
        name: "新緑",
        primary: "#245a45",
        on_primary: "#ffffff",
        accent: "#4a9a77",
        soft: "#ebf5ef",
        paper: "#ffffff",
        ink: "#1b2a23",
        muted: "#5e7168",
        line: "#d3e4da",
    },
    Theme {
        id: "white",
        name: "白",
        primary: "#222222",
        on_primary: "#ffffff",
        accent: "#7a7a7a",
        soft: "#f3f3f2",
        paper: "#ffffff",
        ink: "#1a1a1a",
        muted: "#6b6b6b",
        line: "#dcdcdc",
    },
];

/// ID の配色（知らない ID と `None` は既定の配色）。
pub fn theme(id: Option<&str>) -> &'static Theme {
    id.and_then(|id| THEMES.iter().find(|t| t.id == id))
        .unwrap_or_else(|| {
            THEMES
                .iter()
                .find(|t| t.id == DEFAULT_THEME)
                .unwrap_or(&THEMES[0])
        })
}

/// `{{name}}` を配色の色へ置き換える。知らない名前はそのまま残す（テストで知らない名前を止める）。
pub fn apply(text: &str, theme: &Theme) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = after[..end].trim();
        match theme.color(name) {
            Some(color) => out.push_str(color),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// 文の中の `{{name}}` の名前（重ねない・出た順）。
pub fn tokens_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        let name = after[..end].trim().to_string();
        if !out.contains(&name) {
            out.push(name);
        }
        rest = &after[end + 2..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_defines_every_token() {
        for t in THEMES {
            for token in TOKENS {
                let c = t.color(token).expect("色が定義されていること");
                assert!(c.starts_with('#') && c.len() == 7, "{}:{token}={c}", t.id);
            }
        }
    }

    #[test]
    fn apply_replaces_known_tokens_and_keeps_unknown() {
        let t = theme(Some("navy"));
        assert_eq!(
            apply("color:{{primary}};x:{{ nope }};y:{{ink}}", t),
            "color:#1c2a4a;x:{{ nope }};y:#1c2333"
        );
        assert_eq!(apply("no tokens", t), "no tokens");
        assert_eq!(apply("tail {{primary", t), "tail {{primary");
    }

    #[test]
    fn unknown_or_missing_theme_falls_back_to_default() {
        assert_eq!(theme(None).id, DEFAULT_THEME);
        assert_eq!(theme(Some("nope")).id, DEFAULT_THEME);
        assert_eq!(theme(Some("sakura")).id, "sakura");
    }

    #[test]
    fn tokens_in_lists_unique_names() {
        assert_eq!(
            tokens_in("{{a}} {{b}} {{a}} {{c"),
            vec!["a".to_string(), "b".to_string()]
        );
    }
}
