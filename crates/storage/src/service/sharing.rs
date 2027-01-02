//! StorageService: 共有（ReBAC タプル付与/剥奪・共有一覧）。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::blob_storage::BlobStorage;
use crate::tuple_commit::run_to_end;
use share_lease::ShareLease;

/// 共有先 subject の検証。subject 識別子（`user:<tenant>|<id>` / `role:<tenant>|<id>#member`）を
/// 壊す/曖昧化する id を弾く。文字ポリシーの正本は [`authz::validate_local_id`]
/// （`:`/`#`＝型/userset 区切り・`|`＝tenant 名前空間区切り・制御文字・空を拒否。単一定義・#91 M-3）。
/// 前後空白の拒否（trim で往復が変わる混乱の防止）だけは共有 API 固有のルールとしてここで足す。
///
/// role の**存在**（当該テナントに実在するロールか）はここでは強制しない: 全メンバーのログイン前でも
/// 部署（AD group 由来 role）へ共有できるようにするため（dangling grant 回避は共有ダイアログの
/// `directory_role` オートコンプリートで担保し、厳格な存在ゲートは IdP フル同期後に足す）。
fn validate_share_target(target: &ShareTarget) -> Result<(), StorageError> {
    let id = match target {
        ShareTarget::User { id } | ShareTarget::Role { id } => id,
    };
    if id != id.trim() {
        return Err(StorageError::Invalid(
            "共有先 id の前後に空白は使えません".into(),
        ));
    }
    authz::validate_local_id(id)
        .map_err(|violation| StorageError::Invalid(format!("共有先 id が不正です: {violation}")))?;
    Ok(())
}

/// 補償の途中で DB の接続が切れたとき、ロックを取り直してやり直すまでの間隔（回数ぶん）。
const UNDO_RETRY: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(200),
    Duration::from_secs(1),
];

/// 補償のためにロックを取り直すときに待つ上限（OpenFGA の 1 回の呼び出しの上限より長くする）。
const UNDO_LOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// 共有の付け外しのどちらか。
#[derive(Debug, Clone, Copy)]
enum ShareChange {
    Grant,
    Revoke,
}

impl ShareChange {
    fn action(self) -> AuditAction {
        match self {
            ShareChange::Grant => AuditAction::NodeShare,
            ShareChange::Revoke => AuditAction::NodeUnshare,
        }
    }

    /// 逆の付け外し。
    fn reverse(self) -> Self {
        match self {
            ShareChange::Grant => ShareChange::Revoke,
            ShareChange::Revoke => ShareChange::Grant,
        }
    }

    /// タプルを付ける（外す）。冪等で、実際に変えたら `true`。
    async fn write(
        self,
        authz: &dyn AuthzClient,
        ctx: &AuthContext,
        share: &ShareAudit,
    ) -> Result<bool, authz::AuthzError> {
        let subject = share.target.subject(&ctx.ns());
        let relation = share.role.relation();
        match self {
            ShareChange::Grant => authz.write_tuple(&subject, relation, &share.obj).await,
            ShareChange::Revoke => authz.delete_tuple(&subject, relation, &share.obj).await,
        }
    }
}

/// 共有の付け外しの監査に残す中身（別のタスクへ渡すので借りずに持つ）。
struct ShareAudit {
    node_id: Uuid,
    obj: FgaObject,
    target: ShareTarget,
    role: ShareRole,
    trace_id: Option<String>,
}

impl ShareAudit {
    fn new(
        node_id: Uuid,
        obj: FgaObject,
        target: &ShareTarget,
        role: ShareRole,
        trace_id: Option<&str>,
    ) -> Self {
        ShareAudit {
            node_id,
            obj,
            target: target.clone(),
            role,
            trace_id: trace_id.map(str::to_owned),
        }
    }

    /// 共有/解除の監査を**ハッシュチェーンに連結**して記録する（権限変更は改竄検知対象）。
    async fn record(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        action: AuditAction,
    ) -> Result<(), StorageError> {
        let object_type = if self.obj.as_str().starts_with("folder:") {
            "folder"
        } else {
            "file"
        };
        audit::record_on(
            conn,
            ctx,
            AuditEntry {
                action,
                object_type,
                object_id: &self.node_id.to_string(),
                decision: Decision::Allow,
                trace_id: self.trace_id.as_deref(),
                metadata: json!({
                    "target": self.target,
                    "role": self.role,
                }),
            },
            Chain::Yes,
        )
        .await
    }

    /// 直接の共有の写し（`node_direct_share`・表示用で認可には使わない）を、付け外しの後の状態に合わせる。
    ///
    /// タプルが実際に変わったかに依らず書く（写しの無い既存の共有を共有し直したときも行ができる）。
    async fn mirror(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        change: ShareChange,
    ) -> Result<(), StorageError> {
        let sql = match change {
            ShareChange::Grant => {
                "INSERT INTO node_direct_share (tenant_id, org, node_id, subject, relation) \
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING"
            }
            ShareChange::Revoke => {
                "DELETE FROM node_direct_share \
                 WHERE tenant_id = $1 AND org = $2 AND node_id = $3 AND subject = $4 AND relation = $5"
            }
        };
        sqlx::query(sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(self.node_id)
            .bind(self.target.local_subject())
            .bind(self.role.relation().as_str())
            .execute(&mut *conn)
            .await?;
        // 相手が中を編集できるかが変わる（閲覧だけの付け外しは変えない）。
        if self.role == ShareRole::Editor {
            folder_change_record::touch_access(
                conn,
                ctx.tenant_id(),
                ctx.org(),
                self.node_id,
                &self.target.local_subject(),
            )
            .await?;
        }
        Ok(())
    }

    /// テナント文脈の付いた Tx を開き、ノードの行を `FOR KEY SHARE` で押さえる。
    ///
    /// 完全削除（`FOR UPDATE` で押さえて消す・`purge`）と直列にする。完全削除が先なら行が無くて
    /// [`StorageError::NotFound`]、こちらが先なら完全削除がこの Tx を待ってから写しとタプルを片付ける。
    /// ロックの順は [`ShareLease`]（テナント → ノード）→ node → 監査のチェーン（完全削除は [`ShareLease`] を取らない）。
    async fn begin<'c>(
        &self,
        conn: &'c mut PgConnection,
        ctx: &AuthContext,
    ) -> Result<sqlx::Transaction<'c, sqlx::Postgres>, StorageError> {
        let mut tx = sqlx::Connection::begin(conn).await?;
        crate::db_tenant::set_tenant(&mut tx, ctx.tenant()).await?;
        // 撤去を始めたテナントは断る（撤去のロックが外れた後でも）。
        BlobStorage::protect_lifecycle_on(&mut tx, ctx.tenant()).await?;
        let node: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM node WHERE id = $1 AND tenant_id = $2 AND org = $3 FOR KEY SHARE",
        )
        .bind(self.node_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await?;
        node.ok_or(StorageError::NotFound)?;
        Ok(tx)
    }

    /// タプルを付け外しし、写しと監査を 1 つの Tx で確定する。タプルを実際に変えたら `changed` に、変える前までに
    /// 確定していた監査の最後の id を入れる（その後で失敗したら、呼ぶ側が [`Self::undo`] で戻す）。
    async fn apply(
        &self,
        conn: &mut PgConnection,
        authz: &dyn AuthzClient,
        ctx: &AuthContext,
        change: ShareChange,
        changed: &mut Option<i64>,
    ) -> Result<(), StorageError> {
        let mut tx = self.begin(conn, ctx).await?;
        let before: Option<i64> = sqlx::query_scalar(
            "SELECT max(id) FROM audit_log WHERE tenant_id = $1 AND org = $2 AND chained",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_one(&mut *tx)
        .await?;
        if change.write(authz, ctx, self).await? {
            *changed = Some(before.unwrap_or(0));
        }
        self.mirror(&mut tx, ctx, change).await?;
        self.record(&mut tx, ctx, change.action()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 確定できなかった付け外しのタプルを戻す（best-effort・戻せなければログに残す）。
    ///
    /// ふつうは `lease` のロックが続いているので、1 回で変える前に戻る。接続が切れるとロックも消え、その間にほかの
    /// 付け外しが成功したかもしれず、COMMIT が通ったかも分からない。そこでロックを取り直して
    /// [`Self::undo_locked`] をやり直す（戻している途中で切れたときも同じ）。
    ///
    /// [`UNDO_RETRY`] を使い切ってもロックを取れなければ、ほかの付け外しが成功したかを確かめられない。このときだけは
    /// 権限が減る向きにだけ動かす: 付与は外し、解除は付け直さない（成功した解除の後に権限を復活させない）。
    async fn undo(
        &self,
        mut lease: ShareLease,
        db: &PgPool,
        authz: &dyn AuthzClient,
        ctx: &AuthContext,
        change: ShareChange,
        before: i64,
    ) {
        let mut result = self
            .undo_locked(&mut lease, authz, ctx, change, before)
            .await;
        for wait in UNDO_RETRY {
            if !matches!(result, Err(StorageError::Db(_) | StorageError::Locked)) {
                break;
            }
            // 先に元のロックを外す。文だけが失敗して接続は生きていることがあり、持ったまま取り直すと自分を待つ。
            lease.release().await;
            tokio::time::sleep(wait).await;
            let fresh = tokio::time::timeout(
                UNDO_LOCK_TIMEOUT,
                ShareLease::acquire(db, ctx, self.node_id),
            )
            .await
            .unwrap_or(Err(StorageError::Locked));
            result = match fresh {
                Ok(fresh) => {
                    lease = fresh;
                    self.undo_locked(&mut lease, authz, ctx, change, before)
                        .await
                }
                Err(e) => Err(e),
            };
        }
        let last = match result {
            Ok(()) => Ok(()),
            Err(StorageError::Authz(e)) => Err(e),
            // ノードかテナントが消えたか、確かめられなかった。付いていれば外すだけにする。
            Err(e) => {
                if !matches!(e, StorageError::NotFound) {
                    tracing::warn!(
                        object = self.obj.as_str(),
                        relation = self.role.relation().as_str(),
                        action = change.action().as_str(),
                        "確定できなかった共有の付け外しの後を確かめられず、権限が無い側で終えました"
                    );
                }
                ShareChange::Revoke.write(authz, ctx, self).await.map(drop)
            }
        };
        if let Err(e) = last {
            // 応答の本文は載せない（docs/design.md §4.9）。
            let status = match &e {
                authz::AuthzError::Unexpected { status, .. } => Some(*status),
                _ => None,
            };
            tracing::warn!(
                error.kind = "authz",
                status,
                object = self.obj.as_str(),
                relation = self.role.relation().as_str(),
                "共有の付け外しを戻せませんでした（監査の無い変更が残る）"
            );
        }
        lease.release().await;
    }

    /// ロックの中でタプルを戻す。`before` より後に同じ相手・同じ権限の付け外しが確定していれば（ロックが切れた間の
    /// ほかの操作か、応答だけ失われた自分の COMMIT）、変える前ではなくその結果に合わせる。
    ///
    /// 判定は監査で行う（写しは表示用なので使わない）。終わりの commit が通れば、戻している間もロックは続いていた。
    /// 通らなければ `Err(Db)` で、呼ぶ側がやり直す。
    async fn undo_locked(
        &self,
        lease: &mut ShareLease,
        authz: &dyn AuthzClient,
        ctx: &AuthContext,
        change: ShareChange,
        before: i64,
    ) -> Result<(), StorageError> {
        let mut tx = self.begin(lease.conn()?, ctx).await?;
        let later: Option<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND chained AND id > $3 \
               AND object_id = $4 AND action IN ($5, $6) \
               AND metadata -> 'target' = $7 AND metadata -> 'role' = $8 \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(before)
        .bind(self.node_id.to_string())
        .bind(ShareChange::Grant.action().as_str())
        .bind(ShareChange::Revoke.action().as_str())
        .bind(json!(self.target))
        .bind(json!(self.role))
        .fetch_optional(&mut *tx)
        .await?;
        let settled = match later {
            Some(a) if a == ShareChange::Grant.action().as_str() => ShareChange::Grant,
            Some(_) => ShareChange::Revoke,
            None => change.reverse(),
        };
        settled.write(authz, ctx, self).await?;
        tx.commit().await?;
        Ok(())
    }
}

impl StorageService {
    /// ファイル/フォルダを **user** へ viewer/editor で共有する（role 共有は #76 で defer）。
    ///
    /// 共有の管理（ACL 付与）は **owner 権限**を要求する（editor が再共有して権限を
    /// 横展開する confused-deputy を防ぐ）。OpenFGA の tuple 付与として実装する。
    ///
    /// FGA と監査 DB は別 durability 境界のため、**監査失敗時は付与した tuple を補償剥奪**して
    /// 「ACL は変わったが監査が無い」状態を残さない。ただし補償は **実際に付与したとき
    /// （`write_tuple` が `true`）のみ**行う。冪等 no-op（既共有の再共有）を巻き戻すと
    /// 既存共有を誤って剥奪してしまうため（idempotent 補償の逆破壊を防ぐ）。
    #[tracing::instrument(
        name = "storage.share_node",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %node_id),
    )]
    pub async fn share_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        target: &ShareTarget,
        role: ShareRole,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            async {
                validate_share_target(target)?;
                let obj = self
                    .authorize_share_admin(ctx, node_id, AuditAction::NodeShare, trace_id)
                    .await?;
                self.change_share(
                    ctx,
                    ShareChange::Grant,
                    ShareAudit::new(node_id, obj, target, role, trace_id),
                )
                .await
            }
            .await,
        )
    }

    /// 共有を解除する（owner 権限・冪等）。
    ///
    /// PIT-11: read 認可は HIGHER_CONSISTENCY で問い合わせるため、剥奪は次リクエストから即時に効く。
    /// 監査失敗時は剥奪を補償付与するが、**実際に剥奪したとき（`delete_tuple` が `true`）のみ**。
    /// 冪等 no-op（未共有の unshare）を巻き戻すと存在しなかった権限を新規付与してしまうため。
    #[tracing::instrument(
        name = "storage.unshare_node",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %node_id),
    )]
    pub async fn unshare_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        target: &ShareTarget,
        role: ShareRole,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            async {
                validate_share_target(target)?;
                let obj = self
                    .authorize_share_admin(ctx, node_id, AuditAction::NodeUnshare, trace_id)
                    .await?;
                self.change_share(
                    ctx,
                    ShareChange::Revoke,
                    ShareAudit::new(node_id, obj, target, role, trace_id),
                )
                .await
            }
            .await,
        )
    }

    /// 共有の付け外しの FGA の区間（タプルの付け外し → 写しの行と監査の commit → 失敗で戻す）を、別のタスクで
    /// 最後まで走らせる（BUG-134）。
    ///
    /// 区間の途中で呼ぶ側のフューチャが捨てられる（HTTP の切断・チャットの中止）と、監査の無い共有の付与・
    /// 解除が残る（NFR-6）。タスクにしても補償の決まりは変えない: 写し（`node_direct_share`）か監査か commit に
    /// 失敗したら、実際に変えたとき（付与は `write_tuple`・解除は `delete_tuple` が `true`）だけ戻す。タプルの
    /// 付け外しの誤りはそのまま返す。写しと監査は同じ Tx なので、片方だけが残ることは無い。
    ///
    /// 区間の全体（補償を含む）で [`ShareLease`] を持ち、同じノードのほかの付け外しとテナント撤去を待たせる。
    async fn change_share(
        &self,
        ctx: &AuthContext,
        change: ShareChange,
        audit: ShareAudit,
    ) -> Result<(), StorageError> {
        let authz = self.authz.clone();
        let db = self.db.clone();
        let ctx = ctx.clone();
        run_to_end(async move {
            let mut lease = ShareLease::acquire(&db, &ctx, audit.node_id).await?;
            let mut changed = None;
            let result = audit
                .apply(lease.conn()?, authz.as_ref(), &ctx, change, &mut changed)
                .await;
            match (&result, changed) {
                // 実際に変えた時だけ戻す（no-op を巻き戻して既存共有を壊す・権限昇格を起こすのを防ぐ）。
                (Err(_), Some(before)) => {
                    audit
                        .undo(lease, &db, authz.as_ref(), &ctx, change, before)
                        .await;
                }
                _ => lease.release().await,
            }
            result
        })
        .await
    }

    /// このノードの共有相手一覧を返す（owner 権限）。
    ///
    /// オブジェクトに**直接**書かれた viewer/editor タプルのみを返す（owner/parent や
    /// 親フォルダからの継承は含めない＝「このノードで誰に共有したか」の管理ビュー）。
    /// 相手の表示名（user は email も）は呼び出し元テナント（＋ org）のディレクトリから 1 クエリで
    /// 一括解決する（#741）。解決失敗は非致命（名前は表示補助・一覧自体は返す）。
    #[tracing::instrument(
        name = "storage.list_shares",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %node_id, count = tracing::field::Empty),
    )]
    pub async fn list_shares(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<ShareEntry>, StorageError> {
        crate::span_err::storage(
            async {
                let obj = self
                    .authorize_share_admin(ctx, node_id, AuditAction::NodeSharesList, trace_id)
                    .await?;
                let tuples = self.authz.read_tuples(&obj, None).await?;
                let mut shares = Vec::new();
                for t in tuples {
                    // viewer/editor のみ共有として扱う（owner/parent は管理対象外）。
                    let Some(role) =
                        Relation::parse(&t.relation).and_then(ShareRole::from_relation)
                    else {
                        continue;
                    };
                    let Some(target) = ShareTarget::parse_subject(&ctx.ns(), &t.user) else {
                        continue;
                    };
                    shares.push((target, role));
                }
                let profiles = crate::directory::resolve_share_profiles(
            &self.db,
            ctx,
            shares.iter().map(|(t, _)| t),
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "共有相手の表示名解決に失敗（ID 表示へフォールバック）");
            crate::directory::ShareProfiles::default()
        });
                tracing::Span::current().record("count", shares.len());
                Ok(shares
                    .into_iter()
                    .map(|(target, role)| {
                        let p = profiles.get(&target);
                        ShareEntry {
                            target,
                            role,
                            display_name: p.display_name,
                            email: p.email,
                        }
                    })
                    .collect())
            }
            .await,
        )
    }

    /// 共有管理（share/unshare/list）の前段: ノードの存在確認＋owner 認可。FGA object を返す。
    /// 一般アクセス（#338）の set/clear/get も同じ owner ゲートを再利用する（confused-deputy 防御）。
    pub(crate) async fn authorize_share_admin(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        action: AuditAction,
        trace_id: Option<&str>,
    ) -> Result<FgaObject, StorageError> {
        let node = self.load_node(ctx, node_id, false).await?;
        let obj = node_fga_object(&ctx.ns(), node.kind, node_id);
        self.require(
            ctx,
            Relation::Owner,
            &obj,
            action,
            node.kind.as_str(),
            &node_id.to_string(),
            trace_id,
        )
        .await?;
        Ok(obj)
    }

    // --- テナント・プロビジョニング/撤去（SAAS.2 / #87・admin プレーン） ---
}

#[cfg(test)]
mod tests {
    use super::validate_share_target;
    use crate::model::ShareTarget;

    #[test]
    fn validate_share_target_rejects_bad_ids() {
        // user / role とも同一ルール。正常系（role は AD group 由来の `/` を含んでも可）。
        assert!(validate_share_target(&ShareTarget::User { id: "alice".into() }).is_ok());
        assert!(validate_share_target(&ShareTarget::Role { id: "sales".into() }).is_ok());
        assert!(validate_share_target(&ShareTarget::Role {
            id: "sales/team-1".into()
        })
        .is_ok());
        // 異常系（`|`＝tenant 区切りも拒否）。
        for bad in ["", " alice", "alice ", "a:b", "a#member", "a|b", "bad\nid"] {
            assert!(
                validate_share_target(&ShareTarget::User { id: bad.into() }).is_err(),
                "user should reject {bad:?}"
            );
            assert!(
                validate_share_target(&ShareTarget::Role { id: bad.into() }).is_err(),
                "role should reject {bad:?}"
            );
        }
    }
}
