//! シークレットの HTTP の口の権限（実 Postgres・OpenFGA）。操作ごとの表は `crates/secrets/tests/secret_permissions_it.rs`。

use super::*;
use serde_json::json;

/// 使えるだけの人は、情報は読めるが、差し替え・宛先の変更・削除は 403 で、自分の一覧にも出ない。
#[tokio::test]
async fn someone_who_can_only_use_a_secret_cannot_manage_it_over_http() {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return;
    };
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let fga: Arc<dyn AuthzClient> = Arc::new(
        authz::client::OpenFgaClient::connect(
            reqwest::Client::new(),
            &authz::client::OpenFgaConfig {
                base_url,
                store_name: format!("secrets-http-{suffix}"),
            },
            &authz::model::default_model(),
        )
        .await
        .unwrap(),
    );
    let store = Arc::new(secrets::SecretStore::new(
        pool.clone(),
        Arc::clone(&fga),
        Arc::new(secrets::LocalKeyFileProvider::from_bytes([7u8; 32])),
    ));

    // 途中で落ちても、登録した行を消してから落とす（テナント `default` はほかのテストと共有）。
    let outcome = tokio::spawn(manage_as_a_mere_user(store, suffix.clone())).await;
    sqlx::query("DELETE FROM secret WHERE tenant_id = 'default' AND name = ANY($1)")
        .bind([format!("theirs-{suffix}"), format!("mine-{suffix}")])
        .execute(&pool)
        .await
        .unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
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
    assert_eq!(kept.version, theirs.version);
    assert_eq!(kept.allowed_hosts, theirs.allowed_hosts);
    assert_eq!(kept.updated_at, theirs.updated_at);

    // 自分で登録したものだけが一覧に出て、管理もできる。
    let new = json!({ "name": format!("mine-{suffix}"), "value": "my-own-value" });
    let (status, mine) = send_with_session(app.clone(), "POST", "/secrets", Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{mine}");
    let mine = mine["id"].as_str().unwrap().to_owned();
    let (status, list) = get_with_session(app.clone(), "/secrets").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let ids: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&mine.as_str()), "{list}");
    assert!(!ids.contains(&theirs.id.to_string().as_str()), "{list}");
    let (status, _) = send_with_session(app, "DELETE", &format!("/secrets/{mine}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
