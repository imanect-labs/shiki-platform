//! 専用のトランザクションで書く監査が、コミットできたときだけ「記録した」と数えられることの結合テスト（実 Postgres）。
//!
//! `audit_log` にコミットで失敗するトリガを付けるので、テスト専用の DB を使う。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::time::{Duration, Instant};

use sqlx::PgPool;
use storage::audit::{actor_ctx, AuditAction, AuditEntry, AuditRecorder, Decision};
use storage::audit_trail::AuditTrail;

#[path = "../../chat/tests/isolated_db/mod.rs"]
mod isolated_db;

fn entry() -> AuditEntry<'static> {
    AuditEntry {
        action: AuditAction::MeSessionSignOut,
        object_type: "session",
        object_id: "s1",
        decision: Decision::Allow,
        trace_id: None,
        metadata: serde_json::json!({}),
    }
}

#[tokio::test]
async fn a_row_counts_only_after_the_commit() {
    let Some(db) = isolated_db::IsolatedDb::create("shiki_audit_commit").await else {
        return;
    };
    let pool = PgPool::connect(db.url()).await.unwrap();
    let audit = AuditRecorder::new(pool.clone());
    let ctx = actor_ctx("t1", "acme", "alice").unwrap();
    let limit = Duration::from_millis(500);
    let recorded = |trail: &AuditTrail| trail.has(AuditAction::MeSessionSignOut, Decision::Allow);

    let trail = AuditTrail::new();
    let write = trail.scope(audit.record_chained_within(&ctx, entry(), limit));
    write.await.unwrap();
    assert!(recorded(&trail));

    // チェーンのロックが空かなければ、期限で諦める（待ち続けない）。
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('audit_chain:t1|acme', 0))")
        .execute(&mut *holder)
        .await
        .unwrap();
    let trail = AuditTrail::new();
    let started = Instant::now();
    let write = trail.scope(audit.record_chained_within(&ctx, entry(), limit));
    assert!(write.await.is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!recorded(&trail));
    holder.rollback().await.unwrap();

    // INSERT は通り、コミットで失敗する。
    sqlx::raw_sql(
        "CREATE FUNCTION fail_at_commit() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'commit failed'; END $$; \
         CREATE CONSTRAINT TRIGGER fail_at_commit AFTER INSERT ON audit_log \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_at_commit();",
    )
    .execute(&pool)
    .await
    .unwrap();
    for chained in [true, false] {
        let trail = AuditTrail::new();
        let result = if chained {
            let write = audit.record_chained_within(&ctx, entry(), limit);
            trail.scope(write).await
        } else {
            trail.scope(audit.record(&ctx, entry())).await
        };
        assert!(result.is_err());
        assert!(!recorded(&trail), "chained={chained}");
    }
    pool.close().await;
}
