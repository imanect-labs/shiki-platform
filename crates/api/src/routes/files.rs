//! ファイル CRUD API（Task 1.4）。
//!
//! バイトは presigned URL でクライアント↔オブジェクトストア（RustFS）直転送し、本ハンドラ群はメタ・認可・
//! 監査・content-addressing を担う StorageService 経由でのみ動作する（PIT-6・単一チョークポイント）。
//! 二相アップロード: `POST /files`（declare）→ `upload_url` へ直 PUT → `POST /files/{id}/finalize`。

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use storage::{Node, SaveDestination};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// ストレージノード（ファイル**または**フォルダ）のメタ表現（API レスポンス）。
///
/// `kind` で種別を判別し、フォルダでは `size_bytes`/`content_type` が `null` になる。
/// ファイル CRUD・フォルダ操作・共有された一覧（file/folder 混在）で共通に使う。
#[derive(Debug, Serialize, ToSchema)]
pub struct NodeResponse {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<Uuid>,
    pub size_bytes: Option<i64>,
    pub content_type: Option<String>,
    pub version: i64,
    pub created_by: String,
    /// 最終更新者の subject id（Task 11P.10・AI 編集は AI 主体名義）。
    pub updated_by: String,
    /// 最終更新者の表示名（ディレクトリ解決済み・Task 11P.10）。ディレクトリに無い
    /// subject（AI エージェント等）や未解決時は `null`＝クライアント側でフォールバック。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by_name: Option<String>,
    /// 共有の状態。フォルダの中身・最上位の一覧（`GET /nodes`・名前の検索を除く）だけが返す。ほかの API と、
    /// 状態を引けなかったときは項目ごと無い（無いことを「共有していない」と読まない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_state: Option<storage::ShareState>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<Node> for NodeResponse {
    fn from(n: Node) -> Self {
        NodeResponse {
            id: n.id,
            name: n.name,
            kind: n.kind.as_str().to_string(),
            parent_id: n.parent_id,
            size_bytes: n.size_bytes,
            content_type: n.content_type,
            version: n.version,
            created_by: n.created_by,
            updated_by: n.updated_by,
            updated_by_name: None,
            share_state: None,
            created_at: n.created_at,
            updated_at: n.updated_at,
        }
    }
}

/// アップロード宣言リクエスト（declare）。
///
/// `target_node_id` を指定すると**既存ファイルの内容更新（新版アップロード）**になり、
/// `parent_id`/`name` は無視して既存ノードのものを引き継ぐ。未指定なら**新規ファイル作成**で
/// `name` が必須。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UploadRequest {
    /// 配置先。フォルダの ID、または `"root"`（ドライブのトップ）。`null` と省略は「指定なし」。新規作成時のみ使う。
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub parent_id: SaveDestination,
    /// ファイル名（新規作成時は必須。内容更新時は無視される）。
    pub name: Option<String>,
    pub content_type: String,
    /// 内容のバイト数（クライアント申告。finalize で実体と照合）。
    pub size: i64,
    /// 内容の sha256（hex 小文字 64 桁。finalize で server-side 再ハッシュと照合）。
    pub sha256: String,
    /// 内容更新の対象ファイル ID。指定時は既存ファイルの新版アップロードになる。
    pub target_node_id: Option<Uuid>,
    /// 内容更新の元にした版（楽観ロック・#827）。`target_node_id` と組で使い、今の版と違えば
    /// 409（`code: "version_conflict"`・`current_version` 付き）。省略は無条件の新版。
    #[serde(default)]
    pub base_version: Option<i64>,
}

/// アップロード宣言レスポンス（declare）。
///
/// クライアントは `upload_url` へバイトを直接 PUT し、`upload_id` で finalize する。
/// 重複排除は finalize 時（＝所持証明の後）に行う。
#[derive(Debug, Serialize, ToSchema)]
pub struct UploadTicketResponse {
    pub upload_id: Uuid,
    /// presigned PUT URL。クライアントはここへ直接バイトを PUT する。
    pub upload_url: String,
}

/// リネーム/移動リクエスト。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateFileRequest {
    /// 新しい名前（指定時にリネーム）。
    pub name: Option<String>,
    /// 移動先フォルダ。`null` 明示は「ルートへ移動」、省略は「移動しない」。
    #[serde(default, deserialize_with = "double_option")]
    pub parent_id: Option<Option<Uuid>>,
    /// 見ていた版（`NodeResponse.version`）。今の版と違えば何も変えずに 409（`code: "version_conflict"`・
    /// `current_version` 付き）。省略は無条件。
    ///
    /// 移動が 5xx で終わっても、移動は確定していることがある。取得し直して `parent_id` が移動先なら確定している（元のまま
    /// なら確定していない）。どちらでも、いまの親フォルダから継承する権限が抜けていることがある（サーバのやり直しでも
    /// 付けられなかったとき）。手で付け直すには、今の版と、いまの `parent_id` だけを付けて送る（`name` を付けると、間に入った
    /// 改名を上書きする）。送れるのは、対象と、いまの親フォルダの両方を編集できる人だけ。対象の編集権限を継承だけで
    /// 持っていた人は 403 になる。作成者など対象を直接編集できる人でも、親フォルダを編集できなければ 403 になる。
    #[serde(default)]
    pub base_version: Option<i64>,
}

/// ファイルの削除に付ける条件（クエリ）。
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeleteFileQuery {
    /// 見ていた版（`NodeResponse.version`）。今の版と違えば何も変えずに 409（`code: "version_conflict"`・
    /// `current_version` 付き）。省略は無条件。
    pub base_version: Option<i64>,
}

/// ダウンロード URL レスポンス。
#[derive(Debug, Serialize, ToSchema)]
pub struct DownloadUrlResponse {
    pub url: String,
    pub expires_in_secs: u64,
}

/// `null`（ルートへ移動）と省略（移動しない）を区別するための二重 Option デシリアライザ。
pub fn double_option<'de, D>(deserializer: D) -> Result<Option<Option<Uuid>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

/// declare: メタを申告し、staging への presigned PUT URL を得る。
#[utoipa::path(
    post,
    path = "/files",
    request_body = UploadRequest,
    responses(
        (status = 200, description = "アップロードチケット", body = UploadTicketResponse),
        (status = 400, description = "不正なリクエスト"),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "親フォルダが無い"),
        (status = 409, description = "内容更新の版の衝突（base_version が古い）"),
    ),
    security(("session" = [])),
)]
pub async fn begin_upload(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<UploadRequest>,
) -> Result<Json<UploadTicketResponse>, ApiError> {
    let ticket = state
        .storage
        .begin_upload_with_base(
            &ctx,
            req.parent_id,
            req.name.as_deref().unwrap_or(""),
            &req.content_type,
            &req.sha256,
            req.size,
            req.target_node_id,
            req.base_version,
            trace.as_deref(),
        )
        .await?;
    Ok(Json(UploadTicketResponse {
        upload_id: ticket.upload_id,
        upload_url: ticket.upload_url,
    }))
}

/// finalize: 直 PUT 後に内容を検証し、ノード化する。
#[utoipa::path(
    post,
    path = "/files/{upload_id}/finalize",
    params(("upload_id" = Uuid, Path, description = "declare で得た upload_id")),
    responses(
        (status = 200, description = "確定したファイル", body = NodeResponse),
        (status = 400, description = "整合性エラー（ハッシュ不一致・未アップロード）"),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "upload_id が無い"),
        (status = 409, description = "同名衝突・内容更新の版の衝突（base_version が古い）"),
    ),
    security(("session" = [])),
)]
pub async fn finalize_upload(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(upload_id): Path<Uuid>,
) -> Result<Json<NodeResponse>, ApiError> {
    let node = state
        .storage
        .finalize_upload(&ctx, upload_id, trace.as_deref())
        .await?;
    Ok(Json(node.into()))
}

/// presigned GET URL を発行する（短 TTL）。
#[utoipa::path(
    get,
    path = "/files/{id}/download-url",
    params(("id" = Uuid, Path, description = "ファイル ID")),
    responses(
        (status = 200, description = "ダウンロード URL", body = DownloadUrlResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
    ),
    security(("session" = [])),
)]
pub async fn download_url(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<DownloadUrlResponse>, ApiError> {
    let ticket = state
        .storage
        .issue_download_url(&ctx, id, trace.as_deref())
        .await?;
    Ok(Json(DownloadUrlResponse {
        url: ticket.url,
        expires_in_secs: ticket.expires_in_secs,
    }))
}

/// ファイルメタを取得する。
#[utoipa::path(
    get,
    path = "/files/{id}",
    params(("id" = Uuid, Path, description = "ファイル ID")),
    responses(
        (status = 200, description = "ファイルメタ", body = NodeResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
    ),
    security(("session" = [])),
)]
pub async fn get_file(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<NodeResponse>, ApiError> {
    let node = state
        .storage
        .get_metadata(&ctx, id, trace.as_deref())
        .await?;
    Ok(Json(node.into()))
}

/// リネーム・移動（指定フィールドのみ反映）。
#[utoipa::path(
    patch,
    path = "/files/{id}",
    params(("id" = Uuid, Path, description = "ファイル ID")),
    request_body = UpdateFileRequest,
    responses(
        (status = 200, description = "更新後のファイル", body = NodeResponse),
        (status = 400, description = "不正なリクエスト"),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
        (status = 409, description = "同名衝突・版の衝突（`version_conflict`・`current_version` 付き）", body = crate::error_body::DriveConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn update_file(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateFileRequest>,
) -> Result<Json<NodeResponse>, ApiError> {
    // move と rename を 1 トランザクションで原子的に適用する（部分適用を防ぐ）。
    let node = state
        .storage
        .update_file_with_base(
            &ctx,
            id,
            req.name.as_deref(),
            req.parent_id,
            req.base_version,
            trace.as_deref(),
        )
        .await?;
    Ok(Json(node.into()))
}

/// 論理削除（ゴミ箱へ）。
#[utoipa::path(
    delete,
    path = "/files/{id}",
    params(
        ("id" = Uuid, Path, description = "ファイル ID"),
        DeleteFileQuery,
    ),
    responses(
        (status = 204, description = "削除済み"),
        (status = 400, description = "クエリの値が不正"),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
        (status = 409, description = "版の衝突（`version_conflict`・`current_version` 付き）・並行の移動や改名が続いて確定できなかった（`code` なし）", body = crate::error_body::DriveConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn delete_file(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Query(q): Query<DeleteFileQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .storage
        .soft_delete_file_with_base(&ctx, id, q.base_version, trace.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// ゴミ箱からの復元。
#[utoipa::path(
    post,
    path = "/files/{id}/restore",
    params(("id" = Uuid, Path, description = "ファイル ID")),
    responses(
        (status = 200, description = "復元したファイル", body = NodeResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "認可されていない"),
        (status = 404, description = "ファイルが無い"),
        (status = 409, description = "同名衝突"),
    ),
    security(("session" = [])),
)]
pub async fn restore_file(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<NodeResponse>, ApiError> {
    let node = state
        .storage
        .restore_file(&ctx, id, trace.as_deref())
        .await?;
    Ok(Json(node.into()))
}

#[cfg(test)]
mod tests {
    use crate::routes::{
        collab::{CreateNoteRequest, CreateSlideRequest},
        documents::{CreateDocumentRequest, CreateSheetRequest},
        files::UploadRequest,
        store_org_templates::UseOrgTemplateRequest,
        tabular::SaveRequest,
    };
    use serde_json::{json, Value};
    use storage::SaveDestination::{self, Folder, Omitted, Top};
    use uuid::Uuid;

    /// 保存先を受ける API は、どれも省略・`null` を「省略」、`"root"` を「トップ」、ID を「フォルダ」として受ける。
    #[test]
    fn create_requests_tell_omitted_from_top() {
        macro_rules! parent_of {
            ($t:ty) => {
                |v: Value| serde_json::from_value::<$t>(v).map(|r| r.parent_id)
            };
        }
        type Parse = fn(Value) -> serde_json::Result<SaveDestination>;
        let parsers: [(&str, Parse); 7] = [
            ("/files", parent_of!(UploadRequest)),
            ("/notes", parent_of!(CreateNoteRequest)),
            ("/slides", parent_of!(CreateSlideRequest)),
            ("/documents", parent_of!(CreateDocumentRequest)),
            ("/sheets", parent_of!(CreateSheetRequest)),
            ("/tabular/save", parent_of!(SaveRequest)),
            (
                "/store/org-templates/{id}/use",
                parent_of!(UseOrgTemplateRequest),
            ),
        ];
        let id = Uuid::new_v4();
        let base = json!({ "name": "a", "content_type": "text/plain", "size": 1, "sha256": "", "csv": "" });
        for (path, parse) in parsers {
            assert_eq!(parse(base.clone()).unwrap(), Omitted, "{path}");
            for (parent, want) in [
                (Value::Null, Omitted),
                (json!("root"), Top),
                (json!(id), Folder(id)),
            ] {
                let mut body = base.clone();
                body["parent_id"] = parent;
                assert_eq!(parse(body).unwrap(), want, "{path}");
            }
            let mut body = base.clone();
            body["parent_id"] = json!("経理");
            assert!(parse(body).is_err(), "{path}");
        }
    }
}
