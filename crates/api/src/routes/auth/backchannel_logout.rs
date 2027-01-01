//! `POST /auth/backchannel-logout` — OIDC Back-Channel Logout の受け口（#91）。
//!
//! Keycloak がユーザーのセッション終了（ログアウト・**管理者による無効化/削除**）時に
//! `logout_token`（JWT）を form-encoded で POST する。これを検証し、対象セッションを
//! サーバ側で即時失効させることで、access token 寿命（最大 `accessTokenLifespan`）を待たずに
//! 退職者・侵害アカウントを遮断する。
//!
//! ブラウザ由来のリクエストではない（Cookie も CSRF も無い）ため public ルートに置くが、
//! logout_token の署名・iss・aud（RP=client_id）・logout イベント宣言・nonce 不在を検証する
//! ことで、通常の access/id token を提示しての誤用を弾く（[`verify_logout_token`]）。
//!
//! [`verify_logout_token`]: crate::middleware::auth::verify_logout_token

use std::time::Duration;

use axum::{extract::State, http::StatusCode, Form};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::{
    device::stop::{stop_devices, Stop},
    error::ApiError,
    middleware::auth::{verify_logout_token, LOGOUT_TOKEN_MAX_AGE_SECS},
    state::AppState,
};

#[derive(Debug, Deserialize)]
pub struct BackchannelLogoutForm {
    logout_token: String,
}

/// logout_token を検証し、対象セッションを失効させる。
///
/// - `sid` があれば当該 SSO セッションのみ失効（他デバイスは残す）。登録した PC（Shiki Desktop）は止めない。
///   ふつうのブラウザのログアウトでも届くので、止めると PC の登録まで消える。
/// - `sid` が無く `sub` のみなら当該ユーザーの全セッションを失効（無効化/削除シナリオ）。
///   登録した PC も全部止める。
///
/// OIDC BCL §2.8 に従い、成功は 200＋`Cache-Control: no-store`。検証失敗は 400。
pub async fn backchannel_logout(
    State(state): State<AppState>,
    Form(form): Form<BackchannelLogoutForm>,
) -> Result<(StatusCode, [(axum::http::HeaderName, &'static str); 1]), ApiError> {
    let claims = verify_logout_token(&state, &form.logout_token)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "backchannel logout: logout_token 検証に失敗");
            ApiError::BadRequest("logout_token が不正です".into())
        })?;

    // リプレイ防止（OIDC BCL §2.6）: jti を鮮度窓＋スキュー分だけ記録し、既出なら再処理しない。
    // verify_logout_token が jti の存在を保証する。Keycloak の正当な再送（タイムアウト等）と
    // 攻撃的リプレイのどちらも、ブラウザのセッションには触れずに 200 を返す。
    let jti = claims.jti.as_deref().unwrap_or_default();
    let replay_ttl = Duration::from_secs((LOGOUT_TOKEN_MAX_AGE_SECS * 2) as u64);
    if !state.sessions.register_jti(jti, replay_ttl).await? {
        // 登録した PC だけは、前の回に台帳へ書けずに残っていれば、ここで止める。済んでいるかは、通知が出た時刻より
        // 前に登録した PC が残っているかで分かるので、済んだ通知をもう一度受けても何も起きない（後から登録し直した
        // PC も止めない）。
        if let (None, Some(sub)) = (&claims.sid, &claims.sub) {
            // iat は検証済みで必ずある。無ければ何も止めない側に倒す。
            let sent = claims.iat.and_then(|t| DateTime::from_timestamp(t, 0));
            stop_all_devices(&state, sub, Some(sent.unwrap_or_default())).await?;
        }
        tracing::info!(jti, "backchannel logout: リプレイ/再送を検知（200 を返す）");
        return Ok((
            StatusCode::OK,
            [(axum::http::header::CACHE_CONTROL, "no-store")],
        ));
    }

    // sid 優先（当該セッションのみ）。無ければ sub で全セッション失効。
    let revoked = match (&claims.sid, &claims.sub) {
        (Some(sid), _) => state.sessions.delete_by_sid(sid).await?,
        (None, Some(sub)) => {
            // 片方が失敗しても、もう片方は行う。
            let (sessions, devices) = tokio::join!(
                state.sessions.delete_by_subject(sub),
                stop_all_devices(&state, sub, None)
            );
            devices?;
            sessions?
        }
        // verify_logout_token が sub/sid のどちらかを保証するため到達しない。
        (None, None) => 0,
    };
    tracing::info!(
        sid = ?claims.sid,
        sub = ?claims.sub,
        revoked,
        "backchannel logout: セッションを失効"
    );

    Ok((
        StatusCode::OK,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
    ))
}

/// 利用者の登録した PC を全部止める（`before` があれば、それまでに登録したものだけ）。
async fn stop_all_devices(
    state: &AppState,
    sub: &str,
    before: Option<DateTime<Utc>>,
) -> Result<(), ApiError> {
    if state.devices.is_none() {
        return Ok(());
    }
    let stop = Stop {
        user_id: sub.to_owned(),
        reason: device::RevokeReason::Logout,
        before,
        here: None,
        trace_id: None,
    };
    stop_devices(state, stop).await.map_err(|_| {
        ApiError::ServiceUnavailable("登録した PC を止められません（裏で続ける）".into())
    })
}
