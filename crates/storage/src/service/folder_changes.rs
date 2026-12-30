//! StorageService: フォルダの中の差分を、前回の応答の位置から返す（docs/shiki-desktop.md §5.2）。
//!
//! 範囲は「フォルダ 1 つとその中」。全件一覧（中の全部）と続き（変わったもの）を同じ入口で返し、`has_more` が偽に
//! なるまで読めば今の状態になる。続きは今の状態にするための情報で、途中の版は返さない（同じものが二度届くことはある）。
//!
//! # 取りこぼしを防ぐ
//!
//! 変更は `folder_change`（migration 0182）に、書き込みと同じトランザクションで **番号なし**で残る。番号は読むときに、
//! フォルダごとのロックの中で、コミット済みの行にだけ振る（[`number_pending`]）。振る処理が直列なので番号の順と見える
//! ようになる順が一致し、まだコミットしていない書き込みは、後で必ず今の位置より大きい番号になる。
//!
//! 全件一覧は、位置を先に決めてから id の順に読む。読んでいる間の変更は、すべてその位置より後の番号で届く。
//!
//! # 認可（二段）
//!
//! 毎回フォルダの viewer を強整合で確かめ（見えなければ存在を伏せて `NotFound`）、返す 1 件ごとにも OpenFGA で確かめる。
//! DB の親子は範囲を決めるためだけに使い、認可の近道にしない。移動は「旧親のタプルを外す → DB の確定 → 新親のタプルを
//! 付ける」の順なので、DB では中にあるのに権限がまだ無い瞬間がある。最近の変更でそうなったものは、読み飛ばすと後で届く
//! 機会が無いので、その手前で止めて次の呼び出しに回す（[`SETTLE_SECS`]）。直接の共有などで先に見えているものは止められない
//! ので、付け替えが済んだところで印を残し、移した木を出し直す（[`note_moved`]）。
//!
//! # 編集できるかの変化
//!
//! 範囲のフォルダの editor と本人のロールは、位置に入れた印（[`ChangePosition`] の `access`）と比べ、変わっていれば中を
//! 出し直す。中のフォルダ・ファイルへの共有の付け外しは、`folder_change` の相手つきの行（[`touch_access`]）で知り、関わる
//! 相手にだけ、その下を出し直す。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use std::collections::{HashMap, HashSet};

use authz::CheckTuple;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::post_filter::batch_decisions;
use crate::audit::AuditAction;
use crate::db_tenant::{begin_tenant_tx, TenantTx};

/// 位置の有効な日数。過ぎたら、全件一覧から取り直す。
pub const FOLDER_CHANGE_RETENTION_DAYS: i64 = 30;
/// 1 ページの件数の上限。
pub const FOLDER_CHANGES_MAX_LIMIT: usize = 500;
/// 1 回の呼び出しで番号を振る行数の上限（残りは次の呼び出しに回す）。
const NUMBER_BATCH: i64 = 2_000;
/// 全件一覧の前に、溜まった変更に番号を振る 1 回の行数と、回数の上限。
const BACKLOG_BATCH: i64 = 10_000;
const BACKLOG_ROUNDS: usize = 20;
/// 1 回の呼び出しで「変わった行を引く／下を出し直す」を繰り返す回数の上限。
const MAX_ROUNDS: usize = 16;
/// 権限のタプルがまだ付いていないものを待つ秒数（移動の DB の確定から新親のタプルが付くまで）。過ぎたら、見えないものと
/// して扱う（付け損ねた移動はやり直しで版が進み、また届く）。
const SETTLE_SECS: f64 = 120.0;

/// どこから読むか。
#[derive(Debug, Clone, Copy)]
pub enum ChangesFrom<'a> {
    /// 全件一覧から。
    Start,
    /// 前の応答の [`FolderChangesPage::next`]。
    Position(&'a str),
    /// 呼び出し側が封を開けられなかった位置（改竄・別の人・別のテナント・別のフォルダ）。閲覧権限を確かめた後で
    /// [`StorageError::ResyncRequired`] にする（権限の無い人に、フォルダがあることを明かさない）。
    Unreadable,
}

/// 変化の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderChangeKind {
    /// 今この範囲にある（新しい・変わった・編集できるかが変わった）。
    Changed,
    /// ゴミ箱へ移された。
    Trashed,
    /// このフォルダの下にはもう無い（外へ移された・完全に削除された）。移った先は明かさない。
    Removed,
}

/// 1 件の変化。
#[derive(Debug)]
pub struct FolderChange {
    pub change: FolderChangeKind,
    pub id: Uuid,
    pub kind: NodeKind,
    /// 今の状態と、本人が編集できるか（[`FolderChangeKind::Changed`] のときだけ）。
    pub current: Option<(Node, bool)>,
}

/// 変化の 1 ページ。
#[derive(Debug)]
pub struct FolderChangesPage {
    /// 範囲のフォルダの今の名前。
    pub folder_name: String,
    /// 本人が範囲のフォルダを編集できるか（中に作れるか）。
    pub folder_can_edit: bool,
    pub entries: Vec<FolderChange>,
    /// 続きの位置。本人・フォルダに束ねて暗号化してから外へ出す。
    pub next: String,
    /// まだ続きがある。
    pub has_more: bool,
    /// 全件一覧の途中（この応答の中身は、今あるものの一覧）。
    pub listing: bool,
}

/// 下の全部を id の順に出し直している途中の場所。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Walk {
    root: Uuid,
    after: Option<Uuid>,
    /// 全件一覧か（編集権限の変化による出し直しではない）。
    listing: bool,
}

/// 続きの位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChangePosition {
    /// 読み切ったと言える時刻（マイクロ秒）。これより前にコミットした変更はすべて届けてある。途中のページでは進めない。
    at: i64,
    /// 届けた最後の番号。
    seq: i64,
    /// 番号を振った DB の系譜（クラスタ・タイムライン・表の OID）。DB を前の時点へ復旧したり、別の DB へ戻したりすると
    /// 変わる。番号だけで比べると、復旧の後に番号が追いついたとき、巻き戻った分を読み飛ばしたまま気付けない。
    lineage: String,
    /// 編集権限の印（[`StorageService::access_mark`]）。
    access: String,
    walk: Option<Walk>,
}

/// 範囲のフォルダと、今の時刻・番号。
#[derive(sqlx::FromRow)]
struct ScopeRow {
    name: String,
    now: DateTime<Utc>,
    last_seq: i64,
    /// 記録の系譜（[`ChangePosition::lineage`]）。
    lineage: String,
}

#[derive(sqlx::FromRow)]
struct ChangeRow {
    seq: i64,
    node_id: Uuid,
    subject: String,
    kind: String,
    recent: bool,
}

#[derive(sqlx::FromRow)]
struct WalkRow {
    #[sqlx(flatten)]
    node: NodeRow,
    recent: bool,
}

/// 範囲の中のノードを、呼んだ人から見て分けたもの。
enum Seen {
    Visible(bool),
    Hidden,
}

/// 1 回の呼び出しの間に積むもの。
struct Collect {
    entries: Vec<FolderChange>,
    limit: usize,
    /// 編集権限が変わった相手に本人が入るか（この呼び出しで確かめた分）。
    concerns: HashMap<String, bool>,
    /// 見えないものがあった（範囲のフォルダの権限を、返す前に確かめ直す）。
    hidden: bool,
}

impl Collect {
    fn room(&self) -> usize {
        self.limit.saturating_sub(self.entries.len())
    }
}

/// 1 段の結果。
enum Step {
    /// 今あるものは全部届けた。
    Done,
    /// 続きがある（すぐ読める）。
    More,
    /// ここで止めて次の呼び出しに回す。
    Stop,
}

/// 編集権限が変わった相手を、変更の記録に残す（共有・共有リンクの付け外しと同じトランザクションで呼ぶ）。
///
/// 閲覧だけの付け外しは、範囲のフォルダが見えている人には何も変えないので残さない。`subject` は `user:<id>`・
/// `role:<id>#member`・[`ORG_SUBJECT`]。
pub(super) async fn touch_access(
    conn: &mut PgConnection,
    tenant_id: &str,
    org: &str,
    node_id: Uuid,
    subject: &str,
) -> Result<(), StorageError> {
    sqlx::query(
        "INSERT INTO folder_change (tenant_id, org, folder_id, node_id, subject, kind) \
         SELECT c.tenant_id, c.org, c.ancestor, c.descendant, $4, n.kind \
         FROM node_closure c JOIN node n ON n.id = c.descendant AND n.tenant_id = $1 AND n.org = $2 \
         WHERE c.tenant_id = $1 AND c.org = $2 AND c.descendant = $3 AND c.depth > 0 AND NOT n.system \
         ON CONFLICT (tenant_id, org, folder_id, node_id, subject) \
         DO UPDATE SET seq = NULL, changed_at = excluded.changed_at",
    )
    .bind(tenant_id)
    .bind(org)
    .bind(node_id)
    .bind(subject)
    .execute(conn)
    .await?;
    Ok(())
}

/// 組織の全員（共有リンクの広い付与）を表す相手。
pub(super) const ORG_SUBJECT: &str = "org";

/// 移動の権限の付け替え（DB の確定の後）が済んだ印。誰にとっても、その下を出し直す。
const MOVED_SUBJECT: &str = "*";

/// StorageService を通さずにフォルダの editor を付け外しする所（会話の作業フォルダ）が、付け外しの後に呼ぶ。
///
/// 相手がフォルダの変化を取っていれば、中を編集できるかの変化が次の呼び出しで届く。認可には関わらない印なので、残せ
/// なくても付け外しは失敗にしない（ログに残す）。
pub async fn note_editor_change(
    pool: &PgPool,
    ctx: &AuthContext,
    folder_id: Uuid,
    target: &ShareTarget,
) {
    let subject = target.local_subject();
    let noted = async {
        let mut tx = begin_tenant_tx(pool, ctx.tenant()).await?;
        touch_access(&mut tx, ctx.tenant_id(), ctx.org(), folder_id, &subject).await?;
        tx.commit().await?;
        Ok::<(), StorageError>(())
    };
    if let Err(e) = noted.await {
        tracing::warn!(
            error.kind = crate::span_err::storage_kind(&e),
            node_id = %folder_id,
            "編集権限の変化を、フォルダの変更の記録に残せませんでした"
        );
    }
}

/// 移動の権限の付け替えが済んだことを残す。
///
/// 移動は DB の確定の後に新しい親のタプルが付く。その間に読んだ人には、付け替える前の権限（編集できない・見えない）で
/// 届いている。読まれたことのある（番号の振られた）範囲にだけ残し、移した木を出し直させる。残せなくても移動は失敗に
/// しない（確定済み。ログに残す）。
pub(super) async fn note_moved(pool: &PgPool, ctx: &AuthContext, node_id: Uuid) {
    let noted = async {
        let mut tx = begin_tenant_tx(pool, ctx.tenant()).await?;
        sqlx::query(
            "INSERT INTO folder_change (tenant_id, org, folder_id, node_id, subject, kind) \
             SELECT c.tenant_id, c.org, c.ancestor, c.descendant, $4, n.kind \
             FROM node_closure c JOIN node n ON n.id = c.descendant AND n.tenant_id = $1 AND n.org = $2 \
             WHERE c.tenant_id = $1 AND c.org = $2 AND c.descendant = $3 AND c.depth > 0 \
               AND NOT n.system AND n.deleted_at IS NULL \
               AND (SELECT f.seq FROM folder_change f \
                    WHERE f.tenant_id = $1 AND f.org = $2 AND f.folder_id = c.ancestor \
                      AND f.seq IS NOT NULL ORDER BY f.seq LIMIT 1) IS NOT NULL \
             ON CONFLICT (tenant_id, org, folder_id, node_id, subject) \
             DO UPDATE SET seq = NULL, changed_at = excluded.changed_at",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node_id)
        .bind(MOVED_SUBJECT)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<(), StorageError>(())
    };
    if let Err(e) = noted.await {
        tracing::warn!(
            error.kind = crate::span_err::storage_kind(&e),
            node_id = %node_id,
            "移動の権限の付け替えを、フォルダの変更の記録に残せませんでした"
        );
    }
}

/// 番号の無いコミット済みの行に番号を振る。まだ残っているかもしれなければ `true`。
///
/// ロックは `tx` の終わりまで持つ。書き込み中の行は飛ばす（待たない。その書き込みは確定すると番号なしに戻る）ので、
/// 書き込みとデッドロックしない。
async fn number_pending(
    tx: &mut TenantTx,
    ctx: &AuthContext,
    folder_id: Uuid,
    batch: i64,
) -> Result<bool, StorageError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('folder_change:' || $1, 0))")
        .bind(folder_id.to_string())
        .execute(&mut **tx)
        .await?;
    let numbered = sqlx::query(
        "WITH pending AS MATERIALIZED ( \
           SELECT node_id, subject FROM folder_change \
           WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND seq IS NULL \
           ORDER BY changed_at, node_id, subject LIMIT $4 FOR UPDATE SKIP LOCKED), \
         numbered AS MATERIALIZED ( \
           SELECT node_id, subject, nextval('folder_change_seq') AS seq FROM pending) \
         UPDATE folder_change f SET seq = n.seq FROM numbered n \
         WHERE f.tenant_id = $1 AND f.org = $2 AND f.folder_id = $3 \
           AND f.node_id = n.node_id AND f.subject = n.subject",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(folder_id)
    .bind(batch)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(i64::try_from(numbered).unwrap_or(i64::MAX) >= batch)
}

impl StorageService {
    /// 同じ人がフォルダの変化を取りに来られる回数（1 分あたり）を変える（続けて呼ぶ結合テスト・計測用）。
    #[must_use]
    pub fn with_folder_changes_per_minute(mut self, max: u32) -> Self {
        self.changes_limiter =
            share_link_ratelimit::RedeemRateLimiter::new(chrono::Duration::seconds(60), max);
        self
    }

    /// フォルダの中の変化を 1 ページ返す（[モジュール文書](self)）。
    ///
    /// - 見えないフォルダ・無いフォルダ・ファイルの id・システム領域は、区別せず [`StorageError::NotFound`]。
    /// - 期限切れ・読めない位置は [`StorageError::ResyncRequired`]（黙って空を返さない）。
    /// - 呼びすぎは [`StorageError::RateLimited`]。
    #[tracing::instrument(
        name = "storage.folder_changes",
        skip_all,
        fields(
            tenant_id = ctx.tenant_id(),
            node_kind = "folder",
            node_id = %folder_id,
            limit = limit,
            count = tracing::field::Empty,
        ),
    )]
    pub async fn folder_changes(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        from: ChangesFrom<'_>,
        limit: usize,
        trace_id: Option<&str>,
    ) -> Result<FolderChangesPage, StorageError> {
        crate::span_err::storage(
            self.folder_changes_inner(ctx, folder_id, from, limit, trace_id)
                .await,
        )
    }

    async fn folder_changes_inner(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        from: ChangesFrom<'_>,
        limit: usize,
        trace_id: Option<&str>,
    ) -> Result<FolderChangesPage, StorageError> {
        let key = share_link_ratelimit::principal_key(ctx.tenant_id(), &ctx.principal().id);
        if !self.changes_limiter.check(&key, Utc::now()) {
            return Err(StorageError::RateLimited);
        }
        // 時刻と番号は、中を読むより先に決める（全件一覧の開始位置・読み切った時刻に使う）。
        let scope = self.load_scope(ctx, folder_id).await?;
        self.enforce_share_link_expiry(ctx, folder_id, NodeKind::Folder)
            .await?;
        let folder = ctx.ns().folder(&folder_id.to_string());
        self.require_read(
            ctx,
            &folder,
            AuditAction::FolderChangesList,
            "folder",
            &folder_id.to_string(),
            trace_id,
        )
        .await?;
        let can_edit = self
            .authz
            .check(
                &ctx.subject(),
                Relation::Editor,
                &folder,
                Consistency::HigherConsistency,
            )
            .await?;
        let access = self.access_mark(ctx, can_edit).await?;
        let mut scope = scope;
        if matches!(from, ChangesFrom::Start) {
            scope.last_seq = self.settle_backlog(ctx, folder_id).await?;
        }
        let mut pos = start_position(from, &scope, folder_id, &access)?;
        let listing = pos.walk.as_ref().is_some_and(|w| w.listing);

        let mut out = Collect {
            entries: Vec::new(),
            limit: limit.clamp(1, FOLDER_CHANGES_MAX_LIMIT),
            concerns: HashMap::new(),
            hidden: false,
        };
        let mut has_more = true;
        for _ in 0..MAX_ROUNDS {
            let step = if let Some(walk) = pos.walk.clone() {
                self.walk_step(ctx, folder_id, walk, &mut pos, &mut out)
                    .await?
            } else {
                self.change_step(ctx, folder_id, can_edit, &mut pos, &mut out)
                    .await?
            };
            match step {
                Step::Done => {
                    has_more = false;
                    pos.at = scope.now.timestamp_micros();
                    break;
                }
                Step::Stop => break,
                // 全件一覧と、その後の変化を同じページに混ぜない。
                Step::More if listing && pos.walk.is_none() => break,
                Step::More if out.room() == 0 => break,
                Step::More => {}
            }
        }
        // 読んでいる間にフォルダごと見えなくなったら、集めたものを返さない。
        if out.hidden {
            self.require_read(
                ctx,
                &folder,
                AuditAction::FolderChangesList,
                "folder",
                &folder_id.to_string(),
                trace_id,
            )
            .await?;
        }
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::FolderChangesList,
                    object_type: "folder",
                    object_id: &folder_id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "returned": out.entries.len() }),
                },
            )
            .await?;
        tracing::Span::current().record("count", out.entries.len());
        Ok(FolderChangesPage {
            folder_name: scope.name,
            folder_can_edit: can_edit,
            entries: out.entries,
            next: serde_json::to_string(&pos)
                .map_err(|e| StorageError::Integrity(format!("続きの位置を作れません: {e}")))?,
            has_more,
            listing,
        })
    }

    /// 生きているフォルダを引く。ファイル・システム領域・無いものは区別しない。
    async fn load_scope(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
    ) -> Result<ScopeRow, StorageError> {
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        // querylint: allow(schema/unknown-table) folder_change_seq は表ではなく順序（0182 が作る）
        let row = sqlx::query_as(
            "SELECT n.name, clock_timestamp() AS now, \
                    (SELECT CASE WHEN s.is_called THEN s.last_value ELSE 0 END \
                     FROM folder_change_seq s) AS last_seq, \
                    concat_ws(':', (SELECT system_identifier FROM pg_control_system()), \
                              left(pg_walfile_name(pg_current_wal_lsn()), 8), \
                              'folder_change'::regclass::oid) AS lineage \
             FROM node n \
             WHERE n.id = $1 AND n.org = $2 AND n.tenant_id = $3 \
               AND n.kind = 'folder' AND n.deleted_at IS NULL AND NOT n.system",
        )
        .bind(folder_id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.ok_or(StorageError::NotFound)
    }

    /// 全件一覧の前に、溜まっている変更に番号を振り、一覧の開始位置を返す。
    ///
    /// 一覧はこの後で読むので、ここで番号を振った変更はすべて一覧に入っている。振らないまま始めると、一覧の後の続きで
    /// 同じものがもう一度届く（振り残しは、二度届くだけで取りこぼしにはならない）。
    async fn settle_backlog(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
    ) -> Result<i64, StorageError> {
        for _ in 0..BACKLOG_ROUNDS {
            let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
            let more = number_pending(&mut tx, ctx, folder_id, BACKLOG_BATCH).await?;
            tx.commit().await?;
            if !more {
                break;
            }
        }
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        // querylint: allow(schema/unknown-table) folder_change_seq は表ではなく順序（0182 が作る）
        let last = sqlx::query_scalar(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM folder_change_seq",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(last)
    }

    /// 中のものを編集できるかに関わる、本人の側の状態の印。範囲のフォルダを編集できれば中は全部編集できるので、ロールは
    /// 見ない。編集できなければ、中のフォルダがロールに共有されていることがあるので、本人のロール（配下のロール込み）を
    /// 印にする。
    async fn access_mark(
        &self,
        ctx: &AuthContext,
        folder_can_edit: bool,
    ) -> Result<String, StorageError> {
        if folder_can_edit {
            return Ok("editor".into());
        }
        let mut roles = self
            .authz
            .list_objects(&ctx.subject(), Relation::Member, ObjectType::Role)
            .await?;
        roles.sort_unstable();
        let mut hash = Sha256::new();
        for r in &roles {
            hash.update(r.as_bytes());
            hash.update([0]);
        }
        Ok(hex::encode(&hash.finalize()[..16]))
    }

    /// `walk` の下にある今のものを、id の順に残り枠まで積む。
    async fn walk_step(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        walk: Walk,
        pos: &mut ChangePosition,
        out: &mut Collect,
    ) -> Result<Step, StorageError> {
        let want = out.room();
        // 範囲の外へ出たもの（出し直しの途中で移されたフォルダなど）は除く。出たことは変化の行で届く。
        let sql = format!(
            "SELECT {NODE_COLS}, EXISTS ( \
                 SELECT 1 FROM folder_change f \
                 WHERE f.tenant_id = $2 AND f.org = $1 AND f.folder_id = $3 AND f.node_id = node.id \
                   AND f.subject = '' \
                   AND f.changed_at > clock_timestamp() - make_interval(secs => $7)) AS recent \
             FROM node \
             WHERE org = $1 AND tenant_id = $2 AND deleted_at IS NULL AND NOT system AND id <> $3 \
               AND id IN (SELECT c.descendant FROM node_closure c \
                          WHERE c.tenant_id = $2 AND c.org = $1 AND c.ancestor = $4 \
                            AND c.descendant > $5) \
               AND ($3 = $4 OR EXISTS ( \
                     SELECT 1 FROM node_closure s \
                     WHERE s.tenant_id = $2 AND s.org = $1 AND s.ancestor = $3 AND s.descendant = node.id)) \
             ORDER BY id LIMIT $6"
        );
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        // querylint: allow(injection/format-sql) 埋め込むのは列の一覧の定数 NODE_COLS だけ（値はすべてバインド）
        let rows: Vec<WalkRow> = sqlx::query_as(&sql)
            .bind(ctx.org())
            .bind(ctx.tenant_id())
            .bind(folder_id)
            .bind(walk.root)
            // NULL を許す条件にすると、使い回される実行計画で索引の範囲にならず、毎ページ先頭から読み直す。
            .bind(walk.after.unwrap_or(Uuid::nil()))
            .bind(i64::try_from(want).unwrap_or(i64::MAX))
            .bind(SETTLE_SECS)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let targets: Vec<(NodeKind, Uuid)> = rows
            .iter()
            .map(|r| parse_kind(&r.node.kind).map(|k| (k, r.node.id)))
            .collect::<Result<_, _>>()?;
        let seen = self.see(ctx, &targets).await?;
        let full = rows.len() == want;
        let mut after = walk.after;
        for (row, seen) in rows.into_iter().zip(seen) {
            let id = row.node.id;
            match seen {
                Seen::Visible(can_edit) => out.entries.push(changed(row.node, can_edit)?),
                Seen::Hidden => {
                    out.hidden = true;
                    if row.recent {
                        pos.walk = Some(Walk { after, ..walk });
                        return Ok(Step::Stop);
                    }
                }
            }
            after = Some(id);
        }
        pos.walk = full.then_some(Walk { after, ..walk });
        Ok(Step::More)
    }

    /// 位置より後の変化を、番号の順に残り枠まで積む。
    async fn change_step(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        folder_can_edit: bool,
        pos: &mut ChangePosition,
        out: &mut Collect,
    ) -> Result<Step, StorageError> {
        let want = out.room();
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        // 変更が無いときは、索引を 2 か所のぞくだけで終わる。EXISTS にすると、当たる行が多いと見込んだプランナが表を
        // 頭から読む（当たる行が無いので、ほかのフォルダの分まで全部読む）。索引の順の先頭の 1 件を引く形で書く。
        let (pending, newer): (bool, bool) = sqlx::query_as(
            "SELECT (SELECT changed_at FROM folder_change \
                     WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND seq IS NULL \
                     ORDER BY changed_at LIMIT 1) IS NOT NULL, \
                    (SELECT seq FROM folder_change \
                     WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND seq > $4 \
                     ORDER BY seq LIMIT 1) IS NOT NULL",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .bind(pos.seq)
        .fetch_one(&mut *tx)
        .await?;
        if !pending && !newer {
            tx.commit().await?;
            return Ok(Step::Done);
        }
        let unnumbered = pending && number_pending(&mut tx, ctx, folder_id, NUMBER_BATCH).await?;
        let mut rows: Vec<ChangeRow> = sqlx::query_as(
            "SELECT seq, node_id, subject, kind, \
                    changed_at > clock_timestamp() - make_interval(secs => $6) AS recent \
             FROM folder_change \
             WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND seq > $4 \
             ORDER BY seq LIMIT $5",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .bind(pos.seq)
        .bind(i64::try_from(want).unwrap_or(i64::MAX))
        .bind(SETTLE_SECS)
        .fetch_all(&mut *tx)
        .await?;
        // 番号を振るロックと接続を、OpenFGA への問い合わせの間は持たない。
        tx.commit().await?;
        let full = rows.len() == want;
        // 本人に関わる権限の変化があれば、そこまでを処理して、その下の出し直しに移る（後ろの行の判定を無駄にしない）。
        let walk = if let Some(i) = self
            .first_access_row(ctx, folder_can_edit, &rows, &mut out.concerns)
            .await?
        {
            rows.truncate(i + 1);
            rows.pop()
        } else {
            None
        };
        let ids: Vec<Uuid> = rows
            .iter()
            .filter(|r| r.subject.is_empty())
            .map(|r| r.node_id)
            .collect();
        // 今も範囲の中にあるものの状態（変化の行を読んだ後に引くので、行より新しいことはあっても古いことは無い）。
        let sql = format!(
            "SELECT {NODE_COLS} FROM node \
             WHERE id = ANY($1) AND org = $2 AND tenant_id = $3 AND NOT system \
               AND EXISTS (SELECT 1 FROM node_closure c \
                           WHERE c.tenant_id = $3 AND c.org = $2 AND c.ancestor = $4 \
                             AND c.descendant = node.id)"
        );
        // querylint: allow(injection/format-sql) 埋め込むのは列の一覧の定数 NODE_COLS だけ（値はすべてバインド）
        let query = sqlx::query_as(&sql)
            .bind(&ids)
            .bind(ctx.org())
            .bind(ctx.tenant_id())
            .bind(folder_id);
        let nodes: Vec<NodeRow> = if ids.is_empty() {
            Vec::new()
        } else {
            let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
            let nodes = query.fetch_all(&mut *tx).await?;
            tx.commit().await?;
            nodes
        };

        let targets: Vec<(NodeKind, Uuid)> = nodes
            .iter()
            .filter(|n| n.deleted_at.is_none())
            .map(|n| parse_kind(&n.kind).map(|k| (k, n.id)))
            .collect::<Result<_, _>>()?;
        let seen = self.see(ctx, &targets).await?;
        let mut seen: HashMap<Uuid, Seen> = targets.iter().map(|(_, id)| *id).zip(seen).collect();
        let mut nodes: HashMap<Uuid, NodeRow> = nodes.into_iter().map(|n| (n.id, n)).collect();

        for row in rows {
            if !row.subject.is_empty() {
                pos.seq = row.seq;
                continue;
            }
            let kind = parse_kind(&row.kind)?;
            let plain = |change| FolderChange {
                change,
                id: row.node_id,
                kind,
                current: None,
            };
            let entry = match (nodes.remove(&row.node_id), seen.remove(&row.node_id)) {
                (None, _) => plain(FolderChangeKind::Removed),
                (Some(n), _) if n.deleted_at.is_some() => plain(FolderChangeKind::Trashed),
                (Some(n), Some(Seen::Visible(can_edit))) => changed(n, can_edit)?,
                (Some(_), _) => {
                    out.hidden = true;
                    if row.recent {
                        return Ok(Step::Stop);
                    }
                    plain(FolderChangeKind::Removed)
                }
            };
            out.entries.push(entry);
            pos.seq = row.seq;
        }
        if let Some(row) = walk {
            pos.seq = row.seq;
            pos.walk = Some(Walk {
                root: row.node_id,
                after: None,
                listing: false,
            });
            return Ok(Step::More);
        }
        Ok(if full || unnumbered {
            Step::More
        } else {
            Step::Done
        })
    }

    /// 1 件ごとの二段目の認可。編集できるものは見えるものでもあるので、editor を先に問い、残りだけ viewer を問う。
    async fn see(
        &self,
        ctx: &AuthContext,
        targets: &[(NodeKind, Uuid)],
    ) -> Result<Vec<Seen>, StorageError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let edits = batch_decisions(self.authz.as_ref(), ctx, Relation::Editor, targets).await?;
        let rest: Vec<(NodeKind, Uuid)> = targets
            .iter()
            .zip(&edits)
            .filter(|(_, edit)| !**edit)
            .map(|(t, _)| *t)
            .collect();
        let readable: HashSet<Uuid> = if rest.is_empty() {
            HashSet::new()
        } else {
            let views = batch_decisions(self.authz.as_ref(), ctx, Relation::Viewer, &rest).await?;
            rest.iter()
                .zip(views)
                .filter(|(_, v)| *v)
                .map(|((_, id), _)| *id)
                .collect()
        };
        Ok(targets
            .iter()
            .zip(edits)
            .map(|((_, id), edit)| {
                if edit || readable.contains(id) {
                    Seen::Visible(edit)
                } else {
                    Seen::Hidden
                }
            })
            .collect())
    }

    /// 本人が中を編集できるかに関わる、最初の権限の行（ほかの人の共有が変わったことは明かさない）。
    ///
    /// 範囲のフォルダを編集できる人は、中の共有に依らず全部編集できるので、移動の付け替えの印だけを見る。ロールの
    /// 所属は、相手ごとに 1 回だけまとめて問う。
    async fn first_access_row(
        &self,
        ctx: &AuthContext,
        folder_can_edit: bool,
        rows: &[ChangeRow],
        known: &mut HashMap<String, bool>,
    ) -> Result<Option<usize>, StorageError> {
        if !folder_can_edit {
            let mut ask: Vec<(String, CheckTuple)> = Vec::new();
            for r in rows.iter().filter(|r| r.subject.starts_with("role:")) {
                if known.contains_key(&r.subject) || ask.iter().any(|(s, _)| *s == r.subject) {
                    continue;
                }
                if let Some(role) = r
                    .subject
                    .strip_prefix("role:")
                    .and_then(|s| s.strip_suffix("#member"))
                {
                    let tuple = CheckTuple {
                        subject: ctx.subject(),
                        relation: Relation::Member,
                        object: ctx.ns().role(role),
                    };
                    ask.push((r.subject.clone(), tuple));
                }
            }
            if !ask.is_empty() {
                let (subjects, tuples): (Vec<_>, Vec<_>) = ask.into_iter().unzip();
                let held = self
                    .authz
                    .batch_check(&tuples, Consistency::HigherConsistency)
                    .await?;
                if held.len() != subjects.len() {
                    return Err(StorageError::Integrity(
                        "batch_check の応答数が問い数と一致しません".into(),
                    ));
                }
                known.extend(subjects.into_iter().zip(held));
            }
        }
        let me = ctx.principal().id.as_str();
        Ok(rows.iter().position(|r| match r.subject.as_str() {
            "" => false,
            MOVED_SUBJECT => true,
            _ if folder_can_edit => false,
            ORG_SUBJECT => true,
            s => s
                .strip_prefix("user:")
                .map_or_else(|| known.get(s).copied().unwrap_or(false), |id| id == me),
        }))
    }
}

/// 読み始める位置を決める。
fn start_position(
    from: ChangesFrom<'_>,
    scope: &ScopeRow,
    folder_id: Uuid,
    access: &str,
) -> Result<ChangePosition, StorageError> {
    let whole = |listing| Walk {
        root: folder_id,
        after: None,
        listing,
    };
    let raw = match from {
        ChangesFrom::Start => {
            return Ok(ChangePosition {
                at: scope.now.timestamp_micros(),
                seq: scope.last_seq,
                lineage: scope.lineage.clone(),
                access: access.to_owned(),
                walk: Some(whole(true)),
            })
        }
        ChangesFrom::Unreadable => return Err(StorageError::ResyncRequired),
        ChangesFrom::Position(raw) => raw,
    };
    let mut pos: ChangePosition =
        serde_json::from_str(raw).map_err(|_| StorageError::ResyncRequired)?;
    let oldest = scope.now - chrono::Duration::days(FOLDER_CHANGE_RETENTION_DAYS);
    // 系譜が違う・今より先の番号は、DB を戻す前の位置。間の変更が分からないので、取り直してもらう。
    if pos.at < oldest.timestamp_micros()
        || pos.seq > scope.last_seq
        || pos.lineage != scope.lineage
    {
        return Err(StorageError::ResyncRequired);
    }
    if pos.access != access {
        // 中を編集できるかが変わったかもしれないので、中を出し直す（全件一覧の途中なら、一覧を先頭から取り直す）。
        let listing = pos.walk.as_ref().is_some_and(|w| w.listing);
        pos.walk = Some(whole(listing));
        access.clone_into(&mut pos.access);
    }
    Ok(pos)
}

fn parse_kind(kind: &str) -> Result<NodeKind, StorageError> {
    NodeKind::parse(kind)
        .ok_or_else(|| StorageError::Integrity(format!("未知のノード種別: {kind}")))
}

fn changed(row: NodeRow, can_edit: bool) -> Result<FolderChange, StorageError> {
    let node = row_to_node(row)?;
    Ok(FolderChange {
        change: FolderChangeKind::Changed,
        id: node.id,
        kind: node.kind,
        current: Some((node, can_edit)),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn scope() -> ScopeRow {
        ScopeRow {
            name: "f".into(),
            now: Utc::now(),
            last_seq: 100,
            lineage: "db-1".into(),
        }
    }

    fn at(scope: &ScopeRow, days: i64, seq: i64) -> String {
        serde_json::to_string(&ChangePosition {
            at: (scope.now - chrono::Duration::days(days)).timestamp_micros(),
            seq,
            lineage: scope.lineage.clone(),
            access: "editor".into(),
            walk: None,
        })
        .unwrap()
    }

    #[test]
    fn unusable_positions_ask_for_a_fresh_listing() {
        let s = scope();
        let id = Uuid::new_v4();
        let bad = [at(&s, 31, 5), at(&s, 0, 101), "x".into(), "{}".into()];
        for bad in &bad {
            assert!(matches!(
                start_position(ChangesFrom::Position(bad), &s, id, "editor"),
                Err(StorageError::ResyncRequired)
            ));
        }
        assert!(matches!(
            start_position(ChangesFrom::Unreadable, &s, id, "editor"),
            Err(StorageError::ResyncRequired)
        ));
        // 復旧した DB で番号が追いついていても、前の系譜の位置は使わない。
        let restored = ScopeRow {
            lineage: "db-2".into(),
            ..scope()
        };
        let before = at(&s, 0, 100);
        assert!(matches!(
            start_position(ChangesFrom::Position(&before), &restored, id, "editor"),
            Err(StorageError::ResyncRequired)
        ));
        let raw = at(&s, 29, 100);
        let ok = start_position(ChangesFrom::Position(&raw), &s, id, "editor").unwrap();
        assert_eq!((ok.seq, ok.walk), (100, None));
    }

    #[test]
    fn a_changed_access_mark_walks_the_whole_folder_again() {
        let s = scope();
        let id = Uuid::new_v4();
        let raw = at(&s, 1, 7);
        let pos = start_position(ChangesFrom::Position(&raw), &s, id, "other").unwrap();
        assert_eq!(pos.seq, 7, "変化の位置は進めない");
        assert_eq!(pos.access, "other");
        assert_eq!(
            pos.walk,
            Some(Walk {
                root: id,
                after: None,
                listing: false
            })
        );
    }
}
