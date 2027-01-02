//! 実行（run）の開始・取り消し・再開が監査に残ることの結合テスト（engine.md §6.7・実 Postgres）。
//!
//! 自動停止は `delegation_it`、保持期間の掃除は `gc_it` で確かめる。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use serde_json::{json, Value};
use sqlx::PgPool;
use storage::audit::actor_ctx;
use uuid::Uuid;
use workflow_engine::run::graph::RunGraph;
use workflow_engine::run::store::RunOrigin;
use workflow_engine::{CancelOutcome, ResumeOutcome, RunStatus, RunStore, WorkflowIr};

/// 入力に入れて、監査に漏れていないことを確かめる文字列。
const SECRET: &str = "入力の中身-9f2c";

async fn setup() -> Option<PgPool> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPool::connect(&url).await.expect("connect");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    Some(pool)
}

fn ir(policies: &Value) -> Value {
    json!({
        "ir_version": 1, "name": "audit",
        "nodes": [{ "id": "a", "type": "debug.log", "params": {} }],
        "edges": [], "triggers": [], "declared_scopes": [], "policies": policies,
    })
}

struct Env {
    pool: PgPool,
    runs: RunStore,
    tenant: String,
    workflow: Uuid,
}

impl Env {
    async fn new() -> Option<Self> {
        let pool = setup().await?;
        Some(Env {
            runs: RunStore::new(pool.clone(), workflow_engine::DEFAULT_LEASE_SECS),
            pool,
            tenant: format!("t-{}", Uuid::new_v4()),
            workflow: Uuid::new_v4(),
        })
    }

    async fn start(
        &self,
        (trigger_kind, trigger_id): (&str, Option<&str>),
        (principal, kind): (&str, &str),
        policies: &Value,
        origin: RunOrigin<'_>,
    ) -> Option<Uuid> {
        let ir = ir(policies);
        let graph = RunGraph::build(&WorkflowIr::from_json(&ir).unwrap());
        self.runs
            .create_run_from(
                &self.tenant,
                "acme",
                self.workflow,
                3,
                trigger_kind,
                trigger_id,
                principal,
                kind,
                &json!({ "note": SECRET }),
                &ir,
                &graph,
                origin,
            )
            .await
            .unwrap()
    }

    /// `action` の監査（新しい順ではなく書いた順・actor と metadata と chained）。
    async fn audits(&self, action: &str) -> Vec<(String, Value, bool)> {
        sqlx::query_as(
            "SELECT actor, metadata, chained FROM audit_log \
             WHERE tenant_id = $1 AND org = 'acme' AND action = $2 AND decision = 'allow' \
               AND object_id = $3 ORDER BY id",
        )
        .bind(&self.tenant)
        .bind(action)
        .bind(self.workflow.to_string())
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn every_way_to_start_a_run_leaves_one_row() {
    let Some(env) = Env::new().await else { return };
    let none = json!({});
    for who in ["bob", "alice"] {
        sqlx::query(
            "INSERT INTO workflow_registration (tenant_id, workflow_id, org, status) \
             VALUES ($1, $2, 'acme', 'enabled') ON CONFLICT DO NOTHING",
        )
        .bind(&env.tenant)
        .bind(env.workflow)
        .execute(&env.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workflow_delegation \
             (tenant_id, workflow_id, delegator, scope, object_ref, relation) \
             VALUES ($1, $2, $3, 'storage.read', 'folder:x', 'viewer')",
        )
        .bind(&env.tenant)
        .bind(env.workflow)
        .bind(who)
        .execute(&env.pool)
        .await
        .unwrap();
    }
    let wf = env.workflow.to_string();
    let by_hand = env
        .start(
            ("interactive", None),
            ("alice", "user"),
            &none,
            RunOrigin::default(),
        )
        .await
        .unwrap();
    let rerun = RunOrigin {
        rerun_of: Some(by_hand),
        ..RunOrigin::default()
    };
    let rerun = env
        .start(("interactive", None), ("bob", "user"), &none, rerun)
        .await
        .unwrap();
    let child = RunOrigin {
        parent_run_id: Some(by_hand),
        ..RunOrigin::default()
    };
    let child = env
        .start(("interactive", None), (&wf, "workflow"), &none, child)
        .await
        .unwrap();
    let event = || RunOrigin {
        trigger_event_id: Some(7),
        ..RunOrigin::default()
    };
    let by_event = env
        .start(("event", Some("trg-1")), (&wf, "workflow"), &none, event())
        .await
        .unwrap();
    // 同じイベントの再配送は同じ run を返し、行も増やさない。
    let again = env
        .start(("event", Some("trg-1")), (&wf, "workflow"), &none, event())
        .await;
    assert_eq!(again, Some(by_event));

    let rows = env.audits("workflow.run.start").await;
    let ids: Vec<&str> = rows
        .iter()
        .map(|r| r.1["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [by_hand, rerun, child, by_event].map(|id| id.to_string())
    );
    let actors: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(actors, ["alice", "bob", &wf, &wf]);
    assert!(
        rows.iter().all(|r| !r.2),
        "自動実行の数が多いので、チェーンにはつながない"
    );
    assert!(rows.iter().all(|r| r.1["version"] == 3));
    assert_eq!(rows[1].1["rerun_of"], json!(by_hand));
    assert_eq!(rows[2].1["parent_run_id"], json!(by_hand));
    assert_eq!(rows[3].1["trigger_kind"], "event");
    assert_eq!(rows[3].1["delegators"], json!(["alice", "bob"]));
    assert_eq!(
        rows[0].1["delegators"],
        json!([]),
        "利用者の主体で動く run は、委譲した人がいない"
    );
    assert!(
        rows.iter().all(|r| !r.1.to_string().contains(SECRET)),
        "実行の入力を載せない"
    );
}

#[tokio::test]
async fn skipped_start_leaves_no_row() {
    let Some(env) = Env::new().await else { return };
    let skip = json!({ "max_parallel_runs": 1, "on_trigger_overflow": "skip" });
    let start = || {
        env.start(
            ("interactive", None),
            ("alice", "user"),
            &skip,
            RunOrigin::default(),
        )
    };
    assert!(start().await.is_some());
    assert!(start().await.is_none(), "多重度で見送る");
    assert_eq!(env.audits("workflow.run.start").await.len(), 1);
}

#[tokio::test]
async fn cancel_and_resume_record_who_did_it_only_when_something_changed() {
    let Some(env) = Env::new().await else { return };
    let run = env
        .start(
            ("interactive", None),
            ("alice", "user"),
            &json!({}),
            RunOrigin::default(),
        )
        .await
        .unwrap();
    // 起動した本人でない編集者（権限の確認は API の層）。
    let editor = actor_ctx(&env.tenant, "acme", "editor").unwrap();
    let resume = || env.runs.resume_failed(&editor, env.workflow, run, None);
    let cancel = || env.runs.request_cancel(&editor, env.workflow, run, None);

    assert!(matches!(
        resume().await.unwrap(),
        ResumeOutcome::NotFailed(_)
    ));
    sqlx::query(
        "UPDATE workflow_run SET status = 'failed', finished_at = now() \
         WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(&env.tenant)
    .bind(run)
    .execute(&env.pool)
    .await
    .unwrap();
    assert!(matches!(
        cancel().await.unwrap(),
        CancelOutcome::AlreadyTerminal(_)
    ));
    assert!(env.audits("workflow.run.resume").await.is_empty());
    assert!(env.audits("workflow.run.cancel").await.is_empty());

    assert_eq!(resume().await.unwrap(), ResumeOutcome::Resumed);
    let rows = env.audits("workflow.run.resume").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].0.as_str(), &rows[0].1),
        ("editor", &json!({ "run_id": run }))
    );

    // 実行中の step があると、取り消しは受け付けたまま終わらない。2 回目の要求では行を増やさない。
    sqlx::query(
        "UPDATE step_execution SET status = 'running', lease_owner = 'w', \
             lease_expires_at = now() + interval '1 hour' WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(&env.tenant)
    .bind(run)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(cancel().await.unwrap(), CancelOutcome::Requested);
    // リースが切れた後の 2 回目の要求も、run を変えない（終わらせるのは scheduler のドレイン）。
    sqlx::query(
        "UPDATE step_execution SET lease_expires_at = now() - interval '1 second' \
         WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(&env.tenant)
    .bind(run)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(cancel().await.unwrap(), CancelOutcome::AlreadyRequested);
    let status = || env.runs.run_status(&env.tenant, run);
    assert_eq!(status().await.unwrap(), Some(RunStatus::Running));
    env.runs
        .drain_cancel_requested(Some(&env.tenant))
        .await
        .unwrap();
    assert_eq!(status().await.unwrap(), Some(RunStatus::Cancelled));
    let rows = env.audits("workflow.run.cancel").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "editor");
}
