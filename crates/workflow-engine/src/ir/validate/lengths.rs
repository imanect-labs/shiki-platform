//! 名前と id の長さの上限。

use super::ValidationError;
use crate::ir::WorkflowIr;

/// 誤りの文言に入れる名前の長さの上限（文字数）。
pub(super) const MAX_SHOWN_CHARS: usize = 100;

/// 誤りの文言に入れる名前を [`MAX_SHOWN_CHARS`] までに縮める。
pub(super) fn shorten(s: &str) -> std::borrow::Cow<'_, str> {
    match s.char_indices().nth(MAX_SHOWN_CHARS) {
        Some((end, _)) => format!("{}…", &s[..end]).into(),
        None => s.into(),
    }
}

/// 誤りの文に並べる名前の数の上限。
pub(super) const MAX_LISTED: usize = 20;

/// 誤りの文に並べる名前（[`MAX_LISTED`] 個まで・残りは数で言う）。名前はそれぞれ [`shorten`] で縮める。
pub(super) fn listed<'a>(names: impl ExactSizeIterator<Item = &'a str>, separator: &str) -> String {
    let rest = names.len().saturating_sub(MAX_LISTED);
    let mut list = names
        .take(MAX_LISTED)
        .map(shorten)
        .collect::<Vec<_>>()
        .join(separator);
    if rest > 0 {
        list.push_str(" ほか ");
        list.push_str(&rest.to_string());
        list.push_str(" 個");
    }
    list
}

/// 線の名前（`from -> to`）。
pub(super) fn edge_label(from: &str, to: &str) -> String {
    format!("{} -> {}", shorten(from), shorten(to))
}

/// 位置の長さの上限（バイト）。
const MAX_PATH_BYTES: usize = 1024;

/// IR の中の位置（JSON Pointer）。
///
/// [`MAX_PATH_BYTES`] を超える子へは下りず、その親に留まる（それより下の位置も、すべてその親で言う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pointer {
    text: String,
    stopped: bool,
}

impl Pointer {
    /// `text` から始める（書いたままの JSON Pointer）。
    pub(super) fn new(text: impl Into<String>) -> Self {
        Pointer {
            text: text.into(),
            stopped: false,
        }
    }

    /// 子の位置（`~` と `/` をエスケープする）。
    pub(super) fn child(&self, key: &str) -> Self {
        // エスケープで増えるのは `~` と `/` の 1 文字につき 1 バイト。
        let escaped = key.len() + key.matches(['~', '/']).count();
        if self.stopped || self.text.len() + 1 + escaped > MAX_PATH_BYTES {
            return Pointer {
                text: self.text.clone(),
                stopped: true,
            };
        }
        Pointer::new(format!(
            "{}/{}",
            self.text,
            key.replace('~', "~0").replace('/', "~1")
        ))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.text
    }
}

/// ノード id と parent の長さの上限（バイト・超えたらこの誤りだけを返す。形の決まりの 64 文字は V2 が確かめる）。
const MAX_NODE_ID_BYTES: usize = 1024;

/// ノード id と parent の長さの上限の誤り。
pub(super) fn id_length_errors(ir: &WorkflowIr) -> Vec<ValidationError> {
    let too_long = |s: &&str| s.len() > MAX_NODE_ID_BYTES;
    let err = |code: &str, what: &str, id: &str| {
        ValidationError::new(
            code,
            format!("{what} が長すぎます（64 文字まで）: {}", shorten(id)),
        )
    };
    let mut errors = Vec::new();
    for n in &ir.nodes {
        if let Some(id) = Some(n.id.as_str()).filter(too_long) {
            errors.push(err("ir.bad_node_id", "ノード id", id));
        }
        if let Some(parent) = n.parent.as_deref().filter(too_long) {
            errors.push(err("ir.bad_region", "parent", parent));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::super::{validate, Catalog};
    use super::*;
    use serde_json::json;

    /// 位置は上限の長さちょうどまで下りる（長さはエスケープした後で数える）。
    #[test]
    fn positions_are_limited_in_length() {
        let root = Pointer::new("/p");
        assert_eq!(root.child("a/b~c").child("0").as_str(), "/p/a~1b~0c/0");
        for (unit, escaped) in [("k", "k"), ("/", "~1"), ("~", "~0")] {
            let n = (MAX_PATH_BYTES - "/p/".len()) / escaped.len();
            let at = root.child(&unit.repeat(n));
            assert_eq!(at.as_str(), format!("/p/{}", escaped.repeat(n)));
            assert_eq!(root.child(&unit.repeat(n + 1)).as_str(), "/p");
        }
    }

    /// 下りられなかった位置より下は、短い名前でも同じ親に留まる。
    #[test]
    fn positions_stay_at_the_parent_after_the_limit() {
        let over = Pointer::new("/p").child(&"k".repeat(MAX_PATH_BYTES));
        assert_eq!(over.child("title").child("0").as_str(), "/p");
    }

    /// 検証（値の参照・差し込み・条件）と警告（入力の参照・差し込み）の位置が、どれも上限で親に留まる。
    #[test]
    fn every_walk_stays_at_the_parent_after_the_limit() {
        let long = "k".repeat(MAX_PATH_BYTES);
        let bad = json!({ "$from": "nope" });
        let cmp = json!({ "cmp": { "left": bad, "op": "eq", "right": 1 } });
        let input = json!({
            "title": "x",
            long: {
                "title": bad,
                "t": { "$template": "{a", "vars": {} },
                "v": { "$template": "{title}", "vars": { "title": bad } },
                "i": { "$from": "input", "path": "/none" },
                "condition": { "all": [cmp] }
            }
        });
        let ir = json!({
            "ir_version": 1, "name": "wf", "edges": [],
            "input_schema": { "type": "object", "properties": {} },
            "nodes": [{ "id": "s", "type": "script.run", "params": {
                "source": { "inline": "function main(i) { return i; }" }, "input": input } }]
        });
        let errs = validate(&ir, &Catalog::default()).unwrap_err();
        assert_eq!(errs.len(), 3, "{errs:?}");
        let parsed = WorkflowIr::from_json(&ir).unwrap();
        let warned = super::super::save_warnings(&parsed, &Catalog::default());
        assert_eq!(warned.len(), 2, "{warned:?}");
        for e in errs.iter().chain(&warned) {
            assert_eq!(e.path.as_deref(), Some("/params/input"), "{e:?}");
        }
    }

    /// 参照・差し込みの誤りの文は、長い名前を縮め、名前の並びを上限の数までにする。
    #[test]
    fn reference_errors_limit_names() {
        let long = "x".repeat(MAX_SHOWN_CHARS + 1);
        let vars = |n: usize| -> serde_json::Map<String, serde_json::Value> {
            (0..n).map(|i| (format!("v{i}"), json!(1))).collect()
        };
        let missing: Vec<String> = (0..=MAX_LISTED).map(|i| format!("{{m{i}}}")).collect();
        let message = |value: serde_json::Value| {
            let ir = json!({ "ir_version": 1, "name": "wf", "declared_scopes": ["data.read"],
                "nodes": [
                    { "id": "q", "type": "data.query", "params": {
                        "table": "8c8a6f6e-2ab7-4a44-a815-9a2b53c4e9a1", "query": {} } },
                    { "id": "s", "type": "script.run", "params": {
                        "source": { "inline": "function main(i) { return i; }" }, "input": value } }],
                "edges": [{ "from": "q", "to": "s" }] });
            let errs = validate(&ir, &Catalog::default()).unwrap_err();
            assert_eq!(errs.len(), 1, "{errs:?}");
            assert!(!errs[0].message.contains(&long), "{errs:?}");
            errs[0].message.clone()
        };
        let m = message(json!({ "$template": missing.concat(), "vars": vars(MAX_LISTED) }));
        assert!(m.contains("{m19} ほか 1 個") && !m.contains("{m20}"), "{m}");
        assert!(m.contains("v19") && m.matches("ほか").count() == 1, "{m}");
        let m = message(json!({ "$template": format!("{{{long}}}"), "vars": {} }));
        assert!(m.contains('…') && m.contains("vars: なし"), "{m}");
        let m = message(json!({ "$from": "nodes.q.output", "path": format!("/{long}") }));
        assert!(m.contains('…'), "{m}");
    }

    /// 線の誤りは、長い名前を縮め、何本目の線かを位置で言う。
    #[test]
    fn edge_errors_limit_names_and_point_at_the_edge() {
        let long = "x".repeat(MAX_SHOWN_CHARS + 1);
        let ir = |edge: serde_json::Value| {
            json!({ "ir_version": 1, "name": "wf",
                "nodes": [{ "id": "a", "type": "control.join", "params": {} },
                          { "id": "b", "type": "control.join", "params": {} }],
                "edges": [{ "from": "a", "to": "b" }, edge] })
        };
        for (edge, code, at) in [
            (
                json!({ "from": long, "to": "b" }),
                "ir.bad_edge_ref",
                "/edges/1",
            ),
            (
                json!({ "from": "a", "to": long }),
                "ir.bad_edge_ref",
                "/edges/1",
            ),
            (
                json!({ "from": "a", "to": "b", "from_port": long }),
                "ir.unknown_port",
                "/edges/1/from_port",
            ),
            (
                json!({ "from": long, "to": "b", "extra": 1 }),
                "ir.schema_violation",
                "/edges/1/extra",
            ),
        ] {
            let errs = validate(&ir(edge), &Catalog::default()).unwrap_err();
            assert_eq!(errs.len(), 1, "{errs:?}");
            assert_eq!(errs[0].code, code);
            assert_eq!(errs[0].path.as_deref(), Some(at));
            let shown = serde_json::to_string(&errs[0]).unwrap();
            assert!(!shown.contains(&long), "{shown}");
        }
    }

    /// ノード id は、形の決まりを超えたものも、長さの上限を超えたものも `ir.bad_node_id` で断る。
    #[test]
    fn node_ids_are_limited_in_length() {
        let errs = |len: usize| {
            let ir = json!({ "ir_version": 1, "name": "wf", "edges": [],
                "nodes": [{ "id": "n".repeat(len), "type": "control.join", "params": {} }] });
            validate(&ir, &Catalog::default()).err().unwrap_or_default()
        };
        assert!(errs(64).is_empty());
        for len in [65, MAX_NODE_ID_BYTES, MAX_NODE_ID_BYTES + 1] {
            let e = errs(len);
            assert_eq!(e.len(), 1, "{len}: {e:?}");
            assert_eq!(e[0].code, "ir.bad_node_id");
        }
        for len in [MAX_NODE_ID_BYTES, MAX_NODE_ID_BYTES + 1] {
            let ir = json!({ "ir_version": 1, "name": "wf", "edges": [], "nodes": [
                { "id": "a", "type": "control.join", "parent": "p".repeat(len), "params": {} }] });
            let e = validate(&ir, &Catalog::default()).unwrap_err();
            assert_eq!(e.len(), 1, "{len}: {e:?}");
            assert_eq!(e[0].code, "ir.bad_region");
        }
    }

    /// 誤りの文に入れる名前は上限の長さまでで、超えた分は省く。
    #[test]
    fn shown_names_are_limited_in_length() {
        let at = "名".repeat(MAX_SHOWN_CHARS);
        assert_eq!(shorten(&at), at);
        assert_eq!(shorten(&format!("{at}前")), format!("{at}…"));
    }
}
