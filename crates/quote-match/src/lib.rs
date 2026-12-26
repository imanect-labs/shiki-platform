//! 引用の照合の規則: どこまでの表記の違いを「同じ文」とみなすかの単一定義。
//!
//! - [`normalize`] — 照合用の正規化。空白・約物・括弧を落とし、全角英数を半角へ寄せる。ただし数値の意味を
//!   持つ記号（小数点・符号・`%`）は数字に接していれば残す（「+3.2%」と「32%」を同じにしない）。
//! - [`Normalized`] — 同じ正規化の結果に、各文字が原文のどこから来たかを添えたもの。抜き書きが原文に
//!   現れる位置を返す（[`Normalized::find_all`]）。

use std::ops::Range;

use unicode_normalization::char::{canonical_combining_class, decompose_compatible};
use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization as _};

/// 照合用の正規化。空白・約物・括弧を落とし、全角英数記号を半角へ、英字を小文字へ寄せる。
/// 数字に接した `.` `+` `-` `%` は残し、数字に挟まれた `,` は落とす（桁区切り）。
pub fn normalize(text: &str) -> String {
    // NFKC で全角英数・半角カナ・康熙部首（PDF 抽出に混ざる ⼊ ⽇ など）を通常の字形へ寄せる。
    let chars: Vec<char> = text.nfkc().map(fold).collect();
    kept(&chars).map(|(_, c)| c).collect()
}

/// 正規化した文字列と、その各文字が原文のどの範囲から来たか。
///
/// 文字列は [`normalize`] の結果と必ず同じ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalized {
    text: String,
    /// `text` の文字（バイトではない）ごとの、原文のバイト範囲。始点・終点とも減らない。
    spans: Vec<Range<usize>>,
}

impl Normalized {
    pub fn new(source: &str) -> Self {
        let mut folded = Folded::with_capacity(source.len());
        for segment in segments(source) {
            folded.push(source, &segment);
        }
        folded.finish()
    }

    /// [`Self::new`] と同じ結果を、`budget` 文字の範囲で作る。足りなければ途中でやめて `None` を返す。
    ///
    /// 数えるのは、割って NFKC をかける区切りごとの、前と後の多い方の文字数（後で落とす空白・約物も含む）で、
    /// 使った分を `budget` から引く。互換文字は 1 文字が十数文字に広がるので、原文の長さではメモリを抑えられない。
    /// 結果は 1 文字あたり約 20 バイトを持ち、作る間はその数倍を使う。`None` のときは `budget` を 0 にする。
    pub fn new_within(source: &str, budget: &mut usize) -> Option<Self> {
        let mut left = std::mem::take(budget);
        let mut folded = Folded::with_capacity(source.len().min(left));
        for segment in segments(source) {
            // 結合文字が続く長い区切りは NFKC が全体を抱えるので、かける前にも見る。
            let before = source[segment.clone()]
                .chars()
                .take(left.saturating_add(1))
                .count();
            if before > left {
                return None;
            }
            let after = folded.push(source, &segment);
            left = left.checked_sub(before.max(after))?;
        }
        *budget = left;
        Some(folded.finish())
    }

    /// 正規化した文字列。
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// [`Self::as_str`] の文字ごとの、原文のバイト範囲（文字の途中は指さない）。
    ///
    /// 1 文字が複数文字になったとき（`㍿` → `株式会社`）は、どの文字も元の 1 文字の範囲を指す。
    /// 複数文字が合わさったとき（`ｶ` `ﾞ` → `ガ`）は、合わさった文字全体の範囲を指す。
    pub fn spans(&self) -> &[Range<usize>] {
        &self.spans
    }

    /// 抜き書きが原文に現れる位置（バイト範囲）を、前から順に全部返す。無ければ空。
    ///
    /// 数え方は [`Self::find_iter`]。出現が多くなり得るときは、そちらで必要な分だけ取る。
    pub fn find_all(&self, excerpt: &str) -> Vec<Range<usize>> {
        self.find_iter(excerpt).collect()
    }

    /// 抜き書きが原文に現れる位置（バイト範囲）を、前から順に 1 つずつ返す。
    ///
    /// - 範囲は、一致した最初の文字から最後の文字まで。間の空白・約物は含み、両端の外側の約物は含まない。
    /// - **重なる出現も別々に返す**（「はははは」の中の「ははは」は 2 か所）。ただし原文の範囲が同じになる
    ///   もの（`⑪` → `11` の中の「1」）は 1 つにまとめる。
    /// - 正規化して空になる抜き書き（空白・約物だけ）は「見つからない」とする。
    /// - 部分文字列の照合なので、語や数値の途中にも一致する（「3.2%」は「13.2%」の中にも見つかる）。
    pub fn find_iter<'a>(&'a self, excerpt: &str) -> impl Iterator<Item = Range<usize>> + 'a {
        let needle: Vec<char> = normalize(excerpt).chars().collect();
        // KMP 法。重なる出現も、同じ文字が続く長い原文でも、長さの和に比例する時間で拾う。
        let borders = borders(&needle);
        let mut matched = 0;
        let mut last: Option<Range<usize>> = None;
        // 探すものが無ければ原文を走査しない。
        let text = if needle.is_empty() { "" } else { &self.text };
        text.chars().enumerate().filter_map(move |(i, c)| {
            while matched > 0 && (matched == needle.len() || needle[matched] != c) {
                matched = borders[matched - 1];
            }
            if needle[matched] == c {
                matched += 1;
            }
            if matched < needle.len() {
                return None;
            }
            let span = self.spans[i + 1 - matched].start..self.spans[i].end;
            if last.as_ref() == Some(&span) {
                return None;
            }
            last = Some(span.clone());
            Some(span)
        })
    }
}

/// 正規化の途中: NFKC と [`fold`] を済ませた文字と、それぞれの原文の範囲。
struct Folded {
    chars: Vec<char>,
    origins: Vec<Range<usize>>,
}

impl Folded {
    fn with_capacity(chars: usize) -> Self {
        Folded {
            chars: Vec::with_capacity(chars),
            origins: Vec::with_capacity(chars),
        }
    }

    /// 区切り 1 つを足し、足した文字数を返す。
    fn push(&mut self, source: &str, segment: &Range<usize>) -> usize {
        let start = self.chars.len();
        for c in source[segment.clone()].nfkc() {
            self.chars.push(fold(c));
            self.origins.push(segment.clone());
        }
        self.chars.len() - start
    }

    fn finish(self) -> Normalized {
        let (mut spans, mut text): (Vec<_>, String) = kept(&self.chars)
            .map(|(i, c)| (self.origins[i].clone(), c))
            .unzip();
        spans.shrink_to_fit();
        text.shrink_to_fit();
        Normalized { text, spans }
    }
}

/// KMP 法の表: `needle[..=i]` の、先頭と末尾に共通して現れる最長の部分（全体は除く）の長さ。
fn borders(needle: &[char]) -> Vec<usize> {
    let mut table = vec![0; needle.len()];
    let mut len = 0;
    for i in 1..needle.len() {
        while len > 0 && needle[i] != needle[len] {
            len = table[len - 1];
        }
        if needle[i] == needle[len] {
            len += 1;
        }
        table[i] = len;
    }
    table
}

/// 原文を、別々に NFKC をかけてつないでも全体にかけた結果と同じになる最小の区切りに割る。
///
/// 1 文字ずつ NFKC をかけると合成（`ｶ` `ﾞ` → `ガ`）の分だけ結果が変わるので、割ってよい所でだけ割る。
fn segments(source: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut starts = source
        .char_indices()
        .filter(|&(i, c)| i == 0 || starts_segment(c))
        .map(|(i, _)| i)
        .peekable();
    std::iter::from_fn(move || {
        let start = starts.next()?;
        Some(start..starts.peek().copied().unwrap_or(source.len()))
    })
}

/// 前の文字と並べ替えも合成もされない文字か（この文字の前で割ってよいか）。
///
/// 分解した先頭が、結合クラス 0（並べ替えはここを越えない）で、直前の文字と合成されることも無ければ、
/// 以降の文字も先頭に遮られて前には届かない。
fn starts_segment(c: char) -> bool {
    if c.is_ascii() {
        return true;
    }
    let mut first = None;
    decompose_compatible(c, |d| {
        first.get_or_insert(d);
    });
    let first = first.unwrap_or(c);
    canonical_combining_class(first) == 0
        && is_nfc_quick(std::iter::once(first)) == IsNormalized::Yes
}

/// NFKC と [`fold`] を済ませた文字の並びから、照合に使う文字を（元の番号, 寄せた文字）で返す。
fn kept(chars: &[char]) -> impl Iterator<Item = (usize, char)> + '_ {
    let digit_at = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(char::is_ascii_digit)
    };
    chars.iter().enumerate().filter_map(move |(i, &c)| {
        let prev = i.checked_sub(1);
        let next = Some(i + 1);
        let numeric = match c {
            '.' => digit_at(prev) && digit_at(next),
            '+' | '-' => digit_at(next),
            '%' => digit_at(prev),
            _ => false,
        };
        let ignored = c.is_whitespace()
            || c.is_ascii_punctuation()
            || is_cjk_punct(c)
            || matches!(c, '\u{200B}'..='\u{200D}' | '\u{FEFF}');
        (numeric || !ignored).then(|| (i, c.to_ascii_lowercase()))
    })
}

/// 1 文字の表記ゆれを寄せる（全角 ASCII → 半角・ダッシュ類 → `-`）。
fn fold(c: char) -> char {
    match c as u32 {
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        0x3000 => ' ',
        0x2212 | 0x2010 | 0x2011 | 0x2013 | 0xFE63 => '-',
        _ => c,
    }
}

/// 照合で無視する和文の約物・括弧（書き手ごとに揺れる）。長音符「ー」は文字なので含めない。
fn is_cjk_punct(c: char) -> bool {
    matches!(
        c,
        '、' | '。'
            | '・'
            | '…'
            | '‥'
            | '「'
            | '」'
            | '『'
            | '』'
            | '（'
            | '）'
            | '【'
            | '】'
            | '〔'
            | '〕'
            | '〈'
            | '〉'
            | '《'
            | '》'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '―'
            | '—'
            | '〜'
            | '～'
            | '｜'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// 見つかった位置を、原文から切り出した文字列で返す。
    fn found<'a>(source: &'a str, excerpt: &str) -> Vec<&'a str> {
        Normalized::new(source)
            .find_all(excerpt)
            .into_iter()
            .map(|r| &source[r])
            .collect()
    }

    #[test]
    fn normalize_folds_width_case_punctuation_but_keeps_long_vowel() {
        assert_eq!(normalize("ＡＢＣ　１２３、「x/y」"), "abc123xy");
        assert_eq!(normalize("データ"), "データ");
        assert_eq!(normalize("−3.5％"), "-3.5%");
    }

    #[test]
    fn located_excerpt_keeps_the_original_notation() {
        let source = "報告: 「市場規模は、１兆\n2000億円に 達した。」と述べた";
        assert_eq!(
            found(source, "市場規模は1兆2000億円に達した"),
            vec!["市場規模は、１兆\n2000億円に 達した"]
        );
        assert_eq!(found("ＡＢＣ社の売上", "abc社"), vec!["ＡＢＣ社"]);
        // 抜き書きの側だけが揺れていても同じ。
        assert_eq!(
            found("売上は12000円", "「売上は １２,０００円」"),
            vec!["売上は12000円"]
        );
    }

    #[test]
    fn every_occurrence_is_returned_in_order() {
        let source = "延長できる。原則は、延長 できる";
        assert_eq!(
            Normalized::new(source).find_all("延長できる"),
            vec![0..15, 30..46]
        );
        assert_eq!(found(source, "短縮できる"), Vec::<&str>::new());
        assert_eq!(found("", "延長"), Vec::<&str>::new());
    }

    #[test]
    fn overlapping_occurrences_are_returned_separately() {
        assert_eq!(
            Normalized::new("はははは").find_all("ははは"),
            vec![0..9, 3..12]
        );
        // 途中まで一致してからやり直す探し方。
        assert_eq!(
            Normalized::new("aabaaabaaab").find_all("aabaaab"),
            vec![0..7, 4..11]
        );
    }

    #[test]
    fn excerpt_without_letters_is_not_found() {
        for excerpt in ["", "　\n", "、。「」", "%"] {
            assert_eq!(
                found("、。「」 %本文", excerpt),
                Vec::<&str>::new(),
                "{excerpt:?}"
            );
        }
    }

    #[test]
    fn composed_and_expanded_characters_point_at_whole_originals() {
        // 複数文字 → 1 文字（半角カナ＋濁点・結合文字・ハングル字母）。
        assert_eq!(found("前ｶﾞｲﾄﾞ後", "ガイド"), vec!["ｶﾞｲﾄﾞ"]);
        assert_eq!(found("cafe\u{301}!", "é"), vec!["e\u{301}"]);
        assert_eq!(
            found("\u{1112}\u{1161}\u{11AB}글", "한"),
            vec!["\u{1112}\u{1161}\u{11AB}"]
        );
        // 1 文字 → 複数文字（合字・組文字）。一部だけ一致しても元の 1 文字を指す。
        assert_eq!(found("㍿山田", "株式会社山田"), vec!["㍿山田"]);
        assert_eq!(found("㍿山田", "会社"), vec!["㍿"]);
        assert_eq!(found("oﬃce", "office"), vec!["oﬃce"]);
        // 同じ範囲になる出現は 1 つにまとめる。
        assert_eq!(found("⑪番", "1"), vec!["⑪"]);
        // 絵文字（ZWJ でつないだもの）の後ろでも位置がずれない。
        assert_eq!(
            found("👨\u{200D}👩\u{200D}👧と家族", "と家族"),
            vec!["と家族"]
        );
    }

    #[test]
    fn budget_counts_expanded_characters_and_stops_without_a_result() {
        // U+FDFA は 3 バイトの 1 文字が、空白を含む 18 文字に広がる。
        let mut budget = 40;
        let n = Normalized::new_within("\u{FDFA}\u{FDFA}", &mut budget);
        assert_eq!(n, Some(Normalized::new("\u{FDFA}\u{FDFA}")));
        assert_eq!(budget, 4);
        assert_eq!(Normalized::new_within("\u{FDFA}", &mut budget), None);
        assert_eq!(budget, 0);
        // ちょうど使い切るのは範囲内。落とす空白も数える。
        let mut budget = 3;
        assert!(Normalized::new_within("a b", &mut budget).is_some());
        assert_eq!(budget, 0);
        assert!(Normalized::new_within("", &mut budget).is_some());
        assert_eq!(Normalized::new_within("a", &mut budget), None);
        // 結合文字だけが続く、割れない長い区切り。
        let marks = "\u{301}".repeat(1000);
        assert_eq!(Normalized::new_within(&marks, &mut 999), None);
        assert!(Normalized::new_within(&marks, &mut 1000).is_some());
        assert!(Normalized::new_within("a", &mut usize::MAX.clone()).is_some());
    }

    #[test]
    fn numbers_keep_sign_decimal_point_and_percent() {
        assert_eq!(found("前年比３．２％増", "3.2%"), vec!["３．２％"]);
        assert_eq!(found("前年比3.2%増", "32%"), Vec::<&str>::new());
        assert_eq!(found("前年比32%増", "3.2%"), Vec::<&str>::new());
        assert_eq!(found("前年比-3.2%増", "+3.2%"), Vec::<&str>::new());
    }

    /// 合成・並べ替え・展開・数値の規則にかかる文字を多めに混ぜた文字列。
    fn tricky_text() -> impl Strategy<Value = String> {
        let tricky: Vec<char> = "ｶﾊﾞﾟガか\u{3099}\u{309A}e\u{301}\u{323}\u{345}\u{1112}\u{1161}\u{11AB}한\
            ﾡￂ㍿ﬃ㌔⑪½⼊👨👩\u{200D}\u{FE0F}\u{1F3FD}🇯🇵\u{958}\u{93C}\u{F73}\u{344}ﷺ3２.．,+-−%％ 　\n、。「A"
            .chars()
            .collect();
        proptest::collection::vec(
            prop_oneof![4 => proptest::sample::select(tricky), 1 => any::<char>()],
            0..40,
        )
        .prop_map(String::from_iter)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn positions_stay_on_characters_and_text_matches_normalize(source in tricky_text()) {
            let n = Normalized::new(&source);
            prop_assert_eq!(n.as_str(), normalize(&source));
            prop_assert_eq!(n.spans().len(), n.as_str().chars().count());
            // 範囲内で作った結果は同じで、文字数ちょうどの予算で足り、1 文字でも少なければ作らない。
            let size = segments(&source)
                .map(|r| source[r.clone()].chars().count().max(source[r].nfkc().count()))
                .sum::<usize>();
            let mut budget = size;
            let within = Normalized::new_within(&source, &mut budget);
            prop_assert_eq!(within.as_ref(), Some(&n));
            prop_assert_eq!(budget, 0);
            if let Some(mut short) = size.checked_sub(1) {
                prop_assert_eq!(Normalized::new_within(&source, &mut short), None);
            }
            for (span, c) in n.spans().iter().zip(n.as_str().chars()) {
                // 範囲が文字の途中なら get が None になる。切り出した所にその文字がある。
                let piece = source.get(span.clone());
                prop_assert!(
                    piece.is_some_and(|p| p.nfkc().any(|d| fold(d).to_ascii_lowercase() == c)),
                    "{:?} {:?}", span, c
                );
            }
            prop_assert!(n
                .spans()
                .windows(2)
                .all(|w| w[0].start <= w[1].start && w[0].end <= w[1].end));
        }

        #[test]
        fn find_all_agrees_with_checking_every_position(
            source in "[aｂbガ、㍿⑪1]{0,30}",
            excerpt in "[abガ1]{0,3}",
        ) {
            let n = Normalized::new(&source);
            let hay: Vec<char> = n.as_str().chars().collect();
            let needle: Vec<char> = normalize(&excerpt).chars().collect();
            let mut expected: Vec<Range<usize>> = Vec::new();
            if !needle.is_empty() {
                for (i, w) in hay.windows(needle.len()).enumerate() {
                    if w == needle {
                        expected.push(n.spans()[i].start..n.spans()[i + needle.len() - 1].end);
                    }
                }
            }
            expected.dedup();
            prop_assert_eq!(n.find_all(&excerpt), expected);
        }
    }

    /// 前の文字と合成・並べ替えされ得る文字の見落としが無いことを、全部の文字で確かめる
    /// （これより上の面に合成・分解する文字は無い）。
    #[test]
    fn every_character_is_split_safely_after_composable_ones() {
        for c in '\0'..='\u{2FFFF}' {
            // 半角カナ・ラテン文字＋結合文字・ハングル（LV）・デーヴァナーガリーの後ろに置く。
            let source = format!("ｶ{c}a\u{301}{c}\u{AC00}{c}\u{928}{c}\u{3099}");
            let joined: String = segments(&source).flat_map(|r| source[r].nfkc()).collect();
            assert!(joined.chars().eq(source.nfkc()), "{c:?}");
        }
    }
}
