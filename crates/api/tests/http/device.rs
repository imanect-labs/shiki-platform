//! Shiki Desktop の端末の試験。[`Pc`] が契約の文書（docs/auth/desktop-device-protocol.md）どおりに動く小さな
//! クライアントで、登録から失効までを HTTP だけで通す。Keycloak はモック（[`Idp`]）。
//!
//! `STORAGE_TEST_DATABASE_URL` が無ければ飛ばす（`SHIKI_REQUIRE_IT=1` なら落ちる）。

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use api::{device::DeviceRuntime, server::AccessPolicy};
use axum::{extract::State, response::IntoResponse, Form, Json};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use device::{DeviceLedger, TokenKey};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;

/// モックの IdP の署名の鍵。app-gateway のテストの鍵を使う（公開鍵成分は [`IDP_KEY_N`]・`e=AQAB`）。
const IDP_KEY_PEM: &str = include_str!("../../../app-gateway/tests/fixtures/test_rsa_priv.pem");
/// [`IDP_KEY_PEM`] の公開鍵の modulus（base64url・パディング無し）。
const IDP_KEY_N: &str = "sCZm3H0BwQIM1gSvco09aOUmK0FlV_5y7pzrjQ8BOtNDC40I1ui4SFaxc5dyXKgPwzWGLHlxcjTKLhxzlo53glr_NRrY6aMBfKFgeJ4jVrCykCP-J2vfz3Vcj0m2Deh6Dps_pdvzMBGnUH-G71Cg-X_90xBr73B4Hto65m10CBICnSh5dvcYWL86-EZJaFm0Xt2zt2RTMfrNsHcNJH-kFOV523Rtbj3-JNWEwlbl-hrfgmlDIgx-zWKweHV6jTBgxERL68XH3sJYyXXDYRwv_ETDO6J5eBEp0e5Nd94s7VWzhlbwCU5oiojXuwIigX_lt9xzF5GSmZnjNMjNYB1ZVw";

const ORIGIN: &str = "https://shiki.example.com";
const VERIFIER: &str = "test-code-verifier-0123456789-0123456789-01";
const KID: &str = "device-test";

// --- モックの Keycloak ------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Account {
    Ok,
    Disabled,
    Deleted,
    Unreachable,
    NoOfflineRole,
}

#[derive(Default)]
struct IdpState {
    accounts: HashMap<String, Account>,
    groups: HashMap<String, String>,
    refreshes: usize,
    /// 受け取った refresh（答えを遅らせている間のものも数える）。
    arrived: usize,
    issued: Vec<String>,
    /// 管理の API で全部のログインを終えた利用者。
    logged_out: Vec<String>,
    /// 管理の API が 500 を返す。
    admin_down: bool,
    /// 次の refresh の答えを遅らせる長さ。
    delay: Duration,
}

#[derive(Clone, Default)]
struct Idp(Arc<Mutex<IdpState>>);

impl Idp {
    fn lock(&self) -> MutexGuard<'_, IdpState> {
        self.0.lock().unwrap()
    }

    fn set(&self, user: &str, account: Account) {
        self.lock().accounts.insert(user.into(), account);
    }

    async fn spawn(&self) -> String {
        use axum::routing::{get, post};
        let app = axum::Router::new()
            .route(
                "/realms/shiki/protocol/openid-connect/token",
                post(idp_token),
            )
            .route(
                "/realms/shiki/protocol/openid-connect/certs",
                get(|| async {
                    Json(json!({"keys": [{"kty": "RSA", "use": "sig", "alg": "RS256",
                        "kid": KID, "n": IDP_KEY_N, "e": "AQAB"}]}))
                }),
            )
            .route(
                "/admin/realms/shiki/users/{id}/logout",
                post(idp_admin_logout),
            )
            .route(
                "/admin/realms/shiki/users/{id}/groups",
                get(idp_admin_groups),
            )
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/realms/shiki")
    }
}

async fn idp_admin_logout(
    State(idp): State<Idp>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> StatusCode {
    let mut s = idp.lock();
    if s.admin_down {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    s.logged_out.push(id);
    StatusCode::NO_CONTENT
}

async fn idp_admin_groups(
    State(idp): State<Idp>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> axum::response::Response {
    match idp.lock().groups.get(&id) {
        Some(org) => {
            Json(json!([{"id": org, "name": org, "path": format!("/{org}")}])).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `code` は `<利用者>~<offline か web か>`、refresh token の本体は利用者を持つ。
async fn idp_token(
    State(idp): State<Idp>,
    Form(form): Form<HashMap<String, String>>,
) -> axum::response::Response {
    let refused = |error: &str, description: &str| {
        let body = json!({"error": error, "error_description": description});
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    };
    if form
        .get("grant_type")
        .is_some_and(|g| g == "client_credentials")
    {
        return Json(json!({"access_token": "admin", "expires_in": 60})).into_response();
    }
    let delay = {
        let mut s = idp.lock();
        s.arrived += usize::from(form.contains_key("refresh_token"));
        s.delay
    };
    tokio::time::sleep(delay).await;
    let mut s = idp.lock();
    let (user, typ) = if let Some(code) = form.get("code") {
        let (user, kind) = code.split_once('~').unwrap();
        let typ = if kind == "offline" {
            "Offline"
        } else {
            "Refresh"
        };
        (user.to_string(), typ)
    } else {
        s.refreshes += 1;
        let claims = jwt_claims(&form["refresh_token"]);
        (claims["sub"].as_str().unwrap().to_string(), "Offline")
    };
    match s.accounts.get(&user).copied().unwrap_or(Account::Ok) {
        Account::Ok => {}
        Account::Disabled => return refused("invalid_grant", "User disabled"),
        Account::Deleted => return refused("invalid_grant", "Offline user session not found"),
        Account::NoOfflineRole => return refused("not_allowed", "Offline tokens not allowed"),
        Account::Unreachable => return StatusCode::BAD_GATEWAY.into_response(),
    }
    let org = s
        .groups
        .get(&user)
        .cloned()
        .unwrap_or_else(|| "acme".into());
    let access = sign(
        &json!({"sub": user, "iss": "http://localhost/realms/shiki", "aud": "shiki-api",
            "exp": now() + 1800, "groups": [format!("/{org}")], "sid": format!("sso-{user}"),
            "email": format!("{user}@example.com")}),
    );
    let refresh = fake_jwt(json!({"typ": typ, "sub": user, "jti": Uuid::new_v4()}));
    s.issued.extend([access.clone(), refresh.clone()]);
    Json(json!({"access_token": access, "refresh_token": refresh, "expires_in": 1800}))
        .into_response()
}

/// モックの IdP の鍵で署名する。
fn sign(claims: &Value) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(KID.into());
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(IDP_KEY_PEM.as_bytes()).unwrap();
    jsonwebtoken::encode(&header, claims, &key).unwrap()
}

fn jwt_claims(token: &str) -> Value {
    let part = token.split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
}

// --- サーバー --------------------------------------------------------------------------------

/// 誰でも通す認可。ただし、ここに入れた利用者は組織の member でない。
#[derive(Clone, Default)]
struct Left(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl AuthzClient for Left {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        _object: &FgaObject,
        _consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        let subject = subject.to_string();
        let left = self.0.lock().unwrap();
        Ok(relation != Relation::Member || !left.iter().any(|u| subject.ends_with(u)))
    }

    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        AllowAll.write_tuple(s, r, o).await
    }

    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        AllowAll.delete_tuple(s, r, o).await
    }

    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        AllowAll.read_tuples(o, r).await
    }

    async fn list_objects(
        &self,
        s: &Subject,
        r: Relation,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        AllowAll.list_objects(s, r, t).await
    }

    async fn delete_object_tuples(&self, o: &FgaObject) -> Result<u32, AuthzError> {
        AllowAll.delete_object_tuples(o).await
    }

    async fn read_subject_objects(
        &self,
        s: &Subject,
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        AllowAll.read_subject_objects(s, t).await
    }
}

struct Server {
    app: axum::Router,
    state: AppState,
    left: Left,
    db: sqlx::PgPool,
    idp: Idp,
    sessions: Arc<dyn SessionStore>,
    org: String,
}

async fn server() -> Option<Server> {
    server_in("default", Idp::default()).await
}

/// テナント `tenant` のサーバー。
async fn server_in(tenant: &str, idp: Idp) -> Option<Server> {
    let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let db = PgPoolOptions::new()
        .max_connections(6)
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&db).await.unwrap();
    let sessions: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());
    let mut state = state_with(sessions.clone(), Some(idp.spawn().await));
    let mut config = (*state.config).clone();
    config.auth.tenant_id = Some(tenant.into());
    config.device.public_origin = Some(ORIGIN.into());
    // `/admin/*` も配線して、端末のトークンで通らないことを見る。
    config.auth.provisioner_client_id = Some("provisioner".into());
    config.auth.provisioner_client_secret = Some("secret".into());
    state.config = Arc::new(config);
    let left = Left::default();
    state.authz = Arc::new(left.clone());
    state.audit = Arc::new(storage::audit::AuditRecorder::new(db.clone()));
    state.tenants = Arc::new(storage::TenantStore::new(db.clone()));
    state.devices = Some(Arc::new(DeviceRuntime {
        ledger: DeviceLedger::new(
            db.clone(),
            Arc::new(secrets::LocalKeyFileProvider::from_bytes([3; 32])),
            2,
            90,
        ),
        token_key: TokenKey::derive_from_master(&[3; 32]).unwrap(),
        origin: ORIGIN.into(),
    }));
    Some(Server {
        app: build_router(state.clone()),
        state,
        left,
        db,
        idp,
        sessions,
        org: format!("org-{}", Uuid::new_v4().simple()),
    })
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl Answer {
    fn code(&self) -> (u16, &str) {
        (
            self.status.as_u16(),
            self.body["code"].as_str().unwrap_or(""),
        )
    }

    fn cookie(&self, name: &str) -> Option<String> {
        self.headers.get_all("set-cookie").iter().find_map(|v| {
            let v = v.to_str().unwrap().split(';').next().unwrap();
            v.strip_prefix(&format!("{name}=")).map(str::to_string)
        })
    }

    fn location(&self) -> &str {
        self.headers["location"].to_str().unwrap()
    }

    fn text(&self, field: &str) -> String {
        self.body[field].as_str().unwrap().to_string()
    }
}

impl Server {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Answer {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let resp = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// 新しい利用者（この試験の組織に入っている）。
    fn user(&self) -> String {
        let user = Uuid::new_v4().to_string();
        self.idp
            .lock()
            .groups
            .insert(user.clone(), self.org.clone());
        user
    }

    async fn sql(&self, sql: &'static str, device: &str) {
        let id: Uuid = device.parse().unwrap();
        sqlx::query(sql).bind(id).execute(&self.db).await.unwrap();
    }

    /// 端末の監査（操作, 判定, 理由）を古い順に読む。
    async fn audits(&self, object: &str) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT action, decision, coalesce(metadata->>'reason', '') FROM audit_log \
             WHERE tenant_id = 'default' AND org = $1 AND object_id = $2 ORDER BY id",
        )
        .bind(&self.org)
        .bind(object)
        .fetch_all(&self.db)
        .await
        .unwrap()
    }

    /// Keycloak のログアウトの通知を作る。
    fn logout_notice(&self, user: &str, extra: Value) -> String {
        let mut claims = json!({"iss": "http://localhost/realms/shiki", "aud": "shiki-web",
            "sub": user, "iat": now(), "jti": Uuid::new_v4(),
            "events": {"http://schemas.openid.net/event/backchannel-logout": {}}});
        let all = claims.as_object_mut().unwrap();
        all.extend(extra.as_object().unwrap().clone());
        sign(&claims)
    }

    async fn notify(&self, notice: &str) -> StatusCode {
        let req = Request::post("/auth/backchannel-logout")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("logout_token={notice}")))
            .unwrap();
        self.app.clone().oneshot(req).await.unwrap().status()
    }

    /// ふつうのブラウザ（か、`cookies` を持つ WebView）でログインする。
    async fn browser_login(&self, user: &str, cookies: &str) -> Answer {
        let start = self.send("GET", "/auth/login", &[], None).await;
        self.finish_login(&start, &format!("{user}~web"), cookies)
            .await
    }

    async fn finish_login(&self, start: &Answer, code: &str, cookies: &str) -> Answer {
        let state = query(start.location(), "state").unwrap();
        let flow = start.cookie("shiki_oidc_flow").unwrap();
        let cookie = format!("shiki_oidc_flow={flow}; {cookies}");
        let uri = format!("/auth/callback?code={code}&state={state}");
        self.send("GET", &uri, &[("cookie", &cookie)], None).await
    }
}

fn query(url: &str, name: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).unwrap();
    let found = url.query_pairs().find(|(k, _)| k == name);
    found.map(|(_, v)| v.into_owned())
}

/// Web のセッション（Cookie と CSRF）。
#[derive(Clone)]
struct Web {
    cookies: String,
    csrf: String,
    session_id: String,
}

impl Web {
    fn from(answer: &Answer) -> Self {
        let session = answer.cookie("shiki_session").expect("セッションの Cookie");
        let csrf = answer.cookie("shiki_csrf").unwrap();
        Web {
            cookies: format!("shiki_session={session}; shiki_csrf={csrf}"),
            csrf,
            session_id: session.split('.').next().unwrap().into(),
        }
    }

    async fn call(&self, server: &Server, method: &str, uri: &str, body: Option<Value>) -> Answer {
        let headers = [
            ("cookie", self.cookies.as_str()),
            ("x-csrf-token", &self.csrf),
        ];
        server.send(method, uri, &headers, body).await
    }

    async fn status(&self, server: &Server) -> u16 {
        self.call(server, "GET", "/me", None).await.status.as_u16()
    }
}

// --- PC の役 ---------------------------------------------------------------------------------

struct Pc {
    key: EcdsaKeyPair,
    /// PC の時計のずれ（秒）。
    clock: i64,
    device_id: String,
    refresh_token: String,
    access_token: String,
}

impl Pc {
    fn new() -> Self {
        let (rng, alg) = (SystemRandom::new(), &ECDSA_P256_SHA256_FIXED_SIGNING);
        let der = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Pc {
            key: EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap(),
            clock: 0,
            device_id: String::new(),
            refresh_token: String::new(),
            access_token: String::new(),
        }
    }

    fn jwk(&self) -> (String, String) {
        let point = self.key.public_key().as_ref();
        (
            URL_SAFE_NO_PAD.encode(&point[1..33]),
            URL_SAFE_NO_PAD.encode(&point[33..]),
        )
    }

    fn thumbprint(&self) -> String {
        let (x, y) = self.jwk();
        sha(&format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#
        ))
    }

    /// 契約 §2.2 の証明。
    fn proof(&self, method: &str, path: &str, access_token: Option<&str>) -> String {
        let (x, y) = self.jwk();
        let header = json!({"typ": "dpop+jwt", "alg": "ES256",
            "jwk": {"kty": "EC", "crv": "P-256", "x": x, "y": y}});
        let mut body = json!({"htm": method, "htu": format!("{ORIGIN}/api{path}"),
            "iat": now() + self.clock, "jti": Uuid::new_v4()});
        if let Some(token) = access_token {
            body["ath"] = json!(sha(token));
        }
        let message = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(body.to_string())
        );
        let sig = self
            .key
            .sign(&SystemRandom::new(), message.as_bytes())
            .unwrap();
        format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    /// 鍵の証明だけの要求（§3.3・§4.1・§5）。
    async fn post_with_key(&self, server: &Server, path: &str, body: Value) -> Answer {
        let proof = self.proof("POST", path, None);
        server
            .send("POST", path, &[("dpop", &proof)], Some(body))
            .await
    }

    /// トークンつきの要求（§4.2）。
    async fn call(&self, server: &Server, method: &str, path: &str) -> Answer {
        self.call_with(server, method, path, &self.access_token)
            .await
    }

    async fn call_with(&self, server: &Server, method: &str, path: &str, token: &str) -> Answer {
        let proof = self.proof(method, path, Some(token));
        let auth = format!("DPoP {token}");
        server
            .send(
                method,
                path,
                &[("authorization", &auth), ("dpop", &proof)],
                None,
            )
            .await
    }

    /// ログインの入口の URL（§3.1）。
    fn login_uri(&self) -> String {
        let uri = reqwest::Url::parse_with_params(
            "http://x/auth/device/login",
            [
                ("redirect_uri", "http://127.0.0.1:50000/callback"),
                ("state", "app-state-1"),
                ("code_challenge", &sha(VERIFIER)),
                ("code_challenge_method", "S256"),
                ("dpop_jkt", &self.thumbprint()),
                ("device_name", "仕事の PC"),
                ("platform", "windows"),
            ],
        )
        .unwrap();
        format!("{}?{}", uri.path(), uri.query().unwrap())
    }

    /// ブラウザを開いてログインし、確認の画面まで進む（§3.1）。
    async fn open_login(&self, server: &Server, user: &str, kind: &str) -> Answer {
        let uri = self.login_uri();
        let start = server.send("GET", &uri, &[], None).await;
        assert!(query(start.location(), "scope")
            .unwrap()
            .contains("offline_access"));
        server
            .finish_login(&start, &format!("{user}~{kind}"), "")
            .await
    }

    /// 確認の画面で返事をし、アプリの待ち受けに届く URL を返す（§3.2）。
    async fn answer(server: &Server, page: &Answer, approve: bool) -> String {
        assert_eq!(page.location(), "/login/device");
        assert!(
            page.cookie("shiki_session").is_none(),
            "ブラウザのセッションは作らない"
        );
        let cookie = format!(
            "shiki_device_pending={}",
            page.cookie("shiki_device_pending").unwrap()
        );
        let headers = [("cookie", cookie.as_str())];
        let shown = server
            .send("GET", "/auth/device/pending", &headers, None)
            .await;
        assert_eq!(shown.text("device_name"), "仕事の PC");
        let body = json!({"confirm_token": shown.text("confirm_token"), "approve": approve});
        let done = server
            .send("POST", "/auth/device/confirm", &headers, Some(body))
            .await;
        let url = done.text("redirect_to");
        assert!(url.starts_with("http://127.0.0.1:50000/callback?"));
        assert_eq!(query(&url, "state").unwrap(), "app-state-1");
        url
    }

    async fn code(&self, server: &Server, user: &str) -> String {
        let page = self.open_login(server, user, "offline").await;
        query(&Self::answer(server, &page, true).await, "code").unwrap()
    }

    async fn send_code(&self, server: &Server, code: &str) -> Answer {
        let body = json!({"code": code, "code_verifier": VERIFIER,
            "os_version": "11", "app_version": "1.0.0"});
        self.post_with_key(server, "/device/register", body).await
    }

    /// 登録する（§3.3）。
    async fn register(server: &Server, user: &str) -> Pc {
        let mut pc = Pc::new();
        let code = pc.code(server, user).await;
        let done = pc.send_code(server, &code).await;
        assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
        assert_eq!(done.headers["cache-control"], "no-store");
        assert_eq!(
            (&done.body["token_type"], &done.body["expires_in"]),
            (&json!("DPoP"), &json!(300))
        );
        pc.device_id = done.text("device_id");
        pc.refresh_token = done.text("refresh_token");
        pc.access_token = done.text("access_token");
        pc
    }

    /// 更新する（§4.1）。
    async fn refresh(&mut self, server: &Server) -> Answer {
        // 続けて更新すると Keycloak に聞かないので、前の確かめから時間がたったことにする。
        let aged = "UPDATE desktop_device SET verified_at = verified_at - interval '1 minute' \
                    WHERE device_id = $1";
        server.sql(aged, &self.device_id).await;
        self.refresh_now(server).await
    }

    async fn refresh_now(&mut self, server: &Server) -> Answer {
        let body = json!({"device_id": self.device_id, "refresh_token": self.refresh_token,
            "os_version": "11.1", "app_version": "1.1.0"});
        let answer = self.post_with_key(server, "/device/token", body).await;
        if answer.status == StatusCode::OK {
            self.access_token = answer.text("access_token");
        }
        answer
    }

    async fn ticket(&self, server: &Server) -> String {
        let answer = self.call(server, "POST", "/device/web-ticket").await;
        assert_eq!(answer.body["expires_in"], 60, "{}", answer.body);
        answer.text("ticket")
    }

    async fn redeem(&self, server: &Server, ticket: &str) -> Answer {
        self.post_with_key(server, "/device/web-session", json!({"ticket": ticket}))
            .await
    }

    /// 本体画面にログインする（§5）。
    async fn open_web(&self, server: &Server) -> (Web, String) {
        let done = self.redeem(server, &self.ticket(server).await).await;
        assert_eq!(done.status, StatusCode::NO_CONTENT, "{}", done.body);
        let webview = format!("shiki_device={}", done.cookie("shiki_device").unwrap());
        (Web::from(&done), webview)
    }

    async fn me(&self, server: &Server) -> Answer {
        self.call(server, "GET", "/device/me").await
    }
}

fn sha(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value))
}

// --- 試験 ------------------------------------------------------------------------------------

/// 契約の文書の順に、登録から失効までを通す。
#[tokio::test]
async fn a_client_built_from_the_contract_goes_from_registration_to_revocation() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let browser = Web::from(&s.browser_login(&user, "").await);
    let mut pc = Pc::register(&s, &user).await;
    let other = Pc::register(&s, &user).await;

    let me = pc.me(&s).await;
    assert_eq!(me.body["user"]["id"], user);
    assert_eq!(me.body["device"]["id"], pc.device_id);
    assert_eq!(pc.refresh(&s).await.status, StatusCode::OK);
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);
    let (web, _) = pc.open_web(&s).await;
    let (other_web, _) = other.open_web(&s).await;
    assert_eq!(web.status(&s).await, 200);

    let list = browser.call(&s, "GET", "/me/devices", None).await;
    assert_eq!(list.body["available"], true);
    assert_eq!(list.body["devices"].as_array().unwrap().len(), 2);
    assert_eq!(list.body["devices"][1]["app_version"], "1.1.0");

    let revoke = format!("/me/devices/{}/revoke", pc.device_id);
    let done = browser.call(&s, "POST", &revoke, Some(json!({}))).await;
    assert_eq!(done.status, StatusCode::NO_CONTENT);
    // 直後の要求から断る。トークンの期限も、Web のセッションの期限も待たない。
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
    assert_eq!(pc.refresh(&s).await.code(), (401, "device_revoked"));
    assert_eq!(web.status(&s).await, 401);
    // ほかの PC とブラウザは残る。
    assert_eq!(other.me(&s).await.status, StatusCode::OK);
    assert_eq!(other_web.status(&s).await, 200);
    assert_eq!(browser.status(&s).await, 200);
    let again = browser.call(&s, "POST", &revoke, Some(json!({}))).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);

    let list = browser.call(&s, "GET", "/me/devices", None).await;
    assert_eq!(list.body["devices"].as_array().unwrap().len(), 1);
    assert_eq!(list.body["revoked"][0]["state"], "revoked");
    let audits = s.audits(&pc.device_id).await;
    let audits: Vec<_> = audits
        .iter()
        .map(|(a, d, r)| (a.as_str(), d.as_str(), r.as_str()))
        .collect();
    assert_eq!(
        audits,
        [
            ("device.register", "allow", ""),
            ("device.web_session", "allow", ""),
            ("device.revoke", "allow", "user"),
            ("device.token", "deny", "device_revoked"),
        ]
    );
}

/// 端末のトークンで、入口の表の全ルートを呼ぶ。通るのは端末用の 2 つだけ。
#[tokio::test]
async fn a_device_token_opens_nothing_but_the_device_routes() {
    let Some(s) = server().await else { return };
    let pc = Pc::register(&s, &s.user()).await;
    let id = Uuid::new_v4().to_string();
    let mut opened = Vec::new();
    let mut checked = 0;
    for route in api::server::route_table() {
        // 認証の要らないルートは、誰が呼んでも同じ（下で一覧を固定する）。
        if route.policy == AccessPolicy::Public {
            continue;
        }
        let path: String = route
            .path
            .split('/')
            .map(|p| if p.starts_with('{') { id.as_str() } else { p })
            .collect::<Vec<_>>()
            .join("/");
        for method in route.methods {
            checked += 1;
            // 正しい証明を、DPoP と Bearer の両方の形で付ける。
            let proof = pc.proof(method, &path, Some(&pc.access_token));
            let mut statuses = Vec::new();
            for scheme in ["DPoP", "Bearer"] {
                let auth = format!("{scheme} {}", pc.access_token);
                let headers = [("authorization", auth.as_str()), ("dpop", proof.as_str())];
                let answer = s.send(method, &path, &headers, None).await;
                statuses.push(answer.status.as_u16());
            }
            if matches!(route.policy, AccessPolicy::Device) {
                assert_eq!(statuses, [200, 401], "{method} {path}");
                opened.push(route.path);
                continue;
            }
            // Office は、この構成では配線されない。
            let refused = |s: &u16| {
                matches!(s, 401 | 403)
                    || (*s == 404 && route.path.starts_with("/office/"))
                    || (*s == 400 && route.policy == AccessPolicy::DeviceKey)
            };
            assert!(
                statuses.iter().all(refused),
                "{method} {path}: {statuses:?}"
            );
        }
    }
    opened.sort_unstable();
    assert_eq!(opened, ["/device/me", "/device/web-ticket"]);
    assert!(checked > 200, "表を読めていない: {checked}");

    let mut public: Vec<_> = api::server::route_table()
        .iter()
        .filter(|r| r.policy == AccessPolicy::Public)
        .map(|r| r.path)
        .collect();
    public.sort_unstable();
    assert_eq!(
        public,
        [
            "/api-docs/openapi.json",
            "/auth/backchannel-logout",
            "/auth/callback",
            "/auth/device/confirm",
            "/auth/device/login",
            "/auth/device/pending",
            "/auth/login",
            "/auth/logout",
            "/auth/session",
            "/healthz",
            "/readyz",
            "/version",
        ],
        "認証の要らないルートを増やしたら、端末から呼べてよいかも確かめる"
    );
}

/// ほかの入口の資格情報は、端末の入口で通らない。端末のトークンは、ミニアプリの入口で通らない。
#[tokio::test]
async fn credentials_do_not_cross_between_entrances() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let web = Web::from(&s.browser_login(&user, "").await);

    // Cookie だけでも、トークンと一緒でも断る。
    for (method, path) in [("GET", "/device/me"), ("POST", "/device/web-ticket")] {
        assert_eq!(
            web.call(&s, method, path, None).await.code(),
            (403, "forbidden")
        );
        let proof = pc.proof(method, path, Some(&pc.access_token));
        let auth = format!("DPoP {}", pc.access_token);
        for extra in [
            ("cookie", web.cookies.as_str()),
            ("origin", "https://evil.example"),
        ] {
            let headers = [("authorization", auth.as_str()), ("dpop", &proof), extra];
            let answer = s.send(method, path, &headers, None).await;
            assert_eq!(answer.code(), (403, "forbidden"), "{extra:?}");
        }
    }
    // Keycloak のトークン（Web・ミニアプリ・外部 LLM と同じ発行元）。
    let keycloak = s.idp.lock().issued[0].clone();
    assert_eq!(
        pc.call_with(&s, "GET", "/device/me", &keycloak)
            .await
            .code(),
        (401, "invalid_token")
    );

    // ミニアプリの入口の検証（audience を端末のものにしても、鍵と署名の方式が違うので通らない）。
    let config = app_gateway::GatewayTokenConfig {
        issuer: ORIGIN.into(),
        audience: device::token::AUDIENCE.into(),
    };
    let verified = app_gateway::verify_gateway_token(&pc.access_token, &AnyKid, &config).await;
    assert!(verified.is_err());
}

/// どの `kid` にもモックの IdP の鍵を返す。
struct AnyKid;

#[async_trait]
impl app_gateway::KeyResolver for AnyKid {
    async fn resolve(
        &self,
        _kid: &str,
    ) -> Result<jsonwebtoken::DecodingKey, app_gateway::GatewayError> {
        Ok(jsonwebtoken::DecodingKey::from_rsa_components(IDP_KEY_N, "AQAB").unwrap())
    }
}

#[tokio::test]
async fn proofs_are_required_single_use_and_tied_to_the_key() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let thief = Pc::register(&s, &user).await;
    let auth = format!("DPoP {}", pc.access_token);

    let none = s
        .send("GET", "/device/me", &[("authorization", &auth)], None)
        .await;
    assert_eq!(none.code(), (401, "invalid_proof"));
    let proof = pc.proof("GET", "/device/me", Some(&pc.access_token));
    let headers = [("authorization", auth.as_str()), ("dpop", &proof)];
    assert_eq!(
        s.send("GET", "/device/me", &headers, None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        s.send("GET", "/device/me", &headers, None).await.code(),
        (401, "invalid_proof")
    );

    // トークンだけを盗んでも、別の鍵では使えない（同じ人のほかの PC でも）。
    let stolen = thief
        .call_with(&s, "GET", "/device/me", &pc.access_token)
        .await;
    assert_eq!(stolen.code(), (401, "invalid_token"));
    let body = json!({"device_id": pc.device_id, "refresh_token": pc.refresh_token});
    let stolen = thief.post_with_key(&s, "/device/token", body).await;
    assert_eq!(stolen.code(), (400, "invalid_grant"));
    let ticket = pc.ticket(&s).await;
    assert_eq!(
        thief.redeem(&s, &ticket).await.code(),
        (400, "invalid_grant")
    );
    // 断っても券は使い切る。
    assert_eq!(pc.redeem(&s, &ticket).await.code(), (400, "invalid_grant"));
    let used = pc.ticket(&s).await;
    assert_eq!(pc.redeem(&s, &used).await.status, StatusCode::NO_CONTENT);
    assert_eq!(pc.redeem(&s, &used).await.code(), (400, "invalid_grant"));

    let mut late = Pc::register(&s, &s.user()).await;
    late.clock = -3600;
    let answer = late.me(&s).await;
    assert_eq!(answer.code(), (401, "clock_skew"));
    // 契約 §2.3: 応答の時刻との差を足してやり直す。
    late.clock += answer.body["server_time"].as_i64().unwrap() - (now() + late.clock);
    assert_eq!(late.me(&s).await.status, StatusCode::OK);
}

#[tokio::test]
async fn expired_and_old_generation_tokens_are_refused() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let mut pc = Pc::register(&s, &user).await;
    let claims = device::AccessClaims {
        device_id: pc.device_id.parse().unwrap(),
        user_id: user.clone(),
        tenant_id: "default".into(),
        generation: 1,
        thumbprint: device::KeyThumbprint::parse(&pc.thumbprint()).unwrap(),
    };
    let key = TokenKey::derive_from_master(&[3; 32]).unwrap();
    let issue = |c: &device::AccessClaims, at| key.issue(ORIGIN, c, at).unwrap();
    let ok = pc
        .call_with(&s, "GET", "/device/me", &issue(&claims, now()))
        .await;
    assert_eq!(ok.status, StatusCode::OK, "比べる元のトークンは通る");
    let old = pc
        .call_with(&s, "GET", "/device/me", &issue(&claims, now() - 301))
        .await;
    assert_eq!(old.code(), (401, "token_expired"));
    for wrong in [
        device::AccessClaims {
            generation: 2,
            ..claims.clone()
        },
        device::AccessClaims {
            user_id: s.user(),
            ..claims.clone()
        },
        device::AccessClaims {
            tenant_id: "other".into(),
            ..claims.clone()
        },
        device::AccessClaims {
            device_id: Uuid::new_v4(),
            ..claims.clone()
        },
    ] {
        let answer = pc
            .call_with(&s, "GET", "/device/me", &issue(&wrong, now()))
            .await;
        assert_eq!(answer.code(), (401, "invalid_token"), "{wrong:?}");
    }
    // 90 日使わなければ、もう一度ログインが要る。同じ鍵で登録し直せる。
    s.sql(
        "UPDATE desktop_device SET last_used_at = now() - interval '91 days' WHERE device_id = $1",
        &pc.device_id,
    )
    .await;
    assert_eq!(pc.me(&s).await.code(), (401, "login_required"));
    assert_eq!(pc.refresh(&s).await.code(), (401, "login_required"));
    let before = pc.access_token.clone();
    let code = pc.code(&s, &user).await;
    let again = pc.send_code(&s, &code).await;
    assert_eq!(again.text("device_id"), pc.device_id);
    pc.access_token = again.text("access_token");
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);
    assert_eq!(
        pc.call_with(&s, "GET", "/device/me", &before).await.code(),
        (401, "invalid_token")
    );
}

#[tokio::test]
async fn registration_needs_the_persons_consent_and_an_unused_code() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::new();
    // やめる。
    let page = pc.open_login(&s, &user, "offline").await;
    assert_eq!(
        query(&Pc::answer(&s, &page, false).await, "error").unwrap(),
        "access_denied"
    );
    // 画面を読めない相手（ほかのサイト）は、返事を偽れない。
    let page = pc.open_login(&s, &user, "offline").await;
    let cookie = format!(
        "shiki_device_pending={}",
        page.cookie("shiki_device_pending").unwrap()
    );
    let forged = json!({"confirm_token": "guess", "approve": true});
    let headers = [("cookie", cookie.as_str())];
    let answer = s
        .send("POST", "/auth/device/confirm", &headers, Some(forged))
        .await;
    assert_eq!(answer.code(), (403, "forbidden"));
    let set = page
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap());
    let set: Vec<_> = set
        .filter(|v| v.starts_with("shiki_device_pending"))
        .collect();
    assert!(
        set[0].contains("HttpOnly") && set[0].contains("SameSite=Strict"),
        "{set:?}"
    );

    // コードは 1 回限りで、鍵と PKCE に縛られる。
    let code = pc.code(&s, &user).await;
    assert_eq!(
        Pc::new().send_code(&s, &code).await.code(),
        (400, "invalid_grant")
    );
    assert_eq!(pc.send_code(&s, &code).await.code(), (400, "invalid_grant"));
    let code = pc.code(&s, &user).await;
    assert_eq!(pc.send_code(&s, &code).await.status, StatusCode::CREATED);
    assert_eq!(pc.send_code(&s, &code).await.code(), (400, "invalid_grant"));

    let denied = s.audits(&pc.thumbprint()).await;
    assert!(denied
        .iter()
        .any(|(a, d, r)| a == "device.register" && d == "deny" && r == "access_denied"));

    // 台数の上限（この構成では 2 台）と、offline を許されていない人は、アプリへ理由を返す。
    Pc::register(&s, &user).await;
    let full = Pc::new().open_login(&s, &user, "offline").await;
    assert_eq!(query(full.location(), "error").unwrap(), "device_limit");
    let plain = Pc::new().open_login(&s, &s.user(), "online").await;
    assert_eq!(
        query(plain.location(), "error").unwrap(),
        "offline_not_allowed"
    );
    // Keycloak のクライアントの設定が足りないときも、本人がやめたのとは分けて返す。
    for (error, expected) in [
        ("invalid_scope", "offline_not_allowed"),
        ("access_denied", "access_denied"),
    ] {
        let uri = pc.login_uri();
        let start = s.send("GET", &uri, &[], None).await;
        let state = query(start.location(), "state").unwrap();
        let cookie = format!(
            "shiki_oidc_flow={}",
            start.cookie("shiki_oidc_flow").unwrap()
        );
        let uri = format!("/auth/callback?error={error}&state={state}");
        let back = s.send("GET", &uri, &[("cookie", &cookie)], None).await;
        assert_eq!(query(back.location(), "error").unwrap(), expected);
    }
    let refused = s.user();
    s.idp.set(&refused, Account::NoOfflineRole);
    let refused = Pc::new().open_login(&s, &refused, "offline").await;
    assert_eq!(
        query(refused.location(), "error").unwrap(),
        "offline_not_allowed"
    );
}

#[tokio::test]
async fn the_login_entrance_accepts_only_exact_arguments() {
    let Some(s) = server().await else { return };
    let good = [
        ("redirect_uri", "http://127.0.0.1:50000/callback"),
        ("state", "app-state-1"),
        ("code_challenge", &sha("a")),
        ("code_challenge_method", "S256"),
        ("dpop_jkt", &sha("b")),
        ("device_name", "PC"),
        ("platform", "macos"),
    ]
    .map(|(k, v)| (k, v.to_string()));
    let uri = |args: &[(&str, String)]| {
        let url = reqwest::Url::parse_with_params("http://x/", args).unwrap();
        format!("/auth/device/login?{}", url.query().unwrap())
    };
    assert_eq!(
        s.send("GET", &uri(&good), &[], None).await.status,
        StatusCode::SEE_OTHER
    );
    for (key, value) in [
        ("redirect_uri", "https://evil.example/callback".to_string()),
        ("state", "short".into()),
        ("code_challenge", "plain".into()),
        ("code_challenge_method", "plain".into()),
        ("dpop_jkt", "x".into()),
        ("device_name", " ".into()),
        ("device_name", "x".repeat(81)),
        ("platform", "linux".into()),
    ] {
        let args = good
            .clone()
            .map(|(k, v)| (k, if k == key { value.clone() } else { v }));
        let answer = s.send("GET", &uri(&args), &[], None).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{key}={value}");
    }
}

#[tokio::test]
async fn disabling_the_user_stops_every_device_for_good() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let mut a = Pc::register(&s, &user).await;
    let mut b = Pc::register(&s, &user).await;
    let (web, _) = b.open_web(&s).await;
    s.idp.set(&user, Account::Disabled);
    // 1 台が更新で断られたら、ほかの PC と Web のセッションも、期限を待たずに止まる。
    assert_eq!(a.refresh(&s).await.code(), (401, "device_revoked"));
    assert_eq!(b.me(&s).await.code(), (401, "device_revoked"));
    assert_eq!(web.status(&s).await, 401);
    let audits = s.audits(&b.device_id).await;
    assert!(audits
        .iter()
        .any(|(a, _, r)| a == "device.revoke" && r == "user_disabled"));
    // Keycloak で有効に戻しても、端末は戻らない。
    s.idp.set(&user, Account::Ok);
    assert_eq!(b.refresh(&s).await.code(), (401, "device_revoked"));
}

/// 利用者は Keycloak に 1 人なので、無効になれば、ほかのテナントで登録した PC も止める。
#[tokio::test]
async fn disabling_the_user_reaches_every_tenant() {
    let Some(here) = server().await else { return };
    let other = format!("t-{}", Uuid::new_v4().simple());
    let there = server_in(&other, here.idp.clone()).await.unwrap();
    let user = here.user();
    let mut a = Pc::register(&here, &user).await;
    let b = Pc::register(&there, &user).await;
    assert_eq!(b.me(&there).await.status, StatusCode::OK);
    here.idp.set(&user, Account::Disabled);
    assert_eq!(a.refresh(&here).await.code(), (401, "device_revoked"));
    assert_eq!(b.me(&there).await.code(), (401, "device_revoked"));
    let reasons: Vec<String> = sqlx::query_scalar(
        "SELECT metadata->>'reason' FROM audit_log WHERE tenant_id = $1 AND object_id = $2 \
         AND action = 'device.revoke'",
    )
    .bind(&other)
    .bind(&b.device_id)
    .fetch_all(&here.db)
    .await
    .unwrap();
    assert_eq!(reasons, ["user_disabled"]);
}

/// PC から何も来ない間に無効にされ、また有効に戻されても、サーバーの見回りが気づいて止めている。
#[tokio::test]
async fn the_watch_notices_a_disabled_user_without_any_request() {
    let Some(s) = server().await else { return };
    let (off, on) = (s.user(), s.user());
    let pc = Pc::register(&s, &off).await;
    let mut fine = Pc::register(&s, &on).await;
    let watch = async |pc: &Pc| {
        s.sql(
            "UPDATE desktop_device SET verified_at = now() - interval '6 minutes', \
             renewing_until = NULL WHERE device_id = $1",
            &pc.device_id,
        )
        .await;
        let tenant = authz::TenantId::parse("default").unwrap();
        let owners = vec![(tenant, pc.device_id.parse().unwrap())];
        api::device::watch::check_owners(&s.state, owners).await;
    };
    // Keycloak に届かない回は、何も変えない。
    s.idp.set(&off, Account::Unreachable);
    watch(&pc).await;
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);
    s.idp.set(&off, Account::Disabled);
    watch(&pc).await;
    s.idp.set(&off, Account::Ok);
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
    watch(&fine).await;
    assert_eq!(fine.refresh(&s).await.status, StatusCode::OK);
}

/// 確認の画面と登録の間に、無効になった・消えた・組織を移った人には、端末もトークンも渡さない。
#[tokio::test]
async fn registration_rechecks_the_user_before_issuing_anything() {
    let Some(s) = server().await else { return };
    for change in ["disabled", "deleted", "moved", "unreachable"] {
        let user = s.user();
        let earlier = Pc::register(&s, &user).await;
        let pc = Pc::new();
        let code = pc.code(&s, &user).await;
        match change {
            "disabled" => s.idp.set(&user, Account::Disabled),
            "deleted" => s.idp.set(&user, Account::Deleted),
            "unreachable" => s.idp.set(&user, Account::Unreachable),
            _ => drop(s.idp.lock().groups.insert(user.clone(), "elsewhere".into())),
        }
        let expected = match change {
            "unreachable" => (503, "temporarily_unavailable"),
            _ => (400, "invalid_grant"),
        };
        assert_eq!(pc.send_code(&s, &code).await.code(), expected, "{change}");
        // 元に戻っても、同じコードは使えない。
        s.idp.set(&user, Account::Ok);
        s.idp.lock().groups.insert(user.clone(), s.org.clone());
        let again = pc.send_code(&s, &code).await;
        assert_eq!(again.code(), (400, "invalid_grant"), "{change}");
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM desktop_device WHERE user_id = $1")
                .bind(&user)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!(count, 1, "{change}");
        // 無効だと分かったら、前からの PC もその場で止める。
        let before = earlier.me(&s).await.status.as_u16();
        assert_eq!(before, if change == "disabled" { 401 } else { 200 });
    }
}

/// アプリが動いていなくても、開いたままの本体画面が 5 分を超えて使えることはない。
#[tokio::test]
async fn a_device_session_rechecks_the_user_every_five_minutes() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let (web, _) = pc.open_web(&s).await;
    let before = s.idp.lock().refreshes;
    assert_eq!(web.status(&s).await, 200);
    assert_eq!(
        s.idp.lock().refreshes,
        before,
        "5 分の間は Keycloak に聞かない"
    );

    const AGE: &str =
        "UPDATE desktop_device SET verified_at = now() - interval '6 minutes' WHERE device_id = $1";
    // 前の確かめの札を外す（待たずに次を試すため）。
    const LEASE: &str = "UPDATE desktop_device SET renewing_until = NULL WHERE device_id = $1";
    s.sql(AGE, &pc.device_id).await;
    // 並んだ要求は 1 回の確かめに乗る。
    let all = futures::future::join_all((0..5).map(|_| web.status(&s))).await;
    assert_eq!(all, [200; 5]);
    assert_eq!(s.idp.lock().refreshes, before + 1);

    // Keycloak に届かない間は、手元の期限まで続ける。
    s.sql(AGE, &pc.device_id).await;
    s.idp.set(&user, Account::Unreachable);
    assert_eq!(web.status(&s).await, 200);
    // 遅いときも、画面を長く待たせない。
    s.idp.set(&user, Account::Ok);
    s.idp.lock().delay = Duration::from_secs(8);
    s.sql(LEASE, &pc.device_id).await;
    let started = std::time::Instant::now();
    assert_eq!(web.status(&s).await, 200);
    assert!(started.elapsed() < Duration::from_secs(5));
    s.idp.lock().delay = Duration::ZERO;
    s.sql(LEASE, &pc.device_id).await;
    s.idp.set(&user, Account::Disabled);
    assert_eq!(web.status(&s).await, 401);
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
}

/// 引換券のセッションは自分の refresh token を持たず、access token が切れたら端末の側で新しくする。
#[tokio::test]
async fn a_device_session_renews_through_the_ledger() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let (web, _) = pc.open_web(&s).await;
    let ttl = Duration::from_secs(600);
    let mut record = s
        .sessions
        .get("default", &web.session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(record.refresh_token.is_none() && record.keycloak_sid.is_none());
    record.access_expires_at = now() - 1;
    s.sessions
        .put("default", &web.session_id, &record, ttl)
        .await
        .unwrap();
    assert_eq!(web.status(&s).await, 200);
    let renewed = s
        .sessions
        .get("default", &web.session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(renewed.access_expires_at > now() + 1000);

    s.idp.set(&user, Account::Unreachable);
    s.sessions
        .put("default", &web.session_id, &record, ttl)
        .await
        .unwrap();
    assert_eq!(
        web.status(&s).await,
        503,
        "切れていて届かなければ、通さず、消しもしない"
    );
    s.idp.set(&user, Account::Ok);
    assert_eq!(web.status(&s).await, 200);
}

#[tokio::test]
async fn an_ended_login_or_a_move_needs_a_new_login() {
    let Some(s) = server().await else { return };
    for change in ["deleted", "moved"] {
        let user = s.user();
        let mut pc = Pc::register(&s, &user).await;
        let (web, _) = pc.open_web(&s).await;
        match change {
            "deleted" => s.idp.set(&user, Account::Deleted),
            _ => drop(s.idp.lock().groups.insert(user.clone(), "elsewhere".into())),
        }
        assert_eq!(
            pc.refresh(&s).await.code(),
            (401, "login_required"),
            "{change}"
        );
        assert_eq!(pc.me(&s).await.code(), (401, "login_required"), "{change}");
        assert_eq!(web.status(&s).await, 401, "{change}");
        let audits = s.audits(&pc.device_id).await;
        assert!(audits
            .iter()
            .any(|(a, d, _)| a == "device.token" && d == "deny"));
    }
    // 通信の失敗では、何も失わない。
    let user = s.user();
    let mut pc = Pc::register(&s, &user).await;
    s.idp.set(&user, Account::Unreachable);
    assert_eq!(
        pc.refresh(&s).await.code(),
        (503, "temporarily_unavailable")
    );
    s.idp.set(&user, Account::Ok);
    assert_eq!(pc.refresh(&s).await.status, StatusCode::OK);
}

/// 本体画面の WebView の中ではログインできない。セッションは引換券でだけ作る。
#[tokio::test]
async fn the_webview_cannot_log_in_directly() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let (web, webview) = pc.open_web(&s).await;
    let headers = [("cookie", webview.as_str())];
    // Keycloak へ送る前に断る。PC の登録のログインも、WebView の中では始めない。
    for uri in ["/auth/login", &Pc::new().login_uri()] {
        let answer = s.send("GET", uri, &headers, None).await;
        assert_eq!(
            answer.location(),
            "/login?error=device_unavailable",
            "{uri}"
        );
        assert!(answer.cookie("shiki_oidc_flow").is_none());
    }
    // ほかで始めたログインの戻りだけを持ち込んでも、本人でもセッションは作らない。
    let back = s.browser_login(&user, &webview).await;
    assert_eq!(back.location(), "/login?error=device_unavailable");
    assert!(back.cookie("shiki_session").is_none());
    // 設定画面から始める操作（パスキーの追加など）も、Keycloak へ送らずに設定画面へ戻す。
    let both = format!("{}; {webview}", web.cookies);
    let action = "/auth/action?action=password";
    let answer = s.send("GET", action, &[("cookie", &both)], None).await;
    assert!(
        answer.location().starts_with("/settings/security?"),
        "{}",
        answer.location()
    );
    assert!(answer.location().contains("status=error"));
    // 引換券のセッションは続き、もう一度もらい直すこともできる。
    assert_eq!(web.status(&s).await, 200);
    assert_eq!(pc.open_web(&s).await.0.status(&s).await, 200);
}

#[tokio::test]
async fn the_owner_can_also_sign_out_everywhere() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let keep = Pc::register(&s, &user).await;
    let (a, b) = (
        s.browser_login(&user, "").await,
        s.browser_login(&user, "").await,
    );
    let (a, b) = (Web::from(&a), Web::from(&b));
    let stranger = Web::from(&s.browser_login(&s.user(), "").await);
    let uri = format!("/me/devices/{}/revoke", pc.device_id);
    let body = json!({"sign_out_everywhere": true});
    let not_mine = stranger.call(&s, "POST", &uri, Some(body.clone())).await;
    assert_eq!(not_mine.status, StatusCode::NOT_FOUND);
    assert_eq!(
        (a.status(&s).await, pc.me(&s).await.status.as_u16()),
        (200, 200)
    );
    assert_eq!(
        a.call(&s, "POST", &uri, Some(body)).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!((a.status(&s).await, b.status(&s).await), (401, 401));
    // ほかの PC は、登録は残るが、もう一度ログインが要る。
    assert_eq!(keep.me(&s).await.code(), (401, "login_required"));
    // Keycloak の側も終える（残すと、パスワードなしで入り直せる）。
    assert_eq!(s.idp.lock().logged_out, [user]);
    assert_eq!(stranger.status(&s).await, 200);
}

/// PC は外れたのに全部のログインを切れなかったときは、同じ要求でやり直せる。
#[tokio::test]
async fn signing_out_everywhere_can_be_retried() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let web = Web::from(&s.browser_login(&user, "").await);
    let uri = format!("/me/devices/{}/revoke", pc.device_id);
    let body = || Some(json!({"sign_out_everywhere": true}));
    s.idp.lock().admin_down = true;
    assert_eq!(
        web.call(&s, "POST", &uri, body()).await.status.as_u16(),
        503
    );
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
    assert_eq!(web.status(&s).await, 200);
    s.idp.lock().admin_down = false;
    assert_eq!(
        web.call(&s, "POST", &uri, body()).await.status.as_u16(),
        204
    );
    assert_eq!(web.status(&s).await, 401);
    // 失敗も、やり直しも、行った人と持ち主つきで監査に残る。
    let outcomes: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT actor, metadata->>'owner', metadata->>'outcome' FROM audit_log \
         WHERE tenant_id = 'default' AND org = $1 AND object_id = $2 \
           AND action = 'device.sign_out_all' ORDER BY id",
    )
    .bind(&s.org)
    .bind(&pc.device_id)
    .fetch_all(&s.db)
    .await
    .unwrap();
    let by = |outcome: &str| (user.clone(), user.clone(), outcome.to_string());
    assert_eq!(outcomes, [by("failed"), by("done")]);
}

/// `sub` だけの backchannel logout は全部の PC を止め、`sid` つき（ふつうのログアウト）は PC を止めない。
#[tokio::test]
async fn a_logout_notice_for_the_whole_user_stops_the_devices() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let (web, _) = pc.open_web(&s).await;
    let notify = async |extra: Value| s.notify(&s.logout_notice(&user, extra)).await;
    let sid = json!({"sid": format!("sso-{user}")});
    assert_eq!(notify(sid).await, StatusCode::OK);
    assert_eq!(
        (pc.me(&s).await.status.as_u16(), web.status(&s).await),
        (200, 200)
    );
    assert_eq!(notify(json!({})).await, StatusCode::OK);
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
    assert_eq!(web.status(&s).await, 401);
    let audits = s.audits(&pc.device_id).await;
    assert!(audits
        .iter()
        .any(|(a, _, r)| a == "device.revoke" && r == "logout"));
}

/// 台帳へ書けなかった通知は、もう一度受けたときに済ませる。済んだ通知の再送は、後から登録した PC を止めない。
#[tokio::test]
async fn a_failed_logout_notice_is_finished_when_it_comes_again() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    s.sql(
        "UPDATE desktop_device SET registered_at = now() - interval '1 minute' \
         WHERE device_id = $1",
        &pc.device_id,
    )
    .await;
    let notice = s.logout_notice(&user, json!({}));
    let hold = Hold::device(&s, &pc.device_id).await;
    let (first, ()) = tokio::join!(s.notify(&notice), hold.break_waiter(&s));
    assert_eq!(first, StatusCode::SERVICE_UNAVAILABLE);
    hold.tx.rollback().await.unwrap();
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);
    assert_eq!(s.notify(&notice).await, StatusCode::OK);
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));

    // 裏の試し直しも終わるのを待ってから、登録し直す。
    tokio::time::sleep(Duration::from_secs(6)).await;
    let again = Pc::register(&s, &user).await;
    assert_eq!(s.notify(&notice).await, StatusCode::OK);
    assert_eq!(again.me(&s).await.status, StatusCode::OK);
}

/// 相関 Cookie は署名していない。中身を書き換えられても、コードを PC の外へ送らない。
#[tokio::test]
async fn a_forged_login_cookie_never_sends_the_code_elsewhere() {
    let Some(s) = server().await else { return };
    let forge = |start: &Answer, field: &str, value: &str| {
        let flow = start.cookie("shiki_oidc_flow").unwrap();
        let mut flow: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(flow).unwrap()).unwrap();
        flow["device"][field] = json!(value);
        URL_SAFE_NO_PAD.encode(flow.to_string())
    };
    let pc = Pc::new();
    for (field, value) in [
        ("redirect_uri", "https://evil.example/callback"),
        ("redirect_uri", "http://127.0.0.1:50000/callback?x=1"),
        ("code_challenge", "short"),
        ("device_name", ""),
    ] {
        for code in ["offline", "denied"] {
            let start = s.send("GET", &pc.login_uri(), &[], None).await;
            let state = query(start.location(), "state").unwrap();
            let cookie = format!("shiki_oidc_flow={}", forge(&start, field, value));
            let user = s.user();
            let result = match code {
                "offline" => format!("code={user}~offline"),
                _ => "error=access_denied".into(),
            };
            let uri = format!("/auth/callback?{result}&state={state}");
            let answer = s.send("GET", &uri, &[("cookie", &cookie)], None).await;
            assert!(answer.cookie("shiki_device_pending").is_none());
            let to = answer.location();
            assert!(!to.contains("evil.example"), "{field}: {to}");
            if code == "offline" {
                assert_eq!(to, "/login", "{field}");
            }
        }
    }
}

/// 要求が途中で切れても、確かめは最後まで進む（札が残って、次の更新が待たされない）。
#[tokio::test]
async fn a_dropped_request_does_not_leave_the_renewal_half_done() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let mut pc = Pc::register(&s, &user).await;
    let before = s.idp.lock().refreshes;
    s.idp.lock().delay = Duration::from_millis(500);
    let arrived = s.idp.lock().arrived;
    tokio::select! {
        _ = pc.refresh(&s) => panic!("要求が途中で切れていない"),
        () = eventually(async || s.idp.lock().arrived > arrived) => {}
    }
    let id: Uuid = pc.device_id.parse().unwrap();
    eventually(async || {
        let left: bool = sqlx::query_scalar(
            "SELECT renewing_until IS NULL FROM desktop_device WHERE device_id = $1",
        )
        .bind(id)
        .fetch_one(&s.db)
        .await
        .unwrap();
        left
    })
    .await;
    assert_eq!(s.idp.lock().refreshes, before + 1);
}

/// アプリが短い間隔で更新を繰り返しても、そのたびに Keycloak へは聞かない。
#[tokio::test]
async fn rapid_refreshes_do_not_reach_keycloak() {
    let Some(s) = server().await else { return };
    let mut pc = Pc::register(&s, &s.user()).await;
    let before = s.idp.lock().refreshes;
    for _ in 0..3 {
        assert_eq!(pc.refresh_now(&s).await.status, StatusCode::OK);
    }
    // トークンの期限は、前の確かめから数える（省いた分だけ、無効化が効くのを遅らせない）。
    s.sql(
        "UPDATE desktop_device SET verified_at = now() - interval '20 seconds' \
         WHERE device_id = $1",
        &pc.device_id,
    )
    .await;
    let answer = pc.refresh_now(&s).await;
    let left = answer.body["expires_in"].as_i64().unwrap();
    assert!((275..=280).contains(&left), "{left}");
    let claims = jwt_claims(&answer.text("access_token"));
    assert!(claims["exp"].as_i64().unwrap() <= now() + left);
    assert_eq!(s.idp.lock().refreshes, before);
    assert_eq!(pc.refresh(&s).await.status, StatusCode::OK);
    assert_eq!(s.idp.lock().refreshes, before + 1);
}

/// 正しい資格情報を持たない相手の証明では、Redis に何も書かない。
#[tokio::test]
async fn strangers_cannot_fill_the_replay_store() {
    let Some(s) = server().await else { return };
    let owner = Pc::register(&s, &s.user()).await;
    let stranger = Pc::new();
    let handle = format!("{}.default", "A".repeat(43));
    let refresh = json!({"device_id": owner.device_id, "refresh_token": owner.refresh_token});
    for (path, body) in [
        (
            "/device/register",
            json!({"code": handle, "code_verifier": VERIFIER, "os_version": "1", "app_version": "1"}),
        ),
        ("/device/token", refresh),
        ("/device/web-session", json!({"ticket": handle})),
    ] {
        let proof = stranger.proof("POST", path, None);
        let headers = [("dpop", proof.as_str())];
        let answer = s.send("POST", path, &headers, Some(body)).await;
        assert_eq!(answer.code(), (400, "invalid_grant"), "{path}");
        let jti = jwt_claims(&proof)["jti"].as_str().unwrap().to_string();
        let key = format!("device-proof:{}:{jti}", stranger.thumbprint());
        let fresh = s.sessions.register_jti(&key, Duration::from_secs(1)).await;
        assert!(fresh.unwrap(), "{path}");
    }
}

/// 条件がそろうまで待つ。
async fn eventually(mut ready: impl AsyncFnMut() -> bool) {
    for _ in 0..1500 {
        if ready().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("待っても条件がそろわない");
}

/// 端末の行を押さえ、台帳へ書けなくする。
struct Hold {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
}

impl Hold {
    async fn device(s: &Server, device: &str) -> Hold {
        let mut tx = s.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM desktop_device WHERE device_id = $1 FOR UPDATE")
            .bind(device.parse::<Uuid>().unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
        let pid = pid.fetch_one(&mut *tx).await.unwrap();
        Hold { tx, pid }
    }

    /// この行を待つ接続が現れるまで待つ。
    async fn waiter(&self, s: &Server) -> i32 {
        let found = Mutex::new(None);
        eventually(async || {
            let pid: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
            )
            .bind(self.pid)
            .fetch_optional(&s.db)
            .await
            .unwrap();
            *found.lock().unwrap() = pid;
            pid.is_some()
        })
        .await;
        found.into_inner().unwrap().unwrap()
    }

    /// 待っている接続を切る（台帳への書き込みが失敗する）。
    async fn break_waiter(&self, s: &Server) {
        let pid = self.waiter(s).await;
        sqlx::query("SELECT pg_terminate_backend($1)")
            .bind(pid)
            .execute(&s.db)
            .await
            .unwrap();
    }
}

/// 無効だと分かった後は、要求が切れても、利用者が先に有効に戻されても、端末を止め切る。
#[tokio::test]
async fn a_dropped_request_still_stops_a_disabled_user() {
    let Some(s) = server().await else { return };
    let user = s.user();
    let old = Pc::register(&s, &user).await;
    let new = Pc::new();
    let code = new.code(&s, &user).await;
    s.idp.set(&user, Account::Disabled);
    let hold = Hold::device(&s, &old.device_id).await;
    tokio::select! {
        _ = new.send_code(&s, &code) => panic!("要求が途中で切れていない"),
        _ = hold.waiter(&s) => {}
    }
    s.idp.set(&user, Account::Ok);
    hold.tx.rollback().await.unwrap();
    eventually(async || old.me(&s).await.code() == (401, "device_revoked")).await;
}

/// 台帳へ書けなかったら、確かめたテナントを先に止め、ほかのテナントは裏で試し直して止める。
#[tokio::test]
async fn a_failed_stop_is_retried_until_every_tenant_is_done() {
    let Some(here) = server().await else { return };
    let other = format!("t-{}", Uuid::new_v4().simple());
    let there = server_in(&other, here.idp.clone()).await.unwrap();
    let user = here.user();
    let mut a = Pc::register(&here, &user).await;
    let b = Pc::register(&there, &user).await;
    here.idp.set(&user, Account::Disabled);
    let hold = Hold::device(&here, &b.device_id).await;
    let (answer, ()) = tokio::join!(a.refresh(&here), hold.break_waiter(&here));
    assert_eq!(answer.code(), (401, "device_revoked"));
    assert_eq!(b.me(&there).await.status, StatusCode::OK);
    here.idp.set(&user, Account::Ok);
    hold.tx.rollback().await.unwrap();
    eventually(async || b.me(&there).await.code() == (401, "device_revoked")).await;
}

/// 組織の管理者は、自分の組織の PC だけを見て、外せる（認可のモックは、誰でも自分の組織の管理者にする）。
#[tokio::test]
async fn an_admin_manages_only_their_own_organization() {
    let Some(s) = server().await else { return };
    let pc = Pc::register(&s, &s.user()).await;
    let admin = Web::from(&s.browser_login(&s.user(), "").await);
    let outsider = Uuid::new_v4().to_string();
    s.idp
        .lock()
        .groups
        .insert(outsider.clone(), format!("other-{outsider}"));
    let outsider = Web::from(&s.browser_login(&outsider, "").await);

    let uri = format!("/org-admin/devices/{}/revoke", pc.device_id);
    let list = outsider.call(&s, "GET", "/org-admin/devices", None).await;
    assert_eq!(list.body["devices"], json!([]));
    let answer = outsider.call(&s, "POST", &uri, Some(json!({}))).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);

    let list = admin.call(&s, "GET", "/org-admin/devices", None).await;
    assert_eq!(list.body["devices"][0]["id"], pc.device_id);
    let answer = admin.call(&s, "POST", &uri, Some(json!({}))).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
    let list = admin
        .call(&s, "GET", "/org-admin/devices?revoked=true", None)
        .await;
    assert_eq!(list.body["devices"][0]["state"], "revoked");
    let audits = s.audits(&pc.device_id).await;
    assert!(audits
        .iter()
        .any(|(a, _, r)| a == "device.revoke" && r == "admin"));

    // 登録を止めると、新しい PC は登録できない。
    let policy = "/org-admin/devices/policy";
    let off = json!({"registration_allowed": false});
    let set = admin.call(&s, "PUT", policy, Some(off)).await;
    assert_eq!(
        set.body,
        json!({"available": true, "registration_allowed": false})
    );
    assert_eq!(
        admin.call(&s, "GET", policy, None).await.body["registration_allowed"],
        false
    );
    let page = Pc::new().open_login(&s, &s.user(), "offline").await;
    assert_eq!(
        query(page.location(), "error").unwrap(),
        "registration_disabled"
    );
    assert_eq!(s.audits(&s.org).await[0].0, "device.policy.update");
}

/// 全部のログインは今の所属先にも効くので、管理者が切れるのは今この組織にいる人だけ。PC は外せる。
#[tokio::test]
async fn an_admin_cannot_sign_out_someone_who_left() {
    let Some(s) = server().await else { return };
    let admin = Web::from(&s.browser_login(&s.user(), "").await);
    let everywhere = || Some(json!({"sign_out_everywhere": true}));
    // Keycloak の所属が移った人と、組織の member でなくなった人。
    for by in ["keycloak", "openfga"] {
        let user = s.user();
        let pc = Pc::register(&s, &user).await;
        let web = Web::from(&s.browser_login(&user, "").await);
        match by {
            "keycloak" => drop(s.idp.lock().groups.insert(user.clone(), "elsewhere".into())),
            _ => s.left.0.lock().unwrap().push(user.clone()),
        }
        let uri = format!("/org-admin/devices/{}/revoke", pc.device_id);
        let refused = (403, "owner_left_organization");
        let answer = admin.call(&s, "POST", &uri, everywhere()).await;
        assert_eq!(answer.code(), refused, "{by}");
        assert_eq!(pc.me(&s).await.status, StatusCode::OK, "{by}");
        let answer = admin.call(&s, "POST", &uri, Some(json!({}))).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{by}");
        assert_eq!(pc.me(&s).await.code(), (401, "device_revoked"));
        // 外した後のやり直しの形でも、毎回断る。
        let answer = admin.call(&s, "POST", &uri, everywhere()).await;
        assert_eq!(answer.code(), refused, "{by}");
        assert!(s.idp.lock().logged_out.is_empty());
        let denied = ("device.sign_out_all", "deny", "owner_left_organization");
        let audits = s.audits(&pc.device_id).await;
        let denied = audits
            .iter()
            .filter(|(a, d, r)| (&**a, &**d, &**r) == denied);
        assert_eq!(denied.count(), 2, "{by}");
        let session = s.sessions.get("default", &web.session_id).await.unwrap();
        assert!(session.is_some(), "{by}");
    }
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let web = Web::from(&s.browser_login(&user, "").await);
    let uri = format!("/org-admin/devices/{}/revoke", pc.device_id);
    let answer = admin.call(&s, "POST", &uri, everywhere()).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(web.status(&s).await, 401);
    assert_eq!(s.idp.lock().logged_out, [user]);
}

/// Keycloak に今の所属を聞けない環境では、管理者は全部のログインを切れない。PC は外せる。
#[tokio::test]
async fn an_admin_cannot_sign_out_anyone_without_a_way_to_check() {
    let Some(mut s) = server().await else { return };
    let mut config = (*s.state.config).clone();
    config.auth.provisioner_client_id = None;
    config.auth.provisioner_client_secret = None;
    s.state.config = Arc::new(config);
    s.app = build_router(s.state.clone());
    let user = s.user();
    let pc = Pc::register(&s, &user).await;
    let web = Web::from(&s.browser_login(&user, "").await);
    let admin = Web::from(&s.browser_login(&s.user(), "").await);
    let uri = format!("/org-admin/devices/{}/revoke", pc.device_id);
    let everywhere = || Some(json!({"sign_out_everywhere": true}));
    let refused = (403, "membership_unverifiable");
    let answer = admin.call(&s, "POST", &uri, everywhere()).await;
    assert_eq!(answer.code(), refused);
    assert_eq!(pc.me(&s).await.status, StatusCode::OK);
    let answer = admin.call(&s, "POST", &uri, Some(json!({}))).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let answer = admin.call(&s, "POST", &uri, everywhere()).await;
    assert_eq!(answer.code(), refused);
    assert_eq!(web.status(&s).await, 200);
}

/// 管理者でない人は、一覧も失効も設定も使えない。
#[tokio::test]
async fn members_cannot_use_the_admin_routes() {
    let Some(s) = server().await else { return };
    let record = session_record(now() + 3600, None, "csrf");
    let ttl = Duration::from_secs(600);
    let put = s.sessions.put("default", "sid-valid", &record, ttl);
    put.await.unwrap();
    let mut state = s.state.clone();
    state.authz = Arc::new(AdminGate {
        admin: false,
        auditor: true,
    });
    let app = build_router(state);
    let id = Uuid::new_v4();
    for (method, uri) in [
        ("GET", "/org-admin/devices".to_string()),
        ("POST", format!("/org-admin/devices/{id}/revoke")),
        ("GET", "/org-admin/devices/policy".into()),
        ("PUT", "/org-admin/devices/policy".into()),
    ] {
        let (status, _) = send_with_session(app.clone(), method, &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

/// 端末の機能を閉じた環境では、画面が「使えない」と知るための 2 つの GET のほかは、誰にも 404。
#[tokio::test]
async fn closed_environments_have_no_device_routes() {
    let sessions = Arc::new(MemorySessionStore::new());
    let record = session_record(now() + 3600, None, "csrf");
    let ttl = Duration::from_secs(600);
    let put = sessions.put("default", "sid-valid", &record, ttl);
    put.await.unwrap();
    let app = build_router(state_with(sessions, None));
    let (_, mine) = get_with_session(app.clone(), "/me/devices").await;
    assert_eq!(
        mine,
        json!({"available": false, "devices": [], "revoked": []})
    );
    let (_, policy) = get_with_session(app.clone(), "/org-admin/devices/policy").await;
    assert_eq!(policy["available"], false);
    let (_, me) = get_with_session(app.clone(), "/me").await;
    assert_eq!(me["desktop_devices_available"], false);
    let id = Uuid::new_v4();
    for (uri, methods) in [
        ("/device/me", &["GET", "POST"][..]),
        ("/device/register", &["GET", "POST"]),
        ("/device/token", &["GET", "POST"]),
        ("/device/web-ticket", &["GET", "POST"]),
        ("/device/web-session", &["GET", "POST"]),
        ("/auth/device/login", &["GET", "POST"]),
        ("/auth/device/pending", &["GET", "POST"]),
        ("/auth/device/confirm", &["GET", "POST"]),
        ("/org-admin/devices", &["GET"]),
        ("/org-admin/devices/policy", &[]),
        ("/me/devices", &[]),
        (&format!("/org-admin/devices/{id}/revoke"), &["POST"]),
        (&format!("/me/devices/{id}/revoke"), &["POST"]),
    ] {
        // 表示の判定の 2 つは、GET のほかが 404。
        let display = ["/me/devices", "/org-admin/devices/policy"].contains(&uri);
        let others = ["HEAD", "POST", "PUT", "PATCH", "DELETE"];
        for method in if display { &others[..] } else { methods } {
            let (status, _) = send_with_session(app.clone(), method, uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            let req = Request::builder().method(*method).uri(uri);
            let req = req.body(Body::empty()).unwrap();
            let status = app.clone().oneshot(req).await.unwrap().status();
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{method} {uri}（ログインなし）"
            );
        }
    }
}

/// 端末に結び付いたセッションは、端末の機能を閉じた後に通らない。
#[tokio::test]
async fn a_leftover_device_session_is_refused_when_the_feature_is_off() {
    let sessions = Arc::new(MemorySessionStore::new());
    let mut record = session_record(now() + 3600, None, "csrf");
    record.device = Some(api::session::DeviceBinding {
        id: Uuid::new_v4(),
        generation: 1,
    });
    let ttl = Duration::from_secs(600);
    sessions
        .put("default", "sid-valid", &record, ttl)
        .await
        .unwrap();
    let app = build_router(state_with(sessions, None));
    let (status, _) = get_with_session(app, "/me").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 登録から失効までのログ（DEBUG まで）と監査に、秘密が 1 つも出ない。
#[tokio::test]
async fn no_secret_reaches_the_logs_or_the_audit() {
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    request_spans::install_noop_global_subscriber();
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::FULL)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let Some(s) = server().await else { return };
    let user = s.user();
    let mut pc = Pc::new();
    let code = pc.code(&s, &user).await;
    let done = pc.send_code(&s, &code).await;
    pc.device_id = done.text("device_id");
    pc.refresh_token = done.text("refresh_token");
    pc.access_token = done.text("access_token");
    let first = pc.access_token.clone();
    pc.refresh(&s).await;
    let proof = pc.proof("GET", "/device/me", Some(&pc.access_token));
    let auth = format!("DPoP {}", pc.access_token);
    for _ in 0..2 {
        let headers = [("authorization", auth.as_str()), ("dpop", &proof)];
        s.send("GET", "/device/me", &headers, None).await;
    }
    let ticket = pc.ticket(&s).await;
    pc.redeem(&s, &ticket).await;
    pc.redeem(&s, &ticket).await;
    let (web, webview) = pc.open_web(&s).await;
    s.browser_login(&s.user(), &webview).await;
    let revoke = format!("/me/devices/{}/revoke", pc.device_id);
    web.call(&s, "POST", &revoke, Some(json!({}))).await;
    pc.refresh(&s).await;

    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("/device/token"), "ログを取れていない");
    let audits: Vec<String> = sqlx::query_scalar(
        "SELECT to_jsonb(a)::text FROM audit_log a WHERE tenant_id = 'default' AND org = $1",
    )
    .bind(&s.org)
    .fetch_all(&s.db)
    .await
    .unwrap();
    assert!(audits.len() >= 5);
    let written = format!("{logs}\n{}", audits.join("\n"));
    let secret = |v: &str| v.split('.').next().unwrap().to_string();
    let mut secrets = vec![
        secret(&code),
        VERIFIER.into(),
        secret(&pc.refresh_token),
        first,
        pc.access_token.clone(),
        proof,
        secret(&ticket),
        web.session_id.clone(),
        web.csrf.clone(),
    ];
    secrets.extend(s.idp.lock().issued.clone());
    for (i, secret) in secrets.iter().enumerate() {
        assert!(!written.contains(secret), "{i} 番目の秘密が残っている");
    }
}
