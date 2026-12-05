//! hooks リスナ（Webhook の受け口・engine.md §5.7.1）の配線。
//!
//! `gateway.hooks_port` が無ければ何もしない（既定はオフ）。設定の整合（鍵・workflow の有効・base URL）は
//! [`api::config::AppConfig::validate`] が起動の前に確かめる。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use api::config::AppConfig;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use workflow_engine::webhook::{RejectAudit, WebhookIntake};

/// 断った受信の監査をまとめて書く間隔（engine.md §5.7.8）。
const REJECT_FLUSH_EVERY: Duration = Duration::from_mins(1);
/// 停止の時に、最後の監査を書くのを待つ時間の上限（猶予の後）。
const FINAL_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
/// 起動の時に Redis に届かなかったとき、つなぎ直す間隔の上限。
const REDIS_RETRY_MAX: Duration = Duration::from_secs(30);

pub(crate) struct HooksDeps<'a> {
    pub config: &'a AppConfig,
    pub db: &'a PgPool,
    pub keys: Option<&'a Arc<dyn secrets::KeyProvider>>,
    pub launcher: Option<&'a Arc<workflow_engine::WorkflowRunLauncher>>,
    pub shutdown: &'a crate::shutdown::Shutdown,
}

/// hooks リスナと、断った受信の監査のまとめ書き（プロセスごと・1 分に 1 回）を起動する。
///
/// 返すハンドルは、リスナが止まって最後の監査を書き終えたら終わる（停止の時に [`wait_hooks_listener`] で待つ）。
pub(crate) async fn spawn_hooks_listener(
    deps: HooksDeps<'_>,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    let Some(port) = deps.config.gateway.hooks_port else {
        return Ok(None);
    };
    let (Some(keys), Some(launcher)) = (deps.keys, deps.launcher) else {
        // validate が止めるので来ない（来たら受けない側に倒す）。
        anyhow::bail!("Webhook の受け口には鍵と workflow の実行時が要ります");
    };
    let redis_url = deps.config.session.redis_url.clone();
    // Redis に届かなくても起動は止めない（届くまで受信は 503・fail-closed。届いたら再起動なしで受ける）。
    let bucket = match api::workflow_runtime::build_bucket(&redis_url).await {
        Ok(b) => Some(b),
        Err(e) => {
            tracing::warn!(error = %e, "Webhook のレート制限の Redis に届きません（届くまで受信は 503）");
            None
        }
    };
    let missing_bucket = bucket.is_none();
    if deps.config.gateway.trusted_proxies.is_empty() {
        // ingress の背後でこのままだと、全員の IP が ingress の番地に潰れ、IP ごとの失敗の上限を全テナントで
        // 分け合う（engine.md §5.7.5）。
        tracing::warn!(
            "gateway.trusted_proxies が空です。ingress の背後に置くなら、その番地を書いてください\
             （書かないと全員が ingress の番地として数えられます）"
        );
    }
    let rejects = Arc::new(RejectAudit::new());
    let intake = Arc::new(WebhookIntake::new(
        deps.db.clone(),
        Arc::clone(keys),
        bucket,
        deps.config.workflow.webhook.rate_limits.to_limits(),
        workflow_engine::run::launcher::into_dyn((**launcher).clone()),
        Arc::clone(&rejects),
    ));
    let proxies = app_gateway::TrustedProxies::parse(&deps.config.gateway.trusted_proxies)
        .context("gateway.trusted_proxies")?;
    if missing_bucket {
        spawn_redis_retry(Arc::clone(&intake), redis_url, deps.shutdown.clone());
    }
    let router =
        app_gateway::build_hooks_router(app_gateway::HooksState::new(Arc::clone(&intake), proxies));
    let bind = format!("{}:{port}", deps.config.server.host);
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .context("hooks リスナの bind に失敗")?;
    tracing::info!(%bind, "hooks listening（Webhook の受け口）");
    let shutdown = deps.shutdown.clone();
    let db = deps.db.clone();
    let final_rejects = Arc::clone(&rejects);
    let handle = tokio::spawn(async move {
        let server = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.clone().wait());
        // 処理中の要求は猶予までだけ待つ（本文の読み取りにも上限がある・shutdown.rs と同じ猶予）。
        let outcome = crate::shutdown::serve_until_shutdown(
            std::future::IntoFuture::into_future(server),
            shutdown,
            crate::shutdown::SHUTDOWN_GRACE,
        )
        .await;
        if let Err(e) = outcome {
            tracing::error!(error = %e, "hooks リスナが停止しました");
        }
        // 停止の合図の後も、処理中の要求は終わるまで断った数を数える。リスナが止まってから最後に 1 回書く。
        final_rejects.flush(&db).await;
    });
    spawn_reject_flush(deps.db.clone(), rejects, deps.shutdown.clone());
    Ok(Some(handle))
}

/// 停止の時に、hooks リスナが止まって最後の監査を書き終えるのを待つ（猶予と、書く時間の上限まで）。
pub(crate) async fn wait_hooks_listener(handle: Option<JoinHandle<()>>) {
    let Some(handle) = handle else { return };
    let limit = crate::shutdown::SHUTDOWN_GRACE + FINAL_FLUSH_TIMEOUT;
    if tokio::time::timeout(limit, handle).await.is_err() {
        tracing::warn!("hooks リスナの停止と最後の監査の書き込みが時間内に終わりませんでした");
    }
}

/// 断った受信の監査を 1 分に 1 回書く（停止の合図でやめる。最後の 1 回はリスナが止まってから書く）。
fn spawn_reject_flush(db: PgPool, rejects: Arc<RejectAudit>, shutdown: crate::shutdown::Shutdown) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(REJECT_FLUSH_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let stop = shutdown.wait();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    rejects.flush(&db).await;
                }
                () = &mut stop => break,
            }
        }
    });
}

/// 起動の時に届かなかった Redis に、間隔を延ばしながらつなぎ直す（届いたら受信を受け付け始める）。
fn spawn_redis_retry(
    intake: Arc<WebhookIntake>,
    redis_url: String,
    shutdown: crate::shutdown::Shutdown,
) {
    tokio::spawn(async move {
        let mut wait = Duration::from_secs(1);
        let stop = shutdown.wait();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = &mut stop => return,
            }
            match api::workflow_runtime::build_bucket(&redis_url).await {
                Ok(b) => {
                    intake.set_bucket(b);
                    tracing::info!(
                        "Webhook のレート制限の Redis に届きました（受信を受け付けます）"
                    );
                    return;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "Webhook のレート制限の Redis にまだ届きません");
                    wait = (wait * 2).min(REDIS_RETRY_MAX);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_waits_for_the_listener_to_finish() {
        // 立てていなければ待たない。
        wait_hooks_listener(None).await;
        // 立てていれば、リスナの終わり（最後の監査の書き込みを含む）まで待つ。
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        wait_hooks_listener(Some(handle)).await;
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
    }
}
