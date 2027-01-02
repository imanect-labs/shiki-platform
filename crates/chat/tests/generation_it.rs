//! 接続非依存生成（Task 3.11）の整合性不変条件の結合テスト。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行（未設定なら early-return skip）。
//! OpenFGA は使わずモック AuthzClient（AllowAll）で置換し、DB 上の generation_run/event の
//! claim/lease/fencing/exactly-once/cancel と outbox 投入を検証する。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::{ChatStore, CHAT_GENERATION_QUEUE};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};

/// 全許可のモック authz（DB ロジックの検証に集中するため）。
struct AllowAll;

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn write_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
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

fn ctx(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

async fn store(pool: &PgPool) -> ChatStore {
    ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .expect("chat store")
}

#[tokio::test]
async fn post_message_is_transactional_outbox() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);

    let thread = store
        .create_thread(&c, "テスト", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "経費規程は？",
            &[],
            None,
            None,
            false,
            &[],
            None,
        )
        .await
        .unwrap();

    // user/assistant message と run 行が同一 TX で作られている。
    let msg_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message WHERE thread_id = $1 AND tenant_id = $2")
            .bind(thread.id)
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(msg_count, 2, "user+assistant の 2 メッセージ");

    // outbox: 同一 TX で job_queue に enqueue されている。並行実行のワーカー（別テスト）が
    // 先に claim すると行が不可視化/削除され得るため、claim せず直接 SELECT し、さらに
    // 「既にワーカーが claim して run が queued を抜けた」ケースも enqueue の証左として許容する。
    let in_queue: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM job_queue WHERE queue = $1 AND payload->>'run_id' = $2",
    )
    .bind(CHAT_GENERATION_QUEUE)
    .bind(res.run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    let claimed_by_worker = store
        .run_status(c.tenant_id(), res.run_id)
        .await
        .unwrap()
        .is_some_and(|s| s != chat::RunStatus::Queued);
    assert!(
        in_queue > 0 || claimed_by_worker,
        "run_id が job_queue に enqueue されている（または既にワーカーが claim 済み）"
    );
}

#[tokio::test]
async fn claim_lease_fencing_and_exactly_once_append() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(&c, thread.id, "hi", &[], None, None, false, &[], None)
        .await
        .unwrap();
    let run_id = res.run_id;

    // 1 回目 claim（fencing=1）。
    let r1 = store.claim_run(run_id, "w1", 30).await.unwrap().unwrap();
    assert_eq!(r1.fencing_token, 1);

    // 有効リース中の 2 回目 claim は None。
    assert!(store.claim_run(run_id, "w2", 30).await.unwrap().is_none());

    // イベント追記は単調 seq（exactly-once）。
    let s1 = store
        .append_stream_event(
            run_id,
            1,
            &chat::StreamEventKind::Token { text: "a".into() },
        )
        .await
        .unwrap();
    let s2 = store
        .append_stream_event(
            run_id,
            1,
            &chat::StreamEventKind::Token { text: "b".into() },
        )
        .await
        .unwrap();
    assert_eq!(s1, Some(1));
    assert_eq!(s2, Some(2));

    // リースを失効させて takeover（fencing=2）。
    sqlx::query(
        "UPDATE generation_run SET lease_until = now() - interval '1 second' WHERE run_id = $1",
    )
    .bind(run_id)
    .execute(&pool)
    .await
    .unwrap();
    let r2 = store.claim_run(run_id, "w2", 30).await.unwrap().unwrap();
    assert_eq!(r2.fencing_token, 2, "takeover で fencing が上がる");

    // 旧 fencing のゾンビ書込は拒否（None）。
    let zombie = store
        .append_stream_event(
            run_id,
            1,
            &chat::StreamEventKind::Token { text: "z".into() },
        )
        .await
        .unwrap();
    assert_eq!(zombie, None, "旧 fencing のゾンビ書込は拒否");

    // 新 fencing なら追記できる（seq は継続）。
    let s3 = store
        .append_stream_event(
            run_id,
            2,
            &chat::StreamEventKind::Token { text: "c".into() },
        )
        .await
        .unwrap();
    assert_eq!(s3, Some(3));
}

#[tokio::test]
async fn cancel_is_cooperative_and_visible_to_claim() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(&c, thread.id, "hi", &[], None, None, false, &[], None)
        .await
        .unwrap();

    // ユーザー明示停止。
    store
        .request_cancel(&c, thread.id, res.run_id, None)
        .await
        .unwrap();

    // claim すると cancel_requested が見える（ワーカーはキャンセル確定へ）。
    let claimed = store
        .claim_run(res.run_id, "w1", 30)
        .await
        .unwrap()
        .unwrap();
    assert!(
        claimed.cancel_requested,
        "claim 時に cancel_requested が見える"
    );

    // finalize(cancelled) 後、run 状態が cancelled。
    store
        .finalize_run(
            res.run_id,
            claimed.fencing_token,
            chat::RunStatus::Cancelled,
            &[],
            None,
            None,
        )
        .await
        .unwrap();
    let status = store.run_status(c.tenant_id(), res.run_id).await.unwrap();
    assert_eq!(status, Some(chat::RunStatus::Cancelled));
}

/// 会話の操作の監査（書いた順・action と metadata）。
async fn audits(pool: &PgPool, tenant: &str, thread: uuid::Uuid) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT action, metadata FROM audit_log \
         WHERE tenant_id = $1 AND org = 'acme' AND object_id = $2 AND decision = 'allow' \
           AND action IN ('thread.post', 'thread.feedback', 'thread.run.cancel') ORDER BY id",
    )
    .bind(tenant)
    .bind(thread.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn post_feedback_and_cancel_are_audited_with_ids_only() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap()
        .id;
    let posted = store
        .post_message(
            &c,
            thread,
            "発言の本文-7d3a",
            &[],
            None,
            None,
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    let answer = posted.assistant_message_id;
    store
        .set_feedback(&c, thread, answer, -1, Some("slow"), None)
        .await
        .unwrap();
    // 2 回目の取り消し・中止は何も変えないので、残さない。
    for _ in 0..2 {
        store
            .clear_feedback(&c, thread, answer, None)
            .await
            .unwrap();
    }
    let mut touched = Vec::new();
    for _ in 0..2 {
        store
            .request_cancel(&c, thread, posted.run_id, None)
            .await
            .unwrap();
        let at: String = sqlx::query_scalar(
            "SELECT updated_at::text FROM generation_run WHERE run_id = $1 AND tenant_id = $2",
        )
        .bind(posted.run_id)
        .bind(&tenant)
        .fetch_one(&pool)
        .await
        .unwrap();
        touched.push(at);
    }
    assert_eq!(touched[0], touched[1], "2 回目の中止は行を更新しない");

    assert_eq!(
        audits(&pool, &tenant, thread).await,
        vec![
            (
                "thread.post".to_string(),
                json!({
                    "user_message_id": posted.user_message_id,
                    "assistant_message_id": answer,
                    "run_id": posted.run_id,
                })
            ),
            (
                "thread.feedback".to_string(),
                json!({ "message_id": answer, "op": "set" })
            ),
            (
                "thread.feedback".to_string(),
                json!({ "message_id": answer, "op": "clear" })
            ),
            (
                "thread.run.cancel".to_string(),
                json!({ "run_id": posted.run_id })
            ),
        ]
    );
}

#[tokio::test]
async fn replay_returns_events_after_cursor() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(&c, thread.id, "hi", &[], None, None, false, &[], None)
        .await
        .unwrap();
    let run_id = res.run_id;
    store.claim_run(run_id, "w1", 30).await.unwrap().unwrap();
    for t in ["x", "y", "z"] {
        store
            .append_stream_event(run_id, 1, &chat::StreamEventKind::Token { text: t.into() })
            .await
            .unwrap();
    }
    // cursor=1 以降（seq 2,3）だけ返る（Last-Event-ID 再開・非重複）。
    let events = store.replay_events(c.tenant_id(), run_id, 1).await.unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].seq, 2);
    assert_eq!(events[1].seq, 3);

    // イベント行の tenant_id は run 行から写される（複合 FK (tenant_id, run_id) の子・#815）。
    let tenants: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT tenant_id FROM generation_event WHERE run_id = $1")
            .bind(run_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(tenants, vec![tenant.clone()]);

    // 他テナントからは run_id を知っていても読めない（replay も状態も空・#815）。
    assert!(store
        .replay_events("other-tenant", run_id, 0)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store.run_status("other-tenant", run_id).await.unwrap(),
        None
    );

    // DB 自体が親 run と異なる tenant のイベント行を拒否する（アプリの前段確認に頼らない）。
    let err = sqlx::query(
        "INSERT INTO generation_event (run_id, tenant_id, seq, type, payload) \
         VALUES ($1, 'other-tenant', 99, 'token', '{}'::jsonb)",
    )
    .bind(run_id)
    .execute(&pool)
    .await
    .expect_err("親と異なる tenant のイベントは FK 違反");
    assert_eq!(
        err.as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .map(|c| c.to_string())
            .as_deref(),
        Some("23503"),
        "FK 違反であること: {err}"
    );
}

/// 発話ごとのツール指定（#734）は run 行へスナップショットされ、claim で読み戻せる。
/// 語彙に無い名前（後のリリースで消えた等）は claim を失敗させず、読み出し時に落ちる。
#[tokio::test]
async fn requested_tools_are_snapshotted_on_the_run_row() {
    use agent_core::ToolName;
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();

    let res = store
        .post_message_with_model(
            &c,
            thread.id,
            "調べて",
            &[],
            None,
            None,
            false,
            &[],
            None,
            &[ToolName::WebSearch, ToolName::CsvQuery],
            None,
        )
        .await
        .unwrap();
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT requested_tools FROM generation_run WHERE run_id = $1")
            .bind(res.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, serde_json::json!(["web_search", "csv.query"]));
    // 語彙から消えた名前が混ざっていても claim は通り、照合で落ちる（重複も畳む）。
    sqlx::query(
        "UPDATE generation_run \
         SET requested_tools = '[\"web_search\", \"gone_tool\", \"csv.query\", \"web_search\"]'::jsonb \
         WHERE run_id = $1",
    )
    .bind(res.run_id)
    .execute(&pool)
    .await
    .unwrap();
    let run = store
        .claim_run(res.run_id, "w-tools", 30)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        run.requested_tool_names(),
        vec![ToolName::WebSearch, ToolName::CsvQuery]
    );

    // 指定なし（従来の post_message）は空配列（列既定と同じ）。
    let plain = store
        .post_message(&c, thread.id, "hi", &[], None, None, false, &[], None)
        .await
        .unwrap();
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT requested_tools FROM generation_run WHERE run_id = $1")
            .bind(plain.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, serde_json::json!([]));
}

/// 自分が最後に送った発話のモデル選択がスレッドの単体取得に載る（別端末で開いたときの初期値・#1050）。
/// 解決前の選択（requested）があればそれを返し、無い（列以前の）run は解決後の値から推定する。
#[tokio::test]
async fn get_thread_for_view_returns_callers_last_model_choice() {
    use chat::{LastModelChoice, RunModel};
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let view = || async {
        store
            .get_thread_for_view(&c, thread.id, None)
            .await
            .unwrap()
    };
    assert_eq!(
        view().await.last_model_choice,
        None,
        "まだ送っていなければ無い"
    );

    let post = |model: RunModel| {
        let store = store.clone();
        let c = c.clone();
        async move {
            store
                .post_message_with_model(
                    &c,
                    thread.id,
                    "こんにちは",
                    &[],
                    None,
                    None,
                    false,
                    &[],
                    Some(&model),
                    &[],
                    None,
                )
                .await
                .unwrap();
        }
    };
    let choice = |model: Option<&str>, effort: Option<&str>| LastModelChoice {
        model: model.map(str::to_string),
        effort: effort.map(str::to_string),
    };

    // 明示的に選んだモデル。
    post(RunModel {
        model: "model-a".into(),
        effort: Some(llm_gateway::Effort::High),
        auto: false,
        requested: Some(choice(Some("model-a"), Some("high"))),
    })
    .await;
    assert_eq!(
        view().await.last_model_choice,
        Some(choice(Some("model-a"), Some("high")))
    );

    // 既定が特定のモデルの組織での Auto（解決後は既定のモデル・model_auto = false）でも Auto。
    post(RunModel {
        model: "org-default".into(),
        effort: Some(llm_gateway::Effort::Medium),
        auto: false,
        requested: Some(choice(None, None)),
    })
    .await;
    assert_eq!(view().await.last_model_choice, Some(choice(None, None)));

    // 既定のまま思考の深さだけ変えた選択は、モデルを固定せずに思考の深さだけ返す。
    post(RunModel {
        model: "org-default".into(),
        effort: Some(llm_gateway::Effort::Low),
        auto: false,
        requested: Some(choice(None, Some("low"))),
    })
    .await;
    assert_eq!(
        view().await.last_model_choice,
        Some(choice(None, Some("low")))
    );

    // 記録の無い（列以前の）run は解決後の値から推定する（Auto は振り先でなく Auto）。
    post(RunModel {
        model: "model-b".into(),
        effort: None,
        auto: false,
        requested: None,
    })
    .await;
    assert_eq!(
        view().await.last_model_choice,
        Some(choice(Some("model-b"), None))
    );
    post(RunModel {
        model: "auto-target".into(),
        effort: Some(llm_gateway::Effort::Medium),
        auto: true,
        requested: None,
    })
    .await;
    assert_eq!(view().await.last_model_choice, Some(choice(None, None)));

    // 共有先の他人には引き継がない（自分の run だけを見る）。
    let mut bob = ctx(&tenant);
    bob.principal_mut().id = "bob".into();
    let got = store
        .get_thread_for_view(&bob, thread.id, None)
        .await
        .unwrap();
    assert_eq!(got.last_model_choice, None);
    // 選択を使わない経路（get_thread）と一覧には載せない（run を引かない）。
    let got = store.get_thread(&c, thread.id, None).await.unwrap();
    assert_eq!(got.last_model_choice, None);
    let listed = store
        .list_threads(&c, None, None, None, None, 50)
        .await
        .unwrap();
    assert!(listed.iter().all(|t| t.last_model_choice.is_none()));
}
