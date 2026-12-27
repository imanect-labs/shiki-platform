//! 検査: 断るものと、誤りの場所・直し方。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;

use common::{edge, example, node, parse, paths};
use diagram::{limits, IssueKind};
use proptest::prelude::*;
use serde_json::{json, Value};

#[test]
fn a_valid_diagram_passes_unchanged() {
    let checked = parse(&example()).unwrap();
    assert_eq!(serde_json::to_value(checked.diagram()).unwrap(), example());
}

#[test]
fn coordinates_sizes_and_colors_are_rejected_everywhere() {
    for at in [
        "",
        "/groups/0",
        "/nodes/0",
        "/nodes/0/attributes/0",
        "/nodes/0/evidence/0",
        "/edges/0",
        "/edges/0/evidence/0",
        "/alias_candidates/0",
    ] {
        for key in ["x", "y", "width", "color"] {
            let mut v = example();
            v.pointer_mut(at).unwrap()[key] = json!(1);
            let prefix = at.trim_start_matches('/');
            let expected = [prefix, key]
                .iter()
                .filter(|s| !s.is_empty())
                .flat_map(|s| s.split('/'))
                .fold(String::new(), |path, part| match part.parse::<usize>() {
                    Ok(i) => format!("{path}[{i}]"),
                    Err(_) if path.is_empty() => part.to_owned(),
                    Err(_) => format!("{path}.{part}"),
                });
            assert_eq!(paths(&v), vec![expected]);
        }
    }
}

#[test]
fn all_meaning_errors_are_returned_at_once_with_their_places() {
    let mut v = example();
    v["groups"][0]["name"] = json!(" \u{200B}\n");
    v["nodes"][1]["id"] = json!("n1");
    v["nodes"][2]["name"] = json!("");
    v["nodes"][0]["group"] = json!("g9");
    v["nodes"][0]["attributes"][0]["label"] = json!("");
    v["edges"] = json!([edge("e1"), edge("e1")]);
    v["edges"][0]["sentence"] = json!("阿部が森に貸した");
    v["edges"][1]["to"] = json!("n9");
    v["alias_candidates"] =
        json!([{ "first": "n1", "second": "n1" }, { "first": "n1", "second": "n8" }]);

    let issues = parse(&v).unwrap_err();
    let lines: Vec<String> = issues.issues.iter().map(ToString::to_string).collect();
    let expected = [
        "nodes[1].id（ID「n1」）: 箱の ID 「n1」が nodes[0] と重なっている。直し方: 別の ID にする（指している側も確かめる）",
        "groups[0].name（ID「g1」）: 枠の名前が空。直し方: 見える文字で書く",
        "nodes[0].attributes[0].label（ID「n1」）: 属性の項目名が空。直し方: 見える文字で書く",
        "nodes[0].group（ID「n1」）: 枠「g9」が無い。直し方: groups にある ID を書くか、その枠を groups に足す",
        "nodes[2].name（ID「n3」）: 箱の名前が空。直し方: 見える文字で書く",
        "edges[1].id（ID「e1」）: 線の ID 「e1」が edges[0] と重なっている。直し方: 別の ID にする（指している側も確かめる）",
        // n2 は n1 に変えたので、線の終点も無くなる。
        "edges[0].to（ID「e1」）: 箱「n2」が無い。直し方: nodes にある ID を書くか、その箱を nodes に足す",
        "edges[0].sentence（ID「e1」）: 線を表す 1 文「阿部が森に貸した」に、始点と終点の名前を入れられない。直し方: {from} と {to} をこの順に 1 回ずつ書き、どういう関係かの言葉を足す（箱の名前は書かない）",
        "edges[1].to（ID「e1」）: 箱「n9」が無い。直し方: nodes にある ID を書くか、その箱を nodes に足す",
        "alias_candidates[0]: 同じ箱「n1」どうしの組になっている。直し方: 別の箱の ID にするか、この組を消す",
        "alias_candidates[1].second: 箱「n8」が無い。直し方: nodes にある ID を書くか、その箱を nodes に足す",
    ];
    assert_eq!(lines, expected);
    assert_eq!(issues.to_string(), expected.join("\n"));
}

#[test]
fn all_form_errors_are_returned_at_once_with_their_places() {
    let mut v = example();
    v["edges"][0]["direction"] = json!("up");
    v["nodes"][0]["group"] = json!(3);
    v["nodes"][1].as_object_mut().unwrap().remove("group");
    v["nodes"][2].as_object_mut().unwrap().remove("evidence");
    v["edges"][0].as_object_mut().unwrap().remove("to");
    v["edges"][0]["evidence"] = json!({});
    v["groups"] = json!([null]);

    let lines: Vec<String> = parse(&v)
        .unwrap_err()
        .issues
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        lines,
        [
            "groups[0]: 値がnullになっている。直し方: オブジェクトを書く",
            "nodes[0].group（ID「n1」）: 値が数値になっている。直し方: 文字列かnullを書く",
            "nodes[1].group（ID「n2」）: 項目が無い。直し方: 項目を足す（無ければ null を書く）",
            "nodes[2].evidence（ID「n3」）: 項目が無い。直し方: 項目を足す（無ければ空の配列 [] を書く）",
            "edges[0].to（ID「e1」）: 項目が無い。直し方: 項目を足す",
            "edges[0].direction（ID「e1」）: 「up」という値は無い。直し方: 次のどれかにする: one_way・two_way・undirected",
            "edges[0].evidence（ID「e1」）: 値がオブジェクトになっている。直し方: 配列を書く",
        ]
    );
}

#[test]
fn unreadable_json_says_where_it_broke() {
    let text = example().to_string();
    let cut = diagram::parse(&text[..200.min(text.len())].chars().collect::<String>());
    assert!(cut.unwrap_err().issues[0].fix.contains("途中で切れている"));

    let fenced = diagram::parse("```json\n{}\n```").unwrap_err();
    assert!(fenced.issues[0].problem.contains("1 行 1 文字目"));

    // 位置はバイトではなく文字で数える。
    let japanese = diagram::parse("{\n\"あいう\": x}").unwrap_err();
    assert!(
        japanese.issues[0].problem.contains("2 行 8 文字目"),
        "{}",
        japanese
    );
}

/// 重複した項目は、後の値を黙って採らず、ほかの形の誤りと一緒に場所つきで返す。
#[test]
fn duplicate_fields_are_listed_with_the_other_form_errors() {
    let mut v = example();
    v["edges"][0]["direction"] = json!("up");
    let text = v
        .to_string()
        .replacen("\"id\":\"g1\"", "\"id\":\"g0\",\"id\":\"g1\"", 1)
        .replacen("\"id\":\"n1\"", "\"id\":\"n0\",\"id\":\"n1\"", 1);
    let issues = diagram::parse(&text).unwrap_err();
    let mut at: Vec<&str> = issues.issues.iter().map(|i| i.path.as_str()).collect();
    at.sort_unstable();
    assert_eq!(at, ["edges[0].direction", "groups[0].id", "nodes[0].id"]);
    assert_eq!(
        issues.counts,
        BTreeMap::from([(IssueKind::DuplicateField, 2), (IssueKind::UnknownValue, 1)])
    );
}

/// 重複した項目は、後の値に隠れる先の値とその中の誤りも挙げる。使えない項目の重複は 1 件にまとめる。
#[test]
fn values_hidden_by_a_duplicate_are_checked_too() {
    let text = r#"{
        "groups": [], "edges": [], "alias_candidates": [], "x": 1, "x": 2,
        "nodes": [{
            "id": null, "id": "n1", "kind": null, "name": "甲", "group": null,
            "attributes": [{}], "attributes": [], "evidence": []
        }]
    }"#;
    let issues = diagram::parse(text).unwrap_err();
    let found: Vec<(IssueKind, &str)> = issues
        .issues
        .iter()
        .map(|i| (i.kind, i.path.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (IssueKind::WrongType, "nodes[0].id"),
            (IssueKind::DuplicateField, "nodes[0].id"),
            (IssueKind::MissingField, "nodes[0].attributes[0].label"),
            (IssueKind::MissingField, "nodes[0].attributes[0].value"),
            (IssueKind::DuplicateField, "nodes[0].attributes"),
            (IssueKind::UnknownField, "x"),
        ]
    );
    assert!(issues.issues[0].id.as_deref() == Some("n1") && issues.omitted == 0);
}

/// 項目名の中の区切り文字を、道筋の区切りと取り違えない。
#[test]
fn unknown_field_names_are_quoted_when_they_look_like_a_path() {
    let mut v = example();
    v["nodes"][0].as_object_mut().unwrap().remove("name");
    v["nodes[0].name"] = json!("阿部");
    v["a\"b"] = json!(1);
    assert_eq!(
        paths(&v),
        ["nodes[0].name", r#"["a\"b"]"#, r#"["nodes[0].name"]"#]
    );
}

/// 文字数は整える前の値で数える（スキーマの `maxLength` を超える入力は、整えて収まっても断る）。
#[test]
fn length_is_counted_before_cleaning() {
    for (at, path, max) in [
        ("/groups/0/name", "groups[0].name", limits::MAX_NAME_CHARS),
        ("/nodes/0/name", "nodes[0].name", limits::MAX_NAME_CHARS),
        (
            "/nodes/0/attributes/0/label",
            "nodes[0].attributes[0].label",
            limits::MAX_ATTRIBUTE_LABEL_CHARS,
        ),
        (
            "/nodes/0/attributes/0/value",
            "nodes[0].attributes[0].value",
            limits::MAX_ATTRIBUTE_VALUE_CHARS,
        ),
        (
            "/edges/0/text",
            "edges[0].text",
            limits::MAX_EDGE_TEXT_CHARS,
        ),
    ] {
        for extra in [" ", "\u{200B}", "\n"] {
            let mut v = example();
            *v.pointer_mut(at).unwrap() = json!(format!("{}{extra}", "あ".repeat(max)));
            assert_eq!(paths(&v), vec![path], "{extra:?}");
        }
    }
}

#[test]
fn every_limit_accepts_the_maximum_and_rejects_one_more() {
    let long = |n: usize| json!("あ".repeat(n));
    let evidence = json!({ "source_id": "memo", "excerpt": "森" });
    type Case = (&'static str, usize, Box<dyn Fn(&mut Value, usize)>);
    let list = |at: &'static str, item: Box<dyn Fn(usize) -> Value>| {
        Box::new(move |v: &mut Value, n: usize| {
            *v.pointer_mut(at).unwrap() = (0..n).map(&item).collect();
        }) as Box<dyn Fn(&mut Value, usize)>
    };
    let text = |at: &'static str| {
        Box::new(move |v: &mut Value, n: usize| *v.pointer_mut(at).unwrap() = long(n))
            as Box<dyn Fn(&mut Value, usize)>
    };
    let (e1, e2) = (evidence.clone(), evidence);
    let cases: Vec<Case> = vec![
        (
            "nodes[0].kind",
            limits::MAX_KIND_CHARS,
            text("/nodes/0/kind"),
        ),
        (
            "edges[0].sentence",
            limits::MAX_SENTENCE_CHARS,
            Box::new(|v, n| {
                v["edges"][0]["sentence"] = json!(format!("{{from}}{{to}}{}", "あ".repeat(n - 10)));
            }),
        ),
        (
            "nodes",
            limits::MAX_NODES,
            list("/nodes", Box::new(|i| node(&format!("n{}", i + 1), "甲"))),
        ),
        (
            "edges",
            limits::MAX_EDGES,
            list("/edges", Box::new(|i| edge(&format!("e{i}")))),
        ),
        (
            "groups",
            limits::MAX_GROUPS,
            list(
                "/groups",
                Box::new(|i| json!({ "id": format!("g{}", i + 1), "name": "枠" })),
            ),
        ),
        (
            "alias_candidates",
            limits::MAX_ALIAS_CANDIDATES,
            list(
                "/alias_candidates",
                Box::new(|_| json!({ "first": "n1", "second": "n2" })),
            ),
        ),
        (
            "nodes[0].attributes",
            limits::MAX_ATTRIBUTES,
            list(
                "/nodes/0/attributes",
                Box::new(|_| json!({ "label": "役", "value": "" })),
            ),
        ),
        (
            "nodes[0].evidence",
            limits::MAX_EVIDENCE,
            list("/nodes/0/evidence", Box::new(move |_| e1.clone())),
        ),
        (
            "edges[0].evidence",
            limits::MAX_EVIDENCE,
            list("/edges/0/evidence", Box::new(move |_| e2.clone())),
        ),
        (
            "edges[0].id",
            limits::MAX_ID_CHARS,
            Box::new(|v, n| v["edges"][0]["id"] = json!("e".repeat(n))),
        ),
        (
            "groups[0].name",
            limits::MAX_NAME_CHARS,
            text("/groups/0/name"),
        ),
        (
            "nodes[0].name",
            limits::MAX_NAME_CHARS,
            text("/nodes/0/name"),
        ),
        (
            "nodes[0].attributes[0].label",
            limits::MAX_ATTRIBUTE_LABEL_CHARS,
            text("/nodes/0/attributes/0/label"),
        ),
        (
            "nodes[0].attributes[0].value",
            limits::MAX_ATTRIBUTE_VALUE_CHARS,
            text("/nodes/0/attributes/0/value"),
        ),
        (
            "edges[0].text",
            limits::MAX_EDGE_TEXT_CHARS,
            text("/edges/0/text"),
        ),
        (
            "nodes[0].evidence[0].source_id",
            limits::MAX_SOURCE_ID_CHARS,
            text("/nodes/0/evidence/0/source_id"),
        ),
        (
            "edges[0].evidence[0].excerpt",
            limits::MAX_EXCERPT_CHARS,
            text("/edges/0/evidence/0/excerpt"),
        ),
    ];
    for (path, max, set) in cases {
        let mut v = example();
        set(&mut v, max);
        assert!(parse(&v).is_ok(), "{path} の上限ちょうど");
        set(&mut v, max + 1);
        assert_eq!(paths(&v), vec![path]);
    }
}

/// 上限を全部使い切った図が大きさの検査で落ちず、それを超える入力は読む前に断る。
#[test]
fn input_size_limit_fits_the_largest_diagram() {
    let long = |n: usize| "\u{20BB7}".repeat(n); // UTF-8 で 4 バイトの漢字
    let id =
        |prefix: &str, i: usize| format!("{prefix}{i:03}{}", "a".repeat(limits::MAX_ID_CHARS - 4));
    let evidence = vec![
        json!({ "source_id": long(limits::MAX_SOURCE_ID_CHARS), "excerpt": long(limits::MAX_EXCERPT_CHARS) });
        limits::MAX_EVIDENCE
    ];
    let attributes = vec![
        json!({ "label": long(limits::MAX_ATTRIBUTE_LABEL_CHARS), "value": long(limits::MAX_ATTRIBUTE_VALUE_CHARS) });
        limits::MAX_ATTRIBUTES
    ];
    let name = long(limits::MAX_NAME_CHARS);
    let sentence = format!("{{from}}{{to}}{}", long(limits::MAX_SENTENCE_CHARS - 10));
    let mut v = json!({
        "groups": (0..limits::MAX_GROUPS).map(|i| json!({ "id": id("g", i), "name": name })).collect::<Vec<_>>(),
        "nodes": (0..limits::MAX_NODES).map(|i| json!({
            "id": id("n", i), "kind": long(limits::MAX_KIND_CHARS), "name": name, "group": id("g", 0),
            "attributes": attributes, "evidence": evidence,
        })).collect::<Vec<_>>(),
        "edges": (0..limits::MAX_EDGES).map(|i| json!({
            "id": id("e", i), "sentence": sentence, "from": id("n", 0), "to": id("n", 1),
            "direction": "one_way", "text": long(limits::MAX_EDGE_TEXT_CHARS), "evidence": evidence,
        })).collect::<Vec<_>>(),
        "alias_candidates": vec![json!({ "first": id("n", 0), "second": id("n", 1) }); limits::MAX_ALIAS_CANDIDATES],
    });
    let text = v.to_string();
    assert!(text.len() <= limits::MAX_INPUT_BYTES, "{}", text.len());
    assert!(diagram::parse(&text).is_ok());

    v["nodes"][0]["name"] = json!("a".repeat(limits::MAX_INPUT_BYTES));
    let issues = parse(&v).unwrap_err().issues;
    assert_eq!(issues.len(), 1);
    assert!(issues[0].problem.contains("バイトある"));
}

#[test]
fn issue_count_is_capped_and_the_rest_is_counted() {
    let mut v = example();
    v["edges"] = (0..100).map(|i| edge(&format!("e{i}"))).collect();
    for e in v["edges"].as_array_mut().unwrap() {
        e["to"] = json!("n9");
    }
    let issues = parse(&v).unwrap_err();
    assert_eq!(issues.issues.len(), limits::MAX_ISSUES);
    assert_eq!(issues.omitted, 100 - limits::MAX_ISSUES);
    assert!(issues.to_string().ends_with("\nほかに 50 件"));
    assert_eq!(
        issues.counts,
        BTreeMap::from([(IssueKind::UnknownReference, 100)])
    );
}

#[test]
fn ids_with_hidden_or_control_characters_are_rejected() {
    for id in ["e\n1", " e1", "e1\u{202E}", "e1\u{200D}", "線1", ""] {
        let mut v = example();
        v["edges"][0]["id"] = json!(id);
        assert_eq!(paths(&v), vec!["edges[0].id"], "{id:?}");
    }
}

/// 直し方に従うと同じ物を二重に足してしまう文にしない。
#[test]
fn almost_right_references_and_values_say_what_is_different() {
    let mut v = example();
    v["edges"][0]["to"] = json!("n2\u{200B}");
    let problem = parse(&v).unwrap_err().issues.remove(0).problem;
    assert!(problem.contains("使えない文字"), "{problem}");
    let mut v = example();
    v["edges"][0]["direction"] = json!("one_way ");
    let problem = parse(&v).unwrap_err().issues.remove(0).problem;
    assert!(problem.contains("余分な空白"), "{problem}");
}

/// serde の derive は読めてしまうが、スキーマに無い書き方。
#[test]
fn spellings_outside_the_schema_are_rejected_even_if_serde_reads_them() {
    assert_eq!(paths(&json!([[], [], [], []])), vec!["（全体）"]);
    let mut v = example();
    v["groups"][0] = json!(["g1", "枠"]);
    v["nodes"][0]["evidence"][0] = json!(["memo", "x"]);
    v["edges"][0]["direction"] = json!({ "one_way": null });
    assert!(serde_json::from_value::<diagram::Diagram>(v.clone()).is_ok());
    assert_eq!(
        paths(&v),
        vec!["groups[0]", "nodes[0].evidence[0]", "edges[0].direction"]
    );
}

/// 線の文は空でもよく、向きと文の組み合わせも縛らない。始点と終点が同じ線も許す。
#[test]
fn a_line_is_free_in_text_direction_and_ends() {
    for direction in ["one_way", "two_way", "undirected"] {
        for (to, text) in [("n2", ""), ("n2", "何でも書ける"), ("n1", "やり直し")] {
            let mut v = example();
            v["edges"][0]["direction"] = json!(direction);
            v["edges"][0]["to"] = json!(to);
            v["edges"][0]["text"] = json!(text);
            assert!(parse(&v).is_ok(), "{direction} {to} {text}");
        }
    }
}

/// 箱の種類は自由な文で、無くてもよい。
#[test]
fn a_box_kind_is_any_text_or_nothing() {
    for (written, kept) in [
        (json!("判断\nの箱"), json!("判断 の箱")),
        (json!(null), json!(null)),
        (json!(" "), json!(null)),
    ] {
        let mut v = example();
        v["nodes"][0]["kind"] = written;
        let d = parse(&v).unwrap();
        assert_eq!(json!(d.diagram().nodes[0].kind), kept);
    }
}

#[test]
fn an_unknown_id_field_is_not_taken_for_the_item() {
    let mut v = example();
    v["nodes"][0]["evidence"][0]["id"] = json!("ev9");
    let issues = parse(&v).unwrap_err().issues;
    assert_eq!(issues[0].path, "nodes[0].evidence[0].id");
    assert_eq!(issues[0].id.as_deref(), Some("n1"));
}

#[test]
fn names_and_texts_are_cleaned_before_the_check() {
    let mut v = example();
    v["nodes"][0]["name"] = json!("\u{202E}阿\r\n部\u{0}");
    v["edges"][0]["text"] = json!("開業\n資金");
    let checked = parse(&v).unwrap();
    assert_eq!(checked.diagram().nodes[0].name, "阿 部");
    assert_eq!(checked.diagram().edges[0].text, "開業 資金");
}

/// 値の木の中の場所を全部挙げる。
fn pointers(v: &Value, at: String, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => m.iter().for_each(|(k, c)| {
            let k = k.replace('~', "~0").replace('/', "~1");
            pointers(c, format!("{at}/{k}"), out);
        }),
        Value::Array(xs) => xs
            .iter()
            .enumerate()
            .for_each(|(i, c)| pointers(c, format!("{at}/{i}"), out)),
        _ => {}
    }
    out.push(at);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// 正しい図のどこかを壊しても、型として読めるかどうかと、誤りの集め方が食い違わない。
    /// どの誤りも 1 行で、崩れた文字列を持ち込めない。
    #[test]
    fn broken_input_never_escapes_and_messages_stay_on_one_line(
        breaks in proptest::collection::vec((any::<proptest::sample::Index>(), 0..7usize, any::<String>()), 1..4),
    ) {
        let mut v = example();
        for (pick, how, s) in breaks {
            let mut all = Vec::new();
            pointers(&v, String::new(), &mut all);
            let target = v.pointer_mut(pick.get(&all)).unwrap();
            match (how, target) {
                (0, Value::Object(m)) => { m.insert(s, json!(1)); }
                (1, Value::Object(m)) => { let k = m.keys().next().cloned(); if let Some(k) = k { m.remove(&k); } }
                (2, t) => *t = Value::Null,
                (3, t) => *t = json!([]),
                (4, t) => *t = json!(1.5),
                (5, t) => *t = json!(format!("{s}\n\u{202E}」")),
                (_, t) => *t = json!(s),
            }
        }
        let readable = serde_json::from_value::<diagram::Diagram>(v.clone()).is_ok();
        match parse(&v) {
            Ok(_) => prop_assert!(readable),
            Err(issues) => {
                prop_assert!(!issues.issues.is_empty());
                for issue in &issues.issues {
                    // 形の誤りは全部、スキーマとの見比べで場所が付く（全体への 1 件に落ちない）。
                    prop_assert!(!issue.problem.contains("JSON を読めない"), "{}", issue);
                    let line = issue.to_string();
                    prop_assert!(!line.chars().any(|c| c.is_control() || c == '\u{202E}'), "{:?}", line);
                }
            }
        }
    }
}
