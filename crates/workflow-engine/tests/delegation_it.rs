//! 委譲モデルの結合テスト（Task 10.4a 受け入れ条件・実 Postgres＋live OpenFGA）。
//!
//! - 有効化者の権限外スコープの委譲が拒否される（全体 fail-closed）
//! - 委譲者の権限剥奪後、次回実行が開始されず suspended_reconsent になる（黙って動き続けない）
//! - 棚卸しが失権を検知しタプル撤去＋停止する

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, PrincipalKind, Relation};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;
use workflow_engine::{DelegationError, DelegationStore, GrantRequest, RunAdmission};

async fn setup() -> Option<(PgPool, Arc<OpenFgaClient>)> {
    let (Ok(db_url), Ok(fga_url)) = (
        shiki_testenv::var("STORAGE_TEST_DATABASE_URL"),
        shiki_testenv::var("OPENFGA_TEST_URL"),
    ) else {
        eprintln!("STORAGE_TEST_DATABASE_URL / OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("db");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let model: serde_json::Value =
        serde_json::from_str(include_str!("../../authz/model/authorization-model.json")).unwrap();
    let config = OpenFgaConfig {
        base_url: fga_url,
        store_name: format!("shiki-deleg-test-{}", Uuid::new_v4()),
    };
    let fga = Arc::new(
        OpenFgaClient::connect(reqwest::Client::new(), &config, &model)
            .await
            .expect("fga"),
    );
    Some((pool, fga))
}

fn user_ctx(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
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

#[tokio::test]
async fn out_of_scope_delegation_rejected_wholesale() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool, fga.clone());

    // alice は folder A の viewer だが folder B は持たない。
    let folder_a = alice.ns().folder("A");
    let folder_b = alice.ns().folder("B");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder_a)
        .await
        .unwrap();

    let workflow_id = Uuid::new_v4();
    // A（範囲内）＋B（範囲外）を委譲 → 全体拒否。
    let grants = vec![
        GrantRequest {
            scope: "storage.read".into(),
            object: folder_a.clone(),
            relation: Relation::Viewer,
        },
        GrantRequest {
            scope: "storage.read".into(),
            object: folder_b,
            relation: Relation::Viewer,
        },
    ];
    let res = store
        .enable(&alice, workflow_id, 1, &["storage.read".into()], &grants)
        .await;
    assert!(
        matches!(res, Err(DelegationError::OutOfScope(_))),
        "{res:?}"
    );

    // 部分委譲していない: A の workflow タプルも書かれていない（registration 未作成）。
    let admission = store
        .check_run_start(&tenant, workflow_id, &["storage.read".into()])
        .await
        .unwrap();
    assert!(matches!(admission, RunAdmission::DelegationInvalid(_)));
}

#[tokio::test]
async fn reenable_with_narrower_grants_revokes_dropped_object() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool.clone(), fga.clone());
    let wf = Uuid::new_v4();
    let wf_subject = alice.ns().workflow_principal(&wf.to_string());

    // A と B を委譲。
    let folder_a = alice.ns().folder("A");
    let folder_b = alice.ns().folder("B");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder_a)
        .await
        .unwrap();
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder_b)
        .await
        .unwrap();
    let both = vec![
        GrantRequest {
            scope: "storage.read".into(),
            object: folder_a.clone(),
            relation: Relation::Viewer,
        },
        GrantRequest {
            scope: "storage.read".into(),
            object: folder_b.clone(),
            relation: Relation::Viewer,
        },
    ];
    store
        .enable(&alice, wf, 1, &["storage.read".into()], &both)
        .await
        .expect("enable A+B");
    assert!(fga
        .check(
            &wf_subject,
            Relation::Viewer,
            &folder_b,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap());

    // A のみで再有効化 → B の委譲タプル・行が撤去される。
    let only_a = vec![GrantRequest {
        scope: "storage.read".into(),
        object: folder_a.clone(),
        relation: Relation::Viewer,
    }];
    store
        .enable(&alice, wf, 2, &["storage.read".into()], &only_a)
        .await
        .expect("re-enable A");
    assert!(
        fga.check(
            &wf_subject,
            Relation::Viewer,
            &folder_a,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap(),
        "A は残る"
    );
    assert!(
        !fga.check(
            &wf_subject,
            Relation::Viewer,
            &folder_b,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap(),
        "B の委譲は撤去される（同意から外したオブジェクトに到達させない）"
    );
    let active_b: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workflow_delegation \
         WHERE tenant_id = $1 AND workflow_id = $2 AND object_ref = $3 AND revoked_at IS NULL",
    )
    .bind(&tenant)
    .bind(wf)
    .bind(folder_b.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active_b, 0, "B の委譲行は revoke 済み");
}

#[tokio::test]
async fn revocation_suspends_and_run_start_denied() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool.clone(), fga.clone());

    let folder = alice.ns().folder("shared");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();

    let workflow_id = Uuid::new_v4();
    let grants = vec![GrantRequest {
        scope: "storage.read".into(),
        object: folder.clone(),
        relation: Relation::Viewer,
    }];
    store
        .enable(&alice, workflow_id, 1, &["storage.read".into()], &grants)
        .await
        .expect("enable");

    // 有効化直後は run 開始可。
    assert_eq!(
        store
            .check_run_start(&tenant, workflow_id, &["storage.read".into()])
            .await
            .unwrap(),
        RunAdmission::Ok
    );

    // workflow プリンシパルは委譲経由で folder を読める（confused-deputy でなく明示委譲）。
    let wf_subject = alice.ns().workflow_principal(&workflow_id.to_string());
    assert!(fga
        .check(
            &wf_subject,
            Relation::Viewer,
            &folder,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap());

    // 委譲者 alice が folder への viewer を失う（退職/剥奪）。
    fga.delete_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();

    // run 開始時チェックが失権を検知 → DelegationInvalid＋suspended_reconsent。
    let admission = store
        .check_run_start(&tenant, workflow_id, &["storage.read".into()])
        .await
        .unwrap();
    assert!(
        matches!(admission, RunAdmission::DelegationInvalid(_)),
        "{admission:?}"
    );
    let status: String = sqlx::query_scalar(
        "SELECT status FROM workflow_registration WHERE tenant_id = $1 AND workflow_id = $2",
    )
    .bind(&tenant)
    .bind(workflow_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        status, "suspended_reconsent",
        "黙って動き続けず再同意要求へ"
    );

    // 止めたことは監査に 1 行だけ残る（止まっている間に何度確かめても増えない）。
    for _ in 0..2 {
        store
            .check_run_start(&tenant, workflow_id, &["storage.read".into()])
            .await
            .unwrap();
    }
    store.inventory(&tenant).await.unwrap();
    assert_eq!(
        suspend_audits(&pool, &tenant, workflow_id).await,
        vec![(
            "system:workflow-delegation".to_string(),
            serde_json::json!({
                "reason": "delegator_lost_access", "delegator": "alice", "version": 1,
            })
        )]
    );
}

/// 自動停止の監査（actor・metadata）。
async fn suspend_audits(
    pool: &PgPool,
    tenant: &str,
    workflow_id: Uuid,
) -> Vec<(String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT actor, metadata FROM audit_log \
         WHERE tenant_id = $1 AND org = 'acme' AND action = 'workflow.suspend' \
           AND decision = 'allow' AND object_id = $2 ORDER BY id",
    )
    .bind(tenant)
    .bind(workflow_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn inventory_revokes_workflow_tuple_on_delegator_loss() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool.clone(), fga.clone());

    let folder = alice.ns().folder("inv");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();
    let workflow_id = Uuid::new_v4();
    store
        .enable(
            &alice,
            workflow_id,
            1,
            &["storage.read".into()],
            &[GrantRequest {
                scope: "storage.read".into(),
                object: folder.clone(),
                relation: Relation::Viewer,
            }],
        )
        .await
        .expect("enable");

    // alice 失権。
    fga.delete_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();

    // 棚卸しが失権を検知し workflow タプルを撤去＋停止。
    let revoked = store.inventory(&tenant).await.expect("inventory");
    assert!(revoked.contains(&workflow_id));

    // workflow プリンシパルは folder を読めなくなる（タプル撤去）。
    let wf_subject = alice.ns().workflow_principal(&workflow_id.to_string());
    assert!(!fga
        .check(
            &wf_subject,
            Relation::Viewer,
            &folder,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap());
    // delegation 行は revoke 済み。
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workflow_delegation \
         WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL",
    )
    .bind(&tenant)
    .bind(workflow_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 0);
    assert_eq!(suspend_audits(&pool, &tenant, workflow_id).await.len(), 1);
}

/// 棚卸しで監査を書けなかったら、委譲の失効も止めるのも取り消され、次の棚卸しがやり直す。
#[tokio::test]
async fn inventory_retries_when_the_audit_cannot_be_written() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool.clone(), fga.clone());
    let folder = alice.ns().folder("retry");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();
    let workflow_id = Uuid::new_v4();
    let scopes = ["storage.read".to_string()];
    let grant = GrantRequest {
        scope: "storage.read".into(),
        object: folder.clone(),
        relation: Relation::Viewer,
    };
    store
        .enable(&alice, workflow_id, 1, &scopes, &[grant])
        .await
        .expect("enable");
    fga.delete_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();

    // 監査のチェーンのロックを握り、監査の書き込みだけを待ちの上限で失敗させる。
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('audit_chain:' || $1, 0))")
        .bind(format!("{tenant}|acme"))
        .execute(&mut *holder)
        .await
        .unwrap();
    let url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let impatient = PgPoolOptions::new()
        .connect_with(options.options([("lock_timeout", "200ms")]))
        .await
        .unwrap();
    let failing = DelegationStore::new(impatient, fga.clone());
    assert!(failing.inventory(&tenant).await.is_err());
    holder.rollback().await.unwrap();
    assert!(suspend_audits(&pool, &tenant, workflow_id).await.is_empty());

    // 登録の行を別の Tx が押さえている間、棚卸しは委譲の行を押さえずに待つ（登録 → 委譲の順。逆ならデッドロックする）。
    let mut other = pool.begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM workflow_registration WHERE tenant_id = $1 AND workflow_id = $2 FOR UPDATE",
    )
    .bind(&tenant)
    .bind(workflow_id)
    .execute(&mut *other)
    .await
    .unwrap();
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    assert!(failing.inventory(&tenant).await.is_err(), "登録の行で待つ");
    let waiting = {
        let (store, tenant) = (
            DelegationStore::new(pool.clone(), fga.clone()),
            tenant.clone(),
        );
        tokio::spawn(async move { store.inventory(&tenant).await })
    };
    wait_until_blocked_by(&pool, holder_pid).await;
    let free = sqlx::query(
        "SELECT 1 FROM workflow_delegation WHERE tenant_id = $1 AND workflow_id = $2 \
         FOR UPDATE NOWAIT",
    )
    .bind(&tenant)
    .bind(workflow_id)
    .execute(&mut *other)
    .await;
    assert!(free.is_ok(), "{free:?}");
    waiting.abort();
    let _ = waiting.await;
    other.rollback().await.unwrap();

    assert_eq!(store.inventory(&tenant).await.unwrap(), vec![workflow_id]);
    let admission = store
        .check_run_start(&tenant, workflow_id, &scopes)
        .await
        .unwrap();
    assert!(
        matches!(admission, RunAdmission::DelegationInvalid(_)),
        "{admission:?}"
    );
    assert_eq!(suspend_audits(&pool, &tenant, workflow_id).await.len(), 1);
}

/// `holder` の接続が持つロックを、ほかの接続が待ち始めるまで待つ。
async fn wait_until_blocked_by(pool: &PgPool, holder: i32) {
    for _ in 0..200 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("登録の行のロックを待つ接続が現れない");
}

/// 台帳行の `object_ref` を他テナントの object へ書き換える（破損・改竄の再現）。
async fn tamper_object_ref(pool: &PgPool, tenant: &str, workflow_id: Uuid, object_ref: &str) {
    let n = sqlx::query(
        "UPDATE workflow_delegation SET object_ref = $3 \
         WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(workflow_id)
    .bind(object_ref)
    .execute(pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 1, "改竄対象の委譲行が 1 件あること");
}

#[tokio::test]
async fn run_start_denies_ledger_row_pointing_to_other_tenant() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let other = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let mallory = user_ctx(&other, "mallory");
    let store = DelegationStore::new(pool.clone(), fga.clone());

    let folder = alice.ns().folder("own");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();
    let workflow_id = Uuid::new_v4();
    store
        .enable(
            &alice,
            workflow_id,
            1,
            &["storage.read".into()],
            &[GrantRequest {
                scope: "storage.read".into(),
                object: folder,
                relation: Relation::Viewer,
            }],
        )
        .await
        .expect("enable");

    // 他テナントの object へ alice が届くタプルが（何らかの経緯で）存在しても、
    // 台帳の tenant 不一致で check に到達させないこと（check が通る状況で検証する）。
    let foreign = mallory.ns().folder("secret");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &foreign)
        .await
        .unwrap();
    tamper_object_ref(&pool, &tenant, workflow_id, foreign.as_str()).await;

    let admission = store
        .check_run_start(&tenant, workflow_id, &["storage.read".into()])
        .await
        .unwrap();
    assert!(
        matches!(&admission, RunAdmission::DelegationInvalid(m) if m.contains("テナント不一致")),
        "{admission:?}"
    );
    let status: String = sqlx::query_scalar(
        "SELECT status FROM workflow_registration WHERE tenant_id = $1 AND workflow_id = $2",
    )
    .bind(&tenant)
    .bind(workflow_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "suspended_reconsent", "fail-closed で停止する");
}

#[tokio::test]
async fn inventory_and_reenable_skip_ledger_row_pointing_to_other_tenant() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let other = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let mallory = user_ctx(&other, "mallory");
    let store = DelegationStore::new(pool.clone(), fga.clone());

    let folder = alice.ns().folder("own");
    fga.write_tuple(&alice.subject(), Relation::Viewer, &folder)
        .await
        .unwrap();
    let workflow_id = Uuid::new_v4();
    let grants = vec![GrantRequest {
        scope: "storage.read".into(),
        object: folder.clone(),
        relation: Relation::Viewer,
    }];
    store
        .enable(&alice, workflow_id, 1, &["storage.read".into()], &grants)
        .await
        .expect("enable");

    // 他テナントの object に、同じ workflow 主体 subject のタプルが存在する状況を作る。
    // 改竄行を信じて撤去すると、他テナントのタプルを消してしまう。
    let foreign = mallory.ns().folder("secret");
    let wf_subject = alice.ns().workflow_principal(&workflow_id.to_string());
    fga.write_tuple(&wf_subject, Relation::Viewer, &foreign)
        .await
        .unwrap();
    tamper_object_ref(&pool, &tenant, workflow_id, foreign.as_str()).await;

    // 棚卸し: alice は foreign を持たない（check は偽）が、tenant 不一致の行は check/撤去に進まない。
    let revoked = store.inventory(&tenant).await.expect("inventory");
    assert!(
        !revoked.contains(&workflow_id),
        "tenant 不一致の行は撤去対象にしない: {revoked:?}"
    );

    // 再有効化: 改竄行は新 grant 集合に無い stale 行だが、他テナントの object は撤去しない。
    store
        .enable(&alice, workflow_id, 2, &["storage.read".into()], &grants)
        .await
        .expect("re-enable");

    assert!(
        fga.check(
            &wf_subject,
            Relation::Viewer,
            &foreign,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap(),
        "他テナントのタプルには触れない（越境 delete をしない）"
    );
}

struct AllowRefs;
#[async_trait::async_trait]
impl data::RefResolver for AllowRefs {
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

/// 棚卸しで `data_table` の委譲タプルを撤去したら、data の配信の認可の世代を進める（Task 15.7）。
///
/// 知らせないと、ワークフロー主体の SSE 購読が TTL まで旧権限で配信を受け続ける（PIT-70）。
#[tokio::test]
async fn inventory_tells_data_when_it_revokes_a_table_tuple() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let data = data::DataStore::new(
        pool.clone(),
        fga.clone() as Arc<dyn AuthzClient>,
        Arc::new(AllowRefs),
    );
    let table = data
        .create_table(
            &alice,
            data::NewDataTable {
                name: "inv-table".into(),
                schema: data::TableSchema {
                    fields: vec![data::FieldDef::new("title", data::FieldType::Text)],
                    status_field: None,
                    row_policy: None,
                    field_policy: vec![],
                    aggregate_min_rows: None,
                    fsm_ref: None,
                    rag: None,
                },
            },
            None,
        )
        .await
        .expect("table");
    let store = DelegationStore::new(pool.clone(), fga.clone()).with_data(data.clone());
    let object = alice.ns().data_table(&table.id.to_string());
    let workflow_id = Uuid::new_v4();
    store
        .enable(
            &alice,
            workflow_id,
            1,
            &["data.read".into()],
            &[GrantRequest {
                scope: "data.read".into(),
                object: object.clone(),
                relation: Relation::Viewer,
            }],
        )
        .await
        .expect("enable");
    let epoch = |pool: PgPool, tenant: String, table_id: Uuid| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT epoch FROM data_stream_authz_epoch WHERE tenant_id = $1 AND scope = $2",
        )
        .bind(tenant)
        .bind(table_id)
        .fetch_optional(&pool)
        .await
        .unwrap()
    };
    let before = epoch(pool.clone(), tenant.clone(), table.id).await;

    // alice（委譲者・owner）がテーブルの権限を失う → 棚卸しがワークフローのタプルを撤去する。
    fga.delete_tuple(&alice.subject(), Relation::Owner, &object)
        .await
        .unwrap();
    let revoked = store.inventory(&tenant).await.expect("inventory");
    assert!(revoked.contains(&workflow_id));
    let wf_subject = alice.ns().workflow_principal(&workflow_id.to_string());
    assert!(!fga
        .check(
            &wf_subject,
            Relation::Viewer,
            &object,
            authz::Consistency::HigherConsistency
        )
        .await
        .unwrap());

    let after = epoch(pool.clone(), tenant.clone(), table.id).await;
    assert!(
        after.unwrap_or(0) > before.unwrap_or(0),
        "撤去したテーブルの配信の世代が進む: {before:?} → {after:?}"
    );
}

/// 同じ (scope, 対象) に relation の違う委譲を 1 回の有効化で送ると、タプルを書く前に全体を断る。台帳の一意キーは
/// (委譲元, scope, 対象) なので、通すと台帳には後の relation の 1 行しか残らず、もう一方のタプルが台帳に載らないまま
/// 残って、その後の取り消しで外れない（BUG-130 の残り）。同じ組の重なりはそのまま通る。
#[tokio::test]
async fn conflicting_relations_for_one_target_are_refused_before_writing() {
    let Some((pool, fga)) = setup().await else {
        return;
    };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user_ctx(&tenant, "alice");
    let store = DelegationStore::new(pool.clone(), fga.clone());
    let wf = Uuid::new_v4();
    let wf_subject = alice.ns().workflow_principal(&wf.to_string());
    let folder = alice.ns().folder("F");
    fga.write_tuple(&alice.subject(), Relation::Editor, &folder)
        .await
        .unwrap();
    let grant = |relation| GrantRequest {
        scope: "storage.read".into(),
        object: folder.clone(),
        relation,
    };

    let res = store
        .enable(
            &alice,
            wf,
            1,
            &["storage.read".into()],
            &[grant(Relation::Viewer), grant(Relation::Editor)],
        )
        .await;
    assert!(
        matches!(res, Err(DelegationError::ConflictingGrants(_))),
        "{res:?}"
    );
    for relation in [Relation::Viewer, Relation::Editor] {
        assert!(
            !fga.check(
                &wf_subject,
                relation,
                &folder,
                authz::Consistency::HigherConsistency
            )
            .await
            .unwrap(),
            "タプルは書かない（{relation:?}）"
        );
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workflow_delegation WHERE tenant_id = $1 AND workflow_id = $2",
    )
    .bind(&tenant)
    .bind(wf)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 0, "台帳にも書かない");

    // 同じ組の重なり（relation も同じ）は 1 つの委譲として通る。
    store
        .enable(
            &alice,
            wf,
            1,
            &["storage.read".into()],
            &[grant(Relation::Viewer), grant(Relation::Viewer)],
        )
        .await
        .expect("same grant twice");
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT relation FROM workflow_delegation \
         WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL",
    )
    .bind(&tenant)
    .bind(wf)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows, vec!["viewer".to_string()]);

    for table in ["workflow_delegation", "workflow_registration"] {
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE tenant_id = $1 AND workflow_id = $2"
        ))
        .bind(&tenant)
        .bind(wf)
        .execute(&pool)
        .await
        .unwrap();
    }
}
