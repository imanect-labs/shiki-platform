//! 日本語の文章を、全文検索の索引に入れる語に区切る（Lindera ＋ 埋め込みの IPADIC）。
//!
//! サーバーの検索（`crates/rag`）と、PC の中だけで使う索引（`crates/desktop-index`）が共有する。区切りが食い違うと、
//! 同じ文書が片方でだけ見つからなくなるので、実装をここの 1 つにする。期待する区切りは `testdata/segmentation.txt`。

use std::sync::{Arc, OnceLock};

use lindera::dictionary::load_dictionary;
use lindera::mode::Mode;
use lindera::segmenter::Segmenter;
use lindera::tokenizer::Tokenizer as LTokenizer;
use lindera_tantivy::stream::LinderaTokenStream;

/// 区切り方の版。辞書や設定が変わって区切りが変わったら上げる（保存済みの索引とは語が合わなくなる）。
pub const SEGMENTATION_VERSION: u32 = 1;

/// 辞書を読み込めなかった。
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

/// プロセスで 1 部だけ持つ形態素解析器（#816）。
///
/// `LinderaTokenizer` は辞書ごと**深く複製**される（IPADIC の double-array だけで約 16MB を
/// deserialize / コピー）ので、索引ごとに作ると「開いている索引数 × 辞書」のメモリになり、
/// LRU・アイドル解放で索引を開き直すたびに読み直しも走る。辞書は読取専用なので `Arc` で共有する。
static JA_TOKENIZER: OnceLock<Result<Arc<LTokenizer>, String>> = OnceLock::new();

/// [`JA_TOKENIZER`] を共有する Tantivy トークナイザ。複製は `Arc` の参照を増やすだけ。
#[derive(Clone)]
pub struct SharedJaTokenizer {
    inner: Arc<LTokenizer>,
    token: tantivy_tokenizer_api::Token,
}

impl SharedJaTokenizer {
    pub fn new() -> Result<Self, Error> {
        let inner = JA_TOKENIZER
            .get_or_init(|| {
                let dictionary = load_dictionary("embedded://ipadic")
                    .map_err(|e| format!("Lindera 辞書のロードに失敗: {e}"))?;
                let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
                Ok(Arc::new(LTokenizer::new(segmenter)))
            })
            .clone()
            .map_err(Error)?;
        Ok(SharedJaTokenizer {
            inner,
            token: tantivy_tokenizer_api::Token::default(),
        })
    }
}

impl tantivy_tokenizer_api::Tokenizer for SharedJaTokenizer {
    type TokenStream<'a> = LinderaTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> LinderaTokenStream<'a> {
        self.token.reset();
        // 上流（lindera-tantivy）は失敗で panic するが、ここではトークン 0 個として続ける
        // （埋め込み辞書の形態素解析は入力によらず失敗しない想定・失敗は記録する）。
        let tokens = self.inner.tokenize(text).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Lindera の形態素解析に失敗（トークン 0 個として扱う）");
            Vec::new()
        });
        LinderaTokenStream {
            tokens,
            token: &mut self.token,
            current_index: 0,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tantivy_tokenizer_api::{TokenStream, Tokenizer};

    use super::SharedJaTokenizer;

    mod golden {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/golden.rs"));
    }

    #[test]
    fn segmentation_matches_golden() {
        // 落ちたら、区切りが変わっている。意図した変更なら、見本と SEGMENTATION_VERSION を一緒に直す。
        let mut tokenizer = SharedJaTokenizer::new().unwrap();
        golden::assert_golden(|text| {
            let mut out = Vec::new();
            tokenizer
                .token_stream(text)
                .process(&mut |t| out.push((t.offset_from, t.offset_to, t.text.clone())));
            out
        });
    }
}
