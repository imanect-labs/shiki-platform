//! 検索。候補を取る → ロックを放して呼ぶ側に確かめる → 通ったものだけ結果にする。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLockReadGuard};

use tantivy::collector::TopDocs;
use tantivy::query::{Bm25StatisticsProvider, Query};
use tantivy::schema::Field;
use tantivy::{Searcher, TantivyDocument, Term};

use crate::error::{IndexError, Result};
use crate::schema::{self, Candidate};
use crate::snippet::snippet;
use crate::store::OpenIndex;
use crate::types::{
    Excerpt, FolderId, Hit, RelPath, SearchOutcome, SearchRequest, SourceCheck, MAX_HITS,
    MAX_QUERY_CHARS,
};
use crate::Folder;

/// 候補を取り直す回数の上限。確かめを通らない候補ばかりでも、検索が終わらなくならないようにする。
const MAX_PAGES: usize = 10;
/// 1 回に取る候補の下限（少ない件数の検索で、取り直しを減らす）。
const MIN_PAGE: usize = 20;

struct Ranked {
    folder: FolderId,
    score: f32,
    candidate: Candidate,
}

/// `folders` は、許可を確かめてから開いたもの。`outcome` には開けなかったフォルダが入っている。
pub(crate) fn run(
    folders: &[Arc<Folder>],
    request: &SearchRequest<'_>,
    check: &dyn SourceCheck,
    mut outcome: SearchOutcome,
) -> Result<SearchOutcome> {
    if request.query.chars().count() > MAX_QUERY_CHARS {
        return Err(IndexError::TooLarge {
            what: "検索語",
            limit: MAX_QUERY_CHARS,
        });
    }
    let words = schema::query_words(request.target, request.query)?;
    let query = schema::schema().1.query(request.target, &words);
    let (Some(query), 1..) = (query, request.limit) else {
        return Ok(outcome);
    };
    let limit = request.limit.min(MAX_HITS);
    let page = limit.max(MIN_PAGE);
    let mut tokenizer = schema::text_tokenizer()?;
    let mut verdicts: HashMap<(FolderId, RelPath), Option<crate::Digest>> = HashMap::new();
    let mut seen: HashSet<(FolderId, RelPath, Option<u64>)> = HashSet::new();

    outcome.truncated = true;
    'pages: for n in 0..MAX_PAGES {
        let (ranked, last) = candidates(folders, query.as_ref(), n * page, page, &mut outcome);
        for r in ranked {
            let key = (r.folder, r.candidate.path.clone());
            let current = *verdicts
                .entry(key.clone())
                .or_insert_with(|| check.current_digest(r.folder, &r.candidate.path));
            if current != Some(r.candidate.digest) {
                continue;
            }
            // 取り直しの間に索引が変わると、同じ候補がもう一度来ることがある。
            let ordinal = r.candidate.passage.as_ref().map(|p| p.0);
            if !seen.insert((key.0, key.1, ordinal)) {
                continue;
            }
            outcome.hits.push(Hit {
                folder: r.folder,
                path: r.candidate.path,
                digest: r.candidate.digest,
                score: r.score,
                excerpt: r.candidate.passage.map(|(_, location, text)| Excerpt {
                    location,
                    snippet: snippet(&mut tokenizer, &text, &words),
                }),
            });
            if outcome.hits.len() == limit {
                outcome.truncated = false;
                break 'pages;
            }
        }
        if last {
            outcome.truncated = false;
            break;
        }
    }

    // 上の確かめは、代わりの候補を探すためのもの。ほかのファイルを確かめている間に原本が変わることがあるので、
    // 返すと決めたファイルは、ここでもう一度聞く。
    let before = outcome.hits.len();
    let mut latest: HashMap<(FolderId, RelPath), Option<crate::Digest>> = HashMap::new();
    outcome.hits.retain(|h| {
        *latest
            .entry((h.folder, h.path.clone()))
            .or_insert_with(|| check.current_digest(h.folder, &h.path))
            == Some(h.digest)
    });
    // digest を確かめている間に許可が外れた・索引が消えたフォルダの分は返さない。
    let revoked: HashSet<FolderId> = folders
        .iter()
        .filter(|f| f.is_removed() || !check.folder_allowed(f.id))
        .map(|f| f.id)
        .collect();
    outcome.hits.retain(|h| !revoked.contains(&h.folder));
    // 外した分の代わりは探し直さない。呼ぶ側がもう一度検索できるように知らせる。
    outcome.truncated |= outcome.hits.len() < before;
    outcome.unavailable.retain(|(f, _)| !revoked.contains(f));
    Ok(outcome)
}

/// 全フォルダを通した点数の順で、`offset` 番目から `count` 件と、これで最後か。この関数を出たら、索引のロックもファイルも放している。
fn candidates(
    folders: &[Arc<Folder>],
    query: &dyn Query,
    offset: usize,
    count: usize,
    outcome: &mut SearchOutcome,
) -> (Vec<Ranked>, bool) {
    let guards: Vec<RwLockReadGuard<'_, Option<OpenIndex>>> = folders
        .iter()
        .map(|f| f.state.read().unwrap_or_else(PoisonError::into_inner))
        .collect();
    let open: Vec<(&OpenIndex, Searcher)> = guards
        .iter()
        .filter_map(|g| g.as_ref())
        .map(|i| (i, i.reader.searcher()))
        .collect();
    let statistics = Combined(open.iter().map(|(_, s)| s).collect());

    // 1 件多く取り、まだ続きがあるかを見る。
    let mut top = Vec::new();
    for (i, (index, searcher)) in open.iter().enumerate() {
        let collector = TopDocs::with_limit(offset + count + 1);
        match searcher.search_with_statistics_provider(query, &collector, &statistics) {
            Ok(found) => top.extend(found.into_iter().map(|(score, doc)| (score, i, doc))),
            Err(e) => unavailable(
                outcome,
                index.folder,
                IndexError::engine("検索", index.folder)(e),
            ),
        }
    }
    top.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| (a.1, a.2).cmp(&(b.1, b.2)))
    });

    let last = top.len() <= offset + count;
    let mut ranked = Vec::with_capacity(count);
    for (score, i, address) in top.into_iter().skip(offset).take(count) {
        let (index, searcher) = &open[i];
        let candidate = searcher
            .doc::<TantivyDocument>(address)
            .map_err(IndexError::engine("検索", index.folder))
            .and_then(|d| {
                index
                    .fields
                    .read(&d)
                    .ok_or(IndexError::Corrupt(index.folder))
            });
        match candidate {
            Ok(candidate) => ranked.push(Ranked {
                folder: index.folder,
                score,
                candidate,
            }),
            Err(e) => unavailable(outcome, index.folder, e),
        }
    }
    (ranked, last)
}

fn unavailable(outcome: &mut SearchOutcome, folder: FolderId, error: IndexError) {
    if !outcome.unavailable.iter().any(|(f, _)| *f == folder) {
        outcome.unavailable.push((folder, error));
    }
}

/// 点数の計算に使う統計を、探すフォルダ全体で合わせる。フォルダごとに計算すると、語の珍しさの基準が
/// 揃わず、点数を比べられない。
struct Combined<'a>(Vec<&'a Searcher>);

impl Bm25StatisticsProvider for Combined<'_> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        self.0.iter().map(|s| s.total_num_tokens(field)).sum()
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        self.0.iter().map(|s| s.total_num_docs()).sum()
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        self.0
            .iter()
            .map(|s| Bm25StatisticsProvider::doc_freq(*s, term))
            .sum()
    }
}
