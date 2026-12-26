//! AI の出力の検査。誤りは、場所・何が悪いか・どう直すかを 1 件ずつ、まとめて返す。
//!
//! 大きさ → 形 → 中身（参照・重複・空・向き・上限）の順に見る。形が読めないと参照を確かめられないので、
//! 形の誤りがあるうちは中身の誤りは返さない。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::form;
use crate::limits;
use crate::model::{Diagram, Evidence};
use crate::text::{clean, is_blank, is_id, shortened, shown};
use crate::vocabulary::{relation_sentence, RelationKind};

/// 誤り 1 件。どの項目も 1 行で、入力の文字列は整えて短くしてある（AI への再依頼や記録にそのまま使える）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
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
}

impl Found {
    pub(crate) fn push(
        &mut self,
        path: String,
        id: Option<&str>,
        problem: impl Into<String>,
        fix: impl Into<String>,
    ) {
        if self.issues.len() >= limits::MAX_ISSUES {
            self.omitted += 1;
            return;
        }
        self.issues.push(Issue {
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
        }
    }

    /// 件数の上限。
    fn count(&mut self, path: String, id: Option<&str>, what: &str, len: usize, max: usize) {
        if len > max {
            self.push(
                path,
                id,
                format!("{what}が {len} 件ある（上限 {max} 件）"),
                format!("大事なものに絞って {max} 件以内にする"),
            );
        }
    }

    /// 文字数の上限。
    fn chars(&mut self, path: String, id: Option<&str>, what: &str, s: &str, max: usize) {
        let len = s.chars().count();
        if len > max {
            self.push(
                path,
                id,
                format!("{what}が {len} 文字ある（上限 {max} 文字）"),
                format!("{max} 文字以内に縮める"),
            );
        }
    }

    /// 空にできない名前。
    fn name(&mut self, path: String, id: Option<&str>, what: &str, s: &str, max: usize) {
        if is_blank(s) {
            self.push(path, id, format!("{what}が空"), "見える文字で名前を書く");
        } else {
            self.chars(path, id, what, s, max);
        }
    }

    /// 一覧 1 つ分の ID を確かめて、使える ID の集合を返す。
    fn ids<'d>(
        &mut self,
        list: &str,
        what: &str,
        ids: impl Iterator<Item = &'d str>,
    ) -> BTreeSet<&'d str> {
        let mut first: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, id) in ids.enumerate() {
            let path = format!("{list}[{i}].id");
            if is_blank(id) {
                self.push(path, None, format!("{what}の ID が空"), "短い符号を付ける");
                continue;
            }
            if !is_id(id) {
                self.push(
                    path.clone(),
                    Some(id),
                    format!("{what}の ID に使えない文字がある"),
                    "半角の英数字と _ - だけの短い符号にする（指している側も直す）",
                );
            }
            self.chars(
                path.clone(),
                Some(id),
                &format!("{what}の ID"),
                id,
                limits::MAX_ID_CHARS,
            );
            if let Some(earlier) = first.get(id) {
                self.push(
                    path,
                    Some(id),
                    format!(
                        "{what}の ID {}が {list}[{earlier}] と重なっている",
                        shown(id)
                    ),
                    "別の ID にする（指している側も確かめる）",
                );
            } else {
                first.insert(id, i);
            }
        }
        first.into_keys().collect()
    }

    /// 一覧にある ID を指しているか。
    fn target(
        &mut self,
        path: String,
        id: Option<&str>,
        (list, what): (&str, &str),
        known: &BTreeSet<&str>,
        to: &str,
    ) {
        if known.contains(to) {
            return;
        }
        if is_id(to) {
            self.push(
                path,
                id,
                format!("{what}{}が無い", shown(to)),
                format!("{list} にある ID を書くか、その{what}を {list} に足す"),
            );
        } else {
            // 整えて見せると正しい ID と同じに見えることがあるので、文を分ける。
            self.push(
                path,
                id,
                format!(
                    "{what}の ID {}が空か、使えない文字（空白・見えない文字など）を含む",
                    shown(to)
                ),
                format!("{list} にある ID をそのまま書く"),
            );
        }
    }

    fn evidence(&mut self, path: &str, id: &str, evidence: &[Evidence]) {
        let id = Some(id);
        self.count(
            format!("{path}.evidence"),
            id,
            "根拠",
            evidence.len(),
            limits::MAX_EVIDENCE,
        );
        for (i, e) in evidence.iter().enumerate() {
            self.chars(
                format!("{path}.evidence[{i}].source_id"),
                id,
                "資料の ID",
                &e.source_id,
                limits::MAX_SOURCE_ID_CHARS,
            );
            self.chars(
                format!("{path}.evidence[{i}].excerpt"),
                id,
                "抜き書き",
                &e.excerpt,
                limits::MAX_EXCERPT_CHARS,
            );
        }
    }
}

/// AI の出力（JSON の文字列）を読んで検査する。
pub fn parse(json: &str) -> Result<CheckedDiagram, Issues> {
    if json.len() > limits::MAX_INPUT_BYTES {
        let mut found = Found::default();
        found.push(
            form::whole(),
            None,
            format!(
                "入力が {} バイトある（上限 {} バイト）",
                json.len(),
                limits::MAX_INPUT_BYTES
            ),
            "箱・線・根拠を減らす",
        );
        return Err(found.into_issues());
    }
    form::read(json)?.check()
}

impl Diagram {
    /// 名前と文の文字を整えて（制御文字・改行・見えない文字を除く）、中身を検査する。
    pub fn check(mut self) -> Result<CheckedDiagram, Issues> {
        self.clean_texts();
        let mut found = Found::default();
        let node_ids = self.check_groups_and_nodes(&mut found);
        self.check_edges_and_aliases(&mut found, &node_ids);
        if found.is_empty() {
            Ok(CheckedDiagram(self))
        } else {
            Err(found.into_issues())
        }
    }

    fn clean_texts(&mut self) {
        let groups = self.groups.iter_mut().map(|g| &mut g.name);
        let names = self.nodes.iter_mut().flat_map(|n| {
            let attributes = n.attributes.iter_mut();
            std::iter::once(&mut n.name)
                .chain(attributes.flat_map(|a| [&mut a.label, &mut a.value]))
        });
        let texts = self.edges.iter_mut().map(|e| &mut e.text);
        for s in groups.chain(names).chain(texts) {
            *s = clean(s);
        }
    }

    /// 箱の ID の集合を返す（線と別名の参照を確かめるのに使う）。
    fn check_groups_and_nodes(&self, found: &mut Found) -> BTreeSet<&str> {
        let (groups, nodes) = (&self.groups, &self.nodes);
        found.count(
            "groups".into(),
            None,
            "枠",
            groups.len(),
            limits::MAX_GROUPS,
        );
        found.count("nodes".into(), None, "箱", nodes.len(), limits::MAX_NODES);
        let node_ids = found.ids("nodes", "箱", nodes.iter().map(|n| n.id.as_str()));
        let group_ids = found.ids("groups", "枠", groups.iter().map(|g| g.id.as_str()));
        for (i, g) in groups.iter().enumerate() {
            found.name(
                format!("groups[{i}].name"),
                Some(&g.id),
                "枠の名前",
                &g.name,
                limits::MAX_NAME_CHARS,
            );
        }
        for (i, n) in nodes.iter().enumerate() {
            let path = format!("nodes[{i}]");
            let id = Some(n.id.as_str());
            found.name(
                format!("{path}.name"),
                id,
                "箱の名前",
                &n.name,
                limits::MAX_NAME_CHARS,
            );
            found.count(
                format!("{path}.attributes"),
                id,
                "属性",
                n.attributes.len(),
                limits::MAX_ATTRIBUTES,
            );
            for (j, a) in n.attributes.iter().enumerate() {
                found.name(
                    format!("{path}.attributes[{j}].label"),
                    id,
                    "属性の項目名",
                    &a.label,
                    limits::MAX_ATTRIBUTE_LABEL_CHARS,
                );
                found.chars(
                    format!("{path}.attributes[{j}].value"),
                    id,
                    "属性の値",
                    &a.value,
                    limits::MAX_ATTRIBUTE_VALUE_CHARS,
                );
            }
            if let Some(group) = &n.group {
                let path = format!("{path}.group");
                found.target(path, id, ("groups", "枠"), &group_ids, group);
            }
            found.evidence(&path, &n.id, &n.evidence);
        }
        node_ids
    }

    fn check_edges_and_aliases(&self, found: &mut Found, node_ids: &BTreeSet<&str>) {
        let (edges, aliases) = (&self.edges, &self.alias_candidates);
        let nodes = ("nodes", "箱");
        found.count("edges".into(), None, "線", edges.len(), limits::MAX_EDGES);
        found.ids("edges", "線", edges.iter().map(|e| e.id.as_str()));
        for (i, e) in edges.iter().enumerate() {
            let path = format!("edges[{i}]");
            let id = Some(e.id.as_str());
            found.target(format!("{path}.from"), id, nodes, node_ids, &e.from);
            found.target(format!("{path}.to"), id, nodes, node_ids, &e.to);
            let spec = e.kind.spec();
            if spec.form(e.direction).is_none() {
                found.push(
                    format!("{path}.direction"),
                    id,
                    format!(
                        "{}（{}）の線に {} は使えない",
                        e.kind.code(),
                        spec.label,
                        e.direction.code()
                    ),
                    format!("{} にする", spec.directions()),
                );
            }
            if e.kind == RelationKind::Other && is_blank(&e.text) {
                found.push(
                    format!("{path}.text"),
                    id,
                    format!("{}（{}）の線の文が空", e.kind.code(), spec.label),
                    "何の関係かを短く書くか、当てはまる種類に替える",
                );
            }
            found.chars(
                format!("{path}.text"),
                id,
                "線の文",
                &e.text,
                limits::MAX_EDGE_TEXT_CHARS,
            );
            found.evidence(&path, &e.id, &e.evidence);
        }
        found.count(
            "alias_candidates".into(),
            None,
            "別名の候補",
            aliases.len(),
            limits::MAX_ALIAS_CANDIDATES,
        );
        for (i, a) in aliases.iter().enumerate() {
            let path = format!("alias_candidates[{i}]");
            found.target(format!("{path}.first"), None, nodes, node_ids, &a.first);
            found.target(format!("{path}.second"), None, nodes, node_ids, &a.second);
            if a.first == a.second {
                found.push(
                    path,
                    None,
                    format!("同じ箱{}どうしの組になっている", shown(&a.first)),
                    "別の箱の ID にするか、この組を消す",
                );
            }
        }
    }
}

/// 検査を通った図。ID は重ならず、参照は全部つながり、名前と文は 1 行に整っている。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedDiagram(Diagram);

/// 線 1 本を 1 文にしたもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeSentence<'d> {
    pub edge_id: &'d str,
    pub text: String,
}

impl CheckedDiagram {
    pub fn diagram(&self) -> &Diagram {
        &self.0
    }

    pub fn into_diagram(self) -> Diagram {
        self.0
    }

    /// 全部の線を 1 文にする（線の順）。形は [`relation_sentence`]。
    pub fn sentences(&self) -> Vec<EdgeSentence<'_>> {
        let names: BTreeMap<&str, &str> = self
            .0
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.name.as_str()))
            .collect();
        // 参照と向きは検査済みなので、落ちる線は無い。
        self.0
            .edges
            .iter()
            .filter_map(|e| {
                let (from, to) = (names.get(e.from.as_str())?, names.get(e.to.as_str())?);
                Some(EdgeSentence {
                    edge_id: &e.id,
                    text: relation_sentence(e.kind, e.direction, from, to, &e.text)?,
                })
            })
            .collect()
    }
}
