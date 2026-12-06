use super::*;

#[tokio::test]
async fn duplicate_cn_groups_are_separate_and_memberof_restores_their_parent() {
    let Some((state, ctx, fixture)) = fixture().await else {
        return;
    };
    let app = build_router(state.clone());
    let base = "/org-admin/directory";
    let input = json!({"connection_url":"ldaps://ad.example.test:636","users_dn":"OU=Users,DC=example","groups_dn":"OU=Groups,DC=example","bind_dn":"CN=reader,DC=example","bind_password":"test-secret","preserve_group_inheritance":true});
    assert_eq!(
        call(&app, "PUT", &format!("{base}/connection"), input)
            .await
            .0,
        StatusCode::OK
    );
    let parent = "CN=Parent,OU=Groups,DC=example";
    let sources = {
        let mut kc = fixture.lock().unwrap();
        let mapper = kc
            .components
            .iter()
            .find(|c| c["providerId"] == "shiki-ad-guid-group-mapper")
            .unwrap();
        assert_eq!(
            mapper["config"]["group.name.ldap.attribute"][0],
            "objectGUID"
        );
        assert_eq!(mapper["config"]["preserve.group.inheritance"][0], "false");
        assert_eq!(
            mapper["config"]["mapped.group.attributes"][0],
            "cn,distinguishedName,memberOf"
        );
        assert_eq!(
            mapper["config"]["user.roles.retrieve.strategy"][0],
            "LOAD_GROUPS_BY_MEMBER_ATTRIBUTE_RECURSIVELY"
        );
        let root = kc
            .groups
            .iter()
            .find(|g| g["path"] == format!("/tenants/default/{}/ad-guid-v1", ctx.org()))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let p = kc.add_group(
            Some(&root),
            &uuid::Uuid::new_v4().to_string(),
            json!({"cn":["Parent"],"distinguishedName":[parent]}),
        );
        let mut ids = vec![p];
        for ou in ["East", "West"] {
            let dn = format!("CN=Sales,OU={ou},OU=Groups,DC=example");
            ids.push(kc.add_group(Some(&root),&uuid::Uuid::new_v4().to_string(),json!({"cn":["Sales"],"distinguishedName":[dn],"memberOf":["cn=parent,ou=groups,dc=EXAMPLE"]})));
        }
        ids
    };
    let op = api::directory_admin::submit_sync(&state, &ctx, uuid::Uuid::new_v4(), None)
        .await
        .unwrap();
    api::directory_admin::process(&state, &ctx, op.id)
        .await
        .unwrap();
    let groups = state
        .directory
        .admin()
        .groups_for_plan(&ctx, None, false)
        .await
        .unwrap();
    assert_eq!(groups.len(), 3);
    let sales: Vec<_> = groups.iter().filter(|g| g.name == "Sales").collect();
    assert_eq!(sales.len(), 2);
    assert_ne!(sales[0].id, sales[1].id);
    assert_ne!(sales[0].claim_path, sales[1].claim_path);
    assert!(sales
        .iter()
        .all(|g| uuid::Uuid::parse_str(g.claim_path.rsplit('/').next().unwrap()).is_ok()));
    assert!(sales
        .iter()
        .all(|g| g.parent_ids == vec![sources[0].clone()]));
    let (_, plan) = call(
        &app,
        "POST",
        &format!("{base}/auto-plan"),
        json!({"hierarchy":"ou"}),
    )
    .await;
    assert_eq!(plan["group_count"], 3);
    assert_eq!(
        plan["sources"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["name"] == "Sales")
            .count(),
        2
    );
}

#[tokio::test]
async fn already_stopped_worker_does_not_claim_pending_operations() {
    let Some((state, ctx, fixture)) = fixture().await else {
        return;
    };
    let op = api::directory_admin::submit_sync(&state, &ctx, uuid::Uuid::new_v4(), None)
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        api::directory_admin::run(
            state.clone(),
            std::future::ready(()),
            Duration::from_millis(10),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        state
            .directory
            .admin()
            .operation(&ctx, op.id)
            .await
            .unwrap()
            .state,
        "pending"
    );
    assert!(fixture.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn old_identity_format_requires_confirmation_and_does_not_transfer_bindings_to_a_reused_id() {
    let Some((state, ctx, fixture)) = fixture().await else {
        return;
    };
    let app = build_router(state.clone());
    let base = "/org-admin/directory";
    let mut input = json!({"connection_url":"ldaps://ad.example.test:636","users_dn":"OU=Users,DC=example","groups_dn":"OU=Groups,DC=example","bind_dn":"CN=reader,DC=example","bind_password":"test-secret"});
    assert_eq!(
        call(&app, "PUT", &format!("{base}/connection"), input.clone())
            .await
            .0,
        StatusCode::OK
    );
    let identity = uuid::Uuid::new_v4().to_string();
    let path = format!("/tenants/default/{}/ad-guid-v1/{identity}", ctx.org());
    let group:storage::directory::admin::AdGroup = serde_json::from_value(json!({"id":"reused-id","name":identity,"claim_path":path,"distinguished_name":"CN=Old,OU=Groups,DC=example","ou_path":["Groups"],"parent_ids":[],"role_ids":[],"mapping_version":0})).unwrap();
    state
        .directory
        .admin()
        .cache_group(&ctx, &group)
        .await
        .unwrap();
    let role = format!("{}legacy", storage::directory::admin::role_id_prefix(&ctx));
    let request = serde_json::from_value(json!({"idempotency_key":uuid::Uuid::new_v4(),"roles":[{"id":role,"label":"Protected role","parent_id":null,"expected_version":0}],"mappings":[{"group_id":group.id,"role_ids":[role],"expected_version":0}]})).unwrap();
    let op = api::directory_admin::submit(&state, &ctx, &request, None)
        .await
        .unwrap();
    api::directory_admin::process(&state, &ctx, op.id)
        .await
        .unwrap();
    {
        let mut kc = fixture.lock().unwrap();
        let provider = kc
            .components
            .iter_mut()
            .find(|c| c["providerId"] == "ldap")
            .unwrap();
        provider["config"]["shiki.groupIdentity"] = json!(["cn-v0"]);
        let mapper = kc
            .components
            .iter_mut()
            .find(|c| c["providerId"] == "shiki-ad-guid-group-mapper")
            .unwrap();
        mapper["providerId"] = json!("group-ldap-mapper");
        mapper["config"]["group.name.ldap.attribute"] = json!(["cn"]);
        let root = kc
            .groups
            .iter()
            .find(|g| g["path"] == format!("/tenants/default/{}/ad-guid-v1", ctx.org()))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        kc.add_group(Some(&root),&identity,json!({"cn":["Different group"],"distinguishedName":["CN=Different,OU=Groups,DC=example"]}));
        kc.groups.last_mut().unwrap()["id"] = json!("reused-id");
    }
    assert_eq!(
        call(&app, "PUT", &format!("{base}/connection"), input.clone())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        state
            .directory
            .admin()
            .mapped_roles(&ctx, std::slice::from_ref(&path))
            .await
            .unwrap(),
        vec![role]
    );
    input["identity_reset_confirmed"] = json!(true);
    assert_eq!(
        call(&app, "PUT", &format!("{base}/connection"), input)
            .await
            .0,
        StatusCode::OK
    );
    {
        let mut kc = fixture.lock().unwrap();
        assert!(!kc.groups.iter().any(|g| g["id"] == "reused-id"));
        let root = kc
            .groups
            .iter()
            .find(|g| g["path"] == format!("/tenants/default/{}/ad-guid-v1", ctx.org()))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        kc.add_group(Some(&root),&identity,json!({"cn":["Different group"],"distinguishedName":["CN=Different,OU=Groups,DC=example"]}));
    }
    let op = api::directory_admin::submit_sync(&state, &ctx, uuid::Uuid::new_v4(), None)
        .await
        .unwrap();
    api::directory_admin::process(&state, &ctx, op.id)
        .await
        .unwrap();
    let groups = state
        .directory
        .admin()
        .groups_for_plan(&ctx, None, false)
        .await
        .unwrap();
    assert_ne!(groups[0].id, "reused-id");
    assert_eq!(groups[0].name, "Different group");
    assert!(groups[0].role_ids.is_empty());
    assert!(state
        .directory
        .admin()
        .mapped_roles(&ctx, &[path])
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn role_container_rejects_ldap_mappers_below_a_provider() {
    let Some((state, ctx, fixture)) = fixture().await else {
        return;
    };
    let sdk =
        api::keycloak_admin::KeycloakAdmin::from_config(&state.http, &state.config.auth).unwrap();
    let path = format!("/__shiki_roles/{}/{}", ctx.tenant_id(), ctx.org());
    {
        let mut kc = fixture.lock().unwrap();
        kc.components.push(json!({"id":"external-ldap", "parentId":"realm-id", "providerId":"ldap", "providerType":"org.keycloak.storage.UserStorageProvider"}));
        kc.components.push(json!({"id":"external-groups", "parentId":"external-ldap", "providerId":"group-ldap-mapper", "providerType":"org.keycloak.storage.ldap.mappers.LDAPStorageMapper", "name":"external-groups", "config":{"groups.path":[path]}}));
    }
    assert!(sdk
        .directory_role_container(ctx.tenant_id(), ctx.org())
        .await
        .is_err());
    assert!(fixture.lock().unwrap().groups.is_empty());
    fixture.lock().unwrap().components.last_mut().unwrap()["config"]["groups.path"] =
        json!(["/unrelated"]);
    assert!(sdk
        .directory_role_container(ctx.tenant_id(), ctx.org())
        .await
        .is_ok());
}

#[tokio::test]
async fn worker_advances_past_a_page_of_operations_locked_by_other_servers() {
    use futures::FutureExt;
    use std::panic::AssertUnwindSafe;
    let Some((mut state, ctx, _fixture)) = fixture().await else {
        return;
    };
    let url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap();
    let owner = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let database = format!("directory_worker_{}", uuid::Uuid::new_v4().simple());
    // 識別子はUUIDの16進だけ。全テナントを走査するワーカーを他のテストから隔離する。
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&owner)
        .await
        .unwrap();
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .database(&database);
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    state.directory = Arc::new(storage::DirectoryStore::new(pool.clone()));
    state.audit = Arc::new(storage::audit::AuditRecorder::new(pool.clone()));
    let store = state.directory.admin();
    let mut held = Vec::new();
    let mut busy = Vec::new();
    for n in 0..24 {
        let busy_ctx = authz::AuthContext::new(
            ctx.principal().clone(),
            format!("busy-{n:02}"),
            ctx.tenant().clone(),
        );
        let op = api::directory_admin::submit_sync(&state, &busy_ctx, uuid::Uuid::new_v4(), None)
            .await
            .unwrap();
        held.push(store.lease(&busy_ctx).await.unwrap().unwrap());
        store
            .start_owned_operation(&busy_ctx, op.id)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE directory_admin_operation SET created_at=now()-interval '1 day', updated_at=now()-interval '3 minutes' WHERE tenant_id=$1 AND org=$2 AND operation_id=$3")
            .bind(busy_ctx.tenant_id()).bind(busy_ctx.org()).bind(op.id).execute(&pool).await.unwrap();
        busy.push((busy_ctx, op.id));
    }
    let id = format!("{}ready", storage::directory::admin::role_id_prefix(&ctx));
    let changes: DirectoryChangeSet = serde_json::from_value(json!({"idempotency_key":uuid::Uuid::new_v4(), "roles":[{"id":id,"label":"Ready","parent_id":null,"expected_version":0}],"mappings":[]})).unwrap();
    let target = api::directory_admin::submit(&state, &ctx, &changes, None)
        .await
        .unwrap();
    // 新着の供給で巡回が無限に延長されず、古い候補へ戻れることを確認する。
    let first = store.pending_operations(None).await.unwrap();
    assert_eq!(first.len(), 20);
    let arriving_ctx = authz::AuthContext::new(
        ctx.principal().clone(),
        "arriving".into(),
        ctx.tenant().clone(),
    );
    let arriving =
        api::directory_admin::submit_sync(&state, &arriving_ctx, uuid::Uuid::new_v4(), None)
            .await
            .unwrap();
    held.push(store.lease(&arriving_ctx).await.unwrap().unwrap());
    let second = store.pending_operations(first.last()).await.unwrap();
    assert_eq!(second.len(), 5);
    assert!(store
        .pending_operations(second.last())
        .await
        .unwrap()
        .is_empty());
    let next_first = store.pending_operations(None).await.unwrap();
    let next_second = store.pending_operations(next_first.last()).await.unwrap();
    assert!(next_second.iter().any(|job| job.id == arriving.id));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(api::directory_admin::run(
        state.clone(),
        async {
            stopped.await.unwrap();
        },
        Duration::from_secs(1),
    ));
    let outcome = AssertUnwindSafe(async {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let op = store.operation(&ctx, target.id).await.unwrap();
                assert_ne!(op.state, "failed", "{op:?}");
                if op.state == "succeeded" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("他サーバーの実行が終わる前に後続組織を開始する");
        for (busy_ctx, id) in &busy {
            let op = store.operation(busy_ctx, *id).await.unwrap();
            assert_eq!(op.state, "running");
            assert_eq!(op.attempts, 1);
            assert_eq!(op.processed, 0);
        }
    })
    .catch_unwind()
    .await;
    if stop.send(()).is_err() {
        eprintln!("directory worker ended before stop");
    }
    let joined = worker.await;
    drop(held);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&owner)
        .await
        .unwrap();
    owner.close().await;
    joined.unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
