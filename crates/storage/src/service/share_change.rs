//! 共有の付け外しの区間（OpenFGA のタプル → 直接の共有の写しと監査の commit → 失敗で戻す）。
//!
//! ドライブの共有（`sharing.rs`）と会話の共有（chat）が同じものを使う。付け外しは監査に残し、補償は監査を見て、後から
//! 確定した付け外しを優先する。会話の共有が変える作業フォルダのタプルも、ドライブと同じ操作・同じ中身で監査に残すので、
//! どちらの補償も、もう一方が成功させた付け外しを打ち消さない。
//!
//! 写し（`node_direct_share`）は表示用で、認可にも補償の判定にも使わない。

use std::{sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, AuthzError, FgaObject, Relation};
use serde_json::json;
use sqlx::{Connection as _, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::share_lease::ShareLease;
use crate::audit::{self, AuditAction, AuditEntry, Chain, Decision};
use crate::blob_storage::BlobStorage;
use crate::error::StorageError;
use crate::model::{NodeKind, ShareRole, ShareTarget};

/// 補償の途中で DB の接続が切れたとき、ロックを取り直してやり直すまでの間隔（回数ぶん）。
const UNDO_RETRY: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(200),
    Duration::from_secs(1),
];

/// 補償のためにロックを取り直すときに待つ上限（OpenFGA の 1 回の呼び出しの上限より長くする）。
const UNDO_LOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// 共有の付け外しのどちらか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareChange {
    Grant,
    Revoke,
}

impl ShareChange {
    /// 逆の付け外し。
    fn reverse(self) -> Self {
        match self {
            ShareChange::Grant => ShareChange::Revoke,
            ShareChange::Revoke => ShareChange::Grant,
        }
    }
}

/// 付け外しの対象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// ドライブのノード。行が無ければ断る。
    Node,
    /// 会話の作業フォルダ。行がもう無ければ、写しだけ書かない（完全削除が写しも消している）。
    Workspace,
    /// 会話。
    Thread,
}

/// 付け外しするタプル 1 つと、監査に残す中身（別のタスクへ渡すので借りずに持つ）。
#[derive(Debug, Clone)]
pub struct ShareStep {
    scope: Scope,
    object_type: &'static str,
    object_id: Uuid,
    obj: FgaObject,
    target: ShareTarget,
    relation: Relation,
    /// タプルも写しも変わらなかったら監査に残さない（繰り返し走る自動の付与）。
    quiet: bool,
    trace_id: Option<String>,
}

impl ShareStep {
    pub(super) fn node(
        node_id: Uuid,
        obj: FgaObject,
        target: &ShareTarget,
        role: ShareRole,
        trace_id: Option<&str>,
    ) -> Self {
        let kind = if obj.as_str().starts_with("folder:") {
            NodeKind::Folder
        } else {
            NodeKind::File
        };
        ShareStep {
            scope: Scope::Node,
            object_type: kind.as_str(),
            object_id: node_id,
            obj,
            target: target.clone(),
            relation: role.relation(),
            quiet: false,
            trace_id: trace_id.map(str::to_owned),
        }
    }

    /// 会話の共有。
    #[must_use]
    pub fn thread(
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        relation: Relation,
        trace_id: Option<&str>,
    ) -> Self {
        ShareStep {
            scope: Scope::Thread,
            object_type: "thread",
            object_id: thread_id,
            obj: ctx.ns().thread(&thread_id.to_string()),
            target: target.clone(),
            relation,
            quiet: false,
            trace_id: trace_id.map(str::to_owned),
        }
    }

    /// 会話の共有に伴う、作業フォルダの editor。
    #[must_use]
    pub fn workspace(
        ctx: &AuthContext,
        folder_id: Uuid,
        target: &ShareTarget,
        trace_id: Option<&str>,
    ) -> Self {
        ShareStep {
            scope: Scope::Workspace,
            object_type: NodeKind::Folder.as_str(),
            object_id: folder_id,
            obj: ctx.ns().folder(&folder_id.to_string()),
            target: target.clone(),
            relation: Relation::Editor,
            quiet: false,
            trace_id: trace_id.map(str::to_owned),
        }
    }

    /// 何も変わらなければ監査に残さない。
    #[must_use]
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    fn action(&self, change: ShareChange) -> AuditAction {
        match (self.scope, change) {
            (Scope::Thread, ShareChange::Grant) => AuditAction::ThreadShare,
            (Scope::Thread, ShareChange::Revoke) => AuditAction::ThreadUnshare,
            (_, ShareChange::Grant) => AuditAction::NodeShare,
            (_, ShareChange::Revoke) => AuditAction::NodeUnshare,
        }
    }

    /// タプルを付ける（外す）。冪等で、実際に変えたら `true`。
    async fn write(
        &self,
        authz: &dyn AuthzClient,
        ctx: &AuthContext,
        change: ShareChange,
    ) -> Result<bool, AuthzError> {
        let subject = self.target.subject(&ctx.ns());
        match change {
            ShareChange::Grant => authz.write_tuple(&subject, self.relation, &self.obj).await,
            ShareChange::Revoke => authz.delete_tuple(&subject, self.relation, &self.obj).await,
        }
    }

    /// タプルが今あるか（付け外しの応答が失われたときの確かめ）。
    async fn exists(&self, authz: &dyn AuthzClient, ctx: &AuthContext) -> Result<bool, AuthzError> {
        let subject = self.target.subject(&ctx.ns()).to_string();
        let tuples = authz.read_tuples(&self.obj, Some(self.relation)).await?;
        Ok(tuples
            .iter()
            .any(|t| t.user == subject && t.relation == self.relation.as_str()))
    }

    /// 写しの 1 行を付ける（消す）。行が変わったら `true`。
    async fn write_row(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        change: ShareChange,
    ) -> Result<bool, StorageError> {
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
        let done = sqlx::query(sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(self.object_id)
            .bind(self.target.local_subject())
            .bind(self.relation.as_str())
            .execute(conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// 付け外しの監査を**ハッシュチェーンに連結**して記録する（権限変更は改竄検知対象）。
    async fn record(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        change: ShareChange,
    ) -> Result<(), StorageError> {
        audit::record_on(
            conn,
            ctx,
            AuditEntry {
                action: self.action(change),
                object_type: self.object_type,
                object_id: &self.object_id.to_string(),
                decision: Decision::Allow,
                trace_id: self.trace_id.as_deref(),
                metadata: json!({
                    "target": self.target,
                    "role": self.relation.as_str(),
                }),
            },
            Chain::Yes,
        )
        .await
    }

    /// `before` より後に確定した、同じ相手・同じ権限の最後の付け外し。
    ///
    /// 判定は監査で行う（写しは表示用なので使わない）。
    async fn later(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        before: i64,
    ) -> Result<Option<ShareChange>, StorageError> {
        let grant = self.action(ShareChange::Grant);
        let last: Option<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND chained AND id > $3 \
               AND object_id = $4 AND action IN ($5, $6) \
               AND metadata -> 'target' = $7 AND metadata -> 'role' = $8 \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(before)
        .bind(self.object_id.to_string())
        .bind(grant.as_str())
        .bind(self.action(ShareChange::Revoke).as_str())
        .bind(json!(self.target))
        .bind(json!(self.relation.as_str()))
        .fetch_optional(conn)
        .await?;
        Ok(last.map(|action| {
            if action == grant.as_str() {
                ShareChange::Grant
            } else {
                ShareChange::Revoke
            }
        }))
    }
}

/// 途中まで進めた付け外し（[`ShareSession::undo`] が戻す分）。
#[derive(Default)]
struct Progress {
    /// 変える前までに確定していた監査の最後の id。
    before: i64,
    /// 実際に変えた（か、変わったかもしれない付与の）手順の番号。
    changed: Vec<usize>,
}

/// 共有の付け外しのロックを持つ区間。[`Self::begin`] で取り、[`Self::release`] で返す。
///
/// **認可は確かめない。** 呼ぶ側が owner かを確かめてから使う。途中で捨てるとタプルだけが残るので、呼ぶ側は
/// [`crate::tuple_commit::run_to_end`] の中で使う。
pub struct ShareSession {
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
    ctx: AuthContext,
    lease: ShareLease,
}

impl ShareSession {
    /// `id`（ノードか会話）のほかの付け外しと、テナント撤去を待たせる。
    pub async fn begin(
        db: &PgPool,
        authz: &Arc<dyn AuthzClient>,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<Self, StorageError> {
        Ok(ShareSession {
            db: db.clone(),
            authz: Arc::clone(authz),
            ctx: ctx.clone(),
            lease: ShareLease::acquire(db, ctx, vec![id]).await?,
        })
    }

    /// ロックを持つ接続。区間の中の DB の読み書きはこれで行う（2 本目を取ってプールを詰まらせない）。
    pub fn conn(&mut self) -> Result<&mut PgConnection, StorageError> {
        self.lease.conn()
    }

    /// ロックを外す。
    pub async fn release(mut self) {
        self.lease.release().await;
    }

    /// 手順を並べた順に付け（外し）、写しと監査を 1 つの Tx で確定する。
    ///
    /// 途中で OpenFGA が応えなくなると、補償もできずにそこまでの分が残る。呼ぶ側は、どこで止まってもやり直せる順に
    /// 並べる（会話の共有は chat の `share_steps`）。
    ///
    /// - 失敗したら、実際に変えたタプルだけを戻す。冪等の no-op は戻さない（もとの共有を壊さず、無かった権限を
    ///   作らない）。
    /// - 応答だけ失われたら、タプルを読み直して結果を決める。付与の結果を読み直せなければ、付いたものとして写しと監査を
    ///   確定してから誤りを返す（一覧にも共有相手にも出るので、解除かやり直しで合わせられる）。
    /// - ロックは作業フォルダにも取る。順は 会話 → フォルダ（ドライブの共有はフォルダだけ）なので、互いに待ち合わない。
    pub async fn apply(
        &mut self,
        change: ShareChange,
        steps: &[ShareStep],
    ) -> Result<(), StorageError> {
        for step in steps.iter().filter(|s| s.scope == Scope::Workspace) {
            self.lease.lock(step.object_id).await?;
        }
        let mut progress = Progress::default();
        match self.write_all(change, steps, &mut progress).await {
            Ok(None) => Ok(()),
            Ok(Some(unknown)) => Err(StorageError::Authz(unknown)),
            Err(e) => {
                if !progress.changed.is_empty() {
                    self.undo(change, steps, &progress).await;
                }
                Err(e)
            }
        }
    }

    /// [`Self::apply`] の前半。結果の分からない付与を付いたものとして確定したら、その誤りを `Ok(Some)` で返す。
    async fn write_all(
        &mut self,
        change: ShareChange,
        steps: &[ShareStep],
        progress: &mut Progress,
    ) -> Result<Option<AuthzError>, StorageError> {
        let (authz, ctx) = (self.authz.as_ref(), &self.ctx);
        let all: Vec<&ShareStep> = steps.iter().collect();
        let (mut tx, present) = begin_on_nodes(self.lease.conn()?, ctx, &all).await?;
        let before: Option<i64> = sqlx::query_scalar(
            "SELECT max(id) FROM audit_log WHERE tenant_id = $1 AND org = $2 AND chained",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_one(&mut *tx)
        .await?;
        progress.before = before.unwrap_or(0);

        let mut unknown = None;
        let mut written = Vec::with_capacity(steps.len());
        for (i, step) in steps.iter().enumerate() {
            let changed = match step.write(authz, ctx, change).await {
                Ok(changed) => changed,
                Err(e) => match step.exists(authz, ctx).await {
                    Ok(exists) if exists == (change == ShareChange::Grant) => {
                        // 効いていた。もとからあった共有かは分からないので、戻すときは権限の無い側にする。
                        // 解除なら、同じ相手の前の手順も戻さない（作業フォルダの権限だけを戻すことになる）。
                        if change == ShareChange::Revoke {
                            progress.changed.retain(|j| steps[*j].target != step.target);
                        }
                        exists
                    }
                    Ok(_) => return Err(e.into()),
                    Err(_) if change == ShareChange::Revoke => return Err(e.into()),
                    Err(_) => {
                        unknown = Some(e);
                        true
                    }
                },
            };
            if changed {
                progress.changed.push(i);
            }
            written.push((step, present[i], changed));
            if unknown.is_some() {
                break;
            }
        }
        for (step, present, changed) in written {
            // タプルが実際に変わったかに依らず書く（写しの無い既存の共有を共有し直したときも行ができる）。
            let row = present && step.write_row(&mut tx, ctx, change).await?;
            if changed || row || !step.quiet {
                step.record(&mut tx, ctx, change).await?;
            }
        }
        tx.commit().await?;
        Ok(unknown)
    }

    /// 確定できなかった付け外しのタプルを戻す（best-effort・戻せなければログに残す）。
    ///
    /// ふつうはロックが続いているので、1 回で変える前に戻る。接続が切れるとロックも消え、その間にほかの
    /// 付け外しが成功したかもしれず、COMMIT が通ったかも分からない。そこでロックを取り直して
    /// [`Self::undo_locked`] をやり直す（戻している途中で切れたときも同じ）。
    ///
    /// [`UNDO_RETRY`] を使い切ってもロックを取れなければ、ほかの付け外しが成功したかを確かめられない。このときだけは
    /// 権限が減る向きにだけ動かす: 付与は外し、解除は付け直さない（成功した解除の後に権限を復活させない）。
    async fn undo(&mut self, change: ShareChange, steps: &[ShareStep], progress: &Progress) {
        // 実行した順の逆に戻し、失敗したらそこで止める。手順は、どこで止まっても作業フォルダの権限だけが残らない順に
        // 並んでいる（付与は会話 → フォルダ、解除はフォルダ → 会話）ので、逆に戻す途中で止まっても同じことが言える。
        let order: Vec<&ShareStep> = progress.changed.iter().rev().map(|i| &steps[*i]).collect();
        let mut result = self.undo_locked(change, &order, progress.before).await;
        for wait in UNDO_RETRY {
            if !matches!(result, Err(StorageError::Db(_) | StorageError::Locked)) {
                break;
            }
            // 先に元のロックを外す。文だけが失敗して接続は生きていることがあり、持ったまま取り直すと自分を待つ。
            self.lease.release().await;
            tokio::time::sleep(wait).await;
            let fresh = tokio::time::timeout(
                UNDO_LOCK_TIMEOUT,
                ShareLease::acquire(&self.db, &self.ctx, self.lease.ids()),
            )
            .await
            .unwrap_or(Err(StorageError::Locked));
            result = match fresh {
                Ok(fresh) => {
                    self.lease = fresh;
                    self.undo_locked(change, &order, progress.before).await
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
                        objects = ?object_names(&order),
                        ?change,
                        "確定できなかった共有の付け外しの後を確かめられず、権限が無い側で終えました"
                    );
                }
                self.revoke_all(&order).await
            }
        };
        if let Err(e) = last {
            // 応答の本文は載せない（docs/design.md §4.9）。
            let status = match &e {
                AuthzError::Unexpected { status, .. } => Some(*status),
                _ => None,
            };
            tracing::warn!(
                error.kind = "authz",
                status,
                objects = ?object_names(&order),
                ?change,
                "共有の付け外しを戻せませんでした（監査の無い変更が残る）"
            );
        }
    }

    /// 並べた順に外す（失敗したらそこで止める）。
    async fn revoke_all(&self, order: &[&ShareStep]) -> Result<(), AuthzError> {
        for step in order {
            step.write(self.authz.as_ref(), &self.ctx, ShareChange::Revoke)
                .await?;
        }
        Ok(())
    }

    /// ロックの中でタプルを戻す。`before` より後に同じ相手・同じ権限の付け外しが確定していれば（ロックが切れた間の
    /// ほかの操作か、応答だけ失われた自分の COMMIT）、変える前ではなくその結果に合わせる。
    ///
    /// 終わりの commit が通れば、戻している間もロックは続いていた。通らなければ `Err(Db)` で、呼ぶ側がやり直す。
    async fn undo_locked(
        &mut self,
        change: ShareChange,
        order: &[&ShareStep],
        before: i64,
    ) -> Result<(), StorageError> {
        let (authz, ctx) = (self.authz.as_ref(), &self.ctx);
        let (mut tx, _) = begin_on_nodes(self.lease.conn()?, ctx, order).await?;
        for step in order {
            let later = step.later(&mut tx, ctx, before).await?;
            step.write(authz, ctx, later.unwrap_or(change.reverse()))
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

fn object_names<'a>(steps: &[&'a ShareStep]) -> Vec<&'a str> {
    steps.iter().map(|s| s.obj.as_str()).collect()
}

/// テナント文脈の付いた Tx を開き、手順のノードの行を `FOR KEY SHARE` で押さえる。手順ごとに、写しを書くかを返す。
///
/// 完全削除（`FOR UPDATE` で押さえて消す・`purge`）と直列にする。完全削除が先なら行が無くて
/// [`StorageError::NotFound`]、こちらが先なら完全削除がこの Tx を待ってから写しとタプルを片付ける。
/// ロックの順は [`ShareLease`]（テナント → ノード）→ node → 監査のチェーン（完全削除は [`ShareLease`] を取らない）。
async fn begin_on_nodes<'c>(
    conn: &'c mut PgConnection,
    ctx: &AuthContext,
    steps: &[&ShareStep],
) -> Result<(Transaction<'c, Postgres>, Vec<bool>), StorageError> {
    let mut tx = conn.begin().await?;
    crate::db_tenant::set_tenant(&mut tx, ctx.tenant()).await?;
    // 撤去を始めたテナントは断る（撤去のロックが外れた後でも）。
    BlobStorage::protect_lifecycle_on(&mut tx, ctx.tenant()).await?;
    let mut present = Vec::new();
    for step in steps {
        if step.scope == Scope::Thread {
            present.push(false);
            continue;
        }
        let node: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM node WHERE id = $1 AND tenant_id = $2 AND org = $3 FOR KEY SHARE",
        )
        .bind(step.object_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_optional(&mut *tx)
        .await?;
        if node.is_none() && step.scope == Scope::Node {
            return Err(StorageError::NotFound);
        }
        present.push(node.is_some());
    }
    Ok((tx, present))
}
