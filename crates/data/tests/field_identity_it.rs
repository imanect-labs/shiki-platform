//! フィールド識別子 3 層＋内部整数キーの結合テスト（Phase 15 Task 15.1 受け入れ条件）。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）。authz は全許可モック（行述語の材料は空集合）。
//!
//! - 日本語の表示名で作成・表示・変更でき、変更時に `data_record` が 1 行も更新されない
//! - `key` の変更が拒否される（不変性）
//! - v1 形式のテーブルの移行がテーブル単位で冪等・中断後に再開でき、移行後も v1 の操作
//!   （CRUD・索引付きフィルタ/ソート・集計・row_policy・field_policy・lookup・computed・FSM 遷移・
//!   リビジョン）が通る
//! - 既存レコードに `record_int` が採番され、応答・監査・outbox・エラー文言に現れない（negative）
//! - `tenant_int` / `table_int` が配置レジストリ・採番サービスで振られ、行と整合する

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use data::{
    CmpOp, DataError, DataQuery, DataStore, FieldDef, FieldType, FsmBody, FsmTransition,
    ListRecordsOptions, Metric, NewDataTable, PolicyExpr, PolicyOperand, RecordFilter, RecordSort,
    RefResolver, TableSchema, FIELD_KEY_MIGRATION_QUEUE,
};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

/// 全許可モック。`tables` は list_objects(data_table) が返す可視テーブル（一覧の検査用）。
///
/// ロールには誰も所属しない（`list_objects(role)` が空なのと同じく、`role#member` の check も偽）。
/// 名指しロールは check で判定されるため（Task 15.9）、両者を OpenFGA と同じく整合させる。
#[derive(Default)]
struct AllowAll {
    tables: Vec<String>,
}

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(!o.as_str().starts_with("role:"))
    }
    async fn write_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _o: &FgaObject,
        _r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _s: &Subject,
        _r: Relation,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(if t == ObjectType::DataTable {
            self.tables.clone()
        } else {
            vec![]
        })
    }
    async fn delete_object_tuples(&self, _o: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _s: &Subject,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

struct FixedResolver;

#[async_trait]
impl RefResolver for FixedResolver {
    async fn user_exists(&self, _: &AuthContext, id: &str) -> Result<bool, String> {
        Ok(matches!(id, "alice" | "bob"))
    }
    async fn role_exists(&self, _: &AuthContext, id: &str) -> Result<bool, String> {
        Ok(id == "sales")
    }
    async fn file_readable(&self, _: &AuthContext, _: Uuid) -> Result<bool, String> {
        Ok(false)
    }
}

async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn store_with(pool: PgPool) -> DataStore {
    DataStore::new(pool, Arc::new(AllowAll::default()), Arc::new(FixedResolver))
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

fn unique_tenant() -> String {
    format!("t-{}", Uuid::new_v4())
}

fn schema(fields: Vec<FieldDef>) -> TableSchema {
    TableSchema {
        fields,
        status_field: None,
        row_policy: None,
        field_policy: vec![],
        aggregate_min_rows: None,
        fsm_ref: None,
        rag: None,
    }
}

/// `data_record` 行の (id → (xmin, rev, updated_at)) スナップショット（更新されていないことの検査）。
async fn record_versions(pool: &PgPool, tenant: &str, table: Uuid) -> HashMap<Uuid, String> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, xmin::text || '/' || rev::text || '/' || updated_at::text \
         FROM data_record WHERE tenant_id = $1 AND table_id = $2",
    )
    .bind(tenant)
    .bind(table)
    .fetch_all(pool)
    .await
    .expect("record versions");
    rows.into_iter().collect()
}

// ---------------------------------------------------------------------------
// 受け入れ条件 1・2: 日本語の表示名・key の不変性
// ---------------------------------------------------------------------------

#[tokio::test]
async fn japanese_display_name_rename_touches_no_record() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");

    let mut applicant = FieldDef::new("applicant", FieldType::UserRef);
    applicant.display_name = "申請者".into();
    applicant.description = Some("経費を申請した人".into());
    let mut status = FieldDef::new("status", FieldType::Select);
    status.display_name = "承認ステータス".into();
    status.options = vec!["承認待ち".into(), "承認済み".into()];
    status.indexed = true;
    let mut title = FieldDef::new("title", FieldType::Text);
    title.searchable = true;
    let table = store
        .create_table(
            &c,
            NewDataTable {
                name: "経費精算".into(),
                schema: schema(vec![applicant, status, title]),
            },
            None,
        )
        .await
        .expect("日本語の表示名で作成できる");
    // 採番: 宣言順に 16 から・表示名はそのまま・key は参照名。
    let ids: Vec<(u16, &str, &str)> = table
        .schema
        .fields
        .iter()
        .map(|f| (f.id, f.key.as_str(), f.display_name.as_str()))
        .collect();
    assert_eq!(
        ids,
        vec![
            (16, "applicant", "申請者"),
            (17, "status", "承認ステータス"),
            (18, "title", "title"),
        ]
    );
    let key_format: i16 =
        sqlx::query_scalar("SELECT key_format FROM data_table WHERE tenant_id = $1 AND id = $2")
            .bind(&tenant)
            .bind(table.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(key_format, 2, "新規テーブルは最初から 3 層形式");

    for i in 0..5 {
        store
            .create_record(
                &c,
                table.id,
                json!({"applicant": "alice", "status": "承認待ち", "title": format!("r{i}")}),
                None,
            )
            .await
            .expect("create");
    }
    // 保存形は "f{id}"・外部形は key（表示名でも f{id} でもない）。
    let stored: Value = sqlx::query_scalar(
        "SELECT data FROM data_record WHERE tenant_id = $1 AND table_id = $2 LIMIT 1",
    )
    .bind(&tenant)
    .bind(table.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let stored_keys: Vec<&String> = stored.as_object().unwrap().keys().collect();
    assert!(
        stored_keys
            .iter()
            .all(|k| ["f16", "f17", "f18"].contains(&k.as_str())),
        "{stored}"
    );
    let page = store
        .list_records(
            &c,
            table.id,
            &ListRecordsOptions {
                filter: Some(RecordFilter {
                    field: "status".into(),
                    value: json!("承認待ち"),
                }),
                limit: 50,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("key でフィルタできる");
    assert_eq!(page.items.len(), 5);
    assert_eq!(page.items[0].data["applicant"], json!("alice"));

    // 表示名を変更する → スキーマのみ更新・data_record は 1 行も動かない。
    let before = record_versions(&pool, &tenant, table.id).await;
    let mut next = table.schema.clone();
    next.fields[0].display_name = "申請者氏名".into();
    next.fields[1].display_name = "ステータス（承認）".into();
    next.fields[2].display_name = "件名".into();
    next.fields.reverse(); // 宣言の並びを変えても id で照合される
    let updated = store
        .update_table_schema(&c, table.id, next, Some(table.schema_version), None)
        .await
        .expect("表示名の変更");
    assert_eq!(updated.schema_version, table.schema_version + 1);
    assert_eq!(
        updated.schema.field("applicant").unwrap().display_name,
        "申請者氏名"
    );
    assert_eq!(
        updated.schema.field("applicant").unwrap().id,
        16,
        "id は不変"
    );
    let after = record_versions(&pool, &tenant, table.id).await;
    assert_eq!(before, after, "表示名の変更で data_record が更新された");
    // 表示（取得）にも反映され、データは従来どおり key で読める。
    let got = store.get_table(&c, table.id, None).await.unwrap();
    assert_eq!(got.schema.field("title").unwrap().display_name, "件名");
    let rec = store
        .get_record(&c, table.id, page.items[0].id, None)
        .await
        .unwrap();
    assert_eq!(rec.data["status"], json!("承認待ち"));
}

#[tokio::test]
async fn key_change_is_rejected() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    let table = store
        .create_table(
            &c,
            NewDataTable {
                name: "keys".into(),
                schema: schema(vec![
                    FieldDef::new("applicant", FieldType::UserRef),
                    FieldDef::new("memo", FieldType::Text),
                ]),
            },
            None,
        )
        .await
        .unwrap();

    // ① 同じ id のまま key を変える → 422。
    let mut next = table.schema.clone();
    next.fields[0].key = "requester".into();
    let r = store
        .update_table_schema(&c, table.id, next, None, None)
        .await;
    assert!(
        matches!(&r, Err(e) if e.invalid_message().is_some_and(|m| m.contains("key は変更できません"))),
        "{r:?}"
    );
    // ② v1 流のリネーム（id 省略・name だけ変える）→ 旧フィールドの削除として 422。
    let v1_style: TableSchema = serde_json::from_value(json!({
        "fields": [
            { "name": "requester", "type": "user_ref" },
            { "name": "memo", "type": "text" }
        ]
    }))
    .unwrap();
    let r = store
        .update_table_schema(&c, table.id, v1_style, None, None)
        .await;
    assert!(matches!(&r, Err(e) if e.is_invalid()), "{r:?}");
    // ③ 存在しない id の指定（ID の偽造・再利用）→ 422。
    let mut forged = table.schema.clone();
    let mut extra = FieldDef::new("extra", FieldType::Text);
    extra.id = 999;
    forged.fields.push(extra);
    let r = store
        .update_table_schema(&c, table.id, forged, None, None)
        .await;
    assert!(matches!(&r, Err(e) if e.is_invalid()), "{r:?}");
    // スキーマは変わっていない。
    let got = store.get_table(&c, table.id, None).await.unwrap();
    assert_eq!(got.schema, table.schema);
    assert_eq!(got.schema_version, table.schema_version);

    // v1 互換: name だけの入力（id 省略）でも既存 key と照合して id を引き継ぎ、追加は新規採番。
    let additive: TableSchema = serde_json::from_value(json!({
        "fields": [
            { "name": "applicant", "type": "user_ref" },
            { "name": "memo", "type": "text" },
            { "name": "amount", "type": "number" }
        ]
    }))
    .unwrap();
    let up = store
        .update_table_schema(&c, table.id, additive, None, None)
        .await
        .expect("additive は通る");
    assert_eq!(up.schema.field("applicant").unwrap().id, 16);
    assert_eq!(up.schema.field("amount").unwrap().id, 18);
}

// ---------------------------------------------------------------------------
// 受け入れ条件 3・4: v1 形式からの移行（冪等・中断再開）と移行後の v1 操作
// ---------------------------------------------------------------------------

/// v1 形式（JSONB キー = フィールド名）のテーブルを直接 SQL で作る（移行前の既存データの再現）。
async fn seed_legacy_table(
    pool: &PgPool,
    tenant: &str,
    name: &str,
    schema: &Value,
    records: &[(&str, Value)],
    legacy_index_on: Option<&str>,
) -> Uuid {
    let mut conn = pool.acquire().await.unwrap();
    let placement = storage::tenant::ensure_placement(&mut conn, tenant)
        .await
        .unwrap();
    let table_int = storage::tenant::allocate_table_int(&mut conn)
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO data_table (tenant_id, org, name, schema, created_by, tenant_int, table_int, \
           key_format, next_field_id) \
         VALUES ($1, 'acme', $2, $3, 'alice', $4, $5, 1, 16) RETURNING id",
    )
    .bind(tenant)
    .bind(name)
    .bind(schema)
    .bind(placement.tenant_int)
    .bind(table_int)
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    for (owner, data) in records {
        // v1 のレコード（record_int は列 default で採番される＝既存行と同じ扱い）。
        let rid: Uuid = sqlx::query_scalar(
            "INSERT INTO data_record (tenant_id, table_id, org, data, owner, tenant_int, table_int) \
             VALUES ($1, $2, 'acme', $3, $4, $5, $6) RETURNING id",
        )
        .bind(tenant)
        .bind(id)
        .bind(data)
        .bind(owner)
        .bind(placement.tenant_int)
        .bind(table_int)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        // v1 の作成リビジョン（差分はフィールド名＝key で記録されている）。
        let patch: Vec<Value> = data
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| json!({"field": k, "old": null, "new": v}))
            .collect();
        sqlx::query(
            "INSERT INTO data_record_revision \
               (tenant_id, record_id, table_id, rev, changed_by, change_kind, patch) \
             VALUES ($1, $2, $3, 1, $4, 'create', $5)",
        )
        .bind(tenant)
        .bind(rid)
        .bind(id)
        .bind(owner)
        .bind(Value::Array(patch))
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    // v1 の式インデックス（フィールド名を埋め込んだ部分インデックス）は Task 15.3 のマイグレーション
    // （0086）で撤去済み。移行前の既存テーブルにも残っていない前提で再現する。
    let _ = legacy_index_on;
    id
}

/// 経費（v1）: row_policy（申請者本人）・field_policy（amount は経理のみ）・status 索引・
/// computed・status_field。
fn legacy_expense_schema() -> Value {
    json!({
        "fields": [
            { "name": "title", "type": "text", "required": true },
            { "name": "amount", "type": "number", "indexed": true },
            { "name": "status", "type": "select", "indexed": true,
              "options": ["draft", "submitted", "approved"] },
            { "name": "applicant", "type": "user_ref", "indexed": true },
            { "name": "label", "type": "computed",
              "computed": { "op": "concat", "fields": ["title"] } }
        ],
        "status_field": "status",
        "row_policy": { "read": { "field_cmp": {
            "field": "applicant", "op": "eq", "value": "user_id" } } },
        "field_policy": [ { "field": "amount",
            "readable_by": { "has_role": { "role": "keiri", "subtree": true } } } ]
    })
}

#[tokio::test]
async fn legacy_tables_migrate_idempotently_and_v1_operations_still_work() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");

    let expense = seed_legacy_table(
        &pool,
        &tenant,
        "expense",
        &legacy_expense_schema(),
        &[
            ("alice", json!({"title": "出張", "amount": 1200, "status": "draft", "applicant": "alice"})),
            ("alice", json!({"title": "書籍", "amount": 3000, "status": "submitted", "applicant": "alice"})),
            ("bob", json!({"title": "会食", "amount": 9000, "status": "draft", "applicant": "bob"})),
        ],
        Some("status"),
    )
    .await;
    // 参照先（lookup 用）と参照元。
    let customer = seed_legacy_table(
        &pool,
        &tenant,
        "customer",
        &json!({"fields": [{ "name": "cname", "type": "text" }]}),
        &[("alice", json!({"cname": "山田商事"}))],
        None,
    )
    .await;
    let cust_id: Uuid =
        sqlx::query_scalar("SELECT id FROM data_record WHERE tenant_id = $1 AND table_id = $2")
            .bind(&tenant)
            .bind(customer)
            .fetch_one(&pool)
            .await
            .unwrap();
    let order = seed_legacy_table(
        &pool,
        &tenant,
        "order",
        &json!({"fields": [
            { "name": "cust", "type": "record_ref", "ref_table": customer },
            { "name": "cust_name", "type": "lookup",
              "lookup": { "via_field": "cust", "target_field": "cname" } }
        ]}),
        &[("alice", json!({"cust": cust_id.to_string()}))],
        None,
    )
    .await;
    // 移行できない（壊れた）v1 テーブル: 中断のシミュレーション用（key 規約違反）。
    let broken = seed_legacy_table(
        &pool,
        &tenant,
        "broken",
        &json!({"fields": [{ "name": "Bad Name", "type": "text" }]}),
        &[("alice", json!({"Bad Name": "x"}))],
        None,
    )
    .await;

    let record_ints_before: Vec<(Uuid, i64, i64, String)> = sqlx::query_as(
        "SELECT id, record_int, rev, updated_at::text FROM data_record \
         WHERE tenant_id = $1 AND table_id = $2 ORDER BY id",
    )
    .bind(&tenant)
    .bind(expense)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        record_ints_before.len(),
        3,
        "既存レコードに record_int が採番済み"
    );

    // 移行前の一覧表示: 決定的に引き上げた id が見える（移行後と同じ）。
    let lister = DataStore::new(
        pool.clone(),
        Arc::new(AllowAll {
            tables: vec![alice.ns().data_table(&expense.to_string()).to_string()],
        }),
        Arc::new(FixedResolver),
    );
    let visible = lister.list_tables(&alice, 200).await.unwrap();
    let pre = visible.iter().find(|t| t.id == expense).unwrap();
    assert_eq!(pre.schema.field("title").unwrap().id, 16);
    assert_eq!(pre.schema.field("applicant").unwrap().id, 19);

    // --- 中断: 壊れたテーブルの移行は失敗し、ロールバックされて v1 のまま残る ---
    let r = store.migrate_table_field_keys(&tenant, broken).await;
    assert!(matches!(&r, Err(e) if e.is_invalid()), "{r:?}");
    let (fmt, data): (i16, Value) = sqlx::query_as(
        "SELECT t.key_format, r.data FROM data_table t JOIN data_record r \
           ON r.tenant_id = t.tenant_id AND r.table_id = t.id \
         WHERE t.tenant_id = $1 AND t.id = $2",
    )
    .bind(&tenant)
    .bind(broken)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (fmt, data),
        (1, json!({"Bad Name": "x"})),
        "途中失敗は無変更"
    );

    // --- テーブル単位: expense だけ先に移行（もう一度呼んでも何もしない＝冪等） ---
    assert!(store
        .migrate_table_field_keys(&tenant, expense)
        .await
        .unwrap());
    let snapshot = record_versions(&pool, &tenant, expense).await;
    assert!(!store
        .migrate_table_field_keys(&tenant, expense)
        .await
        .unwrap());
    assert_eq!(snapshot, record_versions(&pool, &tenant, expense).await);

    // 移行結果: JSONB キーは f{id}・record_int / rev / updated_at は不変。
    let after: Vec<(Uuid, i64, i64, String, Value)> = sqlx::query_as(
        "SELECT id, record_int, rev, updated_at::text, data FROM data_record \
         WHERE tenant_id = $1 AND table_id = $2 ORDER BY id",
    )
    .bind(&tenant)
    .bind(expense)
    .fetch_all(&pool)
    .await
    .unwrap();
    for ((id0, ri0, rev0, up0), (id1, ri1, rev1, up1, data)) in
        record_ints_before.iter().zip(after.iter())
    {
        assert_eq!((id0, ri0, rev0, up0), (id1, ri1, rev1, up1));
        let keys: Vec<&String> = data.as_object().unwrap().keys().collect();
        assert!(
            keys.iter()
                .all(|k| ["f16", "f17", "f18", "f19"].contains(&k.as_str())),
            "{data}"
        );
    }
    // 旧式インデックスの台帳は無く、宣言した索引は pivot 索引の台帳に載る（新キーの field_id）。
    let registry: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('data_index_registry')::text")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(registry.is_none(), "旧方式の台帳は撤去済み");
    store.init_pivot_index(&tenant, expense).await.unwrap();
    let indexed: Vec<i16> = sqlx::query_scalar(
        "SELECT DISTINCT s.field_id FROM data_index_state s \
         JOIN data_table t ON t.tenant_int = s.tenant_int AND t.table_int = s.table_int \
         WHERE t.tenant_id = $1 AND t.id = $2 AND s.field_id >= 16 AND s.index_table IN (1, 2) \
         ORDER BY 1",
    )
    .bind(&tenant)
    .bind(expense)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        indexed.len(),
        3,
        "amount/applicant/status の 3 列: {indexed:?}"
    );

    // --- ジョブ経由の再開: 投入 → 配信したまま落ちた（ack なし）→ 可視タイムアウト後に再配信 ---
    store
        .enqueue_field_key_migration_if_needed()
        .await
        .expect("enqueue");
    {
        let mut conn = pool.acquire().await.unwrap();
        let claimed = jobq::claim(
            &mut conn,
            FIELD_KEY_MIGRATION_QUEUE,
            std::time::Duration::from_mins(10),
            10,
        )
        .await
        .unwrap();
        // ワーカーが処理前に落ちた扱い。可視タイムアウトの経過を模擬する。
        for j in &claimed {
            sqlx::query("UPDATE job_queue SET visible_at = now() WHERE id = $1")
                .bind(j.id)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
    }
    // 壊れたテーブルはバッチを止めるので、運用者が直した想定で修復してから再開する。
    sqlx::query("UPDATE data_table SET schema = $3 WHERE tenant_id = $1 AND id = $2")
        .bind(&tenant)
        .bind(broken)
        .bind(json!({"fields": [{ "name": "bad_name", "type": "text" }]}))
        .execute(&pool)
        .await
        .unwrap();
    // 他テストの v1 テーブルも同じスイープで処理され得るので、自テナント分の完了を待つ。
    for _ in 0..50 {
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM data_table WHERE tenant_id = $1 AND key_format = 1",
        )
        .bind(&tenant)
        .fetch_one(&pool)
        .await
        .unwrap();
        if left == 0 {
            break;
        }
        match store.consume_field_key_migration_once().await {
            Ok(Some(_)) => {}
            Ok(None) => {
                store.enqueue_field_key_migration_if_needed().await.unwrap();
            }
            Err(e) => panic!("移行バッチが失敗: {e}"),
        }
    }
    let left: Vec<String> =
        sqlx::query_scalar("SELECT name FROM data_table WHERE tenant_id = $1 AND key_format = 1")
            .bind(&tenant)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(left.is_empty(), "未移行のテーブル: {left:?}");
    // expense はジョブで再処理されても変わらない（冪等）。
    assert_eq!(snapshot, record_versions(&pool, &tenant, expense).await);
    // 壊れていたテーブルは修復後の key で移行され、値は保たれる（v1 のキー "Bad Name" は宣言外）。
    let b = store.get_table(&alice, broken, None).await.unwrap();
    assert_eq!(b.schema.fields[0].key, "bad_name");

    // --- 移行後も v1 の操作が通る ---
    // 索引のバックフィルが終わるまで、その列での絞り込み・並べ替えは「準備中」（data-platform §10）。
    store.get_table(&alice, expense, None).await.unwrap();
    store.backfill_table_index(&tenant, expense).await.unwrap();
    // row_policy: alice は自分の 2 件だけ、bob は 1 件。
    let mine = store
        .list_records(
            &alice,
            expense,
            &ListRecordsOptions {
                sort: Some(RecordSort {
                    field: "status".into(),
                    descending: false,
                }),
                limit: 50,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(mine.items.len(), 2);
    assert_eq!(mine.items[0].data["status"], json!("draft"));
    // field_policy: 経理ロールでない alice には amount が見えない（filter に使うと 403）。
    assert!(mine.items.iter().all(|r| r.data.get("amount").is_none()));
    let masked_filter = store
        .run_query(
            &alice,
            expense,
            &DataQuery {
                filter: Some(data::Condition::cmp(
                    "amount",
                    data::CondOp::Eq,
                    Some(json!(1200)),
                )),
                ..Default::default()
            },
            None,
        )
        .await;
    assert!(
        matches!(masked_filter, Err(DataError::FieldUnavailable)),
        "{masked_filter:?}"
    );
    // computed: 行内評価は key で動く。
    assert_eq!(mine.items[0].data["label"], json!("出張"));
    let theirs = store
        .list_records(
            &bob,
            expense,
            &ListRecordsOptions {
                limit: 50,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(theirs.items.len(), 1);

    // 宣言的クエリ（索引付きフィルタ＋ソート）と集計（K 抑制）。
    let q = store
        .run_query(
            &alice,
            expense,
            &DataQuery {
                filter: Some(data::Condition::cmp(
                    "status",
                    data::CondOp::Eq,
                    Some(json!("submitted")),
                )),
                sort: vec![data::SortKey {
                    field: "applicant".into(),
                    descending: true,
                }],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(q.items.as_ref().unwrap().len(), 1);
    let agg = store
        .run_query(
            &alice,
            expense,
            &DataQuery {
                group_by: vec!["status".into()],
                aggregate: vec![data::MetricSpec {
                    metric: Metric::Count,
                    field: None,
                }],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let groups = agg.groups.unwrap();
    assert!(
        groups.iter().all(|g| g.key.contains_key("status")),
        "{groups:?}"
    );

    // 更新・FSM 遷移・リビジョン（v1 の差分履歴も key のまま読める）。
    let target = mine.items[0].clone();
    let up = store
        .update_record(
            &alice,
            expense,
            target.id,
            json!({"title": "出張（修正）"}),
            target.rev,
            None,
        )
        .await
        .unwrap();
    let fsm = FsmBody {
        states: vec!["draft".into(), "submitted".into(), "approved".into()],
        transitions: vec![FsmTransition {
            from: "draft".into(),
            to: "submitted".into(),
            actor: PolicyExpr::FieldCmp {
                field: "applicant".into(),
                op: CmpOp::Eq,
                value: PolicyOperand::UserId,
            },
        }],
    };
    let moved = store
        .transition_record(
            &alice,
            expense,
            target.id,
            "submitted",
            up.rev,
            &fsm,
            "status",
            None,
        )
        .await
        .unwrap();
    assert_eq!(moved.data["status"], json!("submitted"));
    assert_eq!(moved.data["title"], json!("出張（修正）"));
    let revs = store
        .list_revisions(&alice, expense, target.id, None, 10, None)
        .await
        .unwrap();
    let kinds: Vec<&str> = revs.iter().map(|r| r.change_kind.as_str()).collect();
    assert_eq!(kinds, vec!["transition", "update", "create"]);
    assert!(
        revs[2].patch.iter().any(|p| p.field == "title"),
        "v1 の差分も key で読める"
    );
    // amount は経理以外にはマスクされる（差分の値は伏せる）。
    assert!(revs[2]
        .patch
        .iter()
        .filter(|p| p.field == "amount")
        .all(|p| p.new.is_null()));

    // lookup: 参照先（移行済み）の値を key で射影する。
    let orders = store
        .list_records(
            &alice,
            order,
            &ListRecordsOptions {
                limit: 10,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(orders.items[0].data["cust_name"], json!("山田商事"));

    // スキーマ改訂（additive）も通り、新フィールドは next_field_id から採番される。
    let t = store.get_table(&alice, expense, None).await.unwrap();
    let mut next = t.schema.clone();
    next.fields.push(FieldDef::new("note", FieldType::Text));
    let up = store
        .update_table_schema(&alice, expense, next, None, None)
        .await
        .unwrap();
    assert_eq!(up.schema.field("note").unwrap().id, 21);
}

/// `data_index_state` のうち、key の列の値索引（text/num）の状態。
async fn value_index_state(pool: &PgPool, tenant: &str, table: Uuid, field_id: u16) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT s.state FROM data_index_state s \
         JOIN data_table t ON t.tenant_int = s.tenant_int AND t.table_int = s.table_int \
         WHERE t.tenant_id = $1 AND t.id = $2 AND s.field_id = $3 AND s.index_table IN (1, 2)",
    )
    .bind(tenant)
    .bind(table)
    .bind(i16::try_from(field_id).unwrap())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// アップグレード経路（監査 B1-1）: v1 の row_policy が**索引の無い列**を参照していても、移行で
/// その列が indexed に引き上げられてバックフィルが積まれ、索引経路で読め、表示名の変更を含む
/// スキーマ改訂が 422 にならない。
#[tokio::test]
async fn legacy_row_policy_on_unindexed_field_is_promoted_on_upgrade() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let legacy = json!({
        "fields": [
            { "name": "title", "type": "text" },
            { "name": "applicant", "type": "user_ref" }
        ],
        "row_policy": { "read": { "field_cmp": {
            "field": "applicant", "op": "eq", "value": "user_id" } } }
    });
    let t = seed_legacy_table(
        &pool,
        &tenant,
        "legacy_policy",
        &legacy,
        &[
            ("alice", json!({"title": "a1", "applicant": "alice"})),
            ("alice", json!({"title": "a2", "applicant": "alice"})),
            ("bob", json!({"title": "b1", "applicant": "bob"})),
        ],
        None,
    )
    .await;

    // 初回アクセスで遅延移行＋台帳初期化（以前はここで 422 になり、テーブルが使えなかった）。
    let got = store.get_table(&alice, t, None).await.unwrap();
    let applicant = got.schema.field("applicant").unwrap();
    assert!(
        applicant.indexed,
        "row_policy の参照列は indexed に引き上がる"
    );
    assert!(
        !got.schema.field("title").unwrap().indexed,
        "参照されない列は触らない"
    );
    assert_eq!(
        value_index_state(&pool, &tenant, t, applicant.id).await,
        vec!["building".to_string()],
        "既存レコードがあるのでバックフィル待ち"
    );
    store.backfill_table_index(&tenant, t).await.unwrap();
    assert_eq!(
        value_index_state(&pool, &tenant, t, applicant.id).await,
        vec!["active".to_string()],
        "バックフィル後は索引経路（compile_index の active 集合）で評価される"
    );

    // 索引経路で読める: 行述語どおり alice は 2 件・bob は 1 件。
    let list = |c: AuthContext| {
        let store = store.clone();
        async move {
            store
                .list_records(
                    &c,
                    t,
                    &ListRecordsOptions {
                        limit: 50,
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap()
                .items
                .len()
        }
    };
    assert_eq!(list(alice.clone()).await, 2);
    assert_eq!(list(bob.clone()).await, 1);

    // 表示名の変更（スキーマ改訂）が通る。
    let mut next = got.schema.clone();
    next.fields[0].display_name = "件名".into();
    let up = store
        .update_table_schema(&alice, t, next, None, None)
        .await
        .unwrap();
    assert_eq!(up.schema.field("title").unwrap().display_name, "件名");
    assert_eq!(list(alice).await, 2);
}

/// 3 層形式で台帳が未初期化のテーブル（0087 が台帳を作り直させた等）でも、台帳の初期化で同じく
/// row_policy の参照列を indexed に引き上げ、スキーマの版を進める（監査 B1-1）。
#[tokio::test]
async fn ledger_init_promotes_row_policy_fields() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");
    let mut owner = FieldDef::new("applicant", FieldType::UserRef);
    owner.indexed = true;
    let mut s = schema(vec![FieldDef::new("title", FieldType::Text), owner]);
    s.row_policy = Some(
        serde_json::from_value(json!({ "read": { "field_cmp": {
            "field": "applicant", "op": "eq", "value": "user_id" } } }))
        .unwrap(),
    );
    let created = store
        .create_table(
            &alice,
            NewDataTable {
                name: "ledger_policy".into(),
                schema: s,
            },
            None,
        )
        .await
        .unwrap();
    store
        .create_record(
            &alice,
            created.id,
            json!({"title": "x", "applicant": "alice"}),
            None,
        )
        .await
        .unwrap();
    // 旧規則で保存されたスキーマ（参照列が indexed でない）と、台帳未初期化を再現する。
    let mut stale = created.schema.clone();
    stale.fields[1].indexed = false;
    sqlx::query(
        "UPDATE data_table SET schema = $3, pivot_index_init = false \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(&tenant)
    .bind(created.id)
    .bind(sqlx::types::Json(&stale))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "DELETE FROM data_index_state s USING data_table t \
         WHERE t.tenant_int = s.tenant_int AND t.table_int = s.table_int \
           AND t.tenant_id = $1 AND t.id = $2",
    )
    .bind(&tenant)
    .bind(created.id)
    .execute(&pool)
    .await
    .unwrap();

    let got = store.get_table(&alice, created.id, None).await.unwrap();
    assert!(got.schema.field("applicant").unwrap().indexed);
    assert!(got.schema_version > created.schema_version, "版が進む");
    store
        .backfill_table_index(&tenant, created.id)
        .await
        .unwrap();
    let applicant_id = got.schema.field("applicant").unwrap().id;
    assert_eq!(
        value_index_state(&pool, &tenant, created.id, applicant_id).await,
        vec!["active".to_string()]
    );
    let mut next = got.schema.clone();
    next.fields[0].display_name = "件名".into();
    store
        .update_table_schema(&alice, created.id, next, Some(got.schema_version), None)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 受け入れ条件 6: record_int は外へ出さない（negative test）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn record_int_never_leaks_to_responses_audit_outbox_or_errors() {
    let Some(base) = setup().await else { return };
    // 識別しやすい桁（13 桁）へ進める。新しいセッションはこの値以降からキャッシュを取る。
    sqlx::query(
        "SELECT setval('data_record_int_seq', \
           greatest((SELECT last_value FROM data_record_int_seq), 8100000000000) + 1000)",
    )
    .execute(&base)
    .await
    .unwrap();
    base.close().await;
    let pool = setup().await.unwrap();
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");

    let mut status = FieldDef::new("status", FieldType::Select);
    status.options = vec!["draft".into(), "submitted".into()];
    status.indexed = true;
    let mut code = FieldDef::new("code", FieldType::Text);
    code.unique = true;
    let mut sch = schema(vec![FieldDef::new("title", FieldType::Text), status, code]);
    sch.status_field = Some("status".into());
    let table = store
        .create_table(
            &c,
            NewDataTable {
                name: "leak".into(),
                schema: sch,
            },
            None,
        )
        .await
        .unwrap();

    let mut outputs: Vec<String> = Vec::new();
    outputs.push(serde_json::to_string(&table).unwrap());
    let a = store
        .create_record(
            &c,
            table.id,
            json!({"title": "a", "status": "draft", "code": "C1"}),
            None,
        )
        .await
        .unwrap();
    let b = store
        .create_record(
            &c,
            table.id,
            json!({"title": "b", "status": "draft", "code": "C2"}),
            None,
        )
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&a).unwrap());
    let a2 = store
        .update_record(&c, table.id, a.id, json!({"title": "a2"}), 1, None)
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&a2).unwrap());
    outputs.push(
        serde_json::to_string(&store.get_record(&c, table.id, b.id, None).await.unwrap()).unwrap(),
    );
    let page = store
        .list_records(
            &c,
            table.id,
            &ListRecordsOptions {
                limit: 50,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&page.items).unwrap());
    let q = store
        .run_query(&c, table.id, &DataQuery::default(), None)
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&q).unwrap());
    let revs = store
        .list_revisions(&c, table.id, a.id, None, 10, None)
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&revs).unwrap());
    let fsm = FsmBody {
        states: vec!["draft".into(), "submitted".into()],
        transitions: vec![FsmTransition {
            from: "draft".into(),
            to: "submitted".into(),
            actor: PolicyExpr::Public,
        }],
    };
    let t = store
        .transition_record(
            &c,
            table.id,
            a.id,
            "submitted",
            a2.rev,
            &fsm,
            "status",
            None,
        )
        .await
        .unwrap();
    outputs.push(serde_json::to_string(&t).unwrap());
    outputs.push(serde_json::to_string(&store.list_tables(&c, 50).await.unwrap()).unwrap());
    // エラー文言（rev 競合・unique 違反・不存在・入力不正・不正なフィルタ）。
    let errs = [
        store
            .update_record(&c, table.id, b.id, json!({"title": "x"}), 99, None)
            .await
            .unwrap_err(),
        store
            .create_record(&c, table.id, json!({"title": "dup", "code": "C2"}), None)
            .await
            .unwrap_err(),
        store
            .get_record(&c, table.id, Uuid::new_v4(), None)
            .await
            .unwrap_err(),
        store
            .create_record(&c, table.id, json!({"nope": 1}), None)
            .await
            .unwrap_err(),
        store
            .delete_record(&c, table.id, b.id, 42, None)
            .await
            .unwrap_err(),
    ];
    for e in &errs {
        outputs.push(e.to_string());
    }

    let ints: Vec<i64> = sqlx::query_scalar(
        "SELECT record_int FROM data_record WHERE tenant_id = $1 AND table_id = $2",
    )
    .bind(&tenant)
    .bind(table.id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ints.len(), 2, "全レコードに record_int が採番される");
    assert!(ints.iter().all(|i| *i > 8_100_000_000_000), "{ints:?}");
    let (tenant_int, table_int): (i32, i64) = sqlx::query_as(
        "SELECT tenant_int, table_int FROM data_table WHERE tenant_id = $1 AND id = $2",
    )
    .bind(&tenant)
    .bind(table.id)
    .fetch_one(&pool)
    .await
    .unwrap();

    // 監査ログ・outbox（SSE / workflow トリガの配信元）も検査対象に含める。
    let audits: Vec<String> = sqlx::query_scalar(
        "SELECT action || ' ' || object_type || ' ' || object_id || ' ' || coalesce(metadata::text, '') \
         FROM audit_log WHERE tenant_id = $1",
    )
    .bind(&tenant)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!audits.is_empty(), "監査が記録されていること");
    outputs.extend(audits);
    let outbox: Vec<String> =
        sqlx::query_scalar("SELECT payload::text FROM storage_event_outbox WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        !outbox.is_empty(),
        "遷移イベントが outbox に積まれていること"
    );
    outputs.extend(outbox);

    let revs_seen = [a.rev, a2.rev, b.rev, t.rev];
    for out in &outputs {
        for name in ["record_int", "tenant_int", "table_int"] {
            assert!(!out.contains(name), "{name} が外部に出ている: {out}");
        }
        for i in &ints {
            assert!(
                !out.contains(&i.to_string()),
                "record_int {i} が外部に出ている: {out}"
            );
        }
        let leaks = int_leaks(out, table_int, &revs_seen);
        assert!(
            leaks.is_empty(),
            "table_int {table_int} が外部に出ている（{leaks:?}）: {out}"
        );
        let _ = tenant_int;
    }
}

/// 値が小さな整数になりうる正当な列（表示順・rev・スキーマ版・配信の連番。フィールド ID は
/// `fields` の中の `id` だけ）。table_int はグローバル連番で、テーブルの少ない DB では 16 から
/// 振られるフィールド ID などと偶然同じ値になる（#1516）。これらの列に同じ値があっても漏洩と
/// みなさない。
const SMALL_COUNTER_KEYS: [&str; 4] = ["order", "rev", "schema_version", "snapshot_seq"];

/// `out` の中で `needle`（内部整数キー）と同じ値が出ている箇所を返す（空なら漏れていない）。
///
/// - JSON の数値: `SMALL_COUNTER_KEYS`・フィールド ID 以外の列に同じ値があれば漏洩。
/// - JSON の文字列・JSON 以外の文（エラー文言・監査の見出し）: 独立した数字列が同じなら漏洩。
///   ただし文の中の数字がテストで観測した rev（`explained`）と一致するときは区別できないので除く。
///   UUID・時刻の一部（英数字・`-`・`:`・`.` に隣接する数字列）は数とみなさない。
fn int_leaks(out: &str, needle: i64, explained: &[i64]) -> Vec<String> {
    // `key` は値の列名、`parent` はその列を持つオブジェクトの列名（配列の要素は配列の列名）。
    fn walk(
        v: &Value,
        key: Option<&str>,
        parent: Option<&str>,
        needle: i64,
        hits: &mut Vec<String>,
    ) {
        match v {
            Value::Number(n) if n.as_i64() == Some(needle) => {
                let counter = key.is_some_and(|k| SMALL_COUNTER_KEYS.contains(&k))
                    || (key == Some("id") && parent == Some("fields"));
                if !counter {
                    hits.push(format!("数値 {}: {n}", key.unwrap_or("-")));
                }
            }
            Value::String(s) if number_tokens(s).contains(&needle) => {
                hits.push(format!("文字列 {}: {s}", key.unwrap_or("-")));
            }
            Value::Array(items) => items
                .iter()
                .for_each(|i| walk(i, key, parent, needle, hits)),
            Value::Object(map) => map
                .iter()
                .for_each(|(k, v)| walk(v, Some(k.as_str()), key, needle, hits)),
            _ => {}
        }
    }
    let mut hits = Vec::new();
    // 監査の行は「見出し（文）＋ metadata（JSON）」の形なので、JSON の部分を分けて読む。
    let (text, json) = match serde_json::from_str::<Value>(out) {
        Ok(v) => ("", Some(v)),
        Err(_) => match out.find('{') {
            Some(i) => match serde_json::from_str::<Value>(&out[i..]) {
                Ok(v) => (&out[..i], Some(v)),
                Err(_) => (out, None),
            },
            None => (out, None),
        },
    };
    if let Some(v) = json {
        walk(&v, None, None, needle, &mut hits);
    }
    if number_tokens(text).contains(&needle) && !explained.contains(&needle) {
        hits.push(format!("文: {text}"));
    }
    hits
}

/// 文の中の独立した数字列（前後が英数字・`-`・`:`・`.` でないもの）。
fn number_tokens(s: &str) -> Vec<i64> {
    let glued = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || "-:.".contains(c));
    let chars: Vec<char> = s.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let before = start.checked_sub(1).map(|j| chars[j]);
        if !glued(before) && !glued(chars.get(i).copied()) {
            let digits: String = chars[start..i].iter().collect();
            if let Ok(n) = digits.parse() {
                tokens.push(n);
            }
        }
    }
    tokens
}

#[test]
fn int_leak_check_ignores_coincidences_and_catches_leaks() {
    // 正当な小さな数（フィールド ID・表示順・rev）と同じ値でも漏洩とみなさない（#1516 の誤検知）。
    let table = r#"{"id":"72d3c46b-17ba-407e-9e4f-0b77eda3fb01","schema":{"fields":[{"id":16,"order":0},{"id":17,"order":1}]},"schema_version":1,"created_at":"2026-12-04T10:36:54.478595Z"}"#;
    for n in [0, 1, 4, 12, 16, 17, 36, 2026] {
        assert!(int_leaks(table, n, &[]).is_empty(), "{n}");
    }
    let audit = r#"data.record.update data_record 2b502a57-3d24-4637-9d2c-81153a4851d2 {"rev": 2, "table_id": "f0996d54-060e-428e-9cdc-c5d137988b28"}"#;
    assert!(int_leaks(audit, 2, &[]).is_empty());
    assert!(int_leaks("競合しています: rev が一致しません（現在 1）", 1, &[1]).is_empty());
    // 漏洩は列名・位置・形を問わず拾う。
    for leak in [
        r#"{"fields":[{"id":16}],"t":17}"#,
        r#"{"table":{"id":17}}"#,
        r#"{"cursor":"17"}"#,
        r#"{"next":"t 17 r 3"}"#,
        r#"[{"rev":1,"partition":17}]"#,
        r#"data.record.create data_record 17 {"table_id": "x"}"#,
        r#"data.record.create data_record x {"meta": {"k": 17}}"#,
        "対象が見つかりません（17）",
    ] {
        assert!(!int_leaks(leak, 17, &[1]).is_empty(), "{leak}");
    }
}

// ---------------------------------------------------------------------------
// 内部整数キーのレジストリ（tenant_int は不変・table_int はグローバル一意）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn internal_keys_are_registered_and_consistent() {
    let Some(pool) = setup().await else { return };
    let store = store_with(pool.clone());
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");
    let mut tables = Vec::new();
    for n in ["a", "b"] {
        let t = store
            .create_table(
                &c,
                NewDataTable {
                    name: n.into(),
                    schema: schema(vec![FieldDef::new("title", FieldType::Text)]),
                },
                None,
            )
            .await
            .unwrap();
        store
            .create_record(&c, t.id, json!({"title": n}), None)
            .await
            .unwrap();
        tables.push(t.id);
    }
    let rows: Vec<(i32, i64)> = sqlx::query_as(
        "SELECT tenant_int, table_int FROM data_table WHERE tenant_id = $1 ORDER BY table_int",
    )
    .bind(&tenant)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, rows[1].0, "同一テナントは同じ tenant_int");
    assert_ne!(rows[0].1, rows[1].1, "table_int はテーブルごとに一意");
    let placement: i32 =
        sqlx::query_scalar("SELECT tenant_int FROM tenant_placement WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(placement, rows[0].0, "tenant_int は配置レジストリの値");
    // data_record の内部キーは所属テーブルと一致する（索引テーブルの前提）。
    let mismatched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM data_record r JOIN data_table t \
           ON t.tenant_id = r.tenant_id AND t.id = r.table_id \
         WHERE r.tenant_id = $1 AND (r.tenant_int <> t.tenant_int OR r.table_int <> t.table_int)",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(mismatched, 0);
    // 冪等: 再度の ensure は同じ値（再採番しない）。
    let mut conn = pool.acquire().await.unwrap();
    let again = storage::tenant::ensure_placement(&mut conn, &tenant)
        .await
        .unwrap();
    assert_eq!(again.tenant_int, placement);
}
