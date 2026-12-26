//! `ChatStore`: 会話を共有した相手の、作業フォルダの権限を合わせる**ただ 1 つの場所**。
//!
//! 共有・解除・フォルダができたとき・会話の削除は、どれもここの [`Section`] を通してフォルダのタプルを変える。
//! ほかの場所からフォルダのタプルを直接書かない。
//!
//! # 決まり
//!
//! - 会話を編集で共有した相手には、フォルダの viewer を付ける。editor は、持ち主が許した相手にだけ付ける。閲覧・コメントで
//!   共有した相手には付けない。持ち主が許せば viewer を付ける。
//! - 許した権限は表 `thread_workspace_share` に相手ごとに持つ（フォルダは共有の後にできることがある）。
//! - 外すのは**この会話が新しく付けたタプルだけ**（`granted`）。先にドライブで共有されていた分は残す。同じフォルダを使う
//!   ほかの会話が同じ権限を要るときは、消さずにその会話の分として引き継ぐ。
//! - 付けられるのは、会話の持ち主自身がフォルダに持つ権限まで（持っていない権限を人に配らない）。足りないうちは
//!   許した内容だけを覚え、持ち主が権限を持ったら次の同期で付ける。
//! - 表が入る前の共有（行が無い）で付いた editor は自動では下げない。その会話が付けたものとみなし、解除で消す。
//!
//! # 並びと失敗
//!
//! 会話・フォルダの順に advisory lock を取り、終わるまで持つ。監査はタプルより先に同じトランザクションへ書くので、監査に失敗したら何も変えない。
//! 途中で失敗したら、この区間で新しく付けた分だけを外す。外した分は付け直さない（権限が多く残る側に倒さない）。
//! 会話の削除は相手 1 人ごとに区間を分け、外し終えた相手の監査を、後の相手の失敗で失わない。
//! 区間は別のタスクで最後まで走らせる（HTTP の切断で途中に止まらない）。

#[allow(clippy::wildcard_imports)]
use super::*;

use std::collections::{BTreeMap, BTreeSet};

use authz::{AuthContext, CheckTuple, Consistency, FgaObject, ReadTupleKey, Relation, Subject};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use storage::db_tenant::{begin_tenant_tx, set_tenant};
use storage::model::ShareTarget;
use storage::NodeKind;
use tracing::Instrument as _;
use uuid::Uuid;

use super::threads::{map_db, map_storage};
use crate::model::{ThreadRole, WorkspaceAccess};

mod section;

use section::Section;

/// 共有相手 1 件（[`ChatStore::list_thread_shares`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadShare {
    pub target: ShareTarget,
    pub role: ThreadRole,
    /// 会話の共有で許している、作業フォルダの権限。
    pub workspace_access: WorkspaceAccess,
    /// 会話の外（ドライブや部署の共有、親フォルダからの継承）で、それより広い権限があるときの権限。会話からは下げられない。
    pub workspace_wider_access: Option<WorkspaceAccess>,
    /// 許しているが、フォルダにはまだ付いていない（会話の持ち主の権限が足りないか、反映に失敗した）。次に AI が
    /// フォルダを使うときに付く。
    pub workspace_pending: bool,
}

/// 表の 1 行（表が入る前の共有は [`Section::grant_of`] が行の形に読み替える）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grant {
    access: WorkspaceAccess,
    granted: Option<Relation>,
    /// `granted` が、表が入る前の共有からの推定か（[`legacy_grant`]）。
    inferred: bool,
    applied_folder: Option<Uuid>,
}

fn map_authz(e: impl std::fmt::Display) -> ChatError {
    ChatError::Internal(e.to_string())
}

fn target_parts(target: &ShareTarget) -> (&'static str, &str) {
    match target {
        ShareTarget::User { id } => ("user", id),
        ShareTarget::Role { id } => ("role", id),
    }
}

/// 会話の役割に、何も指定しないときに付ける作業フォルダの権限。
fn default_access(role: ThreadRole) -> WorkspaceAccess {
    match role {
        ThreadRole::Editor => WorkspaceAccess::Viewer,
        ThreadRole::Viewer | ThreadRole::Commenter => WorkspaceAccess::None,
    }
}

/// 行が無い共有に付ける権限（一覧・共有のやり直し・同期で同じ値を使う）。
fn default_for(roles: &[ThreadRole]) -> WorkspaceAccess {
    roles
        .iter()
        .map(|r| default_access(*r))
        .max()
        .unwrap_or(WorkspaceAccess::None)
}

/// いまの会話の役割で許せる、いちばん広い権限。
fn limit_for(roles: &[ThreadRole]) -> WorkspaceAccess {
    if roles.contains(&ThreadRole::Editor) {
        WorkspaceAccess::Editor
    } else if roles.is_empty() {
        WorkspaceAccess::None
    } else {
        WorkspaceAccess::Viewer
    }
}

/// 会話の役割に合わない権限の指定を断る。
fn validate_access(role: ThreadRole, access: WorkspaceAccess) -> Result<(), ChatError> {
    match (role, access) {
        (ThreadRole::Editor, WorkspaceAccess::None) => Err(ChatError::Invalid(
            "会話を編集で共有する相手には、作業フォルダーの閲覧か編集を選んでください".into(),
        )),
        (ThreadRole::Viewer | ThreadRole::Commenter, WorkspaceAccess::Editor) => {
            Err(ChatError::Invalid(
                "作業フォルダーの編集を許可できるのは、会話を編集で共有する相手だけです".into(),
            ))
        }
        _ => Ok(()),
    }
}

fn has_tuple(tuples: &[ReadTupleKey], subject: &Subject, relation: Relation) -> bool {
    tuples
        .iter()
        .any(|t| t.user == subject.as_str() && t.relation == relation.as_str())
}

/// 行が無い共有（表が入る前）を行の形に読む。編集で共有した相手に editor のタプルがあるときだけ `Some`。
///
/// `recorded` は、ほかの会話が自分で付けたと記録している相手（[`recorded_elsewhere`]）。そのタプルは、この会話のもの
/// とみなさない。
fn legacy_grant(
    target: &ShareTarget,
    recorded: &BTreeSet<String>,
    roles: &[ThreadRole],
    folder: Option<Uuid>,
    folder_tuples: &[ReadTupleKey],
    subject: &Subject,
) -> Option<Grant> {
    (roles.contains(&ThreadRole::Editor)
        && has_tuple(folder_tuples, subject, Relation::Editor)
        && !recorded.contains(&key(target)))
    .then_some(Grant {
        access: WorkspaceAccess::Editor,
        granted: Some(Relation::Editor),
        inferred: true,
        applied_folder: folder,
    })
}

type GrantRow = (String, String, String, Option<String>, bool, Option<Uuid>);

fn parse_row(row: GrantRow) -> Result<(ShareTarget, Grant), ChatError> {
    let (kind, id, access, granted, inferred, applied_folder) = row;
    let target = match kind.as_str() {
        "role" => ShareTarget::Role { id },
        _ => ShareTarget::User { id },
    };
    let access = WorkspaceAccess::parse(&access)
        .ok_or_else(|| ChatError::Internal(format!("作業フォルダの権限が不正: {access}")))?;
    Ok((
        target,
        Grant {
            access,
            granted: granted.as_deref().and_then(Relation::parse),
            inferred,
            applied_folder,
        },
    ))
}

async fn lock(
    tx: &mut Transaction<'static, Postgres>,
    kind: &str,
    tenant: &str,
    id: Uuid,
) -> Result<(), ChatError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{kind}:{tenant}|{id}"))
        .execute(&mut **tx)
        .await
        .map_err(map_db)?;
    Ok(())
}

/// 区間を別のタスクで最後まで走らせる。呼ぶ側が捨てられても途中で止まらない。
async fn run_to_end<T: Send + 'static>(
    fut: impl std::future::Future<Output = Result<T, ChatError>> + Send + 'static,
) -> Result<T, ChatError> {
    tokio::spawn(fut.in_current_span())
        .await
        .unwrap_or_else(|e| Err(ChatError::Internal(format!("会話の共有の処理が中断: {e}"))))
}

fn node_object(ctx: &AuthContext, kind: NodeKind, id: Uuid) -> FgaObject {
    match kind {
        NodeKind::Folder => ctx.ns().folder(&id.to_string()),
        NodeKind::File => ctx.ns().file(&id.to_string()),
    }
}

fn key(target: &ShareTarget) -> String {
    let (kind, id) = target_parts(target);
    format!("{kind}:{id}")
}

/// 会話のタプルを、相手ごとの役割にまとめる（owner は含めない）。
fn members_of(ctx: &AuthContext, tuples: &[ReadTupleKey]) -> Vec<(ShareTarget, Vec<ThreadRole>)> {
    let mut out: Vec<(ShareTarget, Vec<ThreadRole>)> = Vec::new();
    for t in tuples {
        let Some(role) = Relation::parse(&t.relation).and_then(ThreadRole::from_relation) else {
            continue;
        };
        let Some(target) = ShareTarget::parse_subject(&ctx.ns(), &t.user) else {
            continue;
        };
        match out.iter_mut().find(|(known, _)| *known == target) {
            Some((_, roles)) => roles.push(role),
            None => out.push((target, vec![role])),
        }
    }
    out
}

/// 同じフォルダを使うほかの会話が、自分で新しく付けた editor の相手（推定の行は含めない）。
async fn recorded_elsewhere(
    conn: &mut sqlx::PgConnection,
    tenant_id: &str,
    thread_id: Uuid,
    folder_id: Option<Uuid>,
) -> Result<BTreeSet<String>, ChatError> {
    let Some(folder_id) = folder_id else {
        return Ok(BTreeSet::new());
    };
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT target_type, target_id FROM thread_workspace_share \
         WHERE tenant_id = $1 AND applied_folder_id = $2 AND thread_id <> $3 \
           AND granted = 'editor' AND NOT inferred",
    )
    .bind(tenant_id)
    .bind(folder_id)
    .bind(thread_id)
    .fetch_all(conn)
    .await
    .map_err(map_db)?;
    Ok(rows
        .into_iter()
        .map(|(kind, id)| format!("{kind}:{id}"))
        .collect())
}

async fn load_grants(
    conn: &mut sqlx::PgConnection,
    tenant_id: &str,
    thread_id: Uuid,
) -> Result<BTreeMap<String, (ShareTarget, Grant)>, ChatError> {
    let rows: Vec<GrantRow> = sqlx::query_as(
        "SELECT target_type, target_id, access, granted, inferred, applied_folder_id \
         FROM thread_workspace_share WHERE tenant_id = $1 AND thread_id = $2",
    )
    .bind(tenant_id)
    .bind(thread_id)
    .fetch_all(conn)
    .await
    .map_err(map_db)?;
    rows.into_iter()
        .map(|row| parse_row(row).map(|(target, grant)| (key(&target), (target, grant))))
        .collect()
}

impl ChatStore {
    async fn load_grants(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<BTreeMap<String, (ShareTarget, Grant)>, ChatError> {
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant())
            .await
            .map_err(map_db)?;
        let grants = load_grants(&mut tx, ctx.tenant_id(), thread_id).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(grants)
    }

    async fn folder_tuples(
        &self,
        ctx: &AuthContext,
        folder_id: Option<Uuid>,
    ) -> Result<Vec<ReadTupleKey>, ChatError> {
        let Some(folder_id) = folder_id else {
            return Ok(Vec::new());
        };
        self.authz
            .read_tuples(&ctx.ns().folder(&folder_id.to_string()), None)
            .await
            .map_err(map_authz)
    }

    /// 会話を共有する（owner 権限）。作業フォルダの権限は役割の既定にする。
    pub async fn share_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        self.share_thread_with_workspace(ctx, thread_id, target, role, None, trace_id)
            .await
    }

    /// 会話を共有し、相手の作業フォルダの権限も決める（owner 権限）。
    ///
    /// 既に共有している相手に呼ぶと、作業フォルダの権限だけを `access` に変える。`access` が `None` なら、新しい共有は
    /// 役割の既定（編集は閲覧、閲覧・コメントはなし）、共有済みの相手は今のままにする。
    pub async fn share_thread_with_workspace(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        access: Option<WorkspaceAccess>,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        if let Some(access) = access {
            validate_access(role, access)?;
        }
        self.require_thread(
            ctx,
            thread_id,
            Relation::Owner,
            AuditAction::ThreadShare,
            trace_id,
        )
        .await?;
        let (store, ctx, target) = (self.clone(), ctx.clone(), target.clone());
        let trace_id = trace_id.map(str::to_owned);
        run_to_end(async move {
            let mut section = Section::open(store, ctx, thread_id).await?;
            let result = section
                .share(&target, role, access, trace_id.as_deref())
                .await;
            section.finish(result).await
        })
        .await
    }

    /// 共有を解除する（owner 権限・冪等）。この会話が付けた作業フォルダの権限も外す。
    pub async fn unshare_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Owner,
            AuditAction::ThreadUnshare,
            trace_id,
        )
        .await?;
        let (store, ctx, target) = (self.clone(), ctx.clone(), target.clone());
        let trace_id = trace_id.map(str::to_owned);
        run_to_end(async move {
            let mut section = Section::open(store, ctx, thread_id).await?;
            let result = section.unshare(&target, role, trace_id.as_deref()).await;
            section.finish(result).await
        })
        .await
    }

    /// 会話の共有をすべて外し、外した件数を返す（会話の削除の前段・認可は呼ぶ側で済ませる）。
    pub(super) async fn revoke_all_shares(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<usize, ChatError> {
        let tuples = self
            .authz
            .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
            .await
            .map_err(map_authz)?;
        let rows = self.load_grants(ctx, thread_id).await?;
        // 会話のタプルが外から消えていて、行だけが残った相手も片付ける。
        let mut targets: BTreeMap<String, ShareTarget> = rows
            .into_iter()
            .map(|(k, (target, _))| (k, target))
            .collect();
        for (target, _) in members_of(ctx, &tuples) {
            targets.insert(key(&target), target);
        }
        let mut revoked = 0;
        for target in targets.into_values() {
            let (store, ctx) = (self.clone(), ctx.clone());
            let trace_id = trace_id.map(str::to_owned);
            revoked += run_to_end(async move {
                let mut section = Section::open(store, ctx, thread_id).await?;
                let result = section.unshare_target(&target, trace_id.as_deref()).await;
                let count = *result.as_ref().unwrap_or(&0);
                section.finish(result.map(|_| ())).await?;
                Ok(count)
            })
            .await?;
        }
        Ok(revoked)
    }

    /// 削除のトランザクションで共有の付け外しを止め、共有が残っていないかを返す。
    pub(super) async fn lock_shares_and_check_empty(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<bool, ChatError> {
        lock(tx, "thread_workspace", ctx.tenant_id(), thread_id).await?;
        let tuples = self
            .authz
            .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
            .await
            .map_err(map_authz)?;
        Ok(members_of(ctx, &tuples).is_empty())
    }

    /// 作業フォルダができた後に、共有相手へ許したとおりの権限を付ける（冪等）。
    ///
    /// AI の実行がフォルダを使う直前に呼ぶ。反映済みの相手には触らない。
    pub async fn sync_workspace(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<(), ChatError> {
        let (store, ctx) = (self.clone(), ctx.clone());
        run_to_end(async move {
            let mut section = Section::open(store, ctx, thread_id).await?;
            let result = section.sync().await;
            section.finish(result).await
        })
        .await
    }

    /// 会話の持ち主の ID。
    pub(crate) async fn thread_owner(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<String, ChatError> {
        sqlx::query_scalar(
            "SELECT owner FROM thread \
             WHERE id = $1 AND tenant_id = $2 AND org = $3 AND deleted_at IS NULL",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?
        .ok_or(ChatError::NotFound)
    }

    /// 話している人が、作業フォルダへ書き込めるか。
    ///
    /// フォルダがあれば、その人のフォルダの editor で決める。まだ無ければ、作ってよい人か
    /// （[`Self::may_create_workspace`]）で決める。
    pub async fn workspace_writable(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<bool, ChatError> {
        let Some(folder_id) = self.workspace_folder_id(thread_id, ctx.tenant_id()).await? else {
            return self.may_create_workspace(ctx, thread_id).await;
        };
        if self.can_edit_folder(ctx, folder_id).await? {
            return Ok(true);
        }
        // 許しているのに、まだ反映していないだけかもしれない。閲覧だけの相手の実行ごとにロックを取らないよう、
        // 反映待ちの編集の許可があるときだけ合わせる。
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant())
            .await
            .map_err(map_db)?;
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM thread_workspace_share \
             WHERE tenant_id = $1 AND thread_id = $2 AND access = 'editor' \
               AND applied_folder_id IS DISTINCT FROM $3)",
        )
        .bind(ctx.tenant_id())
        .bind(thread_id)
        .bind(folder_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        if !pending {
            return Ok(false);
        }
        self.sync_workspace(ctx, thread_id).await?;
        self.can_edit_folder(ctx, folder_id).await
    }

    /// `user` がフォルダを編集できるか。
    pub(crate) async fn user_can_edit_folder(
        &self,
        ctx: &AuthContext,
        user: &str,
        folder: Uuid,
    ) -> Result<bool, ChatError> {
        self.authz
            .check(
                &ctx.ns().user(user),
                Relation::Editor,
                &ctx.ns().folder(&folder.to_string()),
                Consistency::HigherConsistency,
            )
            .await
            .map_err(map_authz)
    }

    async fn can_edit_folder(&self, ctx: &AuthContext, folder: Uuid) -> Result<bool, ChatError> {
        self.authz
            .check(
                &ctx.subject(),
                Relation::Editor,
                &ctx.ns().folder(&folder.to_string()),
                Consistency::HigherConsistency,
            )
            .await
            .map_err(map_authz)
    }

    /// 作業フォルダを作ってよいか。会話の持ち主と、フォルダの編集を許した相手だけ。
    pub(crate) async fn may_create_workspace(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<bool, ChatError> {
        let me = &ctx.principal().id;
        if self.thread_owner(ctx, thread_id).await? == *me {
            return Ok(true);
        }
        let grants = self.load_grants(ctx, thread_id).await?;
        if !grants
            .values()
            .any(|(_, g)| g.access == WorkspaceAccess::Editor)
        {
            return Ok(false);
        }
        // 許可の行だけでなく、いまも会話を編集で共有しているかを確かめる。
        let tuples = self
            .authz
            .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
            .await
            .map_err(map_authz)?;
        let allowed: Vec<ShareTarget> = members_of(ctx, &tuples)
            .into_iter()
            .filter(|(target, roles)| {
                limit_for(roles) == WorkspaceAccess::Editor
                    && grants
                        .get(&key(target))
                        .is_some_and(|(_, g)| g.access == WorkspaceAccess::Editor)
            })
            .map(|(target, _)| target)
            .collect();
        if allowed.contains(&ShareTarget::User { id: me.clone() }) {
            return Ok(true);
        }
        let roles: Vec<CheckTuple> = allowed
            .iter()
            .filter_map(|target| match target {
                ShareTarget::Role { id } => Some(CheckTuple {
                    subject: ctx.subject(),
                    relation: Relation::Member,
                    object: ctx.ns().role(id),
                }),
                ShareTarget::User { .. } => None,
            })
            .collect();
        if roles.is_empty() {
            return Ok(false);
        }
        let member = self
            .authz
            .batch_check(&roles, Consistency::HigherConsistency)
            .await
            .map_err(map_authz)?;
        Ok(member.contains(&true))
    }

    /// 新しく作った作業フォルダと、その中のファイルの持ち主を、会話の持ち主にそろえる。
    ///
    /// 対象は、呼ぶ側が作ったばかりで、`ctx` の主体が持ち主のものだけ。監査に残し、別のタスクで最後まで走らせる。
    /// 失敗したら呼ぶ前の持ち主に戻す（呼ぶ側が消せるように）。
    pub(crate) async fn hand_over_node(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        kind: NodeKind,
        node_id: Uuid,
        owner: &str,
    ) -> Result<(), ChatError> {
        let (store, ctx, owner) = (self.clone(), ctx.clone(), owner.to_owned());
        run_to_end(async move {
            let object = node_object(&ctx, kind, node_id);
            let me = ctx.subject();
            let mine = store
                .authz
                .check(&me, Relation::Owner, &object, Consistency::HigherConsistency)
                .await
                .map_err(map_authz)?;
            if !mine {
                return Err(ChatError::Forbidden);
            }
            let result = store
                .move_node_owner(&ctx, thread_id, kind, node_id, &owner)
                .await;
            if result.is_err() {
                // 元の持ち主を戻してから、新しい持ち主を外す（持ち主のいないフォルダにしない）。
                let restored = async {
                    store
                        .authz
                        .write_tuple(&me, Relation::Owner, &object)
                        .await?;
                    store
                        .authz
                        .delete_tuple(&ctx.ns().user(&owner), Relation::Owner, &object)
                        .await
                };
                if let Err(e) = restored.await {
                    tracing::error!(%node_id, error = %e, "作業フォルダの中の持ち主を元に戻せなかった");
                }
            }
            result
        })
        .await
    }

    /// 監査を書いてから持ち主のタプルを替え、最後に監査を確定する。
    async fn move_node_owner(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        kind: NodeKind,
        node_id: Uuid,
        owner: &str,
    ) -> Result<(), ChatError> {
        let object = node_object(ctx, kind, node_id);
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant())
            .await
            .map_err(map_db)?;
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::NodeShare,
                object_type: kind.as_str(),
                object_id: &node_id.to_string(),
                decision: Decision::Allow,
                trace_id: None,
                metadata: json!({
                    "target": ShareTarget::User { id: owner.to_owned() },
                    "role": "owner",
                    "previous_owner": ctx.principal().id,
                    "thread_id": thread_id,
                }),
            },
            Chain::Yes,
        )
        .await
        .map_err(map_storage)?;
        self.authz
            .write_tuple(&ctx.ns().user(owner), Relation::Owner, &object)
            .await
            .map_err(map_authz)?;
        self.authz
            .delete_tuple(&ctx.subject(), Relation::Owner, &object)
            .await
            .map_err(map_authz)?;
        tx.commit().await.map_err(map_db)
    }

    /// 相手ごとの、フォルダの実効の権限（親フォルダや部署から継いだ分も含む）。フォルダが無ければ「なし」。
    async fn effective_access(
        &self,
        ctx: &AuthContext,
        folder_id: Option<Uuid>,
        members: &[(ShareTarget, Vec<ThreadRole>)],
    ) -> Result<Vec<WorkspaceAccess>, ChatError> {
        let Some(folder_id) = folder_id else {
            return Ok(vec![WorkspaceAccess::None; members.len()]);
        };
        let folder = ctx.ns().folder(&folder_id.to_string());
        let checks: Vec<CheckTuple> = members
            .iter()
            .flat_map(|(target, _)| {
                [Relation::Editor, Relation::Viewer].map(|relation| CheckTuple {
                    subject: target.subject(&ctx.ns()),
                    relation,
                    object: folder.clone(),
                })
            })
            .collect();
        if checks.is_empty() {
            return Ok(Vec::new());
        }
        let allowed = self
            .authz
            .batch_check(&checks, Consistency::HigherConsistency)
            .await
            .map_err(map_authz)?;
        Ok(allowed
            .chunks(2)
            .map(|pair| match pair {
                [true, ..] => WorkspaceAccess::Editor,
                [_, true] => WorkspaceAccess::Viewer,
                _ => WorkspaceAccess::None,
            })
            .collect())
    }

    /// 共有相手の一覧（owner 権限・会話に直接付いた共有のみ）。
    pub async fn list_thread_shares(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<ThreadShare>, ChatError> {
        let obj = self
            .require_thread(
                ctx,
                thread_id,
                Relation::Owner,
                AuditAction::ThreadSharesList,
                trace_id,
            )
            .await?;
        let folder_id = self.workspace_folder_id(thread_id, ctx.tenant_id()).await?;
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant())
            .await
            .map_err(map_db)?;
        let mut grants = load_grants(&mut tx, ctx.tenant_id(), thread_id).await?;
        let recorded = recorded_elsewhere(&mut tx, ctx.tenant_id(), thread_id, folder_id).await?;
        tx.commit().await.map_err(map_db)?;
        let (tuples, folder_tuples) = tokio::try_join!(
            async { self.authz.read_tuples(&obj, None).await.map_err(map_authz) },
            self.folder_tuples(ctx, folder_id),
        )?;
        let mut out = Vec::new();
        let members = members_of(ctx, &tuples);
        let actuals = self.effective_access(ctx, folder_id, &members).await?;
        for ((target, roles), actual) in members.into_iter().zip(actuals) {
            let subject = target.subject(&ctx.ns());
            let grant = grants.remove(&key(&target)).map(|(_, g)| g).or_else(|| {
                legacy_grant(
                    &target,
                    &recorded,
                    &roles,
                    folder_id,
                    &folder_tuples,
                    &subject,
                )
            });
            let limit = limit_for(&roles);
            let (access, pending) = match grant {
                // 反映した後にドライブの側で外されていれば、実際の権限を見せる。
                Some(g) if folder_id.is_some() && g.applied_folder == folder_id => {
                    (g.access.min(actual), false)
                }
                // まだ反映していない許可は隠さない。後から付く権限を、持ち主が知らないままにしない。
                Some(g) => {
                    let access = g.access.min(limit);
                    (access, folder_id.is_some() && actual < access)
                }
                // 表が入る前に共有し、まだ何も付いていない相手には、次に既定の権限が付く。
                None => {
                    let access = default_for(&roles);
                    (access, folder_id.is_some() && actual < access)
                }
            };
            for role in roles {
                out.push(ThreadShare {
                    target: target.clone(),
                    role,
                    workspace_access: access,
                    workspace_wider_access: (actual > access).then_some(actual),
                    workspace_pending: pending,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_must_match_the_thread_role() {
        use ThreadRole::{Commenter, Editor, Viewer};
        use WorkspaceAccess as A;
        for (role, access, ok) in [
            (Editor, A::None, false),
            (Editor, A::Viewer, true),
            (Editor, A::Editor, true),
            (Viewer, A::None, true),
            (Viewer, A::Viewer, true),
            (Viewer, A::Editor, false),
            (Commenter, A::None, true),
            (Commenter, A::Editor, false),
        ] {
            assert_eq!(
                validate_access(role, access).is_ok(),
                ok,
                "{role:?} {access:?}"
            );
        }
    }

    #[test]
    fn only_the_editor_role_gets_the_folder_by_default() {
        assert_eq!(default_access(ThreadRole::Editor), WorkspaceAccess::Viewer);
        assert_eq!(default_access(ThreadRole::Viewer), WorkspaceAccess::None);
        assert_eq!(default_access(ThreadRole::Commenter), WorkspaceAccess::None);
    }
}
