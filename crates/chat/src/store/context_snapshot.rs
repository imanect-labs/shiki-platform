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
use crate::model::{Citation, StreamEventKind};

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
    /// 文脈長の都合で、この検索結果が畳まれた（切られた）か。剪定後も先頭に丸ごと残った
    /// 検索結果は false。
    #[serde(default)]
    pub folded: bool,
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
/// - 検索の回は `doc_search` の呼び出しごとに 1 つ（呼び出し順・1 始まり）。0 件の検索も回に
///   数える（番号が飛んだ回は「検索したが何も入らなかった」）。ツール呼び出しを経ない引用
///   （classic の事前検索）は 1 回目。
/// - 引用は直前の ToolResult の呼び出しに属する（agent-core は結果 → 引用の順に流す）。
/// - 子エージェント（`subagent`）が伝播した引用は入れない。親のモデルには子の最終 findings
///   だけが渡り、チャンクそのものは渡らない（引用は表示用のイベント）。
/// - 検索以外のツールが出した文書の引用は入れない（回を作らない）。Web の出典は社内文書ではない
///   （ファイル ID・版が無い）ので入れない。
/// - 同じチャンクが別の回で再び入ったときも 1 件ずつ残す（どちらも文脈に入っていたため）。
#[derive(Debug, Default)]
pub(crate) struct SnapshotBuilder {
    entries: Vec<SnapshotEntry>,
    /// 回ごとの呼び出し ID（添字 + 1 が回の番号。`None` はツールを経ない事前検索）。
    rounds: Vec<Option<String>>,
    /// 子エージェントを呼んだ呼び出し ID。
    subagent_calls: HashSet<String>,
    /// 直前に結果を返したツール呼び出し。
    current_call: Option<String>,
}

impl SnapshotBuilder {
    /// 生成イベント 1 件を見る（呼び出し・結果・引用だけを使う）。
    pub(crate) fn observe(&mut self, kind: &StreamEventKind) {
        match kind {
            StreamEventKind::ToolCall { id, name, .. } => self.observe_tool_call(id, name),
            StreamEventKind::ToolResult { tool_call_id, .. } => {
                self.observe_tool_result(tool_call_id);
            }
            StreamEventKind::Citation(c) => self.observe_citation(c),
            _ => {}
        }
    }

    /// ツールの呼び出しを見た（検索の回と子エージェントの呼び出しを覚える）。
    pub(crate) fn observe_tool_call(&mut self, id: &str, name: &str) {
        if name == agent_core::ToolName::Subagent.as_str() {
            self.subagent_calls.insert(id.to_string());
        } else if name == agent_core::ToolName::DocSearch.as_str()
            && !self.rounds.iter().any(|r| r.as_deref() == Some(id))
        {
            self.rounds.push(Some(id.to_string()));
        }
    }

    /// ツールの結果を見た（以降の引用はこの呼び出しに属する）。
    pub(crate) fn observe_tool_result(&mut self, tool_call_id: &str) {
        self.current_call = Some(tool_call_id.to_string());
    }

    /// 引用を見た（親のモデルに渡った社内文書のチャンクだけ控えに足す）。
    pub(crate) fn observe_citation(&mut self, c: &Citation) {
        if c.web.is_some() || c.node_id.is_empty() || c.chunk_id.is_empty() {
            return;
        }
        if self
            .current_call
            .as_ref()
            .is_some_and(|id| self.subagent_calls.contains(id))
        {
            return;
        }
        // 検索の回に属する引用だけを残す。ツールを経ない引用（classic の事前検索）は 1 回目。
        // 検索以外のツールが出した文書の引用は、回を作らず入れない（回の番号をずらさない）。
        let round = if let Some(i) = self.rounds.iter().position(|k| *k == self.current_call) {
            i + 1
        } else if self.current_call.is_none() {
            self.rounds.push(None);
            self.rounds.len()
        } else {
            return;
        };
        self.entries.push(SnapshotEntry {
            chunk_id: c.chunk_id.clone(),
            file_id: c.node_id.clone(),
            version: c.version,
            position: to_u32(self.entries.len() + 1),
            search_round: to_u32(round),
            folded: false,
        });
    }

    /// 剪定で畳まれた検索結果に印を付ける。先頭に丸ごと残った件数（`intact_documents`）より
    /// 後ろの結果だけが切られた扱い（検索結果は並び順に文脈へ入る）。
    pub(crate) fn mark_folded(&mut self, folded: &[agent_core::context::FoldedResult<'_>]) {
        for f in folded {
            let Some(idx) = self
                .rounds
                .iter()
                .position(|r| r.as_deref() == Some(f.tool_use_id))
            else {
                continue;
            };
            let round = to_u32(idx + 1);
            for e in self
                .entries
                .iter_mut()
                .filter(|e| e.search_round == round)
                .skip(f.intact_documents)
            {
                e.folded = true;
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

/// 回答の文脈の控えを、回答の確定と**同じトランザクション**で書く（`finalize_run_with_ui` から）。
///
/// 範囲（tenant / org / thread / message）は fencing 一致で確定した run 行から取る。確定が
/// rollback されれば控えも残らず、確定した回答には必ず控えがある。同じ回答の再保存は上書き。
pub(super) async fn insert_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
    entries: &[SnapshotEntry],
    truncated_count: i32,
) -> Result<(), ChatError> {
    sqlx::query(
        "INSERT INTO answer_context_snapshot \
         (tenant_id, org, thread_id, message_id, run_id, entries, truncated_count) \
         SELECT r.tenant_id, r.org, r.thread_id, r.message_id, r.run_id, $2, $3 \
         FROM generation_run r WHERE r.run_id = $1 \
         ON CONFLICT (message_id) DO UPDATE SET \
           run_id = EXCLUDED.run_id, entries = EXCLUDED.entries, \
           truncated_count = EXCLUDED.truncated_count, created_at = now() \
         WHERE answer_context_snapshot.tenant_id = EXCLUDED.tenant_id",
    )
    .bind(run_id)
    .bind(Json(entries))
    .bind(truncated_count)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

impl ChatStore {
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

impl ChatStore {
    /// 回答（assistant メッセージ）が答えた質問の本文（同じ文脈での再生成が使う）。
    ///
    /// 回答の親の user メッセージ。親を持たない古い行は、同じスレッドでその回答より前の最後の
    /// user メッセージ。**認可はしない**（[`Self::context_snapshot`] で持ち主本人を確かめた後に
    /// 呼ぶ）が、SQL でも tenant_id ＋ org ＋持ち主本人に絞る。本文のテキストだけを返す。
    pub async fn answer_question(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
    ) -> Result<Option<String>, ChatError> {
        let row: Option<Json<Vec<crate::model::ContentBlock>>> = sqlx::query_scalar(
            "SELECT u.content FROM message a \
             JOIN thread t ON t.id = a.thread_id AND t.tenant_id = a.tenant_id \
             JOIN message u ON u.thread_id = a.thread_id AND u.tenant_id = a.tenant_id \
               AND u.role = 'user' \
               AND (u.id = a.parent_id OR (a.parent_id IS NULL AND u.created_at <= a.created_at)) \
             WHERE a.id = $1 AND a.thread_id = $2 AND a.tenant_id = $3 AND a.org = $4 \
               AND a.role = 'assistant' AND t.owner = $5 AND t.deleted_at IS NULL \
             ORDER BY (u.id = a.parent_id) DESC, u.created_at DESC, u.id DESC LIMIT 1",
        )
        .bind(message_id)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.map(|Json(blocks)| {
            blocks
                .iter()
                .filter_map(|b| match b {
                    crate::model::ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        }))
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

    use agent_core::context::FoldedResult;

    fn folded(id: &str, intact: usize) -> FoldedResult<'_> {
        FoldedResult {
            tool_use_id: id,
            intact_documents: intact,
        }
    }

    /// doc_search の呼び出し → 結果 → 引用、の順に流す。
    fn search(b: &mut SnapshotBuilder, id: &str, cites: &[Citation]) {
        b.observe_tool_call(id, "doc_search");
        b.observe_tool_result(id);
        for c in cites {
            b.observe_citation(c);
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
        search(
            &mut b,
            "call-a",
            &[cite("c1", "f1", Some(1)), cite("c2", "f1", Some(1))],
        );
        // 検索以外のツールは回を作らない。
        b.observe_tool_call("call-noop", "web_fetch");
        b.observe_tool_result("call-noop");
        // 0 件の検索も回に数える（番号が飛ぶ）。
        search(&mut b, "call-empty", &[]);
        // 同じチャンクが別の回にも入ったら、その回のものとしても残す。
        search(
            &mut b,
            "call-b",
            &[cite("c3", "f2", Some(5)), cite("c1", "f1", Some(1))],
        );
        let rounds: Vec<(&str, u32, u32)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.position, e.search_round))
            .collect();
        assert_eq!(
            rounds,
            vec![("c1", 1, 1), ("c2", 2, 1), ("c3", 3, 3), ("c1", 4, 3)]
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
    fn only_results_after_the_kept_head_are_truncated() {
        let mut b = SnapshotBuilder::default();
        search(
            &mut b,
            "call-a",
            &[
                cite("c1", "f1", None),
                cite("c2", "f1", None),
                cite("c3", "f1", None),
            ],
        );
        search(&mut b, "call-b", &[cite("c4", "f2", None)]);
        // 1 回目は先頭 1 件だけ丸ごと残った。関係の無い呼び出しは無視する。
        b.mark_folded(&[folded("call-a", 1), folded("unrelated", 0)]);
        let got: Vec<(&str, bool)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.folded))
            .collect();
        assert_eq!(
            got,
            vec![("c1", false), ("c2", true), ("c3", true), ("c4", false)]
        );
        assert_eq!(b.truncated_count(), 2);
    }

    #[test]
    fn citations_from_non_search_tools_do_not_shift_rounds() {
        let mut b = SnapshotBuilder::default();
        search(&mut b, "call-a", &[cite("c1", "f1", None)]);
        b.observe_tool_call("call-x", "some_other_tool");
        b.observe_tool_result("call-x");
        b.observe_citation(&cite("cx", "fx", None));
        search(&mut b, "call-b", &[cite("c2", "f2", None)]);
        let got: Vec<(&str, u32)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.search_round))
            .collect();
        assert_eq!(got, vec![("c1", 1), ("c2", 2)]);
    }

    #[test]
    fn subagent_citations_are_not_in_the_parent_context() {
        let mut b = SnapshotBuilder::default();
        search(&mut b, "call-a", &[cite("c1", "f1", None)]);
        b.observe_tool_call("call-sub", "subagent");
        b.observe_tool_result("call-sub");
        b.observe_citation(&cite("c2", "f2", None));
        search(&mut b, "call-b", &[cite("c3", "f3", None)]);
        let got: Vec<(&str, u32, u32)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.position, e.search_round))
            .collect();
        // 子の引用は入らず、子の呼び出しは検索の回にも数えない。
        assert_eq!(got, vec![("c1", 1, 1), ("c3", 2, 2)]);
    }

    /// 剪定（agent-core の実関数）で切られた検索結果が、控えの folded / truncated_count に届く。
    #[test]
    fn real_pruning_feeds_truncated_count() {
        use llm_gateway::{Block, Message, Role};
        // doc_search の観測と同じ形（引用番号 → 封筒 → ID 行）。
        let doc = |body: &str| {
            format!("[1] 関連度: 高\n<document>\n{body}\n</document>\n（file_id: f, 版 1）\n")
        };
        let first = format!("{}{}{}", doc("短い"), doc(&"長".repeat(2000)), doc("後ろ"));
        let result = |id: &str, content: &str| Message {
            role: Role::Tool,
            content: vec![Block::tool_result(id, content, false)],
        };
        let mut messages = vec![
            result("search-1", &first),
            result("search-2", &doc(&"直近".repeat(400))),
        ];
        let mut b = SnapshotBuilder::default();
        search(
            &mut b,
            "search-1",
            &[
                cite("c1", "f1", Some(1)),
                cite("c2", "f2", Some(1)),
                cite("c3", "f3", Some(1)),
            ],
        );
        search(&mut b, "search-2", &[cite("c4", "f4", Some(2))]);
        // 直近 1 件を残して古い結果を畳む（文脈長の都合で切られた）。
        assert!(agent_core::context::prune_history(&mut messages, 1, 1));
        b.mark_folded(&agent_core::context::folded_tool_results(&messages));
        let got: Vec<(&str, bool)> = b
            .entries()
            .iter()
            .map(|e| (e.chunk_id.as_str(), e.folded))
            .collect();
        // 先頭に丸ごと残った c1 は切られていない。切れ目にかかった c2 と後ろの c3 は切られた。
        assert_eq!(
            got,
            vec![("c1", false), ("c2", true), ("c3", true), ("c4", false)]
        );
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
                "position": 1, "search_round": 1, "folded": false
            }])
        );
        assert!(!json.to_string().contains("本文"));
    }
}
