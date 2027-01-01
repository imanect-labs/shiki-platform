//! シークレットの HTTP の口の権限（実 Postgres・OpenFGA）。操作ごとの表は `crates/secrets/tests/secret_permissions_it.rs`。

use super::*;
use cleanup::{connect_openfga, with_cleanup, Cleanup};
use serde_json::json;

#[path = "../../../storage/tests/permission_matrix/cleanup.rs"]
mod cleanup;

/// 使えるだけの人は、情報は読めるが、差し替え・宛先の変更・削除は 403 で、自分の一覧にも出ない。
#[tokio::test]
async fn someone_who_can_only_use_a_secret_cannot_manage_it_over_http() {
    with_cleanup(manage_as_a_mere_user).await;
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

async fn manage_as_a_mere_user(cleanup: Cleanup) {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let Some(fga) = connect_openfga(&cleanup).await else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let store = Arc::new(secrets::SecretStore::new(
        pool.clone(),
        fga,
        Arc::new(secrets::LocalKeyFileProvider::from_bytes([7u8; 32])),
    ));

    // 呼ぶ人も、登録する同じ組織の人も、このテストだけの人にする（テナント `default` はほかのテストと共有）。
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let mut session = session_record(now() + 3600, None, "csrf");
    session.principal.id = format!("me-{suffix}");
    let person = |id: String| {
        let mut principal = session.principal.clone();
        principal.id = id;
        let tenant = authz::TenantId::parse("default").unwrap();
        authz::AuthContext::new(principal, "acme".into(), tenant)
    };
    let me = person(format!("me-{suffix}"));
    let host = person(format!("host-{suffix}"));
    let (theirs_name, name) = (format!("theirs-{suffix}"), format!("mine-{suffix}"));
    let names = [theirs_name.clone(), name.clone()];
    cleanup.add("シークレットの行", async move {
        sqlx::query("DELETE FROM secret WHERE tenant_id = 'default' AND name = ANY($1)")
            .bind(names)
            .execute(&pool)
            .await
            .unwrap();
    });
    let sessions = Arc::new(MemorySessionStore::new());
    sessions
        .put("default", "sid-valid", &session, Duration::from_secs(3600))
        .await
        .unwrap();

    // ほかの人が登録し、呼ぶ人には使う権限だけを渡す。
    let theirs = store
        .create(
            &host,
            secrets::NewSecret {
                name: theirs_name,
                plaintext: b"original-value".to_vec(),
                allowed_hosts: vec!["api.example.com".into()],
            },
            None,
        )
        .await
        .unwrap();
    store
        .grant_can_use(&host, theirs.id, &me.subject(), None)
        .await
        .unwrap();

    let mut state = state_with(sessions, None);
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

    // 一覧に出るのは自分で登録したものだけで、管理もできる。
    let (status, list) = get_with_session(app.clone(), "/secrets").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!({ "items": [] }));
    let new =
        json!({ "name": name, "value": "my-own-value", "allowed_hosts": ["api.example.com"] });
    let (status, created) = send_with_session(app.clone(), "POST", "/secrets", Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id: uuid::Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let mine = store.get_meta(&me, id, None).await.unwrap();
    assert_eq!((&mine.name, &mine.owner), (&name, &me.principal().id));
    assert_eq!(created, visible(&mine));

    let (status, list) = get_with_session(app.clone(), "/secrets").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!({ "items": [visible(&mine)] }));
    let (status, _) = send_with_session(app, "DELETE", &format!("/secrets/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
