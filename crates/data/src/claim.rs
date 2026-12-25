//! outbox の claim（台帳 consumer の 1 バッチ）を走査の下限つきで行う（2 回目の検証 2-D-P3-2）。
//!
//! 一括取込で 10 万件のイベントが溜まると、`claim_undelivered` の anti-join は配送済みの先頭から読み直し
//! 1 回 1 秒を超えていた（配信の要約が 600 行/秒・取込の遅れ）。直近に取った最大の id を下限にして
//! テールから読み、定期的な全走査で取りこぼしを拾う（[`storage::event::ClaimHints`]）。アイドルの間は
//! outbox の採番が動くまで走査しない（3 回目の検証 3-D-1・毎秒の全走査で PG が CPU を食っていた）。

use sqlx::PgConnection;
use storage::event::ClaimLock;

use crate::DataError;

/// `consumer` の未配送のイベントを 1 バッチ取る（`pool_id` は id の空間を分けるキー）。
///
/// **同じ Tx で先に [`storage::event::lock_consumer_seq`] を取っておくこと**。同じ consumer の並行はその
/// ロックで直列化し、outbox の行は他のコンシューマの claim と衝突しないロック（[`ClaimLock::Serialized`]）で
/// 取る。衝突するロックだと、workflow・RAG などが同じ行を処理している間は飛ばされ、SSE の差分配信が
/// 相手の Tx の長さ＋1 窓ずつ遅れる。
pub(crate) async fn claim_batch(
    tx: &mut PgConnection,
    hints: &storage::event::ClaimHints,
    pool_id: &str,
    consumer: &str,
    limit: i64,
) -> Result<Vec<storage::OutboxEvent>, DataError> {
    let key = format!("{pool_id}\0{consumer}");
    storage::event::claim_undelivered_hinted(
        &mut *tx,
        hints,
        &key,
        consumer,
        limit,
        ClaimLock::Serialized,
    )
    .await
    .map_err(|e| DataError::Internal(format!("outbox: {e}")))
}
