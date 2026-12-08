//! 誤答診断の「生成」の段（#52 の 2/3）。
//!
//! 回答の文脈の控え（[`ContextSnapshot`]・本文を持たない ID の列）と、利用者が「本来使うべき
//! だった」とした文書（👎 で選んだもの・評価セットの正解）を突き合わせ、誤答の原因が生成にあるかを
//! 判定する。
//!
//! - 期待した文書が控えにある → 「検索は成功・生成で失敗」。文脈内の位置（n 番目 / 全 m 件）と、
//!   文脈長の都合で切られていたかを位置ごとに添える（すべて切られていたかは
//!   [`GenerationVerdict::all_hits_folded`] で分かる）。
//! - 控えに無い → 生成の段では判定しない（検索側の段へ回す）。
//! - 控えのチャンクが `rag_chunk` に残っていない（再索引で置き換わった）→ 「再現不可」。当時の
//!   文脈をもう組み立て直せず、チャンク ID での突き合わせも当時の ID と今の ID がずれうるため、
//!   ほかの判定より先に返す。
//!
//! 判定は純粋関数 [`judge`]。[`ChatStore::diagnose_generation`] は控えを
//! [`ChatStore::context_snapshot`]（スレッドの持ち主本人だけ）で読み、そのチャンクの生存だけを
//! DB で確かめる（呼び出し側が任意の ID の存否を問い合わせる経路は作らない）。
//!
//! チャンク ID・ファイル ID の突き合わせは、UUID として読めるものは正規化して比べる
//! （大文字小文字などの表記ゆれで一致を見逃さない）。

use std::collections::{BTreeSet, HashSet};
use std::hash::BuildHasher;

use authz::AuthContext;
use serde::Serialize;
use uuid::Uuid;

use crate::error::ChatError;
use crate::store::{ChatStore, SnapshotEntry};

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

impl GenerationVerdict {
    /// 生成の失敗で、一致した位置がすべて文脈長の都合で切られていた（モデルに根拠が丸ごとは
    /// 見えていなかった）か。
    #[must_use]
    pub fn all_hits_folded(&self) -> bool {
        match self {
            Self::GenerationFailure { hits, .. } => {
                !hits.is_empty() && hits.iter().all(|h| h.folded)
            }
            _ => false,
        }
    }
}

/// 控えと期待した文書から判定する（純粋）。
///
/// `existing` は、控えのチャンク ID のうち `rag_chunk` にいまも残っているもの（[`normalize_id`]
/// した表記）。
#[must_use]
pub fn judge<S: BuildHasher>(
    entries: &[SnapshotEntry],
    expected: &[ExpectedDocument],
    existing: &HashSet<String, S>,
) -> GenerationVerdict {
    let distinct: BTreeSet<String> = entries.iter().map(|e| normalize_id(&e.chunk_id)).collect();
    let missing = distinct.iter().filter(|id| !existing.contains(*id)).count();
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
    if hits.is_empty() {
        return GenerationVerdict::NotInContext;
    }
    GenerationVerdict::GenerationFailure {
        hits,
        total: to_u32(entries.len()),
    }
}

fn matches(x: &ExpectedDocument, e: &SnapshotEntry) -> bool {
    same_id(&x.file_id, &e.file_id) && x.chunk_id.as_ref().is_none_or(|c| same_id(c, &e.chunk_id))
}

/// ID の表記をそろえる（UUID として読めるものは小文字ハイフン区切りへ。それ以外はそのまま）。
#[must_use]
pub fn normalize_id(id: &str) -> String {
    Uuid::parse_str(id).map_or_else(|_| id.to_string(), |u| u.to_string())
}

fn same_id(a: &str, b: &str) -> bool {
    a == b || normalize_id(a) == normalize_id(b)
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl ChatStore {
    /// 回答 1 件の生成の段を判定する。
    ///
    /// 控えは [`ChatStore::context_snapshot`] で読む（スレッドの持ち主本人だけ・tenant_id ＋ org で
    /// 絞る）。控えが無い回答（この機能より前・未確定）は `None`。生存確認は `ctx` の tenant_id で
    /// 絞り、控えにある ID だけを引く。UUID として読めない ID は `rag_chunk` の行ではありえないので、
    /// 消えたものとして数える。
    pub async fn diagnose_generation(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
        expected: &[ExpectedDocument],
        trace_id: Option<&str>,
    ) -> Result<Option<GenerationVerdict>, ChatError> {
        let Some(snapshot) = self
            .context_snapshot(ctx, thread_id, message_id, trace_id)
            .await?
        else {
            return Ok(None);
        };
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
        let existing: HashSet<String> = alive.iter().map(Uuid::to_string).collect();
        Ok(Some(judge(&snapshot.entries, expected, &existing)))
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
        entries.iter().map(|e| normalize_id(&e.chunk_id)).collect()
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
        assert!(!v.all_hits_folded());
    }

    #[test]
    fn uuid_ids_match_regardless_of_case() {
        let chunk = "6f1c2b8e-0d3a-4b7c-9e21-5a4f3c2d1b0a";
        let file = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        let e = vec![entry(chunk, file, 1, 1, false)];
        let alive: HashSet<String> = [chunk.to_string()].into_iter().collect();
        let x = ExpectedDocument {
            file_id: file.to_uppercase(),
            chunk_id: Some(chunk.to_uppercase()),
        };
        assert!(matches!(
            judge(&e, &[x], &alive),
            GenerationVerdict::GenerationFailure { .. }
        ));
        // 控え側が大文字でも、生存確認（正規化した ID）と突き合う。
        let upper = vec![entry(&chunk.to_uppercase(), file, 1, 1, false)];
        assert!(matches!(
            judge(&upper, &[self::file(file)], &alive),
            GenerationVerdict::GenerationFailure { .. }
        ));
        assert_eq!(normalize_id("not-a-uuid"), "not-a-uuid");
    }

    #[test]
    fn match_cut_everywhere_is_generation_failure_marked_folded() {
        let e = context();
        let x = ExpectedDocument {
            file_id: "f3".into(),
            chunk_id: Some("c3".into()),
        };
        let v = judge(&e, &[x], &all_alive(&e));
        assert_eq!(
            v,
            GenerationVerdict::GenerationFailure {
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
        assert!(v.all_hits_folded(), "すべて切られていたことが分かる");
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
