//! 誤答診断の「生成」の段（#52 の 2/3）。
//!
//! 回答の文脈の控え（[`ContextSnapshot`]・本文を持たない ID の列）と、利用者が「本来使うべき
//! だった」とした文書（👎 で選んだもの・評価セットの正解）を突き合わせ、誤答の原因が生成にあるかを
//! 判定する。
//!
//! - 期待した文書が控えにあり、少なくとも 1 か所は切られずに渡っていた → 「検索は成功・生成で
//!   失敗」。文脈内の位置（n 番目 / 全 m 件）と、文脈長の都合で切られていたかを添える。
//! - 期待した文書は控えにあるが、一致した位置が**すべて**文脈長の都合で切られていた → 「文脈で
//!   切られた」。モデルには根拠が丸ごとは見えていないので、生成の失敗とはしない。
//! - 控えに無い → 生成の段では判定しない（検索側の段へ回す）。
//! - 控えのチャンクが `rag_chunk` に残っていない（再索引で置き換わった）→ 「再現不可」。当時の
//!   文脈をもう組み立て直せず、チャンク ID での突き合わせも当時の ID と今の ID がずれうるため、
//!   ほかの判定より先に返す。
//!
//! 判定は純粋関数 [`judge`]、生存確認だけが DB を引く（[`ChatStore::diagnose_generation`]）。
//! 控えの読み出し（本人のスレッドだけ）は呼び出し側が [`ChatStore::context_snapshot`] で行う。

use std::collections::{BTreeSet, HashSet};
use std::hash::BuildHasher;

use authz::AuthContext;
use serde::Serialize;
use uuid::Uuid;

use crate::error::ChatError;
use crate::store::{ChatStore, ContextSnapshot, SnapshotEntry};

/// 利用者が「本来使うべきだった」とした文書。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedDocument {
    /// ファイルの storage node id。
    pub file_id: String,
    /// 特定のチャンクまで分かるとき（評価セットの正解など）。`None` ならファイルのどのチャンク
    /// でも一致とみなす（👎 でファイルを選んだとき）。
    pub chunk_id: Option<String>,
}

/// 期待した文書が文脈に入っていた位置 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextHit {
    pub chunk_id: String,
    pub file_id: String,
    /// 文脈内の並び順（1 始まり）。
    pub position: u32,
    /// 何回目の検索で入ったか（1 始まり）。
    pub search_round: u32,
    /// 文脈長の都合で切られていたか。
    pub folded: bool,
}

/// 生成の段の判定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum GenerationVerdict {
    /// 期待した文書は文脈に入っていた（検索は成功・生成で失敗）。
    GenerationFailure {
        /// 一致した位置（文脈の並び順）。
        hits: Vec<ContextHit>,
        /// 文脈に入っていたチャンクの件数（m）。
        total: u32,
    },
    /// 期待した文書は文脈に入ったが、一致した位置がすべて文脈長の都合で切られていた
    /// （モデルに根拠が丸ごとは見えていないので、生成の失敗とはしない）。
    TruncatedInContext {
        /// 一致した位置（すべて `folded`）。
        hits: Vec<ContextHit>,
        /// 文脈に入っていたチャンクの件数（m）。
        total: u32,
    },
    /// 期待した文書は文脈に無かった（生成の段では判定せず、検索側の段へ回す）。
    NotInContext,
    /// 当時のチャンクが再索引で消えており、同じ文脈を再現できない。
    Unreproducible {
        /// 消えたチャンクの数（重複を除く）。
        missing_chunks: u32,
        /// 控えにあったチャンクの数（重複を除く）。
        total_chunks: u32,
    },
}

/// 控えと期待した文書から判定する（純粋）。
///
/// `existing` は、控えのチャンク ID のうち `rag_chunk` にいまも残っているもの。
#[must_use]
pub fn judge<S: BuildHasher>(
    entries: &[SnapshotEntry],
    expected: &[ExpectedDocument],
    existing: &HashSet<String, S>,
) -> GenerationVerdict {
    let distinct: BTreeSet<&str> = entries.iter().map(|e| e.chunk_id.as_str()).collect();
    let missing = distinct
        .iter()
        .filter(|id| !existing.contains(**id))
        .count();
    if missing > 0 {
        return GenerationVerdict::Unreproducible {
            missing_chunks: to_u32(missing),
            total_chunks: to_u32(distinct.len()),
        };
    }
    let hits: Vec<ContextHit> = entries
        .iter()
        .filter(|e| expected.iter().any(|x| matches(x, e)))
        .map(|e| ContextHit {
            chunk_id: e.chunk_id.clone(),
            file_id: e.file_id.clone(),
            position: e.position,
            search_round: e.search_round,
            folded: e.folded,
        })
        .collect();
    let total = to_u32(entries.len());
    if hits.is_empty() {
        GenerationVerdict::NotInContext
    } else if hits.iter().all(|h| h.folded) {
        GenerationVerdict::TruncatedInContext { hits, total }
    } else {
        GenerationVerdict::GenerationFailure { hits, total }
    }
}

fn matches(x: &ExpectedDocument, e: &SnapshotEntry) -> bool {
    x.file_id == e.file_id && x.chunk_id.as_ref().is_none_or(|c| *c == e.chunk_id)
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl ChatStore {
    /// 生成の段を判定する（控えのチャンクの生存確認だけ DB を引く）。
    ///
    /// `snapshot` は呼び出し側が [`ChatStore::context_snapshot`]（本人のスレッドだけ）で読んだもの。
    /// 生存確認は `ctx` の tenant_id で絞り、控えにある ID だけを引く。UUID として読めない ID は
    /// `rag_chunk` の行ではありえないので、消えたものとして数える。
    pub async fn diagnose_generation(
        &self,
        ctx: &AuthContext,
        snapshot: &ContextSnapshot,
        expected: &[ExpectedDocument],
    ) -> Result<GenerationVerdict, ChatError> {
        let ids: Vec<Uuid> = snapshot
            .entries
            .iter()
            .filter_map(|e| Uuid::parse_str(&e.chunk_id).ok())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let alive = rag::store::existing_chunk_ids(self.pool(), ctx, &ids)
            .await
            .map_err(|e| ChatError::Internal(e.to_string()))?;
        // 控えの表記（文字列）で突き合わせる。UUID の表記ゆれ（大文字など）は正規化して引く。
        let existing: HashSet<String> = snapshot
            .entries
            .iter()
            .filter(|e| Uuid::parse_str(&e.chunk_id).is_ok_and(|id| alive.contains(&id)))
            .map(|e| e.chunk_id.clone())
            .collect();
        Ok(judge(&snapshot.entries, expected, &existing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(chunk: &str, file: &str, position: u32, round: u32, folded: bool) -> SnapshotEntry {
        SnapshotEntry {
            chunk_id: chunk.into(),
            file_id: file.into(),
            version: Some(1),
            position,
            search_round: round,
            folded,
        }
    }

    fn file(file: &str) -> ExpectedDocument {
        ExpectedDocument {
            file_id: file.into(),
            chunk_id: None,
        }
    }

    fn all_alive(entries: &[SnapshotEntry]) -> HashSet<String> {
        entries.iter().map(|e| e.chunk_id.clone()).collect()
    }

    fn context() -> Vec<SnapshotEntry> {
        vec![
            entry("c1", "f1", 1, 1, false),
            entry("c2", "f2", 2, 1, false),
            entry("c3", "f3", 3, 2, true),
            entry("c4", "f2", 4, 2, false),
        ]
    }

    #[test]
    fn expected_file_in_context_is_generation_failure_with_positions() {
        let e = context();
        let v = judge(&e, &[file("f2")], &all_alive(&e));
        let GenerationVerdict::GenerationFailure { hits, total } = &v else {
            panic!("生成の失敗になること: {v:?}");
        };
        assert_eq!(*total, 4);
        let got: Vec<(&str, u32, u32, bool)> = hits
            .iter()
            .map(|h| (h.chunk_id.as_str(), h.position, h.search_round, h.folded))
            .collect();
        assert_eq!(got, vec![("c2", 2, 1, false), ("c4", 4, 2, false)]);
    }

    #[test]
    fn partly_folded_match_is_still_generation_failure() {
        let mut e = context();
        // f3 は 3 番目（切られた）と 5 番目（切られていない）に入っていた。
        e.push(entry("c5", "f3", 5, 3, false));
        let v = judge(&e, &[file("f3")], &all_alive(&e));
        let GenerationVerdict::GenerationFailure { hits, total } = &v else {
            panic!("一部でも切られずに渡っていれば生成の失敗: {v:?}");
        };
        assert_eq!(*total, 5);
        let got: Vec<(u32, bool)> = hits.iter().map(|h| (h.position, h.folded)).collect();
        assert_eq!(got, vec![(3, true), (5, false)]);
    }

    #[test]
    fn match_cut_everywhere_is_truncated_not_generation_failure() {
        let e = context();
        let x = ExpectedDocument {
            file_id: "f3".into(),
            chunk_id: Some("c3".into()),
        };
        let v = judge(&e, &[x], &all_alive(&e));
        assert_eq!(
            v,
            GenerationVerdict::TruncatedInContext {
                hits: vec![ContextHit {
                    chunk_id: "c3".into(),
                    file_id: "f3".into(),
                    position: 3,
                    search_round: 2,
                    folded: true,
                }],
                total: 4,
            }
        );
        // 同じファイルでも別チャンクを期待していたら一致しない。
        let other = ExpectedDocument {
            file_id: "f3".into(),
            chunk_id: Some("c9".into()),
        };
        assert_eq!(
            judge(&e, &[other], &all_alive(&e)),
            GenerationVerdict::NotInContext
        );
    }

    #[test]
    fn expected_file_absent_is_not_generation_failure() {
        let e = context();
        assert_eq!(
            judge(&e, &[file("f9")], &all_alive(&e)),
            GenerationVerdict::NotInContext
        );
        // 期待した文書が無い・文脈が空でも生成の失敗にはしない。
        assert_eq!(
            judge(&e, &[], &all_alive(&e)),
            GenerationVerdict::NotInContext
        );
        assert_eq!(
            judge(&[], &[file("f1")], &HashSet::new()),
            GenerationVerdict::NotInContext
        );
    }

    #[test]
    fn vanished_chunks_make_it_unreproducible_before_matching() {
        let mut e = context();
        // 同じチャンクが別の回にも入っていた（重複は 1 件に数える）。
        e.push(entry("c1", "f1", 5, 3, false));
        let alive: HashSet<String> = ["c1", "c4"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            judge(&e, &[file("f2")], &alive),
            GenerationVerdict::Unreproducible {
                missing_chunks: 2,
                total_chunks: 4,
            }
        );
    }

    #[test]
    fn verdict_serializes_with_tag() {
        let v = GenerationVerdict::Unreproducible {
            missing_chunks: 1,
            total_chunks: 3,
        };
        assert_eq!(
            serde_json::to_value(&v).unwrap_or_default(),
            serde_json::json!({"verdict": "unreproducible", "missing_chunks": 1, "total_chunks": 3})
        );
    }
}
