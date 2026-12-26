//! outbox の GC と配送記録の並行性・保持期間（data-platform §9.2・Phase 15 Task 15.6 の追補）。
//!
//! 検証:
//! - GC（本番入口 `gc_delivered_registered`）は、ロック待ちの間にコミットした新規登録も
//!   「配送を待つべきコンシューマ」に数える（登録済みコンシューマの未配送イベントを消さない）。
//! - 配送の記録（`mark_delivered` / `mark_delivered_seq`）は、並行 GC が消している最中のイベントで
//!   FK 違反を起こしてバッチ全体を巻き戻さず、残ったイベントだけを記録する（番号に穴を空けない）。
//! - 購読ストリームの台帳行が保持期間（`retain_until`）内の行は、全コンシューマが配送済みでも GC しない。
//! - 購読ストリームの配信位置は consumer ごとに穴の無い連番で、並行の採番でも重複・欠落しない（共有の
//!   データベースでは、ほかのテストの登録と GC がまだ採番していない event を消すので、ここで流す）。
//! - RAG（`processed_at` の ack コンシューマ）が登録されていない配備では、登録済みの全台帳コンシューマへ
//!   配送済み・保持期間外の行を `processed_at` に依らず GC する（3 回目の検証 3-D-1）。未配送・保持期間内の
//!   行は残す。登録されていれば従来どおり `processed_at` を待つ。滞留の原因は先頭の行で判定する。
//!
//! 並行性はロック待ちの順序を作って決定的に再現する。どれも表全体を対象に GC を回すので、他テストの
//! 行や登録（明示集合での GC を含む）と干渉しないよう、**テストごとに専用のデータベース**を作って使う。
//! `STORAGE_TEST_DATABASE_URL` 未設定ならスキップ（他の結合テストと同じ env ゲート）。

// テストコード: pedantic/安全系 lint は本番コードのみ厳格化する方針のため許容する。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::time::{Duration, Instant};

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgPool};
use storage::event::{
    claim_undelivered, claim_undelivered_after, gc_delivered_registered, mark_delivered,
    mark_delivered_seq, mark_processed, outbox_backlog, register_ack_consumer, register_consumer,
    ClaimLock, RAG_ACK_CONSUMER,
};
use uuid::Uuid;

/// テスト専用のデータベース（マイグレーション済み）。最後に [`IsolatedDb::drop_db`] で消す。
struct IsolatedDb {
    admin: PgPool,
    name: String,
    pool: PgPool,
}

impl IsolatedDb {
    async fn create() -> Option<Self> {
        let Ok(base) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return None;
        };
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect(&base)
            .await
            .expect("connect");
        let name = format!("shiki_outbox_gc_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .expect("create database");
        // 接続先・認証・TLS などの設定は元の URL のまま、DB 名だけを差し替える。
        let options: PgConnectOptions = base.parse().expect("db url");
        let pool = PgPoolOptions::new()
            .max_connections(6)
            .connect_with(options.database(&name))
            .await
            .expect("connect isolated");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("migrate");
        Some(Self { admin, name, pool })
    }

    async fn drop_db(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&self.admin)
            .await
            .expect("drop database");
    }
}

async fn insert_event(pool: &PgPool, tenant: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO storage_event_outbox (org, tenant_id, node_id, version, op, actor, payload) \
         VALUES ('acme', $1, $2, 1, 'create', 'tester', '{}'::jsonb) RETURNING id",
    )
    .bind(tenant)
    .bind(Uuid::new_v4())
    .fetch_one(pool)
    .await
    .expect("insert event")
}

async fn event_exists(pool: &PgPool, id: i64) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM storage_event_outbox WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("exists")
}

/// バックエンド `pid` がロック待ちに入るまで待つ（並行の順序を決定的にするため）。
async fn wait_until_blocked(pool: &PgPool, pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: Option<String> =
            sqlx::query_scalar("SELECT wait_event_type FROM pg_stat_activity WHERE pid = $1")
                .bind(pid)
                .fetch_optional(pool)
                .await
                .expect("pg_stat_activity")
                .flatten();
        if waiting.as_deref() == Some("Lock") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "pid {pid} がロック待ちに入らない"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn backend_pid(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .expect("pid")
}

/// GC がロックを待つ間にコミットした新規登録は、GC の判定集合に入る。
///
/// 集合をロックの前に読むと、新規登録を落として「登録より後に到着し、既存コンシューマだけが
/// 配送済みのイベント」を消してしまう（新規コンシューマはそのイベントを永久に受け取れない）。
#[tokio::test]
async fn registered_gc_counts_a_registration_it_waited_for() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let existing = "race-existing";
    let newcomer = "race-newcomer";
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, existing).await.unwrap();
        tx.commit().await.unwrap();
    }
    // 新規登録が fast-forward を終え、コミット前（GC との相互排除のロックを保持中）。
    let mut registering = pool.begin().await.unwrap();
    register_consumer(&mut registering, newcomer).await.unwrap();
    // GC はロック待ちに入る。
    let mut gc_conn = pool.acquire().await.unwrap();
    let gc_pid = backend_pid(&mut gc_conn).await;
    let gc = tokio::spawn(async move {
        let mut tx = gc_conn.begin().await.unwrap();
        let n = gc_delivered_registered(&mut tx, 1_000).await.unwrap();
        tx.commit().await.unwrap();
        n
    });
    wait_until_blocked(&pool, gc_pid).await;
    // 登録の fast-forward より後に到着したイベント: 既存コンシューマは配送済み・RAG も ack 済み。
    // 新規コンシューマはまだ配送していない。
    let event = insert_event(&pool, &tenant).await;
    {
        let mut tx = pool.begin().await.unwrap();
        mark_processed(&mut tx, &[event]).await.unwrap();
        mark_delivered(&mut tx, existing, &[event]).await.unwrap();
        tx.commit().await.unwrap();
    }
    registering.commit().await.unwrap();
    gc.await.unwrap();
    assert!(
        event_exists(&pool, event).await,
        "登録済みコンシューマ（ロック待ちの間に登録）が未配送のイベントは GC しない"
    );
    // 新規コンシューマはそのイベントを受け取れる。
    let mut tx = pool.begin().await.unwrap();
    let got: Vec<i64> = claim_undelivered(&mut tx, newcomer, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    tx.rollback().await.unwrap();
    assert_eq!(got, vec![event]);
    drop(pool);
    db.drop_db().await;
}

/// 配送の記録は、並行 GC が消している最中のイベントで FK 違反にならず、残りを記録する。
///
/// READ COMMITTED の `INSERT` は文のスナップショットで見えた行を、FK 検査の時点で消されていると
/// FK 違反で落ちる（バッチ全体が巻き戻り、同じバッチの他イベントの採番も失われる）。
#[tokio::test]
async fn delivery_marks_skip_an_event_deleted_concurrently() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let stream = "race-stream:table";
    let ledger = "race-ledger";
    for seq_path in [true, false] {
        let gone = insert_event(&pool, &tenant).await;
        let live = insert_event(&pool, &tenant).await;
        // GC 役: 行を消してコミット前（行ロックを保持中）。
        let mut deleting = pool.begin().await.unwrap();
        sqlx::query("DELETE FROM storage_event_outbox WHERE id = $1")
            .bind(gone)
            .execute(&mut *deleting)
            .await
            .unwrap();
        let mut relay_conn = pool.acquire().await.unwrap();
        let relay_pid = backend_pid(&mut relay_conn).await;
        let tenant2 = tenant.clone();
        let relay = tokio::spawn(async move {
            let mut tx = relay_conn.begin().await.unwrap();
            let got = if seq_path {
                mark_delivered_seq(
                    &mut tx,
                    stream,
                    &tenant2,
                    &[gone, live],
                    Duration::from_secs(3600),
                )
                .await
                .map(|v| v.into_iter().map(|(id, _)| id).collect::<Vec<_>>())
            } else {
                mark_delivered(&mut tx, ledger, &[gone, live])
                    .await
                    .map(|()| Vec::new())
            };
            tx.commit().await.unwrap();
            got
        });
        wait_until_blocked(&pool, relay_pid).await;
        deleting.commit().await.unwrap();
        let got = relay
            .await
            .unwrap()
            .unwrap_or_else(|e| panic!("消えたイベントで落ちない（seq_path={seq_path}）: {e}"));
        let consumer = if seq_path { stream } else { ledger };
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(
            "SELECT event_id, delivery_seq FROM outbox_delivery WHERE consumer = $1 \
             AND event_id = ANY($2) ORDER BY event_id",
        )
        .bind(consumer)
        .bind(vec![gone, live])
        .fetch_all(&pool)
        .await
        .unwrap();
        if seq_path {
            assert_eq!(got, vec![live], "残ったイベントだけに番号を払う");
            // 番号は残った分だけ（穴を空けない）: このストリームの最初の 1 件。
            assert_eq!(rows, vec![(live, Some(1))]);
            let next: i64 =
                sqlx::query_scalar("SELECT next_seq FROM outbox_delivery_seq WHERE consumer = $1")
                    .bind(stream)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(next, 2, "消えたイベントに番号を払っていない");
        } else {
            assert_eq!(
                rows,
                vec![(live, None)],
                "残ったイベントだけを配送済みにする"
            );
        }
    }
    drop(pool);
    db.drop_db().await;
}

/// 購読ストリームへ採番した台帳行が保持期間内の行は、全コンシューマが配送済み・RAG ack 済みでも
/// GC されない。保持期間を過ぎれば GC される。
#[tokio::test]
async fn stream_rows_within_retention_survive_gc() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ledger = "retention-ledger";
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, ledger).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(insert_event(&pool, &tenant).await);
    }
    {
        let mut tx = pool.begin().await.unwrap();
        mark_delivered_seq(
            &mut tx,
            "retention-stream:table",
            &tenant,
            &ids,
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        mark_delivered(&mut tx, ledger, &ids).await.unwrap();
        mark_processed(&mut tx, &ids).await.unwrap();
        tx.commit().await.unwrap();
    }
    let left = |pool: PgPool, ids: Vec<i64>| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM storage_event_outbox WHERE id = ANY($1)")
            .bind(ids)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let mut conn = pool.acquire().await.unwrap();
    gc_delivered_registered(&mut conn, 1_000).await.unwrap();
    assert_eq!(
        left(pool.clone(), ids.clone()).await,
        5,
        "保持期間内の行は残る"
    );
    sqlx::query(
        "UPDATE outbox_delivery SET retain_until = now() - interval '1 second' \
                 WHERE retain_until IS NOT NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    gc_delivered_registered(&mut conn, 1_000).await.unwrap();
    assert_eq!(
        left(pool.clone(), ids.clone()).await,
        0,
        "保持期間を過ぎた行は GC される"
    );
    drop(conn);
    drop(pool);
    db.drop_db().await;
}

async fn count_left(pool: &PgPool, ids: &[i64]) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM storage_event_outbox WHERE id = ANY($1)")
        .bind(ids)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn gc_all(pool: &PgPool) -> u64 {
    let mut conn = pool.acquire().await.unwrap();
    gc_delivered_registered(&mut conn, 1_000).await.unwrap()
}

/// RAG が無効（ack コンシューマが未登録）の配備: 登録済みの全台帳コンシューマへ配送済みで保持期間を
/// 過ぎた行は、`processed_at` が立っていなくても GC される。1 つでも未配送・保持期間内の行は残る。
///
/// 以前は `processed_at IS NOT NULL` を必須にしていたため、`processed_at` を立てる RAG の relay が
/// いない配備で outbox が 1 行も消えず無制限に増えた（54 万行・974MB）。
#[tokio::test]
async fn gc_without_rag_collects_rows_delivered_to_every_consumer() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let (a, b) = ("ledger-a", "ledger-b");
    for c in [a, b] {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, c).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut delivered = Vec::new();
    for _ in 0..3 {
        delivered.push(insert_event(&pool, &tenant).await);
    }
    let partial = insert_event(&pool, &tenant).await; // b が未配送
    let retained = insert_event(&pool, &tenant).await; // 保持期間内
    let none = insert_event(&pool, &tenant).await; // 誰も配送していない
    {
        let mut tx = pool.begin().await.unwrap();
        // 購読ストリーム（保持期間を過ぎた・過ぎていない）を経由した配送も混ぜる。
        mark_delivered_seq(
            &mut tx,
            "ledger-stream:t",
            &tenant,
            &delivered[..1],
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        mark_delivered_seq(
            &mut tx,
            "ledger-stream:t",
            &tenant,
            &[retained],
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        let mut all_a = delivered.clone();
        all_a.extend([partial, retained]);
        mark_delivered(&mut tx, a, &all_a).await.unwrap();
        let mut all_b = delivered.clone();
        all_b.push(retained);
        mark_delivered(&mut tx, b, &all_b).await.unwrap();
        tx.commit().await.unwrap();
    }
    // 1 件目の保持期間だけを過ぎたことにする。
    sqlx::query(
        "UPDATE outbox_delivery SET retain_until = now() - interval '1 second' \
         WHERE event_id = $1 AND retain_until IS NOT NULL",
    )
    .bind(delivered[0])
    .execute(&pool)
    .await
    .unwrap();
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM storage_event_outbox WHERE processed_at IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(processed, 0, "RAG が無効なので processed_at は誰も立てない");

    assert_eq!(
        gc_all(&pool).await,
        3,
        "全コンシューマへ配送済みの 3 件を GC"
    );
    assert_eq!(count_left(&pool, &delivered).await, 0);
    assert_eq!(
        count_left(&pool, &[partial, retained, none]).await,
        3,
        "未配送・保持期間内・誰も配送していない行は残る"
    );
    let ledger_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox_delivery WHERE event_id = ANY($1)")
            .bind(&delivered)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ledger_rows, 0, "配送台帳も一緒に消える");

    // 先頭の行が消せない理由は「b が未配送」（推測ではなく判定と同じ条件）。
    let mut conn = pool.acquire().await.unwrap();
    let head = outbox_backlog(&mut conn).await.unwrap().head.unwrap();
    assert_eq!(head.event_id, partial);
    assert_eq!(head.undelivered, vec![b.to_string()]);
    assert!(
        head.awaiting_ack.is_empty(),
        "RAG が無効なので ack は待たない"
    );
    assert!(head.retained_until.is_none());
    drop(conn);

    // b が追いつけば消える。保持期間内の行は期間を過ぎるまで残る。
    {
        let mut tx = pool.begin().await.unwrap();
        mark_delivered(&mut tx, b, &[partial]).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(gc_all(&pool).await, 1);
    assert_eq!(count_left(&pool, &[partial]).await, 0);
    let mut conn = pool.acquire().await.unwrap();
    let head = outbox_backlog(&mut conn).await.unwrap().head.unwrap();
    assert_eq!(head.event_id, retained);
    assert!(head.undelivered.is_empty());
    assert!(head.retained_until.is_some(), "保持期間内が原因");
    drop(conn);
    sqlx::query("UPDATE outbox_delivery SET retain_until = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(gc_all(&pool).await, 1);
    assert_eq!(
        count_left(&pool, &[retained, none]).await,
        1,
        "未配送の行は残る"
    );
    drop(pool);
    db.drop_db().await;
}

/// RAG が有効（ack コンシューマが登録済み）の配備: 全台帳コンシューマへ配送済みでも `processed_at` が
/// 立つまで GC しない（従来の挙動）。滞留の原因は ack 待ちとして示す。
#[tokio::test]
async fn gc_with_rag_registered_waits_for_processed_at() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let ledger = "ledger-with-rag";
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, ledger).await.unwrap();
        assert!(register_ack_consumer(&mut tx, RAG_ACK_CONSUMER)
            .await
            .unwrap());
        assert!(
            !register_ack_consumer(&mut tx, RAG_ACK_CONSUMER)
                .await
                .unwrap(),
            "冪等"
        );
        tx.commit().await.unwrap();
    }
    let ids = vec![
        insert_event(&pool, &tenant).await,
        insert_event(&pool, &tenant).await,
    ];
    {
        let mut tx = pool.begin().await.unwrap();
        mark_delivered(&mut tx, ledger, &ids).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(gc_all(&pool).await, 0, "processed_at を待つ");
    assert_eq!(count_left(&pool, &ids).await, 2);
    let mut conn = pool.acquire().await.unwrap();
    let head = outbox_backlog(&mut conn).await.unwrap().head.unwrap();
    assert_eq!(head.awaiting_ack, vec![RAG_ACK_CONSUMER.to_string()]);
    assert!(head.undelivered.is_empty(), "台帳コンシューマは配送済み");
    drop(conn);
    {
        let mut tx = pool.begin().await.unwrap();
        mark_processed(&mut tx, &ids[..1]).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(gc_all(&pool).await, 1, "ack 済みの行だけ消える");
    assert_eq!(count_left(&pool, &ids[1..]).await, 1);
    drop(pool);
    db.drop_db().await;
}

async fn hinted(pool: &PgPool, hints: &storage::event::ClaimHints, consumer: &str) -> Vec<i64> {
    let mut tx = pool.begin().await.unwrap();
    let got: Vec<i64> = storage::event::claim_undelivered_hinted(
        &mut tx,
        hints,
        consumer,
        consumer,
        100,
        ClaimLock::Exclusive,
    )
    .await
    .unwrap()
    .into_iter()
    .map(|e| e.id)
    .collect();
    mark_delivered(&mut tx, consumer, &got).await.unwrap();
    tx.commit().await.unwrap();
    got
}

/// アイドルのコンシューマは outbox を走査しない（3 回目の検証 3-D-1: 各コンシューマが毎秒 outbox 全体を
/// 読んでいた）。新しい書込と、後からコミットした小さい id の行は取りこぼさない。
#[tokio::test]
async fn hinted_claim_skips_scans_when_idle_and_still_sees_late_commits() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let consumer = "hinted";
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, consumer).await.unwrap();
        tx.commit().await.unwrap();
    }
    let hints = storage::event::ClaimHints::default();
    let e1 = insert_event(&pool, &tenant).await;
    assert_eq!(hinted(&pool, &hints, consumer).await, vec![e1]);
    // 空振りが続き、採番が今の値になった時点で実行中だった Tx（共有の PG では他の DB の Tx も含む）が
    // 終われば「全て配送済み」が確かめられ、以後は走査しない。
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(hinted(&pool, &hints, consumer).await.is_empty());
        let probe = {
            let mut conn = pool.acquire().await.unwrap();
            storage::event::claim_probe(&mut conn).await.unwrap()
        };
        assert_eq!(probe.seq, e1);
        if hints.plan(consumer, probe) == storage::event::ClaimPlan::Skip {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "アイドルの間は走査しない（確定しない）"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 小さい id を持ったまま未コミットの書込と、その後にコミットした書込。
    let mut late = pool.begin().await.unwrap();
    let e2: i64 = sqlx::query_scalar(
        "INSERT INTO storage_event_outbox (org, tenant_id, node_id, version, op, actor, payload) \
         VALUES ('acme', $1, $2, 1, 'create', 'tester', '{}'::jsonb) RETURNING id",
    )
    .bind(&tenant)
    .bind(Uuid::new_v4())
    .fetch_one(&mut *late)
    .await
    .unwrap();
    let e3 = insert_event(&pool, &tenant).await;
    assert!(e2 < e3);
    assert_eq!(
        hinted(&pool, &hints, consumer).await,
        vec![e3],
        "新しい書込は次の claim で届く"
    );
    // 未コミットの Tx が残っている間は「全て配送済み」と確定しない。
    assert!(hinted(&pool, &hints, consumer).await.is_empty());
    assert!(hinted(&pool, &hints, consumer).await.is_empty());
    late.commit().await.unwrap();
    assert_eq!(
        hinted(&pool, &hints, consumer).await,
        vec![e2],
        "後からコミットした小さい id の行も届く"
    );
    drop(pool);
    db.drop_db().await;
}

/// 採番行のロックで直列化した claim（[`ClaimLock::Serialized`]）は、他のコンシューマの処理中の行も取れ、
/// 相手にも飛ばさせない。行ロックで排他する claim どうしの二重取得の防止と、処理中の行を GC が消さない
/// ことは保つ（#1613）。直列化した claim どうしは、採番行のロックが先行の Tx の終わりを待つので二重に取らない。
#[tokio::test]
async fn serialized_claims_coexist_with_other_consumers_but_not_with_gc() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let (exclusive, serialized) = ("exclusive", "serialized");
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, exclusive).await.unwrap();
        // 採番行は先に作ってコミットしておく。未作成だと、並行の Tx は行ロックではなく、行を作る INSERT の
        // 一意制約で待ってしまい、`lock_consumer_seq` の `FOR UPDATE` を確かめられない。
        storage::event::lock_consumer_seq(&mut tx, serialized, None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    // id を 1 つ捨てて、走査の下限（`after_id`）を正の値にできるようにする。
    let after_e0: i64 = sqlx::query_scalar("SELECT nextval('storage_event_outbox_id_seq')")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(after_e0 > 0);
    let e1 = insert_event(&pool, &tenant).await;
    let ids = |v: Vec<storage::OutboxEvent>| v.into_iter().map(|e| e.id).collect::<Vec<_>>();
    // 掴む順のどちらでも、走査の下限があっても（溜まっている間のテールからの走査）、直列化した claim と
    // 他のコンシューマの claim は飛ばし合わない。
    for (serialized_first, after) in [(true, 0), (false, 0), (true, after_e0), (false, after_e0)] {
        let lock = ClaimLock::Exclusive;
        let mut s = pool.begin().await.unwrap();
        let mut x = pool.begin().await.unwrap();
        let mut rag = pool.begin().await.unwrap();
        if !serialized_first {
            assert_eq!(
                ids(claim_undelivered_after(&mut x, exclusive, after, 10, lock)
                    .await
                    .unwrap()),
                vec![e1]
            );
        }
        storage::event::lock_consumer_seq(&mut s, serialized, None)
            .await
            .unwrap();
        let got = storage::event::claim_undelivered_after(
            &mut s,
            serialized,
            after,
            10,
            ClaimLock::Serialized,
        )
        .await
        .unwrap();
        assert_eq!(ids(got), vec![e1], "直列化した claim は飛ばさない");
        if serialized_first {
            assert_eq!(
                ids(claim_undelivered_after(&mut x, exclusive, after, 10, lock)
                    .await
                    .unwrap()),
                vec![e1],
                "直列化した claim は他のコンシューマに飛ばさせない"
            );
        }
        // 行ロックで排他する claim どうし（同じコンシューマの並行を含む）は今までどおり飛ばす。
        assert!(
            claim_undelivered_after(&mut rag, exclusive, after, 10, lock)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(storage::event::claim(&mut rag, 10)
            .await
            .unwrap()
            .is_empty());
        for tx in [s, x, rag] {
            tx.rollback().await.unwrap();
        }
    }
    // RAG の relay の claim どうしも二重に取らない。
    let mut a = pool.begin().await.unwrap();
    let mut b = pool.begin().await.unwrap();
    assert_eq!(
        ids(storage::event::claim(&mut a, 10).await.unwrap()),
        vec![e1]
    );
    assert!(storage::event::claim(&mut b, 10).await.unwrap().is_empty());
    a.rollback().await.unwrap();
    b.rollback().await.unwrap();
    // 登録済みの全コンシューマへ配送済み＝GC の対象になっても、処理中の行は消えない。
    {
        let mut tx = pool.begin().await.unwrap();
        mark_delivered(&mut tx, exclusive, &[e1]).await.unwrap();
        tx.commit().await.unwrap();
    }
    let mut s = pool.begin().await.unwrap();
    storage::event::lock_consumer_seq(&mut s, serialized, None)
        .await
        .unwrap();
    let got =
        storage::event::claim_undelivered_after(&mut s, serialized, 0, 10, ClaimLock::Serialized)
            .await
            .unwrap();
    assert_eq!(ids(got), vec![e1]);
    assert_eq!(gc_all(&pool).await, 0, "処理中の行は GC しない");
    // 同じコンシューマの並行のリレーは採番行のロックで待ち、先行の配送記録を見てから claim する。
    let mut s2 = pool.begin().await.unwrap();
    let pid = backend_pid(&mut s2).await;
    let second = tokio::spawn(async move {
        storage::event::lock_consumer_seq(&mut s2, serialized, None)
            .await
            .unwrap();
        let got = storage::event::claim_undelivered_after(
            &mut s2,
            serialized,
            0,
            10,
            ClaimLock::Serialized,
        )
        .await
        .unwrap();
        s2.rollback().await.unwrap();
        got.len()
    });
    wait_until_blocked(&pool, pid).await;
    mark_delivered(&mut s, serialized, &[e1]).await.unwrap();
    s.commit().await.unwrap();
    assert_eq!(second.await.unwrap(), 0, "並行のリレーは二重に取らない");
    assert_eq!(gc_all(&pool).await, 1, "処理が終われば GC する");
    drop(pool);
    db.drop_db().await;
}

/// 別のコンシューマの claim が掴んでいる行を `SKIP LOCKED` で飛ばした空振りでは「全て配送済み」と確定せず、
/// 掴んでいた Tx が終われば次の claim で届く（下限 0 の全走査を待たない）。
///
/// 掴んだ Tx の xid は空振りの材料（前回の `ClaimProbe`）より後に振られるので、xid の推論だけでは確定して
/// しまっていた（record_stream_it の「outbox の採番が収束しない」・#1540）。
///
/// xid の推論が「確定してよい」と言う状態を、ロックを握っている間に必ず作る。同じ PostgreSQL の別の DB で
/// 古い Tx が走っていると `pg_snapshot_xmin` が進まず、実際の材料だけでは確定の条件に届かないまま
/// 成功し得る（確かめたいロックなしの未配送の確認を一度も通らない）。そこで、この `seq` の最初の材料を
/// 「とうに終わった Tx しか無かった時点」（xmin = xmax = 0）として先に与える。以後の実際の材料は必ず
/// `xmin ≥ 0` かつ最初の材料と異なるので、空振りのたびに確定の条件を満たす。
#[tokio::test]
async fn hinted_claim_does_not_settle_past_a_row_another_consumer_holds() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let (other, consumer) = ("holder", "hinted");
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, other).await.unwrap();
        register_consumer(&mut tx, consumer).await.unwrap();
        tx.commit().await.unwrap();
    }
    let hints = storage::event::ClaimHints::default();
    let e1 = insert_event(&pool, &tenant).await;
    let probe_now = || async {
        let mut conn = pool.acquire().await.unwrap();
        storage::event::claim_probe(&mut conn).await.unwrap()
    };
    // もう一方のコンシューマが行を掴む（claim 中の Tx）。
    let mut holder = pool.begin().await.unwrap();
    let got: Vec<i64> = claim_undelivered(&mut holder, other, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(got, vec![e1], "もう一方のコンシューマが行を掴む");
    let first = storage::event::ClaimProbe {
        seq: e1,
        xmin: 0,
        xmax: 0,
    };
    hints.observe(consumer, first, 0, &[], 100);
    for _ in 0..5 {
        let p = probe_now().await;
        assert_eq!(p.seq, e1);
        assert!(p.xmin >= first.xmax && p != first, "確定の条件を満たす");
        assert!(
            hinted(&pool, &hints, consumer).await.is_empty(),
            "掴まれている間は飛ばす"
        );
        assert_ne!(
            hints.plan(consumer, probe_now().await),
            storage::event::ClaimPlan::Skip,
            "飛ばした行が未配送のまま「全て配送済み」と確定しない"
        );
    }
    mark_delivered(&mut holder, other, &[e1]).await.unwrap();
    holder.commit().await.unwrap();
    assert_eq!(
        hinted(&pool, &hints, consumer).await,
        vec![e1],
        "掴んでいた Tx が終われば次の claim で届く"
    );
    // 届いた後は確定の条件を満たす空振りで確定し、走査を止める。
    assert!(hinted(&pool, &hints, consumer).await.is_empty());
    assert!(hinted(&pool, &hints, consumer).await.is_empty());
    assert_eq!(
        hints.plan(consumer, probe_now().await),
        storage::event::ClaimPlan::Skip,
        "配送し終えたら確定する"
    );
    drop(pool);
    db.drop_db().await;
}

/// 飛ばした未配送の行が範囲の先頭側（[`hinted_claim_does_not_settle_past_a_row_another_consumer_holds`]）
/// ではなく、先頭の数十行より後ろにあっても見落とさない（未配送の確認は先頭の一部を見た後、末尾から探す）。
#[tokio::test]
async fn hinted_claim_does_not_settle_past_a_held_row_beyond_the_head() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let (other, consumer) = ("holder", "hinted");
    {
        let mut tx = pool.begin().await.unwrap();
        register_consumer(&mut tx, other).await.unwrap();
        register_consumer(&mut tx, consumer).await.unwrap();
        tx.commit().await.unwrap();
    }
    let hints = storage::event::ClaimHints::default();
    let mut ids = Vec::new();
    for _ in 0..80 {
        ids.push(insert_event(&pool, &tenant).await);
    }
    let last = *ids.last().unwrap();
    // この consumer は最後の 1 行を除いて配送済み。
    {
        let mut tx = pool.begin().await.unwrap();
        mark_delivered(&mut tx, consumer, &ids[..ids.len() - 1])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let mut holder = pool.begin().await.unwrap();
    let got = claim_undelivered(&mut holder, other, 1000).await.unwrap();
    assert!(got.iter().any(|e| e.id == last), "もう一方が最後の行を掴む");
    // 最初の材料を「とうに終わった Tx しか無かった時点」として与える（上のテストと同じ理由）。
    hints.observe(
        consumer,
        storage::event::ClaimProbe {
            seq: last,
            xmin: 0,
            xmax: 0,
        },
        0,
        &[],
        100,
    );
    for _ in 0..3 {
        assert!(hinted(&pool, &hints, consumer).await.is_empty());
        let probe = {
            let mut conn = pool.acquire().await.unwrap();
            storage::event::claim_probe(&mut conn).await.unwrap()
        };
        assert_eq!(probe.seq, last);
        assert_ne!(
            hints.plan(consumer, probe),
            storage::event::ClaimPlan::Skip,
            "先頭より後ろの飛ばした行も見落とさない"
        );
    }
    holder.rollback().await.unwrap();
    assert_eq!(hinted(&pool, &hints, consumer).await, vec![last]);
    drop(pool);
    db.drop_db().await;
}

/// Task 15.6: 購読ストリームの配信位置は consumer ごとに穴のない連番で、並行の採番でも重複・欠落しない。
///
/// 専用のデータベースで流す。共有のデータベースでは、ほかのテストの consumer の登録（outbox の全行を配送済みに
/// 刻む fast-forward）と登録済みの GC が、まだ採番していないこのテストの event を消し、採番の件数が減って落ちる
/// （BUG-159）。本番のストリームは登録済みの台帳 consumer（`data-stream`）の配送として採番するので、GC は採番を
/// 待つ。このテストは台帳 consumer を通さずに採番するため、GC から守られない。
#[tokio::test]
async fn stream_delivery_seq_is_gapless_per_consumer_and_retained() {
    let Some(db) = IsolatedDb::create().await else {
        return;
    };
    let pool = db.pool.clone();
    let tenant = format!("t-{}", Uuid::new_v4());
    let stream_a = format!("test-stream:{}", Uuid::new_v4());
    let stream_b = format!("test-stream:{}", Uuid::new_v4());
    let mut ids = Vec::new();
    for _ in 0..40 {
        ids.push(insert_event(&pool, &tenant).await);
    }
    // 8 本の並行リレーが同じ consumer に採番する（別 consumer へも混ぜる）。
    let mut tasks = Vec::new();
    for (i, chunk) in ids.chunks(5).enumerate() {
        let pool = pool.clone();
        let chunk = chunk.to_vec();
        let consumer = if i % 4 == 3 {
            stream_b.clone()
        } else {
            stream_a.clone()
        };
        let tenant = tenant.clone();
        tasks.push(tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            let got = mark_delivered_seq(
                &mut tx,
                &consumer,
                &tenant,
                &chunk,
                Duration::from_secs(3600),
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            tx.commit().await.unwrap();
            (consumer, got)
        }));
    }
    let mut per: std::collections::HashMap<String, Vec<i64>> = std::collections::HashMap::new();
    for t in tasks {
        let (c, got) = t.await.unwrap();
        per.entry(c)
            .or_default()
            .extend(got.iter().map(|(_, s)| *s));
    }
    for (c, mut seqs) in per {
        seqs.sort_unstable();
        let n = seqs.len() as i64;
        assert_eq!(seqs, (1..=n).collect::<Vec<_>>(), "{c}: 穴なし・重複なし");
        let mut conn = pool.acquire().await.unwrap();
        let b = storage::event::stream_bounds(&mut conn, &c).await.unwrap();
        assert_eq!((b.head, b.floor), (n, Some(1)));
        // 再採番は冪等（同じ event は二度番号を取らない）。
        let again = mark_delivered_seq(&mut conn, &c, &tenant, &ids, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(again.len() as i64, 40 - n, "未採番の分だけ新しく番号を取る");
        let entries = storage::event::stream_entries_after(&mut conn, &c, 0, 1_000)
            .await
            .unwrap();
        assert!(entries.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    }
    // 保持期間内の行が GC されないことは `stream_rows_within_retention_survive_gc` で確かめる。
    drop(pool);
    db.drop_db().await;
}
