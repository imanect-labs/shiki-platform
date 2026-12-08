//! ヘルスチェック（docs/roadmap phase-0 Task 0.3）。
//!
//! - `/healthz`: liveness。依存に触れず常に 200。
//! - `/readyz`: readiness。Postgres 疎通を確認し、断時は 503。
//! - `/version`: 動いているイメージのコミットとビルド日時（認証不要）。

use std::sync::LazyLock;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Serialize;

use crate::state::AppState;

/// liveness プローブ。
pub async fn healthz() -> StatusCode {
    StatusCode::OK
}

/// readiness プローブ。Postgres に `SELECT 1` を投げて疎通確認する。
pub async fn readyz(State(state): State<AppState>) -> StatusCode {
    match state.db.ping().await {
        Ok(()) => StatusCode::OK,
        Err(err) => {
            tracing::warn!(error = %err, "readyz: Postgres 疎通に失敗");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

/// イメージのビルド時に埋め込むコミット（完全 SHA）の環境変数。
pub const BUILD_COMMIT_ENV: &str = "SHIKI_BUILD_COMMIT";
/// イメージのビルド日時（RFC 3339）の環境変数。
pub const BUILD_TIME_ENV: &str = "SHIKI_BUILD_TIME";

/// `/version` の本文。値はイメージのビルド時に埋め込んだもので、無ければ `null`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// ビルドしたコミットの完全 SHA（40 桁の小文字 16 進）。
    pub commit: Option<String>,
    /// ビルド日時（UTC・RFC 3339、秒まで）。
    pub built_at: Option<String>,
}

impl BuildInfo {
    /// 生の値から組む。**形の検査に通らない値は捨てる**（環境変数の中身をそのまま外へ返さない）。
    pub fn from_raw(commit: Option<&str>, built_at: Option<&str>) -> Self {
        let commit = commit
            .map(str::trim)
            .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase);
        let built_at = built_at
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t.trim()).ok())
            .map(|t| {
                t.with_timezone(&chrono::Utc)
                    .format("%Y-%m-%dT%H:%M:%SZ")
                    .to_string()
            });
        BuildInfo { commit, built_at }
    }

    fn from_env() -> Self {
        // 空は「埋め込まれていない」（ARG の既定値）なので警告しない。
        let read = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let commit = read(BUILD_COMMIT_ENV);
        let built_at = read(BUILD_TIME_ENV);
        let info = Self::from_raw(commit.as_deref(), built_at.as_deref());
        if commit.is_some() && info.commit.is_none() {
            tracing::warn!(
                "{BUILD_COMMIT_ENV} が 40 桁の 16 進ではないため /version では null にします"
            );
        }
        if built_at.is_some() && info.built_at.is_none() {
            tracing::warn!("{BUILD_TIME_ENV} が RFC 3339 ではないため /version では null にします");
        }
        info
    }
}

/// 起動後に変わらないので 1 回だけ読む。
static BUILD_INFO: LazyLock<BuildInfo> = LazyLock::new(BuildInfo::from_env);

/// 動いているイメージのコミットとビルド日時を返す（認証不要・キャッシュさせない）。
pub async fn version() -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(BUILD_INFO.clone()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "cd5b0510123456789abcdef0123456789abcdef0";

    #[test]
    fn build_info_keeps_well_formed_values() {
        let info = BuildInfo::from_raw(Some(SHA), Some("2026-12-01T12:00:00+09:00"));
        assert_eq!(info.commit.as_deref(), Some(SHA));
        // UTC に正規化する。
        assert_eq!(info.built_at.as_deref(), Some("2026-12-01T03:00:00Z"));
        let upper = BuildInfo::from_raw(Some(&SHA.to_ascii_uppercase()), None);
        assert_eq!(upper.commit.as_deref(), Some(SHA));
    }

    #[test]
    fn build_info_drops_missing_or_malformed_values() {
        assert_eq!(
            BuildInfo::from_raw(None, None),
            BuildInfo {
                commit: None,
                built_at: None
            }
        );
        // 短縮 SHA・16 進以外・余計な中身（ブランチ名や秘密が紛れても返さない）は捨てる。
        for bad in [
            "",
            "cd5b051",
            "zz5b0510123456789abcdef0123456789abcdef0",
            "main",
            "cd5b0510123456789abcdef0123456789abcdef0 secret",
        ] {
            assert_eq!(BuildInfo::from_raw(Some(bad), None).commit, None, "{bad:?}");
        }
        for bad in ["", "yesterday", "2026-12-01", "1796134558"] {
            assert_eq!(
                BuildInfo::from_raw(None, Some(bad)).built_at,
                None,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn build_info_serializes_only_commit_and_built_at() {
        let v = serde_json::to_value(BuildInfo::from_raw(Some(SHA), None)).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["built_at", "commit"]);
        assert_eq!(v["built_at"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn version_returns_json_without_cache() {
        let res = version().await.into_response();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 2, "{v}");
        assert!(
            v.get("commit").is_some() && v.get("built_at").is_some(),
            "{v}"
        );
    }

    #[test]
    fn version_route_is_public_get() {
        let decl = crate::server::route_table()
            .into_iter()
            .find(|d| d.path == "/version")
            .expect("/version が route_table に無い");
        assert_eq!(decl.methods, ["GET"]);
        assert_eq!(decl.policy, crate::server::AccessPolicy::Public);
    }

    #[tokio::test]
    async fn healthz_always_ok() {
        // liveness は依存に触れず常に 200。
        assert_eq!(healthz().await, StatusCode::OK);
    }
}
