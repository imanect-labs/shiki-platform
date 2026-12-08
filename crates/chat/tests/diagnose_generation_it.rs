//! 誤答診断の「生成」の段（`ChatStore::diagnose_generation`・#52 の 2/3）の結合テスト。
//!
//! 実際に `rag_chunk` へチャンクを入れ（`rag::store::replace_chunks`）、文脈の控えと突き合わせる。
//!
//! 控えは実際のスレッド・回答に紐づけて `answer_context_snapshot` に入れ、`diagnose_generation` が
//! 自分で（持ち主本人だけに絞って）読む。
//!
//! - 期待した文書が控えにあり、チャンクも残っている → 生成の失敗（位置つき・切られた印つき）。
//! - 期待した文書が控えに無い → 生成の失敗にしない。
//! - 再索引（同じノードを新しい版で `replace_chunks`）で当時のチャンクが消えた → 再現不可。
//! - 同じテナントの他人・別テナントは、その回答の控えで判定できない（存否を問い合わせられない）。
//!
//! `STORAGE_TEST_DATABASE_URL` が無ければスキップする（`SHIKI_REQUIRE_IT=1` なら失敗）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic,
    clippy::print_stderr
)]

use std::sync::Arc;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::diagnose_generation::{ExpectedDocument, GenerationVerdict};
use chat::store::SnapshotEntry;
use chat::ChatStore;
use rag::types::{Chunk, ChunkKind};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// 全許可（OpenFGA が通しても、控えの SQL が持ち主本人に絞ることを確かめる）。
struct AllowAll;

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
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _o: &FgaObject,
        _r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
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
    user(tenant, "alice")
}

fn user(tenant: &str, id: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: id.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

/// 取り込みと同じ決定的 ID（版と並び順から）のチャンク。
fn chunk(node: Uuid, version: i64, ordinal: i32) -> Chunk {
    Chunk {
        id: Uuid::new_v5(&node, format!("{version}/{ordinal}").as_bytes()),
        parent_id: None,
        kind: ChunkKind::Leaf,
        ordinal,
        page: None,
        heading_path: vec![],
        content: format!("本文 v{version} #{ordinal}"),
        anchor: None,
        quote_prefix: String::new(),
        quote_suffix: String::new(),
        boxes: Vec::new(),
    }
}

/// ノードを `version` の版で索引し直す（旧版の行は消える）。
async fn index(pool: &PgPool, c: &AuthContext, node: Uuid, version: i64, n: i32) -> Vec<Chunk> {
    let chunks: Vec<Chunk> = (0..n).map(|i| chunk(node, version, i)).collect();
    let tags = vec![format!("file:{}|{node}", c.tenant_id())];
    rag::store::replace_chunks(pool, c, node, version, &chunks, &[], &tags, "test-model")
        .await
        .unwrap();
    chunks
}

fn entry(c: &Chunk, file: Uuid, position: u32, round: u32, folded: bool) -> SnapshotEntry {
    SnapshotEntry {
        chunk_id: c.id.to_string(),
        file_id: file.to_string(),
        version: Some(1),
        position,
        search_round: round,
        folded,
    }
}

fn file(f: Uuid) -> [ExpectedDocument; 1] {
    [ExpectedDocument {
        file_id: f.to_string(),
        chunk_id: None,
    }]
}

/// alice のスレッドに回答を 1 件作り、その回答の控えを入れる（ワーカーが確定時に書く行と同じ形）。
async fn answer_with_snapshot(
    pool: &PgPool,
    store: &ChatStore,
    c: &AuthContext,
    entries: &[SnapshotEntry],
) -> (Uuid, Uuid) {
    let thread = store
        .create_thread(c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            c,
            thread.id,
            "質問",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    let truncated = i32::try_from(entries.iter().filter(|e| e.folded).count()).unwrap();
    sqlx::query(
        "insert into answer_context_snapshot \
         (tenant_id, org, thread_id, message_id, run_id, entries, truncated_count) \
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(c.tenant_id())
    .bind(c.org())
    .bind(thread.id)
    .bind(res.assistant_message_id)
    .bind(res.run_id)
    .bind(sqlx::types::Json(entries))
    .bind(truncated)
    .execute(pool)
    .await
    .unwrap();
    (thread.id, res.assistant_message_id)
}

#[tokio::test]
async fn generation_failure_not_in_context_and_unreproducible_after_reindex() {
    let Some(pool) = setup().await else { return };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let c = ctx(&tenant);
    let (fa, fb, fx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let a = index(&pool, &c, fa, 1, 2).await;
    let b = index(&pool, &c, fb, 1, 1).await;
    // 当時の文脈: A#0（1 回目）・B#0（1 回目）・A#1（2 回目・切られた）。
    let (thread, message) = answer_with_snapshot(
        &pool,
        &store,
        &c,
        &[
            entry(&a[0], fa, 1, 1, false),
            entry(&b[0], fb, 2, 1, false),
            entry(&a[1], fa, 3, 2, true),
        ],
    )
    .await;
    let diagnose = |who: AuthContext, expected: Vec<ExpectedDocument>| {
        let store = store.clone();
        async move {
            store
                .diagnose_generation(&who, thread, message, &expected, None)
                .await
        }
    };

    // 期待した文書 B は 2 番目 / 全 3 件に入っていた → 生成の失敗（位置つき）。
    let v = diagnose(c.clone(), file(fb).to_vec())
        .await
        .unwrap()
        .unwrap();
    let GenerationVerdict::GenerationFailure { hits, total } = &v else {
        panic!("生成の失敗になること: {v:?}");
    };
    assert_eq!(*total, 3);
    assert_eq!(
        (
            hits.len(),
            hits[0].chunk_id.clone(),
            hits[0].position,
            hits[0].folded
        ),
        (1, b[0].id.to_string(), 2, false)
    );

    // 期待したチャンク A#1（大文字で渡す）は 3 番目に入ったが切られていた → 位置と切られた印。
    let expect_a1 = vec![ExpectedDocument {
        file_id: fa.to_string().to_uppercase(),
        chunk_id: Some(a[1].id.to_string().to_uppercase()),
    }];
    let v = diagnose(c.clone(), expect_a1).await.unwrap().unwrap();
    let GenerationVerdict::GenerationFailure { hits, .. } = &v else {
        panic!("生成の失敗になること: {v:?}");
    };
    assert_eq!((hits.len(), hits[0].position, hits[0].folded), (1, 3, true));
    assert!(v.all_hits_folded());

    // 期待した文書 X は文脈に無い → 生成の失敗にしない（検索側の段へ）。
    assert_eq!(
        diagnose(c.clone(), file(fx).to_vec()).await.unwrap(),
        Some(GenerationVerdict::NotInContext)
    );

    // 同じテナントの他人・別テナントは、この回答の控えで判定できない（チャンクの存否を問えない）。
    let mallory = user(&tenant, "mallory");
    let r = diagnose(mallory, file(fb).to_vec()).await;
    assert!(!matches!(r, Ok(Some(_))), "他人は判定できない: {r:?}");
    let other = ctx(&format!("t-{}", Uuid::new_v4().simple()));
    let r = diagnose(other, file(fb).to_vec()).await;
    assert!(!matches!(r, Ok(Some(_))), "別テナントは判定できない: {r:?}");

    // A を版 2 で再索引する（rag_chunk の行が新しい ID に置き換わる）→ 当時の A のチャンク 2 件が消える。
    let a2 = index(&pool, &c, fa, 2, 2).await;
    assert!(a2.iter().all(|n| a.iter().all(|o| o.id != n.id)));
    let left: i64 =
        sqlx::query_scalar("select count(*) from rag_chunk where tenant_id = $1 and id = any($2)")
            .bind(&tenant)
            .bind(vec![a[0].id, a[1].id])
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0, "再索引で当時のチャンクは消えていること");
    assert_eq!(
        diagnose(c.clone(), file(fb).to_vec()).await.unwrap(),
        Some(GenerationVerdict::Unreproducible {
            missing_chunks: 2,
            total_chunks: 3,
        })
    );

    // 控えの無い回答（この機能より前など）は None。
    assert_eq!(
        store
            .diagnose_generation(&c, thread, Uuid::new_v4(), &file(fb), None)
            .await
            .unwrap(),
        None
    );
}
