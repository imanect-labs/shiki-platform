//! 組織を離れた人の、リンクで得た権限の定期の掃除（#395・PIT-53）。
//!
//! member を外した直後の片付け（ログイン・セッションの更新・定期の照合）が取りこぼした分を拾う。Keycloak は読まない
//! （member が外れていること自体が、所属を読めたときの結果なので）。[`INTERVAL`] ごとに [`BATCH`] 人ずつ進み、最後まで
//! 読んだら頭に戻る。続きの位置はメモリに持つ（再起動したら頭から）。
//!
//! 全レプリカで走ってよい。片付けはノードのロックの下で台帳の行を消した 1 台だけが行い、ほかは何もしない。

use std::{sync::Arc, time::Duration};

use crate::service::StorageService;

/// 掃除の間隔。
const INTERVAL: Duration = Duration::from_mins(1);
/// 1 回に確かめる人数（OpenFGA へはまとめて問い合わせる）。
const BATCH: usize = 200;
/// 起動直後の負荷を避けて待つ時間。
const START_DELAY: Duration = Duration::from_secs(30);

/// 掃除を起動する。
pub fn spawn_former_member_sweep(service: Arc<StorageService>) -> tokio::task::JoinHandle<()> {
    spawn_with(service, START_DELAY, INTERVAL)
}

/// 待つ時間と間隔を指定して起動する（結合テスト用。本番は [`spawn_former_member_sweep`]）。
pub fn spawn_with(
    service: Arc<StorageService>,
    delay: Duration,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut after = None;
        loop {
            tick.tick().await;
            match service
                .sweep_link_grants_of_former_members(after.as_ref(), BATCH)
                .await
            {
                Ok(r) => {
                    if r.revoked_nodes + r.failed > 0 {
                        tracing::info!(
                            checked = r.checked,
                            revoked_nodes = r.revoked_nodes,
                            failed = r.failed,
                            "組織を離れた人のリンクの権限を掃除した"
                        );
                    }
                    if r.unconfirmed > 0 {
                        tracing::warn!(
                            nodes = r.unconfirmed,
                            "組織を離れた人の台帳の行が指す権限が OpenFGA にないので、行を残した（接続先のストアを確かめてください。正しければ、via_link になる前の版の解錠なので手で確かめる・PIT-53）"
                        );
                    }
                    after = r.next;
                }
                Err(e) => {
                    tracing::warn!(
                        error.kind = e.kind(),
                        "組織を離れた人のリンクの権限の掃除に失敗（次の回に読み直す）"
                    );
                }
            }
        }
    })
}
