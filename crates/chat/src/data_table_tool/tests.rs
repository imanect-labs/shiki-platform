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

#[test]
fn who_and_type_labels_cover_every_case() {
    let fields = vec![data::FieldDef::new("approver", FieldType::UserRef)];
    let roles = ResolvedRoles::new();
    assert_eq!(
        who_text(&PolicyExpr::Public, &fields, &roles),
        "編集できる人みんな"
    );
    assert_eq!(
        who_text(&PolicyExpr::All(vec![]), &fields, &roles),
        "条件に合う人"
    );
    // 引けなかった部署は id のまま言う。
    assert_eq!(
        who_text(
            &PolicyExpr::HasRole {
                role: "r1".into(),
                subtree: true
            },
            &fields,
            &roles
        ),
        "部署「r1」の人"
    );
    assert_eq!(
        who_text(
            &PolicyExpr::FieldCmp {
                field: "gone".into(),
                op: data::CmpOp::Eq,
                value: data::PolicyOperand::UserId
            },
            &fields,
            &roles
        ),
        "列「gone」に入っている人"
    );
    for (t, l) in [
        (FieldType::Date, "日付"),
        (FieldType::DateTime, "日時"),
        (FieldType::MultiSelect, "複数選択"),
        (FieldType::UserRef, "ユーザー"),
        (FieldType::RoleRef, "部署"),
        (FieldType::FileRef, "ファイル"),
        (FieldType::RecordRef, "リンク"),
        (FieldType::Formula, "計算"),
        (FieldType::CreatedBy, "作成者"),
    ] {
        assert_eq!(type_label(t), l);
    }
}

#[tokio::test]
async fn roles_need_a_directory_only_when_named() {
    let ctx = AuthContext::new(
        authz::Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some("t1".into()),
        },
        "acme".into(),
        authz::TenantId::parse("t1").unwrap(),
    );
    assert!(resolve_roles(None, &ctx, &[]).await.unwrap().is_empty());
    let e = resolve_roles(None, &ctx, &["営業部".into()])
        .await
        .unwrap_err();
    assert!(e.contains("部署の列"), "{e}");
}

#[test]
fn schemas_name_every_argument() {
    let c = columns_schema();
    assert_eq!(c["type"], "array");
    assert_eq!(c["items"]["required"], json!(["name", "type"]));
    let s = status_schema();
    assert_eq!(s["required"], json!(["field", "transitions"]));
    assert!(CREATE_DESCRIPTION.contains("data_table_update"));
    // 承認カードがあるので、文章での確認を重ねない（shiki-test#110）。
    assert!(CREATE_DESCRIPTION.contains("聞き返さない"));
    assert!(UPDATE_DESCRIPTION.contains("持ち主だけ"));
}
