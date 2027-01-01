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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_core::{document_envelope as envelope, AgentEvent, Checkpoint, ToolName};
use authz::AuthContext;
use llm_gateway::{Block, Role, SUMMARY_MARK};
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
     同じ範囲で探すときは、スキルの今の案内にある ID を使う";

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

/// 指定された場所。名前は、モデルに見せた形（本人に見えず、見せていなければ `None`）。
struct Known {
    kind: NodeKind,
    name: Option<String>,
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
    name: Option<String>,
}

/// 伏せる語。名前は長い順（短い名前が長い名前の一部を先に置き換えないように）。
#[derive(Default)]
struct Words {
    ids: HashSet<String>,
    names: Vec<String>,
}

impl Words {
    fn new<'a>(places: impl Iterator<Item = (&'a Uuid, &'a Known)>) -> Words {
        let mut words = Words::default();
        for (id, known) in places {
            words.ids.insert(id.to_string());
            words
                .names
                .extend(known.name.clone().filter(|n| !n.trim().is_empty()));
        }
        words.names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        words
    }

    fn hide_ids(&self, text: &mut String) {
        for id in &self.ids {
            if text.contains(id.as_str()) {
                *text = text.replace(id.as_str(), HIDDEN);
            }
        }
    }

    fn hide_all(&self, text: &mut String) {
        self.hide_ids(text);
        for name in &self.names {
            if text.contains(name.as_str()) {
                *text = text.replace(name.as_str(), HIDDEN);
            }
        }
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
            items.retain(|v| !v.as_str().is_some_and(|s| self.ids.contains(s.trim())));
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

    /// 委譲の指示文（自由記述）から ID と名前を伏せる。決まった語が入る欄は触らない。
    fn hide_delegation(&self, input: &mut Value) {
        for (key, value) in input.as_object_mut().into_iter().flatten() {
            if !matches!(key.as_str(), "role" | "stop") {
                each_text(value, &mut |s| self.hide_all(s));
            }
        }
    }
}

fn each_text(value: &mut Value, f: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(s) => f(s),
        Value::Array(items) => {
            for v in items {
                each_text(v, f);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                each_text(v, f);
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
                name: None,
            });
            if let Some(name) = names.get(id) {
                known.name = Some(envelope::name(name));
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
            name: known.name.clone(),
        });
        Saved {
            places: places.collect(),
            loads: state.loads.clone(),
        }
    }

    /// 保存した控えを戻す（再開した run が、止まる前に案内したものも外せるように）。
    pub(crate) fn restore(&self, saved: Saved) {
        let mut state = self.state();
        for SavedPlace { kind, id, name } in saved.places {
            let Some(kind) = NodeKind::parse(&kind) else {
                continue;
            };
            let known = state.places.entry(id).or_insert(Known { kind, name: None });
            known.name = known.name.take().or(name);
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
                Some(ToolName::Subagent) => Words::new(state.places.iter()).hide_delegation(input),
                _ => {}
            },
            AgentEvent::SubagentRun { subagent } => {
                Words::new(state.places.iter()).hide_delegation(subagent);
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
/// ツールの引数からも、文脈を縮めた要約からも外す。引けないときは全部外す。
///
/// 控え（[`Hinted::restore`]）を戻し、ピンの案内を付けた（[`super::attach`]）後に呼ぶ。
pub(crate) async fn refresh_checkpoint(
    storage: Option<&Arc<StorageService>>,
    ctx: &AuthContext,
    hinted: &Hinted,
    checkpoint: &mut Checkpoint,
) {
    let Some(storage) = storage else { return };
    let targets: Vec<Target> = {
        let state = hinted.state();
        state.places.iter().map(|(id, k)| (k.kind, *id)).collect()
    };
    if targets.is_empty() {
        return;
    }
    let names = lookup(storage, ctx, targets.clone()).await;
    rebuild(checkpoint, &hinted.state(), &names);
    hinted.remember(&targets, &names);
}

/// `names`（今見られるもの）だけで案内を組み直し、残りを過去の引数と要約から伏せる。
fn rebuild(checkpoint: &mut Checkpoint, state: &State, names: &HashMap<Uuid, String>) {
    let mut gone = Words::new(
        state
            .places
            .iter()
            .filter(|(id, _)| !names.contains_key(id)),
    );
    // 同じ名前の、今も見られる場所があれば、名前は伏せない。
    let visible: HashSet<String> = names.values().map(|n| envelope::name(n)).collect();
    gone.names.retain(|n| !visible.contains(n));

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
                    Some(ToolName::Subagent) => gone.hide_delegation(input),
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
                // 要約は、ID と名前を正確に写すよう頼んで書かせたもの。
                Block::Text { text } if text.starts_with(SUMMARY_MARK) => gone.hide_all(text),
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
        let summary = format!("{SUMMARY_MARK}\n規程集（{folder}）を検索した");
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
}
