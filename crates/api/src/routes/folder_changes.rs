//! フォルダの中の差分を、前回の応答の位置から返す API（docs/shiki-desktop.md §5.2）。
//!
//! 認可・記録・取りこぼしの防ぎ方は `storage::service::folder_changes`。ここは続きの位置を、テナント・フォルダ・本人に
//! 束ねて暗号化する（中身は番号と時刻で、ほかの人の活動の量が分かるため）。

use axum::{
    extract::{Path, Query, State},
    http::{header::RETRY_AFTER, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use storage::{ChangesFrom, FolderChange, FolderChangeKind, NodeKind};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    error::ApiError,
    error_body::ResyncRequiredBody,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// 既定の 1 ページの件数。
const DEFAULT_LIMIT: usize = 200;
/// サーバーが待っているときに、次に聞くまで空けてもらう秒数。
const WAIT_SECS: u32 = 2;
/// 呼びすぎのときに待ってもらう秒数。
const RETRY_AFTER_SECS: &str = "30";

/// フォルダの変更の取得のクエリ。
#[derive(Debug, Deserialize, IntoParams)]
pub struct FolderChangesQuery {
    /// 前の応答の `next_cursor`。省略すると、全件一覧から返す。
    pub cursor: Option<String>,
    /// 1 ページの最大件数（1..=500。既定 200）。
    pub limit: Option<usize>,
}

/// 変化の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderChangeType {
    /// 今この範囲にある（全件一覧の 1 件・新しい・変わった・編集できるかが変わった）。
    Changed,
    /// ゴミ箱へ移された。
    Trashed,
    /// このフォルダの下にはもう無い（外へ移された・完全に削除された。どちらかは返さない）。
    Removed,
}

/// ノードの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderNodeKind {
    Folder,
    File,
}

/// 今の状態。
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderChangeState {
    pub name: String,
    /// 親のフォルダ（範囲のフォルダか、その中のフォルダ）。
    pub parent_id: Option<Uuid>,
    pub version: i64,
    /// 内容の SHA-256（16 進の小文字）。フォルダは `null`。
    pub sha256: Option<String>,
    /// バイト数。フォルダは `null`。
    pub size_bytes: Option<i64>,
    pub content_type: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// 本人が編集できるか。
    pub can_edit: bool,
}

/// 1 件の変化。
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderChangeEntry {
    pub change: FolderChangeType,
    pub id: Uuid,
    pub kind: FolderNodeKind,
    /// 今の状態。`change` が `changed` のときだけ入る。
    pub state: Option<FolderChangeState>,
}

/// 範囲のフォルダの今の状態。
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderChangeScope {
    pub id: Uuid,
    pub name: String,
    /// 本人がこのフォルダを編集できるか（中に作れるか）。
    pub can_edit: bool,
}

/// フォルダの変更の 1 ページ。
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderChangesResponse {
    pub folder: FolderChangeScope,
    /// 全件一覧の途中か。真の応答の `entries` は、今あるものの一覧（すべて `changed`）。
    pub listing: bool,
    pub entries: Vec<FolderChangeEntry>,
    /// 続きの位置。いつも入る。次に聞くときに `cursor` へ渡す。本人とこのフォルダにだけ使える。`has_more` が
    /// 偽の応答のものは 30 日使える（途中のページのものは、読み始めた位置の期限のまま）。
    pub next_cursor: String,
    /// まだ続きがある。偽になるまで読むと、今の状態になる（`entries` が空でも真のことがある）。
    pub has_more: bool,
    /// 次に聞くまでに空ける秒数の目安。サーバーが、ほかの書き込みか、移動した項目の権限の付け替えが終わるのを待っている
    /// ときだけ入る（このときは `has_more` が真で、`entries` は空のことがある）。すぐに聞き直しても進まない。
    pub retry_after_secs: Option<u32>,
}

impl From<FolderChange> for FolderChangeEntry {
    fn from(c: FolderChange) -> Self {
        FolderChangeEntry {
            change: match c.change {
                FolderChangeKind::Changed => FolderChangeType::Changed,
                FolderChangeKind::Trashed => FolderChangeType::Trashed,
                FolderChangeKind::Removed => FolderChangeType::Removed,
            },
            id: c.id,
            kind: match c.kind {
                NodeKind::Folder => FolderNodeKind::Folder,
                NodeKind::File => FolderNodeKind::File,
            },
            state: c.current.map(|(n, can_edit)| FolderChangeState {
                name: n.name,
                parent_id: n.parent_id,
                version: n.version,
                sha256: n.blob_sha256,
                size_bytes: n.size_bytes,
                content_type: n.content_type,
                updated_at: n.updated_at,
                can_edit,
            }),
        }
    }
}

/// フォルダの中（下の階層を含む）の差分を、前回の応答の位置から返す。
///
/// `cursor` を付けないと、全件一覧（今ある中身の全部）から始まる。`has_more` が偽になるまで `next_cursor` で読み、
/// 最後の `next_cursor` を取っておいて、次はそこから聞く。1 件は id ごとの今の状態で、途中の版は返さない。同じものが
/// 二度届くことと、中のものが親のフォルダより先に届くことがある。自分がした変更も届く。
///
/// `retry_after_secs` が入っていたら、その秒数を空けてから `next_cursor` で続ける。初めて読むフォルダで、ドライブへの
/// 書き込みが終わるのを待っているときと、中へ移した項目の権限がまだ付いていないとき（長くて 3 分ほど）に入る。前者は、
/// その書き込みが終わるまで続く。
///
/// 見えないフォルダは、無いフォルダと同じ 404。続きの位置が使えないとき（30 日を過ぎた・読めない・別の人や別のフォルダの
/// もの）は 410 で、`cursor` を付けずにやり直す。
#[utoipa::path(
    get,
    path = "/folders/{id}/changes",
    params(("id" = Uuid, Path, description = "範囲のフォルダ"), FolderChangesQuery),
    responses(
        (status = 200, description = "変更の 1 ページ", body = FolderChangesResponse),
        (status = 401, description = "未認証"),
        (status = 404, description = "フォルダが無い（見えない場合を含む）"),
        (status = 410, description = "続きの位置が使えない。全件一覧から取り直す", body = ResyncRequiredBody),
        (status = 429, description = "呼びすぎ（Retry-After の秒数だけ待つ）"),
    ),
    security(("session" = [])),
)]
pub async fn folder_changes(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Query(q): Query<FolderChangesQuery>,
) -> Result<Json<FolderChangesResponse>, Response> {
    let kind = data::ListCursorKind::DriveChanges;
    let scope = format!("{id}:{}", ctx.subject().as_str());
    let opened = q.cursor.as_deref().map(|c| {
        state
            .data
            .open_list_cursor(kind, ctx.tenant_id(), &scope, c)
    });
    let from = match &opened {
        None => ChangesFrom::Start,
        Some(Ok(raw)) => ChangesFrom::Position(raw),
        Some(Err(_)) => ChangesFrom::Unreadable,
    };
    let page = state
        .storage
        .folder_changes(
            &ctx,
            id,
            from,
            q.limit.unwrap_or(DEFAULT_LIMIT),
            trace.as_deref(),
        )
        .await
        .map_err(refuse)?;
    let next_cursor = state
        .data
        .seal_list_cursor(kind, ctx.tenant_id(), &scope, &page.next)
        .map_err(|e| ApiError::from(e).into_response())?;
    Ok(Json(FolderChangesResponse {
        folder: FolderChangeScope {
            id,
            name: page.folder_name,
            can_edit: page.folder_can_edit,
        },
        listing: page.listing,
        entries: page.entries.into_iter().map(Into::into).collect(),
        next_cursor,
        has_more: page.has_more,
        retry_after_secs: page.waiting.then_some(WAIT_SECS),
    }))
}

fn refuse(e: storage::StorageError) -> Response {
    let limited = matches!(e, storage::StorageError::RateLimited);
    let mut response = ApiError::from(e).into_response();
    if limited {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER_SECS));
    }
    response
}
