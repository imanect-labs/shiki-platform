//! 索引の項目・語の作り方・検索の組み立て。

use ja_tokenizer::{SharedJaTokenizer, SEGMENTATION_VERSION};
use tantivy::query::{BooleanQuery, Occur, PhraseQuery, Query, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, STORED, STRING,
};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{Index, TantivyDocument, Term};
use unicode_normalization::UnicodeNormalization;

use crate::error::{IndexError, Result};
use crate::types::{Digest, Location, RelPath, SearchTarget, SourceFile};

const TEXT_TOKENIZER: &str = "lang_ja";
const NAME_TOKENIZER: &str = "file_name";

/// 索引の形式の版。項目やファイル名の語の作り方を変えたら上げる（古い索引は「版が違う」になる）。
const FORMAT_VERSION: u32 = 1;

/// 索引の隣に置く版の印。区切り方の版も含める。
pub(crate) fn stamp() -> String {
    format!("shiki-desktop-index {FORMAT_VERSION} segmentation {SEGMENTATION_VERSION}\n")
}

/// 1 ファイル＝名前の文書 1 つ ＋ まとまりごとの文書。どれも `path` を持ち、入れ替え・削除は `path` で消す。
#[derive(Clone, Copy)]
pub(crate) struct Fields {
    path: Field,
    digest: Field,
    name: Field,
    text: Field,
    ordinal: Field,
    page: Field,
    start: Field,
    end: Field,
}

pub(crate) fn schema() -> (Schema, Fields) {
    let indexed = |tokenizer, option| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(option),
        )
    };
    let mut b = Schema::builder();
    let fields = Fields {
        path: b.add_text_field("path", STRING | STORED),
        digest: b.add_bytes_field("digest", STORED),
        // 連続した文字の並びを見るので、位置が要る。
        name: b.add_text_field(
            "name",
            indexed(NAME_TOKENIZER, IndexRecordOption::WithFreqsAndPositions),
        ),
        text: b.add_text_field(
            "text",
            indexed(TEXT_TOKENIZER, IndexRecordOption::WithFreqs).set_stored(),
        ),
        ordinal: b.add_u64_field("ordinal", STORED),
        page: b.add_u64_field("page", STORED),
        start: b.add_u64_field("start", STORED),
        end: b.add_u64_field("end", STORED),
    };
    (b.build(), fields)
}

pub(crate) fn text_tokenizer() -> Result<SharedJaTokenizer> {
    SharedJaTokenizer::new().map_err(|_| IndexError::Internal {
        op: "辞書の読み込み",
    })
}

pub(crate) fn register_tokenizers(index: &Index) -> Result<()> {
    index
        .tokenizers()
        .register(TEXT_TOKENIZER, text_tokenizer()?);
    index
        .tokenizers()
        .register(NAME_TOKENIZER, NameTokenizer::default());
    Ok(())
}

/// 索引から読み戻した候補。確かめを通すまで、このクレートの外に出さない。
pub(crate) struct Candidate {
    pub(crate) path: RelPath,
    pub(crate) digest: Digest,
    /// まとまりの番号・位置・本文（ファイル名の文書では `None`）。
    pub(crate) passage: Option<(u64, Location, String)>,
}

impl Fields {
    pub(crate) fn key(&self, path: &RelPath) -> Term {
        Term::from_field_text(self.path, path.as_str())
    }

    pub(crate) fn documents<'a>(
        &'a self,
        file: &'a SourceFile,
    ) -> impl Iterator<Item = TantivyDocument> + 'a {
        let base = || {
            let mut d = TantivyDocument::new();
            d.add_text(self.path, file.path.as_str());
            d.add_bytes(self.digest, &file.digest.0);
            d
        };
        let mut name = base();
        name.add_text(self.name, file.path.file_name());
        let passages = (0u64..).zip(&file.passages).map(move |(i, p)| {
            let mut d = base();
            d.add_text(self.text, &p.text);
            d.add_u64(self.ordinal, i);
            if let Some(page) = p.location.page {
                d.add_u64(self.page, page);
            }
            d.add_u64(self.start, p.location.start);
            d.add_u64(self.end, p.location.end);
            d
        });
        std::iter::once(name).chain(passages)
    }

    /// 保存された文書を読み戻す。欠けていれば `None`（壊れている）。
    pub(crate) fn read(&self, doc: &TantivyDocument) -> Option<Candidate> {
        let num = |f| doc.get_first(f).and_then(|v| v.as_u64());
        let text = |f| doc.get_first(f).and_then(|v| v.as_str());
        let passage = match text(self.text) {
            Some(body) => Some((
                num(self.ordinal)?,
                Location {
                    page: num(self.page),
                    start: num(self.start)?,
                    end: num(self.end)?,
                },
                body.to_owned(),
            )),
            None => None,
        };
        Some(Candidate {
            path: RelPath::parse(text(self.path)?).ok()?,
            digest: Digest(doc.get_first(self.digest)?.as_bytes()?.try_into().ok()?),
            passage,
        })
    }

    /// 検索を組み立てる。語が 1 つも無ければ `None`。
    pub(crate) fn query(&self, target: SearchTarget, words: &[String]) -> Option<Box<dyn Query>> {
        if words.is_empty() {
            return None;
        }
        let clauses = match target {
            SearchTarget::Text => words
                .iter()
                .map(|w| (Occur::Should, term_query(self.text, w)))
                .collect(),
            SearchTarget::FileName => words
                .iter()
                .map(|w| (Occur::Must, self.name_contains(w)))
                .collect::<Vec<_>>(),
        };
        Some(Box::new(BooleanQuery::new(clauses)))
    }

    /// 名前が `word`（正規化済み・空でない）を含む。2 文字ずつの語が、続いた位置に並ぶことを見る。
    fn name_contains(&self, word: &str) -> Box<dyn Query> {
        let mut pairs = pairs(word);
        if pairs.len() > 1 {
            let terms = pairs
                .iter()
                .map(|p| Term::from_field_text(self.name, p))
                .collect();
            return Box::new(PhraseQuery::new(terms));
        }
        term_query(self.name, &pairs.pop().unwrap_or_else(|| word.to_owned()))
    }
}

fn term_query(field: Field, word: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, word),
        IndexRecordOption::WithFreqs,
    ))
}

/// 検索語を、索引に入っている形の語にする。
pub(crate) fn query_words(target: SearchTarget, query: &str) -> Result<Vec<String>> {
    match target {
        SearchTarget::Text => {
            let mut tokenizer = text_tokenizer()?;
            let mut words = Vec::new();
            tokenizer
                .token_stream(query)
                .process(&mut |t| words.push(t.text.clone()));
            Ok(words)
        }
        SearchTarget::FileName => Ok(normalize_name(query)
            .split_whitespace()
            .map(str::to_owned)
            .collect()),
    }
}

/// 全角半角・大文字小文字・合成と分解の違いを無くす。
fn normalize_name(name: &str) -> String {
    name.nfkc()
        .collect::<String>()
        .to_lowercase()
        .nfkc()
        .collect()
}

fn pairs(word: &str) -> Vec<String> {
    word.chars()
        .zip(word.chars().skip(1))
        .map(|(a, b)| [a, b].iter().collect())
        .collect()
}

/// ファイル名を 1 文字と 2 文字の語にする（途中の一致で探せるように）。
///
/// Tantivy の `NgramTokenizer` は位置がすべて 0 で、並びを確かめる検索に使えない。
#[derive(Clone, Default)]
struct NameTokenizer {
    tokens: Vec<Token>,
}

struct NameTokens<'a> {
    tokens: &'a mut Vec<Token>,
    /// 次に返す番号。0 は、まだ始めていない。
    next: usize,
}

impl Tokenizer for NameTokenizer {
    type TokenStream<'a> = NameTokens<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> NameTokens<'a> {
        self.tokens.clear();
        let chars: Vec<char> = normalize_name(text).chars().collect();
        // 位置は正規化した後の文字数。元の文字との対応は使わないので、offset は入れない。
        for (position, &c) in chars.iter().enumerate() {
            let mut push = |text: String| {
                self.tokens.push(Token {
                    position,
                    text,
                    position_length: 1,
                    ..Token::default()
                });
            };
            push(c.to_string());
            if let Some(&next) = chars.get(position + 1) {
                push([c, next].iter().collect());
            }
        }
        NameTokens {
            tokens: &mut self.tokens,
            next: 0,
        }
    }
}

impl TokenStream for NameTokens<'_> {
    fn advance(&mut self) -> bool {
        self.next += 1;
        self.next <= self.tokens.len()
    }

    fn token(&self) -> &Token {
        &self.tokens[self.next - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.next - 1]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    mod golden {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ja-tokenizer/testdata/golden.rs"
        ));
    }

    /// 索引に登録している区切りが、サーバーの検索と共有する見本のとおりか（crates/rag 側にも同じテストがある）。
    #[test]
    fn registered_tokenizer_matches_shared_golden() {
        let index = Index::create_in_ram(schema().0);
        register_tokenizers(&index).unwrap();
        let mut analyzer = index.tokenizers().get(TEXT_TOKENIZER).unwrap();
        golden::assert_golden(|text| {
            let mut out = Vec::new();
            analyzer
                .token_stream(text)
                .process(&mut |t| out.push((t.offset_from, t.offset_to, t.text.clone())));
            out
        });
    }

    #[test]
    fn names_are_normalized_before_splitting() {
        // 全角の英字、分解された濁点（macOS）。
        assert_eq!(normalize_name("ＡＢか\u{3099}"), "abが");
        assert_eq!(pairs("abc"), ["ab", "bc"]);
        assert!(pairs("a").is_empty());
    }
}
