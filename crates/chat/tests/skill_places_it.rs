//! スキルが参考にするフォルダー（`knowledge_scope`）が、検索の**制限ではなく手がかり**であることの結合テスト。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）＋ rag の結合テストと同じフェイク（埋め込み・ベクタ・reranker）で、
//! スレッドのピン → ワーカー → `doc_search` / `doc_read` / `skill` ツールの実経路を走らせる。モデルは、発話に
//! 書いた台本どおりにツールを呼ぶ OpenAI 互換のモックで、受け取った要求（system・ツールの結果）を控える。
//!
//! - ピンしても検索・読み出しは制限されない。本人が見られない文書は、ID を渡しても出ない
//! - 会話の検索フォルダは制限のまま
//! - 案内は本人が見られるものだけ。ピンと途中の読み込みで同じ文。ミニアプリの束でも同じ
//! - classic 経路はスキルのフォルダで絞らず、案内も付けない

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

mod isolated_db;
#[path = "../../rag/tests/common/mod.rs"]
mod rag_common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, ReadTupleKey,
    Relation, Subject,
};
use chat::{ChatStore, ChatWorker, SkillPin, StreamEventKind, WorkerConfig};
use futures::stream::StreamExt;
use isolated_db::IsolatedDb;
use llm_gateway::{
    GatewayConfig, LlmGateway, ModelCatalog, ModelEntry, ProviderConfig, ProviderKind,
};
use rag::vector_store::{ChunkPoint, VectorStore};
use rag_common::{
    fake_vector, test_ctx, FakeEmbedder, FakeObjectStore, FakeReranker, FakeVectorStore,
};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// 発話の先頭に付ける台本の印。後ろは `[{"name": …, "args": …}]`。
const SCRIPT: &str = "SCRIPT:";
/// 台本の中で、生成をいったん止める印（台本の最後に置く）。
const WAIT: &str = "WAIT";
const QUERY: &str = "本文";
const DENIED: &str = "指定された文書にアクセスできません";
/// 絞った検索が 0 件のときの文（見られない場所・検索フォルダの外・本当に無い、を区別しない）。
const NO_RESULTS: &str = "指定した folder_ids / file_ids の中に、検索結果はありませんでした";

/// `denied` の object だけ拒む authz。可読集合は「見られるフォルダー」だけ。
struct Authz {
    readable: Mutex<Vec<String>>,
    denied: Mutex<HashSet<String>>,
}

#[async_trait]
impl AuthzClient for Authz {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(!self.denied.lock().unwrap().contains(o.as_str()))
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
        t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(match t {
            ObjectType::Folder => self.readable.lock().unwrap().clone(),
            _ => vec![],
        })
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

type Requests = Arc<Mutex<Vec<Value>>>;

/// 発話の台本どおりにツールを 1 つずつ呼び、尽きたら「終わり」と答えるモック。受け取った要求を控える。
///
/// 台本の [`WAIT`] では、`open` が立つまで 429 を返す（run が再試行の待ちに入り、続きから再開する）。
async fn scripted_provider(open: Arc<AtomicBool>) -> (String, Requests) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let requests: Requests = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (seen, open) = (Arc::clone(&seen), Arc::clone(&open));
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 65536];
                let body: Value = loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    if let Ok(v) = serde_json::from_slice(&raw[at + 4..]) {
                        break v;
                    }
                };
                let delta = next_delta(&body);
                if delta["wait"] == true && !open.load(Ordering::SeqCst) {
                    let resp = "HTTP/1.1 429 Too Many Requests\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    return;
                }
                seen.lock().unwrap().push(body);
                let sse = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({ "choices": [{ "index": 0, "delta": delta }] }),
                    json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason":
                        if delta.get("tool_calls").is_some() { "tool_calls" } else { "stop" } }],
                        "usage": { "prompt_tokens": 1, "completion_tokens": 1 } }),
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}/v1"), requests)
}

/// 要求の最後の発話の台本のうち、まだ結果が返っていない最初の呼び出し。
fn next_delta(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages.iter().rposition(|m| m["role"] == "user");
    let script = last_user
        .map(|i| content(&messages[i]))
        .and_then(|t| t.split_once(SCRIPT).map(|(_, s)| s.to_string()))
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default();
    let done = tool_results(body).len();
    match script.get(done).filter(|_| body["tools"].is_array()) {
        Some(call) if call["name"] == WAIT => json!({ "content": "終わり", "wait": true }),
        Some(call) => json!({ "tool_calls": [{ "index": 0, "id": format!("call_{done}"),
            "type": "function",
            "function": { "name": call["name"], "arguments": call["args"].to_string() } }] }),
        None => json!({ "content": "終わり" }),
    }
}

/// メッセージの本文（文字列か、text の部品の列）。
fn content(message: &Value) -> String {
    match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => String::new(),
    }
}

/// 最後の発話より後ろの、ツールの結果（呼んだ順）。
fn tool_results(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let from = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .unwrap_or(0);
    messages[from..]
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(content)
        .collect()
}

fn system(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .map(content)
        .collect()
}

/// 1 テスト分の環境。文書はすべて alice から見える 2 つ（中・外）と、見えない 1 つ。
struct World {
    pool: PgPool,
    ctx: AuthContext,
    authz: Arc<Authz>,
    store: ChatStore,
    artifacts: Arc<artifact::ArtifactStore>,
    vector: Arc<FakeVectorStore>,
    requests: Requests,
    open: Arc<AtomicBool>,
    inside: Uuid,
    outside: Uuid,
    hidden: Uuid,
    gone: Uuid,
    file_in: Uuid,
    file_out: Uuid,
    file_hidden: Uuid,
    _db: IsolatedDb,
}

impl World {
    async fn new(classic_rag: bool) -> Option<World> {
        let db = IsolatedDb::create("chat_skill_places").await?;
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(db.url())
            .await
            .expect("テスト用 DB へ接続できること");
        let ctx = test_ctx(&format!("t-{}", Uuid::new_v4().simple()), "alice");
        let authz = Arc::new(Authz {
            readable: Mutex::default(),
            denied: Mutex::default(),
        });
        let dyn_authz: Arc<dyn AuthzClient> = authz.clone();
        let store = ChatStore::connect(pool.clone(), dyn_authz.clone(), None)
            .await
            .unwrap();
        let artifacts = Arc::new(artifact::ArtifactStore::new(
            pool.clone(),
            dyn_authz.clone(),
        ));
        let vector = Arc::new(FakeVectorStore::default());
        let index = std::env::temp_dir().join(format!("skill-places-{}", Uuid::new_v4()));
        let search = Arc::new(rag::SearchService::new(
            pool.clone(),
            rag::RagConfig {
                enabled: true,
                ..rag::RagConfig::default()
            },
            Arc::new(FakeEmbedder),
            Arc::new(FakeReranker),
            vector.clone() as _,
            Arc::new(rag::TantivyFulltext::new(index)),
            dyn_authz.clone(),
            storage::audit::AuditRecorder::new(pool.clone()),
        ));
        let storage = Arc::new(storage::StorageService::new(
            pool.clone(),
            Arc::new(FakeObjectStore),
            dyn_authz,
            Duration::from_secs(60),
            Duration::from_secs(60),
            1024,
        ));
        let open = Arc::new(AtomicBool::new(false));
        let (base_url, requests) = scripted_provider(Arc::clone(&open)).await;
        let worker = ChatWorker::new(
            pool.clone(),
            store.clone(),
            chat::WorkerDeps {
                gateway: gateway(pool.clone(), base_url),
                search: Some(search),
                sandbox: None,
                artifacts: None,
                web_search: None,
                parser: None,
                storage: Some(storage),
                workflow_resolver: None,
                skill_artifacts: Some(artifacts.clone()),
                skill_catalog: Some(Arc::new(chat::OwnedSkillCatalog::new(artifacts.clone()))),
                workflow_store: None,
                workflow_catalog: None,
                collab: None,
                tabular: None,
                office: None,
                office_live: None,
                office_creator: None,
                office_engine: None,
            },
            WorkerConfig {
                system_prompt: "あなたはアシスタントです。".into(),
                model: Some("m".into()),
                lease_secs: 120,
                max_steps: 12,
                classic_rag,
                ..Default::default()
            },
        );
        worker.spawn(1);
        let mut w = World {
            pool,
            ctx,
            authz,
            store,
            artifacts,
            vector,
            requests,
            open,
            inside: Uuid::nil(),
            outside: Uuid::nil(),
            hidden: Uuid::nil(),
            gone: Uuid::nil(),
            file_in: Uuid::nil(),
            file_out: Uuid::nil(),
            file_hidden: Uuid::nil(),
            _db: db,
        };
        w.inside = w.folder("中のフォルダー").await;
        w.outside = w.folder("外のフォルダー").await;
        w.hidden = w.folder("見えないフォルダー").await;
        w.gone = w.folder("消えたフォルダー").await;
        w.file_in = w.file(w.inside, "中の文書").await;
        w.file_out = w.file(w.outside, "外の文書").await;
        w.file_hidden = w.file(w.hidden, "見えない文書").await;
        w.deny(ObjectType::Folder, w.hidden);
        w.deny(ObjectType::File, w.file_hidden);
        sqlx::query("UPDATE node SET deleted_at = now() WHERE id = $1")
            .bind(w.gone)
            .execute(&w.pool)
            .await
            .unwrap();
        // pre-filter には、見えないフォルダーの権限タグも入れておく（索引の側が緩くても post-filter が落とす）。
        let ns = w.ctx.ns();
        *w.authz.readable.lock().unwrap() = [w.inside, w.outside, w.hidden]
            .iter()
            .map(|f| ns.folder(&f.to_string()).as_str().to_string())
            .collect();
        Some(w)
    }

    fn deny(&self, kind: ObjectType, id: Uuid) {
        let (ns, id) = (self.ctx.ns(), id.to_string());
        let object = match kind {
            ObjectType::Folder => ns.folder(&id),
            ObjectType::Artifact => ns.artifact(&id),
            _ => ns.file(&id),
        };
        self.authz
            .denied
            .lock()
            .unwrap()
            .insert(object.as_str().to_string());
    }

    async fn folder(&self, name: &str) -> Uuid {
        let id: Uuid = sqlx::query_scalar(
            "insert into node (org, tenant_id, kind, name, created_by, updated_by) \
             values ($1, $2, 'folder', $3, 'owner', 'owner') returning id",
        )
        .bind(self.ctx.org())
        .bind(self.ctx.tenant_id())
        .bind(name)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.closure(id, None).await;
        id
    }

    /// `folder` の中に、検索で当たる文書を 1 つ作る（本文は `<name>の本文`）。
    async fn file(&self, folder: Uuid, name: &str) -> Uuid {
        let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
        let (org, tenant) = (self.ctx.org(), self.ctx.tenant_id());
        sqlx::query(
            "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
             values ($1, $2, $3, 10, 'text/plain', $3, 1)",
        )
        .bind(tenant)
        .bind(org)
        .bind(&sha)
        .execute(&self.pool)
        .await
        .unwrap();
        let id: Uuid = sqlx::query_scalar(
            "insert into node (org, tenant_id, kind, name, parent_id, blob_sha256, size_bytes, \
                               content_type, version, created_by, updated_by) \
             values ($1, $2, 'file', $3, $4, $5, 10, 'text/plain', 1, 'owner', 'owner') returning id",
        )
        .bind(org)
        .bind(tenant)
        .bind(name)
        .bind(folder)
        .bind(&sha)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.closure(id, Some(folder)).await;
        let chunk = Uuid::new_v4();
        let ns = self.ctx.ns();
        let tags = vec![
            ns.file(&id.to_string()).as_str().to_string(),
            ns.folder(&folder.to_string()).as_str().to_string(),
        ];
        sqlx::query(
            "insert into rag_chunk \
                 (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
                  content, char_count, authz_tags, embedding_model_version) \
             values ($1, $2, $3, $4, 1, null, 'leaf', 0, 1, '{}', $5, 10, $6, 'fake-model')",
        )
        .bind(chunk)
        .bind(tenant)
        .bind(org)
        .bind(id)
        .bind(format!("{name}の本文"))
        .bind(&tags)
        .execute(&self.pool)
        .await
        .unwrap();
        self.vector
            .upsert(
                &self.ctx,
                &[ChunkPoint {
                    chunk_id: chunk,
                    node_id: id,
                    version: 1,
                    vector: fake_vector(QUERY),
                    authz_tags: tags,
                }],
            )
            .await
            .unwrap();
        id
    }

    async fn closure(&self, id: Uuid, parent: Option<Uuid>) {
        sqlx::query(
            "insert into node_closure (org, tenant_id, ancestor, descendant, depth) \
             select $1, $2, ancestor, $3, depth + 1 from node_closure \
              where tenant_id = $2 and descendant = $4 \
             union all select $1, $2, $3, $3, 0",
        )
        .bind(self.ctx.org())
        .bind(self.ctx.tenant_id())
        .bind(id)
        .bind(parent)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn skill(&self, name: &str, folders: &[Uuid], files: &[Uuid]) -> SkillPin {
        let mut body = json!({ "description": "規程の質問に答える", "instructions": "規程に基づいて答える。" });
        if !folders.is_empty() || !files.is_empty() {
            body["knowledge_scope"] = json!({ "folders": folders, "files": files });
        }
        let skills = gui::SkillStore::new(self.artifacts.clone());
        let (id, _) = skills.create(&self.ctx, name, &body, None).await.unwrap();
        SkillPin {
            skill_id: id,
            skill_version: 1,
            command_args: None,
        }
    }

    async fn thread(&self, pins: &[SkillPin], mini_app: Option<(Uuid, i64)>) -> Uuid {
        let thread = self
            .store
            .create_thread(&self.ctx, "t", false, None, None)
            .await
            .unwrap();
        self.store
            .set_thread_pins(&self.ctx, thread.id, pins, mini_app, None)
            .await
            .unwrap();
        thread.id
    }

    /// 台本を発話し、終わるまで待って、モデルが受け取った最後の要求を返す。
    async fn say(&self, thread: Uuid, script: &Value) -> Value {
        self.requests.lock().unwrap().clear();
        let text = format!("{QUERY} {SCRIPT}{script}");
        let res = self
            .store
            .post_message(
                &self.ctx,
                thread,
                &text,
                &[],
                None,
                Some(false),
                false,
                &[],
                None,
            )
            .await
            .unwrap();
        self.finished(res.run_id).await;
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .rfind(|r| system(r).contains("あなたはアシスタントです。"))
            .cloned()
            .expect("モデルが呼ばれること")
    }

    /// run が終わるまで待つ。
    async fn finished(&self, run_id: Uuid) {
        let mut rx = self.store.event_stream(self.ctx.tenant_id(), run_id, 0);
        loop {
            let next = tokio::time::timeout(Duration::from_secs(60), rx.next())
                .await
                .expect("イベント待ちがタイムアウト");
            match next.expect("終わる前に途切れない").event {
                StreamEventKind::Done { .. } => break,
                StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
                _ => {}
            }
        }
    }

    /// `rag.search` の監査に残った、実際に検索した範囲（新しい順）。
    async fn audited_scopes(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT coalesce(metadata->'scope', 'null'::jsonb) FROM audit_log \
             WHERE tenant_id = $1 AND action = 'rag.search' ORDER BY id DESC",
        )
        .bind(self.ctx.tenant_id())
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

fn gateway(pool: PgPool, base_url: String) -> LlmGateway {
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Openai,
            base_url: Some(base_url),
            api_key: Some("k".into()),
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![ModelEntry {
                id: "m".into(),
                ..Default::default()
            }],
        },
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

fn search(args: Value) -> Value {
    let mut input = json!({ "query": QUERY });
    for (k, v) in args.as_object().unwrap() {
        input[k] = v.clone();
    }
    json!({ "name": "doc_search", "args": input })
}

fn read(file: Uuid) -> Value {
    json!({ "name": "doc_read", "args": { "file_id": file } })
}

/// 案内の節（見出しから封筒の閉じタグまで）。無ければ `None`。
fn places_section(text: &str) -> Option<String> {
    let from = text.find("## このスキルが参考にする場所")?;
    let len = text[from..].find("</document>").expect("封筒が閉じる") + "</document>".len();
    Some(text[from..from + len].to_string())
}

/// ピンしても範囲は制限されず、見られない文書は出ない。案内は見られるものだけで、途中の読み込みと同じ文になる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_places_are_a_hint_and_never_a_limit() {
    let Some(w) = World::new(false).await else {
        return;
    };
    // 21 件を超える指定でも、案内した ID をそのまま渡して検索できる。
    let mut visible = vec![w.inside];
    for i in 0..30 {
        visible.push(w.folder(&format!("参考 {i}")).await);
    }
    let folders = [visible.clone(), vec![w.hidden, w.gone]].concat();
    let pin = w
        .skill("kitei", &folders, &[w.file_in, w.file_hidden])
        .await;
    let thread = w.thread(&[pin], None).await;
    let last = w
        .say(
            thread,
            &json!([
                search(json!({})),
                read(w.file_out),
                search(json!({ "folder_ids": visible })),
                search(json!({ "folder_ids": [w.hidden], "file_ids": [w.file_hidden] })),
                read(w.file_hidden),
                { "name": "skill", "args": { "name": "kitei" } },
            ]),
        )
        .await;
    let got = tool_results(&last);
    assert_eq!(got.len(), 6, "{got:#?}");

    assert!(got[0].contains("中の文書の本文") && got[0].contains("外の文書の本文"));
    assert!(got[1].contains("外の文書の本文"), "外も読める: {}", got[1]);
    assert!(got[2].contains("中の文書の本文"), "{}", got[2]);
    assert!(!got[2].contains("外の文書"), "渡せば絞られる: {}", got[2]);
    assert!(got[3].starts_with(NO_RESULTS), "{}", got[3]);
    assert!(got[4].contains(DENIED), "{}", got[4]);
    assert!(!got.concat().contains("見えない文書"));

    // 監査には、AI が渡した絞り込み（実際に検索した範囲）が残る。省いた検索には範囲が無い。
    let scopes = w.audited_scopes().await;
    assert_eq!(scopes.len(), 3);
    assert_eq!(scopes[0]["files"], json!([w.file_hidden]));
    assert_eq!(scopes[1]["folders"], json!(visible));
    assert_eq!(scopes[2], Value::Null);

    // 画面へのイベントと保存したメッセージ（共有の相手・分岐・次の発話が読む）には、案内の ID も節も残らない。
    let saved: String = sqlx::query_scalar(
        "SELECT string_agg(content::text, '') FROM message WHERE thread_id = $1 AND role = 'assistant'",
    )
    .bind(thread)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    let streamed: String = sqlx::query_scalar(
        "SELECT string_agg(e.payload::text, '') FROM generation_event e \
         JOIN generation_run r ON r.run_id = e.run_id \
         WHERE r.thread_id = $1 AND e.type IN ('tool_call', 'tool_result')",
    )
    .bind(thread)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    for text in [&saved, &streamed] {
        assert!(text.contains("doc_search") && text.contains("規程に基づいて答える。"));
        assert!(
            !text.contains("参考にする場所\\n") && !text.contains("中のフォルダー"),
            "{text}"
        );
        assert!(!text.contains(&visible[5].to_string()) && !text.contains(&w.hidden.to_string()));
    }

    // 案内: 見られるものだけ。見られない・消えたものは ID も名前も出ない。
    let sys = system(&last);
    let hint = places_section(&sys).expect("ピンの system に案内がある");
    for id in visible.iter().chain([&w.file_in]) {
        assert!(hint.contains(&id.to_string()), "{hint}");
    }
    assert!(hint.contains("中のフォルダー") && hint.contains("中の文書"));
    for absent in [
        w.hidden.to_string(),
        w.gone.to_string(),
        w.file_hidden.to_string(),
        "見えない".into(),
        "消えた".into(),
    ] {
        assert!(!sys.contains(&absent), "{absent} は出さない: {sys}");
        assert!(!got[5].contains(&absent), "{absent}: {}", got[5]);
    }
    assert_eq!(
        places_section(&got[5]),
        Some(hint),
        "途中の読み込みも同じ文"
    );
}

/// 会話の検索フォルダは制限のまま。スキルの案内にある場所でも、その外は検索も読み出しもできない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_folder_still_limits_a_conversation_with_places() {
    let Some(w) = World::new(false).await else {
        return;
    };
    let pin = w.skill("kitei", &[w.inside], &[]).await;
    let thread = w.thread(&[pin], None).await;
    w.store
        .set_thread_search_folder(thread, w.ctx.tenant_id(), w.outside, "外のフォルダー")
        .await
        .unwrap();
    let last = w
        .say(
            thread,
            &json!([
                search(json!({})),
                search(json!({ "folder_ids": [w.inside] })),
                read(w.file_in),
                read(w.file_out),
            ]),
        )
        .await;
    let got = tool_results(&last);
    assert!(got[0].contains("外の文書の本文") && !got[0].contains("中の文書"));
    assert!(got[1].starts_with(NO_RESULTS), "{}", got[1]);
    assert!(got[2].contains("検索フォルダの外"), "{}", got[2]);
    assert!(got[3].contains("外の文書の本文"), "{}", got[3]);
}

/// ミニアプリに束ねたスキル（本人は個別に見られない）でも手がかりのままで、名前は束ではなく本人の権限で引く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bundled_skill_places_use_the_speakers_own_permission() {
    let Some(w) = World::new(false).await else {
        return;
    };
    let pin = w.skill("bundled", &[w.inside, w.hidden], &[]).await;
    let app = json!({
        "description": "規程の相談",
        "screen": "規程を調べます。",
        "skill": { "artifact_id": pin.skill_id, "version": 1 },
    });
    let app = gui::MiniAppStore::new(w.artifacts.clone(), w.pool.clone())
        .create(&w.ctx, "kitei-app", &app, gui::SaveMode::Draft, None)
        .await
        .expect("アプリを作れること");
    w.deny(ObjectType::Artifact, pin.skill_id);
    let thread = w.thread(&[pin], Some((app.id, 1))).await;
    let last = w
        .say(thread, &json!([search(json!({})), read(w.file_out)]))
        .await;
    let got = tool_results(&last);
    assert!(got[0].contains("外の文書の本文"), "{}", got[0]);
    assert!(got[1].contains("外の文書の本文"), "{}", got[1]);
    let sys = system(&last);
    let hint = places_section(&sys).expect("案内がある");
    assert!(hint.contains(&w.inside.to_string()));
    assert!(!sys.contains(&w.hidden.to_string()) && !sys.contains("見えないフォルダー"));
}

/// 途中で読み込んだスキルの案内は、共有が外れた後の発話に残らない（前の発話の作業記録にも入らない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn places_seen_in_an_earlier_turn_are_gone_after_revocation() {
    let Some(w) = World::new(false).await else {
        return;
    };
    w.skill("kitei", &[w.inside], &[]).await;
    let thread = w.thread(&[], None).await;
    let load = json!({ "name": "skill", "args": { "name": "kitei" } });
    let script = json!([load, search(json!({ "folder_ids": [w.inside] }))]);
    let first = w.say(thread, &script).await;
    let got = tool_results(&first);
    assert!(got[0].contains("中のフォルダー") && got[0].contains(&w.inside.to_string()));

    w.deny(ObjectType::Folder, w.inside);
    w.deny(ObjectType::File, w.file_in);
    // 参考にした文書の検索結果（folder_id を含む）は別の経路なので、スキルを読み直した結果だけを見る。
    let second = w.say(thread, &json!([load])).await;
    let results = tool_results(&second);
    assert!(
        results[0].contains("規程に基づいて答える。"),
        "{}",
        results[0]
    );
    assert!(!results[0].contains("参考にする場所"), "{}", results[0]);
    let log: String = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(content)
        .filter(|t| t.contains("<work_log>"))
        .collect();
    assert!(
        log.contains("- skill") && log.contains("- doc_search"),
        "{log}"
    );
    assert!(
        !log.contains("中のフォルダー") && !log.contains("## このスキルが"),
        "{log}"
    );
    let call = log.lines().find(|l| l.starts_with("- doc_search")).unwrap();
    let args = call.split(" → ").next().unwrap();
    assert!(!args.contains(&w.inside.to_string()), "{args}");
    assert!(
        args.contains("実際の範囲と違う"),
        "絞っていたことは残る: {args}"
    );
}

/// 途中で止まった run の再開でも、保存した文脈の案内を今の権限で引き直す。止まっている間に共有が外れた場所は、
/// 名前も ID もモデルに渡らない（前に自分で渡した引数からも消える）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_run_drops_places_revoked_while_it_waited() {
    let Some(w) = World::new(false).await else {
        return;
    };
    // 途中で読むスキルは A・B を、ピンするスキルは C を参考にする。A と C の共有が、待っている間に外れる。
    let a = w.folder("参考 A").await;
    let b = w.folder("参考 B").await;
    let c = w.folder("参考 C").await;
    w.skill("loaded", &[a, b], &[]).await;
    let pin = w.skill("pinned", &[c], &[]).await;
    let thread = w.thread(&[pin], None).await;
    let script = json!([
        { "name": "skill", "args": { "name": "loaded" } },
        search(json!({ "folder_ids": [a, b, c] })),
        { "name": WAIT },
    ]);
    let text = format!("{QUERY} {SCRIPT}{script}");
    let res = w
        .store
        .post_message(
            &w.ctx,
            thread,
            &text,
            &[],
            None,
            Some(true),
            true,
            &[],
            None,
        )
        .await
        .unwrap();
    // 生成が断られて、再試行の待ち（30 秒）に戻るまで待つ。処理中の可視期限（120 秒）とは長さで見分ける。
    let waiting = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM job_queue WHERE payload->>'run_id' = $1 \
             AND visible_at - now() BETWEEN interval '20 seconds' AND interval '45 seconds')",
        )
        .bind(res.run_id.to_string())
        .fetch_one(&w.pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), waiting)
        .await
        .expect("再試行の待ちに戻る");
    let saved: Value =
        sqlx::query_scalar("SELECT checkpoint FROM generation_run WHERE run_id = $1")
            .bind(res.run_id)
            .fetch_one(&w.pool)
            .await
            .unwrap();
    assert!(
        saved.to_string().contains("参考 A"),
        "保存した文脈には案内がある"
    );

    // 長い run では、古いやり取りが要約に置き換わり、ID と名前が要約の文へ写る。
    let summary = json!({
        "type": "text",
        "text": format!("{}\n要約: 参考 A（{a}）と 参考 B（{b}）", llm_gateway::SUMMARY_MARK),
    });
    sqlx::query(
        "UPDATE generation_run SET checkpoint = jsonb_insert(checkpoint, \
         '{checkpoint,messages,0,content,-1}', $2, true) WHERE run_id = $1",
    )
    .bind(res.run_id)
    .bind(summary)
    .execute(&w.pool)
    .await
    .unwrap();

    w.deny(ObjectType::Folder, a);
    w.deny(ObjectType::Folder, c);
    w.requests.lock().unwrap().clear();
    w.open.store(true, Ordering::SeqCst);
    sqlx::query(
        "UPDATE generation_run SET lease_until = now() - interval '1 second' WHERE run_id = $1",
    )
    .bind(res.run_id)
    .execute(&w.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE job_queue SET visible_at = now() WHERE payload->>'run_id' = $1")
        .bind(res.run_id.to_string())
        .execute(&w.pool)
        .await
        .unwrap();
    w.finished(res.run_id).await;

    let requests = w.requests.lock().unwrap();
    let request = requests
        .iter()
        .rfind(|r| system(r).contains("あなたはアシスタントです。"))
        .expect("再開した要求");
    let got = tool_results(request);
    assert_eq!(got.len(), 2, "済んだ呼び出しはやり直さない: {got:#?}");
    // 台本（利用者の発話）には ID が書いてあるので、それ以外を見る。
    let messages = request["messages"].as_array().unwrap().iter();
    let whole: String = messages
        .filter(|m| m["role"] != "user")
        .map(Value::to_string)
        .collect();
    for gone in [
        a.to_string(),
        c.to_string(),
        "参考 A".into(),
        "参考 C".into(),
    ] {
        assert!(!whole.contains(&gone), "{gone} は渡さない");
    }
    assert!(got[0].contains(&b.to_string()) && got[0].contains("参考 B"));
    let sent = request["messages"].to_string();
    let summary = sent.split("要約: ").nth(1).expect("要約も渡る");
    let summary = summary.split('"').next().unwrap();
    assert!(
        !summary.contains("参考 A") && !summary.contains(&a.to_string()),
        "{summary}"
    );
    assert!(
        summary.contains("参考 B") && summary.contains(&b.to_string()),
        "{summary}"
    );
}

/// スキルごとに、自分のフォルダーだけが並ぶ。指定の無いスキルには案内が付かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_skill_lists_its_own_places() {
    let Some(w) = World::new(false).await else {
        return;
    };
    let pins = [
        w.skill("first", &[w.inside], &[]).await,
        w.skill("plain", &[], &[]).await,
        w.skill("second", &[w.outside], &[]).await,
    ];
    let thread = w.thread(&pins, None).await;
    let sys = system(&w.say(thread, &json!([])).await);
    let part = |name: &str| {
        let from = sys.find(&format!("# Skill: {name}\n")).expect("節がある") + 2;
        let rest = &sys[from..];
        rest[..rest.find("\n# Skill: ").unwrap_or(rest.len())].to_string()
    };
    let (inside, outside) = (w.inside.to_string(), w.outside.to_string());
    let (first, plain, second) = (part("first"), part("plain"), part("second"));
    assert!(
        first.contains(&inside) && !first.contains(&outside),
        "{first}"
    );
    assert!(
        second.contains(&outside) && !second.contains(&inside),
        "{second}"
    );
    assert_eq!(places_section(&plain), None, "{plain}");
}

/// classic 経路: スキルのフォルダーでは絞らず、案内も付けない。会話の検索フォルダでは絞る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn classic_searches_everything_readable_unless_a_search_folder_is_chosen() {
    let Some(w) = World::new(true).await else {
        return;
    };
    let pin = w.skill("kitei", &[w.inside], &[]).await;
    let thread = w.thread(std::slice::from_ref(&pin), None).await;
    let sys = system(&w.say(thread, &json!([])).await);
    assert!(
        sys.contains("中の文書の本文") && sys.contains("外の文書の本文"),
        "{sys}"
    );
    assert!(!sys.contains("見えない文書"));
    assert_eq!(places_section(&sys), None, "{sys}");

    let thread = w.thread(&[pin], None).await;
    w.store
        .set_thread_search_folder(thread, w.ctx.tenant_id(), w.outside, "外のフォルダー")
        .await
        .unwrap();
    let sys = system(&w.say(thread, &json!([])).await);
    assert!(
        sys.contains("外の文書の本文") && !sys.contains("中の文書の本文"),
        "{sys}"
    );
}
