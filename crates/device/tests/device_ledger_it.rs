//! 端末の台帳の結合テスト（実 Postgres）。`STORAGE_TEST_DATABASE_URL` が無ければ飛ばす。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::many_single_char_names
)]

use std::{sync::Arc, time::Duration};

use authz::{Principal, PrincipalKind, TenantId};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use device::{
    Consumed, Device, DeviceError, DeviceLedger, DeviceState, Handle, KeyThumbprint, ListState,
    Login, NewLogin, Platform, Renewal, RevokeReason,
};
use futures::future::join_all;
use secrets::LocalKeyFileProvider;
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgPoolOptions, PgConnection, PgPool};
use uuid::Uuid;

const VERIFIER: &str = "test-code-verifier-0123456789-0123456789-01";
const UPSTREAM: &str = "offline-token-in-plain-text";

struct Env {
    db: PgPool,
    ledger: DeviceLedger,
    tenant: TenantId,
}

/// テストごとに別のテナントを使う（DB は共有）。
async fn env() -> Option<Env> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&db).await.unwrap();
    let keys = Arc::new(LocalKeyFileProvider::from_bytes([9u8; 32]));
    Some(Env {
        ledger: DeviceLedger::new(db.clone(), keys, 3, 90),
        db,
        tenant: TenantId::parse(format!("dev-{}", Uuid::new_v4().simple())).unwrap(),
    })
}

fn person(id: &str) -> Principal {
    Principal {
        kind: PrincipalKind::User,
        id: id.into(),
        email: None,
        groups: vec!["/g".into()],
        roles: vec![],
        tenant_id: None,
    }
}

fn key(n: u8) -> KeyThumbprint {
    KeyThumbprint::parse(&URL_SAFE_NO_PAD.encode([n; 32])).unwrap()
}

/// コードを使って登録する（API の手順から、Keycloak の確かめを除いたもの）。
async fn use_code(
    ledger: &DeviceLedger,
    code: &Handle,
    verifier: &str,
    thumbprint: &KeyThumbprint,
) -> Result<(Device, Handle), DeviceError> {
    let c = ledger.consume_code(code, verifier, thumbprint).await?;
    ledger
        .register(&c, &c.principal, &c.upstream_token, "11", "1.0")
        .await
}

impl Env {
    async fn pending(&self, org: &str, user: &str, k: u8) -> Handle {
        self.ledger
            .begin_registration(NewLogin {
                tenant: &self.tenant,
                org,
                principal: &person(user),
                upstream_token: UPSTREAM,
                login: &Login {
                    redirect_uri: "http://127.0.0.1:5000/callback".into(),
                    state: "s".into(),
                    code_challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER)),
                    thumbprint: key(k).as_str().into(),
                    device_name: format!("PC {k}\u{7}"),
                    platform: Platform::Windows,
                },
            })
            .await
            .unwrap()
    }

    async fn code(&self, org: &str, user: &str, k: u8) -> Handle {
        let pending = self.pending(org, user, k).await;
        self.ledger.approve(&pending).await.unwrap().code
    }

    async fn try_register(
        &self,
        org: &str,
        user: &str,
        k: u8,
    ) -> Result<(Device, Handle), DeviceError> {
        let code = self.code(org, user, k).await;
        use_code(&self.ledger, &code, VERIFIER, &key(k)).await
    }

    async fn register(&self, org: &str, user: &str, k: u8) -> (Device, Handle) {
        self.try_register(org, user, k).await.unwrap()
    }

    async fn reload(&self, d: &Device) -> Device {
        self.ledger.device(&d.tenant, d.id).await.unwrap().unwrap()
    }

    async fn expire(&self, table: &str, column: &str, ago: &str) {
        // 表と列の名前はこのファイルの定数だけ。
        let sql =
            format!("UPDATE {table} SET {column} = now() - $2::interval WHERE tenant_id = $1");
        sqlx::query(&sql)
            .bind(self.tenant.as_str())
            .bind(ago)
            .execute(&self.db)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn registers_once_per_code_and_keeps_no_plain_secret() {
    let Some(e) = env().await else { return };
    let pending = e.pending("o1", "u1", 1).await;
    let shown = e.ledger.pending(&pending).await.unwrap();
    assert_eq!(
        (shown.org.as_str(), shown.login.device_name.as_str()),
        ("o1", "PC 1")
    );
    let code = e.ledger.approve(&pending).await.unwrap().code;
    assert!(matches!(
        e.ledger.approve(&pending).await,
        Err(DeviceError::InvalidGrant)
    ));

    // 同じコードを同時に使っても、通るのは 1 回だけ。
    let k = key(1);
    let tries = (0..4).map(|_| use_code(&e.ledger, &code, VERIFIER, &k));
    let results = join_all(tries).await;
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let (device, refresh) = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(e.ledger.state_of(&device), DeviceState::Active);
    assert!(e
        .ledger
        .refresh_token_matches(&device, &refresh)
        .await
        .unwrap());
    assert!(!e
        .ledger
        .refresh_token_matches(&device, &code)
        .await
        .unwrap());

    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT to_jsonb(d)::text FROM desktop_device d WHERE tenant_id = $1 \
         UNION ALL SELECT to_jsonb(g)::text FROM desktop_device_grant g WHERE tenant_id = $1",
    )
    .bind(e.tenant.as_str())
    .fetch_all(&e.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "使ったコードの行は残らない");
    let secret = refresh.expose();
    for plain in [UPSTREAM, &hex(UPSTREAM), secret.split('.').next().unwrap()] {
        assert!(!rows[0].contains(plain));
    }
}

fn hex(s: &str) -> String {
    s.bytes()
        .fold(String::new(), |out, b| format!("{out}{b:02x}"))
}

#[tokio::test]
async fn a_code_needs_the_same_key_and_verifier_and_is_spent_on_failure() {
    let Some(e) = env().await else { return };
    for (verifier, k) in [("wrong", 1), (VERIFIER, 2)] {
        let code = e.code("o1", "u1", 1).await;
        let bad = use_code(&e.ledger, &code, verifier, &key(k)).await;
        assert!(matches!(bad, Err(DeviceError::InvalidGrant)));
        let again = use_code(&e.ledger, &code, VERIFIER, &key(1)).await;
        assert!(
            matches!(again, Err(DeviceError::InvalidGrant)),
            "断ったコードも使い切る"
        );
    }
    let code = e.code("o1", "u1", 1).await;
    e.expire("desktop_device_grant", "expires_at", "1 second")
        .await;
    let late = use_code(&e.ledger, &code, VERIFIER, &key(1)).await;
    assert!(matches!(late, Err(DeviceError::InvalidGrant)));

    let pending = e.pending("o1", "u1", 1).await;
    e.ledger.deny(&pending).await.unwrap();
    assert!(matches!(
        e.ledger.approve(&pending).await,
        Err(DeviceError::InvalidGrant)
    ));
}

#[tokio::test]
async fn concurrent_registrations_do_not_pass_the_limit() {
    let Some(e) = env().await else { return };
    let mut codes = Vec::new();
    for k in 1..=6 {
        codes.push((e.code("o1", "u1", k).await, key(k)));
    }
    let tries = codes
        .iter()
        .map(|(c, k)| use_code(&e.ledger, c, VERIFIER, k));
    let results = join_all(tries).await;
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 3);
    assert!(results
        .iter()
        .filter_map(|r| r.as_ref().err())
        .all(|e| matches!(e, DeviceError::TooManyDevices)));
    // ほかの人の枠は減らない。外せば空く。
    e.register("o1", "u2", 20).await;
    let one = results.into_iter().find_map(Result::ok).unwrap().0;
    e.ledger
        .revoke_own(&e.tenant, "u1", one.id)
        .await
        .unwrap()
        .unwrap();
    e.register("o1", "u1", 21).await;
}

#[tokio::test]
async fn the_same_key_re_registers_for_the_same_person_only() {
    let Some(e) = env().await else { return };
    let (first, old_refresh) = e.register("o1", "u1", 1).await;
    let (second, _) = e.register("o2", "u1", 1).await;
    assert_eq!(
        (second.id, second.generation),
        (first.id, first.generation + 1)
    );
    assert_eq!(second.org, "o2");
    assert!(!e
        .ledger
        .refresh_token_matches(&second, &old_refresh)
        .await
        .unwrap());

    assert!(matches!(
        e.try_register("o1", "u2", 1).await,
        Err(DeviceError::KeyInUse)
    ));
    e.ledger
        .revoke_own(&e.tenant, "u1", first.id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        e.try_register("o1", "u1", 1).await,
        Err(DeviceError::KeyInUse)
    ));
}

#[tokio::test]
async fn the_organization_can_stop_registration() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    assert!(l.registration_allowed(&e.tenant, "o1").await.unwrap());
    let code = e.code("o1", "u1", 1).await;
    assert!(l
        .set_registration_allowed(&e.tenant, "o1", false, "admin")
        .await
        .unwrap());
    assert!(!l
        .set_registration_allowed(&e.tenant, "o1", false, "admin")
        .await
        .unwrap());
    // 止める前に出したコードも通らない。
    let got = use_code(l, &code, VERIFIER, &key(1)).await;
    assert!(matches!(got, Err(DeviceError::RegistrationDisabled)));
    e.register("o2", "u1", 2).await;
}

#[tokio::test]
async fn revocation_reaches_only_the_right_devices() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    let (a, _) = e.register("o1", "u1", 1).await;
    let (b, _) = e.register("o1", "u1", 2).await;
    let (c, _) = e.register("o2", "u2", 3).await;
    let other = TenantId::parse("someone-else").unwrap();

    assert!(l.device(&other, a.id).await.unwrap().is_none());
    assert!(l.revoke_own(&e.tenant, "u2", a.id).await.unwrap().is_none());
    assert!(l.revoke_own(&other, "u1", a.id).await.unwrap().is_none());
    assert!(l
        .revoke_in_org(&e.tenant, "o2", a.id, "admin")
        .await
        .unwrap()
        .is_none());

    let ticket = l.issue_web_ticket(&a).await.unwrap();
    let gone = l
        .revoke_in_org(&e.tenant, "o1", a.id, "admin")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((gone.user_id.as_str(), gone.device_id), ("u1", a.id));
    assert!(l
        .revoke_in_org(&e.tenant, "o1", a.id, "admin")
        .await
        .unwrap()
        .is_none());
    assert_eq!(l.state_of(&e.reload(&a).await), DeviceState::Revoked);
    assert_eq!(l.state_of(&e.reload(&b).await), DeviceState::Active);
    assert!(matches!(
        l.redeem_web_ticket(&ticket, &key(1)).await,
        Err(DeviceError::InvalidGrant)
    ));
    assert!(matches!(
        l.begin_renewal(&a, None).await.unwrap(),
        Renewal::Gone
    ));

    let gone = l
        .revoke_user(&e.tenant, "u1", RevokeReason::UserDisabled)
        .await
        .unwrap();
    assert_eq!(gone.iter().map(|d| d.device_id).collect::<Vec<_>>(), [b.id]);
    assert_eq!(l.state_of(&e.reload(&c).await), DeviceState::Active);

    let mine = l
        .list_for_user(&e.tenant, "u1", ListState::Revoked, 10)
        .await
        .unwrap();
    assert_eq!(mine.len(), 2);
    assert!(l
        .list_for_user(&e.tenant, "u1", ListState::Registered, 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_subject_is_revoked_in_every_tenant() {
    let (Some(a), Some(b)) = (env().await, env().await) else {
        return;
    };
    let sub = Uuid::new_v4().to_string();
    let (in_a, _) = a.register("o1", &sub, 1).await;
    let (in_b, _) = b.register("o1", &sub, 1).await;
    let (other, _) = a.register("o1", "someone", 2).await;
    assert_eq!(
        a.ledger
            .revoke_subject(&sub, RevokeReason::Logout)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        a.ledger.state_of(&a.reload(&in_a).await),
        DeviceState::Revoked
    );
    assert_eq!(
        b.ledger.state_of(&b.reload(&in_b).await),
        DeviceState::Revoked
    );
    assert_eq!(
        a.ledger.state_of(&a.reload(&other).await),
        DeviceState::Active
    );
}

#[tokio::test]
async fn organization_list_is_scoped_and_paged() {
    let Some(e) = env().await else { return };
    for k in 1..=5 {
        e.register("o1", &format!("u{k}"), k).await;
    }
    e.register("o2", "u9", 9).await;
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = e
            .ledger
            .list_for_org(&e.tenant, "o1", ListState::Registered, after, 2)
            .await
            .unwrap();
        seen.extend(page.devices.iter().map(|d| d.principal.id.clone()));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(seen, ["u5", "u4", "u3", "u2", "u1"]);
}

#[tokio::test]
async fn web_tickets_are_single_use_and_bound_to_the_key() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    let (d, _) = e.register("o1", "u1", 1).await;
    let ticket = l.issue_web_ticket(&d).await.unwrap();
    assert_eq!(
        l.redeem_web_ticket(&ticket, &key(1)).await.unwrap().id,
        d.id
    );
    assert!(matches!(
        l.redeem_web_ticket(&ticket, &key(1)).await,
        Err(DeviceError::InvalidGrant)
    ));

    let stolen = l.issue_web_ticket(&d).await.unwrap();
    assert!(matches!(
        l.redeem_web_ticket(&stolen, &key(2)).await,
        Err(DeviceError::InvalidGrant)
    ));

    let late = l.issue_web_ticket(&d).await.unwrap();
    e.expire("desktop_device_grant", "expires_at", "1 second")
        .await;
    assert!(matches!(
        l.redeem_web_ticket(&late, &key(1)).await,
        Err(DeviceError::InvalidGrant)
    ));

    // 引換券は登録のコードとしては使えない。
    let cross = l.issue_web_ticket(&d).await.unwrap();
    assert!(matches!(
        use_code(l, &cross, VERIFIER, &key(1)).await,
        Err(DeviceError::InvalidGrant)
    ));
}

#[tokio::test]
async fn renewal_is_exclusive_and_does_not_undo_a_revocation() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    let (d, _) = e.register("o1", "u1", 1).await;
    let Renewal::Leased(lease) = l.begin_renewal(&d, None).await.unwrap() else {
        panic!("札を取れない")
    };
    assert_eq!(lease.upstream_token.as_str(), UPSTREAM);
    assert!(matches!(
        l.begin_renewal(&d, None).await.unwrap(),
        Renewal::Busy
    ));
    // 届かなかった後は少し待たせ、時刻が過ぎれば次の人が聞ける。
    l.abandon_renewal(&d).await.unwrap();
    assert!(matches!(
        l.begin_renewal(&d, None).await.unwrap(),
        Renewal::Busy
    ));
    e.expire("desktop_device", "renewing_until", "1 second")
        .await;
    assert!(matches!(
        l.begin_renewal(&d, None).await.unwrap(),
        Renewal::Leased(_)
    ));
    // 落ちた処理の札は、時刻で外れる。
    e.expire("desktop_device", "renewing_until", "1 second")
        .await;
    assert!(matches!(
        l.begin_renewal(&d, None).await.unwrap(),
        Renewal::Leased(_)
    ));

    let mut p = person("u1");
    p.groups = vec!["/new".into()];
    assert!(l
        .finish_renewal(&d, &p, Some("rotated"), Some(("12", "2.0")), true)
        .await
        .unwrap());
    let now = e.reload(&d).await;
    assert_eq!(
        (now.principal.groups[0].as_str(), now.app_version.as_str()),
        ("/new", "2.0")
    );
    let Renewal::Leased(lease) = l.begin_renewal(&d, None).await.unwrap() else {
        panic!("札を取れない")
    };
    assert_eq!(lease.upstream_token.as_str(), "rotated");

    l.revoke_own(&e.tenant, "u1", d.id).await.unwrap().unwrap();
    assert!(!l
        .finish_renewal(&d, &p, Some("late"), None, true)
        .await
        .unwrap());
    assert_eq!(l.state_of(&e.reload(&d).await), DeviceState::Revoked);
}

#[tokio::test]
async fn an_unused_or_signed_out_device_needs_a_new_login() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    let (d, refresh) = e.register("o1", "u1", 1).await;
    e.expire("desktop_device", "last_used_at", "91 days").await;
    assert_eq!(l.state_of(&e.reload(&d).await), DeviceState::LoginRequired);
    e.expire("desktop_device", "last_used_at", "89 days").await;
    assert_eq!(l.state_of(&e.reload(&d).await), DeviceState::Active);

    l.require_login(&d).await.unwrap();
    let now = e.reload(&d).await;
    assert_eq!(l.state_of(&now), DeviceState::LoginRequired);
    assert_eq!(now.generation, d.generation + 1);
    assert!(!l.refresh_token_matches(&now, &refresh).await.unwrap());
    let (back, _) = e.register("o1", "u1", 1).await;
    assert_eq!((back.id, l.state_of(&back)), (d.id, DeviceState::Active));
}

/// マスターキーが替わった端末は、いつまでも待たせず、登録し直しを求める。
#[tokio::test]
async fn a_changed_master_key_asks_for_a_new_login() {
    let Some(e) = env().await else { return };
    let (d, _) = e.register("o1", "u1", 1).await;
    let keys = Arc::new(LocalKeyFileProvider::from_bytes([8u8; 32]));
    let changed = DeviceLedger::new(e.db.clone(), keys, 3, 90);
    assert!(matches!(
        changed.begin_renewal(&d, None).await.unwrap(),
        Renewal::Gone
    ));
    let now = e.reload(&d).await;
    assert_eq!(e.ledger.state_of(&now), DeviceState::LoginRequired);
}

/// 見回りは、しばらく確かめていない利用者だけを 1 人 1 台で選び、使っていない日数を延ばさない。
#[tokio::test]
async fn the_watch_picks_one_device_per_unverified_owner() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    let (a, _) = e.register("o1", "u1", 1).await;
    e.register("o1", "u1", 2).await;
    let (gone, _) = e.register("o1", "u2", 3).await;
    l.revoke_own(&e.tenant, "u2", gone.id).await.unwrap();
    let mine = async |older_than| {
        let all = l.unverified_owners(older_than, 10_000).await.unwrap();
        all.into_iter().filter(|(t, _)| *t == e.tenant).count()
    };
    let now = chrono::Utc::now();
    assert_eq!(mine(now - chrono::TimeDelta::minutes(5)).await, 0);
    e.expire("desktop_device", "verified_at", "10 minutes")
        .await;
    assert_eq!(mine(now - chrono::TimeDelta::minutes(5)).await, 1);

    e.expire("desktop_device", "last_used_at", "80 days").await;
    assert!(l
        .finish_renewal(&a, &person("u1"), None, None, false)
        .await
        .unwrap());
    assert!(e.reload(&a).await.last_used_at < now - chrono::TimeDelta::days(79));
    e.expire("desktop_device", "verified_at", "10 minutes")
        .await;
    e.expire("desktop_device", "last_used_at", "91 days").await;
    assert_eq!(mine(now).await, 0, "90 日使っていない端末は見回らない");
}

/// この接続の、サーバー側の番号。
async fn pid(conn: &mut PgConnection) -> i32 {
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
    pid.fetch_one(conn).await.unwrap()
}

/// `holder` のロックを待つ接続が現れるまで待ち、その番号を返す。
async fn waiting_on(db: &PgPool, holder: i32) -> i32 {
    for _ in 0..1000 {
        let waiting: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(holder)
        .fetch_optional(db)
        .await
        .unwrap();
        if let Some(pid) = waiting {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("誰もロックを待っていない");
}

impl Env {
    /// 本人が認めた登録のコードを使い切り、台帳に書く手前まで進める。
    async fn claim(&self, user: &str, k: u8) -> Consumed {
        let code = self.code("o1", user, k).await;
        let l = &self.ledger;
        l.consume_code(&code, VERIFIER, &key(k)).await.unwrap()
    }
}

/// 本人を確かめてから台帳に書くまでの間に利用者が止められたら、新しい端末は作れない。
#[tokio::test]
async fn a_registration_in_progress_stops_with_the_user() {
    let Some(e) = env().await else { return };
    let l = &e.ledger;
    for whole in [true, false] {
        let user = Uuid::new_v4().to_string();
        let c = e.claim(&user, if whole { 1 } else { 2 }).await;
        let reason = RevokeReason::UserDisabled;
        let stopped = if whole {
            l.revoke_subject(&user, reason).await
        } else {
            l.revoke_user(&e.tenant, &user, reason).await
        };
        assert_eq!(stopped.unwrap().len(), 0);
        let late = l
            .register(&c, &c.principal, &c.upstream_token, "11", "1.0")
            .await;
        assert!(matches!(late, Err(DeviceError::InvalidGrant)));
        let left = l.list_for_user(&e.tenant, &user, ListState::Registered, 10);
        assert!(left.await.unwrap().is_empty());
    }
}

/// 登録が台帳に書いている途中で利用者を止めると、書き終わるのを待ってから、その端末も止める。
#[tokio::test]
async fn stopping_the_user_waits_for_a_registration_being_written() {
    let Some(e) = env().await else { return };
    let user = Uuid::new_v4().to_string();
    let c = e.claim(&user, 1).await;
    // 登録を、使い切った行のロックを取った後（同じ人の登録を並べる所）で止める。
    let mut gate = e.db.begin().await.unwrap();
    let gate_pid = pid(&mut gate).await;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("desktop_device:{}|{user}", e.tenant.as_str()))
        .execute(&mut *gate)
        .await
        .unwrap();
    let register = e
        .ledger
        .register(&c, &c.principal, &c.upstream_token, "11", "1.0");
    // 登録が門で待ち、止める処理が登録を待つのを、DB で確かめてから門を開ける。
    let (at_gate, arrived) = tokio::sync::oneshot::channel();
    let stop = async {
        arrived.await.unwrap();
        e.ledger
            .revoke_subject(&user, RevokeReason::UserDisabled)
            .await
    };
    let open = async {
        let register_pid = waiting_on(&e.db, gate_pid).await;
        at_gate.send(()).unwrap();
        waiting_on(&e.db, register_pid).await;
        gate.commit().await.unwrap();
    };
    let (registered, stopped, ()) = tokio::join!(register, stop, open);
    let stopped = stopped.unwrap();
    assert_eq!(stopped.len(), 1);
    // 書き終わった直後に止まるので、登録の応答は、止まった端末か失敗のどちらか。
    if let Ok((device, _)) = registered {
        assert_eq!(e.reload(&device).await.id, stopped[0].device_id);
        assert!(e.reload(&device).await.revoked_at.is_some());
    }
}

/// 全テナントの失効は 1 回で確定する。途中で止まっても、一部のテナントだけ止まることは無い。
#[tokio::test]
async fn stopping_the_user_is_all_or_nothing_across_tenants() {
    let (Some(a), Some(b)) = (env().await, env().await) else {
        return;
    };
    let user = Uuid::new_v4().to_string();
    let (one, _) = a.register("o1", &user, 1).await;
    let (two, _) = b.register("o1", &user, 2).await;
    for held in [&one, &two] {
        // 片方の行を押さえると、もう片方も、まだ止まったことにならない。
        let mut hold = a.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM desktop_device WHERE device_id = $1 FOR UPDATE")
            .bind(held.id)
            .execute(&mut *hold)
            .await
            .unwrap();
        let hold_pid = pid(&mut hold).await;
        let blocked = async {
            let stop_pid = waiting_on(&a.db, hold_pid).await;
            assert!(a.reload(&one).await.revoked_at.is_none());
            assert!(b.reload(&two).await.revoked_at.is_none());
            // 確定の前に接続が切れても、どちらも止まっていない。
            sqlx::query("SELECT pg_terminate_backend($1)")
                .bind(stop_pid)
                .execute(&a.db)
                .await
                .unwrap();
        };
        let stop = a.ledger.revoke_subject(&user, RevokeReason::UserDisabled);
        let (stopped, ()) = tokio::join!(stop, blocked);
        assert!(stopped.is_err());
        hold.rollback().await.unwrap();
        assert!(a.reload(&one).await.revoked_at.is_none());
        assert!(b.reload(&two).await.revoked_at.is_none());
    }
    let stop = a.ledger.revoke_subject(&user, RevokeReason::UserDisabled);
    assert_eq!(stop.await.unwrap().len(), 2);
}

/// 同じ通知をもう一度受けても、止めるのはその時刻までに登録したものだけ。
#[tokio::test]
async fn a_repeated_notice_stops_only_what_came_before_it() {
    let Some(e) = env().await else { return };
    let user = Uuid::new_v4().to_string();
    let (old, _) = e.register("o1", &user, 1).await;
    let notice = chrono::Utc::now();
    let (new, _) = e.register("o1", &user, 2).await;
    let pending = e.code("o1", &user, 3).await;
    for expected in [1, 0] {
        let stop = e
            .ledger
            .revoke_subject_before(&user, RevokeReason::Logout, notice);
        assert_eq!(stop.await.unwrap().len(), expected);
    }
    assert!(e.reload(&old).await.revoked_at.is_some());
    assert!(e.reload(&new).await.revoked_at.is_none());
    assert!(e.ledger.code_owner(&pending).await.is_ok());
}

/// 期限の切れた確認待ちは、そのテナントで次の発行が無くても消える。
#[tokio::test]
async fn expired_grants_are_purged_for_every_tenant() {
    let Some(e) = env().await else { return };
    let (stale, live) = (e.code("o1", "u1", 1).await, e.code("o1", "u2", 2).await);
    sqlx::query(
        "UPDATE desktop_device_grant SET expires_at = now() - interval '1 second' \
         WHERE tenant_id = $1 AND user_id = 'u1'",
    )
    .bind(e.tenant.as_str())
    .execute(&e.db)
    .await
    .unwrap();
    e.ledger.purge_expired().await.unwrap();
    let left: Vec<String> =
        sqlx::query_scalar("SELECT user_id FROM desktop_device_grant WHERE tenant_id = $1")
            .bind(e.tenant.as_str())
            .fetch_all(&e.db)
            .await
            .unwrap();
    assert_eq!(left, ["u2"]);
    assert!(e.ledger.code_owner(&stale).await.is_err());
    assert!(e.ledger.code_owner(&live).await.is_ok());
}
