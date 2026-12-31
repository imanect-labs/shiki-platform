//! 文の中の数字を取り出す（出どころの無い数字を承認の画面で知らせるため）。

use std::collections::BTreeSet;

/// 文に出てくる数字。全角は半角に、桁区切りと頭の 0 は落として、書き方の違いで別の数にしない。
pub(super) fn numbers(text: &str) -> BTreeSet<String> {
    let chars: Vec<char> = text.chars().map(half_width).collect();
    let mut out = BTreeSet::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            at += 1;
            continue;
        }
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
        out.insert(normalize(&found));
    }
    out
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

    /// 読点や版の番号を、1 つの大きな数に読み違えない。
    #[test]
    fn separators_that_are_not_thousands_split_numbers() {
        assert_eq!(found("1,2,3"), ["1", "2", "3"]);
        assert_eq!(found("2.4.1"), ["1", "2.4"]);
        assert!(found("数字なし").is_empty());
    }
}
