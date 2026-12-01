//! 👎「見つからなかった」に「出てほしかった文書」を付けて、その場で取りこぼしを診断するルート。
//!
//! - 本人が 👎「見つからなかった」を付けた回答だけ（`ChatStore::expected_question` が確かめる）。
//! - 質問はクライアントから受け取らず、スレッドの直前のユーザー発話をサーバ側で読む。
//! - 文書は本人の権限で確かめる。ひとつでも読めなければ全体を 404 にする（存在を漏らさない）。
//! - 診断は本人の `AuthContext` で走らせ、段階・順位・スコアだけを保存する（本文は保存しない）。
//! - 組織の設定（`ai_insight_settings.expected_docs_enabled`）でオフなら 403。

use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

use super::chat::chat_store;

/// `POST .../feedback/expected` の本文。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ExpectedDocsRequest {
    /// 出てほしかった文書（ドライブの file の ID・1〜5 件）。
    pub file_ids: Vec<Uuid>,
}

/// `POST .../feedback/expected` のレスポンス（入力の順・重複は除く）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ExpectedDocsResponse {
    pub items: Vec<rag::FileDiagnosis>,
}

/// 期待した文書を付けて、検索のどこで落ちたかを診断する（自分の 👎「見つからなかった」に付ける）。
#[utoipa::path(
    post, path = "/threads/{id}/messages/{message_id}/feedback/expected",
    request_body = ExpectedDocsRequest,
    params(
        ("id" = Uuid, Path, description = "スレッド ID"),
        ("message_id" = Uuid, Path, description = "👎「見つからなかった」を付けた回答の ID"),
    ),
    responses(
        (status = 200, description = "診断の結果", body = ExpectedDocsResponse),
        (status = 400, description = "件数が範囲外・「見つからなかった」の評価が無い"),
        (status = 403, description = "組織の設定で無効・スレッドを閲覧できない"),
        (status = 404, description = "回答が無い・読めない文書が含まれる"),
        (status = 503, description = "chat / 検索が無効"),
    ),
    security(("session" = [])),
)]
pub async fn diagnose_expected_docs(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, message_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ExpectedDocsRequest>,
) -> Result<Json<ExpectedDocsResponse>, ApiError> {
    // 重複を除く前に件数で弾く（大量の ID を送られても重複除去に時間を使わない）。重複は数件の
    // 押し間違い程度なので、上限の 2 倍までは受けて除く。
    if req.file_ids.len() > rag::MAX_DIAGNOSE_FILES * 2 {
        return Err(ApiError::invalid_input(&format!(
            "文書は 1〜{} 件選んでください",
            rag::MAX_DIAGNOSE_FILES
        )));
    }
    let mut seen = std::collections::HashSet::with_capacity(req.file_ids.len());
    let files: Vec<Uuid> = req
        .file_ids
        .into_iter()
        .filter(|f| seen.insert(*f))
        .collect();
    if files.is_empty() || files.len() > rag::MAX_DIAGNOSE_FILES {
        return Err(ApiError::invalid_input(&format!(
            "文書は 1〜{} 件選んでください",
            rag::MAX_DIAGNOSE_FILES
        )));
    }
    let settings = state
        .insights
        .settings(&ctx)
        .await
        .map_err(|e| ApiError::Internal(format!("insights: {e}")))?;
    if !settings.expected_docs_enabled {
        return Err(ApiError::Forbidden);
    }
    let store = chat_store(&state)?;
    let Some(search) = state.search.as_ref() else {
        return Err(ApiError::ServiceUnavailable("rag.enabled=false".into()));
    };
    let question = store
        .expected_question(&ctx, id, message_id, trace.as_deref())
        .await?;
    let items = match search
        .diagnose_expected(&ctx, &question, &files, trace.as_deref())
        .await?
    {
        rag::DiagnoseOutcome::Unreadable => return Err(ApiError::NotFound),
        rag::DiagnoseOutcome::Done(items) => items,
    };
    store
        .save_expected(&ctx, message_id, trace.as_deref(), &items)
        .await?;
    Ok(Json(ExpectedDocsResponse { items }))
}

/// 組織の設定でこの機能が使えるか（`GET /threads/{id}/feedback` に添える）。
pub(super) async fn expected_docs_enabled(state: &AppState, ctx: &authz::AuthContext) -> bool {
    if state.search.is_none() {
        return false;
    }
    match state.insights.settings(ctx).await {
        Ok(s) => s.expected_docs_enabled,
        Err(e) => {
            tracing::warn!(error = %e, "分析の設定を読めない: 期待した文書の選択を出さない");
            false
        }
    }
}
