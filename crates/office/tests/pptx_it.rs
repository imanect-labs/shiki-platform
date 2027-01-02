//! 見本の pptx から作る処理の結合テスト（実 Postgres が必要・worker は HTTP のモック）。
//!
//! 検証:
//! - 見本・資料・絵のどれか 1 つでも見られない人は作れず、無いものと同じ答えになる（別テナントも同じ）
//! - 保存先の権限が無い人は作れない
//! - 作るのは新しいファイルで、同名なら番号が付き、見本は変わらない
//! - 確かめた後に見本が変わったら作らない
//! - worker が作っている間に見本・資料・絵の共有が外れたら、保存しない
//! - 保存した後にやり直しても、ファイルは 1 つのまま
//! - worker が落ちている・途中で失敗したとき、半端なファイルが残らない

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, ReadTupleKey,
    Relation, Subject,
};
use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use base64::Engine as _;
use office::pptx::{
    PptxCheck, PptxComposer, PptxContent, PptxCreate, PptxCreated, PptxError, SlotPicture,
    SlotText, StopSignal, WorkerLimits, PPTX_CONTENT_TYPE, WORKER_BUSY,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::StorageService;
use uuid::Uuid;

mod common;
use common::{ctx_for, MemStore};

/// 対象ごとに権限を外せる認可（既定は全部許可）。
#[derive(Default)]
struct ObjectAuthz {
    denied: Mutex<HashSet<String>>,
}
impl ObjectAuthz {
    fn deny(&self, user: &AuthContext, object: &FgaObject) {
        self.denied.lock().unwrap().insert(format!(
            "{}|{}",
            user.subject().as_str(),
            object.as_str()
        ));
    }
}
#[async_trait]
impl AuthzClient for ObjectAuthz {
    async fn check(
        &self,
        s: &Subject,
        _: Relation,
        o: &FgaObject,
        _: Consistency,
    ) -> Result<bool, AuthzError> {
        let key = format!("{}|{}", s.as_str(), o.as_str());
        Ok(!self.denied.lock().unwrap().contains(&key))
    }
    async fn write_tuple(
        &self,
        _: &Subject,
        _: Relation,
        _: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _: &Subject,
        _: Relation,
        _: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _: &FgaObject,
        _: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _: &Subject,
        _: Relation,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _: &Subject,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

/// worker を「作っている途中」で止めておく仕掛け。
#[derive(Default)]
struct Hold {
    /// 残りの回数だけ、同時実行の上限として断る。
    busy: AtomicUsize,
    /// 届いた要求の数。
    received: AtomicUsize,
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

/// worker のモック。文が `slow` なら作る途中で合図を待つ。`boom` なら 500、`refuse` なら 422、`broken` なら pptx でない中身を返す。
async fn mock_fill(
    State(hold): State<Arc<Hold>>,
    Json(req): Json<serde_json::Value>,
) -> axum::response::Response {
    let engine = base64::engine::general_purpose::STANDARD;
    let text = req["texts"][0]["text"].as_str().unwrap_or_default();
    let output = req["output"].as_bool().unwrap();
    hold.received.fetch_add(1, SeqCst);
    if hold
        .busy
        .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        let body = serde_json::json!({ "detail": { "error": "busy", "detail": "上限です" } });
        let retry = [("retry-after", "1")];
        return (StatusCode::SERVICE_UNAVAILABLE, retry, Json(body)).into_response();
    }
    if text == "slow" && output {
        hold.started.notify_one();
        hold.resume.notified().await;
    }
    let made: &[u8] = match text {
        "boom" if output => return (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response(),
        "refuse" => {
            let body = serde_json::json!({ "detail": { "error": "macro", "detail": "マクロが入っています。" } });
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
        }
        "broken" => b"html",
        _ => b"PK made",
    };
    let pictures = req["pictures"].as_array().unwrap();
    Json(serde_json::json!({
        "problems": [],
        "notes": pictures.iter().map(|p| p["data_base64"].as_str().unwrap().len().to_string()).collect::<Vec<_>>(),
        "texts": req["texts"], "tables": req["tables"], "values": req["values"],
        "alts": pictures.iter().map(|_| "整えた説明").collect::<Vec<_>>(),
        "size_bytes": if text == "big" { 65 * 1024 * 1024 } else { made.len() },
        "data_base64": output.then(|| engine.encode(made)),
    }))
    .into_response()
}

/// 止められたか。2 つ目が立っている間は、確かめられない。
#[derive(Default)]
struct Flag(AtomicBool, AtomicBool);
#[async_trait]
impl StopSignal for Flag {
    async fn requested(&self) -> Option<bool> {
        (!self.1.load(SeqCst)).then(|| self.0.load(SeqCst))
    }
}

/// 起きるはずのことを待つ。起きなければ、いつまでも待たずに落とす。
async fn soon<F: std::future::Future>(what: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), what)
        .await
        .expect("20 秒以内に終わること")
}

struct Env {
    storage: Arc<StorageService>,
    authz: Arc<ObjectAuthz>,
    pptx: PptxComposer,
    hold: Arc<Hold>,
    stop: Flag,
    owner: AuthContext,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool: PgPool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let authz = Arc::new(ObjectAuthz::default());
    let storage = Arc::new(StorageService::new(
        pool,
        Arc::new(MemStore::default()),
        authz.clone(),
        Duration::from_secs(120),
        Duration::from_secs(900),
        64 * 1024 * 1024,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hold = Arc::new(Hold::default());
    let app = Router::new()
        .route("/pptx/template/fill", post(mock_fill))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(hold.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Some(Env {
        pptx: PptxComposer::new(
            reqwest::Client::new(),
            &format!("http://{addr}/"),
            storage.clone(),
        ),
        storage,
        authz,
        hold,
        stop: Flag::default(),
        owner: ctx_for("alice", &format!("t-{}", Uuid::new_v4())),
    })
}

impl Env {
    async fn put(&self, name: &str, bytes: &[u8]) -> Uuid {
        self.storage
            .write_file_internal(
                &self.owner,
                None,
                name,
                bytes,
                "application/octet-stream",
                None,
            )
            .await
            .expect("put")
            .id
    }
    async fn create(
        &self,
        who: &AuthContext,
        template_id: Uuid,
        checked: &PptxCheck,
        (data, parent_id): (Option<Uuid>, Option<Uuid>),
        operation: &str,
    ) -> Result<PptxCreated, PptxError> {
        let request = PptxCreate {
            template_id,
            content: &checked.content,
            expected: &checked.sources,
            data,
            parent_id,
            name: "案内.pptx",
            operation,
            stop: &self.stop,
        };
        self.pptx.create(who, request, None).await
    }
    async fn names(&self) -> Vec<String> {
        let page = self
            .storage
            .list_children(
                &self.owner,
                None,
                storage::ChildSort::default(),
                None,
                50,
                false,
                None,
            )
            .await
            .expect("list");
        page.items
            .into_iter()
            .map(|n| n.name)
            .filter(|n| n.starts_with("案内"))
            .collect()
    }
}

fn content(text: &str, picture: Option<Uuid>) -> PptxContent {
    PptxContent {
        page: 1,
        texts: vec![SlotText {
            slot: "lead".into(),
            text: text.into(),
        }],
        pictures: picture
            .map(|node_id| SlotPicture {
                slot: "picture".into(),
                node_id,
                alt: "長い説明".into(),
            })
            .into_iter()
            .collect(),
        ..PptxContent::default()
    }
}

#[tokio::test]
async fn makes_a_new_file_and_never_touches_the_template() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let picture = env.put("絵.png", b"png").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", Some(picture)), None)
        .await
        .unwrap();
    assert_eq!(checked.content.pictures[0].alt, "整えた説明");
    assert_eq!(checked.sources.template_name, "見本.pptx");
    assert!(env.names().await.is_empty(), "確かめるだけでは何も作らない");

    for expected in ["案内.pptx", "案内 (2).pptx"] {
        let made = env
            .create(&env.owner, template, &checked, (None, None), expected)
            .await
            .unwrap();
        assert_eq!((made.name.as_str(), made.version), (expected, 1));
        let (node, bytes) = env
            .storage
            .read_file_internal(&env.owner, made.id, None)
            .await
            .unwrap();
        assert_eq!(node.content_type.as_deref(), Some(PPTX_CONTENT_TYPE));
        assert_eq!(bytes, b"PK made");
    }
    let (node, bytes) = env
        .storage
        .read_file_internal(&env.owner, template, None)
        .await
        .unwrap();
    assert_eq!((node.version, bytes.as_slice()), (1, &b"PK template"[..]));
}

/// 見られない・無い・別テナントが、どれも同じ答えになる。
#[tokio::test]
async fn hidden_sources_are_the_same_as_missing_ones() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let picture = env.put("絵.png", b"png").await;
    let data = env.put("資料.csv", b"a,b").await;
    let bob = ctx_for("bob", env.owner.tenant_id());
    let ns = bob.ns();
    let stranger = ctx_for("alice", &format!("t-{}", Uuid::new_v4()));

    for hidden in [template, picture] {
        let object = ns.file(&hidden.to_string());
        env.authz.deny(&bob, &object);
        let result = env
            .pptx
            .check(&bob, template, &content("文", Some(picture)), None)
            .await;
        assert!(matches!(result, Err(PptxError::NotFound)), "{result:?}");
        env.authz.denied.lock().unwrap().clear();
    }
    env.authz.deny(&bob, &ns.file(&data.to_string()));
    for (who, id) in [
        (&bob, data),
        (&bob, Uuid::new_v4()),
        (&stranger, data),
        (&stranger, template),
    ] {
        let result = env.pptx.readable(who, id, None).await;
        assert!(matches!(result, Err(PptxError::NotFound)), "{result:?}");
    }
    for (t, p) in [(template, None), (Uuid::new_v4(), None)] {
        let result = env.pptx.check(&stranger, t, &content("文", p), None).await;
        assert!(matches!(result, Err(PptxError::NotFound)), "{result:?}");
    }
}

/// 保存先に作れない人は、承認の前にも、作るときにも断られる。
#[tokio::test]
async fn destination_needs_permission() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let folder = env
        .storage
        .create_folder(&env.owner, None, "保存先", None)
        .await
        .unwrap()
        .id;
    let bob = ctx_for("bob", env.owner.tenant_id());
    env.authz.deny(&bob, &bob.ns().folder(&folder.to_string()));
    let asked = env.pptx.authorize_parent(&bob, Some(folder), None).await;
    assert!(matches!(asked, Err(PptxError::NotFound)), "{asked:?}");
    let missing = env
        .pptx
        .authorize_parent(&bob, Some(Uuid::new_v4()), None)
        .await;
    assert!(matches!(missing, Err(PptxError::NotFound)), "{missing:?}");
    let checked = env
        .pptx
        .check(&bob, template, &content("文", None), None)
        .await
        .unwrap();
    let made = env
        .create(&bob, template, &checked, (None, Some(folder)), "bob")
        .await;
    assert!(matches!(made, Err(PptxError::NotFound)), "{made:?}");
    assert!(env.names().await.is_empty());
}

/// 確かめた後に見本が変わる・worker が失敗する・おかしな中身を返すとき、ファイルが残らない。
#[tokio::test]
async fn failures_leave_nothing_behind() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    for text in ["boom", "broken"] {
        let checked = env
            .pptx
            .check(&env.owner, template, &content(text, None), None)
            .await
            .unwrap();
        let made = env
            .create(&env.owner, template, &checked, (None, None), "op")
            .await;
        assert!(matches!(made, Err(PptxError::Worker(_))), "{made:?}");
    }
    let refused = env
        .pptx
        .check(&env.owner, template, &content("refuse", None), None)
        .await;
    assert!(matches!(&refused, Err(PptxError::Refused(m)) if m == "マクロが入っています。"));

    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", None), None)
        .await
        .unwrap();
    env.storage
        .update_file_content_internal(
            &env.owner,
            template,
            b"PK changed",
            "application/octet-stream",
            None,
        )
        .await
        .unwrap();
    let made = env
        .create(&env.owner, template, &checked, (None, None), "op")
        .await;
    assert!(
        matches!(&made, Err(PptxError::Refused(m)) if m.contains("変わりました")),
        "{made:?}"
    );

    let down = PptxComposer::new(
        reqwest::Client::new(),
        "http://127.0.0.1:1",
        env.storage.clone(),
    );
    let result = down
        .check(&env.owner, template, &content("文", None), None)
        .await;
    assert!(matches!(result, Err(PptxError::Worker(_))), "{result:?}");
    assert!(env.names().await.is_empty());
}

/// worker が作っている間に共有が外れたら、できたものを保存しない（見本・資料・絵のどれでも）。
#[tokio::test]
async fn access_lost_while_the_worker_runs_saves_nothing() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let picture = env.put("絵.png", b"png").await;
    let data = env.put("資料.csv", b"a,b").await;
    let bob = ctx_for("bob", env.owner.tenant_id());
    let checked = env
        .pptx
        .check(&bob, template, &content("slow", Some(picture)), None)
        .await
        .unwrap();
    for lost in [template, data, picture] {
        let (made, ()) = soon(async {
            tokio::join!(
                env.create(&bob, template, &checked, (Some(data), None), "op"),
                async {
                    env.hold.started.notified().await;
                    env.authz.deny(&bob, &bob.ns().file(&lost.to_string()));
                    env.hold.resume.notify_one();
                }
            )
        })
        .await;
        assert!(matches!(made, Err(PptxError::NotFound)), "{made:?}");
        assert!(env.names().await.is_empty());
        env.authz.denied.lock().unwrap().clear();
    }
    // 外れなければ、同じ操作のまま作れる（断った回は、やり直しの記録を残さない）。
    env.hold.resume.notify_one();
    env.create(&bob, template, &checked, (Some(data), None), "op")
        .await
        .unwrap();
    assert_eq!(env.names().await, ["案内.pptx"]);
}

/// 保存した後・会話の記録の前に落ちた回をやり直しても、2 つ目を作らず、前の結果を返す。
#[tokio::test]
async fn repeating_an_operation_returns_the_same_file() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", None), None)
        .await
        .unwrap();
    let create = |operation| env.create(&env.owner, template, &checked, (None, None), operation);
    let first = create("run-1").await.unwrap();
    let again = create("run-1").await.unwrap();
    assert_eq!((again.id, &again.name), (first.id, &first.name));
    assert_eq!(env.names().await, ["案内.pptx"]);
    assert_ne!(create("run-2").await.unwrap().id, first.id);
}

/// 承認の後に worker が混んでいても、待って同じ中身を送り直し、ファイルは 1 つだけできる。
#[tokio::test]
async fn busy_worker_is_waited_for() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", None), None)
        .await
        .unwrap();
    env.hold.busy.store(2, SeqCst);
    env.create(&env.owner, template, &checked, (None, None), "op")
        .await
        .unwrap();
    assert_eq!(env.hold.busy.load(SeqCst), 0);
    assert_eq!(env.names().await, ["案内.pptx"]);
}

/// 混んだままなら、決まった回数で送るのをやめて、混雑として伝える。混んだ後の時間切れも同じ。
#[tokio::test]
async fn endless_congestion_is_reported_as_busy() {
    let Some(mut env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("slow", None), None)
        .await
        .unwrap();
    env.hold.busy.store(100, SeqCst);
    env.hold.received.store(0, SeqCst);
    let made = env
        .create(&env.owner, template, &checked, (None, None), "op")
        .await;
    assert!(
        matches!(made, Err(PptxError::Worker(WORKER_BUSY))),
        "{made:?}"
    );
    assert_eq!(env.hold.received.load(SeqCst), 3);

    // 1 回混んだ後に枠を取れたが、処理が時間内に終わらない（混まなければ、ただの時間切れ）。
    env.pptx = env.pptx.with_limits(WorkerLimits {
        work: Duration::from_millis(300),
        ..WorkerLimits::default()
    });
    for (busy, kind) in [(1, WORKER_BUSY), (0, "timeout")] {
        env.hold.busy.store(busy, SeqCst);
        let made = env
            .create(&env.owner, template, &checked, (None, None), "op")
            .await;
        assert!(
            matches!(made, Err(PptxError::Worker(k)) if k == kind),
            "{made:?}"
        );
    }
    assert!(env.names().await.is_empty());
}

/// このサーバーの中の順番は、大きな中身を送る前に待つ。
#[tokio::test]
async fn the_turn_is_waited_for_before_sending() {
    let Some(mut env) = setup().await else { return };
    env.pptx = env.pptx.with_limits(WorkerLimits {
        wait: Duration::from_millis(300),
        ..WorkerLimits::default()
    });
    let template = env.put("見本.pptx", b"PK template").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("slow", None), None)
        .await
        .unwrap();
    env.hold.received.store(0, SeqCst);
    let create = |op| env.create(&env.owner, template, &checked, (None, None), op);
    let (a, b, c, d, late) = soon(async {
        tokio::join!(create("a"), create("b"), create("c"), create("d"), async {
            while env.hold.received.load(SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let late = create("late").await;
            env.hold.resume.notify_waiters();
            late
        })
    })
    .await;
    assert!(
        matches!(late, Err(PptxError::Worker(WORKER_BUSY))),
        "{late:?}"
    );
    assert!([a, b, c, d].iter().all(Result::is_ok));
    assert_eq!(env.hold.received.load(SeqCst), 4, "待っている分は送らない");
}

/// 止められたかを確かめられなければ、できていても保存しない。確かめられるようになれば作れる。
#[tokio::test]
async fn an_unknown_stop_saves_nothing() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", None), None)
        .await
        .unwrap();
    env.stop.1.store(true, SeqCst);
    let made = soon(env.create(&env.owner, template, &checked, (None, None), "op")).await;
    assert!(matches!(made, Err(PptxError::StopUnknown)), "{made:?}");
    assert!(env.names().await.is_empty());

    env.stop.1.store(false, SeqCst);
    soon(env.create(&env.owner, template, &checked, (None, None), "op"))
        .await
        .unwrap();
}

/// 混雑を待つ間・作っている間に生成を止めたら、その後に枠が空いてもファイルはできない。
#[tokio::test]
async fn stopping_while_waiting_leaves_no_file() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    for (text, busy) in [("文", 1), ("slow", 0)] {
        let checked = env
            .pptx
            .check(&env.owner, template, &content(text, None), None)
            .await
            .unwrap();
        env.hold.busy.store(busy, SeqCst);
        env.hold.received.store(0, SeqCst);
        env.stop.0.store(false, SeqCst);
        let (made, ()) = soon(async {
            tokio::join!(
                env.create(&env.owner, template, &checked, (None, None), "op"),
                async {
                    while env.hold.received.load(SeqCst) == 0 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    env.stop.0.store(true, SeqCst);
                }
            )
        })
        .await;
        assert!(matches!(made, Err(PptxError::Stopped)), "{made:?}");
        env.hold.resume.notify_waiters();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(env.hold.received.load(SeqCst), 1, "送り直さない");
        assert!(env.names().await.is_empty());
    }
}

/// 絵の合計が上限を超える分は、読まずに見本の絵のままにする（1 枚分はみ出して送らない）。
#[tokio::test]
async fn pictures_stay_within_the_total() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let size = 8 * 1024 * 1024;
    let mut content = content("文", None);
    for (i, slot) in ["a", "b", "c"].into_iter().enumerate() {
        let node_id = env.put(&format!("{slot}.png"), &vec![i as u8; size]).await;
        content.pictures.push(SlotPicture {
            slot: slot.into(),
            node_id,
            alt: String::new(),
        });
    }
    let checked = env
        .pptx
        .check(&env.owner, template, &content, None)
        .await
        .unwrap();
    let full = size.div_ceil(3) * 4;
    assert_eq!(
        checked.notes,
        [full.to_string(), full.to_string(), "0".into()]
    );
}

/// worker の上限に収まっても、この環境の保存の上限（64 MB）を超えるなら、承認の前の検査で分かる。
#[tokio::test]
async fn storage_limit_is_checked_before_approval() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    for (text, codes) in [("big", vec!["too_large"]), ("文", vec![])] {
        let checked = env
            .pptx
            .check(&env.owner, template, &content(text, None), None)
            .await
            .unwrap();
        let found: Vec<_> = checked.problems.iter().map(|p| p["code"].clone()).collect();
        assert_eq!(found, codes);
    }
}

/// 大きすぎる絵は空にして渡し、紙全体を失敗にしない。大きすぎる見本は断る。
#[tokio::test]
async fn oversized_files_are_handled() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let picture = env
        .put("大きい.png", &vec![1u8; 10 * 1024 * 1024 + 1])
        .await;
    let checked = env
        .pptx
        .check(&env.owner, template, &content("文", Some(picture)), None)
        .await
        .unwrap();
    assert_eq!(checked.notes, ["0"], "worker へは空の中身を渡す");
    let big = env
        .put("大きい見本.pptx", &vec![2u8; 20 * 1024 * 1024 + 1])
        .await;
    let refused = env
        .pptx
        .check(&env.owner, big, &content("文", None), None)
        .await;
    assert!(matches!(&refused, Err(PptxError::Refused(m)) if m.contains("大きすぎます")));
}
