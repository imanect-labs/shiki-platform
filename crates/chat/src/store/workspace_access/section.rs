//! 会話の共有を変える区間。ロックの並び・監査・失敗したときの後始末の決まりは [`super`] の説明にある。

#[allow(clippy::wildcard_imports)]
use super::*;
use authz::ObjectType;
use storage::model::ShareRole;

/// 会話の共有を変える区間（ロックを持つトランザクション）。
pub(super) struct Section {
    store: ChatStore,
    ctx: AuthContext,
    thread_id: Uuid,
    owner: String,
    folder_id: Option<Uuid>,
    tx: Transaction<'static, Postgres>,
    /// この区間で新しく付けたタプル（失敗したら外す）。
    written: Vec<(Subject, Relation, FgaObject)>,
}

impl Section {
    /// ロックを取り、会話が生きていることを確かめて区間を開く。
    pub(super) async fn open(
        store: ChatStore,
        ctx: AuthContext,
        thread_id: Uuid,
    ) -> Result<Self, ChatError> {
        let mut tx = store.db.begin().await.map_err(map_db)?;
        set_tenant(&mut tx, ctx.tenant()).await.map_err(map_db)?;
        lock_thread(&mut tx, ctx.tenant_id(), thread_id).await?;
        let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT owner, workspace_folder_id FROM thread \
             WHERE id = $1 AND tenant_id = $2 AND org = $3 AND deleted_at IS NULL",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let (owner, folder_id) = row.ok_or(ChatError::NotFound)?;
        if let Some(folder) = folder_id {
            // 同じフォルダを使う別の会話の処理と、ドライブの共有の付け外しを待たせる。
            storage::lock_node_shares(&mut tx, folder)
                .await
                .map_err(map_storage)?;
        }
        Ok(Section {
            store,
            ctx,
            thread_id,
            owner,
            folder_id,
            tx,
            written: Vec::new(),
        })
    }

    /// 区間を閉じる。失敗なら、ロックを持ったまま新しく付けた分を外してから巻き戻す。
    pub(super) async fn finish(mut self, result: Result<(), ChatError>) -> Result<(), ChatError> {
        let written = std::mem::take(&mut self.written);
        match result {
            Ok(()) => match self.tx.commit().await {
                Ok(()) => Ok(()),
                Err(e) => {
                    undo(&self.store, written).await;
                    Err(map_db(e))
                }
            },
            Err(e) => {
                undo(&self.store, written).await;
                if let Err(rollback) = self.tx.rollback().await {
                    tracing::warn!(error = %rollback, "会話の共有の巻き戻しに失敗");
                }
                Err(e)
            }
        }
    }

    fn thread_object(&self) -> FgaObject {
        self.ctx.ns().thread(&self.thread_id.to_string())
    }

    /// 無いと分かっているタプルを付ける。新しく付けたら `true`（失敗したときに外す分として覚える）。
    ///
    /// 元からあるタプルには呼ばない。応答だけ失われた失敗の後始末で、元の共有まで消してしまう。
    async fn write(
        &mut self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, ChatError> {
        let new = match self
            .store
            .authz
            .write_tuple(subject, relation, object)
            .await
        {
            Ok(new) => new,
            Err(e) => {
                // 応答だけ失われて付いたのかが分からないので、外す分に入れる。
                self.written
                    .push((subject.clone(), relation, object.clone()));
                return Err(map_authz(e));
            }
        };
        if new {
            self.written
                .push((subject.clone(), relation, object.clone()));
        }
        Ok(new)
    }

    async fn delete(
        &self,
        subject: &Subject,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<(), ChatError> {
        self.store
            .authz
            .delete_tuple(subject, relation, object)
            .await
            .map(|_| ())
            .map_err(map_authz)
    }

    /// 会話の共有相手と、相手ごとの役割。
    async fn members(&self) -> Result<Vec<(ShareTarget, Vec<ThreadRole>)>, ChatError> {
        let tuples = self
            .store
            .authz
            .read_tuples(&self.thread_object(), None)
            .await
            .map_err(map_authz)?;
        Ok(members_of(&self.ctx, &tuples))
    }

    async fn folder_tuples(&self) -> Result<Vec<ReadTupleKey>, ChatError> {
        self.store.folder_tuples(&self.ctx, self.folder_id).await
    }

    /// 会話の持ち主が、フォルダの共有を管理できるか（ドライブの共有と同じく、フォルダの持ち主だけ）。
    async fn owner_may_share(&self, folder: &FgaObject) -> Result<bool, ChatError> {
        self.store
            .authz
            .check(
                &self.ctx.ns().user(&self.owner),
                Relation::Owner,
                folder,
                Consistency::HigherConsistency,
            )
            .await
            .map_err(map_authz)
    }

    /// 相手のいまの状態（行、無ければ表が入る前の共有の読み替え）。
    async fn grant_of(
        &mut self,
        target: &ShareTarget,
        roles: &[ThreadRole],
    ) -> Result<Option<Grant>, ChatError> {
        let (kind, id) = target_parts(target);
        let row: Option<GrantRow> = sqlx::query_as(
            "SELECT target_type, target_id, access, granted, inferred, granted_after, applied_folder_id \
             FROM thread_workspace_share \
             WHERE tenant_id = $1 AND thread_id = $2 AND target_type = $3 AND target_id = $4",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.thread_id)
        .bind(kind)
        .bind(id)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(map_db)?;
        if let Some(row) = row {
            let (_, mut grant) = parse_row(row)?;
            if let (None, Some(relation), Some(folder)) =
                (grant.granted, grant.access.relation(), grant.applied_folder)
            {
                if let Some((inferred, granted_after)) =
                    self.take_stale_claim(target, relation, folder).await?
                {
                    grant.granted = Some(relation);
                    grant.inferred = inferred;
                    grant.granted_after = granted_after;
                }
            }
            return Ok(Some(grant));
        }
        let tuples = self.folder_tuples().await?;
        let subject = target.subject(&self.ctx.ns());
        let mut claim = None;
        let mut recorded = self.recorded_elsewhere().await?;
        if let (true, Some(folder)) = (recorded.contains(&key(target)), self.folder_id) {
            claim = self
                .take_stale_claim(target, Relation::Editor, folder)
                .await?;
            if claim.is_some() {
                recorded.remove(&key(target));
            }
        }
        let grant = legacy_grant(target, &recorded, roles, self.folder_id, &tuples, &subject);
        Ok(grant.map(|grant| match claim {
            Some((inferred, granted_after)) => Grant {
                inferred,
                granted_after,
                ..grant
            },
            None => grant,
        }))
    }

    /// ほかの会話の行が「自分が付けた」と覚えているのに、その会話の共有がもう権限に見合わない（途中で失敗した削除の残り）
    /// とき、その分を引き取る。引き取らないと、この会話の共有を外しても、付けた会話が無いままタプルが残る。
    async fn take_stale_claim(
        &mut self,
        target: &ShareTarget,
        relation: Relation,
        folder_id: Uuid,
    ) -> Result<Option<(bool, Option<i64>)>, ChatError> {
        let (kind, id) = target_parts(target);
        let claims: Vec<(Uuid, bool, Option<i64>)> = sqlx::query_as(
            "SELECT thread_id, inferred, granted_after FROM thread_workspace_share \
             WHERE tenant_id = $1 AND applied_folder_id = $2 AND target_type = $3 \
               AND target_id = $4 AND granted = $5 AND thread_id <> $6 \
             ORDER BY thread_id",
        )
        .bind(self.ctx.tenant_id())
        .bind(folder_id)
        .bind(kind)
        .bind(id)
        .bind(relation.as_str())
        .bind(self.thread_id)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(map_db)?;
        for (thread, inferred, granted_after) in claims {
            if self.still_allows(thread, target, relation).await? {
                continue;
            }
            sqlx::query(
                "UPDATE thread_workspace_share \
                 SET access = 'none', granted = NULL, inferred = false, granted_after = NULL, \
                     updated_at = now() \
                 WHERE tenant_id = $1 AND thread_id = $2 AND target_type = $3 AND target_id = $4",
            )
            .bind(self.ctx.tenant_id())
            .bind(thread)
            .bind(kind)
            .bind(id)
            .execute(&mut *self.tx)
            .await
            .map_err(map_db)?;
            return Ok(Some((inferred, granted_after)));
        }
        Ok(None)
    }

    /// 相手が `thread` にいま持つ役割で、フォルダの `relation` を許せるか。
    async fn still_allows(
        &self,
        thread: Uuid,
        target: &ShareTarget,
        relation: Relation,
    ) -> Result<bool, ChatError> {
        let limit = limit_for(&self.roles_in(thread, target).await?);
        Ok(match relation {
            Relation::Editor => limit == WorkspaceAccess::Editor,
            _ => limit >= WorkspaceAccess::Viewer,
        })
    }

    async fn recorded_elsewhere(&mut self) -> Result<BTreeSet<String>, ChatError> {
        recorded_elsewhere(
            &mut self.tx,
            self.ctx.tenant_id(),
            self.thread_id,
            self.folder_id,
        )
        .await
    }

    async fn save(&mut self, target: &ShareTarget, grant: Grant) -> Result<(), ChatError> {
        let (kind, id) = target_parts(target);
        sqlx::query(
            "INSERT INTO thread_workspace_share \
               (tenant_id, thread_id, target_type, target_id, access, granted, inferred, granted_after, applied_folder_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (tenant_id, thread_id, target_type, target_id) DO UPDATE \
               SET access = excluded.access, granted = excluded.granted, inferred = excluded.inferred, \
                   granted_after = excluded.granted_after, \
                   applied_folder_id = excluded.applied_folder_id, updated_at = now()",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.thread_id)
        .bind(kind)
        .bind(id)
        .bind(grant.access.as_str())
        .bind(grant.granted.map(Relation::as_str))
        .bind(grant.inferred)
        .bind(grant.granted_after)
        .bind(grant.applied_folder)
        .execute(&mut *self.tx)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    /// 相手の作業フォルダの権限を `access` に合わせ、行に残す。
    ///
    /// 下げるときは、外してから付ける（途中で失敗しても editor が残らない）。会話の持ち主がフォルダの持ち主でなければ付けず、
    /// 反映していない（`applied_folder_id` が null）まま残す。
    async fn apply(
        &mut self,
        target: &ShareTarget,
        before: Option<Grant>,
        access: WorkspaceAccess,
    ) -> Result<(), ChatError> {
        let mut granted = before.and_then(|g| g.granted);
        let mut inferred = before.is_some_and(|g| g.inferred);
        let mut granted_after = before.and_then(|g| g.granted_after);
        let mut applied_folder = self.folder_id;
        if let Some(folder_id) = self.folder_id {
            let folder = self.ctx.ns().folder(&folder_id.to_string());
            let subject = target.subject(&self.ctx.ns());
            let want = access.relation();
            if granted == Some(Relation::Editor) && want != granted {
                self.release(target, Relation::Editor, inferred, granted_after, folder_id)
                    .await?;
                granted = None;
            }
            let old_after = granted_after;
            let mut held = None;
            if let Some(relation) = want {
                if has_tuple(&self.folder_tuples().await?, &subject, relation) {
                    // 元からある。この会話が付けたものでなければ `granted` には入れない。
                    held = granted.filter(|g| *g == relation);
                } else if self.owner_may_share(&folder).await? {
                    self.lapse_others(target, relation, folder_id).await?;
                    held = self
                        .write(&subject, relation, &folder)
                        .await?
                        .then_some(relation);
                    // いま自分で付けたと分かった。
                    inferred = false;
                    granted_after = Some(
                        storage::share_audit_mark(&mut self.tx, &self.ctx)
                            .await
                            .map_err(map_storage)?,
                    );
                } else {
                    applied_folder = None;
                }
            }
            if let Some(old) = granted.filter(|g| Some(*g) != want) {
                self.release(target, old, inferred, old_after, folder_id)
                    .await?;
            }
            granted = held;
            inferred = inferred && granted == Some(Relation::Editor);
            granted_after = granted_after.filter(|_| granted.is_some() && !inferred);
        }
        self.save(
            target,
            Grant {
                access,
                granted,
                inferred,
                granted_after,
                applied_folder,
            },
        )
        .await
    }

    /// ほかの会話が反映済みにしている同じ権限を、失効として扱う。
    ///
    /// タプルが無いのを確かめて新しく付けるときに呼ぶ。反映済みなのに無いなら、ドライブの側で外されている。残しておくと、
    /// これから付けるタプルをその会話のものと取り違え、引き継ぎで権限を復活させてしまう。
    async fn lapse_others(
        &mut self,
        target: &ShareTarget,
        relation: Relation,
        folder_id: Uuid,
    ) -> Result<(), ChatError> {
        let (kind, id) = target_parts(target);
        sqlx::query(
            "UPDATE thread_workspace_share \
             SET access = 'none', granted = NULL, inferred = false, granted_after = NULL, \
                 updated_at = now() \
             WHERE tenant_id = $1 AND applied_folder_id = $2 AND target_type = $3 \
               AND target_id = $4 AND access = $5 AND thread_id <> $6",
        )
        .bind(self.ctx.tenant_id())
        .bind(folder_id)
        .bind(kind)
        .bind(id)
        .bind(relation.as_str())
        .bind(self.thread_id)
        .execute(&mut *self.tx)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    /// この会話が付けたタプルを手放す。同じフォルダを使うほかの会話が要るなら、その会話の分として引き継いで残す。
    async fn release(
        &mut self,
        target: &ShareTarget,
        relation: Relation,
        inferred: bool,
        granted_after: Option<i64>,
        folder_id: Uuid,
    ) -> Result<(), ChatError> {
        let (kind, id) = target_parts(target);
        let heirs: Vec<Uuid> = sqlx::query_scalar(
            "SELECT s.thread_id FROM thread_workspace_share s \
             JOIN thread t ON t.id = s.thread_id AND t.tenant_id = $1 AND t.org = $7 \
               AND t.deleted_at IS NULL \
             WHERE s.tenant_id = $1 AND s.applied_folder_id = $2 AND s.target_type = $3 \
               AND s.target_id = $4 AND s.access = $5 AND s.thread_id <> $6 \
             ORDER BY s.thread_id",
        )
        .bind(self.ctx.tenant_id())
        .bind(folder_id)
        .bind(kind)
        .bind(id)
        .bind(relation.as_str())
        .bind(self.thread_id)
        .bind(self.ctx.org())
        .fetch_all(&mut *self.tx)
        .await
        .map_err(map_db)?;
        // 行だけでは決めない。その会話の共有が外れていれば、行が残っていても引き継がせない。
        let mut heir = None;
        for thread in heirs {
            if self.still_allows(thread, target, relation).await? {
                heir = Some(thread);
                break;
            }
        }
        if let Some(heir) = heir {
            sqlx::query(
                "UPDATE thread_workspace_share \
                 SET inferred = CASE WHEN granted IS NULL THEN $6 ELSE inferred END, \
                     granted_after = CASE WHEN granted IS NULL THEN $7 ELSE granted_after END, \
                     granted = coalesce(granted, $5), updated_at = now() \
                 WHERE tenant_id = $1 AND thread_id = $2 AND target_type = $3 AND target_id = $4",
            )
            .bind(self.ctx.tenant_id())
            .bind(heir)
            .bind(kind)
            .bind(id)
            .bind(relation.as_str())
            .bind(inferred)
            .bind(granted_after)
            .execute(&mut *self.tx)
            .await
            .map_err(map_db)?;
            return Ok(());
        }
        if self
            .held_by_drive(target, relation, inferred, granted_after, folder_id)
            .await?
        {
            return Ok(());
        }
        // この会話が新しく付けたタプルなら、古い会話が頼っていることは無い。推定のときだけ確かめる。
        if inferred && self.kept_by_older_share(target, folder_id).await? {
            return Ok(());
        }
        let subject = target.subject(&self.ctx.ns());
        let folder = self.ctx.ns().folder(&folder_id.to_string());
        self.delete(&subject, relation, &folder).await
    }

    /// 同じ権限を、ドライブの共有としても付けているか。
    ///
    /// この会話が新しく付けたタプルなら、その後にドライブで付いた共有だけを数える（付けたときにタプルは無かったので、前の
    /// 共有はもう続いていない）。推定なら、最後のドライブの共有より後に、前の版が同じフォルダの会話の共有を外していないことも
    /// 確かめる。前の版はドライブの分も一緒に消し、フォルダの側に記録を残さなかった。
    async fn held_by_drive(
        &mut self,
        target: &ShareTarget,
        relation: Relation,
        inferred: bool,
        granted_after: Option<i64>,
        folder_id: Uuid,
    ) -> Result<bool, ChatError> {
        let Some(role) = ShareRole::from_relation(relation) else {
            return Ok(false);
        };
        let shared =
            storage::explicit_folder_share(&mut self.tx, &self.ctx, folder_id, target, role)
                .await
                .map_err(map_storage)?;
        let Some(shared) = shared else {
            return Ok(false);
        };
        if !inferred {
            return Ok(granted_after.is_some_and(|mark| shared > mark));
        }
        // いまの版の解除は `workspace_granted` を残す。無いものが前の版。
        let unshared: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT object_id FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND object_type = 'thread' AND id > $3 \
               AND action = $4 AND decision = 'allow' \
               AND metadata -> 'target' = $5 AND metadata -> 'role' = $6 \
               AND NOT jsonb_exists(metadata, 'workspace_granted')",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.ctx.org())
        .bind(shared)
        .bind(AuditAction::ThreadUnshare.as_str())
        .bind(json!(target))
        .bind(json!(ThreadRole::Editor))
        .fetch_all(&mut *self.tx)
        .await
        .map_err(map_db)?;
        if unshared.is_empty() {
            return Ok(true);
        }
        let threads: Vec<Uuid> = unshared
            .iter()
            .filter_map(|id| Uuid::parse_str(id).ok())
            .collect();
        // 別のフォルダの会話だと分かるものだけを除く。もう無い会話は、同じフォルダだったとみなす。
        let elsewhere: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread \
             WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) \
               AND workspace_folder_id IS DISTINCT FROM $4",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.ctx.org())
        .bind(&threads)
        .bind(folder_id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(map_db)?;
        Ok(usize::try_from(elsewhere).is_ok_and(|n| n == unshared.len()))
    }

    /// 同じフォルダを使うほかの会話が、表が入る前に同じ相手へ編集で共有しているか（行が無い共有）。
    ///
    /// 相手が共有されている会話を 1 回で引いてから、同じフォルダを使うものに絞る。フォルダを使う会話の数だけ問わない。
    async fn kept_by_older_share(
        &mut self,
        target: &ShareTarget,
        folder_id: Uuid,
    ) -> Result<bool, ChatError> {
        let subject = target.subject(&self.ctx.ns());
        let shared: Vec<Uuid> = self
            .store
            .authz
            .read_subject_objects(&subject, ObjectType::Thread)
            .await
            .map_err(map_authz)?
            .iter()
            .filter_map(|object| object.split_once(':'))
            .filter_map(|(_, id)| self.ctx.ns().strip_object_id(id))
            .filter_map(|id| Uuid::parse_str(id).ok())
            .collect();
        let (kind, id) = target_parts(target);
        let others: Vec<Uuid> = sqlx::query_scalar(
            "SELECT t.id FROM thread t \
             WHERE t.tenant_id = $1 AND t.org = $2 AND t.workspace_folder_id = $3 AND t.id <> $4 \
               AND t.deleted_at IS NULL AND t.id = ANY($7) \
               AND NOT EXISTS (SELECT 1 FROM thread_workspace_share s \
                 WHERE s.tenant_id = $1 AND s.thread_id = t.id \
                   AND s.target_type = $5 AND s.target_id = $6) \
             ORDER BY t.id",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.ctx.org())
        .bind(folder_id)
        .bind(self.thread_id)
        .bind(kind)
        .bind(id)
        .bind(&shared)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(map_db)?;
        // 閲覧・コメントだけの共有を、1 回の照会でまとめて落とす。残りは、部署を通した編集でなく直接の共有かを確かめ、
        // 1 つ見つかれば終わる。
        let checks: Vec<CheckTuple> = others
            .iter()
            .map(|thread| CheckTuple {
                subject: subject.clone(),
                relation: Relation::Editor,
                object: self.ctx.ns().thread(&thread.to_string()),
            })
            .collect();
        if checks.is_empty() {
            return Ok(false);
        }
        let editable = self
            .store
            .authz
            .batch_check(&checks, Consistency::HigherConsistency)
            .await
            .map_err(map_authz)?;
        let editors = others
            .into_iter()
            .zip(editable)
            .filter_map(|(thread, editor)| editor.then_some(thread));
        for thread in editors {
            let tuples = self
                .store
                .authz
                .read_tuples(
                    &self.ctx.ns().thread(&thread.to_string()),
                    Some(Relation::Editor),
                )
                .await
                .map_err(map_authz)?;
            if has_tuple(&tuples, &subject, Relation::Editor) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// この会話が付けた分をすべて外し、行を消す。
    async fn clear(
        &mut self,
        target: &ShareTarget,
        before: Option<Grant>,
    ) -> Result<(), ChatError> {
        if let Some(Grant {
            granted: Some(relation),
            inferred,
            granted_after,
            applied_folder: Some(folder_id),
            ..
        }) = before
        {
            self.release(target, relation, inferred, granted_after, folder_id)
                .await?;
        }
        let (kind, id) = target_parts(target);
        sqlx::query(
            "DELETE FROM thread_workspace_share \
             WHERE tenant_id = $1 AND thread_id = $2 AND target_type = $3 AND target_id = $4",
        )
        .bind(self.ctx.tenant_id())
        .bind(self.thread_id)
        .bind(kind)
        .bind(id)
        .execute(&mut *self.tx)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    async fn audit(
        &mut self,
        action: AuditAction,
        metadata: serde_json::Value,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        record_on(
            &mut self.tx,
            &self.ctx,
            AuditEntry {
                action,
                object_type: "thread",
                object_id: &self.thread_id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata,
            },
            Chain::No,
        )
        .await
        .map_err(map_storage)
    }

    pub(super) async fn share(
        &mut self,
        target: &ShareTarget,
        role: ThreadRole,
        access: Option<WorkspaceAccess>,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        let roles = self.roles_of(target).await?;
        let had_role = roles.contains(&role);
        let before = self.grant_of(target, &roles).await?;
        // 指定が無ければ、同じ役割の共有のやり直しは今の権限のまま。新しい役割なら既定まで上げる（下げない）。
        let access = match access {
            None if had_role => before.map_or_else(|| default_for(&roles), |g| g.access),
            None => default_access(role).max(before.map_or(WorkspaceAccess::None, |g| g.access)),
            // 編集でも共有している相手を、別の役割の共有で「なし」にしない。
            Some(a) if roles.contains(&ThreadRole::Editor) => a.max(WorkspaceAccess::Viewer),
            Some(a) => a,
        };
        // 途中で失敗した削除などで、会話の役割より広い許可が行に残っていても、いまの役割で許せるところまでにする。
        let after: Vec<ThreadRole> = roles.iter().copied().chain([role]).collect();
        let access = access.min(limit_for(&after));
        // 役割の既定より広い権限は、フォルダの持ち主だけが許せる。黙って付けないと、許したつもりになる。
        if let Some(folder_id) = self.folder_id {
            let folder = self.ctx.ns().folder(&folder_id.to_string());
            if access > default_access(role)
                && before.is_none_or(|g| g.access < access)
                && !self.owner_may_share(&folder).await?
            {
                return Err(ChatError::Invalid(
                    "あなたはこの作業フォルダーの持ち主ではないため、相手に許可できません".into(),
                ));
            }
        }
        self.audit(
            AuditAction::ThreadShare,
            json!({ "target": target, "role": role, "workspace_access": access }),
            trace_id,
        )
        .await?;
        let subject = target.subject(&self.ctx.ns());
        let thread = self.thread_object();
        if !had_role {
            self.write(&subject, role.relation(), &thread).await?;
        }
        self.apply(target, before, access).await
    }

    pub(super) async fn unshare(
        &mut self,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        let roles = self.roles_of(target).await?;
        let before = self.grant_of(target, &roles).await?;
        self.audit(
            AuditAction::ThreadUnshare,
            unshare_metadata(target, role, before),
            trace_id,
        )
        .await?;
        // フォルダを先に外す。会話を先に外すと、フォルダで失敗したときに相手が一覧から消え、やり直せなくなる。
        let rest: Vec<ThreadRole> = roles.iter().copied().filter(|r| *r != role).collect();
        if rest.is_empty() {
            self.clear(target, before).await?;
        } else if role == ThreadRole::Editor {
            // 会話を編集できなくなるので、フォルダの編集も外す。
            if let Some(grant) = before {
                self.apply(target, before, grant.access.min(WorkspaceAccess::Viewer))
                    .await?;
            }
        }
        let subject = target.subject(&self.ctx.ns());
        self.delete(&subject, role.relation(), &self.thread_object())
            .await
    }

    async fn roles_of(&self, target: &ShareTarget) -> Result<Vec<ThreadRole>, ChatError> {
        self.roles_in(self.thread_id, target).await
    }

    /// 相手が `thread` に持つ、直接の共有の役割。
    async fn roles_in(
        &self,
        thread: Uuid,
        target: &ShareTarget,
    ) -> Result<Vec<ThreadRole>, ChatError> {
        let tuples = self
            .store
            .authz
            .read_tuples(&self.ctx.ns().thread(&thread.to_string()), None)
            .await
            .map_err(map_authz)?;
        Ok(members_of(&self.ctx, &tuples)
            .into_iter()
            .find(|(t, _)| t == target)
            .map(|(_, roles)| roles)
            .unwrap_or_default())
    }

    /// 相手 1 人の会話の共有をすべて外し、外した件数を返す（会話の削除）。
    pub(super) async fn unshare_target(
        &mut self,
        target: &ShareTarget,
        trace_id: Option<&str>,
    ) -> Result<usize, ChatError> {
        let roles = self.roles_of(target).await?;
        let before = self.grant_of(target, &roles).await?;
        for role in &roles {
            self.audit(
                AuditAction::ThreadUnshare,
                unshare_metadata(target, *role, before),
                trace_id,
            )
            .await?;
        }
        self.clear(target, before).await?;
        let subject = target.subject(&self.ctx.ns());
        for role in &roles {
            self.delete(&subject, role.relation(), &self.thread_object())
                .await?;
        }
        Ok(roles.len())
    }

    /// フォルダへまだ反映していない相手に、許したとおりの権限を付ける。
    pub(super) async fn sync(&mut self) -> Result<(), ChatError> {
        let Some(folder_id) = self.folder_id else {
            return Ok(());
        };
        let folder_tuples = self.folder_tuples().await?;
        let mut grants = load_grants(&mut self.tx, self.ctx.tenant_id(), self.thread_id).await?;
        let recorded = self.recorded_elsewhere().await?;
        for (target, roles) in self.members().await? {
            let row = grants.remove(&key(&target)).map(|(_, g)| g);
            match row {
                // 反映済みで、会話の役割に合っていれば触らない。ドライブの側で後から外された権限を付け直さない。
                Some(g) if g.applied_folder == Some(folder_id) && g.access <= limit_for(&roles) => {
                }
                // 会話の役割が減っていれば、いまの役割で許せるところまでにする。
                Some(g) => {
                    self.apply(&target, Some(g), g.access.min(limit_for(&roles)))
                        .await?;
                }
                None => {
                    let subject = target.subject(&self.ctx.ns());
                    let legacy = legacy_grant(
                        &target,
                        &recorded,
                        &roles,
                        self.folder_id,
                        &folder_tuples,
                        &subject,
                    )
                    .is_some();
                    if !legacy && default_for(&roles) > WorkspaceAccess::None {
                        self.apply(&target, None, default_for(&roles)).await?;
                    }
                }
            }
        }
        // 会話の共有がもう無い相手の行（途中で失敗した削除の残り）は、付けた分ごと片付ける。
        for (target, grant) in grants.into_values() {
            self.clear(&target, Some(grant)).await?;
        }
        Ok(())
    }
}

/// 解除の監査の中身。`workspace_granted` は、この会話が作業フォルダに付けていた権限（無ければ null）。キーがあることで
/// 前の版の解除と見分ける（[`Section::held_by_drive`]）ので、null でも省かない。
fn unshare_metadata(
    target: &ShareTarget,
    role: ThreadRole,
    before: Option<Grant>,
) -> serde_json::Value {
    let granted = before.and_then(|g| g.granted).map(Relation::as_str);
    json!({ "target": target, "role": role, "workspace_granted": granted })
}

/// 失敗した区間で新しく付けたタプルを、逆順に外す。
async fn undo(store: &ChatStore, written: Vec<(Subject, Relation, FgaObject)>) {
    for (subject, relation, object) in written.into_iter().rev() {
        if let Err(e) = store.authz.delete_tuple(&subject, relation, &object).await {
            tracing::error!(error = %e, object = object.as_str(), "付けた共有を外せなかった（権限が残ったかもしれない）");
        }
    }
}
