use std::collections::HashSet;

use tantivy::tokenizer::{TokenStream, Tokenizer};

/// 抜粋の長さ（文字数）。
const SNIPPET_CHARS: usize = 160;
/// 最初に当たった語の前に付ける文字数。
const LEAD_CHARS: usize = 20;

/// `text` から、検索の語がいちばん多く（種類で数えて）入る辺りを切り出す。改行や続いた空白は 1 つの空白にする。
pub(crate) fn snippet(tokenizer: &mut impl Tokenizer, text: &str, words: &[String]) -> String {
    let words: HashSet<&str> = words.iter().map(String::as_str).collect();
    // 当たった語の (文字の位置, 語)。トークンは前から順に来るので、文字の位置は進めながら数える。
    let mut matches: Vec<(usize, String)> = Vec::new();
    let (mut byte, mut chars) = (0, 0);
    tokenizer.token_stream(text).process(&mut |t| {
        if words.contains(t.text.as_str()) {
            chars += text
                .get(byte..t.offset_from)
                .map_or(0, |s| s.chars().count());
            byte = t.offset_from;
            matches.push((chars, t.text.clone()));
        }
    });
    let kinds_from = |i: usize| {
        let end = matches[i].0 + SNIPPET_CHARS - LEAD_CHARS;
        matches[i..]
            .iter()
            .take_while(|(at, _)| *at < end)
            .map(|(_, w)| w)
            .collect::<HashSet<_>>()
            .len()
    };
    // 同じ数なら前を選ぶ（max_by_key は後ろを返すので、逆順に見る）。
    let start = (0..matches.len())
        .rev()
        .max_by_key(|&i| kinds_from(i))
        .map_or(0, |i| matches[i].0.saturating_sub(LEAD_CHARS));
    let window: String = text.chars().skip(start).take(SNIPPET_CHARS).collect();
    window.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn cut(text: &str, words: &[&str]) -> String {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        snippet(
            &mut ja_tokenizer::SharedJaTokenizer::new().unwrap(),
            text,
            &words,
        )
    }

    #[test]
    fn picks_the_window_with_most_kinds_of_words() {
        let filler = "これは関係のない説明です。".repeat(30);
        let text = format!("売上の話。{filler}売上と\n  在庫を比べる。{filler}");
        let got = cut(&text, &["売上", "在庫"]);
        assert!(got.contains("売上と 在庫を比べる"), "{got}");
        assert!(got.chars().count() <= SNIPPET_CHARS);
    }

    #[test]
    fn falls_back_to_the_beginning() {
        assert_eq!(cut("短い 文章", &["無い"]), "短い 文章");
        assert_eq!(cut("", &["無い"]), "");
    }
}
