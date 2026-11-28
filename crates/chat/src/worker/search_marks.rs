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
pub(super) fn cited_chunks(content: &[ContentBlock]) -> HashSet<Uuid> {
    let mut numbers = HashSet::new();
    for block in content {
        if let ContentBlock::Text { text } = block {
            numbers.extend(cite_numbers(text));
        }
    }
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Citation(c) => internal_chunk(c),
            _ => None,
        })
        .filter(|(n, _)| numbers.contains(n))
        .map(|(_, chunk)| chunk)
        .collect()
}

/// 社内文書の引用なら（番号, チャンク）。Web の出典・番号の無い旧データは除く。
fn internal_chunk(c: &Citation) -> Option<(u32, Uuid)> {
    if c.web.is_some() || c.cite_id == 0 || c.node_id.is_empty() {
        return None;
    }
    Some((c.cite_id, Uuid::parse_str(&c.chunk_id).ok()?))
}

/// 本文の引用番号（`[n]`）。コード（フェンス・インライン）の中と Markdown リンクのラベル
/// （`[1](…)`）は数えない（画面の判定と同じ）。
fn cite_numbers(text: &str) -> HashSet<u32> {
    let mut out = HashSet::new();
    for (i, fenced) in text.split("```").enumerate() {
        if i % 2 == 1 {
            continue;
        }
        for (j, plain) in fenced.split('`').enumerate() {
            if j % 2 == 0 {
                scan_markers(plain, &mut out);
            }
        }
    }
    out
}

fn scan_markers(s: &str, out: &mut HashSet<u32>) {
    let mut rest = s;
    while let Some(at) = rest.find('[') {
        let after = &rest[at + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') && !after[digits + 1..].starts_with('(') {
            if let Ok(n) = after[..digits].parse() {
                out.insert(n);
            }
        }
        rest = after;
    }
}

impl ChatWorker {
    /// 確定した回答の検索に印を付ける（検索の記録の書き込み係へ積むだけ・回答を待たせない）。
    ///
    /// `completed` が偽（停止した回答）なら「引用されなかった」は判定しない。
    pub(super) fn mark_answer_searches(
        &self,
        ctx: &AuthContext,
        run: &ClaimedRun,
        content: &[ContentBlock],
        completed: bool,
    ) {
        let Some(search) = &self.search else {
            return;
        };
        search.mark_answer(
            ctx,
            rag::AnswerMarks {
                message_id: run.message_id,
                cited_chunks: completed.then(|| cited_chunks(content)),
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
