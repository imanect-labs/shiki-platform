//! 文の中の数字を取り出す（出どころの無い数字を承認の画面で知らせるため）。

use std::collections::BTreeSet;

/// 文に出てくる数字。全角は半角に、桁区切りと頭の 0 は落として、書き方の違いで別の数にしない。
/// 負の数は `-` を付けて、正の数と分ける。
pub(super) fn numbers(text: &str) -> BTreeSet<String> {
    let chars: Vec<char> = text.chars().map(half_width).collect();
    let mut out = BTreeSet::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let negative = is_negative(&chars[..at]);
        let mut found = String::new();
        while at < chars.len() {
            let digit_next = chars.get(at + 1).is_some_and(char::is_ascii_digit);
            match chars[at] {
                c if c.is_ascii_digit() => found.push(c),
                ',' if digit_next && is_thousands(&chars[at + 1..]) => {}
                '.' if digit_next && !found.contains('.') => found.push('.'),
                _ => break,
            }
            at += 1;
        }
        let number = normalize(&found);
        out.insert(if negative && number != "0" {
            format!("-{number}")
        } else {
            number
        });
    }
    out
}

/// 数字の前の字が負号か。「10-20」「10時-11時」「A-1」のような、区切りや範囲の横棒は数えない。
fn is_negative(before: &[char]) -> bool {
    match before.split_last() {
        Some(('▲' | '△', _)) => true,
        Some(('-', rest)) => !rest
            .iter()
            .rev()
            .take(3)
            .any(|c| c.is_ascii_alphanumeric() || *c == '-'),
        _ => before.ends_with(&['マ', 'イ', 'ナ', 'ス']),
    }
}

/// 桁区切りの後ろか（3 桁の数字が続き、その次が数字でない）。
fn is_thousands(rest: &[char]) -> bool {
    rest.iter().take_while(|c| c.is_ascii_digit()).count() == 3
}

fn half_width(c: char) -> char {
    match c {
        '０'..='９' => char::from_u32(u32::from(c) - 0xFEE0).unwrap_or(c),
        '，' => ',',
        '．' => '.',
        '－' | '−' => '-',
        other => other,
    }
}

fn normalize(raw: &str) -> String {
    let (int, frac) = raw.split_once('.').unwrap_or((raw, ""));
    let int = int.trim_start_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        int.to_string()
    } else {
        format!("{int}.{frac}")
    }
}

#[cfg(test)]
mod tests {
    use super::numbers;

    fn found(text: &str) -> Vec<String> {
        numbers(text).into_iter().collect()
    }

    #[test]
    fn writes_the_same_number_the_same_way() {
        assert_eq!(found("１，２００円"), ["1200"]);
        assert_eq!(found("1,200円と1200円"), ["1200"]);
        assert_eq!(found("01月05日 09:30"), ["1", "30", "5", "9"]);
        assert_eq!(found("3.50倍と3.5倍"), ["3.5"]);
        assert_eq!(found("0件"), ["0"]);
    }

    #[test]
    fn negative_numbers_are_not_the_same_as_positive_ones() {
        for text in [
            "前年比-5%",
            "前年比 −5%",
            "－５％",
            "▲5%",
            "△5",
            "マイナス5度",
        ] {
            assert_eq!(found(text), ["-5"], "{text}");
        }
        assert_eq!(found("前年比5%増、先月は-5%"), ["-5", "5"]);
        assert_eq!(found("-0件"), ["0"]);
    }

    #[test]
    fn hyphens_between_things_are_not_minus_signs() {
        assert_eq!(found("10-20名"), ["10", "20"]);
        assert_eq!(found("10時-11時"), ["10", "11"]);
        assert_eq!(found("2027-01-23"), ["1", "2027", "23"]);
        assert_eq!(found("A-1 会議室"), ["1"]);
    }

    /// 読点や版の番号を、1 つの大きな数に読み違えない。
    #[test]
    fn separators_that_are_not_thousands_split_numbers() {
        assert_eq!(found("1,2,3"), ["1", "2", "3"]);
        assert_eq!(found("2.4.1"), ["1", "2.4"]);
        assert!(found("数字なし").is_empty());
    }
}
