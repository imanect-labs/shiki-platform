//! 入力の検証（型・選択肢・状態の進め方・進められる人）の単体テスト。

use super::*;
use serde_json::json;

fn cols(v: serde_json::Value) -> Vec<ColumnSpec> {
    serde_json::from_value(v).unwrap()
}

/// Issue の例（見積照会台帳）の列。
fn inquiry_columns() -> Vec<ColumnSpec> {
    cols(json!([
        { "name": "照会番号", "key": "inquiry_no", "type": "text", "required": true, "unique": true },
        { "name": "取引先", "type": "text", "required": true },
        { "name": "品番", "type": "text" },
        { "name": "数量", "type": "number" },
        { "name": "状態", "key": "status", "type": "select", "options": ["確認待ち", "回答可", "差し戻し"] },
        { "name": "担当者", "type": "user" }
    ]))
}

#[test]
fn builds_columns_with_display_names_and_generated_keys() {
    let f = build_columns(&inquiry_columns(), &[]).unwrap();
    let keys: Vec<&str> = f.iter().map(|f| f.key.as_str()).collect();
    // 省略した参照名は field_<n> で埋める（利用者に内部のキーを打たせない）。
    assert_eq!(
        keys,
        [
            "inquiry_no",
            "field_1",
            "field_2",
            "field_3",
            "status",
            "field_4"
        ]
    );
    assert_eq!(f[1].display_name, "取引先");
    assert!(f[0].required && f[0].unique);
    assert_eq!(f[3].field_type, FieldType::Number);
    assert_eq!(f[4].options, ["確認待ち", "回答可", "差し戻し"]);
    assert_eq!(f[5].field_type, FieldType::UserRef);
    // ワークフローの絞り込みに使えるよう索引を付け、文字の列は部分一致で探せるようにする。
    assert!(f.iter().all(|f| f.indexed));
    assert!(f[0].searchable && !f[3].searchable);
}

#[test]
fn generated_keys_skip_existing_and_explicit_keys() {
    let existing = vec![FieldDef::new("field_1", FieldType::Text)];
    let f = build_columns(
        &cols(json!([
            { "name": "A", "type": "text" },
            { "name": "B", "key": "field_2", "type": "text" }
        ])),
        &existing,
    )
    .unwrap();
    assert_eq!(f[0].key, "field_3");
    assert_eq!(f[1].key, "field_2");
}

#[test]
fn rejects_bad_types_options_and_duplicates() {
    // 未知の型は読む段階で断る。
    assert!(
        serde_json::from_value::<Vec<ColumnSpec>>(json!([{ "name": "x", "type": "json" }]))
            .is_err()
    );
    // 選択肢の無い選択の列。
    let e = build_columns(&cols(json!([{ "name": "区分", "type": "select" }])), &[]).unwrap_err();
    assert!(e.contains("選択肢"), "{e}");
    // 選択肢を持てない型に選択肢。
    let e = build_columns(
        &cols(json!([{ "name": "数量", "type": "number", "options": ["1"] }])),
        &[],
    )
    .unwrap_err();
    assert!(e.contains("選択肢は持てません"), "{e}");
    // 選択肢の重なり。
    let e = build_columns(
        &cols(json!([{ "name": "区分", "type": "select", "options": ["A", "A"] }])),
        &[],
    )
    .unwrap_err();
    assert!(e.contains("重なって"), "{e}");
    // 表示名の重なり（既存の列とも）。
    let existing = {
        let mut f = FieldDef::new("title", FieldType::Text);
        f.display_name = "件名".into();
        vec![f]
    };
    let e = build_columns(
        &cols(json!([{ "name": "件名", "type": "text" }])),
        &existing,
    )
    .unwrap_err();
    assert!(e.contains("件名"), "{e}");
    // 参照名の形・重なり。
    assert!(build_columns(
        &cols(json!([{ "name": "a", "key": "Title", "type": "text" }])),
        &[]
    )
    .is_err());
    assert!(build_columns(
        &cols(json!([{ "name": "a", "key": "title", "type": "text" }])),
        &existing
    )
    .is_err());
    // 空・多すぎ。
    assert!(build_columns(&[], &[]).is_err());
    let many: Vec<_> = (0..=MAX_COLUMNS)
        .map(|i| json!({ "name": format!("c{i}"), "type": "text" }))
        .collect();
    assert!(build_columns(&cols(json!(many)), &[]).is_err());
    // 作成者の列に必須は付けられない（自動で埋まる）。
    assert!(build_columns(
        &cols(json!([{ "name": "申請者", "type": "created_by", "required": true }])),
        &[]
    )
    .is_err());
    // 改行を含む表示名は断る（観測・承認カードの行を崩させない）。
    assert!(build_columns(&cols(json!([{ "name": "a\nb", "type": "text" }])), &[]).is_err());
}

#[test]
fn indexes_are_capped() {
    let many: Vec<_> = (0..MAX_INDEXED + 4)
        .map(|i| json!({ "name": format!("c{i}"), "type": "number" }))
        .collect();
    let f = build_columns(&cols(json!(many)), &[]).unwrap();
    assert_eq!(f.iter().filter(|f| f.indexed).count(), MAX_INDEXED);
}

fn status(v: serde_json::Value) -> StatusSpec {
    serde_json::from_value(v).unwrap()
}

fn sales() -> ResolvedRoles {
    ResolvedRoles::from([("営業部".to_string(), "sales".to_string())])
}

#[test]
fn builds_the_inquiry_flow_with_role_and_field_actors() {
    let fields = build_columns(&inquiry_columns(), &[]).unwrap();
    let st = status(json!({
        "field": "状態",
        "transitions": [
            { "from": "確認待ち", "to": "回答可", "who": [{ "role": "営業部" }] },
            { "from": "確認待ち", "to": "差し戻し", "who": [{ "role": "営業部" }, { "field": "担当者" }] },
            { "from": "差し戻し", "to": "確認待ち", "who": ["creator"] }
        ]
    }));
    assert_eq!(role_names(&st), ["営業部"]);
    let (key, body) = build_fsm(&st, &fields, &sales()).unwrap();
    assert_eq!(key, "status");
    // 状態を省略したら状態の列の選択肢の順（先頭が最初の状態）。
    assert_eq!(body.states, ["確認待ち", "回答可", "差し戻し"]);
    assert_eq!(
        body.transitions[0].actor,
        PolicyExpr::HasRole {
            role: "sales".into(),
            subtree: true
        }
    );
    assert_eq!(
        body.transitions[1].actor,
        PolicyExpr::Any(vec![
            PolicyExpr::HasRole {
                role: "sales".into(),
                subtree: true
            },
            PolicyExpr::FieldCmp {
                field: "field_4".into(),
                op: CmpOp::Eq,
                value: PolicyOperand::UserId
            },
        ])
    );
    assert_eq!(body.transitions[2].actor, PolicyExpr::IsOwner);
}

#[test]
fn role_field_actor_uses_the_viewers_roles() {
    let fields = build_columns(
        &cols(json!([
            { "name": "状態", "type": "select", "options": ["a", "b"] },
            { "name": "担当部署", "type": "role" }
        ])),
        &[],
    )
    .unwrap();
    let st = status(json!({
        "field": "field_1",
        "transitions": [{ "from": "a", "to": "b", "who": [{ "field": "担当部署" }, "editors"] }]
    }));
    let (_, body) = build_fsm(&st, &fields, &ResolvedRoles::new()).unwrap();
    assert_eq!(
        body.transitions[0].actor,
        PolicyExpr::Any(vec![
            PolicyExpr::FieldCmp {
                field: "field_2".into(),
                op: CmpOp::In,
                value: PolicyOperand::UserRoles { subtree: true }
            },
            PolicyExpr::Public,
        ])
    );
}

#[test]
fn rejects_invalid_flows() {
    let fields = build_columns(&inquiry_columns(), &[]).unwrap();
    let err = |v: serde_json::Value| build_fsm(&status(v), &fields, &sales()).unwrap_err();
    // 状態に無い遷移先。
    let e = err(
        json!({ "field": "状態", "transitions": [{ "from": "確認待ち", "to": "完了", "who": ["editors"] }] }),
    );
    assert!(e.contains("「完了」は状態にありません"), "{e}");
    // 同じ状態へ。
    let e = err(
        json!({ "field": "状態", "transitions": [{ "from": "回答可", "to": "回答可", "who": ["editors"] }] }),
    );
    assert!(e.contains("同じ状態"), "{e}");
    // 同じ組が 2 つ。
    let e = err(json!({ "field": "状態", "transitions": [
        { "from": "確認待ち", "to": "回答可", "who": ["editors"] },
        { "from": "確認待ち", "to": "回答可", "who": ["creator"] }
    ] }));
    assert!(e.contains("2 つあります"), "{e}");
    // 進め方が無い・進められる人が空。
    assert!(err(json!({ "field": "状態", "transitions": [] })).contains("1 つ以上"));
    let e = err(
        json!({ "field": "状態", "transitions": [{ "from": "確認待ち", "to": "回答可", "who": [] }] }),
    );
    assert!(e.contains("who"), "{e}");
    // 状態の列が選択の列でない・無い。
    assert!(err(
        json!({ "field": "数量", "transitions": [{ "from": "a", "to": "b", "who": ["editors"] }] })
    )
    .contains("単一選択"));
    assert!(err(
        json!({ "field": "段階", "transitions": [{ "from": "a", "to": "b", "who": ["editors"] }] })
    )
    .contains("ありません"));
    // 引けなかった部署。
    let e = err(
        json!({ "field": "状態", "transitions": [{ "from": "確認待ち", "to": "回答可", "who": [{ "role": "人事部" }] }] }),
    );
    assert!(e.contains("人事部"), "{e}");
    // 進められる人の列がユーザー・部署の列でない。
    let e = err(
        json!({ "field": "状態", "transitions": [{ "from": "確認待ち", "to": "回答可", "who": [{ "field": "数量" }] }] }),
    );
    assert!(e.contains("ユーザーの列か部署の列"), "{e}");
    // 同じ名前の状態。
    let e = err(
        json!({ "field": "状態", "states": ["a", "a"], "transitions": [{ "from": "a", "to": "a", "who": ["editors"] }] }),
    );
    assert!(e.contains("同じ名前の状態"), "{e}");
    // 未知の進められる人は読む段階で断る。
    assert!(serde_json::from_value::<StatusSpec>(json!({
        "field": "状態", "transitions": [{ "from": "a", "to": "b", "who": ["admins"] }]
    }))
    .is_err());
}

#[test]
fn every_column_type_has_a_label_and_a_data_type() {
    for (t, label, ft) in [
        (ColumnType::Text, "文字", FieldType::Text),
        (ColumnType::Number, "数値", FieldType::Number),
        (ColumnType::Date, "日付", FieldType::Date),
        (ColumnType::Datetime, "日時", FieldType::DateTime),
        (ColumnType::Select, "単一選択", FieldType::Select),
        (ColumnType::MultiSelect, "複数選択", FieldType::MultiSelect),
        (ColumnType::User, "ユーザー", FieldType::UserRef),
        (ColumnType::Role, "部署", FieldType::RoleRef),
        (ColumnType::CreatedBy, "作成者", FieldType::CreatedBy),
    ] {
        assert_eq!(t.label(), label);
        assert_eq!(t.field_type(), ft);
    }
    // 別名（data の型名）でも受ける。
    let c: Vec<ColumnSpec> =
        cols(json!([{ "name": "a", "type": "user_ref" }, { "name": "b", "type": "role_ref" }]));
    assert_eq!(c[0].column_type, ColumnType::User);
    assert_eq!(c[1].column_type, ColumnType::Role);
}

#[test]
fn rejects_empty_long_and_too_many_values() {
    assert!(
        build_columns(&cols(json!([{ "name": "  ", "type": "text" }])), &[])
            .unwrap_err()
            .contains("空")
    );
    let long = "あ".repeat(101);
    assert!(
        build_columns(&cols(json!([{ "name": long, "type": "text" }])), &[])
            .unwrap_err()
            .contains("長すぎ")
    );
    let opts: Vec<String> = (0..=100).map(|i| format!("o{i}")).collect();
    assert!(build_columns(
        &cols(json!([{ "name": "区分", "type": "select", "options": opts }])),
        &[]
    )
    .unwrap_err()
    .contains("多すぎ"));

    let fields = build_columns(
        &cols(json!([
            { "name": "空の状態", "type": "select", "options": ["x"] },
            { "name": "状態", "type": "select", "options": ["a", "b"] }
        ])),
        &[],
    )
    .unwrap();
    let roles = ResolvedRoles::new();
    let states: Vec<String> = (0..=MAX_STATES).map(|i| format!("s{i}")).collect();
    let e = build_fsm(
        &status(json!({ "field": "状態", "states": states, "transitions": [{ "from": "s0", "to": "s1", "who": ["editors"] }] })),
        &fields,
        &roles,
    )
    .unwrap_err();
    assert!(e.contains("状態が多すぎ"), "{e}");
    let many: Vec<_> = (0..=MAX_TRANSITIONS)
        .map(|_| json!({ "from": "a", "to": "b", "who": ["editors"] }))
        .collect();
    let e = build_fsm(
        &status(json!({ "field": "状態", "transitions": many })),
        &fields,
        &roles,
    )
    .unwrap_err();
    assert!(e.contains("進め方が多すぎ"), "{e}");
    let e = build_fsm(
        &status(json!({ "field": "状態", "transitions": [{ "from": "a", "to": "b", "who": [{ "field": "承認者" }] }] })),
        &fields,
        &roles,
    )
    .unwrap_err();
    assert!(e.contains("承認者"), "{e}");
}

/// ある列の表示名が別の列の参照名と同じだと、名前で引いたときに別の列の人へ権限を付けうる。作るときに断り、
/// 既存の列で重なっていたら、名前で引くのを断る。
#[test]
fn column_names_that_collide_with_other_keys_are_refused() {
    let e = build_columns(
        &cols(json!([
            { "name": "担当", "key": "approver", "type": "user" },
            { "name": "approver", "key": "deputy", "type": "user" }
        ])),
        &[],
    )
    .unwrap_err();
    assert!(e.contains("別の列の参照名"), "{e}");
    // 自分の参照名と同じ表示名はよい。
    assert!(build_columns(
        &cols(json!([{ "name": "title", "key": "title", "type": "text" }])),
        &[]
    )
    .is_ok());

    // 既存のテーブルで重なっていたら、名前では決めない。
    let mut a = FieldDef::new("approver", FieldType::UserRef);
    a.display_name = "担当".into();
    let mut b = FieldDef::new("deputy", FieldType::UserRef);
    b.display_name = "approver".into();
    let mut st = FieldDef::new("status", FieldType::Select);
    st.options = vec!["a".into(), "b".into()];
    let fields = vec![a, b, st];
    let e = build_fsm(
        &status(json!({ "field": "status", "transitions": [{ "from": "a", "to": "b", "who": [{ "field": "approver" }] }] })),
        &fields,
        &ResolvedRoles::new(),
    )
    .unwrap_err();
    assert!(e.contains("複数"), "{e}");
    // 一つに決まる名前は引ける。
    assert_eq!(
        find_field(&fields, "担当").unwrap().unwrap().key,
        "approver"
    );
    assert_eq!(
        find_field(&fields, "deputy").unwrap().unwrap().key,
        "deputy"
    );
    assert!(find_field(&fields, "無い列").unwrap().is_none());
}
