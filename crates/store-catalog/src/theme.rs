//! スライドのテンプレートの配色。
//!
//! 配色はテンプレートごとに持つ（`template.json` の `palettes`・先頭が既定）。デザインが違えば要る色も違うため、
//! 全テンプレート共通の配色は置かない。本文の HTML は色を直接書かず、`{{base}}` のような色の名前で書き、作るとき・
//! 見るときに選んだ配色の色へ置き換える。名前はテンプレートが自由に決め、足りない名前は読み込みで止める。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 選べる配色 1 つ（画面に出す形）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Theme {
    pub id: String,
    /// 表示名（「青と黄」など）。
    pub name: String,
    /// 配色の見本に並べる色（`#rrggbb`）。
    pub swatch: Vec<String>,
}

/// 同梱の配色 1 つ（`template.json` の `palettes` の要素）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Palette {
    pub id: String,
    pub name: String,
    /// 作ったスライドのエディタのテーマ（`meta.theme_id`）。後から足すページや pptx の書体が、これに沿う。
    pub base_theme: String,
    /// 色の名前 → `#rrggbb`。
    pub colors: BTreeMap<String, String>,
}

impl Palette {
    /// 色の名前の値（知らない名前は `None`）。
    pub(crate) fn color(&self, name: &str) -> Option<&str> {
        self.colors.get(name).map(String::as_str)
    }

    /// 画面に出す形（`swatch` は見本に並べる色の名前）。
    pub(crate) fn theme(&self, swatch: &[String]) -> Theme {
        Theme {
            id: self.id.clone(),
            name: self.name.clone(),
            swatch: swatch
                .iter()
                .filter_map(|n| self.color(n))
                .map(str::to_string)
                .collect(),
        }
    }

    /// `{{name}}` を配色の色へ置き換える。知らない名前はそのまま残す（読み込みで止めるので同梱では起きない）。
    pub(crate) fn apply(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push_str(&rest[start..]);
                return out;
            };
            match self.color(after[..end].trim()) {
                Some(color) => out.push_str(color),
                None => out.push_str(&rest[start..start + 2 + end + 2]),
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        out
    }
}

/// 配色の並びの誤り（無ければ `None`）。`used` は本文と見本で使う色の名前。
pub(crate) fn palettes_error(palettes: &[Palette], used: &[String]) -> Option<String> {
    let Some(first) = palettes.first() else {
        return Some("配色がありません".into());
    };
    for (i, p) in palettes.iter().enumerate() {
        if palettes[..i].iter().any(|q| q.id == p.id) {
            return Some(format!("配色の ID が重なっています: {}", p.id));
        }
        if !p.colors.keys().eq(first.colors.keys()) {
            return Some(format!(
                "配色 {} の色の名前が {} と違います",
                p.id, first.id
            ));
        }
        if let Some((n, v)) = p.colors.iter().find(|(_, v)| !is_hex_color(v)) {
            return Some(format!(
                "配色 {} の {n} が #rrggbb ではありません: {v}",
                p.id
            ));
        }
    }
    used.iter()
        .find(|n| first.color(n).is_none())
        .map(|n| format!("配色に無い色の名前です: {n}"))
}

fn is_hex_color(v: &str) -> bool {
    v.len() == 7 && v.starts_with('#') && v[1..].bytes().all(|b| b.is_ascii_hexdigit())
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

    fn palette(id: &str, colors: &[(&str, &str)]) -> Palette {
        Palette {
            id: id.into(),
            name: id.into(),
            base_theme: "plain".into(),
            colors: colors
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn apply_replaces_known_names_and_keeps_unknown() {
        let p = palette("a", &[("base", "#ffffff"), ("ink", "#1c2333")]);
        assert_eq!(
            p.apply("color:{{ink}};x:{{ nope }};y:{{ base }}"),
            "color:#1c2333;x:{{ nope }};y:#ffffff"
        );
        assert_eq!(p.apply("no names"), "no names");
        assert_eq!(p.apply("tail {{ink"), "tail {{ink");
    }

    #[test]
    fn theme_resolves_swatch_colors() {
        let p = palette("a", &[("base", "#ffffff"), ("ink", "#1c2333")]);
        let t = p.theme(&["ink".into(), "base".into()]);
        assert_eq!((t.id.as_str(), t.name.as_str()), ("a", "a"));
        assert_eq!(t.swatch, vec!["#1c2333", "#ffffff"]);
    }

    #[test]
    fn palettes_error_reports_each_mistake() {
        let a = palette("a", &[("base", "#ffffff")]);
        let used = vec!["base".to_string()];
        assert_eq!(
            palettes_error(&[a.clone(), palette("b", &[("base", "#000000")])], &used),
            None
        );
        let err = |ps: &[Palette], used: &[String]| palettes_error(ps, used).unwrap_or_default();
        assert!(err(&[], &used).contains("配色がありません"));
        assert!(err(&[a.clone(), a.clone()], &used).contains("重なって"));
        assert!(err(&[a.clone(), palette("b", &[("ink", "#000000")])], &used).contains("違います"));
        assert!(err(&[palette("a", &[("base", "white")])], &used).contains("#rrggbb"));
        assert!(err(&[palette("a", &[("base", "#ggffff")])], &used).contains("#rrggbb"));
        assert!(err(&[a], &["ink".to_string()]).contains("配色に無い色の名前です: ink"));
    }

    #[test]
    fn tokens_in_lists_unique_names() {
        assert_eq!(
            tokens_in("{{a}} {{b}} {{a}} {{c"),
            vec!["a".to_string(), "b".to_string()]
        );
    }
}
