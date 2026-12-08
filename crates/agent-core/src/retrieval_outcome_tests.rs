use rag::search_outcome::ZeroReason;
use rag::{Outcome, SearchOutcome};

use super::*;

fn rec(hits: u32, outcome: Option<(Outcome, Option<ZeroReason>)>) -> SearchRecord {
    SearchRecord {
        hits,
        top_relevance: None,
        chunk_ids: (0..hits).map(|i| format!("c{i}")).collect(),
        reason: None,
        outcome: outcome.map(|(outcome, reason)| SearchOutcome { outcome, reason }),
    }
}

const fn zero(r: ZeroReason) -> Option<(Outcome, Option<ZeroReason>)> {
    Some((Outcome::Zero, Some(r)))
}

#[test]
fn no_classified_search_leaves_no_mark() {
    assert_eq!(answer_outcome(&[]), None);
    // 検索を経ない読み直し（分類なし）だけなら印を付けない。
    assert_eq!(answer_outcome(&[rec(2, None)]), None);
}

#[test]
fn every_search_zero_is_a_zero_answer_with_all_reasons() {
    let a = answer_outcome(&[
        rec(0, zero(ZeroReason::AllDenied)),
        rec(0, zero(ZeroReason::NoCandidates)),
        rec(0, zero(ZeroReason::AllDenied)),
    ])
    .unwrap();
    assert_eq!(a.outcome, Outcome::Zero);
    // 重複なし・宣言順（no_candidates が all_denied より前）。
    assert_eq!(
        a.reasons,
        vec![ZeroReason::NoCandidates, ZeroReason::AllDenied]
    );
    assert_eq!(
        a.tags(),
        vec![
            "rag:zero".to_owned(),
            "rag:reason:no_candidates".to_owned(),
            "rag:reason:all_denied".to_owned(),
        ]
    );
    assert!((a.score() - 0.0).abs() < f64::EPSILON);
}

#[test]
fn any_hit_makes_the_answer_a_hit_without_tags() {
    let a = answer_outcome(&[
        rec(0, zero(ZeroReason::NoCandidates)),
        rec(5, Some((Outcome::Hit, None))),
    ])
    .unwrap();
    assert_eq!(a.outcome, Outcome::Hit);
    assert!(a.reasons.is_empty());
    // hit の回答は絞り込みに出ない（rag:zero / rag:low が付かない）。
    assert!(a.tags().is_empty());
    assert!((a.score() - 1.0).abs() < f64::EPSILON);
}

#[test]
fn low_beats_zero_and_keeps_the_reasons_of_non_hit_searches() {
    let a = answer_outcome(&[
        rec(0, zero(ZeroReason::Degraded)),
        rec(1, Some((Outcome::Low, Some(ZeroReason::BelowMinScore)))),
        rec(1, Some((Outcome::Low, None))),
    ])
    .unwrap();
    assert_eq!(a.outcome, Outcome::Low);
    assert_eq!(
        a.reasons,
        vec![ZeroReason::BelowMinScore, ZeroReason::Degraded]
    );
    assert_eq!(
        a.tags(),
        vec![
            "rag:low",
            "rag:reason:below_min_score",
            "rag:reason:degraded"
        ]
    );
    assert!((a.score() - 0.5).abs() < f64::EPSILON);
}

#[test]
fn unclassified_records_are_ignored() {
    let a = answer_outcome(&[rec(3, None), rec(0, zero(ZeroReason::NoReadable))]).unwrap();
    assert_eq!(a.outcome, Outcome::Zero);
    assert_eq!(a.tags(), vec!["rag:zero", "rag:reason:no_readable"]);
}

#[test]
fn tags_are_fixed_vocabulary_only() {
    // 全理由・全結果の組み合わせで、タグが固定の語彙（英小文字・`:`・`_`）だけであること。
    for r in REASON_ORDER {
        for o in [Outcome::Zero, Outcome::Low] {
            let a = AnswerOutcome {
                outcome: o,
                reasons: vec![r],
            };
            for t in a.tags() {
                assert!(
                    t.starts_with("rag:")
                        && t.bytes()
                            .all(|b| b.is_ascii_lowercase() || b == b':' || b == b'_'),
                    "{t}"
                );
            }
        }
    }
}

#[test]
fn the_best_search_wins_regardless_of_order() {
    // hit の後に 0 件の回があっても hit（並びの最後ではなく最良で決める）。
    let a = answer_outcome(&[
        rec(5, Some((Outcome::Hit, None))),
        rec(0, zero(ZeroReason::NoCandidates)),
    ])
    .unwrap();
    assert_eq!(a.outcome, Outcome::Hit);
    let a = answer_outcome(&[
        rec(1, Some((Outcome::Low, None))),
        rec(0, zero(ZeroReason::NoCandidates)),
    ])
    .unwrap();
    assert_eq!(a.outcome, Outcome::Low);
}
