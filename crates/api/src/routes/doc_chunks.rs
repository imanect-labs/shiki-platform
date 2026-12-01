//! `GET /files/{id}/versions/{version}/chunks` — 版のチャンク列と解析品質（#44）。
//!
//! 文書がどう切られて検索に入ったか（区切り・見出しの文脈・ページ・本文）と、版の解析の出来
//! （数値と信号）を、読める本人が確かめるための窓。大きな文書でも全件は返さない。
//!
//! 認可は `/blocks` と同じく StorageService を通す（viewer・監査つき）。ハンドラに独自の
//! 権限判定は書かない。読み出しは認可済みの `Node` を受け取る形にしてある。

use axum::{
    extract::{Path, Query, State},
    Json,
};
use rag::DocChunksPage;
use serde::Deserialize;
use storage::NodeKind;
use utoipa::IntoParams;
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 窓の指定。
#[derive(Debug, Deserialize, IntoParams)]
pub struct ChunksQuery {
    /// 先頭の ordinal（既定 0）。
    pub from: Option<i32>,
    /// 件数（既定 50・上限 200）。本文＋見出しの合計が 100,000 文字を超える手前でも窓を切る。
    pub limit: Option<u32>,
    /// 先頭（ordinal = from）のチャンクの本文を読み始める文字位置（既定 0）。
    /// 1 チャンク 20,000 文字の上限で切れた本文（`content_truncated`）の続きを読むのに使う。
    pub content_offset: Option<i32>,
}

/// 版のチャンク列を ordinal 順に返す（版の解析品質つき）。
#[utoipa::path(
    get,
    path = "/files/{id}/versions/{version}/chunks",
    params(
        ("id" = Uuid, Path, description = "ファイル ID"),
        ("version" = i64, Path, description = "版"),
        ChunksQuery,
    ),
    responses(
        (status = 200, description = "チャンク列の窓と版の解析品質（解析前・最新でない版のチャンクは空）", body = DocChunksPage),
        (status = 400, description = "窓の指定が不正"),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
        (status = 503, description = "RAG が無効設定"),
    ),
    security(("session" = [])),
)]
pub async fn list_chunks(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, version)): Path<(Uuid, i64)>,
    Query(q): Query<ChunksQuery>,
) -> Result<Json<DocChunksPage>, ApiError> {
    if q.from.is_some_and(|from| from < 0) {
        return Err(ApiError::BadRequest(
            "from は0以上で指定してください".into(),
        ));
    }
    if q.content_offset.is_some_and(|offset| offset < 0) {
        return Err(ApiError::BadRequest(
            "content_offset は0以上で指定してください".into(),
        ));
    }
    if q.limit == Some(0) {
        return Err(ApiError::BadRequest(
            "limit は1以上で指定してください".into(),
        ));
    }
    let Some(search) = state.search.as_ref() else {
        return Err(ApiError::ServiceUnavailable("rag.enabled=false".into()));
    };
    // viewer 判定（共有リンクの遅延失効・監査を含む）。ここを通った Node だけが読み出しに渡る。
    let node = state
        .storage
        .get_metadata(&ctx, id, trace.as_deref())
        .await?;
    if node.kind != NodeKind::File || version < 1 || version > node.version {
        return Ok(Json(DocChunksPage {
            chunks: Vec::new(),
            next_from: None,
            quality: None,
            skipped: None,
        }));
    }
    let page = search
        .version_chunks(
            &ctx,
            &node,
            version,
            q.from.unwrap_or(0),
            q.limit.unwrap_or(50),
            q.content_offset.unwrap_or(0),
            trace.as_deref(),
        )
        .await?;
    Ok(Json(page))
}
