//! 会話の共有で許した作業フォルダの editor が、直接の共有の埋め戻し（`storage::backfill_direct_shares`）で写るかの
//! 結合テスト。タプルを付けるのは chat、写すのは storage なので、両方の本物を実 Postgres・OpenFGA でつなぐ。
//!
//! 埋め戻しは全ノードを走査して DB に 1 つだけの印を残すので、専用の DB を使う。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, PrincipalKind, Relation, TenantId};
use chat::{ChatStore, ThreadRole, WorkspaceAccess};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{backfill_direct_shares, DirectShareBackfill, ShareTarget};
use uuid::Uuid;

mod isolated_db;
use isolated_db::IsolatedDb;

/// 会話の作業フォルダ（起案者が持ち主）を作って会話に紐づける。
async fn workspace(
    pool: &PgPool,
    fga: &dyn AuthzClient,
    store: &ChatStore,
    ctx: &AuthContext,
    name: &str,
) -> (Uuid, Uuid) {
    let thread = store
        .create_thread(ctx, name, false, None, None)
        .await
        .unwrap();
    let folder: Uuid = sqlx::query_scalar(
        "INSERT INTO node (org, tenant_id, kind, name, created_by, updated_by) \
         VALUES ($1, $2, 'folder', $3, $4, $4) RETURNING id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&ctx.principal().id)
    .fetch_one(pool)
    .await
    .unwrap();
    fga.write_tuple(
        &ctx.subject(),
        Relation::Owner,
        &ctx.ns().folder(&folder.to_string()),
    )
    .await
    .unwrap();
    store
        .set_workspace_folder_if_absent(thread.id, ctx.tenant_id(), folder)
        .await
        .unwrap();
    (thread.id, folder)
}

async fn mirror(pool: &PgPool, folder: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT subject, relation FROM node_direct_share WHERE node_id = $1 ORDER BY subject",
    )
    .bind(folder)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// 会話の共有で編集を許した相手（人・部署）の editor は写る。共有を外した会話と、誰にも共有していない会話（前の版の chat は
/// 持ち主自身に editor を付けた）の作業フォルダには行ができない。
#[tokio::test]
async fn workspace_editors_from_thread_shares_are_copied() {
    let Ok(openfga_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return;
    };
    let Some(db) = IsolatedDb::create("chat_ws_share_backfill").await else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(db.url())
        .await
        .unwrap();
    let fga: Arc<dyn AuthzClient> = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: openfga_url,
                store_name: format!("shiki-chat-ws-backfill-it-{}", Uuid::new_v4().simple()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA へ接続できること"),
    );
    let store = ChatStore::connect(pool.clone(), fga.clone(), None)
        .await
        .unwrap();
    let alice = AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: None,
        },
        "acme".into(),
        TenantId::parse("t1").unwrap(),
    );
    let bob = ShareTarget::User { id: "bob".into() };
    let sales = ShareTarget::Role { id: "sales".into() };

    let (shared, shared_folder) = workspace(&pool, fga.as_ref(), &store, &alice, "共有").await;
    for target in [&bob, &sales] {
        store
            .share_thread_with_workspace(
                &alice,
                shared,
                target,
                ThreadRole::Editor,
                Some(WorkspaceAccess::Editor),
                None,
            )
            .await
            .unwrap();
    }
    let (revoked, revoked_folder) = workspace(&pool, fga.as_ref(), &store, &alice, "解除").await;
    store
        .share_thread_with_workspace(
            &alice,
            revoked,
            &bob,
            ThreadRole::Editor,
            Some(WorkspaceAccess::Editor),
            None,
        )
        .await
        .unwrap();
    store
        .unshare_thread(&alice, revoked, &bob, ThreadRole::Editor, None)
        .await
        .unwrap();
    let (private, private_folder) = workspace(&pool, fga.as_ref(), &store, &alice, "自分").await;
    // 自律 run の開始と同じく、会話の共有を作業フォルダへ反映する。
    for thread in [shared, revoked, private] {
        store.sync_workspace(&alice, thread).await.unwrap();
    }
    // 前の版は、このときに会話の持ち主自身にも editor を付けていた。残っているタプルとして置く。
    for folder in [shared_folder, revoked_folder, private_folder] {
        fga.write_tuple(
            &alice.subject(),
            Relation::Editor,
            &alice.ns().folder(&folder.to_string()),
        )
        .await
        .unwrap();
    }

    // 会話の共有は写しも書く。写しに書くようになる前からある共有を再現するため、行だけを消してから埋め戻す
    // （埋め戻した結果は、会話の共有が書いた行と同じになる）。
    let written = mirror(&pool, shared_folder).await;
    sqlx::query("DELETE FROM node_direct_share WHERE tenant_id = $1 AND org = $2")
        .bind(alice.tenant_id())
        .bind(alice.org())
        .execute(&pool)
        .await
        .unwrap();

    let result = backfill_direct_shares(&pool, fga.as_ref()).await.unwrap();
    assert_eq!(
        result,
        DirectShareBackfill::Done {
            nodes: 3,
            copied: 2,
            empty: 0,
        }
    );
    assert_eq!(
        mirror(&pool, shared_folder).await,
        vec![
            ("role:sales#member".to_string(), "editor".to_string()),
            ("user:bob".to_string(), "editor".to_string()),
        ]
    );
    assert_eq!(mirror(&pool, shared_folder).await, written);
    assert_eq!(mirror(&pool, revoked_folder).await, vec![]);
    assert_eq!(mirror(&pool, private_folder).await, vec![]);
}
