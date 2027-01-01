//! アプリの管理の操作ごとの権限の表（実 Postgres・OpenFGA）。
//!
//! 新しい操作は [`BY_ROLE`] に行を足す。期待値の根拠は `docs/auth/rebac-authorization-guide.md` §8.3（artifact は
//! `owner ⊇ editor ⊇ viewer`。アプリの実体は artifact）。アプリを管理する操作は owner だけ。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use app_platform::{
    AppPlatformError, AppUsageStore, FunctionFailure, FunctionFailureStore, FunctionTrigger,
    InstallRequest, InstallService, MiniAppCodeStore, MiniAppManifest, Registry, TrustTier,
};
use artifact::ArtifactStore;
use async_trait::async_trait;
use authz::{AuthContext, AuthzClient, Relation};
use data::{DataStore, RefResolver};
use permission_matrix::{
    check, connect, ctx, member, new_tenant, read, rows, tuples, unique, with_cleanup, write, Case,
    Op, Outcome, Standing,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

#[path = "../../storage/tests/permission_matrix/mod.rs"]
mod permission_matrix;

use Outcome::{Forbidden as DENY, Hidden as HIDE, Pass as PASS};

const ROLES: [Standing; 4] = [
    member("持ち主", Some(Relation::Owner)),
    member("編集者", Some(Relation::Editor)),
    member("閲覧者", Some(Relation::Viewer)),
    member("無関係な人", None),
];

#[rustfmt::skip]
static BY_ROLE: &[Op<Apps, 4>] = &[
    //                       持ち主 編集者 閲覧者 無関係
    write("導入",             [PASS, DENY, DENY, DENY], |a| Box::pin(async { outcome(a.env.installs.install(&a.actor, request(&a.new_name), None).await) })),
    write("取り外し",         [PASS, DENY, DENY, DENY], |a| Box::pin(async { outcome(a.env.installs.uninstall(&a.actor, a.installed, None).await) })),
    read ("利用量",           [PASS, DENY, DENY, DENY], |a| Box::pin(async { outcome(a.env.usage.app_usage(&a.actor, a.installed).await) })),
    read ("失敗の一覧",       [PASS, HIDE, HIDE, HIDE], |a| Box::pin(async { a.failures().await })),
];

#[tokio::test]
async fn managing_an_app_follows_the_role_on_it() {
    with_cleanup(|cleanup| async move {
        let Some((pool, authz)) = connect(&cleanup).await else {
            return;
        };
        let code = Arc::new(MiniAppCodeStore::new(
            Arc::new(ArtifactStore::new(pool.clone(), Arc::clone(&authz))),
            Registry::new(pool.clone()),
        ));
        let data = DataStore::new(pool.clone(), Arc::clone(&authz), Arc::new(NoRefs));
        let env = Arc::new(Env {
            installs: InstallService::new(
                pool.clone(),
                Registry::new(pool.clone()),
                Arc::clone(&code),
                Arc::new(data),
                Arc::clone(&authz),
                None,
                vec![],
            ),
            usage: AppUsageStore::new(pool.clone(), Arc::clone(&authz)),
            tenant: new_tenant(&cleanup, &pool),
            code,
            pool,
            authz,
        });
        check(env, ROLES, BY_ROLE).await;
    })
    .await;
}

fn outcome<T>(result: Result<T, AppPlatformError>) -> Outcome {
    match result {
        Ok(_) => PASS,
        Err(AppPlatformError::Forbidden) => DENY,
        Err(AppPlatformError::NotFound) => HIDE,
        Err(e) => Outcome::Failed(format!("{e:?}")),
    }
}

fn request(name: &str) -> InstallRequest {
    InstallRequest {
        name: name.into(),
        version: "1.0.0".into(),
        granted_scopes: vec!["data.read".into()],
        viewer_roles: vec![],
        editor_roles: vec![],
        submitter_roles: vec![],
    }
}

/// レコードの参照は使わない。
struct NoRefs;

#[async_trait]
impl RefResolver for NoRefs {
    async fn user_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    async fn role_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    async fn file_readable(&self, _: &AuthContext, _: Uuid) -> Result<bool, String> {
        Ok(false)
    }
}

struct Env {
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    code: Arc<MiniAppCodeStore>,
    installs: InstallService,
    usage: AppUsageStore,
    tenant: String,
}

/// `host` が公開した 2 つのアプリ。`installed` は導入済みで、自動実行の失敗が 1 件ある。`actor` が操作を呼ぶ。
struct Apps {
    env: Arc<Env>,
    actor: AuthContext,
    new: Uuid,
    new_name: String,
    installed: Uuid,
}

impl Apps {
    async fn failures(&self) -> Outcome {
        let found = self
            .env
            .installs
            .function_failures(&self.actor, &[self.installed])
            .await;
        match found {
            Ok(by_app) if by_app.is_empty() => HIDE,
            other => outcome(other),
        }
    }
}

impl Case for Apps {
    type Env = Env;

    async fn build(env: Arc<Env>, standing: Standing) -> Self {
        let org = unique("o");
        let host = ctx(&env.tenant, &org, "host");
        let actor = ctx(&env.tenant, &org, "actor");
        let publish = async |name: &str| {
            let manifest = MiniAppManifest {
                name: name.into(),
                version: "1.0.0".into(),
                description: "権限の表".into(),
                requested_scopes: vec!["data.read".into()],
                tools: vec![],
                tables: vec![],
                workflows: vec![],
                budget: app_platform::Budget::default(),
                frontend: None,
                server: None,
                trust_tier: TrustTier::InHouse,
            };
            let id = env.code.create(&host, &manifest, None).await.expect("作成");
            env.code
                .publish(&host, id, None, None, None)
                .await
                .expect("公開");
            id
        };
        let (new_name, installed_name) = (unique("new"), unique("installed"));
        let new = publish(&new_name).await;
        let installed = publish(&installed_name).await;
        env.installs
            .install(&host, request(&installed_name), None)
            .await
            .expect("導入");
        let failure = FunctionFailure {
            code: "script_error".into(),
            message: "金額が空です".into(),
            retryable: false,
        };
        FunctionFailureStore::new(env.pool.clone())
            .record_failure(
                &env.tenant,
                &org,
                installed,
                "nightly",
                FunctionTrigger::Cron,
                &failure,
            )
            .await
            .expect("失敗の記録");
        let targets = [new, installed].map(|id| actor.ns().artifact(&id.to_string()));
        standing.give(env.authz.as_ref(), &actor, &targets).await;
        Apps {
            env,
            actor,
            new,
            new_name,
            installed,
        }
    }

    async fn snapshot(&self) -> Value {
        let ns = self.actor.ns();
        let authz = self.env.authz.as_ref();
        json!({
            "installation": rows(&self.env.pool, "app_installation", &self.actor).await,
            "failure": rows(&self.env.pool, "app_function_failure", &self.actor).await,
            "new": tuples(authz, &ns.artifact(&self.new.to_string())).await,
            "installed": tuples(authz, &ns.artifact(&self.installed.to_string())).await,
        })
    }
}
