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

/// 表示名の照合の SQL（`get_by_display_name` と同じもの）が、テナントの RLS の下（実行時ロール `shiki_runtime`・
/// 非 superuser・NOBYPASSRLS・テナントの文脈つき）で、migration 0174 の索引 `artifact_version_display_key_idx` を
/// 使えること（式の索引のように RLS の下で使えない形に戻したら落ちる）。小さい表でも索引の可否を確かめるため、
/// Seq Scan を選ばせない設定で実行計画を読む。
#[tokio::test]
async fn display_name_lookup_uses_the_index_under_rls() {
    let Some(pool) = setup().await else { return };
    let authz = Arc::new(Shown::default());
    let store = ArtifactStore::new(pool.clone(), Arc::clone(&authz) as Arc<dyn AuthzClient>);
    let tenant = format!("t-{}", uuid::Uuid::new_v4().simple());
    let bob = ctx(&tenant, "bob");
    // 実際に近い形（テナントに多くのワークフロー・表示名はほぼ一意）にして統計を取る。行が少ないと、テナントの
    // 全件を読む経路と区別が付かず、計画が揺れる。行は SQL で入れる（トリガーが display_key を埋める）。
    store
        .create(&bob, wf("flow-plan-0", "受付 0"), None)
        .await
        .unwrap();
    sqlx::query(
        "WITH a AS ( \
           INSERT INTO artifact (tenant_id, org, kind, name, owner, current_version) \
           SELECT $1, 'acme', 'workflow', 'flow-bulk-' || g, 'bob', 1 FROM generate_series(1, 400) g \
           RETURNING tenant_id, id, name) \
         INSERT INTO artifact_version (tenant_id, artifact_id, version, body, created_by) \
         SELECT tenant_id, id, 1, jsonb_build_object('display_name', '大量 ' || name), 'bob' FROM a",
    )
    .bind(&tenant)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE artifact, artifact_version")
        .execute(&pool)
        .await
        .unwrap();
    for (sql, extra) in [
        (artifact::DISPLAY_NAME_OWN_SQL, false),
        (artifact::DISPLAY_NAME_OTHERS_SQL, true),
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL ROLE shiki_runtime")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
            .bind(&tenant)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let explain = format!("EXPLAIN {sql}");
        let mut q = sqlx::query_scalar::<_, String>(&explain)
            .bind(&tenant)
            .bind("acme")
            .bind("workflow")
            .bind("受付 0")
            .bind("alice");
        if extra {
            q = q
                .bind(None::<chrono::DateTime<chrono::Utc>>)
                .bind(None::<uuid::Uuid>)
                .bind(200_i64);
        }
        let plan = q.fetch_all(&mut *tx).await.unwrap().join("\n");
        tx.rollback().await.unwrap();
        assert!(
            plan.contains("artifact_version_display_key_idx"),
            "RLS の下で表示名の索引を使っていない:\n{plan}"
        );
    }
}
