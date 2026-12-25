//! 0181 より前からある直接の共有（人・部署）を、写し（`node_direct_share`）へ 1 回だけ埋め戻す。
//!
//! 写しは 0181 の後の共有・解除（`sharing.rs`）でしか書かれないので、それより前の共有は OpenFGA のタプルにしか無い。
//! 起動時に全ノードの直接のタプルを読み、viewer / editor の `user:`・`role:…#member` を行にする。会話の共有で
//! 作業フォルダに付いたもの（chat が付ける）も同じタプルなので、同じように写る。
//!
//! # 写さないもの
//!
//! - **共有リンクを開いて付いた per-user のタプル**（`node_share_link_grant` の生きている行）。リンクの側で数える。
//!   いまの redeem は `viewer_via_link`・`editor_via_link` に書くので、同じ人・同じ役割の via_link のタプルもあれば、
//!   リンクの分はそちらで、viewer / editor のほうは明示の共有とみなして写す。
//! - **そのノードの持ち主自身のタプル**。chat は誰にも共有していない会話でも、作業フォルダの editor を会話の持ち主に
//!   付ける（`grant_workspace_to_members`）。写すと自分だけのフォルダが「共有」に見える。
//!
//! ゴミ箱のノードも対象にする。ゴミ箱に入れてもタプルは残り、復元するとそのまま共有に戻るため。
//!
//! # 1 回だけ・1 本だけ
//!
//! 終わったら `maintenance_schedule` に [`JOB_NAME`] の行を残し、次の起動からは何もしない。走らせるのは DB の
//! セッションの advisory lock を取れた 1 台だけで、ほかは [`WAIT`] ごとに見に行き、印があれば終わる。途中で落ちたら
//! 頭からやり直す（挿入は冪等）。
//!
//! # 表示がずれうるところ
//!
//! 写しは一覧の表示だけに使い、認可は OpenFGA で決まるので、次のずれは権限に影響しない。
//!
//! - タプルを読んでから行を書くまでの間に解除された共有は、写しに残りうる（「共有」と出続ける）。同じ相手・同じ役割を
//!   もう一度解除すると、タプルが無くても行は消える。
//! - 会話の共有・解除（chat）は OpenFGA だけを変え、写しには書かない。埋め戻した後に会話の共有を外しても、作業フォルダの
//!   行は残る（ドライブの側で同じ相手を解除すると消える）。埋め戻した後の会話の共有も写らない。
//! - テナント移行（`shiki-admin retenant`）と重なり、読んでから書くまでの間に名前が変わったノードは写らないことがある。
//! - 版を入れ替えている間に、0181 より前の版のサーバーが付けた共有は、読み終えたノードなら写らない。共有し直すと入る。

use std::collections::{BTreeMap, HashSet};
use std::{sync::Arc, time::Duration};

use authz::{AuthzClient, Namespace, ReadTupleKey, Relation, TenantId};
use futures::{StreamExt as _, TryStreamExt as _};
use sqlx::PgPool;
use uuid::Uuid;

use super::node_fga_object;
use crate::blob_storage::BlobStorage;
use crate::error::StorageError;
use crate::model::{NodeKind, ShareRole, ShareTarget};

/// 済んだ印（`maintenance_schedule.job_name`）。advisory lock のキーも兼ねる。
const JOB_NAME: &str = "storage_node_direct_share_backfill";
/// 1 ページのノード数。
const PAGE: i64 = 200;
/// タプルの読み取りの並行数の上限（起動直後の OpenFGA を、利用者の認可と取り合わない）。
const READ_CONCURRENCY: usize = 8;
/// ページの処理に失敗したとき、同じページをやり直すまでの間隔（回数ぶん）。
const PAGE_RETRY: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(2),
    Duration::from_secs(10),
];
/// ほかの 1 台が走らせているか、失敗したときに、次に見に行くまで。
const WAIT: Duration = Duration::from_mins(1);

/// [`backfill_direct_shares`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectShareBackfill {
    /// 最後まで写し、印を残した。
    Done {
        /// 確かめたノードの数。
        nodes: u64,
        /// 足した行の数。
        copied: u64,
    },
    /// 前に済んでいるので何もしなかった。
    AlreadyDone,
    /// ほかの 1 台が走らせているので何もしなかった。
    Busy,
}

/// 埋め戻すノード 1 件。
#[derive(sqlx::FromRow)]
struct NodeRef {
    id: Uuid,
    tenant_id: String,
    org: String,
    kind: String,
}

/// 写す候補 1 件。
#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    subject: String,
    relation: &'static str,
    /// 台帳（`node_share_link_grant`）に生きている行があれば写さない相手。`None` は台帳を見ずに写す。
    unless_link_user: Option<String>,
}

/// 埋め戻しをバックグラウンドで始める（shiki-server の起動から呼ぶ）。済むまでやり直し、済んだら終わる。
pub fn spawn_direct_share_backfill(
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match backfill_direct_shares(&db, authz.as_ref()).await {
                Ok(DirectShareBackfill::Done { nodes, copied }) => {
                    tracing::info!(nodes, copied, "既にある直接の共有を写しへ埋め戻しました");
                    return;
                }
                Ok(DirectShareBackfill::AlreadyDone) => return,
                Ok(DirectShareBackfill::Busy) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "直接の共有の埋め戻しに失敗しました（やり直します）");
                }
            }
            tokio::time::sleep(WAIT).await;
        }
    })
}

/// 埋め戻しを 1 回試す。済んでいるか、ほかの 1 台が走らせていれば何もしない。
///
/// 走っている間、ロックのために `db` の接続を 1 本持つ（書き込みには別の接続を使う）。
///
/// # Errors
///
/// DB か OpenFGA の失敗がやり直しても続いたとき（印は残さない）。
pub async fn backfill_direct_shares(
    db: &PgPool,
    authz: &dyn AuthzClient,
) -> Result<DirectShareBackfill, StorageError> {
    // 済んだ後の起動では、ロックを取らずに終わる。
    if is_done(db).await? {
        return Ok(DirectShareBackfill::AlreadyDone);
    }
    // ロックを持ったまま 2 本目を取るので、1 本のプールでは自分を待って、ほかの処理まで止めてしまう。
    if db.options().get_max_connections() < 2 {
        return Err(StorageError::Invalid(
            "直接の共有の埋め戻しには DB の接続が 2 本以上必要です（database.max_connections）"
                .into(),
        ));
    }
    let mut lock = db.acquire().await?;
    // セッションのロックなので、途中で捨てられても必ず外れるよう、この接続はプールへ返さずに閉じる。
    lock.close_on_drop();
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(JOB_NAME)
        .fetch_one(&mut *lock)
        .await?;
    if !locked {
        return Ok(DirectShareBackfill::Busy);
    }
    // 確かめてからロックを取るまでの間に、ほかの 1 台が終えたかもしれない。
    if is_done(db).await? {
        return Ok(DirectShareBackfill::AlreadyDone);
    }

    let (mut nodes, mut copied) = (0u64, 0u64);
    let mut after = Uuid::nil();
    while let Some(page) = copy_page_with_retry(db, authz, after).await? {
        after = page.last;
        nodes += page.nodes;
        copied += page.rows;
    }
    // ロックの接続で書く。接続が切れてロックを失っていれば印を残さず、やり直す。
    sqlx::query("INSERT INTO maintenance_schedule (job_name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(JOB_NAME)
        .execute(&mut *lock)
        .await?;
    // 応答を待って閉じ、戻った時点でロックが外れているようにする。失敗しても接続は捨てられる。
    if let Err(e) = lock.close().await {
        tracing::debug!(error = %e, "埋め戻しのロックの接続を閉じられませんでした");
    }
    Ok(DirectShareBackfill::Done { nodes, copied })
}

async fn is_done(db: &PgPool) -> Result<bool, StorageError> {
    Ok(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM maintenance_schedule WHERE job_name = $1)",
        )
        .bind(JOB_NAME)
        .fetch_one(db)
        .await?,
    )
}

/// `after` より後のノードを id の順に 1 ページ引く（全テナント・主キーの索引で引ける）。
async fn next_page(db: &PgPool, after: Uuid) -> Result<Vec<NodeRef>, StorageError> {
    let mut tx =
        crate::db_tenant::begin_cross_tenant_tx(db, "storage-direct-share-backfill").await?;
    // tenant-sql: allow(全テナントを 1 回だけ走査する保守処理。書き込みは行の tenant_id ごとに分ける)
    // org-sql: allow(同上。書き込みは行の org ごとに分ける)
    let page = sqlx::query_as(
        "SELECT id, tenant_id, org, kind FROM node WHERE id > $1 ORDER BY id LIMIT $2",
    )
    .bind(after)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(page)
}

/// 1 ページ分の結果。
struct Page {
    last: Uuid,
    nodes: u64,
    rows: u64,
}

/// 1 ページを写す。一時的な失敗で頭からやり直さないよう、同じページを（読むところから）何回か試す。
async fn copy_page_with_retry(
    db: &PgPool,
    authz: &dyn AuthzClient,
    after: Uuid,
) -> Result<Option<Page>, StorageError> {
    for wait in PAGE_RETRY {
        match copy_page(db, authz, after).await {
            Ok(page) => return Ok(page),
            Err(e) => tracing::debug!(error = %e, "直接の共有の埋め戻しのページをやり直します"),
        }
        tokio::time::sleep(wait).await;
    }
    copy_page(db, authz, after).await
}

/// `after` の次の 1 ページを写す。ノードが残っていなければ `None`。
async fn copy_page(
    db: &PgPool,
    authz: &dyn AuthzClient,
    after: Uuid,
) -> Result<Option<Page>, StorageError> {
    let page = next_page(db, after).await?;
    let Some(last) = page.last().map(|n| n.id) else {
        return Ok(None);
    };
    // 先に Vec にする（借りた要素の `map` をそのまま流すと、spawn する側で Send と判定されない）。
    let reads: Vec<_> = page.iter().map(|node| read_node(authz, node)).collect();
    let read: Vec<(&NodeRef, Vec<Candidate>)> = futures::stream::iter(reads)
        .buffer_unordered(READ_CONCURRENCY)
        .try_collect()
        .await?;

    let mut scopes = BTreeMap::<(&str, &str), Vec<(Uuid, Candidate)>>::new();
    for (node, found) in read {
        if !found.is_empty() {
            scopes
                .entry((&node.tenant_id, &node.org))
                .or_default()
                .extend(found.into_iter().map(|c| (node.id, c)));
        }
    }
    let mut copied = 0;
    for ((tenant, org), rows) in scopes {
        let tenant = TenantId::parse(tenant).map_err(|e| StorageError::Integrity(e.to_string()))?;
        copied += insert(db, &tenant, org, &rows).await?;
    }
    Ok(Some(Page {
        last,
        nodes: page.len() as u64,
        rows: copied,
    }))
}

/// ノードの直接のタプルを読み、写す候補を返す。
async fn read_node<'a>(
    authz: &dyn AuthzClient,
    node: &'a NodeRef,
) -> Result<(&'a NodeRef, Vec<Candidate>), StorageError> {
    let kind = NodeKind::parse(&node.kind)
        .ok_or_else(|| StorageError::Integrity(format!("不正な kind: {}", node.kind)))?;
    // 識別子は、その行のテナントの名前空間で組む。
    let ns = Namespace::for_tenant(&node.tenant_id);
    let tuples = authz
        .read_tuples(&node_fga_object(&ns, kind, node.id), None)
        .await?;
    Ok((node, candidates(&ns, &tuples)))
}

/// ノードの直接のタプルから、写す候補を選ぶ（モジュールの doc の「写さないもの」）。
///
/// ほかのテナントの主体・ワークフローの主体・共有リンクの組織全体などは [`ShareTarget`] に解けないので落ちる。
fn candidates(ns: &Namespace<'_>, tuples: &[ReadTupleKey]) -> Vec<Candidate> {
    let held: HashSet<(&str, &str)> = tuples
        .iter()
        .map(|t| (t.user.as_str(), t.relation.as_str()))
        .collect();
    tuples
        .iter()
        .filter_map(|t| {
            let role = Relation::parse(&t.relation).and_then(ShareRole::from_relation)?;
            let target = ShareTarget::parse_subject(ns, &t.user)?;
            if held.contains(&(t.user.as_str(), Relation::Owner.as_str())) {
                return None;
            }
            let via_link = held.contains(&(t.user.as_str(), role.relation_via_link().as_str()));
            Some(Candidate {
                subject: target.local_subject(),
                relation: role.relation().as_str(),
                unless_link_user: match target {
                    ShareTarget::User { id } if !via_link => Some(id),
                    _ => None,
                },
            })
        })
        .collect()
}

/// 1 つのテナント・組織の候補を写す。
///
/// ノードの行を `FOR KEY SHARE` で押さえてから書く（完全削除が先なら書かず、後なら書いた行も一緒に消える）。
/// 撤去中・撤去済みのテナントには書かない。撤去でないのにテナントのロックを取れない（移行中など）ときは
/// 誤りを返す。飛ばすと、そのテナントの共有を落としたまま済んだ印が付く。
async fn insert(
    db: &PgPool,
    tenant: &TenantId,
    org: &str,
    rows: &[(Uuid, Candidate)],
) -> Result<u64, StorageError> {
    let mut tx = crate::db_tenant::begin_tenant_tx(db, tenant).await?;
    match BlobStorage::protect_lifecycle_on(&mut tx, tenant).await {
        Ok(()) => {}
        Err(StorageError::NotFound) => {
            let gone: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tenant \
                 WHERE tenant_id = $1 AND status IN ('deleting', 'deleted'))",
            )
            .bind(tenant.as_str())
            .fetch_one(&mut *tx)
            .await?;
            return if gone {
                Ok(0)
            } else {
                Err(StorageError::Locked)
            };
        }
        Err(e) => return Err(e),
    }
    let nodes: Vec<Uuid> = rows.iter().map(|(id, _)| *id).collect();
    let subjects: Vec<&str> = rows.iter().map(|(_, c)| c.subject.as_str()).collect();
    let relations: Vec<&str> = rows.iter().map(|(_, c)| c.relation).collect();
    let link_users: Vec<Option<&str>> = rows
        .iter()
        .map(|(_, c)| c.unless_link_user.as_deref())
        .collect();
    let live: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM node WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) \
         ORDER BY id FOR KEY SHARE",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&nodes)
    .fetch_all(&mut *tx)
    .await?;
    let copied = sqlx::query(
        "INSERT INTO node_direct_share (tenant_id, org, node_id, subject, relation) \
         SELECT $1, $2, c.node_id, c.subject, c.relation \
           FROM unnest($3::uuid[], $4::text[], $5::text[], $6::text[]) \
                AS c (node_id, subject, relation, link_user) \
          WHERE c.node_id = ANY($7) \
            AND NOT EXISTS (SELECT 1 FROM node_share_link_grant g \
                             WHERE g.tenant_id = $1 AND g.node_id = c.node_id \
                               AND g.user_id = c.link_user AND g.role = c.relation \
                               AND g.revoked_at IS NULL) \
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&nodes)
    .bind(&subjects)
    .bind(&relations)
    .bind(&link_users)
    .bind(&live)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuple(user: &str, relation: &str) -> ReadTupleKey {
        ReadTupleKey {
            user: user.into(),
            relation: relation.into(),
            object: "folder:t1|x".into(),
        }
    }

    fn picked(tuples: &[ReadTupleKey]) -> Vec<(String, &'static str, Option<String>)> {
        candidates(&Namespace::for_tenant("t1"), tuples)
            .into_iter()
            .map(|c| (c.subject, c.relation, c.unless_link_user))
            .collect()
    }

    /// 人と部署の viewer / editor だけを選び、ほかの relation・主体・テナントは落とす。
    #[test]
    fn picks_only_direct_people_and_departments() {
        let tuples = [
            tuple("user:t1|bob", "viewer"),
            tuple("role:t1|sales#member", "editor"),
            tuple("user:t2|eve", "viewer"),
            tuple("organization:t1|acme#member", "viewer"),
            tuple("folder:t1|parent", "parent"),
            tuple("user:t1|carol", "viewer_via_link"),
        ];
        assert_eq!(
            picked(&tuples),
            vec![
                ("user:bob".into(), "viewer", Some("bob".into())),
                ("role:sales#member".into(), "editor", None),
            ]
        );
    }

    /// 持ち主自身の editor（会話の作業フォルダに chat が付ける）は共有に数えない。
    #[test]
    fn skips_the_owner() {
        let tuples = [
            tuple("user:t1|alice", "owner"),
            tuple("user:t1|alice", "editor"),
        ];
        assert_eq!(picked(&tuples), vec![]);
    }

    /// 同じ役割の via_link があれば、リンクの分はそちらなので台帳を見ずに写す。役割が違えば見る。
    #[test]
    fn explicit_share_beside_a_redeemed_link_is_kept() {
        let tuples = [
            tuple("user:t1|bob", "viewer"),
            tuple("user:t1|bob", "editor"),
            tuple("user:t1|bob", "viewer_via_link"),
        ];
        assert_eq!(
            picked(&tuples),
            vec![
                ("user:bob".into(), "viewer", None),
                ("user:bob".into(), "editor", Some("bob".into())),
            ]
        );
    }
}
