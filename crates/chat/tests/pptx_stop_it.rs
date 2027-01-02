//! 見本から作る途中で、利用者が生成を止めたとき（`request_cancel`）の結合テスト。
//!
//! 停止の入口は DB に記録して返り、実行側の共有フラグへはハートビートの間隔で遅れて届く。その前に worker の
//! 枠が空いても、ファイルを作らないことを、フラグを立てずに確かめる。
//! `STORAGE_TEST_DATABASE_URL` と `STORAGE_TEST_S3_ENDPOINT` が要る（worker は HTTP のモック）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::pptx_tool::RunStop;
use chat::ChatStore;
use office::pptx::{PptxComposer, PptxContent, PptxCreate, PptxError};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{object_store::S3Config, ObjectStore, S3ObjectStore, StorageService};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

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

async fn storage(pool: PgPool, endpoint: String) -> Arc<StorageService> {
    let key = |name: &str| std::env::var(name).unwrap_or_else(|_| "minioadmin".into());
    let s3 = S3Config {
        internal_endpoint: endpoint.clone(),
        public_endpoint: endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key: key("STORAGE_TEST_S3_ACCESS_KEY"),
        secret_key: key("STORAGE_TEST_S3_SECRET_KEY"),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    };
    let objects: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&s3));
    objects.ensure_bucket().await.expect("バケット準備");
    let (get, put) = (Duration::from_mins(5), Duration::from_mins(15));
    let limit = 64 * 1024 * 1024;
    Arc::new(StorageService::new(
        pool,
        objects,
        Arc::new(AllowAll),
        get,
        put,
        limit,
    ))
}

/// 作る要求の最初の 1 回だけ混んでいると答え、次からは作る worker。
#[derive(Default)]
struct Worker {
    creating: AtomicUsize,
    refused: Notify,
}

impl Worker {
    async fn serve(self: Arc<Self>, listener: tokio::net::TcpListener) {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let creating = request.contains(r#""output":true"#);
            let busy = creating && self.creating.fetch_add(1, SeqCst) == 0;
            let (status, body) = if busy {
                let body = r#"{"detail":{"error":"busy","detail":"上限です"}}"#;
                (
                    "503 Service Unavailable\r\nretry-after: 2",
                    body.to_string(),
                )
            } else {
                // "UEsgbWFkZQ==" は "PK made"。
                let data = if creating {
                    r#""UEsgbWFkZQ==""#
                } else {
                    "null"
                };
                let body = format!(
                    r#"{{"problems":[],"notes":[],"texts":[],"tables":[],"values":[],"alts":[],"size_bytes":7,"data_base64":{data}}}"#
                );
                ("200 OK", body)
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            if busy {
                self.refused.notify_one();
            }
        }
    }
}

/// 要求を本文の終わりまで読む。
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut raw = Vec::new();
    loop {
        let text = String::from_utf8_lossy(&raw).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, v)| v.trim().parse().unwrap());
            if body.len() >= length {
                return text;
            }
        }
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert_ne!(n, 0, "本文の途中で切れた");
        raw.extend_from_slice(&chunk[..n]);
    }
}

#[tokio::test]
async fn a_stop_accepted_by_the_api_leaves_no_file_before_the_heartbeat() {
    let Some(pool) = setup().await else { return };
    let Ok(endpoint) = shiki_testenv::var("STORAGE_TEST_S3_ENDPOINT") else {
        eprintln!("STORAGE_TEST_S3_ENDPOINT 未設定のためスキップ");
        return;
    };
    let storage = storage(pool.clone(), endpoint).await;
    let store = ChatStore::connect(pool, Arc::new(AllowAll), None)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let worker = Arc::new(Worker::default());
    tokio::spawn(worker.clone().serve(listener));
    let pptx = PptxComposer::new(reqwest::Client::new(), &url, storage.clone());

    let c = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let template = storage
        .write_file_internal(
            &c,
            None,
            "見本.pptx",
            b"PK",
            "application/octet-stream",
            None,
        )
        .await
        .unwrap()
        .id;
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let run = store
        .post_message(&c, thread.id, "hi", &[], None, None, false, &[], None)
        .await
        .unwrap()
        .run_id;
    let content = PptxContent {
        page: 1,
        ..PptxContent::default()
    };
    let checked = pptx.check(&c, template, &content, None).await.unwrap();

    // ハートビートは無い: 共有フラグを立てるのは、DB の記録を見た RunStop だけ。
    let flag = Arc::new(AtomicBool::new(false));
    let stop = RunStop::new(store.clone(), run, flag.clone());
    let request = PptxCreate {
        template_id: template,
        content: &checked.content,
        expected: &checked.sources,
        data: None,
        parent_id: None,
        name: "案内.pptx",
        operation: "op",
        stop: &stop,
    };
    let (made, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(pptx.create(&c, request, None), async {
            worker.refused.notified().await;
            store
                .request_cancel(&c, thread.id, run, None)
                .await
                .unwrap();
        })
    })
    .await
    .expect("20 秒以内に終わること");
    assert!(matches!(made, Err(PptxError::Stopped)), "{made:?}");
    assert!(flag.load(SeqCst), "見つけた停止を run 全体へ伝える");
    assert_eq!(worker.creating.load(SeqCst), 1, "送り直さない");
    let page = storage
        .list_children(
            &c,
            None,
            storage::ChildSort::default(),
            None,
            50,
            false,
            None,
        )
        .await
        .unwrap();
    let names: Vec<_> = page.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["見本.pptx"]);
}

/// 停止の記録を読めないときは「止められていない」と答えない。共有フラグが立っていれば、読まずに答える。
#[tokio::test]
async fn an_unreadable_stop_record_is_not_taken_as_running() {
    use office::pptx::StopSignal as _;
    let Some(pool) = setup().await else { return };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let stop = RunStop::new(store, uuid::Uuid::new_v4(), flag.clone());
    assert_eq!(stop.requested().await, Some(false));
    pool.close().await;
    assert_eq!(stop.requested().await, None);
    flag.store(true, SeqCst);
    assert_eq!(stop.requested().await, Some(true));
}
