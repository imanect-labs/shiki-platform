//! 箱と線の図のデータの形・検査・配置の計算。組織図・業務の流れ・システム構成・人の関係など、どんな図にも使う。
//! AI が出すのは「何と何がどうつながるか」と根拠だけで、位置は決めさせず、ここで計算する。
//!
//! - [`json_schema`] — AI に渡す出力の形（JSON Schema）。型と [`limits`] から作る。
//! - [`parse`] — AI の出力を読んで検査する。誤りは場所つきでまとめて返す（[`Issues`]）。
//! - [`CheckedDiagram`] — 検査を通った図。線を 1 文にする（[`CheckedDiagram::sentences`]）、根拠を原文と照合する
//!   （[`CheckedDiagram::verify_evidence`]）、別名の候補を集める（[`CheckedDiagram::alias_candidates`]）。
//! - [`CheckedDiagram::layout`] — 箱の位置と線の通り道を計算する。並べる向きと、箱・文字の大きさは呼び出し側が渡す。
//!   線が多くて追いにくい図は、[`CheckedDiagram::split`] で分けるか、[`CheckedDiagram::around`] で絞る。
//!
//! # 呼び出し側の責任
//!
//! **渡してよい箱と線だけを渡すのは呼び出し側の責任**。ここは資料も DB も読まず、誰が見てよいかを知らない。
//! 図・照合に使う原文・結果を見せる相手の権限は、渡す前に呼び出し側が確かめる。
//!
//! 名前・文・抜き書きは資料や AI から来た信用できない文字列で、指示文が書かれていてもただの文字として扱う。

mod alias;
mod check;
mod evidence;
mod focus;
mod form;
mod issue;
mod json;
mod layout;
pub mod limits;
mod model;
mod schema;
mod sentence;
mod text;

pub use alias::{AliasOrigin, AliasPair, AliasRule};
pub use check::{parse, CheckedDiagram, EdgeSentence, EdgeText};
pub use evidence::{EvidenceReport, EvidenceStatus, ItemEvidence};
pub use focus::{LimitTooSmall, Part, PartLimit};
pub use issue::{Issue, IssueKind, Issues};
pub use layout::{
    Arrangement, CrowdedSide, Layout, LayoutError, LayoutOptions, PlacedEdge, PlacedGroup,
    PlacedNode, Point, Port, Rect, Side, Size, SizeTarget, Sizes,
};
pub use model::{AliasCandidate, Attribute, Diagram, Direction, Edge, Evidence, Group, Node};
pub use schema::json_schema;
pub use sentence::fill_sentence;
