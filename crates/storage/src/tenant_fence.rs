//! テナント撤去の間、DB の外への書き込みを止める柵（#855）。
//!
//! 撤去は開始から終わりまでテナントの排他ロック（[`TenantPurgeGuard`](crate::blob_storage::TenantPurgeGuard)）を
//! 持つ。[`TenantFence::enter`] は同じロックを共有で取り、テナントが撤去中・撤去済みでないことを確かめて、
//! [`FencePass`] を返す。通行証を持つ間に外へ書けば、次のどちらかにしかならない。
//!
//! - 撤去より先に通行証を取った: 撤去は書き終わりを待ってから消し始めるので、書いたものは消える
//! - 撤去が先に始まった: 通行証を取れず、書かない
//!
//! 権限のタプルは [`FencedAuthz`] が `write_tuple` ごとにこの柵を通す。
//!
//! # 専用の接続プール
//!
//! 呼ぶ側は DB のトランザクションを持ったままタプルを書くことがある（[`crate::tuple_commit`]）。柵が同じ
//! プールから接続を取ると、全接続が「柵の接続待ち」になって固まりうる。そこで専用のプールを持つ。柵の中で
//! 待つのは外への 1 回の書き込みだけで、ロックは待たずに諦める（try）ので、互いに待ち合うことは無い。

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use authz::{
    AuthzClient, AuthzError, CheckTuple, Consistency, FgaObject, ObjectType, ReadTupleKey,
    Relation, Subject, TenantId,
};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};

use crate::{blob_storage::BlobStorage, db_tenant, error::StorageError};

/// 柵を通っている間の印。drop でロックを放す（トランザクションが巻き戻る。書いた行は無い）。
#[must_use = "外への書き込みが終わるまで持ち続ける"]
pub struct FencePass(#[allow(dead_code)] db_tenant::TenantTx);

/// テナント撤去との間の柵。複製は同じプールを共有する。
#[derive(Clone)]
pub struct TenantFence {
    pool: PgPool,
}

impl TenantFence {
    /// 専用のプールで作る（最初に使うときに接続する）。`max_connections` は同時に書ける本数。
    #[must_use]
    pub fn connect_lazy(options: PgConnectOptions, max_connections: u32) -> Self {
        TenantFence {
            pool: PgPoolOptions::new()
                .max_connections(max_connections)
                .acquire_timeout(Duration::from_secs(10))
                .connect_lazy_with(options),
        }
    }

    /// 柵を通る。撤去中・撤去済み・保守の排他中なら `None`。
    ///
    /// # Errors
    ///
    /// DB に届かず、確かめられなかったとき。
    pub async fn enter(&self, tenant: &TenantId) -> Result<Option<FencePass>, StorageError> {
        let mut tx = db_tenant::begin_tenant_tx(&self.pool, tenant).await?;
        match BlobStorage::protect_lifecycle_on(&mut tx, tenant).await {
            Ok(()) => Ok(Some(FencePass(tx))),
            Err(StorageError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// タプルを付ける前に [`TenantFence`] を通す [`AuthzClient`]。
///
/// 外す操作（`delete_tuple` など）と読み取りはそのまま通す。撤去中でも、失敗した書き込みの後始末で
/// タプルを外せるようにするため。
pub struct FencedAuthz {
    inner: Arc<dyn AuthzClient>,
    fence: TenantFence,
}

impl FencedAuthz {
    #[must_use]
    pub fn new(inner: Arc<dyn AuthzClient>, fence: TenantFence) -> Self {
        FencedAuthz { inner, fence }
    }
}

#[async_trait]
impl AuthzClient for FencedAuthz {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
        consistency: Consistency,
    ) -> Result<bool, AuthzError> {
        self.inner
            .check(subject, relation, object, consistency)
            .await
    }

    async fn batch_check(
        &self,
        items: &[CheckTuple],
        consistency: Consistency,
    ) -> Result<Vec<bool>, AuthzError> {
        // 既定の実装（1 問ずつ）に落とさず、中の一括判定を使う。
        self.inner.batch_check(items, consistency).await
    }

    async fn write_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        let tenant = object
            .tenant()
            .ok_or_else(|| AuthzError::TenantCheck("識別子にテナントがありません".into()))
            .and_then(|t| TenantId::parse(t).map_err(|e| AuthzError::TenantCheck(e.to_string())))?;
        let Some(_pass) = self
            .fence
            .enter(&tenant)
            .await
            .map_err(|e| AuthzError::TenantCheck(e.to_string()))?
        else {
            tracing::warn!(tenant_id = %tenant, "撤去中か保守中のテナントへの権限の付与を断りました");
            return Err(AuthzError::TenantClosed);
        };
        self.inner.write_tuple(subject, relation, object).await
    }

    async fn delete_tuple(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, AuthzError> {
        self.inner.delete_tuple(subject, relation, object).await
    }

    async fn read_tuples(
        &self,
        object: &FgaObject,
        relation: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        self.inner.read_tuples(object, relation).await
    }

    async fn list_objects(
        &self,
        subject: &Subject,
        relation: Relation,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        self.inner
            .list_objects(subject, relation, object_type)
            .await
    }

    async fn delete_object_tuples(&self, object: &FgaObject) -> Result<u32, AuthzError> {
        self.inner.delete_object_tuples(object).await
    }

    async fn read_subject_objects(
        &self,
        subject: &Subject,
        object_type: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        self.inner.read_subject_objects(subject, object_type).await
    }
}
