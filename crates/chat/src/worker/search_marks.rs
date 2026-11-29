//! 回答の確定で、その回答のための検索の記録（`rag_search_log`）に印を付ける。
//!
//! - **引用されなかった**: その検索が返したチャンクのどれも、回答の本文の引用（`[n]`）に
//!   入らなかった。引用ブロック（[`Citation`]）は検索結果ごとに全部流れるので、ブロックがある
//!   だけでは「引用した」にならない。本文が番号で指したものだけを引用と数える。
//! - **検索し直し**: 同じ回答の中で 2 回目以降の検索（rag 側が検索した順に番号を振る）。
//!
//! 判定は確定した本文（回答した本人の視点・閲覧者ごとの伏せ字 [`Citation::withheld`] の前）で
//! 行う。権限の post-filter で落ちたチャンクはそもそも結果にも引用にも入らない。停止した回答は
//! 本文が途中なので「引用されなかった」は判定せず、回の番号だけ付ける。

use std::collections::HashSet;

use authz::AuthContext;
use uuid::Uuid;

use super::ChatWorker;
use crate::model::{Citation, ContentBlock};
use crate::store::ClaimedRun;

/// 回答の本文が `[n]` で指した社内文書のチャンク。
///
/// `[n]` の読み方（コード・Markdown リンクの扱い）は agent-core の
/// [`agent_core::retrieval_signal::cited_chunk_ids`]（画面の表示規則と同じ）に任せる。
pub(super) fn cited_chunks(content: &[ContentBlock]) -> HashSet<Uuid> {
    let answer = content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let citations: Vec<agent_core::Citation> = content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Citation(c) if !c.node_id.is_empty() => Some(numbering_only(c)),
            _ => None,
        })
        .collect();
    agent_core::retrieval_signal::cited_chunk_ids(&answer, &citations)
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect()
}

/// 番号と出典の種類だけを写した引用（本文の照合に要る欄だけ）。
fn numbering_only(c: &Citation) -> agent_core::Citation {
    agent_core::Citation {
        cite_id: c.cite_id,
        node_id: c.node_id.clone(),
        chunk_id: c.chunk_id.clone(),
        snippet: String::new(),
        page: None,
        heading_path: Vec::new(),
        score: 0.0,
        version: None,
        anchor: None,
        quote: None,
        boxes: Vec::new(),
        web: c.web.as_ref().map(|w| agent_core::WebSource {
            url: w.url.clone(),
            title: w.title.clone(),
        }),
    }
}

impl ChatWorker {
    /// 確定した回答の検索に印を付ける（検索の記録の書き込み係へ積むだけ・回答を待たせない）。
    ///
    /// `completed` が偽（停止した回答）なら「引用されなかった」は判定しない。`since` より前に始めた
    /// 検索（捨てた試行の検索）は数えない。
    pub(super) fn mark_answer_searches(
        &self,
        ctx: &AuthContext,
        run: &ClaimedRun,
        content: &[ContentBlock],
        completed: bool,
        since: Option<std::time::SystemTime>,
    ) {
        let Some(search) = &self.search else {
            return;
        };
        search.mark_answer(
            ctx,
            rag::AnswerMarks {
                message_id: run.message_id,
                cited_chunks: completed.then(|| cited_chunks(content)),
                since,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cite(n: u32, chunk: Uuid) -> ContentBlock {
        ContentBlock::Citation(Citation {
            cite_id: n,
            node_id: Uuid::new_v4().to_string(),
            chunk_id: chunk.to_string(),
            snippet: "本文".into(),
            page: None,
            heading_path: Vec::new(),
            score: 1.0,
            version: Some(1),
            anchor: None,
            quote: None,
            boxes: Vec::new(),
            withheld: false,
            web: None,
        })
    }

    fn text(s: &str) -> ContentBlock {
        ContentBlock::Text { text: s.into() }
    }

    #[test]
    fn only_chunks_the_text_points_at_are_cited() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let content = vec![
            cite(1, a),
            cite(2, b),
            cite(3, c),
            text("規程では 30 日です[2]。例外は[3][1]を参照。"),
        ];
        assert_eq!(
            cited_chunks(&content),
            [a, b, c].into_iter().collect::<HashSet<_>>()
        );
        let content = vec![cite(1, a), cite(2, b), text("30 日です[2]。")];
        assert_eq!(
            cited_chunks(&content),
            [b].into_iter().collect::<HashSet<_>>()
        );
    }

    #[test]
    fn an_answer_without_markers_cites_nothing() {
        let content = vec![cite(1, Uuid::new_v4()), text("見つかりませんでした。")];
        assert!(cited_chunks(&content).is_empty());
        assert!(cited_chunks(&[]).is_empty());
    }

    #[test]
    fn markers_in_code_and_link_labels_are_not_citations() {
        let a = Uuid::new_v4();
        let content = vec![
            cite(1, a),
            text("```\nlet x = v[1];\n```\n`arr[1]` と [1](https://example.com)"),
        ];
        assert!(cited_chunks(&content).is_empty());
    }

    #[test]
    fn web_sources_and_unnumbered_citations_are_ignored() {
        let a = Uuid::new_v4();
        let ContentBlock::Citation(mut web) = cite(1, a) else {
            unreachable!()
        };
        web.web = Some(crate::model::WebSource {
            url: "https://example.com".into(),
            title: "t".into(),
        });
        let content = vec![
            ContentBlock::Citation(web),
            cite(0, Uuid::new_v4()),
            text("[1][0]"),
        ];
        assert!(cited_chunks(&content).is_empty());
    }

    #[test]
    fn numbers_without_citation_are_ignored() {
        assert!(cited_chunks(&[text("[9]")]).is_empty());
    }
}
