//! shiki-rag — permission-aware RAG（インジェスト＋検索・Phase 2）。
//!
//! 正本設計: docs/design.md §4.3。要点:
//! - **二段 authz**: pre-filter（authz_tags ∩ 可読集合・PIT-1 (b) 権限定義オブジェクト方式）
//!   ＋ post-filter（OpenFGA file 粒度検証）。片方が壊れても権限を守る。
//! - **テナント分離**: Qdrant は payload `tenant_id` を無条件 AND、Tantivy は
//!   index-per-tenant。authz_tags とは独立の防壁。
//! - **差し替え点**: [`DocumentParser`] / [`EmbeddingProvider`] / [`Reranker`] /
//!   `VectorStore` / `FulltextIndex` はトレイト裏（クラウド/オンプレ差はここで吸収）。
//! - 公開トレイトの第一引数は `&AuthContext`。
//! - **構造化データのレコード（Task 15.8 スパイク）**: 候補の出所を [`SourceRef`] で多型化し、
//!   post-filter をレコードへ一般化した（[`record_source`]・テーブルごとに可視性クエリ 1 本・
//!   OpenFGA のタプルを増やさない）。ファイル検索の経路は変えていない。

pub mod admin;
pub mod anchor;
pub mod audit_trail;
pub mod authz_filter;
pub mod chunker;
pub mod config;
pub mod diagnose_types;
pub mod embedding;
pub mod error;
pub mod fulltext;
pub mod fulltext_tantivy;
pub mod fusion;
pub mod parser;
pub mod parser_http;
pub mod pipeline;
pub mod quality;
pub mod query_key;
pub mod record_source;
pub mod rerank;
pub mod search;
pub mod search_log;
pub mod search_log_marks;
pub mod search_observe;
pub mod search_outcome;
pub mod search_types;
pub mod store;
mod telemetry;
pub mod types;
pub mod vector_qdrant;
pub mod vector_store;

pub use admin::RagAdmin;
pub use anchor::{Anchor, BoxOrigin, PageBox, TextQuote};
pub use audit_trail::AuditTrail;
pub use config::RagConfig;
pub use diagnose_types::{
    DiagnoseRequest, DiagnoseStage, FusionDiagnosis, IndexDiagnosis, ReadableDiagnosis,
    RerankDiagnosis, RetrievalDiagnosis, SearchDiagnosis,
};
pub use embedding::{EmbedInput, EmbedResponse, EmbeddingProvider, HttpEmbeddingProvider};
pub use error::RagError;
pub use fulltext::{FulltextDoc, FulltextIndex};
pub use fulltext_tantivy::{tenant_index_exists, TantivyFulltext, TantivyLimits};
pub use parser::{DocumentParser, ParseRequest, ParseSource};
pub use parser_http::{worker_auth_headers, HttpDocumentParser};
pub use pipeline::{spawn_pipeline, IngestMessage, PipelineDeps, RAG_INGEST_QUEUE};
pub use query_key::QueryHashKey;
pub use record_source::{
    post_filter_sources, readable_tables, record_authz_tag, record_results, AllowedCandidate,
    RecordProjection, RecordVisibility, SourceCandidate, SourcePostFilterOutcome, SourceRef,
    VisibleRecords,
};
pub use rerank::{HttpReranker, Reranker};
pub use search::{
    BackfillState, BackfillStatus, Cursor, DiagnoseOutcome, DocRead, DocReadPage, FileDiagnosis,
    IndexState, MissStage, NotIndexable, ReadFrom, ReadSource, ReindexOutcome, Reread,
    SearchIngestStatus, SearchOutput, SearchService, DEFAULT_READ_CHARS, MAX_DIAGNOSE_FILES,
    MAX_READ_CHARS, MAX_TEXT_CHARS, WAITING_COUNT_CAP,
};
pub use search_log::{SearchCaller, SearchLog, SearchLogEntry, SearchLogRow, ZeroReason};
pub use search_log_marks::AnswerMarks;
// 理由の列挙は `search_log::ZeroReason`（記録の列）と名前が重なるので、モジュール経由で使う。
pub use search_observe::SearchSource;
pub use search_outcome::{Outcome, SearchOutcome};
pub use search_types::{
    DocBlock, DocBlocksPage, DocChunk, DocChunksPage, DocChunksQuality, IngestSkip,
    RecordSearchResult, Relevance, SearchDebug, SearchHit, SearchMode, SearchRequest,
    SearchResponse, SearchResult, SearchScope, StageTimings,
};
pub use vector_qdrant::QdrantVectorStore;
pub use vector_store::{ChunkPoint, PreFilter, ScoredChunk, VectorSearch, VectorStore};

pub mod help;
