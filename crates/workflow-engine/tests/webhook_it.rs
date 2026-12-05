//! Webhook の受信（webhook.received・GAP-21・#1474）の結合テスト（実 Postgres ＋ Redis・engine.md §5.7.9）。
//!
//! - 正しい署名の POST で run が 1 本起き、ペイロードに body・query・headers が載る。送り直し（同じ要求・`v1` の
//!   並べ替えと削り・同じ冪等キー）で run が増えない。
//! - 改ざん・別の鍵・時刻の外れ・`.` を含む冪等キー・署名なしは 401 で、受信の記録も run もできない。
//! - 宛先は URL のトークンからだけ決まる（テナント A の URL ＋ テナント B の鍵は 401・本文のテナントの id は効かない）。
//! - 停止スイッチ・無効化・受け口を指さない版・削除・URL の作り直しの後は 404。ゴミ箱から戻して有効化すれば同じ URL。
//! - 鍵の作り直しの猶予・すぐ無効にする・猶予中の 2 回目の作り直し。
//! - filter に合わない受信は記録だけ。起動の失敗は pending になり、再試行で 1 本だけ起きる。pending の間に版が
//!   替わって受け口を指さなくなったら skipped。outbox のイベントの発火と番号がぶつからない。
//! - queued の上限は何も書かずに 429。3 段のレート制限・IP の失敗は成功で減らない。Redis が無ければ 503。
//! - 受信の記録は 7 日で GC。断った受信の監査のまとめ。
//!
//! `STORAGE_TEST_DATABASE_URL` と `REDIS_TEST_URL` が要る（`SHIKI_REQUIRE_IT=1` なら未設定で落ちる）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use authz::TenantId;
use chrono::Utc;
use secrets::{KeyProvider, LocalKeyFileProvider};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;
use workflow_engine::webhook::signature::{sign, IDEMPOTENCY_HEADER, SIGNATURE_HEADER};
use workflow_engine::webhook::{
    IncomingWebhook, IntakeOutcome, RejectAudit, WebhookError, WebhookIntake, WebhookLimits,
    WebhookStore,
};
use workflow_engine::{BucketConfig, LaunchOutcome, RunLauncher, SchedulerStore, TokenBucket};

/// このテストのワークフローの org（テナント・artifact・登録の行と同じ）。
const ORG: &str = "acme";

/// 起動を数え、ペイロードを控える launcher。`fail_first` 回までは一時失敗を返す。
#[derive(Default)]
struct Launcher {
    fail_first: usize,
    calls: AtomicUsize,
    started: AtomicUsize,
    payloads: Mutex<Vec<(i64, Value)>>,
}

#[async_trait]
impl RunLauncher for Launcher {
    async fn launch(
        &self,
        _tenant: &str,
        _workflow: Uuid,
        kind: &str,
        _trigger: &str,
        payload: &Value,
        event_id: Option<i64>,
    ) -> LaunchOutcome {
        assert_eq!(kind, "event");
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_first {
            return LaunchOutcome::Failed("一時的な失敗".into());
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        self.payloads
            .lock()
            .unwrap()
            .push((event_id.unwrap(), payload.clone()));
        LaunchOutcome::Started(Uuid::new_v4())
    }
}

impl Launcher {
    fn failing(n: usize) -> Arc<Self> {
        Arc::new(Launcher {
            fail_first: n,
            ..Launcher::default()
        })
    }
    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
}

struct Env {
    pool: PgPool,
    bucket: TokenBucket,
    keys: Arc<dyn KeyProvider>,
    store: WebhookStore,
}

async fn env() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let Ok(redis_url) = shiki_testenv::var("REDIS_TEST_URL") else {
        eprintln!("REDIS_TEST_URL 未設定のためスキップ");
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
    let client = redis::Client::open(redis_url).expect("redis");
    let conn = redis::aio::ConnectionManager::new(client)
        .await
        .expect("redis conn");
    let keys: Arc<dyn KeyProvider> = Arc::new(LocalKeyFileProvider::from_bytes([7u8; 32]));
    Some(Env {
        store: WebhookStore::new(pool.clone(), keys.clone()),
        pool,
        bucket: TokenBucket::new(conn),
        keys,
    })
}

impl Env {
    fn intake(&self, launcher: Arc<dyn RunLauncher>, limits: WebhookLimits) -> WebhookIntake {
        WebhookIntake::new(
            self.pool.clone(),
            self.keys.clone(),
            Some(self.bucket.clone()),
            limits,
            launcher,
            Arc::new(RejectAudit::new()),
        )
    }

    /// テナントを 1 つ作る（tenant の行と、停止スイッチの値つき）。
    async fn tenant(&self, enabled: bool) -> TenantId {
        let id = self.tenant_without_row(enabled).await;
        sqlx::query(
            "INSERT INTO tenant (tenant_id, org, display_name) VALUES ($1, 'acme', 'webhook it')",
        )
        .bind(id.as_str())
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    /// tenant の行を作らないテナント（single テナンシー・登録していないテナント）。停止スイッチの値だけ書く。
    async fn tenant_without_row(&self, enabled: bool) -> TenantId {
        let id = format!("wh-{}", Uuid::new_v4().simple());
        if enabled {
            sqlx::query(
                "INSERT INTO tenant_workflow_webhook (tenant_id, enabled) VALUES ($1, true)",
            )
            .bind(&id)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        TenantId::parse(id).unwrap()
    }

    /// ワークフロー（artifact）を 1 つ作る。
    async fn workflow(&self, tenant: &TenantId) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO artifact (tenant_id, id, org, kind, name, owner) \
             VALUES ($1, $2, 'acme', 'workflow', $3, 'alice')",
        )
        .bind(tenant.as_str())
        .bind(id)
        .bind(format!("wf-{id}"))
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    /// 有効化する（版 `version` のトリガ `<workflow>:0` が受け口を指す）。
    async fn enable(
        &self,
        tenant: &TenantId,
        workflow_id: Uuid,
        version: i64,
        webhook_id: Uuid,
        filter: Option<Value>,
    ) -> String {
        let trigger_id = format!("{workflow_id}:0");
        sqlx::query(
            "INSERT INTO workflow_registration \
                 (tenant_id, workflow_id, org, status, enabled_version, consented_scopes) \
             VALUES ($1, $2, 'acme', 'enabled', $3, '{}') \
             ON CONFLICT (tenant_id, workflow_id) DO UPDATE \
                SET status = 'enabled', enabled_version = $3",
        )
        .bind(tenant.as_str())
        .bind(workflow_id)
        .bind(version)
        .execute(&self.pool)
        .await
        .unwrap();
        let mut spec = json!({ "scope": { "webhook": webhook_id.to_string() } });
        if let Some(f) = filter {
            spec["filter"] = f;
        }
        sqlx::query(
            "INSERT INTO workflow_trigger \
                 (tenant_id, trigger_id, workflow_id, version, kind, source, spec, enabled) \
             VALUES ($1, $2, $3, $4, 'event', 'webhook.received', $5, true) \
             ON CONFLICT (tenant_id, trigger_id) DO UPDATE \
                SET version = $4, kind = 'event', source = 'webhook.received', spec = $5, \
                    enabled = true",
        )
        .bind(tenant.as_str())
        .bind(&trigger_id)
        .bind(workflow_id)
        .bind(version)
        .bind(&spec)
        .execute(&self.pool)
        .await
        .unwrap();
        trigger_id
    }

    async fn count(&self, sql: &str, tenant: &TenantId) -> i64 {
        sqlx::query_scalar(sql)
            .bind(tenant.as_str())
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn deliveries(&self, tenant: &TenantId) -> i64 {
        self.count(
            "SELECT count(*) FROM webhook_delivery WHERE tenant_id = $1",
            tenant,
        )
        .await
    }

    async fn firings(&self, tenant: &TenantId) -> i64 {
        self.count(
            "SELECT count(*) FROM trigger_firing WHERE tenant_id = $1",
            tenant,
        )
        .await
    }
}

/// ふつうに発行・有効化した受け口（テナント・ワークフロー・トークン・鍵・トリガ）。
struct Hook {
    tenant: TenantId,
    workflow_id: Uuid,
    webhook_id: Uuid,
    token: String,
    secret: String,
    trigger_id: String,
}

async fn hook(env: &Env, filter: Option<Value>) -> Hook {
    let tenant = env.tenant(true).await;
    hook_in(env, tenant, filter).await
}

/// 決まったテナントに受け口を発行し、それを指すトリガを有効にする。
async fn hook_in(env: &Env, tenant: TenantId, filter: Option<Value>) -> Hook {
    let workflow_id = env.workflow(&tenant).await;
    let issued = env
        .store
        .issue(&tenant, ORG, workflow_id, "alice")
        .await
        .unwrap();
    let trigger_id = env
        .enable(&tenant, workflow_id, 1, issued.webhook_id, filter)
        .await;
    Hook {
        tenant,
        workflow_id,
        webhook_id: issued.webhook_id,
        token: issued.token,
        secret: issued.secret,
        trigger_id,
    }
}

/// 署名つきの要求のヘッダー（`v1` は `macs` の順）。
fn signed_headers(t: i64, idem: Option<&str>, macs: &[String]) -> Vec<(String, String)> {
    let mut sig = format!("t={t}");
    for m in macs {
        sig.push_str(",v1=");
        sig.push_str(m);
    }
    let mut h = vec![
        ("content-type".to_string(), "application/json".to_string()),
        (SIGNATURE_HEADER.to_string(), sig),
        ("authorization".to_string(), "Bearer leak".to_string()),
        ("x-forwarded-for".to_string(), "198.51.100.1".to_string()),
        ("x-event".to_string(), "opened".to_string()),
    ];
    if let Some(k) = idem {
        h.push((IDEMPOTENCY_HEADER.to_string(), k.to_string()));
    }
    h
}

type Headers = Vec<(String, String)>;

fn incoming<'a>(
    token: &'a str,
    ip: &'a str,
    body: &'a [u8],
    headers: Vec<(String, String)>,
) -> IncomingWebhook<'a> {
    IncomingWebhook {
        token,
        client_ip: ip.parse().expect("IP"),
        body,
        json: serde_json::from_slice(body).unwrap(),
        query: vec![("source".into(), "a".into()), ("source".into(), "b".into())],
        headers,
    }
}

/// 鍵 `secret` で正しく署名した要求を送る。
async fn send(
    intake: &WebhookIntake,
    token: &str,
    ip: &str,
    secret: &str,
    body: &[u8],
    idem: Option<&str>,
) -> IntakeOutcome {
    let t = Utc::now().timestamp();
    let mac = sign(secret, t, idem, body);
    intake
        .receive(incoming(token, ip, body, signed_headers(t, idem, &[mac])))
        .await
}

fn accepted(o: &IntakeOutcome) -> (Uuid, bool) {
    match o {
        IntakeOutcome::Accepted {
            delivery_id,
            duplicate,
        } => (*delivery_id, *duplicate),
        other => panic!("202 のはず: {other:?}"),
    }
}

/// テストごとに別の IP（Redis の数え口を他のテストと分ける）。
fn ip() -> String {
    std::net::Ipv6Addr::from(Uuid::new_v4().as_u128()).to_string()
}

#[tokio::test]
async fn a_signed_post_starts_one_run_and_resends_do_not_add_runs() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    let body = br#"{"action":"opened","tenant_id":"someone-else"}"#;
    let t = Utc::now().timestamp();
    let mac = sign(&h.secret, t, None, body);
    let first = intake
        .receive(incoming(
            &h.token,
            &ip,
            body,
            signed_headers(t, None, std::slice::from_ref(&mac)),
        ))
        .await;
    let (delivery_id, duplicate) = accepted(&first);
    assert!(!duplicate);
    assert_eq!(launcher.started(), 1);
    // ペイロード（`$from trigger`）: 受信の id・時刻・本文・クエリ（最後の値）・見せてよいヘッダーだけ。
    let (event_id, payload) = launcher.payloads.lock().unwrap()[0].clone();
    assert!(event_id < 0, "Webhook の発火は負の event_id: {event_id}");
    assert_eq!(payload["delivery_id"], json!(delivery_id.to_string()));
    assert!(payload["received_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(payload["body"]["action"], "opened");
    assert_eq!(payload["query"], json!({ "source": "b" }));
    assert_eq!(payload["headers"]["x-event"], "opened");
    for hidden in ["authorization", "x-forwarded-for", "shiki-signature"] {
        assert!(payload["headers"].get(hidden).is_none(), "{hidden}");
    }
    // 同じ要求・v1 を並べ替えて別の鍵の値を足した要求・片方に削った要求は、同じ受信。
    let other = sign("whsec_other", t, None, body);
    for macs in [
        vec![mac.clone()],
        vec![other.clone(), mac.clone()],
        vec![mac.clone(), other],
    ] {
        let again = intake
            .receive(incoming(
                &h.token,
                &ip,
                body,
                signed_headers(t, None, &macs),
            ))
            .await;
        assert_eq!(accepted(&again), (delivery_id, true));
    }
    // 同じ冪等キーなら、時刻を変えて署名し直しても同じ受信。
    let first_k = send(&intake, &h.token, &ip, &h.secret, body, Some("evt-1")).await;
    let (k_id, dup) = accepted(&first_k);
    assert!(!dup);
    let again = send(
        &intake,
        &h.token,
        &ip,
        &h.secret,
        br#"{"x":1}"#,
        Some("evt-1"),
    )
    .await;
    assert_eq!(accepted(&again), (k_id, true));
    assert_eq!(launcher.started(), 2);
    assert_eq!(env.deliveries(&h.tenant).await, 2);
    let outcomes: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM trigger_firing WHERE tenant_id = $1 ORDER BY event_id",
    )
    .bind(h.tenant.as_str())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(outcomes, vec!["fired", "fired"]);
    // 受け付けた受信は監査に残る（本文とヘッダーは載せない）。
    let audits: Vec<(String, Value)> = sqlx::query_as(
        "SELECT actor, metadata FROM audit_log WHERE tenant_id = $1 AND action = 'workflow.webhook.receive'",
    )
    .bind(h.tenant.as_str())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(audits.len(), 2);
    assert_eq!(
        audits[0].0,
        format!("webhook:{}|{}", h.tenant.as_str(), h.webhook_id)
    );
    let text = audits[0].1.to_string();
    assert!(!text.contains("opened") && !text.contains(&h.token) && !text.contains(&ip));
    // 最近の受信（新しい順・結果つき・本文なし）。
    let recent = env
        .store
        .recent_deliveries(&h.tenant, ORG, h.workflow_id, h.webhook_id)
        .await
        .unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].delivery_id, k_id);
    assert!(recent.iter().all(|d| d.outcome == "fired"));
}

#[tokio::test]
async fn bad_signatures_are_refused_without_a_record() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let other = hook(&env, None).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    let body = br#"{"a":1}"#;
    let now = Utc::now().timestamp();
    let cases: Vec<(&str, Headers)> = vec![
        (
            "本文の改ざん",
            signed_headers(now, None, &[sign(&h.secret, now, None, br#"{"a":2}"#)]),
        ),
        (
            "別のワークフローの鍵",
            signed_headers(now, None, &[sign(&other.secret, now, None, body)]),
        ),
        (
            "時刻の外れ",
            signed_headers(now - 301, None, &[sign(&h.secret, now - 301, None, body)]),
        ),
        (
            "冪等キーの書き換え",
            signed_headers(now, Some("k2"), &[sign(&h.secret, now, Some("k1"), body)]),
        ),
        (
            "`.` を含む冪等キー",
            signed_headers(now, Some("k.1"), &[sign(&h.secret, now, Some("k.1"), body)]),
        ),
        (
            "署名なし",
            vec![("content-type".into(), "application/json".into())],
        ),
        (
            "読めない署名",
            vec![(SIGNATURE_HEADER.into(), "v1=zz".into())],
        ),
    ];
    for (what, headers) in cases {
        let out = intake.receive(incoming(&h.token, &ip, body, headers)).await;
        assert_eq!(out, IntakeOutcome::Unauthorized, "{what}");
    }
    // キーと本文の境目をずらした要求（キー `k`・本文 `1.2` の署名で、キー `k.1`・本文 `2`）。
    let mac = sign(&h.secret, now, Some("k"), b"1.2");
    let shifted = IncomingWebhook {
        json: json!(2),
        ..incoming(
            &h.token,
            &ip,
            b"2",
            signed_headers(now, Some("k.1"), &[mac]),
        )
    };
    assert_eq!(intake.receive(shifted).await, IntakeOutcome::Unauthorized);
    assert_eq!(env.deliveries(&h.tenant).await, 0);
    assert_eq!(env.firings(&h.tenant).await, 0);
    assert_eq!(launcher.started(), 0);
    // 断った受信は受け口ごと・理由ごとにまとめて監査に残る。
    let written = intake.rejects().flush(&env.pool).await;
    assert!(written >= 1);
    let count: Value = sqlx::query_scalar(
        "SELECT metadata->'count' FROM audit_log \
         WHERE tenant_id = $1 AND action = 'workflow.webhook.reject' AND metadata->>'reason' = 'signature'",
    )
    .bind(h.tenant.as_str())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(count, json!(8));
}

/// 宛先は URL のトークンからだけ決まる（テナント越境・PIT-58 ①）。
#[tokio::test]
async fn the_destination_comes_only_from_the_url_tenant_isolation() {
    let Some(env) = env().await else { return };
    let a = hook(&env, None).await;
    let b = hook(&env, None).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    // A の URL に B の鍵で署名した要求は 401（B は起きない）。
    let out = send(&intake, &a.token, &ip, &b.secret, b"{}", None).await;
    assert_eq!(out, IntakeOutcome::Unauthorized);
    // B の要求の本文に A の id を載せても、起きるのは B だけ。
    let body = serde_json::to_vec(&json!({
        "tenant_id": a.tenant.as_str(),
        "workflow_id": a.workflow_id,
        "webhook_id": a.webhook_id,
    }))
    .unwrap();
    accepted(&send(&intake, &b.token, &ip, &b.secret, &body, None).await);
    assert_eq!(env.deliveries(&a.tenant).await, 0);
    assert_eq!(env.deliveries(&b.tenant).await, 1);
    assert_eq!(launcher.started(), 1);
    // 形の違うトークン・無いトークンは 404。
    for token in ["", "short", &"A".repeat(43)] {
        let out = send(&intake, token, &ip, &a.secret, b"{}", None).await;
        assert_eq!(out, IntakeOutcome::NotFound, "{token}");
    }
}

/// tenant の行の無いテナント（single テナンシー・migration 0174）でも、許可すれば受け付ける。
#[tokio::test]
async fn a_tenant_without_a_registry_row_receives_once_allowed() {
    let Some(env) = env().await else { return };
    let tenant = env.tenant_without_row(true).await;
    let h = hook_in(&env, tenant, None).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    accepted(&send(&intake, &h.token, &ip, &h.secret, b"{}", None).await);
    assert_eq!(launcher.started(), 1);
    env.store
        .set_tenant_enabled(&h.tenant, false, "admin")
        .await
        .unwrap();
    let out = send(&intake, &h.token, &ip, &h.secret, br#"{"n":2}"#, None).await;
    assert_eq!(out, IntakeOutcome::NotFound);
}

#[tokio::test]
async fn unreachable_states_are_one_404_and_restoring_keeps_the_url() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    let send_ok = |token: String| {
        let intake = &intake;
        let ip = ip.clone();
        let secret = h.secret.clone();
        async move { send(intake, &token, &ip, &secret, b"{}", None).await }
    };
    accepted(&send_ok(h.token.clone()).await);

    // テナントの停止スイッチ。
    assert!(env
        .store
        .set_tenant_enabled(&h.tenant, false, "admin")
        .await
        .unwrap());
    assert!(!env
        .store
        .set_tenant_enabled(&h.tenant, false, "admin")
        .await
        .unwrap());
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    assert!(matches!(
        env.store
            .issue(&h.tenant, ORG, h.workflow_id, "alice")
            .await,
        Err(WebhookError::Disabled)
    ));
    assert!(matches!(
        env.store
            .rotate_url(&h.tenant, ORG, h.workflow_id, h.webhook_id)
            .await,
        Err(WebhookError::Disabled)
    ));
    env.store
        .set_tenant_enabled(&h.tenant, true, "admin")
        .await
        .unwrap();
    accepted(&send_ok(h.token.clone()).await);

    // テナントの撤去中（tenant の行があるときだけ状態を見る）。
    for status in ["deleting", "active"] {
        sqlx::query("UPDATE tenant SET status = $2 WHERE tenant_id = $1")
            .bind(h.tenant.as_str())
            .bind(status)
            .execute(&env.pool)
            .await
            .unwrap();
        if status == "deleting" {
            assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
        } else {
            accepted(&send_ok(h.token.clone()).await);
        }
    }

    // 無効化中。
    sqlx::query("UPDATE workflow_registration SET status = 'disabled' WHERE tenant_id = $1")
        .bind(h.tenant.as_str())
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    // 受け口を指さない版を有効化。
    let elsewhere = env
        .store
        .issue(&h.tenant, ORG, h.workflow_id, "alice")
        .await
        .unwrap();
    env.enable(&h.tenant, h.workflow_id, 2, elsewhere.webhook_id, None)
        .await;
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    env.enable(&h.tenant, h.workflow_id, 3, h.webhook_id, None)
        .await;
    accepted(&send_ok(h.token.clone()).await);

    // 論理削除（0146 のトリガが無効化する）→ 戻して有効化すれば同じ URL。
    sqlx::query("UPDATE artifact SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
        .bind(h.tenant.as_str())
        .bind(h.workflow_id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    sqlx::query("UPDATE artifact SET deleted_at = NULL WHERE tenant_id = $1 AND id = $2")
        .bind(h.tenant.as_str())
        .bind(h.workflow_id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    env.enable(&h.tenant, h.workflow_id, 3, h.webhook_id, None)
        .await;
    accepted(&send_ok(h.token.clone()).await);

    // URL の作り直し: 前の URL はすぐ 404・鍵はそのまま・作り直した後も URL を見られる。
    let new_token = env
        .store
        .rotate_url(&h.tenant, ORG, h.workflow_id, h.webhook_id)
        .await
        .unwrap();
    assert_eq!(send_ok(h.token.clone()).await, IntakeOutcome::NotFound);
    accepted(&send_ok(new_token.clone()).await);
    let views = env.store.list(&h.tenant, ORG, h.workflow_id).await.unwrap();
    let view = views.iter().find(|v| v.webhook_id == h.webhook_id).unwrap();
    assert_eq!(view.token, new_token);

    // 消去: 経路と受信の記録も消え、404。
    env.store
        .delete(&h.tenant, ORG, h.workflow_id, h.webhook_id)
        .await
        .unwrap();
    assert_eq!(send_ok(new_token).await, IntakeOutcome::NotFound);
    let routes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workflow_webhook_route WHERE tenant_id = $1 AND webhook_id = $2",
    )
    .bind(h.tenant.as_str())
    .bind(h.webhook_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(routes, 0);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_delivery WHERE tenant_id = $1 AND webhook_id = $2",
    )
    .bind(h.tenant.as_str())
    .bind(h.webhook_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn secret_rotation_keeps_the_previous_key_for_the_grace_only() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let intake = env.intake(Arc::new(Launcher::default()), WebhookLimits::default());
    let ip = ip();
    let mut n = 0;
    let mut body = || {
        n += 1;
        serde_json::to_vec(&json!({ "n": n })).unwrap()
    };
    let second = env
        .store
        .rotate_secret(&h.tenant, ORG, h.workflow_id, h.webhook_id, false)
        .await
        .unwrap();
    assert_ne!(second, h.secret);
    accepted(&send(&intake, &h.token, &ip, &h.secret, &body(), None).await);
    accepted(&send(&intake, &h.token, &ip, &second, &body(), None).await);
    let views = env.store.list(&h.tenant, ORG, h.workflow_id).await.unwrap();
    assert!(views[0].prev_secret_expires_at.is_some());
    // 猶予中にもう一度作り直すと、最初の鍵はすぐに無効（前の鍵の枠は 1 つ）。
    let third = env
        .store
        .rotate_secret(&h.tenant, ORG, h.workflow_id, h.webhook_id, false)
        .await
        .unwrap();
    assert_eq!(
        send(&intake, &h.token, &ip, &h.secret, &body(), None).await,
        IntakeOutcome::Unauthorized
    );
    accepted(&send(&intake, &h.token, &ip, &second, &body(), None).await);
    accepted(&send(&intake, &h.token, &ip, &third, &body(), None).await);
    // 猶予が切れた前の鍵は通らない。
    sqlx::query(
        "UPDATE workflow_webhook SET prev_secret_expires_at = now() - interval '1 second' \
         WHERE tenant_id = $1",
    )
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        send(&intake, &h.token, &ip, &second, &body(), None).await,
        IntakeOutcome::Unauthorized
    );
    // 前の鍵をすぐ無効にする作り直し。
    let fourth = env
        .store
        .rotate_secret(&h.tenant, ORG, h.workflow_id, h.webhook_id, true)
        .await
        .unwrap();
    assert_eq!(
        send(&intake, &h.token, &ip, &third, &body(), None).await,
        IntakeOutcome::Unauthorized
    );
    accepted(&send(&intake, &h.token, &ip, &fourth, &body(), None).await);
    // ほかのワークフローの受け口は作り直せない・消せない。
    let stranger = env.workflow(&h.tenant).await;
    assert!(matches!(
        env.store
            .rotate_secret(&h.tenant, ORG, stranger, h.webhook_id, true)
            .await,
        Err(WebhookError::NotFound)
    ));
    assert!(matches!(
        env.store
            .delete(&h.tenant, ORG, stranger, h.webhook_id)
            .await,
        Err(WebhookError::NotFound)
    ));
}

#[tokio::test]
async fn sealed_columns_are_bound_to_their_row_and_purpose() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let g = hook(&env, None).await;
    // 鍵の暗号文を URL のトークンの列へ移すと開けない。
    sqlx::query(
        "UPDATE workflow_webhook SET token_sealed = secret_sealed, token_nonce = secret_nonce \
         WHERE tenant_id = $1",
    )
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    assert!(matches!(
        env.store.list(&h.tenant, ORG, h.workflow_id).await,
        Err(WebhookError::Crypto(_))
    ));
    // 別の行（別テナント）の暗号素材をまるごと写しても開けない。
    sqlx::query(
        "UPDATE workflow_webhook w SET token_sealed = s.token_sealed, token_nonce = s.token_nonce, \
             encrypted_dek = s.encrypted_dek, dek_nonce = s.dek_nonce \
           FROM workflow_webhook s \
          WHERE w.tenant_id = $1 AND s.tenant_id = $2",
    )
    .bind(g.tenant.as_str())
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    assert!(matches!(
        env.store.list(&g.tenant, ORG, g.workflow_id).await,
        Err(WebhookError::Crypto(_))
    ));
}

#[tokio::test]
async fn filtered_deliveries_are_recorded_without_firing() {
    let Some(env) = env().await else { return };
    let filter = json!({ "cmp": { "left": { "$from": "trigger", "path": "/body/action" }, "op": "eq", "right": "opened" } });
    let h = hook(&env, Some(filter)).await;
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    let out = send(
        &intake,
        &h.token,
        &ip,
        &h.secret,
        br#"{"action":"closed"}"#,
        None,
    )
    .await;
    let (id, _) = accepted(&out);
    assert_eq!(env.firings(&h.tenant).await, 0);
    assert_eq!(launcher.started(), 0);
    // 送り直しも同じ受信。
    let recent = env
        .store
        .recent_deliveries(&h.tenant, ORG, h.workflow_id, h.webhook_id)
        .await
        .unwrap();
    assert_eq!(recent[0].delivery_id, id);
    assert_eq!(recent[0].outcome, "filtered");
    accepted(
        &send(
            &intake,
            &h.token,
            &ip,
            &h.secret,
            br#"{"action":"opened"}"#,
            None,
        )
        .await,
    );
    assert_eq!(launcher.started(), 1);
}

/// 起動の一時失敗は pending のまま再試行で 1 本だけ起き、版が替わって受け口を指さなくなったら skipped。
#[tokio::test]
async fn pending_firings_retry_once_and_skip_when_the_trigger_moved() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let launcher = Launcher::failing(1);
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    accepted(&send(&intake, &h.token, &ip, &h.secret, br#"{"n":1}"#, None).await);
    assert_eq!(launcher.started(), 0);
    let state: (String, i32) =
        sqlx::query_as("SELECT outcome, attempts FROM trigger_firing WHERE tenant_id = $1")
            .bind(h.tenant.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(state, ("pending".to_string(), 1));
    let scheduler = SchedulerStore::new(env.pool.clone());
    let later = Utc::now() + chrono::TimeDelta::hours(1);
    for _ in 0..2 {
        scheduler
            .retry_pending_firings(later, Some(h.tenant.as_str()), launcher.as_ref())
            .await
            .unwrap();
    }
    assert_eq!(launcher.started(), 1, "再試行は 1 本だけ起こす");

    // 2 件目は記録の後・発火の前で落ちたものとして作る（pending の行だけがある）。版を替えて同じ番号のトリガが
    // ほかの受け口を指すようになったら、古い受信は skipped で閉じる。
    let failing = Launcher::failing(usize::MAX);
    let intake2 = env.intake(failing, WebhookLimits::default());
    accepted(&send(&intake2, &h.token, &ip, &h.secret, br#"{"n":2}"#, None).await);
    let elsewhere = env
        .store
        .issue(&h.tenant, ORG, h.workflow_id, "alice")
        .await
        .unwrap();
    env.enable(&h.tenant, h.workflow_id, 2, elsewhere.webhook_id, None)
        .await;
    scheduler
        .retry_pending_firings(later, Some(h.tenant.as_str()), launcher.as_ref())
        .await
        .unwrap();
    assert_eq!(launcher.started(), 1);
    let outcomes: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM trigger_firing WHERE tenant_id = $1 ORDER BY event_id DESC",
    )
    .bind(h.tenant.as_str())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(outcomes, vec!["fired", "skipped"]);

    // filter が後から合わなくなった pending も skipped（版が替わって filter が付いた）。
    let k = hook(&env, None).await;
    let intake3 = env.intake(Launcher::failing(usize::MAX), WebhookLimits::default());
    accepted(
        &send(
            &intake3,
            &k.token,
            &ip,
            &k.secret,
            br#"{"action":"closed"}"#,
            None,
        )
        .await,
    );
    let filter = json!({ "cmp": { "left": { "$from": "trigger", "path": "/body/action" }, "op": "eq", "right": "opened" } });
    env.enable(&k.tenant, k.workflow_id, 2, k.webhook_id, Some(filter))
        .await;
    scheduler
        .retry_pending_firings(later, Some(k.tenant.as_str()), launcher.as_ref())
        .await
        .unwrap();
    let outcome: String =
        sqlx::query_scalar("SELECT outcome FROM trigger_firing WHERE tenant_id = $1")
            .bind(k.tenant.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(outcome, "skipped");
    assert_eq!(launcher.started(), 1);
}

/// 同じトリガの番号で outbox のイベントに発火したことがあっても、受信は古い発火の行に当たらない。
#[tokio::test]
async fn webhook_firings_never_collide_with_outbox_event_ids() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    for event_id in 1..=3_i64 {
        sqlx::query(
            "INSERT INTO trigger_firing (tenant_id, trigger_id, event_id, outcome) \
             VALUES ($1, $2, $3, 'fired')",
        )
        .bind(h.tenant.as_str())
        .bind(&h.trigger_id)
        .bind(event_id)
        .execute(&env.pool)
        .await
        .unwrap();
    }
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    accepted(&send(&intake, &h.token, &ip(), &h.secret, b"{}", None).await);
    assert_eq!(launcher.started(), 1);
    let negatives: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM trigger_firing WHERE tenant_id = $1 AND event_id < 0 AND outcome = 'fired'",
    )
    .bind(h.tenant.as_str())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(negatives, 1);
}

#[tokio::test]
async fn a_full_queue_is_429_and_records_nothing() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    sqlx::query(
        "INSERT INTO workflow_run (tenant_id, run_id, org, workflow_id, version, trigger_kind, \
                                   principal, status) \
         SELECT $1, gen_random_uuid(), 'acme', $2, 1, 'event', $2::text, 'queued' \
           FROM generate_series(1, 1000)",
    )
    .bind(h.tenant.as_str())
    .bind(h.workflow_id)
    .execute(&env.pool)
    .await
    .unwrap();
    let launcher = Arc::new(Launcher::default());
    let intake = env.intake(launcher.clone(), WebhookLimits::default());
    let ip = ip();
    let out = send(&intake, &h.token, &ip, &h.secret, b"{}", Some("q-1")).await;
    assert_eq!(out.status(), 429);
    assert!(out.retry_after_secs().unwrap() > 0);
    assert_eq!(env.deliveries(&h.tenant).await, 0);
    // 空いたら同じ要求（同じ冪等キー）が受け付けられる。
    sqlx::query("DELETE FROM workflow_run WHERE tenant_id = $1")
        .bind(h.tenant.as_str())
        .execute(&env.pool)
        .await
        .unwrap();
    let (_, dup) = accepted(&send(&intake, &h.token, &ip, &h.secret, b"{}", Some("q-1")).await);
    assert!(!dup);
    assert_eq!(launcher.started(), 1);
}

#[tokio::test]
async fn rate_limits_apply_per_webhook_and_tenant_and_count_only_failures_per_ip() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let tight = BucketConfig {
        capacity: 2,
        refill_per_sec: 0.001,
    };
    let limits = WebhookLimits {
        ip_fail: tight,
        webhook: tight,
        ..WebhookLimits::default()
    };
    let intake = env.intake(Arc::new(Launcher::default()), limits);
    let ip = ip();
    let mut n = 0;
    let mut body = || {
        n += 1;
        serde_json::to_vec(&json!({ "n": n })).unwrap()
    };
    accepted(&send(&intake, &h.token, &ip, &h.secret, &body(), None).await);
    accepted(&send(&intake, &h.token, &ip, &h.secret, &body(), None).await);
    let third = send(&intake, &h.token, &ip, &h.secret, &body(), None).await;
    assert_eq!(third.status(), 429, "受け口の段");
    assert!(third.retry_after_secs().unwrap() >= 1);
    assert_eq!(env.deliveries(&h.tenant).await, 2);

    // 通った要求は IP の失敗の段を減らさない（同じ IP の別テナントを締め出さない）。
    let others: Vec<Hook> = vec![hook(&env, None).await, hook(&env, None).await];
    let shared = self::ip();
    for o in &others {
        for _ in 0..2 {
            accepted(&send(&intake, &o.token, &shared, &o.secret, &body(), None).await);
        }
    }
    // 失敗（404）は IP の段を減らし、尽きたら引き当ての前に 429。別の IP は通る。
    for _ in 0..2 {
        let out = send(&intake, &"B".repeat(43), &shared, &h.secret, &body(), None).await;
        assert_eq!(out, IntakeOutcome::NotFound);
    }
    let blocked = send(
        &intake,
        &others[0].token,
        &shared,
        &others[0].secret,
        &body(),
        None,
    )
    .await;
    assert_eq!(blocked.status(), 429, "IP の失敗の段");
    let fresh = self::ip();
    let t = hook(&env, None).await;
    accepted(&send(&intake, &t.token, &fresh, &t.secret, &body(), None).await);

    // 同時に来た失敗も上限を越えない（先に 1 つ取ってから引き当てる）。
    let burst = self::ip();
    let bodies: Vec<Vec<u8>> = (0..20).map(|_| body()).collect();
    let wrong = "C".repeat(43);
    let outs = futures::future::join_all(
        bodies
            .iter()
            .map(|b| send(&intake, &wrong, &burst, &h.secret, b, None)),
    )
    .await;
    let not_found = outs
        .iter()
        .filter(|o| **o == IntakeOutcome::NotFound)
        .count();
    assert_eq!(not_found, 2, "引き当てまで進んだのは上限の数だけ: {outs:?}");
    assert!(outs.iter().all(|o| o.status() == 404 || o.status() == 429));

    // テナントの段（同じテナントの 2 つの受け口で分け合う）。
    let tenant_tight = WebhookLimits {
        tenant: tight,
        ..WebhookLimits::default()
    };
    let intake = env.intake(Arc::new(Launcher::default()), tenant_tight);
    let u = hook(&env, None).await;
    let w2 = env.workflow(&u.tenant).await;
    let issued2 = env.store.issue(&u.tenant, ORG, w2, "alice").await.unwrap();
    env.enable(&u.tenant, w2, 1, issued2.webhook_id, None).await;
    let ip3 = self::ip();
    accepted(&send(&intake, &u.token, &ip3, &u.secret, &body(), None).await);
    accepted(
        &send(
            &intake,
            &issued2.token,
            &ip3,
            &issued2.secret,
            &body(),
            None,
        )
        .await,
    );
    let over = send(&intake, &u.token, &ip3, &u.secret, &body(), None).await;
    assert_eq!(over.status(), 429, "テナントの段");
}

#[tokio::test]
async fn without_redis_nothing_is_recorded_and_the_answer_is_503() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let intake = WebhookIntake::new(
        env.pool.clone(),
        env.keys.clone(),
        None,
        WebhookLimits::default(),
        Arc::new(Launcher::default()),
        Arc::new(RejectAudit::new()),
    );
    let out = send(&intake, &h.token, &ip(), &h.secret, b"{}", None).await;
    assert_eq!(out, IntakeOutcome::Unavailable);
    // 応答しない Redis（接続は受けるが何も返さない）も、待ち続けずに 503（fail-closed）。
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    // 接続の初めの命令（CLIENT SETINFO など）には OK を返し、レート制限の Lua（EVALSHA・EVAL）からは黙る。
    let holder = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut sock, _)) = silent.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let mut quiet = false;
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]).to_ascii_uppercase();
                    quiet |= chunk.contains("EVAL");
                    if quiet {
                        continue;
                    }
                    let commands = chunk
                        .split("\r\n")
                        .filter(|line| line.starts_with('*'))
                        .count();
                    for _ in 0..commands {
                        if sock.write_all(b"+OK\r\n").await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    let client = redis::Client::open(format!("redis://127.0.0.1:{port}/")).unwrap();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        redis::aio::ConnectionManager::new(client),
    )
    .await
    .expect("接続そのものは受ける")
    .expect("接続そのものは受ける");
    let intake = WebhookIntake::new(
        env.pool.clone(),
        env.keys.clone(),
        Some(TokenBucket::new(conn)),
        WebhookLimits::default(),
        Arc::new(Launcher::default()),
        Arc::new(RejectAudit::new()),
    );
    let started = std::time::Instant::now();
    let out = send(&intake, &h.token, &ip(), &h.secret, b"{}", None).await;
    assert_eq!(out, IntakeOutcome::Unavailable);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    holder.abort();
    assert_eq!(env.deliveries(&h.tenant).await, 0);
}

#[tokio::test]
async fn store_reports_ids_and_refuses_missing_workflows() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let ids = env
        .store
        .ids_of_workflow(&h.tenant, ORG, h.workflow_id)
        .await
        .unwrap();
    assert_eq!(
        ids.into_iter().collect::<Vec<_>>(),
        vec![h.webhook_id.to_string()]
    );
    // 削除済み・無いワークフローには発行できない。
    assert!(matches!(
        env.store
            .issue(&h.tenant, ORG, Uuid::new_v4(), "alice")
            .await,
        Err(WebhookError::NotFound)
    ));
    // ほかのワークフローの受け口の最近の受信は見えない。
    let stranger = env.workflow(&h.tenant).await;
    assert!(matches!(
        env.store
            .recent_deliveries(&h.tenant, ORG, stranger, h.webhook_id)
            .await,
        Err(WebhookError::NotFound)
    ));
    // 別の org からは、同じテナントでも受け口を見られず、発行も作り直しもできない（org は隔離境界・PIT-45）。
    let other = "other-org";
    assert!(env
        .store
        .list(&h.tenant, other, h.workflow_id)
        .await
        .unwrap()
        .is_empty());
    assert!(env
        .store
        .ids_of_workflow(&h.tenant, other, h.workflow_id)
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        env.store
            .issue(&h.tenant, other, h.workflow_id, "mallory")
            .await,
        Err(WebhookError::NotFound)
    ));
    for res in [
        env.store
            .rotate_url(&h.tenant, other, h.workflow_id, h.webhook_id)
            .await
            .map(|_| ()),
        env.store
            .rotate_secret(&h.tenant, other, h.workflow_id, h.webhook_id, true)
            .await
            .map(|_| ()),
        env.store
            .recent_deliveries(&h.tenant, other, h.workflow_id, h.webhook_id)
            .await
            .map(|_| ()),
        env.store
            .delete(&h.tenant, other, h.workflow_id, h.webhook_id)
            .await,
    ] {
        assert!(matches!(res, Err(WebhookError::NotFound)), "{res:?}");
    }
    assert_eq!(
        env.store
            .list(&h.tenant, ORG, h.workflow_id)
            .await
            .unwrap()
            .len(),
        1
    );
    // 停止スイッチの既定はオフ。
    let fresh = env.tenant(false).await;
    assert!(!env.store.tenant_enabled(&fresh).await.unwrap());
    let w = env.workflow(&fresh).await;
    assert!(matches!(
        env.store.issue(&fresh, ORG, w, "alice").await,
        Err(WebhookError::Disabled)
    ));
    // tenant の行が無いテナント（single テナンシー）でも切り替えられる（migration 0174）。オフのままは変わらない。
    let single = env.tenant_without_row(false).await;
    assert!(!env
        .store
        .set_tenant_enabled(&single, false, "admin")
        .await
        .unwrap());
    assert!(env
        .store
        .set_tenant_enabled(&single, true, "admin")
        .await
        .unwrap());
    assert!(env.store.tenant_enabled(&single).await.unwrap());
    assert!(!env
        .store
        .set_tenant_enabled(&single, true, "admin")
        .await
        .unwrap());
    let w = env.workflow(&single).await;
    env.store.issue(&single, ORG, w, "alice").await.unwrap();
    // 行の無いテナントで同時に 2 回オンにしても、「変わった」は 1 回だけ（監査が 2 行残らない）。
    for _ in 0..5 {
        let race = env.tenant_without_row(false).await;
        let (a, b) = tokio::join!(
            env.store.set_tenant_enabled(&race, true, "admin"),
            env.store.set_tenant_enabled(&race, true, "admin"),
        );
        assert_eq!([a.unwrap(), b.unwrap()].iter().filter(|c| **c).count(), 1);
        assert!(env.store.tenant_enabled(&race).await.unwrap());
    }
}

#[tokio::test]
async fn deliveries_are_purged_after_seven_days() {
    let Some(env) = env().await else { return };
    let h = hook(&env, None).await;
    let intake = env.intake(Arc::new(Launcher::default()), WebhookLimits::default());
    let ip = ip();
    accepted(&send(&intake, &h.token, &ip, &h.secret, br#"{"n":1}"#, None).await);
    accepted(&send(&intake, &h.token, &ip, &h.secret, br#"{"n":2}"#, None).await);
    sqlx::query(
        "UPDATE webhook_delivery SET received_at = now() - interval '8 days' \
         WHERE tenant_id = $1 AND id = (SELECT min(id) FROM webhook_delivery WHERE tenant_id = $1)",
    )
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    let report =
        workflow_engine::RunStore::new(env.pool.clone(), workflow_engine::DEFAULT_LEASE_SECS)
            .purge_tenant_history(h.tenant.as_str())
            .await
            .unwrap();
    assert_eq!(report.webhook_deliveries_deleted, 1);
    assert_eq!(env.deliveries(&h.tenant).await, 1);

    // 再試行待ちの発火がある受信は、古くても消さない（scheduler が止まっていた間の受信を失わない）。
    sqlx::query(
        "UPDATE trigger_firing SET outcome = 'pending' \
         WHERE tenant_id = $1 AND event_id = -(SELECT min(id) FROM webhook_delivery WHERE tenant_id = $1)",
    )
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE webhook_delivery SET received_at = now() - interval '8 days' WHERE tenant_id = $1",
    )
    .bind(h.tenant.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    let report =
        workflow_engine::RunStore::new(env.pool.clone(), workflow_engine::DEFAULT_LEASE_SECS)
            .purge_tenant_history(h.tenant.as_str())
            .await
            .unwrap();
    assert_eq!(report.webhook_deliveries_deleted, 0, "pending の受信は残す");
    assert_eq!(env.deliveries(&h.tenant).await, 1);
}
