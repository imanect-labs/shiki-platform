//! 版ごとの解析品質（`rag_parse_quality`・#44）の保存・上書き・削除の結合テスト。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行し、未設定なら early-return で
//! スキップする。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic,
    clippy::print_stderr
)]

use authz::{AuthContext, Principal};
use rag::quality::{QualitySignal, VersionQuality};
use rag::store;
use rag::types::{Chunk, ChunkKind, ParseQuality, ParserKind};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

fn auth(tenant: &str) -> AuthContext {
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
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
    Some(pool)
}

fn leaf(node: Uuid, ordinal: i32, content: &str) -> Chunk {
    Chunk {
        id: Uuid::new_v5(&node, &ordinal.to_le_bytes()),
        parent_id: None,
        kind: ChunkKind::Leaf,
        ordinal,
        page: None,
        heading_path: vec!["社外秘の章".into()],
        content: content.into(),
        anchor: None,
        quote_prefix: String::new(),
        quote_suffix: String::new(),
        boxes: Vec::new(),
    }
}

fn quality(node: Uuid, tables_without_cells: u32) -> VersionQuality {
    let parse = ParseQuality {
        parser: ParserKind::Docling,
        page_count: 2,
        pages_with_text: 2,
        heading_count: 1,
        table_count: 1,
        tables_without_cells,
        ..ParseQuality::default()
    };
    VersionQuality::new(
        Some(parse),
        &[leaf(node, 0, &"社外秘の本文".repeat(20))],
        600,
    )
}

/// 版の取り込み（チャンクの差し替え＋品質の upsert を同じトランザクションで）。
/// indexer が呼ぶのと同じ `replace_chunks_with_quality` を通す。
async fn ingest(
    pool: &PgPool,
    ctx: &AuthContext,
    node: Uuid,
    version: i64,
    q: &VersionQuality,
    signals: &[QualitySignal],
) {
    let chunks = [leaf(node, 0, &"社外秘の本文".repeat(20))];
    store::replace_chunks_with_quality(
        pool,
        ctx,
        node,
        version,
        &chunks,
        &[],
        &["tag".to_string()],
        "m",
        Some((q, signals)),
    )
    .await
    .unwrap();
}

async fn save(pool: &PgPool, ctx: &AuthContext, node: Uuid, version: i64, q: &VersionQuality) {
    ingest(pool, ctx, node, version, q, &q.signals()).await;
}

/// 取り込み（チャンクの差し替えと同じ経路）で版ごとに 1 行保存され、同じ版の再取り込みは
/// 上書きになり、ノードの削除で全版が消える。
#[tokio::test]
async fn parse_quality_is_kept_per_version_overwritten_and_deleted() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ctx = auth(&tenant);
    let other = auth(&format!("t-{}", Uuid::new_v4().simple()));
    let node = Uuid::new_v4();

    // 版 1: 表のセルが取れなかった。版 2: 問題なし。
    save(&pool, &ctx, node, 1, &quality(node, 1)).await;
    save(&pool, &ctx, node, 2, &quality(node, 0)).await;
    // 別テナントの同じ node_id は混ざらない（chunk_id が衝突しないよう別ノードの行で確かめる）。
    let other_node = Uuid::new_v4();
    save(&pool, &other, other_node, 1, &quality(other_node, 0)).await;

    let v1 = store::parse_quality(&pool, &ctx, node, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.signals, vec!["table_structure_lost".to_string()]);
    assert_eq!(v1.metrics["parse"]["tables_without_cells"], 1);
    assert_eq!(v1.metrics["chunks"]["count"], 1);
    assert_eq!(v1.metrics["chunks"]["max"], 120);
    // 保存した行に本文・見出しは入らない。
    let raw = v1.metrics.to_string();
    assert!(!raw.contains("社外秘"), "metrics に本文が入った: {raw}");

    let v2 = store::parse_quality(&pool, &ctx, node, 2)
        .await
        .unwrap()
        .unwrap();
    assert!(v2.signals.is_empty());
    assert!(
        store::parse_quality(&pool, &other, node, 1)
            .await
            .unwrap()
            .is_none(),
        "別テナントから見えた"
    );

    // 同じ版の再取り込み（チャンクの差し替えごと）: 主キーで上書き（行は増えない）。
    save(&pool, &ctx, node, 1, &quality(node, 0)).await;
    let chunk_rows: i64 = sqlx::query_scalar(
        "select count(*) from rag_chunk where tenant_id = $1 and node_id = $2 and version = 1",
    )
    .bind(&tenant)
    .bind(node)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(chunk_rows, 1, "再取り込みでチャンクも差し替わる");
    let v1 = store::parse_quality(&pool, &ctx, node, 1)
        .await
        .unwrap()
        .unwrap();
    assert!(v1.signals.is_empty());
    assert_eq!(v1.metrics["parse"]["tables_without_cells"], 0);
    let rows: i64 = sqlx::query_scalar(
        "select count(*) from rag_parse_quality where tenant_id = $1 and node_id = $2",
    )
    .bind(&tenant)
    .bind(node)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 2);

    // ノードの削除（rag の delete）で全版が消え、別テナントの行は残る。
    store::delete_node(&pool, &ctx, node).await.unwrap();
    assert!(store::parse_quality(&pool, &ctx, node, 1)
        .await
        .unwrap()
        .is_none());
    assert!(store::parse_quality(&pool, &ctx, node, 2)
        .await
        .unwrap()
        .is_none());
    assert!(store::parse_quality(&pool, &other, other_node, 1)
        .await
        .unwrap()
        .is_some());
    store::delete_node(&pool, &other, other_node).await.unwrap();
}

/// 信号の列は固定の語彙だけを受け付ける（Rust の語彙と DB の CHECK がずれていない）。
#[tokio::test]
async fn every_signal_is_accepted_and_unknown_ones_are_rejected() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ctx = auth(&tenant);
    let node = Uuid::new_v4();
    let q = quality(node, 0);
    ingest(&pool, &ctx, node, 1, &q, &QualitySignal::ALL).await;
    let row = store::parse_quality(&pool, &ctx, node, 1)
        .await
        .unwrap()
        .unwrap();
    let expected: Vec<String> = QualitySignal::ALL
        .iter()
        .map(|s| s.as_str().to_string())
        .collect();
    assert_eq!(row.signals, expected);

    let err = sqlx::query(
        "insert into rag_parse_quality (tenant_id, node_id, version, metrics, signals) \
         values ($1, $2, 2, '{}', array['本文の断片'])",
    )
    .bind(&tenant)
    .bind(node)
    .execute(&pool)
    .await
    .expect_err("語彙に無い信号は CHECK で弾く");
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23514")
    );
    store::delete_node(&pool, &ctx, node).await.unwrap();
}

/// 品質の行はチャンクと同じトランザクションで書かれる: チャンクの書き込みが失敗したら品質の行も残らず、
/// 成功したら両方が入る。
#[tokio::test]
async fn parse_quality_is_written_atomically_with_chunks() {
    let Some(pool) = setup().await else { return };
    let tenant_a = format!("t-{}", Uuid::new_v4().simple());
    let tenant_b = format!("t-{}", Uuid::new_v4().simple());
    let (a, b) = (auth(&tenant_a), auth(&tenant_b));
    let node = Uuid::new_v4();
    let chunks = vec![leaf(node, 0, &"本文".repeat(30))];
    let q = quality(node, 1);
    let signals = q.signals();

    store::replace_chunks_with_quality(
        &pool,
        &a,
        node,
        1,
        &chunks,
        &[],
        &["tag".to_string()],
        "m",
        Some((&q, &signals)),
    )
    .await
    .unwrap();
    let row = store::parse_quality(&pool, &a, node, 1)
        .await
        .unwrap()
        .expect("チャンクと一緒に品質の行が入る");
    assert_eq!(row.signals, vec!["table_structure_lost".to_string()]);

    // 別テナントが同じ chunk_id を書こうとするとチャンクの書き込みが失敗する（ChunkIdConflict）。
    // そのとき品質の行も入らない（同じトランザクションでロールバック）。
    let err = store::replace_chunks_with_quality(
        &pool,
        &b,
        node,
        1,
        &chunks,
        &[],
        &["tag".to_string()],
        "m",
        Some((&q, &signals)),
    )
    .await
    .expect_err("chunk_id の衝突で失敗する");
    assert!(
        matches!(err, rag::RagError::ChunkIdConflict { .. }),
        "{err:?}"
    );
    assert!(
        store::parse_quality(&pool, &b, node, 1)
            .await
            .unwrap()
            .is_none(),
        "チャンクが失敗したのに品質の行だけ残った"
    );

    store::delete_node(&pool, &a, node).await.unwrap();
    assert!(store::parse_quality(&pool, &a, node, 1)
        .await
        .unwrap()
        .is_none());
}
