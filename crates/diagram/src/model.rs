//! データの形。項目の説明（`///`）はそのまま AI に渡すスキーマの説明になる。
//!
//! - 位置・大きさ・色の項目は作らない。全部の型が知らない項目を断る（`deny_unknown_fields`）。
//! - 項目はどれも省略できない（空なら `[]`・`null`・空文字を書かせる）。形を強制する出力は任意項目を許さない
//!   ことがあるため（llm-gateway の `openai_strict_eligible`）。
//! - 項目の並びは、AI が書く順（スキーマの `x-order`）になる。線の始点・終点の役は種類で決まるので、
//!   種類を先に書かせる。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::vocabulary::{Direction, NodeKind, RelationKind};

/// 人物・組織などのつながりの図。資料に書かれていることだけを入れる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Diagram {
    /// 箱をまとめる枠。無ければ空の配列。
    pub groups: Vec<Group>,
    /// 箱（人物・組織・場所・物など）。
    pub nodes: Vec<Node>,
    /// 箱と箱をつなぐ線（関係）。
    pub edges: Vec<Edge>,
    /// 同じ人や物を別の名前で書いているかもしれない箱の組。確かでなくてよい。箱は 1 つにまとめずに残す。
    pub alias_candidates: Vec<AliasCandidate>,
}

/// 箱をまとめる枠。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// 枠の ID（g1 のような短い符号。半角の英数字と _ - だけ）。ほかの枠の ID と重ならないこと。
    #[schema(min_length = 1, pattern = "^[A-Za-z0-9_-]+$")]
    pub id: String,
    /// 枠の名前。
    #[schema(min_length = 1)]
    pub name: String,
}

/// 箱。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// 箱の ID（n1 のような短い符号。半角の英数字と _ - だけ）。ほかの箱の ID と重ならないこと。
    #[schema(min_length = 1, pattern = "^[A-Za-z0-9_-]+$")]
    pub id: String,
    #[schema(inline)]
    pub kind: NodeKind,
    /// 表示する名前。資料に書かれているとおりに書く。
    #[schema(min_length = 1)]
    pub name: String,
    /// 属性（年齢・職業など）。無ければ空の配列。
    pub attributes: Vec<Attribute>,
    /// 属する枠の ID。無ければ null。
    // `Option` は省略も受けてしまうので、読み方を明示して必須にする（スキーマの `required` と合わせる）。
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required)]
    pub group: Option<String>,
    /// この箱があると言える根拠。無ければ空の配列。
    pub evidence: Vec<Evidence>,
}

/// 箱の属性。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    /// 項目名（「年齢」など）。
    #[schema(min_length = 1)]
    pub label: String,
    /// 値。
    pub value: String,
}

/// 線（関係）。
// 始点と終点が同じ線は断らない（自分への貸付のような関係が資料にあり得る。描く側で扱う）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    /// 線の ID（e1 のような短い符号。半角の英数字と _ - だけ）。ほかの線の ID と重ならないこと。
    #[schema(min_length = 1, pattern = "^[A-Za-z0-9_-]+$")]
    pub id: String,
    #[schema(inline)]
    pub kind: RelationKind,
    /// 始点の箱の ID。役は kind の説明のとおり。
    pub from: String,
    /// 終点の箱の ID。役は kind の説明のとおり。
    pub to: String,
    #[schema(inline)]
    pub direction: Direction,
    /// 線の上に書く短い文（金額・時期・続柄など）。種類の語は繰り返さない。無ければ空文字（kind が other のときは必ず書く）。
    pub text: String,
    /// この関係があると言える根拠。無ければ空の配列。
    pub evidence: Vec<Evidence>,
}

/// 根拠。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// 資料の ID（渡された資料に付いているものをそのまま書く）。
    pub source_id: String,
    /// 原文の抜き書き。要約や言い換えをせず、続いた 1 か所をそのまま写す。
    // 照合のため文字を整えずに持つ。改行や見えない文字を含み得るので、見せる側で扱う。
    pub excerpt: String,
}

/// 同じ人や物かもしれない箱の組。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AliasCandidate {
    /// 組の一方の箱の ID。
    pub first: String,
    /// もう一方の箱の ID。
    pub second: String,
}
