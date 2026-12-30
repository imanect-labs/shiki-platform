//! 線を 1 文にする。文の形は AI が線ごとに書き、名前はここで入れる。
//!
//! 文に入る名前は必ず線の始点・終点の箱から取るので、AI が始点と終点を取り違えると文も逆になり
//! （「借りた人」が「貸した人」に貸した）、人が読んで気づける。

use crate::text::{clean, inner_quotes, quoted};

/// 始点の名前が入る所。
pub(crate) const FROM: &str = "{from}";
/// 終点の名前が入る所。
pub(crate) const TO: &str = "{to}";

/// 文の形を、始点の前・間・終点の後に分ける。`{from}` と `{to}` がこの順に 1 回ずつ無ければ `None`。
fn split(form: &str) -> Option<[&str; 3]> {
    let (before, rest) = form.split_once(FROM)?;
    let (between, after) = rest.split_once(TO)?;
    let parts = [before, between, after];
    let extra = parts.iter().any(|p| p.contains(FROM) || p.contains(TO));
    (!extra).then_some(parts)
}

/// 文の形として使えるか。名前のほかに、関係を言う言葉も要る。
pub(crate) fn is_form(form: &str) -> bool {
    split(form).is_some_and(|parts| !quote_match::normalize(&parts.concat()).is_empty())
}

/// データの項目の言葉。
const FROM_WORD: &str = "始点";
const TO_WORD: &str = "終点";

/// 語を作る文字（漢字・カタカナ・英数字）か。ひらがなは、助詞や送り仮名として語を切るとみなす。
fn joins(c: char) -> bool {
    c.is_alphanumeric() && !matches!(c, '\u{3041}'..='\u{309F}')
}

/// `before` の直後で、語が切れるか。
fn cut_before(before: &str) -> bool {
    /// 助詞が無くても、後ろの語とは切れる言葉（時を表す言葉と「兼」）。
    const ENDS: [&str; 15] = [
        "後", "時", "前", "中", "際", "日", "週", "月", "朝", "昼", "夕", "晩", "夜", "回", "兼",
    ];
    /// 上の字で終わっていても、「終点」と 1 つの語になる言葉。
    const NOT: [&str; 3] = ["臨時", "駅前", "途中"];
    !before.chars().next_back().is_some_and(joins)
        || (ENDS.iter().any(|w| before.ends_with(w)) && !NOT.iter().any(|w| before.ends_with(w)))
}

/// `after` の直前で、語が切れるか。
fn cut_after(after: &str) -> bool {
    /// 漢字で始まっても、前の語とは切れる言葉。
    const AND: [&str; 6] = ["及び", "並びに", "又は", "若しくは", "或いは", "兼"];
    /// すぐ後ろで語が切れるときだけ、端を指す言葉（「終点間隔」「終点側面」は別の語）。
    const PLACE: [&str; 3] = ["側", "間", "等"];
    let cut = |rest: &str| !rest.chars().next().is_some_and(joins);
    cut(after)
        || AND.iter().any(|w| after.starts_with(w))
        || PLACE.iter().filter_map(|w| after.strip_prefix(w)).any(cut)
        || [FROM_WORD, TO_WORD]
            .iter()
            .filter_map(|w| after.strip_prefix(w))
            .any(cut_after)
}

/// 文に混ざった「始点」「終点」を、その線の箱の名前（『』で囲む）に置き換える。
///
/// どちらもデータの項目の言葉で、図を読む人には、どの箱のことか分からないため。
///
/// 替えるのは、前後の両方で語が切れているときだけ。ほかの語の一部かもしれない分は、意味を壊さないよう変えない。
/// - 前: 文の始まり、ひらがな・記号・空白の後ろ、または時を表す言葉の後ろ（[`cut_before`]。「確認後終点まで」
///   「処理完了時終点へ」）。ほかの漢字・カタカナ・英数字の後ろは語の一部とみなす（「起終点」「路線終点」
///   「最終点検」「バス終点」）。
/// - 後ろ: 文の終わり、ひらがな・記号・空白の前、またはそこで切れる言葉の前（[`cut_after`]。「終点側へ」
///   「始点及び終点」）。ほかの漢字・カタカナ・英数字の前は語の一部とみなす（「終点駅」「終点間隔」）。
/// - 続けて書いた「始点終点」「終点始点」は、両方を替える。
///
/// 「終点まで運ぶ」のように切れている語は、駅の終点のような意味でも替わる（文だけからは見分けられない）。
pub(crate) fn name_ends(text: &str, from: &str, to: &str) -> String {
    let ends = [(FROM_WORD, from), (TO_WORD, to)];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // `rest` の前にある、まだ替えていない文。
    let mut before = "";
    let mut start = 0;
    while let Some(c) = rest.chars().next() {
        let word = ends
            .iter()
            .find_map(|(word, name)| Some((rest.strip_prefix(word)?, name)))
            .filter(|(after, _)| cut_before(before) && cut_after(after));
        if let Some((after, name)) = word {
            out.extend(["『", &inner_quotes(&clean(name)), "』"]);
            rest = after;
            start = text.len() - rest.len();
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        before = &text[start..text.len() - rest.len()];
    }
    out
}

/// 文の形に名前を入れる。例: `{from}が{to}に貸した` → `「甲」が「乙」に貸した`。使えない形なら `None`。
///
/// 名前は「」で囲み、名前と文の中の「」は『』に替える。だから結果の「」は必ず 2 組で、名前に文が書かれて
/// いても、1 組目が始点・2 組目が終点と読める。結果は必ず 1 行。形に混ざった「始点」「終点」は、名前（『』で囲む）に
/// 置き換える。
pub fn fill_sentence(form: &str, from: &str, to: &str) -> Option<String> {
    let form = inner_quotes(&clean(form));
    if !is_form(&form) {
        return None;
    }
    let [before, between, after] = split(&form)?;
    // 名前を入れる前に分けておく（名前に `{to}` などと書かれていても、形は崩れない）。
    let [before, between, after] = [before, between, after].map(|part| name_ends(part, from, to));
    let (from, to) = (quoted(from), quoted(to));
    Some(format!("{before}{from}{between}{to}{after}"))
}
