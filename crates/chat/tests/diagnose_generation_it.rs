//! 誤答診断の「生成」の段（`ChatStore::diagnose_generation`・#52 の 2/3）の結合テスト。
//!
//! 実際に `rag_chunk` へチャンクを入れ（`rag::store::replace_chunks`）、文脈の控えと突き合わせる。
//!
//! - 期待した文書が控えにあり、チャンクも残っている → 生成の失敗（位置つき）。
//! - 期待した文書が控えに無い → 生成の失敗にしない。
//! - 再索引（同じノードを新しい版で `replace_chunks`）で当時のチャンクが消えた → 再現不可。
//! - 生存確認は tenant_id で絞る（別テナントの文脈からは、同じ ID の行も残っていない扱い）。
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
use chat::store::{ContextSnapshot, SnapshotEntry};
use chat::ChatStore;
use rag::types::{Chunk, ChunkKind};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// 生存確認は authz を引かない（控えの読み出しは呼び出し側の責務）。
struct DenyAll;

#[async_trait]
impl AuthzClient for DenyAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(false)
    }
    async fn write_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(false)
    }
    async fn delete_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(false)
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

fn snapshot(entries: Vec<SnapshotEntry>) -> ContextSnapshot {
    ContextSnapshot {
        thread_id: Uuid::new_v4(),
        message_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
        entries,
        truncated_count: 0,
        created_at: chrono::Utc::now(),
    }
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

#[tokio::test]
async fn generation_failure_not_in_context_and_unreproducible_after_reindex() {
    let Some(pool) = setup().await else { return };
    let store = ChatStore::connect(pool.clone(), Arc::new(DenyAll), None)
        .await
        .unwrap();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let c = ctx(&tenant);
    let (fa, fb, fx) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let a = index(&pool, &c, fa, 1, 2).await;
    let b = index(&pool, &c, fb, 1, 1).await;
    // 当時の文脈: A#0（1 回目）・B#0（1 回目）・A#1（2 回目・切られた）。
    let snap = snapshot(vec![
        entry(&a[0], fa, 1, 1, false),
        entry(&b[0], fb, 2, 1, false),
        entry(&a[1], fa, 3, 2, true),
    ]);
    let expect_b = [ExpectedDocument {
        file_id: fb.to_string(),
        chunk_id: None,
    }];

    // 期待した文書 B は 2 番目 / 全 3 件に入っていた → 生成の失敗（位置つき）。
    let v = store
        .diagnose_generation(&c, &snap, &expect_b)
        .await
        .unwrap();
    let GenerationVerdict::GenerationFailure { hits, total } = &v else {
        panic!("生成の失敗になること: {v:?}");
    };
    assert_eq!(*total, 3);
    assert_eq!(hits.len(), 1);
    assert_eq!(
        (hits[0].chunk_id.as_str(), hits[0].position, hits[0].folded),
        (b[0].id.to_string().as_str(), 2, false)
    );

    // 期待した文書 X は文脈に無い → 生成の失敗にしない（検索側の段へ）。
    let expect_x = [ExpectedDocument {
        file_id: fx.to_string(),
        chunk_id: None,
    }];
    assert_eq!(
        store
            .diagnose_generation(&c, &snap, &expect_x)
            .await
            .unwrap(),
        GenerationVerdict::NotInContext
    );

    // 期待したチャンク A#1 は 3 番目に入ったが文脈長で切られていた → 生成の失敗にしない。
    let expect_a1 = [ExpectedDocument {
        file_id: fa.to_string(),
        chunk_id: Some(a[1].id.to_string()),
    }];
    let v = store
        .diagnose_generation(&c, &snap, &expect_a1)
        .await
        .unwrap();
    let GenerationVerdict::TruncatedInContext { hits, total } = &v else {
        panic!("切られていた一致は生成の失敗にしないこと: {v:?}");
    };
    assert_eq!(
        (*total, hits.len(), hits[0].position, hits[0].folded),
        (3, 1, 3, true)
    );

    // 別テナントからは同じ ID の行も残っていない扱い（tenant_id で絞る）。
    let other = ctx(&format!("t-{}", Uuid::new_v4().simple()));
    assert_eq!(
        store
            .diagnose_generation(&other, &snap, &expect_b)
            .await
            .unwrap(),
        GenerationVerdict::Unreproducible {
            missing_chunks: 3,
            total_chunks: 3,
        }
    );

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
        store
            .diagnose_generation(&c, &snap, &expect_b)
            .await
            .unwrap(),
        GenerationVerdict::Unreproducible {
            missing_chunks: 2,
            total_chunks: 3,
        }
    );

    // 控えが空なら DB を引かずに「文脈に無い」。
    assert_eq!(
        store
            .diagnose_generation(&c, &snapshot(vec![]), &expect_b)
            .await
            .unwrap(),
        GenerationVerdict::NotInContext
    );
}
