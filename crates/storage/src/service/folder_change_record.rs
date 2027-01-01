//! フォルダの中の変更の記録（`folder_change`・`folder_change_scope`・migration 0182）を書く・番号を振る・引く。
//!
//! 変更の行は主にトリガーが書く。ここが書くのは、`node` の行に表れない変化（編集権限・親のタプルを待つ印）だけ。読み方と
//! 全体の考え方は [`super::folder_changes`]。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::db_tenant::{begin_tenant_tx, TenantTx};

/// 登録を見ずに書いているトランザクションが終わるのを、1 回の呼び出しで待つ間隔と回数。
const READY_WAIT: Duration = Duration::from_millis(50);
const READY_TRIES: usize = 20;
/// 一覧を始められずに空で返した回数を数える。続いて増えるなら、ドライブの表に書いたまま終わらないトランザクションがある。
///
/// カウンタは呼ぶたびに今の global provider から引く（固定すると、provider の設定より前に呼ばれたとき no-op のまま残る）。
fn count_start_wait() {
    opentelemetry::global::meter("shiki.storage")
        .u64_counter("storage.folder_changes.start_waits")
        .with_description("フォルダの差分の一覧を、書き込みの終わりを待って始められなかった回数")
        .build()
        .add(1, &[]);
}

/// 1 回の呼び出しで番号を振る行数の上限（残りは次の呼び出しに回す）。
const NUMBER_BATCH: i64 = 2_000;
/// 全件一覧の前に、溜まった変更に番号を振る 1 回の行数と、回数の上限。
const BACKLOG_BATCH: i64 = 10_000;
const BACKLOG_ROUNDS: usize = 20;
/// 権限のタプルがまだ付いていないものを待つ秒数（移動の DB の確定から新親のタプルが付くまで）。過ぎたら、見えないものと
/// して扱う（付け損ねた移動はやり直しで版が進み、また届く）。
pub(super) const SETTLE_SECS: f64 = 180.0;

#[derive(sqlx::FromRow)]
pub(super) struct ChangeRow {
    pub(super) seq: i64,
    pub(super) node_id: Uuid,
    pub(super) subject: String,
    pub(super) kind: String,
    pub(super) recent: bool,
}

impl ChangeRow {
    /// そのノードの状態を返す行か（相手つきの権限の行ではない）。
    pub(super) fn is_state(&self) -> bool {
        self.subject.is_empty() || self.subject == MOVED_SUBJECT
    }

    /// 新しい親のタプルが付くのを待つ行か。
    pub(super) fn awaits_parent(&self) -> bool {
        self.subject == BARRIER_SUBJECT || self.subject == MOVED_SUBJECT
    }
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
    touch(conn, tenant_id, org, node_id, subject, 0.0).await
}

async fn touch(
    conn: &mut PgConnection,
    tenant_id: &str,
    org: &str,
    node_id: Uuid,
    subject: &str,
    lead_secs: f64,
) -> Result<(), StorageError> {
    sqlx::query(
        "INSERT INTO folder_change (tenant_id, org, folder_id, node_id, subject, kind, changed_at) \
         SELECT c.tenant_id, c.org, c.ancestor, c.descendant, $4, n.kind, \
                clock_timestamp() - make_interval(secs => $5) \
         FROM node_closure c JOIN node n ON n.id = c.descendant AND n.tenant_id = $1 AND n.org = $2 \
         JOIN folder_change_scope w \
           ON w.tenant_id = $1 AND w.org = $2 AND w.folder_id = c.ancestor \
         WHERE c.tenant_id = $1 AND c.org = $2 AND c.descendant = $3 AND c.depth > 0 AND NOT n.system \
         ON CONFLICT (tenant_id, org, folder_id, node_id, subject) \
         DO UPDATE SET seq = NULL, changed_at = excluded.changed_at",
    )
    .bind(tenant_id)
    .bind(org)
    .bind(node_id)
    .bind(subject)
    .bind(lead_secs)
    .execute(conn)
    .await?;
    Ok(())
}

/// 組織の全員（共有リンクの広い付与）を表す相手。
pub(super) const ORG_SUBJECT: &str = "org";

/// 親のタプルが付くのを待つ印。移動と同じトランザクションで残し、読む側は、付いたのを確かめるまで先へ進まない。
///
/// 移動は中のノードの変化の行も残すので、これがその行より前に並べば（[`touch_barrier`]）、付いた後の権限で 1 回だけ届く。
const BARRIER_SUBJECT: &str = "!";

/// 親のタプルが付くのを待ってから、その下を出し直す印。中のノードの変化の行が残らないとき（同じ親への移動のやり直しで
/// タプルを直した・確定できなかった移動を戻した・記録を始める直前の移動）に使う。
pub(super) const MOVED_SUBJECT: &str = "*";

/// [`BARRIER_SUBJECT`] の時刻をさかのぼらせる秒数。番号の無い行は 1 分より古いときだけ時刻が進む（migration 0182）ので、
/// それより前に置けば、同じ移動で変わったどの行よりも先に番号が振られる。
const BARRIER_LEAD_SECS: f64 = 65.0;

/// 移動したノードに [`BARRIER_SUBJECT`] を残す（移動と同じトランザクションで、祖先を付け替えた後に呼ぶ）。
pub(super) async fn touch_barrier(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<(), StorageError> {
    touch(
        conn,
        ctx.tenant_id(),
        ctx.org(),
        node_id,
        BARRIER_SUBJECT,
        BARRIER_LEAD_SECS,
    )
    .await
}

/// StorageService を通さずにフォルダの editor を付け外しする所（会話の作業フォルダ）が、付け外しの後に呼ぶ。
///
/// 相手がフォルダの変化を取っていれば、中を編集できるかの変化が次の呼び出しで届く。認可には関わらない印なので、残せ
/// なくても付け外しは失敗にしない（1 回だけやり直し、だめならログに残す）。
///
/// 付け外しとは別のトランザクションなので、残す前にプロセスが落ちると取りこぼす。そのときの「編集できるか」の表示は、
/// 次に中のものが変わるか、本人の権限が別に変わるまで古いまま（書き込みの認可は別にあり、影響しない）。
pub async fn note_editor_change(
    pool: &PgPool,
    ctx: &AuthContext,
    folder_id: Uuid,
    target: &ShareTarget,
) {
    let subject = target.local_subject();
    let note = || async {
        let mut tx = begin_tenant_tx(pool, ctx.tenant()).await?;
        touch_access(&mut tx, ctx.tenant_id(), ctx.org(), folder_id, &subject).await?;
        tx.commit().await?;
        Ok::<(), StorageError>(())
    };
    let mut noted = note().await;
    if noted.is_err() {
        noted = note().await;
    }
    if let Err(e) = noted {
        tracing::warn!(
            error.kind = crate::span_err::storage_kind(&e),
            node_id = %folder_id,
            "編集権限の変化を、フォルダの変更の記録に残せませんでした"
        );
    }
}

/// 移動の確定に失敗して旧親のタプルを戻したことを残す（外している間に「見えない」と読んだ人に、もう一度届ける）。
///
/// 移動そのものは、同じトランザクションで [`MOVED_SUBJECT`] を残す。ここは確定できなかったときだけなので、残せなければ
/// ログに出して終える。
pub(super) async fn note_move_undone(pool: &PgPool, ctx: &AuthContext, node_id: Uuid) {
    let noted = async {
        let mut tx = begin_tenant_tx(pool, ctx.tenant()).await?;
        touch_access(&mut tx, ctx.tenant_id(), ctx.org(), node_id, MOVED_SUBJECT).await?;
        tx.commit().await?;
        Ok::<(), StorageError>(())
    };
    if let Err(e) = noted.await {
        tracing::warn!(
            error.kind = crate::span_err::storage_kind(&e),
            node_id = %node_id,
            "確定できなかった移動を、フォルダの変更の記録に残せませんでした"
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
    /// 差分を読むフォルダとして登録し、記録が揃ったら登録の id を返す。まだなら `None`。
    ///
    /// 登録のコミットより前の状態を見て書いているトランザクションは、このフォルダの分の記録を省いている。書き込みは、登録を
    /// 見るより先に表のロック（`RowExclusiveLock`）を取り、終わるまで持つ。登録のコミットの後にそのロックを持っている
    /// ものがすべて終われば、省かれた書き込みは一覧に入り、その後の書き込みはすべて記録される（書く側は止めない）。
    /// 待つのはこの DB のドライブの表に書いているものだけで、ほかの表・ほかの DB の長いトランザクションは待たない。
    pub(super) async fn open_scope(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        ready: Option<Uuid>,
    ) -> Result<Option<Uuid>, StorageError> {
        if ready.is_some() {
            return Ok(ready);
        }
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        sqlx::query(
            "INSERT INTO folder_change_scope (tenant_id, org, folder_id) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        // 登録のコミットの後に見る。ここに出ない書き込みは、この後でロックを取ってから登録を見るので、記録を省かない。
        let writers: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT l.virtualtransaction FROM pg_locks l \
             WHERE l.locktype = 'relation' AND l.mode = 'RowExclusiveLock' \
               AND l.database = (SELECT d.oid FROM pg_database d WHERE d.datname = current_database()) \
               AND l.relation IN ('node'::regclass, 'node_closure'::regclass, 'folder_change'::regclass)",
        )
        .fetch_all(&self.db)
        .await?;
        for turn in 0..READY_TRIES {
            if turn > 0 {
                tokio::time::sleep(READY_WAIT).await;
            }
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'virtualxid' AND virtualxid = ANY($1)",
            )
            .bind(&writers)
            .fetch_one(&self.db)
            .await?;
            if waiting == 0 {
                return self.mark_ready(ctx, folder_id).await;
            }
            if turn + 1 == READY_TRIES {
                count_start_wait();
                tracing::warn!(
                    node_id = %folder_id,
                    tenant_id = ctx.tenant_id(),
                    writers = waiting,
                    waited_ms = READY_WAIT.as_millis() * (READY_TRIES as u128 - 1),
                    "フォルダの差分の一覧を始められません。ドライブへの書き込みのトランザクションが終わるのを待っています"
                );
            }
        }
        Ok(None)
    }

    /// 登録を使える状態にして id を返す。
    async fn mark_ready(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
    ) -> Result<Option<Uuid>, StorageError> {
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let opened = sqlx::query(
            "UPDATE folder_change_scope SET ready = true, used_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND NOT ready",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if opened > 0 {
            // 登録の直前に確定した移動は、記録が無いまま、親のタプルがまだ付いていないことがある。最近変わったものを
            // 移動の印で残し、一覧の後で出し直す。
            sqlx::query(
                "INSERT INTO folder_change (tenant_id, org, folder_id, node_id, subject, kind) \
                 SELECT $1, $2, $3, n.id, $4, n.kind \
                 FROM node_closure c JOIN node n ON n.id = c.descendant AND n.tenant_id = $1 AND n.org = $2 \
                 WHERE c.tenant_id = $1 AND c.org = $2 AND c.ancestor = $3 AND c.depth > 0 \
                   AND NOT n.system AND n.deleted_at IS NULL AND n.updated_at > n.created_at \
                   AND n.updated_at > clock_timestamp() - make_interval(secs => $5) \
                 ON CONFLICT (tenant_id, org, folder_id, node_id, subject) \
                 DO UPDATE SET seq = NULL, changed_at = excluded.changed_at",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(folder_id)
            .bind(MOVED_SUBJECT)
            .bind(SETTLE_SECS)
            .execute(&mut *tx)
            .await?;
        }
        let id = sqlx::query_scalar(
            "SELECT id FROM folder_change_scope \
             WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND ready",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// 登録を最後に使った日時を進める（1 日に 1 回）。登録が掃除で消えていたら `false`。
    pub(super) async fn keep_scope(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
    ) -> Result<bool, StorageError> {
        let mut tx = begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let kept = sqlx::query(
            "UPDATE folder_change_scope SET used_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND ready",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(kept > 0)
    }

    /// 全件一覧の前に、溜まっている変更に番号を振り、一覧の開始位置を返す。
    ///
    /// 一覧はこの後で読むので、ここで番号を振った変更はすべて一覧に入っている。振らないまま始めると、一覧の後の続きで
    /// 同じものがもう一度届く（振り残しは、二度届くだけで取りこぼしにはならない）。
    pub(super) async fn settle_backlog(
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
        // 最近の移動は、一覧を読むときに親のタプルがまだ付いていないかもしれないので、その印の手前から始める。
        // querylint: allow(schema/unknown-table) folder_change_seq は表ではなく順序（0182 が作る）
        let last = sqlx::query_scalar(
            "SELECT least( \
                (SELECT CASE WHEN s.is_called THEN s.last_value ELSE 0 END FROM folder_change_seq s), \
                (SELECT min(f.seq) - 1 FROM folder_change f \
                 WHERE f.tenant_id = $1 AND f.org = $2 AND f.folder_id = $3 AND f.subject IN ($4, $5) \
                   AND f.seq IS NOT NULL \
                   AND f.changed_at > clock_timestamp() - make_interval(secs => $6)))",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .bind(MOVED_SUBJECT)
        .bind(BARRIER_SUBJECT)
        .bind(SETTLE_SECS)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(last)
    }

    /// 位置より後の行を、番号の順に `limit` 件まで引く。無ければ `None`。2 つ目は、番号の無い行がまだ残っているか。
    pub(super) async fn changes_after(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        after: i64,
        limit: usize,
    ) -> Result<Option<(Vec<ChangeRow>, bool)>, StorageError> {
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
        .bind(after)
        .fetch_one(&mut *tx)
        .await?;
        if !pending && !newer {
            tx.commit().await?;
            return Ok(None);
        }
        let unnumbered = pending && number_pending(&mut tx, ctx, folder_id, NUMBER_BATCH).await?;
        let rows: Vec<ChangeRow> = sqlx::query_as(
            "SELECT seq, node_id, subject, kind, \
                    changed_at > clock_timestamp() - make_interval(secs => $6) AS recent \
             FROM folder_change \
             WHERE tenant_id = $1 AND org = $2 AND folder_id = $3 AND seq > $4 \
             ORDER BY seq LIMIT $5",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(folder_id)
        .bind(after)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(SETTLE_SECS)
        .fetch_all(&mut *tx)
        .await?;
        // 番号を振るロックと接続は、ここで手放す（この後の OpenFGA への問い合わせの間は持たない）。
        tx.commit().await?;
        Ok(Some((rows, unnumbered)))
    }
}
