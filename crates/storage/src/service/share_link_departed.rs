//! StorageService: 共有リンク（#342）— 組織を離れた人が、パスワード付きリンクで得た権限の片付け（#395・PIT-53）。
//!
//! 解錠（redeem）は、その時点で組織の member かを確かめて本人に via_link のタプルを直接張る。member が外れても
//! このタプルは自動では消えないので、ここで台帳（`node_share_link_grant`）を元に片付ける。
//!
//! - [`StorageService::revoke_link_grants_of_former_member`] — 1 人・1 組織の分。member を外した直後に呼ぶ
//!   （ログイン・セッションの更新・定期の照合）。
//! - [`StorageService::sweep_link_grants_of_former_members`] — 有効な台帳の行を少しずつ読み、いま member でない人の
//!   分を片付ける（[`crate::former_member_timer`] から）。直後の片付けの失敗、解錠とすれ違って後から付いた権限、
//!   この仕組みより前に離れた人を拾う。やり直しの元が台帳そのものなので、別に「やり直し待ち」を持たない。
//!
//! - [`StorageService::mark_link_grants_before_joining`] — 組織の member に付ける前に呼ぶ。member でない間に残っていた
//!   行は前の在籍のものなので、片付けると決めた印（`reclaim_at`）を付ける。片付けが済まないうちに本人が戻っても、
//!   前の権限は片付く。
//!
//! # 決まり
//!
//! - 片付けるのは、いま組織の member でない人の有効な行すべてと、member に戻った人の印の付いた行。member かを
//!   OpenFGA（強い整合）で確かめられなければ何も消さない。
//! - 台帳の行は、それが指す via_link のタプルが**つないでいるストアにある**と確かめてから消す。無ければ行を残して知らせる
//!   （[`FormerMemberSweep::unconfirmed`]）。別のストアにつないだときに台帳だけを消すと、正しいストアに残ったタプルを
//!   後から見つけられない。via_link になる前の版（#366 より前）の解錠は `viewer`・`editor` に書いていて、この場合も
//!   行が残る（明示の共有と見分けられないので、自動では外さない）。
//! - 行は**消す**（取り消し済みにしない）。組織に戻った人は、パスワードを入れ直せば同じリンクを開ける。owner が個別に
//!   取り消した行（`revoked_at` あり）は残し、その人は今までどおり開けない（#375）。
//! - 解錠し直した行は新しい付与なので残す。残る行が同じ role を頼っていれば、タプルも外さない。明示の共有
//!   （viewer・editor）は別の relation なので触れない。
//!
//! # 手順（ノードごと・どちらも `lock_node` の下の 1 つの Tx）
//!
//! 1. 始める: 行が指すタプルがつないでいるストアにあると確かめ、外し始めた印（`release_started_at`）を付けて commit する。
//! 2. 終える: 印の付いた行のタプルを外し、行を消し、監査を書いて commit する。タプルを外せなかった行は、印を戻して残す。
//!
//! 2 の途中で中断しても（commit の失敗・プロセスの停止）、印があるので、次の回に 2 から終えられる。印の付いた行は、タプルが
//! 無くても外し終えたものとして扱う（印を付けた後・外す前に落ち、そのうえで別のストアへつなぎ替えたときだけは見分けられない）。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx, set_tenant};
use crate::span_err::storage_kind;
use authz::CheckTuple;

/// 掃除の主体（監査の actor）。
const SWEEP_ACTOR: &str = "system:share-link-departed-sweep";
/// テナントを横断するトランザクションの目的（`application_name` に載る）。
const SWEEP_PURPOSE: &str = "share-link-departed";
/// 監査の metadata の理由。
const REASON: &str = "left_organization";
/// 1 人の片付けで同時に進めるノードの数（1 つにつき DB の接続を 1 本使う）。
const NODE_CONCURRENCY: usize = 4;
/// 続けて失敗したら、掃除ならその回を止め、1 人の片付けなら届くかを確かめる数（OpenFGA や DB に届かないときに 1 ページ分の失敗を重ねない）。
const MAX_FAILURE_STREAK: usize = 3;

/// 有効な台帳の行を持つ人（掃除の続きの位置）。
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LinkGrantHolder {
    pub tenant_id: String,
    pub user_id: String,
}

/// 掃除で確かめる 1 件（人と、その人がリンクで開いた文書の組織）。
#[derive(sqlx::FromRow)]
struct HolderOrg {
    tenant_id: String,
    org: String,
    user_id: String,
    /// 片付けると決めた行がある（member でも片付ける）。
    marked: bool,
}

/// 1 人・1 組織の片付けの結果。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LinkGrantRelease {
    /// 行を残したノードの 1 つ（知らせに出す見本）。
    pub sample: Option<Uuid>,
    /// 権限を片付けたノードの数。
    pub revoked_nodes: usize,
    /// 行が指すタプルがストアに無く、行を残したノードの数（接続先の取り違え・via_link になる前の版の解錠）。
    pub unconfirmed: usize,
}

/// 掃除 1 回の結果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FormerMemberSweep {
    /// 確かめた件数（人と組織の組）。
    pub checked: usize,
    /// 権限を片付けたノードの数。
    pub revoked_nodes: usize,
    /// 行が指すタプルがストアに無く、行を残したノードの数（[`LinkGrantRelease::unconfirmed`]）。
    pub unconfirmed: usize,
    /// 行を残した人とノードの 1 つ（知らせに出す見本）。
    pub sample: Option<(LinkGrantHolder, Uuid)>,
    /// 確かめられなかったか、片付けられなかった件数（次の 1 周でやり直す）。
    pub failed: usize,
    /// 次の回の続きの位置（`None` なら頭から）。
    pub next: Option<LinkGrantHolder>,
}

/// 1 つのノードの片付けの結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeOutcome {
    /// 片付けた。
    Revoked,
    /// 片付ける行が無いか、いまは手を出せない（テナントの撤去・移行の途中）。
    Nothing,
    /// 行が指すタプルがストアに無いので、行を残した。
    Unconfirmed,
}

/// 前の在籍の行 1 つ（印を付ける候補）。
#[derive(sqlx::FromRow)]
struct PriorGrant {
    link_id: Uuid,
    node_id: Uuid,
    kind: String,
    role: String,
}

/// ノードの台帳の行 1 つ。
#[derive(sqlx::FromRow)]
struct NodeGrant {
    link_id: Uuid,
    kind: String,
    role: String,
    marked: bool,
    started: bool,
}

impl NodeGrant {
    /// この行が頼るタプルの role（role の壊れた行は、どちらとも言えないので両方）。
    fn roles(&self) -> Vec<ShareRole> {
        ShareRole::parse(&self.role)
            .map_or_else(|| vec![ShareRole::Viewer, ShareRole::Editor], |r| vec![r])
    }
}

impl StorageService {
    /// 組織の member に付ける前に、その人がその組織の文書にリンクで得ていた有効な行へ「片付ける」印を付け、付けた数を返す。
    ///
    /// **いま member でないと確かめた後・member を書く前に呼ぶ**（解錠は member にしかできないので、残っている行は前の
    /// 在籍のもの）。誤りなら member を付けないこと（前の権限が、印の無いまま生き返る）。
    pub async fn mark_link_grants_before_joining(
        &self,
        tenant: &TenantId,
        org: &str,
        user_id: &str,
    ) -> Result<u64, StorageError> {
        let mut tx = begin_tenant_tx(&self.db, tenant).await?;
        let rows: Vec<PriorGrant> = sqlx::query_as(
            "SELECT g.link_id, g.node_id, g.kind, g.role FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = $1 AND l.org = $2 \
             WHERE g.tenant_id = $1 AND g.user_id = $3 AND g.revoked_at IS NULL \
               AND g.reclaim_at IS NULL",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await?;
        let ns = Namespace::for_tenant(tenant);
        let mut links = Vec::new();
        let mut items = Vec::new();
        for r in &rows {
            let (Some(kind), Some(role)) = (NodeKind::parse(&r.kind), ShareRole::parse(&r.role))
            else {
                continue;
            };
            links.push(r.link_id);
            items.push(CheckTuple {
                subject: ns.user(user_id),
                relation: role.relation_via_link(),
                object: node_fga_object(&ns, kind, r.node_id),
            });
        }
        if items.is_empty() {
            return Ok(0);
        }
        // タプルがこのストアにある行だけに付ける。別のストアにつないでいると全員が member でないように見えるので、在籍中の
        // 人の行に印を残さない（印は DB に残り、正しいストアへ戻した後に片付けてしまう）。
        let held = self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await?;
        let links: Vec<Uuid> = links
            .into_iter()
            .zip(held)
            .filter_map(|(link, held)| held.then_some(link))
            .collect();
        let marked = sqlx::query(
            "UPDATE node_share_link_grant SET reclaim_at = now() \
             WHERE tenant_id = $1 AND user_id = $2 AND link_id = ANY($3) AND revoked_at IS NULL",
        )
        .bind(tenant.as_str())
        .bind(user_id)
        .bind(links)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(marked)
    }

    /// 組織の member でなくなった人が、その組織の文書にリンクで得た権限を片付ける。
    ///
    /// いま member なら、印の付いた行（前の在籍のもの）だけを片付ける。member かを確かめられなければ誤りを返し、何も
    /// 消さない。1 つのノードの失敗では止めずに残りを片付け、最後に最初の誤りを返す（OpenFGA か DB に届かなくなったら
    /// そこで止める。残った行は次の掃除が拾う）。`actor` は監査の主体。
    #[tracing::instrument(
        name = "storage.revoke_link_grants_of_former_member",
        skip_all,
        fields(tenant_id = tenant_id),
    )]
    pub async fn revoke_link_grants_of_former_member(
        &self,
        tenant_id: &str,
        org: &str,
        user_id: &str,
        actor: &str,
    ) -> Result<LinkGrantRelease, StorageError> {
        crate::span_err::storage(self.revoke_departed(tenant_id, org, user_id, actor).await)
    }

    async fn revoke_departed(
        &self,
        tenant_id: &str,
        org: &str,
        user_id: &str,
        actor: &str,
    ) -> Result<LinkGrantRelease, StorageError> {
        let ctx = system_ctx(tenant_id, org, actor)?;
        let member = self.is_org_member(&ctx, user_id).await?;
        let mut read = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let nodes: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT g.node_id FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = $1 AND l.org = $2 \
             WHERE g.tenant_id = $1 AND g.user_id = $3 AND g.revoked_at IS NULL \
               AND (NOT $4 OR g.reclaim_at IS NOT NULL OR g.release_started_at IS NOT NULL) \
             ORDER BY g.node_id",
        )
        .bind(tenant_id)
        .bind(org)
        .bind(user_id)
        .bind(member)
        .fetch_all(&mut *read)
        .await?;
        read.commit().await?;

        let mut out = LinkGrantRelease::default();
        let mut first_error = None;
        let mut streak = 0;
        // 組ごとに終わりまで待ってから次へ進む（届くかを確かめる間に、ロックを持った処理を止めたままにしない）。
        for chunk in nodes.chunks(NODE_CONCURRENCY) {
            let done = futures::future::join_all(
                chunk
                    .iter()
                    .map(|node_id| self.revoke_departed_on_node(&ctx, *node_id, user_id)),
            )
            .await;
            for (node_id, result) in chunk.iter().zip(done) {
                match result {
                    Ok(outcome) => {
                        streak = 0;
                        match outcome {
                            NodeOutcome::Revoked => out.revoked_nodes += 1,
                            NodeOutcome::Unconfirmed => {
                                // 掃除は毎周ここに来るので debug にし、知らせは `former_member_timer` が間引いて 1 行で出す。
                                tracing::debug!(%org, user = %user_id, %node_id, "台帳の行が指すリンクの権限が OpenFGA にないので、行を残した");
                                out.sample.get_or_insert(*node_id);
                                out.unconfirmed += 1;
                            }
                            NodeOutcome::Nothing => {}
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error.kind = storage_kind(&e), %node_id, "組織を離れた人のリンクの権限を片付けられません（次の掃除でやり直す）");
                        first_error.get_or_insert(e);
                        streak += 1;
                    }
                }
            }
            if streak >= MAX_FAILURE_STREAK {
                // OpenFGA か DB に届かないなら止める。届くなら、そのノードだけの失敗なので先へ進む（直らないノードの
                // 後ろを片付けられないままにしない）。
                if self.is_org_member(&ctx, user_id).await.is_err()
                    || sqlx::query("SELECT 1").execute(&self.db).await.is_err()
                {
                    break;
                }
                streak = 0;
            }
        }
        if out.revoked_nodes > 0 {
            tracing::info!(%org, user = %user_id, revoked = out.revoked_nodes, "組織を離れた人のリンクの権限を片付けた");
        }
        first_error.map_or(Ok(out), Err)
    }

    async fn is_org_member(&self, ctx: &AuthContext, user_id: &str) -> Result<bool, StorageError> {
        Ok(self
            .authz
            .check(
                &ctx.ns().user(user_id),
                Relation::Member,
                &ctx.ns().organization(ctx.org()),
                Consistency::HigherConsistency,
            )
            .await?)
    }

    /// 1 つのノードの分を片付ける（手順はモジュールの説明）。
    async fn revoke_departed_on_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        user_id: &str,
    ) -> Result<NodeOutcome, StorageError> {
        let missing = self.start_release(ctx, node_id, user_id).await?;
        let revoked = self.finish_release(ctx, node_id, user_id).await?;
        Ok(if missing {
            NodeOutcome::Unconfirmed
        } else if revoked {
            NodeOutcome::Revoked
        } else {
            NodeOutcome::Nothing
        })
    }

    /// ノードの、その人の有効な行を押さえて読む。
    async fn lock_grants(
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        ctx: &AuthContext,
        node_id: Uuid,
        user_id: &str,
    ) -> Result<Vec<NodeGrant>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT g.link_id, g.kind, g.role, g.reclaim_at IS NOT NULL AS marked, \
                    g.release_started_at IS NOT NULL AS started \
             FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = $1 AND l.org = $2 \
             WHERE g.tenant_id = $1 AND g.node_id = $3 AND g.user_id = $4 AND g.revoked_at IS NULL \
             FOR UPDATE OF g",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node_id)
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await?)
    }

    /// 行の「外し始めた」印を付けるか戻す。
    async fn set_release_started(
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        ctx: &AuthContext,
        user_id: &str,
        links: Vec<Uuid>,
        started: bool,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE node_share_link_grant \
             SET release_started_at = CASE WHEN $4 THEN now() END \
             WHERE tenant_id = $1 AND user_id = $2 AND link_id = ANY($3)",
        )
        .bind(ctx.tenant_id())
        .bind(user_id)
        .bind(links)
        .bind(started)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// 手順 1。行が指すタプルがストアに無くて、始めなかった行があれば `true`。
    async fn start_release(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let Some(mut tx) = self.begin_on_node(ctx, node_id).await? else {
            return Ok(false);
        };
        let rows = Self::lock_grants(&mut tx, ctx, node_id, user_id).await?;
        // member かどうかは、ロックを取った後に確かめ直す（待っている間に組織へ戻った人の、新しい付与を消さない）。
        let member = !rows.is_empty() && self.is_org_member(ctx, user_id).await?;
        let pending: Vec<&NodeGrant> = rows
            .iter()
            .filter(|r| !r.started && (!member || r.marked))
            .collect();
        let Some(first) = pending.first() else {
            tx.rollback().await?;
            return Ok(false);
        };
        let ns = ctx.ns();
        let object = node_fga_object(&ns, parse_kind(&first.kind)?, node_id);
        let mut present = Vec::new();
        for role in [ShareRole::Viewer, ShareRole::Editor] {
            if pending.iter().any(|r| r.roles().contains(&role))
                && self
                    .holds_link_tuple(&ns.user(user_id), role, &object)
                    .await?
            {
                present.push(role);
            }
        }
        let (found, missing): (Vec<&NodeGrant>, Vec<&NodeGrant>) = pending
            .into_iter()
            .partition(|r| r.roles().iter().any(|role| present.contains(role)));
        if found.is_empty() {
            tx.rollback().await?;
        } else {
            let links = found.iter().map(|r| r.link_id).collect();
            Self::set_release_started(&mut tx, ctx, user_id, links, true).await?;
            tx.commit().await?;
        }
        Ok(!missing.is_empty())
    }

    /// 手順 2。片付けた行があれば `true`。
    async fn finish_release(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let Some(mut tx) = self.begin_on_node(ctx, node_id).await? else {
            return Ok(false);
        };
        let rows = Self::lock_grants(&mut tx, ctx, node_id, user_id).await?;
        // 残る行（戻った後に解錠し直したリンク）が頼る role のタプルは外さない。
        let (started, kept): (Vec<NodeGrant>, Vec<NodeGrant>) =
            rows.into_iter().partition(|r| r.started);
        let Some(first) = started.first() else {
            tx.rollback().await?;
            return Ok(false);
        };
        let ns = ctx.ns();
        let kind = parse_kind(&first.kind)?;
        let (subject, object) = (ns.user(user_id), node_fga_object(&ns, kind, node_id));
        let mut tuple_revoked = false;
        let mut stuck = Vec::new();
        let mut error = None;
        for role in [ShareRole::Viewer, ShareRole::Editor] {
            if !started.iter().any(|r| r.roles().contains(&role))
                || kept.iter().any(|r| r.roles().contains(&role))
            {
                continue;
            }
            let removed = self
                .authz
                .delete_tuple(&subject, role.relation_via_link(), &object)
                .await;
            match removed {
                // 無かった（false）なら、前の回が外した後に中断している（あると確かめてから印を付けた）。
                Ok(_) => tuple_revoked = true,
                // 応答だけ失われて、適用されていることがある。無くなっていれば外れている。確かめられなければ印を残す。
                Err(e) => {
                    if self.holds_link_tuple(&subject, role, &object).await? {
                        stuck.push(role);
                        error.get_or_insert(e);
                    } else {
                        tuple_revoked = true;
                    }
                }
            }
        }
        let (left, done): (Vec<&NodeGrant>, Vec<&NodeGrant>) = started
            .iter()
            .partition(|r| r.roles().iter().any(|role| stuck.contains(role)));
        if !left.is_empty() {
            let links = left.iter().map(|r| r.link_id).collect();
            Self::set_release_started(&mut tx, ctx, user_id, links, false).await?;
        }
        if done.is_empty() {
            tx.commit().await?;
        } else {
            self.delete_released_rows(tx, ctx, (node_id, kind), user_id, &done, tuple_revoked)
                .await?;
        }
        error.map_or(Ok(!done.is_empty()), |e| Err(e.into()))
    }

    /// 本人に直接張った via_link のタプルがあるか（直接張るだけの relation なので、check はタプルの有無と同じ）。
    async fn holds_link_tuple(
        &self,
        subject: &Subject,
        role: ShareRole,
        object: &FgaObject,
    ) -> Result<bool, StorageError> {
        Ok(self
            .authz
            .check(
                subject,
                role.relation_via_link(),
                object,
                Consistency::HigherConsistency,
            )
            .await?)
    }

    /// 片付け終えた行を消し、監査を書いて commit する。
    async fn delete_released_rows(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        ctx: &AuthContext,
        (node_id, kind): (Uuid, NodeKind),
        user_id: &str,
        done: &[&NodeGrant],
        tuple_revoked: bool,
    ) -> Result<(), StorageError> {
        let links: Vec<Uuid> = done.iter().map(|r| r.link_id).collect();
        sqlx::query(
            "DELETE FROM node_share_link_grant \
             WHERE tenant_id = $1 AND user_id = $2 AND link_id = ANY($3) AND revoked_at IS NULL",
        )
        .bind(ctx.tenant_id())
        .bind(user_id)
        .bind(&links)
        .execute(&mut *tx)
        .await?;
        // 外した後も読めるか（明示の共有・親フォルダのほか、via_link になる前の版の解錠が残っていることがある）。監査に残して、
        // 手で確かめられるようにする。確かめられなければ null。
        let ns = ctx.ns();
        let still_viewer = self
            .authz
            .check(
                &ns.user(user_id),
                Relation::Viewer,
                &node_fga_object(&ns, kind, node_id),
                Consistency::HigherConsistency,
            )
            .await
            .ok();
        self.finalize_share_link_tx(
            tx,
            ctx,
            node_id,
            kind,
            AuditAction::NodeShareLinkGrantRevoke,
            json!({ "reason": REASON, "user_id": user_id, "link_ids": links,
                    "tuple_revoked": tuple_revoked, "still_viewer": still_viewer }),
            None,
        )
        .await
    }

    /// ノードのロックを取った Tx を開く。テナントの撤去・移行の途中なら `None`（何もしない）。
    ///
    /// 撤去・移行とは、同じキーの共有側を Tx の終わりまで持って排他にする。移行はタプルを先に移してから DB の名前を
    /// 変えるので、その途中で見ると全員が member でないように見える。
    async fn begin_on_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
    ) -> Result<Option<sqlx::Transaction<'static, sqlx::Postgres>>, StorageError> {
        let mut tx = self.db.begin().await?;
        set_tenant(&mut tx, ctx.tenant()).await?;
        let shared: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock_shared(hashtextextended($1, 118488))",
        )
        .bind(ctx.tenant_id())
        .fetch_one(&mut *tx)
        .await?;
        if !shared {
            tx.rollback().await?;
            return Ok(None);
        }
        self.lock_node(&mut tx, node_id).await?;
        Ok(Some(tx))
    }

    /// 有効な台帳の行を持つ人を `after` の次から `limit` 人読み、いま組織の member でない人の権限を片付ける。
    ///
    /// admin プレーン（全テナントを順に見る）。member かどうかはページごとにまとめて確かめ、member でない人と、印の付いた
    /// 行のある人だけを片付ける（片付けの側でもロックの下で確かめ直す）。まとめた確認が失敗したら 1 件ずつに切り替える（直らない 1 件で
    /// ページ全体を止めない）。続けて [`MAX_FAILURE_STREAK`] 件失敗したら、その人の分を終えたところでその回を止め、次の回は
    /// その次の人から読む（失敗した人は次の 1 周でやり直す。まだ見ていない人と組織は飛ばさない）。
    pub async fn sweep_link_grants_of_former_members(
        &self,
        after: Option<&LinkGrantHolder>,
        limit: usize,
    ) -> Result<FormerMemberSweep, StorageError> {
        let mut tx = begin_cross_tenant_tx(&self.db, SWEEP_PURPOSE).await?;
        let page: Vec<LinkGrantHolder> = sqlx::query_as(
            // tenant-sql: allow(全テナントを順に見る掃除。片付けは行のテナントと組織に絞る)
            "SELECT DISTINCT tenant_id, user_id FROM node_share_link_grant \
             WHERE revoked_at IS NULL \
               AND ($1::text IS NULL OR (tenant_id, user_id) > ($1, $2)) \
             ORDER BY tenant_id, user_id LIMIT $3",
        )
        .bind(after.map(|h| h.tenant_id.as_str()))
        .bind(after.map(|h| h.user_id.as_str()))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await?;
        let mut out = FormerMemberSweep::default();
        let holders = holder_orgs(&mut tx, &page).await?;
        tx.commit().await?;
        if page.len() == limit {
            out.next = page.into_iter().next_back();
        }
        let known = self.members_among(&holders).await;
        let mut streak = 0;
        for (i, h) in holders.iter().enumerate() {
            // 止めるのは人の切れ目だけ（続きの位置は人なので、同じ人の残りの組織を飛ばさない）。
            if streak >= MAX_FAILURE_STREAK {
                if let Some(prev) = i.checked_sub(1).and_then(|p| holders.get(p)) {
                    if (&prev.tenant_id, &prev.user_id) != (&h.tenant_id, &h.user_id) {
                        out.next = Some(LinkGrantHolder {
                            tenant_id: prev.tenant_id.clone(),
                            user_id: prev.user_id.clone(),
                        });
                        break;
                    }
                }
            }
            out.checked += 1;
            if !h.marked
                && known
                    .as_ref()
                    .is_some_and(|members| members.get(i) == Some(&true))
            {
                continue;
            }
            match self
                .revoke_link_grants_of_former_member(&h.tenant_id, &h.org, &h.user_id, SWEEP_ACTOR)
                .await
            {
                Ok(n) => {
                    out.revoked_nodes += n.revoked_nodes;
                    out.unconfirmed += n.unconfirmed;
                    if let (None, Some(node_id)) = (&out.sample, n.sample) {
                        let holder = LinkGrantHolder {
                            tenant_id: h.tenant_id.clone(),
                            user_id: h.user_id.clone(),
                        };
                        out.sample = Some((holder, node_id));
                    }
                    streak = 0;
                }
                Err(e) => {
                    tracing::warn!(tenant_id = %h.tenant_id, user = %h.user_id, error.kind = storage_kind(&e),
                        "リンクの権限の掃除: この人を片付けられません（次の 1 周でやり直す）");
                    out.failed += 1;
                    streak += 1;
                }
            }
        }
        Ok(out)
    }

    /// 組織の member かをまとめて確かめる（`holders` と同じ順）。1 件でも確かめられなければ `None`。
    async fn members_among(&self, holders: &[HolderOrg]) -> Option<Vec<bool>> {
        let items: Vec<CheckTuple> = holders
            .iter()
            .map(|h| {
                let ns = Namespace::for_tenant(&h.tenant_id);
                CheckTuple {
                    subject: ns.user(&h.user_id),
                    relation: Relation::Member,
                    object: ns.organization(&h.org),
                }
            })
            .collect();
        match self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await
        {
            Ok(members) if members.len() == holders.len() => Some(members),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(
                    error.kind = storage_kind(&e.into()),
                    "リンクの権限の掃除: member をまとめて確かめられません（1 件ずつ確かめる）"
                );
                None
            }
        }
    }
}

/// ページの人ごとに、リンクで開いた文書の組織を引く。
async fn holder_orgs(
    conn: &mut sqlx::PgConnection,
    page: &[LinkGrantHolder],
) -> Result<Vec<HolderOrg>, StorageError> {
    if page.is_empty() {
        return Ok(Vec::new());
    }
    let tenants: Vec<&str> = page.iter().map(|h| h.tenant_id.as_str()).collect();
    let users: Vec<&str> = page.iter().map(|h| h.user_id.as_str()).collect();
    Ok(sqlx::query_as(
        // tenant-sql: allow(全テナントを順に見る掃除。ページの人の (tenant_id, user_id) の組に絞る)
        // org-sql: allow(人が開いた文書の組織を調べるので、組織は絞れない)
        "SELECT g.tenant_id, l.org, g.user_id, bool_or(g.reclaim_at IS NOT NULL OR g.release_started_at IS NOT NULL) AS marked \
         FROM unnest($1::text[], $2::text[]) AS p(tenant_id, user_id) \
         JOIN node_share_link_grant g \
           ON g.tenant_id = p.tenant_id AND g.user_id = p.user_id AND g.revoked_at IS NULL \
         JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = g.tenant_id \
         GROUP BY g.tenant_id, l.org, g.user_id \
         ORDER BY g.tenant_id, g.user_id, l.org",
    )
    .bind(tenants)
    .bind(users)
    .fetch_all(conn)
    .await?)
}

fn parse_kind(kind: &str) -> Result<NodeKind, StorageError> {
    NodeKind::parse(kind)
        .ok_or_else(|| StorageError::Integrity(format!("共有リンク grant の kind が不正: {kind}")))
}
