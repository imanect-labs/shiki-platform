//! 共有の付け外しの区間（OpenFGA のタプル → 直接の共有の写しと監査の commit → 失敗で戻す）。
//!
//! ドライブの共有（`sharing.rs`）と会話の共有（chat）が同じものを使う。付け外しは監査に残し、補償は監査を見て、後から
//! 確定した付け外しを優先する。会話の共有が変える作業フォルダのタプルも、ドライブと同じ操作・同じ中身で監査に残すので、
//! どちらの補償も、もう一方が成功させた付け外しを打ち消さない。
//!
//! 写し（`node_direct_share`）は表示用で、認可にも補償の判定にも使わない。

use std::{sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, AuthzError, FgaObject, ReadTupleKey, Relation};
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
    /// 作業フォルダを使う会話。
    thread_id: Option<Uuid>,
    /// ノードの組織。写しとノードの監査はここに書く。`None` は操作した人の組織。
    org: Option<String>,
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
            thread_id: None,
            org: None,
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
            thread_id: Some(thread_id),
            org: None,
            quiet: false,
            trace_id: trace_id.map(str::to_owned),
        }
    }

    /// 会話の共有に伴う、作業フォルダの editor。
    #[must_use]
    pub fn workspace(
        ctx: &AuthContext,
        folder_id: Uuid,
        thread_id: Uuid,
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
            thread_id: Some(thread_id),
            org: None,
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

    /// タプルが今あるか。
    async fn exists(&self, authz: &dyn AuthzClient, ctx: &AuthContext) -> Result<bool, AuthzError> {
        let tuples = authz.read_tuples(&self.obj, Some(self.relation)).await?;
        Ok(self.is_in(&tuples, ctx))
    }

    fn is_in(&self, tuples: &[ReadTupleKey], ctx: &AuthContext) -> bool {
        let subject = self.target.subject(&ctx.ns()).to_string();
        tuples.iter().any(|t| {
            t.object == self.obj.as_str()
                && t.user == subject
                && t.relation == self.relation.as_str()
        })
    }

    /// 写しと監査を書く組織。
    fn org<'a>(&'a self, ctx: &'a AuthContext) -> &'a str {
        self.org.as_deref().unwrap_or(ctx.org())
    }

    /// 写しの 1 行を付ける（消す）。行が変わったら `true`。
    ///
    /// ノードの作成者（＝持ち主）自身の行は付けない。自分以外への共有ではないため（埋め戻しの
    /// `direct_share_backfill` と同じ決まり）。
    async fn write_row(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        creator: &str,
        change: ShareChange,
    ) -> Result<bool, StorageError> {
        if change == ShareChange::Grant
            && matches!(&self.target, ShareTarget::User { id } if id == creator)
        {
            return Ok(false);
        }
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
            .bind(self.org(ctx))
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
        changed: bool,
    ) -> Result<(), StorageError> {
        let ctx = AuthContext::new(
            ctx.principal().clone(),
            self.org(ctx).to_owned(),
            ctx.tenant().clone(),
        );
        let mut metadata = json!({
            "target": self.target,
            "role": self.relation.as_str(),
        });
        if let (Scope::Workspace, Some(thread_id)) = (self.scope, self.thread_id) {
            // 会話の共有から導いた権限。もとの会話の共有が無くなるときに、監査からたどって一緒に取り消せるようにする。
            metadata["thread"] = json!(thread_id);
        }
        if self.quiet {
            // 自動の付与。値は、タプルを実際に変えたか（写しの行だけを足したときは偽）。
            metadata["auto"] = json!(changed);
        }
        audit::record_on(
            conn,
            &ctx,
            AuditEntry {
                action: self.action(change),
                object_type: self.object_type,
                object_id: &self.object_id.to_string(),
                decision: Decision::Allow,
                trace_id: self.trace_id.as_deref(),
                metadata,
            },
            Chain::Yes,
        )
        .await
    }

    /// `before` より後に確定した、同じ相手・同じ権限の最後の付け外し。会話が削除されていれば、解除とみなす。
    ///
    /// 判定は監査で行う（写しは表示用なので使わない）。組織では絞らない（会話を操作する人の組織は変わりうる）。
    /// 会話の削除は、そのときに会話の共有相手だった人の分だけ解除の監査を残す。途中の解除で先に消えていた相手は
    /// 載らないので、削除そのものも見る。付け外しの監査があればそちらを採る（削除が触らなかった、ドライブの共有など）。
    async fn later(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        before: i64,
    ) -> Result<Option<Later>, StorageError> {
        let grant = self.action(ShareChange::Grant);
        // org-sql: allow(object_id は一意な UUID で、操作した人の組織が違っても同じ対象の付け外しを見落とさない)
        let last: Option<(String, bool)> = sqlx::query_as(
            "SELECT action, coalesce(metadata ? 'auto' AND metadata ->> 'thread' = $8, false) \
             FROM audit_log \
             WHERE tenant_id = $1 AND chained AND id > $2 \
               AND ((object_id = $3 AND action IN ($4, $5) \
                     AND metadata -> 'target' = $6 AND metadata -> 'role' = $7) \
                 OR (object_id = $8 AND action = $9)) \
             ORDER BY action = $9, id DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(before)
        .bind(self.object_id.to_string())
        .bind(grant.as_str())
        .bind(self.action(ShareChange::Revoke).as_str())
        .bind(json!(self.target))
        .bind(json!(self.relation.as_str()))
        .bind(self.thread_id.map(|id| id.to_string()))
        .bind(AuditAction::ThreadDelete.as_str())
        .fetch_optional(conn)
        .await?;
        Ok(last.map(|(action, auto)| Later {
            change: if action == grant.as_str() {
                ShareChange::Grant
            } else {
                ShareChange::Revoke
            },
            auto,
        }))
    }
}

/// 後から確定した付け外し（[`ShareStep::later`]）。
#[derive(Debug, Clone, Copy)]
struct Later {
    change: ShareChange,
    /// この手順の会話の共有から導いた、作業フォルダへの自動の付与（同じフォルダを使う別の会話の分は含めない）。
    auto: bool,
}

/// 補償で 1 つの手順をどうするか（[`Progress::settle`]）。
struct Settle<'a> {
    step: &'a ShareStep,
    to: ShareChange,
    /// 確定した自動の付与を取り消す（写しと監査も書く）。
    retract: bool,
}

/// 途中まで進めた付け外し（[`ShareSession::undo`] が戻す分）。
#[derive(Default)]
struct Progress {
    /// 変える前までに採番されていた監査の最後の id。
    before: i64,
    /// 実際に変えた（か、変わったかもしれない付与の）手順の番号。もとからあった（無かった）ものは入れない。
    changed: Vec<usize>,
    /// 変える前にタプルがあったか（手順ごと）。
    prior: Vec<bool>,
    /// 解除が効いたか分からない手順の番号。戻さないが、会話の共有が無くなったものとして扱う。
    uncertain: Vec<usize>,
}

impl Progress {
    /// 補償で見る手順の番号。実行した順の逆。
    ///
    /// 変えた手順に加えて、会話の共有を変えたのなら、同じ相手の作業フォルダも見る（付与なら、もとは権限の無かった
    /// ものだけ）。ロックが切れた間に自動の付与が、確定していない会話の共有を見て付けていることがあるため。
    fn undo_order(&self, change: ShareChange, steps: &[ShareStep]) -> Vec<usize> {
        let of_thread = |i: usize| {
            steps[i].scope == Scope::Workspace
                && (change == ShareChange::Revoke || !self.prior[i])
                && self
                    .threads(steps)
                    .any(|thread| thread.target == steps[i].target)
        };
        (0..steps.len())
            .rev()
            .filter(|i| self.changed.contains(i) || self.uncertain.contains(i) || of_thread(*i))
            .collect()
    }

    /// 変えたか、変わったかもしれない会話の editor の手順。
    fn threads<'a>(&'a self, steps: &'a [ShareStep]) -> impl Iterator<Item = &'a ShareStep> {
        self.changed
            .iter()
            .chain(&self.uncertain)
            .map(|i| &steps[*i])
            .filter(|s| s.scope == Scope::Thread && s.relation == Relation::Editor)
    }

    /// `order` の手順をどちらに合わせるかを決める。後から確定した付け外しがあればそれに、無ければ `fallback` にする。
    ///
    /// ただし、会話の共有を取り消す相手への自動の付与は、その共有から導いたものなので、独立した付与とみなさず一緒に
    /// 取り消す。残すと、会話の共有相手に出ない相手へフォルダの権限だけが残る。
    async fn settle<'a>(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        steps: &'a [ShareStep],
        order: &[usize],
        fallback: ShareChange,
    ) -> Result<Vec<Settle<'a>>, StorageError> {
        let mut found = Vec::with_capacity(order.len());
        for i in order {
            found.push((*i, steps[*i].later(conn, ctx, self.before).await?));
        }
        let unshared = |target: &ShareTarget| {
            found.iter().any(|(i, later)| {
                let fallback = if self.uncertain.contains(i) {
                    ShareChange::Revoke
                } else {
                    fallback
                };
                steps[*i].scope == Scope::Thread
                    && steps[*i].relation == Relation::Editor
                    && steps[*i].target == *target
                    && later.map_or(fallback, |l| l.change) == ShareChange::Revoke
            })
        };
        let mut settled = Vec::with_capacity(found.len());
        for (i, later) in &found {
            if self.uncertain.contains(i) {
                continue;
            }
            let step = &steps[*i];
            let (to, retract) = match later {
                Some(l) if l.auto && l.change == ShareChange::Grant && unshared(&step.target) => {
                    (ShareChange::Revoke, true)
                }
                Some(l) => (l.change, false),
                None if self.changed.contains(i) => (fallback, false),
                // この区間は変えておらず、ほかの付与も無い。
                None => continue,
            };
            settled.push(Settle { step, to, retract });
        }
        Ok(settled)
    }
}

/// 共有の付け外しのロックを持つ区間。[`Self::begin`] で取り、[`Self::release`] で返す。
///
/// **認可は確かめない。** 呼ぶ側が owner かを確かめてから使う。途中で捨てるとタプルだけが残るので、呼ぶ側は
/// [`crate::tuple_commit::run_to_end`] の中で使う。
pub struct ShareSession {
    db: PgPool,
    pub(super) authz: Arc<dyn AuthzClient>,
    pub(super) ctx: AuthContext,
    lease: ShareLease,
    /// 引いたノードの組織（もう無いノードは `None`）。同じフォルダを相手の数だけ引き直さない。
    orgs: Vec<(Uuid, Option<String>)>,
}

impl ShareSession {
    /// `ids`（ノードと会話）のほかの付け外しと、テナント撤去を待たせる。待つ上限を超えたら [`StorageError::Busy`]。
    ///
    /// 順は 会話 → 作業フォルダ。[`Self::apply`] に渡す手順の対象は、全部ここで取っておく。
    pub async fn begin(
        db: &PgPool,
        authz: &Arc<dyn AuthzClient>,
        ctx: &AuthContext,
        ids: Vec<Uuid>,
    ) -> Result<Self, StorageError> {
        Ok(ShareSession {
            db: db.clone(),
            authz: Arc::clone(authz),
            ctx: ctx.clone(),
            lease: ShareLease::acquire(db, ctx, ids).await?,
            orgs: Vec::new(),
        })
    }

    /// ロックを持つ接続。区間の中の DB の読み書きはこれで行う（2 本目を取ってプールを詰まらせない）。
    pub fn conn(&mut self) -> Result<&mut PgConnection, StorageError> {
        self.lease.conn()
    }

    /// ロックを持つ接続で、テナント文脈（RLS）の付いた Tx を開く。
    pub async fn tenant_tx(&mut self) -> Result<Transaction<'_, Postgres>, StorageError> {
        let mut tx = self.lease.conn()?.begin().await?;
        crate::db_tenant::set_tenant(&mut tx, self.ctx.tenant()).await?;
        Ok(tx)
    }

    /// ロックを外す。
    pub async fn release(mut self) {
        self.lease.release().await;
    }

    /// ノードの組織。会話の持ち主の組織は変わりうるので、作業フォルダの組織はここで引く。
    pub(super) async fn node_org(&mut self, id: Uuid) -> Result<Option<String>, StorageError> {
        if let Some((_, org)) = self.orgs.iter().find(|(known, _)| *known == id) {
            return Ok(org.clone());
        }
        let tenant = self.ctx.tenant_id().to_owned();
        let mut tx = self.tenant_tx().await?;
        // org-sql: allow(組織を知るために引く。テナントは絞る)
        let org: Option<String> =
            sqlx::query_scalar("SELECT org FROM node WHERE id = $1 AND tenant_id = $2")
                .bind(id)
                .bind(tenant)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        self.orgs.push((id, org.clone()));
        Ok(org)
    }

    /// 手順を並べた順に付け（外し）、写しと監査を 1 つの Tx で確定する。
    ///
    /// 途中で OpenFGA が応えなくなると、補償もできずにそこまでの分が残る。呼ぶ側は、どこで止まってもやり直せる順に
    /// 並べる（会話の共有は chat の `share_steps`）。
    ///
    /// - 変える前にタプルを読んでおき、失敗したら、実際に変えたタプルだけを戻す（もとの共有を壊さず、無かった権限を
    ///   作らない）。読めなければ、何も変えずに誤りを返す。
    /// - 応答だけ失われたら、タプルを読み直して結果を決める。読み直して効いていなくても、後から遅れて効くことがある。
    ///   - 会話・ドライブの付与が効いていなければ、念のためその手順も外してから戻す（遅れて効いても、共有相手に出る）。
    ///   - 作業フォルダの付与が効いたと確かめられないか、ほかの付与を読み直せなければ、付いたものとして写しと監査を確定してから誤りを返す。会話の共有なら、共有相手に出るので
    ///     解除か会話の削除で合わせられる。ドライブの共有で実際には付いていなかったときは、一覧に「共有」とだけ出る。
    ///     同じ相手に共有し直すか、`shiki-admin resync-direct-shares` で直る。
    ///   - 解除が効いたと確かめられなければ、そこで止め、先に外した分（作業フォルダ）の写しと監査を確定してから誤りを
    ///     返す。フォルダは戻さない。会話から消えたかもしれない相手へ、フォルダの権限だけが復活しないため。会話に
    ///     残っていれば、やり直しで外せる。
    pub async fn apply(
        &mut self,
        change: ShareChange,
        steps: &[ShareStep],
    ) -> Result<(), StorageError> {
        let mut steps = steps.to_vec();
        for step in &mut steps {
            if step.scope == Scope::Workspace {
                step.org = self.node_org(step.object_id).await?;
            }
        }
        let mut progress = Progress::default();
        match self.write_all(change, &steps, &mut progress).await {
            Ok(None) => Ok(()),
            Ok(Some(unknown)) => Err(StorageError::Authz(unknown)),
            Err(e) => {
                if !(progress.changed.is_empty() && progress.uncertain.is_empty()) {
                    self.undo(change, steps, progress).await;
                }
                Err(e)
            }
        }
    }

    /// 手順のタプルが今あるかを、対象ごとに 1 回ずつ読む。
    async fn read_prior(&self, steps: &[ShareStep]) -> Result<Vec<bool>, AuthzError> {
        let mut read: Vec<(&FgaObject, Vec<ReadTupleKey>)> = Vec::new();
        let mut prior = Vec::with_capacity(steps.len());
        for step in steps {
            let mut at = read.iter().position(|(obj, _)| *obj == &step.obj);
            if at.is_none() {
                read.push((&step.obj, self.authz.read_tuples(&step.obj, None).await?));
                at = Some(read.len() - 1);
            }
            let tuples = at.map_or(&[][..], |at| &read[at].1);
            prior.push(step.is_in(tuples, &self.ctx));
        }
        Ok(prior)
    }

    /// [`Self::apply`] の前半。結果の分からない手順で止めて確定したら、その誤りを `Ok(Some)` で返す。
    async fn write_all(
        &mut self,
        change: ShareChange,
        steps: &[ShareStep],
        progress: &mut Progress,
    ) -> Result<Option<AuthzError>, StorageError> {
        progress.prior = self.read_prior(steps).await?;
        let (authz, ctx) = (self.authz.as_ref(), &self.ctx);
        let all: Vec<&ShareStep> = steps.iter().collect();
        let (mut tx, creators) = begin_on_nodes(self.lease.conn()?, ctx, &all).await?;
        // 対象のロックを持っているので、この後に採番された監査だけが、後からの付け外し。
        progress.before = sqlx::query_scalar(
            "SELECT coalesce(pg_sequence_last_value('audit_log_id_seq'::regclass), 0)",
        )
        .fetch_one(&mut *tx)
        .await?;

        let wanted = change == ShareChange::Grant;
        let mut unknown = None;
        let mut written = Vec::with_capacity(steps.len());
        for (i, step) in steps.iter().enumerate() {
            let changed = if wanted && progress.prior[i] {
                // もう付いている。ロックを持っているので、読んだときのまま。
                false
            } else {
                match step.write(authz, ctx, change).await {
                    Ok(changed) => changed,
                    // もとから無い権限の解除は、応答が無くても変わっていない。
                    Err(_) if progress.prior[i] == wanted => false,
                    Err(e) => match (step.exists(authz, ctx).await, change) {
                        (Ok(now), _) if now == wanted => true,
                        (Ok(_), ShareChange::Grant) if step.scope != Scope::Workspace => {
                            progress.changed.push(i);
                            return Err(e.into());
                        }
                        (_, ShareChange::Grant) => {
                            unknown = Some(e);
                            true
                        }
                        (_, ShareChange::Revoke) => {
                            unknown = Some(e);
                            // この後の確定に失敗しても、同じ相手の前の手順（作業フォルダ）は戻さない。
                            progress.changed.retain(|j| steps[*j].target != step.target);
                            progress.uncertain.push(i);
                            break;
                        }
                    },
                }
            };
            if changed {
                progress.changed.push(i);
            }
            written.push((step, creators[i].as_deref(), changed));
            if unknown.is_some() {
                break;
            }
        }
        // 監査のチェーンは組織ごとのロックで直列にする。取る順をそろえて、組織をまたぐ付け外しどうしで待ち合わない。
        written.sort_by(|(a, ..), (b, ..)| a.org(ctx).cmp(b.org(ctx)));
        for (step, creator, changed) in written {
            // タプルが実際に変わったかに依らず書く（写しの無い既存の共有を共有し直したときも行ができる）。
            let row = match creator {
                Some(creator) => step.write_row(&mut tx, ctx, creator, change).await?,
                None => false,
            };
            if changed || row || !step.quiet {
                step.record(&mut tx, ctx, change, changed).await?;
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
    /// [`UNDO_RETRY`] を使い切ってもロックを取れなければ、権限が減る向きにだけ動かす（[`Self::settle_unlocked`]）。
    async fn undo(
        &mut self,
        change: ShareChange,
        mut steps: Vec<ShareStep>,
        mut progress: Progress,
    ) {
        // 実行した順の逆に戻し、失敗したらそこで止める。手順は、どこで止まっても作業フォルダの権限だけが残らない順に
        // 並んでいる（付与は会話 → フォルダ、解除はフォルダ → 会話）ので、逆に戻す途中で止まっても同じことが言える。
        let mut result = self.undo_locked(change, &mut steps, &mut progress).await;
        for wait in UNDO_RETRY {
            if !matches!(result, Err(StorageError::Db(_) | StorageError::Busy)) {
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
            .unwrap_or(Err(StorageError::Busy));
            result = match fresh {
                Ok(fresh) => {
                    self.lease = fresh;
                    self.undo_locked(change, &mut steps, &mut progress).await
                }
                Err(e) => Err(e),
            };
        }
        let order = progress.undo_order(change, &steps);
        let objects: Vec<String> = order.iter().map(|i| steps[*i].obj.to_string()).collect();
        let last = match result {
            Ok(()) => Ok(()),
            Err(StorageError::Authz(e)) => Err(e),
            // ノードかテナントが消えたか、ロックを取れなかった。
            Err(e) => {
                if !matches!(e, StorageError::NotFound) {
                    tracing::warn!(
                        ?objects,
                        ?change,
                        "確定できなかった共有の付け外しの後を確かめられず、権限が無い側で終えました"
                    );
                }
                self.settle_unlocked(change, steps, progress).await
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
                ?objects,
                ?change,
                "共有の付け外しを戻せませんでした（監査の無い変更が残る）"
            );
        }
    }

    /// ロックを取れないままの後始末。解除は付け直さない（成功した解除の後に権限を復活させない）。
    ///
    /// 付与は、後から同じ付与が確定していなければ外す。会話の共有が無くなる相手への自動の付与は、解除でも外す。
    ///
    /// DB が応えず確かめられないときは、見ている手順を全部外す。同じ間に成功した別の共有まで外すことがあるが、監査の
    /// 無い権限や、会話の共有相手に出ない相手の権限を残さない側を採る。
    async fn settle_unlocked(
        &self,
        change: ShareChange,
        mut steps: Vec<ShareStep>,
        mut progress: Progress,
    ) -> Result<(), AuthzError> {
        let ctx = &self.ctx;
        let settled = async {
            let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
            for step in derived_steps(&mut tx, ctx, &steps, &progress).await? {
                progress.prior.push(false);
                steps.push(step);
            }
            let order = progress.undo_order(change, &steps);
            let settled = progress
                .settle(&mut tx, ctx, &steps, &order, ShareChange::Revoke)
                .await?;
            tx.commit().await?;
            Ok::<_, StorageError>(
                settled
                    .iter()
                    .filter(|s| {
                        s.retract || (change == ShareChange::Grant && s.to == ShareChange::Revoke)
                    })
                    .map(|s| s.step.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let settled = tokio::time::timeout(UNDO_LOCK_TIMEOUT, settled).await;
        let revoke = if let Ok(Ok(settled)) = settled {
            settled
        } else {
            let order = progress.undo_order(change, &steps);
            order.iter().map(|i| steps[*i].clone()).collect()
        };
        for step in revoke {
            step.write(self.authz.as_ref(), ctx, ShareChange::Revoke)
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
        steps: &mut Vec<ShareStep>,
        progress: &mut Progress,
    ) -> Result<(), StorageError> {
        self.adopt_derived(steps, progress).await?;
        let order = &progress.undo_order(change, steps);
        let (authz, ctx) = (self.authz.as_ref(), &self.ctx);
        let touched: Vec<&ShareStep> = order.iter().map(|i| &steps[*i]).collect();
        let (mut tx, _) = begin_on_nodes(self.lease.conn()?, ctx, &touched).await?;
        let settled = progress
            .settle(&mut tx, ctx, steps, order, change.reverse())
            .await?;
        for s in &settled {
            s.step.write(authz, ctx, s.to).await?;
            if s.retract {
                s.step.record(&mut tx, ctx, s.to, true).await?;
            }
        }
        tx.commit().await?;
        if let Err(e) = self.align_rows(&settled).await {
            tracing::warn!(
                error.kind = e.kind(),
                "共有の写しを、戻した後の状態に合わせられませんでした"
            );
        }
        Ok(())
    }

    /// ロックが切れた間に、戻そうとしている会話の共有から自動の付与ができていれば、そのフォルダも手順に足してロックを取る。
    ///
    /// 会話に作業フォルダが無いうちに始めた共有は、フォルダの手順を持たない。間にフォルダができると、監査からしか
    /// 見つけられない。
    async fn adopt_derived(
        &mut self,
        steps: &mut Vec<ShareStep>,
        progress: &mut Progress,
    ) -> Result<(), StorageError> {
        let ctx = self.ctx.clone();
        loop {
            let mut tx = self.tenant_tx().await?;
            let found = derived_steps(&mut tx, &ctx, steps, progress).await?;
            tx.commit().await?;
            for step in found {
                progress.prior.push(false);
                steps.push(step);
            }
            // 前の回で足したまま、ロックを取り直せなかったものも含める。
            let mut ids = self.lease.ids();
            let held = ids.len();
            for step in steps.iter().filter(|s| s.scope == Scope::Workspace) {
                if !ids.contains(&step.object_id) {
                    ids.push(step.object_id);
                }
            }
            if ids.len() == held {
                return Ok(());
            }
            // 取る順（会話 → フォルダ）を守るため、全部取り直す。外している間に増えた分は、次の回で見る。
            self.lease.release().await;
            self.lease = ShareLease::acquire(&self.db, &self.ctx, ids).await?;
        }
    }

    /// 写しを、戻した後のタプルに合わせる。
    ///
    /// ふつうは Tx が巻き戻っているので変わらない。間に会話が削除されると、削除が見つけられなかった相手の行だけが残る。
    /// 表示用の行のためにタプルの確定をやり直さないよう、別の Tx で書く。
    async fn align_rows(&mut self, settled: &[Settle<'_>]) -> Result<(), StorageError> {
        let ctx = &self.ctx;
        let steps: Vec<&ShareStep> = settled.iter().map(|s| s.step).collect();
        let (mut tx, creators) = begin_on_nodes(self.lease.conn()?, ctx, &steps).await?;
        for (s, creator) in settled.iter().zip(creators) {
            if let Some(creator) = creator {
                s.step.write_row(&mut tx, ctx, &creator, s.to).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

/// 戻そうとしている会話の共有から導いた自動の付与のうち、手順に無い作業フォルダの分。
async fn derived_steps(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    steps: &[ShareStep],
    progress: &Progress,
) -> Result<Vec<ShareStep>, StorageError> {
    let mut found = Vec::new();
    for thread in progress.threads(steps) {
        // org-sql: allow(作業フォルダの組織は会話を操作する人と違いうる。テナントと会話の UUID で絞る)
        let folders: Vec<(String, String)> = sqlx::query_as(
            "SELECT DISTINCT object_id, org FROM audit_log \
             WHERE tenant_id = $1 AND chained AND id > $2 AND action = $3 \
               AND metadata ->> 'thread' = $4 AND metadata ->> 'auto' = 'true' \
               AND metadata -> 'target' = $5",
        )
        .bind(ctx.tenant_id())
        .bind(progress.before)
        .bind(AuditAction::NodeShare.as_str())
        .bind(thread.object_id.to_string())
        .bind(json!(thread.target))
        .fetch_all(&mut *conn)
        .await?;
        for (folder, org) in folders {
            let Ok(folder) = Uuid::parse_str(&folder) else {
                continue;
            };
            let known = |s: &ShareStep| s.object_id == folder && s.target == thread.target;
            if !steps.iter().any(known) {
                let trace_id = thread.trace_id.as_deref();
                let mut step =
                    ShareStep::workspace(ctx, folder, thread.object_id, &thread.target, trace_id);
                step.org = Some(org);
                found.push(step);
            }
        }
    }
    Ok(found)
}

/// テナント文脈の付いた Tx を開き、手順のノードの行を `FOR KEY SHARE` で押さえる。手順ごとに、写しを書くノードの作成者を返す
/// （会話と、もう無いフォルダは `None`＝写しを書かない）。
///
/// 完全削除（`FOR UPDATE` で押さえて消す・`purge`）と直列にする。完全削除が先なら行が無くて
/// [`StorageError::NotFound`]、こちらが先なら完全削除がこの Tx を待ってから写しとタプルを片付ける。
/// ロックの順は [`ShareLease`]（テナント → ノード）→ node → 監査のチェーン（完全削除は [`ShareLease`] を取らない）。
async fn begin_on_nodes<'c>(
    conn: &'c mut PgConnection,
    ctx: &AuthContext,
    steps: &[&ShareStep],
) -> Result<(Transaction<'c, Postgres>, Vec<Option<String>>), StorageError> {
    let mut tx = conn.begin().await?;
    crate::db_tenant::set_tenant(&mut tx, ctx.tenant()).await?;
    // 撤去を始めたテナントは断る（撤去のロックが外れた後でも）。
    BlobStorage::protect_lifecycle_on(&mut tx, ctx.tenant()).await?;
    // 同じノードの手順がいくつあっても、行は 1 回だけ押さえる。
    let mut seen: Vec<(Uuid, Option<String>)> = Vec::new();
    let mut creators = Vec::with_capacity(steps.len());
    for step in steps {
        if step.scope == Scope::Thread {
            creators.push(None);
            continue;
        }
        if let Some((_, creator)) = seen.iter().find(|(id, _)| *id == step.object_id) {
            creators.push(creator.clone());
            continue;
        }
        let creator: Option<String> = sqlx::query_scalar(
            "SELECT created_by FROM node WHERE id = $1 AND tenant_id = $2 AND org = $3 FOR KEY SHARE",
        )
        .bind(step.object_id)
        .bind(ctx.tenant_id())
        .bind(step.org(ctx))
        .fetch_optional(&mut *tx)
        .await?;
        if creator.is_none() && step.scope == Scope::Node {
            return Err(StorageError::NotFound);
        }
        seen.push((step.object_id, creator.clone()));
        creators.push(creator);
    }
    Ok((tx, creators))
}
