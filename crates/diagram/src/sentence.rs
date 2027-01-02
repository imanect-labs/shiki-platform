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

/// 文の形に名前を入れる。例: `{from}が{to}に貸した` → `「甲」が「乙」に貸した`。使えない形なら `None`。
///
/// 名前は「」で囲み、名前と文の中の「」は『』に替える。だから結果の「」は必ず 2 組で、名前に文が書かれて
/// いても、1 組目が始点・2 組目が終点と読める。結果は必ず 1 行。
pub fn fill_sentence(form: &str, from: &str, to: &str) -> Option<String> {
    let form = inner_quotes(&clean(form));
    if !is_form(&form) {
        return None;
    }
    let [before, between, after] = split(&form)?;
    let (from, to) = (quoted(from), quoted(to));
    Some(format!("{before}{from}{between}{to}{after}"))
}

/// 線の上の文の中の印 `{from}`・`{to}` を、その線の始点・終点の箱の名前（「」で囲む）に替える。
///
/// 替えるのは印だけで、何回あってもよく、順も問わない。印の無い「始点」「終点」は、「終点駅」のような語の一部か
/// どうかを文字からは決められないので、変えない。名前に印と同じ字があっても、もう一度替えることは無い。
pub(crate) fn fill_marks(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix(FROM) {
            out.push_str(&quoted(from));
            rest = after;
        } else if let Some(after) = rest.strip_prefix(TO) {
            out.push_str(&quoted(to));
            rest = after;
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}
