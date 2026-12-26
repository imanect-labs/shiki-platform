//! 根拠の抜き書きを原文と照合する。「同じ文」とみなす揺れの規則は [`quote_match`] にある。
//!
//! 結果は状態を添えるだけで、根拠が見つからない箱・線も消さない（見せ方は呼び出し側が決める）。

use std::collections::BTreeMap;
use std::ops::Range;

use quote_match::Normalized;

use crate::check::CheckedDiagram;
use crate::limits::MAX_POSITIONS;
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

    /// 原文で確かめられた根拠が 1 つでもあるか。
    pub fn is_supported(&self) -> bool {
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
    /// 手間は、（根拠の数 × その資料の長さ）に比例する。長い資料では秒単位になり得るので、async からは
    /// `spawn_blocking` の中で呼ぶ。
    pub fn verify_evidence(&self, sources: &BTreeMap<&str, &str>) -> EvidenceReport<'_> {
        let mut matcher = Matcher {
            sources,
            normalized: BTreeMap::new(),
        };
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
}

impl Matcher<'_> {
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
        let mut positions = self
            .normalized
            .entry(id)
            .or_insert_with(|| Normalized::new(text))
            .find_all(&evidence.excerpt);
        match positions.as_slice() {
            [] => EvidenceStatus::NotFound,
            [only] => EvidenceStatus::Located(only.clone()),
            _ => {
                let total = positions.len();
                positions.truncate(MAX_POSITIONS);
                positions.shrink_to_fit();
                EvidenceStatus::Ambiguous { positions, total }
            }
        }
    }
}
