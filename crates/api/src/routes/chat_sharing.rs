//! スレッドの ReBAC 共有 API（#37・行数規約で `chat.rs` から分離）。
//!
//! 認可は `ChatStore`（owner 要求＋監査）の既存チョークポイントに委ねる。共有役割は
//! viewer/commenter/editor の閉集合（owner の横展開を防ぐ）。editor 共有は自律 run の
//! ワークスペースフォルダにも editor を伝播する（store 側の責務）。

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

use super::chat::chat_store;
use super::chat_dto::{
    ShareThreadRequest, SharedThreadEntry, SharedThreadListResponse, ThreadShareEntry,
    ThreadSharesResponse,
};
use super::folders::PageQuery;

/// スレッドを共有する（owner 権限）。
#[utoipa::path(
    post, path = "/threads/{id}/shares",
    params(("id" = Uuid, Path, description = "スレッド ID")),
    request_body = ShareThreadRequest,
    responses(
        (status = 204, description = "共有を付与"),
        (status = 403, description = "owner でない"),
        (status = 404, description = "存在しない"),
        (status = 503, description = "chat 無効"),
    ),
    security(("session" = [])),
)]
pub async fn share_thread(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<ShareThreadRequest>,
) -> Result<StatusCode, ApiError> {
    chat_store(&state)?
        .share_thread(&ctx, id, &req.target, req.role, trace.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 共有を解除する（owner 権限・冪等）。
#[utoipa::path(
    delete, path = "/threads/{id}/shares",
    params(("id" = Uuid, Path, description = "スレッド ID")),
    request_body = ShareThreadRequest,
    responses(
        (status = 204, description = "共有を解除"),
        (status = 403, description = "owner でない"),
        (status = 404, description = "存在しない"),
        (status = 503, description = "chat 無効"),
    ),
    security(("session" = [])),
)]
pub async fn unshare_thread(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<ShareThreadRequest>,
) -> Result<StatusCode, ApiError> {
    chat_store(&state)?
        .unshare_thread(&ctx, id, &req.target, req.role, trace.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 共有相手一覧（owner 権限）。
#[utoipa::path(
    get, path = "/threads/{id}/shares",
    params(("id" = Uuid, Path, description = "スレッド ID")),
    responses(
        (status = 200, description = "共有相手一覧", body = ThreadSharesResponse),
        (status = 403, description = "owner でない"),
        (status = 404, description = "存在しない"),
        (status = 503, description = "chat 無効"),
    ),
    security(("session" = [])),
)]
pub async fn list_thread_shares(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadSharesResponse>, ApiError> {
    let entries = chat_store(&state)?
        .list_thread_shares(&ctx, id, trace.as_deref())
        .await?;
    let profiles =
        super::share_profiles::resolve(&state, &ctx, entries.iter().map(|(t, _)| t)).await;
    Ok(Json(ThreadSharesResponse {
        shares: entries
            .into_iter()
            .map(|(target, role)| {
                let p = profiles.get(&target);
                ThreadShareEntry {
                    target,
                    role,
                    display_name: p.display_name,
                    email: p.email,
                }
            })
            .collect(),
    }))
}

/// 自分に共有された会話の一覧（自分が持ち主の会話を除く・部署・ロールへの共有込み・更新の新しい順）。
///
/// 見られる会話が多い人では、1 ページが `limit` より少ないか 0 件のまま `next_cursor` だけが付くことがある（1 回の頼みで
/// OpenFGA に問う数を抑えるため）。続きの位置は見えない会話を指しうるので、テナントに束縛して暗号化する。
#[utoipa::path(
    get, path = "/threads/shared-with-me",
    params(
        ("cursor" = Option<String>, Query, description = "続きのカーソル（不透明）"),
        ("limit" = Option<usize>, Query, description = "件数（既定 30・上限 100）"),
    ),
    responses(
        (status = 200, description = "共有された会話の一覧", body = SharedThreadListResponse),
        (status = 400, description = "cursor が読めない（cursor_invalid）"),
        (status = 401, description = "未認証"),
        (status = 503, description = "chat 無効"),
    ),
    security(("session" = [])),
)]
pub async fn list_shared_threads(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Query(q): Query<PageQuery>,
) -> Result<Json<SharedThreadListResponse>, ApiError> {
    let kind = data::ListPositionKind::ThreadsShared;
    let after = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        Some(c) => {
            let p = state.data.open_list_position(kind, ctx.tenant_id(), c)?;
            Some(storage::SharedPosition {
                updated_at: p.updated_at,
                id: p.id,
            })
        }
        None => None,
    };
    let page = chat_store(&state)?
        .list_shared_with_me(&ctx, after, q.limit.unwrap_or(30), trace.as_deref())
        .await?;
    let next_cursor = page
        .next
        .map(|p| {
            state.data.seal_list_position(
                kind,
                ctx.tenant_id(),
                data::ListPosition {
                    updated_at: p.updated_at,
                    id: p.id,
                },
            )
        })
        .transpose()?;
    let mut owners: Vec<String> = page.items.iter().map(|t| t.owner.clone()).collect();
    owners.sort_unstable();
    owners.dedup();
    // 名前は表示の補助なので、引けなくても一覧は返す（名前を出さない）。
    let names = state
        .directory
        .resolve_display_names(&ctx, &owners)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                error.kind = e.kind(),
                "共有された会話の持ち主の名前を引けませんでした"
            );
            std::collections::HashMap::new()
        });
    Ok(Json(SharedThreadListResponse {
        items: page
            .items
            .into_iter()
            .map(|t| SharedThreadEntry {
                id: t.id,
                title: t.title,
                owner_name: names
                    .get(&t.owner)
                    .filter(|n| !n.trim().is_empty())
                    .cloned(),
                my_role: t.my_role,
                updated_at: t.updated_at,
            })
            .collect(),
        next_cursor,
    }))
}
