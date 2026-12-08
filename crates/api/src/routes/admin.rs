//! テナント・プロビジョニング admin API（SAAS.2 / #87）。
//!
//! `/admin/*` は BFF セッションではなく **Bearer JWT（provisioner service account）** で
//! 認証する管理プレーン。単一の [`require_provisioner`] middleware が
//! JWT 検証（iss/aud/exp/JWKS）＋ `azp == auth.provisioner_client_id` を一律強制し、
//! ハンドラ個別のチェックを持たない（宣言的・集中 PEP）。
//! **config（provisioner 資格情報）が無ければルート自体を組み込まない**（fail-closed）。
//!
//! テナント作成/削除はテナント横断の操作のため `AuthContext` を取らず、対象 tenant_id を
//! 明示引数で受ける（アンビエントではなく明示スコープ）。

use axum::{
    extract::{Extension, Path, Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::Next,
    response::Response,
    Json,
};
use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    config::{AuthConfig, Tenancy},
    error::ApiError,
    extract::validate_tenant_id,
    keycloak_admin::KeycloakAdmin,
    middleware::auth::verify_access_token,
    state::AppState,
};

/// 認証済み provisioner の識別子（監査 actor 用・#91 M-7）。`azp`（トークン発行 client）を
/// 運び、ハンドラが監査ログの actor 列に刻む。request extension で受け渡す。
#[derive(Debug, Clone)]
pub struct ProvisionerIdentity(pub String);

/// `/admin/*` の認証 middleware。Bearer JWT を検証し、`azp` が provisioner client と
/// 一致することを要求する。失敗はすべて 401（存在秘匿はしない: admin API は発見可能でよい）。
/// 検証済みの `azp` を [`ProvisionerIdentity`] として extension に載せ、監査の actor に使う。
pub async fn require_provisioner(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    // config 未設定ならルートが組み込まれないため、ここに来る時点で Some のはずだが
    // 二重に fail-closed（設定が後から欠けても素通りさせない）。
    let Some((provisioner_id, _)) = state.config.auth.provisioner_credentials() else {
        return Err(ApiError::Unauthorized);
    };
    let token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError::Unauthorized)?;
    let claims = verify_access_token(&state, token).await?;
    let azp = claims.azp.as_deref();
    if azp != Some(provisioner_id) {
        tracing::warn!(
            ?azp,
            "admin API: azp が provisioner client と不一致（拒否）"
        );
        return Err(ApiError::Unauthorized);
    }
    // 監査 actor 用に検証済み azp を運ぶ（`provisioner:<azp>` で通常ユーザー subject と区別）。
    req.extensions_mut()
        .insert(ProvisionerIdentity(format!("provisioner:{provisioner_id}")));
    Ok(next.run(req).await)
}

/// テナント作成リクエスト。
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTenantRequest {
    /// テナント識別子（名前空間キー。`| : # @` 空白は不可）。
    pub tenant_id: String,
    /// 組織 slug（省略時は tenant_id と同値。Keycloak group 名になる）。
    #[serde(default)]
    pub org: Option<String>,
    pub display_name: String,
    /// 初期 admin ユーザーのメール。
    pub admin_email: String,
    /// 初期 admin の username（省略時は admin_email）。
    #[serde(default)]
    pub admin_username: Option<String>,
}

/// テナント作成応答。`temp_password` は**新規作成時のみ**返る（一度きり・保存されない）。
#[derive(Debug, Serialize, ToSchema)]
pub struct CreateTenantResponse {
    pub tenant_id: String,
    pub org: String,
    pub status: String,
    pub admin_user_id: String,
    /// 初期 admin の一時パスワード（初回ログインで変更必須）。既存ユーザーなら null。
    pub temp_password: Option<String>,
}

/// テナントを 1 操作で作成する（冪等・SAAS.2）。
///
/// tenant 行 upsert → Keycloak group/初期 admin → FGA org member タプル → directory 投入。
/// 各段は冪等で、途中失敗は同一リクエストの再実行で収束する。
#[utoipa::path(
    post,
    path = "/admin/tenants",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "テナントを作成した（既存なら現状を返す）", body = CreateTenantResponse),
        (status = 400, description = "不正な tenant_id / 入力"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 409, description = "auth.tenancy=single のためテナントを作成できない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn create_tenant(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Json(req): Json<CreateTenantRequest>,
) -> Result<(StatusCode, Json<CreateTenantResponse>), ApiError> {
    // single テナンシーでは全ログインが固定の `auth.tenant_id` へ解決されるため、ここで
    // テナントを作っても誰もそのテナントに入らず、利用者は固定テナントへ融合する（#808）。
    // 副作用（tenant 行・Keycloak・FGA）の前に fail-closed で拒否する。
    reject_unless_multi_tenant(&state.config.auth)?;
    // tenant_id は FGA 識別子/オブジェクトキーの名前空間になるため、空と禁止文字を拒否
    // （resolve_tenant_id と同一ルール。空はパスで DELETE できない幽霊テナントを生む）。
    if req.tenant_id.trim().is_empty() {
        return Err(ApiError::BadRequest("tenant_id が空です".into()));
    }
    validate_tenant_id(&req.tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    let org = req.org.clone().unwrap_or_else(|| req.tenant_id.clone());
    if org.trim().is_empty() || req.display_name.trim().is_empty() {
        return Err(ApiError::BadRequest("org / display_name が空です".into()));
    }
    // org は Keycloak group パス（`/tenants/<tenant>/<org>`）の 1 セグメントと FGA 識別子・
    // runtime org 解決に使われるため、tenant_id と同じ禁止文字ルール（`/` 含む）を適用する。
    validate_tenant_id(&org)
        .map_err(|_| ApiError::BadRequest("org に使用できない文字が含まれています".into()))?;
    let username = req
        .admin_username
        .clone()
        .unwrap_or_else(|| req.admin_email.clone());

    // 1. レジストリへ登録（tombstone の再利用は拒否）。
    let tenant = state
        .tenants
        .upsert_active(&req.tenant_id, &org, &req.display_name)
        .await?;

    // 2. Keycloak: テナント修飾の org group（`/tenants/<tenant>/<org>`）と初期 admin ユーザー（冪等）。
    //    素の `/{org}` にすると同じ slug の別テナントと group を共有してしまう（#811）。
    let kc = KeycloakAdmin::from_config(&state.http, &state.config.auth)
        .map_err(|e| ApiError::Internal(format!("keycloak admin: {e}")))?;
    kc.ensure_org_group(&req.tenant_id, &org)
        .await
        .map_err(|e| ApiError::Internal(format!("keycloak group: {e}")))?;
    let temp_password = generate_temp_password();
    let (admin_user_id, issued_password) = kc
        .ensure_tenant_admin(
            &req.tenant_id,
            &org,
            &username,
            &req.admin_email,
            &temp_password,
        )
        .await
        .map_err(|e| ApiError::Internal(format!("keycloak user: {e}")))?;

    // 3. FGA org member タプル（実行時と同じ ns 経路・冪等・監査つき）。
    state
        .storage
        .provision_tenant_admin(&req.tenant_id, &org, &admin_user_id, &actor.0)
        .await?;
    // 4. ユーザーディレクトリ（共有相手検索）へ投入（冪等 upsert）。
    state
        .directory
        .upsert_user(
            &admin_user_id,
            &req.tenant_id,
            &org,
            &req.admin_email,
            &req.admin_email,
        )
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateTenantResponse {
            tenant_id: tenant.tenant_id,
            org: tenant.org,
            status: tenant.status.as_str().to_string(),
            admin_user_id,
            temp_password: issued_password,
        }),
    ))
}

/// テナントを削除する（冪等・SAAS.2）。
///
/// 撤去順は fail-safe: まずアクセス面（セッション・IdP ユーザー）を落としてから
/// データ面（FGA タプル・オブジェクト・DB 行）を purge する。途中失敗は再実行で収束。
/// audit_log は削除証跡として**保持**する（改竄検知チェーン）。tenant 行は tombstone。
#[utoipa::path(
    delete,
    path = "/admin/tenants/{tenant_id}",
    params(("tenant_id" = String, Path, description = "テナント識別子")),
    responses(
        (status = 204, description = "テナントを撤去した（不在/撤去済みでも成功）"),
        (status = 400, description = "不正なtenant_id、またはバックアップ保護中"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 409, description = "auth.tenancy=single のためテナントを削除できない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn delete_tenant(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Path(tenant_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // single では全利用者が固定の `auth.tenant_id` に載っている。`mark_deleting` は登録簿に行が
    // 無くても冪等成功で先へ進むため、ここを通すと固定テナント（全データ）を purge し得る。
    // 作成と対称に fail-closed で拒否する（#808）。
    reject_unless_multi_tenant(&state.config.auth)?;
    validate_tenant_id(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    // 外部副作用より前に保護を確認し、全サブシステムとtombstone完了まで保持する。
    let typed_tenant = authz::TenantId::parse(tenant_id.as_str())
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let purge_guard = state.storage.begin_tenant_purge(&typed_tenant).await?;
    // 1. deleting へ（不在なら冪等成功）。org は登録簿から得る（無ければ tenant_id と同値とみなす）。
    // 1. 同じ排他セッションでdeletingを確定する。不在でもtombstone用の登録簿を残す。
    let tenant_scope = authz::TenantId::parse(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_idが不正です".into()))?;
    let directory_guard = state
        .directory
        .admin()
        .tenant_deletion_lease(&tenant_scope)
        .await?
        .ok_or(ApiError::Conflict)?;
    directory_guard
        .while_live(async {
            let org = directory_guard.mark_tenant_deleting(&tenant_scope).await?;

            // 2. セッション即時失効（新規ログインは次段の IdP ユーザー削除で塞ぐ）。
            let sessions = state.sessions.delete_tenant(&tenant_id).await?;
            tracing::info!(%tenant_id, sessions, "tenant purge: セッションを失効");

            // 3. Keycloak: tenant 属性一致ユーザーとテナントの group subtree を撤去（冪等）。
            let kc = KeycloakAdmin::from_config(&state.http, &state.config.auth)
                .map_err(|e| ApiError::Internal(format!("keycloak admin: {e}")))?;
            directory_guard.verify().await?;
            kc.delete_directory_integrations(&tenant_id)
                .await
                .map_err(crate::directory_admin::connection::keycloak_error)?;
            let users = kc
                .find_users_by_tenant(&tenant_id)
                .await
                .map_err(|e| ApiError::Internal(format!("keycloak users 検索: {e}")))?;
            for u in &users {
                directory_guard.verify().await?;
                kc.delete_user(&u.id)
                    .await
                    .map_err(|e| ApiError::Internal(format!("keycloak user 削除: {e}")))?;
            }
            // group はテナントで修飾されている（`/tenants/<tenant>/...`）ので、同じ org slug を使う
            // 他テナントの group を巻き込まずに subtree ごと消せる（#811）。
            directory_guard.verify().await?;
            kc.delete_tenant_groups(&tenant_id)
                .await
                .map_err(|e| ApiError::Internal(format!("keycloak group 削除: {e}")))?;
            // ステップ 2 と IdP ユーザー削除の間に完了したログインが新セッションを作る競合に備え、
            // IdP 側を塞いだ後にもう一度セッションを失効させる（belt-and-braces）。
            let late_sessions = state.sessions.delete_tenant(&tenant_id).await?;
            if late_sessions > 0 {
                tracing::info!(%tenant_id, late_sessions, "tenant purge: 競合セッションを追加失効");
            }

            // 4. データ面の purge（storage / RAG / 構造化データ。audit は保持）。
            directory_guard.verify().await?;
            purge_tenant_data(&state, &purge_guard, &org, &actor.0).await?;

            // 5. tombstone 化。
            directory_guard.verify().await?;
            state.tenants.mark_deleted(&tenant_id).await?;
            tracing::info!(%tenant_id, kc_users = users.len(), "tenant purge: 完了");
            Ok(StatusCode::NO_CONTENT)
        })
        .await?
}

/// テナントの自律エージェントポリシ設定リクエスト（#350）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct TenantAutonomousPolicyRequest {
    /// 全自動（bypass）承認モードを許可するか（false で org 全体の利用を禁止する）。
    pub allow_bypass: bool,
}

/// テナントの自律エージェントポリシを設定する（org 管理者キャップ・#350）。
///
/// `allow_bypass=false` で当該テナントの全自動（bypass）承認モードを禁止する。チャット API は
/// 明示エラーで弾き、実行中に残っていた bypass は承認必須へクランプされる（黙って実行しない）。
/// 変更は `tenant.autonomous_policy.set` として監査に残す（旧値と新値）。
#[utoipa::path(
    put,
    path = "/admin/tenants/{tenant_id}/autonomous-policy",
    params(("tenant_id" = String, Path, description = "テナント識別子")),
    request_body = TenantAutonomousPolicyRequest,
    responses(
        (status = 204, description = "ポリシを更新した"),
        (status = 400, description = "tenant_id が不正"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 404, description = "active なテナントが存在しない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn set_tenant_autonomous_policy(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Path(tenant_id): Path<String>,
    Json(req): Json<TenantAutonomousPolicyRequest>,
) -> Result<StatusCode, ApiError> {
    validate_tenant_id(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    // 書込と監査（`tenant.autonomous_policy.set`）は storage 側で同じ TX に入れる（#460）。
    let previous = state
        .tenants
        .set_autonomous_bypass(&tenant_id, req.allow_bypass, &actor.0)
        .await?
        .ok_or(ApiError::NotFound)?;
    tracing::info!(
        %tenant_id,
        allow_bypass = req.allow_bypass,
        previous,
        "自律エージェントの全自動の許可を更新しました"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// テナントのワークフロー実行履歴 保持期間の設定リクエスト（#448）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct TenantWorkflowRetentionRequest {
    /// 保持日数（1〜3650）。terminal になってからこの日数を過ぎた run 履歴を日次 GC が消す。
    ///
    /// **i64 で受けて範囲はハンドラで見る。** i32 で受けると `4000000000` のような桁溢れが
    /// `Json` 抽出の時点で 422 になり、範囲外は 400 という OpenAPI/運用ドキュメントの記述と
    /// 食い違う（同じ「範囲外」なのに値によって応答が変わる）。範囲自体は schema にも出して
    /// 生成クライアント側でも見えるようにする（受け口の型と許容範囲は別物）。
    #[schema(minimum = 1, maximum = 3650)]
    pub retention_days: i64,
}

/// テナントのワークフロー実行履歴の保持期間を設定する（#448）。
///
/// 起算は **run が terminal になった時刻**で、実行中の run は保持期間を跨いでも消えない。
/// 期限を過ぎた run と、その `step_execution` / `run_event` / `wait_subscription`（FK CASCADE）・
/// `effect_journal` を日次 GC が消す。既定は 90 日。
///
/// **短くする方向は即座に効く**（次回の日次 GC で、新しい期限を過ぎた履歴が消える）。監査要件で
/// 履歴が要る場合は縮める前に退避すること。変更は `tenant.workflow_retention.set` として監査に残す（旧値と新値）。
#[utoipa::path(
    put,
    path = "/admin/tenants/{tenant_id}/workflow-retention",
    params(("tenant_id" = String, Path, description = "テナント識別子")),
    request_body = TenantWorkflowRetentionRequest,
    responses(
        (status = 204, description = "保持期間を更新した"),
        (status = 400, description = "tenant_id または retention_days が不正（範囲外・桁溢れを含む）"),
        (status = 422, description = "リクエスト本文が JSON として不正（retention_days の欠落・型違い）"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 404, description = "active なテナントが存在しない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn set_tenant_workflow_retention(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Path(tenant_id): Path<String>,
    Json(req): Json<TenantWorkflowRetentionRequest>,
) -> Result<StatusCode, ApiError> {
    validate_tenant_id(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    // 範囲の正本は storage 側（DB の CHECK は `> 0` しか見ない）。i32 に収まらない値もここで
    // 400 に畳む（`i32::try_from` の失敗＝範囲外なので、検証と同じ扱いにする）。
    let days = i32::try_from(req.retention_days).map_err(|_| {
        ApiError::BadRequest(format!(
            "保持日数は {}〜{} 日で指定してください（指定値: {}）",
            storage::tenant::MIN_WORKFLOW_RETENTION_DAYS,
            storage::tenant::MAX_WORKFLOW_RETENTION_DAYS,
            req.retention_days
        ))
    })?;
    storage::tenant::validate_workflow_retention_days(days)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    // 書込と監査（`tenant.workflow_retention.set`）は storage 側で同じ TX に入れる（#460）。
    let previous = state
        .tenants
        .set_workflow_retention_days(&tenant_id, days, &actor.0)
        .await?
        .ok_or(ApiError::NotFound)?;
    tracing::info!(
        %tenant_id,
        retention_days = days,
        previous,
        "ワークフロー実行履歴の保持期間を更新しました"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// テナントの監査ログ保持期間の設定リクエスト（#831）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct TenantAuditRetentionRequest {
    /// 保持日数（90〜3650・既定 365）。この日数を過ぎた監査ログを日次で消す。
    ///
    /// i64 で受けて範囲はハンドラで見る（workflow-retention と同じ理由: 桁溢れも 400 にする）。
    #[schema(minimum = 90, maximum = 3650)]
    pub retention_days: i64,
}

/// テナントの監査ログの保持期間を設定する（#831）。
///
/// 期限を過ぎた行は日次で消す。実データを変える操作の行（ハッシュチェーン）は先頭から消し、
/// 消した最後の行を境目として残す（チェーンの検証はそこから始まる）。テナント撤去の記録は消さない。
/// **短くする方向は次回の日次処理で効く**（消した行は戻らない）。変更は監査に残す。
#[utoipa::path(
    put,
    path = "/admin/tenants/{tenant_id}/audit-retention",
    params(("tenant_id" = String, Path, description = "テナント識別子")),
    request_body = TenantAuditRetentionRequest,
    responses(
        (status = 204, description = "保持期間を更新した"),
        (status = 400, description = "tenant_id または retention_days が不正（範囲外・桁溢れを含む）"),
        (status = 422, description = "リクエスト本文が JSON として不正"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 404, description = "active なテナントが存在しない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn set_tenant_audit_retention(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Path(tenant_id): Path<String>,
    Json(req): Json<TenantAuditRetentionRequest>,
) -> Result<StatusCode, ApiError> {
    use storage::audit_retention::{MAX_RETENTION_DAYS, MIN_RETENTION_DAYS};
    validate_tenant_id(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    let days = i32::try_from(req.retention_days).map_err(|_| {
        ApiError::BadRequest(format!(
            "監査ログの保持日数は {MIN_RETENTION_DAYS}〜{MAX_RETENTION_DAYS} 日で指定してください（指定値: {}）",
            req.retention_days
        ))
    })?;
    storage::audit_retention::validate_retention_days(days)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let previous = state
        .audit
        .retention()
        .set_retention_days(&tenant_id, days, &actor.0, serde_json::json!({}))
        .await?
        .ok_or(ApiError::NotFound)?;
    tracing::info!(%tenant_id, retention_days = days, previous, "監査ログの保持期間を更新しました");
    Ok(StatusCode::NO_CONTENT)
}

/// テナントのゴミ箱の保持期間の設定リクエスト（GAP-108c・D-202）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct TenantTrashRetentionRequest {
    /// 保持日数（1〜3650）。ゴミ箱に入れてからこの日数を過ぎたものを自動で完全に削除する（元に戻せない）。
    /// `null` で自動の完全削除を止める（既定）。**省略は 400**（書き忘れで止めないように、`null` を明示する）。
    ///
    /// i64 で受けて範囲はハンドラで見る（audit-retention と同じ理由: 桁溢れも 400 にする）。
    #[serde(default, deserialize_with = "crate::routes::org_admin_ai::nullable")]
    #[schema(value_type = Option<i64>, required = true, minimum = 1, maximum = 3650)]
    #[allow(clippy::option_option)] // 省略（400）と null（止める）を区別する。
    pub days: Option<Option<i64>>,
}

/// リクエストの日数を読む（省略・範囲外・桁溢れは 400、`null` は `None`）。
fn trash_retention_days(req: &TenantTrashRetentionRequest) -> Result<Option<i32>, ApiError> {
    use storage::trash_retention::{MAX_TRASH_RETENTION_DAYS, MIN_TRASH_RETENTION_DAYS};
    let Some(days) = req.days else {
        return Err(ApiError::BadRequest(
            "days を指定してください（自動の完全削除を止めるときは null）".into(),
        ));
    };
    let Some(days) = days else {
        return Ok(None);
    };
    let days = i32::try_from(days).map_err(|_| {
        ApiError::BadRequest(format!(
            "ゴミ箱の保持日数は {MIN_TRASH_RETENTION_DAYS}〜{MAX_TRASH_RETENTION_DAYS} 日で指定してください（指定値: {days}）"
        ))
    })?;
    storage::trash_retention::validate_trash_retention_days(days)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Some(days))
}

/// テナントのゴミ箱の保持期間を設定する（GAP-108c・D-202）。
///
/// **既定は無効**（`null`・自動では消さない）。日数を入れると、ゴミ箱に入れてからその日数を過ぎたものを、
/// 中断アップロードの回収と同じ周（`storage.upload_gc`・既定 1 時間ごと）にシステムが完全に削除する
/// （元に戻せない・`storage.trash_retention.purge` として監査に残る）。**日数を入れたときと短くしたときは、
/// その時点から日数を数え直す**（古いゴミ箱が一斉に消えない猶予）。長くしたとき・`null` に戻したときは数え直さない。
/// 変更は `tenant.trash_retention.set` として監査に残す。
#[utoipa::path(
    put,
    path = "/admin/tenants/{tenant_id}/trash-retention",
    params(("tenant_id" = String, Path, description = "テナント識別子")),
    request_body = TenantTrashRetentionRequest,
    responses(
        (status = 204, description = "保持期間を更新した"),
        (status = 400, description = "tenant_id または days が不正（省略・範囲外・桁溢れを含む）"),
        (status = 422, description = "リクエスト本文が JSON として不正"),
        (status = 401, description = "provisioner トークンが無効"),
        (status = 404, description = "active なテナントが存在しない"),
    ),
    security(("provisioner_token" = [])),
)]
pub async fn set_tenant_trash_retention(
    State(state): State<AppState>,
    Extension(actor): Extension<ProvisionerIdentity>,
    Path(tenant_id): Path<String>,
    Json(req): Json<TenantTrashRetentionRequest>,
) -> Result<StatusCode, ApiError> {
    validate_tenant_id(&tenant_id)
        .map_err(|_| ApiError::BadRequest("tenant_id に使用できない文字が含まれています".into()))?;
    let days = trash_retention_days(&req)?;
    let change = state
        .storage
        .trash_retention()
        .set_retention_days(&tenant_id, days, &actor.0, serde_json::json!({}))
        .await?
        .ok_or(ApiError::NotFound)?;
    tracing::info!(
        %tenant_id,
        retention_days = ?change.days,
        previous = ?change.previous,
        grace_reset = change.grace_reset,
        "ゴミ箱の保持期間を更新しました"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// データ面の purge（FGA タプル → オブジェクト → DB 行）。
///
/// 構造化データ（pivot 索引・FGA タプル・Task 9.2）→ storage（FGA タプル・オブジェクト・
/// **tenant_id を持つ全 DB 行**）→ RAG（Qdrant/Tantivy）の順に撤去する（#420）。
/// 前後の理由は本体のコメント参照（列挙が必要なものは前、索引の再生成入力を断つものは後）。
async fn purge_tenant_data(
    state: &AppState,
    guard: &storage::blob_storage::TenantPurgeGuard,
    org: &str,
    actor: &str,
) -> Result<(), ApiError> {
    let tenant_id = guard.tenant().as_str();
    // ⚠️ 順序が重要（Codex P1・#420）: **サブシステムの purge を先に**回す。
    // `storage.purge_tenant` は tenant_id を持つ全テーブルを一掃するようになったため、これを先に
    // 走らせると `data.purge_tenant` が `data_table` を列挙できず、**data_table の FGA タプルと
    // 物理インデックスが撤去されないまま残る**（行だけ消えて副産物が孤児化する）。
    // 各サブシステムが自分の副産物（FGA タプル・物理索引・ベクタ/全文索引）を回収してから、
    // storage の汎用掃き出しを最後に走らせて「DB 行が 1 行も残らない」ことを保証する。
    // ① 構造化データを**先に**（Codex P1・#420）: storage の汎用掃き出しが data_table を消すと、
    //    DataStore が列挙できず FGA タプルと物理インデックスが孤児化する。
    let data_tables = state
        .data
        .purge_tenant(tenant_id)
        .await
        .map_err(|e| ApiError::Internal(format!("data purge: {e}")))?;
    if data_tables > 0 {
        tracing::info!(%tenant_id, data_tables, "tenant purge: 構造化データを撤去");
    }
    // ② storage: FGA タプル・オブジェクト・tenant_id を持つ全 DB 行（outbox / ジョブ含む）。
    state
        .storage
        .purge_tenant_with_guard(guard, org, actor)
        .await?;
    // ③ RAG を**最後に**（Codex P1・#420）: RAG を先に消すと、まだ残っている
    //    `storage_event_outbox` のイベントや claim 済みジョブがその後に処理され、Qdrant/Tantivy の
    //    索引が**再作成**される。storage が outbox とジョブ行を消した後に走らせれば、索引を
    //    再生成する入力が残らない。rag_chunk 行は既に消えているが purge は冪等で、
    //    ベクタ/全文索引は tenant_id 指定で消すため行の有無に依存しない。
    state
        .rag_admin
        .purge_tenant(tenant_id)
        .await
        .map_err(|e| ApiError::Internal(format!("rag purge: {e}")))?;
    Ok(())
}

/// テナント作成は `auth.tenancy=multi` でのみ許す（#808）。
///
/// single（オンプレ/cell）は `resolve_tenant_id` が全ログインを固定の `auth.tenant_id` へ
/// 解決するため、作ったテナントへは誰も入れない。SaaS で `tenancy=multi` を設定し忘れた
/// まま運用を始めると「テナント A・B を作ったのに全員が `default` に融合する」状態になるので、
/// 作成の入口で明示エラー（409）にして誤設定を表に出す。
fn reject_unless_multi_tenant(auth: &AuthConfig) -> Result<(), ApiError> {
    if auth.tenancy == Tenancy::Multi {
        return Ok(());
    }
    tracing::warn!(
        "admin API: auth.tenancy=single のためテナントの作成・削除を拒否（SaaS なら auth.tenancy=multi を設定）"
    );
    Err(ApiError::ConflictJson(serde_json::json!({
        "code": "tenancy_single",
        "message": "auth.tenancy=single ではテナントを作成・削除できません（SaaS は auth.tenancy=multi を設定してください）",
    })))
}

/// 一時パスワードを生成する（24 文字英数）。初回ログインで変更必須（UPDATE_PASSWORD）。
fn generate_temp_password() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(24)
        .map(char::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(tenancy: Tenancy) -> AuthConfig {
        serde_json::from_value(serde_json::json!({
            "issuer": "http://localhost/realms/shiki",
            "audience": "shiki-api",
            "jwks_ttl_secs": 300,
            "client_id": "shiki-web",
            "redirect_uri": "http://localhost:3000/auth/callback",
            "post_logout_redirect_uri": "http://localhost:3000/",
            "scopes": "openid profile",
            "tenancy": tenancy,
            "tenant_id": "default",
            "provisioner_client_id": "shiki-provisioner",
            "provisioner_client_secret": "secret",
        }))
        .expect("auth config")
    }

    fn trash_req(body: serde_json::Value) -> TenantTrashRetentionRequest {
        serde_json::from_value(body).expect("JSON として読める")
    }

    #[test]
    fn trash_retention_days_accepts_null_and_range() {
        // null は「自動では消さない」（既定に戻す）。
        assert_eq!(
            trash_retention_days(&trash_req(serde_json::json!({ "days": null }))).ok(),
            Some(None)
        );
        for d in [1_i32, 30, 3650] {
            assert_eq!(
                trash_retention_days(&trash_req(serde_json::json!({ "days": d }))).ok(),
                Some(Some(d))
            );
        }
    }

    #[test]
    fn trash_retention_days_rejects_missing_and_out_of_range() {
        // 省略は止めたのか書き忘れたのか分からないので 400（null を明示させる）。
        assert!(matches!(
            trash_retention_days(&trash_req(serde_json::json!({}))),
            Err(ApiError::BadRequest(_))
        ));
        for d in [0_i64, -1, 3651, i64::from(i32::MAX) + 1, i64::MIN] {
            assert!(
                matches!(
                    trash_retention_days(&trash_req(serde_json::json!({ "days": d }))),
                    Err(ApiError::BadRequest(_))
                ),
                "{d} は 400"
            );
        }
    }

    #[test]
    fn tenant_creation_requires_multi_tenancy() {
        assert!(reject_unless_multi_tenant(&auth(Tenancy::Multi)).is_ok());
        // single は provisioner が揃っていても作成を拒否する（固定テナントへの融合を防ぐ）。
        assert!(matches!(
            reject_unless_multi_tenant(&auth(Tenancy::Single)),
            Err(ApiError::ConflictJson(_))
        ));
    }
}
