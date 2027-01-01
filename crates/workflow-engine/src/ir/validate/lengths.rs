//! 名前と id の長さの上限。

use serde_json::Value;

use super::ValidationError;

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
    listed_as(names, separator, str::to_string)
}

/// [`listed`] の、縮めた名前を `show` で囲むなどして並べる形。
pub(super) fn listed_as<'a>(
    names: impl ExactSizeIterator<Item = &'a str>,
    separator: &str,
    show: impl Fn(&str) -> String,
) -> String {
    let rest = names.len().saturating_sub(MAX_LISTED);
    let mut list = names
        .take(MAX_LISTED)
        .map(|name| show(&shorten(name)))
        .collect::<Vec<_>>()
        .join(separator);
    if rest > 0 {
        list.push_str(" ほか ");
        list.push_str(&rest.to_string());
        list.push_str(" 個");
    }
    list
}

/// 誤りの文の長さの上限（文字数）。
const MAX_MESSAGE_CHARS: usize = 2_000;

/// 誤りの文を [`MAX_MESSAGE_CHARS`] までにする（名前の省略をしていない文も、ここで抑える）。
pub(super) fn limit_message(mut message: String) -> String {
    if let Some((end, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
        message.truncate(end);
        message.push('…');
    }
    message
}

/// 位置を [`MAX_PATH_BYTES`] までにする（超えるなら、収まる最も近い親の位置にする）。
pub(super) fn limit_path(mut path: String) -> String {
    while path.len() > MAX_PATH_BYTES {
        let parent = path.rfind('/').unwrap_or(0);
        path.truncate(parent);
    }
    path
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
pub(crate) struct Pointer {
    text: String,
    stopped: bool,
}

impl Pointer {
    /// `text` から始める（書いたままの JSON Pointer）。
    pub(crate) fn new(text: impl Into<String>) -> Self {
        Pointer {
            text: text.into(),
            stopped: false,
        }
    }

    /// 子の位置（`~` と `/` をエスケープする）。
    pub(crate) fn child(&self, key: &str) -> Self {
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

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }
}

/// ノード id と parent の長さの上限（バイト・超えたらこの誤りだけを返す。形の決まりの 64 文字は V2 が確かめる）。
const MAX_NODE_ID_BYTES: usize = 1024;

/// ノード id と parent の長さの上限の誤り（`nodes` は IR の JSON の `nodes` の要素）。
pub(super) fn id_length_errors(nodes: &[Value]) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    for n in nodes {
        for (key, code, what) in [
            ("id", "ir.bad_node_id", "ノード id"),
            ("parent", "ir.bad_region", "parent"),
        ] {
            let text = n.get(key).and_then(Value::as_str).unwrap_or_default();
            if text.len() > MAX_NODE_ID_BYTES {
                errors.push(ValidationError::new(
                    code,
                    format!("{what} が長すぎます（64 文字まで）: {}", shorten(text)),
                ));
            }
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
        let parsed = crate::ir::WorkflowIr::from_json(&ir).unwrap();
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

    /// 誤りの文は上限の長さまで、位置は上限に収まる最も近い親までにする。
    #[test]
    fn messages_and_paths_are_limited() {
        let at = "文".repeat(MAX_MESSAGE_CHARS);
        assert_eq!(ValidationError::new("c", at.as_str()).message, at);
        let over = ValidationError::new("c", format!("{at}字")).message;
        assert_eq!(over, format!("{at}…"));
        let key = "k".repeat(MAX_PATH_BYTES - "/p/".len());
        let path = |p: String| ValidationError::new("c", "m").at_path(p).path.unwrap();
        assert_eq!(path(format!("/p/{key}")), format!("/p/{key}"));
        assert_eq!(path(format!("/p/{key}k/title")), "/p");
    }

    /// 囲んで並べる名前は、縮めても囲みが閉じる。
    #[test]
    fn listed_names_keep_their_brackets() {
        for n in [MAX_SHOWN_CHARS - 1, MAX_SHOWN_CHARS, MAX_SHOWN_CHARS + 1] {
            let name = "x".repeat(n);
            let shown = listed_as([name.as_str()].into_iter(), "・", |s| format!("{{{s}}}"));
            assert_eq!(shown, format!("{{{}}}", shorten(&name)));
        }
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
