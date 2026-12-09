//! 一太郎（.jtd）を Word（.docx）に変換して保存する（トラックJTD・JTD.7）。
//!
//! - `POST /files/{id}/convert-to-docx`: ドライブのメニューの「Word に変換」。**元のファイルは
//!   変えず**、同じフォルダに `<元の名前>.docx` を作る（同名があれば ` (2)` を付ける）。
//!
//! 読み出しは閲覧権限、書き込みは親フォルダの作成権限で、どちらも発話ユーザーの
//! `AuthContext` のまま StorageService を通す（監査・版は書き込み側）。変換の本体と防御は
//! `office::convert_jtd_file` → `jtd::convert_to_docx`。
//!
//! 断るときは `code` と、画面にそのまま出せる日本語の `message` を返す（[`ConvertRefusedBody`]）。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ApiError;
use crate::extract::{AuthContextExt, TraceIdExt};
use crate::routes::files::NodeResponse;
use crate::server::{AccessPolicy, RouteDecl};
use crate::state::AppState;

/// 見えない・無いファイル（存在を秘匿する決まった文）。
const NOT_FOUND: &str = "ファイルが見つかりません。削除されたか、見る権限がありません。";
/// 変換後のファイルを置けない。
const FORBIDDEN: &str =
    "このフォルダーにファイルを作る権限がありません。作れるフォルダーに移してから変換してください。";
/// 同名のファイルが埋まっている。
const CONFLICT: &str =
    "同じ名前の Word ファイルが多すぎるため保存できません。名前を整理してから試してください。";

pub(crate) fn file_convert_route_decls() -> Vec<RouteDecl> {
    vec![RouteDecl::new(
        "/files/{id}/convert-to-docx",
        &["POST"],
        AccessPolicy::Session,
        || post(convert_to_docx),
    )]
}

/// 変換を断った理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConvertRefusedCode {
    /// ファイルが無い・見えない（404・存在を秘匿する）。
    NotFound,
    /// 変換後のファイルを置く権限が無い（403）。
    Forbidden,
    /// 一太郎の文書でない・読み取れない・大きすぎる・時間内に終わらない（400）。
    NotConvertible,
    /// 同名のファイルが埋まっている（409）。
    Conflict,
}

/// 変換を断ったときの本文（`message` は画面にそのまま出せる日本語）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConvertRefusedBody {
    pub status: u16,
    pub title: String,
    pub code: ConvertRefusedCode,
    pub message: String,
}

/// 断るか、ほかの誤り（[`ApiError`]）。
pub enum Refusal {
    Refused(ConvertRefusedCode, String),
    Api(ApiError),
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (code, message) = match self {
            Refusal::Refused(code, message) => (code, message),
            Refusal::Api(e) => return e.into_response(),
        };
        let status = match code {
            ConvertRefusedCode::NotFound => StatusCode::NOT_FOUND,
            ConvertRefusedCode::Forbidden => StatusCode::FORBIDDEN,
            ConvertRefusedCode::NotConvertible => StatusCode::BAD_REQUEST,
            ConvertRefusedCode::Conflict => StatusCode::CONFLICT,
        };
        let body = ConvertRefusedBody {
            status: status.as_u16(),
            title: status.canonical_reason().unwrap_or("Error").to_string(),
            code,
            message,
        };
        (status, Json(body)).into_response()
    }
}

fn from_office(error: office::OfficeError) -> Refusal {
    match error {
        office::OfficeError::Invalid(message) => {
            Refusal::Refused(ConvertRefusedCode::NotConvertible, message)
        }
        office::OfficeError::NotFound
        | office::OfficeError::Storage(
            storage::StorageError::NotFound | storage::StorageError::Forbidden,
        ) => Refusal::Refused(ConvertRefusedCode::NotFound, NOT_FOUND.into()),
        office::OfficeError::Storage(other) => Refusal::Api(other.into()),
        other => Refusal::Api(ApiError::Internal(other.to_string())),
    }
}

fn from_write(error: storage::StorageError) -> Refusal {
    match error {
        storage::StorageError::Forbidden | storage::StorageError::NotFound => {
            Refusal::Refused(ConvertRefusedCode::Forbidden, FORBIDDEN.into())
        }
        storage::StorageError::Conflict => {
            Refusal::Refused(ConvertRefusedCode::Conflict, CONFLICT.into())
        }
        other => Refusal::Api(other.into()),
    }
}

/// 一太郎の文書を Word に変換し、同じフォルダに保存する。
#[utoipa::path(
    post,
    path = "/files/{id}/convert-to-docx",
    params(("id" = Uuid, Path, description = "一太郎（.jtd）のファイル ID")),
    responses(
        (status = 201, description = "変換して保存した Word ファイル", body = NodeResponse),
        (status = 400, description = "変換できない（`not_convertible`）", body = ConvertRefusedBody),
        (status = 401, description = "未認証"),
        (status = 403, description = "保存先に作れない（`forbidden`）", body = ConvertRefusedBody),
        (status = 404, description = "ファイルが無い・見えない（`not_found`）", body = ConvertRefusedBody),
        (status = 409, description = "同名のファイルが埋まっている（`conflict`）", body = ConvertRefusedBody),
    ),
    security(("session" = [])),
)]
pub async fn convert_to_docx(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<NodeResponse>), Refusal> {
    let converted = office::convert_jtd_file(&state.storage, &ctx, id, trace.as_deref())
        .await
        .map_err(from_office)?;
    let node = state
        .storage
        .write_file_unique_internal(
            &ctx,
            converted.source.parent_id,
            &converted.name,
            &converted.bytes,
            converted.content_type(),
            trace.as_deref(),
        )
        .await
        .map_err(from_write)?;
    Ok((StatusCode::CREATED, Json(NodeResponse::from(node))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::panic)]
    fn refused(r: Refusal) -> (ConvertRefusedCode, String) {
        match r {
            Refusal::Refused(code, message) => (code, message),
            Refusal::Api(e) => panic!("断るはずが別の誤り: {e:?}"),
        }
    }

    #[test]
    fn unreadable_files_keep_the_reason() {
        let (code, message) = refused(from_office(office::OfficeError::Invalid(
            "読めません".into(),
        )));
        assert_eq!(code, ConvertRefusedCode::NotConvertible);
        assert_eq!(message, "読めません");
    }

    #[test]
    fn hidden_and_missing_files_look_the_same() {
        for error in [
            office::OfficeError::NotFound,
            office::OfficeError::Storage(storage::StorageError::NotFound),
            office::OfficeError::Storage(storage::StorageError::Forbidden),
        ] {
            assert_eq!(
                refused(from_office(error)),
                (ConvertRefusedCode::NotFound, NOT_FOUND.into())
            );
        }
    }

    #[test]
    fn write_errors_say_what_to_do() {
        assert_eq!(
            refused(from_write(storage::StorageError::Forbidden)),
            (ConvertRefusedCode::Forbidden, FORBIDDEN.into())
        );
        assert_eq!(
            refused(from_write(storage::StorageError::Conflict)),
            (ConvertRefusedCode::Conflict, CONFLICT.into())
        );
        assert!(matches!(
            from_write(storage::StorageError::Invalid("x".into())),
            Refusal::Api(_)
        ));
    }

    #[test]
    fn refusals_carry_their_status() {
        for (code, status) in [
            (ConvertRefusedCode::NotFound, StatusCode::NOT_FOUND),
            (ConvertRefusedCode::Forbidden, StatusCode::FORBIDDEN),
            (ConvertRefusedCode::NotConvertible, StatusCode::BAD_REQUEST),
            (ConvertRefusedCode::Conflict, StatusCode::CONFLICT),
        ] {
            let response = Refusal::Refused(code, "理由".into()).into_response();
            assert_eq!(response.status(), status);
        }
    }
}
