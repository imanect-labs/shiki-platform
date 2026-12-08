//! 検索結果のゼロ件・少数件を、理由付きで 1 つに分類する（観測用・振る舞いは変えない）。
//!
//! 入力は [`SearchDebug`]（各段の件数）と結果件数・要求 `top_k`・最上位の関連度だけ。検索の
//! 結果・順位には一切関与しない純関数で、メトリクス・span のラベルに使う固定文字列を返す
//! （クエリ本文・チャンク本文・ファイル名は入力にも出力にも含まない）。
//!
//! `AllDenied` は「読めない一致文書がある」ことを示すため、運用者向けの観測にだけ使う。
//! 利用者に返す結果・回答文脈は `NoCandidates` のときと同じでなければならない。

use crate::search_types::{Relevance, SearchDebug};

/// 検索 1 回の結果の大分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// 要求件数を満たし、最上位の関連度も低くない。
    Hit,
    /// 0 件。
    Zero,
    /// 1 件以上だが、要求件数に届かない、または最上位の関連度が低い。
    Low,
}

impl Outcome {
    /// メトリクス・span の属性に使う固定文字列。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Hit => "hit",
            Outcome::Zero => "zero",
            Outcome::Low => "low",
        }
    }
}

/// ゼロ件・少数件になった理由（検索のどの段で候補が尽きたか）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroReason {
    /// 可読集合（またはスコープの交差）が空で、探す範囲が無かった。
    NoReadable,
    /// 索引に一致する候補が無かった（dense も keyword も 0 件）。
    NoCandidates,
    /// 候補はあったが、すべて post-filter（OpenFGA）で落ちた。運用者向けだけに出す。
    AllDenied,
    /// post-filter は通ったが、実体（node）が削除済み・別 org でハイドレーションで落ちた。
    StaleIndex,
    /// reranker のスコアが設定の下限（`min_rerank_score`）未満で落ちた。
    BelowMinScore,
    /// dense を使うモードなのにクエリ埋め込みが得られず、keyword だけで検索した。
    Degraded,
}

impl ZeroReason {
    /// 全部の理由（語彙の照合・保存先の CHECK との突き合わせ用）。
    pub const ALL: [ZeroReason; 6] = [
        ZeroReason::NoReadable,
        ZeroReason::NoCandidates,
        ZeroReason::AllDenied,
        ZeroReason::StaleIndex,
        ZeroReason::BelowMinScore,
        ZeroReason::Degraded,
    ];

    /// メトリクス・span の属性に使う固定文字列。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ZeroReason::NoReadable => "no_readable",
            ZeroReason::NoCandidates => "no_candidates",
            ZeroReason::AllDenied => "all_denied",
            ZeroReason::StaleIndex => "stale_index",
            ZeroReason::BelowMinScore => "below_min_score",
            ZeroReason::Degraded => "degraded",
        }
    }
}

/// 分類結果。`reason` は `Hit` では常に `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchOutcome {
    pub outcome: Outcome,
    pub reason: Option<ZeroReason>,
}

/// 検索 1 回を分類する。
///
/// - outcome: 0 件 = `Zero`／1 件以上で「件数 < `top_k`」または「最上位の関連度が `Low`」=
///   `Low`／それ以外 = `Hit`。
/// - `Zero` の理由は次の順で最初に当たったもの: `Degraded` → `NoReadable` → `NoCandidates` →
///   `AllDenied` → `StaleIndex`（post-filter 通過分が rerank に 1 件も届かず、落ちたのが
///   hydrate だけ）→ `BelowMinScore`。どれにも当たらない（post-filter 後の上限スコープの再検証で
///   全部外れた）ときは `NoCandidates`（範囲内に候補が無かった）。
/// - `Low` の理由は、`Degraded` が優先、次に件数を最も削った段（同数なら上の順で前の段）。
///   件数は満たしていて関連度だけが低い場合、削った段は無いので `None`。
#[must_use]
pub fn classify(
    debug: &SearchDebug,
    results: usize,
    top_k: usize,
    top_relevance: Option<Relevance>,
) -> SearchOutcome {
    let short = results < top_k;
    let weak = top_relevance == Some(Relevance::Low);
    if results > 0 && !short && !weak {
        return SearchOutcome {
            outcome: Outcome::Hit,
            reason: None,
        };
    }
    if results == 0 {
        return SearchOutcome {
            outcome: Outcome::Zero,
            reason: Some(zero_reason(debug)),
        };
    }
    let reason = if debug.embedding_degraded {
        Some(ZeroReason::Degraded)
    } else if short {
        Some(largest_cut(debug, top_k))
    } else {
        None
    };
    SearchOutcome {
        outcome: Outcome::Low,
        reason,
    }
}

/// 0 件の理由（判定順の最初に当たったもの）。
fn zero_reason(d: &SearchDebug) -> ZeroReason {
    let passed = d.fused.saturating_sub(d.authz_denied_chunks);
    if d.embedding_degraded {
        ZeroReason::Degraded
    } else if d.scope_empty || (d.prefilter_mode == "tags" && d.readable_tags == 0) {
        ZeroReason::NoReadable
    } else if d.dense_hits + d.keyword_hits == 0 {
        ZeroReason::NoCandidates
    } else if d.fused > 0 && passed == 0 {
        ZeroReason::AllDenied
    } else if passed > 0 && d.reranked == 0 && d.hydrate_dropped > 0 && d.scope_dropped == 0 {
        // post-filter を通った候補がどれも rerank に届かず、落ちたのが hydrate だけ。
        // 「通過数 <= hydrate 落ち」では判定しない: 最終 hydrate の前にプールを
        // `rerank_pool.max(top_k)` へ切り詰めるので、切り詰めで外れた分が分母に残る。
        // スコープの再検証で落ちた分が混ざるなら、全落ちの原因は hydrate だけではない。
        ZeroReason::StaleIndex
    } else if d.reranked > 0 && d.below_min_score >= d.reranked {
        ZeroReason::BelowMinScore
    } else {
        ZeroReason::NoCandidates
    }
}

/// 少数件のとき、件数を最も削った段。候補そのものの不足は `top_k - fused` 件の削りとみなす。
fn largest_cut(d: &SearchDebug, top_k: usize) -> ZeroReason {
    let shortage = u32::try_from(top_k)
        .unwrap_or(u32::MAX)
        .saturating_sub(d.fused);
    let cuts = [
        (ZeroReason::NoCandidates, shortage),
        (ZeroReason::AllDenied, d.authz_denied_chunks),
        (ZeroReason::StaleIndex, d.hydrate_dropped),
        (ZeroReason::BelowMinScore, d.below_min_score),
    ];
    // 同数なら前の段を採る（`max_by_key` は同値で後を返すので、逆順から探す）。
    cuts.iter()
        .rev()
        .max_by_key(|(_, n)| *n)
        .map_or(ZeroReason::NoCandidates, |(r, _)| *r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debug() -> SearchDebug {
        SearchDebug {
            prefilter_mode: "tags".into(),
            readable_tags: 3,
            ..SearchDebug::default()
        }
    }

    fn zero(d: &SearchDebug) -> Option<ZeroReason> {
        let o = classify(d, 0, 5, None);
        assert_eq!(o.outcome, Outcome::Zero);
        o.reason
    }

    #[test]
    fn zero_reasons_follow_the_fixed_order() {
        // 表: (状況, 期待する理由)
        let cases: Vec<(SearchDebug, ZeroReason)> = vec![
            (
                SearchDebug {
                    scope_empty: true,
                    ..debug()
                },
                ZeroReason::NoReadable,
            ),
            (
                SearchDebug {
                    readable_tags: 0,
                    ..debug()
                },
                ZeroReason::NoReadable,
            ),
            (debug(), ZeroReason::NoCandidates),
            (
                SearchDebug {
                    dense_hits: 4,
                    keyword_hits: 2,
                    fused: 5,
                    authz_denied_chunks: 5,
                    ..debug()
                },
                ZeroReason::AllDenied,
            ),
            (
                SearchDebug {
                    dense_hits: 4,
                    fused: 4,
                    authz_denied_chunks: 1,
                    hydrate_dropped: 3,
                    ..debug()
                },
                ZeroReason::StaleIndex,
            ),
            (
                SearchDebug {
                    dense_hits: 4,
                    fused: 4,
                    reranked: 4,
                    below_min_score: 4,
                    ..debug()
                },
                ZeroReason::BelowMinScore,
            ),
            (
                SearchDebug {
                    embedding_degraded: true,
                    scope_empty: true,
                    ..debug()
                },
                ZeroReason::Degraded,
            ),
        ];
        for (d, want) in cases {
            assert_eq!(zero(&d), Some(want), "{d:?}");
        }
    }

    #[test]
    fn stale_index_ignores_candidates_cut_by_pool_truncation() {
        // 認可済み 64 件をプール 32 件へ切り詰め、その 32 件が最終 hydrate で全部落ちた。
        let d = SearchDebug {
            dense_hits: 64,
            fused: 64,
            hydrate_dropped: 32,
            ..debug()
        };
        assert_eq!(zero(&d), Some(ZeroReason::StaleIndex));
    }

    #[test]
    fn mixed_hydrate_and_scope_drops_are_not_stale_index() {
        // 一部は hydrate で、残りはスコープの再検証で落ちた → hydrate だけの全落ちではない。
        let d = SearchDebug {
            dense_hits: 4,
            fused: 4,
            hydrate_dropped: 1,
            scope_dropped: 3,
            ..debug()
        };
        assert_eq!(zero(&d), Some(ZeroReason::NoCandidates));
    }

    #[test]
    fn tenant_only_with_no_tags_is_not_no_readable() {
        // 縮退時は readable_tags を pre-filter に使わないので、0 でも「読める範囲が無い」ではない。
        let d = SearchDebug {
            prefilter_mode: "tenant_only".into(),
            readable_tags: 0,
            ..SearchDebug::default()
        };
        assert_eq!(zero(&d), Some(ZeroReason::NoCandidates));
    }

    #[test]
    fn zero_without_any_stage_cut_falls_back_to_no_candidates() {
        // post-filter・hydrate は通ったが、上限スコープの再検証で全部外れた。
        let d = SearchDebug {
            dense_hits: 2,
            fused: 2,
            scope_dropped: 2,
            ..debug()
        };
        assert_eq!(zero(&d), Some(ZeroReason::NoCandidates));
    }

    #[test]
    fn outcome_boundaries_are_fixed() {
        let d = debug();
        let o = |n, rel| classify(&d, n, 5, rel).outcome;
        assert_eq!(o(0, None), Outcome::Zero);
        assert_eq!(o(4, Some(Relevance::High)), Outcome::Low, "top_k 未満");
        assert_eq!(o(5, Some(Relevance::High)), Outcome::Hit, "top_k ちょうど");
        assert_eq!(o(5, Some(Relevance::Medium)), Outcome::Hit, "中帯は hit");
        assert_eq!(o(5, Some(Relevance::Low)), Outcome::Low, "最上位が低帯");
        assert_eq!(o(6, Some(Relevance::High)), Outcome::Hit);
        assert_eq!(classify(&d, 5, 5, Some(Relevance::High)).reason, None);
    }

    #[test]
    fn low_reason_is_the_stage_that_cut_most() {
        let base = SearchDebug {
            dense_hits: 10,
            fused: 10,
            ..debug()
        };
        let low = |d: &SearchDebug| {
            let o = classify(d, 2, 5, Some(Relevance::High));
            assert_eq!(o.outcome, Outcome::Low);
            o.reason
        };
        let denied = SearchDebug {
            authz_denied_chunks: 6,
            hydrate_dropped: 1,
            below_min_score: 1,
            ..base.clone()
        };
        assert_eq!(low(&denied), Some(ZeroReason::AllDenied));
        let stale = SearchDebug {
            authz_denied_chunks: 1,
            hydrate_dropped: 7,
            ..base.clone()
        };
        assert_eq!(low(&stale), Some(ZeroReason::StaleIndex));
        let cut = SearchDebug {
            below_min_score: 3,
            ..base.clone()
        };
        assert_eq!(low(&cut), Some(ZeroReason::BelowMinScore));
        // 候補自体が少ない（fused 2 < top_k 5）。
        let few = SearchDebug {
            dense_hits: 2,
            fused: 2,
            ..debug()
        };
        assert_eq!(low(&few), Some(ZeroReason::NoCandidates));
        // 同数なら前の段。
        let tie = SearchDebug {
            authz_denied_chunks: 3,
            hydrate_dropped: 3,
            ..base.clone()
        };
        assert_eq!(low(&tie), Some(ZeroReason::AllDenied));
        // 縮退は件数の削りより優先。
        let degraded = SearchDebug {
            embedding_degraded: true,
            ..denied
        };
        assert_eq!(low(&degraded), Some(ZeroReason::Degraded));
    }

    #[test]
    fn low_by_relevance_only_has_no_cut_stage() {
        let o = classify(&debug(), 5, 5, Some(Relevance::Low));
        assert_eq!(o.outcome, Outcome::Low);
        assert_eq!(o.reason, None);
        let degraded = SearchDebug {
            embedding_degraded: true,
            ..debug()
        };
        let o = classify(&degraded, 5, 5, Some(Relevance::Low));
        assert_eq!(o.reason, Some(ZeroReason::Degraded));
    }

    #[test]
    fn labels_are_fixed_strings() {
        let all = [
            (ZeroReason::NoReadable, "no_readable"),
            (ZeroReason::NoCandidates, "no_candidates"),
            (ZeroReason::AllDenied, "all_denied"),
            (ZeroReason::StaleIndex, "stale_index"),
            (ZeroReason::BelowMinScore, "below_min_score"),
            (ZeroReason::Degraded, "degraded"),
        ];
        for (r, s) in all {
            assert_eq!(r.as_str(), s);
        }
        assert_eq!(Outcome::Hit.as_str(), "hit");
        assert_eq!(Outcome::Zero.as_str(), "zero");
        assert_eq!(Outcome::Low.as_str(), "low");
    }
}
