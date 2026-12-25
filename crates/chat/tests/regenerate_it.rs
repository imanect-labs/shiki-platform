//! 同じ文脈で生成をやり直す（`chat::regenerate`・#52 の 3/3）の結合テスト。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）＋台本つき authz ＋ stub gateway。
//! - 本人の回答を、指定したモデルで、当時の控えと同じ順の文脈で生成し直せる。
//! - 読めなくなった（OpenFGA で外れた）・消えた（削除）チャンクは使われず、件数と「再現不可」が
//!   出る。畳まれていたチャンクは入れない。
//! - 結果はスレッドに保存されない。
//! - 他人（同テナントの別人・管理者の代わり）・他テナントの会話は NotFound（API で 404）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::regenerate::{RegenerateRequest, Regenerator};
use chat::store::SnapshotEntry;
use chat::{ChatError, ChatStore, ContentBlock};
use llm_gateway::{
    GatewayConfig, LlmGateway, ModelCatalog, ModelEntry, ProviderConfig, ProviderKind,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// 台本つき authz: `denied` に載った object の check は false、それ以外は true。
/// 可読集合（list_objects）は `readable_folder` だけ。
struct ScriptedAuthz {
    readable_folder: String,
    denied: HashSet<String>,
}

#[async_trait]
impl AuthzClient for ScriptedAuthz {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(!self.denied.contains(o.as_str()))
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
            ObjectType::Folder => vec![self.readable_folder.clone()],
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

fn user(tenant: &str, id: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: id.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

/// 既定モデル `m` と、比べる別モデル `m2` を持つ stub gateway。
fn stub_gateway(pool: PgPool) -> LlmGateway {
    let entry = |id: &str| ModelEntry {
        id: id.into(),
        real_id: None,
        prompt_price_micros_per_mtok: 0,
        completion_price_micros_per_mtok: 0,
        context_window_tokens: None,
        ..Default::default()
    };
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Stub,
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![entry("m"), entry("m2")],
        },
        langfuse: None,
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

/// 読み直しだけに使う SearchService（埋め込み・ベクタ・rerank は呼ばれない）。
fn search(pool: &PgPool, authz: Arc<dyn AuthzClient>) -> rag::SearchService {
    let http = reqwest::Client::new();
    let dir = std::env::temp_dir().join(format!("regen-it-{}", Uuid::new_v4()));
    rag::SearchService::new(
        pool.clone(),
        rag::RagConfig::default(),
        Arc::new(rag::HttpEmbeddingProvider::new(
            http.clone(),
            "http://127.0.0.1:9",
            "fake-model",
        )),
        Arc::new(rag::HttpReranker::new(http.clone(), "http://127.0.0.1:9")),
        Arc::new(rag::QdrantVectorStore::new(
            http,
            "http://127.0.0.1:9",
            "fake-model",
        )),
        Arc::new(rag::TantivyFulltext::new(dir)),
        authz,
        storage::audit::AuditRecorder::new(pool.clone()),
    )
}

/// file node を作る。
async fn make_file(pool: &PgPool, ctx: &AuthContext, name: &str) -> Uuid {
    let sha = format!("{:0>64}", Uuid::new_v4().simple().to_string());
    sqlx::query(
        "insert into blob (tenant_id, org, sha256, size_bytes, content_type, object_key, refcount) \
         values ($1, $2, $3, 10, 'text/plain', $4, 1)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&sha)
    .bind(format!("{}/{}/{}", ctx.tenant_id(), ctx.org(), sha))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "insert into node (org, tenant_id, kind, name, blob_sha256, size_bytes, content_type, \
                           version, created_by, updated_by) \
         values ($1, $2, 'file', $3, $4, 10, 'text/plain', 1, $5, $5) returning id",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(name)
    .bind(&sha)
    .bind(&ctx.principal().id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// rag_chunk を 1 行積み、その ID を返す。
async fn chunk(pool: &PgPool, ctx: &AuthContext, node: Uuid, tag: &str, content: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "insert into rag_chunk \
             (id, tenant_id, org, node_id, version, parent_id, kind, ordinal, page, heading_path, \
              content, char_count, authz_tags, embedding_model_version) \
         values ($1, $2, $3, $4, 1, null, 'leaf', \
                 (select count(*) from rag_chunk where node_id = $4), null, '{}', $5, 1, $6, \
                 'fake-model')",
    )
    .bind(id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(node)
    .bind(content)
    .bind(vec![tag.to_string()])
    .execute(pool)
    .await
    .unwrap();
    id
}

fn entry(chunk: Uuid, file: Uuid, position: u32, folded: bool) -> SnapshotEntry {
    SnapshotEntry {
        chunk_id: chunk.to_string(),
        file_id: file.to_string(),
        version: Some(1),
        position,
        search_round: 1,
        folded,
    }
}

async fn message_count(pool: &PgPool, thread: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM message WHERE thread_id = $1")
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[allow(clippy::too_many_lines)] // 控えの作成から再生・他人の拒否までを一つのシナリオで確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_regenerates_with_the_same_context_and_others_get_not_found() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = user(&tenant, "alice");
    let tag = alice
        .ns()
        .folder(&Uuid::new_v4().to_string())
        .as_str()
        .to_string();

    // 文書: 読める 1 ファイル（2 チャンク）・権限が外れたファイル・削除したファイル・畳まれたもの。
    let kept = make_file(&pool, &alice, "規程.pdf").await;
    let revoked = make_file(&pool, &alice, "外された.pdf").await;
    let deleted = make_file(&pool, &alice, "削除済み.pdf").await;
    let first = chunk(&pool, &alice, kept, &tag, "本文その一").await;
    let second = chunk(&pool, &alice, kept, &tag, "本文その二").await;
    let folded = chunk(&pool, &alice, kept, &tag, "畳まれた本文").await;
    let by_fga = chunk(&pool, &alice, revoked, &tag, "外された本文").await;
    let by_delete = chunk(&pool, &alice, deleted, &tag, "消えた本文").await;

    let denied: HashSet<String> = [alice.ns().file(&revoked.to_string()).as_str().to_string()]
        .into_iter()
        .collect();
    let authz: Arc<dyn AuthzClient> = Arc::new(ScriptedAuthz {
        readable_folder: tag.clone(),
        denied,
    });
    let store = ChatStore::connect(pool.clone(), Arc::clone(&authz), None)
        .await
        .unwrap();

    // 回答を確定させ、控えを残す（当時の文脈の順: 二 → 外された → 一 → 消えた → 畳まれた）。
    let thread = store
        .create_thread(&alice, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &alice,
            thread.id,
            "echosystem: 規程を教えて",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    let run = store
        .claim_run(res.run_id, "it-worker", 60)
        .await
        .unwrap()
        .expect("run を claim できる");
    let entries = vec![
        entry(second, kept, 1, false),
        entry(by_fga, revoked, 2, false),
        entry(first, kept, 3, false),
        entry(by_delete, deleted, 4, false),
        entry(folded, kept, 5, true),
    ];
    assert!(store
        .finalize_run_with_ui(
            run.run_id,
            run.fencing_token,
            chat::RunStatus::Done,
            &[ContentBlock::Text {
                text: "当時の回答".into(),
            }],
            None,
            None,
            &[],
            Some((&entries, 1)),
        )
        .await
        .unwrap());
    // 控えを取った後で削除された。
    sqlx::query("UPDATE node SET deleted_at = now() WHERE id = $1")
        .bind(deleted)
        .execute(&pool)
        .await
        .unwrap();

    let gateway = stub_gateway(pool.clone());
    let search = search(&pool, Arc::clone(&authz));
    let regen = Regenerator {
        store: &store,
        search: &search,
        gateway: &gateway,
        default_system_prompt: "既定の指示",
        max_tokens: Some(512),
    };
    let before = message_count(&pool, thread.id).await;

    // 本人・モデルとプロンプトを指定して生成し直す。
    let out = regen
        .run(
            &alice,
            thread.id,
            res.assistant_message_id,
            &RegenerateRequest {
                model: Some("m2".into()),
                system_prompt: Some("比べるための指示".into()),
            },
            Some("trace-regen"),
        )
        .await
        .unwrap();
    assert_eq!(out.model, "m2", "指定したモデルで生成する");
    assert_eq!(
        out.used_chunk_ids,
        vec![second, first],
        "当時の文脈と同じ順"
    );
    assert_eq!(out.dropped_count, 2, "外された・消えたの 2 件");
    assert_eq!(out.folded_count, 1);
    assert!(!out.reproducible, "欠けがあれば再現不可");
    // stub は system をそのまま返す（echosystem:）。モデルへ届いた文脈を確かめる。
    let answer = &out.answer;
    assert!(answer.contains("比べるための指示\n\n# 参考"), "{answer}");
    let (p2, p1) = (
        answer.find("本文その二").expect("二が入る"),
        answer.find("本文その一").expect("一が入る"),
    );
    assert!(p2 < p1, "控えの順に並ぶ: {answer}");
    for absent in ["外された本文", "消えた本文", "畳まれた本文"] {
        assert!(!answer.contains(absent), "{absent} は使わない: {answer}");
    }
    assert!(answer.contains("[1]") && answer.contains("[2]"), "{answer}");

    // 結果はスレッドに保存しない。
    assert_eq!(message_count(&pool, thread.id).await, before);

    // 既定（モデル・プロンプト未指定）。
    let default = regen
        .run(
            &alice,
            thread.id,
            res.assistant_message_id,
            &RegenerateRequest::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(default.model, "m");
    assert!(default.answer.contains("既定の指示\n\n# 参考"));

    // 組織が許可していない（カタログに無い）モデルは、通常の投稿と同じ解決で 400（404 にはしない）。
    let unknown = regen
        .run(
            &alice,
            thread.id,
            res.assistant_message_id,
            &RegenerateRequest {
                model: Some("nope".into()),
                system_prompt: None,
            },
            None,
        )
        .await;
    assert!(matches!(unknown, Err(ChatError::Invalid(_))), "{unknown:?}");

    // 組織がモデルの選択を禁じていれば、許可リスト内のモデルでも指定できない（通常の投稿と同じ）。
    // 省略時は組織の既定で生成できる。
    gateway
        .update_tenant_settings(
            &alice,
            &llm_gateway::SettingsPatch {
                allow_user_choice: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    let forbidden = regen
        .run(
            &alice,
            thread.id,
            res.assistant_message_id,
            &RegenerateRequest {
                model: Some("m2".into()),
                system_prompt: None,
            },
            None,
        )
        .await;
    assert!(
        matches!(forbidden, Err(ChatError::Invalid(_))),
        "{forbidden:?}"
    );
    let by_default = regen
        .run(
            &alice,
            thread.id,
            res.assistant_message_id,
            &RegenerateRequest::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_default.model, "m");

    // 他人（同テナント・OpenFGA は通す＝管理者の代わり）・他テナントは NotFound。
    for other in [
        user(&tenant, "mallory"),
        user(&format!("t-{}", Uuid::new_v4()), "alice"),
    ] {
        let got = regen
            .run(
                &other,
                thread.id,
                res.assistant_message_id,
                &RegenerateRequest::default(),
                None,
            )
            .await;
        assert!(matches!(got, Err(ChatError::NotFound)), "{got:?}");
    }

    // OpenFGA が owner を拒んだ場合（共有の閲覧者）も Forbidden ではなく NotFound。
    let viewer_denied: Arc<dyn AuthzClient> = Arc::new(ScriptedAuthz {
        readable_folder: tag.clone(),
        denied: [alice
            .ns()
            .thread(&thread.id.to_string())
            .as_str()
            .to_string()]
        .into_iter()
        .collect(),
    });
    let denied_store = ChatStore::connect(pool.clone(), viewer_denied, None)
        .await
        .unwrap();
    let got = Regenerator {
        store: &denied_store,
        ..regen
    }
    .run(
        &alice,
        thread.id,
        res.assistant_message_id,
        &RegenerateRequest::default(),
        None,
    )
    .await;
    assert!(matches!(got, Err(ChatError::NotFound)), "{got:?}");

    // 控えの無い回答（user メッセージの ID を渡す等）も NotFound。
    let got = regen
        .run(
            &alice,
            thread.id,
            res.user_message_id,
            &RegenerateRequest::default(),
            None,
        )
        .await;
    assert!(matches!(got, Err(ChatError::NotFound)), "{got:?}");
}
