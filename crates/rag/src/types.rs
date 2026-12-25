//! RAG のドメイン型（パース中間表現・チャンク）。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::anchor::{Anchor, PageBox};

/// worker `/parse` が返す構造化ブロックの種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    Heading,
    Paragraph,
    Table,
    Caption,
    /// 箇条書きの 1 項目（`list_marker` に見た目の番号・記号）。
    ListItem,
}

impl TryFrom<String> for BlockType {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        BlockType::parse(&s).ok_or_else(|| format!("unknown block type: {s}"))
    }
}

impl BlockType {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockType::Heading => "heading",
            BlockType::Paragraph => "paragraph",
            BlockType::Table => "table",
            BlockType::Caption => "caption",
            BlockType::ListItem => "list_item",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "heading" => BlockType::Heading,
            "paragraph" => BlockType::Paragraph,
            "table" => BlockType::Table,
            "caption" => BlockType::Caption,
            "list_item" => BlockType::ListItem,
            _ => return None,
        })
    }
}

/// 文書の読み順に並んだ構造化ブロック（パース中間表現）。
///
/// 配列の並び（0 起点）がそのまま版の中のブロック番号（ordinal）になる。`doc_block` に
/// この順で保存し、引用のアンカーはこの番号とブロック内オフセットで指す（#508）。
#[derive(Debug, Clone, Deserialize)]
pub struct ParsedBlock {
    #[serde(rename = "type")]
    pub block_type: BlockType,
    /// heading のみ: 見出しレベル（1 が最上位）。
    pub level: Option<u32>,
    pub text: String,
    pub page: Option<i32>,
    /// PDF など座標を持つ形式のみ: 原本上の枠と本文内文字範囲（worker の prov）。
    #[serde(default)]
    pub prov: Vec<PageBox>,
    /// list_item のみ: 見た目の番号・記号。
    #[serde(default)]
    pub list_marker: Option<String>,
}

/// パース結果（DocumentParser の出力）。
#[derive(Debug, Clone, Deserialize)]
pub struct ParsedDocument {
    pub blocks: Vec<ParsedBlock>,
    #[serde(default)]
    pub used_ocr: bool,
    /// 解析の出来（worker `/parse` の `quality`・本文を含まない数値だけ・#44）。
    ///
    /// 数値を返さない解析器（web_fetch の簡易抽出・古い worker）は `None`。
    ///
    /// 品質は診断用の付帯情報なので、形が合わない（型の不一致など）ときは本文の解析を巻き込んで
    /// 失敗させず、warn を出して `None` として読む。
    #[serde(default, deserialize_with = "lenient_quality")]
    pub quality: Option<ParseQuality>,
}

/// `quality` を読む。読めなければ `None`（取り込みは止めない）。
fn lenient_quality<'de, D>(deserializer: D) -> Result<Option<ParseQuality>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    match serde_json::from_value(value) {
        Ok(quality) => Ok(Some(quality)),
        Err(e) => {
            // エラー文に値（本文ではないが worker 由来）を含めないよう、種別だけ出す。
            tracing::warn!(
                category = ?e.classify(),
                "解析品質（quality）を読めないため無視します（取り込みは続ける）"
            );
            Ok(None)
        }
    }
}

/// どの経路で解析したか（worker の `ParserKind`）。
///
/// 未知の値は [`ParserKind::Other`] に寄せる。worker 側に経路が増えても取り込みを止めず、
/// 保存・メトリクスに外から来た任意の文字列を流さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParserKind {
    Docling,
    PlainText,
    Slide,
    #[default]
    #[serde(other)]
    Other,
}

/// 本来の解析が全うできず、代わりの結果を返したか（worker の `ParseFallback`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParseFallback {
    #[default]
    None,
    /// 構造解析をあきらめ、平文として扱った。
    PlainText,
    /// Docling が一部のページ・要素の変換に失敗し、残りだけを返した。
    PartialSuccess,
    /// 未知の値（代わりの結果であることだけは分かる）。
    #[serde(other)]
    Other,
}

/// 解析の出来を表す数値とラベル（worker `/parse` の `quality`・#44）。
///
/// **文書の本文は一切持たない。** 文字列の値は固定の語彙（enum）だけにしてあり、
/// 保存（`rag_parse_quality`）・メトリクスへそのまま出せる。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ParseQuality {
    pub parser: ParserKind,
    pub fallback: ParseFallback,
    /// ページの概念が無い形式は 0。スライドはスライド数。
    pub page_count: u32,
    /// 本文（または表のセル）が 1 つでも取れたページの数。
    pub pages_with_text: u32,
    /// OCR したセルを含むページの割合（0〜1）。
    pub ocr_page_ratio: f64,
    /// OCR の平均信頼度（0〜1）。OCR したページが無い・取れないときは `None`。
    pub ocr_confidence: Option<f64>,
    pub table_count: u32,
    pub table_cell_count: u32,
    /// セルが取れなかった（セル 0 件・全セルが空）表の数。
    pub tables_without_cells: u32,
    pub heading_count: u32,
    /// 見出しレベル（1 が最上位）ごとの件数。
    pub heading_levels: std::collections::BTreeMap<u32, u32>,
    /// 本文の文字に占める U+FFFD と制御文字（改行・タブ等を除く）の割合（0〜1）。
    pub replacement_char_ratio: f64,
}

/// チャンク種別。検索対象は leaf / table、parent は small-to-big の文脈提示用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChunkKind {
    Parent,
    Leaf,
    Table,
}

impl ChunkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChunkKind::Parent => "parent",
            ChunkKind::Leaf => "leaf",
            ChunkKind::Table => "table",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "parent" => ChunkKind::Parent,
            "leaf" => ChunkKind::Leaf,
            "table" => ChunkKind::Table,
            _ => return None,
        })
    }
}

impl TryFrom<String> for ChunkKind {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        ChunkKind::parse(&s).ok_or_else(|| format!("unknown chunk kind: {s}"))
    }
}

/// チャンク化の出力（rag_chunk 行と 1:1）。
///
/// `id` は `uuid5(node_id, version, ordinal)` の決定的生成で、同一版の再インジェストは
/// 同じ ID 群になる（Qdrant/DB とも上書き＝冪等）。
#[derive(Debug, Clone)]
pub struct Chunk {
    pub id: Uuid,
    /// small-to-big の親チャンク（parent 行自身は None）。
    pub parent_id: Option<Uuid>,
    pub kind: ChunkKind,
    /// 文書内の出現順（node_id, version 内で一意）。
    pub ordinal: i32,
    pub page: Option<i32>,
    pub heading_path: Vec<String>,
    pub content: String,
    /// `doc_block` 上の範囲（parent は持たない・#508）。
    pub anchor: Option<Anchor>,
    /// 引用箇所の前後の文脈（元エディタで一節を探すための TextQuote の prefix / suffix）。
    pub quote_prefix: String,
    pub quote_suffix: String,
    /// PDF の原本上の枠（範囲に含まれるブロックの prov）。
    pub boxes: Vec<PageBox>,
}

impl Chunk {
    /// 埋め込み・全文索引に使う検索用テキスト（見出し文脈を前置して精度を上げる）。
    pub fn searchable_text(&self) -> String {
        if self.heading_path.is_empty() {
            self.content.clone()
        } else {
            format!("{}\n{}", self.heading_path.join(" > "), self.content)
        }
    }
}
