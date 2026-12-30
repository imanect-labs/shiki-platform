//! どんな図にも使えることを、題材の違う架空の図で確かめる（組織図・業務の流れ図・システム構成図・人物の相関図）。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;

use common::parse;
use diagram::{AliasRule, Direction};
use serde_json::{json, Value};

/// 箱: （ID, 種類, 名前, 枠）。
fn nodes(rows: &[(&str, &str, &str, Option<&str>)]) -> Value {
    rows.iter()
        .map(|(id, kind, name, group)| {
            json!({
                "id": id, "kind": kind, "name": name, "group": group,
                "attributes": [], "evidence": []
            })
        })
        .collect()
}

/// 線: （始点, 終点, 向き, 線の文, 1 文の形, 抜き書き）。
type EdgeRow<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, &'a str);

fn edges(rows: &[EdgeRow<'_>]) -> Value {
    rows.iter()
        .enumerate()
        .map(|(i, (from, to, direction, text, sentence, excerpt))| {
            json!({
                "id": format!("e{}", i + 1), "from": from, "to": to, "direction": direction,
                "text": text, "sentence": sentence,
                "evidence": [{ "source_id": "doc", "excerpt": excerpt }]
            })
        })
        .collect()
}

fn groups(rows: &[(&str, &str)]) -> Value {
    rows.iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect()
}

/// 検査を通り、1 文が期待どおりで、どの線の根拠も原文に見つかる。
fn check(groups: &Value, nodes: &Value, edges: &Value, source: &str, sentences: &[&str]) {
    let v = json!({
        "groups": groups, "nodes": nodes, "edges": edges, "alias_candidates": []
    });
    let d = parse(&v).unwrap_or_else(|issues| panic!("{issues}"));
    let got: Vec<String> = d.sentences().into_iter().map(|s| s.text).collect();
    assert_eq!(got, sentences);
    let report = d.verify_evidence(&BTreeMap::from([("doc", source)]));
    for e in &report.edges {
        assert!(e.has_located_excerpt(), "{}", e.id);
    }
    assert!(d.alias_candidates(AliasRule::ProposedOnly).is_empty());
}

#[test]
fn organization_chart() {
    check(
        &groups(&[("g1", "製造部"), ("g2", "営業部")]),
        &nodes(&[
            ("n1", "役員", "社長", None),
            ("n2", "部署", "製造部長", Some("g1")),
            ("n3", "部署", "組立課", Some("g1")),
            ("n4", "部署", "営業部長", Some("g2")),
        ]),
        &edges(&[
            ("n1", "n2", "one_way", "", "{from}の下に{to}がいる", "社長の下に製造部長と営業部長を置く"),
            ("n1", "n4", "one_way", "", "{from}の下に{to}がいる", "社長の下に製造部長と営業部長を置く"),
            ("n2", "n3", "one_way", "兼任", "{from}が{to}を率いる", "製造部長は組立課の長を兼ねる"),
            ("n2", "n4", "undirected", "週 1 回の会議", "{from}と{to}は毎週会議をする", "両部長は毎週会議を開く"),
        ]),
        "社長の下に製造部長と営業部長を置く。製造部長は組立課の長を兼ねる。両部長は毎週会議を開く。",
        &[
            "「社長」の下に「製造部長」がいる",
            "「社長」の下に「営業部長」がいる",
            "「製造部長」が「組立課」を率いる",
            "「製造部長」と「営業部長」は毎週会議をする",
        ],
    );
}

/// 分かれ道・戻り・同じ作業の繰り返しがある。
#[test]
fn business_flow() {
    let boxes = nodes(&[
        ("n1", "作業", "申請", Some("g1")),
        ("n2", "作業", "申請内容の確認", Some("g2")),
        ("n3", "判断", "不備があるか", Some("g2")),
        ("n4", "作業", "支払い", Some("g2")),
    ]);
    check(
        &groups(&[("g1", "申請する人"), ("g2", "経理")]),
        &boxes,
        &edges(&[
            ("n1", "n2", "one_way", "", "{from}の次に{to}を行う", "申請を受けたら内容を確認する"),
            ("n2", "n2", "one_way", "毎朝", "{from}を終えても{to}を毎朝くり返す", "確認は毎朝くり返す"),
            ("n2", "n3", "one_way", "", "{from}の結果から{to}を決める", "不備の有無を決める"),
            ("n3", "n1", "one_way", "はい", "{from}が「はい」なら{to}に戻る", "不備があれば申請に戻す"),
            ("n3", "n4", "one_way", "いいえ", "{from}が「いいえ」なら{to}に進む", "無ければ支払う"),
        ]),
        "申請を受けたら内容を確認する。確認は毎朝くり返す。不備の有無を決める。不備があれば申請に戻す。無ければ支払う。",
        &[
            "「申請」の次に「申請内容の確認」を行う",
            "「申請内容の確認」を終えても「申請内容の確認」を毎朝くり返す",
            "「申請内容の確認」の結果から「不備があるか」を決める",
            "「不備があるか」が『はい』なら「申請」に戻る",
            "「不備があるか」が『いいえ』なら「支払い」に進む",
        ],
    );
    // 名前の先頭で候補を出す規則は、選ばなければ「申請」と「申請内容の確認」を別名の候補にしない。
    let v = json!({ "groups": groups(&[("g1", "a"), ("g2", "b")]), "nodes": boxes, "edges": [], "alias_candidates": [] });
    let d = parse(&v).unwrap();
    assert_eq!(d.alias_candidates(AliasRule::ProposedOnly).len(), 0);
    assert_eq!(d.alias_candidates(AliasRule::NamePrefix).len(), 1);
}

#[test]
fn system_configuration() {
    let lines = edges(&[
        (
            "n1",
            "n2",
            "one_way",
            "HTTPS",
            "{from}が{to}に要求を送る",
            "端末は受付サーバーに HTTPS でつなぐ",
        ),
        (
            "n2",
            "n3",
            "two_way",
            "読み書き",
            "{from}と{to}は互いにデータをやり取りする",
            "受付サーバーは台帳データベースを読み書きする",
        ),
        (
            "n3",
            "n4",
            "one_way",
            "毎晩 1 回",
            "{from}の控えを{to}に送る",
            "控えは毎晩 1 回、保管庫に送る",
        ),
    ]);
    let read: Vec<diagram::Edge> = serde_json::from_value(lines.clone()).unwrap();
    assert_eq!(read[1].direction, Direction::TwoWay);
    check(
        &groups(&[("g1", "社内の網"), ("g2", "外の網")]),
        &nodes(&[
            ("n1", "端末", "利用者の端末", Some("g2")),
            ("n2", "サーバー", "受付サーバー", Some("g1")),
            ("n3", "データベース", "台帳データベース", Some("g1")),
            ("n4", "保管先", "保管庫", None),
        ]),
        &lines,
        "端末は受付サーバーに HTTPS でつなぐ。受付サーバーは台帳データベースを読み書きする。控えは毎晩 1 回、保管庫に送る。",
        &[
            "「利用者の端末」が「受付サーバー」に要求を送る",
            "「受付サーバー」と「台帳データベース」は互いにデータをやり取りする",
            "「台帳データベース」の控えを「保管庫」に送る",
        ],
    );
}

#[test]
fn people_and_their_relations() {
    check(
        &groups(&[]),
        &nodes(&[
            ("n1", "人", "阿部", None),
            ("n2", "人", "森", None),
            ("n3", "店", "森商店", None),
        ]),
        &edges(&[
            (
                "n1",
                "n2",
                "one_way",
                "開業資金",
                "{from}が{to}に開業資金を貸した",
                "阿部は森に開業資金を貸した",
            ),
            (
                "n1",
                "n2",
                "undirected",
                "同級生",
                "{from}と{to}は同級生",
                "二人は同級生である",
            ),
            (
                "n2",
                "n3",
                "one_way",
                "",
                "{from}が{to}を開いた",
                "森は森商店を開いた",
            ),
        ]),
        "阿部は森に開業資金を貸した。二人は同級生である。森は森商店を開いた。",
        &[
            "「阿部」が「森」に開業資金を貸した",
            "「阿部」と「森」は同級生",
            "「森」が「森商店」を開いた",
        ],
    );
}
