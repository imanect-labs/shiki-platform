//! テスト用の架空の図。

#![allow(dead_code)] // 使う関数はテストのファイルごとに違う。

use diagram::{CheckedDiagram, Issues};
use serde_json::{json, Value};

/// 全部の型を 1 つ以上使った、検査を通る図。
pub(crate) fn example() -> Value {
    json!({
        "groups": [{ "id": "g1", "name": "北町の人たち" }],
        "nodes": [
            {
                "id": "n1", "kind": "person", "name": "阿部", "group": "g1",
                "attributes": [{ "label": "年齢", "value": "40代" }],
                "evidence": [{ "source_id": "memo", "excerpt": "阿部は開業資金を貸した" }]
            },
            node("n2", "森"),
            node("n3", "阿部涼"),
        ],
        "edges": [{
            "id": "e1", "kind": "lending", "from": "n1", "to": "n2", "direction": "one_way",
            "text": "開業資金",
            "evidence": [{ "source_id": "memo", "excerpt": "阿部は開業資金を貸した" }]
        }],
        "alias_candidates": [{ "first": "n1", "second": "n3" }]
    })
}

pub(crate) fn node(id: &str, name: &str) -> Value {
    json!({
        "id": id, "kind": "person", "name": name, "group": null, "attributes": [], "evidence": []
    })
}

pub(crate) fn edge(id: &str, kind: &str, direction: &str) -> Value {
    json!({
        "id": id, "kind": kind, "from": "n1", "to": "n2", "direction": direction, "text": "",
        "evidence": []
    })
}

pub(crate) fn parse(v: &Value) -> Result<CheckedDiagram, Issues> {
    diagram::parse(&v.to_string())
}

/// 誤りの場所の一覧。
pub(crate) fn paths(v: &Value) -> Vec<String> {
    let issues = parse(v).expect_err("誤りになるはず");
    assert_eq!(issues.omitted, 0);
    issues.issues.into_iter().map(|i| i.path).collect()
}
