//! ルータ合成（[`build_router`]）。宣言表は親 `server.rs` の [`route_table`] が正。
//!
//! [`route_table`] をポリシー種別ごとに束ね、認証 middleware とタイムアウトを
//! **グループ単位で一律適用**する（ハンドラ個別のチェックを持たない）。

use std::time::{Duration, Instant};

use axum::{extract::Request, http::StatusCode, middleware, Router};
use tower_http::{timeout::TimeoutLayer, trace::TraceLayer};

use super::audit_check::{with_audit_check, OnMissing};
use super::audit_map::audit_map;
use super::http_util::{cors_layer, make_request_span, record_response};
use super::{route_table, AccessPolicy};
use crate::{
    extract::deadline::RequestDeadline,
    middleware::{require_org_admin, require_org_auditor, require_session},
    routes,
    state::AppState,
    telemetry,
};

/// アプリの axum ルータを構築する（テストからも利用）。
pub fn build_router(state: AppState) -> Router {
    build_router_with(state, OnMissing::of_build(), STANDARD_TIMEOUT)
}

/// 標準のグループの 1 リクエストの期限。
pub const STANDARD_TIMEOUT: Duration = Duration::from_secs(30);

/// 時間のかかる操作のグループ（管理・長い処理・WOPI）の期限。
const LONG_TIMEOUT: Duration = Duration::from_mins(5);

fn timeout_layer(limit: Duration) -> TimeoutLayer {
    TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, limit)
}

/// `router` に期限を付ける。同じ期限をハンドラにも渡す（[`crate::extract::DeadlineExt`]）。
fn with_timeout(router: Router<AppState>, limit: Duration) -> Router<AppState> {
    router
        .layer(timeout_layer(limit))
        // 後から足したものが外側＝先に走る。期限は、打ち切りの時計より先に決める（後にずれない）。
        .layer(middleware::map_request(
            move |mut req: Request| async move {
                req.extensions_mut()
                    .insert(RequestDeadline(Instant::now() + limit));
                req
            },
        ))
}

/// [`build_router`] の、監査の記録の漏れの扱いと標準の期限を決められる版（本番のビルドの動きと、期限が近いときの
/// 動きを結合テストで確かめる）。
pub fn build_router_with(
    state: AppState,
    on_missing: OnMissing,
    standard_timeout: Duration,
) -> Router {
    let session_layer = middleware::from_fn_with_state(state.clone(), require_session);

    let mut public = Router::new();
    let mut session_std = Router::new();
    let mut session_long = Router::new();
    let mut session_stream = Router::new();
    let mut org_admin = Router::new();
    let mut org_audit = Router::new();
    let mut admin = Router::new();
    // admin ルート（SAAS.2）: **config（provisioner 資格情報＋admin base）が揃っている時のみ
    // 組み込む**（未設定なら 404 = fail-closed）。
    let admin_enabled = state.config.auth.provisioner_credentials().is_some()
        && state.config.auth.admin_base().is_some();
    for decl in route_table() {
        // office ルート（Task 11.6）: `office.enabled=false` なら配線しない
        // （admin と同じ「未設定なら 404 = fail-closed」）。
        if decl.path.starts_with("/office/") && state.office.is_none() {
            continue;
        }
        let method_router = (decl.handler)();
        match decl.policy {
            AccessPolicy::Public => public = public.route(decl.path, method_router),
            AccessPolicy::Session => session_std = session_std.route(decl.path, method_router),
            AccessPolicy::SessionLongRunning => {
                session_long = session_long.route(decl.path, method_router);
            }
            AccessPolicy::SessionStreaming => {
                session_stream = session_stream.route(decl.path, method_router);
            }
            AccessPolicy::OrgAdmin => org_admin = org_admin.route(decl.path, method_router),
            AccessPolicy::OrgAuditor => org_audit = org_audit.route(decl.path, method_router),
            AccessPolicy::Provisioner => {
                if admin_enabled {
                    admin = admin.route(decl.path, method_router);
                }
            }
        }
    }

    let public = with_timeout(public, standard_timeout);
    let session_std = with_timeout(
        session_std.route_layer(session_layer.clone()),
        standard_timeout,
    );
    let session_long = with_timeout(
        session_long.route_layer(session_layer.clone()),
        LONG_TIMEOUT,
    );
    // 組織管理者: route_layer は後から足したものが外側＝先に走る。セッション（Principal を載せる）
    // → 管理者チェックの順にするため、管理者チェックを先に足す。
    let org_admin = org_admin
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_org_admin,
        ))
        .route_layer(session_layer.clone());
    let org_admin = with_timeout(org_admin, standard_timeout);
    // 監査閲覧者: 組織管理者と同じ順（セッション → 監査閲覧者チェック）。書き出しは本文を
    // 流しながら返すが、タイムアウトは応答ヘッダまでに掛かるので標準のままでよい。
    let org_audit = org_audit
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_org_auditor,
        ))
        .route_layer(session_layer.clone());
    let org_audit = with_timeout(org_audit, standard_timeout);
    // SSE ストリーム: セッション必須だがタイムアウトレイヤは付けない（接続を長時間開く）。
    let session_stream = session_stream.route_layer(session_layer);
    let admin = if admin_enabled {
        let admin = admin.route_layer(middleware::from_fn_with_state(
            state.clone(),
            routes::admin::require_provisioner,
        ));
        with_timeout(admin, LONG_TIMEOUT)
    } else {
        admin
    };

    // WOPI ルータ（Task 11.6・トークン認証の別面）: Collabora（サーバ間通信）から
    // access_token クエリで呼ばれるため、cookie セッションの middleware を**通さず**
    // マウントする。認証・毎呼び出し ReBAC（HigherConsistency）はルータ内部の共通
    // 前段が一律に担う（crates/office::wopi::routes）。`office.enabled=false` では不在。
    let wopi = state
        .office
        .as_ref()
        .map(|o| office::build_wopi_router(o.wopi.clone()).layer(timeout_layer(LONG_TIMEOUT)));

    let cors = cors_layer(&state.config.server.cors_allowed_origins);
    let trust_incoming_trace = state.config.telemetry.trust_incoming_trace_context;
    let router = public
        .merge(session_std)
        .merge(session_long)
        .merge(session_stream)
        .merge(org_admin)
        .merge(org_audit)
        .merge(admin);
    // 変更系の操作が、対応表のとおりに監査に残ったかを確かめる（全グループ一律・WOPI は対象外）。
    let mut router = with_audit_check(router, audit_map(), on_missing)
        .with_state(state)
        // 抽出器の拒否（英語の平文）・ルータの 404 / 405 を構造化本文へ（検証 N14・WOPI は対象外）。
        .layer(middleware::map_response(
            super::rejection::structure_plain_errors,
        ));
    // WOPI は状態適用済み（`Router<()>`）のため、`with_state` 後に merge する。
    // 後段の telemetry/Trace/CORS レイヤは merge 済みの全ルート（WOPI 含む）に掛かる。
    if let Some(wopi) = wopi {
        router = router.merge(wopi);
    }
    let router = router
        // observe は span 内で動く必要があるため TraceLayer より内側（先に追加）。
        .layer(middleware::from_fn(telemetry::observe))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(make_request_span(trust_incoming_trace))
                .on_response(record_response),
        );

    // CORS: 同一オリジン配信が既定（レイヤ無し）。別オリジン dev のみ、設定された
    // オリジンに限定して credential 付きを許可する（permissive はセッション Cookie と
    // 併用すると危険なので使わない）。
    match cors {
        Some(cors) => router.layer(cors),
        None => router,
    }
}
