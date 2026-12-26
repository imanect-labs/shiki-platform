//! StorageService: 資料のチャンネル共有（`folder` / `file` の viewer に `channel#member` を付与・design §4.14）。
//!
//! チャンネルに共有した資料は、その時点の参加者全員が読める。メッセージのエージェントの公開返信は、
//! チャンネル内の発言とこの共有資料だけを根拠にできる。
//!
//! - **閲覧だけ**を付与する（editor は付けない・モデルも viewer にしか `channel#member` を受理しない）。
//! - 共有の管理は既存の共有と同じく **owner 権限**。加えて、共有する人が**そのチャンネルの参加者**で
//!   あることを要求する（参加していないチャンネルへ資料を流し込めない）。解除は owner なら参加不要。
//! - ユーザー・ロールへの共有（[`ShareTarget`]）とは別の API にする。`ShareTarget` は表・アーティファクト
//!   の共有でも使う語彙で、それらの型は `channel#member` を受理しないため。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::session_lock::SessionLock;

/// チャンネルの資料の一覧に載せる件数の上限（種類ごと・全件取得を防ぐ）。
const CHANNEL_SHARES_MAX: usize = 200;

impl StorageService {
    /// ノードをチャンネルの参加者へ閲覧で共有する（owner かつチャンネルの参加者・冪等）。
    ///
    /// # Errors
    ///
    /// ノードが無い（`NotFound`）・owner でない／チャンネルの参加者でない（`Forbidden`）・認可基盤や DB の失敗。
    pub async fn share_node_with_channel(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        channel_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let obj = self
            .authorize_share_admin(ctx, node_id, AuditAction::NodeShare, trace_id)
            .await?;
        // 共有先は資料と同じ組織のチャンネルに限る（同じテナントの別の組織のチャンネルへ流し込めない・D23）。
        if self.channels_in_org(ctx, &[channel_id]).await?.is_empty() {
            return Err(StorageError::NotFound);
        }
        let channel = ctx.ns().channel(&channel_id.to_string());
        let member = self
            .authz
            .check(
                &ctx.subject(),
                Relation::Member,
                &channel,
                Consistency::HigherConsistency,
            )
            .await?;
        if !member {
            return Err(StorageError::Forbidden);
        }
        self.change_channel_share(ctx, node_id, &obj, channel_id, true, trace_id)
            .await
    }

    /// チャンネルへの共有を解除する（owner 権限・冪等・即時反映）。
    ///
    /// # Errors
    ///
    /// ノードが無い（`NotFound`）・owner でない（`Forbidden`）・認可基盤や DB の失敗。
    pub async fn unshare_node_from_channel(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        channel_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let obj = self
            .authorize_share_admin(ctx, node_id, AuditAction::NodeUnshare, trace_id)
            .await?;
        self.change_channel_share(ctx, node_id, &obj, channel_id, false, trace_id)
            .await
    }

    /// このノードを共有しているチャンネルの id（owner 権限・このノードに直接書いた共有だけ）。
    ///
    /// # Errors
    ///
    /// ノードが無い（`NotFound`）・owner でない（`Forbidden`）・認可基盤の失敗。
    pub async fn list_channel_shares(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<Uuid>, StorageError> {
        let obj = self
            .authorize_share_admin(ctx, node_id, AuditAction::NodeSharesList, trace_id)
            .await?;
        let tuples = self.authz.read_tuples(&obj, Some(Relation::Viewer)).await?;
        let ns = ctx.ns();
        let mut ids: Vec<Uuid> = tuples
            .iter()
            .filter_map(|t| ns.parse_channel_member_subject(&t.user))
            .filter_map(|id| Uuid::parse_str(id).ok())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        // この組織のチャンネルだけを返す（別の組織のチャンネルの存在を出さない）。
        self.channels_in_org(ctx, &ids).await
    }

    /// `ids` のうち、呼び出した人の組織（`AuthContext` の tenant・org）のチャンネルだけを返す（順序は保つ）。
    async fn channels_in_org(
        &self,
        ctx: &AuthContext,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let found: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM channel WHERE tenant_id = $1 AND org = $2 AND id = ANY($3)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ids
            .iter()
            .copied()
            .filter(|id| found.contains(id))
            .collect())
    }

    /// チャンネルに共有されている資料（チャンネルの参加者だけが一覧できる・閲覧者が読めるものだけ）。
    ///
    /// `channel#member` が viewer のファイル・フォルダを ListObjects で引き、閲覧者本人の viewer で
    /// 絞ってからメタデータを読む（一覧が持つのは共有の事実だけで、読めるかは呼び出した人の権限で決める）。
    ///
    /// # Errors
    ///
    /// チャンネルの参加者でない（`Forbidden`）・認可基盤や DB の失敗。
    pub async fn channel_shared_nodes(
        &self,
        ctx: &AuthContext,
        channel_id: Uuid,
    ) -> Result<Vec<Node>, StorageError> {
        // 呼び出した人の組織のチャンネルだけ（同じテナントの別の組織のチャンネルの資料を出さない・D23）。
        if self.channels_in_org(ctx, &[channel_id]).await?.is_empty() {
            return Err(StorageError::NotFound);
        }
        let channel = ctx.ns().channel(&channel_id.to_string());
        let member = self
            .authz
            .check(
                &ctx.subject(),
                Relation::Member,
                &channel,
                Consistency::HigherConsistency,
            )
            .await?;
        if !member {
            return Err(StorageError::Forbidden);
        }
        let subject = ctx.ns().channel_member(&channel_id.to_string());
        let (files, folders) = tokio::try_join!(
            self.authz
                .list_objects(&subject, Relation::Viewer, ObjectType::File),
            self.authz
                .list_objects(&subject, Relation::Viewer, ObjectType::Folder),
        )?;
        let ns = ctx.ns();
        let ids = |raw: Vec<String>| -> Vec<Uuid> {
            raw.iter()
                .filter_map(|o| o.split_once(':').map(|(_, id)| id))
                .filter_map(|id| ns.strip_object_id(id))
                .filter_map(|id| Uuid::parse_str(id).ok())
                .take(CHANNEL_SHARES_MAX)
                .collect()
        };
        let mut nodes = self
            .readable_files_metadata(ctx, &ids(files), "channel_shares")
            .await?;
        nodes.extend(self.readable_folders(ctx, &ids(folders)).await?);
        nodes.sort_by_key(|n| std::cmp::Reverse(n.updated_at));
        Ok(nodes)
    }

    /// `ids` のうち閲覧者が読めるフォルダ（読めない・削除済みは含めない）。
    async fn readable_folders(
        &self,
        ctx: &AuthContext,
        ids: &[Uuid],
    ) -> Result<Vec<Node>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let items: Vec<authz::CheckTuple> = ids
            .iter()
            .map(|id| authz::CheckTuple {
                subject: ctx.subject(),
                relation: Relation::Viewer,
                object: ctx.ns().folder(&id.to_string()),
            })
            .collect();
        let ok = self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await?;
        let readable: Vec<Uuid> = ids
            .iter()
            .zip(ok)
            .filter_map(|(id, ok)| ok.then_some(*id))
            .collect();
        if readable.is_empty() {
            return Ok(Vec::new());
        }
        // querylint: allow(injection/format-sql) 埋め込むのは列名の定数 NODE_COLS だけ（値はバインド引数）
        let rows: Vec<NodeRow> = sqlx::query_as(&format!(
            "SELECT {NODE_COLS} FROM node WHERE id = ANY($1) AND org = $2 AND tenant_id = $3 \
               AND deleted_at IS NULL AND kind = 'folder'"
        ))
        .bind(&readable)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .fetch_all(&self.db)
        .await?;
        rows.into_iter().map(row_to_node).collect()
    }

    /// チャンネル共有の付与・解除と監査を、同じノード・チャンネルの操作と直列化して行う。
    ///
    /// セッションの advisory lock（[`SessionLock`]）を取り、同じ接続で「監査の確定 → 権限の変更」を行う。
    /// 巻き戻しを持たないので、セッションが切れてロックを失っても、古い判断で権限を戻すことはない。
    async fn change_channel_share(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        obj: &FgaObject,
        channel_id: Uuid,
        grant: bool,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let key = format!(
            "node_channel_share:{}:{node_id}:{channel_id}",
            ctx.tenant_id()
        );
        let mut lock = SessionLock::acquire(&self.db, key).await?;
        // テナントの撤去と直列化する（撤去がタプルを回収した後に共有のタプルを書かない・S19）。
        // ガードの共有ロックは lock.release() で外す（外せない・中断されたら接続ごと閉じる）。
        let result = match lock.protect_tenant_lifecycle(ctx.tenant()).await {
            Ok(()) => match lock.conn() {
                Some(conn) => {
                    self.change_channel_share_locked(
                        conn, ctx, node_id, obj, channel_id, grant, trace_id,
                    )
                    .await
                }
                None => Err(StorageError::Integrity("ロックの接続がありません".into())),
            },
            Err(e) => Err(e),
        };
        lock.release().await;
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn change_channel_share_locked(
        &self,
        conn: &mut sqlx::PgConnection,
        ctx: &AuthContext,
        node_id: Uuid,
        obj: &FgaObject,
        channel_id: Uuid,
        grant: bool,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        // 監査を先に確定させてから権限を変える（巻き戻しを持たない）。権限の変更に失敗したら要求は失敗し、
        // 失敗を監査に追記する。巻き戻しが無いので、並行する操作の後に古い判断で権限を戻すことがない。
        // 監査の確定後・権限の変更前にプロセスが止まると、監査は変更しなかった操作を記録する（多めに残る側）。
        self.record_channel_share(
            &mut *conn, ctx, node_id, obj, channel_id, grant, None, trace_id,
        )
        .await?;
        let subject = ctx.ns().channel_member(&channel_id.to_string());
        let applied = if grant {
            self.authz
                .write_tuple(&subject, Relation::Viewer, obj)
                .await
        } else {
            self.authz
                .delete_tuple(&subject, Relation::Viewer, obj)
                .await
        };
        if let Err(e) = applied {
            let failure = e.to_string();
            if let Err(err) = self
                .record_channel_share(
                    &mut *conn,
                    ctx,
                    node_id,
                    obj,
                    channel_id,
                    grant,
                    Some(&failure),
                    trace_id,
                )
                .await
            {
                tracing::error!(
                    error = %err,
                    %node_id,
                    %channel_id,
                    granted = grant,
                    "sharing: チャンネル共有の変更の失敗を監査に追記できない"
                );
            }
            return Err(e.into());
        }
        Ok(())
    }

    /// チャンネル共有の付与・解除を監査に残す（権限変更なのでハッシュチェーンに連結する）。
    /// `failure` があれば、先に記録した操作が適用できなかったことを `deny` で追記する。
    #[allow(clippy::too_many_arguments)]
    async fn record_channel_share(
        &self,
        conn: &mut sqlx::PgConnection,
        ctx: &AuthContext,
        node_id: Uuid,
        obj: &FgaObject,
        channel_id: Uuid,
        grant: bool,
        failure: Option<&str>,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let action = if grant {
            AuditAction::NodeShare
        } else {
            AuditAction::NodeUnshare
        };
        let object_type = if obj.as_str().starts_with("folder:") {
            "folder"
        } else {
            "file"
        };
        let mut tx = sqlx::Connection::begin(conn).await?;
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action,
                object_type,
                object_id: &node_id.to_string(),
                decision: if failure.is_some() {
                    Decision::Deny
                } else {
                    Decision::Allow
                },
                trace_id,
                metadata: json!({
                    "target": { "type": "channel", "id": channel_id },
                    "role": ShareRole::Viewer,
                    "failed": failure,
                }),
            },
            Chain::Yes,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
