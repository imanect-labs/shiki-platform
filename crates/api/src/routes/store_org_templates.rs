//! 組織のテンプレート API（#1482）— ドライブの Office ファイルを「テンプレートにする」と、組織のストアに並ぶ。
//!
//! 出す・一覧・詳細・作る・取り下げはすべて [`storage::StorageService`] の口を通す（写しの置き場・viewer の付け外し・
//! 台帳・監査はそこが持つ）。ここが持つのはプレビューの本文の抜き出しだけで、社内文書の検索の索引から**出す人の
//! 権限で**読む（索引に無い・検索が無効なら空のプレビューで出す）。

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use storage::{OrgTemplate, OrgTemplateDraft, SaveDestination, MAX_TEMPLATE_PREVIEW};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 検索語の長さの上限（文字数）。
const MAX_QUERY_CHARS: usize = 200;

/// 一覧の絞り込み。
#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct OrgTemplateQuery {
    /// キーワード（空白で区切った語がすべて題か説明に含まれるもの）。
    #[serde(default)]
    pub q: String,
}

/// 組織のテンプレートの一覧。
#[derive(Debug, Serialize, ToSchema)]
pub struct OrgTemplateListResponse {
    pub items: Vec<OrgTemplate>,
}

/// ファイルをテンプレートにする。
#[derive(Debug, Deserialize, ToSchema)]
pub struct PublishOrgTemplateRequest {
    /// ドライブのファイル（Word・Excel・PowerPoint・呼ぶ人が owner のもの）。
    pub file_id: Uuid,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

/// テンプレートから作る。
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UseOrgTemplateRequest {
    /// 作る先。フォルダの ID、または `"root"`（ドライブのトップ）。`null` と省略は「指定なし」。
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub parent_id: SaveDestination,
}

/// テンプレートから作ったファイル。
#[derive(Debug, Serialize, ToSchema)]
pub struct UseOrgTemplateResponse {
    pub file_id: Uuid,
    pub name: String,
}

/// 組織のテンプレートの一覧（新しい順）。
#[utoipa::path(
    get,
    path = "/store/org-templates",
    params(OrgTemplateQuery),
    responses(
        (status = 200, description = "組織のテンプレートの一覧", body = OrgTemplateListResponse),
        (status = 400, description = "長すぎる検索語"),
        (status = 401, description = "未認証"),
    ),
    security(("session" = [])),
)]
pub async fn list_org_templates(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Query(q): Query<OrgTemplateQuery>,
) -> Result<Json<OrgTemplateListResponse>, ApiError> {
    if q.q.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::BadRequest(format!(
            "検索語は {MAX_QUERY_CHARS} 文字以内にしてください"
        )));
    }
    let items = state.storage.list_org_templates(&ctx, q.q.trim()).await?;
    Ok(Json(OrgTemplateListResponse { items }))
}

/// 組織のテンプレートの詳細。
#[utoipa::path(
    get,
    path = "/store/org-templates/{id}",
    params(("id" = Uuid, Path, description = "テンプレートの ID")),
    responses(
        (status = 200, description = "テンプレート", body = OrgTemplate),
        (status = 401, description = "未認証"),
        (status = 404, description = "無い・取り下げ済み"),
    ),
    security(("session" = [])),
)]
pub async fn get_org_template(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Path(id): Path<Uuid>,
) -> Result<Json<OrgTemplate>, ApiError> {
    Ok(Json(state.storage.get_org_template(&ctx, id).await?))
}

/// ドライブのファイルを組織のテンプレートにする（同じファイルを出し直すと置き換える）。
#[utoipa::path(
    post,
    path = "/store/org-templates",
    request_body = PublishOrgTemplateRequest,
    responses(
        (status = 201, description = "テンプレートにした", body = OrgTemplate),
        (status = 400, description = "Office のファイルでない・題が空・長すぎる"),
        (status = 401, description = "未認証"),
        (status = 403, description = "ファイルの owner でない"),
        (status = 404, description = "ファイルが無い"),
        (status = 409, description = "同じファイルを同時に出した"),
    ),
    security(("session" = [])),
)]
pub async fn publish_org_template(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<PublishOrgTemplateRequest>,
) -> Result<(StatusCode, Json<OrgTemplate>), ApiError> {
    let preview_text = preview_text(&state, &ctx, req.file_id, trace.as_deref()).await;
    let template = state
        .storage
        .publish_org_template(
            &ctx,
            req.file_id,
            OrgTemplateDraft {
                title: req.title,
                description: req.description,
                preview_text,
            },
            trace.as_deref(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(template)))
}

/// プレビューの本文（社内文書の検索の索引から、出す人の権限で先頭を読む）。読めなければ空。
///
/// 読む前に閲覧を確かめる（読めないファイルはこの後の publish が 403/404 で断る）。
async fn preview_text(
    state: &AppState,
    ctx: &authz::AuthContext,
    file_id: Uuid,
    trace: Option<&str>,
) -> String {
    let Some(search) = state.search.as_ref() else {
        return String::new();
    };
    let Ok(meta) = state.storage.get_metadata(ctx, file_id, trace).await else {
        return String::new();
    };
    match search
        .read_document_text(ctx, &meta, MAX_TEMPLATE_PREVIEW, trace)
        .await
    {
        Ok(rag::DocRead::Page(page)) => page.text,
        Ok(_) => String::new(),
        Err(e) => {
            tracing::warn!(error = %e, "テンプレートのプレビューの本文を読めなかった");
            String::new()
        }
    }
}

/// テンプレートから、呼ぶ人のドライブにファイルを作る。
#[utoipa::path(
    post,
    path = "/store/org-templates/{id}/use",
    params(("id" = Uuid, Path, description = "テンプレートの ID")),
    request_body = UseOrgTemplateRequest,
    responses(
        (status = 201, description = "作ったファイル", body = UseOrgTemplateResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "作る先のフォルダに書けない"),
        (status = 404, description = "無い・取り下げ済み"),
    ),
    security(("session" = [])),
)]
pub async fn use_org_template(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<UseOrgTemplateRequest>,
) -> Result<(StatusCode, Json<UseOrgTemplateResponse>), ApiError> {
    let node = state
        .storage
        .use_org_template(&ctx, id, req.parent_id, trace.as_deref())
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(UseOrgTemplateResponse {
            file_id: node.id,
            name: node.name,
        }),
    ))
}

/// テンプレートを取り下げる（出した人か組織の管理者）。
#[utoipa::path(
    post,
    path = "/store/org-templates/{id}/withdraw",
    params(("id" = Uuid, Path, description = "テンプレートの ID")),
    responses(
        (status = 204, description = "取り下げた"),
        (status = 401, description = "未認証"),
        (status = 403, description = "出した人でも管理者でもない"),
        (status = 404, description = "無い・取り下げ済み"),
    ),
    security(("session" = [])),
)]
pub async fn withdraw_org_template(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state
        .storage
        .withdraw_org_template(&ctx, id, trace.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 組織のテンプレートのルート宣言。
pub(crate) fn org_template_route_decls() -> Vec<crate::server::RouteDecl> {
    use crate::server::AccessPolicy::Session;
    use axum::routing::{get, post};
    let r = crate::server::RouteDecl::new;
    vec![
        r("/store/org-templates", &["GET", "POST"], Session, || {
            get(list_org_templates).post(publish_org_template)
        }),
        r("/store/org-templates/{id}", &["GET"], Session, || {
            get(get_org_template)
        }),
        r("/store/org-templates/{id}/use", &["POST"], Session, || {
            post(use_org_template)
        }),
        r(
            "/store/org-templates/{id}/withdraw",
            &["POST"],
            Session,
            || post(withdraw_org_template),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_template_routes_are_session_only() {
        let decls = org_template_route_decls();
        assert_eq!(decls.len(), 4);
        assert!(decls
            .iter()
            .all(|d| matches!(d.policy, crate::server::AccessPolicy::Session)));
    }
}
