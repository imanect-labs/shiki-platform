//! スレッドの ReBAC 共有 API（#37・行数規約で `chat.rs` から分離）。
//!
//! 認可は `ChatStore`（owner 要求＋監査）の既存チョークポイントに委ねる。共有役割は
//! viewer/commenter/editor の閉集合（owner の横展開を防ぐ）。相手の作業フォルダの権限も
//! ここで受け取り、付け外しは store 側（`chat::store::workspace_access`）が 1 か所で行う。

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use storage::StorageError;
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

use super::chat::chat_store;
use super::chat_dto::{
    ShareThreadRequest, ThreadShareEntry, ThreadSharesResponse, ThreadWorkspaceInfo,
    ThreadWorkspaceState,
};

/// スレッドを共有する（owner 権限）。
#[utoipa::path(
    post, path = "/threads/{id}/shares",
    params(("id" = Uuid, Path, description = "スレッド ID")),
    request_body = ShareThreadRequest,
    responses(
        (status = 204, description = "共有を付与（共有済みなら作業フォルダの権限を変更）"),
        (status = 400, description = "役割に合わない作業フォルダの権限"),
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
        .share_thread_with_workspace(
            &ctx,
            id,
            &req.target,
            req.role,
            req.workspace_access,
            trace.as_deref(),
        )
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
    let store = chat_store(&state)?;
    let entries = store.list_thread_shares(&ctx, id, trace.as_deref()).await?;
    let workspace = workspace_info(&state, store, &ctx, id, trace.as_deref()).await?;
    let profiles =
        super::share_profiles::resolve(&state, &ctx, entries.iter().map(|e| &e.target)).await;
    Ok(Json(ThreadSharesResponse {
        shares: entries
            .into_iter()
            .map(|entry| {
                let p = profiles.get(&entry.target);
                ThreadShareEntry {
                    target: entry.target,
                    role: entry.role,
                    workspace_access: entry.workspace_access,
                    workspace_wider_access: entry.workspace_wider_access,
                    workspace_pending: entry.workspace_pending,
                    display_name: p.display_name,
                    email: p.email,
                }
            })
            .collect(),
        workspace,
    }))
}

/// 会話の作業フォルダの状態と名前。名前は**呼び出した人の権限で** StorageService から引く。
async fn workspace_info(
    state: &AppState,
    store: &chat::ChatStore,
    ctx: &authz::AuthContext,
    thread_id: Uuid,
    trace_id: Option<&str>,
) -> Result<ThreadWorkspaceInfo, ApiError> {
    let shareable = store.workspace_shareable(ctx, thread_id).await?;
    let info = |state, name| ThreadWorkspaceInfo {
        state,
        name,
        shareable,
    };
    let Some(folder_id) = store
        .workspace_folder_id(thread_id, ctx.tenant_id())
        .await?
    else {
        return Ok(info(ThreadWorkspaceState::Absent, None));
    };
    // 作る場所を選んだ会話のフォルダは、見える場所にあっても自動で作ったもの（名前は会話の ID なので出さない）。
    let under_chosen_parent = store
        .workspace_parent_folder_id(thread_id, ctx.tenant_id())
        .await?
        .is_some();
    if under_chosen_parent {
        return Ok(info(ThreadWorkspaceState::Created, None));
    }
    let system = match state.storage.is_system_node(ctx, folder_id).await {
        Ok(system) => Some(system),
        Err(e) => hidden_to_none(e)?,
    };
    match system {
        Some(true) => Ok(info(ThreadWorkspaceState::Created, None)),
        None => Ok(info(ThreadWorkspaceState::Chosen, None)),
        Some(false) => {
            // パンくずは root → 自身の順で、本人が見られるものだけ（`get_metadata` はファイル専用）。
            let name = match state.storage.breadcrumb(ctx, folder_id, trace_id).await {
                Ok(crumbs) => crumbs
                    .last()
                    .filter(|c| c.id == folder_id)
                    .map(|c| c.name.clone()),
                Err(e) => hidden_to_none(e)?,
            };
            Ok(info(ThreadWorkspaceState::Chosen, name))
        }
    }
}

/// 見られない・消えたフォルダは「引けない」（`None`）にして、名前を返さない。ほかの誤りはそのまま返す。
fn hidden_to_none<T>(e: StorageError) -> Result<Option<T>, ApiError> {
    match e {
        StorageError::Forbidden | StorageError::NotFound => Ok(None),
        other => Err(ApiError::from(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 見られないフォルダは「引けない」になり、障害は隠さない。
    #[test]
    fn only_invisible_folders_become_none() {
        assert!(matches!(
            hidden_to_none::<String>(StorageError::Forbidden),
            Ok(None)
        ));
        assert!(matches!(
            hidden_to_none::<String>(StorageError::NotFound),
            Ok(None)
        ));
        assert!(hidden_to_none::<String>(StorageError::Db(sqlx::Error::PoolTimedOut)).is_err());
    }
}
