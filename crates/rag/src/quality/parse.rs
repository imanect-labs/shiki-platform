//! 版ごとの解析品質（worker の数値＋チャンク長の分布）と、怪しい文書の信号（#44）。
//!
//! 表が崩れた・見出しが取れなかった・文字化けした、といった解析の失敗は黙ってチャンクになり、
//! 誤回答の原因になる。ここでは worker `/parse` の `quality`（[`ParseQuality`]）に、Rust 側で
//! 分かるチャンクの長さの分布を足して版の品質（[`VersionQuality`]）にまとめ、閾値で信号
//! （[`QualitySignal`]）を判定する。
//!
//! **本文は持たない。** 入れるのは数値と固定の語彙（enum）だけ。`rag_parse_quality` への保存と
//! OTel メトリクス `rag.ingest.parse_quality{signal}` にそのまま出す。
//!
//! 閾値は運用で見直す前提の初期値（[`thresholds`]）。I/O を持たない純関数。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::types::{Chunk, ChunkKind, ParseFallback, ParseQuality, ParserKind};

/// 信号の判定に使う閾値（初期値。運用で見直す）。
pub mod thresholds {
    /// これより短い leaf チャンク（文字数）を「短い」と数える。
    pub const SHORT_CHUNK_CHARS: u32 = 40;
    /// leaf の目標上限に対する倍率（10 分の 1 単位・15 = 1.5 倍）。これを超える leaf を「長い」と数える。
    pub const LONG_CHUNK_FACTOR_TENTHS: usize = 15;
    /// 文字が取れなかったページの割合がこれ以上なら `no_text_pages`。
    pub const NO_TEXT_PAGE_RATIO: f64 = 0.1;
    /// OCR したページの割合がこれ以上なら `ocr_heavy`。
    pub const OCR_HEAVY_RATIO: f64 = 0.5;
    /// 見出しが 0 件でも、leaf がこれ未満の短い文書では `no_headings` を出さない。
    pub const NO_HEADINGS_MIN_LEAVES: u32 = 5;
    /// 短い leaf の割合がこれ以上なら `short_chunks`。
    pub const SHORT_CHUNK_RATIO: f64 = 0.3;
    /// `short_chunks` を判定する最小の leaf 数（数件の文書で割合が振れるのを避ける）。
    pub const SHORT_CHUNK_MIN_LEAVES: u32 = 5;
    /// 長い leaf の割合がこれ以上なら `long_chunks`。
    pub const LONG_CHUNK_RATIO: f64 = 0.05;
    /// 置換文字・制御文字の割合がこれ以上なら `garbled_text`。
    pub const GARBLED_RATIO: f64 = 0.01;
}

/// 怪しい文書の信号。`rag_parse_quality.signals` とメトリクスのラベルに使う固定の語彙。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QualitySignal {
    /// 文字が取れなかったページがある（スキャンの OCR 失敗・画像だけのページ）。
    NoTextPages,
    /// OCR に頼ったページが多い（誤認識が混ざりやすい）。
    OcrHeavy,
    /// セルが取れなかった表がある（表の構造が失われた）。
    TableStructureLost,
    /// ある程度の長さがあるのに見出しが 1 つも取れていない。
    NoHeadings,
    /// 極端に短いチャンクが多い（段落が細切れになった）。
    ShortChunks,
    /// 上限を大きく超えるチャンクがある（分割が効いていない）。
    LongChunks,
    /// 置換文字（U+FFFD）・制御文字が多い（文字化け）。
    GarbledText,
    /// 本来の解析が全うできず、代わりの結果を使った。
    Fallback,
}

impl QualitySignal {
    /// 全ての信号（DB の CHECK 制約と同じ並び）。
    pub const ALL: [QualitySignal; 8] = [
        QualitySignal::NoTextPages,
        QualitySignal::OcrHeavy,
        QualitySignal::TableStructureLost,
        QualitySignal::NoHeadings,
        QualitySignal::ShortChunks,
        QualitySignal::LongChunks,
        QualitySignal::GarbledText,
        QualitySignal::Fallback,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            QualitySignal::NoTextPages => "no_text_pages",
            QualitySignal::OcrHeavy => "ocr_heavy",
            QualitySignal::TableStructureLost => "table_structure_lost",
            QualitySignal::NoHeadings => "no_headings",
            QualitySignal::ShortChunks => "short_chunks",
            QualitySignal::LongChunks => "long_chunks",
            QualitySignal::GarbledText => "garbled_text",
            QualitySignal::Fallback => "fallback",
        }
    }

    /// 保存された語彙（`rag_parse_quality.signals`）から読む。未知の語は `None`。
    pub fn parse(s: &str) -> Option<Self> {
        QualitySignal::ALL.into_iter().find(|q| q.as_str() == s)
    }
}

/// leaf チャンク（検索の本文チャンク）の長さ（文字数）の分布。
///
/// 表チャンクは「1 表＝1 チャンクで絶対に分割しない」ため長さが上限に縛られず、parent は
/// 文脈提示用の打ち切りなので、どちらも分布に入れない（入れると大きな表だけで `long_chunks`
/// が出る）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ChunkLengthStats {
    /// leaf チャンクの件数。
    pub count: u32,
    /// 長さの中央値（件数 0 なら 0）。
    pub p50: u32,
    /// 長さの 90 パーセンタイル（件数 0 なら 0）。
    pub p90: u32,
    pub max: u32,
    /// [`thresholds::SHORT_CHUNK_CHARS`] 未満の割合（0〜1）。
    pub short_ratio: f64,
    /// 上限の [`thresholds::LONG_CHUNK_FACTOR_TENTHS`]（10 分の 1 単位）倍を超える割合（0〜1）。
    pub long_ratio: f64,
    /// 長いと数えた境目（上限 × 倍率・文字数）。閾値を変えても過去の行を読めるよう残す。
    pub long_threshold: u32,
    /// 表チャンクの件数（分布には入れない）。
    pub table_count: u32,
}

impl ChunkLengthStats {
    /// チャンク列から分布を作る。`max_leaf_chars` はチャンク分割の leaf の目標上限。
    pub fn from_chunks(chunks: &[Chunk], max_leaf_chars: usize) -> Self {
        let mut lengths: Vec<u32> = chunks
            .iter()
            .filter(|c| c.kind == ChunkKind::Leaf)
            .map(|c| saturating_u32(c.content.chars().count()))
            .collect();
        lengths.sort_unstable();
        let table_count =
            saturating_u32(chunks.iter().filter(|c| c.kind == ChunkKind::Table).count());
        let long_threshold = saturating_u32(
            max_leaf_chars.saturating_mul(thresholds::LONG_CHUNK_FACTOR_TENTHS) / 10,
        );
        let count = saturating_u32(lengths.len());
        if lengths.is_empty() {
            return ChunkLengthStats {
                long_threshold,
                table_count,
                ..ChunkLengthStats::default()
            };
        }
        let short = lengths
            .iter()
            .filter(|&&l| l < thresholds::SHORT_CHUNK_CHARS)
            .count();
        let long = lengths.iter().filter(|&&l| l > long_threshold).count();
        ChunkLengthStats {
            count,
            p50: percentile(&lengths, 50),
            p90: percentile(&lengths, 90),
            max: lengths.last().copied().unwrap_or(0),
            short_ratio: ratio(short, lengths.len()),
            long_ratio: ratio(long, lengths.len()),
            long_threshold,
            table_count,
        }
    }
}

/// 版の解析品質（`rag_parse_quality.metrics` に入る形）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct VersionQuality {
    /// worker の数値。数値を返さない解析器なら `None`（チャンクの分布だけで判定する）。
    pub parse: Option<ParseQuality>,
    pub chunks: ChunkLengthStats,
}

impl VersionQuality {
    pub fn new(parse: Option<ParseQuality>, chunks: &[Chunk], max_leaf_chars: usize) -> Self {
        VersionQuality {
            parse,
            chunks: ChunkLengthStats::from_chunks(chunks, max_leaf_chars),
        }
    }

    /// 閾値を超えた信号（[`QualitySignal::ALL`] の順・重複なし）。
    pub fn signals(&self) -> Vec<QualitySignal> {
        let mut out = Vec::new();
        let c = &self.chunks;
        if let Some(p) = &self.parse {
            if p.page_count > 0 {
                let missing = p.page_count.saturating_sub(p.pages_with_text);
                if missing > 0
                    && ratio(missing as usize, p.page_count as usize)
                        >= thresholds::NO_TEXT_PAGE_RATIO
                {
                    out.push(QualitySignal::NoTextPages);
                }
            }
            if p.ocr_page_ratio >= thresholds::OCR_HEAVY_RATIO {
                out.push(QualitySignal::OcrHeavy);
            }
            if p.tables_without_cells > 0 {
                out.push(QualitySignal::TableStructureLost);
            }
            // 平文はもともと見出しを持たないので出さない。
            if p.parser != ParserKind::PlainText
                && p.heading_count == 0
                && c.count >= thresholds::NO_HEADINGS_MIN_LEAVES
            {
                out.push(QualitySignal::NoHeadings);
            }
        }
        if c.count >= thresholds::SHORT_CHUNK_MIN_LEAVES
            && c.short_ratio >= thresholds::SHORT_CHUNK_RATIO
        {
            out.push(QualitySignal::ShortChunks);
        }
        if c.count > 0 && c.long_ratio >= thresholds::LONG_CHUNK_RATIO {
            out.push(QualitySignal::LongChunks);
        }
        if let Some(p) = &self.parse {
            if p.replacement_char_ratio >= thresholds::GARBLED_RATIO {
                out.push(QualitySignal::GarbledText);
            }
            if p.fallback != ParseFallback::None {
                out.push(QualitySignal::Fallback);
            }
        }
        out
    }
}

/// 昇順に並んだ `sorted` の最近傍順位法のパーセンタイル（空でないこと）。
fn percentile(sorted: &[u32], p: usize) -> u32 {
    let rank = (p * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

#[allow(clippy::cast_precision_loss)]
fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

fn saturating_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
