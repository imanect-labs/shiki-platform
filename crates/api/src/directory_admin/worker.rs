//! 停止後は新規取得せず、開始済みの反映を有限時間だけ待つ。
use crate::{keycloak_admin::KeycloakAdmin, AppState};
use authz::{AuthContext, Principal, PrincipalKind, TenantId};
use std::{future::Future, time::Duration};
use storage::directory::admin::{DirectoryLease, PendingDirectoryOperation};
use tokio::task::JoinSet;

pub async fn run(state: AppState, stop: impl Future<Output = ()>, grace: Duration) {
    if KeycloakAdmin::from_config(&state.http, &state.config.auth).is_err() {
        return;
    }
    tokio::pin!(stop);
    let store = state.directory.admin();
    let mut running = JoinSet::new();
    let mut after = None;
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    'poll: loop {
        tokio::select! {
            biased;
            () = &mut stop => break,
            Some(result) = running.join_next(), if !running.is_empty() => {
                if let Err(error) = result { tracing::error!(%error, "directory worker task failed"); }
                continue;
            }
            _ = interval.tick() => {}
        }
        if running.len() >= 4 {
            continue;
        }
        let pending = tokio::select! {
            biased;
            () = &mut stop => break,
            result = store.pending_operations(after.as_ref()) => result,
        };
        let pending = match pending {
            Ok(pending) => pending,
            Err(error) => {
                tracing::error!(%error,"directory operation queue unavailable");
                continue;
            }
        };
        if pending.is_empty() {
            // 巡回開始時刻までの候補を読み終えたら先頭へ戻す。新着が続いても古い候補を再試行する。
            after = None;
            continue;
        }
        for job in pending {
            tokio::select! {
                biased;
                () = &mut stop => break 'poll,
                () = std::future::ready(()) => {}
            }
            if running.len() >= 4 {
                break;
            }
            after = Some(job.clone());
            let id = job.id;
            let claimed = tokio::select! {
                biased;
                () = &mut stop => break 'poll,
                claimed = claim(&state, job) => claimed,
            };
            let Some((ctx, lease)) = claimed else {
                continue;
            };
            tokio::select! {
                biased;
                () = &mut stop => break 'poll,
                () = std::future::ready(()) => {}
            }
            let state = state.clone();
            running.spawn(async move {
                if let Err(error) = super::process_with_lease(&state, &ctx, id, lease).await {
                    tracing::error!(operation_id=%id,%error,"directory operation failed");
                }
            });
        }
    }
    drain(&mut running, grace).await;
}
async fn claim(
    state: &AppState,
    job: PendingDirectoryOperation,
) -> Option<(AuthContext, DirectoryLease)> {
    let Ok(tenant) = TenantId::parse(job.tenant_id) else {
        return None;
    };
    let ctx = AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: job.actor_id,
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.to_string()),
        },
        job.org,
        tenant,
    );
    match state.directory.admin().lease(&ctx).await {
        Ok(lease) => lease.map(|lease| (ctx, lease)),
        Err(error) => {
            tracing::error!(operation_id=%job.id,%error,"directory operation lock unavailable");
            None
        }
    }
}

async fn drain(running: &mut JoinSet<()>, grace: Duration) {
    if tokio::time::timeout(grace, async {
        while running.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tracing::warn!("directory shutdown grace exceeded; unfinished operations require recovery");
        running.abort_all();
        while running.join_next().await.is_some() {}
    }
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    #[tokio::test]
    async fn shutdown_waits_for_started_work_and_aborts_after_grace() {
        let completed = Arc::new(AtomicBool::new(false));
        let flag = completed.clone();
        let mut jobs = JoinSet::new();
        jobs.spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            flag.store(true, Ordering::SeqCst);
        });
        drain(&mut jobs, Duration::from_secs(1)).await;
        assert!(completed.load(Ordering::SeqCst));
        assert!(jobs.is_empty());
        let flag = completed.clone();
        completed.store(false, Ordering::SeqCst);
        jobs.spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            flag.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(
            Duration::from_secs(1),
            drain(&mut jobs, Duration::from_millis(10)),
        )
        .await
        .unwrap();
        assert!(!completed.load(Ordering::SeqCst));
        assert!(jobs.is_empty());
    }
}
