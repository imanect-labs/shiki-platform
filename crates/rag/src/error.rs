//! RAG サブシステムのエラー型。

use authz::AuthzError;

#[derive(Debug, thiserror::Error)]
pub enum RagError {
    /// worker のパース失敗（422 の構造化エラー）。握りつぶさず job の last_error に記録する。
    #[error("パース失敗 [{code}]: {detail}")]
    Parse { code: String, detail: String },

    /// worker / Qdrant への HTTP 呼び出し失敗（接続・タイムアウト・5xx）。リトライ対象。
    #[error("HTTP エラー: {0}")]
    Http(#[from] reqwest::Error),

    /// 埋め込みモデル版の不一致（PIT-8 ガード）。設定と worker のモデルを揃えるまで
    /// インジェストを拒否する（インデックス単位で version 固定）。
    #[error("埋め込みモデル版の不一致: 設定={expected} worker={actual}")]
    EmbeddingVersionMismatch { expected: String, actual: String },

    /// worker の非 2xx（422 以外）。一時障害としてリトライする。
    #[error("worker エラー: {0}")]
    Worker(String),

    #[error("ベクタストアエラー: {0}")]
    Vector(String),

    #[error("全文索引エラー: {0}")]
    Fulltext(String),

    #[error("認可エラー: {0}")]
    Authz(#[from] AuthzError),

    #[error("DB エラー: {0}")]
    Db(#[from] sqlx::Error),

    #[error("ジョブキューエラー: {0}")]
    Jobq(#[from] jobq::JobqError),

    #[error("ストレージエラー: {0}")]
    Storage(#[from] storage::StorageError),

    #[error("直列化エラー: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("設定エラー: {0}")]
    Config(String),

    /// 決定的 chunk_id が**別ノード／別テナント**の既存行と衝突した（#817）。
    ///
    /// `on conflict (id) do nothing` のまま黙って欠落させない。node.id は大域 PK なので
    /// 正常系では起きず、再試行しても直らない恒久エラーとして job を失敗させ可視化する。
    #[error("chunk_id が別ノードの既存チャンクと衝突しました: node={node_id} 件数={count}")]
    ChunkIdConflict { node_id: uuid::Uuid, count: i64 },

    /// ファイル以外の検索ソース（構造化データの可視性問い合わせなど・Task 15.8）の失敗。
    /// 材料解決の失敗も含むので一時エラー扱い（fail-closed で検索ごと失敗させる）。
    #[error("検索ソースエラー: {0}")]
    Source(String),

    /// メッセージの tenant_id が文字ポリシー（`authz::TenantId::parse`）に反する。
    /// 再試行しても直らない恒久エラー（DLQ へ送って可視化する）。
    #[error("tenant_id が不正です: {0}")]
    InvalidTenant(String),

    /// 対象の文書が無い。**読めない・存在しない・別 org・削除済みを区別しない**（取りこぼし診断）。
    #[error("対象が見つかりません")]
    NotFound,
}

impl RagError {
    /// エラーの種別（メトリクス・span の属性に使う固定文字列。`Display` の文言は載せない）。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            RagError::Parse { .. } => "parse",
            RagError::Http(_) => "http",
            RagError::EmbeddingVersionMismatch { .. } => "embedding_version_mismatch",
            RagError::Worker(_) => "worker",
            RagError::Vector(_) => "vector",
            RagError::Fulltext(_) => "fulltext",
            RagError::Authz(_) => "authz",
            RagError::Db(_) => "db",
            RagError::Jobq(_) => "jobq",
            RagError::Storage(_) => "storage",
            RagError::Serde(_) => "serde",
            RagError::Config(_) => "config",
            RagError::ChunkIdConflict { .. } => "chunk_id_conflict",
            RagError::Source(_) => "source",
            RagError::InvalidTenant(_) => "invalid_tenant",
            RagError::NotFound => "not_found",
        }
    }

    /// 中身が空（0 バイト）の文書の拒否。worker が空白だけの文書に返すものと同じ code にし、
    /// consumer では文書が原因の拒否（WARN）として扱う。
    pub fn empty_document() -> Self {
        RagError::Parse {
            code: "empty_document".into(),
            detail: "文書が空です".into(),
        }
    }

    /// リトライで回復しうる一時エラーか（consumer のバックオフ/DLQ 判断に使う）。
    ///
    /// パース失敗・版不一致・設定エラーは再試行しても直らない恒久エラー。
    pub fn is_transient(&self) -> bool {
        match self {
            RagError::Http(_)
            | RagError::Worker(_)
            | RagError::Vector(_)
            | RagError::Fulltext(_)
            | RagError::Db(_)
            | RagError::Jobq(_)
            | RagError::Storage(_)
            | RagError::Authz(_)
            | RagError::Source(_) => true,
            RagError::Parse { .. }
            | RagError::EmbeddingVersionMismatch { .. }
            | RagError::Serde(_)
            | RagError::Config(_)
            | RagError::ChunkIdConflict { .. }
            | RagError::InvalidTenant(_)
            | RagError::NotFound => false,
        }
    }

    /// 利用者がアップロードした**文書そのもの**が原因で worker が拒否したなら、その code。
    ///
    /// 壊れた・空・未対応形式・上限超過の文書は想定どおりの失敗で、運用者が直すものではない
    /// （DLQ には送るが ERROR では出さない）。取得失敗・許可外 URL・base64 不正などの
    /// 基盤や設定側の 422 は含めない（こちらは調べるべき障害なので `None`）。
    pub fn document_rejection_code(&self) -> Option<&str> {
        match self {
            RagError::Parse { code, .. } if DOCUMENT_REJECTION_CODES.contains(&code.as_str()) => {
                Some(code)
            }
            _ => None,
        }
    }
}

/// worker（`ingestion-worker/.../parse.py`）の 422 のうち、文書の中身が原因のもの。
const DOCUMENT_REJECTION_CODES: &[&str] = &[
    "parse_failed",
    "empty_document",
    "unsupported_content_type",
    "source_too_large",
];

impl From<ja_tokenizer::Error> for RagError {
    fn from(e: ja_tokenizer::Error) -> Self {
        RagError::Fulltext(e.to_string())
    }
}
