//! テーブルを作る・直す道具（data_table_create / data_table_update・T05）の結合テスト。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）＋実 OpenFGA（`OPENFGA_TEST_URL`）で次を確かめる。
//!
//! - Issue の例（見積照会台帳: 照会番号・取引先・品番・数量・状態〔確認待ち／回答可／差し戻し〕・状態は営業部が
//!   進める）をそのまま作れ、作った本人が持ち主になり、参照カード（builder_ref の data_table）が付く。
//! - 作ったテーブルにレコードを足すと最初の状態になり、営業部の人は進められ、営業部でない編集者は進められない
//!   （状態の進め方が data の述語として効いている）。
//! - 閲覧だけの人は列を足せず、状態の進め方も変えられない（権限は話している本人のもの・昇格しない）。持ち主は列を
//!   足せる。
//! - どちらの道具も承認必須（`requires_confirmation`）。

#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use agent_core::Tool;
use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation};
use chat::data_table_tool::roles::{RoleDirectory, RoleEntry};
use chat::data_table_tool::{
    DataTableCreateTool, DataTableUpdateTool, PendingApprovals, PendingMove, TableToolDeps,
};
use data::{DataStore, FsmStore, RefResolver};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

struct AllowRefs;
#[async_trait]
impl RefResolver for AllowRefs {
    async fn user_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn role_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn file_readable(&self, _: &AuthContext, _: Uuid) -> Result<bool, String> {
        Ok(true)
    }
}

/// 部署のディレクトリ（営業部 = sales だけ）。
struct Roles;
#[async_trait]
impl RoleDirectory for Roles {
    async fn search_roles(&self, _: &AuthContext, query: &str) -> Result<Vec<RoleEntry>, String> {
        Ok([("sales", "営業部")]
            .into_iter()
            .filter(|(id, name)| name.contains(query) || id.contains(query))
            .map(|(id, name)| RoleEntry {
                id: id.into(),
                display_name: name.into(),
            })
            .collect())
    }
}

fn ctx(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

struct Env {
    fga: Arc<dyn AuthzClient>,
    data: DataStore,
    fsm: Arc<FsmStore>,
    deps: TableToolDeps,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    let fga: Arc<dyn AuthzClient> = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url,
                store_name: format!("shiki-chat-table-test-{}", Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA 接続"),
    );
    let data = DataStore::new(pool.clone(), Arc::clone(&fga), Arc::new(AllowRefs));
    let artifacts = Arc::new(artifact::ArtifactStore::new(pool, Arc::clone(&fga)));
    let fsm = Arc::new(FsmStore::new(artifacts, data.clone()));
    let deps = TableToolDeps {
        data: data.clone(),
        fsm: Arc::clone(&fsm),
        roles: Some(Arc::new(Roles)),
        pending: None,
    };
    Some(Env {
        fga,
        data,
        fsm,
        deps,
    })
}

/// Issue の 1. の依頼に対して AI が出す入力。
fn inquiry_input(name: &str) -> Value {
    json!({
        "name": name,
        "columns": [
            { "name": "照会番号", "key": "inquiry_no", "type": "text", "required": true, "unique": true },
            { "name": "取引先", "key": "customer", "type": "text", "required": true },
            { "name": "品番", "key": "part_no", "type": "text" },
            { "name": "数量", "key": "quantity", "type": "number" },
            { "name": "状態", "key": "status", "type": "select", "options": ["確認待ち", "回答可", "差し戻し"] }
        ],
        "status": {
            "field": "状態",
            "transitions": [
                { "from": "確認待ち", "to": "回答可", "who": [{ "role": "営業部" }] },
                { "from": "確認待ち", "to": "差し戻し", "who": [{ "role": "営業部" }] },
                { "from": "差し戻し", "to": "確認待ち", "who": ["creator"] }
            ]
        }
    })
}

fn table_id_of(o: &agent_core::ToolOutcome) -> Uuid {
    assert_eq!(o.builder_refs.len(), 1, "{}", o.content);
    assert_eq!(o.builder_refs[0]["kind"], "data_table");
    Uuid::parse_str(o.builder_refs[0]["id"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn creates_the_inquiry_ledger_with_a_working_status_flow() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let create = DataTableCreateTool::new(env.deps.clone());
    let update = DataTableUpdateTool::new(env.deps.clone());
    assert!(create.requires_confirmation());
    assert!(update.requires_confirmation());
    assert_eq!(create.name(), "data_table_create");
    assert_eq!(update.name(), "data_table_update");
    assert!(create.description().contains("承認"));
    assert!(update.description().contains("持ち主"));
    assert_eq!(
        create.input_schema()["required"],
        json!(["name", "columns"])
    );
    assert_eq!(update.input_schema()["required"], json!(["table"]));

    let o = create
        .call(&alice, inquiry_input("見積照会台帳"), None)
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    assert!(
        o.content
            .contains("- 照会番号 / inquiry_no / 文字・必須・重複なし"),
        "{}",
        o.content
    );
    assert!(
        o.content
            .contains("- 確認待ち → 回答可: 部署「営業部」の人"),
        "{}",
        o.content
    );
    let table_id = table_id_of(&o);

    // 作った本人が持ち主（状態の進め方を読めるのは持ち主だけ）。
    let fsm = env
        .fsm
        .table_fsm(&alice, table_id, None)
        .await
        .expect("owner");
    assert_eq!(fsm.status_field.as_deref(), Some("status"));
    let body = fsm.fsm.expect("状態の進め方が付いている").body;
    assert_eq!(body.states, ["確認待ち", "回答可", "差し戻し"]);

    // 営業部の bob と、営業部でない carol を編集者にする。
    let ns = alice.ns();
    for who in ["bob", "carol"] {
        env.fga
            .write_tuple(
                &ctx(&tenant, who).subject(),
                Relation::Editor,
                &ns.data_table(&table_id.to_string()),
            )
            .await
            .unwrap();
    }
    env.fga
        .write_tuple(
            &ctx(&tenant, "bob").subject(),
            Relation::Member,
            &ns.role("sales"),
        )
        .await
        .unwrap();

    // レコードを足すと最初の状態になる。
    let rec = env
        .data
        .create_record(
            &alice,
            table_id,
            json!({ "inquiry_no": "Q-1", "customer": "取引先A", "quantity": 10 }),
            None,
        )
        .await
        .expect("record");
    assert_eq!(rec.data["status"], "確認待ち");

    // 営業部でない編集者は進められない。営業部の人は進められる。
    let denied = env
        .fsm
        .transition(
            &ctx(&tenant, "carol"),
            table_id,
            rec.id,
            "回答可",
            rec.rev,
            None,
        )
        .await;
    assert!(denied.is_err(), "営業部でない人は進められない");
    let moved = env
        .fsm
        .transition(
            &ctx(&tenant, "bob"),
            table_id,
            rec.id,
            "回答可",
            rec.rev,
            None,
        )
        .await
        .expect("営業部の人は進められる");
    assert_eq!(moved.data["status"], "回答可");
}

#[tokio::test]
async fn only_the_owner_can_add_columns_or_change_the_flow() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let dave = ctx(&tenant, "dave");
    let o = DataTableCreateTool::new(env.deps.clone())
        .call(&alice, inquiry_input("見積照会台帳"), None)
        .await
        .unwrap();
    let table_id = table_id_of(&o);
    env.fga
        .write_tuple(
            &dave.subject(),
            Relation::Viewer,
            &alice.ns().data_table(&table_id.to_string()),
        )
        .await
        .unwrap();
    let update = DataTableUpdateTool::new(env.deps.clone());
    let before = env.data.get_table(&alice, table_id, None).await.unwrap();

    // 閲覧だけの人: 列を足せない・状態の進め方を変えられない（id でも名前でも）。
    for table in [table_id.to_string(), "見積照会台帳".to_string()] {
        let o = update
            .call(
                &dave,
                json!({ "table": table, "add_columns": [{ "name": "備考", "type": "text" }] }),
                None,
            )
            .await
            .unwrap();
        assert!(o.is_error, "{}", o.content);
        assert!(o.builder_refs.is_empty());
    }
    let o = update
        .call(
            &dave,
            json!({ "table": table_id.to_string(), "status": {
                "field": "状態",
                "transitions": [{ "from": "確認待ち", "to": "回答可", "who": ["editors"] }]
            } }),
            None,
        )
        .await
        .unwrap();
    assert!(o.is_error, "{}", o.content);
    let after = env.data.get_table(&alice, table_id, None).await.unwrap();
    assert_eq!(
        after.schema_version, before.schema_version,
        "何も変わっていない"
    );

    // 持ち主は列を足せる（既存の列は変わらない）。
    let o = update
        .call(
            &alice,
            json!({ "table": table_id.to_string(), "add_columns": [
                { "name": "担当者", "key": "assignee", "type": "user" },
                { "name": "備考", "type": "text" }
            ] }),
            None,
        )
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    assert_eq!(table_id_of(&o), table_id);
    let after = env.data.get_table(&alice, table_id, None).await.unwrap();
    let keys: Vec<&str> = after.schema.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "inquiry_no",
            "customer",
            "part_no",
            "quantity",
            "status",
            "assignee",
            "field_1"
        ]
    );
    // 列だけ足したときも、いまの状態の進め方を観測に書く。
    assert!(o.content.contains("状態の進め方:"), "{}", o.content);

    // 持ち主は進め方を設定し直せる（担当者の列に入っている人も進められるように）。
    let o = update
        .call(
            &alice,
            json!({ "table": "見積照会台帳", "status": {
                "field": "status",
                "transitions": [
                    { "from": "確認待ち", "to": "回答可", "who": [{ "role": "営業部" }, { "field": "担当者" }] },
                    { "from": "確認待ち", "to": "差し戻し", "who": [{ "role": "営業部" }] }
                ]
            } }),
            None,
        )
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    assert!(
        o.content
            .contains("部署「営業部」の人・列「担当者」に入っている人"),
        "{}",
        o.content
    );
}

/// 部署は共有ダイアログと同じディレクトリ（テナント＋組織）で名前から引く（本物の DirectoryStore）。
#[tokio::test]
async fn resolves_departments_through_the_real_directory() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap();
    let pool = PgPoolOptions::new().connect(&db_url).await.unwrap();
    let dir = storage::DirectoryStore::new(pool);
    dir.upsert_role("sales", &tenant, "acme", "営業部")
        .await
        .unwrap();
    dir.upsert_role("sales-1", &tenant, "acme", "営業部第一課")
        .await
        .unwrap();
    let deps = TableToolDeps {
        roles: Some(Arc::new(dir)),
        ..env.deps.clone()
    };
    let o = DataTableCreateTool::new(deps.clone())
        .call(&alice, inquiry_input("部署の台帳"), None)
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    let fsm = env
        .fsm
        .table_fsm(&alice, table_id_of(&o), None)
        .await
        .unwrap();
    assert_eq!(
        fsm.fsm.unwrap().body.transitions[0].actor,
        data::PolicyExpr::HasRole {
            role: "sales".into(),
            subtree: true
        }
    );
    // 部分一致しか無ければ作らずに候補を返す。
    let mut input = inquiry_input("部署の台帳2");
    input["status"]["transitions"][0]["who"] = json!([{ "role": "営業" }]);
    let o = DataTableCreateTool::new(deps)
        .call(&alice, input, None)
        .await
        .unwrap();
    assert!(
        o.is_error && o.content.contains("営業部第一課"),
        "{}",
        o.content
    );
}

#[tokio::test]
async fn rejects_bad_input_before_creating_anything() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let create = DataTableCreateTool::new(env.deps.clone());
    // 見つからない部署は作る前に断る（途中まで作ったテーブルを残さない）。
    let mut input = inquiry_input("台帳A");
    input["status"]["transitions"][0]["who"] = json!([{ "role": "人事部" }]);
    let o = create.call(&alice, input, None).await.unwrap();
    assert!(o.is_error && o.content.contains("人事部"), "{}", o.content);
    // 状態に無い遷移先。
    let mut input = inquiry_input("台帳A");
    input["status"]["transitions"][0]["to"] = json!("完了");
    let o = create.call(&alice, input, None).await.unwrap();
    assert!(o.is_error && o.content.contains("完了"), "{}", o.content);
    // どちらも作られていない（同じ名前で作れる）。
    let o = create
        .call(&alice, inquiry_input("台帳A"), None)
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    // 同じ名前は作れない（理由を返す）。
    let o = create
        .call(&alice, inquiry_input("台帳A"), None)
        .await
        .unwrap();
    assert!(
        o.is_error && o.content.contains("同じ名前"),
        "{}",
        o.content
    );
}

/// 承認待ちの材料（確認待ち → 回答可 の判断を 2 件待っている）。
struct Pending;
#[async_trait]
impl PendingApprovals for Pending {
    async fn pending_moves(&self, _: &str, _: Uuid) -> Result<Vec<PendingMove>, String> {
        Ok(vec![PendingMove {
            from: "確認待ち".into(),
            to: "回答可".into(),
            count: 2,
        }])
    }
}

/// 状態の進め方を直しても、承認待ちの判断を消す変更は断り、「申請者は書き換えられない」決まりは引き継ぐ。
#[tokio::test]
async fn updating_the_flow_keeps_pending_decisions_and_the_applicant_lock() {
    let Some(env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let mut input = inquiry_input("ロックの台帳");
    input["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "name": "申請者", "key": "applicant", "type": "created_by" }));
    let o = DataTableCreateTool::new(env.deps.clone())
        .call(&alice, input, None)
        .await
        .unwrap();
    let table_id = table_id_of(&o);
    // 画面で「最初の状態を過ぎたら申請者は書き換えられない」を付ける。
    let f = env.fsm.table_fsm(&alice, table_id, None).await.unwrap();
    env.fsm
        .save_for_table(
            &alice,
            table_id,
            &data::SaveTableFsm {
                status_field: "status".into(),
                body: f.fsm.unwrap().body,
                applicant_write_lock: Some("applicant".into()),
                expected_schema_version: f.schema_version,
            },
            None,
        )
        .await
        .unwrap();
    let update = DataTableUpdateTool::new(TableToolDeps {
        pending: Some(Arc::new(Pending)),
        ..env.deps.clone()
    });
    let before = env.data.get_table(&alice, table_id, None).await.unwrap();

    // 確認待ち → 回答可 を消す変更は、列を足す指定があっても何も書かずに断る。
    let o = update
        .call(
            &alice,
            json!({ "table": table_id.to_string(),
                "add_columns": [{ "name": "備考", "type": "text" }],
                "status": { "field": "status", "transitions": [
                    { "from": "確認待ち", "to": "差し戻し", "who": ["editors"] }
                ] } }),
            None,
        )
        .await
        .unwrap();
    assert!(o.is_error, "{}", o.content);
    assert!(
        o.content.contains("2 件") && o.content.contains("確認待ち → 回答可"),
        "{}",
        o.content
    );
    let after = env.data.get_table(&alice, table_id, None).await.unwrap();
    assert_eq!(
        after.schema_version, before.schema_version,
        "何も変わっていない"
    );

    // 残すなら直せて、申請者の決まりは外れない。
    let o = update
        .call(
            &alice,
            json!({ "table": table_id.to_string(), "status": { "field": "status", "transitions": [
                { "from": "確認待ち", "to": "回答可", "who": [{ "role": "営業部" }, "creator"] },
                { "from": "確認待ち", "to": "差し戻し", "who": ["editors"] }
            ] } }),
            None,
        )
        .await
        .unwrap();
    assert!(!o.is_error, "{}", o.content);
    let f = env.fsm.table_fsm(&alice, table_id, None).await.unwrap();
    assert_eq!(f.applicant_write_lock.as_deref(), Some("applicant"));
}

/// 部署の検索が 1 ページに収まらなくても、続きまで読んで同じ名前の部署が 2 つあれば決めない。
#[tokio::test]
async fn department_lookup_reads_past_the_first_page() {
    let Some(_env) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap();
    let pool = PgPoolOptions::new().connect(&db_url).await.unwrap();
    let dir = storage::DirectoryStore::new(pool);
    // 表示名の順で「営業部」より前に並ぶ部分一致を 1 ページ（50 件）より多く置き、同名の 2 つを 2 ページ目に回す。
    for i in 0..55 {
        dir.upsert_role(
            &format!("a{i:02}"),
            &tenant,
            "acme",
            &format!("A営業部{i:02}"),
        )
        .await
        .unwrap();
    }
    for id in ["sales-x", "sales-y"] {
        dir.upsert_role(id, &tenant, "acme", "営業部")
            .await
            .unwrap();
    }
    let found = chat::data_table_tool::roles::RoleDirectory::search_roles(&dir, &alice, "営業部")
        .await
        .unwrap();
    assert_eq!(found.len(), 57, "続きのページまで読む");
    let e = chat::data_table_tool::roles::resolve_roles(Some(&dir), &alice, &["営業部".into()])
        .await
        .unwrap_err();
    assert!(e.contains("複数"), "{e}");
}
