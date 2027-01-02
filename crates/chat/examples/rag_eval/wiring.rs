//! 評価に使う依存の配線（shiki-server の `wire_rag` と同じ部品を、評価用の接続先で組む）。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::{AuthContext, AuthzClient, OpenFgaClient, OpenFgaConfig, Principal, Relation};
use rag::{
    HttpDocumentParser, HttpEmbeddingProvider, HttpReranker, PipelineDeps, QdrantVectorStore,
    QueryHashKey, SearchService, TantivyFulltext,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use storage::audit::AuditRecorder;
use storage::{
    IndexerStorage, ObjectStore, ObjectStoreError, S3Config, S3ObjectStore, StorageService,
};
use uuid::Uuid;

use crate::settings::Settings;
use crate::BoxError;

/// 評価用の組織と利用者（テナントは実行ごとに新しく作る）。
const ORG: &str = "rag-eval";
const USER: &str = "evaluator";

pub(crate) struct Env {
    pub pool: PgPool,
    /// 評価用ユーザー本人。書き込み・読み出し・診断はすべてこれで行う。
    pub ctx: AuthContext,
    pub storage: StorageService,
    pub search: SearchService,
    pub pipeline: Arc<PipelineDeps>,
}

/// CLI から書き込み、worker には別ホスト名で読ませるための ObjectStore。
///
/// CLI はホストから RustFS に繋ぐ（`localhost:9000`）が、compose 網内の worker は `rustfs:9000`
/// でしか届かない。presigned URL はホスト名ごと署名されるため、worker に渡す内部向け URL だけ
/// worker から見えるエンドポイントで署名し、それ以外の操作はすべて CLI 側のストアに任せる。
struct SplitEndpointStore {
    local: S3ObjectStore,
    for_worker: S3ObjectStore,
}

#[async_trait]
impl ObjectStore for SplitEndpointStore {
    async fn ensure_bucket(&self) -> Result<(), ObjectStoreError> {
        self.local.ensure_bucket().await
    }
    async fn presign_put(
        &self,
        key: &str,
        ttl: Duration,
        len: i64,
    ) -> Result<String, ObjectStoreError> {
        self.local.presign_put(key, ttl, len).await
    }
    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
        filename: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<String, ObjectStoreError> {
        self.local
            .presign_get(key, ttl, filename, content_type)
            .await
    }
    async fn presign_get_internal(
        &self,
        key: &str,
        ttl: Duration,
    ) -> Result<String, ObjectStoreError> {
        self.for_worker.presign_get_internal(key, ttl).await
    }
    async fn read_and_hash(&self, key: &str) -> Result<(String, u64), ObjectStoreError> {
        self.local.read_and_hash(key).await
    }
    async fn put_object(
        &self,
        key: &str,
        bytes: Vec<u8>,
        ct: &str,
    ) -> Result<(), ObjectStoreError> {
        self.local.put_object(key, bytes, ct).await
    }
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        self.local.get_object(key).await
    }
    async fn exists(&self, key: &str) -> Result<bool, ObjectStoreError> {
        self.local.exists(key).await
    }
    async fn copy(&self, src_key: &str, dst_key: &str) -> Result<(), ObjectStoreError> {
        self.local.copy(src_key, dst_key).await
    }
    async fn delete(&self, key: &str) -> Result<(), ObjectStoreError> {
        #[expect(
            clippy::disallowed_methods,
            reason = "評価用のストアの包みが、そのまま渡す"
        )]
        self.local.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        continuation: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ObjectStoreError> {
        self.local.list_prefix(prefix, continuation).await
    }
    async fn delete_batch(&self, keys: &[String]) -> Result<(), ObjectStoreError> {
        #[expect(
            clippy::disallowed_methods,
            reason = "評価用のストアの包みが、そのまま渡す"
        )]
        self.local.delete_batch(keys).await
    }
}

fn s3(settings: &Settings, endpoint: &str) -> S3ObjectStore {
    S3ObjectStore::new(&S3Config {
        internal_endpoint: endpoint.to_owned(),
        public_endpoint: endpoint.to_owned(),
        bucket: settings.s3_bucket.clone(),
        access_key: settings.s3_access_key.clone(),
        secret_key: settings.s3_secret_key.clone(),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    })
}

fn user_ctx(tenant: &str) -> Result<AuthContext, BoxError> {
    Ok(AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: USER.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        ORG.into(),
        authz::TenantId::parse(tenant)?,
    ))
}

/// 接続し、新しい評価用テナントに利用者を組織のメンバーとして登録する。
pub(crate) async fn connect(settings: &Settings, index_dir: &Path) -> Result<Env, BoxError> {
    crate::preflight::check_worker_models(settings).await?;
    crate::preflight::ensure_database(&settings.database_url).await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&settings.database_url)
        .await
        .map_err(|e| format!("Postgres に接続できません（RAG_EVAL_DATABASE_URL）: {e}"))?;
    // 印のある（評価が作った）DB だけがここに来る（`ensure_database`）。
    sqlx::migrate!("../../migrations").run(&pool).await?;

    let fga = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url: settings.openfga_url.clone(),
            store_name: settings.openfga_store.clone(),
        },
        &authz::model::default_model(),
    )
    .await
    .map_err(|e| format!("OpenFGA に接続できません（RAG_EVAL_OPENFGA_URL）: {e}"))?;
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);

    let ctx = user_ctx(&format!(
        "rag-eval-{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ))?;
    authz
        .write_tuple(
            &ctx.subject(),
            Relation::Member,
            &ctx.ns().organization(ORG),
        )
        .await?;

    let store: Arc<dyn ObjectStore> = Arc::new(SplitEndpointStore {
        local: s3(settings, &settings.s3_endpoint),
        for_worker: s3(settings, &settings.s3_worker_endpoint),
    });
    store
        .ensure_bucket()
        .await
        .map_err(|e| format!("RustFS に接続できません（RAG_EVAL_S3_ENDPOINT）: {e}"))?;
    let storage = StorageService::new(
        pool.clone(),
        Arc::clone(&store),
        Arc::clone(&authz),
        Duration::from_mins(5),
        Duration::from_mins(15),
        64 * 1024 * 1024,
    );

    let headers = rag::worker_auth_headers(Some(&settings.worker_token))?;
    let worker_http = |timeout: Duration| {
        reqwest::Client::builder()
            .timeout(timeout)
            .default_headers(headers.clone())
            .build()
    };
    let rag_http = worker_http(Duration::from_mins(1))?;
    let parse_http = worker_http(Duration::from_mins(10))?;
    let qdrant_http = reqwest::Client::builder()
        .timeout(Duration::from_mins(1))
        .build()?;
    let cfg = settings.rag.clone();
    let parser = Arc::new(HttpDocumentParser::new(parse_http, &settings.worker_url));
    let embedder = Arc::new(HttpEmbeddingProvider::new(
        rag_http.clone(),
        &settings.worker_url,
        &cfg.embedding_model_version,
    ));
    let reranker = Arc::new(
        HttpReranker::new(rag_http, &settings.worker_url).expect_model(&cfg.relevance_model),
    );
    let vector = Arc::new(
        QdrantVectorStore::new(
            qdrant_http,
            &settings.qdrant_url,
            &cfg.embedding_model_version,
        )
        .with_api_key(Some(&settings.qdrant_api_key))?,
    );
    let fulltext = Arc::new(TantivyFulltext::with_limits(
        index_dir,
        cfg.tantivy_limits(),
    ));

    let pipeline = Arc::new(PipelineDeps {
        pool: pool.clone(),
        config: cfg.clone(),
        parser,
        embedder: Arc::clone(&embedder) as _,
        vector: Arc::clone(&vector) as _,
        fulltext: Arc::clone(&fulltext) as _,
        indexer_storage: Arc::new(IndexerStorage::new(pool.clone(), store)),
    });
    // 監査の検索語ハッシュ鍵は実行ごとの使い捨て（評価の監査行を他と突き合わせない）。
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let search = SearchService::new(
        pool.clone(),
        rag::RagConfig {
            query_hash_key: Some(QueryHashKey::try_from(key)?),
            ..cfg
        },
        embedder,
        reranker,
        vector,
        fulltext,
        authz,
        AuditRecorder::new(pool.clone()),
    );
    Ok(Env {
        pool,
        ctx,
        storage,
        search,
        pipeline,
    })
}
