//! セッションミドルウェア（Cookie → セッション → `Principal`）。Bearer 版を置換する。
//!
//! - 不透明セッション Cookie からストアのセッションを引き、`Principal` + `tenant_id` + org を
//!   extension に載せる（`claims.rs` / `extract/*` / OpenFGA 経路は再利用）。
//! - access token が期限前ならサーバ側で refresh ローテーション（downstream の
//!   token-exchange が 401 にならないように）。refresh も失効ならセッション破棄→401。
//! - 状態変更系メソッドには double-submit CSRF を検証する。

use std::time::Duration;

use axum::{
    extract::{Request, State},
    http::Method,
    middleware::Next,
    response::Response,
};
use axum_extra::extract::cookie::CookieJar;

use crate::{
    error::ApiError,
    extract::{resolve_org, OrgId, SessionAccessToken, TenantId},
    middleware::claims,
    oidc,
    routes::auth::CSRF_HEADER,
    session::{decode_session_cookie, SessionRecord, CSRF_COOKIE, SESSION_COOKIE},
    state::AppState,
};

/// 保護ルートに適用する axum middleware。セッション確立で `Principal` を載せる。
pub async fn require_session(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let jar = CookieJar::from_headers(req.headers());
    let session_cfg = &state.config.session;

    // Cookie からテナントスコープ＋ session id を復元する（multi テナントの session 引きに必須）。
    let cookie_value = jar
        .get(SESSION_COOKIE)
        .map(|c| c.value().to_string())
        .ok_or(ApiError::Unauthorized)?;
    let (session_id, tenant_id) =
        decode_session_cookie(&cookie_value).ok_or(ApiError::Unauthorized)?;
    let (session_id, tenant_id) = (session_id.to_string(), tenant_id.to_string());
    // Cookie 由来の tenant も文字ポリシーを通す（ストアに同名のキーがあっても信用しない）。
    let tenant = authz::TenantId::parse(tenant_id.as_str()).map_err(|_| ApiError::Unauthorized)?;

    let mut record = state
        .sessions
        .get(&tenant_id, &session_id)
        .await?
        .ok_or(ApiError::Unauthorized)?;
    // Cookie のテナントとレコードのテナントが食い違えば改竄として拒否（防御的・越境遮断）。
    if record.tenant_id != tenant_id {
        tracing::warn!("session cookie のテナントとレコードが不一致（改竄の疑い）");
        return Err(ApiError::Unauthorized);
    }

    // 状態変更系は double-submit CSRF を検証（ヘッダ == CSRF Cookie == session.csrf_token）。
    if is_state_changing(req.method()) {
        verify_csrf(&jar, &req, &record.csrf_token)?;
    }

    // PC に結び付いたセッションは、その PC が今も使えるかを台帳で確かめる（失効は次の要求から効く）。
    if let Some(binding) = record.device.clone() {
        record =
            crate::device::session::check(&state, &tenant, &session_id, record, binding).await?;
    }

    // access token が leeway 内なら refresh でローテーション更新する。
    let now = chrono::Utc::now().timestamp();
    if record.access_expires_at - now <= session_cfg.refresh_leeway_secs {
        match record.refresh_token.clone() {
            Some(refresh_token) => {
                record =
                    refresh_session(&state, &tenant_id, &session_id, record, &refresh_token, now)
                        .await?;
                // role reconciliation を refresh 周期でも実行する（#91 H-1）。ログイン時のみだと
                // refresh で延命される長寿命セッションが IdP 側で剥奪済みの role を再ログインまで
                // 保持し続ける。ここで claims↔FGA を diff 同期し、失効窓を access token 寿命
                // （≒refresh 周期）まで縮める。組織の member も同じ周期でそろえる（D-130・組織を
                // 離れた人がアプリのゲートウェイで組織に入り続けない）。login と同じく detached・
                // best-effort でリクエストレイテンシに載せない。
                tokio::spawn(crate::routes::auth::sync_memberships(
                    state.clone(),
                    record.principal.clone(),
                    tenant.clone(),
                ));
            }
            None => {
                // refresh token が無く access も期限切れなら失効扱い。
                if record.access_expires_at <= now {
                    let _ = state.sessions.delete(&tenant_id, &session_id).await;
                    return Err(ApiError::Unauthorized);
                }
            }
        }
    }

    // principal + tenant_id を extension に載せる（AuthContext extractor が取り出す）。
    // IdP の access token（本人権限で Keycloak Account API を呼ぶハンドラ用。外へは出さない）。
    // org は解決済み tenant_id 配下の group だけから解く（#811・他テナントの group を拾わない）。
    let org = resolve_org(&record.principal, &tenant_id, &state.config.auth);
    crate::telemetry::record_auth_on_span(&tenant_id, &record.principal.id);
    req.extensions_mut()
        .insert(SessionAccessToken(record.access_token));
    req.extensions_mut().insert(record.principal);
    req.extensions_mut().insert(TenantId(tenant));
    req.extensions_mut().insert(OrgId(org));
    Ok(next.run(req).await)
}

/// access token を refresh でローテーションし、更新済みセッションを返す。
///
/// 失効・競合・一過性障害・claim 追従を区別して扱う:
/// - 成功: 新トークンを保存。principal を新 access token のクレームから再導出して claim 変化に追従。
///   保存は **update_if_present**（logout 中の削除をまたいでも復活させない＝即時失効を守る）。
/// - 4xx(invalid_grant): refresh token 失効。ただし並行リクエストが先にローテーション済みの
///   可能性があるため再読込し、有効なら継続。無ければセッション破棄→401。
/// - transport/5xx(一過性): セッションは破棄しない。access がまだ有効なら継続、期限切れなら 503 相当。
async fn refresh_session(
    state: &AppState,
    tenant_id: &str,
    session_id: &str,
    mut record: SessionRecord,
    refresh_token: &str,
    now: i64,
) -> Result<SessionRecord, ApiError> {
    let session_cfg = &state.config.session;
    match oidc::refresh_tokens(&state.http, &state.config.auth, refresh_token).await {
        Ok(tokens) => {
            // 新 access token のクレームから principal を再導出（IdP の group/roles 変更等に追従）。
            // backchannel TLS で得た信頼済みトークンのため署名再検証はしない（claims.rs 参照）。
            // 万一クレームを取り出せなければ fail-closed（古い principal で継続させない）。
            let claims = claims::decode_claims_insecure(&tokens.access_token)?;
            // Keycloak sid が変わる可能性は低いが、新トークンの値へ追従させる（#91）。
            if claims.sid.is_some() {
                record.keycloak_sid = claims.sid.clone();
            }
            record.principal = refreshed_principal(state, tenant_id, session_id, claims).await?;
            // 新トークンの tenant とセッションの tenant を再照合する（#91 L-2）。retenant（#89）等で
            // IdP の tenant 属性が変わった場合、旧 tenant のセッションを fail-closed で破棄し、
            // 再ログイン（新 claim）へ誘導する（FGA は旧名前空間を deny するため越境はしないが、
            // stale セッションを残さない）。
            let fresh_tenant =
                crate::extract::resolve_tenant_id(&record.principal, &state.config.auth)?;
            if fresh_tenant != tenant_id {
                tracing::warn!(
                    session_tenant = %tenant_id,
                    claim_tenant = %fresh_tenant,
                    "refresh 後の tenant claim がセッションと不一致（セッションを破棄）"
                );
                let _ = state.sessions.delete(tenant_id, session_id).await;
                return Err(ApiError::Unauthorized);
            }
            record.access_token = tokens.access_token;
            if tokens.refresh_token.is_some() {
                record.refresh_token = tokens.refresh_token;
            }
            if tokens.id_token.is_some() {
                record.id_token = tokens.id_token;
            }
            record.access_expires_at = now + tokens.expires_in;

            let updated = state
                .sessions
                .update_if_present(
                    tenant_id,
                    session_id,
                    &record,
                    Duration::from_secs(session_cfg.ttl_secs),
                )
                .await?;
            if !updated {
                // 飛行中に logout 等で削除された。復活させず失効として扱う。
                return Err(ApiError::Unauthorized);
            }
            Ok(record)
        }
        Err(err) if err.is_client_error() => {
            // invalid_grant。並行リクエストが先にローテーション済みなら再読込で継続。
            match state.sessions.get(tenant_id, session_id).await? {
                Some(fresh) if fresh.access_expires_at - now > session_cfg.refresh_leeway_secs => {
                    Ok(fresh)
                }
                _ => {
                    tracing::info!(error = %err, "refresh token 失効。セッションを破棄");
                    let _ = state.sessions.delete(tenant_id, session_id).await;
                    Err(ApiError::Unauthorized)
                }
            }
        }
        Err(err) => {
            // 一過性障害（transport/5xx）。セッションは破棄しない。
            if record.access_expires_at > now {
                // access はまだ有効。今回は更新を諦めて現行トークンで継続。
                tracing::warn!(error = %err, "refresh 一過性失敗。現行 access で継続");
                Ok(record)
            } else {
                tracing::warn!(error = %err, "refresh 一過性失敗かつ access 期限切れ");
                Err(ApiError::Internal(format!("token refresh 一時失敗: {err}")))
            }
        }
    }
}

/// refresh で受け取ったクレームから principal を組み直す（[`claims::principal_from_claims`]）。
///
/// sub が利用者の id に使えなければ（D-205・この決まりより前にできたセッションの人）、セッションを捨てて 401 にする
/// （古い principal で続けさせない・ログインと同じく入口で断る）。
async fn refreshed_principal(
    state: &AppState,
    tenant_id: &str,
    session_id: &str,
    claims: claims::Claims,
) -> Result<authz::Principal, ApiError> {
    match claims::principal_from_claims(claims) {
        Ok(principal) => Ok(principal),
        Err(e) => {
            tracing::warn!(error = %e, "refresh 後の sub が利用者の id に使えません（セッションを破棄）");
            let _ = state.sessions.delete(tenant_id, session_id).await;
            Err(ApiError::Unauthorized)
        }
    }
}

/// 副作用のある HTTP メソッドか（CSRF 検証対象）。
fn is_state_changing(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// double-submit CSRF を検証する。ヘッダ == CSRF Cookie かつ session の値とも一致を要求。
fn verify_csrf(jar: &CookieJar, req: &Request, session_csrf: &str) -> Result<(), ApiError> {
    let header = req.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok());
    let cookie = jar
        .get(CSRF_COOKIE)
        .map(axum_extra::extract::cookie::Cookie::value);
    match (header, cookie) {
        (Some(h), Some(c)) if !h.is_empty() && h == c && h == session_csrf => Ok(()),
        _ => Err(ApiError::Forbidden),
    }
}
