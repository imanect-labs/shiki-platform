// 区切りの見本との突き合わせ。ja-tokenizer・rag・desktop-index のテストが `#[path]` で読む（同じ文を全部に通す）。

const GOLDEN: &str = include_str!("segmentation.txt");

/// `segment` は、文を (始まり, 終わり, 語) の並びにする（位置は UTF-8 のバイト数）。
pub(super) fn assert_golden(mut segment: impl FnMut(&str) -> Vec<(usize, usize, String)>) {
    use std::fmt::Write;

    let mut actual = String::new();
    let mut sentences = 0;
    for text in GOLDEN.lines().filter_map(|l| l.strip_prefix("文: ")) {
        sentences += 1;
        writeln!(actual, "文: {text}").unwrap();
        for (from, to, word) in segment(text) {
            writeln!(actual, "{from}-{to} {word}").unwrap();
        }
    }
    assert!(sentences >= 5, "見本の文が読めていない");
    assert_eq!(actual, GOLDEN, "区切りが見本と違う");
}
