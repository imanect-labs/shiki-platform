//! 依存配線（RAG・チャット）。main の起動フローから切り出す（1 ファイル行数規約）。

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use authz::AuthzClient;
use storage::{IndexerStorage, ObjectStore};

use api::config::{AppConfig, LlmBackend, VectorStoreBackend};

/// RAG 配線の成果物: 検索サービス（オプション）・テナント消去（常設）・文書パーサ。
///
/// パーサはインジェストだけでなく `web_fetch` の PDF/Office 経路でも使う（#405）。
/// **同一インスタンスを共有する**（worker のエンドポイント・タイムアウト設定を二重定義しない）。
pub(crate) type RagWiring = (
    Option<Arc<rag::SearchService>>,
    Arc<rag::RagAdmin>,
    Option<Arc<dyn rag::DocumentParser>>,
);

/// オブジェクトストア＋StorageService を構築する（main の起動フローから切り出し）。
///
/// GCS は Phase 8 で同 trait 裏に追加する。s3 設定の必須チェックは s3 の分岐内で行う
/// （gcs 選択時に s3 未設定エラーで誤って落ちないようにする）。
pub(crate) async fn wire_storage(
    config: &AppConfig,
    db: &sqlx::PgPool,
    authz: &Arc<dyn AuthzClient>,
) -> anyhow::Result<(Arc<dyn ObjectStore>, Arc<storage::StorageService>)> {
    use api::config::ObjectStoreBackend;
    let (object_store, presign_get_ttl, presign_put_ttl): (Arc<dyn ObjectStore>, _, _) =
        match config.storage.backend {
            ObjectStoreBackend::S3 => {
                let s3 = config
                    .storage
                    .s3
                    .as_ref()
                    .context("storage.s3 が未設定です（backend=s3）")?;
                (
                    Arc::new(storage::S3ObjectStore::new(s3)) as Arc<dyn ObjectStore>,
                    s3.presign_get_ttl(),
                    s3.presign_put_ttl(),
                )
            }
            ObjectStoreBackend::Gcs => {
                anyhow::bail!("storage.backend=gcs は Phase 8 で実装予定です")
            }
        };
    object_store
        .ensure_bucket()
        .await
        .context("オブジェクトストアのバケット準備に失敗")?;
    let service = Arc::new(storage::StorageService::new(
        db.clone(),
        object_store.clone(),
        Arc::clone(authz),
        presign_get_ttl,
        presign_put_ttl,
        config.storage.max_upload_size_bytes,
    ));
    let mut version_options = config.storage.version_storage;
    version_options.raw_grace_secs = version_options
        .raw_grace_secs
        .max(presign_get_ttl.as_secs())
        .max(60);
    storage::blob_storage::spawn_version_storage_worker(
        storage::blob_storage::BlobStorage::new(db.clone(), object_store.clone()),
        version_options,
    );
    // 一般アクセス有効期限の失効タイマ（#338・イベント駆動・定期ポーリング無し）。
    storage::expiry_timer::spawn_share_link_expiry_timer(Arc::clone(&service));
    // outbox GC（#413）。`storage_event_outbox` は書込チョークポイントの真下にあり、GC が回らないと
    // 永久成長して claim_undelivered の anti-join が累積イベント数に線形劣化する（＝イベント経路の
    // 性能前提）。全レプリカで同時に走っても安全（SKIP LOCKED で刻む）ためリーダー選出はしない。
    // 配送を待つべきコンシューマ集合は outbox_consumer 表から読むので、workflow/gateway の
    // フィーチャフラグの状態に依らず「他コンシューマ宛の未配送イベントを消す」事故が起きない。
    storage::outbox_gc::spawn_outbox_gc(db.clone());
    // 中断アップロードの回収（#468）。クライアント切断で finalize が中断されると
    // pending_upload 行と staging/incoming オブジェクトが残り、回収経路が無いと
    // テナントごとに単調増加する。TTL sweep と孤児 sweep を対で回す。
    let gc = config.storage.upload_gc;
    if gc.enabled {
        storage::upload_gc_timer::spawn_upload_gc_timer(
            Arc::clone(&service),
            storage::upload_gc_timer::UploadGcOptions {
                ttl: std::time::Duration::from_secs(gc.ttl_secs),
                interval: std::time::Duration::from_secs(gc.interval_secs),
            },
        );
    } else {
        tracing::warn!(
            "upload_gc.enabled=false: 中断アップロードの staging/incoming が回収されません（#468）。\
             同じ周に相乗りしている、ゴミ箱の保持期間を過ぎたものの完全削除（GAP-108c）と、\
             完全削除の片付け（OpenFGA のタプル・本体の削除・GAP-108）も回りません"
        );
    }
    // 監査ログの保持期間（#831）。期限（テナントごと・既定 365 日）を過ぎた行を日次で消し、
    // ハッシュチェーンの境目を残す。全レプリカで回っても、チェーンのロックで直列に消す。
    let retention = config.storage.audit_retention;
    if retention.enabled {
        storage::audit_retention::spawn_audit_retention_timer(
            Arc::new(storage::audit_retention::AuditRetention::new(db.clone())),
            std::time::Duration::from_secs(retention.interval_secs),
        );
    } else {
        tracing::warn!(
            "audit_retention.enabled=false: 監査ログは保持期間を過ぎても消えません（#831）"
        );
    }
    Ok((object_store, service))
}

/// ingestion-worker 向けクライアントの既定ヘッダ（共有トークン・#812）。
///
/// worker を呼ぶ経路（RAG の parse/embed/rerank、Office の edit/compose）は全てここを通す。
/// 未設定なら後方互換で無認証のまま送り、起動時に一度だけ警告する。
pub(crate) fn worker_headers(config: &AppConfig) -> anyhow::Result<reqwest::header::HeaderMap> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let token = config.rag.worker_auth_token.as_deref();
    if token.is_none() {
        WARNED.call_once(|| {
            tracing::warn!(
                "SHIKI__RAG__WORKER_AUTH_TOKEN が未設定: ingestion-worker へ無認証で送ります \
                 （worker 側の WORKER_AUTH_TOKEN と揃えて設定すること・#812）"
            );
        });
    }
    rag::worker_auth_headers(token).context("SHIKI__RAG__WORKER_AUTH_TOKEN")
}

/// RAG（Phase 2）の依存配線。`rag.enabled=false` なら何も起動せず `None` を返す。
///
/// 依存は全てトレイト裏（DocumentParser/EmbeddingProvider/Reranker/VectorStore/
/// FulltextIndex）。クラウド/オンプレ差はここでの実装選択に閉じる。
pub(crate) fn wire_rag(
    config: &AppConfig,
    http: &reqwest::Client,
    db: &sqlx::PgPool,
    object_store: &Arc<dyn ObjectStore>,
    authz: &Arc<dyn AuthzClient>,
) -> anyhow::Result<RagWiring> {
    if !config.rag.enabled {
        tracing::info!("rag.enabled=false: インジェスト・検索は無効（/search は 503）");
        // テナント消去の DB 行掃除は RAG 無効でも行う（過去に有効だった残骸対策）。
        return Ok((
            None,
            Arc::new(rag::RagAdmin::new(db.clone(), None, None)),
            None,
        ));
    }
    if config.vector.backend != VectorStoreBackend::Qdrant {
        anyhow::bail!("vector.backend=pgvector は未実装です（Phase 2 は qdrant のみ）");
    }
    let rag_cfg = config.rag.clone();
    let _ = http; // RAG 依存は専用のタイムアウト付きクライアントを使う（下記）。
                  // 共有クライアントは無期限のため、worker/Qdrant の遅延が /search・インジェストを
                  // 永久ブロックし得る。parse は Docling+OCR で長い（大きな PDF）ため別枠で長めに取る。

    // worker 向けは共有トークンを既定ヘッダで載せる。Qdrant 向けは別クライアントにする
    // （Qdrant は `Authorization: Bearer` も API キーとして読むため、混ぜると worker の
    // トークンが Qdrant へ漏れる・#812）。
    let worker_headers = worker_headers(config)?;
    let rag_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_mins(1))
        .default_headers(worker_headers.clone())
        .build()
        .context("RAG 用 HTTP クライアントの構築に失敗")?;
    let parse_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_mins(5))
        .default_headers(worker_headers)
        .build()
        .context("parse 用 HTTP クライアントの構築に失敗")?;
    let qdrant_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_mins(1))
        .build()
        .context("Qdrant 用 HTTP クライアントの構築に失敗")?;
    let parser: Arc<dyn rag::DocumentParser> = Arc::new(rag::HttpDocumentParser::new(
        parse_http,
        &rag_cfg.worker_base_url,
    ));
    let embedder: Arc<dyn rag::EmbeddingProvider> = Arc::new(rag::HttpEmbeddingProvider::new(
        rag_http.clone(),
        &rag_cfg.worker_base_url,
        &rag_cfg.embedding_model_version,
    ));
    let reranker: Arc<dyn rag::Reranker> = Arc::new(
        rag::HttpReranker::new(rag_http.clone(), &rag_cfg.worker_base_url)
            .expect_model(&rag_cfg.relevance_model),
    );
    let qdrant = rag::QdrantVectorStore::new(
        qdrant_http,
        &rag_cfg.qdrant_url,
        &rag_cfg.embedding_model_version,
    )
    .with_api_key(rag_cfg.qdrant_api_key.as_deref())
    .context("SHIKI__RAG__QDRANT_API_KEY")?;
    if !qdrant.has_api_key() {
        // 後方互換で無認証のまま動かすが、全テナントのベクタが 1 collection にあるので黙らない。
        tracing::warn!(
            "SHIKI__RAG__QDRANT_API_KEY が未設定: Qdrant へ無認証で接続します（Qdrant に届く \
             内部コンポーネントが 1 つ侵害されると全テナントのベクタに届く・#812）"
        );
    }
    let vector: Arc<dyn rag::VectorStore> = Arc::new(qdrant);
    // 置き場所を先に作る。無いままだと、撤去後の確認が「索引が無い」と「見えていない」を区別できない。
    std::fs::create_dir_all(&rag_cfg.index_data_dir)
        .with_context(|| format!("全文索引の置き場所を作れません: {}", rag_cfg.index_data_dir))?;
    // 全テナント分の writer・索引を常駐させない（#816）。アイドル解放は周期タスクで回す。
    let tantivy = Arc::new(rag::TantivyFulltext::with_limits(
        &rag_cfg.index_data_dir,
        rag_cfg.tantivy_limits(),
    ));
    tantivy.spawn_idle_reaper();
    let fulltext: Arc<dyn rag::FulltextIndex> = tantivy;
    let indexer_storage = Arc::new(IndexerStorage::new(db.clone(), Arc::clone(object_store)));
    // relay+consumer（advisory lock でリーダー選出。多重起動しても安全）。
    rag::spawn_pipeline(rag::PipelineDeps {
        pool: db.clone(),
        config: rag_cfg.clone(),
        parser: Arc::clone(&parser),
        embedder: Arc::clone(&embedder),
        vector: Arc::clone(&vector),
        fulltext: Arc::clone(&fulltext),
        indexer_storage,
    });
    tracing::info!(
        worker = %rag_cfg.worker_base_url, qdrant = %rag_cfg.qdrant_url,
        "RAG パイプラインと検索を有効化しました"
    );
    let rag_admin = Arc::new(rag::RagAdmin::new(
        db.clone(),
        Some(Arc::clone(&vector)),
        Some(Arc::clone(&fulltext)),
    ));
    // 検索の記録（rag_search_log）も監査ログと同じ保持期間で消す。
    let retention = config.storage.audit_retention;
    if retention.enabled {
        rag::SearchLog::new(db.clone())
            .spawn_retention_timer(std::time::Duration::from_secs(retention.interval_secs));
    }
    Ok((
        Some(Arc::new(rag::SearchService::new(
            db.clone(),
            rag_cfg,
            embedder,
            reranker,
            vector,
            fulltext,
            Arc::clone(authz),
            storage::audit::AuditRecorder::new(db.clone()),
        ))),
        rag_admin,
        Some(parser),
    ))
}

/// チャット（Phase 3）の依存配線。`chat.enabled=false` なら何もせず `None` を返す。
///
/// llm-gateway（in-process チョークポイント）を config.llm から構築し、chat ストア＋生成ワーカー
/// プールを起動する。プロバイダは OpenAI 互換ファースト（vLLM もこれで賄う）。
/// llm-gateway を構築する（chat・workflow の双方から使う共通経路）。
pub(crate) fn build_gateway(
    config: &AppConfig,
    http: &reqwest::Client,
    db: &sqlx::PgPool,
) -> anyhow::Result<llm_gateway::LlmGateway> {
    use llm_gateway::{
        AutoConfig, Effort, GatewayConfig, LangfuseConfig, LlmGateway, ProviderConfig,
    };
    let llm = &config.llm;
    let primary = primary_provider(llm)?;
    let mut extra_providers = llm
        .providers
        .iter()
        .map(|p| {
            Ok(ProviderConfig {
                id: p.id.clone(),
                display_name: non_empty(p.display_name.as_deref()),
                kind: provider_kind(p.backend)?,
                base_url: non_empty(p.base_url.as_deref()),
                api_key: p.api_key.clone().filter(|k| !k.is_empty()),
                user_agent: non_empty(p.user_agent.as_deref()),
                session_header: non_empty(p.session_header.as_deref()),
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let chatgpt = chatgpt_account(llm, http);
    if chatgpt.is_some() {
        extra_providers.push(ProviderConfig {
            id: llm_gateway::CHATGPT_PROVIDER_ID.to_string(),
            display_name: Some("ChatGPT プラン".to_string()),
            kind: llm_gateway::ProviderKind::ChatgptPlan,
            ..Default::default()
        });
    }
    let auto = match &llm.auto {
        None => AutoConfig::default(),
        Some(a) => AutoConfig {
            model: a.model.clone(),
            effort: match a.effort.as_deref() {
                None => AutoConfig::default().effort,
                Some(e) => Effort::parse(e).ok_or_else(|| {
                    anyhow::anyhow!("llm.auto.effort={e} は low/medium/high のいずれか")
                })?,
            },
        },
    };
    let gateway_config = GatewayConfig {
        provider: primary,
        extra_providers,
        user_provider_rules: llm.user_provider_rules.clone(),
        catalog: llm.model_catalog(),
        auto,
        langfuse: llm.langfuse.as_ref().map(|l| LangfuseConfig {
            base_url: l.base_url.clone(),
            public_key: l.public_key.clone(),
            secret_key: l.secret_key.clone(),
        }),
        timeouts: llm.timeouts(),
        limits: llm.usage_limits(),
        chatgpt,
        health: Some(health_recorder(db)),
        health_thresholds: llm.health,
    };
    let gateway = LlmGateway::build(db.clone(), http.clone(), gateway_config)
        .map_err(|e| anyhow::anyhow!("llm-gateway 構築に失敗: {e}"))?;
    if gateway.langfuse_enabled() {
        gateway.set_trace_gate(trace_gate(db));
    }
    Ok(gateway)
}

/// Langfuse への送信をテナント撤去と排他にする門（プロセスで 1 つ）。
///
/// 送信は最大 5 秒かかるので、権限の書き込みの柵とは接続プールを分ける（Langfuse が遅いときに、
/// 権限の書き込みまで待たせない）。
fn trace_gate(db: &sqlx::PgPool) -> Arc<dyn llm_gateway::TraceGate> {
    static GATE: std::sync::OnceLock<Arc<api::tenant_erasure::FencedTraces>> =
        std::sync::OnceLock::new();
    Arc::<api::tenant_erasure::FencedTraces>::clone(GATE.get_or_init(|| {
        Arc::new(api::tenant_erasure::FencedTraces::new(
            storage::tenant_fence::TenantFence::connect_lazy(
                db.connect_options()
                    .as_ref()
                    .clone()
                    .application_name("shiki-trace-fence"),
                4,
            ),
        ))
    }))
}

/// ChatGPT プランの接続（`llm.chatgpt.enabled` のときだけ・#854）。
///
/// gateway はチャット・ワークフロー・ミニアプリ・管理 API ごとに組まれるが、接続は**プロセスで
/// 1 つ**を共有する。リフレッシュトークンは更新のたびに置き換わるので、別々に持つと古い値で
/// リフレッシュして失効させてしまう。
fn chatgpt_account(
    llm: &api::config::LlmConfig,
    http: &reqwest::Client,
) -> Option<Arc<llm_gateway::ChatGptAccount>> {
    static ACCOUNT: std::sync::OnceLock<Arc<llm_gateway::ChatGptAccount>> =
        std::sync::OnceLock::new();
    if !llm.chatgpt.enabled {
        return None;
    }
    Some(Arc::clone(ACCOUNT.get_or_init(|| {
        tracing::info!(
            path = %llm.chatgpt.credential_path,
            "ChatGPT プランの接続を有効にしました（連携した本人だけが使えます）"
        );
        Arc::new(llm_gateway::ChatGptAccount::open(
            http.clone(),
            llm_gateway::ChatGptSettings::new(&llm.chatgpt.credential_path),
        ))
    })))
}

/// プロバイダの稼働状況の記録先（プロセスで 1 つ）。初めて作るときに書き出しタスクを起こす。
///
/// gateway は経路ごとに組まれるので、記録先を共有しないとインスタンス内で数が割れる。
fn health_recorder(db: &sqlx::PgPool) -> Arc<llm_gateway::health::HealthRecorder> {
    static RECORDER: std::sync::OnceLock<Arc<llm_gateway::health::HealthRecorder>> =
        std::sync::OnceLock::new();
    Arc::clone(RECORDER.get_or_init(|| {
        let recorder = Arc::new(llm_gateway::health::HealthRecorder::new());
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(Arc::clone(&recorder).run_flusher(db.clone()));
        }
        recorder
    }))
}

/// 設定の backend をプロバイダ種別へ写す（未実装の枠は起動を止める）。
fn provider_kind(backend: LlmBackend) -> anyhow::Result<llm_gateway::ProviderKind> {
    use llm_gateway::ProviderKind;
    Ok(match backend {
        LlmBackend::Vllm | LlmBackend::Openai => ProviderKind::Openai,
        LlmBackend::Anthropic => ProviderKind::Anthropic,
        LlmBackend::OpenaiResponses => ProviderKind::OpenaiResponses,
        LlmBackend::Stub => ProviderKind::Stub,
        LlmBackend::TypesafeSystemone => ProviderKind::TypesafeSystemone,
        other => anyhow::bail!(
            "llm.backend={other:?} は未実装です（openai-compat/openai_responses/anthropic/stub/typesafe_systemone のみ）"
        ),
    })
}

/// サンドボックスクライアントを構築する（`chat.sandbox_endpoint` 設定時のみ・chat/workflow 共通）。
pub(crate) fn build_sandbox(
    config: &AppConfig,
) -> anyhow::Result<Option<Arc<dyn agent_core::Sandbox>>> {
    let Some(endpoint) = &config.chat.sandbox_endpoint else {
        return Ok(None);
    };
    let client = sandbox_client::GrpcSandboxClient::connect_lazy(endpoint.clone())
        .map_err(|e| anyhow::anyhow!("sandbox client 構築に失敗: {e}"))?;
    tracing::info!(%endpoint, "code_interpreter サンドボックスを配線しました");
    Ok(Some(Arc::new(client)))
}

#[allow(clippy::too_many_arguments)] // 依存束の注入点（main からの一回きり・構造化は wire_gui 側で担保）。
#[allow(clippy::too_many_lines)] // 配線の composition root。追加した依存もこの関数に集約する。
pub(crate) async fn wire_chat(
    config: &AppConfig,
    http: &reqwest::Client,
    db: &sqlx::PgPool,
    authz: &Arc<dyn AuthzClient>,
    search: Option<&Arc<rag::SearchService>>,
    // parser: 文書パーサ（web_fetch の PDF/Office 経路・#405）。RAG 配線と同一インスタンス。
    parser: Option<&Arc<dyn rag::DocumentParser>>,
    storage: &Arc<storage::StorageService>,
    workflow_resolver: &Arc<gui::WorkflowResolver>,
    skill_artifacts: &Arc<artifact::ArtifactStore>,
    workflows: &Arc<workflow_engine::WorkflowStore>,
    secrets: Option<&Arc<secrets::SecretStore>>,
    collab: &Arc<collab::CollabHub>,
    tabular: &Arc<tabular::TabularService>,
    office_runtime: Option<&api::state::OfficeRuntime>,
    skill_installs: &Arc<app_platform::SkillInstallService>,
    // 構造化データ（data ツール）と状態の進め方（テーブルを作る道具・T05）。API と同じものを共有する。
    (data, fsms): (&Arc<data::DataStore>, &Arc<data::FsmStore>),
    egress_proxy: Option<&sandbox_client::egress_proxy::EgressProxy>,
    // 会話の AI の試運転（try_workflow・T04）の起動の入口と run の要約（`workflow.enabled=false` なら両方 None）。
    tries: (
        Option<&Arc<workflow_engine::WorkflowRunLauncher>>,
        Option<&Arc<workflow_engine::RunStore>>,
    ),
    bug_report: Option<Arc<shiki_bug_report::BugReportService>>,
) -> anyhow::Result<Option<Arc<chat::ChatStore>>> {
    if !config.chat.enabled {
        tracing::info!("chat.enabled=false: チャットは無効（/threads 系は 503）");
        return Ok(None);
    }

    let gateway = build_gateway(config, http, db)?;

    // pub/sub は専用 URL があればそれ、無ければ BFF セッションと同じ Redis を再利用。
    let redis_url = config
        .chat
        .redis_url
        .clone()
        .unwrap_or_else(|| config.session.redis_url.clone());
    let store = chat::ChatStore::connect(db.clone(), Arc::clone(authz), Some(&redis_url))
        .await
        .map_err(|e| anyhow::anyhow!("chat store 構築に失敗: {e}"))?;

    let system_prompt = config
        .chat
        .system_prompt
        .clone()
        .unwrap_or_else(|| chat::WorkerConfig::default().system_prompt);
    let worker_config = chat::WorkerConfig {
        // 図・UI（```ui ブロック）を書かせるなら使い方と種類の早見を足す（#530）。
        system_prompt: if config.chat.yui {
            chat::with_yui_guide(&system_prompt)
        } else {
            system_prompt
        },
        model: config.llm.default_model.clone(),
        lease_secs: config.chat.lease_secs,
        max_steps: config.chat.max_steps,
        max_tokens: config
            .chat
            .max_tokens
            .unwrap_or_else(|| chat::WorkerConfig::default().max_tokens),
        chat_max_tokens: config
            .chat
            .budget_max_tokens
            .unwrap_or_else(|| chat::WorkerConfig::default().chat_max_tokens),
        chat_max_cost_usd_micros: config
            .chat
            .budget_max_cost_usd_micros
            .unwrap_or_else(|| chat::WorkerConfig::default().chat_max_cost_usd_micros),
        parallel_read_tools: config
            .chat
            .parallel_read_tools
            .unwrap_or_else(|| chat::WorkerConfig::default().parallel_read_tools)
            .max(1),
        tool_search: config
            .chat
            .tool_search
            .unwrap_or_else(|| chat::WorkerConfig::default().tool_search),
        classic_rag: config.chat.classic_rag,
        // 早見は system に足し、種類ごとの書き方は ui_reference で読ませる（#530）。
        yui: config.chat.yui,
        timezone: match &config.chat.timezone {
            Some(name) => chat::parse_timezone(name)
                .map_err(|e| anyhow::anyhow!("SHIKI__CHAT__TIMEZONE: {e}"))?,
            None => chat::WorkerConfig::default().timezone,
        },
        // コード実行系の隔離ティア（admin ポリシー）。未指定は既定（gVisor・#346）。
        sandbox_backend: config
            .chat
            .sandbox_backend
            .unwrap_or_else(|| chat::WorkerConfig::default().sandbox_backend),
        // web_fetch は、外へ出るのに中継が要る環境では運用者が設定した中継だけを通す（GAP-72）。
        egress_proxy: egress_proxy.cloned(),
        // 作成系の道具を使う会話の予算（未指定の項目は WorkerConfig の既定・D-53 の HD-4・T03）。
        app_builder: config.chat.app_builder.resolve(),
        // 自律プロファイルの既定（予算/ステップ/software）は WorkerConfig::default を踏襲する。
        ..chat::WorkerConfig::default()
    };
    // サンドボックス（code_interpreter / shell）: エンドポイント設定時のみ配線する。
    // 成果物保存（StorageService 裏・発話ユーザー権限）もサンドボックスとセットで配線する。
    let sandbox: Option<Arc<dyn agent_core::Sandbox>> = build_sandbox(config)?;
    let artifacts: Option<Arc<dyn agent_core::ArtifactStore>> = sandbox
        .as_ref()
        .map(|_| Arc::new(chat::StorageArtifactStore::new(Arc::clone(storage))) as _);
    let web_search = crate::wiring_websearch::wire_websearch(config, http)?;
    // emit_workflow のカタログ源。保存 API（build_catalog）と同じ材料で照合する: 説明文と照合のモデルは組織の
    // 許可リスト（BUG-11）、AI エージェントの web.fetch の天井（BUG-6）、承認のテーブル（FSM・状態・列・V4・GAP-08）。
    let workflow_catalog = api::workflow_catalog::ApiWorkflowCatalogSource::new(
        secrets.cloned(),
        Some(Arc::clone(skill_installs)),
        api::workflow_catalog::WorkflowModels::new(Some(gateway.clone()), Vec::new()),
    )
    .with_web_ceiling(config.workflow.agent_web_ceiling())
    .with_data(Arc::clone(data))
    .with_artifacts(Arc::clone(skill_artifacts))
    .with_storage(Arc::clone(storage));
    let worker = chat::ChatWorker::new(
        db.clone(),
        store.clone(),
        chat::WorkerDeps {
            gateway,
            search: search.cloned(),
            sandbox,
            artifacts,
            web_search,
            // web_fetch の PDF/Office 経路（#405）。RAG 無効なら None＝従来どおり拒否。
            parser: parser.cloned(),
            // 自律プロファイルのワークスペース（file CRUD/shell・Task 5.4）。
            storage: Some(Arc::clone(storage)),
            // 図のボタンの `-> workflow 名前` を回答の確定時に版へ固定する（#604）。
            workflow_resolver: Some(Arc::clone(workflow_resolver)),
            // skill / ミニアプリのピン解決（Task 6.9・fail-closed）。
            skill_artifacts: Some(Arc::clone(skill_artifacts)),
            // skill ツールのカタログ源（インストール済み ∪ 本人 owner・#344）。
            skill_catalog: Some(Arc::new(api::skill_catalog::ApiSkillCatalogSource::new(
                Arc::clone(skill_installs),
                Arc::clone(skill_artifacts),
            ))),
            // AI ワークフロー編集（emit_workflow / read_workflow・Task 10.13）。
            // カタログ源は保存 API（build_catalog）と同一実装を注入する（検証乖離の禁止）。
            workflow_store: Some(Arc::clone(workflows)),
            // 上で組んだカタログ源（保存 API と同じ材料・モデルは呼び出し主体から見た組織の許可リスト）。
            workflow_catalog: Some(Arc::new(workflow_catalog)),
            // AI ノート共同編集（document.edit / document.read・Task 11P.4）。
            collab: Some(Arc::clone(collab)),
            // CSV ツール（csv.query / csv.patch / csv.write・Task 11P.9）。
            tabular: Some(Arc::clone(tabular)),
            // AI Office 編集（office.edit・Task 11.8）: office 有効時のみ配線する。
            // 編集 worker は RAG と同じ ingestion-worker（/edit）を再利用する。
            // 共有トークンを載せた worker 専用クライアント（タイムアウトは従来どおり無し）。
            office: if config.office.enabled {
                Some(Arc::new(office::OfficeEditor::new(
                    shiki_http_trace::internal_client_builder()
                        .default_headers(worker_headers(config)?)
                        .build()
                        .context("office 編集用 HTTP クライアントの構築に失敗")?,
                    &config.rag.worker_base_url,
                    Arc::clone(storage),
                    Arc::clone(authz),
                    db.clone(),
                )))
            } else {
                None
            },
            // AI ライブ編集（office.live_edit・CoolWSD headless 参加・issue #352）。
            // wire_office が構築した LiveEditor（WOPI と同一トークン鍵）を共有する。
            office_live: office_runtime.map(|o| Arc::clone(&o.live)),
            // Office の新規作成（save_document / save_sheet・#381）: 空テンプレを
            // StorageService へ実体化してから同じ LiveEditor で本文を paste する。
            office_creator: office_runtime.map(|o| {
                Arc::new(office::OfficeCreator::new(
                    Arc::clone(storage),
                    Arc::clone(&o.live),
                ))
            }),
            // Excel・Word のレイアウト編集エンジン（office.read / office.excel_edit / office.word_edit・#725）。
            office_engine: office_runtime.map(|o| Arc::clone(&o.engine)),
        },
        worker_config,
    )
    .with_help_search(wire_help(config, search)?)
    .with_bug_report(bug_report)
    // 構造化データは API・ワークフローと同じチョークポイントを共有する。
    .with_data((**data).clone())
    // テーブルを作る・直す道具（data_table_create / data_table_update・T05）。状態の進め方は API と同じ FsmStore、
    // 「部署」の名前は共有ダイアログと同じディレクトリ（テナント＋組織の範囲）で引く。
    .with_data_tables(
        Arc::clone(fsms),
        Some(Arc::new(storage::DirectoryStore::new(db.clone())) as _),
        // 状態の進め方を変えて、承認を待っているレコードが判断できなくなる変更を断る（画面の保存と同じ材料）。
        Some(Arc::new(workflow_engine::ApprovalStore::new(db.clone())) as _),
    )
    // 本人に見えるワークフローの検索（search_workflows）。一覧 API と同じ所有∪共有の認可で、
    // 図のボタンの `-> workflow 名前` に実在する名前を書かせる。
    .with_workflow_directory(workflow_directory(skill_artifacts, db));
    // 会話の AI の試運転（try_workflow・T04）。ワークフローの実行時が組んだ launcher/runs があるときだけ提示する
    // （`workflow.enabled=false` なら run を進めるワーカーが無いので提示しない）。
    let worker = match tries {
        (Some(launcher), Some(runs)) => {
            worker.with_workflow_tries(Arc::clone(launcher), Arc::clone(runs))
        }
        _ => worker,
    };
    // ワーカータスクは detach（プロセス生存中は走り続ける）。
    worker.spawn(config.chat.worker_concurrency);
    tracing::info!(
        concurrency = config.chat.worker_concurrency,
        backend = ?config.llm.backend,
        "チャット生成ワーカーを起動しました"
    );
    Ok(Some(Arc::new(store)))
}

/// 本人に見えるワークフローの検索源（search_workflows）。一覧 API と同じ ArtifactStore
/// （所有∪共有の認可）と一覧要約の射影を使う。
fn workflow_directory(
    artifacts: &Arc<artifact::ArtifactStore>,
    db: &sqlx::PgPool,
) -> Arc<dyn chat::WorkflowDirectory> {
    Arc::new(api::workflow_directory::ApiWorkflowDirectory::new(
        Arc::clone(artifacts),
        workflow_engine::WorkflowSummaryStore::new(db.clone()),
    ))
}

/// ワークフロー実行時（run ワーカー/スケジューラ/イベント relay）を配線する（Stage A W3）。
///
/// `workflow.enabled=false` なら `(None, None)`。enabled なら launcher/runs を組んで
/// worker/scheduler/relay を spawn し、API 用の launcher/runs を返す（AppState に載る）。
///
/// **実行履歴 GC ワーカーだけは `enabled` に依らず起動する**（#448・engine.md §12.2）。保持は
/// コンプライアンス側の義務で、新規 run を受け付けるかとは独立した責務のため。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wire_workflow(
    config: &AppConfig,
    http: &reqwest::Client,
    db: &sqlx::PgPool,
    authz: &Arc<dyn AuthzClient>,
    workflows: &Arc<workflow_engine::WorkflowStore>,
    storage: &Arc<storage::StorageService>,
    search: Option<&Arc<rag::SearchService>>,
    secrets: Option<&Arc<secrets::SecretStore>>,
    tabular: &Arc<tabular::TabularService>,
    artifacts: &Arc<artifact::ArtifactStore>,
    data: (&Arc<data::DataStore>, &Arc<data::FsmStore>),
    // http.request・`Shiki.http.request`・web.fetch が通す外への送信の中継（`egress.proxy_url`・GAP-72）。
    egress_proxy: Option<&sandbox_client::egress_proxy::EgressProxy>,
) -> anyhow::Result<(
    Option<Arc<workflow_engine::WorkflowRunLauncher>>,
    Option<Arc<workflow_engine::RunStore>>,
)> {
    // 実行履歴 GC は **`workflow.enabled` の外**で起動する（#448）。保持期間はプライバシー/
    // コンプライアンス側の義務で、「新規 run を受け付けるか」とは独立した責務。ランタイムの中に
    // 置くと、過去にワークフローを使っていたデプロイが無効化した瞬間に保持義務まで止まり、
    // 既存履歴が期限を過ぎても永久に残る。日次投入もワーカーが持つのでリーダー選出も要らない。
    workflow_engine::HistoryGcWorker::new(db.clone()).spawn();
    tracing::info!("実行履歴 GC ワーカーを起動しました");

    if !config.workflow.enabled {
        tracing::info!("workflow.enabled=false: ワークフロー実行時は無効（/workflows は保存のみ）");
        return Ok((None, None));
    }
    // resume の猶予をワーカーのリースから導出させる（固定値だと lease_secs を上げた構成で
    // 猶予がリースより短くなる・#446）。ワーカーと同じ値を 1 箇所で渡す。
    let runs = workflow_engine::RunStore::new(db.clone(), config.workflow.lease_secs);
    let delegation = workflow_engine::DelegationStore::new(db.clone(), Arc::clone(authz))
        .with_data((**data.0).clone());
    // 消したワークフローに残る委譲の掃除（scheduler の tick・BUG-128）は、API と同じ委譲の経路を使う。
    let registration = workflow_engine::RegistrationService::new(db.clone(), delegation.clone());
    let launcher =
        workflow_engine::WorkflowRunLauncher::new(delegation, (**workflows).clone(), runs.clone());
    let gateway = Arc::new(build_gateway(config, http, db)?);
    let sandbox = build_sandbox(config)?;
    api::workflow_runtime::spawn_workflow_runtime(api::workflow_runtime::RuntimeDeps {
        db: db.clone(),
        launcher: launcher.clone(),
        runs: runs.clone(),
        storage: Arc::clone(storage),
        search: search.cloned(),
        gateway,
        sandbox,
        // code_interpreter の隔離ティアは chat と同一の admin ポリシー（単一ソース）。
        sandbox_backend: config.chat.sandbox_backend.unwrap_or_default(),
        secrets: secrets.cloned(),
        tabular: Some(Arc::clone(tabular)),
        // skill.invoke の実行時解決（実行主体 ReBAC・fail-closed・#344）。
        skill_artifacts: Some(Arc::clone(artifacts)),
        redis_url: Some(config.session.redis_url.clone()),
        config: config.workflow.clone(),
        self_hosts: config.hooks_host().into_iter().collect(),
        // data ノード・`Shiki.data.*`（Task 15.7）は API と同じ DataStore / FsmStore を共有する。
        data: Arc::clone(data.0),
        fsms: Arc::clone(data.1),
        // agent.invoke の web.search はチャットと同じ検索の設定を使う（BUG-6）。
        web_search: crate::wiring_websearch::wire_websearch(config, http)?,
        registration,
        egress_proxy: egress_proxy.cloned(),
    })
    .await;
    Ok((Some(Arc::new(launcher)), Some(Arc::new(runs))))
}

/// 既定プロバイダ（`llm.backend` 等の単一設定）の接続設定。
fn primary_provider(llm: &api::config::LlmConfig) -> anyhow::Result<llm_gateway::ProviderConfig> {
    Ok(llm_gateway::ProviderConfig {
        display_name: non_empty(llm.display_name.as_deref()),
        kind: provider_kind(llm.backend)?,
        base_url: non_empty(llm.base_url.as_deref()),
        api_key: llm.api_key.clone(),
        user_agent: non_empty(llm.user_agent.as_deref()),
        session_header: non_empty(llm.session_header.as_deref()),
        ..Default::default()
    })
}

/// compose は未設定の変数を空文字で渡すため、空（空白だけを含む）は未指定として扱い、前後の空白を落とす。
fn non_empty(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn wire_help(
    config: &AppConfig,
    search: Option<&Arc<rag::SearchService>>,
) -> anyhow::Result<Option<Arc<rag::help::HelpSearchService>>> {
    let help_embedder: Arc<dyn rag::EmbeddingProvider> = match search {
        Some(search) => search.embedder(),
        None => Arc::new(rag::HttpEmbeddingProvider::new(
            shiki_http_trace::internal_client_builder()
                .timeout(Duration::from_secs(15))
                .default_headers(worker_headers(config)?)
                .build()?,
            &config.rag.worker_base_url,
            &config.rag.embedding_model_version,
        )),
    };
    let help_search =
        rag::help::HelpSearchService::load(config.help.clone(), help_embedder)?.map(Arc::new);
    Ok(help_search)
}

/// 本番未決を含め、PR1 はローカル held 受付だけを配線する。
pub(crate) fn wire_bug_report(
    config: &shiki_bug_report::BugReportConfig,
    db: &sqlx::PgPool,
    authz: &std::sync::Arc<dyn authz::AuthzClient>,
) -> anyhow::Result<Option<std::sync::Arc<shiki_bug_report::BugReportService>>> {
    let retention = shiki_bug_report::retention::Retention::new(db.clone());
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_hours(1));
        loop {
            interval.tick().await;
            if retention.run_batch().await.is_err() {
                tracing::warn!("bug-report retention batch failed");
            }
        }
    });
    if !config.enabled {
        return Ok(None);
    }
    let mut service = shiki_bug_report::BugReportService::new(
        shiki_bug_report::BugReportStore::new(db.clone()),
        authz.clone(),
    );
    if config.backend == shiki_bug_report::BugReportBackend::Github {
        // 直列化 transaction のほかに claim/finish 用の接続が必要。
        if db.options().get_max_connections() < 2 {
            anyhow::bail!("bug_report GitHub delivery requires database.max_connections >= 2");
        }
        // AppConfig::validate と起動時の鍵検証に成功した構成だけを配線する。
        let github = config
            .github
            .clone()
            .ok_or(shiki_bug_report::Error::Invalid)?;
        let version = github.config_version;
        let sink = std::sync::Arc::new(shiki_bug_report::github::GitHubIssueSink::new(github)?);
        service = service.with_github_destination(version);
        let worker =
            shiki_bug_report::delivery::DeliveryWorker::new(db.clone(), authz.clone(), sink);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                if worker.run_batch().await.is_err() {
                    tracing::warn!("bug-report delivery batch failed");
                }
            }
        });
    }
    Ok(Some(std::sync::Arc::new(service)))
}

#[cfg(test)]
mod tests {
    use super::{non_empty, primary_provider, provider_kind};
    use api::config::{LlmBackend, LlmConfig};

    /// TypeSafe System One 互換（判定専用・実験的）は設定の backend 名で選べる（設定に書いたときだけ組まれる）。
    #[test]
    fn the_typesafe_backend_maps_to_its_provider_kind() {
        let b: LlmBackend = serde_json::from_str("\"typesafe_systemone\"").unwrap();
        assert_eq!(
            provider_kind(b).unwrap(),
            llm_gateway::ProviderKind::TypesafeSystemone
        );
        assert!(provider_kind(LlmBackend::Gemini).is_err());
    }

    #[tokio::test]
    async fn bug_report_disabled_and_github_wiring_validate_startup() {
        let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
            return;
        };
        let authz: std::sync::Arc<dyn authz::AuthzClient> = std::sync::Arc::new(
            authz::OpenFgaClient::connect(
                reqwest::Client::new(),
                &authz::OpenFgaConfig {
                    base_url,
                    store_name: format!("bug-report-wiring-{}", uuid::Uuid::new_v4()),
                },
                &serde_json::from_str(include_str!("../../authz/model/authorization-model.json"))
                    .unwrap(),
            )
            .await
            .unwrap(),
        );
        // DB への接続に失敗する構成。起動した worker が外部 HTTP へ到達することはない。
        let db = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:1/shiki")
            .unwrap();
        let mut config = shiki_bug_report::BugReportConfig::default();
        assert!(super::wire_bug_report(&config, &db, &authz)
            .unwrap()
            .is_none());
        config.enabled = true;
        assert!(super::wire_bug_report(&config, &db, &authz)
            .unwrap()
            .is_some());
        config.backend = shiki_bug_report::BugReportBackend::Github;
        assert!(super::wire_bug_report(&config, &db, &authz).is_err());
        config.github = Some(shiki_bug_report::GitHubConfig {
            app_id: 1,
            installation_id: 2,
            owner: "imanect-labs".into(),
            repo: "shiki-test".into(),
            profile: "preview".into(),
            config_version: 1,
            private_key_file: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../app-gateway/tests/fixtures/test_rsa_priv.pem"),
        });
        assert!(super::wire_bug_report(&config, &db, &authz)
            .unwrap()
            .is_some());
        let single = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:1/shiki")
            .unwrap();
        assert_eq!(
            super::wire_bug_report(&config, &single, &authz)
                .err()
                .unwrap()
                .to_string(),
            "bug_report GitHub delivery requires database.max_connections >= 2"
        );
        config.github.as_mut().unwrap().repo = "shiki-platform".into();
        assert!(super::wire_bug_report(&config, &db, &authz).is_err());
    }

    #[test]
    fn primary_provider_carries_display_name() {
        // 既定プロバイダにも表示名を付けられる（#583）。空は未指定（ID の default を出す）。
        let mut llm = LlmConfig {
            backend: LlmBackend::Openai,
            base_url: Some("https://openrouter.ai/api/v1".into()),
            display_name: Some(" OpenRouter ".into()),
            ..Default::default()
        };
        let p = primary_provider(&llm).unwrap();
        assert_eq!(p.label(), "OpenRouter");
        assert_eq!(p.effective_id(), "default");
        llm.display_name = Some(String::new());
        assert_eq!(primary_provider(&llm).unwrap().label(), "default");
    }

    #[test]
    fn empty_or_blank_settings_are_unset_and_values_are_trimmed() {
        assert_eq!(non_empty(None), None);
        assert_eq!(non_empty(Some("")), None);
        assert_eq!(non_empty(Some("  ")), None);
        assert_eq!(
            non_empty(Some(" x-opencode-session\r")).as_deref(),
            Some("x-opencode-session")
        );
    }
}
