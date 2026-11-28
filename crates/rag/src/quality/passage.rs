//! 「期待の一節がどのチャンクにも入っているか」の照合。
//!
//! 評価・診断で「この文は取り込み後のチャンクに残っているか」を確かめる。
//! 解析器（PDF 抽出など）は空白・改行を勝手に入れたり、全角半角を揺らしたりするため、
//! 比べる前に両側を正規化する:
//!
//! 1. 互換分解 NFKD（全角英数・半角カナ・互換文字を寄せる。NFKC と同じ等価で、合成だけしない）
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
/// 空白・改行の違いと、全角半角（NFKC 相当の互換等価）の違いは無視して比べる。
/// 一節を丸ごと含むチャンクがあれば [`PassageMatch::Found`]、隣り合う 2 チャンクの境界で
/// 割れていれば [`PassageMatch::Split`]、どちらでもなければ [`PassageMatch::Missing`]。
///
/// チャンクは 1 つずつ読み、保持するのは直前のチャンクの末尾（一節の長さ未満）だけ。
/// 1 チャンクあたりの計算量は O(チャンク長 + 一節の長さ)。
pub fn passage_found_in<'a>(passage: &str, chunks: impl Iterator<Item = &'a str>) -> PassageMatch {
    let needle = normalize(passage);
    if needle.is_empty() {
        return PassageMatch::Missing;
    }
    let mut first_split = None;
    // 直前のチャンクの末尾 `needle.len() - 1` 文字（境界割れの前半はここに収まる）。
    let mut prev_tail: Option<Vec<char>> = None;
    for (index, chunk) in chunks.enumerate() {
        let chunk = normalize(chunk);
        if contains(&chunk, &needle) {
            return PassageMatch::Found { chunk_index: index };
        }
        if first_split.is_none()
            && prev_tail
                .as_deref()
                .is_some_and(|head| straddles(head, &chunk, &needle))
        {
            first_split = Some(index - 1);
        }
        let keep = chunk.len().saturating_sub(needle.len() - 1);
        prev_tail = Some(chunk[keep..].to_vec());
    }
    first_split.map_or(PassageMatch::Missing, |first_half_in| PassageMatch::Split {
        first_half_in,
        second_half_in: first_half_in + 1,
    })
}

/// 互換分解（NFKD）をかけ、空白文字をすべて取り除いた文字列（文字単位で扱うため `Vec<char>`）。
///
/// NFKC と同じ互換等価で比べるが、合成はしない。合成すると、チャンク境界で
/// 「カ」と結合濁点が別のチャンクに分かれたときに一節の「ガ」と文字単位で揃わなくなるため。
fn normalize(s: &str) -> Vec<char> {
    s.nfkd().filter(|c| !c.is_whitespace()).collect()
}

/// `text` の各位置 i について、`text[i..]` と `pattern` の最長共通接頭辞の長さ。
///
/// Z アルゴリズムで O(|pattern| + |text|)。同じ文字が続く入力でも 2 乗にならない。
fn common_prefix_lengths(pattern: &[char], text: &[char]) -> Vec<usize> {
    // pattern + 区切り（どの文字とも一致しない None）+ text の Z 配列。
    let s: Vec<Option<char>> = pattern
        .iter()
        .copied()
        .map(Some)
        .chain(std::iter::once(None))
        .chain(text.iter().copied().map(Some))
        .collect();
    let mut z = vec![0usize; s.len()];
    let (mut left, mut right) = (0usize, 0usize);
    for i in 1..s.len() {
        let mut len = if i < right {
            z[i - left].min(right - i)
        } else {
            0
        };
        while i + len < s.len() && s[len].is_some() && s[len] == s[i + len] {
            len += 1;
        }
        z[i] = len;
        if i + len > right {
            (left, right) = (i, i + len);
        }
    }
    z.split_off(pattern.len() + 1)
}

fn contains(haystack: &[char], needle: &[char]) -> bool {
    common_prefix_lengths(needle, haystack).contains(&needle.len())
}

/// `head` の末尾が `needle` の前半 `needle[..k]`（k≥1）で終わり、`tail` の先頭が
/// その続き `needle[j..]`（1≤j≤k。チャンク間の重なりを許す）で始まるか。
///
/// 条件を満たす (k, j) があるのは「最長の k」≥「最短の j」のときに限る。
/// 呼び出し前に「どちらのチャンクも一節を丸ごとは含まない」ことを確かめている前提。
fn straddles(head: &[char], tail: &[char], needle: &[char]) -> bool {
    let n = needle.len();
    // head の位置 i から末尾までが needle の接頭辞になっていれば k = head.len() - i。
    let longest_k = common_prefix_lengths(needle, head)
        .iter()
        .enumerate()
        .filter(|&(i, &len)| len == head.len() - i)
        .map(|(i, _)| head.len() - i)
        .filter(|&k| k < n)
        .max();
    let Some(longest_k) = longest_k else {
        return false;
    };
    // needle[j..] が tail の先頭と一致する最短の j（j≥1）。
    let tail_head = &tail[..tail.len().min(n)];
    let shortest_j = common_prefix_lengths(tail_head, needle)
        .iter()
        .enumerate()
        .skip(1)
        .find(|&(j, &len)| len == n - j)
        .map(|(j, _)| j);
    shortest_j.is_some_and(|j| j <= longest_k)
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
    fn combining_mark_split_at_boundary_is_split() {
        // 「カ」と結合濁点（U+3099）が別のチャンクに分かれても、「ガ」の割れとして見つける。
        assert_eq!(
            check("ガス", &["前文カ", "\u{3099}ス後文"]),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
        // 合成済み・分解済み・半角カナの濁点はどれも同じ文字として扱う。
        assert_eq!(
            check("ガス", &["カ\u{3099}ス"]),
            PassageMatch::Found { chunk_index: 0 }
        );
        assert_eq!(
            check("ガス", &["ｶﾞｽ"]),
            PassageMatch::Found { chunk_index: 0 }
        );
    }

    #[test]
    fn found_later_wins_over_earlier_split() {
        assert_eq!(
            check(
                "有効期間は二年間",
                &["有効期間は", "二年間", "有効期間は二年間"]
            ),
            PassageMatch::Found { chunk_index: 2 }
        );
    }

    #[test]
    fn long_repetitive_passage_is_fast() {
        // 同じ文字が続く長い一節でも 1 境界あたり線形で終わる（3 乗だと数十秒かかる長さ）。
        let passage = "あ".repeat(5_000);
        let head = format!("い{}", "あ".repeat(2_500));
        let tail = format!("{}い", "あ".repeat(2_500));
        let started = std::time::Instant::now();
        assert_eq!(
            check(&passage, &[&head, &tail]),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
        let missing_tail = format!("{}い", "あ".repeat(2_499));
        assert_eq!(
            check(&passage, &[&head, &missing_tail]),
            PassageMatch::Missing
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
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
