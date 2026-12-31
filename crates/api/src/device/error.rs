//! 端末の API のエラー（契約 §7）。アプリは `code` だけで分岐する。

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use device::{DeviceError, ProofError, TokenError};
use serde::Serialize;
use utoipa::ToSchema;

/// 端末の API のエラーの本文。
#[derive(Debug, Serialize, ToSchema)]
pub struct DeviceErrorBody {
    pub status: u16,
    pub title: String,
    /// 分岐に使う符号（`token_expired`・`device_revoked` など）。
    pub code: String,
    /// 利用者に見せてよい日本語。
    pub message: String,
    /// `clock_skew` のときだけ。サーバーの時刻（UNIX 秒）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_time: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceApiError {
    InvalidRequest,
    InvalidGrant,
    InvalidProof,
    ClockSkew,
    InvalidToken,
    TokenExpired,
    LoginRequired,
    DeviceRevoked,
    RegistrationDisabled,
    Forbidden,
    DeviceLimit,
    DeviceKeyInUse,
    TemporarilyUnavailable,
}

impl DeviceApiError {
    pub const fn code(self) -> &'static str {
        self.parts().1
    }

    const fn parts(self) -> (StatusCode, &'static str, &'static str) {
        use DeviceApiError as E;
        const UNAUTHORIZED: StatusCode = StatusCode::UNAUTHORIZED;
        match self {
            E::InvalidRequest => (
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "要求の形が正しくありません",
            ),
            E::InvalidGrant => (
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "期限が切れたか、もう使われています。最初からやり直してください",
            ),
            E::InvalidProof => (
                UNAUTHORIZED,
                "invalid_proof",
                "この PC の確認ができませんでした",
            ),
            E::ClockSkew => (UNAUTHORIZED, "clock_skew", "PC の時計がずれています"),
            E::InvalidToken => (UNAUTHORIZED, "invalid_token", "接続をやり直してください"),
            E::TokenExpired => (UNAUTHORIZED, "token_expired", "接続の期限が切れました"),
            E::LoginRequired => (
                UNAUTHORIZED,
                "login_required",
                "もう一度ログインしてください",
            ),
            E::DeviceRevoked => (UNAUTHORIZED, "device_revoked", "この PC は外されています"),
            E::RegistrationDisabled => (
                StatusCode::FORBIDDEN,
                "registration_disabled",
                "組織の設定で、PC を登録できません。管理者に連絡してください",
            ),
            E::Forbidden => (StatusCode::FORBIDDEN, "forbidden", "この接続では使えません"),
            E::DeviceLimit => (
                StatusCode::CONFLICT,
                "device_limit",
                "登録できる PC の数を超えています。使っていない PC を外してください",
            ),
            E::DeviceKeyInUse => (
                StatusCode::CONFLICT,
                "device_key_in_use",
                "この PC の鍵は登録に使えません。最初からやり直してください",
            ),
            E::TemporarilyUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "一時的に使えません。少し待ってからやり直してください",
            ),
        }
    }
}

impl IntoResponse for DeviceApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = self.parts();
        let body = DeviceErrorBody {
            status: status.as_u16(),
            title: status.canonical_reason().unwrap_or("Error").into(),
            code: code.into(),
            message: message.into(),
            server_time: (self == DeviceApiError::ClockSkew)
                .then(|| chrono::Utc::now().timestamp()),
        };
        (status, Json(body)).into_response()
    }
}

impl From<DeviceError> for DeviceApiError {
    fn from(e: DeviceError) -> Self {
        match e {
            DeviceError::InvalidGrant => DeviceApiError::InvalidGrant,
            DeviceError::RegistrationDisabled => DeviceApiError::RegistrationDisabled,
            DeviceError::TooManyDevices => DeviceApiError::DeviceLimit,
            DeviceError::KeyInUse => DeviceApiError::DeviceKeyInUse,
            DeviceError::Db(_) | DeviceError::Crypto(_) | DeviceError::Corrupt => {
                tracing::error!(error = %e, "端末の台帳を使えません");
                DeviceApiError::TemporarilyUnavailable
            }
        }
    }
}

/// Web のセッションの側の API（一覧・失効・ログイン）で使う。利用者に返す失敗はここへ来る前に分ける。
impl From<DeviceError> for crate::error::ApiError {
    fn from(e: DeviceError) -> Self {
        crate::error::ApiError::Internal(format!("device: {e}"))
    }
}

impl From<ProofError> for DeviceApiError {
    fn from(e: ProofError) -> Self {
        match e {
            ProofError::ClockSkew => DeviceApiError::ClockSkew,
            _ => DeviceApiError::InvalidProof,
        }
    }
}

impl From<TokenError> for DeviceApiError {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::Expired => DeviceApiError::TokenExpired,
            TokenError::Invalid => DeviceApiError::InvalidToken,
            TokenError::Issue => DeviceApiError::TemporarilyUnavailable,
        }
    }
}

impl From<crate::session::SessionError> for DeviceApiError {
    fn from(e: crate::session::SessionError) -> Self {
        tracing::error!(error = %e, "セッションのストアを使えません");
        DeviceApiError::TemporarilyUnavailable
    }
}
