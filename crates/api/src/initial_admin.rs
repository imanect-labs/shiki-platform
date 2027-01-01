//! 1 社専有（`auth.tenancy=single`）の組織に、最初の管理者を用意する（Phase 8.8）。
//!
//! multi では `POST /admin/tenants` がテナントと一緒に作るが、single では断る（作ったテナントに誰も入れない・#808）。
//! single の組織は設定の `auth.tenant_id` に 1 つだけあるので、その組織の管理者だけを作る。運用者が
//! `shiki-admin initial-admin` から呼ぶ（HTTP の口は作らない）。
//!
//! テナント台帳（`tenant` 表）の行は作らない。行の有無で保持期間の設定などの挙動が変わるため。

use anyhow::{bail, Context};
use authz::{AuthContext, AuthzClient, GroupLayout, Principal, Relation};
use rand::{distributions::Alphanumeric, Rng};
use serde_json::json;
use sqlx::PgPool;
use storage::{
    audit::{record_on, AuditAction, AuditEntry, Chain, Decision},
    DirectoryStore,
};

use crate::{
    config::{AuthConfig, Tenancy},
    extract::auth_context::DEFAULT_ORG,
    keycloak_admin::KeycloakAdmin,
};

/// 付ける関係。`POST /admin/tenants` の初期管理者と同じ（`StorageService::provision_tenant_admin`）。
/// admin は閲覧にも監査の閲覧にも連鎖しないので、3 つとも要る（PIT-65・#634）。
const RELATIONS: [Relation; 3] = [Relation::Member, Relation::Admin, Relation::AuditViewer];

/// 作る管理者。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialAdmin {
    pub email: String,
    /// 省略時は email をログイン名にする。
    pub username: Option<String>,
    /// 省略時は、所属グループの無い利用者がログインで入る組織（`default`）。
    pub org: Option<String>,
}

/// 実行者の申告値と、その出所（認証された値ではないので、監査の主体にはしない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedActor {
    pub claimed: String,
    pub source: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Ensured {
    pub tenant_id: String,
    pub org: String,
    pub user_id: String,
    pub username: String,
    /// 初回のログインで変える一時パスワード。まだ自分のパスワードを決めていない人にだけ発行する。
    pub temp_password: Option<String>,
    /// 今回、新しく付けた関係。すべて付いていれば空。
    pub granted: Vec<&'static str>,
}

/// 最初の管理者を用意する（冪等）。
///
/// 途中で失敗しても、同じ引数で再実行すれば揃う。監査に記録できなければ、今回付けた関係を外してから失敗する。
pub async fn ensure(
    db: &PgPool,
    fga: &dyn AuthzClient,
    http: &reqwest::Client,
    auth: &AuthConfig,
    admin: &InitialAdmin,
    actor: &ClaimedActor,
) -> anyhow::Result<Ensured> {
    if auth.tenancy != Tenancy::Single {
        bail!("auth.tenancy=single のときだけ使えます（multi では POST /admin/tenants を使ってください）");
    }
    let tenant_id = auth
        .tenant_id
        .as_deref()
        .filter(|t| !t.is_empty())
        .context("auth.tenant_id が未設定です")?;
    let email = admin.email.trim();
    if !email.contains('@') {
        bail!("メールアドレスの形ではありません");
    }
    let username = admin.username.as_deref().unwrap_or(email).trim();
    if username.is_empty() {
        bail!("ログイン名が空です");
    }
    let org = admin.org.as_deref().unwrap_or(DEFAULT_ORG);
    // 組織の名前は Keycloak のグループの 1 区切りと FGA の識別子になる（`POST /admin/tenants` と同じ決まり）。
    if org.trim().is_empty() {
        bail!("組織の名前が空です");
    }
    if let Err(violation) = authz::validate_tenant_id(org) {
        bail!("組織の名前に使えない文字があります: {violation}");
    }
    let ctx = cli_context(tenant_id, org)?;

    let keycloak = KeycloakAdmin::from_config(http, auth).context(
        "Keycloak の管理 API を使う設定がありません（auth.provisioner_client_id / _secret）",
    )?;

    // 1. Keycloak。組織のグループに入れて、ログインで決まる組織を、ここで権限を付ける組織と一致させる。
    //    すでにいる利用者は、何かを変える前に、グループに入れれば一致するかを確かめる。
    let existing = keycloak
        .find_user_by_username(username)
        .await
        .context("Keycloak の利用者を調べられません")?;
    if let Some(user) = &existing {
        if let Some(other) = user.tenant().filter(|t| *t != tenant_id) {
            bail!("この利用者の tenant 属性は '{other}' で、auth.tenant_id（'{tenant_id}'）と違います");
        }
        check_login_org(&keycloak, &user.id, tenant_id, org).await?;
    }
    let group_id = keycloak
        .ensure_org_group(tenant_id, org)
        .await
        .context("Keycloak に組織のグループを用意できません")?;
    if let Some(user) = &existing {
        keycloak
            .add_user_to_group(&user.id, &group_id)
            .await
            .context("利用者を組織のグループに入れられません")?;
        // single のテナントは設定で決まり、管理コンソールで作った利用者には属性が無いことがある。
        if user.tenant().is_none() {
            keycloak
                .update_user_tenant(&user.id, tenant_id)
                .await
                .context("利用者の tenant 属性を設定できません")?;
        }
    }
    let (user_id, temp_password) = keycloak
        .ensure_tenant_admin(tenant_id, org, username, email, &temp_password())
        .await
        .context("Keycloak に利用者を用意できません")?;

    // 2. 権限と監査。
    let granted = grant(db, fga, &ctx, org, &user_id, actor).await?;

    // 3. 利用者の一覧（共有の相手の検索など）。ログインでも載るので、権限より後でよい。
    DirectoryStore::new(db.clone())
        .ensure_user(&user_id, tenant_id, org, Some(email))
        .await
        .context("利用者の一覧に載せられません（同じコマンドをもう一度実行してください）")?;

    Ok(Ensured {
        tenant_id: tenant_id.to_string(),
        org: org.to_string(),
        user_id,
        username: username.to_string(),
        temp_password,
        granted,
    })
}

/// すでにいる利用者が、組織のグループに入れた後のログインで `org` に決まるかを確かめる。ほかの組織のグループが優先される
/// なら断る（権限だけ付けても、その人は別の組織で入り、使えない管理者の権限が残る）。
async fn check_login_org(
    keycloak: &KeycloakAdmin<'_>,
    user_id: &str,
    tenant_id: &str,
    org: &str,
) -> anyhow::Result<()> {
    let mut groups = keycloak
        .session()
        .await
        .context("Keycloak の管理 API に入れません")?
        .user_group_paths(user_id)
        .await
        .context("利用者の所属グループを読めません")?
        .unwrap_or_default();
    groups.push(authz::org_group::org_group_path(tenant_id, org));
    let login_org =
        authz::org_group::resolve_org(&groups, tenant_id, GroupLayout::TenantScopedOrLegacy);
    match login_org {
        Some(actual) if actual != org => bail!(
            "この利用者はログインすると組織 '{actual}' に入ります（Keycloak の所属グループで決まる）。\
             --org {actual} を指定するか、先にそのグループから外してください"
        ),
        _ => Ok(()),
    }
}

/// 監査の主体は「CLI 経由の管理操作」を表す固定値（`shiki-admin` のほかの操作と同じ）。
fn cli_context(tenant_id: &str, org: &str) -> anyhow::Result<AuthContext> {
    Ok(AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "cli".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant_id.to_string()),
        },
        org.to_string(),
        authz::TenantId::parse(tenant_id)
            .map_err(|e| anyhow::anyhow!("auth.tenant_id が不正です: {e}"))?,
    ))
}

/// 3 つの関係を付けて監査に残す。途中で失敗したら、**今回付けた分だけ**を外す（元からあった権限は消さない）。
async fn grant(
    db: &PgPool,
    fga: &dyn AuthzClient,
    ctx: &AuthContext,
    org: &str,
    user_id: &str,
    actor: &ClaimedActor,
) -> anyhow::Result<Vec<&'static str>> {
    let subject = ctx.ns().user(user_id);
    let organization = ctx.ns().organization(org);
    let mut granted = Vec::new();
    let result = async {
        for relation in RELATIONS {
            if fga
                .write_tuple(&subject, relation, &organization)
                .await
                .with_context(|| format!("{} を付けられません", relation.as_str()))?
            {
                granted.push(relation);
            }
        }
        let names: Vec<&str> = granted.iter().map(|r| r.as_str()).collect();
        let mut tx = db.begin().await?;
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::OrgInitialAdminGrant,
                object_type: "organization",
                object_id: org,
                decision: Decision::Allow,
                trace_id: None,
                metadata: json!({
                    "user": user_id,
                    "granted": names,
                    "actor_claimed": actor.claimed,
                    "actor_source": actor.source,
                }),
            },
            Chain::Yes,
        )
        .await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let Err(error) = result else {
        return Ok(granted.iter().map(|r| r.as_str()).collect());
    };
    let mut left = Vec::new();
    for relation in &granted {
        if fga
            .delete_tuple(&subject, *relation, &organization)
            .await
            .is_err()
        {
            left.push(relation.as_str());
        }
    }
    if left.is_empty() {
        // 応答の前に切れた書き込みは、付いたかどうか分からない。再実行すれば揃い、記録も残る。
        return Err(error.context(
            "権限か監査を書けなかったため、今回付けた権限を外しました（原因を直して、もう一度実行してください）",
        ));
    }
    Err(error.context(format!(
        "権限か監査を書けず、今回付けた権限（{}）も外せませんでした。手で確認してください",
        left.join("・")
    )))
}

/// 一時パスワード（24 文字の英数字）。初回のログインで変更させる。
pub(crate) fn temp_password() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(24)
        .map(char::from)
        .collect()
}

#[cfg(test)]
#[path = "initial_admin_tests.rs"]
mod tests;
