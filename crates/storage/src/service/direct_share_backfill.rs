//! 0181 より前からある直接の共有（人・部署）を、写し（`node_direct_share`）へ 1 回だけ埋め戻す。
//!
//! 写しは 0181 の後の共有・解除（`sharing.rs`）でしか書かれないので、それより前の共有は OpenFGA のタプルにしか無い。
//! 起動時に全ノードの直接のタプルを読み、viewer / editor の `user:`・`role:…#member` を行にする。会話の共有で
//! 作業フォルダに付いたもの（chat が付ける）も同じタプルなので、同じように写る。
//!
//! # 写さないもの
//!
//! - **共有リンクを開いて付いた per-user のタプル**。リンクの側で数える。いまの redeem は `viewer_via_link`・
//!   `editor_via_link` に書くが、前の版は明示の共有と同じ viewer / editor に書いていて、再解錠しても失効しても
//!   その旧いタプルは残る。タプルだけでは出自が分からないので、リンクで開いた形跡（台帳 `node_share_link_grant`・
//!   via_link のタプル・解錠の監査のどれか）がある人は、明示の共有が続いていると監査（最後が `node.share`）で
//!   確かめられるときだけ写す。会話の共有で付いた権限は監査が会話の側にあるので、そのフォルダを作業フォルダに
//!   している会話が付けた記録（`thread_workspace_share`）と、記録の無い前の版の editor のために、会話の監査（最後が
//!   `thread.share`）と会話の持ち主も見る。
//! - **そのノードの持ち主自身のタプル**。前の版の chat は、誰にも共有していない会話でも、作業フォルダの editor を
//!   会話の持ち主に付けていた。写すと自分だけのフォルダが「共有」に見える。
//!
//! ゴミ箱のノードも対象にする。ゴミ箱に入れてもタプルは残り、復元するとそのまま共有に戻るため。
//!
//! # 古い行を消す
//!
//! 会話の共有が写しを合わせる前の版は、作業フォルダのタプルだけを変えていた。その版で外した共有の行は残り、付けた共有の
//! 行は無い。そこで、足すだけでなく、OpenFGA にタプルの無い行を消す。消すのは、そのノードの共有のロック
//! （[`super::share_lease`]）を取って読み直してからで、同時の共有が書いた行は消さない（[`align`]）。
//!
//! タプルが 1 本も無いノードの行は消さない。ノードには必ず持ち主のタプルがあるので、つなぐ先のストアを間違えている。
//!
//! 前の版のサーバーが動いているうちに済んでしまうと、その後の変更は残る。入れ替えが終わってから
//! `shiki-admin resync-direct-shares` でもう一度走らせる（docs/guides/tenant-ops.md）。
//!
//! # 会話の共有の後で合わせる
//!
//! 会話の共有・解除・削除と自動の付与（chat）は、作業フォルダのタプルを OpenFGA に直接書く。終わった後に
//! [`sync_direct_shares`] を呼び、そのフォルダの写しをいまのタプルに合わせる。何が変わったかは渡さず、ロックの中で
//! 読み直して合わせるので、呼ばれる順や重なりに依らない。失敗しても権限は変わらず、次に合わせるときに直る。会話を
//! 削除した後など、次が無いフォルダは `shiki-admin resync-direct-shares` で直す。
//!
//! # 1 回だけ・1 本だけ
//!
//! 終わったら `maintenance_schedule` に [`JOB_NAME`] の行を残し、次の起動からは何もしない。走らせるのは DB の
//! セッションの advisory lock を取れた 1 台だけで、ほかは [`WAIT`] ごとに見に行き、印があれば終わる。途中で落ちたら
//! 頭からやり直す（挿入は冪等）。
//!
//! 名前空間の無い旧い識別子のタプル（`folder:<id>`）は読まないので、旧い識別子の移行（`shiki-admin retenant --legacy`）は
//! 終わりに印を外してやり直す（[`redo_direct_share_backfill`]）。
//!
//! 接続は共用のプールから取らず、専用に 2 本（ロック用と作業用）張って、終わったら閉じる。長く持つロックで
//! 利用者の処理や撤去を待たせず、共用のプールが 1 本でも走れる。
//!
//! # 撤去・移行との排他
//!
//! OpenFGA を読む前にテナントのロック（撤去・移行と同じキーの共有側）を取り、書き終えるまで持つ。移行はタプルを
//! 先に移してから DB の名前を変えるので、ロックの外で読むと「共有なし」に見えたまま済んでしまう。ロックを取れない・
//! 読んだ後に別のテナントへ移っていたページは、読むところからやり直す。
//!
//! # 表示がずれうるところ
//!
//! 写しは一覧の表示だけに使い、認可は OpenFGA で決まるので、次のずれは権限に影響しない。
//!
//! - リンクで開いた形跡のある人への明示の共有は、監査が保持期間で消えていれば確かめられず、写らない。形跡のほうが
//!   全部消えていれば、旧いタプルを明示の共有として写す。
//! - 会話の共有の後の合わせ直しに失敗したか、その前に処理が打ち切られたら、次に合わせるまで古いまま出る。
//! - 版を入れ替えている間に、0181 より前の版のサーバー（会話の共有は、写しを合わせるようになる前の版）が
//!   付けた共有は、読み終えたノードなら写らない。共有し直すと入る。

use std::collections::{BTreeMap, HashSet};
use std::{sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, Namespace, ReadTupleKey, Relation, TenantId};
use sqlx::{postgres::PgPoolOptions, PgConnection, PgPool};
use uuid::Uuid;

use super::node_fga_object;
use super::share_lease::ShareLease;
use crate::audit::AuditAction;
use crate::blob_storage::BlobStorage;
use crate::error::StorageError;
use crate::model::{NodeKind, ShareRole, ShareTarget};

/// 済んだ印（`maintenance_schedule.job_name`）。advisory lock のキーも兼ねる。
///
/// `_v2`: 古い行も消すようになった版。足すだけだった版で済んでいても、もう一度走らせる。
const JOB_NAME: &str = "storage_node_direct_share_backfill_v2";
/// 1 ページのノード数。
const PAGE: i64 = 200;
/// タプルの読み取りの並行数の上限（起動直後の OpenFGA を、利用者の認可と取り合わない）。
const READ_CONCURRENCY: usize = 8;
/// 1 つの単位（[`READ_CONCURRENCY`] 件）のタプルを読む時間の上限（その間、撤去・移行を待たせるので長く持たない）。
const READ_TIMEOUT: Duration = Duration::from_mins(1);
/// 専用の接続の後片付けを待つ上限。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// ページの処理に失敗したとき、同じページをやり直すまでの間隔（回数ぶん）。
const PAGE_RETRY: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(2),
    Duration::from_secs(10),
];
/// [`sync_direct_shares`] 全体の上限（会話の共有の応答を長く待たせない）。
const SYNC_TIMEOUT: Duration = Duration::from_secs(10);
/// ほかの 1 台が走らせているか、失敗したときに、次に見に行くまで。
const WAIT: Duration = Duration::from_mins(1);

/// [`backfill_direct_shares`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectShareBackfill {
    /// 最後まで写した。印を残す（`empty` が `nodes` と同じときを除く）。
    Done {
        /// 確かめたノードの数（撤去したテナントの分は除く）。
        nodes: u64,
        /// 足した行の数。
        copied: u64,
        /// タプルが 1 本も無かったノードの数（全部なら、つなぐ先のストアを間違えている）。
        empty: u64,
    },
    /// 前に済んでいるので何もしなかった。
    AlreadyDone,
    /// ほかの 1 台が走らせているので何もしなかった。
    Busy,
}

/// 埋め戻すノード 1 件。
#[derive(Clone, sqlx::FromRow)]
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
    /// 相手が人なら、その id（リンクで開いた形跡を調べる）。部署はリンクを開かないので `None`。
    user_id: Option<String>,
    /// 同じ役割の via_link のタプルもある（リンクで開いた形跡の 1 つ）。
    via_link: bool,
}

/// 埋め戻しをバックグラウンドで始める（shiki-server の起動から呼ぶ）。済むまでやり直し、済んだら終わる。
pub fn spawn_direct_share_backfill(
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match backfill_direct_shares(&db, authz.as_ref()).await {
                Ok(DirectShareBackfill::Done {
                    nodes,
                    copied,
                    empty,
                }) => {
                    tracing::info!(
                        nodes,
                        copied,
                        empty,
                        "既にある直接の共有を写しへ埋め戻しました"
                    );
                    return;
                }
                Ok(DirectShareBackfill::AlreadyDone) => return,
                Ok(DirectShareBackfill::Busy) => {}
                Err(e) => {
                    let (kind, status) = safe_fields(&e);
                    tracing::warn!(
                        error.kind = kind,
                        status,
                        "直接の共有の埋め戻しに失敗しました（やり直します）"
                    );
                }
            }
            tokio::time::sleep(WAIT).await;
        }
    })
}

/// 埋め戻しを 1 回試す。済んでいるか、ほかの 1 台が走らせていれば何もしない。
///
/// 走っている間は、`db` と同じ接続先へ専用の接続を 2 本張る（`db` の接続は、済んだかを見る間しか使わない）。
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
    let own = PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*db.connect_options()).clone())
        .await?;
    let result = run(&own, authz).await;
    // 閉じ終わるのを待ち、戻った時点でロックが外れているようにする（途中で捨てられても、接続ごと閉じて外れる）。
    if tokio::time::timeout(CLOSE_TIMEOUT, own.close())
        .await
        .is_err()
    {
        tracing::debug!("埋め戻しの専用の接続を時間内に閉じられませんでした");
    }
    result
}

/// 専用のプール（2 本）で走らせる。
async fn run(db: &PgPool, authz: &dyn AuthzClient) -> Result<DirectShareBackfill, StorageError> {
    let mut lock = db.acquire().await?;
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

    let mut progress = Progress::default();
    while copy_page_with_retry(db, authz, &mut progress).await? {}
    let Progress {
        nodes,
        copied,
        empty,
        ..
    } = progress;
    // どのノードにもタプルが無ければ、ストアを間違えている。印を残さず、正しいストアでの次の起動に任せる。
    if nodes == 0 || empty < nodes {
        // ロックの接続で書く。接続が切れてロックを失っていれば印を残さず、やり直す。
        sqlx::query(
            "INSERT INTO maintenance_schedule (job_name) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(JOB_NAME)
        .execute(&mut *lock)
        .await?;
    }
    Ok(DirectShareBackfill::Done {
        nodes,
        copied,
        empty,
    })
}

/// 済んだ印を外して、もう一度走らせる（走っている埋め戻しがあれば、終わるのを待ってから外す）。
///
/// 写しに無かった共有のタプルが、埋め戻しの後にまとめて現れたとき（旧い識別子の移行）に呼ぶ。失敗しても印は外れた
/// ままなので、次のサーバーの起動がやり直す。
///
/// # Errors
///
/// 印を外せなかったときと、[`backfill_direct_shares`] の失敗。
pub async fn redo_direct_share_backfill(
    db: &PgPool,
    authz: &dyn AuthzClient,
) -> Result<DirectShareBackfill, StorageError> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(JOB_NAME)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM maintenance_schedule WHERE job_name = $1")
        .bind(JOB_NAME)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    backfill_direct_shares(db, authz).await
}

/// ログに出してよい項目（エラーの種別と、OpenFGA の HTTP ステータス）。応答の本文や DB の文言は載せない
/// （docs/design.md §4.9）。
fn safe_fields(e: &StorageError) -> (&'static str, Option<u16>) {
    let status = match e {
        StorageError::Authz(authz::AuthzError::Unexpected { status, .. }) => Some(*status),
        _ => None,
    };
    (crate::span_err::storage_kind(e), status)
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

/// どこまで写したか。ページのやり直しをまたいで持つ。
#[derive(Default)]
struct Progress {
    /// 写し終えた最後のページの、最後のノード（nil は頭から）。
    after: Uuid,
    /// いまのページで確定したノード（やり直しで読み直さない）。
    settled: HashSet<Uuid>,
    /// 確定したが、まだ共有のロックの下で確かめ直していないノード（失敗しても、ここからやり直す）。
    recheck: Vec<NodeRef>,
    nodes: u64,
    copied: u64,
    empty: u64,
}

/// 次の 1 ページを写し、ノードが残っていなければ `false` を返す。一時的な失敗で頭からやり直さないよう、同じページを
/// （読むところから・確定した分を除いて）何回か試す。
async fn copy_page_with_retry(
    db: &PgPool,
    authz: &dyn AuthzClient,
    progress: &mut Progress,
) -> Result<bool, StorageError> {
    for wait in PAGE_RETRY {
        match copy_page(db, authz, progress).await {
            Ok(more) => return Ok(more),
            Err(e) => {
                let (kind, status) = safe_fields(&e);
                tracing::debug!(
                    error.kind = kind,
                    status,
                    "直接の共有の埋め戻しのページをやり直します"
                );
            }
        }
        tokio::time::sleep(wait).await;
    }
    copy_page(db, authz, progress).await
}

/// 次の 1 ページのうち、まだ確定していないノードを写す。ノードが残っていなければ `false`。
async fn copy_page(
    db: &PgPool,
    authz: &dyn AuthzClient,
    progress: &mut Progress,
) -> Result<bool, StorageError> {
    recheck_nodes(db, authz, progress).await?;
    let page = next_page(db, progress.after).await?;
    let Some(last) = page.last().map(|n| n.id) else {
        return Ok(false);
    };
    let mut scopes = BTreeMap::<(String, String), Vec<NodeRef>>::new();
    for node in page {
        if progress.settled.contains(&node.id) {
            continue;
        }
        scopes
            .entry((node.tenant_id.clone(), node.org.clone()))
            .or_default()
            .push(node);
    }
    for ((tenant, org), scope) in scopes {
        let tenant = TenantId::parse(tenant).map_err(|e| StorageError::Integrity(e.to_string()))?;
        for unit in scope.chunks(READ_CONCURRENCY) {
            // 確定するたびに数える（後の単位が失敗しても、やり直しで二度読まず、件数も落とさない）。
            let done = copy_unit(db, authz, &tenant, &org, unit).await?;
            progress.copied += done.copied;
            progress.empty += done.empty;
            progress.nodes += done.nodes;
            progress.settled.extend(unit.iter().map(|n| n.id));
            let recheck = unit.iter().filter(|n| done.recheck.contains(&n.id));
            progress.recheck.extend(recheck.cloned());
            recheck_nodes(db, authz, progress).await?;
        }
    }
    progress.after = last;
    progress.settled.clear();
    Ok(true)
}

/// 確かめ直しの残りを片付ける。
async fn recheck_nodes(
    db: &PgPool,
    authz: &dyn AuthzClient,
    progress: &mut Progress,
) -> Result<(), StorageError> {
    while let Some(node) = progress.recheck.last() {
        align(db, authz, node).await?;
        progress.recheck.pop();
    }
    Ok(())
}

/// ノードの写しを、OpenFGA のいまのタプルに合わせる（表示用。権限は変えない）。
///
/// chat が作業フォルダのタプルを変えた後に呼ぶ。消えたノードなら何もしない。
///
/// # Errors
///
/// DB か OpenFGA の失敗と、[`SYNC_TIMEOUT`] の時間切れ。写しが古いまま残るだけなので、呼ぶ側は元の操作を失敗にしない。
#[tracing::instrument(
    name = "storage.sync_direct_shares",
    skip_all,
    fields(tenant_id = ctx.tenant_id(), node_id = %node_id),
)]
pub async fn sync_direct_shares(
    db: &PgPool,
    authz: &dyn AuthzClient,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<(), StorageError> {
    let sync = async {
        let mut tx = crate::db_tenant::begin_tenant_tx(db, ctx.tenant()).await?;
        // org-sql: allow(作業フォルダの組織を知るために主キーで引く。テナントは絞り、写しはその組織に書く)
        let node: Option<NodeRef> = sqlx::query_as(
            "SELECT id, tenant_id, org, kind FROM node WHERE id = $1 AND tenant_id = $2",
        )
        .bind(node_id)
        .bind(ctx.tenant_id())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        match node {
            Some(node) => align(db, authz, &node).await,
            None => Ok(()),
        }
    };
    let synced = tokio::time::timeout(SYNC_TIMEOUT, sync)
        .await
        .unwrap_or(Err(StorageError::Locked));
    crate::span_err::storage(synced)
}

/// ノード 1 つの写しを、共有のロックを取って読み直したタプルに合わせる（古い行を消し、無い行を足す）。
///
/// ドライブの付け外しも同じロックの中で写しを書くので、同時の付け外しの行を消したり、古い行を足したりしない。
async fn align(db: &PgPool, authz: &dyn AuthzClient, node: &NodeRef) -> Result<(), StorageError> {
    let tenant = &TenantId::parse(node.tenant_id.clone())
        .map_err(|e| StorageError::Integrity(e.to_string()))?;
    let org = node.org.as_str();
    let ctx = super::system_ctx(tenant.as_str(), org, "system:direct-share-backfill")?;
    let mut lease = ShareLease::acquire(db, &ctx, node.id).await?;
    let result = async {
        let read = tokio::time::timeout(READ_TIMEOUT, read_node(authz, node))
            .await
            .map_err(|_| StorageError::Integrity("タプルの読み取りが時間切れです".into()))??;
        if read.empty {
            tracing::warn!(node_id = %node.id, "タプルが 1 本も無いので、共有の写しに触れません");
            return Ok(());
        }
        let rows: Vec<(Uuid, Candidate)> =
            read.candidates.into_iter().map(|c| (node.id, c)).collect();
        let (subjects, relations): (Vec<String>, Vec<String>) = read.held.into_iter().unzip();
        let mut tx = sqlx::Connection::begin(lease.conn()?).await?;
        crate::db_tenant::set_tenant(&mut tx, tenant).await?;
        // 写しより先にノードの行を押さえる。完全削除もノード → 写しの順に押さえるので、逆にするとデッドロックする。
        let live: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM node WHERE id = $1 AND tenant_id = $2 AND org = $3 FOR KEY SHARE",
        )
        .bind(node.id)
        .bind(tenant.as_str())
        .bind(org)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            // 完全に削除された（写しも一緒に消えている）。
            return Ok(());
        }
        let removed = sqlx::query(
            "DELETE FROM node_direct_share s \
              WHERE s.tenant_id = $1 AND s.org = $2 AND s.node_id = $3 \
                AND NOT EXISTS (SELECT 1 FROM unnest($4::text[], $5::text[]) AS h (subject, relation) \
                                 WHERE h.subject = s.subject AND h.relation = s.relation)",
        )
        .bind(tenant.as_str())
        .bind(org)
        .bind(node.id)
        .bind(&subjects)
        .bind(&relations)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let added = if rows.is_empty() {
            0
        } else {
            insert(&mut tx, tenant, org, &rows).await?.len()
        };
        tx.commit().await?;
        if removed > 0 || added > 0 {
            tracing::info!(node_id = %node.id, removed, added, "共有の写しを合わせました");
        }
        Ok(())
    }
    .await;
    lease.release().await;
    result
}

/// 1 つのテナント・組織の、並べて読める数（[`READ_CONCURRENCY`]）までのノードを写す。
///
/// この単位で確定する。OpenFGA が遅くても、読み終えた分を捨てずに進み、撤去・移行を長く待たせない。
///
/// テナントのロックを取ってからタプルを読み、同じ Tx で書く（モジュールの doc の「撤去・移行との排他」）。
/// 撤去中・撤去済みのテナントには書かない。撤去でないのにロックを取れない（移行中など）ときと、ページを読んだ後に
/// 別のテナントへ移ったノードがあるときは誤りを返す。飛ばすと、その共有を落としたまま済んだ印が付く。
async fn copy_unit(
    db: &PgPool,
    authz: &dyn AuthzClient,
    tenant: &TenantId,
    org: &str,
    unit: &[NodeRef],
) -> Result<UnitDone, StorageError> {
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
                Ok(UnitDone::default())
            } else {
                Err(StorageError::Locked)
            };
        }
        Err(e) => return Err(e),
    }
    let ids: Vec<Uuid> = unit.iter().map(|n| n.id).collect();
    let here: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT id FROM node WHERE tenant_id = $1 AND org = $2 AND id = ANY($3)",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let missing: Vec<Uuid> = ids.into_iter().filter(|id| !here.contains(id)).collect();
    if !missing.is_empty() {
        // 完全に削除されたのなら、読み直したページには出てこない。移行で名前が変わったのなら新しい名前で出てくる。
        return Err(StorageError::Locked);
    }

    let read = futures::future::try_join_all(unit.iter().map(|node| read_node(authz, node)));
    let nodes = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| StorageError::Integrity("タプルの読み取りが時間切れです".into()))??;
    let ids: Vec<Uuid> = nodes.iter().map(|n| n.id).collect();
    let empty = nodes.iter().filter(|n| n.empty).count() as u64;
    let existing: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT node_id, subject, relation FROM node_direct_share \
         WHERE tenant_id = $1 AND org = $2 AND node_id = ANY($3)",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    let mut recheck: HashSet<Uuid> = existing
        .into_iter()
        .filter(|(id, subject, relation)| {
            let key = (subject.clone(), relation.clone());
            nodes
                .iter()
                .any(|n| n.id == *id && !n.empty && !n.held.contains(&key))
        })
        .map(|(id, ..)| id)
        .collect();
    let rows: Vec<(Uuid, Candidate)> = nodes
        .into_iter()
        .flat_map(|n| n.candidates.into_iter().map(move |c| (n.id, c)))
        .collect();
    let copied = if rows.is_empty() {
        Vec::new()
    } else {
        insert(&mut tx, tenant, org, &rows).await?
    };
    tx.commit().await?;
    // 読んでから書くまでの間に解除された共有を足したかもしれないので、足したノードも確かめ直す。
    recheck.extend(&copied);
    Ok(UnitDone {
        nodes: unit.len() as u64,
        copied: copied.len() as u64,
        empty,
        recheck,
    })
}

/// [`copy_unit`] の結果。
#[derive(Default)]
struct UnitDone {
    /// タプルを読んだノードの数（撤去したテナントのノードは読まない）。
    nodes: u64,
    copied: u64,
    empty: u64,
    /// 共有のロックの下で確かめ直すノード。
    recheck: HashSet<Uuid>,
}

/// ノードの直接のタプルから読み取ったもの。
struct NodeShares {
    id: Uuid,
    /// タプルが 1 本も無い（ノードには必ず持ち主のタプルがあるので、読めていないのと同じに扱う）。
    empty: bool,
    /// 写す候補。
    candidates: Vec<Candidate>,
    /// 直接の共有のタプル全部（写しの `subject`・`relation` の形）。ここに無い行は古い。
    held: HashSet<(String, String)>,
}

/// ノードの直接のタプルを読み、写す候補と、残してよい行を返す。
async fn read_node(authz: &dyn AuthzClient, node: &NodeRef) -> Result<NodeShares, StorageError> {
    let kind = NodeKind::parse(&node.kind)
        .ok_or_else(|| StorageError::Integrity(format!("不正な kind: {}", node.kind)))?;
    // 識別子は、その行のテナントの名前空間で組む。
    let ns = Namespace::for_tenant(&node.tenant_id);
    let tuples = authz
        .read_tuples(&node_fga_object(&ns, kind, node.id), None)
        .await?;
    let held = tuples
        .iter()
        .filter_map(|t| {
            let role = Relation::parse(&t.relation).and_then(ShareRole::from_relation)?;
            let target = ShareTarget::parse_subject(&ns, &t.user)?;
            Some((target.local_subject(), role.relation().as_str().to_owned()))
        })
        .collect();
    Ok(NodeShares {
        id: node.id,
        empty: tuples.is_empty(),
        candidates: candidates(&ns, &tuples),
        held,
    })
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
                user_id: match target {
                    ShareTarget::User { id } => Some(id),
                    ShareTarget::Role { .. } => None,
                },
                via_link,
            })
        })
        .collect()
}

/// 候補のうち、共有リンクだけで付いたのではないものを写す（モジュールの doc の「写さないもの」）。
///
/// 足した行のノードを返す（行の数だけ並ぶ）。
///
/// ノードの行を `FOR KEY SHARE` で押さえてから書く（完全削除が先なら書かず、後なら書いた行も一緒に消える）。
async fn insert(
    conn: &mut PgConnection,
    tenant: &TenantId,
    org: &str,
    rows: &[(Uuid, Candidate)],
) -> Result<Vec<Uuid>, StorageError> {
    let nodes: Vec<Uuid> = rows.iter().map(|(id, _)| *id).collect();
    let subjects: Vec<&str> = rows.iter().map(|(_, c)| c.subject.as_str()).collect();
    let relations: Vec<&str> = rows.iter().map(|(_, c)| c.relation).collect();
    let users: Vec<Option<&str>> = rows.iter().map(|(_, c)| c.user_id.as_deref()).collect();
    let via_links: Vec<bool> = rows.iter().map(|(_, c)| c.via_link).collect();
    let live: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM node WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) \
         ORDER BY id FOR KEY SHARE",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&nodes)
    .fetch_all(&mut *conn)
    .await?;
    // 台帳は取り消し済みの行も形跡に数える。node_id の索引は生きている行にしか無いので、ノードのリンクから主キー
    // （link_id, user_id）で引く。監査の役割は、書いていない古い行も形跡に数える。
    let copied = sqlx::query_scalar(
        "INSERT INTO node_direct_share (tenant_id, org, node_id, subject, relation) \
         SELECT $1, $2, c.node_id, c.subject, c.relation \
           FROM unnest($3::uuid[], $4::text[], $5::text[], $6::text[], $7::bool[]) \
                AS c (node_id, subject, relation, user_id, via_link) \
          WHERE c.node_id = ANY($8) \
            AND (c.user_id IS NULL \
                 OR NOT (c.via_link \
                         OR EXISTS (SELECT 1 FROM node_share_link l \
                                      JOIN node_share_link_grant g \
                                        ON g.tenant_id = $1 AND g.link_id = l.link_id \
                                       AND g.user_id = c.user_id AND g.role = c.relation \
                                     WHERE l.tenant_id = $1 AND l.org = $2 \
                                       AND l.node_id = c.node_id) \
                         OR EXISTS (SELECT 1 FROM audit_log a \
                                     WHERE a.tenant_id = $1 AND a.org = $2 \
                                       AND a.object_type IN ('file', 'folder') \
                                       AND a.object_id = c.node_id::text \
                                       AND a.action = $9 AND a.decision = 'allow' \
                                       AND a.actor = c.user_id \
                                       AND COALESCE(a.metadata ->> 'role', c.relation) = c.relation)) \
                 OR $10 = (SELECT a.action FROM audit_log a \
                            WHERE a.tenant_id = $1 AND a.org = $2 \
                              AND a.object_type IN ('file', 'folder') \
                              AND a.object_id = c.node_id::text \
                              AND a.action IN ($10, $11) AND a.decision = 'allow' \
                              AND a.metadata -> 'target' \
                                  = jsonb_build_object('type', 'user', 'id', c.user_id) \
                              AND a.metadata ->> 'role' = c.relation \
                            ORDER BY a.id DESC LIMIT 1) \
                 OR EXISTS (SELECT 1 FROM thread_workspace_share w \
                              JOIN thread t ON t.tenant_id = $1 AND t.org = $2 \
                                           AND t.id = w.thread_id AND t.deleted_at IS NULL \
                             WHERE w.tenant_id = $1 AND w.applied_folder_id = c.node_id \
                               AND w.target_type = 'user' AND w.target_id = c.user_id \
                               AND w.granted = c.relation) \
                 OR (c.relation = 'editor' \
                     AND EXISTS (SELECT 1 FROM thread t \
                                  WHERE t.tenant_id = $1 AND t.org = $2 \
                                    AND t.workspace_folder_id = c.node_id AND t.deleted_at IS NULL \
                                    AND (t.owner = c.user_id \
                                         OR $12 = (SELECT a.action FROM audit_log a \
                                                    WHERE a.tenant_id = $1 AND a.org = $2 \
                                                      AND a.object_type = 'thread' \
                                                      AND a.object_id = t.id::text \
                                                      AND a.action IN ($12, $13) AND a.decision = 'allow' \
                                                      AND a.metadata -> 'target' \
                                                          = jsonb_build_object('type', 'user', 'id', c.user_id) \
                                                      AND a.metadata ->> 'role' = c.relation \
                                                    ORDER BY a.id DESC LIMIT 1))))) \
         ON CONFLICT DO NOTHING RETURNING node_id",
    )
    .bind(tenant.as_str())
    .bind(org)
    .bind(&nodes)
    .bind(&subjects)
    .bind(&relations)
    .bind(&users)
    .bind(&via_links)
    .bind(&live)
    .bind(AuditAction::NodeShareLinkRedeem.as_str())
    .bind(AuditAction::NodeShare.as_str())
    .bind(AuditAction::NodeUnshare.as_str())
    .bind(AuditAction::ThreadShare.as_str())
    .bind(AuditAction::ThreadUnshare.as_str())
    .fetch_all(&mut *conn)
    .await?;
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

    fn picked(tuples: &[ReadTupleKey]) -> Vec<(String, &'static str, Option<String>, bool)> {
        candidates(&Namespace::for_tenant("t1"), tuples)
            .into_iter()
            .map(|c| (c.subject, c.relation, c.user_id, c.via_link))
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
                ("user:bob".into(), "viewer", Some("bob".into()), false),
                ("role:sales#member".into(), "editor", None, false),
            ]
        );
    }

    /// 持ち主自身の editor（会話の作業フォルダに前の版の chat が付けた）は共有に数えない。
    #[test]
    fn skips_the_owner() {
        let tuples = [
            tuple("user:t1|alice", "owner"),
            tuple("user:t1|alice", "editor"),
        ];
        assert_eq!(picked(&tuples), vec![]);
    }

    /// 同じ役割の via_link があれば、リンクで開いた形跡として印を付ける。
    #[test]
    fn marks_the_same_role_via_link() {
        let tuples = [
            tuple("user:t1|bob", "viewer"),
            tuple("user:t1|bob", "editor"),
            tuple("user:t1|bob", "viewer_via_link"),
        ];
        assert_eq!(
            picked(&tuples),
            vec![
                ("user:bob".into(), "viewer", Some("bob".into()), true),
                ("user:bob".into(), "editor", Some("bob".into()), false),
            ]
        );
    }

    /// ログの項目に OpenFGA の応答の本文を載せない。
    #[test]
    fn log_fields_have_no_response_body() {
        let e = StorageError::Authz(authz::AuthzError::Unexpected {
            status: 503,
            body: "secret".into(),
        });
        assert_eq!(safe_fields(&e), ("authz", Some(503)));
        assert_eq!(safe_fields(&StorageError::Locked), ("locked", None));
    }
}
