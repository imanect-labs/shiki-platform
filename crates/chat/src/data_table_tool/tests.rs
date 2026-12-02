//! 観測の文言・入力の受け口の単体テスト（DB に触れない部分）。作成・承認・権限は `tests/data_table_tools_it.rs`。

use super::*;
use data::{FieldType, FsmTransition};

#[test]
fn status_options_default_to_the_states() {
    let mut cols: Vec<ColumnSpec> = serde_json::from_value(json!([
        { "name": "状態", "type": "select" },
        { "name": "区分", "type": "select", "options": ["A"] }
    ]))
    .unwrap();
    let st: StatusSpec = serde_json::from_value(json!({
        "field": "状態", "states": ["確認待ち", "回答可"],
        "transitions": [{ "from": "確認待ち", "to": "回答可", "who": ["editors"] }]
    }))
    .unwrap();
    fill_status_options(&mut cols, Some(&st));
    assert_eq!(cols[0].options, ["確認待ち", "回答可"]);
    assert_eq!(cols[1].options, ["A"]);
}

#[test]
fn stringified_status_and_columns_are_read_once() {
    let input: DataTableCreateInput = parse(
        json!({
            "name": "台帳",
            "columns": "[{\"name\":\"件名\",\"type\":\"text\"}]",
            "status": "{\"field\":\"x\",\"transitions\":[]}"
        }),
        "columns",
    )
    .unwrap();
    assert_eq!(input.columns.len(), 1);
    assert_eq!(input.status.unwrap().field, "x");
    // 未知のキーは断る（モデルが自己修正できるように）。
    assert!(parse::<DataTableCreateInput>(
        json!({ "name": "a", "columns": [], "rows": [] }),
        "columns"
    )
    .is_err());
}

fn table() -> TableInfo {
    let mut status = data::FieldDef::new("status", FieldType::Select);
    status.display_name = "状態".into();
    status.options = vec!["確認待ち".into(), "回答可".into()];
    let mut no = data::FieldDef::new("inquiry_no", FieldType::Text);
    no.display_name = "照会番号".into();
    no.required = true;
    TableInfo {
        id: Uuid::from_u128(7),
        name: "見積照会台帳".into(),
        schema_version: 2,
        schema: TableSchema {
            fields: vec![no, status],
            status_field: Some("status".into()),
            row_policy: None,
            field_policy: Vec::new(),
            aggregate_min_rows: None,
            fsm_ref: None,
            rag: None,
        },
    }
}

#[test]
fn done_names_columns_states_and_who_and_attaches_a_reference_card() {
    let body = FsmBody {
        states: vec!["確認待ち".into(), "回答可".into()],
        transitions: vec![FsmTransition {
            from: "確認待ち".into(),
            to: "回答可".into(),
            actor: PolicyExpr::Any(vec![
                PolicyExpr::HasRole {
                    role: "sales".into(),
                    subtree: true,
                },
                PolicyExpr::IsOwner,
            ]),
        }],
    };
    let roles = ResolvedRoles::from([("営業部".to_string(), "sales".to_string())]);
    let o = done("作成", &table(), Some(&body), &roles);
    assert!(!o.is_error);
    let c = &o.content;
    assert!(c.contains("テーブル「見積照会台帳」を作成しました"), "{c}");
    assert!(c.contains("- 照会番号 / inquiry_no / 文字・必須"), "{c}");
    assert!(
        c.contains("状態の列: 状態 / status（最初の状態: 確認待ち"),
        "{c}"
    );
    // 進められる人は部署の名前で言う（id を利用者の言葉にしない）。
    assert!(
        c.contains("- 確認待ち → 回答可: 部署「営業部」の人・レコードを作った人"),
        "{c}"
    );
    assert!(c.contains("human.approval"), "{c}");
    assert!(
        c.contains(r#"参照: {"id":"00000000-0000-0000-0000-000000000007","kind":"data_table""#),
        "{c}"
    );
    assert_eq!(o.builder_refs.len(), 1);
    assert_eq!(o.builder_refs[0]["kind"], "data_table");
    assert_eq!(o.builder_refs[0]["version"], 2);
}

#[test]
fn partial_keeps_the_reference_and_says_how_to_continue() {
    let o = partial(&table(), "作成しました", &DataError::Invalid("x".into()));
    assert!(o.is_error);
    assert!(o.content.contains("data_table_update"), "{}", o.content);
    assert_eq!(o.builder_refs.len(), 1);
}
