//! 変更系の操作が、監査の対応表（[`super::audit_map`]）のとおりに記録されたかを、リクエストごとに確かめる。
//!
//! 操作を [`storage::audit_trail::AuditTrail`] の中で動かし、成功（2xx）したのに、表に書いた操作の許可の行が 1 つも
//! 書かれていなければ、記録の漏れとみなす。断ったときの行（`Decision::Deny`）では満たさない。
//!
//! 漏れの扱いはビルドで分ける。開発とテストのビルドでは 500 にして、結合テストで気づけるようにする。本番のビルドでは
//! 利用者の操作を止めず、応答を変えずに error のログとメトリクスに残す。

use std::sync::{Arc, OnceLock};

use axum::{
    extract::{MatchedPath, Request},
    http::{Method, StatusCode},
    middleware::{from_fn, Next},
    response::{IntoResponse, Response},
    Router,
};
use opentelemetry::{metrics::Counter, KeyValue};
use storage::audit::{AuditAction, Decision};
use storage::audit_trail::AuditTrail;

use super::audit_map::{AuditMap, AuditRule};

/// 漏れを見つけたときの扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OnMissing {
    /// 500 にする（開発とテストのビルド）。
    Fail,
    /// 応答を変えず、ログとメトリクスに残す（本番のビルド）。
    Report,
}

impl OnMissing {
    /// このビルドでの扱い。
    pub(super) const fn of_build() -> Self {
        if cfg!(debug_assertions) {
            OnMissing::Fail
        } else {
            OnMissing::Report
        }
    }
}

/// `router` の変更系の操作に検査を付ける。
pub(super) fn with_audit_check<S: Clone + Send + Sync + 'static>(
    router: Router<S>,
    map: Arc<AuditMap>,
    on_missing: OnMissing,
) -> Router<S> {
    router.route_layer(from_fn(move |req: Request, next: Next| {
        let map = Arc::clone(&map);
        async move { check(&map, on_missing, req, next).await }
    }))
}

async fn check(map: &AuditMap, on_missing: OnMissing, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    if matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return next.run(req).await;
    }
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    let trail = AuditTrail::new();
    let resp = trail.scope(next.run(req)).await;
    if !resp.status().is_success() {
        return resp;
    }
    let Some(missing) = missing(map, method.as_str(), &path, &trail) else {
        return resp;
    };
    tracing::error!(method = %method, route = %path, reason = %missing, "操作は成功したが、監査に記録されていない");
    missing_counter().add(
        1,
        &[
            KeyValue::new("http.request.method", method.to_string()),
            KeyValue::new("http.route", path),
        ],
    );
    match on_missing {
        OnMissing::Report => resp,
        OnMissing::Fail => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({
                "status": 500,
                "title": "Internal Server Error",
                "code": "audit_missing",
                "message": missing,
            })),
        )
            .into_response(),
    }
}

/// 記録の漏れの説明（漏れていなければ `None`）。
fn missing(map: &AuditMap, method: &str, path: &str, trail: &AuditTrail) -> Option<String> {
    let done = |a: &AuditAction| trail.has(*a, Decision::Allow) || trail.unchanged(*a).is_some();
    let missing: Vec<AuditAction> = match map.get(method, path) {
        Some(AuditRule::Records(actions)) if actions.iter().any(done) => return None,
        Some(AuditRule::Records(actions)) => actions.to_vec(),
        Some(AuditRule::RecordsEach(actions)) => {
            let expected = trail.expected();
            // 1 つも宣言しなかったら、どれを確かめればよいか分からないので漏れとみなす。
            let each = actions.iter().copied().filter(|a| expected.contains(a));
            let each: Vec<AuditAction> = each.collect();
            if !each.is_empty() && each.iter().all(done) {
                return None;
            }
            if each.is_empty() {
                actions.to_vec()
            } else {
                each.into_iter().filter(|a| !done(a)).collect()
            }
        }
        Some(AuditRule::NotRecorded(_)) => return None,
        None => {
            return Some(format!(
                "{method} {path} が監査の対応表に無い（crates/api/src/server/audit_map.rs に足す）"
            ))
        }
    };
    let names: Vec<&str> = missing.iter().map(|a| a.as_str()).collect();
    Some(format!(
        "{method} {path} は成功したが、対応表の操作（{}）の許可の行が監査に無い。成功したときに記録するか、\
         何も変わらなかった成功なら storage::audit_trail::mark_unchanged で理由を付ける\
         （対応表: crates/api/src/server/audit_map.rs）",
        names.join("・")
    ))
}

fn missing_counter() -> &'static Counter<u64> {
    static COUNTER: OnceLock<Counter<u64>> = OnceLock::new();
    COUNTER.get_or_init(|| {
        opentelemetry::global::meter("shiki-server")
            .u64_counter("shiki.audit.missing")
            .with_description("成功したのに監査に記録されなかった操作の数")
            .build()
    })
}

#[cfg(test)]
#[path = "audit_check_tests.rs"]
mod tests;
