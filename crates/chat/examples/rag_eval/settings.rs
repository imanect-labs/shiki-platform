//! 接続先と評価の設定（環境変数）。既定値は `deploy/compose` の開発用の値。
//!
//! | 環境変数 | 既定値 |
//! |---|---|
//! | `RAG_EVAL_DATABASE_URL` | `postgres://postgres:postgres@localhost:5432/shiki_rag_eval`（無ければ評価専用として作る。評価が作っていない DB では動かない） |
//! | `RAG_EVAL_OPENFGA_URL` | `http://localhost:8082` |
//! | `RAG_EVAL_OPENFGA_STORE` | `shiki-rag-eval` |
//! | `RAG_EVAL_QDRANT_URL` / `RAG_EVAL_QDRANT_API_KEY` | `http://localhost:6333` / `shiki-qdrant-dev-key` |
//! | `RAG_EVAL_WORKER_URL` / `RAG_EVAL_WORKER_TOKEN` | `http://localhost:8000` / `shiki-worker-dev-token` |
//! | `RAG_EVAL_S3_ENDPOINT` | `http://localhost:9000`（CLI が書き込む先） |
//! | `RAG_EVAL_S3_WORKER_ENDPOINT` | `http://rustfs:9000`（worker が取りに行く presigned URL のホスト） |
//! | `RAG_EVAL_S3_BUCKET` / `RAG_EVAL_S3_ACCESS_KEY` / `RAG_EVAL_S3_SECRET_KEY` | `shiki-rag-eval` / `minioadmin` / `minioadmin` |
//! | `RAG_EVAL_EMBEDDING_MODEL` | `cl-nagoya/ruri-v3-30m`（worker の `EMBED_MODEL` と揃える） |
//! | `RAG_EVAL_RERANK_MODEL` | `hotchpotch/japanese-reranker-cross-encoder-xsmall-v1`（worker の `RERANK_MODEL`） |
//! | `RAG_EVAL_MIN_RERANK_SCORE` | 未設定（足切りなし） |
//! | `RAG_EVAL_RERANK_POOL` / `RAG_EVAL_TOP_K` | `16` / `5` |
//! | `RAG_EVAL_INGEST_TIMEOUT_SECS` | `1800` |

use rag::chunker::ChunkParams;
use rag::RagConfig;

use crate::BoxError;

/// `RAG_EVAL=1` のときだけ動く（`DATA_BENCH=1` と同じ流儀）。
pub(crate) fn enabled() -> bool {
    std::env::var("RAG_EVAL").is_ok_and(|v| v == "1")
}

fn var(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn parsed<T: std::str::FromStr>(name: &str, default: &str) -> Result<T, BoxError> {
    var(name, default)
        .parse()
        .map_err(|_| format!("{name} を解釈できません").into())
}

pub(crate) struct Settings {
    pub database_url: String,
    pub openfga_url: String,
    pub openfga_store: String,
    pub qdrant_url: String,
    pub qdrant_api_key: String,
    pub worker_url: String,
    pub worker_token: String,
    pub s3_endpoint: String,
    pub s3_worker_endpoint: String,
    pub s3_bucket: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub top_k: u32,
    pub ingest_timeout_secs: u64,
    /// 検索・取り込みに渡す設定（埋め込みモデル・リランカ・下限・rerank_pool）。
    pub rag: RagConfig,
}

impl Settings {
    pub(crate) fn from_env() -> Result<Self, BoxError> {
        let min_rerank_score = match std::env::var("RAG_EVAL_MIN_RERANK_SCORE") {
            Ok(v) if !v.is_empty() => Some(
                v.parse::<f32>()
                    .map_err(|_| "RAG_EVAL_MIN_RERANK_SCORE を解釈できません")?,
            ),
            _ => None,
        };
        let top_k: u32 = parsed("RAG_EVAL_TOP_K", "5")?;
        let rag = RagConfig {
            enabled: true,
            embedding_model_version: var("RAG_EVAL_EMBEDDING_MODEL", "cl-nagoya/ruri-v3-30m"),
            relevance_model: var(
                "RAG_EVAL_RERANK_MODEL",
                "hotchpotch/japanese-reranker-cross-encoder-xsmall-v1",
            ),
            rerank_pool: parsed("RAG_EVAL_RERANK_POOL", "16")?,
            min_rerank_score,
            max_top_k: RagConfig::default().max_top_k.max(top_k as usize),
            ..RagConfig::default()
        };
        Ok(Settings {
            database_url: var(
                "RAG_EVAL_DATABASE_URL",
                "postgres://postgres:postgres@localhost:5432/shiki_rag_eval",
            ),
            openfga_url: var("RAG_EVAL_OPENFGA_URL", "http://localhost:8082"),
            openfga_store: var("RAG_EVAL_OPENFGA_STORE", "shiki-rag-eval"),
            qdrant_url: var("RAG_EVAL_QDRANT_URL", "http://localhost:6333"),
            qdrant_api_key: var("RAG_EVAL_QDRANT_API_KEY", "shiki-qdrant-dev-key"),
            worker_url: var("RAG_EVAL_WORKER_URL", "http://localhost:8000"),
            worker_token: var("RAG_EVAL_WORKER_TOKEN", "shiki-worker-dev-token"),
            s3_endpoint: var("RAG_EVAL_S3_ENDPOINT", "http://localhost:9000"),
            s3_worker_endpoint: var("RAG_EVAL_S3_WORKER_ENDPOINT", "http://rustfs:9000"),
            s3_bucket: var("RAG_EVAL_S3_BUCKET", "shiki-rag-eval"),
            s3_access_key: var("RAG_EVAL_S3_ACCESS_KEY", "minioadmin"),
            s3_secret_key: var("RAG_EVAL_S3_SECRET_KEY", "minioadmin"),
            top_k,
            ingest_timeout_secs: parsed("RAG_EVAL_INGEST_TIMEOUT_SECS", "1800")?,
            rag,
        })
    }

    /// 結果の先頭行に載せる、この実行の検索・取り込みの設定（接続先・秘密は載せない）。
    pub(crate) fn config_line(&self, tenant: &str) -> serde_json::Value {
        let chunk = ChunkParams::default();
        serde_json::json!({
            "type": "config",
            "tenant": tenant,
            "embedding_model": self.rag.embedding_model_version,
            "reranker": self.rag.relevance_model,
            // f32 をそのまま載せると 0.6 が 0.6000000238… になるので、指定した桁に丸めて載せる。
            "min_rerank_score": self
                .rag
                .min_rerank_score
                .map(|s| (f64::from(s) * 1e6).round() / 1e6),
            "rerank_pool": self.rag.rerank_pool,
            "top_k": self.top_k,
            "chunk": {
                "max_leaf_chars": chunk.max_leaf_chars,
                "max_parent_chars": chunk.max_parent_chars,
            },
        })
    }
}
