//! 参照の無くなった blob の本体（raw）の回収。完全削除の片付けは、その場の分も掃除の分もここを通す。
//! [`ObjectStore`](crate::ObjectStore) の削除を呼ぶ場所は clippy の `disallowed-methods`（`clippy.toml`）が見張る。
use authz::TenantId;
use sqlx::PgConnection;

use super::BlobStorage;
use crate::{
    content_address::{blob_object_key, is_valid_sha256_hex},
    service::lock_blob as lock_blob_writes,
    StorageError,
};

/// [`BlobStorage::reclaim_unreferenced_raw`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawReclaim {
    /// 本体を消した（元から無かった場合も含む）。
    Deleted,
    /// 同じ内容が保存し直されて blob の行がある。本体はその参照のものなので残した。
    Referenced,
    /// 今は消せない（バックアップの hold がある・hold の取得か GC が組織のロックを持っている）。後でやり直す。
    Deferred,
}

impl BlobStorage {
    /// blob の行が無い内容の本体を消す。ロックは呼出元のトランザクションの終わりまで残る。
    ///
    /// 1. 書き込み（`bump_blob`）と同じ blob のロックの中で行が無いことを確かめる（PIT-14）。
    /// 2. [`BlobStorage::hold_backup`] が排他で取る組織のロックを、共有で取ってから hold を見る。削除中の hold の
    ///    取得はこのトランザクションの終わりを待つので、取得が済んだ後に本体が消えることはない。
    ///
    /// 組織のロックは待たない。完全削除の応答を GC や hold の取得で待たせず、blob のロックを持ったまま待って
    /// 循環を作ることもない。
    pub(crate) async fn reclaim_unreferenced_raw(
        &self,
        conn: &mut PgConnection,
        tenant: &TenantId,
        org: &str,
        sha: &str,
    ) -> Result<RawReclaim, StorageError> {
        if !is_valid_sha256_hex(sha) {
            return Err(StorageError::Integrity("内容ハッシュが不正です".into()));
        }
        lock_blob_writes(&mut *conn, tenant.as_str(), org, sha).await?;
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM blob WHERE tenant_id = $1 AND org = $2 AND sha256 = $3)",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(sha)
        .fetch_one(&mut *conn)
        .await?;
        if referenced {
            return Ok(RawReclaim::Referenced);
        }
        // hold の確認は、ロックを取った後の別の文で行う（取得前の snapshot では、直前に commit した hold が見えない）。
        if !Self::try_share_gc(&mut *conn, tenant, org).await?
            || Self::backup_held(&mut *conn, tenant, org).await?
        {
            return Ok(RawReclaim::Deferred);
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "組織のロックの中で hold が無いことを見た"
        )]
        self.store
            .delete(&blob_object_key(tenant.as_str(), org, sha))
            .await?;
        Ok(RawReclaim::Deleted)
    }
}
