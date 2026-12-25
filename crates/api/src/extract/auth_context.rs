//! `AuthContext` extractor（docs/design.md §4.1, architecture-invariants）。
//!
//! 認証主体から org を解決して [`AuthContext`] を組み立てる。データアクセスを行う
//! ハンドラはこの extractor 経由でしか `AuthContext` を得られないため、
//! 「AuthContext を経由しないデータアクセス」を構造的に書きにくくする継ぎ目になる。

use authz::{AuthContext, GroupLayout, Principal, TenantResolveError};
use axum::{extract::FromRequestParts, http::request::Parts};

use crate::{
    config::{AuthConfig, Tenancy},
    error::ApiError,
};

impl<S> FromRequestParts<S> for AuthContextExt
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let principal = parts
            .extensions
            .get::<Principal>()
            .cloned()
            .ok_or(ApiError::Unauthorized)?;
        // tenant_id は state を持つ認証 middleware（`require_auth`）が解決して extension に
        // 載せる。extractor は state 非依存（`FromRequestParts<S>`）を保つためここでは読むだけ。
        let tenant_id = parts
            .extensions
            .get::<TenantId>()
            .map(|t| t.0.clone())
            .ok_or(ApiError::Unauthorized)?;
        // org も同じ middleware が tenant_id に紐づけて解決済み（`resolve_org` は tenancy 設定に
        // 依存するため state を持つ側で解く）。無ければ fail-closed。
        let org = parts
            .extensions
            .get::<OrgId>()
            .map(|o| o.0.clone())
            .ok_or(ApiError::Unauthorized)?;
        Ok(AuthContextExt(AuthContext::new(principal, org, tenant_id)))
    }
}

/// `AuthContext` を newtype で包んだ extractor。
pub struct AuthContextExt(pub AuthContext);

/// 解決済み `tenant_id` を request extension で運ぶ newtype。
///
/// 認証 middleware が [`resolve_tenant_id`] の結果を載せ、extractor が取り出す。
/// `tenant_id` を撒く継ぎ目を `AuthContext` 構築の一点に集約するための運搬器。
#[derive(Debug, Clone)]
pub(crate) struct TenantId(pub authz::TenantId);

/// 解決済み org を request extension で運ぶ newtype（[`resolve_org`] の結果）。
#[derive(Debug, Clone)]
pub(crate) struct OrgId(pub String);

/// group を持たない主体の org（所属グループから組織が決まらない人の既定の組織）。
pub(crate) const DEFAULT_ORG: &str = "default";

/// 認証主体から所属組織 ID を解決する（解決済み `tenant_id` に閉じる・#811）。
///
/// Keycloak group は `/tenants/<tenant>/<org>[/<dept>]` に置く。規則の本体は
/// [`authz::org_group::resolve_org`]（公開 API ゲートウェイと単一定義）で、ここは
/// テナンシーモード → [`GroupLayout`] の写しと、該当無しの既定 org（`default`）だけを持つ。
pub(crate) fn resolve_org(principal: &Principal, tenant_id: &str, auth: &AuthConfig) -> String {
    org_of_groups(&principal.groups, tenant_id, group_layout(auth))
}

/// 所属グループから組織を決める（[`resolve_org`] の本体。決まらなければ既定の組織）。トークンの無い経路
/// （Keycloak の管理 API で読んだ所属グループと照合する定期の照合・D-136）も同じ規則で決める。
pub(crate) fn org_of_groups(groups: &[String], tenant_id: &str, layout: GroupLayout) -> String {
    authz::org_group::resolve_org(groups, tenant_id, layout)
        .unwrap_or_else(|| DEFAULT_ORG.to_string())
}

/// テナンシーモードから group パスの解釈方式を決める。
///
/// - `multi`（SaaS）: 自テナント配下（`/tenants/<tenant>/...`）だけ。テナント無修飾の旧 group は
///   他テナントと共有され得るため org にも部署にもしない。
/// - `single`（オンプレ）: 自テナント配下を優先し、無ければ従来の直下 group（`/acme`）を使う。
pub(crate) fn group_layout(auth: &AuthConfig) -> GroupLayout {
    match auth.tenancy {
        Tenancy::Multi => GroupLayout::TenantScoped,
        Tenancy::Single => GroupLayout::TenantScopedOrLegacy,
    }
}

/// 認証主体と設定から `tenant_id` を解決する（取得元の継ぎ目を一点に集約）。
///
/// テナンシーモードで戦略を分岐する（human 決定: 案C 既定 ＋ 案A 継ぎ目,
/// docs/roadmap/phase-0.md Task 0.5）:
/// - `single`（案C・オンプレ/cell）: 設定 `auth.tenant_id` の固定値を使う。defaults で
///   `"default"` が効くため無設定でも後方互換（シングルテナント既定で無変更動作）。
///   固定値が空なら設定ミスとして拒否。
/// - `multi`（案A・SaaS）: claim `tenant` 由来の [`Principal::tenant_id`] を**必須**にする。
///   欠落・空白なら **fail-closed で拒否**（固定値へフォールバックして無関係なテナントへ
///   黙って融合させない）。
///
/// いずれのモードでも解決不能なら `tenant_id` 無しの `AuthContext` を構築させず拒否する。
/// 規則の本体は [`authz::TenantSource::resolve`]（公開 API ゲートウェイと単一定義・#808）で、
/// ここは設定からの写し（[`AuthConfig::tenant_source`]）と api 層のエラー（401）への写像のみ。
pub(crate) fn resolve_tenant_id(
    principal: &Principal,
    auth: &AuthConfig,
) -> Result<authz::TenantId, ApiError> {
    auth.tenant_source()
        .resolve(principal.tenant_id.as_deref())
        .map_err(|e| {
            match &e {
                TenantResolveError::MissingClaim => {
                    tracing::warn!("multi-tenant モードで claim `tenant` が欠落（fail-closed で拒否）");
                }
                TenantResolveError::EmptyFixed => {
                    tracing::error!("single-tenant モードで auth.tenant_id が空（設定ミス）");
                }
                TenantResolveError::Invalid(violation) => {
                    tracing::warn!(%violation, "tenant_id が識別子ポリシー違反（fail-closed で拒否）");
                }
            }
            ApiError::Unauthorized
        })
}

/// `tenant_id` に FGA 識別子の名前空間区切り・構造文字が混入していないことを検証する（SAAS.1）。
///
/// 文字ポリシーの正本は [`authz::validate_tenant_id`]（単一定義・#91 M-3）。ここでは
/// api 層のエラー型（fail-closed の 401）へ写すだけで、文字集合は再定義しない。
/// claim 由来の値は信頼せず常にここで検証する。
pub(crate) fn validate_tenant_id(tenant_id: &str) -> Result<(), ApiError> {
    if let Err(violation) = authz::validate_tenant_id(tenant_id) {
        tracing::warn!(%violation, "tenant_id が識別子ポリシー違反（fail-closed で拒否）");
        return Err(ApiError::Unauthorized);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Tenancy;

    fn principal_with_groups(groups: &[&str]) -> Principal {
        Principal {
            kind: authz::PrincipalKind::User,
            id: "u1".into(),
            email: None,
            groups: groups.iter().map(|s| s.to_string()).collect(),
            roles: vec![],
            tenant_id: None,
        }
    }

    fn auth_config(tenancy: Tenancy, tenant_id: Option<&str>) -> AuthConfig {
        AuthConfig {
            directory_ldap_allowed_hosts: vec![],
            issuer: "http://localhost/realms/shiki".into(),
            internal_base_url: None,
            jwks_uri: None,
            audience: "shiki-api".into(),
            jwks_ttl_secs: 300,
            client_id: "shiki-web".into(),
            client_secret: None,
            redirect_uri: "http://localhost:3000/auth/callback".into(),
            post_logout_redirect_uri: "http://localhost:3000/".into(),
            scopes: "openid profile".into(),
            tenancy,
            tenant_id: tenant_id.map(str::to_string),
            provisioner_client_id: None,
            provisioner_client_secret: None,
            admin_base_url: None,
        }
    }

    #[test]
    fn org_from_tenant_scoped_group_path() {
        let multi = auth_config(Tenancy::Multi, None);
        let p = principal_with_groups(&["/tenants/acme/acme/eng"]);
        assert_eq!(resolve_org(&p, "acme", &multi), "acme");
        // 他テナント配下・旧形式（無修飾）は multi では org にならず既定へ。
        assert_eq!(resolve_org(&p, "other", &multi), "default");
        let legacy = principal_with_groups(&["/acme/eng"]);
        assert_eq!(resolve_org(&legacy, "acme", &multi), "default");
        assert_eq!(
            resolve_org(&principal_with_groups(&[]), "acme", &multi),
            "default"
        );
    }

    #[test]
    fn single_tenant_keeps_legacy_group_path() {
        let single = auth_config(Tenancy::Single, Some("default"));
        assert_eq!(
            resolve_org(&principal_with_groups(&["/acme/eng"]), "default", &single),
            "acme"
        );
        assert_eq!(
            resolve_org(&principal_with_groups(&["acme"]), "default", &single),
            "acme"
        );
        // 自テナント配下があればそちらを優先する。
        let both = principal_with_groups(&["/legacy", "/tenants/default/acme"]);
        assert_eq!(resolve_org(&both, "default", &single), "acme");
        assert_eq!(group_layout(&single), GroupLayout::TenantScopedOrLegacy);
        assert_eq!(
            group_layout(&auth_config(Tenancy::Multi, None)),
            GroupLayout::TenantScoped
        );
    }

    #[tokio::test]
    async fn extractor_requires_resolved_org() {
        // middleware が org を載せていなければ fail-closed（principal から推測し直さない）。
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts
            .extensions
            .insert(principal_with_groups(&["/tenants/t/acme"]));
        parts
            .extensions
            .insert(TenantId(authz::TenantId::parse("t").unwrap()));
        assert!(matches!(
            AuthContextExt::from_request_parts(&mut parts, &()).await,
            Err(ApiError::Unauthorized)
        ));
        parts.extensions.insert(OrgId("acme".into()));
        let AuthContextExt(ctx) = AuthContextExt::from_request_parts(&mut parts, &())
            .await
            .unwrap();
        assert_eq!((ctx.org(), ctx.tenant_id()), ("acme", "t"));
    }

    #[test]
    fn single_tenant_uses_fixed_config() {
        // 案C: オンプレ/cell は設定の固定値を使う（claim は無視）。
        let mut principal = principal_with_groups(&[]);
        principal.tenant_id = Some("ignored-claim".into());
        let tenant = resolve_tenant_id(
            &principal,
            &auth_config(Tenancy::Single, Some("cell-onprem")),
        )
        .unwrap();
        assert_eq!(tenant, "cell-onprem");
    }

    #[test]
    fn single_tenant_empty_config_is_rejected() {
        // 固定値が空（設定ミス）なら拒否＝tenant_id 無しの AuthContext を作らせない。
        let principal = principal_with_groups(&[]);
        assert!(resolve_tenant_id(&principal, &auth_config(Tenancy::Single, None)).is_err());
        assert!(resolve_tenant_id(&principal, &auth_config(Tenancy::Single, Some("  "))).is_err());
    }

    #[test]
    fn multi_tenant_requires_claim() {
        // 案A: SaaS は claim 由来の tenant_id を使う（設定固定値は無視）。
        let mut principal = principal_with_groups(&[]);
        principal.tenant_id = Some("acme-saas".into());
        let tenant =
            resolve_tenant_id(&principal, &auth_config(Tenancy::Multi, Some("default"))).unwrap();
        assert_eq!(tenant, "acme-saas");
    }

    #[test]
    fn multi_tenant_missing_claim_fails_closed() {
        // SaaS で claim 欠落・空白なら fail-closed で拒否（固定値へ融合させない）。
        let principal = principal_with_groups(&[]);
        assert!(
            resolve_tenant_id(&principal, &auth_config(Tenancy::Multi, Some("default"))).is_err()
        );
        let mut blank = principal_with_groups(&[]);
        blank.tenant_id = Some("   ".into());
        assert!(resolve_tenant_id(&blank, &auth_config(Tenancy::Multi, Some("default"))).is_err());
    }

    #[test]
    fn multi_tenant_rejects_forbidden_chars() {
        // FGA 名前空間の区切り/構造文字を含む tenant_id は fail-closed（SAAS.1・越境防御）。
        for bad in ["ac|me", "ac:me", "ac#me", "ac@me", "ac me", "ac\tme"] {
            let mut principal = principal_with_groups(&[]);
            principal.tenant_id = Some(bad.into());
            assert!(
                resolve_tenant_id(&principal, &auth_config(Tenancy::Multi, None)).is_err(),
                "tenant_id {bad:?} は拒否されること"
            );
        }
    }

    #[test]
    fn valid_tenant_id_with_hyphen_ok_slash_rejected() {
        // ハイフン等は許可。`/` はオブジェクトキー prefix 境界を壊すため拒否。
        let mut principal = principal_with_groups(&[]);
        principal.tenant_id = Some("a-corp-eu".into());
        let tenant = resolve_tenant_id(&principal, &auth_config(Tenancy::Multi, None)).unwrap();
        assert_eq!(tenant, "a-corp-eu");
        principal.tenant_id = Some("a-corp/eu".into());
        assert!(resolve_tenant_id(&principal, &auth_config(Tenancy::Multi, None)).is_err());
    }

    #[test]
    fn validate_tenant_id_direct() {
        assert!(validate_tenant_id("acme").is_ok());
        assert!(validate_tenant_id("a-corp_1.eu").is_ok());
        assert!(validate_tenant_id("a/b").is_err());
        assert!(validate_tenant_id("ac|me").is_err());
        assert!(validate_tenant_id("ac me").is_err());
    }
}
