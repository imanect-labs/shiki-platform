//! authorization model の構造の不変条件（ネットワーク不要）。
//!
//! 振る舞い（check / list_objects）は `model/authorization-model.fga.yaml` の `fga model test` が見る。
//! ただし check はタプルが書かれて初めて差が出るので、「付与できる subject 型が広がった」（editor が
//! `user:*` を受理する等）は振る舞いのテストでは見つからない。ここでは、モデルのコメントに書かれた
//! ポリシ決定のうち、付与できる型と書き換え規則の参照で表せるものを直接確かめる。
//!
//! 期待値を変えるのはポリシ決定の変更なので human のレビューを通す（CLAUDE.md）。

#![allow(clippy::expect_used, clippy::panic)]

use serde_json::Value;

fn model() -> Value {
    authz::model::default_model()
}

/// `(型, relation, 付与できる subject)` を全部並べる。subject は `user`・`user:*`・`role#member` の形。
fn assignables(model: &Value) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for def in model["type_definitions"]
        .as_array()
        .expect("type_definitions")
    {
        let ty = def["type"].as_str().expect("type");
        let Some(relations) = def["metadata"]["relations"].as_object() else {
            continue;
        };
        for (rel, meta) in relations {
            for d in meta["directly_related_user_types"]
                .as_array()
                .expect("directly_related_user_types")
            {
                let mut s = d["type"].as_str().expect("type").to_string();
                if let Some(r) = d.get("relation").and_then(Value::as_str) {
                    s = format!("{s}#{r}");
                }
                if d.get("wildcard").is_some() {
                    s.push_str(":*");
                }
                out.push((ty.to_string(), rel.clone(), s));
            }
        }
    }
    out
}

/// 指定の subject を受理している `型#relation` の一覧（並べ替え済み）。
fn accepting(model: &Value, subject: &str) -> Vec<String> {
    let mut v: Vec<String> = assignables(model)
        .into_iter()
        .filter(|(_, _, s)| s == subject)
        .map(|(t, r, _)| format!("{t}#{r}"))
        .collect();
    v.sort();
    v
}

/// 書き換え規則（rewrite）の中で参照している relation 名を集める（computedUserset と
/// tupleToUserset の両方。tupleset 側の relation も含む）。
fn referenced_relations(userset: &Value, out: &mut Vec<String>) {
    match userset {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "relation" {
                    if let Some(r) = v.as_str() {
                        out.push(r.to_string());
                    }
                }
                referenced_relations(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| referenced_relations(v, out)),
        _ => {}
    }
}

fn relation_def<'a>(model: &'a Value, ty: &str, rel: &str) -> &'a Value {
    model["type_definitions"]
        .as_array()
        .expect("type_definitions")
        .iter()
        .find(|d| d["type"] == ty)
        .and_then(|d| d["relations"].get(rel))
        .unwrap_or_else(|| panic!("{ty}#{rel} が無い"))
}

#[test]
fn public_wildcard_is_accepted_only_by_storage_viewer() {
    // #342 A-2: user:* は閲覧のみを構造的に予約したもの。editor や他の型へ広げると、跨ぎ公開を
    // 開いた日に跨ぎ書き込み（や他リソースの公開）へ昇格する。
    let m = model();
    let mut wildcards: Vec<String> = assignables(&m)
        .into_iter()
        .filter(|(_, _, s)| s.ends_with(":*"))
        .map(|(t, r, s)| format!("{t}#{r}@{s}"))
        .collect();
    wildcards.sort();
    assert_eq!(
        wildcards,
        ["file#viewer@user:*", "folder#viewer@user:*"],
        "ワイルドカードを受理する relation が変わった"
    );
}

#[test]
fn org_admin_and_auditor_never_reach_content() {
    // PIT-65・#634: admin / audit_viewer は閲覧権に連鎖させない。付与先としても、書き換え規則の
    // 参照（`admin from org` 等）としても、organization 型の外に現れないこと。
    let m = model();
    for subject in ["organization#admin", "organization#audit_viewer"] {
        assert!(
            accepting(&m, subject).is_empty(),
            "{subject} を受理する relation がある"
        );
    }
    for def in m["type_definitions"].as_array().expect("type_definitions") {
        if def["type"] == "organization" {
            continue;
        }
        let mut refs = Vec::new();
        referenced_relations(&def["relations"], &mut refs);
        for forbidden in ["admin", "audit_viewer"] {
            assert!(
                !refs.iter().any(|r| r == forbidden),
                "{} の書き換え規則が {forbidden} を参照している",
                def["type"]
            );
        }
    }
}

#[test]
fn owner_is_granted_only_to_individual_principals() {
    // owner は共有語彙に入れない（owner の横展開を防ぐ）。ロール・組織の userset や user:* は受理しない。
    let m = model();
    for (ty, rel, subject) in assignables(&m) {
        if rel == "owner" {
            assert!(
                !subject.contains('#') && !subject.ends_with(":*"),
                "{ty}#owner が {subject} を受理している"
            );
        }
    }
}

#[test]
fn owner_is_not_inherited_from_parent() {
    // owner は直接付与だけ（親フォルダの owner が配下の owner になると、所有者だけの操作が広がる）。
    let m = model();
    for ty in ["folder", "file"] {
        let mut refs = Vec::new();
        referenced_relations(relation_def(&m, ty, "owner"), &mut refs);
        assert!(
            refs.is_empty(),
            "{ty}#owner が他の relation を参照している: {refs:?}"
        );
    }
}

#[test]
fn org_member_userset_is_accepted_only_where_documented() {
    // 社内共有リンク（#342）と公式 skill のカタログ掲載（#387）だけ。artifact#editor には入れない。
    let m = model();
    assert_eq!(
        accepting(&m, "organization#member"),
        [
            "artifact#viewer",
            "file#editor",
            "file#viewer",
            "folder#editor",
            "folder#viewer"
        ]
    );
}

#[test]
fn miniapp_principal_is_bound_to_data_tables_and_secrets() {
    // Task 9.6: B2 自動化は所有テーブルとシークレットの利用だけに束縛する。
    let m = model();
    assert_eq!(
        accepting(&m, "miniapp"),
        [
            "data_table#editor",
            "data_table#owner",
            "data_table#viewer",
            "secret#can_use"
        ]
    );
}

#[test]
fn submitter_is_granted_only_to_users_and_roles() {
    // D-113: 追加だけの共有は人とロールにだけ付ける（ワークフロー・ミニアプリの主体へは委譲しない）。
    let m = model();
    let mut subjects: Vec<String> = assignables(&m)
        .into_iter()
        .filter(|(_, rel, _)| rel == "submitter")
        .map(|(ty, rel, s)| format!("{ty}#{rel}@{s}"))
        .collect();
    subjects.sort();
    assert_eq!(
        subjects,
        [
            "data_table#submitter@role#member",
            "data_table#submitter@user"
        ]
    );
}

#[test]
fn link_relations_accept_only_users() {
    // #366: redeem 由来の付与は per-user だけ（リンクの失効で明示共有を誤剥奪しないよう出自を分ける）。
    let m = model();
    for (ty, rel, subject) in assignables(&m) {
        if rel.ends_with("_via_link") {
            assert_eq!(subject, "user", "{ty}#{rel} が {subject} を受理している");
        }
    }
}
