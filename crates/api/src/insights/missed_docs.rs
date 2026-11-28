//! 「見つけられなかった文書」の集計（👎「見つからなかった」で本人が選んだ期待した文書）。
//!
//! 管理者（organization#admin）向け。範囲は `AuthContext` の tenant_id ＋ org。質問の本文・
//! 誰が付けたかは出さない（文書ごとの回数と、落ちた段階の内訳だけ）。
//!
//! 組織管理者でも、文書そのものを読めるとは限らない（file の viewer は管理者を含まない）。
//! **管理者が読めない文書は名前と ID を伏せ、1 行（`hidden`）にまとめる**（名前から中身が推せる
//! 文書があるため）。

use std::collections::{BTreeMap, HashMap};

use authz::{AuthContext, AuthzClient, CheckTuple, Consistency, Relation};
use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use super::Range;

/// 一覧に出す文書の上限（回数の多い順）。
pub const MAX_MISSED_DOCS: usize = 50;

/// 段階ごとの回数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StageCount {
    pub stage: rag::MissStage,
    pub count: i64,
}

/// 文書 1 件の集計。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissedDoc {
    pub file_id: Uuid,
    pub name: String,
    /// 期待されたのに出なかった回数（診断で「結果に入っていた」も含む全件）。
    pub count: i64,
    /// 段階ごとの内訳（回数の多い順）。
    pub stages: Vec<StageCount>,
}

/// `GET /org-admin/insights/missed-documents` のレスポンス。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissedDocs {
    pub items: Vec<MissedDoc>,
    /// 管理者が読めない（または削除済みの）文書の分。名前は出さず、段階の内訳だけ。
    pub hidden: Vec<StageCount>,
    /// 期間内の全件（伏せた分を含む）。
    pub total: i64,
}

/// 期間内の集計を作る。
pub async fn missed_documents(
    db: &PgPool,
    authz: &dyn AuthzClient,
    ctx: &AuthContext,
    range: &Range,
) -> Result<MissedDocs, MissedDocsError> {
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT file_id, stage, count(*)::bigint FROM message_feedback_expected \
         WHERE tenant_id = $1 AND org = $2 \
           AND created_at >= ($3::date)::timestamp AT TIME ZONE 'Asia/Tokyo' \
           AND created_at < ($4::date + 1)::timestamp AT TIME ZONE 'Asia/Tokyo' \
         GROUP BY file_id, stage",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(range.from)
    .bind(range.to)
    .fetch_all(db)
    .await?;
    let mut by_file: BTreeMap<Uuid, BTreeMap<String, i64>> = BTreeMap::new();
    for (file, stage, n) in rows {
        *by_file.entry(file).or_default().entry(stage).or_default() += n;
    }
    let files: Vec<Uuid> = by_file.keys().copied().collect();
    let names = visible_names(db, authz, ctx, &files).await?;

    let mut items = Vec::new();
    let mut hidden: BTreeMap<String, i64> = BTreeMap::new();
    let mut total = 0i64;
    for (file, stages) in by_file {
        let count: i64 = stages.values().sum();
        total += count;
        match names.get(&file) {
            Some(name) => items.push(MissedDoc {
                file_id: file,
                name: name.clone(),
                count,
                stages: stage_counts(&stages),
            }),
            None => {
                for (s, n) in stages {
                    *hidden.entry(s).or_default() += n;
                }
            }
        }
    }
    items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    items.truncate(MAX_MISSED_DOCS);
    Ok(MissedDocs {
        items,
        hidden: stage_counts(&hidden),
        total,
    })
}

/// 管理者本人が読める・この組織の・削除されていない文書の名前（読めないものは入らない）。
async fn visible_names(
    db: &PgPool,
    authz: &dyn AuthzClient,
    ctx: &AuthContext,
    files: &[Uuid],
) -> Result<HashMap<Uuid, String>, MissedDocsError> {
    if files.is_empty() {
        return Ok(HashMap::new());
    }
    let live: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM node \
         WHERE tenant_id = $1 AND org = $2 AND id = any($3) \
           AND kind = 'file' AND deleted_at IS NULL",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(files)
    .fetch_all(db)
    .await?;
    if live.is_empty() {
        return Ok(HashMap::new());
    }
    let subject = ctx.subject();
    let checks: Vec<CheckTuple> = live
        .iter()
        .map(|(id, _)| CheckTuple {
            subject: subject.clone(),
            relation: Relation::Viewer,
            object: ctx.ns().file(&id.to_string()),
        })
        .collect();
    let allowed = authz
        .batch_check(&checks, Consistency::HigherConsistency)
        .await?;
    if allowed.len() != live.len() {
        return Err(MissedDocsError::Authz(authz::AuthzError::Unexpected {
            status: 0,
            body: "batch_check の応答数が問い数と一致しません".into(),
        }));
    }
    Ok(live
        .into_iter()
        .zip(allowed)
        .filter_map(|(row, ok)| ok.then_some(row))
        .collect())
}

/// 段階 → 回数を、回数の多い順（同数は段階の順）に並べる。未知の段階は捨てる。
fn stage_counts(m: &BTreeMap<String, i64>) -> Vec<StageCount> {
    let mut v: Vec<StageCount> = m
        .iter()
        .filter_map(|(s, n)| rag::MissStage::parse(s).map(|stage| StageCount { stage, count: *n }))
        .collect();
    v.sort_by(|a, b| {
        b.count.cmp(&a.count).then_with(|| {
            let pos = |s: rag::MissStage| rag::MissStage::ALL.iter().position(|x| *x == s);
            pos(a.stage).cmp(&pos(b.stage))
        })
    });
    v
}

/// 集計の失敗。
#[derive(Debug, thiserror::Error)]
pub enum MissedDocsError {
    #[error("db: {0}")]
    Db(#[from] sqlx::Error),
    #[error("authz: {0}")]
    Authz(#[from] authz::AuthzError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_counts_sort_by_count_then_pipeline_order() {
        let m: BTreeMap<String, i64> = [
            ("not_retrieved".to_string(), 2),
            ("indexing".to_string(), 2),
            ("included".to_string(), 5),
            ("ghost".to_string(), 9),
        ]
        .into();
        let v = stage_counts(&m);
        let got: Vec<(rag::MissStage, i64)> = v.iter().map(|s| (s.stage, s.count)).collect();
        assert_eq!(
            got,
            vec![
                (rag::MissStage::Included, 5),
                (rag::MissStage::Indexing, 2),
                (rag::MissStage::NotRetrieved, 2),
            ]
        );
    }
}
