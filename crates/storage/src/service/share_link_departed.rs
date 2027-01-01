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
//! # 決まり
//!
//! - 消す前に必ず OpenFGA で member でないことを確かめる（強い整合）。確かめられなければ何も消さない。
//! - OpenFGA のストアの取り違え・テナントの移行の途中では何も消さない（[`StorageService::revoke_departed_on_node`]）。
//! - 有効な行は**消す**（取り消し済みにしない）。組織に戻った人は、パスワードを入れ直せば同じリンクを開ける。owner が
//!   個別に取り消した行（`revoked_at` あり）は残し、その人は今までどおり開けない（#375）。
//! - その人のそのノードの有効な行をすべて消すので、参照カウントは要らない。`viewer_via_link`・`editor_via_link` の両方を
//!   外す（role の壊れた行があってもタプルを残さない）。明示の共有（viewer・editor）は別の relation なので触れない。
//! - ノードごとに `lock_node` の下の 1 つの Tx で行う。途中で失敗すれば台帳の行が残り、次の回にやり直せる。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::db_tenant::{begin_cross_tenant_tx, begin_tenant_tx, set_tenant};
use crate::span_err::storage_kind;
use authz::CheckTuple;
use futures::StreamExt as _;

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
}

/// 掃除 1 回の結果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FormerMemberSweep {
    /// 確かめた件数（人と組織の組）。
    pub checked: usize,
    /// 権限を片付けたノードの数。
    pub revoked_nodes: usize,
    /// 確かめられなかったか、片付けられなかった件数（次の 1 周でやり直す）。
    pub failed: usize,
    /// 次の回の続きの位置（`None` なら頭から）。
    pub next: Option<LinkGrantHolder>,
}

impl StorageService {
    /// 組織の member でなくなった人が、その組織の文書にリンクで得た権限を片付け、片付けたノードの数を返す。
    ///
    /// いまも member なら何もしない（0）。member かを確かめられなければ誤りを返し、何も消さない。1 つのノードの失敗では
    /// 止めずに残りを片付け、最後に最初の誤りを返す（OpenFGA か DB に届かなくなったらそこで止める。残った行は次の掃除が拾う）。`actor` は監査の主体。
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
    ) -> Result<usize, StorageError> {
        crate::span_err::storage(self.revoke_departed(tenant_id, org, user_id, actor).await)
    }

    async fn revoke_departed(
        &self,
        tenant_id: &str,
        org: &str,
        user_id: &str,
        actor: &str,
    ) -> Result<usize, StorageError> {
        let ctx = system_ctx(tenant_id, org, actor)?;
        if self.is_org_member(&ctx, user_id).await? {
            return Ok(0);
        }
        let mut read = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let nodes: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT g.node_id FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = $1 AND l.org = $2 \
             WHERE g.tenant_id = $1 AND g.user_id = $3 AND g.revoked_at IS NULL \
             ORDER BY g.node_id",
        )
        .bind(tenant_id)
        .bind(org)
        .bind(user_id)
        .fetch_all(&mut *read)
        .await?;
        read.commit().await?;

        let mut revoked = 0;
        let mut first_error = None;
        let mut streak = 0;
        let mut results = futures::stream::iter(nodes)
            .map(|node_id| {
                let ctx = &ctx;
                async move {
                    let done = self.revoke_departed_on_node(ctx, node_id, user_id).await;
                    (node_id, done)
                }
            })
            .buffer_unordered(NODE_CONCURRENCY);
        while let Some((node_id, done)) = results.next().await {
            match done {
                Ok(done) => {
                    revoked += usize::from(done);
                    streak = 0;
                }
                Err(e) => {
                    tracing::warn!(error.kind = storage_kind(&e), %node_id, "組織を離れた人のリンクの権限を片付けられません（次の掃除でやり直す）");
                    first_error.get_or_insert(e);
                    streak += 1;
                    if streak >= MAX_FAILURE_STREAK {
                        // OpenFGA か DB に届かないなら止める。届くなら、そのノードだけの失敗なので先へ進む（直らない
                        // ノードの後ろを片付けられないままにしない）。
                        if self.is_org_member(&ctx, user_id).await.is_err()
                            || sqlx::query("SELECT 1").execute(&self.db).await.is_err()
                        {
                            break;
                        }
                        streak = 0;
                    }
                }
            }
        }
        if revoked > 0 {
            tracing::info!(%org, user = %user_id, revoked, "組織を離れた人のリンクの権限を片付けた");
        }
        first_error.map_or(Ok(revoked), Err)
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

    /// 1 つのノードの分を片付ける（片付ける行が無い・片付けてはいけないなら `false`）。
    ///
    /// テナントの撤去・移行と排他にする（同じキーの共有側を Tx の終わりまで持つ。取れなければ何もしない）。移行は
    /// タプルを先に移してから DB の名前を変えるので、その途中で見ると全員が member でないように見える。同じ理由で、
    /// member かどうかはロックを取った後にもう一度確かめる（待っている間に組織へ戻った人の権限も消さない）。
    ///
    /// 行を消す → タプルを外す → 監査 → commit の順。タプルを外せなければ Tx が巻き戻って行が残る。タプルを外した後に
    /// commit に失敗しても、残るのは行だけ（権限が無い向き）で、次の掃除が消す。
    async fn revoke_departed_on_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        user_id: &str,
    ) -> Result<bool, StorageError> {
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
            return Ok(false);
        }
        self.lock_node(&mut tx, node_id).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "DELETE FROM node_share_link_grant g USING node_share_link l \
             WHERE g.tenant_id = $1 AND g.node_id = $3 AND g.user_id = $4 AND g.revoked_at IS NULL \
               AND l.link_id = g.link_id AND l.tenant_id = $1 AND l.org = $2 \
             RETURNING g.link_id, g.kind",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node_id)
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await?;
        let Some((_, kind)) = rows.first() else {
            tx.rollback().await?;
            return Ok(false);
        };
        let kind = NodeKind::parse(kind).ok_or_else(|| {
            StorageError::Integrity(format!("共有リンク grant の kind が不正: {kind}"))
        })?;
        let ns = ctx.ns();
        let obj = node_fga_object(&ns, kind, node_id);
        // ノードには必ず持ち主のタプルがある。無ければ、つなぐ先のストアを間違えている（全員が member でないように
        // 見える）ので、何も消さない。
        if self
            .authz
            .read_tuples(&obj, Some(Relation::Owner))
            .await?
            .is_empty()
        {
            return Err(StorageError::Integrity(format!(
                "ノード {node_id} の持ち主のタプルが OpenFGA にありません（接続先のストアを確かめてください）"
            )));
        }
        if self.is_org_member(ctx, user_id).await? {
            tx.rollback().await?;
            return Ok(false);
        }
        let subject = ns.user(user_id);
        tokio::try_join!(
            self.authz
                .delete_tuple(&subject, Relation::ViewerViaLink, &obj),
            self.authz
                .delete_tuple(&subject, Relation::EditorViaLink, &obj),
        )?;
        let link_ids: Vec<Uuid> = rows.iter().map(|(link_id, _)| *link_id).collect();
        self.finalize_share_link_tx(
            tx,
            ctx,
            node_id,
            kind,
            AuditAction::NodeShareLinkGrantRevoke,
            json!({ "reason": REASON, "user_id": user_id, "link_ids": link_ids }),
            None,
        )
        .await?;
        Ok(true)
    }

    /// 有効な台帳の行を持つ人を `after` の次から `limit` 人読み、いま組織の member でない人の権限を片付ける。
    ///
    /// admin プレーン（全テナントを順に見る）。member かどうかはページごとにまとめて確かめ、member でない人だけを
    /// 片付ける（片付けの側でもロックの下で確かめ直す）。まとめた確認が失敗したら 1 件ずつに切り替える（直らない 1 件で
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
            if known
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
                    out.revoked_nodes += n;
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
        "SELECT DISTINCT g.tenant_id, l.org, g.user_id \
         FROM unnest($1::text[], $2::text[]) AS p(tenant_id, user_id) \
         JOIN node_share_link_grant g \
           ON g.tenant_id = p.tenant_id AND g.user_id = p.user_id AND g.revoked_at IS NULL \
         JOIN node_share_link l ON l.link_id = g.link_id AND l.tenant_id = g.tenant_id \
         ORDER BY g.tenant_id, g.user_id, l.org",
    )
    .bind(tenants)
    .bind(users)
    .fetch_all(conn)
    .await?)
}
