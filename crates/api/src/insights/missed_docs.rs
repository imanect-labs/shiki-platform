//! 「見つけられなかった文書」の集計（👎「見つからなかった」で本人が選んだ期待した文書）。
//!
//! 管理者（organization#admin）向け。範囲は `AuthContext` の tenant_id ＋ org。質問の本文・
//! 誰が付けたかは出さない（文書ごとの回数と、落ちた段階の内訳だけ）。
//!
//! 組織管理者でも、文書そのものを読めるとは限らない（file の viewer は管理者を含まない）。
//! **管理者が読めない文書は名前と ID を伏せ、1 行（`hidden`）にまとめる**（名前から中身が推せる
//! 文書があるため）。名前と閲覧可否は StorageService（`get_metadata`）で引く（単一チョークポイント:
//! 共有リンクの期限切れの失効と、メタデータ閲覧の監査をそのまま通す）。
//!
//! 名前を引くのは回数の多い順に [`MAX_NAME_LOOKUPS`] 件まで。それより後ろの文書と、読めない文書は
//! まとめて `hidden` に入れる（一覧に出すのは上位 [`MAX_MISSED_DOCS`] 件だけ）。

use std::collections::BTreeMap;

use authz::AuthContext;
use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{Range, MIN_GROUP_SIZE};

/// 一覧に出す文書の上限（回数の多い順）。
pub const MAX_MISSED_DOCS: usize = 50;

/// 名前を引く文書の上限（読めない文書で一覧が埋まらないよう、表示の上限より多めに見る）。
pub const MAX_NAME_LOOKUPS: usize = 100;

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
    /// 合計が 5 件未満なら空（期間を絞って個別の診断を推測されないように）。
    pub hidden: Vec<StageCount>,
    /// 期間内の全件（伏せた分を含む）。
    pub total: i64,
}

/// 期間内の集計を作る。
pub async fn missed_documents(
    db: &PgPool,
    storage: &storage::StorageService,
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
    // 回数の多い順（同数は ID 順で安定させる）。
    let mut ordered: Vec<(Uuid, BTreeMap<String, i64>, i64)> = by_file
        .into_iter()
        .map(|(f, stages)| {
            let count = stages.values().sum();
            (f, stages, count)
        })
        .collect();
    ordered.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut items = Vec::new();
    let mut hidden: BTreeMap<String, i64> = BTreeMap::new();
    let mut total = 0i64;
    for (i, (file, stages, count)) in ordered.into_iter().enumerate() {
        total += count;
        let name = if i < MAX_NAME_LOOKUPS && items.len() < MAX_MISSED_DOCS {
            visible_name(storage, ctx, file).await?
        } else {
            None
        };
        match name {
            Some(name) => items.push(MissedDoc {
                file_id: file,
                name,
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
    // 伏せた分の内訳は、合計が少人数の区分を伏せる閾値（PIT-17）未満なら出さない（期間を絞って
    // 1 件ずつの診断を推測されないように）。件数は全体の `total` にだけ含める。
    let hidden_total: i64 = hidden.values().sum();
    let hidden = if hidden_total < MIN_GROUP_SIZE {
        Vec::new()
    } else {
        stage_counts(&hidden)
    };
    Ok(MissedDocs {
        items,
        hidden,
        total,
    })
}

/// 管理者本人が読める文書の名前（StorageService 経由。読めない・存在しない・削除済み・別組織は None）。
async fn visible_name(
    storage: &storage::StorageService,
    ctx: &AuthContext,
    file: Uuid,
) -> Result<Option<String>, MissedDocsError> {
    match storage.get_metadata(ctx, file, None).await {
        Ok(node) => Ok(Some(node.name)),
        Err(storage::StorageError::Forbidden | storage::StorageError::NotFound) => Ok(None),
        Err(e) => Err(MissedDocsError::Storage(e)),
    }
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
    #[error("storage: {0}")]
    Storage(#[from] storage::StorageError),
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
