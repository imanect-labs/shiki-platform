//! ストア API（#1482）— imanect 提供のカタログと、アプリの導入申請。
//!
//! - カタログ（`/store/templates`・`/store/workflows`・`/store/skill-guides`）は、バイナリに同梱した読み取り専用の
//!   中身（[`store_catalog::Catalog`]）を返すだけ。テナントのデータに触れない。作るのは呼ぶ人の権限で既存の作成の口
//!   （`POST /slides`・`/notes`・`/data/tables`・`/workflows`）が行う（認可の単一チョークポイントを迂回しない）。
//! - 導入申請（`/store/requests`）は [`app_platform::InstallService`] の申請の口を通す。判断できる人はアプリの
//!   artifact の owner（インストールの関門と同じ・OpenFGA のモデルは変えない）。

use app_platform::{AppInstallRequest, InstallDecision, InstallRequestCounts};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use store_catalog::{
    Catalog, SkillGuide, TemplateDetail, TemplateFormat, TemplateSummary, WorkflowTemplateDetail,
    WorkflowTemplateSummary,
};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 検索語の長さの上限（文字数）。
const MAX_QUERY_CHARS: usize = 200;

/// カタログの絞り込み。
#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct CatalogQuery {
    /// キーワード（空白で区切った語がすべて含まれるもの）。
    #[serde(default)]
    pub q: String,
    /// テンプレートの形式（`slide`・`note`・`table`）。
    #[serde(default)]
    pub format: Option<String>,
}

/// 検索語を確かめる（長すぎる語は 400）。
fn query_text(q: &str) -> Result<&str, ApiError> {
    if q.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::BadRequest(format!(
            "検索語は {MAX_QUERY_CHARS} 文字以内にしてください"
        )));
    }
    Ok(q.trim())
}

/// テンプレートの一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct TemplateListResponse {
    pub items: Vec<TemplateSummary>,
}

/// テンプレートの一覧（imanect 提供・実物の 1 ページ目のプレビューつき）。
#[utoipa::path(
    get,
    path = "/store/templates",
    params(CatalogQuery),
    responses(
        (status = 200, description = "テンプレートの一覧", body = TemplateListResponse),
        (status = 400, description = "知らない形式・長すぎる検索語"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_templates(
    AuthContextExt(_ctx): AuthContextExt,
    Query(q): Query<CatalogQuery>,
) -> Result<Json<TemplateListResponse>, ApiError> {
    let format = match q.format.as_deref().filter(|f| !f.is_empty()) {
        None => None,
        Some(f) => Some(
            TemplateFormat::parse(f)
                .ok_or_else(|| ApiError::BadRequest(format!("知らない形式です: {f}")))?,
        ),
    };
    let items = Catalog::bundled().templates(format, query_text(&q.q)?);
    Ok(Json(TemplateListResponse { items }))
}

/// テンプレートの詳細の配色。
#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct TemplateThemeQuery {
    /// スライドの配色（`navy`・`sakura`・`shinryoku`・`white`。知らない配色は既定）。
    #[serde(default)]
    pub theme: Option<String>,
}

/// テンプレートの詳細（作るための本文つき。スライドは配色を当てる）。
#[utoipa::path(
    get,
    path = "/store/templates/{id}",
    params(("id" = String, Path, description = "テンプレートの ID"), TemplateThemeQuery),
    responses(
        (status = 200, description = "テンプレートの詳細", body = TemplateDetail),
        (status = 401, description = "未認証"),
        (status = 404, description = "テンプレートが無い"),
    ),
    security(("session" = [])),
)]
pub async fn get_template(
    AuthContextExt(_ctx): AuthContextExt,
    Path(id): Path<String>,
    Query(q): Query<TemplateThemeQuery>,
) -> Result<Json<TemplateDetail>, ApiError> {
    Catalog::bundled()
        .template(&id, q.theme.as_deref())
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// ワークフローのひな形の一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkflowTemplateListResponse {
    pub items: Vec<WorkflowTemplateSummary>,
}

/// ワークフローのひな形の一覧（きっかけ → 手順 → 結果の流れつき）。
#[utoipa::path(
    get,
    path = "/store/workflows",
    params(CatalogQuery),
    responses(
        (status = 200, description = "ワークフローのひな形の一覧", body = WorkflowTemplateListResponse),
        (status = 400, description = "長すぎる検索語"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_workflow_templates(
    AuthContextExt(_ctx): AuthContextExt,
    Query(q): Query<CatalogQuery>,
) -> Result<Json<WorkflowTemplateListResponse>, ApiError> {
    let items = Catalog::bundled().workflows(query_text(&q.q)?);
    Ok(Json(WorkflowTemplateListResponse { items }))
}

/// ワークフローのひな形の詳細（`POST /workflows` に渡す IR つき）。
#[utoipa::path(
    get,
    path = "/store/workflows/{id}",
    params(("id" = String, Path, description = "ひな形の ID")),
    responses(
        (status = 200, description = "ひな形の詳細", body = WorkflowTemplateDetail),
        (status = 401, description = "未認証"),
        (status = 404, description = "ひな形が無い"),
    ),
    security(("session" = [])),
)]
pub async fn get_workflow_template(
    AuthContextExt(_ctx): AuthContextExt,
    Path(id): Path<String>,
) -> Result<Json<WorkflowTemplateDetail>, ApiError> {
    Catalog::bundled()
        .workflow(&id)
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// 公式スキルの案内の一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct SkillGuideListResponse {
    pub items: Vec<SkillGuide>,
}

/// 公式スキルの案内（「こう頼めます」の例文・読むもの・外へ送るもの）。
///
/// スキルが使えるか（レジストリにあるか・入れたか）は `GET /skills/registry`・`/skills/catalog` が正。画面は名前で
/// 結び、レジストリに無いスキルの案内は出さない。
#[utoipa::path(
    get,
    path = "/store/skill-guides",
    params(CatalogQuery),
    responses(
        (status = 200, description = "公式スキルの案内", body = SkillGuideListResponse),
        (status = 400, description = "長すぎる検索語"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_skill_guides(
    AuthContextExt(_ctx): AuthContextExt,
    Query(q): Query<CatalogQuery>,
) -> Result<Json<SkillGuideListResponse>, ApiError> {
    let items = Catalog::bundled().skill_guides(query_text(&q.q)?);
    Ok(Json(SkillGuideListResponse { items }))
}

// ---------------------------------------------------------------------------
// アプリの掲載情報
// ---------------------------------------------------------------------------

/// ストアに並べるアプリの掲載情報の一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct AppListingListResponse {
    pub items: Vec<app_platform::AppListing>,
}

/// 呼ぶ人の組織に公開されたアプリの掲載情報（説明・使う権限・テーブル名・取り下げていないもの）。
///
/// マニフェストの本体は artifact の viewer しか読めない。ここは publish の時点で持ち主が組織に出した範囲だけを
/// 返し、見える範囲はレジストリの一覧（`GET /apps/registry`）と同じ。画面は `entry_id` でレジストリの行と結ぶ。
#[utoipa::path(
    get,
    path = "/store/app-listings",
    responses(
        (status = 200, description = "アプリの掲載情報", body = AppListingListResponse),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_app_listings(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
) -> Result<Json<AppListingListResponse>, ApiError> {
    let items = state.installs.app_listings(&ctx).await?;
    Ok(Json(AppListingListResponse { items }))
}

// ---------------------------------------------------------------------------
// アプリの導入申請
// ---------------------------------------------------------------------------

/// 導入申請の作成。
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInstallRequestBody {
    /// レジストリのアプリの名前（`GET /apps/registry` の `name`）。
    pub name: String,
    /// 版（`GET /apps/registry` の `version`）。
    pub version: String,
    /// 使いたい理由（1000 文字まで・省略可）。
    #[serde(default)]
    pub reason: String,
}

/// 導入申請を出す（呼ぶ人の組織のレジストリのアプリ・申請中なら同じ申請を返す）。
#[utoipa::path(
    post,
    path = "/store/requests",
    request_body = CreateInstallRequestBody,
    responses(
        (status = 200, description = "申請（申請中なら既存の申請）", body = AppInstallRequest),
        (status = 400, description = "理由が長すぎる"),
        (status = 401, description = "未認証"),
        (status = 404, description = "呼ぶ人の組織のレジストリに無い"),
        (status = 409, description = "組織にもう入っている（code=already_installed）・取り下げた版（code=yanked）", body = crate::error_body::ConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn create_install_request(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(body): Json<CreateInstallRequestBody>,
) -> Result<Json<AppInstallRequest>, ApiError> {
    Ok(Json(
        state
            .installs
            .request_install(
                &ctx,
                &body.name,
                &body.version,
                &body.reason,
                trace.as_deref(),
            )
            .await?,
    ))
}

/// 申請の一覧の箱。
#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct RequestBoxQuery {
    /// `mine`（自分の申請・既定）か `inbox`（自分が判断できる申請中の申請）。
    #[serde(default, rename = "box")]
    pub request_box: Option<String>,
}

/// 申請の一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct InstallRequestListResponse {
    pub items: Vec<AppInstallRequest>,
}

/// 申請の一覧（自分の申請か、自分が判断できる申請中の申請・新しい順）。
#[utoipa::path(
    get,
    path = "/store/requests",
    params(RequestBoxQuery),
    responses(
        (status = 200, description = "申請の一覧", body = InstallRequestListResponse),
        (status = 400, description = "知らない箱"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_install_requests(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Query(q): Query<RequestBoxQuery>,
) -> Result<Json<InstallRequestListResponse>, ApiError> {
    let items = match q.request_box.as_deref().unwrap_or("mine") {
        "mine" => state.installs.my_install_requests(&ctx).await?,
        "inbox" => state.installs.install_request_inbox(&ctx).await?,
        other => return Err(ApiError::BadRequest(format!("知らない箱です: {other}"))),
    };
    Ok(Json(InstallRequestListResponse { items }))
}

/// ベルの数え（判断できる申請中の数と、自分の申請の未読の結果の数）。
#[utoipa::path(
    get,
    path = "/store/requests/count",
    responses(
        (status = 200, description = "申請の数え", body = InstallRequestCounts),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn count_install_requests(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
) -> Result<Json<InstallRequestCounts>, ApiError> {
    Ok(Json(state.installs.install_request_counts(&ctx).await?))
}

/// 自分の申請の結果を見たことにした数。
#[derive(Debug, Serialize, ToSchema)]
pub struct MarkSeenResponse {
    pub updated: u64,
}

/// 見たことにする申請（ベルに出した分の ID）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct MarkSeenBody {
    pub ids: Vec<Uuid>,
}

/// 一度に見たことにできる申請の数の上限（一覧の上限と同じ）。
const MARK_SEEN_MAX: usize = 200;

/// 自分の申請の結果のうち、ベルに出した分だけを見たことにする。
#[utoipa::path(
    post,
    path = "/store/requests/seen",
    request_body = MarkSeenBody,
    responses(
        (status = 200, description = "見たことにした数", body = MarkSeenResponse),
        (status = 400, description = "ID が多すぎる"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn mark_install_requests_seen(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Json(body): Json<MarkSeenBody>,
) -> Result<Json<MarkSeenResponse>, ApiError> {
    if body.ids.len() > MARK_SEEN_MAX {
        return Err(ApiError::BadRequest(format!(
            "一度に見たことにできるのは {MARK_SEEN_MAX} 件までです"
        )));
    }
    let updated = state
        .installs
        .mark_install_requests_seen(&ctx, &body.ids)
        .await?;
    Ok(Json(MarkSeenResponse { updated }))
}

/// 承認か却下か。
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallRequestVerdict {
    Approve,
    Reject,
}

/// 申請の判断。
#[derive(Debug, Deserialize, ToSchema)]
pub struct DecideInstallRequestBody {
    pub decision: InstallRequestVerdict,
    /// 申請した人へのコメント（1000 文字まで・省略可）。
    #[serde(default)]
    pub comment: String,
    /// 承認のとき: 同意して付与するスコープ（requested の部分集合）。
    #[serde(default)]
    pub granted_scopes: Vec<String>,
    /// 承認のとき: プロビジョンしたテーブルへ viewer を付与するロール ID。
    #[serde(default)]
    pub viewer_roles: Vec<String>,
    /// 承認のとき: プロビジョンしたテーブルへ editor を付与するロール ID。
    #[serde(default)]
    pub editor_roles: Vec<String>,
    /// 承認のとき: プロビジョンしたテーブルへ「追加だけ」を付与するロール ID。
    #[serde(default)]
    pub submitter_roles: Vec<String>,
}

/// 申請を承認（その場で同意インストール）か却下する（アプリの owner だけ）。
///
/// 承認は `POST /apps/installations` と同じ同意インストールを通し、成功してから申請を承認にする（失敗したら申請中の
/// まま）。組織にもう入っていれば、インストールせずに承認にする。
#[utoipa::path(
    post,
    path = "/store/requests/{id}/decision",
    params(("id" = Uuid, Path, description = "申請の ID")),
    request_body = DecideInstallRequestBody,
    responses(
        (status = 200, description = "決めた後の申請", body = AppInstallRequest),
        (status = 400, description = "コメントが長すぎる・granted ⊄ requested など（インストールの 400 と同じ）"),
        (status = 401, description = "未認証"),
        (status = 403, description = "アプリの owner でない"),
        (status = 404, description = "呼ぶ人の組織に申請が無い"),
        (status = 409, description = "もう決まっている（code=already_decided）・インストールの 409", body = crate::error_body::ConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn decide_install_request(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(body): Json<DecideInstallRequestBody>,
) -> Result<Json<AppInstallRequest>, ApiError> {
    let decision = match body.decision {
        InstallRequestVerdict::Approve => InstallDecision::Approve {
            granted_scopes: body.granted_scopes,
            viewer_roles: body.viewer_roles,
            editor_roles: body.editor_roles,
            submitter_roles: body.submitter_roles,
        },
        InstallRequestVerdict::Reject => InstallDecision::Reject,
    };
    Ok(Json(
        state
            .installs
            .decide_install_request(&ctx, id, decision, &body.comment, trace.as_deref())
            .await?,
    ))
}

/// 自分の申請中の申請を取り下げる。
#[utoipa::path(
    post,
    path = "/store/requests/{id}/withdraw",
    params(("id" = Uuid, Path, description = "申請の ID")),
    responses(
        (status = 200, description = "取り下げた申請", body = AppInstallRequest),
        (status = 401, description = "未認証"),
        (status = 404, description = "自分の申請に無い"),
        (status = 409, description = "もう決まっている（code=already_decided）", body = crate::error_body::ConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn withdraw_install_request(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<AppInstallRequest>, ApiError> {
    Ok(Json(
        state
            .installs
            .withdraw_install_request(&ctx, id, trace.as_deref())
            .await?,
    ))
}

/// ストアのルート宣言。
pub(crate) fn store_route_decls() -> Vec<crate::server::RouteDecl> {
    use crate::server::AccessPolicy::Session;
    use axum::routing::{get, post};
    let r = crate::server::RouteDecl::new;
    vec![
        r("/store/templates", &["GET"], Session, || {
            get(list_templates)
        }),
        r("/store/templates/{id}", &["GET"], Session, || {
            get(get_template)
        }),
        r("/store/workflows", &["GET"], Session, || {
            get(list_workflow_templates)
        }),
        r("/store/workflows/{id}", &["GET"], Session, || {
            get(get_workflow_template)
        }),
        r("/store/skill-guides", &["GET"], Session, || {
            get(list_skill_guides)
        }),
        r("/store/app-listings", &["GET"], Session, || {
            get(list_app_listings)
        }),
        r("/store/requests", &["GET", "POST"], Session, || {
            get(list_install_requests).post(create_install_request)
        }),
        r("/store/requests/count", &["GET"], Session, || {
            get(count_install_requests)
        }),
        r("/store/requests/seen", &["POST"], Session, || {
            post(mark_install_requests_seen)
        }),
        r("/store/requests/{id}/decision", &["POST"], Session, || {
            post(decide_install_request)
        }),
        r("/store/requests/{id}/withdraw", &["POST"], Session, || {
            post(withdraw_install_request)
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_text_trims_and_bounds() {
        assert_eq!(query_text("  議事録 ").unwrap(), "議事録");
        assert!(query_text(&"あ".repeat(MAX_QUERY_CHARS)).is_ok());
        assert!(matches!(
            query_text(&"あ".repeat(MAX_QUERY_CHARS + 1)),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn store_routes_are_session_only() {
        let decls = store_route_decls();
        assert_eq!(decls.len(), 11);
        assert!(decls
            .iter()
            .all(|d| matches!(d.policy, crate::server::AccessPolicy::Session)));
    }
}
