//! サイドバー履歴の行操作（名前の変更・ピン留め・削除）と自動タイトルの保存の結合テスト。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行。authz は全許可のモックに置き換え、
//! DB 上の状態（title_pending・pinned_at・deleted_at・run の停止要求）と、削除済みスレッドが
//! 配下の操作から閉じることを検証する。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::{ChatError, ChatStore, RunStatus, ThreadRole};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::model::ShareTarget;

/// 全許可のモック authz。共有の剥奪を観測するため、タプルを手元に保持する。
#[derive(Default)]
struct AllowAll {
    tuples: std::sync::Mutex<Vec<ReadTupleKey>>,
}

impl AllowAll {
    fn relations_on(&self, object: &str) -> Vec<String> {
        self.tuples
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.object == object)
            .map(|t| format!("{}#{}", t.relation, t.user))
            .collect()
    }
}

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn write_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.tuples.lock().unwrap().push(ReadTupleKey {
            user: s.as_str().to_string(),
            relation: r.as_str().to_string(),
            object: o.as_str().to_string(),
        });
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        s: &Subject,
        r: Relation,
        o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        let mut tuples = self.tuples.lock().unwrap();
        let before = tuples.len();
        tuples.retain(|t| {
            !(t.user == s.as_str() && t.relation == r.as_str() && t.object == o.as_str())
        });
        Ok(tuples.len() != before)
    }
    async fn read_tuples(
        &self,
        o: &FgaObject,
        r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(self
            .tuples
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.object == o.as_str() && r.is_none_or(|r| t.relation == r.as_str()))
            .map(|t| ReadTupleKey {
                user: t.user.clone(),
                relation: t.relation.clone(),
                object: t.object.clone(),
            })
            .collect())
    }
    async fn list_objects(
        &self,
        _s: &Subject,
        _r: Relation,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _o: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _s: &Subject,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn ctx(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

async fn store(pool: &PgPool) -> ChatStore {
    store_with(pool, Arc::new(AllowAll::default())).await
}

async fn store_with(pool: &PgPool, authz: Arc<AllowAll>) -> ChatStore {
    ChatStore::connect(pool.clone(), authz, None).await.unwrap()
}

async fn post(store: &ChatStore, c: &AuthContext, thread_id: uuid::Uuid, text: &str) -> uuid::Uuid {
    store
        .post_message(c, thread_id, text, &[], None, Some(false), false, &[], None)
        .await
        .unwrap()
        .run_id
}

/// 改名すると以後は自動タイトルで上書きされない（生成中に改名されても改名が勝つ）。
#[tokio::test]
async fn rename_wins_over_generated_title() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "経費精算の締め日は…", false, None, None)
        .await
        .unwrap();
    // 発話が無いうちは材料が無い。
    assert!(store
        .title_seed(thread.id, &tenant)
        .await
        .unwrap()
        .is_none());
    post(&store, &c, thread.id, "  経費精算の締め日は？  ").await;
    assert_eq!(
        store
            .title_seed(thread.id, &tenant)
            .await
            .unwrap()
            .as_deref(),
        Some("経費精算の締め日は？")
    );
    // 別テナントからは材料を引けない。
    assert!(store
        .title_seed(thread.id, "other")
        .await
        .unwrap()
        .is_none());

    let before = store.get_thread(&c, thread.id, None).await.unwrap();
    store
        .rename_thread(&c, thread.id, " 経費の\n締め日 ", None)
        .await
        .unwrap();
    assert!(
        !store
            .set_generated_title(thread.id, &tenant, "生成タイトル")
            .await
            .unwrap(),
        "改名後は生成タイトルを書かない"
    );
    assert!(store
        .title_seed(thread.id, &tenant)
        .await
        .unwrap()
        .is_none());
    let got = store.get_thread(&c, thread.id, None).await.unwrap();
    assert_eq!(got.title, "経費の 締め日");
    assert_eq!(
        got.updated_at, before.updated_at,
        "改名で履歴の並びを動かさない"
    );

    // 空のタイトルは拒否する。
    assert!(matches!(
        store.rename_thread(&c, thread.id, " \n", None).await,
        Err(ChatError::Invalid(_))
    ));
}

/// 生成タイトルは仮のときに 1 度だけ書ける。
#[tokio::test]
async fn generated_title_is_written_once() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "", false, None, None)
        .await
        .unwrap();
    assert!(store
        .set_generated_title(thread.id, &tenant, "会議室の予約方法")
        .await
        .unwrap());
    assert!(!store
        .set_generated_title(thread.id, &tenant, "別のタイトル")
        .await
        .unwrap());
    let got = store.get_thread(&c, thread.id, None).await.unwrap();
    assert_eq!(got.title, "会議室の予約方法");
}

/// ピン留めは別一覧に新しい順で出て、外すと消える。付け直しで時刻が跳ねない。
#[tokio::test]
async fn pin_and_unpin_threads() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let a = store
        .create_thread(&c, "A", false, None, None)
        .await
        .unwrap();
    let b = store
        .create_thread(&c, "B", false, None, None)
        .await
        .unwrap();
    assert!(store.list_pinned_threads(&c).await.unwrap().is_empty());

    store.set_thread_pinned(&c, a.id, true, None).await.unwrap();
    store.set_thread_pinned(&c, b.id, true, None).await.unwrap();
    let pinned = store.list_pinned_threads(&c).await.unwrap();
    let ids: Vec<_> = pinned.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![b.id, a.id], "ピン留めの新しい順");
    let a_pinned_at = pinned[1].pinned_at.expect("pinned_at が付く");

    store.set_thread_pinned(&c, a.id, true, None).await.unwrap();
    let again = store.get_thread(&c, a.id, None).await.unwrap();
    assert_eq!(
        again.pinned_at,
        Some(a_pinned_at),
        "付け直しで時刻を変えない"
    );
    assert_eq!(
        again.updated_at, a.updated_at,
        "ピン留めで履歴の並びを動かさない"
    );

    store
        .set_thread_pinned(&c, a.id, false, None)
        .await
        .unwrap();
    let ids: Vec<_> = store
        .list_pinned_threads(&c)
        .await
        .unwrap()
        .iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, vec![b.id]);
    assert!(store
        .get_thread(&c, a.id, None)
        .await
        .unwrap()
        .pinned_at
        .is_none());

    // 他人（同テナントの別ユーザー）のピン留め一覧には出ない（一覧は本人のものだけ）。
    let mut bob = ctx(&tenant);
    bob.principal_mut().id = "bob".into();
    assert!(store.list_pinned_threads(&bob).await.unwrap().is_empty());
}

/// 削除すると一覧・ピン留めから消え、スレッド配下の操作が NotFound になる。進行中の run は停止要求。
#[tokio::test]
async fn delete_hides_thread_and_cancels_runs() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "消す会話", false, None, None)
        .await
        .unwrap();
    let keep = store
        .create_thread(&c, "残す会話", false, None, None)
        .await
        .unwrap();
    store
        .set_thread_pinned(&c, thread.id, true, None)
        .await
        .unwrap();
    let run_id = post(&store, &c, thread.id, "生成中に消す").await;

    store.delete_thread(&c, thread.id, None).await.unwrap();

    let listed: Vec<_> = store
        .list_threads(&c, None, None, None, None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(listed, vec![keep.id], "削除した会話は一覧に出ない");
    assert!(store.list_pinned_threads(&c).await.unwrap().is_empty());

    let cancel: bool =
        sqlx::query_scalar("SELECT cancel_requested FROM generation_run WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(cancel, "進行中の run に停止を要求する");

    // 配下の操作はすべて閉じる（共有相手の relation が残っていても開けない）。
    assert!(matches!(
        store.get_thread(&c, thread.id, None).await,
        Err(ChatError::NotFound)
    ));
    assert!(matches!(
        store.get_messages(&c, thread.id, None).await,
        Err(ChatError::NotFound)
    ));
    assert!(matches!(
        store
            .post_message(&c, thread.id, "x", &[], None, Some(false), false, &[], None)
            .await,
        Err(ChatError::NotFound)
    ));
    assert!(matches!(
        store.rename_thread(&c, thread.id, "x", None).await,
        Err(ChatError::NotFound)
    ));
    assert!(matches!(
        store.delete_thread(&c, thread.id, None).await,
        Err(ChatError::NotFound)
    ));
    assert!(store
        .title_seed(thread.id, &tenant)
        .await
        .unwrap()
        .is_none());
    // 残した会話はそのまま開ける。
    assert!(store.get_thread(&c, keep.id, None).await.is_ok());
}

/// 削除は共有（viewer / editor）をすべて剥奪する（owner のタプルは残す）。
#[tokio::test]
async fn delete_revokes_all_shares() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let authz = Arc::new(AllowAll::default());
    let store = store_with(&pool, authz.clone()).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "共有した会話", false, None, None)
        .await
        .unwrap();
    for (id, role) in [("bob", ThreadRole::Viewer), ("carol", ThreadRole::Editor)] {
        store
            .share_thread(
                &c,
                thread.id,
                &ShareTarget::User { id: id.into() },
                role,
                None,
            )
            .await
            .unwrap();
    }
    let obj = c.ns().thread(&thread.id.to_string());
    assert_eq!(
        authz.relations_on(obj.as_str()).len(),
        3,
        "owner＋共有 2 件"
    );

    store.delete_thread(&c, thread.id, None).await.unwrap();
    let left = authz.relations_on(obj.as_str());
    assert_eq!(left.len(), 1, "共有は剥奪され owner だけ残る: {left:?}");
    assert!(left[0].starts_with("owner#"), "{left:?}");
}

/// 会話の作業フォルダがほかのフォルダの中にあるとき、編集の共有の付け外しは、フォルダの変更の記録に相手つきで残る
/// （作業フォルダの editor は StorageService の共有を通らないので、ここで残さないと「編集できるか」の変化が届かない）。
#[tokio::test]
async fn workspace_editor_changes_are_noted_for_the_enclosing_folder() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "作業のある会話", false, None, None)
        .await
        .unwrap();
    let (outer, work) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    for (id, parent) in [(outer, None), (work, Some(outer))] {
        sqlx::query(
            "INSERT INTO node (id, org, tenant_id, kind, name, parent_id, created_by, updated_by) \
             VALUES ($1, $2, $3, 'folder', $1::text, $4, 'alice', 'alice')",
        )
        .bind(id)
        .bind(c.org())
        .bind(&tenant)
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) \
         VALUES ($1, $2, $3, $3, 0), ($1, $2, $4, $4, 0), ($1, $2, $3, $4, 1)",
    )
    .bind(&tenant)
    .bind(c.org())
    .bind(outer)
    .bind(work)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE thread SET workspace_folder_id = $1 WHERE id = $2 AND tenant_id = $3")
        .bind(work)
        .bind(thread.id)
        .bind(&tenant)
        .execute(&pool)
        .await
        .unwrap();
    let take = || async {
        sqlx::query_scalar::<_, String>(
            "DELETE FROM folder_change \
             WHERE tenant_id = $1 AND folder_id = $2 AND node_id = $3 AND subject <> '' \
             RETURNING subject",
        )
        .bind(&tenant)
        .bind(outer)
        .bind(work)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let carol = ShareTarget::User { id: "carol".into() };
    let role = ThreadRole::Editor;
    // 差分を読まれていないフォルダの分は書かない。
    store
        .share_thread(&c, thread.id, &carol, role, None)
        .await
        .unwrap();
    store
        .unshare_thread(&c, thread.id, &carol, role, None)
        .await
        .unwrap();
    assert!(take().await.is_empty());
    sqlx::query(
        "INSERT INTO folder_change_scope (tenant_id, org, folder_id, ready) VALUES ($1, $2, $3, true)",
    )
    .bind(&tenant)
    .bind(c.org())
    .bind(outer)
    .execute(&pool)
    .await
    .unwrap();
    store
        .share_thread(&c, thread.id, &carol, role, None)
        .await
        .unwrap();
    assert_eq!(take().await, ["user:carol"]);
    store
        .unshare_thread(&c, thread.id, &carol, role, None)
        .await
        .unwrap();
    assert_eq!(take().await, ["user:carol"]);
}

/// ピン留めは上限まで。上限に達したら新しく付けられず、付け直し・外すことはできる。
#[tokio::test]
async fn pin_limit_is_enforced() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let limit = usize::try_from(chat::store::MAX_PINNED).unwrap();
    let mut ids = Vec::new();
    for i in 0..=limit {
        let t = store
            .create_thread(&c, &format!("会話 {i}"), false, None, None)
            .await
            .unwrap();
        ids.push(t.id);
    }
    for id in &ids[..limit] {
        store.set_thread_pinned(&c, *id, true, None).await.unwrap();
    }
    assert!(matches!(
        store.set_thread_pinned(&c, ids[limit], true, None).await,
        Err(ChatError::Invalid(_))
    ));
    // 付け直しは上限に数えない。外せば次を付けられる。
    store
        .set_thread_pinned(&c, ids[0], true, None)
        .await
        .unwrap();
    store
        .set_thread_pinned(&c, ids[0], false, None)
        .await
        .unwrap();
    store
        .set_thread_pinned(&c, ids[limit], true, None)
        .await
        .unwrap();
    assert_eq!(store.list_pinned_threads(&c).await.unwrap().len(), limit);
}

/// 自動タイトルを試すのはユーザーの発話が 3 件までの間（失敗し続けても毎回は呼ばない）。
#[tokio::test]
async fn title_seed_stops_after_three_user_messages() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "仮", false, None, None)
        .await
        .unwrap();
    for i in 1..=3 {
        post(&store, &c, thread.id, &format!("質問 {i}")).await;
    }
    let seed = store.title_seed(thread.id, &tenant).await.unwrap();
    assert_eq!(seed.as_deref(), Some("質問 1\n\n質問 2\n\n質問 3"));
    post(&store, &c, thread.id, "質問 4").await;
    assert!(store
        .title_seed(thread.id, &tenant)
        .await
        .unwrap()
        .is_none());
}

/// 進行中の run の状態が一覧・取得・ピン留め一覧の行に載り（サイドバーの「実行中」表示）、
/// 回答が確定すると消えて更新日が進む（履歴の先頭へ上がる）。ゾンビの確定では更新日は動かない。
#[tokio::test]
async fn run_status_is_listed_and_finalize_bumps_updated_at() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = store(&pool).await;
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "裏で動く会話", false, None, None)
        .await
        .unwrap();
    assert_eq!(thread.run_status, None, "作成直後は run が無い");
    store
        .set_thread_pinned(&c, thread.id, true, None)
        .await
        .unwrap();

    let listed = |store: ChatStore, c: authz::AuthContext| async move {
        let page = store
            .list_threads(&c, None, None, None, None, 10)
            .await
            .unwrap();
        let pinned = store.list_pinned_threads(&c).await.unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(pinned.len(), 1);
        assert_eq!(
            page[0].run_status, pinned[0].run_status,
            "一覧とピン留め一覧で揃う"
        );
        page[0].clone()
    };

    // このバイナリはワーカーを回さないので、投稿した run は queued のまま残る。
    let run_id = post(&store, &c, thread.id, "集計して").await;
    assert_eq!(
        listed(store.clone(), c.clone()).await.run_status,
        Some(RunStatus::Queued)
    );
    let set_status = |status: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE generation_run SET status = $2, fencing_token = 7 WHERE run_id = $1",
            )
            .bind(run_id)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    set_status("waiting_approval").await;
    assert_eq!(
        store
            .get_thread(&c, thread.id, None)
            .await
            .unwrap()
            .run_status,
        Some(RunStatus::WaitingApproval)
    );
    // 承認待ちは後続を待たせないので、その後ろの run が生成中になり得る。生成中を優先して出す。
    let later = post(&store, &c, thread.id, "その間に別の質問").await;
    sqlx::query("UPDATE generation_run SET status = 'running' WHERE run_id = $1")
        .bind(later)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        listed(store.clone(), c.clone()).await.run_status,
        Some(RunStatus::Running),
        "承認待ちより生成中を優先する"
    );
    sqlx::query("UPDATE generation_run SET status = 'done' WHERE run_id = $1")
        .bind(later)
        .execute(&pool)
        .await
        .unwrap();
    set_status("running").await;
    let before = listed(store.clone(), c.clone()).await;
    assert_eq!(before.run_status, Some(RunStatus::Running));

    // 確定すると run_status は消え、更新日が進む。
    assert!(store
        .finalize_run(run_id, 7, RunStatus::Done, &[], None, None)
        .await
        .unwrap());
    let after = listed(store.clone(), c.clone()).await;
    assert_eq!(after.run_status, None, "端末の run は実行中に数えない");
    assert!(
        after.updated_at > before.updated_at,
        "確定で更新日が進む: {} -> {}",
        before.updated_at,
        after.updated_at
    );

    // fencing 不一致（ゾンビ）の確定は no-op で、更新日も動かさない。
    let zombie = post(&store, &c, thread.id, "もう一度").await;
    let posted = listed(store.clone(), c.clone()).await;
    assert!(!store
        .finalize_run(zombie, 99, RunStatus::Done, &[], None, None)
        .await
        .unwrap());
    let unchanged = listed(store.clone(), c.clone()).await;
    assert_eq!(unchanged.updated_at, posted.updated_at);
    assert_eq!(unchanged.run_status, Some(RunStatus::Queued));
}
