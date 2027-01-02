//! 案内した場所（ID と名前）を、モデルの外の記録に残さない。
//!
//! 案内は**その発話をした本人が、そのとき見られるもの**なので、後から読む相手や時点では正しくない。
//! - 画面へのイベントと保存するメッセージ: [`Hinted::hide`] が、案内をそのまま写す所（検索の絞り込みと、委譲の
//!   指示文）から外し、`skill` ツールの結果から案内の節を外す。保存した中身は、共有の相手・分岐のコピー・次の発話の
//!   作業記録がそのまま読む。委譲の指示文は、トレースの控えからも外す（[`Hinted::redact`]）。
//!   読む・編集する・移動するファイルの ID と、承認の要求は変えない。承認する人が対象を確かめられなくなるため。
//! - 再開に使うチェックポイント: [`refresh_checkpoint`] が、モデルへ渡す前に今の権限で引き直す。
//!
//! **何を案内したかは本文から読み取らない。** 本文は書いた人の自由で（同じ見出しもありうる）、剪定や要約で形も変わる。
//! 案内した場所と節の始まる位置を控えに持ち、チェックポイントと一緒に保存する（[`Hinted::saved`]）。
//!
//! 実際に検索した範囲と、モデルが指定した範囲は、監査（`rag.search`）に残る。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_core::{document_envelope as envelope, AgentEvent, Checkpoint, MetaToolName, ToolName};
use authz::AuthContext;
use llm_gateway::{Block, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use storage::{NodeKind, StorageService};
use uuid::Uuid;

use super::{guidance, lookup, place, Target, HEADING};
use crate::skill::AppliedSkill;

/// 伏せた ID・名前の代わりに置く文。
const HIDDEN: &str = "（スキルが参考にする場所）";

/// 検索の絞り込みから ID を外したことを、引数の横に残すキー（ツールの引数には無い名前）。
pub(crate) const OMITTED_KEY: &str = "_omitted";

/// [`OMITTED_KEY`] の中身。外した後の引数だけを見ると、全体や別の範囲を探したように読めるため。
const OMITTED_NOTE: &str =
    "スキルが参考にする場所の ID も指定していたが、記録から外した。上の引数は実際の範囲と違う。\
     同じ範囲で探すよう頼まれたら、スキルの今の案内で範囲を確かめ、確かめられなければユーザーに聞く";

/// この run で案内した場所と、`skill` ツールの呼び出し（run の中で共有する）。
#[derive(Clone, Default)]
pub(crate) struct Hinted(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    places: BTreeMap<Uuid, Known>,
    /// 途中で読み込んだスキル（名前 → 案内）。
    loads: BTreeMap<String, Load>,
    /// `skill` ツールの呼び出し（呼び出しの ID → スキルの名前）。
    calls: HashMap<String, String>,
}

/// 指定された場所。名前は、モデルに見せた形（本人に見えず、見せていなければ空）。途中で改名されても、見せた名前は全部持つ。
struct Known {
    kind: NodeKind,
    names: BTreeSet<String>,
}

/// `skill` の結果に付けた案内。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Load {
    /// 案内の節が始まる位置（結果の先頭からのバイト数）。
    at: usize,
    /// 案内した場所。
    places: Vec<Uuid>,
}

/// チェックポイントと一緒に保存する控え。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Saved {
    places: Vec<SavedPlace>,
    loads: BTreeMap<String, Load>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedPlace {
    kind: String,
    id: Uuid,
    names: BTreeSet<String>,
}

/// 伏せる ID と名前。
///
/// 元の文を左から 1 回だけ走査し、各位置で最も長く一致した語を [`HIDDEN`] に置き換える。語を 1 つずつ順に置き換えると、
/// 「場所」のように [`HIDDEN`] に含まれる名前が、置き換えた後の文をまた置き換え、文が際限なく伸びる。
struct Words {
    ids: HashSet<Uuid>,
    only_ids: Matcher,
    all: Matcher,
}

impl Words {
    fn new<'a>(places: impl Iterator<Item = (&'a Uuid, &'a Known)>) -> Words {
        Self::without(places, &HashSet::new())
    }

    /// `keep` の名前は伏せない。
    fn without<'a>(
        places: impl Iterator<Item = (&'a Uuid, &'a Known)>,
        keep: &HashSet<String>,
    ) -> Words {
        let mut ids = HashSet::new();
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for (id, known) in places {
            ids.insert(*id);
            let shown = known.names.iter().filter(|n| !keep.contains(*n));
            names.extend(shown.map(String::as_str).filter(|n| !n.trim().is_empty()));
        }
        // ツールは、ハイフンの無い形や大文字の ID も同じ場所として受け取る。
        let forms: Vec<String> = ids
            .iter()
            .flat_map(|id| [id.hyphenated().to_string(), id.simple().to_string()])
            .collect();
        Words {
            only_ids: Matcher::new(&forms, std::iter::empty()),
            all: Matcher::new(&forms, names.into_iter()),
            ids,
        }
    }

    fn hide_ids(&self, text: &mut String) {
        self.only_ids.replace(text);
    }

    fn hide_all(&self, text: &mut String) {
        self.all.replace(text);
    }

    /// 検索の絞り込みから ID を外す。外したら [`OMITTED_KEY`] を残す。
    fn hide_search(&self, input: &mut Value) {
        let Some(map) = input.as_object_mut() else {
            return;
        };
        let mut omitted = false;
        for key in ["folder_ids", "file_ids"] {
            let Some(Value::Array(items)) = map.get_mut(key) else {
                continue;
            };
            let before = items.len();
            items.retain(|v| {
                let id = v.as_str().and_then(|s| Uuid::parse_str(s.trim()).ok());
                !id.is_some_and(|id| self.ids.contains(&id))
            });
            omitted |= items.len() < before;
            if items.is_empty() {
                map.remove(key);
            }
        }
        if omitted {
            map.insert(OMITTED_KEY.into(), OMITTED_NOTE.into());
        }
        each_text(input, &mut |s| self.hide_ids(s));
    }

    /// 委譲の指示文と計画（モデルの自由記述）から ID と名前を伏せる。
    fn hide_prose(&self, input: &mut Value) {
        each_text(input, &mut |s| self.hide_all(s));
    }
}

/// 語の集まり（先頭のバイトごと・長い順）。
struct Matcher(HashMap<u8, Vec<Word>>);

struct Word {
    text: String,
    /// ID か（英字の大文字と小文字を区別しない）。名前は見せた形のまま比べる。
    id: bool,
}

impl Word {
    fn matches(&self, before: Option<char>, text: &str) -> bool {
        let Some((head, rest)) = text.split_at_checked(self.text.len()) else {
            return false;
        };
        if self.id {
            return head.eq_ignore_ascii_case(&self.text);
        }
        // 「IT」で「GitHub」や「ITEM」を崩さない。端が英数字の名前は、英数字に続くところでは一致としない。
        let joined = |a: Option<char>, b: Option<char>| {
            a.is_some_and(|c| c.is_ascii_alphanumeric())
                && b.is_some_and(|c| c.is_ascii_alphanumeric())
        };
        head == self.text
            && !joined(before, head.chars().next())
            && !joined(head.chars().last(), rest.chars().next())
    }
}

impl Matcher {
    fn new<'a>(ids: &[String], names: impl Iterator<Item = &'a str>) -> Matcher {
        let ids = ids.iter().map(|s| (s.as_str(), true));
        let mut by_first: HashMap<u8, Vec<Word>> = HashMap::new();
        for (text, id) in ids.chain(names.map(|s| (s, false))) {
            if let Some(first) = text.bytes().next() {
                let words = by_first.entry(first.to_ascii_lowercase()).or_default();
                words.push(Word {
                    text: text.to_string(),
                    id,
                });
            }
        }
        for words in by_first.values_mut() {
            words.sort_by_key(|w| std::cmp::Reverse(w.text.len()));
        }
        Matcher(by_first)
    }

    /// `text` の先頭に一致する、最も長い語の長さ。`before` は直前の文字。
    fn at(&self, before: Option<char>, text: &str) -> Option<usize> {
        let first = text.bytes().next()?.to_ascii_lowercase();
        let hit = self.0.get(&first)?.iter().find(|w| w.matches(before, text));
        hit.map(|w| w.text.len())
    }

    fn replace(&self, text: &mut String) {
        let mut out = String::new();
        let (mut copied, mut at) = (0, 0);
        let mut before = None;
        while let Some(c) = text[at..].chars().next() {
            if let Some(len) = self.at(before, &text[at..]) {
                out.push_str(&text[copied..at]);
                out.push_str(HIDDEN);
                at += len;
                copied = at;
                before = text[..at].chars().last();
            } else {
                at += c.len_utf8();
                before = Some(c);
            }
        }
        if copied > 0 {
            out.push_str(&text[copied..]);
            *text = out;
        }
    }
}

/// JSON の中の文を 1 つずつ渡す。決まった語だけが入る欄（役割・状態）は渡さない。
fn each_text(value: &mut Value, f: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(s) => f(s),
        Value::Array(items) => {
            for v in items {
                each_text(v, f);
            }
        }
        Value::Object(map) => {
            for (key, v) in map {
                if !matches!(key.as_str(), "role" | "stop" | "status") {
                    each_text(v, f);
                }
            }
        }
        _ => {}
    }
}

impl Hinted {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 指定された場所と、そのうち本人に見えた（モデルに見せる）ものの名前を覚える。
    pub(super) fn remember(&self, targets: &[Target], names: &HashMap<Uuid, String>) {
        let mut state = self.state();
        for (kind, id) in targets {
            let known = state.places.entry(*id).or_insert(Known {
                kind: *kind,
                names: BTreeSet::new(),
            });
            if let Some(name) = names.get(id) {
                known.names.insert(envelope::name(name));
            }
        }
    }

    /// 途中で読み込んだスキルの案内が、結果のどこから始まるかを覚える。
    /// `name` は、モデルが `skill` ツールに渡した名前。
    pub(crate) fn loaded(&self, name: &str, skill: &AppliedSkill, at: usize) {
        let places = skill.places.iter().map(|p| p.id).collect();
        self.state()
            .loads
            .insert(name.to_string(), Load { at, places });
    }

    /// 控えを、チェックポイントと一緒に保存する形にする。
    pub(crate) fn saved(&self) -> Saved {
        let state = self.state();
        let places = state.places.iter().map(|(id, known)| SavedPlace {
            kind: known.kind.as_str().into(),
            id: *id,
            names: known.names.clone(),
        });
        Saved {
            places: places.collect(),
            loads: state.loads.clone(),
        }
    }

    /// 保存した控えを戻す（再開した run が、止まる前に案内したものも外せるように）。
    pub(crate) fn restore(&self, saved: Saved) {
        let mut state = self.state();
        for SavedPlace { kind, id, names } in saved.places {
            let Some(kind) = NodeKind::parse(&kind) else {
                continue;
            };
            let known = state.places.entry(id).or_insert(Known {
                kind,
                names: BTreeSet::new(),
            });
            known.names.extend(names);
        }
        state.loads.extend(saved.loads);
    }

    /// 委譲の指示文をトレースの控えに残すときに、案内の中身を外す。
    pub(crate) fn redact(&self, text: &str) -> String {
        let mut text = text.to_string();
        Words::new(self.state().places.iter()).hide_all(&mut text);
        text
    }

    /// 画面へ流し、メッセージに残すイベントから、案内の中身を外す（モデルの文脈は変えない）。
    pub(crate) fn hide(&self, mut event: AgentEvent) -> AgentEvent {
        let mut state = self.state();
        match &mut event {
            AgentEvent::ToolCall {
                id, name, input, ..
            } => match ToolName::parse(name) {
                Some(ToolName::Skill) => {
                    if let Some(skill) = skill_arg(input) {
                        state.calls.insert(id.clone(), skill);
                    }
                }
                Some(ToolName::DocSearch) => Words::new(state.places.iter()).hide_search(input),
                Some(ToolName::Subagent) => Words::new(state.places.iter()).hide_prose(input),
                None if MetaToolName::parse(name) == Some(MetaToolName::Plan) => {
                    Words::new(state.places.iter()).hide_prose(input);
                }
                _ => {}
            },
            AgentEvent::PlanUpdated(plan) => {
                let words = Words::new(state.places.iter());
                for task in &mut plan.subtasks {
                    words.hide_all(&mut task.title);
                }
            }
            // 呼び出しの ID やツール名は、画面が呼び出しと結び付けるのに使うので変えない。
            AgentEvent::SubagentRun { subagent } => {
                let words = Words::new(state.places.iter());
                for key in ["objective", "boundary"] {
                    if let Some(Value::String(text)) = subagent.get_mut(key) {
                        words.hide_all(text);
                    }
                }
            }
            AgentEvent::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                if let Some(load) = state
                    .calls
                    .get(tool_call_id)
                    .and_then(|s| state.loads.get(s))
                {
                    if !cut_section(content, load) {
                        // 途中が省かれるなどで位置が合わないときは、語で外す。
                        state.words_of(load).hide_all(content);
                    }
                }
            }
            _ => {}
        }
        event
    }
}

impl State {
    fn words_of(&self, load: &Load) -> Words {
        Words::new(
            self.places
                .iter()
                .filter(|(id, _)| load.places.contains(id)),
        )
    }
}

/// `skill` ツールの引数のスキル名（ツールと同じく前後の空白を除く）。
fn skill_arg(input: &Value) -> Option<String> {
    Some(input.get("name")?.as_str()?.trim().to_string())
}

/// 案内の節を、控えた位置で切り落とす（その位置に節が無ければ何もせず `false`）。
fn cut_section(content: &mut String, load: &Load) -> bool {
    let section = content.get(load.at..).and_then(|t| t.strip_prefix("\n\n"));
    let found = section.is_some_and(|t| t.starts_with(HEADING));
    if found {
        content.truncate(load.at);
    }
    found
}

/// 再開の前に、保存した文脈の中の案内を**今の権限で**引き直す。見られなくなったものは、案内からも、過去の
/// 検索・委譲・計画の引数からも、計画と要約からも外す。引けない（検索が配線されていない）ときは全部外す。
///
/// 控え（[`Hinted::restore`]）を戻し、ピンの案内を付けた（[`super::attach`]）後に呼ぶ。
pub(crate) async fn refresh_checkpoint(
    storage: Option<&Arc<StorageService>>,
    ctx: &AuthContext,
    hinted: &Hinted,
    checkpoint: &mut Checkpoint,
) {
    let targets: Vec<Target> = {
        let state = hinted.state();
        state.places.iter().map(|(id, k)| (k.kind, *id)).collect()
    };
    if targets.is_empty() {
        return;
    }
    let names = match storage {
        Some(storage) => lookup(storage, ctx, targets.clone()).await,
        None => HashMap::new(),
    };
    rebuild(checkpoint, &hinted.state(), &names);
    hinted.remember(&targets, &names);
}

/// `names`（今見られるもの）だけで案内を組み直し、残りを過去の引数と要約から伏せる。
fn rebuild(checkpoint: &mut Checkpoint, state: &State, names: &HashMap<Uuid, String>) {
    // 同じ名前の、今も見られる場所があれば、名前は伏せない。
    let visible: HashSet<String> = names.values().map(|n| envelope::name(n)).collect();
    let gone = state
        .places
        .iter()
        .filter(|(id, _)| !names.contains_key(id));
    let gone = Words::without(gone, &visible);
    // 計画と、ハーネスが文脈に書き足した要約・連絡（利用者の発言の原文は変えない）。
    checkpoint.edit_carried_text(&mut |s| gone.hide_all(s));

    let mut calls: HashMap<String, &Load> = HashMap::new();
    for message in &mut checkpoint.messages {
        let role = message.role;
        for block in &mut message.content {
            match block {
                Block::ToolUse { id, name, input } => match ToolName::parse(name) {
                    Some(ToolName::Skill) => {
                        let load = skill_arg(input).and_then(|s| state.loads.get(&s));
                        calls.extend(load.map(|l| (id.clone(), l)));
                    }
                    Some(ToolName::DocSearch) => gone.hide_search(input),
                    Some(ToolName::Subagent) => gone.hide_prose(input),
                    None if MetaToolName::parse(name) == Some(MetaToolName::Plan) => {
                        gone.hide_prose(input);
                    }
                    _ => each_text(input, &mut |s| gone.hide_ids(s)),
                },
                Block::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    let Some(load) = calls.get(tool_use_id) else {
                        continue;
                    };
                    if cut_section(content, load) {
                        let targets = load.places.iter().filter_map(|id| {
                            let known = state.places.get(id)?;
                            place(names, (known.kind, *id))
                        });
                        if let Some(text) = guidance(&targets.collect::<Vec<_>>()) {
                            content.push_str("\n\n");
                            content.push_str(&text);
                        }
                    } else {
                        gone.hide_all(content);
                    }
                }
                Block::Text { text } if role == Role::Assistant => gone.hide_ids(text),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::Place;
    use super::*;
    use llm_gateway::{Message, Role};
    use serde_json::json;

    fn places() -> Vec<Place> {
        [(NodeKind::Folder, "規程集"), (NodeKind::File, "旅費.pdf")]
            .map(|(kind, name)| Place {
                kind,
                id: Uuid::new_v4(),
                name: name.into(),
            })
            .to_vec()
    }

    fn call(id: &str, name: &str, input: Value) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            name: name.into(),
            input,
            step: 0,
        }
    }

    fn result(id: &str, content: &str) -> AgentEvent {
        AgentEvent::ToolResult {
            tool_call_id: id.into(),
            ok: true,
            content: content.into(),
        }
    }

    /// `places` を案内した run（スキル `s` を途中で読み込み、`body` の後に案内が付いた）。
    fn hinted(places: &[Place], body: &str) -> Hinted {
        let hinted = Hinted::default();
        let targets: Vec<Target> = places.iter().map(|p| (p.kind, p.id)).collect();
        hinted.remember(
            &targets,
            &places.iter().map(|p| (p.id, p.name.clone())).collect(),
        );
        hinted.state().loads.insert(
            "s".into(),
            Load {
                at: body.len(),
                places: places.iter().map(|p| p.id).collect(),
            },
        );
        hinted
    }

    fn with_guidance(body: &str, places: &[Place]) -> String {
        format!("{body}\n\n{}", guidance(places).unwrap())
    }

    const BODY: &str = "# Skill: s\n\n本文";

    fn input(hinted: &Hinted, e: AgentEvent) -> Value {
        match hinted.hide(e) {
            AgentEvent::ToolCall { input, .. } => input,
            _ => unreachable!(),
        }
    }

    fn content(hinted: &Hinted, e: AgentEvent) -> String {
        match hinted.hide(e) {
            AgentEvent::ToolResult { content, .. } => content,
            _ => unreachable!(),
        }
    }

    /// 絞り込みを全部・一部外した検索は、外したことが残る（引数だけだと、全体や別の範囲を探したように読める）。
    #[test]
    fn narrowed_searches_lose_hinted_ids_but_say_so() {
        let places = places();
        let (folder, file, other) = (places[0].id, places[1].id, Uuid::new_v4());
        let hinted = hinted(&places, BODY);
        let search = |args: Value| input(&hinted, call("a", "doc_search", args));
        assert_eq!(
            search(json!({ "query": "旅費", "folder_ids": [folder], "file_ids": [file] })),
            json!({ "query": "旅費", OMITTED_KEY: OMITTED_NOTE })
        );
        assert_eq!(
            search(json!({ "query": "旅費", "folder_ids": [folder, other] })),
            json!({ "query": "旅費", "folder_ids": [other], OMITTED_KEY: OMITTED_NOTE })
        );
        let untouched = json!({ "query": "旅費", "folder_ids": [other] });
        assert_eq!(search(untouched.clone()), untouched);
    }

    /// 委譲の記録（呼び出し・担当範囲・トレースの控え）には、ID も名前も残らない。
    #[test]
    fn delegation_records_lose_ids_and_names() {
        let places = places();
        let folder = places[0].id;
        let hinted = hinted(&places, BODY);
        let args = json!({
            "objective": format!("規程集（{folder}）と旅費.pdf を調べる"),
            "boundary": "規程集の中",
            "role": "research",
        });
        let run = match hinted.hide(AgentEvent::SubagentRun {
            subagent: args.clone(),
        }) {
            AgentEvent::SubagentRun { subagent } => subagent,
            _ => unreachable!(),
        };
        for seen in [input(&hinted, call("b", "subagent", args.clone())), run] {
            let text = seen.to_string();
            assert!(!text.contains(&folder.to_string()), "{text}");
            assert!(
                !text.contains("規程集") && !text.contains("旅費.pdf"),
                "{text}"
            );
            assert!(text.contains("を調べる") && seen["role"] == "research");
        }
        let preview = hinted.redact(args["objective"].as_str().unwrap());
        assert!(!preview.contains("規程集") && !preview.contains(&folder.to_string()));
    }

    /// 伏せた後の文に含まれる語と同じ名前が多くても、置き換えは重ならず、長さは元の文に比例する。
    #[test]
    fn names_inside_the_placeholder_do_not_multiply() {
        let places: Vec<Place> = ["場", "所", "参考", "スキル", "場所"]
            .iter()
            .cycle()
            .take(100)
            .map(|name| Place {
                kind: NodeKind::Folder,
                id: Uuid::new_v4(),
                name: (*name).into(),
            })
            .collect();
        let hinted = hinted(&places, BODY);
        assert_eq!(
            hinted.redact("場所を調べる。参考"),
            format!("{HIDDEN}を調べる。{HIDDEN}")
        );
        let long = "場所".repeat(1_000);
        assert_eq!(hinted.redact(&long), HIDDEN.repeat(1_000));
    }

    /// ツールが同じ場所として受け取る ID の別表記も外れる。
    #[test]
    fn other_spellings_of_an_id_are_hidden_too() {
        let places = places();
        let folder = places[0].id;
        let hinted = hinted(&places, BODY);
        for id in [
            folder.to_string().to_uppercase(),
            folder.simple().to_string(),
            folder.urn().to_string(),
            format!(" {} ", folder.braced()),
        ] {
            let args = json!({ "folder_ids": [id] });
            assert_eq!(
                input(&hinted, call("a", "doc_search", args)),
                json!({ OMITTED_KEY: OMITTED_NOTE })
            );
            let text = hinted.redact(&id).to_lowercase();
            assert!(!text.contains(&folder.simple().to_string()), "{text}");
            assert!(!text.contains(&folder.to_string()), "{text}");
        }
    }

    /// 短い英字の名前で、単語・URL・呼び出しの ID の途中を置き換えない。
    #[test]
    fn short_names_do_not_break_words_urls_or_call_ids() {
        let places = ["IT", "call", "A"].map(|name| Place {
            kind: NodeKind::Folder,
            id: Uuid::new_v4(),
            name: name.into(),
        });
        let hinted = hinted(&places, BODY);
        let kept = "GitHub の ITEM と https://example.com/site/it?q=Apple";
        assert_eq!(hinted.redact(kept), kept);
        assert_eq!(
            hinted.redact("IT を調べる。社内IT規程"),
            format!("{HIDDEN} を調べる。社内{HIDDEN}規程")
        );
        let run = json!({
            "tool_call_id": "call-A",
            "objective": "IT を調べる",
            "tool_calls": { "A": 1 },
        });
        let AgentEvent::SubagentRun { subagent } =
            hinted.hide(AgentEvent::SubagentRun { subagent: run })
        else {
            unreachable!()
        };
        assert_eq!(
            subagent,
            json!({
                "tool_call_id": "call-A",
                "objective": format!("{HIDDEN} を調べる"),
                "tool_calls": { "A": 1 },
            })
        );
    }

    /// 計画の題（呼び出しと、画面へ流す計画）にも残らない。状態は変えない。
    #[test]
    fn plans_lose_ids_and_names() {
        let hinted = hinted(&places(), BODY);
        let tasks = json!({ "subtasks": [{ "title": "規程集を調べる", "status": "doing" }] });
        let seen = input(&hinted, call("p", "plan", tasks));
        assert_eq!(seen["subtasks"][0]["status"], "doing");
        assert_eq!(seen["subtasks"][0]["title"], format!("{HIDDEN}を調べる"));
        let AgentEvent::PlanUpdated(plan) =
            hinted.hide(AgentEvent::PlanUpdated(plan_of("規程集を調べる")))
        else {
            unreachable!()
        };
        assert_eq!(plan.subtasks[0].title, format!("{HIDDEN}を調べる"));
    }

    fn plan_of(title: &str) -> agent_core::Plan {
        let task = agent_core::Subtask {
            id: "1".into(),
            title: title.into(),
            status: agent_core::SubtaskStatus::Doing,
        };
        agent_core::Plan {
            subtasks: vec![task],
            revision: 1,
        }
    }

    /// 案内の節だけが外れる。書いた人の本文に同じ見出しがあっても切らない。
    #[test]
    fn only_the_generated_section_is_cut() {
        let places = places();
        let body = format!("# Skill: s\n\n前\n\n{HEADING}\n社内規程を見る。\n\n後の手順");
        let hinted = hinted(&places, &body);
        input(&hinted, call("c", "skill", json!({ "name": " s " })));
        input(&hinted, call("d", "skill", json!({ "name": "other" })));
        let full = with_guidance(&body, &places);
        assert_eq!(content(&hinted, result("c", &full)), body);
        // 案内の付かなかったスキルと、ほかのツールの結果はそのまま。
        assert_eq!(content(&hinted, result("d", &body)), body);
        assert_eq!(content(&hinted, result("a", &full)), full);
    }

    /// 参考にするファイルを編集・移動するとき、承認する人と作業の一覧は対象の ID から名前を引く。
    #[test]
    fn operation_targets_and_approvals_keep_their_ids() {
        let places = places();
        let (folder, file) = (places[0].id, places[1].id);
        let hinted = hinted(&places, BODY);
        for (name, input) in [
            ("doc_read", json!({ "file_id": file })),
            ("csv.write", json!({ "parent_id": folder })),
            (
                "office.excel_edit",
                json!({ "node_id": file, "summary": "3 行目を消す" }),
            ),
            (
                "drive.move",
                json!({ "node_id": file, "destination_folder_id": folder }),
            ),
        ] {
            let approval = AgentEvent::ApprovalRequested {
                tool_call_id: "a".into(),
                name: name.into(),
                input: input.clone(),
                reason: String::new(),
            };
            for event in [call("a", name, input), approval] {
                assert_eq!(hinted.hide(event.clone()), event);
            }
        }
    }

    fn checkpoint(messages: Vec<Message>) -> Checkpoint {
        Checkpoint::start(messages)
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![Block::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        }
    }

    fn tool_result(id: &str, content: String) -> Message {
        Message {
            role: Role::Tool,
            content: vec![Block::ToolResult {
                tool_use_id: id.into(),
                content,
                is_error: false,
                tool_references: vec![],
            }],
        }
    }

    /// 保存した控えを、別のワーカーが戻して引き直す。
    fn resume(
        hinted: &Hinted,
        checkpoint: &mut Checkpoint,
        names: &HashMap<Uuid, String>,
    ) -> String {
        let saved = serde_json::to_value(hinted.saved()).unwrap();
        let other = Hinted::default();
        other.restore(serde_json::from_value(saved).unwrap());
        rebuild(checkpoint, &other.state(), names);
        serde_json::to_string(&checkpoint.messages).unwrap()
    }

    #[test]
    fn resumed_context_keeps_only_places_still_visible() {
        let places = places();
        let (folder, file) = (places[0].id, places[1].id);
        let hinted = hinted(&places, BODY);
        let mut cp = checkpoint(vec![
            tool_use("s", "skill", json!({ "name": "s" })),
            tool_result("s", with_guidance(BODY, &places)),
            tool_use(
                "d",
                "doc_search",
                json!({ "folder_ids": [folder], "file_ids": [file] }),
            ),
        ]);
        // フォルダーの共有だけが外れた。
        let text = resume(
            &hinted,
            &mut cp,
            &HashMap::from([(file, "旅費.pdf".into())]),
        );
        assert!(
            !text.contains(&folder.to_string()) && !text.contains("規程集"),
            "{text}"
        );
        assert!(text.contains(&file.to_string()) && text.contains("旅費.pdf"));
        // 引けなければ全部外す（指示文は残る）。
        let text = resume(&hinted, &mut cp, &HashMap::new());
        assert!(
            !text.contains(&file.to_string()) && !text.contains(HEADING),
            "{text}"
        );
        assert!(text.contains("本文"));
    }

    /// 読み込んだ結果が剪定・要約で形を変えた後でも、外れた場所の ID と名前は再開したモデルに渡らない。
    #[test]
    fn pruned_and_summarized_context_loses_revoked_places() {
        let places = places();
        let folder = places[0].id;
        let hinted = hinted(&places, BODY);
        let full = with_guidance(BODY, &places);
        let middle = full.find("規程集").unwrap() - 60;
        let summary = format!(
            "{}\n規程集（{folder}）を検索した",
            llm_gateway::SUMMARY_MARK
        );
        let mut cp = checkpoint(vec![
            Message::text(Role::User, summary),
            tool_use("s", "skill", json!({ "name": "s" })),
            // 先頭が落ちて、節の始まりが控えた位置に無い。
            tool_result("s", format!("…{}", full.get(middle..).unwrap_or(&full))),
            // 先頭だけが残り、案内が消えている。
            tool_use("t", "skill", json!({ "name": "s" })),
            tool_result("t", "# Skill: s…（省略）".into()),
            tool_use("d", "doc_search", json!({ "folder_ids": [folder] })),
            tool_use("m", "drive.move", json!({ "node_id": folder })),
            tool_use("u", "subagent", json!({ "objective": "規程集を調べる" })),
            Message::text(Role::Assistant, format!("{folder} を見ました")),
        ]);
        let text = resume(&hinted, &mut cp, &HashMap::new());
        assert!(
            !text.contains(&folder.to_string()) && !text.contains("規程集"),
            "{text}"
        );
        assert!(text.contains("を検索した") && text.contains("（省略）"));
    }

    /// 途中で改名された場所は、前の名前も外れる。計画も同じ。利用者の発言の原文は変えない。
    #[test]
    fn renamed_places_and_plans_are_cleaned_but_user_words_are_kept() {
        let places = places();
        let folder = places[0].id;
        let hinted = hinted(&places, BODY);
        let target = [(NodeKind::Folder, folder)];
        hinted.remember(&target, &HashMap::from([(folder, "新規程".into())]));
        let summary = format!(
            "{}\n規程集と新規程を見た\n\n## 利用者の発言（原文）\n- 規程集だけを使う\n\n## 現在の計画\n- 規程集",
            llm_gateway::SUMMARY_MARK
        );
        let mut cp = checkpoint(vec![
            Message::text(Role::User, summary),
            tool_use("p", "plan", json!({ "subtasks": [{ "title": "規程集" }] })),
        ]);
        cp.plan = plan_of("新規程を調べる");
        let text = resume(&hinted, &mut cp, &HashMap::new());
        assert!(!text.contains("新規程"), "{text}");
        assert_eq!(text.matches("規程集").count(), 1, "{text}");
        assert!(text.contains("- 規程集だけを使う"), "{text}");
        assert_eq!(cp.plan.subtasks[0].title, format!("{HIDDEN}を調べる"));
    }
}
