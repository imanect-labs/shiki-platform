//! 根拠の抜き書きを原文と照合する。「同じ文」とみなす揺れの規則は [`quote_match`] にある。
//!
//! **確かめるのは、抜き書きが原文にあることだけ。** それが箱や線の内容を裏付けるかどうかは見ない（関係の無い
//! 抜き書きでも、原文にあれば見つかる）。見せるときに「根拠を確認済み」と書かず、中身との対応は呼び出し側で扱う。
//!
//! 結果は状態を添えるだけで、根拠が見つからない箱・線も消さない（見せ方は呼び出し側が決める）。

use std::collections::BTreeMap;
use std::ops::Range;

use quote_match::Normalized;

use crate::check::CheckedDiagram;
use crate::limits::{MAX_POSITIONS, MAX_SCAN_BYTES, MAX_SOURCE_BYTES};
use crate::model::Evidence;

/// 根拠 1 つの照合の結果。位置は、渡された原文のバイト範囲。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceStatus {
    /// 1 か所だけ見つかった。
    Located(Range<usize>),
    /// 同じ文が複数ある。どれのことかは決められない。
    Ambiguous {
        /// 前から順の位置（[`MAX_POSITIONS`] か所まで）。
        positions: Vec<Range<usize>>,
        /// 見つかった数（`positions` に載せなかった分も含む）。
        total: usize,
    },
    /// 資料はあるが、根拠が見つからない（空白・約物だけの抜き書きも含む）。
    NotFound,
    /// その ID の資料が無い。
    UnknownSource,
    /// 資料の量が上限（[`MAX_SOURCE_BYTES`]・[`MAX_SCAN_BYTES`]）を超えるので、照合していない。
    NotChecked,
}

impl EvidenceStatus {
    /// 原文にあったか。
    pub fn is_located(&self) -> bool {
        matches!(self, Self::Located(_) | Self::Ambiguous { .. })
    }
}

/// 箱か線 1 つの、根拠ごとの結果（`evidence` と同じ順）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemEvidence<'d> {
    pub id: &'d str,
    pub statuses: Vec<EvidenceStatus>,
}

impl ItemEvidence<'_> {
    /// 根拠が 1 つも書かれていないか。
    pub fn is_missing(&self) -> bool {
        self.statuses.is_empty()
    }

    /// 原文に見つかった抜き書きが 1 つでもあるか（その抜き書きが内容を裏付けるかどうかは見ていない）。
    pub fn has_located_excerpt(&self) -> bool {
        self.statuses.iter().any(EvidenceStatus::is_located)
    }
}

/// 図全体の照合の結果（箱・線とも図の順で、必ず全部ある）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceReport<'d> {
    pub nodes: Vec<ItemEvidence<'d>>,
    pub edges: Vec<ItemEvidence<'d>>,
}

impl CheckedDiagram {
    /// 根拠を原文と照合する。`sources` は資料の ID から原文への対応（見せてよい資料だけを渡す）。
    ///
    /// 手間は、（根拠の数 × その資料の長さ）に比例する。[`MAX_SCAN_BYTES`] まで使うと秒単位になるので、async
    /// からは `spawn_blocking` の中で呼ぶ。上限を超えた根拠は [`EvidenceStatus::NotChecked`] になる（図の順）。
    pub fn verify_evidence(&self, sources: &BTreeMap<&str, &str>) -> EvidenceReport<'_> {
        let mut matcher = Matcher::new(sources, MAX_SOURCE_BYTES, MAX_SCAN_BYTES);
        let d = self.diagram();
        EvidenceReport {
            nodes: d
                .nodes
                .iter()
                .map(|n| matcher.item(&n.id, &n.evidence))
                .collect(),
            edges: d
                .edges
                .iter()
                .map(|e| matcher.item(&e.id, &e.evidence))
                .collect(),
        }
    }
}

/// 使われた資料だけを、1 回だけ正規化して使い回す。
struct Matcher<'s> {
    sources: &'s BTreeMap<&'s str, &'s str>,
    normalized: BTreeMap<&'s str, Normalized>,
    /// あと何バイトの資料を読めるか。
    source_budget: usize,
    /// あと何バイト走査できるか。
    scan_budget: usize,
}

impl<'s> Matcher<'s> {
    fn new(
        sources: &'s BTreeMap<&'s str, &'s str>,
        source_budget: usize,
        scan_budget: usize,
    ) -> Self {
        Self {
            sources,
            normalized: BTreeMap::new(),
            source_budget,
            scan_budget,
        }
    }

    fn item<'d>(&mut self, id: &'d str, evidence: &[Evidence]) -> ItemEvidence<'d> {
        ItemEvidence {
            id,
            statuses: evidence.iter().map(|e| self.status(e)).collect(),
        }
    }

    fn status(&mut self, evidence: &Evidence) -> EvidenceStatus {
        let Some((id, text)) = self.sources.get_key_value(evidence.source_id.as_str()) else {
            return EvidenceStatus::UnknownSource;
        };
        let Some(scan_left) = self.scan_budget.checked_sub(text.len()) else {
            return EvidenceStatus::NotChecked;
        };
        if !self.normalized.contains_key(id) {
            let Some(source_left) = self.source_budget.checked_sub(text.len()) else {
                return EvidenceStatus::NotChecked;
            };
            self.source_budget = source_left;
        }
        self.scan_budget = scan_left;

        let source = self
            .normalized
            .entry(id)
            .or_insert_with(|| Normalized::new(text));
        let mut found = source.find_iter(&evidence.excerpt);
        let Some(first) = found.next() else {
            return EvidenceStatus::NotFound;
        };
        let Some(second) = found.next() else {
            return EvidenceStatus::Located(first);
        };
        // 先頭の分だけを持ち、残りは数えるだけにする。
        let mut positions = vec![first, second];
        positions.extend(found.by_ref().take(MAX_POSITIONS - positions.len()));
        let total = positions.len() + found.count();
        EvidenceStatus::Ambiguous { positions, total }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses(budget: (usize, usize), ids: &[&str]) -> Vec<EvidenceStatus> {
        let sources = BTreeMap::from([("a", "0123456789"), ("b", "0123456789")]);
        let evidence: Vec<Evidence> = ids
            .iter()
            .map(|id| Evidence {
                source_id: (*id).to_owned(),
                excerpt: "345".to_owned(),
            })
            .collect();
        Matcher::new(&sources, budget.0, budget.1)
            .item("n1", &evidence)
            .statuses
    }

    #[test]
    fn work_over_the_budget_is_marked_and_never_reported_as_missing() {
        use EvidenceStatus::{Located, NotChecked, UnknownSource};
        let hit = || Located(3..6);
        // 資料は 1 回だけ数え、走査は根拠ごとに数える。
        assert_eq!(
            statuses((10, 30), &["a", "a", "b", "a", "a", "x"]),
            [hit(), hit(), NotChecked, hit(), NotChecked, UnknownSource]
        );
        assert_eq!(statuses((20, 20), &["a", "b"]), [hit(), hit()]);
        assert_eq!(statuses((9, 100), &["a"]), [NotChecked]);
    }
}
