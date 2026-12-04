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
use workflow_engine::webhook::{RejectAudit, WebhookIntake};

/// 断った受信の監査をまとめて書く間隔（engine.md §5.7.8）。
const REJECT_FLUSH_EVERY: Duration = Duration::from_mins(1);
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
pub(crate) async fn spawn_hooks_listener(deps: HooksDeps<'_>) -> anyhow::Result<()> {
    let Some(port) = deps.config.gateway.hooks_port else {
        return Ok(());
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
    tokio::spawn(async move {
        let server = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.wait());
        if let Err(e) = server.await {
            tracing::error!(error = %e, "hooks リスナが停止しました");
        }
        // 停止の合図の後も、処理中の要求は終わるまで断った数を数える。リスナが止まってから最後に 1 回書く。
        final_rejects.flush(&db).await;
    });
    spawn_reject_flush(deps.db.clone(), rejects, deps.shutdown.clone());
    Ok(())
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
