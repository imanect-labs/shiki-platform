//! 操作の権限を、行が操作・列が呼ぶ人の立場の表で確かめる部品。storage・artifact・secrets・app-platform の結合テストが
//! 共有する。
//!
//! 表の 1 行が 1 つの操作（[`Op`]）。行と立場の組ごとに対象を作り直し、呼ぶ人の relation は対象そのものに直接付ける。
//! 判定は実 OpenFGA が行う。操作の前後で対象の状態（[`Case::snapshot`]）を比べ、次を確かめる。
//!
//! - 断られた操作と、読むだけの操作は、状態を何も変えない
//! - 通った書き込みは、状態を変える（何もせずに成功を返す行を、通ったと数えない）
//!
//! 期待値の正は `docs/auth/rebac-authorization-guide.md`。実装と違ったら、表を実装に合わせずに確かめる。

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, Consistency, FgaObject, Principal, Relation, Subject};
use fga_store::FgaStore;
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::ObjectStore;
use uuid::Uuid;

#[path = "../../../gui/tests/common/mod.rs"]
mod cleanup;
mod fga_store;

/// 同時に確かめる組の数（DB の接続と OpenFGA に負荷をかけすぎない範囲で、待ち時間を縮める）。
///
/// 同じバイナリの表のテストは並んで走るので、表ごとではなく全体で数える。
static GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// 操作の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 通る。
    Pass,
    /// 権限が無いと断られる（403）。
    Forbidden,
    /// 在ることを知らせずに断られる（404・一覧に出ない）。
    Hidden,
    /// 権限と関係のない誤り。表の期待値には使わない。
    Failed(String),
}

/// 呼ぶ人の立場（表の列）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Standing {
    pub(crate) name: &'static str,
    /// 対象に付ける relation（`None` は何も付けない）。
    pub(crate) relation: Option<Relation>,
    /// 組織のメンバーか。
    pub(crate) member: bool,
}

/// 組織のメンバーで、対象に `relation` を持つ人。
pub(crate) const fn member(name: &'static str, relation: Option<Relation>) -> Standing {
    Standing {
        name,
        relation,
        member: true,
    }
}

impl Standing {
    /// `actor` をこの立場にする（組織のメンバーにし、`targets` に relation を付ける）。
    pub(crate) async fn give(
        self,
        authz: &dyn AuthzClient,
        actor: &AuthContext,
        targets: &[FgaObject],
    ) {
        if self.member {
            join(authz, actor).await;
        }
        if let Some(relation) = self.relation {
            for object in targets {
                grant(authz, &actor.subject(), relation, object).await;
            }
        }
    }
}

type Step<C, T> = for<'a> fn(&'a C) -> Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Run<C> = Step<C, Outcome>;

/// 表の 1 行。`expect` は列（[`Standing`]）と同じ順に並べる。
pub(crate) struct Op<C, const N: usize> {
    name: &'static str,
    expect: [Outcome; N],
    writes: bool,
    prepare: Option<Step<C, ()>>,
    run: Run<C>,
}

/// 状態を変える操作の行。
pub(crate) const fn write<C, const N: usize>(
    name: &'static str,
    expect: [Outcome; N],
    run: Run<C>,
) -> Op<C, N> {
    Op {
        name,
        expect,
        writes: true,
        prepare: None,
        run,
    }
}

/// 状態を変える操作の行のうち、この行だけの準備が要るもの。`prepare` は、前の状態を写す前に走る。
#[allow(dead_code)] // 準備の要る操作のある表だけが使う。
pub(crate) const fn write_after<C, const N: usize>(
    name: &'static str,
    expect: [Outcome; N],
    prepare: Step<C, ()>,
    run: Run<C>,
) -> Op<C, N> {
    Op {
        name,
        expect,
        writes: true,
        prepare: Some(prepare),
        run,
    }
}

/// 読むだけの操作の行。
pub(crate) const fn read<C, const N: usize>(
    name: &'static str,
    expect: [Outcome; N],
    run: Run<C>,
) -> Op<C, N> {
    Op {
        name,
        expect,
        writes: false,
        prepare: None,
        run,
    }
}

/// 操作の対象一式（組ごとに作り直す）。
pub(crate) trait Case: Send + Sync + Sized + 'static {
    type Env: Send + Sync + 'static;

    /// 対象を作り、呼ぶ人に `standing` の権限を付ける。
    fn build(env: Arc<Self::Env>, standing: Standing) -> impl Future<Output = Self> + Send;

    /// 対象の状態（行とタプル）。
    fn snapshot(&self) -> impl Future<Output = Value> + Send;
}

/// 表のすべての組を確かめる。違いは 1 件目で止めず、まとめて報告する。
pub(crate) async fn check<C: Case, const N: usize>(
    env: Arc<C::Env>,
    standings: [Standing; N],
    ops: &'static [Op<C, N>],
) {
    let mut tasks = Vec::new();
    for op in ops {
        assert!(
            op.expect.iter().any(|o| *o != Outcome::Pass),
            "「{}」に断られる立場が無い",
            op.name
        );
        for (standing, expect) in standings.into_iter().zip(op.expect.iter()) {
            let env = Arc::clone(&env);
            let task = tokio::spawn(async move {
                let _permit = GATE.acquire().await.expect("semaphore");
                let case = C::build(env, standing).await;
                if let Some(prepare) = op.prepare {
                    prepare(&case).await;
                }
                let before = case.snapshot().await;
                let got = (op.run)(&case).await;
                let after = case.snapshot().await;
                if got != *expect {
                    return Err(format!("{expect:?} のはずが {got:?}"));
                }
                match (before == after, op.writes && got == Outcome::Pass) {
                    (true, true) => Err("通ったのに、状態が前と同じ".to_owned()),
                    (false, false) => {
                        Err(format!("対象が変わっている\n  前: {before}\n  後: {after}"))
                    }
                    _ => Ok(()),
                }
            });
            tasks.push((format!("{}・{}", op.name, standing.name), task));
        }
    }
    let mut wrong = Vec::new();
    for (label, task) in tasks {
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(why)) => wrong.push(format!("{label}: {why}")),
            Err(panic) => wrong.push(format!("{label}: 準備か実行で落ちた（{panic}）")),
        }
    }
    assert!(
        wrong.is_empty(),
        "表と違う結果が {} 件:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// 実 Postgres と、このテスト専用のストアを持つ実 OpenFGA。
pub(crate) struct Services {
    pub(crate) pool: PgPool,
    pub(crate) authz: Arc<dyn AuthzClient>,
    store: FgaStore,
}

/// 接続先につなぐ。未設定なら `None`。
#[allow(clippy::print_stderr)]
pub(crate) async fn connect() -> Option<Services> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let store = FgaStore::open().await?;
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(Services {
        pool,
        authz: Arc::clone(&store.authz),
        store,
    })
}

impl Services {
    /// 本体を走らせ、落ちても `tenants` の行・`objects` の実体・OpenFGA のストアを片付けてから落とす。
    pub(crate) async fn run<F>(
        self,
        tenants: &[String],
        objects: Option<Arc<dyn ObjectStore>>,
        body: F,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let pool = self.pool;
        let cleanup = async {
            for tenant in tenants {
                cleanup::purge_tenant_rows(&pool, tenant).await;
                let Some(objects) = &objects else { continue };
                let prefix = format!("{tenant}/");
                objects
                    .delete_batch(&keys(objects.as_ref(), &prefix).await)
                    .await
                    .expect("実体の削除");
                let left = keys(objects.as_ref(), &prefix).await;
                assert!(left.is_empty(), "実体が残っている: {left:?}");
            }
        };
        self.store.run(body, cleanup).await;
    }
}

/// `prefix` の下にある実体のキー（並びをそろえて返す）。
pub(crate) async fn keys(objects: &dyn ObjectStore, prefix: &str) -> Vec<String> {
    let (mut found, mut next) = (Vec::new(), None);
    loop {
        let (page, more) = objects
            .list_prefix(prefix, next.as_deref())
            .await
            .expect("実体の一覧");
        found.extend(page);
        next = more;
        if next.is_none() {
            break;
        }
    }
    found.sort();
    found
}

/// ほかのテストと混ざらない名前（テナント・組織に使う）。
pub(crate) fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

pub(crate) fn ctx(tenant: &str, org: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        org.into(),
        authz::TenantId::parse(tenant).expect("テナントの形"),
    )
}

/// タプルを付け、書き込み系の判定（`MinimizeLatency`）から見えるまで待つ。
///
/// 待たないと、付けたばかりの役割が判定に届かず、断られた理由が役割の違いなのか反映の遅れなのか分からない。
async fn grant(authz: &dyn AuthzClient, subject: &Subject, relation: Relation, object: &FgaObject) {
    authz
        .write_tuple(subject, relation, object)
        .await
        .expect("タプルの付与");
    for _ in 0..200 {
        if authz
            .check(subject, relation, object, Consistency::MinimizeLatency)
            .await
            .expect("check")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("付けたタプルが判定から見えない: {subject:?} {relation:?} {object:?}");
}

/// `who` を自分の組織のメンバーにする。
pub(crate) async fn join(authz: &dyn AuthzClient, who: &AuthContext) {
    let organization = who.ns().organization(who.org());
    grant(authz, &who.subject(), Relation::Member, &organization).await;
}

/// `object` の直接のタプル（並びをそろえて返す）。
pub(crate) async fn tuples(authz: &dyn AuthzClient, object: &FgaObject) -> Value {
    let mut found: Vec<String> = authz
        .read_tuples(object, None)
        .await
        .expect("タプルの読み取り")
        .into_iter()
        .map(|t| format!("{}@{}", t.relation, t.user))
        .collect();
    found.sort();
    Value::from(found)
}

/// `actor` が直接のタプルを持つ、`kind` のオブジェクト（作りかけのものに残ったタプルも見つかる）。
#[allow(dead_code)] // 新しいオブジェクトを作る操作の表だけが使う。
pub(crate) async fn held_by(
    authz: &dyn AuthzClient,
    actor: &AuthContext,
    kind: authz::ObjectType,
) -> Value {
    let mut found = authz
        .read_subject_objects(&actor.subject(), kind)
        .await
        .expect("タプルの読み取り");
    found.sort();
    Value::from(found)
}

/// `table` の、この組織の行（並びをそろえて返す）。
///
/// outbox の `processed_at` は、同じ DB で動く配信が操作と関係なく書くので除く。
pub(crate) async fn rows(pool: &PgPool, table: &str, ctx: &AuthContext) -> Value {
    sqlx::query_scalar(&format!(
        "SELECT coalesce(jsonb_agg(to_jsonb(t) - 'processed_at' ORDER BY to_jsonb(t)::text), '[]') \
         FROM {table} t WHERE t.tenant_id = $1 AND t.org = $2"
    ))
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .fetch_one(pool)
    .await
    .expect("行の読み取り")
}
