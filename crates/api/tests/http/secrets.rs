//! シークレットの HTTP の口の権限（実 Postgres・OpenFGA）。操作ごとの表は `crates/secrets/tests/secret_permissions_it.rs`。

use super::*;
use fga_store::FgaStore;
use serde_json::json;

#[path = "../../../storage/tests/permission_matrix/fga_store.rs"]
mod fga_store;

/// 使えるだけの人は、情報は読めるが、差し替え・宛先の変更・削除は 403 で、自分の一覧にも出ない。
#[tokio::test]
async fn someone_who_can_only_use_a_secret_cannot_manage_it_over_http() {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let Some(fga) = FgaStore::open().await else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let store = Arc::new(secrets::SecretStore::new(
        pool.clone(),
        Arc::clone(&fga.authz),
        Arc::new(secrets::LocalKeyFileProvider::from_bytes([7u8; 32])),
    ));

    // 片付けるのは、登録した行だけ（テナント `default` はほかのテストと共有）。
    let cleanup = async {
        sqlx::query("DELETE FROM secret WHERE tenant_id = 'default' AND name = ANY($1)")
            .bind([format!("theirs-{suffix}"), format!("mine-{suffix}")])
            .execute(&pool)
            .await
            .unwrap();
    };
    fga.run(manage_as_a_mere_user(store, suffix.clone()), cleanup)
        .await;
}

/// 応答に出てよい項目のすべて。項目が増えたら（平文など）一致しなくなる。
fn visible(secret: &secrets::SecretMeta) -> serde_json::Value {
    json!({
        "id": secret.id,
        "name": secret.name,
        "owner": secret.owner,
        "allowed_hosts": secret.allowed_hosts,
        "version": secret.version,
        "created_at": secret.created_at,
        "updated_at": secret.updated_at,
    })
}

async fn manage_as_a_mere_user(store: Arc<secrets::SecretStore>, suffix: String) {
    // 同じ組織のほかの人が登録し、呼ぶ人には使う権限だけを渡す。
    let me = session_record(now() + 3600, None, "csrf").principal;
    let mut host = me.clone();
    host.id = format!("host-{suffix}");
    let host = authz::AuthContext::new(
        host,
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    );
    let theirs = store
        .create(
            &host,
            secrets::NewSecret {
                name: format!("theirs-{suffix}"),
                plaintext: b"original-value".to_vec(),
                allowed_hosts: vec!["api.example.com".into()],
            },
            None,
        )
        .await
        .unwrap();
    store
        .grant_can_use(&host, theirs.id, &host.ns().user(&me.id), None)
        .await
        .unwrap();

    let mut state = state_with(store_with_valid_session().await, None);
    state.secrets = Some(Arc::clone(&store));
    let app = build_router(state);
    let uri = format!("/secrets/{}", theirs.id);

    let (status, body) = get_with_session(app.clone(), &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, visible(&theirs));
    for (method, uri, body) in [
        (
            "PUT",
            uri.clone(),
            Some(json!({ "value": "replaced-value" })),
        ),
        (
            "PATCH",
            format!("{uri}/binding"),
            Some(json!({ "allowed_hosts": ["other.example.com"] })),
        ),
        ("DELETE", uri.clone(), None),
    ] {
        let (status, body) = send_with_session(app.clone(), method, &uri, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
    }
    let kept = store.get_meta(&host, theirs.id, None).await.unwrap();
    assert_eq!(visible(&kept), visible(&theirs));

    // 自分で登録したものだけが一覧に出て、管理もできる。
    let name = format!("mine-{suffix}");
    let new =
        json!({ "name": name, "value": "my-own-value", "allowed_hosts": ["api.example.com"] });
    let (status, created) = send_with_session(app.clone(), "POST", "/secrets", Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id: uuid::Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let caller = authz::AuthContext::new(
        me.clone(),
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    );
    let mine = store.get_meta(&caller, id, None).await.unwrap();
    assert_eq!((&mine.name, &mine.owner), (&name, &me.id));
    assert_eq!(created, visible(&mine));

    let (status, list) = get_with_session(app.clone(), "/secrets").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().unwrap();
    assert!(items.contains(&visible(&mine)), "{list}");
    assert!(items.iter().all(|s| s["id"] != json!(theirs.id)), "{list}");
    let (status, _) = send_with_session(app, "DELETE", &format!("/secrets/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
