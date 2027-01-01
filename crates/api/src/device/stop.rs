//! 利用者を止める（無効になった・全部からログアウトした）。全テナントの端末を失効させ、監査に残す。
//!
//! 止めると決めた後は、要求が途中で切れても、セッションのストアが応えなくても、台帳へ書けるまで続ける。止めると
//! 知ったこと自体を失うと、利用者が先に有効に戻されたとき、前からの端末が使えるまま残るため。

use std::time::Duration;

use authz::TenantId;
use chrono::{DateTime, Utc};
use device::{DeviceError, RevokeReason, RevokedDevice};
use tokio::sync::oneshot;
use tracing::Instrument as _;

use super::{audit_owner_revoked, DeviceApiError, DeviceRuntime};
use crate::state::AppState;

/// 台帳に書けなかったときに、試し直す間隔と回数（10 分）。
const RETRY_EVERY: Duration = Duration::from_secs(5);
const RETRIES: usize = 120;

pub(crate) struct Stop {
    pub user_id: String,
    pub reason: RevokeReason,
    /// これまでに登録した端末だけを止める（同じ通知をもう一度受けたとき）。
    pub before: Option<DateTime<Utc>>,
    /// 全テナントへ書けなかったときに、ここだけでも先に止めるテナント。
    pub here: Option<TenantId>,
    pub trace_id: Option<String>,
}

impl Stop {
    async fn everywhere(&self, runtime: &DeviceRuntime) -> Result<Vec<RevokedDevice>, DeviceError> {
        let (ledger, id) = (&runtime.ledger, &self.user_id);
        match self.before {
            Some(before) => ledger.revoke_subject_before(id, self.reason, before).await,
            None => ledger.revoke_subject(id, self.reason).await,
        }
    }

    async fn audit(&self, state: &AppState, revoked: &[RevokedDevice]) {
        audit_owner_revoked(state, revoked, self.reason, self.trace_id.as_deref()).await;
    }

    async fn run(self, state: AppState, first: oneshot::Sender<Result<(), DeviceApiError>>) {
        let Some(runtime) = state.devices.as_deref() else {
            return;
        };
        match self.everywhere(runtime).await {
            Ok(revoked) => {
                self.audit(&state, &revoked).await;
                // 受け手がいない（要求が切れた）ときも、やることは終わっている。
                let _ = first.send(Ok(()));
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "利用者の端末を全テナントでは止められません（裏で続ける）");
                let answer = self.here_only(&state, runtime).await;
                let _ = first.send(answer.unwrap_or_else(|| Err(e.into())));
            }
        }
        for _ in 0..RETRIES {
            tokio::time::sleep(RETRY_EVERY).await;
            if let Ok(revoked) = self.everywhere(runtime).await {
                self.audit(&state, &revoked).await;
                return;
            }
        }
        tracing::error!("利用者の端末を、全テナントでは止められませんでした");
    }

    async fn here_only(
        &self,
        state: &AppState,
        runtime: &DeviceRuntime,
    ) -> Option<Result<(), DeviceApiError>> {
        let here = self.here.as_ref()?;
        let revoked = runtime.ledger.revoke_user(here, &self.user_id, self.reason);
        Some(match revoked.await {
            Ok(revoked) => {
                self.audit(state, &revoked).await;
                Ok(())
            }
            Err(e) => Err(e.into()),
        })
    }
}

/// 利用者の端末を止める。返事は最初の 1 回の結果で、失敗しても裏で続ける。
pub(crate) async fn stop_devices(state: &AppState, stop: Stop) -> Result<(), DeviceApiError> {
    let (first, answer) = oneshot::channel();
    tokio::spawn(stop.run(state.clone(), first).in_current_span());
    answer
        .await
        .unwrap_or(Err(DeviceApiError::TemporarilyUnavailable))
}

/// 無効になった人の全端末と Web のセッションを、どのテナントのものも止める。
pub(crate) async fn stop_disabled_user(
    state: &AppState,
    tenant: &TenantId,
    user_id: &str,
    trace_id: Option<&str>,
) -> Result<(), DeviceApiError> {
    let sessions = {
        let (store, user_id) = (state.sessions.clone(), user_id.to_owned());
        tokio::spawn(async move { store.delete_by_subject(&user_id).await })
    };
    let stop = Stop {
        user_id: user_id.to_owned(),
        reason: RevokeReason::UserDisabled,
        before: None,
        here: Some(tenant.clone()),
        trace_id: trace_id.map(str::to_owned),
    };
    stop_devices(state, stop).await?;
    sessions
        .await
        .map_err(|_| DeviceApiError::TemporarilyUnavailable)??;
    Ok(())
}
