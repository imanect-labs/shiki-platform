//! 実行履歴の保持期間 GC（engine.md §12.2・#444）。
//!
//! 起算は **run が terminal になった時刻**。実行中の run は保持期間を跨いでも対象外にする。
//! 保持日数は 1 日まで縮められる（`run_timeout_sec` の上限 30 日より短くできる）ので、
//! 「既定 90 日なら衝突しない」に頼らず条件として明示的に効かせる。journal も所有 run 行の
//! 不在を条件にするため、衝突しても実行中 run の副作用記録は先に消えない（PIT-31）。
//!
//! 消す対象と経路:
//!
//! | 対象 | 経路 |
//! |---|---|
//! | `workflow_run` | 本モジュールが直接 DELETE |
//! | `step_execution` / `run_event` / `wait_subscription` | FK の `ON DELETE CASCADE` |
//! | `effect_journal` | run に FK で紐づかないので TTL で別途 DELETE（§7.3） |
//! | `llm_decision_cache` | ai.decide の決定キャッシュ。期限切れ・保持期間より前に書いた行・ワークフローが無い行を DELETE |
//! | `webhook_delivery` | Webhook の受信の冪等記録。テナントの保持日数によらず 7 日で DELETE（engine.md §5.7.8） |
//!
//! 決定キャッシュ（llm-gateway が読み書きする・ir.md §7.11）は判定の答え（確率込み）を持つので、run の step の
//! 出力と同じく保持期間を超えて残さない（D-52 の H5）。ワークフローの論理削除ではトリガが同じ TX で消す
//! （migration 0132）ので、ここで拾うのは期限切れ・保持期間切れと、削除と同時に走っていた run が後から書いた行・
//! テナントの消去で artifact ごと消えた行。
//!
//! **削除は必ずバッチで行う。** 数百万行を 1 トランザクションで消すと、長時間のロックと巨大な
//! WAL を生んで本番を止める。1 バッチごとにコミットし、消えなくなるまで繰り返す。
//!
//! # spill blob（未実装・実装時の必須作業）
//!
//! engine.md §12.1 は 256KB 超の step 出力を ObjectStore（`workflow-io/{tenant}/{run_id}/{step_path}`）
//! へ逃がすと定めるが、**spill は現時点で未実装**（`grep -r spill crates/` が空）。したがって
//! 本 GC は blob を消さない。
//!
//! spill を実装する際は **本 GC への blob 削除の追加を同時に行うこと**。DB だけ消して blob が
//! 残ると、参照する行が無い＝発見手段の無い孤児が永久に溜まり続ける（後から突合して消すのは
//! 極めて高くつく）。engine.md §12.1 にも同じ注意を書いてある。

use std::time::Duration;

use authz::TenantId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use storage::db_tenant::begin_tenant_tx;
use tracing::Instrument;

use super::{audit, map_db, RunStore, RunStoreError};

/// 1 バッチで消す run の数。行ロックと WAL を短く保つための粒度。
///
/// 1 run に連なる `step_execution` / `run_event` は CASCADE で道連れになるので、実削除行数は
/// これより桁で大きくなり得る（IR は最大 200 ノード・map は最大 1000 要素まで展開する）。
/// 「親 200 件」でも極端な run が混ざれば 1 TX が重くなるため、小さめに取る。
const RUN_BATCH: i64 = 50;
/// 1 バッチで消す effect_journal の行数。run より 1 桁以上多く増えるので大きく取る
/// （こちらは CASCADE を持たない単純削除なので 1 行あたりのコストが軽い）。
const JOURNAL_BATCH: i64 = 2_000;
/// 1 系列あたりのバッチ数上限（暴走時の歯止め）。使い切った場合は消し残しがある状態で
/// 正常終了し、次回の日次ジョブが続きを消す。
const MAX_BATCHES: usize = 1_000;

/// GC の結果（ジョブのログ・テストの検証点）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    /// 削除した run の数（step/event/wait は CASCADE で道連れ）。
    pub runs_deleted: u64,
    /// 削除した effect_journal の行数。
    pub journal_deleted: u64,
    /// 削除した決定キャッシュ（llm_decision_cache）の行数。
    #[serde(default)]
    pub decision_cache_deleted: u64,
    /// 削除した Webhook の受信の記録（webhook_delivery）の行数。
    #[serde(default)]
    pub webhook_deliveries_deleted: u64,
    /// バッチ上限に当たって消し残した場合 true（次回の日次ジョブが続きを消す）。
    pub truncated: bool,
    /// 失敗して飛ばしたテナント数。1 件でもあればジョブ全体を Err にして jobq に再試行させる。
    pub failed_tenants: u64,
}

fn parse_tenant(tenant_id: &str) -> Result<TenantId, RunStoreError> {
    TenantId::parse(tenant_id).map_err(|e| RunStoreError::Internal(format!("tenant_id: {e}")))
}

/// 1 回の削除で消した件数（種類ごと）。
#[derive(Debug, Clone, Copy, Default)]
struct Purged {
    runs: u64,
    journal: u64,
    decision_cache: u64,
    webhook_deliveries: u64,
}

/// 掃除するテナントと、その掃除の条件（監査に残す）。
#[derive(Debug, Clone, Copy)]
struct PurgeScope<'a> {
    tenant: &'a TenantId,
    org: &'a str,
    retention_days: i32,
}

/// 消したが、まだ監査に残していない件数（`workflow_gc_unaudited` の 1 行・消したときの組織と保持日数ごと）。
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub(super) struct UnauditedPurge {
    #[serde(skip)]
    pub org: String,
    pub retention_days: i32,
    pub runs: i64,
    pub journal: i64,
    pub decision_cache: i64,
    pub webhook_deliveries: i64,
}

/// 消した件数を、削除と同じ Tx で控える（監査を書く前に落ちても、次の掃除が残せるように）。
async fn note_purged(
    conn: &mut PgConnection,
    scope: PurgeScope<'_>,
    purged: Purged,
) -> Result<(), RunStoreError> {
    let counts = [
        purged.runs,
        purged.journal,
        purged.decision_cache,
        purged.webhook_deliveries,
    ]
    .map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    if counts == [0; 4] {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO workflow_gc_unaudited AS u \
             (tenant_id, org, retention_days, runs, journal, decision_cache, webhook_deliveries) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (tenant_id, org, retention_days) DO UPDATE SET \
             runs = u.runs + EXCLUDED.runs, \
             journal = u.journal + EXCLUDED.journal, \
             decision_cache = u.decision_cache + EXCLUDED.decision_cache, \
             webhook_deliveries = u.webhook_deliveries + EXCLUDED.webhook_deliveries",
    )
    .bind(scope.tenant.as_str())
    .bind(scope.org)
    .bind(scope.retention_days)
    .bind(counts[0])
    .bind(counts[1])
    .bind(counts[2])
    .bind(counts[3])
    .execute(conn)
    .await
    .map_err(map_db)?;
    Ok(())
}

/// 保持期間を過ぎた terminal run を 1 バッチ消す。`$1`=tenant_id・`$2`=保持日数・`$3`=件数。
///
/// **テナントごとに呼ぶ。** 全テナントを 1 クエリで舐めると、保持期間が最も短いテナントに
/// 引きずられて長期保持テナントの履歴まで毎日走査することになる（`(tenant_id, finished_at)`
/// の index レンジがテナント境界で切れないため）。
///
/// **候補は `FOR UPDATE SKIP LOCKED` で固定する。** ロックしないと、候補を読んでから DELETE する
/// までの間に `resume_failed` が同じ run を `running` / `finished_at = NULL` へ戻せてしまい、
/// 外側の条件は tenant/run_id しか見ないため**再開済みの run とその step/event を消す**
/// （Codex P1・#445）。ロックを取れなかった行は次回に回す。
const PURGE_RUNS_SQL: &str = "\
    WITH victim AS ( \
        SELECT r.tenant_id, r.run_id \
          FROM workflow_run r \
         WHERE r.tenant_id = $1 \
           AND r.status IN ('succeeded', 'failed', 'cancelled') \
           AND r.finished_at IS NOT NULL \
           AND r.finished_at < now() - make_interval(days => $2) \
         ORDER BY r.finished_at \
         LIMIT $3 \
         FOR UPDATE SKIP LOCKED \
    ) \
    DELETE FROM workflow_run w \
     USING victim v \
     WHERE w.tenant_id = v.tenant_id AND w.run_id = v.run_id";

/// effect_journal の TTL 削除（run 保持期間と同じ・§7.3）。
/// `$1`=tenant_id・`$2`=保持日数・`$3`=件数・`$4`=走査再開位置（カーソル）。
///
/// **所有 run が残っている journal は消さない。** 保持期間は run の生存期間より短く設定できる以上
/// （`> 0` しか制約が無い）、`created_at` だけで消すと**実行中/待機中の run の副作用記録が先に消え**、
/// その step が再開したときに `EffectJournal::check` が `Proceed` を返して外部副作用を二重実行する
/// （PIT-31 違反・Codex P1・#445）。run 行の有無で判定すれば、run 側の削除条件（terminal かつ
/// 期限切れ）がそのまま journal の削除条件になる。
///
/// **所有 run の条件は `LIMIT` より前に置く。** 後段で絞ると、先頭 N 件がすべて生存 run のもの
/// だった場合に削除 0 件となり、呼び出し側が「消し切った」と判断して**その先にある削除可能な
/// journal へ二度と到達しない**（毎日同じ N 件で止まる・CodeRabbit 指摘）。前に置けば index 順に
/// 流しながら「消せるもの」だけを N 件集めて止まる。
///
/// **`$4` のカーソルで走査を再開する。** 削除条件が「期限切れ かつ 所有 run が不在」なので、
/// 生存 run に属する期限切れ journal は**消せないまま index の先頭に残り続ける**。カーソルが無いと
/// 毎バッチその先頭群を頭から舐め直すため、1 GC の総走査が O(消せない行数 × バッチ数) に膨らむ
/// （実測: 生存 run 25 万・journal 100 万行で **1 バッチ 10.5 秒 / 400 万バッファ**）。前バッチで
/// 到達した `created_at` から再開すれば 1 GC = 1 パス（O(行数)）になる。
///
/// 境界は `>=` にして同一 `created_at` の同着群を取りこぼさない。既に消した行はテーブルから
/// 消えているので、再走査で当たるのは「消せない同着行」だけ＝有界。初回は `$4 = NULL` で、
/// `coalesce` で `-infinity` に落とす（`$4 IS NULL OR ...` と書くと index レンジに落ちないため。
/// chrono の `MIN_UTC` は Postgres の timestamptz 範囲外なので番兵値としては使えない）。
///
/// 冪等キーは `wf:{tenant_id}:{run_id}:{step_path}`（script の `#cN` は step_path 側に付く）なので、
/// 3 番目のフィールドが run_id。tenant_id は `: | # @` と空白を禁止済み（API 層の validate）なので
/// `split_part` の位置がずれることはない。`CASE` は**キャスト安全のためのガード**で、形式外のキーを
/// `::uuid` に流さない（実際の絞り込みは外側の正規表現が行う）。
const PURGE_JOURNAL_SQL: &str = "\
    WITH victim AS ( \
        SELECT j.tenant_id, j.idempotency_key \
          FROM effect_journal j \
         WHERE j.tenant_id = $1 \
           AND j.created_at < now() - make_interval(days => $2) \
           AND j.created_at >= coalesce($4::timestamptz, '-infinity'::timestamptz) \
           AND j.idempotency_key ~ \
               '^wf:[^:]+:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}:' \
           AND NOT EXISTS ( \
               SELECT 1 FROM workflow_run r \
                WHERE r.tenant_id = j.tenant_id \
                  AND r.run_id = (CASE WHEN j.idempotency_key ~ \
                        '^wf:[^:]+:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}:' \
                      THEN split_part(j.idempotency_key, ':', 3) END)::uuid) \
         ORDER BY j.created_at \
         LIMIT $3 \
    ) \
    DELETE FROM effect_journal e \
     USING victim v \
     WHERE e.tenant_id = v.tenant_id AND e.idempotency_key = v.idempotency_key \
     RETURNING e.created_at";

/// 決定キャッシュの掃除（1 バッチ）。`$1`=tenant_id・`$2`=保持日数・`$3`=件数。
///
/// 期限切れ（`expires_at`）・保持期間より前に書いた行（`created_at`・ノードの期限が保持期間より長くても）・
/// ワークフローが無い行（論理削除済み・物理削除済み）を消す。候補は `ctid` で固定してから消す（0129 の書き込み時の
/// 掃除と同じ形）。キャッシュは消しても外れになるだけなので、ロックの順序は気にしない。
const PURGE_DECISION_CACHE_SQL: &str = "\
    DELETE FROM llm_decision_cache WHERE ctid = ANY(ARRAY( \
        SELECT c.ctid FROM llm_decision_cache c \
         WHERE c.tenant_id = $1 \
           AND (c.expires_at <= now() \
                OR c.created_at < now() - make_interval(days => $2) \
                OR NOT EXISTS ( \
                    SELECT 1 FROM artifact a \
                     WHERE a.tenant_id = c.tenant_id AND a.id = c.workflow_id \
                       AND a.deleted_at IS NULL)) \
         LIMIT $3))";

/// 1 バッチで消す決定キャッシュの行数（1 行が小さく CASCADE も無い）。
const DECISION_CACHE_BATCH: i64 = 2_000;

/// Webhook の受信の記録を持つ日数（冪等の窓・engine.md §5.7.8）。テナントの実行履歴の保持日数とは別に固定する
/// （署名の時刻の窓 300 秒より十分長く、送り手の送り直しの間隔を覆う）。
pub(crate) const WEBHOOK_DELIVERY_RETENTION_DAYS: i32 = 7;

/// Webhook の受信の記録の掃除（1 バッチ）。`$1`=tenant_id・`$2`=保持日数・`$3`=件数。再試行待ち（pending）の発火が
/// ある受信は消さない（再試行は受信の記録から受け口を照らし合わせるので、消すと受け付けた受信を `skipped` にしてしまう）。
/// 照らし合わせは trigger_firing の主キー（tenant_id, trigger_id, event_id）で引く。
const PURGE_WEBHOOK_DELIVERY_SQL: &str = "\
    DELETE FROM webhook_delivery WHERE (tenant_id, id) IN ( \
        SELECT d.tenant_id, d.id FROM webhook_delivery d \
         WHERE d.tenant_id = $1 \
           AND d.received_at < now() - make_interval(days => $2) \
           AND NOT EXISTS ( \
               SELECT 1 FROM trigger_firing f \
                WHERE f.tenant_id = d.tenant_id AND f.trigger_id = d.trigger_id \
                  AND f.event_id = -d.id AND f.outcome = 'pending') \
         ORDER BY d.received_at \
         LIMIT $3)";

/// 1 バッチで消す受信の記録の行数（1 行が小さく CASCADE も無い）。
const WEBHOOK_DELIVERY_BATCH: i64 = 2_000;

impl RunStore {
    /// **1 テナント分**の保持期間 GC を実行する（外部から呼べる唯一の入口）。
    ///
    /// テナント横断版（[`RunStore::purge_expired_history`]）は `pub(crate)` に閉じてあり、
    /// アンビエントに全テナントを消せる公開経路を作らない。破壊的操作を公開するなら、対象
    /// テナントが引数として必ず現れる形にする（AGENTS.md「tenant_id が落ちる経路を作らない」）。
    pub async fn purge_tenant_history(&self, tenant_id: &str) -> Result<GcReport, RunStoreError> {
        self.purge_expired_history(Some(tenant_id)).await
    }

    /// 保持期間を過ぎた実行履歴を消す（jobq ジョブの本体・engine.md §12.2）。
    ///
    /// **内部運用経路であり `AuthContext` を持たない全テナント横断処理。** 呼ぶのは
    /// [`HistoryGcWorker`] だけなので `pub(crate)` に閉じる（#445 のレビュー指摘の残り穴を、
    /// コメントではなく可視性で担保する）。テナント単位の入口が要るなら
    /// [`RunStore::purge_tenant_history`] を使う。
    ///
    /// テナントごとに、バッチごとにコミットしながら消す。途中で失敗しても消えた分はコミット済みで、
    /// 次回が続きから再開する（冪等）。
    pub(crate) async fn purge_expired_history(
        &self,
        tenant_scope: Option<&str>,
    ) -> Result<GcReport, RunStoreError> {
        // tenant-sql: allow(全テナントの保持日数を引く掃除の入口。消すのはテナントごと)
        let tenants: Vec<(String, String, i32)> = sqlx::query_as(
            "SELECT tenant_id, org, workflow_retention_days FROM tenant \
              WHERE status <> 'deleted' AND (($1::text IS NULL) OR tenant_id = $1)",
        )
        .bind(tenant_scope)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;

        // **1 テナントの失敗で他テナントを巻き添えにしない。** ここを `?` で抜けると、先頭テナントの
        // 行ロック待ちや statement_timeout ひとつで**その日の GC が以降 1 件も走らない**。GC は
        // `workflow.enabled` から独立した唯一の保持機構なので、blast radius をテナント内に閉じる。
        // 失敗件数は最後に Err へ畳んで jobq の再試行に載せる（黙って成功にしない）。
        let mut report = GcReport::default();
        let mut last_error = None;
        for (tenant_id, org, days) in tenants {
            // 途中で失敗しても、それまでのバッチはコミット済み。消えた分は控え（`note_purged`）から監査に残す。
            let mut one = GcReport::default();
            let purged = self
                .purge_one_tenant(&tenant_id, &org, days, &mut one)
                .await;
            let audited = self.audit_purge(&tenant_id, one.truncated).await;
            report.runs_deleted += one.runs_deleted;
            report.journal_deleted += one.journal_deleted;
            report.decision_cache_deleted += one.decision_cache_deleted;
            report.webhook_deliveries_deleted += one.webhook_deliveries_deleted;
            report.truncated |= one.truncated;
            if let Err(e) = purged.and(audited) {
                tracing::error!(tenant = %tenant_id, error = %e, "テナントの履歴 GC に失敗（他テナントは継続）");
                report.failed_tenants += 1;
                last_error = Some(e);
            }
        }
        // 監査の前に撤去されたテナントの控え（上の一覧に出ない）も残す。
        // org-sql: allow(テナントだけを引く。監査は控えの org ごとに書く)
        // tenant-sql: allow(控えの残るテナントを引く掃除の入口。監査を書いて消すのはテナントごと)
        let removed: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT u.tenant_id FROM workflow_gc_unaudited u \
              WHERE (($1::text IS NULL) OR u.tenant_id = $1) \
                AND NOT EXISTS (SELECT 1 FROM tenant t \
                                 WHERE t.tenant_id = u.tenant_id AND t.status <> 'deleted')",
        )
        .bind(tenant_scope)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        for tenant_id in removed {
            if let Err(e) = self.audit_purge(&tenant_id, false).await {
                tracing::error!(tenant = %tenant_id, error = %e, "撤去済みのテナントの履歴 GC の監査に失敗");
                report.failed_tenants += 1;
                last_error = Some(e);
            }
        }
        if let Some(e) = last_error {
            return Err(RunStoreError::Internal(format!(
                "{} テナントの GC に失敗（最後の理由: {e}）",
                report.failed_tenants
            )));
        }
        Ok(report)
    }

    /// 控えてある「消したが、まだ監査に残していない件数」を監査に残し、控えを消す（同じ Tx）。
    ///
    /// 監査は組織ごとに 1 行で、件数は消したときの保持日数ごとの内訳を持つ。前の掃除が監査を書く前に落ちていれば、
    /// その分もここで残る。控えが無ければ何もしない（テナントの行は押さえないので、ほかの掃除を待たない）。
    async fn audit_purge(&self, tenant_id: &str, truncated: bool) -> Result<(), RunStoreError> {
        let tenant = parse_tenant(tenant_id)?;
        let mut tx = begin_tenant_tx(&self.db, &tenant).await.map_err(map_db)?;
        // org-sql: allow(テナントの控えをまとめて引き取る。監査は行の org ごとに分けて書く)
        let mut noted: Vec<UnauditedPurge> = sqlx::query_as(
            "DELETE FROM workflow_gc_unaudited WHERE tenant_id = $1 \
             RETURNING org, retention_days, runs, journal, decision_cache, webhook_deliveries",
        )
        .bind(tenant_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        noted.sort_by(|a, b| (&a.org, a.retention_days).cmp(&(&b.org, b.retention_days)));
        for of_org in noted.chunk_by(|a, b| a.org == b.org) {
            audit::record_purge(&mut tx, tenant_id, of_org, truncated).await?;
        }
        tx.commit().await.map_err(map_db)
    }

    /// 1 テナント分を消し、コミットした件数を `report` に足す（`failed_tenants` は使わない）。
    async fn purge_one_tenant(
        &self,
        tenant_id: &str,
        org: &str,
        days: i32,
        report: &mut GcReport,
    ) -> Result<(), RunStoreError> {
        let tenant = parse_tenant(tenant_id)?;
        let scope = PurgeScope {
            tenant: &tenant,
            org,
            retention_days: days,
        };
        // run を先に消す。journal はその結果（run 行の消滅）を見て消せるようになる。
        report.truncated |= self
            .purge_in_batches(scope, PURGE_RUNS_SQL, days, RUN_BATCH, |n| {
                report.runs_deleted += n;
                Purged {
                    runs: n,
                    ..Purged::default()
                }
            })
            .await?;
        report.truncated |= self
            .purge_journal_in_batches(scope, &mut report.journal_deleted)
            .await?;
        report.truncated |= self
            .purge_in_batches(
                scope,
                PURGE_DECISION_CACHE_SQL,
                days,
                DECISION_CACHE_BATCH,
                |n| {
                    report.decision_cache_deleted += n;
                    Purged {
                        decision_cache: n,
                        ..Purged::default()
                    }
                },
            )
            .await?;
        report.truncated |= self
            .purge_in_batches(
                scope,
                PURGE_WEBHOOK_DELIVERY_SQL,
                WEBHOOK_DELIVERY_RETENTION_DAYS,
                WEBHOOK_DELIVERY_BATCH,
                |n| {
                    report.webhook_deliveries_deleted += n;
                    Purged {
                        webhook_deliveries: n,
                        ..Purged::default()
                    }
                },
            )
            .await?;
        Ok(())
    }

    /// 1 テナント分を「消えなくなるまで」バッチ削除する。消した数を `count` で種類に振り分け、消し残しの有無を返す。
    ///
    /// 削除行数が `limit` 未満になった時点で打ち切る。ちょうど消し切ったときに余分な空振りクエリを
    /// 出さず、`truncated` も誤検知しない。
    async fn purge_in_batches(
        &self,
        scope: PurgeScope<'_>,
        sql: &str,
        days: i32,
        limit: i64,
        mut count: impl FnMut(u64) -> Purged,
    ) -> Result<bool, RunStoreError> {
        for _ in 0..MAX_BATCHES {
            let mut tx = begin_tenant_tx(&self.db, scope.tenant)
                .await
                .map_err(map_db)?;
            let deleted = sqlx::query(sql)
                .bind(scope.tenant.as_str())
                .bind(days)
                .bind(limit)
                .execute(&mut *tx)
                .await
                .map_err(map_db)?
                .rows_affected();
            note_purged(&mut tx, scope, count(deleted)).await?;
            tx.commit().await.map_err(map_db)?;
            if deleted < u64::try_from(limit).unwrap_or(u64::MAX) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// journal を「消えなくなるまで」カーソル付きでバッチ削除する。消すたびに `total` へ足し、消し残しの有無を返す。
    ///
    /// run 側と違い**カーソルを持つ**。journal の削除条件は「期限切れ かつ 所有 run が不在」で、
    /// 生存 run に属する期限切れ行は消せないまま index の先頭に残るため、毎バッチ先頭から
    /// 舐め直すと 1 GC の総走査が O(消せない行数 × バッチ数) になる（`PURGE_JOURNAL_SQL` 参照）。
    async fn purge_journal_in_batches(
        &self,
        scope: PurgeScope<'_>,
        total: &mut u64,
    ) -> Result<bool, RunStoreError> {
        // 走査開始位置。初回は None（SQL 側で `-infinity` に落ちる）。
        let mut cursor: Option<chrono::DateTime<chrono::Utc>> = None;
        for _ in 0..MAX_BATCHES {
            let mut tx = begin_tenant_tx(&self.db, scope.tenant)
                .await
                .map_err(map_db)?;
            let deleted: Vec<(chrono::DateTime<chrono::Utc>,)> = sqlx::query_as(PURGE_JOURNAL_SQL)
                .bind(scope.tenant.as_str())
                .bind(scope.retention_days)
                .bind(JOURNAL_BATCH)
                .bind(cursor)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db)?;
            let purged = Purged {
                journal: deleted.len() as u64,
                ..Purged::default()
            };
            note_purged(&mut tx, scope, purged).await?;
            tx.commit().await.map_err(map_db)?;
            *total += deleted.len() as u64;
            if deleted.len() < usize::try_from(JOURNAL_BATCH).unwrap_or(usize::MAX) {
                return Ok(false);
            }
            // 次バッチはこのバッチで到達した位置から。`>=` なので同着群は取りこぼさない。
            cursor = deleted.iter().map(|r| r.0).max().or(cursor);
        }
        Ok(true)
    }
}

/// 保持期間 GC の専用キュー。ワークフローのレーンとは別に持つ（§1.1 のレーン分離と同じ理由で、
/// 重いバッチ削除を step 実行のワーカープールに混ぜない）。
pub const WORKFLOW_GC_QUEUE: &str = "workflow_gc";

/// `maintenance_schedule` のキー。
const GC_JOB_NAME: &str = "workflow_history_gc";

/// 投入間隔（§12.2 の「日次」）。
const GC_INTERVAL: Duration = Duration::from_hours(24);

/// GC ジョブの可視タイムアウト。削除が長引いても別ワーカーに二重配信されないよう長めに取る
/// （二重実行しても冪等ではあるが、同じ行を消し合って無駄なロック競合を起こす）。
const GC_VISIBILITY_TIMEOUT: Duration = Duration::from_mins(30);

impl RunStore {
    /// 前回投入から [`GC_INTERVAL`] 経っていれば GC ジョブを 1 件積む（[`HistoryGcWorker`] が呼ぶ）。
    ///
    /// 積んだら `true`。**判定と投入と台帳更新は同一 TX** で行い、`maintenance_schedule` の行を
    /// `FOR UPDATE` で押さえる。全レプリカが無条件に呼んでも二重投入しない（＝スケジューラの
    /// 単一リーダーである必要がない。だからワークフローランタイムの外で回せる・#448）。
    pub(crate) async fn enqueue_history_gc_if_due(&self) -> Result<bool, RunStoreError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        // 初回は行を作る。作成時刻を last_enqueued_at にするので、初回投入は次の tick 以降になる
        // （起動直後にいきなり重い削除が走らない）。
        sqlx::query(
            "INSERT INTO maintenance_schedule (job_name) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(GC_JOB_NAME)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let due: Option<bool> = sqlx::query_scalar(
            "SELECT last_enqueued_at < now() - ($2 || ' seconds')::interval \
               FROM maintenance_schedule WHERE job_name = $1 FOR UPDATE",
        )
        .bind(GC_JOB_NAME)
        .bind(i64::try_from(GC_INTERVAL.as_secs()).unwrap_or(i64::MAX))
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        if due != Some(true) {
            // **rollback してはいけない。** 上の INSERT ごと巻き戻るため台帳の行が永遠に作られず、
            // 毎 tick が「行を作る → 巻き戻す」を繰り返して GC が一度も期限到来しない
            // （結合テストで発見）。ここは投入していないだけで、行の作成は確定させる。
            tx.commit().await.map_err(map_db)?;
            return Ok(false);
        }
        // tenant_id は jobq の必須列だが、この GC は全テナント横断の 1 ジョブ。
        // 走査自体がテナントごとの保持期間を見るので、ここは運用ジョブであることを示す固定値。
        jobq::enqueue_on(
            &mut tx,
            jobq::NewJob {
                queue: WORKFLOW_GC_QUEUE,
                tenant_id: "-",
                payload: &json!({ "job": GC_JOB_NAME }),
                trace_id: None,
                max_attempts: 3,
            },
        )
        .await
        .map_err(|e| RunStoreError::Internal(format!("gc ジョブの投入に失敗: {e}")))?;
        sqlx::query(
            "UPDATE maintenance_schedule SET last_enqueued_at = now(), updated_at = now() \
              WHERE job_name = $1",
        )
        .bind(GC_JOB_NAME)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        tx.commit().await.map_err(map_db)?;
        Ok(true)
    }

    /// GC キューを 1 件消費する（ワーカーのループから呼ぶ）。処理した場合 `Some(report)`。
    ///
    /// 削除は冪等（消えたものは消えたまま）なので、失敗時は jobq のバックオフ再配信に任せる。
    pub(crate) async fn consume_history_gc_once(&self) -> Result<Option<GcReport>, RunStoreError> {
        let mut conn = self.db.acquire().await.map_err(map_db)?;
        let mut jobs = jobq::claim(&mut conn, WORKFLOW_GC_QUEUE, GC_VISIBILITY_TIMEOUT, 1)
            .await
            .map_err(|e| RunStoreError::Internal(format!("gc ジョブの claim に失敗: {e}")))?;
        let Some(job) = jobs.pop() else {
            return Ok(None);
        };
        // **削除の前にコネクションを返す。** 保持したまま purge を呼ぶと、purge が self.db から
        // 別のコネクションを取りに行くため、プールが 1 本の構成で永久待機する。長時間 GC の間
        // 1 本を無用に占有しないためでもある（Codex P2・#445）。
        drop(conn);
        let outcome = self
            .purge_expired_history(None)
            .instrument(job.span(jobq::JobSpanLink::Link))
            .await;
        let mut conn = self.db.acquire().await.map_err(map_db)?;
        match outcome {
            Ok(report) => {
                jobq::ack(&mut conn, job.id)
                    .await
                    .map_err(|e| RunStoreError::Internal(format!("gc ジョブの ack に失敗: {e}")))?;
                Ok(Some(report))
            }
            Err(e) => {
                // 失敗は握り潰さず jobq へ返す（バックオフ再配信・上限超過で DLQ）。
                let outcome = jobq::fail(
                    &mut conn,
                    job.id,
                    &e.to_string(),
                    jobq::backoff_for(job.attempts),
                )
                .await;
                if let Err(fe) = outcome {
                    tracing::error!(error = %fe, "gc ジョブの失敗記録に失敗（vt 経過で再配信）");
                }
                Err(e)
            }
        }
    }
}

/// 実行履歴 GC の保守ランタイム（投入と消費の両方を持つ・`spawn` でループを起こす）。
///
/// **ワークフローランタイム（`spawn_workflow_runtime`）の外で起動する。** 保持期間はプライバシー/
/// コンプライアンス側の義務であり、「新規 run を受け付けるか」（`workflow.enabled`）とは独立した
/// 責務である。ランタイムの中に置くと、過去にワークフローを使っていたデプロイが機能を無効化した
/// 瞬間に保持義務まで止まり、既存履歴が期限を過ぎても永久に残る（#448）。
///
/// 日次投入もこのループが持つ。判定は `maintenance_schedule` の `FOR UPDATE` ＋ 24h チェックで
/// 多重起動安全なので、スケジューラの単一リーダーである必要がない。
///
/// step 実行のワーカープールとは別タスクにする。重いバッチ削除で step の claim を止めないため。
#[derive(Clone)]
pub struct HistoryGcWorker {
    store: RunStore,
    poll: Duration,
}

impl HistoryGcWorker {
    /// 既定のポーリング間隔（1 分）。日次ジョブなので短くする意味が無い。
    pub fn new(db: PgPool) -> Self {
        HistoryGcWorker {
            // GC は resume 経路を持たない（`resume_failed` を呼ばない）ので既定でよい。
            store: RunStore::new(db, crate::DEFAULT_LEASE_SECS),
            poll: Duration::from_mins(1),
        }
    }

    /// 期限が来ていれば GC ジョブを 1 件積む。積んだら `true`。
    ///
    /// 全レプリカが無条件に呼んでよい（同一 TX ＋ `FOR UPDATE` で 1 件に畳まれる）。
    pub async fn enqueue_if_due(&self) -> Result<bool, RunStoreError> {
        self.store.enqueue_history_gc_if_due().await
    }

    /// 積まれた GC ジョブを 1 件消費する。処理した場合 `Some(report)`。
    pub async fn run_once(&self) -> Result<Option<GcReport>, RunStoreError> {
        self.store.consume_history_gc_once().await
    }

    /// ポーリングループを起動する（プロセス生存中は走り続ける・detach）。
    pub fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                match self.enqueue_if_due().await {
                    Ok(true) => tracing::info!("実行履歴 GC ジョブを投入しました"),
                    Ok(false) => {}
                    Err(e) => tracing::warn!(error = %e, "実行履歴 GC の投入でエラー"),
                }
                match self.run_once().await {
                    Ok(Some(report)) => tracing::info!(
                        runs_deleted = report.runs_deleted,
                        journal_deleted = report.journal_deleted,
                        decision_cache_deleted = report.decision_cache_deleted,
                        truncated = report.truncated,
                        failed_tenants = report.failed_tenants,
                        "実行履歴 GC を実行しました"
                    ),
                    Ok(None) => {}
                    Err(e) => tracing::warn!(error = %e, "実行履歴 GC でエラー"),
                }
                tokio::time::sleep(self.poll).await;
            }
        })
    }
}
