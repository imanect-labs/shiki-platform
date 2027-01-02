//! ミニアプリ／業務アプリ基盤（Phase 9 Task 9.1 / 9.13a）。
//!
//! コードベース・ミニアプリ（B）のマニフェスト・語彙照合検証・汎用レジストリ（不変 publish）。
//! マニフェストは `artifact(kind=mini_app_code)` として A（宣言的）と同一の version＋ReBAC＋
//! 監査枠に乗る。要求スコープ/ツールは閉じた語彙（[`authz::CapabilityScope`] /
//! [`agent_core::ToolName`]）へ照合し、実在しない権限名を拒否する（ハルシネーション境界）。

mod bundle;
mod client_repair;
mod function_failure;
mod function_http;
mod function_status;
mod functions;
mod install;
mod install_ops;
mod install_request;
mod manifest;
mod registry;
mod registry_listing;
mod sign;
mod skill_catalog_queries;
mod skill_import;
mod skill_install;
mod store;
mod table_roles;
mod trusted_key;
mod usage;
mod validate;
mod yank;

pub use bundle::{BundleStore, MAX_BUNDLE_BYTES};
pub use client_repair::ClientRepairProgress;
pub use function_failure::FunctionFailure;
pub use function_status::{AppFunctionFailure, FunctionFailureStore, FunctionTrigger};
pub use functions::{
    egress_allowed, FunctionActor, FunctionInvocation, FunctionOutcome, FunctionRunner,
};
pub use install::{InstallRequest, InstallService, Installed};
pub use install_ops::next_cron_run_after;
pub use install_request::{
    normalize_request_text, AppInstallRequest, InstallDecision, InstallRequestCounts,
    InstallRequestStatus, ALREADY_DECIDED, ALREADY_INSTALLED, MAX_REQUEST_TEXT,
};
pub use manifest::{
    Budget, CronEntry, FrontendBundle, ManifestTable, MiniAppManifest, ServerSpec, TrustTier,
};
pub use registry::{NewRegistryEntry, Registry, RegistryEntry};
pub use registry_listing::{
    AppListing, ListingBody, ListingBudget, ListingField, ListingSchedule, ListingTable,
};
pub use sign::{sign_digest, sign_manifest, verify_digest_signature, verify_manifest_signature};
pub use skill_install::{InstalledSkillSummary, SkillInstallService, SkillInstallation};
pub use store::{manifest_digest, registry_signing_digest, value_digest, MiniAppCodeStore};
pub use table_roles::{
    AppTable, AppTableAccess, AppTableRoles, AppTableRolesChange, MAX_TABLE_ROLE_CHANGES,
};
pub use trusted_key::{TrustedKey, TrustedKeyStore};
pub use usage::{AppUsage, AppUsageStore};
pub use validate::validate_manifest;

/// 公開を取り下げた版をインストールしようとしたときの文言（利用者に見せる・GAP-69b）。
///
/// [`InstallService::install`] と [`SkillInstallService::install`] は、取り下げた版にこの文言の
/// [`AppPlatformError::Conflict`] を返す。api はこの文言の 409 だけを、`yanked` の code と文言つきで返す（ほかの 409 の
/// 文言は内部の詳細を含みうるので返さない）。文言はここだけに書く。
pub const YANKED_VERSION: &str = "この版は公開が取り下げられたため、インストールできません。";

/// ミニアプリ基盤のエラー。
#[derive(Debug, thiserror::Error)]
pub enum AppPlatformError {
    #[error("対象が見つかりません")]
    NotFound,
    #[error("権限がありません")]
    Forbidden,
    #[error("不正な入力: {0}")]
    Invalid(String),
    #[error("競合しています: {0}")]
    Conflict(String),
    #[error("内部エラー: {0}")]
    Internal(String),
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn map_db(e: sqlx::Error) -> AppPlatformError {
    AppPlatformError::Internal(format!("db: {e}"))
}

/// script のコンパイルの誤り。混雑などソースと関係ない失敗は、作成者の誤り（`Invalid`）にしない。
pub(crate) fn map_compile(what: &str, e: &script_runtime::CompileError) -> AppPlatformError {
    let message = format!("{what}: {e}");
    match e {
        script_runtime::CompileError::Unavailable(_) => AppPlatformError::Internal(message),
        _ => AppPlatformError::Invalid(message),
    }
}

impl From<data::DataError> for AppPlatformError {
    fn from(e: data::DataError) -> Self {
        use data::DataError;
        match e {
            DataError::NotFound => AppPlatformError::NotFound,
            DataError::Forbidden | DataError::FieldUnavailable => AppPlatformError::Forbidden,
            DataError::Invalid(m) => AppPlatformError::Invalid(m),
            DataError::InvalidInput(e) => AppPlatformError::Invalid(e.message().to_string()),
            DataError::Gone(m) => AppPlatformError::Conflict(m),
            e @ (DataError::Conflict(_)
            | DataError::RevConflict { .. }
            | DataError::UniqueViolation { .. }
            | DataError::NameTaken
            | DataError::DerivedRecomputing { .. }) => {
                AppPlatformError::Conflict(e.conflict_detail().unwrap_or_default())
            }
            e @ (DataError::IndexPreparing { .. }
            | DataError::IndexApprovalRequired { .. }
            | DataError::ReadOverloaded
            | DataError::ReadTimeout) => AppPlatformError::Conflict(e.to_string()),
            // 受付制御（重すぎるクエリ）: 文言は固定（推定値を含まない・PIT-75）。
            e @ DataError::QueryTooExpensive { .. } => AppPlatformError::Invalid(e.to_string()),
            // 入口での拒否（資源上限・部分集合外）。
            DataError::Rejected(r) => AppPlatformError::Invalid(r.message),
            DataError::Internal(m) | DataError::AuthzUnavailable(m) => {
                AppPlatformError::Internal(m)
            }
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn map_artifact(e: artifact::ArtifactError) -> AppPlatformError {
    use artifact::ArtifactError as AE;
    match e {
        // 公開していない版（ミニアプリの下書き・D-16）は、コードのアプリの面からは見つからないのと同じ。
        AE::NotFound | AE::NotPublished { .. } => AppPlatformError::NotFound,
        AE::Forbidden => AppPlatformError::Forbidden,
        AE::Invalid(m) => AppPlatformError::Invalid(m),
        AE::Conflict(r) => AppPlatformError::Conflict(r.to_string()),
        AE::Internal(m) => AppPlatformError::Internal(format!("artifact: {m}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artifact::ArtifactError as AE;

    /// 作成者が直す誤りだけを `Invalid` にし、混雑などは `Internal` にする。
    #[test]
    fn compile_errors_blame_the_author_only_for_the_source() {
        use script_runtime::CompileError;

        let too_complex = map_compile("コード", &CompileError::TooComplex);
        assert!(
            matches!(&too_complex, AppPlatformError::Invalid(m) if m.starts_with("コード: ")),
            "{too_complex:?}"
        );
        let busy = map_compile("コード", &CompileError::Unavailable("混雑".into()));
        assert!(
            matches!(&busy, AppPlatformError::Internal(m) if m.contains("混雑")),
            "{busy:?}"
        );
    }

    /// スキルの script の誤りは、その script の名前を言う（shell script は対象にしない）。
    #[test]
    fn broken_skill_scripts_are_named() {
        let body = |scripts: serde_json::Value| -> gui::SkillBody {
            serde_json::from_value(serde_json::json!({
                "description": "d", "instructions": "i", "scripts": scripts,
            }))
            .unwrap()
        };
        let good = serde_json::json!({
            "path": "scripts/a.shiki", "kind": "shiki", "source": "function main() { return 1; }",
        });
        let shell = serde_json::json!({
            "path": "scripts/b.sh", "kind": "shell", "source": "echo hi",
        });
        let broken = serde_json::json!({
            "path": "scripts/c.shiki", "kind": "shiki", "source": "function main( { return }",
        });
        skill_install::compile_shiki_scripts(&body(serde_json::json!([good, shell]))).unwrap();
        let err =
            skill_install::compile_shiki_scripts(&body(serde_json::json!([good, shell, broken])))
                .unwrap_err();
        assert!(
            matches!(&err, AppPlatformError::Invalid(m) if m.contains("'scripts/c.shiki'")),
            "{err:?}"
        );
    }

    #[test]
    fn artifact_errors_map_by_kind() {
        assert!(matches!(
            map_artifact(AE::NotFound),
            AppPlatformError::NotFound
        ));
        assert!(matches!(
            map_artifact(AE::Forbidden),
            AppPlatformError::Forbidden
        ));
        assert!(matches!(
            map_artifact(AE::Invalid("x".into())),
            AppPlatformError::Invalid(_)
        ));
        assert!(matches!(
            map_artifact(AE::Conflict(artifact::ConflictReason::NameTaken {
                kind: artifact::ArtifactKind::MiniAppCode
            })),
            AppPlatformError::Conflict(_)
        ));
        // Internal は原文脈を残してラップする。
        let mapped = map_artifact(AE::Internal("boom".into()));
        assert!(matches!(&mapped, AppPlatformError::Internal(m) if m.contains("boom")));
    }

    #[test]
    fn db_error_maps_to_internal() {
        let mapped = map_db(sqlx::Error::RowNotFound);
        assert!(matches!(mapped, AppPlatformError::Internal(_)));
        // ユーザー可読メッセージが付く。
        assert!(!mapped.to_string().is_empty());
    }
}
