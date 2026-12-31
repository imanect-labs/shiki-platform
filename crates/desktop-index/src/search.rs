//! 検索。候補を取る → ロックを放して呼ぶ側に確かめる → 通ったものだけ結果にする。

use std::cell::{Cell, RefCell};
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
    collect(folders, request, check, &mut outcome)?;
    // 当たりが無い・語が無いときも、開けなかったフォルダのエラーは返すので、必ず通す。
    drop_revoked(folders, check, &mut outcome);
    Ok(outcome)
}

/// 当たりを集める。返す直前の digest の確かめまで済ませる。
fn collect(
    folders: &[Arc<Folder>],
    request: &SearchRequest<'_>,
    check: &dyn SourceCheck,
    outcome: &mut SearchOutcome,
) -> Result<()> {
    if request.query.chars().count() > MAX_QUERY_CHARS {
        return Err(IndexError::TooLarge {
            what: "検索語",
            limit: MAX_QUERY_CHARS,
        });
    }
    let words = schema::query_words(request.target, request.query)?;
    let query = schema::schema().1.query(request.target, &words);
    let (Some(query), 1..) = (query, request.limit) else {
        return Ok(());
    };
    let limit = request.limit.min(MAX_HITS);
    let page = limit.max(MIN_PAGE);
    let mut tokenizer = schema::text_tokenizer()?;
    let mut verdicts: HashMap<(FolderId, RelPath), Option<crate::Digest>> = HashMap::new();
    let mut seen: HashSet<(FolderId, RelPath, Option<u64>)> = HashSet::new();

    outcome.truncated = true;
    'pages: for n in 0..MAX_PAGES {
        let (ranked, last) = candidates(folders, query.as_ref(), n * page, page, outcome);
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
    // 外した分の代わりは探し直さない。呼ぶ側がもう一度検索できるように知らせる。
    outcome.truncated |= outcome.hits.len() < before;
    Ok(())
}

/// 探している間に許可が外れた・索引が消えたフォルダの分を、結果とエラーの両方から除く。
fn drop_revoked(folders: &[Arc<Folder>], check: &dyn SourceCheck, outcome: &mut SearchOutcome) {
    let ids: HashSet<FolderId> = outcome
        .hits
        .iter()
        .map(|h| h.folder)
        .chain(outcome.unavailable.iter().map(|(f, _)| *f))
        .collect();
    let mut gone: HashSet<FolderId> = ids
        .into_iter()
        .filter(|f| !check.folder_allowed(*f))
        .collect();
    // 許可を聞いている間に消されることもあるので、呼ぶ側に聞き終えてから見る。
    gone.extend(folders.iter().filter(|f| f.is_removed()).map(|f| f.id));
    let before = outcome.hits.len();
    outcome.hits.retain(|h| !gone.contains(&h.folder));
    outcome.truncated |= outcome.hits.len() < before;
    outcome.unavailable.retain(|(f, _)| !gone.contains(f));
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
    let statistics = Combined::new(open.iter().map(|(_, s)| s).collect());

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
///
/// Tantivy はフォルダごとに全体の統計を聞くので、一度集計した値を覚えておく（覚えないと、フォルダの数の 2 乗で増える）。
/// 索引が変わらない間（1 回の候補取り）だけ使う。
struct Combined<'a, S> {
    parts: Vec<&'a S>,
    tokens: RefCell<HashMap<Field, u64>>,
    docs: Cell<Option<u64>>,
    frequencies: RefCell<HashMap<Term, u64>>,
}

impl<'a, S: Bm25StatisticsProvider> Combined<'a, S> {
    fn new(parts: Vec<&'a S>) -> Self {
        Self {
            parts,
            tokens: RefCell::default(),
            docs: Cell::default(),
            frequencies: RefCell::default(),
        }
    }

    fn sum(&self, f: impl Fn(&S) -> tantivy::Result<u64>) -> tantivy::Result<u64> {
        self.parts.iter().map(|s| f(s)).sum()
    }
}

impl<S: Bm25StatisticsProvider> Bm25StatisticsProvider for Combined<'_, S> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        if let Some(n) = self.tokens.borrow().get(&field) {
            return Ok(*n);
        }
        let n = self.sum(|s| s.total_num_tokens(field))?;
        self.tokens.borrow_mut().insert(field, n);
        Ok(n)
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        if let Some(n) = self.docs.get() {
            return Ok(n);
        }
        let n = self.sum(S::total_num_docs)?;
        self.docs.set(Some(n));
        Ok(n)
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        if let Some(n) = self.frequencies.borrow().get(term) {
            return Ok(*n);
        }
        let n = self.sum(|s| s.doc_freq(term))?;
        self.frequencies.borrow_mut().insert(term.clone(), n);
        Ok(n)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// 聞かれた回数を数える。
    #[derive(Default)]
    struct Counting(Cell<u64>);

    impl Counting {
        fn answer(&self) -> u64 {
            self.0.set(self.0.get() + 1);
            2
        }
    }

    impl Bm25StatisticsProvider for Counting {
        fn total_num_tokens(&self, _: Field) -> tantivy::Result<u64> {
            Ok(self.answer())
        }
        fn total_num_docs(&self) -> tantivy::Result<u64> {
            Ok(self.answer())
        }
        fn doc_freq(&self, _: &Term) -> tantivy::Result<u64> {
            Ok(self.answer())
        }
    }

    #[test]
    fn each_folder_is_asked_once_per_statistic() {
        let parts: Vec<_> = (0..30).map(|_| Counting::default()).collect();
        let combined = Combined::new(parts.iter().collect());
        let field = Field::from_field_id(0);
        let terms = ["売上", "在庫"].map(|t| Term::from_field_text(field, t));
        // Tantivy は、フォルダの数だけ同じことを聞く。
        for _ in 0..30 {
            assert_eq!(combined.total_num_docs().unwrap(), 60);
            assert_eq!(combined.total_num_tokens(field).unwrap(), 60);
            for term in &terms {
                assert_eq!(combined.doc_freq(term).unwrap(), 60);
            }
        }
        // 文書の数・語の数・2 つの語の頻度で、4 回ずつ。
        assert!(parts.iter().all(|p| p.0.get() == 4));
    }
}
