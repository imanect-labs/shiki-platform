//! 最初の管理者の作成（[`super`]）を、実 Postgres・メモリの認可・偽の Keycloak で確かめる。

use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use async_trait::async_trait;
use authz::{AuthzError, Consistency, FgaObject, ObjectType, ReadTupleKey, Subject};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde_json::Value;

use super::*;

/// 付いている関係をメモリに持つ認可。`fail_on` の関係の書き込みと、`fail_delete` の間の削除は失敗する。
#[derive(Default)]
struct Tuples {
    held: Mutex<HashSet<(String, &'static str, String)>>,
    fail_on: Option<Relation>,
    fail_delete: bool,
}

impl Tuples {
    fn relations(&self) -> Vec<&'static str> {
        let mut r: Vec<_> = self.held.lock().unwrap().iter().map(|t| t.1).collect();
        r.sort_unstable();
        r
    }
}

fn key(s: &Subject, r: Relation, o: &FgaObject) -> (String, &'static str, String) {
    (s.as_str().to_string(), r.as_str(), o.as_str().to_string())
}

#[async_trait]
impl AuthzClient for Tuples {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
        _: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(self.held.lock().unwrap().contains(&key(s, r, o)))
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        if self.fail_on == Some(r) {
            return Err(AuthzError::StoreUnavailable("書けません".into()));
        }
        Ok(self.held.lock().unwrap().insert(key(s, r, o)))
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        if self.fail_delete {
            return Err(AuthzError::StoreUnavailable("消せません".into()));
        }
        Ok(self.held.lock().unwrap().remove(&key(s, r, o)))
    }
    async fn read_tuples(
        &self,
        _: &FgaObject,
        _: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _: &Subject,
        _: Relation,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _: &Subject,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

/// 偽の Keycloak。グループは名前を id の一部にして覚え、利用者は POST された形のまま 1 人だけ持つ。
#[derive(Default)]
struct Kc {
    groups: Mutex<Vec<(Option<String>, String)>>,
    user: Mutex<Option<Value>>,
    logged_in: AtomicBool,
    resets: Mutex<Vec<String>>,
}

impl Kc {
    fn children(&self, parent: Option<&str>) -> Json<Value> {
        let groups = self.groups.lock().unwrap();
        Json(Value::Array(
            groups
                .iter()
                .filter(|(p, _)| p.as_deref() == parent)
                .map(|(p, n)| json!({ "id": format!("{}.{n}", p.as_deref().unwrap_or("")), "name": n }))
                .collect(),
        ))
    }
    fn add(&self, parent: Option<String>, body: &Value) -> StatusCode {
        let name = body["name"].as_str().unwrap().to_string();
        self.groups.lock().unwrap().push((parent, name));
        StatusCode::CREATED
    }
}

type Shared = State<Arc<Kc>>;

async fn find_users(State(kc): Shared) -> Json<Value> {
    Json(match kc.user.lock().unwrap().clone() {
        None => json!([]),
        Some(mut u) => {
            u["id"] = json!("user-1");
            if kc.logged_in.load(Ordering::SeqCst) {
                u["requiredActions"] = json!([]);
            }
            json!([u])
        }
    })
}

async fn user_groups(State(kc): Shared) -> Json<Value> {
    let user = kc.user.lock().unwrap().clone().unwrap();
    let paths = user["groups"].as_array().cloned().unwrap_or_default();
    Json(
        paths
            .into_iter()
            .map(|p| json!({ "id": p, "name": p, "path": p }))
            .collect(),
    )
}

/// group の id（`.tenants.<tenant>.<org>`）からパスに戻して覚える。
async fn join_group(State(kc): Shared, Path((_, group)): Path<(String, String)>) -> StatusCode {
    let path = json!(group.replace('.', "/"));
    let mut user = kc.user.lock().unwrap();
    let groups = user.as_mut().unwrap()["groups"].as_array_mut().unwrap();
    if !groups.contains(&path) {
        groups.push(path);
    }
    StatusCode::NO_CONTENT
}

async fn spawn_keycloak(kc: Arc<Kc>) -> String {
    let app = Router::new()
        .route(
            "/realms/shiki/protocol/openid-connect/token",
            post(|| async { Json(json!({ "access_token": "t", "expires_in": 60 })) }),
        )
        .route(
            "/admin/realms/shiki/groups",
            get(|State(kc): Shared| async move { kc.children(None) })
                .post(|State(kc): Shared, Json(v): Json<Value>| async move { kc.add(None, &v) }),
        )
        .route(
            "/admin/realms/shiki/groups/{id}/children",
            get(|State(kc): Shared, Path(id): Path<String>| async move { kc.children(Some(&id)) })
                .post(
                    |State(kc): Shared, Path(id): Path<String>, Json(v): Json<Value>| async move {
                        kc.add(Some(id), &v)
                    },
                ),
        )
        .route(
            "/admin/realms/shiki/users",
            get(find_users).post(|State(kc): Shared, Json(v): Json<Value>| async move {
                *kc.user.lock().unwrap() = Some(v);
                StatusCode::CREATED
            }),
        )
        .route(
            "/admin/realms/shiki/users/{id}",
            get(|State(kc): Shared| async move { Json(kc.user.lock().unwrap().clone()) }).put(
                |State(kc): Shared, Json(v): Json<Value>| async move {
                    *kc.user.lock().unwrap() = Some(v);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route("/admin/realms/shiki/users/{id}/groups", get(user_groups))
        .route(
            "/admin/realms/shiki/users/{id}/groups/{group}",
            put(join_group),
        )
        .route(
            "/admin/realms/shiki/users/{id}/reset-password",
            put(|State(kc): Shared, Json(v): Json<Value>| async move {
                let password = v["value"].as_str().unwrap().to_string();
                kc.resets.lock().unwrap().push(password);
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(kc);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn auth(base: &str, tenancy: Tenancy, tenant: &str) -> AuthConfig {
    serde_json::from_value(json!({
        "issuer": format!("{base}/realms/shiki"),
        "audience": "shiki-api",
        "jwks_ttl_secs": 300,
        "scopes": "openid",
        "tenancy": tenancy,
        "tenant_id": tenant,
        "client_id": "shiki-web",
        "client_secret": "unused",
        "redirect_uri": "http://localhost/auth/callback",
        "post_logout_redirect_uri": "http://localhost/",
        "provisioner_client_id": "p",
        "provisioner_client_secret": "test-only",
    }))
    .unwrap()
}

fn admin(org: Option<&str>) -> InitialAdmin {
    InitialAdmin {
        email: "admin@example.com".into(),
        username: None,
        org: org.map(Into::into),
    }
}

fn actor() -> ClaimedActor {
    ClaimedActor {
        claimed: "ops".into(),
        source: "flag",
    }
}

async fn pool() -> Option<PgPool> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPool::connect(&url).await.expect("Postgres");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migration");
    Some(pool)
}

/// 接続しない Postgres（引数の検査だけを見るテスト用）。
fn no_db() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap()
}

async fn setup(tenant: &str) -> (Arc<Kc>, AuthConfig, reqwest::Client) {
    let kc = Arc::new(Kc::default());
    let base = spawn_keycloak(kc.clone()).await;
    let auth = auth(&base, Tenancy::Single, tenant);
    (kc, auth, reqwest::Client::new())
}

fn unique_tenant() -> String {
    format!("t-initial-{}", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn creates_the_admin_once_and_converges_on_rerun() {
    let Some(db) = pool().await else { return };
    let tenant = unique_tenant();
    let (kc, auth, client) = setup(&tenant).await;
    let fga = Tuples::default();

    let first = ensure(&db, &fga, &client, &auth, &admin(None), &actor())
        .await
        .unwrap();
    assert_eq!(
        (first.org.as_str(), first.user_id.as_str()),
        ("default", "user-1")
    );
    assert_eq!(first.username, "admin@example.com");
    assert_eq!(first.granted, ["member", "admin", "audit_viewer"]);
    let password = first.temp_password.expect("新規は一時パスワードを返す");

    // ログインで決まる組織（グループから決まる）が、権限を付けた組織と一致する。
    let groups: Vec<String> =
        serde_json::from_value(kc.user.lock().unwrap().as_ref().unwrap()["groups"].clone())
            .unwrap();
    assert_eq!(
        authz::org_group::resolve_org(&groups, &tenant, GroupLayout::TenantScopedOrLegacy)
            .as_deref(),
        Some("default")
    );

    // ログインの前の再実行は、パスワードだけを発行し直す。
    let again = ensure(&db, &fga, &client, &auth, &admin(None), &actor())
        .await
        .unwrap();
    assert!(again.granted.is_empty());
    assert_eq!(again.user_id, first.user_id);
    assert_eq!(
        kc.resets.lock().unwrap().as_slice(),
        [again.temp_password.unwrap()]
    );

    // 一度ログインした人のパスワードには触れない。
    kc.logged_in.store(true, Ordering::SeqCst);
    let after_login = ensure(&db, &fga, &client, &auth, &admin(None), &actor())
        .await
        .unwrap();
    assert_eq!(after_login.temp_password, None);
    assert_eq!(kc.resets.lock().unwrap().len(), 1);
    assert_eq!(fga.relations(), ["admin", "audit_viewer", "member"]);
    assert_eq!(
        kc.groups.lock().unwrap().len(),
        3,
        "グループは 1 度だけ作る"
    );

    // 監査: 実行のたびに 1 行・実行者の申告値・チェーンに連結・一時パスワードは残らない。
    let rows: Vec<(String, bool, Value)> = sqlx::query_as(
        "SELECT action, chained, metadata FROM audit_log WHERE tenant_id = $1 AND org = $2 ORDER BY id",
    )
    .bind(&tenant)
    .bind("default")
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|(a, chained, _)| a == "org.initial_admin.grant" && *chained));
    assert_eq!(
        rows[0].2["granted"],
        json!(["member", "admin", "audit_viewer"])
    );
    assert_eq!(rows[0].2["actor_claimed"], "ops");
    assert_eq!(rows[1].2["granted"], json!([]));
    assert!(!format!("{rows:?}").contains(&password));

    let email: String = sqlx::query_scalar(
        "SELECT email FROM directory_user WHERE tenant_id = $1 AND org = $2 AND user_id = $3",
    )
    .bind(&tenant)
    .bind("default")
    .bind("user-1")
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(email, "admin@example.com");
}

#[tokio::test]
async fn failure_removes_only_what_this_run_granted() {
    let (kc, auth, client) = setup("default").await;
    let ctx = cli_context("default", "acme").unwrap();
    let held = Tuples::default();
    // 元からあった member は、失敗しても残す。
    held.write_tuple(
        &ctx.ns().user("user-1"),
        Relation::Member,
        &ctx.ns().organization("acme"),
    )
    .await
    .unwrap();

    // 監査（Postgres）に書けない。
    let e = ensure(
        &no_db(),
        &held,
        &client,
        &auth,
        &admin(Some("acme")),
        &actor(),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{e:#}").contains("今回付けた権限を外しました"),
        "{e:#}"
    );
    assert_eq!(held.relations(), ["member"]);

    // 関係の途中で失敗した（上で作った利用者は acme の人なので、新しい利用者でやり直す）。
    *kc.user.lock().unwrap() = None;
    let partial = Tuples {
        fail_on: Some(Relation::AuditViewer),
        ..Tuples::default()
    };
    assert!(
        ensure(&no_db(), &partial, &client, &auth, &admin(None), &actor())
            .await
            .is_err()
    );
    assert!(partial.relations().is_empty());

    // 外すのにも失敗したら、残った関係の名前を出す。
    let stuck = Tuples {
        fail_delete: true,
        ..Tuples::default()
    };
    let e = ensure(&no_db(), &stuck, &client, &auth, &admin(None), &actor())
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("member・admin・audit_viewer"),
        "{e:#}"
    );
}

#[tokio::test]
async fn rejects_before_touching_anything() {
    let (kc, auth, client) = setup("default").await;
    let multi = AuthConfig {
        tenancy: Tenancy::Multi,
        ..auth.clone()
    };
    let no_tenant = AuthConfig {
        tenant_id: None,
        ..auth.clone()
    };
    let bad_email = InitialAdmin {
        email: "admin".into(),
        ..admin(None)
    };
    let blank_name = InitialAdmin {
        username: Some(" ".into()),
        ..admin(None)
    };
    let cases = [
        (&multi, admin(None)),
        (&no_tenant, admin(None)),
        (&auth, bad_email),
        (&auth, blank_name),
        (&auth, admin(Some("a/b"))),
        (&auth, admin(Some(" "))),
    ];
    for (config, who) in cases {
        let fga = Tuples::default();
        assert!(
            ensure(&no_db(), &fga, &client, config, &who, &actor())
                .await
                .is_err(),
            "{who:?}"
        );
        assert!(fga.relations().is_empty());
    }
    assert!(kc.user.lock().unwrap().is_none());
    assert!(kc.groups.lock().unwrap().is_empty());
}

/// 管理コンソールなどで先に作ってあった利用者。
fn existing_user(groups: &[&str], attributes: &Value) -> Value {
    json!({
        "username": "admin@example.com",
        "groups": groups,
        "attributes": attributes,
        "requiredActions": [],
    })
}

#[tokio::test]
async fn existing_user_joins_the_org_and_keeps_their_name() {
    let Some(db) = pool().await else { return };
    let tenant = unique_tenant();
    let (kc, auth, client) = setup(&tenant).await;
    *kc.user.lock().unwrap() = Some(existing_user(&[], &json!({ "locale": ["ja"] })));
    DirectoryStore::new(db.clone())
        .upsert_user("user-1", &tenant, "default", "old@example.com", "表示名")
        .await
        .unwrap();

    let fga = Tuples::default();
    let done = ensure(&db, &fga, &client, &auth, &admin(None), &actor())
        .await
        .unwrap();
    assert_eq!(done.granted, ["member", "admin", "audit_viewer"]);
    assert_eq!(done.temp_password, None, "先にいた人のパスワードは変えない");
    let user = kc.user.lock().unwrap().clone().unwrap();
    assert_eq!(
        user["groups"],
        json!([format!("/tenants/{tenant}/default")])
    );
    assert_eq!(
        user["attributes"],
        json!({ "locale": ["ja"], "tenant": [tenant] })
    );
    let name: String = sqlx::query_scalar(
        "SELECT display_name FROM directory_user WHERE tenant_id = $1 AND org = $2 AND user_id = $3",
    )
    .bind(&tenant)
    .bind("default")
    .bind("user-1")
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(name, "表示名");
}

#[tokio::test]
async fn existing_user_of_another_org_or_tenant_gets_nothing() {
    let (kc, auth, client) = setup("default").await;
    // 組織は名前の順で先の acme に決まるので、default に権限を付けても使えない。
    let other_org = existing_user(
        &["/tenants/default/acme"],
        &json!({ "tenant": ["default"] }),
    );
    let other_tenant = existing_user(&[], &json!({ "tenant": ["elsewhere"] }));
    for (user, message) in [(other_org, "--org acme"), (other_tenant, "elsewhere")] {
        *kc.user.lock().unwrap() = Some(user);
        let fga = Tuples::default();
        let e = ensure(&no_db(), &fga, &client, &auth, &admin(None), &actor())
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains(message), "{e:#}");
        assert!(fga.relations().is_empty());
        assert!(
            kc.groups.lock().unwrap().is_empty(),
            "Keycloak にも触らない"
        );
    }
}
