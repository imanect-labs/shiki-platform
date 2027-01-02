//! データの形。項目の説明（`///`）はそのまま AI に渡すスキーマの説明になる。
//!
//! - どんな図（組織図・業務の流れ・システム構成・人の関係など）にも使う。箱と線の種類は決め打ちにせず、自由な文で
//!   書かせる。
//! - 位置・大きさ・色の項目は作らない。全部の型が知らない項目を断る（`deny_unknown_fields`）。
//! - 項目はどれも省略できない（空なら `[]`・`null`・空文字を書かせる）。形を強制する出力は任意項目を許さない
//!   ことがあるため（llm-gateway の `openai_strict_eligible`）。
//! - 項目の並びは、AI が書く順（スキーマの `x-order`）になる。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 箱と線の図。資料に書かれていることだけを入れる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Diagram {
    /// 箱をまとめる枠（部署・段階・場所など）。無ければ空の配列。
    pub groups: Vec<Group>,
    /// 箱（人・部署・作業・機器など、図に出すもの）。
    pub nodes: Vec<Node>,
    /// 箱と箱をつなぐ線。1 本に 1 つのことだけを表す（2 つあれば線を 2 本にする）。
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
    /// 表示する名前。資料に書かれているとおりに書く。
    #[schema(min_length = 1)]
    pub name: String,
    /// 何の箱か（「人」「部署」「作業」「サーバー」など、自由な短い言葉）。分ける必要が無ければ null。
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required)]
    pub kind: Option<String>,
    /// 名前のほかに箱に書くこと（役職・担当・版など）。無ければ空の配列。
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
    /// 項目名（「役職」など）。
    #[schema(min_length = 1)]
    pub label: String,
    /// 値。
    pub value: String,
}

/// 線。
// 始点と終点が同じ線は断らない（同じ作業のやり直しなどがあり得る。描く側で扱う）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    /// 線の ID（e1 のような短い符号。半角の英数字と _ - だけ）。ほかの線の ID と重ならないこと。
    #[schema(min_length = 1, pattern = "^[A-Za-z0-9_-]+$")]
    pub id: String,
    /// 始点の箱の ID（する側・渡す側・先に来る側）。
    pub from: String,
    /// 終点の箱の ID（される側・受け取る側・後に来る側）。
    pub to: String,
    #[schema(inline)]
    pub direction: Direction,
    /// 線の上に書く短い文（「開業資金を貸した」「承認」「毎晩 1 回」など）。無ければ空文字。
    /// ふつうは箱の名前を書かなくてよい（線を見れば、どの箱どうしか分かる）。文の中で箱を指したいときは、始点の箱を
    /// {from}、終点の箱を {to} と書くと、図に出すときに箱の名前に替わる。例: 「{to}の分も立て替えた」
    /// 「{from}の承認後に送る」。「始点」「終点」という言葉では箱を指さない（図を読む人には、どの箱か分からず、
    /// 名前にも替わらない）。
    pub text: String,
    /// この線が言っていることを表す 1 文。始点の名前が入る所に {from}、終点の名前が入る所に {to} を、この順に
    /// 1 回ずつ書く。箱の名前は書かない。例: 「{from}が{to}に開業資金を貸した」「{from}の次に{to}を行う」
    /// 「{from}と{to}は夫婦」。始点と終点を取り違えていないかを、人がこの文で確かめる。
    #[schema(min_length = 1)]
    pub sentence: String,
    /// この線があると言える根拠。無ければ空の配列。
    pub evidence: Vec<Evidence>,
}

/// 線の向き。one_way（片方向）は始点から終点へ。two_way（両方向）は互いに同じことをしている。
/// undirected（向きなし）は向きの無い間柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    OneWay,
    TwoWay,
    Undirected,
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
