//! 端末の持ち主の定期の見回り。
//!
//! 利用者の無効化は、端末が更新に来たときに分かる（[`super::renew`]）。来ない間に無効にして、そのまま有効に戻されると
//! 失効が残らないので、サーバーからも確かめる。端末の offline のトークンを使うので、provisioner の設定は要らない。
//!
//! - 1 分ごとに、5 分より長く確かめていない利用者を [`BATCH`] 人まで選び、1 人につき 1 台で確かめる。端末を持つ
//!   利用者が N 人なら、1 人を確かめる間隔はおよそ `max(5, N / 200)` 分。
//! - サーバーが何台あっても、同じ端末を 2 台が確かめない（台帳の札と、確かめた時刻を見る）。
//! - 始めから失敗が続けば（Keycloak に届かないなど）、その回は止める。
//!
//! 期限の切れた登録のコードと引換券も、ここで片付ける（新しい発行が無いテナントにも残さない）。
//!
//! 見回りと見回りの間だけ無効にされたものには気づけない（契約 §6）。

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use futures::{stream, StreamExt as _};

use super::{
    renew::{renew, Ask},
    DeviceApiError, DeviceRuntime,
};
use crate::state::AppState;

const EVERY: Duration = Duration::from_mins(1);
/// 確かめ直すまでの長さ（端末のトークンの長さと同じ）。
const STALE_AFTER: TimeDelta = TimeDelta::seconds(device::token::ACCESS_TOKEN_TTL_SECS);
/// 1 回に確かめる人数。
const BATCH: i64 = 200;
const CONCURRENCY: usize = 8;

/// 見回りを始める（端末の機能が無効なら何もしない）。
pub fn spawn(state: AppState) {
    if state.devices.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            run_once(&state).await;
        }
    });
}

/// 1 回分の人を選び、確かめる。
async fn run_once(state: &AppState) {
    let Some(runtime) = state.devices.as_deref() else {
        return;
    };
    if let Err(e) = runtime.ledger.purge_expired().await {
        tracing::warn!(error = %e, "期限の切れた登録のコードと引換券を片付けられません");
    }
    let older_than = Utc::now() - STALE_AFTER;
    match runtime.ledger.unverified_owners(older_than, BATCH).await {
        Ok(owners) => check_owners(state, owners).await,
        Err(e) => tracing::warn!(error = %e, "端末の持ち主の見回りで、台帳を読めません"),
    }
}

/// 選んだ人を、渡された端末で確かめる。
pub async fn check_owners(state: &AppState, owners: Vec<(authz::TenantId, uuid::Uuid)>) {
    let Some(runtime) = state.devices.as_deref() else {
        return;
    };
    let older_than = Utc::now() - STALE_AFTER;
    let mut results = stream::iter(owners)
        .map(|(tenant, id)| check(state, runtime, tenant, id, older_than))
        .buffer_unordered(CONCURRENCY);
    let (mut failed, mut answered) = (0, false);
    while let Some(result) = results.next().await {
        if result == Err(DeviceApiError::TemporarilyUnavailable) {
            failed += 1;
        } else {
            answered = true;
        }
        if failed >= CONCURRENCY && !answered {
            break;
        }
    }
    if failed > 0 {
        tracing::warn!(
            failed,
            "端末の持ち主の見回りで、確かめられない人がいます（次の回で確かめ直す）"
        );
    }
}

/// 1 台で持ち主を確かめる。失効や再ログイン待ちへの変化は [`renew`] が台帳と監査に書く。
async fn check(
    state: &AppState,
    runtime: &DeviceRuntime,
    tenant: authz::TenantId,
    id: uuid::Uuid,
    older_than: chrono::DateTime<Utc>,
) -> Result<(), DeviceApiError> {
    let Some(device) = runtime.ledger.device(&tenant, id).await? else {
        return Ok(());
    };
    let ask = Ask {
        fresh_after: Some(older_than),
        versions: None,
        used: false,
    };
    renew(state, runtime, device, ask, None).await.map(|_| ())
}
