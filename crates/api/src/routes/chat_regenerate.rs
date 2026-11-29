//! 同じ文脈で生成をやり直す（再生・#52 の 3/3）のルート。
//!
//! 回答の文脈の控えを固定し、モデルやシステムプロンプトだけを替えて生成し直す（検索の揺れと
//! 切り離して生成の改善を比べるため）。**本人の会話だけ**（共有の閲覧者・管理者・他テナントは
//! 404）。チャンクは現在の権限で読み直し、読めない・消えたものは使わずに件数を返す。結果は
//! スレッドに保存しない。中身は [`chat::regenerate`]。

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

/// システムプロンプトの上限（字）。
const MAX_SYSTEM_PROMPT_CHARS: usize = 20_000;

/// `POST .../regenerate-with-context` の本文。
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegenerateWithContextRequest {
    /// 生成に使うモデル（論理名）。省略時は組織の既定（Auto の振り先）。組織が許可していない・
    /// 選択を禁じているなら 400。
    #[serde(default)]
    pub model: Option<String>,
    /// システムプロンプト。省略時はチャットの設定と同じもの。文脈（当時の文書）はこの後ろに付く。
    #[serde(default)]
    pub system_prompt: Option<String>,
}

/// 再生の結果（スレッドには保存していない）。
#[derive(Debug, Serialize, ToSchema)]
pub struct RegenerateWithContextResponse {
    /// 生成した回答。
    pub answer: String,
    /// 生成に使ったモデル（論理名）。
    pub model: String,
    /// 文脈に入れたチャンク ID（当時の文脈の順・複数回入ったものはその回数だけ）。
    pub used_chunk_ids: Vec<Uuid>,
    /// 読めなくなった・消えたため使わなかったチャンクの数。
    pub dropped_count: usize,
    /// 当時、文脈長の都合で畳まれていたため入れなかったチャンクの数。
    pub folded_count: usize,
    /// 当時のチャンクの集合と並びを欠けなく再現できたか（false は「再現不可」: 使えないチャンクが
    /// あった）。関連度の表記は控えに無いため判定に含まない。
    pub reproducible: bool,
}

/// チャットの既定のシステムプロンプト（ワーカーと同じ決め方・`wiring.rs`）。
fn default_system_prompt(state: &AppState) -> String {
    let prompt = state
        .config
        .chat
        .system_prompt
        .clone()
        .unwrap_or_else(|| chat::WorkerConfig::default().system_prompt);
    if state.config.chat.yui {
        chat::with_yui_guide(&prompt)
    } else {
        prompt
    }
}

/// 入力の検証（空のモデル名・長すぎるプロンプトを拒む）。
fn validate(req: &RegenerateWithContextRequest) -> Result<(), ApiError> {
    if req.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
        return Err(ApiError::invalid_input("モデル名が空です"));
    }
    if req
        .system_prompt
        .as_deref()
        .is_some_and(|p| p.chars().count() > MAX_SYSTEM_PROMPT_CHARS)
    {
        return Err(ApiError::invalid_input("システムプロンプトが長すぎます"));
    }
    Ok(())
}

/// 自分の回答を、当時の文脈（文書の控え）のまま生成し直す。
#[utoipa::path(
    post, path = "/threads/{id}/messages/{message_id}/regenerate-with-context",
    request_body = RegenerateWithContextRequest,
    params(
        ("id" = Uuid, Path, description = "スレッド ID"),
        ("message_id" = Uuid, Path, description = "やり直す回答（assistant メッセージ）の ID"),
    ),
    responses(
        (status = 200, description = "生成した（スレッドには保存しない）", body = RegenerateWithContextResponse),
        (status = 400, description = "入力不正・組織が許可していない／選択を禁じているモデル"),
        (status = 404, description = "自分の会話の回答ではない／文脈の控えが無い"),
        (status = 429, description = "利用上限"),
        (status = 503, description = "chat・検索・LLM が無効"),
    ),
    security(("session" = [])),
)]
pub async fn regenerate_with_context(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, message_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<RegenerateWithContextRequest>,
) -> Result<Json<RegenerateWithContextResponse>, ApiError> {
    validate(&req)?;
    let store = chat_store(&state)?;
    let search = state
        .search
        .as_deref()
        .ok_or_else(|| ApiError::ServiceUnavailable("rag.enabled=false".into()))?;
    let gateway = state
        .llm
        .as_deref()
        .ok_or_else(|| ApiError::ServiceUnavailable("llm 無効".into()))?;
    let default_prompt = default_system_prompt(&state);
    let out = chat::regenerate::Regenerator {
        store,
        search,
        gateway,
        default_system_prompt: &default_prompt,
        // 出力の上限は通常チャットと同じ設定値（`wiring.rs`）。
        max_tokens: Some(
            state
                .config
                .chat
                .max_tokens
                .unwrap_or_else(|| chat::WorkerConfig::default().max_tokens),
        ),
    }
    .run(
        &ctx,
        id,
        message_id,
        &chat::regenerate::RegenerateRequest {
            model: req.model,
            system_prompt: req.system_prompt,
        },
        trace.as_deref(),
    )
    .await?;
    Ok(Json(RegenerateWithContextResponse {
        answer: out.answer,
        model: out.model,
        used_chunk_ids: out.used_chunk_ids,
        dropped_count: out.dropped_count,
        folded_count: out.folded_count,
        reproducible: out.reproducible,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_empty_model_and_huge_prompt() {
        assert!(validate(&RegenerateWithContextRequest::default()).is_ok());
        let empty = RegenerateWithContextRequest {
            model: Some("  ".into()),
            system_prompt: None,
        };
        assert!(validate(&empty).is_err());
        let huge = RegenerateWithContextRequest {
            model: Some("m".into()),
            system_prompt: Some("あ".repeat(MAX_SYSTEM_PROMPT_CHARS + 1)),
        };
        assert!(validate(&huge).is_err());
        let ok = RegenerateWithContextRequest {
            model: Some("m".into()),
            system_prompt: Some("あ".repeat(MAX_SYSTEM_PROMPT_CHARS)),
        };
        assert!(validate(&ok).is_ok());
    }

    #[test]
    fn request_rejects_unknown_fields() {
        let r: Result<RegenerateWithContextRequest, _> =
            serde_json::from_value(serde_json::json!({"model": "m", "query": "x"}));
        assert!(r.is_err(), "検索をやり直す指定は受け付けない");
    }
}
