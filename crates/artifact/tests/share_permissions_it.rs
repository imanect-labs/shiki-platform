//! アーティファクトの共有の操作ごとの権限の表（実 Postgres・OpenFGA）。
//!
//! 新しい操作は [`BY_ROLE`] に行を足す。期待値の根拠は `docs/auth/rebac-authorization-guide.md` §8.3（relation の
//! 含意）・§9.3（共有の管理は owner。editor の再共有を防ぐ）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use artifact::{ArtifactError, ArtifactKind, ArtifactRole, ArtifactStore, NewArtifact};
use authz::{AuthContext, AuthzClient, Relation};
use permission_matrix::{
    check, connect, ctx, member, new_tenant, read, rows, tuples, unique, with_cleanup, write, Case,
    Op, Outcome, Standing,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use storage::model::ShareTarget;
use uuid::Uuid;

#[path = "../../storage/tests/permission_matrix/mod.rs"]
mod permission_matrix;

use Outcome::{Forbidden as DENY, Pass as PASS};

const ROLES: [Standing; 4] = [
    member("持ち主", Some(Relation::Owner)),
    member("編集者", Some(Relation::Editor)),
    member("閲覧者", Some(Relation::Viewer)),
    member("無関係な人", None),
];

#[rustfmt::skip]
static BY_ROLE: &[Op<Shared, 4>] = &[
    //                       持ち主 編集者 閲覧者 無関係
    write("共有",             [PASS, DENY, DENY, DENY], |s| Box::pin(async { outcome(s.env.store.share(&s.actor, s.id, &user("newcomer"), ArtifactRole::Viewer, None).await) })),
    write("共有の解除",       [PASS, DENY, DENY, DENY], |s| Box::pin(async { outcome(s.env.store.unshare(&s.actor, s.id, &user("guest"), ArtifactRole::Viewer, None).await) })),
    read ("共有相手の一覧",   [PASS, DENY, DENY, DENY], |s| Box::pin(async { outcome(s.env.store.list_shares(&s.actor, s.id, None).await) })),
];

#[tokio::test]
async fn sharing_an_artifact_follows_the_role_on_it() {
    with_cleanup(|cleanup| async move {
        let Some((pool, authz)) = connect(&cleanup).await else {
            return;
        };
        let env = Arc::new(Env {
            store: ArtifactStore::new(pool.clone(), Arc::clone(&authz)),
            tenant: new_tenant(&cleanup, &pool),
            pool,
            authz,
        });
        check(env, ROLES, BY_ROLE).await;
    })
    .await;
}

fn outcome<T>(result: Result<T, ArtifactError>) -> Outcome {
    match result {
        Ok(_) => PASS,
        Err(ArtifactError::Forbidden) => DENY,
        Err(ArtifactError::NotFound) => Outcome::Hidden,
        Err(e) => Outcome::Failed(format!("{e:?}")),
    }
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}

struct Env {
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    store: ArtifactStore,
    tenant: String,
}

/// `host` が作って `guest` に共有したアーティファクト。`actor` が操作を呼ぶ。
struct Shared {
    env: Arc<Env>,
    actor: AuthContext,
    id: Uuid,
}

impl Case for Shared {
    type Env = Env;

    async fn build(env: Arc<Env>, standing: Standing) -> Self {
        let org = unique("o");
        let host = ctx(&env.tenant, &org, "host");
        let actor = ctx(&env.tenant, &org, "actor");
        let new = NewArtifact {
            kind: ArtifactKind::Workflow,
            name: unique("shared"),
            body: json!({}),
        };
        let id = env.store.create(&host, new, None).await.expect("作成").id;
        env.store
            .share(&host, id, &user("guest"), ArtifactRole::Viewer, None)
            .await
            .expect("共有");
        let object = actor.ns().artifact(&id.to_string());
        standing.give(env.authz.as_ref(), &actor, &[object]).await;
        Shared { env, actor, id }
    }

    async fn snapshot(&self) -> Value {
        let object = self.actor.ns().artifact(&self.id.to_string());
        json!({
            "artifact": rows(&self.env.pool, "artifact", &self.actor).await,
            "tuples": tuples(self.env.authz.as_ref(), &object).await,
        })
    }
}
