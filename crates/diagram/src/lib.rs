//! つながりの図のデータの形と検査。AI が出すのは「誰と誰がどうつながるか」と根拠だけで、位置は決めさせない。
//!
//! - [`json_schema`] — AI に渡す出力の形（JSON Schema）。型と [`limits`] と関係の種類の表から作る。
//! - [`parse`] — AI の出力を読んで検査する。誤りは場所つきでまとめて返す（[`Issues`]）。
//! - [`CheckedDiagram`] — 検査を通った図。線を 1 文にする（[`CheckedDiagram::sentences`]）、根拠を原文と照合する
//!   （[`CheckedDiagram::verify_evidence`]）、別名の候補を集める（[`CheckedDiagram::alias_candidates`]）。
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
mod form;
mod issue;
mod json;
pub mod limits;
mod model;
mod schema;
mod text;
mod vocabulary;

pub use alias::{AliasOrigin, AliasPair};
pub use check::{parse, CheckedDiagram, EdgeSentence};
pub use evidence::{EvidenceReport, EvidenceStatus, ItemEvidence};
pub use issue::{Issue, IssueKind, Issues};
pub use model::{AliasCandidate, Attribute, Diagram, Edge, Evidence, Group, Node};
pub use schema::json_schema;
pub use vocabulary::{
    relation_sentence, Direction, NodeKind, RelationForm, RelationKind, RelationSpec, Term,
};
