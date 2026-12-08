//! 会話の手動の圧縮（コンパクション）API。
//!
//! コンテキスト画面のボタンから呼ぶ。表示中の枝の会話を LLM で要約し、次のターンからの履歴を
//! 「要約＋その後のメッセージ」にする（`chat::compact`）。画面のメッセージは消さない。要約の
//! 本文は返さない（モデルへの入力にだけ使う）。

use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::chat::{chat_store, resolve_run_model};
use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 圧縮のリクエスト。
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CompactThreadRequest {
    /// 要約に使うモデル（入力欄で選んでいるもの・省略は組織の既定）。
    #[serde(default)]
    pub model: Option<String>,
}

/// 圧縮の結果（手元の概算）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CompactThreadResponse {
    /// 圧縮前の会話の見積り（トークン）。
    pub before_tokens: u64,
    /// 要約の見積り（トークン）。
    pub after_tokens: u64,
}

/// 会話を圧縮する（editor 権限・生成中は 400）。
#[utoipa::path(
    post, path = "/threads/{id}/compact",
    params(("id" = Uuid, Path, description = "スレッド ID")),
    request_body = CompactThreadRequest,
    responses(
        (status = 200, description = "圧縮した", body = CompactThreadResponse),
        (status = 400, description = "生成中・圧縮できるやり取りが無い（message に理由）"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "存在しない"),
        (status = 503, description = "chat 無効・LLM 未構成・要約を作れなかった"),
    ),
    security(("session" = [])),
)]
pub async fn compact_thread(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<CompactThreadRequest>,
) -> Result<Json<CompactThreadResponse>, ApiError> {
    let store = chat_store(&state)?;
    let Some(gateway) = state.llm.as_ref() else {
        return Err(ApiError::ServiceUnavailable(
            "llm gateway is not configured".into(),
        ));
    };
    // 本文の生成と同じ解決（組織で使えないモデルは 422）。
    let model = resolve_run_model(&state, &ctx, req.model.as_deref(), None)
        .await?
        .map(|m| m.model);
    let out =
        chat::compact::compact_thread(store, gateway, &ctx, id, model, trace.as_deref()).await?;
    Ok(Json(CompactThreadResponse {
        before_tokens: out.before_tokens as u64,
        after_tokens: out.after_tokens as u64,
    }))
}
