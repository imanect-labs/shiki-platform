//! Yjs update log ＋ snapshot の Postgres 永続化（PIT-37①）。
//!
//! 真実は「snapshot ＋ それ以降の update 列」。update が [`COMPACT_EVERY`] 件たまるたびに
//! 全状態を snapshot（yrs update v1 の merge 済み 1 update）へ圧縮し、取り込み済みの
//! update 行を削除する。これにより log は無限肥大せず、ロードは snapshot 1 行＋高々
//! `COMPACT_EVERY` 件の適用で済む。

use uuid::Uuid;

use crate::error::CollabError;

/// snapshot 圧縮を発火させる未圧縮 update 件数のしきい値。
///
/// 1 update は概ねキーストローク単位（数十〜数百バイト）。64 件ごとの圧縮で
/// ロード時の適用件数と snapshot 書込頻度のバランスを取る（PIT-37 の「決めること」）。
pub const COMPACT_EVERY: i64 = 64;

/// ロードしたドキュメントの永続状態。
#[derive(Debug)]
pub struct PersistedDoc {
    /// 全状態 snapshot（yrs update v1）。None は snapshot 未作成。
    pub snapshot: Option<Vec<u8>>,
    /// snapshot に取り込み済みの最終 seq。
    pub snapshot_seq: i64,
    /// 次に発番する update seq。
    pub next_seq: i64,
    /// snapshot 以降の update 列（seq 昇順）。
    pub updates: Vec<Vec<u8>>,
    /// md シリアライズ保存で反映済みの node.version（Task 11P.2）。
    pub saved_node_version: Option<i64>,
    /// ファイル保存が失敗したまま（durable マーカー）。true の間はロード時の外部インポートを
    /// 抑止し、CRDT を正として保存を再試行する（migration 0050・レビュー指摘対応）。
    pub pending_save: bool,
}

/// collab_doc / collab_update への永続化ゲートウェイ。
///
/// authz はここでは行わない（呼び出し側の [`crate::hub::CollabHub`] が接続時＋定期の
/// relation チェックを済ませてから到達する）。tenant_id/org は行に焼き込み隔離境界を保つ。
/// 全メソッドが node_id に加えて tenant_id でも絞る（別経路から呼ばれても他テナントの
/// ドキュメントを読み書きしない・#815）。
#[derive(Clone)]
pub struct DocStore {
    pool: sqlx::PgPool,
}

impl DocStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        DocStore { pool }
    }

    /// ドキュメント行を確保（無ければ作成）してロードする。
    pub async fn load_or_init(
        &self,
        node_id: Uuid,
        org: &str,
        tenant_id: &str,
    ) -> Result<PersistedDoc, CollabError> {
        sqlx::query(
            "INSERT INTO collab_doc (node_id, org, tenant_id) VALUES ($1, $2, $3)
             ON CONFLICT (node_id) DO NOTHING",
        )
        .bind(node_id)
        .bind(org)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;
        self.load(node_id, tenant_id).await
    }

    /// 永続状態をロードする（行が無ければ NotFound）。
    ///
    /// snapshot 行取得と「snapshot 以降の update 列」取得の 2 クエリは **REPEATABLE READ の
    /// 単一トランザクション**で撮る。並行 `compact` が 2 クエリの間に snapshot_seq を進めて
    /// update 行を削除しても、トランザクション開始時点の一貫スナップショットを見るため
    /// 「新 snapshot は読まず、畳まれた update も取りこぼす」欠落状態を作らない。
    pub async fn load(&self, node_id: Uuid, tenant_id: &str) -> Result<PersistedDoc, CollabError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        type DocRow = (Option<Vec<u8>>, i64, i64, Option<i64>, bool);
        let row: Option<DocRow> = sqlx::query_as(
            "SELECT snapshot, snapshot_seq, next_seq, saved_node_version, pending_save
             FROM collab_doc WHERE node_id = $1 AND tenant_id = $2",
        )
        .bind(node_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((snapshot, snapshot_seq, next_seq, saved_node_version, pending_save)) = row else {
            return Err(CollabError::NotFound(format!("collab_doc {node_id}")));
        };
        let updates: Vec<(Vec<u8>,)> = sqlx::query_as(
            "SELECT payload FROM collab_update
             WHERE node_id = $1 AND tenant_id = $2 AND seq > $3 ORDER BY seq",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(snapshot_seq)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(PersistedDoc {
            snapshot,
            snapshot_seq,
            next_seq,
            updates: updates.into_iter().map(|(p,)| p).collect(),
            saved_node_version,
            pending_save,
        })
    }

    /// update を 1 件追記し、発番した seq を返す（seq 発番と追記を単一 txn で直列化）。
    ///
    /// 他テナントの node_id には追記しない（行が無いので NotFound・#815）。
    pub async fn append_update(
        &self,
        node_id: Uuid,
        tenant_id: &str,
        payload: &[u8],
        author: &str,
    ) -> Result<i64, CollabError> {
        let mut tx = self.pool.begin().await?;
        let seq: Option<i64> = sqlx::query_scalar(
            "UPDATE collab_doc SET next_seq = next_seq + 1, updated_at = now()
             WHERE node_id = $1 AND tenant_id = $2 RETURNING next_seq - 1",
        )
        .bind(node_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(seq) = seq else {
            return Err(CollabError::NotFound(format!("collab_doc {node_id}")));
        };
        sqlx::query(
            "INSERT INTO collab_update (node_id, tenant_id, seq, payload, author)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(seq)
        .bind(payload)
        .bind(author)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// 次の seq が `expected_seq` のときだけ update を追記する（ロード時の修復用）。
    ///
    /// ロードしてから他のプロセスが追記していたら、何も書かずに false を返す。同じ修復を
    /// 2 つのプロセスが別々に記録すると、置き直した本文が二重になるため。
    pub async fn append_update_at(
        &self,
        node_id: Uuid,
        org: &str,
        tenant_id: &str,
        payload: &[u8],
        author: &str,
        expected_seq: i64,
    ) -> Result<bool, CollabError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE collab_doc SET next_seq = next_seq + 1, updated_at = now()
             WHERE node_id = $1 AND tenant_id = $2 AND org = $3 AND next_seq = $4",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(org)
        .bind(expected_seq)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO collab_update (node_id, tenant_id, seq, payload, author)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(expected_seq)
        .bind(payload)
        .bind(author)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// 追記に失敗したときの受け皿: 最後の seq が `upto_seq` のままなら、全状態を snapshot として
    /// 書き、取り込み済みの update を消す。書いたら true、他の追記や圧縮が先に進んでいたら
    /// 何も書かずに false を返す。
    ///
    /// [`Self::compact`] は `snapshot_seq < upto_seq` のときだけ書くので、圧縮済みの文書では
    /// 何も書かずに成功する。ここでは同じ seq でも書き、書けたかどうかを返す。
    pub async fn replace_snapshot_at(
        &self,
        node_id: Uuid,
        org: &str,
        tenant_id: &str,
        snapshot: &[u8],
        upto_seq: i64,
    ) -> Result<bool, CollabError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE collab_doc SET snapshot = $4, snapshot_seq = $5, updated_at = now()
             WHERE node_id = $1 AND tenant_id = $2 AND org = $3
               AND snapshot_seq <= $5 AND next_seq = $5 + 1",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(org)
        .bind(snapshot)
        .bind(upto_seq)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query(
            "DELETE FROM collab_update WHERE node_id = $1 AND tenant_id = $2 AND seq <= $3",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(upto_seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// `upto_seq` までを snapshot に圧縮し、取り込み済み update 行を削除する。
    pub async fn compact(
        &self,
        node_id: Uuid,
        tenant_id: &str,
        snapshot: &[u8],
        upto_seq: i64,
    ) -> Result<(), CollabError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE collab_doc SET snapshot = $2, snapshot_seq = $3, updated_at = now()
             WHERE node_id = $1 AND tenant_id = $4 AND snapshot_seq < $3",
        )
        .bind(node_id)
        .bind(snapshot)
        .bind(upto_seq)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM collab_update WHERE node_id = $1 AND tenant_id = $2 AND seq <= $3",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(upto_seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// snapshot を**無条件に**差し替え、`upto_seq` までの update を削除する（md インポート用）。
    ///
    /// [`Self::compact`] は `snapshot_seq < upto_seq` のときだけ snapshot を書くが、インポートは
    /// seq が進まなくても内容（本文）が変わるため無条件に書く必要がある。`upto_seq` は呼び出し元が
    /// 確定値で渡す（DB の `next_seq` を再計算しない）。ロード時（＝共有前・並行 append 無し）にのみ
    /// 呼ばれる前提。
    pub async fn overwrite_snapshot(
        &self,
        node_id: Uuid,
        tenant_id: &str,
        snapshot: &[u8],
        upto_seq: i64,
    ) -> Result<(), CollabError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE collab_doc SET snapshot = $2, snapshot_seq = $3, updated_at = now()
             WHERE node_id = $1 AND tenant_id = $4",
        )
        .bind(node_id)
        .bind(snapshot)
        .bind(upto_seq)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM collab_update WHERE node_id = $1 AND tenant_id = $2 AND seq <= $3",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(upto_seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// md 保存済みの node.version を記録する（外部書込検出・Task 11P.2）。
    /// 保存の成功を意味するため pending_save も同時に解除する（単一 UPDATE で原子的に）。
    pub async fn set_saved_node_version(
        &self,
        node_id: Uuid,
        tenant_id: &str,
        version: i64,
    ) -> Result<(), CollabError> {
        sqlx::query(
            "UPDATE collab_doc SET saved_node_version = $2, pending_save = false, \
             updated_at = now() WHERE node_id = $1 AND tenant_id = $3",
        )
        .bind(node_id)
        .bind(version)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// ファイル保存の失敗を durable に記録する（ロード時の外部インポート抑止・migration 0050）。
    pub async fn set_pending_save(
        &self,
        node_id: Uuid,
        tenant_id: &str,
    ) -> Result<(), CollabError> {
        sqlx::query(
            "UPDATE collab_doc SET pending_save = true, updated_at = now() \
             WHERE node_id = $1 AND tenant_id = $2",
        )
        .bind(node_id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 未圧縮 update の件数（圧縮判断・テスト検証用）。
    pub async fn pending_update_count(
        &self,
        node_id: Uuid,
        tenant_id: &str,
    ) -> Result<i64, CollabError> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM collab_update WHERE node_id = $1 AND tenant_id = $2",
        )
        .bind(node_id)
        .bind(tenant_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }
}
