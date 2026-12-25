//! `POST /search` — permission-aware 引用付き検索（Task 2.10）。
//!
//! ハンドラは薄く、実体は `rag::SearchService`（二段 authz・RRF・rerank・引用監査）。
//! DTO は rag 側の単一定義（`rag::SearchRequest` / `rag::SearchResponse`）をそのまま
//! OpenAPI へ流す（手書きミラー禁止・codegen が正）。
//!
//! 内訳（`debug`・各段の件数と権限で除いた文書の数）は組織の管理者にだけ返す。権限で除いた数
//! （`authz_denied_files`）は、検索した語句に当たる見られない文書があることを明かすため（D-80・BUG-94）。
//! ほかの人の `debug: true` は黙って無視する（403 にしない・利用者の画面は変わらない）。

use axum::{extract::State, Json};
use rag::{DiagnoseRequest, SearchDiagnosis, SearchMode, SearchRequest, SearchResponse};

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 権限を守った引用付き検索。
///
/// 実効結果 = pre-filter（可読 authz_tags）∩ post-filter（OpenFGA file check）。
/// 閲覧不可のファイルは結果に**絶対に**混入しない（docs/design.md §4.3 二段 authz）。
/// `debug` の内訳は組織の管理者にだけ返す（ほかの人の指定は無視する・D-80）。
#[utoipa::path(
    post,
    path = "/search",
    request_body = SearchRequest,
    responses(
        (status = 200, description = "引用チャンク付きの検索結果", body = SearchResponse),
        (status = 400, description = "不正なリクエスト（空クエリ等）"),
        (status = 401, description = "未認証"),
        (status = 503, description = "RAG が無効設定、または依存サービスへ到達不能"),
    ),
    security(("session" = [])),
)]
pub async fn search(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    TraceIdExt(trace_id): TraceIdExt,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, ApiError> {
    let Some(search) = state.search.as_ref() else {
        return Err(ApiError::ServiceUnavailable("rag.enabled=false".into()));
    };
    let mut response = respond(search, &ctx, trace_id.as_deref(), &req).await?;
    // 管理者かどうかは内訳を頼まれたときだけ問う（ふつうの検索に認可の往復を足さない）。剥奪の直後に内訳を
    // 返さないよう、管理のゲートと同じ HigherConsistency で引く。
    if response.debug.is_some()
        && !crate::middleware::org_admin::is_org_admin(
            &state,
            &ctx,
            authz::Consistency::HigherConsistency,
        )
        .await?
    {
        response.debug = None;
    }
    Ok(Json(response))
}

/// ハンドラの本体（検索 → 応答の組み立て）。debug は要求したときだけ載せる（`all_denied` 等の
/// 分類はメトリクス・span にだけ出し、応答には出さない）。
pub(crate) async fn respond(
    search: &rag::SearchService,
    ctx: &authz::AuthContext,
    trace_id: Option<&str>,
    req: &SearchRequest,
) -> Result<SearchResponse, ApiError> {
    let query = req.query.trim();
    if query.is_empty() {
        return Err(ApiError::BadRequest("query が空です".into()));
    }

    let output = search
        .search(
            ctx,
            query,
            req.top_k,
            req.mode.unwrap_or(SearchMode::Hybrid),
            None,
            rag::AuditTrail::from(trace_id).with_caller(rag::SearchCaller::Api),
        )
        .await?;
    Ok(SearchResponse {
        results: output.results,
        debug: req.debug.then_some(output.debug),
    })
}

/// 取りこぼし診断: 期待した文書が、この検索語の検索のどの段階で落ちたかを返す（内部 API）。
///
/// 依頼者本人のセッションだけで走らせる（`rag::SearchService::diagnose`）。読めない／存在しない／
/// 別 org／削除済みの文書はすべて同じ 404（応答で区別できない）。応答に本文は含めない。
/// 実行は `rag.diagnose` として監査に残る。
#[utoipa::path(
    post,
    path = "/search/diagnose",
    request_body = DiagnoseRequest,
    responses(
        (status = 200, description = "段階ごとの判定（落ちた段階・順位・スコア）", body = SearchDiagnosis),
        (status = 400, description = "不正なリクエスト（空クエリ等）"),
        (status = 401, description = "未認証"),
        (status = 404, description = "文書が無い・読めない（区別しない）"),
        (status = 503, description = "RAG が無効設定、または依存サービスへ到達不能"),
    ),
    security(("session" = [])),
)]
pub async fn diagnose(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    TraceIdExt(trace_id): TraceIdExt,
    Json(req): Json<DiagnoseRequest>,
) -> Result<Json<SearchDiagnosis>, ApiError> {
    let Some(search) = state.search.as_ref() else {
        return Err(ApiError::ServiceUnavailable("rag.enabled=false".into()));
    };
    let query = req.query.trim();
    if query.is_empty() {
        return Err(ApiError::BadRequest("query が空です".into()));
    }
    let diagnosis = search
        .diagnose(
            &ctx,
            query,
            req.file_id,
            req.top_k,
            req.mode.unwrap_or(SearchMode::Hybrid),
            trace_id.as_deref(),
        )
        .await?;
    Ok(Json(diagnosis))
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
