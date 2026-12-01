//! 回答単位の検索の記録と、取りこぼし（suspected miss）の判定。
//!
//! 👎 を押されない「検索したのに役立たなかった」回答を運用側から見えるようにするための部品。
//! 1 回答のあいだに走った社内文書検索（エージェントの `doc_search`・古典 RAG の事前検索）を、
//! 1 回ごとに**数と ID だけ**で [`RetrievalRecorder`] へ足し、回答の完了後に
//! [`judge`] で本文に出た引用と突き合わせて取りこぼしの疑いを判定する。
//!
//! - 残すのはヒット数・最上位の関連度の段階・返したチャンク ID・理由だけ。質問・検索語・
//!   チャンク本文の欄は型に持たない（メトリクス・span・テーブルへ本文が漏れる経路を作らない）。
//! - 記録器を付けなければ検索の振る舞いは何も変わらない（観測テキスト・引用は同じ）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use rag::{Relevance, SearchResult};
use serde::{Deserialize, Serialize};

use crate::tool::Citation;

/// 検索 1 回の要約（数と ID だけ。検索語・本文は持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRecord {
    /// ヒット数（post-filter 後に返した件数）。
    pub hits: u32,
    /// 返した結果のうち最も高い関連度の段階。0 件なら None。
    pub top_relevance: Option<Relevance>,
    /// 返したチャンクの ID（返した順）。
    pub chunk_ids: Vec<String>,
    /// 0 件・少数件・関連度が低い回の理由（`rag::search_outcome::ZeroReason` の語彙。`rag.search`
    /// span の `rag.search.reason` と同じ分類）。要求を満たした回と、分類しない経路（検索を
    /// 経ない読み直し）は None。`all_denied` を含み得るので運用者向けの記録にだけ使う。
    pub reason: Option<String>,
    /// 検索 1 回の結果の分類（`rag.search.results` と同じ・[`rag::SearchOutcome`]）。分類できない
    /// 経路（検索を経ない読み直し）は None。回答単位の Langfuse の印（[`crate::retrieval_outcome`]）
    /// だけに使い、テーブル（`answer_retrieval_signal`）には書かない（直列化しない）。
    #[serde(skip)]
    pub outcome: Option<rag::SearchOutcome>,
}

impl SearchRecord {
    /// 検索結果から要約を作る（本文・ファイル名・検索語は写さない）。
    #[must_use]
    pub fn from_results(results: &[SearchResult]) -> Self {
        SearchRecord {
            hits: u32::try_from(results.len()).unwrap_or(u32::MAX),
            top_relevance: results.iter().map(|r| r.relevance).min_by_key(|r| rank(*r)),
            chunk_ids: results.iter().map(|r| r.chunk_id.to_string()).collect(),
            reason: None,
            outcome: None,
        }
    }

    /// 検索 1 回の結果の分類を添える（[`rag::SearchService::outcome_of`] の値）。理由（`reason`・
    /// テーブルに書く）も同じ分類から埋める。
    #[must_use]
    pub fn with_outcome(mut self, outcome: rag::SearchOutcome) -> Self {
        self.outcome = Some(outcome);
        self.reason = outcome.reason.map(|r| r.as_str().to_string());
        self
    }
}

/// 関連度の順位（小さいほど高い）。
fn rank(r: Relevance) -> u8 {
    match r {
        Relevance::High => 0,
        Relevance::Medium => 1,
        Relevance::Low => 2,
    }
}

/// 回答 1 件ぶんの検索の記録器。`Arc` で検索の経路（ツール・古典注入）と回答の完了処理とで共有する。
///
/// 「何回目の検索か」は**開始した順**で決める。並列に走った検索は完了順が入れ替わるので、
/// 開始時に [`RetrievalRecorder::begin`] で枠を取り、終わったら [`SearchSlot::finish`] で埋める。
/// 埋まらなかった枠（検索の失敗）は記録に出さない。
#[derive(Debug, Default)]
pub struct RetrievalRecorder {
    searches: Mutex<Vec<Option<SearchRecord>>>,
}

/// 開始した検索の枠（[`RetrievalRecorder::begin`] が返す）。
#[derive(Debug)]
#[must_use = "検索が終わったら finish で埋める"]
pub struct SearchSlot<'a> {
    recorder: &'a RetrievalRecorder,
    index: usize,
}

impl SearchSlot<'_> {
    /// 開始時に取った枠へ検索 1 回の要約を入れる。
    pub fn finish(self, record: SearchRecord) {
        if let Some(slot) = self
            .recorder
            .searches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(self.index)
        {
            *slot = Some(record);
        }
    }
}

impl RetrievalRecorder {
    /// 共有用の空の記録器。
    #[must_use]
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 検索の開始を記録し、何回目かを確定した枠を返す（並列でも開始順になる）。
    pub fn begin(&self) -> SearchSlot<'_> {
        let mut searches = self.searches.lock().unwrap_or_else(PoisonError::into_inner);
        searches.push(None);
        SearchSlot {
            recorder: self,
            index: searches.len() - 1,
        }
    }

    /// 終わった検索 1 回の要約を足す（並列に走らない経路用。呼ばれた順に何回目かが決まる）。
    pub fn push(&self, record: SearchRecord) {
        self.searches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Some(record));
    }

    /// これまでの記録（開始した順。失敗して埋まらなかった検索は除く）。
    #[must_use]
    pub fn searches(&self) -> Vec<SearchRecord> {
        self.searches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

/// 取りこぼしの疑いの理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissReason {
    /// 検索した全回がヒット 0 件。
    ZeroHits,
    /// ヒットはあったが、社内文書の引用が 0 件。
    UnusedHits,
    /// 2 回以上検索し、1 回目の結果が引用されなかった。
    ReSearched,
    /// ヒットのあった回の最上位が全部「低」。
    LowRelevance,
}

impl MissReason {
    /// メトリクスのラベル・span 属性に使う名前。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MissReason::ZeroHits => "zero_hits",
            MissReason::UnusedHits => "unused_hits",
            MissReason::ReSearched => "re_searched",
            MissReason::LowRelevance => "low_relevance",
        }
    }
}

/// 回答 1 件の判定結果（数・何回目か・理由だけ）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalVerdict {
    /// 検索した回数。
    pub search_count: u32,
    /// 回ごとのヒット数（検索した順）。
    pub hits_per_search: Vec<u32>,
    /// 本文に出た社内文書の引用の数（重複しないチャンク数）。
    pub cited: u32,
    /// 引用されたチャンクを返した回（1 起点・昇順）。
    pub cited_searches: Vec<u32>,
    /// 取りこぼしの疑いがあるか（`reasons` が空でない）。
    pub suspected_miss: bool,
    /// 当てはまった理由（[`MissReason`] の宣言順）。
    pub reasons: Vec<MissReason>,
}

/// 記録と「回答本文に出た引用のチャンク ID」から取りこぼしの疑いを判定する。
///
/// 検索していない回答（記録が空）は判定の対象外で None を返す。`cited_chunk_ids` は社内文書の
/// 引用（[`cited_chunk_ids`] がウェブの引用を除いたもの）で、記録に無いチャンク（サブエージェントや
/// 記録器を付けていない経路の検索で得た文書）も引用として数える（`unused_hits` を誤って立てない）。
/// 何回目の検索が引用されたか（`cited_searches`）は記録にあるチャンクだけで決まる。
#[must_use]
pub fn judge<S: AsRef<str>>(
    searches: &[SearchRecord],
    cited_chunk_ids: &[S],
) -> Option<RetrievalVerdict> {
    if searches.is_empty() {
        return None;
    }
    let cited_set: HashSet<&str> = cited_chunk_ids.iter().map(AsRef::as_ref).collect();
    let cited_searches: Vec<u32> = (1u32..)
        .zip(searches)
        .filter(|(_, s)| s.chunk_ids.iter().any(|id| cited_set.contains(id.as_str())))
        .map(|(n, _)| n)
        .collect();
    let hit_searches: Vec<&SearchRecord> = searches.iter().filter(|s| s.hits > 0).collect();

    let mut reasons = Vec::new();
    if hit_searches.is_empty() {
        reasons.push(MissReason::ZeroHits);
    } else if cited_set.is_empty() {
        reasons.push(MissReason::UnusedHits);
    }
    if searches.len() >= 2 && cited_searches.first() != Some(&1) {
        reasons.push(MissReason::ReSearched);
    }
    if !hit_searches.is_empty()
        && hit_searches
            .iter()
            .all(|s| s.top_relevance == Some(Relevance::Low))
    {
        reasons.push(MissReason::LowRelevance);
    }

    Some(RetrievalVerdict {
        search_count: u32::try_from(searches.len()).unwrap_or(u32::MAX),
        hits_per_search: searches.iter().map(|s| s.hits).collect(),
        cited: u32::try_from(cited_set.len()).unwrap_or(u32::MAX),
        cited_searches,
        suspected_miss: !reasons.is_empty(),
        reasons,
    })
}

/// 回答本文に出た `[n]` から、引用された社内文書のチャンク ID を引く（`[n]` → cite_id → chunk_id）。
///
/// 対応する引用が無い番号と、ウェブの引用は除く。コード（` ``` ` で囲んだブロックと
/// `` ` `` で囲んだインライン）の中の `[n]`（配列の添字など）は引用として数えない。
/// 結果は本文に初めて出た順で重複しない。
#[must_use]
pub fn cited_chunk_ids(answer: &str, citations: &[Citation]) -> Vec<String> {
    let by_id: HashMap<u32, &str> = citations
        .iter()
        .filter(|c| c.cite_id > 0 && c.web.is_none())
        .map(|c| (c.cite_id, c.chunk_id.as_str()))
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for prose in prose_segments(answer) {
        collect_markers(prose, &by_id, &mut seen, &mut out);
    }
    out
}

/// 本文のうちコードの外側の断片。画面の引用表示（`web/src/lib/citation.ts` の `splitByCode`）と
/// 同じ規則で分ける: 行頭（字下げ可）の ` ``` ` / `~~~`（3 個以上）から同じ並び以上の閉じ行までを
/// フェンス（閉じていなければ末尾まで）、同じ数のバッククォートで閉じた 1 行内の範囲を
/// インラインコードとする。
fn prose_segments(answer: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for line in answer.split('\n') {
        // CRLF の改行でも行末の \r を本文・閉じ行の判定に残さない。
        let line = line.strip_suffix('\r').unwrap_or(line);
        let t = line.trim_start_matches([' ', '\t']);
        if let Some(open) = fence {
            let ch = open.as_bytes()[0];
            let run = t.bytes().take_while(|b| *b == ch).count();
            if run >= open.len() && t[run..].trim_matches([' ', '\t']).is_empty() {
                fence = None;
            }
            continue;
        }
        let run_of = |c: u8| t.bytes().take_while(|b| *b == c).count();
        let (bt, tl) = (run_of(b'`'), run_of(b'~'));
        if bt >= 3 || tl >= 3 {
            fence = Some(&t[..bt.max(tl)]);
            continue;
        }
        split_inline_code(line, &mut out);
    }
    out
}

/// 1 行をインラインコードの外側の断片に分ける（CommonMark のコードスパン）。
///
/// n 個のバッククォートの並びで開き、次に現れる**ちょうど n 個**の並びで閉じる（中に長さの違う
/// バッククォートの並びがあってもよい: ``a`b`` は 1 つのコード）。閉じが無い並びは本文のまま。
fn split_inline_code<'a>(line: &'a str, out: &mut Vec<&'a str>) {
    let bytes = line.as_bytes();
    let run_at = |i: usize| bytes[i..].iter().take_while(|b| **b == b'`').count();
    let mut prose_from = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let n = run_at(i);
        let body = i + n;
        // 開きと同じ長さの並びを探す（長さの違う並びは中身として飛ばす）。
        let mut j = body;
        let mut close = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let m = run_at(j);
                if m == n {
                    close = Some(j);
                    break;
                }
                j += m;
            } else {
                j += 1;
            }
        }
        match close {
            Some(c) if c > body => {
                out.push(&line[prose_from..i]);
                i = c + n;
                prose_from = i;
            }
            _ => i = body,
        }
    }
    out.push(&line[prose_from..]);
}

/// 断片の中の引用マーカーを引用のチャンク ID へ写して足す。
///
/// 画面と同じく、連続した `[n]` / `[Hn]` の並びを 1 まとまりとし、Markdown リンクの一部は
/// 除く: 直前が `]` / `!`（`[本文][1]`・`![1](x)`）、直後が `(` / `[` / `:`（`[1](url)`・
/// `[1][ref]`・`[1]: url`）の並びは引用ではない。`[Hn]` はヘルプの引用なので数えない。
fn collect_markers<'a>(
    text: &str,
    by_id: &HashMap<u32, &'a str>,
    seen: &mut HashSet<&'a str>,
    out: &mut Vec<String>,
) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'[' || (i > 0 && matches!(bytes[i - 1], b']' | b'!')) {
            i += 1;
            continue;
        }
        let mut ns = Vec::new();
        let mut j = i;
        while let Some((n, len)) = marker_at(&text[j..]) {
            ns.extend(n);
            j += len;
        }
        if j == i {
            i += 1;
            continue;
        }
        if !matches!(bytes.get(j), Some(b'(' | b'[' | b':')) {
            for n in ns {
                if let Some(chunk) = by_id.get(&n) {
                    if seen.insert(*chunk) {
                        out.push((*chunk).to_string());
                    }
                }
            }
        }
        i = j;
    }
}

/// 先頭の `[n]`（番号を返す）か `[Hn]`（None を返す）と、その長さ。
fn marker_at(s: &str) -> Option<(Option<u32>, usize)> {
    let rest = s.strip_prefix('[')?;
    let (help, rest) = match rest.strip_prefix('H') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || !rest[digits..].starts_with(']') {
        return None;
    }
    let n = if help {
        None
    } else {
        rest[..digits].parse().ok()
    };
    Some((n, 1 + usize::from(help) + digits + 1))
}

#[cfg(test)]
#[path = "retrieval_signal_tests.rs"]
mod tests;
