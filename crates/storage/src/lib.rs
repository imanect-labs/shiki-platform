//! shiki-storage — StorageService・ObjectStore（Phase 1 ストレージ基盤）。
//!
//! 設計上の不変条件（docs/design.md §4.2, architecture-invariants）:
//! - **単一チョークポイント**: ファイル/フォルダの全 read/write は [`StorageService`] 経由。
//!   権限（OpenFGA）・監査（[`audit`]）・content-addressing をここで必ず担保する。
//! - **アンビエント権限の禁止**: 全公開メソッドは第 1 引数に `&AuthContext` を取る。
//! - **差し替えはトレイト裏で**: バイトの実体は [`ObjectStore`](object_store::ObjectStore)
//!   トレイト裏（S3 互換実装。GCS は Phase 8）。
//! - **presigned URL 方式**: バイトはクライアント↔オブジェクトストア直転送し、アプリは
//!   presigned URL の発行（認可・監査つき）と server-side メタ操作のみ（PIT-6）。

// #[cfg(test)] のユニットテストは本番コードのみ厳格化する pedantic/安全系 lint を許容する。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::pedantic,
        clippy::cognitive_complexity
    )
)]

pub mod audit;
pub mod audit_action;
pub mod audit_chain;
pub mod audit_retention;
pub mod audit_view;
pub mod blob_storage;
pub mod content_address;
pub mod db_tenant;
pub mod directory;
pub mod error;
pub mod event;
pub mod expiry_timer;
pub mod folder_change_gc;
pub mod indexing;
pub mod model;
pub mod naming;
pub mod object_store;
pub mod outbox_gc;
pub mod pool_router;
pub mod service;
mod span_err;
pub mod tenant;
pub mod tenant_scope;
pub mod trash_retention;
pub mod tuple_commit;
pub mod upload_gc_timer;

pub use directory::{
    escape_like, DirectoryEntry, DirectoryPage, DirectoryRole, DirectoryRolePage, DirectoryStore,
    DirectoryUser, PrincipalProfile, ShareProfiles, DEFAULT_SEARCH_LIMIT,
};
pub use error::StorageError;
pub use event::{OutboxEvent, WriteOp};
pub use indexing::{IndexerStorage, NodeSnapshot, CONTENT_VERSION_SQL};
pub use model::{
    ChildPage, ChildSort, ChildSortKey, Crumb, DownloadTicket, FileVersion, GeneralAccessLevel,
    Node, NodeKind, ShareEntry, ShareLink, ShareLinkGrant, ShareRole, ShareState, ShareTarget,
    SharedPage, SharedPosition, UploadTicket,
};
pub use naming::{numbered_name, OnNameTaken, MAX_NUMBERED_NAME};
pub use object_store::{ObjectStore, ObjectStoreError, S3Config, S3ObjectStore};
pub use pool_router::PoolRouter;
pub use service::{
    backfill_direct_shares, named_scan_sql, redo_direct_share_backfill, shared_scan_sql,
    spawn_direct_share_backfill, sync_direct_shares, ChangesFrom, DirectShareBackfill,
    FolderChange, FolderChangeKind, FolderChangesPage, NodeLabel, OrgTemplate, OrgTemplateDraft,
    OrgTemplateKind, RevertOutcome, StorageService, WriteAtOutcome, FOLDER_CHANGES_MAX_LIMIT,
    FOLDER_CHANGE_RETENTION_DAYS, MAX_NODE_LABELS, MAX_TEMPLATE_DESCRIPTION, MAX_TEMPLATE_PREVIEW,
    MAX_TEMPLATE_TITLE, NODE_SCAN_MAX_CHECKS, SHARED_SCAN_CHUNK, SHARED_SCAN_MAX_CHECKS,
};
pub use tenant::{Tenant, TenantPlacement, TenantStatus, TenantStore};
