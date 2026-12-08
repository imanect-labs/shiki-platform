//! 回答単位の検索の結果（ゼロ件・少数件）と、Langfuse の trace に付ける印（タグ・スコア）。
//!
//! 運用者が Langfuse で「社内文書検索がゼロ件・少数件だった回答」だけを絞り込み、同じ trace の
//! 質問を読めるようにするための部品（human 判断: 本文の新しい保管場所は作らず、Langfuse の trace に
//! 印を付ける）。印に載せるのは固定の語彙だけで、質問・検索語・チャンク本文・ファイル名は持たない。
//!
//! 1 回答に検索が複数回あるときは、**その回答が最も多く得られた回**で回答の結果を決める
//! （どれか 1 回でも十分にヒットすれば hit、全回 0 件なら zero、それ以外は low）。理由は、
//! hit でなかった回の理由をすべて（重複なし・宣言順）載せる。

use rag::search_outcome::ZeroReason;
use rag::Outcome;

use crate::SearchRecord;

/// タグの接頭辞（Langfuse の画面でタグを打って絞り込む）。
pub const TAG_ZERO: &str = "rag:zero";
/// 少数件（1 件以上だが要求件数未満・または最上位の関連度が低い）の回答のタグ。
pub const TAG_LOW: &str = "rag:low";
/// 理由のタグの接頭辞（`rag:reason:<reason>`）。
pub const TAG_REASON_PREFIX: &str = "rag:reason:";
/// スコアの名前（zero = 0・low = 0.5・hit = 1）。
pub const SCORE_NAME: &str = "rag_outcome";

/// 回答 1 件の検索の結果（印の元）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerOutcome {
    /// 回答の結果（全回の最良）。
    pub outcome: Outcome,
    /// hit でなかった回の理由（重複なし・[`ZeroReason`] の宣言順）。
    pub reasons: Vec<ZeroReason>,
}

/// 理由の宣言順（並びを安定させる）。
const REASON_ORDER: [ZeroReason; 6] = [
    ZeroReason::NoReadable,
    ZeroReason::NoCandidates,
    ZeroReason::AllDenied,
    ZeroReason::StaleIndex,
    ZeroReason::BelowMinScore,
    ZeroReason::Degraded,
];

/// 良さの順位（大きいほど良い）。
fn goodness(o: Outcome) -> u8 {
    match o {
        Outcome::Zero => 0,
        Outcome::Low => 1,
        Outcome::Hit => 2,
    }
}

/// 回答のあいだの検索の記録から回答の結果を決める。
///
/// 分類の無い記録（検索を経ない読み直し）は数えない。分類のある検索が 1 回も無ければ None
/// （印を付けない）。
#[must_use]
pub fn answer_outcome(searches: &[SearchRecord]) -> Option<AnswerOutcome> {
    let classified: Vec<rag::SearchOutcome> = searches.iter().filter_map(|s| s.outcome).collect();
    let outcome = classified
        .iter()
        .map(|o| o.outcome)
        .max_by_key(|o| goodness(*o))?;
    let reasons = if outcome == Outcome::Hit {
        Vec::new()
    } else {
        REASON_ORDER
            .into_iter()
            .filter(|r| {
                classified
                    .iter()
                    .any(|o| o.outcome != Outcome::Hit && o.reason == Some(*r))
            })
            .collect()
    };
    Some(AnswerOutcome { outcome, reasons })
}

impl AnswerOutcome {
    /// Langfuse の trace に付けるタグ。hit の回答には付けない（空）。
    #[must_use]
    pub fn tags(&self) -> Vec<String> {
        let head = match self.outcome {
            Outcome::Hit => return Vec::new(),
            Outcome::Zero => TAG_ZERO,
            Outcome::Low => TAG_LOW,
        };
        std::iter::once(head.to_owned())
            .chain(
                self.reasons
                    .iter()
                    .map(|r| format!("{TAG_REASON_PREFIX}{}", r.as_str())),
            )
            .collect()
    }

    /// スコア [`SCORE_NAME`] の値（zero = 0・low = 0.5・hit = 1）。
    #[must_use]
    pub fn score(&self) -> f64 {
        match self.outcome {
            Outcome::Zero => 0.0,
            Outcome::Low => 0.5,
            Outcome::Hit => 1.0,
        }
    }
}

#[cfg(test)]
#[path = "retrieval_outcome_tests.rs"]
mod tests;
