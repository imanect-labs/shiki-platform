//! 検査で見つかった誤りと、それをためる入れ物。

use std::collections::BTreeMap;
use std::fmt;

use crate::limits;
use crate::text::{is_blank, shortened};

/// 誤りの種類。入力の文字列を含まないので、運用の記録に使える。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueKind {
    /// 入力全体が大きすぎる。
    InputTooLarge,
    /// JSON として読めない。
    Unreadable,
    /// 同じ項目が 2 回ある。
    DuplicateField,
    /// 値の型が違う。
    WrongType,
    /// 一覧に無い値。
    UnknownValue,
    /// 項目が無い。
    MissingField,
    /// 使えない項目がある。
    UnknownField,
    /// 件数・文字数の上限を超えた。
    OverLimit,
    /// 名前・ID・必要な文が空。
    Empty,
    /// ID に使えない文字がある。
    InvalidId,
    /// ID が重なっている。
    DuplicateId,
    /// 指している箱・枠が無い。
    UnknownReference,
    /// 線を表す 1 文に、始点と終点の名前を入れられない。
    InvalidSentence,
    /// 同じ箱どうしの別名の候補。
    SelfAlias,
}

/// 誤り 1 件。どの項目も 1 行で、入力の文字列は整えて短くしてある（AI への再依頼にそのまま使える）。
///
/// **`kind` 以外（`Display`・`Debug` の結果も）は、入力の ID・項目名・値を含む。** 運用のログやトレースには
/// 載せず、[`Issues::counts`] を使う（許可リストの考え方は docs/design.md §4.9）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub kind: IssueKind,
    /// 場所（`edges[3].to` のような道筋）。
    pub path: String,
    /// その箱・線・枠の ID（読めたとき）。
    pub id: Option<String>,
    /// 何が悪いか。
    pub problem: String,
    /// どう直すか。
    pub fix: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path)?;
        if let Some(id) = &self.id {
            write!(f, "（ID「{id}」）")?;
        }
        write!(f, ": {}。直し方: {}", self.problem, self.fix)
    }
}

/// 1 回の検査で見つかった誤り（[`limits::MAX_ISSUES`] 件まで）。表示は 1 件 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issues {
    pub issues: Vec<Issue>,
    /// 件数の上限で載せなかった誤りの数。
    pub omitted: usize,
    /// 種類ごとの件数（載せなかった分も含む）。入力の文字列を含まないので、運用の記録にはこれを使う。
    pub counts: BTreeMap<IssueKind, usize>,
}

impl fmt::Display for Issues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, issue) in self.issues.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{issue}")?;
        }
        if self.omitted > 0 {
            write!(f, "\nほかに {} 件", self.omitted)?;
        }
        Ok(())
    }
}

impl std::error::Error for Issues {}

/// 誤りをためる入れ物。
#[derive(Default)]
pub(crate) struct Found {
    issues: Vec<Issue>,
    omitted: usize,
    counts: BTreeMap<IssueKind, usize>,
}

impl Found {
    pub(crate) fn push(
        &mut self,
        kind: IssueKind,
        path: String,
        id: Option<&str>,
        problem: impl Into<String>,
        fix: impl Into<String>,
    ) {
        *self.counts.entry(kind).or_default() += 1;
        if self.issues.len() >= limits::MAX_ISSUES {
            self.omitted += 1;
            return;
        }
        self.issues.push(Issue {
            kind,
            path,
            id: id.filter(|s| !is_blank(s)).map(shortened),
            problem: problem.into(),
            fix: fix.into(),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }

    pub(crate) fn into_issues(self) -> Issues {
        Issues {
            issues: self.issues,
            omitted: self.omitted,
            counts: self.counts,
        }
    }
}
