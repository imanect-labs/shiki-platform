//! JSON Schema が、型・種類の表・上限と一致し、形を強制する出力で使えること。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use common::example;
use diagram::{json_schema, limits, Direction, NodeKind, RelationKind};
use serde_json::{json, Value};

/// スキーマの中のスキーマを全部挙げる。
fn walk<'v>(schema: &'v Value, visit: &mut impl FnMut(&'v Value)) {
    visit(schema);
    for key in ["properties", "$defs"] {
        if let Some(children) = schema[key].as_object() {
            children.values().for_each(|c| walk(c, visit));
        }
    }
    if let Some(items) = schema.get("items") {
        walk(items, visit);
    }
}

/// スキーマどおりの例を作る。`pick` は選択肢の選び方、`full` は文字列と配列を上限まで使うか。
fn instance(schema: &Value, pick: usize, full: bool) -> Value {
    let root = json_schema();
    if let Some(name) = schema["$ref"].as_str() {
        return instance(root.pointer(&name[1..]).unwrap(), pick, full);
    }
    if let Some(codes) = schema["enum"].as_array() {
        return codes[pick % codes.len()].clone();
    }
    let size = |max: &str, min: usize| {
        let max = schema[max].as_u64().map_or(1, |n| n as usize);
        if full {
            max
        } else {
            min
        }
    };
    match &schema["type"] {
        Value::Array(types) => json!(types[pick % types.len()].as_str().filter(|t| *t != "null")),
        Value::String(t) if t == "string" => json!("a".repeat(size("maxLength", 0))),
        Value::String(t) if t == "array" => (0..size("maxItems", 0))
            .map(|i| instance(&schema["items"], pick + i, full))
            .collect(),
        Value::String(t) if t == "object" => schema["properties"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), instance(v, pick, full)))
            .collect(),
        other => panic!("知らない型 {other}"),
    }
}

#[test]
fn values_allowed_by_the_schema_are_readable_as_the_type() {
    for pick in 0..RelationKind::ALL.len() {
        for full in [false, true] {
            let v = instance(json_schema(), pick, full);
            let read = serde_json::from_value::<diagram::Diagram>(v.clone());
            assert_eq!(serde_json::to_value(read.unwrap()).unwrap(), v);
        }
    }
}

#[test]
fn kinds_in_the_schema_are_the_kinds_in_rust() {
    fn check<T: serde::de::DeserializeOwned + serde::Serialize>(at: &str, codes: Vec<&str>) {
        let listed = json_schema().pointer(at).unwrap();
        assert_eq!(listed, &json!(codes));
        for code in codes {
            let value: T = serde_json::from_value(json!(code)).unwrap();
            assert_eq!(serde_json::to_value(value).unwrap(), json!(code));
        }
    }
    let codes = |it: &[RelationKind]| it.iter().map(|k| k.code()).collect();
    check::<RelationKind>("/$defs/Edge/properties/kind/enum", codes(RelationKind::ALL));
    check::<NodeKind>(
        "/$defs/Node/properties/kind/enum",
        NodeKind::ALL.iter().map(|k| k.code()).collect(),
    );
    check::<Direction>(
        "/$defs/Edge/properties/direction/enum",
        Direction::ALL.iter().map(|k| k.code()).collect(),
    );
}

#[test]
fn roles_and_directions_of_every_relation_are_described() {
    let described = json_schema()["$defs"]["Edge"]["properties"]["kind"]["description"]
        .as_str()
        .unwrap();
    for kind in RelationKind::ALL {
        let spec = kind.spec();
        let directions: Vec<&str> = spec.forms.iter().map(|f| f.direction.code()).collect();
        let row = format!(
            "- {}（{}）: 始点={}、終点={}。向き={}。{}",
            kind.code(),
            kind.label(),
            spec.from,
            spec.to,
            directions.join("・"),
            spec.note
        );
        assert!(described.lines().any(|l| l == row), "{row}");
        assert!(!spec.from.is_empty() && !spec.to.is_empty() && !directions.is_empty());
    }
}

#[test]
fn limits_in_the_schema_are_the_limits_in_rust() {
    let mut bounds = Vec::new();
    let defs = json_schema()["$defs"].as_object().unwrap();
    let root = [("", json_schema())];
    for (name, schema) in root
        .into_iter()
        .chain(defs.iter().map(|(n, s)| (n.as_str(), s)))
    {
        for (field, prop) in schema["properties"].as_object().unwrap() {
            for key in ["maxItems", "maxLength"] {
                if let Some(max) = prop[key].as_u64() {
                    bounds.push((format!("{name}.{field}"), max as usize));
                }
            }
        }
    }
    bounds.sort();
    let mut expected: Vec<(String, usize)> = [
        (".nodes", limits::MAX_NODES),
        (".edges", limits::MAX_EDGES),
        (".groups", limits::MAX_GROUPS),
        (".alias_candidates", limits::MAX_ALIAS_CANDIDATES),
        ("Group.id", limits::MAX_ID_CHARS),
        ("Group.name", limits::MAX_NAME_CHARS),
        ("Node.id", limits::MAX_ID_CHARS),
        ("Node.name", limits::MAX_NAME_CHARS),
        ("Node.attributes", limits::MAX_ATTRIBUTES),
        ("Node.evidence", limits::MAX_EVIDENCE),
        ("Attribute.label", limits::MAX_ATTRIBUTE_LABEL_CHARS),
        ("Attribute.value", limits::MAX_ATTRIBUTE_VALUE_CHARS),
        ("Edge.id", limits::MAX_ID_CHARS),
        ("Edge.text", limits::MAX_EDGE_TEXT_CHARS),
        ("Edge.evidence", limits::MAX_EVIDENCE),
        ("Evidence.source_id", limits::MAX_SOURCE_ID_CHARS),
        ("Evidence.excerpt", limits::MAX_EXCERPT_CHARS),
    ]
    .map(|(at, max)| (at.to_owned(), max))
    .into();
    expected.sort();
    assert_eq!(bounds, expected);
}

/// 形を強制する出力の決まり（llm-gateway の `wire_schema`・`openai_strict_eligible`）: 全オブジェクトが閉じて
/// いて全項目が必須、`allOf` などの枝が無く、参照は中の `$defs` だけを指す。
#[test]
fn schema_is_standalone_and_usable_with_enforced_output() {
    const KNOWN: [&str; 14] = [
        "$defs",
        "$ref",
        "additionalProperties",
        "description",
        "enum",
        "items",
        "maxItems",
        "maxLength",
        "minLength",
        "pattern",
        "properties",
        "required",
        "type",
        "x-order",
    ];
    let root = json_schema();
    walk(root, &mut |s| {
        let map = s.as_object().unwrap();
        assert!(map.keys().all(|k| KNOWN.contains(&k.as_str())), "{s}");
        if let Some(to) = s["$ref"].as_str() {
            assert!(to.starts_with("#/$defs/") && root.pointer(&to[1..]).is_some());
            assert_eq!(map.len(), 1);
        }
        if let Some(props) = s["properties"].as_object() {
            assert_eq!(s["additionalProperties"], false);
            let names =
                |v: &Value| -> BTreeSet<String> { serde_json::from_value(v.clone()).unwrap() };
            assert_eq!(names(&s["required"]), props.keys().cloned().collect());
            assert_eq!(s["x-order"], s["required"]);
        }
    });
}

/// `x-order` が型の宣言の順（serde が書く順）と同じ。
#[test]
fn field_order_follows_the_declaration() {
    let d: diagram::Diagram = serde_json::from_value(example()).unwrap();
    let check = |schema: &Value, text: String| {
        let order: Vec<String> = serde_json::from_value(schema["x-order"].clone()).unwrap();
        let at: Vec<usize> = order
            .iter()
            .map(|k| text.find(&format!("\"{k}\":")).unwrap())
            .collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{order:?} {text}");
    };
    let defs = &json_schema()["$defs"];
    let mut node = d.nodes[0].clone();
    check(
        &defs["Evidence"],
        serde_json::to_string(&node.evidence.remove(0)).unwrap(),
    );
    check(
        &defs["Attribute"],
        serde_json::to_string(&node.attributes.remove(0)).unwrap(),
    );
    check(&defs["Node"], serde_json::to_string(&node).unwrap());
    check(&defs["Edge"], serde_json::to_string(&d.edges[0]).unwrap());
    check(&defs["Group"], serde_json::to_string(&d.groups[0]).unwrap());
}

/// 描く側の道具に固有の言葉・単位・位置・色を、型に持ち込まない。
#[test]
fn schema_has_no_words_of_a_drawing_tool() {
    let mut words: BTreeSet<String> = BTreeSet::new();
    walk(json_schema(), &mut |s| {
        for key in ["properties", "$defs"] {
            if let Some(m) = s[key].as_object() {
                words.extend(m.keys().map(|k| k.to_lowercase()));
            }
        }
        if let Some(codes) = s["enum"].as_array() {
            words.extend(codes.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    });
    let banned = [
        "slide",
        "ppt",
        "powerpoint",
        "office",
        "shape",
        "connector",
        "canvas",
        "svg",
        "react",
        "component",
        "css",
        "html",
        "pixel",
        "emu",
        "color",
        "fill",
        "stroke",
        "font",
        "width",
        "height",
        "position",
        "layout",
        "handle",
    ];
    for word in &words {
        assert!(!banned.iter().any(|b| word.contains(b)), "{word}");
        assert!(
            !["x", "y", "w", "h", "px", "pt", "left", "top"].contains(&word.as_str()),
            "{word}"
        );
    }
    let text = json_schema().to_string().to_lowercase();
    for word in [
        "スライド",
        "パワーポイント",
        "画面",
        "座標",
        "powerpoint",
        "pptx",
    ] {
        assert!(!text.contains(word), "{word}");
    }
}
