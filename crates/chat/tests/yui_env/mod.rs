//! 回答の本文の ```ui（Yui）のボタンの結合テストの共通部品（`yui_actions_it`・`yui_bind_it`）。
#![allow(dead_code, unreachable_pub)]
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::{
    ChatStore, ChatWorker, ContentBlock, Message, StreamEventKind, WorkerConfig, YuiActionRequest,
};
use futures::stream::StreamExt;
use llm_gateway::{
    GatewayConfig, LlmGateway, ModelCatalog, ModelEntry, ProviderConfig, ProviderKind,
};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;
use workflow_engine::{DelegationStore, RunStore, WorkflowRunLauncher, WorkflowStore};

/// 認可: bob はどのオブジェクトの editor でもない（閲覧者）。dave は何も見えない。それ以外は全て許す。
pub struct Policy;

#[async_trait]
impl AuthzClient for Policy {
    async fn check(
        &self,
        s: &Subject,
        r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        let who = format!("{s:?}");
        if who.contains("dave") {
            return Ok(false);
        }
        Ok(!(r == Relation::Editor && who.contains("bob")))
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

pub async fn setup() -> Option<PgPool> {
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

pub fn ctx(tenant: &str, uid: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: uid.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

pub fn stub_gateway(pool: PgPool) -> LlmGateway {
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Stub,
            base_url: None,
            api_key: None,
            user_agent: None,
            session_header: None,
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![ModelEntry {
                id: "m".into(),
                real_id: None,
                prompt_price_micros_per_mtok: 0,
                completion_price_micros_per_mtok: 0,
                context_window_tokens: None,
                ..Default::default()
            }],
        },
        langfuse: None,
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

/// api の LauncherWorkflowStarter と同じ結線（private のため同型を組む）。
pub struct TestStarter(WorkflowRunLauncher);

#[async_trait]
impl gui::WorkflowStarter for TestStarter {
    async fn start_pinned(
        &self,
        ctx: &AuthContext,
        workflow_id: Uuid,
        version: i64,
        input: &Value,
    ) -> Result<Option<Uuid>, gui::ActionError> {
        self.0
            .start_interactive_version(ctx, workflow_id, version, input)
            .await
            .map_err(gui::from_launcher_error)
    }

    async fn start_pinned_via_bundle(
        &self,
        _ctx: &AuthContext,
        _bundle_id: Uuid,
        _workflow_id: Uuid,
        _version: i64,
        _input: &Value,
    ) -> Result<Option<Uuid>, gui::ActionError> {
        Err(gui::ActionError::Forbidden)
    }
}

/// ワーカーを同時に走らせない（生成の待ち行列は DB 単位で 1 本）。
pub static WORKER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct Env {
    pub pool: PgPool,
    pub store: ChatStore,
    pub workflows: WorkflowStore,
    pub dispatcher: gui::ActionDispatcher,
    pub _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub async fn env(pool: PgPool) -> Env {
    let guard = WORKER_LOCK.lock().await;
    let authz: Arc<dyn AuthzClient> = Arc::new(Policy);
    let store = ChatStore::connect(pool.clone(), Arc::clone(&authz), None)
        .await
        .unwrap();
    let artifacts = Arc::new(artifact::ArtifactStore::new(
        pool.clone(),
        Arc::clone(&authz),
    ));
    let resolver = Arc::new(gui::WorkflowResolver::new(Arc::clone(&artifacts)));
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        chat::WorkerDeps {
            gateway: stub_gateway(pool.clone()),
            search: None,
            sandbox: None,
            artifacts: None,
            web_search: None,
            parser: None,
            storage: None,
            workflow_resolver: Some(resolver),
            skill_artifacts: None,
            skill_catalog: None,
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
            max_steps: 4,
            ..Default::default()
        },
    );
    worker.spawn(1);
    let workflows = WorkflowStore::new(Arc::clone(&artifacts));
    let runs = RunStore::new(pool.clone(), workflow_engine::DEFAULT_LEASE_SECS);
    let launcher = WorkflowRunLauncher::new(
        DelegationStore::new(pool.clone(), Arc::clone(&authz)),
        workflows.clone(),
        runs,
    );
    let mut dispatcher =
        gui::ActionDispatcher::new(storage::audit::AuditRecorder::new(pool.clone()));
    dispatcher.register_handler(Arc::new(chat::ChatSubmitHandler::new(store.clone())));
    dispatcher.set_ledger(Arc::new(chat::ChatActionLedger::new(store.clone())));
    dispatcher.set_workflow_starter(Arc::new(TestStarter(launcher)));
    Env {
        pool,
        store,
        workflows,
        dispatcher,
        _guard: guard,
    }
}

/// 入力の契約つきのワークフロー（実行はしない・run が作られるかだけを見る）。
pub fn expense_ir(name: &str) -> Value {
    json!({
        "ir_version": 1,
        "name": name,
        "declared_scopes": [],
        "nodes": [{
            "id": "compute",
            "type": "script.run",
            "params": {
                "source": { "inline": "function main(i){ return { ok: true }; }" },
                "input": { "$from": "input" }
            }
        }],
        "edges": [],
        "triggers": [{ "kind": "interactive" }],
        "input_schema": {
            "type": "object",
            "required": ["amount", "category"],
            "additionalProperties": false,
            "properties": {
                "amount": { "type": "integer", "minimum": 1, "maximum": 100000 },
                "category": { "type": "string", "enum": ["交通費", "交際費"] }
            }
        }
    })
}

/// 発話 → done まで待ち、回答のメッセージを返す。
pub async fn answer(store: &ChatStore, c: &AuthContext, thread_id: Uuid, text: &str) -> Message {
    let res = store
        .post_message(c, thread_id, text, &[], None, Some(false), false, &[], None)
        .await
        .unwrap();
    wait_done(store, c, res.run_id).await;
    message(store, c, thread_id, res.assistant_message_id).await
}

/// run が終わるまで待つ。
pub async fn wait_done(store: &ChatStore, c: &AuthContext, run_id: Uuid) {
    let mut rx = store.event_stream(c.tenant_id(), run_id, 0);
    for _ in 0..2000 {
        let next = tokio::time::timeout(Duration::from_secs(180), rx.next())
            .await
            .expect("イベント待ちがタイムアウト");
        let Some(ev) = next else { break };
        if let StreamEventKind::Error { message } = &ev.event {
            panic!("生成失敗: {message}");
        }
        if matches!(ev.event, StreamEventKind::Done { .. }) {
            break;
        }
    }
}

pub async fn message(store: &ChatStore, c: &AuthContext, thread_id: Uuid, id: Uuid) -> Message {
    store
        .get_messages(c, thread_id, None)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == id)
        .expect("メッセージ")
}

/// 本文の最初の図のブロックの識別子（`{hash}:a1` の hash）。
pub fn block_hash(m: &Message) -> String {
    let text = m
        .content
        .iter()
        .find_map(|b| match b {
            ContentBlock::Text { text } if text.contains("```ui") => Some(text.clone()),
            _ => None,
        })
        .expect("図のある本文");
    let start = text.find("```ui\n").unwrap() + 6;
    let end = start + text[start..].find("\n```").unwrap();
    yui::block_hash(&text[start..end])
}

pub fn req(action_id: &str, values: Value, key: Option<&str>) -> YuiActionRequest {
    YuiActionRequest {
        action_id: action_id.into(),
        values: values.as_object().cloned().unwrap_or_default(),
        idempotency_key: key.map(str::to_string),
    }
}

pub async fn run_count(pool: &PgPool, tenant: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM workflow_run WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap()
}
