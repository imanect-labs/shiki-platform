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

use unicode_normalization::char::is_combining_mark;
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
/// 一節側の前処理（KMP の失敗関数）は 1 回だけ作り、チャンクは 1 つずつ読む。
/// 1 チャンクあたりの計算量は O(チャンク長)（一節の長さに依らない）で、
/// チャンクをまたいで保持するのは直前のチャンクの照合状態（整数 1 つ）だけ。
pub fn passage_found_in<'a>(passage: &str, chunks: impl Iterator<Item = &'a str>) -> PassageMatch {
    let needle = normalize(passage);
    if needle.is_empty() {
        return PassageMatch::Missing;
    }
    let forward = Kmp::new(needle.clone());
    let backward = Kmp::new(needle.iter().rev().copied().collect());
    let n = needle.len();
    let mut first_split = None;
    // 直前のチャンクの末尾が一節の前半 needle[..k] で終わる最長の k（0 なら無し）。
    let mut prev_k = 0usize;
    for (index, chunk) in chunks.enumerate() {
        let chunk = normalize(chunk);
        let Scan {
            found,
            suffix_prefix,
        } = forward.scan(&chunk);
        if found {
            return PassageMatch::Found { chunk_index: index };
        }
        if first_split.is_none() && prev_k > 0 && starts_with_rest(&backward, &chunk, n, prev_k) {
            first_split = Some(index - 1);
        }
        prev_k = suffix_prefix;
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
/// 分解したことで「カ」が「ガ」（= カ＋結合濁点）の前半に当たらないよう、一致の直後に
/// 結合文字が続く場合は一致とみなさない（[`continues_previous`]）。
fn normalize(s: &str) -> Vec<char> {
    s.nfkd().filter(|c| !c.is_whitespace()).collect()
}

/// 直前の文字と合わせて 1 文字になる文字か（結合文字、ハングルの中声・終声字母）。
///
/// 一致の直後がこれだと、一致は文字の途中で切れている（例: 一節「カ」とチャンク「ガ」）。
fn continues_previous(c: char) -> bool {
    is_combining_mark(c) || ('\u{1160}'..='\u{11FF}').contains(&c)
}

/// 一節（または逆順の一節）の KMP 照合器。失敗関数は一節ごとに 1 回だけ作る。
struct Kmp {
    pattern: Vec<char>,
    /// `fail[i]` = `pattern[..=i]` の真の接頭辞かつ接尾辞である最長の長さ。
    fail: Vec<usize>,
}

/// 1 チャンクを走査した結果。
struct Scan {
    /// 文字の途中で切れていない完全一致があったか。
    found: bool,
    /// チャンクの末尾が `pattern[..k]` で終わる最長の k（k < 一節の長さ）。
    suffix_prefix: usize,
}

impl Kmp {
    fn new(pattern: Vec<char>) -> Self {
        let mut fail = vec![0usize; pattern.len()];
        let mut k = 0;
        for i in 1..pattern.len() {
            while k > 0 && pattern[i] != pattern[k] {
                k = fail[k - 1];
            }
            if pattern[i] == pattern[k] {
                k += 1;
            }
            fail[i] = k;
        }
        Kmp { pattern, fail }
    }

    /// `text` を走査する。完全一致は直後の文字が [`continues_previous`] でないときだけ数える。
    fn scan(&self, text: &[char]) -> Scan {
        let n = self.pattern.len();
        let mut k = 0;
        for (i, &c) in text.iter().enumerate() {
            while k > 0 && c != self.pattern[k] {
                k = self.fail[k - 1];
            }
            if c == self.pattern[k] {
                k += 1;
            }
            if k == n {
                if !text
                    .get(i + 1)
                    .is_some_and(|&next| continues_previous(next))
                {
                    return Scan {
                        found: true,
                        suffix_prefix: 0,
                    };
                }
                k = self.fail[k - 1];
            }
        }
        Scan {
            found: false,
            suffix_prefix: k,
        }
    }

    /// `text` の末尾が `pattern` の接頭辞で終わる最長の長さ（完全一致も含めて n まで）。
    fn scan_suffix(&self, text: &[char]) -> usize {
        let n = self.pattern.len();
        let mut k = 0;
        for &c in text {
            if k == n {
                k = self.fail[k - 1];
            }
            while k > 0 && c != self.pattern[k] {
                k = self.fail[k - 1];
            }
            if c == self.pattern[k] {
                k += 1;
            }
        }
        k
    }
}

/// `tail` の先頭が一節の続き `needle[j..]`（1≤j≤`k`。チャンク間の重なりを許す）で始まり、
/// その直後が文字の途中でないか。`backward` は逆順の一節の照合器。
///
/// 「一節の接尾辞＝`tail` の接頭辞」は、逆順にすると「逆順の一節の接頭辞＝逆順の `tail` の
/// 接尾辞」なので、逆順の `tail` を 1 回走査すれば最長のものが分かる。短いものは失敗関数で辿る。
fn starts_with_rest(backward: &Kmp, tail: &[char], n: usize, k: usize) -> bool {
    let reversed: Vec<char> = tail.iter().rev().copied().collect();
    // 逆順 tail の末尾が逆順一節の何文字目まで一致しているか（= 一節の接尾辞の長さ L）。
    let mut len = backward.scan_suffix(&reversed);
    while len > 0 {
        let j = n - len;
        if j > k {
            return false;
        }
        if j >= 1 && !tail.get(len).is_some_and(|&next| continues_previous(next)) {
            return true;
        }
        len = backward.fail[len - 1];
    }
    false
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
    fn match_must_not_end_inside_a_composed_character() {
        // 分解後の部分一致で「カ」が「ガ」（カ＋結合濁点）に当たらない。
        assert_eq!(check("カ", &["ガ"]), PassageMatch::Missing);
        assert_eq!(check("カス", &["ガス"]), PassageMatch::Missing);
        assert_eq!(
            check("ア カ", &["アガ", "アカ"]),
            PassageMatch::Found { chunk_index: 1 }
        );
        // ハングルも字母に分解されるため、「가」が「각」の前半に当たらない。
        assert_eq!(check("가", &["각"]), PassageMatch::Missing);
        assert_eq!(
            check("가", &["각", "가방"]),
            PassageMatch::Found { chunk_index: 1 }
        );
        // 境界割れでも、続きの直後が結合文字なら割れとみなさない。
        assert_eq!(check("前カ", &["前", "ガ"]), PassageMatch::Missing);
        // 続きのチャンクの途中にある一致が結合文字で潰れていても、先頭の続きは見る。
        assert_eq!(
            check("前カ", &["前", "カ前ガ"]),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
        assert_eq!(
            check("前カ", &["前", "カ後"]),
            PassageMatch::Split {
                first_half_in: 0,
                second_half_in: 1
            }
        );
    }

    #[test]
    fn many_short_chunks_with_long_passage_is_fast() {
        // 一節の前処理は 1 回だけで、チャンクごとの処理はチャンク長に比例する。
        let passage = "あい".repeat(20_000);
        let chunks: Vec<String> = (0..100_000).map(|i| format!("う{i}")).collect();
        let started = std::time::Instant::now();
        assert_eq!(
            passage_found_in(&passage, chunks.iter().map(String::as_str)),
            PassageMatch::Missing
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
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
