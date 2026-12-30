//! 名前・文の文字の整え。1 文・エラー文が 1 行のまま崩れず、見えない文字で読み手を惑わせないようにする。

/// 見えないまま表示の順や中身を変える文字（取り除く）。双方向の制御文字・幅の無い文字・タグ文字など。
///
/// 絵文字や一部の言語の表記に要る接合子（U+200C・U+200D）と異体字の指定は残す。タグ文字は、読み手に見えない
/// 指示文を隠せるので残さない（地域の旗の絵文字は、ただの黒い旗になる）。
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{00AD}'
            | '\u{200B}'
            | '\u{2060}'..='\u{2064}'
            | '\u{206A}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// 見えない文字を除き、制御文字・改行を含む空白の並びを 1 つの空白に直し、両端の空白を落とす。
///
/// 1 文字だけの普通の空白（全角の空白を含む）はそのまま残す。結果が元より長くなることは無い。
pub(crate) fn clean(s: &str) -> String {
    let is_gap = |c: char| c.is_whitespace() || c.is_control();
    let mut out = String::with_capacity(s.len());
    let mut gap: Option<char> = None;
    for c in s.chars().filter(|&c| !is_hidden(c)) {
        if is_gap(c) {
            let single = gap.is_none() && !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}');
            gap = Some(if single { c } else { ' ' });
            continue;
        }
        if let Some(space) = gap.take() {
            if !out.is_empty() {
                out.push(space);
            }
        }
        out.push(c);
    }
    out
}

/// 見える文字が 1 つも無いか（空白と、単独では見えない文字だけの名前は空とみなす）。
pub(crate) fn is_blank(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace()
            || c.is_control()
            || is_hidden(c)
            || matches!(
                c,
                '\u{034F}'
                    | '\u{115F}'
                    | '\u{1160}'
                    | '\u{17B4}'..='\u{17B5}'
                    | '\u{180B}'..='\u{180F}'
                    | '\u{200C}'
                    | '\u{200D}'
                    | '\u{2800}'
                    | '\u{3164}'
                    | '\u{FE00}'..='\u{FE0F}'
                    | '\u{FFA0}'
                    | '\u{1D173}'..='\u{1D17A}'
                    | '\u{E0100}'..='\u{E01EF}'
            )
    })
}

/// ID を並べる順。短い順、同じ長さなら文字の順（`n2` が `n10` より先になる）。
pub(crate) fn id_order(id: &str) -> (usize, &str) {
    (id.len(), id)
}

/// 箱・線・枠の ID に使える文字だけか。見た目が同じ別の ID を作らせないため、半角の英数字と `_` `-` に絞る
/// （スキーマの `pattern` と同じ規則）。
pub(crate) fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// 中の「」を『』に替える（外側の「」と見分けられるようにする）。
pub(crate) fn inner_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '「' | '｢' => '『',
            '」' | '｣' => '』',
            c => c,
        })
        .collect()
}

/// 名前を「」で囲む。
pub(crate) fn quoted(name: &str) -> String {
    format!("「{}」", inner_quotes(&clean(name)))
}

/// エラー文に載せる形（1 行・短く・「」で囲む）。
pub(crate) fn shown(s: &str) -> String {
    format!("「{}」", shortened(s))
}

/// 1 行に整えて 40 文字で切る。
pub(crate) fn shortened(s: &str) -> String {
    const MAX: usize = 40;
    let line = inner_quotes(&clean(s));
    if line.chars().count() <= MAX {
        return line;
    }
    line.chars().take(MAX).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn control_characters_and_newlines_become_one_space() {
        assert_eq!(clean("  阿部\r\n\t涼\u{0}"), "阿部 涼");
        assert_eq!(clean("阿部\u{2028}涼\u{85}"), "阿部 涼");
        assert_eq!(clean("阿部\u{3000}涼"), "阿部\u{3000}涼");
        assert_eq!(clean("a  b"), "a b");
    }

    #[test]
    fn hidden_characters_are_removed_but_emoji_joiners_stay() {
        assert_eq!(clean("\u{202E}阿\u{200B}部\u{2069}\u{E0041}"), "阿部");
        assert_eq!(clean("👨\u{200D}👩"), "👨\u{200D}👩");
        assert!(is_blank("\u{200D}\u{3164} \u{202E}\n"));
        assert!(is_blank("\u{2800}\u{17B4}\u{1D173}"));
        assert!(!is_blank("ー"));
    }

    #[test]
    fn shown_text_is_short_and_keeps_the_outer_quotes_unique() {
        assert_eq!(shown("「甲｣\n"), "「『甲』」");
        assert_eq!(shown(&"あ".repeat(41)), format!("「{}…」", "あ".repeat(40)));
    }

    proptest! {
        #[test]
        fn cleaned_text_is_one_line_never_longer_and_stable(s in any::<String>()) {
            let once = clean(&s);
            let broken = once
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'));
            prop_assert!(!broken, "{:?}", once);
            prop_assert!(once.chars().count() <= s.chars().count());
            prop_assert_eq!(clean(&once), once);
        }
    }
}
