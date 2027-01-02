//! 種別の無い旧チェックポイントの作業記録を読み替える。
//!
//! 以前の版は、前のターンの作業記録を利用者メッセージの先頭に本文（[`Block::Text`]）として添えて
//! いた。再開した run を今の版の圧縮と同じに扱えるよう、次を直す。
//!
//! - 本文として入っている作業記録を [`Block::WorkLog`] にする。
//! - 圧縮の要約の「利用者の発言（原文）」に写っている作業記録を外す。
//!
//! 利用者も同じ書式の文を書けるので、文字の並びからは推測しない。再開時に保存済みの会話から
//! 組み直した履歴には、種別の付いた作業記録と、それを添えた発話の組がある。**その組と並びまで
//! 一致したものだけ**を読み替え、確かめられないもの（共有の状態が変わって記録の中身が変わった、
//! 再圧縮で 2 度削られた、利用者が同じ記録の全文を貼っている、など）は利用者の本文として残す。

use llm_gateway::{Block, Message, Role, SUMMARY_MARK};

use crate::agent_observation::split_harness_suffix;
use crate::checkpoint::Checkpoint;
use crate::compaction::USER_VERBATIM_HEADING;

/// 作業記録と、それを添えた発話の本文。
type Pair<'a> = (&'a str, &'a str);

/// 照合の前に比べる先頭の量（違う行の走査を早く打ち切る）。圧縮が残す先頭より短い。
const QUICK_BYTES: usize = 64;

/// `history`（再開時に組み直した履歴）と照合できた作業記録を読み替える。
pub(crate) fn upgrade(cp: &mut Checkpoint, history: &[Message]) {
    let quoted = |log: &str| {
        history
            .iter()
            .filter(|m| m.role == Role::User)
            .flat_map(|m| &m.content)
            .any(|b| matches!(b, Block::Text { text } if text == log))
    };
    let pairs: Vec<Pair<'_>> = history
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.content.windows(2))
        .filter_map(|w| match w {
            [Block::WorkLog { text: log }, Block::Text { text: own }] => {
                Some((log.as_str(), own.as_str()))
            }
            _ => None,
        })
        // 利用者が同じ全文を貼っていると、写しがどちらのものか決められない。
        .filter(|(log, _)| !quoted(log))
        .collect();
    if pairs.is_empty() {
        return;
    }
    for m in cp.messages.iter_mut().filter(|m| m.role == Role::User) {
        type_logs(&mut m.content, &pairs);
        for b in &mut m.content {
            if let Block::Text { text } = b {
                if text.starts_with(SUMMARY_MARK) {
                    drop_logs_from_verbatim(text, &pairs);
                }
            }
        }
    }
}

/// 組と同じ並びの 2 つの本文のうち、作業記録のほうに種別を付ける。
fn type_logs(content: &mut [Block], pairs: &[Pair<'_>]) {
    for i in 1..content.len() {
        let (Block::Text { text: log }, Block::Text { text: own }) = (&content[i - 1], &content[i])
        else {
            continue;
        };
        if pairs.contains(&(log.as_str(), split_harness_suffix(own).0)) {
            content[i - 1] = Block::WorkLog { text: log.clone() };
        }
    }
}

/// 要約の原文の節から、組と同じ並びの項目のうち作業記録のほうを外す。
fn drop_logs_from_verbatim(summary: &mut String, pairs: &[Pair<'_>]) {
    let heading = format!("\n{USER_VERBATIM_HEADING}\n");
    let Some(mut at) = summary.find(&heading).map(|i| i + heading.len()) else {
        return;
    };
    while at < summary.len() {
        if let Some(len) = pairs.iter().find_map(|p| log_item_len(&summary[at..], *p)) {
            summary.replace_range(at..at + len, "");
            continue;
        }
        let Some(next) = summary[at..].find('\n') else {
            break;
        };
        at += next + 1;
    }
}

/// `rest` が「作業記録の項目・それを添えた発話の項目」で始まるなら、作業記録の項目の長さ。
fn log_item_len(rest: &str, (log, own): Pair<'_>) -> Option<usize> {
    let item = rest.strip_prefix("- ")?;
    let log_len = copied_len(item, log)?;
    let next = item[log_len..].strip_prefix("\n- ")?;
    let after = next[copied_len(next, own)?..].strip_prefix('\n')?;
    // 発話の項目がそこで終わっている（長い別の発言の一部と一致しただけではない）。
    (after.is_empty() || after.starts_with("- ") || after.starts_with('\n'))
        .then_some("- ".len() + log_len + 1)
}

/// `s` が `original` の写し（中ほどを削ったもの・[`crate::compaction::shorten_middle`] を含む）で
/// 始まるなら、写しの長さ。削った量まで合うときだけ写しとみなす。
fn copied_len(s: &str, original: &str) -> Option<usize> {
    const OPEN: &str = "\n…（中略 ";
    const CLOSE: &str = " バイト）…\n";
    let quick = s.len().min(original.len()).min(QUICK_BYTES);
    if s.as_bytes()[..quick] != original.as_bytes()[..quick] {
        return None;
    }
    let (mut i, mut j) = (0, 0);
    loop {
        let (rest, left) = (s.get(i..)?, original.get(j..)?);
        if rest.starts_with(left) {
            return Some(i + left.len());
        }
        let cut = rest.find(OPEN)?;
        if !left.starts_with(&rest[..cut]) {
            return None;
        }
        let (bytes, _) = rest[cut + OPEN.len()..].split_once(CLOSE)?;
        j = j
            .checked_add(cut)?
            .checked_add(bytes.parse::<usize>().ok()?)?;
        i += cut + OPEN.len() + bytes.len() + CLOSE.len();
    }
}

#[cfg(test)]
#[path = "work_log_upgrade_tests.rs"]
mod tests;
