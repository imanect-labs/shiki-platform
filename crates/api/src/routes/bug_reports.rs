use crate::{
    error::ApiError,
    error_body::{to_body, BugReportErrorBody, BugReportErrorCode},
    extract::{AuthContextExt, TraceIdExt},
    server::{AccessPolicy, RouteDecl},
    state::AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json,
};
use serde::Deserialize;
use shiki_bug_report::{
    BugReport, Command, CommandRequest, ReportContent, ReportDetail, ReportPage, ReporterPolicy,
};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
pub(crate) fn service(state: &AppState) -> Result<&shiki_bug_report::BugReportService, ApiError> {
    state
        .bug_report
        .as_deref()
        .ok_or_else(|| ApiError::ServiceUnavailable("不具合報告は利用できません".into()))
}
/// 理由つきの本文で断る（403 か 400）。
fn refused(code: BugReportErrorCode) -> ApiError {
    let body = BugReportErrorBody::new(code);
    if body.status == 403 {
        ApiError::ForbiddenJson(to_body(&body))
    } else {
        ApiError::UnprocessableJson(to_body(&body))
    }
}
pub(crate) fn error(e: shiki_bug_report::Error) -> Response {
    use shiki_bug_report::Error;
    if matches!(e, Error::RateLimited) {
        let mut response = ApiError::RateLimited(
            "報告は1時間に5件、1日に20件までです。時間をおいてお試しください。".into(),
        )
        .into_response();
        response
            .headers_mut()
            .insert("retry-after", axum::http::HeaderValue::from_static("3600"));
        return response;
    }
    match e {
        Error::Forbidden => ApiError::Forbidden,
        Error::NotFound => ApiError::NotFound,
        Error::Conflict => ApiError::Conflict,
        Error::Invalid => refused(BugReportErrorCode::InvalidInput),
        Error::ContentSharingDisabled => refused(BugReportErrorCode::ContentSharingDisabled),
        Error::ConsentRequired => refused(BugReportErrorCode::ConsentRequired),
        Error::ContentRequired => refused(BugReportErrorCode::ContentRequired),
        Error::Disabled => ApiError::ServiceUnavailable("報告の受付は停止しています".into()),
        other => ApiError::Internal(other.to_string()),
    }
    .into_response()
}
/// 本文を受け取る操作の誤り。受け付けられない欄が分かるときは、欄と理由を返す。
fn content_error(
    e: shiki_bug_report::Error,
    problem: Option<(
        shiki_bug_report::ReportField,
        shiki_bug_report::ReportProblem,
    )>,
) -> Response {
    match (e, problem) {
        (shiki_bug_report::Error::Invalid, Some((field, problem))) => {
            ApiError::UnprocessableJson(to_body(&BugReportErrorBody::invalid_field(field, problem)))
                .into_response()
        }
        (e, _) => error(e),
    }
}
#[derive(Deserialize, IntoParams)]
pub struct PageQuery {
    pub cursor: Option<Uuid>,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateReport {
    pub expected_rev: i64,
    pub content: ReportContent,
}
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportCommand {
    pub expected_rev: i64,
    pub policy_rev: Option<i64>,
    pub destination_version: Option<i64>,
    pub consent: Option<bool>,
    pub notice_version: Option<String>,
    pub reason: Option<String>,
}
pub(crate) fn key(headers: &HeaderMap) -> Result<String, ApiError> {
    headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::BadRequest("Idempotency-Key が必要です".into()))
}
pub(crate) fn route_decls() -> Vec<RouteDecl> {
    vec![
        RouteDecl::new(
            "/bug-reports",
            &["GET", "POST"],
            AccessPolicy::Session,
            || get(list).post(create),
        ),
        RouteDecl::new(
            "/bug-reports/policy",
            &["GET"],
            AccessPolicy::Session,
            || get(policy),
        ),
        RouteDecl::new(
            "/bug-reports/{id}",
            &["GET", "PATCH"],
            AccessPolicy::Session,
            || get(detail).patch(update),
        ),
        RouteDecl::new(
            "/bug-reports/{id}/submit",
            &["POST"],
            AccessPolicy::Session,
            || post(submit),
        ),
        RouteDecl::new(
            "/bug-reports/{id}/cancel",
            &["POST"],
            AccessPolicy::Session,
            || post(cancel),
        ),
        RouteDecl::new(
            "/bug-reports/{id}/reopen",
            &["POST"],
            AccessPolicy::Session,
            || post(reopen),
        ),
    ]
}
#[utoipa::path(get, path="/bug-reports", params(PageQuery), responses((status=200, description="成功", body=ReportPage), (status=409, description="変更が競合"), (status=403, description="権限なし")), security(("session"=[])))]
pub async fn list(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Query(q): Query<PageQuery>,
) -> Result<Json<ReportPage>, Response> {
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .list(&ctx, false, q.cursor, trace.0.as_deref().unwrap_or(""))
            .await
            .map_err(error)?,
    ))
}
#[utoipa::path(get, path="/bug-reports/policy", responses((status=200, description="成功", body=ReporterPolicy), (status=409, description="変更が競合"), (status=403, description="権限なし")), security(("session"=[])))]
pub async fn policy(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
) -> Result<Json<ReporterPolicy>, Response> {
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .reporter_policy(&ctx, trace.0.as_deref().unwrap_or(""))
            .await
            .map_err(error)?,
    ))
}
#[utoipa::path(post, path="/bug-reports", request_body=ReportContent, responses((status=200, description="成功", body=BugReport), (status=400, description="入力の誤り。理由は code と message で返し、直す欄が分かるときは field も付ける", body=BugReportErrorBody), (status=409, description="変更が競合"), (status=403, description="権限なし。種別が本文の共有を要し、組織が禁止しているときは code と message つき", body=BugReportErrorBody)), security(("session"=[])))]
pub async fn create(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(content): Json<ReportContent>,
) -> Result<Json<BugReport>, Response> {
    let problem = content.problem();
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .create(&ctx, content, trace.0.as_deref().unwrap_or(""))
            .await
            .map_err(|e| content_error(e, problem))?,
    ))
}
#[utoipa::path(get, path="/bug-reports/{id}", params(("id"=Uuid, Path)), responses((status=200, description="成功", body=ReportDetail), (status=409, description="変更が競合"), (status=403, description="権限なし")), security(("session"=[])))]
pub async fn detail(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<ReportDetail>, Response> {
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .detail(&ctx, id, false, trace.0.as_deref().unwrap_or(""))
            .await
            .map_err(error)?,
    ))
}
#[utoipa::path(patch, path="/bug-reports/{id}", request_body=UpdateReport, params(("id"=Uuid, Path)), responses((status=200, description="成功", body=BugReport), (status=400, description="入力の誤り。理由は code と message で返し、直す欄が分かるときは field も付ける", body=BugReportErrorBody), (status=409, description="変更が競合"), (status=403, description="権限なし。種別が本文の共有を要し、組織が禁止しているときは code と message つき", body=BugReportErrorBody)), security(("session"=[])))]
pub async fn update(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateReport>,
) -> Result<Json<BugReport>, Response> {
    let problem = req.content.problem();
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .update(
                &ctx,
                id,
                req.expected_rev,
                req.content,
                trace.0.as_deref().unwrap_or(""),
            )
            .await
            .map_err(|e| content_error(e, problem))?,
    ))
}
#[utoipa::path(post, path="/bug-reports/{id}/submit", request_body=ReportCommand, params(("id"=Uuid, Path)), responses((status=200, description="成功", body=BugReport), (status=400, description="入力の誤り。理由は code と message で返し、直す欄が分かるときは field も付ける", body=BugReportErrorBody), (status=409, description="変更が競合"), (status=403, description="権限なし。種別が本文の共有を要し、組織が禁止しているときは code と message つき", body=BugReportErrorBody)), security(("session"=[])))]
pub async fn submit(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<ReportCommand>,
) -> Result<Json<BugReport>, Response> {
    let current = service(&state)
        .map_err(IntoResponse::into_response)?
        .reporter_policy(&ctx, trace.0.as_deref().unwrap_or(""))
        .await
        .map_err(error)?;
    if req.destination_version != current.destination_version {
        return Err(error(shiki_bug_report::Error::Conflict));
    }
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .command(
                &ctx,
                CommandRequest {
                    id,
                    expected_rev: req.expected_rev,
                    key: key(&headers).map_err(IntoResponse::into_response)?,
                    command: Command::Submit {
                        policy_rev: req
                            .policy_rev
                            .ok_or_else(|| error(shiki_bug_report::Error::Invalid))?,
                        consent: req.consent,
                        notice_version: req
                            .notice_version
                            .ok_or_else(|| error(shiki_bug_report::Error::Invalid))?,
                    },
                },
                trace.0.as_deref().unwrap_or(""),
            )
            .await
            .map_err(error)?,
    ))
}
#[utoipa::path(post, path="/bug-reports/{id}/cancel", request_body=ReportCommand, params(("id"=Uuid, Path)), responses((status=200, description="成功", body=BugReport), (status=409, description="変更が競合"), (status=403, description="権限なし")), security(("session"=[])))]
pub async fn cancel(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<ReportCommand>,
) -> Result<Json<BugReport>, Response> {
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .command(
                &ctx,
                CommandRequest {
                    id,
                    expected_rev: req.expected_rev,
                    key: key(&headers).map_err(IntoResponse::into_response)?,
                    command: Command::Cancel,
                },
                trace.0.as_deref().unwrap_or(""),
            )
            .await
            .map_err(error)?,
    ))
}
#[utoipa::path(post, path="/bug-reports/{id}/reopen", request_body=ReportCommand, params(("id"=Uuid, Path)), responses((status=200, description="成功", body=BugReport), (status=409, description="変更が競合"), (status=403, description="権限なし")), security(("session"=[])))]
pub async fn reopen(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<ReportCommand>,
) -> Result<Json<BugReport>, Response> {
    Ok(Json(
        service(&state)
            .map_err(IntoResponse::into_response)?
            .command(
                &ctx,
                CommandRequest {
                    id,
                    expected_rev: req.expected_rev,
                    key: key(&headers).map_err(IntoResponse::into_response)?,
                    command: Command::Reopen,
                },
                trace.0.as_deref().unwrap_or(""),
            )
            .await
            .map_err(error)?,
    ))
}
