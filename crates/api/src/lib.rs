//! shiki-api — axum HTTP サーバ（API / SSE / OpenAPI）。
//!
//! Phase 0 では設定ローダ・ヘルスチェック・OIDC 認証・OpenFGA 認可・`GET /me`・
//! OTel 計装の縦の最小貫通を提供する。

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

pub mod config;
pub mod data_refs;
pub mod directory_admin;
pub mod error;
pub mod error_body;
pub mod extract;
pub mod health;
pub mod insights;
pub mod keycloak_account;
pub mod keycloak_admin;
pub mod membership_reconcile;
pub mod messaging_runtime;
pub mod middleware;
pub mod miniapp_install;
pub mod oidc;
pub mod openapi;
pub mod openapi_messaging;
pub mod routes;
pub mod server;
pub mod session;
pub mod skill_catalog;
pub mod state;
pub mod telemetry;
pub mod workflow_catalog;
pub mod workflow_directory;
pub mod workflow_runtime;
pub mod workflow_semantics_audit;

pub use server::build_router;
pub use state::AppState;
