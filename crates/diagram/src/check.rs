//! AI の出力の検査。誤りは、場所・何が悪いか・どう直すかを 1 件ずつ、まとめて返す。
//!
//! 大きさ → 形 → 中身（参照・重複・空・1 文の形・上限）の順に見る。形が読めないと参照を確かめられないので、
//! 形の誤りがあるうちは中身の誤りは返さない。

use std::collections::{BTreeMap, BTreeSet};

use crate::form;
use crate::issue::{Found, IssueKind, Issues};
use crate::limits;
use crate::model::{Diagram, Evidence, Node};
use crate::sentence::{fill_marks, fill_sentence, is_form};
use crate::text::{clean, is_blank, is_id, shown};

/// 中身の検査の部品。
impl Found {
    /// 件数の上限。
    fn count(&mut self, path: String, id: Option<&str>, what: &str, len: usize, max: usize) {
        if len > max {
            self.push(
                IssueKind::OverLimit,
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
                IssueKind::OverLimit,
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
            self.push(
                IssueKind::Empty,
                path,
                id,
                format!("{what}が空"),
                "見える文字で書く",
            );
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
                self.push(
                    IssueKind::Empty,
                    path,
                    None,
                    format!("{what}の ID が空"),
                    "短い符号を付ける",
                );
                continue;
            }
            if !is_id(id) {
                self.push(
                    IssueKind::InvalidId,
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
                    IssueKind::DuplicateId,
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
                IssueKind::UnknownReference,
                path,
                id,
                format!("{what}{}が無い", shown(to)),
                format!("{list} にある ID を書くか、その{what}を {list} に足す"),
            );
        } else {
            // 整えて見せると正しい ID と同じに見えることがあるので、文を分ける。
            self.push(
                IssueKind::InvalidId,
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
            IssueKind::InputTooLarge,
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
    /// 中身を検査し、通ったら名前と文の文字を整える（制御文字・改行・見えない文字を除く）。
    ///
    /// 文字数は整える前の値で数える（スキーマの `maxLength` と同じ）。整えて長くなることは無い。
    pub fn check(mut self) -> Result<CheckedDiagram, Issues> {
        let mut found = Found::default();
        let node_ids = self.check_groups_and_nodes(&mut found);
        self.check_edges_and_aliases(&mut found, &node_ids);
        if found.is_empty() {
            self.clean_texts();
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
        let texts = self
            .edges
            .iter_mut()
            .flat_map(|e| [&mut e.text, &mut e.sentence]);
        for s in groups.chain(names).chain(texts) {
            *s = clean(s);
        }
        for n in &mut self.nodes {
            n.kind = n.kind.take().filter(|k| !is_blank(k)).map(|k| clean(&k));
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
            found.chars(
                format!("{path}.kind"),
                id,
                "箱の種類",
                n.kind.as_deref().unwrap_or_default(),
                limits::MAX_KIND_CHARS,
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
            found.chars(
                format!("{path}.text"),
                id,
                "線の文",
                &e.text,
                limits::MAX_EDGE_TEXT_CHARS,
            );
            let sentence = format!("{path}.sentence");
            found.name(
                sentence.clone(),
                id,
                "線を表す 1 文",
                &e.sentence,
                limits::MAX_SENTENCE_CHARS,
            );
            if !is_blank(&e.sentence) && !is_form(&clean(&e.sentence)) {
                found.push(
                    IssueKind::InvalidSentence,
                    sentence,
                    id,
                    format!(
                        "線を表す 1 文{}に、始点と終点の名前を入れられない",
                        shown(&e.sentence)
                    ),
                    "{from} と {to} をこの順に 1 回ずつ書き、どういう関係かの言葉を足す（箱の名前は書かない）",
                );
            }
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
                    IssueKind::SelfAlias,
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

/// 線 1 本の、線の上に描く文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeText<'d> {
    pub edge_id: &'d str,
    /// 空なら、描く文字は無い。
    pub text: String,
}

impl CheckedDiagram {
    /// 線と箱を選んで、小さい図を作る。参照がつながったままになるよう、枠と別名の候補も合わせる。
    pub(crate) fn keep(&self, node: impl Fn(&str) -> bool, edge: impl Fn(usize) -> bool) -> Self {
        // 根拠は長いことがあるので、残すものだけを写す。
        let d = &self.0;
        let nodes: Vec<Node> = d.nodes.iter().filter(|n| node(&n.id)).cloned().collect();
        let used = |id: &str| nodes.iter().any(|n| n.group.as_deref() == Some(id));
        Self(Diagram {
            groups: d.groups.iter().filter(|g| used(&g.id)).cloned().collect(),
            edges: d
                .edges
                .iter()
                .enumerate()
                .filter(|(i, e)| edge(*i) && node(&e.from) && node(&e.to))
                .map(|(_, e)| e.clone())
                .collect(),
            alias_candidates: d
                .alias_candidates
                .iter()
                .filter(|a| node(&a.first) && node(&a.second))
                .cloned()
                .collect(),
            nodes,
        })
    }

    fn names(&self) -> BTreeMap<&str, &str> {
        let nodes = self.0.nodes.iter();
        nodes.map(|n| (n.id.as_str(), n.name.as_str())).collect()
    }

    /// 全部の線の、線の上に描く文字（線の順）。大きさを測るのも描くのも、これを使う。
    ///
    /// 文の中の印 `{from}`・`{to}` を、その線の始点・終点の箱の名前（「」で囲む）に替える。印の無い「始点」「終点」は
    /// 変えない（AI には、使わないよう項目の説明で伝えている）。
    pub fn edge_texts(&self) -> Vec<EdgeText<'_>> {
        let names = self.names();
        let name = |id: &str| names.get(id).copied().unwrap_or_default();
        self.0
            .edges
            .iter()
            .map(|e| EdgeText {
                edge_id: &e.id,
                text: fill_marks(&e.text, name(&e.from), name(&e.to)),
            })
            .collect()
    }

    pub fn diagram(&self) -> &Diagram {
        &self.0
    }

    pub fn into_diagram(self) -> Diagram {
        self.0
    }

    /// 全部の線を 1 文にする（線の順）。形は [`fill_sentence`]。
    /// 向きの取り違えを、人がこの文で確かめる。
    pub fn sentences(&self) -> Vec<EdgeSentence<'_>> {
        let names = self.names();
        // 参照と 1 文の形は検査済みなので、落ちる線は無い。
        self.0
            .edges
            .iter()
            .filter_map(|e| {
                let (from, to) = (names.get(e.from.as_str())?, names.get(e.to.as_str())?);
                Some(EdgeSentence {
                    edge_id: &e.id,
                    text: fill_sentence(&e.sentence, from, to)?,
                })
            })
            .collect()
    }
}
