//! 回答ごとの文脈の控え（`answer_context_snapshot`・#52 の 1/3）。
//!
//! 回答 1 件ごとに、モデルへ渡した社内文書のチャンクを **ID だけ** で残す（本文は持たない）。
//! 誤答の原因が検索（正しい文書が文脈に無かった）か生成（あったのに誤った）かを後から分けるため。
//!
//! - 組み立て: [`SnapshotBuilder`] が生成イベント（ToolResult → Citation の並び）から、各チャンクが
//!   何回目の検索で入ったか・文脈内の何番目かを記録する。ライブ生成と takeover 時の再構築
//!   （`WorkerSink::seed_from_log`）が同じ写像を通る。
//! - 切り捨て: agent-core の剪定で畳まれた検索結果（`agent_core::context::folded_tool_results`）の
//!   チャンクに `folded` を立て、その件数を `truncated_count` に入れる。
//! - 読み出し: tenant_id ＋ org ＋**スレッドの持ち主本人**に絞る（共有の閲覧者・管理者は読めない）。

use std::collections::HashSet;

use authz::{AuthContext, Relation};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use storage::audit::AuditAction;
use uuid::Uuid;

use crate::error::ChatError;
use crate::model::Citation;

use super::runs::ClaimedRun;
use super::threads::map_db;
use super::ChatStore;

/// 文脈に入った社内文書のチャンク 1 件（本文は持たない）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    /// RAG のチャンク ID（`rag_chunk` の鍵）。
    pub chunk_id: String,
    /// 引用元ファイルの storage node id。
    pub file_id: String,
    /// 引用時点のファイルの版（旧インデックスは無し）。
    pub version: Option<i64>,
    /// 文脈内の並び順（1 始まり）。
    pub position: u32,
    /// 何回目の検索で入ったか（1 始まり。classic 経路は常に 1）。
    pub search_round: u32,
    /// 文脈長の都合で、この検索結果が畳まれた（切られた）か。
    /// 子エージェント由来（`via_subagent`）は親の履歴から判定できないので常に false。
    #[serde(default)]
    pub folded: bool,
    /// 子エージェント（`subagent`）が参照したチャンク。親のモデルにはチャンクそのものではなく
    /// 子の最終 findings だけが渡る（引用は表示用に伝播する）ため、親の文脈に入ったチャンクとは
    /// 区別する。診断は「モデルに渡した」根拠として数えない。
    #[serde(default)]
    pub via_subagent: bool,
}

/// 回答 1 件の文脈の控え。
#[derive(Debug, Clone, PartialEq)]
pub struct ContextSnapshot {
    pub thread_id: Uuid,
    pub message_id: Uuid,
    pub run_id: Uuid,
    pub entries: Vec<SnapshotEntry>,
    /// 畳まれた（切られた）エントリの数。
    pub truncated_count: i32,
    pub created_at: DateTime<Utc>,
}

/// 生成イベントから控えを組み立てる（純粋・1 run 分）。
///
/// 検索の回は「引用を出したツール呼び出し」ごとに 1 つ。引用は直前の ToolResult の呼び出しに
/// 属する（agent-core は結果 → 引用の順に流す）。ツール呼び出しを経ない引用（classic の事前検索）は
/// 1 回目に入る。Web の出典は社内文書ではない（ファイル ID・版が無い）ので数えない。
/// 同じチャンクが別の回で再び入ったときも 1 件ずつ残す（どちらも文脈に入っていたため）。
/// 子エージェントの呼び出しが伝播した引用は `via_subagent` で区別する。
#[derive(Debug, Default)]
pub(crate) struct SnapshotBuilder {
    entries: Vec<SnapshotEntry>,
    /// 子エージェントを呼んだツール呼び出し ID。
    subagent_calls: HashSet<String>,
    /// 回ごとのツール呼び出し ID（添字 + 1 が回の番号）。
    rounds: Vec<Option<String>>,
    /// 直前に結果を返したツール呼び出し。
    current_call: Option<String>,
}

impl SnapshotBuilder {
    /// ツールの呼び出しを見た（子エージェントの呼び出しを覚える）。
    pub(crate) fn observe_tool_call(&mut self, id: &str, name: &str) {
        if name == agent_core::ToolName::Subagent.as_str() {
            self.subagent_calls.insert(id.to_string());
        }
    }

    /// ツールの結果を見た（以降の引用はこの呼び出しに属する）。
    pub(crate) fn observe_tool_result(&mut self, tool_call_id: &str) {
        self.current_call = Some(tool_call_id.to_string());
    }

    /// 引用を見た（社内文書のチャンクだけ控えに足す）。
    pub(crate) fn observe_citation(&mut self, c: &Citation) {
        if c.web.is_some() || c.node_id.is_empty() || c.chunk_id.is_empty() {
            return;
        }
        let round = if let Some(i) = self.rounds.iter().position(|k| *k == self.current_call) {
            i + 1
        } else {
            self.rounds.push(self.current_call.clone());
            self.rounds.len()
        };
        self.entries.push(SnapshotEntry {
            chunk_id: c.chunk_id.clone(),
            file_id: c.node_id.clone(),
            version: c.version,
            position: to_u32(self.entries.len() + 1),
            search_round: to_u32(round),
            folded: false,
            via_subagent: self
                .current_call
                .as_ref()
                .is_some_and(|id| self.subagent_calls.contains(id)),
        });
    }

    /// 剪定で畳まれたツール結果の呼び出し ID から、該当する回のエントリに印を付ける。
    pub(crate) fn mark_folded<'a>(&mut self, folded_calls: impl IntoIterator<Item = &'a str>) {
        let folded: HashSet<&str> = folded_calls.into_iter().collect();
        if folded.is_empty() {
            return;
        }
        for e in self.entries.iter_mut().filter(|e| !e.via_subagent) {
            let idx = (e.search_round as usize).saturating_sub(1);
            if let Some(Some(call)) = self.rounds.get(idx) {
                if folded.contains(call.as_str()) {
                    e.folded = true;
                }
            }
        }
    }

    pub(crate) fn entries(&self) -> &[SnapshotEntry] {
        &self.entries
    }

    /// 畳まれた（切られた）エントリの数。
    pub(crate) fn truncated_count(&self) -> i32 {
        i32::try_from(self.entries.iter().filter(|e| e.folded).count()).unwrap_or(i32::MAX)
    }
}

/// 読み出しの行（run_id, entries, truncated_count, created_at）。
type SnapshotRow = (Uuid, Json<Vec<SnapshotEntry>>, i32, DateTime<Utc>);

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl ChatStore {
    /// 回答の文脈の控えを保存する（ワーカーが run を確定できたときだけ呼ぶ）。
    ///
    /// 範囲（tenant / org / thread / message）は fencing 済みで確定した run 行から取る。
    /// 同じ回答の再保存（takeover 後の確定など）は上書き。
    pub(crate) async fn save_context_snapshot(
        &self,
        run: &ClaimedRun,
        snapshot: &SnapshotBuilder,
    ) -> Result<(), ChatError> {
        sqlx::query(
            "INSERT INTO answer_context_snapshot \
             (tenant_id, org, thread_id, message_id, run_id, entries, truncated_count) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (message_id) DO UPDATE SET \
               run_id = EXCLUDED.run_id, entries = EXCLUDED.entries, \
               truncated_count = EXCLUDED.truncated_count, created_at = now() \
             WHERE answer_context_snapshot.tenant_id = EXCLUDED.tenant_id",
        )
        .bind(&run.tenant_id)
        .bind(&run.org)
        .bind(run.thread_id)
        .bind(run.message_id)
        .bind(run.run_id)
        .bind(Json(snapshot.entries()))
        .bind(snapshot.truncated_count())
        .execute(&self.db)
        .await
        .map_err(map_db)?;
        Ok(())
    }

    /// 回答の文脈の控えを読む（**本人のスレッドだけ**・後続の診断／再生が使う）。
    ///
    /// スレッドの owner（OpenFGA）を確かめたうえで、SQL でも tenant_id ＋ org ＋持ち主本人に絞る。
    /// 共有された閲覧者・管理者・他テナントは読めない。控えが無い回答（この機能より前の回答・
    /// 確定していない回答）は `None`。
    pub async fn context_snapshot(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Option<ContextSnapshot>, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Owner,
            AuditAction::ThreadMessage,
            trace_id,
        )
        .await?;
        let row: Option<SnapshotRow> = sqlx::query_as(
            "SELECT s.run_id, s.entries, s.truncated_count, s.created_at \
             FROM answer_context_snapshot s \
             JOIN thread t ON t.id = s.thread_id AND t.tenant_id = s.tenant_id \
             WHERE s.tenant_id = $1 AND s.org = $2 AND s.thread_id = $3 AND s.message_id = $4 \
               AND t.owner = $5 AND t.deleted_at IS NULL",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(thread_id)
        .bind(message_id)
        .bind(&ctx.principal().id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.map(
            |(run_id, Json(entries), truncated_count, created_at)| ContextSnapshot {
                thread_id,
                message_id,
                run_id,
                entries,
                truncated_count,
                created_at,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cite(chunk: &str, node: &str, version: Option<i64>) -> Citation {
        Citation {
            cite_id: 0,
            node_id: node.into(),
            chunk_id: chunk.into(),
            snippet: "本文は控えに入らない".into(),
            page: None,
            heading_path: Vec::new(),
            score: 1.0,
            version,
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            withheld: false,
            web: None,
        }
    }

    #[test]
    fn classic_citations_are_round_one_in_order() {
        let mut b = SnapshotBuilder::default();
        b.observe_citation(&cite("c1", "f1", Some(3)));
        b.observe_citation(&cite("c2", "f2", None));
        let e = b.entries();
        assert_eq!(e.len(), 2);
        assert_eq!(
            (e[0].chunk_id.as_str(), e[0].file_id.as_str(), e[0].version),
            ("c1", "f1", Some(3))
        );
        assert_eq!((e[0].position, e[0].search_round), (1, 1));
        assert_eq!((e[1].position, e[1].search_round), (2, 1));
        assert_eq!(b.truncated_count(), 0);
    }

    #[test]
    fn multiple_searches_record_their_round() {
        let mut b = SnapshotBuilder::default();
        b.observe_tool_result("call-a");
        b.observe_citation(&cite("c1", "f1", Some(1)));
        b.observe_citation(&cite("c2", "f1", Some(1)));
        // 引用を出さないツール（web 以外の別ツール）は回を作らない。
        b.observe_tool_result("call-noop");
        b.observe_tool_result("call-b");
        b.observe_citation(&cite("c3", "f2", Some(5)));
        // 同じチャンクが 2 回目にも入ったら、2 回目のものとしても残す。
        b.observe_citation(&cite("c1", "f1", Some(1)));
        let rounds: Vec<(&str, u32, u32)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.position, e.search_round))
            .collect();
        assert_eq!(
            rounds,
            vec![("c1", 1, 1), ("c2", 2, 1), ("c3", 3, 2), ("c1", 4, 2)]
        );
    }

    #[test]
    fn web_sources_are_not_document_chunks() {
        let mut b = SnapshotBuilder::default();
        let mut web = cite("web:https://e.x/", "", None);
        web.web = Some(crate::model::WebSource {
            url: "https://e.x/".into(),
            title: String::new(),
        });
        b.observe_citation(&web);
        b.observe_citation(&cite("c1", "f1", None));
        assert_eq!(b.entries().len(), 1);
        assert_eq!(b.entries()[0].position, 1);
    }

    #[test]
    fn folded_rounds_are_marked_and_counted() {
        let mut b = SnapshotBuilder::default();
        b.observe_tool_result("call-a");
        b.observe_citation(&cite("c1", "f1", None));
        b.observe_citation(&cite("c2", "f1", None));
        b.observe_tool_result("call-b");
        b.observe_citation(&cite("c3", "f2", None));
        b.mark_folded(["call-a", "unrelated"]);
        let folded: Vec<bool> = b.entries().iter().map(|e| e.folded).collect();
        assert_eq!(folded, vec![true, true, false]);
        assert_eq!(b.truncated_count(), 2);
    }

    #[test]
    fn subagent_citations_are_kept_apart_from_parent_context() {
        let mut b = SnapshotBuilder::default();
        b.observe_tool_call("call-a", "doc_search");
        b.observe_tool_result("call-a");
        b.observe_citation(&cite("c1", "f1", None));
        b.observe_tool_call("call-sub", "subagent");
        b.observe_tool_result("call-sub");
        b.observe_citation(&cite("c2", "f2", None));
        // 親の履歴で子の findings が畳まれても、子のチャンクの folded は判定しない。
        b.mark_folded(["call-a", "call-sub"]);
        let got: Vec<(&str, u32, bool, bool)> = b
            .entries()
            .iter()
            .map(|e| {
                (
                    e.chunk_id.as_str(),
                    e.search_round,
                    e.via_subagent,
                    e.folded,
                )
            })
            .collect();
        assert_eq!(got, vec![("c1", 1, false, true), ("c2", 2, true, false)]);
        assert_eq!(b.truncated_count(), 1);
    }

    /// 剪定（agent-core の実関数）で畳まれた検索結果が、控えの folded / truncated_count に届く。
    #[test]
    fn real_pruning_feeds_truncated_count() {
        use llm_gateway::{Block, Message, Role};
        let big = "検索結果".repeat(400);
        let result = |id: &str| Message {
            role: Role::Tool,
            content: vec![Block::tool_result(id, &big, false)],
        };
        // 2 回検索した履歴（1 回目は古い・2 回目は直近）。
        let mut messages = vec![result("search-1"), result("search-2")];
        let mut b = SnapshotBuilder::default();
        b.observe_tool_result("search-1");
        b.observe_citation(&cite("c1", "f1", Some(1)));
        b.observe_citation(&cite("c2", "f2", Some(1)));
        b.observe_tool_result("search-2");
        b.observe_citation(&cite("c3", "f3", Some(2)));
        // 直近 1 件を残して古い結果を畳む（文脈長の都合で切られた）。
        assert!(agent_core::context::prune_history(&mut messages, 1, 1));
        b.mark_folded(agent_core::context::folded_tool_results(&messages));
        let folded: Vec<(&str, bool)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.folded))
            .collect();
        assert_eq!(folded, vec![("c1", true), ("c2", true), ("c3", false)]);
        assert_eq!(b.truncated_count(), 2);
    }

    #[test]
    fn entries_serialize_without_snippet() {
        let mut b = SnapshotBuilder::default();
        b.observe_citation(&cite("c1", "f1", Some(2)));
        let json = serde_json::to_value(b.entries()).unwrap_or_default();
        assert_eq!(
            json,
            serde_json::json!([{
                "chunk_id": "c1", "file_id": "f1", "version": 2,
                "position": 1, "search_round": 1, "folded": false,
                "via_subagent": false
            }])
        );
        assert!(!json.to_string().contains("本文"));
    }
}
