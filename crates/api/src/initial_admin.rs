//! 1 社専有（`auth.tenancy=single`）の組織に、最初の管理者を用意する（Phase 8.8）。
//!
//! multi では `POST /admin/tenants` がテナントと一緒に作るが、single では断る（作ったテナントに誰も入れない・#808）。
//! single の組織は設定の `auth.tenant_id` に 1 つだけあるので、その組織の管理者だけを作る。運用者が
//! `shiki-admin initial-admin` から呼ぶ（HTTP の口は作らない）。
//!
//! Keycloak・OpenFGA・Postgres にまたがるので、1 つのトランザクションにはできない。そこで次の順にし、途中で止まっても
//! 「記録の無い権限」を残さず、同じ引数の再実行で完了できるようにする。
//! 1. 組織ごとのロックを取る（同時に実行しても 1 つずつ進む）。
//! 2. 何も変えずに確かめ、これからすることを監査に残す（`phase=requested`）。残せなければ何も変えない。
//! 3. Keycloak と OpenFGA を変える。どれも冪等で、失敗しても戻さない（戻すと、並行や再実行の結果まで消しうる）。
//! 4. 完了を監査に残す（`phase=completed`）。前の実行が 2 で止まっていれば、その続きであることも残す（`resumes`）。
//!
//! テナント台帳（`tenant` 表）の行は作らない。行の有無で保持期間の設定などの挙動が変わるため。

use anyhow::{bail, Context};
use authz::{
    org_group::{org_group_path, resolve_org, tenant_relative_groups},
    AuthContext, AuthzClient, GroupLayout, Principal, Relation,
};
use rand::{distributions::Alphanumeric, Rng};
use serde_json::{json, Value};
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use storage::{
    audit::{record_on, AuditAction, AuditEntry, Chain, Decision},
    DirectoryStore,
};

use crate::{
    config::{AuthConfig, Tenancy},
    extract::auth_context::DEFAULT_ORG,
    keycloak_admin::{KcUser, KeycloakAdmin},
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
    /// 初回のログインで変える一時パスワード。このコマンドが作り、まだ本人が決めていない人にだけ発行する。
    pub temp_password: Option<String>,
    /// 今回、新しく付けた関係。すべて付いていれば空。
    pub granted: Vec<&'static str>,
}

/// 最初の管理者を用意する（冪等）。
///
/// 途中で失敗しても、同じ引数で再実行すれば揃う（モジュールの説明を参照）。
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

    // プールに返すとロックが残るので、切り離した接続で持つ。関数を抜けると接続が閉じ、ロックも外れる。
    let mut conn = db
        .acquire()
        .await
        .context("Postgres へ接続できません")?
        .detach();
    sqlx::query(
        "SELECT pg_advisory_lock(hashtextextended('initial_admin:' || $1 || ':' || $2, 0))",
    )
    .bind(tenant_id)
    .bind(org)
    .execute(&mut conn)
    .await
    .context("ほかの実行の終わりを待てません")?;

    let existing = keycloak
        .find_user_by_username(username)
        .await
        .context("Keycloak の利用者を調べられません")?;
    if let Some(user) = &existing {
        check_existing(&keycloak, user, tenant_id, org, email).await?;
    }

    let mut audit = Trail {
        conn: &mut conn,
        ctx: &ctx,
        org,
        username,
        actor,
        operation: Uuid::new_v4(),
    };
    let resumes = audit.unfinished().await?;
    audit
        .record(
            "requested",
            json!({ "user": existing.as_ref().map(|u| &u.id), "relations": relation_names() }),
        )
        .await
        .context("監査に記録できないため、何も変えていません")?;

    let (user_id, temp_password) =
        prepare_user(&keycloak, existing, &mut audit, tenant_id, email).await?;

    let subject = ctx.ns().user(&user_id);
    let organization = ctx.ns().organization(org);
    let mut granted = Vec::new();
    for relation in RELATIONS {
        let added = fga
            .write_tuple(&subject, relation, &organization)
            .await
            .with_context(|| format!("{} を付けられません（{RERUN}）", relation.as_str()))?;
        if added {
            granted.push(relation.as_str());
        }
    }
    audit
        .record(
            "completed",
            json!({
                "user": user_id,
                // 完了した時点で付いている関係と、そのうちこの実行で付けたもの。
                "relations": relation_names(),
                "granted": granted,
                "resumes": resumes,
            }),
        )
        .await
        .with_context(|| format!("完了を監査に記録できません（{RERUN}）"))?;

    // 利用者の一覧（共有の相手の検索など）。ログインでも載るので、権限より後でよい。
    DirectoryStore::new(db.clone())
        .ensure_user(&user_id, tenant_id, org, Some(email))
        .await
        .with_context(|| format!("利用者の一覧に載せられません（{RERUN}）"))?;
    // 閉じ損ねても接続は捨てるので、ロックは残らない。
    let _ = conn.close().await;

    Ok(Ensured {
        tenant_id: tenant_id.to_string(),
        org: org.to_string(),
        user_id,
        username: username.to_string(),
        temp_password,
        granted,
    })
}

const RERUN: &str = "原因を直して、同じコマンドをもう一度実行すると続きから揃います";

fn relation_names() -> [&'static str; 3] {
    RELATIONS.map(Relation::as_str)
}

/// すでにいる利用者を管理者にしてよいかを、何も変えずに確かめる。
///
/// 組織のグループに入れると、次のログインで決まる組織と部署が変わることがある（テナント修飾のグループが 1 つでもあると、
/// 従来の直下のグループは読まれない・`authz::org_group`）。今のアクセスが変わる人は断り、先にグループを直してもらう。
async fn check_existing(
    keycloak: &KeycloakAdmin<'_>,
    user: &KcUser,
    tenant_id: &str,
    org: &str,
    email: &str,
) -> anyhow::Result<()> {
    if let Some(other) = user.tenant().filter(|t| *t != tenant_id) {
        bail!("この利用者の tenant 属性は '{other}' で、auth.tenant_id（'{tenant_id}'）と違います");
    }
    let same_email = user
        .email
        .as_deref()
        .is_some_and(|e| e.trim().eq_ignore_ascii_case(email));
    if !same_email {
        bail!("ログイン名 '{}' の利用者は、メールアドレスが --email と違います（人違いを防ぐため、何も変えていません）", user.username);
    }
    let before = keycloak
        .session()
        .await
        .context("Keycloak の管理 API に入れません")?
        .user_group_paths(&user.id)
        .await
        .context("利用者の所属グループを読めません")?
        .unwrap_or_default();
    let mut after = before.clone();
    after.push(org_group_path(tenant_id, org));

    let layout = GroupLayout::TenantScopedOrLegacy;
    let login_org =
        |groups: &[String]| resolve_org(groups, tenant_id, layout).unwrap_or(DEFAULT_ORG.into());
    let current = login_org(&before);
    if current != org || login_org(&after) != org {
        bail!(
            "この利用者は今、組織 '{current}' に入ります。組織 '{org}' の管理者にすると入る組織が変わるため、何も変えていません。\
             --org {current} を指定するか、先に Keycloak の所属グループを直してください"
        );
    }
    let kept = tenant_relative_groups(&after, tenant_id, layout);
    if let Some(lost) = tenant_relative_groups(&before, tenant_id, layout)
        .iter()
        .find(|g| !kept.contains(g))
    {
        bail!(
            "この利用者は従来の形のグループ '/{lost}' に入っていて、このまま進めると部署のアクセスが外れるため、何も変えていません。\
             先に shiki-admin migrate-org-groups でグループを移してください"
        );
    }
    Ok(())
}

/// Keycloak の利用者を、組織のグループに入った状態にする。返すのは利用者の id と、発行したときだけ一時パスワード。
///
/// **すでにいた人の資格情報には触れない。** 一時パスワードを発行し直すのは、このコマンドが作ったと監査に残っていて、本人が
/// まだ自分のパスワードを決めていない人だけ（初回の表示を受け取れなかったときの回復）。
async fn prepare_user(
    keycloak: &KeycloakAdmin<'_>,
    existing: Option<KcUser>,
    audit: &mut Trail<'_>,
    tenant_id: &str,
    email: &str,
) -> anyhow::Result<(String, Option<String>)> {
    let group_id = keycloak
        .ensure_org_group(tenant_id, audit.org)
        .await
        .with_context(|| format!("Keycloak に組織のグループを用意できません（{RERUN}）"))?;
    let password = temp_password();
    let Some(user) = existing else {
        let (user_id, issued) = keycloak
            .ensure_tenant_admin(tenant_id, audit.org, audit.username, email, &password)
            .await
            .with_context(|| format!("Keycloak に利用者を作れません（{RERUN}）"))?;
        audit
            .record("user_created", json!({ "user": user_id }))
            .await
            .context("利用者を作りましたが、監査に記録できません。Keycloak でその利用者を消してから、もう一度実行してください")?;
        return Ok((user_id, issued));
    };

    keycloak
        .add_user_to_group(&user.id, &group_id)
        .await
        .with_context(|| format!("利用者を組織のグループに入れられません（{RERUN}）"))?;
    // single のテナントは設定で決まり、管理コンソールで作った利用者には属性が無いことがある。
    if user.tenant().is_none() {
        keycloak
            .update_user_tenant(&user.id, tenant_id)
            .await
            .with_context(|| format!("利用者の tenant 属性を設定できません（{RERUN}）"))?;
    }
    let waiting_first_login = user.required_actions.iter().any(|a| a == "UPDATE_PASSWORD");
    if waiting_first_login && audit.created_here(&user.id).await? {
        keycloak
            .reset_temp_password(&user.id, &password)
            .await
            .with_context(|| format!("一時パスワードを発行し直せません（{RERUN}）"))?;
        return Ok((user.id, Some(password)));
    }
    Ok((user.id, None))
}

/// 1 回の実行の監査。行は `operation` でつながる。
struct Trail<'a> {
    conn: &'a mut PgConnection,
    ctx: &'a AuthContext,
    org: &'a str,
    username: &'a str,
    actor: &'a ClaimedActor,
    operation: Uuid,
}

impl Trail<'_> {
    async fn record(&mut self, phase: &str, detail: Value) -> anyhow::Result<()> {
        let mut metadata = json!({
            "phase": phase,
            "operation": self.operation,
            "username": self.username,
            "actor_claimed": self.actor.claimed,
            "actor_source": self.actor.source,
        });
        if let (Some(all), Value::Object(detail)) = (metadata.as_object_mut(), detail) {
            all.extend(detail);
        }
        let mut tx = self.conn.begin().await?;
        record_on(
            &mut tx,
            self.ctx,
            AuditEntry {
                action: AuditAction::OrgInitialAdminGrant,
                object_type: "organization",
                object_id: self.org,
                decision: Decision::Allow,
                trace_id: None,
                metadata,
            },
            Chain::Yes,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// この利用者の前の実行が、完了を残さずに止まっていれば、その `operation`。
    async fn unfinished(&mut self) -> anyhow::Result<Option<String>> {
        let last: Option<(String, String)> = sqlx::query_as(
            "SELECT metadata->>'phase', metadata->>'operation' FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND action = $3 AND metadata->>'username' = $4 \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.org)
        .bind(AuditAction::OrgInitialAdminGrant.as_str())
        .bind(self.username)
        .fetch_optional(&mut *self.conn)
        .await
        .context("前の実行の記録を読めません")?;
        Ok(last
            .filter(|(phase, _)| phase != "completed")
            .map(|(_, operation)| operation))
    }

    /// この利用者を、このコマンドが作ったか。
    async fn created_here(&mut self, user_id: &str) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND action = $3 \
               AND metadata->>'phase' = 'user_created' AND metadata->>'user' = $4)",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.org)
        .bind(AuditAction::OrgInitialAdminGrant.as_str())
        .bind(user_id)
        .fetch_one(&mut *self.conn)
        .await
        .context("利用者を作った記録を読めません")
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
