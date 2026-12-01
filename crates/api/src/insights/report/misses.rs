//! 検索の取りこぼし（#38 の 5/5）: 欲しい文書が出なかった検索の件数の推移・原因の内訳・事例。
//!
//! 材料は検索の記録（`rag_search_log`・0125/0127）と 👎「見つからなかった」の評価
//! （`message_feedback`）・そこで本人が選んだ文書の診断（`message_feedback_expected`・0131）。
//! 4 種は重なりを許して種類ごとに数える:
//!
//! - ゼロ件: 検索が 1 件も返さなかった（`returned = 0`）。
//! - 引用されなかった: 返したのに回答の引用に 1 つも入らなかった（`uncited`・ゼロ件とは重ねない）。
//! - 検索し直し: 同じ回答の中で 2 回目以降の検索（`search_round >= 2`）。
//! - 本人申告: 👎 の理由が「見つからなかった」（`not_found`）。
//!
//! **検索の文言・本文・誰が検索したかは返さない**（列として読まない）。事例は時刻・種類・原因・
//! trace_id だけで、期間内に検索した人が [`MIN_GROUP_SIZE`] 人未満なら事例を伏せ、期間内でも
//! その日に検索した人が少ない日の事例は出さない（PIT-17）。trace_id の無い記録は件数にだけ入る。
//! 集計は SQL の `count(*) FILTER` と日ごとの `GROUP BY` で、必要な列だけ読む。
//!
//! `rag_search_log` は RLS がテナント文脈を必須にしているので（0125）、テナント文脈を設定した
//! トランザクションの中で読む。

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;

use super::{ReportError, Scope, DEPT_FILTER};
use crate::insights::MIN_GROUP_SIZE;

const RANGE: &str = "($3::date)::timestamp AT TIME ZONE 'Asia/Tokyo'";
const RANGE_END: &str = "($4::date + 1)::timestamp AT TIME ZONE 'Asia/Tokyo'";
/// 人（ディレクトリの在籍者）の検索だけ。少人数の判定で、ワークフロー・システムの主体
/// （`principal` 列に同じく入る）を人数に数えない。
const HUMAN: &str =
    "principal IN (SELECT u.user_id FROM directory_user u WHERE u.tenant_id = $1 AND u.org = $2)";

/// 事例の最大件数（新しい順）。
pub const MAX_CASES: i64 = 50;

/// 日ごとの件数（日本時間）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissDay {
    pub day: NaiveDate,
    /// その日の検索の数（分母）。
    pub searches: i64,
    pub zero: i64,
    pub uncited: i64,
    pub retried: i64,
    pub self_reported: i64,
}

/// 期間の合計。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissTotals {
    pub searches: i64,
    pub zero: i64,
    pub uncited: i64,
    pub retried: i64,
    pub self_reported: i64,
}

/// 原因の細目（記録の語彙 1 つ）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CauseDetail {
    /// `zero_reason`（ゼロ件の検索の件数から導いた理由）か `diagnosis`（本人が選んだ文書の診断）。
    pub source: String,
    pub key: String,
    pub label: String,
    pub count: i64,
}

/// 原因の内訳（段階でまとめたもの・件数の多い順）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CauseRow {
    pub group: String,
    pub label: String,
    pub count: i64,
    pub details: Vec<CauseDetail>,
}

/// 事例 1 件（本文・検索語・検索した人は持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissCase {
    pub at: DateTime<Utc>,
    /// 当てはまる種類（`zero` / `uncited` / `retried` / `self_reported`）。
    pub kinds: Vec<String>,
    /// 原因の段階（[`CauseRow::group`] と同じ語彙）。分からなければ null。
    pub cause_group: Option<String>,
    pub cause_label: Option<String>,
    /// 検索の呼び出し元（`doc_search` / `classic_rag` / `api` / `other`）。本人申告は null。
    pub caller: Option<String>,
    /// 返した件数。本人申告は null。
    pub returned: Option<i32>,
    /// OTel / Langfuse の trace_id（32 桁の小文字 16 進だけ）。
    pub trace_id: Option<String>,
    /// trace_id の要求が記録された時刻（監査ログをこの日で絞る）。本人申告では回答の生成・診断の
    /// 時刻で、評価した時刻（`at`）とは日が違うことがある。trace_id が無ければ null。
    pub trace_at: Option<DateTime<Utc>>,
    /// Tempo のトレース画面（設定があるときだけ）。
    pub tempo_url: Option<String>,
    /// Langfuse のトレース画面（設定があるときだけ）。
    pub langfuse_url: Option<String>,
}

/// 検索の取りこぼし。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchMisses {
    pub totals: MissTotals,
    /// 期間の全日（0 件の日も 0 で入る）。
    pub days: Vec<MissDay>,
    pub causes: Vec<CauseRow>,
    /// 新しい順に最大 [`MAX_CASES`] 件。trace_id のあるものだけで、その日に検索した人が
    /// 5 人未満の日の事例は含まない。`cases_hidden` なら空。
    pub cases: Vec<MissCase>,
    /// 期間内に検索した人が少なく、事例を伏せた。
    pub cases_hidden: bool,
}

/// 原因の段階（表示順）。部分 3 の診断の語彙を、利用者向けの言葉にまとめたもの。
const GROUPS: &[(&str, &str)] = &[
    ("index", "索引されていない"),
    ("retrieval", "検索の候補に入らなかった"),
    ("rank", "順位が低い"),
    ("rerank", "リランク・スコア下限で落ちた"),
    ("authz", "権限・読める範囲の外"),
    ("narrow", "絞り込みの範囲の外"),
    ("generation", "検索には出ていた（回答で使われず）"),
    ("other", "不明"),
];

/// ゼロ件の理由（`rag_search_log.zero_reason`）→ (段階, 表示名)。
fn zero_reason_cause(key: &str) -> (&'static str, &'static str) {
    match key {
        "narrow_empty" => ("narrow", "絞り込みの交差が空"),
        "out_of_scope" => ("narrow", "結果が絞り込みの範囲外"),
        "no_readable" => ("authz", "読める文書が無い"),
        "authz_denied_all" => ("authz", "権限の最終判定で全件除外"),
        "no_candidates" => ("retrieval", "候補がそもそも無い"),
        "hydrate_dropped_all" => ("index", "索引と文書が食い違い全件除外"),
        "below_min_score_all" => ("rerank", "全件がスコア下限未満"),
        _ => ("other", "不明"),
    }
}

/// 診断の段階（`message_feedback_expected.stage`）→ (段階, 表示名)。表示名は「見つからなかった文書」の
/// 画面（web の `MISS_STAGE_LABELS`）と同じ言葉にする。
fn stage_cause(key: &str) -> (&'static str, &'static str) {
    match key {
        "not_indexed" => ("index", "検索の対象外"),
        "indexing" => ("index", "準備中"),
        "index_failed" => ("index", "準備に失敗"),
        "not_retrieved" => ("retrieval", "候補に入らない"),
        "dropped" => ("authz", "確認で除外"),
        "outside_rerank_pool" => ("rank", "上位に届かない"),
        "outside_top_k" => ("rank", "件数の外"),
        "below_min_score" => ("rerank", "関連が低い"),
        "included" => ("generation", "見つかっていた"),
        _ => ("other", "不明"),
    }
}

fn group_label(group: &str) -> &'static str {
    GROUPS
        .iter()
        .find(|(g, _)| *g == group)
        .map_or("不明", |(_, l)| l)
}

/// 細目を段階でまとめる（件数の多い順・同数は表示順）。
fn group_causes(zero: Vec<(String, i64)>, diag: Vec<(String, i64)>) -> Vec<CauseRow> {
    let mut rows: Vec<CauseRow> = GROUPS
        .iter()
        .map(|(g, l)| CauseRow {
            group: (*g).to_string(),
            label: (*l).to_string(),
            count: 0,
            details: Vec::new(),
        })
        .collect();
    let mut add = |source: &str, key: String, count: i64, (group, label): (&str, &str)| {
        if let Some(row) = rows.iter_mut().find(|r| r.group == group) {
            row.count += count;
            row.details.push(CauseDetail {
                source: source.to_string(),
                key,
                label: label.to_string(),
                count,
            });
        }
    };
    for (key, n) in zero {
        let c = zero_reason_cause(&key);
        add("zero_reason", key, n, c);
    }
    for (key, n) in diag {
        let c = stage_cause(&key);
        add("diagnosis", key, n, c);
    }
    rows.retain(|r| r.count > 0);
    for r in &mut rows {
        r.details.sort_by_key(|d| std::cmp::Reverse(d.count));
    }
    // 安定ソートなので同数は GROUPS の順のまま。
    rows.sort_by_key(|r| std::cmp::Reverse(r.count));
    rows
}

/// trace_id として出してよい値か（32 桁の小文字 16 進）。外から入った値を URL に混ぜない。
fn safe_trace(t: Option<String>) -> Option<String> {
    t.filter(|t| t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// `{trace_id}` を置き換えて URL を作る（ひな形が無ければ None）。
fn link(template: Option<&str>, trace: Option<&str>) -> Option<String> {
    Some(template?.replace("{trace_id}", trace?))
}

/// Tempo / Langfuse のトレース画面の URL のひな形（`{trace_id}` を置き換える）。
#[derive(Debug, Clone, Default)]
pub struct TraceLinks {
    pub tempo: Option<String>,
    pub langfuse: Option<String>,
}

type DayRow = (NaiveDate, i64, i64, i64, i64, i64);
type CaseRow = (
    DateTime<Utc>,
    bool,
    bool,
    bool,
    bool,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<String>,
    Option<DateTime<Utc>>,
);

/// 検索の取りこぼしを組み立てる。
pub async fn search_misses(
    db: &PgPool,
    tenant: &authz::TenantId,
    s: &Scope,
    links: &TraceLinks,
) -> Result<SearchMisses, ReportError> {
    super::check_scope(db, s).await?;
    let search_dept = DEPT_FILTER.replace("user_id IN", "principal IN");
    let fb_dept = DEPT_FILTER.replace("user_id IN", "f.user_id IN");
    let exp_dept = DEPT_FILTER.replace("user_id IN", "e.user_id IN");
    let mut tx = storage::db_tenant::begin_tenant_tx(db, tenant).await?;

    let days: Vec<DayRow> = sqlx::query_as(&format!(
        "WITH d AS (SELECT generate_series($3::date, $4::date, interval '1 day')::date AS day), \
         s AS (SELECT (created_at AT TIME ZONE 'Asia/Tokyo')::date AS day, count(*) AS searches, \
                      count(*) FILTER (WHERE returned = 0) AS zero, \
                      count(*) FILTER (WHERE uncited AND returned > 0) AS uncited, \
                      count(*) FILTER (WHERE search_round >= 2) AS retried \
               FROM rag_search_log \
               WHERE tenant_id = $1 AND org = $2 \
                 AND created_at >= {RANGE} AND created_at < {RANGE_END} AND {search_dept} \
               GROUP BY 1), \
         f AS (SELECT (f.created_at AT TIME ZONE 'Asia/Tokyo')::date AS day, count(*) AS reported \
               FROM message_feedback f \
               WHERE f.tenant_id = $1 AND f.org = $2 AND f.rating = -1 \
                 AND f.category = 'not_found' \
                 AND f.created_at >= {RANGE} AND f.created_at < {RANGE_END} AND {fb_dept} \
               GROUP BY 1) \
         SELECT d.day, COALESCE(s.searches, 0), COALESCE(s.zero, 0), COALESCE(s.uncited, 0), \
                COALESCE(s.retried, 0), COALESCE(f.reported, 0) \
         FROM d LEFT JOIN s USING (day) LEFT JOIN f USING (day) ORDER BY d.day"
    ))
    .bind(&s.tenant_id)
    .bind(&s.org)
    .bind(s.from)
    .bind(s.to)
    .bind(s.dept.as_deref())
    .fetch_all(&mut *tx)
    .await?;

    let zero: Vec<(String, i64)> = sqlx::query_as(&format!(
        "SELECT COALESCE(zero_reason, 'unknown'), count(*) FROM rag_search_log \
         WHERE tenant_id = $1 AND org = $2 AND returned = 0 \
           AND created_at >= {RANGE} AND created_at < {RANGE_END} AND {search_dept} \
         GROUP BY 1"
    ))
    .bind(&s.tenant_id)
    .bind(&s.org)
    .bind(s.from)
    .bind(s.to)
    .bind(s.dept.as_deref())
    .fetch_all(&mut *tx)
    .await?;

    let diag: Vec<(String, i64)> = sqlx::query_as(&format!(
        "SELECT e.stage, count(*) FROM message_feedback_expected e \
         JOIN message_feedback f \
           ON f.tenant_id = e.tenant_id AND f.org = e.org \
          AND f.message_id = e.message_id AND f.user_id = e.user_id \
         WHERE e.tenant_id = $1 AND e.org = $2 \
           AND f.rating = -1 AND f.category = 'not_found' \
           AND f.created_at >= {RANGE} AND f.created_at < {RANGE_END} AND {exp_dept} \
         GROUP BY 1"
    ))
    .bind(&s.tenant_id)
    .bind(&s.org)
    .bind(s.from)
    .bind(s.to)
    .bind(s.dept.as_deref())
    .fetch_all(&mut *tx)
    .await?;

    let searchers: i64 = sqlx::query_scalar(&format!(
        "SELECT count(DISTINCT principal) FILTER (WHERE {HUMAN}) FROM rag_search_log \
         WHERE tenant_id = $1 AND org = $2 \
           AND created_at >= {RANGE} AND created_at < {RANGE_END} AND {search_dept}"
    ))
    .bind(&s.tenant_id)
    .bind(&s.org)
    .bind(s.from)
    .bind(s.to)
    .bind(s.dept.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    let cases_hidden = searchers < MIN_GROUP_SIZE;

    let cases = if cases_hidden {
        Vec::new()
    } else {
        recent_cases(&mut tx, s, &search_dept, &fb_dept).await?
    };
    tx.commit().await?;

    Ok(SearchMisses {
        totals: totals(&days),
        days: days
            .into_iter()
            .map(
                |(day, searches, zero, uncited, retried, self_reported)| MissDay {
                    day,
                    searches,
                    zero,
                    uncited,
                    retried,
                    self_reported,
                },
            )
            .collect(),
        causes: group_causes(zero, diag),
        // SQL でも 32 桁の 16 進だけに絞っているが、念のため URL を作る前にもう一度確かめ、
        // trace_id の無い事例は出さない。
        cases: cases
            .into_iter()
            .map(|r| to_case(r, links))
            .filter(|c| c.trace_id.is_some())
            .collect(),
        cases_hidden,
    })
}

/// 事例（新しい順に最大 [`MAX_CASES`] 件）。検索の記録と 👎「見つからなかった」をまとめる。
///
/// - trace_id が無い・形式が正しくないものは追えないので出さない（件数には入っている）。
///   上限で切る前に SQL で絞る（不正な行が有効な事例を押し出さないように）。
/// - その日（日本時間）に検索した人が [`MIN_GROUP_SIZE`] 人未満の日の事例は出さない。期間全体で
///   5 人以上でも、期間を広げて少人数の日の事例を覗く経路を作らないため（PIT-17）。
/// - 本人申告は、評価した日と trace の記録日の両方が人数を満たす日でなければ出さない。
/// - 本人申告の診断・回答の信号は、評価と同じ tenant_id ＋ org ＋ 回答で引く。
async fn recent_cases(
    conn: &mut sqlx::PgConnection,
    s: &Scope,
    search_dept: &str,
    fb_dept: &str,
) -> Result<Vec<CaseRow>, sqlx::Error> {
    sqlx::query_as(&format!(
        "WITH ok_days AS ( \
           SELECT (created_at AT TIME ZONE 'Asia/Tokyo')::date AS day FROM rag_search_log \
           WHERE tenant_id = $1 AND org = $2 \
             AND created_at >= {RANGE} AND created_at < {RANGE_END} AND {search_dept} \
           GROUP BY 1 HAVING count(DISTINCT principal) FILTER (WHERE {HUMAN}) >= $7) \
         (SELECT created_at, returned = 0, COALESCE(uncited AND returned > 0, false), \
                 COALESCE(search_round >= 2, false), false, zero_reason, caller, returned, \
                 trace_id, created_at \
          FROM rag_search_log \
          WHERE tenant_id = $1 AND org = $2 \
            AND created_at >= {RANGE} AND created_at < {RANGE_END} AND {search_dept} \
            AND (returned = 0 OR (uncited AND returned > 0) OR search_round >= 2) \
            AND trace_id ~ '^[0-9a-f]{{32}}$' \
            AND (created_at AT TIME ZONE 'Asia/Tokyo')::date IN (SELECT day FROM ok_days) \
          ORDER BY created_at DESC LIMIT $6) \
         UNION ALL \
         (SELECT r.at, false, false, false, true, r.stage, NULL, NULL, r.trace, r.trace_at \
          FROM (SELECT f.created_at AS at, \
                  (SELECT e.stage FROM message_feedback_expected e \
                   WHERE e.tenant_id = f.tenant_id AND e.org = f.org \
                     AND e.message_id = f.message_id AND e.user_id = f.user_id \
                   ORDER BY e.created_at LIMIT 1) AS stage, \
                  COALESCE(ars.trace_id, ed.trace_id) AS trace, \
                  CASE WHEN ars.trace_id IS NOT NULL THEN ars.created_at \
                       ELSE ed.created_at END AS trace_at \
                FROM message_feedback f \
                LEFT JOIN answer_retrieval_signal ars \
                  ON ars.tenant_id = f.tenant_id AND ars.org = f.org \
                 AND ars.message_id = f.message_id \
                LEFT JOIN LATERAL ( \
                  SELECT e.trace_id, e.created_at FROM message_feedback_expected e \
                  WHERE e.tenant_id = f.tenant_id AND e.org = f.org \
                    AND e.message_id = f.message_id AND e.user_id = f.user_id \
                    AND e.trace_id IS NOT NULL \
                  ORDER BY e.created_at LIMIT 1) ed ON true \
                WHERE f.tenant_id = $1 AND f.org = $2 AND f.rating = -1 \
                  AND f.category = 'not_found' \
                  AND f.created_at >= {RANGE} AND f.created_at < {RANGE_END} AND {fb_dept} \
                  AND (f.created_at AT TIME ZONE 'Asia/Tokyo')::date IN (SELECT day FROM ok_days)) r \
          WHERE r.trace ~ '^[0-9a-f]{{32}}$' \
            AND (r.trace_at AT TIME ZONE 'Asia/Tokyo')::date IN (SELECT day FROM ok_days) \
          ORDER BY r.at DESC LIMIT $6) \
         ORDER BY 1 DESC LIMIT $6"
    ))
    .bind(&s.tenant_id)
    .bind(&s.org)
    .bind(s.from)
    .bind(s.to)
    .bind(s.dept.as_deref())
    .bind(MAX_CASES)
    .bind(MIN_GROUP_SIZE)
    .fetch_all(conn)
    .await
}

fn totals(days: &[DayRow]) -> MissTotals {
    days.iter()
        .fold(MissTotals::default(), |mut t, (_, n, z, u, r, f)| {
            t.searches += n;
            t.zero += z;
            t.uncited += u;
            t.retried += r;
            t.self_reported += f;
            t
        })
}

fn to_case(row: CaseRow, links: &TraceLinks) -> MissCase {
    let (at, zero, uncited, retried, reported, cause, caller, returned, trace, trace_at) = row;
    let kinds = [
        (zero, "zero"),
        (uncited, "uncited"),
        (retried, "retried"),
        (reported, "self_reported"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, k)| k.to_string())
    .collect();
    let cause = cause.map(|key| {
        if reported {
            stage_cause(&key)
        } else {
            zero_reason_cause(&key)
        }
    });
    let trace_id = safe_trace(trace);
    MissCase {
        at,
        kinds,
        cause_group: cause.map(|(g, _)| g.to_string()),
        cause_label: cause.map(|(g, l)| format!("{}（{l}）", group_label(g))),
        caller,
        returned,
        tempo_url: link(links.tempo.as_deref(), trace_id.as_deref()),
        langfuse_url: link(links.langfuse.as_deref(), trace_id.as_deref()),
        trace_at: trace_id.as_ref().and(trace_at),
        trace_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causes_are_grouped_and_sorted_by_count() {
        let rows = group_causes(
            vec![
                ("no_candidates".into(), 2),
                ("authz_denied_all".into(), 1),
                ("weird".into(), 1),
            ],
            vec![("not_retrieved".into(), 3), ("not_indexed".into(), 1)],
        );
        let groups: Vec<_> = rows.iter().map(|r| (r.group.as_str(), r.count)).collect();
        assert_eq!(
            groups,
            vec![("retrieval", 5), ("index", 1), ("authz", 1), ("other", 1)]
        );
        assert_eq!(rows[0].details[0].key, "not_retrieved");
        assert_eq!(rows[0].details[0].source, "diagnosis");
        assert_eq!(rows[0].details[1].source, "zero_reason");
    }

    #[test]
    fn every_vocabulary_maps_to_a_known_group() {
        for k in [
            "narrow_empty",
            "no_readable",
            "no_candidates",
            "authz_denied_all",
            "hydrate_dropped_all",
            "out_of_scope",
            "below_min_score_all",
            "unknown",
        ] {
            assert!(GROUPS.iter().any(|(g, _)| *g == zero_reason_cause(k).0));
        }
        for st in rag::MissStage::ALL {
            let (g, _) = stage_cause(st.as_str());
            assert_ne!(g, "other", "{}", st.as_str());
        }
    }

    #[test]
    fn trace_ids_are_checked_before_building_links() {
        let links = TraceLinks {
            tempo: Some("https://grafana.example/explore?trace={trace_id}".into()),
            langfuse: None,
        };
        let t = "0123456789abcdef0123456789abcdef";
        let ok = to_case(
            (
                Utc::now(),
                true,
                false,
                true,
                false,
                Some("no_candidates".into()),
                Some("doc_search".into()),
                Some(0),
                Some(t.into()),
                Some(Utc::now()),
            ),
            &links,
        );
        assert_eq!(ok.kinds, vec!["zero", "retried"]);
        assert_eq!(ok.cause_group.as_deref(), Some("retrieval"));
        assert_eq!(
            ok.tempo_url.as_deref(),
            Some("https://grafana.example/explore?trace=0123456789abcdef0123456789abcdef")
        );
        assert_eq!(ok.langfuse_url, None);
        let bad = to_case(
            (
                Utc::now(),
                false,
                false,
                false,
                true,
                Some("dropped".into()),
                None,
                None,
                Some("\"><script>".into()),
                Some(Utc::now()),
            ),
            &links,
        );
        assert_eq!(bad.trace_id, None);
        assert_eq!(bad.trace_at, None);
        assert_eq!(bad.tempo_url, None);
        assert_eq!(bad.cause_group.as_deref(), Some("authz"));
        assert_eq!(bad.kinds, vec!["self_reported"]);
    }

    #[test]
    fn totals_add_up_days() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let t = totals(&[(d, 3, 1, 1, 0, 2), (d, 2, 0, 1, 1, 0)]);
        assert_eq!(
            t,
            MissTotals {
                searches: 5,
                zero: 1,
                uncited: 2,
                retried: 1,
                self_reported: 2
            }
        );
    }
}
