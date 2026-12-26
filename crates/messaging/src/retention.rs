//! 発言の保存期間（design §4.14 保存期間・Task 14.18）。
//!
//! 既定は無期限（`messaging_settings.retention_days` が NULL）。期限を設定した org だけ、期限より古い
//! 発言の本文・改訂・リアクション・メンション・プレビューを消し、検索の索引（`search_text`）からも除く。
//! 行そのものは「この発言は保存期間を過ぎました」として残す（スレッドの返信を孤立させない）。

use authz::{AuthContext, Principal, PrincipalKind, TenantId};
use sqlx::PgPool;
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use storage::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx};

use crate::Error;

/// 1 回のトランザクションで消す上限（長いロックを避ける）。
const BATCH: i64 = 1_000;
const ACTOR: &str = "system:messaging-retention";

/// 保存期間の削除を一巡する。消した発言の数を返す。
///
/// # Errors
///
/// DB の失敗。
pub async fn sweep(pool: &PgPool) -> Result<u64, Error> {
    let mut tx = begin_cross_tenant_tx(pool, "messaging retention scope enumeration only").await?;
    // tenant-sql: allow(保存期間を設定した org の有界列挙だけ。本文は読まない。消去は tenant tx)
    // querylint: allow(scope/missing-predicate) 全 org の設定を列挙する。消去は行ごとの tenant_id・org で絞る
    let scopes: Vec<(String, String)> = sqlx::query_as(
        "SELECT tenant_id, org FROM messaging_settings \
         WHERE retention_days IS NOT NULL ORDER BY tenant_id, org LIMIT 10000",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut total = 0;
    for (tenant, org) in scopes {
        let Ok(tenant) = TenantId::parse(&tenant) else {
            continue;
        };
        // 保存期間（メッセージ・監査ログ）はバッチごとに、削除と同じトランザクションの中で読み直す
        // （sweep_org）。途中で延長・無期限化されたら、後続のバッチは新しい設定で判定する。
        loop {
            let n = sweep_org(pool, &tenant, &org).await?;
            total += n;
            if n < BATCH as u64 {
                break;
            }
        }
    }
    Ok(total)
}

/// 1 つの org の期限切れを最大 [`BATCH`] 件消す。期限は同じトランザクションで設定から読む。
///
/// # Errors
///
/// DB の失敗。
pub async fn sweep_org(pool: &PgPool, tenant: &TenantId, org: &str) -> Result<u64, Error> {
    let mut tx = begin_tenant_tx(pool, tenant).await?;
    // 両方の保存期間を、設定の更新（messaging_settings の upsert・tenant の FOR UPDATE）と競合する共有ロックで
    // 読む。消す間に延長・無期限化が確定することはなく、確定した変更は次のバッチから効く。
    let days: Option<i32> = sqlx::query_scalar(
        "SELECT retention_days FROM messaging_settings WHERE tenant_id = $1 AND org = $2 FOR SHARE",
    )
    .bind(tenant.as_str())
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let Some(days) = days else {
        // 無期限（設定が無い・無期限に戻した）なら消さない。
        tx.commit().await?;
        return Ok(0);
    };
    // 監査ログの保存期間が後から延びても、それより短い期限では消さない（eDiscovery の前提・
    // design §4.14 保存期間）。設定時の検証に加え、消す時点でも監査の保存期間と比べる。
    // querylint: allow(scope/missing-predicate) テナント台帳の行はテナントに 1 行（org を持たない設定値を読む）
    let audit_days: Option<i32> = sqlx::query_scalar(
        "SELECT audit_retention_days FROM tenant WHERE tenant_id = $1 FOR SHARE",
    )
    .bind(tenant.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let days = days.max(audit_days.unwrap_or(storage::audit_retention::DEFAULT_RETENTION_DAYS));
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM channel_message WHERE tenant_id = $1 AND org = $2 AND expired_at IS NULL \
           AND created_at < now() - make_interval(days => $3) ORDER BY created_at, id LIMIT $4 FOR UPDATE",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(days)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if ids.is_empty() {
        tx.commit().await?;
        return Ok(0);
    }
    for sql in [
        "DELETE FROM channel_message_revision WHERE tenant_id = $1 AND org = $2 AND message_id = ANY($3)",
        "DELETE FROM channel_message_reaction WHERE tenant_id = $1 AND org = $2 AND message_id = ANY($3)",
        "DELETE FROM channel_mention WHERE tenant_id = $1 AND org = $2 AND message_id = ANY($3)",
        // チャットへ作業を移した行は、承認待ちの見張りに使うので残し、本文と題名だけ消して閉じる
        // （元の発言の保存期間とは別に見張る・見張りはチャットに承認待ちがある間だけ続く）。
        "UPDATE channel_agent_reply SET blocks = '[]'::jsonb, sources = '[]'::jsonb, chat_title = NULL, \
           dismissed_at = COALESCE(dismissed_at, now()) \
         WHERE tenant_id = $1 AND org = $2 AND trigger_message_id = ANY($3) AND chat_thread_id IS NOT NULL",
        "DELETE FROM channel_agent_reply WHERE tenant_id = $1 AND org = $2 AND trigger_message_id = ANY($3) \
           AND chat_thread_id IS NULL",
        "UPDATE channel_message SET blocks = '[]'::jsonb, search_text = NULL, link_previews = '[]'::jsonb, \
           expired_at = now(), updated_at = clock_timestamp() \
         WHERE tenant_id = $1 AND org = $2 AND id = ANY($3)",
    ] {
        sqlx::query(sql)
            .bind(tenant.as_str())
            .bind(org)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
    }
    let ctx = AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: ACTOR.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.as_str().to_string()),
        },
        org.to_string(),
        tenant.clone(),
    );
    record_on(
        &mut tx,
        &ctx,
        AuditEntry {
            action: AuditAction::MessagingRetentionPurge,
            object_type: "organization",
            object_id: org,
            decision: Decision::Allow,
            trace_id: None,
            metadata: serde_json::json!({ "retention_days": days, "messages": ids.len() }),
        },
        Chain::Yes,
    )
    .await?;
    tx.commit().await?;
    Ok(ids.len() as u64)
}

/// 起動時と毎時、保存期間の削除を回す。
pub fn spawn_retention_timer(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_hours(1));
        loop {
            tick.tick().await;
            match sweep(&pool).await {
                Ok(n) if n > 0 => tracing::info!(purged = n, "messaging retention sweep"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "messaging retention sweep failed"),
            }
        }
    })
}
