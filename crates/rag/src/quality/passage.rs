//! 「期待の一節がどのチャンクにも入っているか」の照合。
//!
//! 評価・診断で「この文は取り込み後のチャンクに残っているか」を確かめる。
//! 解析器（PDF 抽出など）は空白・改行を勝手に入れたり、全角半角を揺らしたりするため、
//! 比べる前に両側を正規化する:
//!
//! 1. NFKC（全角英数・半角カナ・互換文字を寄せる。全角空白は半角空白になる）
//! 2. 空白文字（改行・タブ・全角空白を含む）をすべて取り除く
//!
//! 日本語は語の間に空白を置かないため、空白を「1 個に畳む」ではなく「取り除く」で比べる。

use unicode_normalization::UnicodeNormalization;

/// 照合の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassageMatch {
    /// 一節をそのまま含むチャンクがある（最初に見つかった添字）。
    Found {
        /// 一節を含む最初のチャンクの添字（イテレータの順で 0 始まり）。
        chunk_index: usize,
    },
    /// 一節が隣り合う 2 つのチャンクの境界で割れている。
    ///
    /// `first_half_in` の末尾が一節の前半で終わり、`second_half_in`（= `first_half_in + 1`）
    /// の先頭が一節の残りで始まる（重なりがあってもよい）。
    Split {
        /// 一節の前半を末尾に持つチャンクの添字。
        first_half_in: usize,
        /// 一節の後半を先頭に持つチャンクの添字。
        second_half_in: usize,
    },
    /// どのチャンクにも入っていない（解析・チャンク分割で失われた）。
    ///
    /// 正規化後に空になる一節（空白だけ等）もここに入れる。評価データの不備を
    /// 「見つかった」で隠さないため。3 つ以上のチャンクにまたがる一節もここに入る。
    Missing,
}

/// 期待の一節 `passage` が `chunks`（チャンク本文を並び順に）のどれかに入っているかを調べる。
///
/// 空白・改行の違いと、全角半角（NFKC）の違いは無視して比べる。
/// 一節を丸ごと含むチャンクがあれば [`PassageMatch::Found`]、隣り合う 2 チャンクの境界で
/// 割れていれば [`PassageMatch::Split`]、どちらでもなければ [`PassageMatch::Missing`]。
pub fn passage_found_in<'a>(passage: &str, chunks: impl Iterator<Item = &'a str>) -> PassageMatch {
    let needle = normalize(passage);
    if needle.is_empty() {
        return PassageMatch::Missing;
    }
    let chunks: Vec<Vec<char>> = chunks.map(normalize).collect();

    if let Some(chunk_index) = chunks.iter().position(|c| contains(c, &needle)) {
        return PassageMatch::Found { chunk_index };
    }
    chunks
        .windows(2)
        .position(|pair| straddles(&pair[0], &pair[1], &needle))
        .map_or(PassageMatch::Missing, |first_half_in| PassageMatch::Split {
            first_half_in,
            second_half_in: first_half_in + 1,
        })
}

/// NFKC をかけ、空白文字をすべて取り除いた文字列（文字単位で扱うため `Vec<char>`）。
fn normalize(s: &str) -> Vec<char> {
    s.nfkc().filter(|c| !c.is_whitespace()).collect()
}

fn contains(haystack: &[char], needle: &[char]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// `head` の末尾が `needle` の前半 `needle[..k]`（k≥1）で終わり、`tail` の先頭が
/// その続き `needle[j..]`（j≤k。チャンク間の重なりを許す）で始まるか。
///
/// 呼び出し前に「どちらのチャンクも一節を丸ごとは含まない」ことを確かめている前提。
fn straddles(head: &[char], tail: &[char], needle: &[char]) -> bool {
    (1..needle.len())
        .filter(|&k| head.ends_with(&needle[..k]))
        .any(|k| (1..=k).any(|j| tail.starts_with(&needle[j..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(passage: &str, chunks: &[&str]) -> PassageMatch {
        passage_found_in(passage, chunks.iter().copied())
    }

    #[test]
    fn exact_match_reports_first_chunk_containing_it() {
        let chunks = [
            "前置き",
            "契約期間は一年とする。",
            "契約期間は一年とする。再掲",
        ];
        assert_eq!(
            check("契約期間は一年とする。", &chunks),
            PassageMatch::Found { chunk_index: 1 }
        );
    }

    #[test]
    fn whitespace_and_newline_differences_are_ignored() {
        let chunks = ["第3条\n契約期間は\n一年と する。", "別の段落"];
        assert_eq!(
            check("第3条 契約期間は一年とする。", &chunks),
            PassageMatch::Found { chunk_index: 0 }
        );
        // 英文の語間の空白・タブ・CRLF の違いも無視する。
        assert_eq!(
            check("total  amount\tdue", &["The total\r\namount due is 10."]),
            PassageMatch::Found { chunk_index: 0 }
        );
    }

    #[test]
    fn fullwidth_and_halfwidth_differences_are_ignored() {
        // 全角英数・全角空白・半角カナを NFKC で寄せる。
        let chunks = ["売上はＡＢＣ　２０２４年度で", "ｶﾀｶﾅの表記"];
        assert_eq!(
            check("売上はABC 2024年度", &chunks),
            PassageMatch::Found { chunk_index: 0 }
        );
        assert_eq!(
            check("カタカナ", &chunks),
            PassageMatch::Found { chunk_index: 1 }
        );
    }

    #[test]
    fn passage_across_chunk_boundary_is_split() {
        let chunks = ["序文。本契約の有効期間は", "二年間とする。以下略", "付録"];
        assert_eq!(
            check("本契約の有効期間は二年間とする。", &chunks),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
    }

    #[test]
    fn split_tolerates_overlap_and_normalization() {
        // 次のチャンクが前のチャンクの末尾を重ねて持つ場合も境界割れとみなす。
        let chunks = ["前文 本契約の有効\n期間は", "期間は　二年間とする。"];
        assert_eq!(
            check("本契約の有効期間は二年間とする。", &chunks),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
    }

    #[test]
    fn split_reports_the_boundary_further_down() {
        let chunks = ["無関係", "表の前半 合計", "金額 100 円", "末尾"];
        assert_eq!(
            check("合計金額100円", &chunks),
            PassageMatch::Split {
                first_half_in: 1,
                second_half_in: 2
            }
        );
    }

    #[test]
    fn passage_absent_everywhere_is_missing() {
        let chunks = ["第1条 目的", "第2条 定義"];
        assert_eq!(check("第3条 契約期間", &chunks), PassageMatch::Missing);
    }

    #[test]
    fn halves_in_non_adjacent_or_wrong_position_are_missing() {
        // 前半・後半がどこかにあっても、隣り合う境界で繋がっていなければ失われたとみなす。
        assert_eq!(
            check("有効期間は二年間", &["有効期間は", "無関係", "二年間"]),
            PassageMatch::Missing
        );
        assert_eq!(
            check("有効期間は二年間", &["有効期間は。続き", "二年間"]),
            PassageMatch::Missing
        );
        assert_eq!(
            check("有効期間は二年間", &["有効期間は", "前に何か二年間"]),
            PassageMatch::Missing
        );
        // 順序が逆（後半が前のチャンク）も割れではない。
        assert_eq!(
            check("有効期間は二年間", &["二年間", "有効期間は"]),
            PassageMatch::Missing
        );
    }

    #[test]
    fn passage_spanning_three_chunks_is_missing() {
        assert_eq!(check("ABCDEF", &["AB", "CD", "EF"]), PassageMatch::Missing);
    }

    #[test]
    fn empty_inputs_are_missing() {
        assert_eq!(check(" \n　", &["何か"]), PassageMatch::Missing);
        assert_eq!(check("", &["何か"]), PassageMatch::Missing);
        assert_eq!(check("何か", &[]), PassageMatch::Missing);
    }

    #[test]
    fn single_character_passage_found_or_missing() {
        assert_eq!(check("ａ", &["xa"]), PassageMatch::Found { chunk_index: 0 });
        assert_eq!(check("z", &["xa", "yb"]), PassageMatch::Missing);
    }
}
