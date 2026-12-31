//! 見本の pptx から作る処理の結合テスト（実 Postgres が必要・worker は HTTP のモック）。
//!
//! 検証:
//! - 見本・資料・絵のどれか 1 つでも見られない人は作れず、無いものと同じ答えになる（別テナントも同じ）
//! - 保存先の権限が無い人は作れない
//! - 作るのは新しいファイルで、同名なら番号が付き、見本は変わらない
//! - 確かめた後に見本が変わったら作らない
//! - worker が落ちている・途中で失敗したとき、半端なファイルが残らない

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, ReadTupleKey,
    Relation, Subject,
};
use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use base64::Engine as _;
use office::pptx::{
    PptxComposer, PptxContent, PptxError, SlotPicture, SlotText, PPTX_CONTENT_TYPE,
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

/// worker のモック。文が `boom` なら 500、`refuse` なら 422、`broken` なら pptx でない中身を返す。
async fn mock_fill(Json(req): Json<serde_json::Value>) -> axum::response::Response {
    let engine = base64::engine::general_purpose::STANDARD;
    let text = req["texts"][0]["text"].as_str().unwrap_or_default();
    let output = req["output"].as_bool().unwrap();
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
        "data_base64": output.then(|| engine.encode(made)),
    }))
    .into_response()
}

struct Env {
    storage: Arc<StorageService>,
    authz: Arc<ObjectAuthz>,
    pptx: PptxComposer,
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
    let app = Router::new()
        .route("/pptx/template/fill", post(mock_fill))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Some(Env {
        pptx: PptxComposer::new(
            reqwest::Client::new(),
            &format!("http://{addr}/"),
            storage.clone(),
        ),
        storage,
        authz,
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
        let (node, _) = env
            .pptx
            .create(
                &env.owner,
                template,
                &checked.content,
                &checked.sources,
                None,
                "案内.pptx",
                None,
            )
            .await
            .unwrap();
        assert_eq!(node.name, expected);
        assert_eq!(node.content_type.as_deref(), Some(PPTX_CONTENT_TYPE));
        let (_, bytes) = env
            .storage
            .read_file_internal(&env.owner, node.id, None)
            .await
            .unwrap();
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
        .pptx
        .create(
            &bob,
            template,
            &checked.content,
            &checked.sources,
            Some(folder),
            "案内.pptx",
            None,
        )
        .await;
    assert!(matches!(made, Err(PptxError::NotFound)), "{made:?}");
    assert!(env.names().await.is_empty());
}

/// 確かめた後に見本が変わる・worker が失敗する・おかしな中身を返すとき、ファイルが残らない。
#[tokio::test]
async fn failures_leave_nothing_behind() {
    let Some(env) = setup().await else { return };
    let template = env.put("見本.pptx", b"PK template").await;
    let create = |content: PptxContent, sources| {
        let env = &env;
        async move {
            env.pptx
                .create(
                    &env.owner,
                    template,
                    &content,
                    &sources,
                    None,
                    "案内.pptx",
                    None,
                )
                .await
        }
    };
    for text in ["boom", "broken"] {
        let checked = env
            .pptx
            .check(&env.owner, template, &content(text, None), None)
            .await
            .unwrap();
        let made = create(checked.content, checked.sources).await;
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
    let made = create(checked.content, checked.sources).await;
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
