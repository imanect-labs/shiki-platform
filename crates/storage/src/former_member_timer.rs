//! 組織を離れた人の、リンクで得た権限の定期の掃除（#395・PIT-53）。
//!
//! member を外した直後の片付け（ログイン・セッションの更新・定期の照合）が取りこぼした分を拾う。Keycloak は読まない
//! （member が外れていること自体が、所属を読めたときの結果なので）。[`INTERVAL`] ごとに [`BATCH`] 人ずつ進み、最後まで
//! 読んだら頭に戻る。続きの位置はメモリに持つ（再起動したら頭から）。
//!
//! 全レプリカで走ってよい。片付けはノードのロックの下で台帳の行を消した 1 台だけが行い、ほかは何もしない。

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::service::StorageService;

/// 掃除の間隔。
const INTERVAL: Duration = Duration::from_mins(1);
/// 1 回に確かめる人数（OpenFGA へはまとめて問い合わせる）。
const BATCH: usize = 200;
/// 起動直後の負荷を避けて待つ時間。
const START_DELAY: Duration = Duration::from_secs(30);

/// 行を残したことを知らせる間隔（数が増えたときは、間隔を待たずに知らせる）。
const WARN_INTERVAL: Duration = Duration::from_hours(6);

/// 行を残したことの知らせの間引き。同じ行は毎周見つかるので、そのたびに出すと、接続先の取り違えに気づけなくなる。
#[derive(Debug, Default)]
struct Warned(Option<(usize, Instant)>);

impl Warned {
    /// いま知らせるか（知らせるなら覚える）。
    fn due(&mut self, unconfirmed: usize, now: Instant) -> bool {
        let due = unconfirmed > 0
            && self.0.is_none_or(|(count, at)| {
                unconfirmed > count || now.duration_since(at) >= WARN_INTERVAL
            });
        if due {
            self.0 = Some((unconfirmed, now));
        }
        due
    }
}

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
        let mut warned = Warned::default();
        let mut lap = (0, None);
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
                    // 知らせる数は 1 周の合計（ページごとに比べると、少ないページの残りが埋もれる）。
                    lap.0 += r.unconfirmed;
                    lap.1 = lap.1.or(r.sample);
                    if r.next.is_none() {
                        let (nodes, sample) = std::mem::take(&mut lap);
                        if warned.due(nodes, Instant::now()) {
                            tracing::warn!(
                                nodes,
                                sample = ?sample,
                                "組織を離れた人の台帳の行が指す権限が OpenFGA にないので、行を残した（接続先のストアを確かめてください。正しければ PIT-53 の手順で行を終わらせる）"
                            );
                        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_when_it_grows_or_after_the_interval() {
        let (mut warned, start) = (Warned::default(), Instant::now());
        assert!(!warned.due(0, start));
        assert!(warned.due(2, start));
        assert!(
            !warned.due(2, start + Duration::from_mins(1)),
            "同じ行では毎周出さない"
        );
        assert!(!warned.due(0, start + Duration::from_mins(2)));
        assert!(
            warned.due(3, start + Duration::from_mins(3)),
            "増えたらすぐ出す"
        );
        assert!(warned.due(1, start + Duration::from_mins(3) + WARN_INTERVAL));
    }
}
