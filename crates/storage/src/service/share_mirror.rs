//! 直接の共有の写し（`node_direct_share`・表示用で認可には使わない）の書き込み。
//!
//! ドライブの共有（`sharing.rs`）は、写しを監査と同じ Tx で書く。会話の共有（chat）は作業フォルダの editor の
//! タプルを chat が付け外しし、写しだけを [`ShareMirror`] で書く。どちらも同じ [`ShareLease`] を持つ間に OpenFGA と
//! 写しを変えるので、同時の付け外しで食い違わない。

use authz::AuthContext;
use sqlx::{Connection as _, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::share_lease::ShareLease;
use super::StorageService;
use crate::blob_storage::BlobStorage;
use crate::error::StorageError;
use crate::model::{ShareRole, ShareTarget};

/// 写しの 1 行を付ける（`granted`）か消す。冪等。
pub(super) async fn write_row(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
    target: &ShareTarget,
    role: ShareRole,
    granted: bool,
) -> Result<(), StorageError> {
    let sql = if granted {
        "INSERT INTO node_direct_share (tenant_id, org, node_id, subject, relation) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM node_direct_share \
         WHERE tenant_id = $1 AND org = $2 AND node_id = $3 AND subject = $4 AND relation = $5"
    };
    sqlx::query(sql)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node_id)
        .bind(target.local_subject())
        .bind(role.relation().as_str())
        .execute(conn)
        .await?;
    Ok(())
}

/// テナント文脈の付いた Tx を開き、ノードの行を `FOR KEY SHARE` で押さえる。
///
/// 完全削除（`FOR UPDATE` で押さえて消す・`purge`）と直列にする。完全削除が先なら行が無くて
/// [`StorageError::NotFound`]、こちらが先なら完全削除がこの Tx を待ってから写しとタプルを片付ける。
/// ロックの順は [`ShareLease`]（テナント → ノード）→ node → 監査のチェーン（完全削除は [`ShareLease`] を取らない）。
pub(super) async fn begin_on_node<'c>(
    conn: &'c mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<Transaction<'c, Postgres>, StorageError> {
    let mut tx = conn.begin().await?;
    crate::db_tenant::set_tenant(&mut tx, ctx.tenant()).await?;
    // 撤去を始めたテナントは断る（撤去のロックが外れた後でも）。
    BlobStorage::protect_lifecycle_on(&mut tx, ctx.tenant()).await?;
    let node: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM node WHERE id = $1 AND tenant_id = $2 AND org = $3 FOR KEY SHARE",
    )
    .bind(node_id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .fetch_optional(&mut *tx)
    .await?;
    node.ok_or(StorageError::NotFound)?;
    Ok(tx)
}

/// ノード 1 つの写しだけを書く口。[`StorageService::lock_share_mirror`] で取り、[`Self::release`] で返す。
///
/// 持っている間、同じノードのドライブの共有・解除とテナント撤去は待つ。呼ぶ側は、OpenFGA のタプルの付け外しと
/// 補償（写しに失敗したら、実際に変えた分だけ戻す）を、これを持っている間に済ませる。
pub struct ShareMirror {
    lease: ShareLease,
    ctx: AuthContext,
    node_id: Uuid,
}

impl ShareMirror {
    /// 直接の共有の写しを、付けた（`granted`）か外した後の状態に合わせる。全部書けるか、全部書かないか。
    ///
    /// タプルが実際に変わったかに依らず呼ぶ（写しの無い既存の共有にも行ができ、残った行は消える）。
    /// ノードがもう無ければ何もしない（完全削除が写しも消している）。
    pub async fn record(
        &mut self,
        targets: &[ShareTarget],
        role: ShareRole,
        granted: bool,
    ) -> Result<(), StorageError> {
        let mut tx = match begin_on_node(self.lease.conn()?, &self.ctx, self.node_id).await {
            Ok(tx) => tx,
            Err(StorageError::NotFound) => return Ok(()),
            Err(e) => return Err(e),
        };
        for target in targets {
            write_row(&mut tx, &self.ctx, self.node_id, target, role, granted).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// まだロックを持っているか（接続が切れるとロックも消える）。
    pub async fn is_locked(&mut self) -> bool {
        let Ok(conn) = self.lease.conn() else {
            return false;
        };
        // ロックはセッションが持つので、同じ接続が応えれば続いている。
        sqlx::query("SELECT 1").execute(conn).await.is_ok()
    }

    /// ロックを外す。
    pub async fn release(mut self) {
        self.lease.release().await;
    }
}

impl StorageService {
    /// ノードの共有のロックを取り、写しだけを書く口（[`ShareMirror`]）を返す。
    ///
    /// **認可は確かめず、監査も書かない**（写しは表示用で、権限は変わらない）。タプルを付け外しする側が、自分の
    /// 認可と監査を済ませる。使うのは会話の共有だけ（作業フォルダは会話の持ち主のものとは限らず、
    /// [`Self::share_node`] の owner の確認を通せない）。
    /// サービスを持たない `ChatStore` からも呼べるように、接続プールを受け取る。
    pub async fn lock_share_mirror(
        db: &PgPool,
        ctx: &AuthContext,
        node_id: Uuid,
    ) -> Result<ShareMirror, StorageError> {
        Ok(ShareMirror {
            lease: ShareLease::acquire(db, ctx, node_id).await?,
            ctx: ctx.clone(),
            node_id,
        })
    }
}
