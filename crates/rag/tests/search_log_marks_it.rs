//! 回答ごとの自動の信号（`rag_search_log` の `search_round`・`uncited`・migration 0127）の結合テスト。
//!
//! 実 Postgres のみ必要（`STORAGE_TEST_DATABASE_URL`・未設定なら skip）。
//!
//! 検証:
//! - 引用 0 件の回答で、その回答の検索（0 件の検索も）に「引用されなかった」が付く
//! - doc_search を 2 回呼んだ回答で、2 回目に「検索し直し」（search_round = 2）が付く
//! - 引用された検索には「引用されなかった」が付かない
//! - 停止した回答は回の番号だけ付き、「引用されなかった」は判定しない（NULL）
//! - 回答のための検索でない行・他の回答・他テナント・他 org・他人の行には触らない
//! - 印付けは記録の書き込みと同じ係が順に処理する（記録の直後に積んでも取りこぼさない）

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic
)]

mod common;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use authz::AuthContext;
use common::{test_ctx, test_ctx_org};
use rag::{
    AnswerMarks, SearchCaller, SearchDebug, SearchLog, SearchLogEntry, SearchMode, ZeroReason,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// (返したチャンク, search_round, uncited)。
type RoundRow = (Vec<Uuid>, Option<i32>, Option<bool>);

async fn pool() -> Option<PgPool> {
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

fn tenant() -> String {
    format!("t-{}", Uuid::new_v4().simple())
}

/// 回答 `message` のための検索 1 回分の記録（`chunks` を返した）。
fn entry(message: Uuid, caller: SearchCaller, chunks: &[Uuid]) -> SearchLogEntry {
    SearchLogEntry {
        trace_id: Some(Uuid::new_v4().simple().to_string()),
        thread_id: Some(Uuid::new_v4()),
        message_id: Some(message),
        caller,
        mode: SearchMode::Hybrid,
        scoped: false,
        top_k: 5,
        debug: SearchDebug::default(),
        results: chunks.iter().map(|c| (Uuid::new_v4(), *c)).collect(),
        zero_reason: chunks.is_empty().then_some(ZeroReason::NoCandidates),
        // 開始時刻は付けない（回は記録した順）。µs 差の開始時刻は DB の時計へ換算する際の
        // 揺れで前後し得るので、開始順は専用のテストで十分離した時刻を使って確かめる。
        started: None,
    }
}

/// (caller, search_round, uncited, 返した件数) を検索した順に読む。
async fn marks(
    pool: &PgPool,
    ctx: &AuthContext,
    message: Uuid,
) -> Vec<(String, Option<i32>, Option<bool>, i32)> {
    let mut tx = storage::db_tenant::begin_tenant_tx(pool, ctx.tenant())
        .await
        .unwrap();
    let rows = sqlx::query_as(
        "select caller, search_round, uncited, returned from rag_search_log \
         where tenant_id = $1 and org = $2 and principal = $3 and message_id = $4 \
         order by created_at, id",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&ctx.principal().id)
    .bind(message)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows
}

/// 書き込み係が印を付け終わるまで待つ（回の番号は全行に付く）。
async fn wait_marked(
    pool: &PgPool,
    ctx: &AuthContext,
    message: Uuid,
    rows: usize,
) -> Vec<(String, Option<i32>, Option<bool>, i32)> {
    for _ in 0..100 {
        let got = marks(pool, ctx, message).await;
        let searches = got
            .iter()
            .filter(|r| r.0 == "doc_search" || r.0 == "classic_rag")
            .count();
        if got.len() == rows && got.iter().filter(|r| r.1.is_some()).count() == searches {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("印が付かなかった: {:?}", marks(pool, ctx, message).await);
}

#[tokio::test]
async fn second_doc_search_is_a_retry_and_only_the_cited_search_is_not_uncited() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());

    // 記録の直後に印付けを積む（書き込み係が順に処理するので、印付けの時点で行がある）。
    assert!(log.spawn_write(&ctx, entry(message, SearchCaller::DocSearch, &[first])));
    assert!(log.spawn_write(&ctx, entry(message, SearchCaller::DocSearch, &[second])));
    assert!(log.spawn_mark(
        &ctx,
        AnswerMarks {
            message_id: message,
            cited_chunks: Some([second].into_iter().collect()),
            since: None,
        },
    ));

    let got = wait_marked(&pool, &ctx, message, 2).await;
    assert_eq!(
        got,
        vec![
            ("doc_search".into(), Some(1), Some(true), 1),
            ("doc_search".into(), Some(2), Some(false), 1),
        ],
        "1 回目は引用されず、2 回目（検索し直し）は引用された"
    );
}

#[tokio::test]
async fn rounds_follow_the_start_order_even_if_searches_finish_out_of_order() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    let (early, late) = (Uuid::new_v4(), Uuid::new_v4());
    let now = Instant::now();

    // 並列の doc_search: 後から始めた検索（late）が先に終わって先に記録される。
    let mut first_written = entry(message, SearchCaller::DocSearch, &[late]);
    first_written.started = Some(now - Duration::from_millis(500));
    let mut second_written = entry(message, SearchCaller::DocSearch, &[early]);
    second_written.started = Some(now - Duration::from_secs(2));
    log.write(&ctx, &first_written).await.unwrap();
    log.write(&ctx, &second_written).await.unwrap();

    log.mark_answer(
        &ctx,
        &AnswerMarks {
            message_id: message,
            cited_chunks: Some([early].into_iter().collect()),
            since: None,
        },
    )
    .await
    .unwrap();
    let mut tx = storage::db_tenant::begin_tenant_tx(&pool, ctx.tenant())
        .await
        .unwrap();
    let rounds: Vec<RoundRow> = sqlx::query_as(
        "select result_chunk_ids, search_round, uncited from rag_search_log \
         where tenant_id = $1 and message_id = $2 order by search_round",
    )
    .bind(ctx.tenant_id())
    .bind(message)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        rounds,
        vec![
            (vec![early], Some(1), Some(false)),
            (vec![late], Some(2), Some(true)),
        ],
        "先に始めた検索が 1 回目（記録された順ではない）"
    );
}

#[tokio::test]
async fn searches_of_a_discarded_attempt_are_not_counted() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    let now = Instant::now();

    // 失敗して捨てた試行の検索（作り直した試行の開始より前に始めた）。
    let mut discarded = entry(message, SearchCaller::DocSearch, &[Uuid::new_v4()]);
    discarded.started = Some(now - Duration::from_secs(5));
    log.write(&ctx, &discarded).await.unwrap();
    // 作り直した試行の検索。
    let mut kept = entry(message, SearchCaller::DocSearch, &[Uuid::new_v4()]);
    kept.started = Some(now - Duration::from_secs(1));
    log.write(&ctx, &kept).await.unwrap();

    let n = log
        .mark_answer(
            &ctx,
            &AnswerMarks {
                message_id: message,
                cited_chunks: Some(HashSet::new()),
                since: Some(now - Duration::from_secs(3)),
            },
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "作り直した試行の検索だけ");
    assert_eq!(
        marks(&pool, &ctx, message).await,
        vec![
            ("doc_search".into(), None, None, 1),
            ("doc_search".into(), Some(1), Some(true), 1),
        ],
        "捨てた試行の検索は回に数えない（作り直した試行の最初の検索が 1 回目）"
    );
}

#[tokio::test]
async fn answer_without_citations_marks_its_searches_uncited() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    log.write(
        &ctx,
        &entry(message, SearchCaller::ClassicRag, &[Uuid::new_v4()]),
    )
    .await
    .unwrap();
    // 0 件の検索も「引用されなかった」（返したものが無い）。
    log.write(&ctx, &entry(message, SearchCaller::DocSearch, &[]))
        .await
        .unwrap();

    let n = log
        .mark_answer(
            &ctx,
            &AnswerMarks {
                message_id: message,
                cited_chunks: Some(HashSet::new()),
                since: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(
        marks(&pool, &ctx, message).await,
        vec![
            ("classic_rag".into(), Some(1), Some(true), 1),
            ("doc_search".into(), Some(2), Some(true), 0),
        ]
    );
}

#[tokio::test]
async fn interrupted_answer_gets_rounds_but_no_uncited_judgement() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    for _ in 0..2 {
        log.write(
            &ctx,
            &entry(message, SearchCaller::DocSearch, &[Uuid::new_v4()]),
        )
        .await
        .unwrap();
    }
    log.mark_answer(
        &ctx,
        &AnswerMarks {
            message_id: message,
            cited_chunks: None,
            since: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        marks(&pool, &ctx, message).await,
        vec![
            ("doc_search".into(), Some(1), None, 1),
            ("doc_search".into(), Some(2), None, 1),
        ]
    );
    // 検索の無い回答の印付けは何もしない（失敗もしない）。
    let n = log
        .mark_answer(
            &ctx,
            &AnswerMarks {
                message_id: Uuid::new_v4(),
                cited_chunks: Some(HashSet::new()),
                since: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn marks_stay_inside_the_answer_tenant_org_and_principal() {
    let Some(pool) = pool().await else { return };
    let t = tenant();
    let ctx = test_ctx(&t, "alice");
    let other_org = test_ctx_org(&t, "alice", "other-org");
    let other_user = test_ctx(&t, "bob");
    let other_tenant = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let message = Uuid::new_v4();
    let chunk = Uuid::new_v4();

    log.write(&ctx, &entry(message, SearchCaller::DocSearch, &[chunk]))
        .await
        .unwrap();
    // 同じ回答 id でも、回答のための検索でない行は数えない。
    log.write(&ctx, &entry(message, SearchCaller::Api, &[chunk]))
        .await
        .unwrap();
    // 別の回答の行。
    let other_message = Uuid::new_v4();
    log.write(
        &ctx,
        &entry(other_message, SearchCaller::DocSearch, &[chunk]),
    )
    .await
    .unwrap();
    // 同じ回答 id を名乗る、他 org・他人・他テナントの行。
    for c in [&other_org, &other_user, &other_tenant] {
        log.write(c, &entry(message, SearchCaller::DocSearch, &[chunk]))
            .await
            .unwrap();
    }

    let n = log
        .mark_answer(
            &ctx,
            &AnswerMarks {
                message_id: message,
                cited_chunks: Some(HashSet::new()),
                since: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "本人のその回答の検索 1 行だけ");
    assert_eq!(
        marks(&pool, &ctx, message).await,
        vec![
            ("doc_search".into(), Some(1), Some(true), 1),
            ("api".into(), None, None, 1),
        ]
    );
    assert_eq!(
        marks(&pool, &ctx, other_message).await,
        vec![("doc_search".into(), None, None, 1)]
    );
    for c in [&other_org, &other_user, &other_tenant] {
        assert_eq!(
            marks(&pool, c, message).await,
            vec![("doc_search".into(), None, None, 1)]
        );
    }
}

#[tokio::test]
async fn marks_require_an_answer_id() {
    let Some(pool) = pool().await else { return };
    let ctx = test_ctx(&tenant(), "alice");
    let log = SearchLog::new(pool.clone());
    let mut e = entry(Uuid::new_v4(), SearchCaller::Api, &[]);
    e.message_id = None;
    let trace = e.trace_id.clone().unwrap();
    log.write(&ctx, &e).await.unwrap();
    let mut tx = storage::db_tenant::begin_tenant_tx(&pool, ctx.tenant())
        .await
        .unwrap();
    let err = sqlx::query("update rag_search_log set search_round = 1 where trace_id = $1")
        .bind(&trace)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("rag_search_log_marks_need_answer"),
        "{err}"
    );
}
