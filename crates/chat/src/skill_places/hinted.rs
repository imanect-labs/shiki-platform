//! 案内した場所（ID と名前）を、モデルの外の記録に残さない。
//!
//! 案内は**その発話をした本人が、そのとき見られるもの**なので、後から読む相手や時点では正しくない。
//! - 画面へのイベントと保存するメッセージ: [`Hinted::hide`] が、案内をそのまま写す所（検索の絞り込みと、委譲の
//!   指示文）から ID を外し、`skill` ツールの結果から案内の節を外す。保存した中身は、共有の相手・分岐のコピー・次の発話の
//!   作業記録がそのまま読む。
//!   読む・編集する・移動するファイルの ID と、承認の要求は変えない。承認する人が対象を確かめられなくなるため。
//! - 再開に使うチェックポイント: [`refresh_checkpoint`] が、モデルへ渡す前に今の権限で引き直す。
//!
//! 実際に検索した範囲と、モデルが指定した範囲は、監査（`rag.search`）に残る。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use agent_core::{AgentEvent, Checkpoint, ToolName};
use authz::AuthContext;
use llm_gateway::Block;
use serde_json::Value;
use storage::{NodeKind, StorageService};
use uuid::Uuid;

use super::{guidance, lookup, place, targets_of, Target, HEADING};
use crate::skill::AppliedSkill;

/// 伏せた ID の代わりに置く文。
const HIDDEN: &str = "（スキルが参考にする場所）";

/// この run で案内した ID と、`skill` ツールの呼び出し（run の中で共有する）。
#[derive(Clone, Default)]
pub(crate) struct Hinted(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    ids: HashSet<String>,
    skill_calls: HashSet<String>,
}

impl Hinted {
    /// 案内の対象になった ID を覚える。
    pub(crate) fn remember(&self, ids: impl IntoIterator<Item = Uuid>) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.ids.extend(ids.into_iter().map(|id| id.to_string()));
    }

    /// 画面へ流し、メッセージに残すイベントから、案内の中身を外す（モデルの文脈は変えない）。
    pub(crate) fn hide(&self, mut event: AgentEvent) -> AgentEvent {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut event {
            AgentEvent::ToolCall {
                id, name, input, ..
            } => {
                if name == ToolName::Skill.as_str() {
                    state.skill_calls.insert(id.clone());
                }
                if [ToolName::DocSearch, ToolName::Subagent]
                    .iter()
                    .any(|t| name == t.as_str())
                {
                    mask(input, &state.ids);
                }
            }
            AgentEvent::SubagentRun { subagent } => mask(subagent, &state.ids),
            AgentEvent::ToolResult {
                tool_call_id,
                content,
                ..
            } if state.skill_calls.contains(tool_call_id) => {
                content.truncate(without_section(content).len());
            }
            _ => {}
        }
        event
    }
}

/// JSON の中の文字列から `ids` を伏せる（委譲の指示文のように、文の途中に書かれたものも）。ID の配列からは要素ごと
/// 外す（代わりの文を残すと、次の発話でモデルが ID として写す）。
fn mask(value: &mut Value, ids: &HashSet<String>) {
    match value {
        Value::String(s) => {
            for id in ids {
                if s.contains(id.as_str()) {
                    *s = s.replace(id.as_str(), HIDDEN);
                }
            }
        }
        Value::Array(items) => {
            items.retain(|v| !v.as_str().is_some_and(|s| ids.contains(s)));
            for v in items {
                mask(v, ids);
            }
        }
        Value::Object(map) => map.values_mut().for_each(|v| mask(v, ids)),
        _ => {}
    }
}

/// 案内の節より前（案内は必ず末尾に付く。無ければ全体）。
fn without_section(content: &str) -> &str {
    content
        .rfind(&format!("\n\n{HEADING}\n"))
        .map_or(content, |at| &content[..at])
}

/// 案内の節に並ぶ ID（封筒の中の `- <ID> <名前>` の行）。
fn listed(content: &str) -> Vec<Target> {
    let mut kind = NodeKind::Folder;
    let mut out = Vec::new();
    for line in content[without_section(content).len()..].lines() {
        if line.starts_with("folder_ids ") {
            kind = NodeKind::Folder;
        } else if line.starts_with("file_ids ") {
            kind = NodeKind::File;
        } else if let Some(id) = line
            .strip_prefix("- ")
            .and_then(|l| l.split_whitespace().next())
            .and_then(|id| Uuid::parse_str(id).ok())
        {
            out.push((kind, id));
        }
    }
    out
}

/// 再開の前に、保存した文脈の中の案内を**今の権限で**引き直す。見られなくなったものは、案内からも、過去の
/// ツールの引数からも外す。引けないときは全部外す。
pub(crate) async fn refresh_checkpoint(
    storage: Option<&Arc<StorageService>>,
    ctx: &AuthContext,
    pins: &[AppliedSkill],
    hinted: &Hinted,
    checkpoint: &mut Checkpoint,
) {
    let Some(storage) = storage else { return };
    let mut targets: Vec<Target> = pins.iter().flat_map(targets_of).collect();
    targets.extend(checkpoint_targets(checkpoint));
    hinted.remember(targets.iter().map(|(_, id)| *id));
    let names = lookup(storage, ctx, targets.clone()).await;
    rebuild(checkpoint, &targets, &names);
}

/// 保存した文脈の `skill` の結果のうち、案内の付いたもの。
fn skill_results(checkpoint: &mut Checkpoint) -> Vec<&mut String> {
    let mut calls = HashSet::new();
    let mut out = Vec::new();
    for block in checkpoint.messages.iter_mut().flat_map(|m| &mut m.content) {
        match block {
            Block::ToolUse { id, name, .. } if name == ToolName::Skill.as_str() => {
                calls.insert(id.clone());
            }
            Block::ToolResult {
                tool_use_id,
                content,
                ..
            } if calls.contains(tool_use_id) => out.push(content),
            _ => {}
        }
    }
    out
}

fn checkpoint_targets(checkpoint: &mut Checkpoint) -> Vec<Target> {
    let results = skill_results(checkpoint);
    results.into_iter().flat_map(|c| listed(c)).collect()
}

/// `names`（今見られるもの）だけで案内を組み直し、`targets` の残りを過去の引数から伏せる。
fn rebuild(checkpoint: &mut Checkpoint, targets: &[Target], names: &HashMap<Uuid, String>) {
    for content in skill_results(checkpoint) {
        let places: Vec<_> = listed(content)
            .into_iter()
            .filter_map(|t| place(names, t))
            .collect();
        let mut fresh = without_section(content).to_string();
        if let Some(text) = guidance(&places) {
            fresh.push_str("\n\n");
            fresh.push_str(&text);
        }
        *content = fresh;
    }
    let gone: HashSet<String> = targets
        .iter()
        .filter(|(_, id)| !names.contains_key(id))
        .map(|(_, id)| id.to_string())
        .collect();
    for block in checkpoint.messages.iter_mut().flat_map(|m| &mut m.content) {
        if let Block::ToolUse { input, .. } = block {
            mask(input, &gone);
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

    fn loaded(places: &[Place]) -> String {
        format!("# Skill: s\n\n本文\n\n{}", guidance(places).unwrap())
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

    #[test]
    fn events_lose_hinted_ids_and_the_section_but_keep_the_rest() {
        let places = places();
        let (folder, other) = (places[0].id, Uuid::new_v4());
        let hinted = Hinted::default();
        hinted.remember(places.iter().map(|p| p.id));
        let input = |e: AgentEvent| match hinted.hide(e) {
            AgentEvent::ToolCall { input, .. } => input,
            _ => unreachable!(),
        };
        let content = |e: AgentEvent| match hinted.hide(e) {
            AgentEvent::ToolResult { content, .. } => content,
            _ => unreachable!(),
        };
        let args = json!({ "query": "旅費", "folder_ids": [folder, other] });
        assert_eq!(
            input(call("a", "doc_search", args)),
            json!({ "query": "旅費", "folder_ids": [other] })
        );
        let objective = json!({ "objective": format!("{folder} を調べる") });
        assert_eq!(
            input(call("b", "subagent", objective)),
            json!({ "objective": format!("{HIDDEN} を調べる") })
        );
        input(call("c", "skill", json!({ "name": "s" })));
        assert_eq!(content(result("c", &loaded(&places))), "# Skill: s\n\n本文");
        // ほかのツールの結果は、同じ見出しがあっても切らない（文書の本文かもしれない）。
        let doc = loaded(&places);
        assert_eq!(content(result("a", &doc)), doc);
    }

    /// 参考にするファイルを編集・移動するとき、承認する人と作業の一覧は対象の ID から名前を引く。
    #[test]
    fn operation_targets_and_approvals_keep_their_ids() {
        let places = places();
        let (folder, file) = (places[0].id, places[1].id);
        let hinted = Hinted::default();
        hinted.remember(places.iter().map(|p| p.id));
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

    #[test]
    fn resumed_context_keeps_only_places_still_visible() {
        let places = places();
        let (folder, file) = (places[0].id, places[1].id);
        let use_block = |id: &str, name: &str, input: Value| Block::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        };
        let message = |role, content| Message { role, content };
        let mut checkpoint: Checkpoint = serde_json::from_value(json!({
            "plan": agent_core::Plan::default(),
            "spent": agent_core::Spent::default(),
            "messages": [],
            "step": 2,
        }))
        .unwrap();
        checkpoint.messages = vec![
            message(
                Role::Assistant,
                vec![
                    use_block("s", "skill", json!({ "name": "s" })),
                    use_block(
                        "d",
                        "doc_search",
                        json!({ "folder_ids": [folder], "file_ids": [file] }),
                    ),
                ],
            ),
            message(
                Role::User,
                vec![Block::ToolResult {
                    tool_use_id: "s".into(),
                    content: loaded(&places),
                    is_error: false,
                    tool_references: vec![],
                }],
            ),
        ];
        let targets = checkpoint_targets(&mut checkpoint);
        assert_eq!(
            targets,
            [(NodeKind::Folder, folder), (NodeKind::File, file)]
        );

        // フォルダーの共有だけが外れた。
        rebuild(
            &mut checkpoint,
            &targets,
            &HashMap::from([(file, "旅費.pdf".into())]),
        );
        let text = serde_json::to_string(&checkpoint.messages).unwrap();
        assert!(
            !text.contains(&folder.to_string()) && !text.contains("規程集"),
            "{text}"
        );
        assert!(text.contains(&file.to_string()) && text.contains("旅費.pdf"));

        // 引けなければ全部外す（指示文は残る）。
        rebuild(&mut checkpoint, &targets, &HashMap::new());
        let text = serde_json::to_string(&checkpoint.messages).unwrap();
        assert!(
            !text.contains(&file.to_string()) && !text.contains(HEADING),
            "{text}"
        );
        assert!(text.contains("本文"));
    }
}
