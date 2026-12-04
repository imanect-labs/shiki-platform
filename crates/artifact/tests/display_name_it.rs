//! 表示名でワークフローを引く（[`ArtifactStore::get_by_display_name`]・shiki-test#110）の結合テスト（実 Postgres）。
//!
//! 見えない同じ表示名のもの（ほかの人の新しいもの）が 1 回に読む件数より多く先に並んでも、後ろの見える古いもの
//! （共有されたもの）を取りこぼさないこと、自分のものが先に選ばれること、見えなければ NotFound であることを確かめる。
//! 認可は、決めたアーティファクトだけを viewer として見せる置き換え（持ち主の列は SQL 側で扱う）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::collections::HashSet;
use std::sync::Mutex;

use artifact::{ArtifactError, ArtifactKind, ArtifactStore, NewArtifact};
use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use std::sync::Arc;

/// `shown` に入れた（主体, オブジェクト）だけを見せる（作った人の持ち主のタプルも入る）。
#[derive(Default)]
struct Shown {
    shown: Mutex<HashSet<(Subject, FgaObject)>>,
}

#[async_trait]
impl AuthzClient for Shown {
    async fn check(
        &self,
        s: &Subject,
        _r: Relation,
        o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(self.shown.lock().unwrap().contains(&(s.clone(), o.clone())))
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        // 作った人は持ち主（OpenFGA でも viewer）。
        if r == Relation::Owner {
            self.shown.lock().unwrap().insert((s.clone(), o.clone()));
        }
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
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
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

fn wf(name: &str, shown: &str) -> NewArtifact {
    NewArtifact {
        kind: ArtifactKind::Workflow,
        name: name.into(),
        body: json!({ "display_name": shown }),
    }
}

#[tokio::test]
async fn display_name_finds_visible_match_behind_many_hidden_ones() {
    let Some(pool) = setup().await else { return };
    let authz = Arc::new(Shown::default());
    let store = ArtifactStore::new(pool, Arc::clone(&authz) as Arc<dyn AuthzClient>);
    let tenant = format!("t-{}", uuid::Uuid::new_v4().simple());
    let (alice, bob, carol) = (
        ctx(&tenant, "alice"),
        ctx(&tenant, "bob"),
        ctx(&tenant, "carol"),
    );
    let shown = "見積照会の受付";

    // carol が先に作って alice に共有したもの（古い）→ bob の見えない同名のもの 250 件（新しい・1 回に読む 200 件より多い）。
    let shared = store
        .create(&carol, wf("flow-shared", shown), None)
        .await
        .unwrap();
    authz
        .shown
        .lock()
        .unwrap()
        .insert((alice.subject(), alice.ns().artifact(&shared.id.to_string())));
    for i in 0..250 {
        store
            .create(&bob, wf(&format!("flow-hidden-{i}"), shown), None)
            .await
            .unwrap();
    }
    let found = store
        .get_by_display_name(&alice, ArtifactKind::Workflow, shown, None)
        .await
        .expect("後ろの見えるものを引く");
    assert_eq!(found.id, shared.id);

    // 見えなければ NotFound（dave には何も見せていない）。
    let err = store
        .get_by_display_name(&ctx(&tenant, "dave"), ArtifactKind::Workflow, shown, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ArtifactError::NotFound), "{err:?}");

    // 自分のものがあれば、共有されたものより先に選ぶ。
    let own = store
        .create(&alice, wf("flow-own", shown), None)
        .await
        .unwrap();
    let found = store
        .get_by_display_name(&alice, ArtifactKind::Workflow, shown, None)
        .await
        .unwrap();
    assert_eq!(found.id, own.id);
}
