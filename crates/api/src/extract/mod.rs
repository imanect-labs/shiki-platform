//! axum extractor 群（Principal / AuthContext）。

pub mod auth_context;
pub mod deadline;
pub mod principal;
pub mod session_token;
pub mod trace_id;

pub use auth_context::AuthContextExt;
pub(crate) use auth_context::{
    group_layout, org_of_groups, resolve_org, resolve_tenant_id, validate_tenant_id, OrgId,
    TenantId, DEFAULT_ORG,
};
pub use deadline::DeadlineExt;
pub use principal::AuthPrincipal;
pub use session_token::SessionAccessToken;
pub use trace_id::{TraceId, TraceIdExt};
