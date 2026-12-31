//! シークレットの操作ごとの権限の表と、一覧の範囲（実 Postgres・OpenFGA）。
//!
//! 新しい操作は [`BY_ROLE`] に行を足す。期待値の根拠は `docs/auth/rebac-authorization-guide.md` §3・§8.3
//! （secret は `owner ⊇ can_use` だけで、viewer と editor が無い。`can_use` は使えるだけで、管理はできない）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use authz::{AuthContext, AuthzClient, Relation};
use permission_matrix::{
    check, connect, ctx, member, read, rows, run_then_purge, tuples, unique, write, Case, Op,
    Outcome, Standing,
};
use secrets::{LocalKeyFileProvider, NewSecret, SecretError, SecretStore};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

#[path = "../../storage/tests/permission_matrix/mod.rs"]
mod permission_matrix;

use Outcome::{Forbidden as DENY, Pass as PASS};

const ROLES: [Standing; 3] = [
    member("持ち主", Some(Relation::Owner)),
    member("使える人", Some(Relation::CanUse)),
    member("無関係な人", None),
];

#[rustfmt::skip]
static BY_ROLE: &[Op<Kept, 3>] = &[
    //                       持ち主 使える人 無関係
    write("差し替え",         [PASS, DENY, DENY], |k| Box::pin(async { outcome(k.store().rotate(&k.actor, k.id, b"rotated-value".to_vec(), None).await) })),
    write("宛先の変更",       [PASS, DENY, DENY], |k| Box::pin(async { outcome(k.store().update_binding(&k.actor, k.id, vec!["other.example.com".into()], None).await) })),
    write("削除",             [PASS, DENY, DENY], |k| Box::pin(async { outcome(k.store().delete(&k.actor, k.id, None).await) })),
    write("貸し出し",         [PASS, DENY, DENY], |k| Box::pin(async { outcome(k.store().grant_can_use(&k.actor, k.id, &k.actor.ns().user("newcomer"), None).await) })),
    read ("情報の取得",       [PASS, PASS, DENY], |k| Box::pin(async { outcome(k.store().get_meta(&k.actor, k.id, None).await) })),
    read ("実行時の解決",     [PASS, PASS, DENY], |k| Box::pin(async { outcome(k.store().resolve(&k.actor, &k.name, Some("api.example.com"), None).await) })),
];

#[tokio::test]
async fn secret_operations_follow_the_role_on_the_secret() {
    let Some((pool, authz)) = connect().await else {
        return;
    };
    let tenant = unique("t");
    let env = Arc::new(Env {
        store: store(&pool, &authz),
        pool: pool.clone(),
        authz,
        tenant: tenant.clone(),
    });
    run_then_purge(&pool, &tenant, check(env, ROLES, BY_ROLE)).await;
}

/// 一覧に出るのは、同じテナント・同じ組織で自分が登録したものだけ（2 テナント × 2 組織 × 2 人）。
#[tokio::test]
async fn the_list_shows_only_my_secrets_in_this_tenant_and_org() {
    let Some((pool, authz)) = connect().await else {
        return;
    };
    let tenants = [unique("t"), unique("t")];
    let store = store(&pool, &authz);
    let mut people = Vec::new();
    for tenant in &tenants {
        for org in ["east", "west"] {
            for user in ["alice", "bob"] {
                people.push(ctx(tenant, org, user));
            }
        }
    }
    let body = {
        let people = people.clone();
        async move {
            let mut created = Vec::new();
            for me in &people {
                let name = unique("token");
                created.push(new_secret(&store, me, &name).await);
            }
            for (me, mine) in people.iter().zip(created) {
                let listed = store.list_mine(me).await.expect("一覧");
                let ids: Vec<Uuid> = listed.iter().map(|s| s.id).collect();
                assert_eq!(
                    ids,
                    [mine],
                    "{}・{}・{} の一覧",
                    me.tenant_id(),
                    me.org(),
                    me.principal().id
                );
            }
        }
    };
    let (first, second) = (tenants[0].clone(), tenants[1].clone());
    let inner = pool.clone();
    run_then_purge(&pool, &first, async move {
        run_then_purge(&inner, &second, body).await;
    })
    .await;
}

fn store(pool: &PgPool, authz: &Arc<dyn AuthzClient>) -> SecretStore {
    SecretStore::new(
        pool.clone(),
        Arc::clone(authz),
        Arc::new(LocalKeyFileProvider::from_bytes([7u8; 32])),
    )
}

async fn new_secret(store: &SecretStore, by: &AuthContext, name: &str) -> Uuid {
    let input = NewSecret {
        name: name.into(),
        plaintext: b"original-value".to_vec(),
        allowed_hosts: vec!["api.example.com".into()],
    };
    store.create(by, input, None).await.expect("登録").id
}

fn outcome<T>(result: Result<T, SecretError>) -> Outcome {
    match result {
        Ok(_) => PASS,
        Err(SecretError::Forbidden) => DENY,
        Err(SecretError::NotFound) => Outcome::Hidden,
        Err(e) => Outcome::Failed(format!("{e:?}")),
    }
}

struct Env {
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    store: SecretStore,
    tenant: String,
}

/// `host` が登録したシークレット。`actor` が操作を呼ぶ。
struct Kept {
    env: Arc<Env>,
    actor: AuthContext,
    id: Uuid,
    name: String,
}

impl Kept {
    fn store(&self) -> &SecretStore {
        &self.env.store
    }
}

impl Case for Kept {
    type Env = Env;

    async fn build(env: Arc<Env>, standing: Standing) -> Self {
        let org = unique("o");
        let host = ctx(&env.tenant, &org, "host");
        let actor = ctx(&env.tenant, &org, "actor");
        let name = unique("token");
        let id = new_secret(&env.store, &host, &name).await;
        let object = actor.ns().secret(&id.to_string());
        standing.give(env.authz.as_ref(), &actor, &[object]).await;
        Kept {
            env,
            actor,
            id,
            name,
        }
    }

    async fn snapshot(&self) -> Value {
        let object = self.actor.ns().secret(&self.id.to_string());
        json!({
            "secret": rows(&self.env.pool, "secret", &self.actor).await,
            "tuples": tuples(self.env.authz.as_ref(), &object).await,
        })
    }
}
