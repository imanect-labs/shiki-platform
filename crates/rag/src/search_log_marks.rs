//! 回答ごとの自動の信号（検索の記録 `rag_search_log` への印付け・migration 0127）。
//!
//! チャットの回答（message_id）の生成が終わった時点で、その回答のための検索の行に印を付ける。
//!
//! - **検索し直し**（`search_round`）: その回答の中で何回目の検索か（検索を**始めた**順・1 始まり。
//!   並列の doc_search は終わる順が入れ替わるため、完了順ではなく `started_at` で数える）。
//!   2 以上が「同じ回答の中で検索し直した」。
//! - **引用されなかった**（`uncited`）: その検索が返したチャンクのどれも、回答の本文の引用
//!   （`[n]`）に入らなかった。0 件の検索も true。回答が中断したときは判定しない（NULL のまま）。
//!
//! 対象は doc_search ツールと古典 RAG 注入の検索だけ（同じ `message_id` を持つ、それ以外の
//! 呼び出し元の行は数えない）。印付けは検索の記録と同じ書き込み係が順に処理するので、回答の
//! 確定より前に積んだ記録は、印を付ける時点で書き終わっている。読み書きは
//! [`storage::db_tenant::begin_tenant_tx`] 経由で、`tenant_id` ＋ `org` ＋本人の行だけに触る。

use std::collections::HashSet;

use authz::AuthContext;
use uuid::Uuid;

use crate::error::RagError;
use crate::search_log::{Job, SearchCaller, SearchLog};

/// 回答 1 件分の印付けの依頼。
#[derive(Debug, Clone)]
pub struct AnswerMarks {
    /// 確定した回答（assistant のメッセージ）。
    pub message_id: Uuid,
    /// 回答の本文が引用したチャンク。`None` は回答が中断した等で「引用されなかった」を判定しない。
    pub cited_chunks: Option<HashSet<Uuid>>,
    /// この時刻より前に始めた検索は数えない（失敗した試行を捨てて一から作り直した回答で、捨てた
    /// 試行の検索を除く）。`None` は全部数える（チェックポイントから再開した回答・開始前の停止）。
    pub since: Option<std::time::Instant>,
}

/// 印を付ける行 1 件分（検索の記録の id・何回目の検索か・引用されなかったか）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowMark {
    pub id: Uuid,
    pub search_round: i32,
    pub uncited: Option<bool>,
}

/// 検索した順に並んだ行（id と返したチャンク）から印を決める（純関数）。
#[must_use]
pub fn row_marks<S: std::hash::BuildHasher>(
    rows: &[(Uuid, Vec<Uuid>)],
    cited: Option<&HashSet<Uuid, S>>,
) -> Vec<RowMark> {
    rows.iter()
        .enumerate()
        .map(|(i, (id, chunks))| RowMark {
            id: *id,
            search_round: i32::try_from(i + 1).unwrap_or(i32::MAX),
            uncited: cited.map(|c| !chunks.iter().any(|chunk| c.contains(chunk))),
        })
        .collect()
}

impl SearchLog {
    /// 回答の印付けを、検索の記録と同じ書き込み係へ積む（回答の確定を待たせない）。
    ///
    /// 失敗しても回答には影響させない（warn だけ）。書き込み待ちが溢れたときは `false`。
    pub fn spawn_mark(&self, ctx: &AuthContext, marks: AnswerMarks) -> bool {
        let message_id = marks.message_id;
        if self.enqueue(Job::Mark(ctx.clone(), marks)) {
            return true;
        }
        tracing::warn!(%message_id, "検索の記録の書き込み待ちが溢れたため、回答の印付けを省きます");
        false
    }

    /// 回答のための検索の行に印を付ける。印を付けた行数を返す。
    ///
    /// 同じ回答に対して何度呼んでも、その時点の行から同じ規則で付け直す。
    ///
    /// # Errors
    ///
    /// DB の読み書きに失敗したとき。
    pub async fn mark_answer(
        &self,
        ctx: &AuthContext,
        marks: &AnswerMarks,
    ) -> Result<u64, RagError> {
        let callers = [
            SearchCaller::DocSearch.as_str(),
            SearchCaller::ClassicRag.as_str(),
        ];
        let mut tx = storage::db_tenant::begin_tenant_tx(&self.pool, ctx.tenant()).await?;
        let rows: Vec<(Uuid, Vec<Uuid>)> = sqlx::query_as(
            "select id, result_chunk_ids from rag_search_log \
             where tenant_id = $1 and org = $2 and principal = $3 and message_id = $4 \
               and caller = any($5) \
               and ($6::bigint is null or coalesce(started_at, created_at) \
                    >= clock_timestamp() - $6::bigint * interval '1 microsecond') \
             order by coalesce(started_at, created_at), created_at, id",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(marks.message_id)
        .bind(&callers[..])
        // 経過（µs）を DB の時計から引いて境界にする（検索の started_at と同じ換算）。
        .bind(
            marks
                .since
                .map(|t| i64::try_from(t.elapsed().as_micros()).unwrap_or(i64::MAX)),
        )
        .fetch_all(&mut *tx)
        .await?;
        let marked = row_marks(&rows, marks.cited_chunks.as_ref());
        let ids: Vec<Uuid> = marked.iter().map(|m| m.id).collect();
        let rounds: Vec<i32> = marked.iter().map(|m| m.search_round).collect();
        let uncited: Vec<Option<bool>> = marked.iter().map(|m| m.uncited).collect();
        let n = sqlx::query(
            "update rag_search_log l set search_round = m.round, uncited = m.uncited \
             from unnest($4::uuid[], $5::int[], $6::bool[]) as m(id, round, uncited) \
             where l.tenant_id = $1 and l.org = $2 and l.principal = $3 and l.id = m.id",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(&ids)
        .bind(&rounds)
        .bind(&uncited)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn rounds_follow_search_order() {
        let rows = vec![
            (id(1), vec![id(10)]),
            (id(2), vec![]),
            (id(3), vec![id(30)]),
        ];
        let marks = row_marks(&rows, Some(&HashSet::new()));
        assert_eq!(
            marks.iter().map(|m| m.search_round).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(marks[1].id, id(2));
    }

    #[test]
    fn answer_without_citations_marks_every_search_uncited() {
        let rows = vec![(id(1), vec![id(10), id(11)]), (id(2), vec![])];
        let marks = row_marks(&rows, Some(&HashSet::new()));
        assert!(marks.iter().all(|m| m.uncited == Some(true)));
    }

    #[test]
    fn a_search_with_any_cited_chunk_is_not_uncited() {
        let rows = vec![(id(1), vec![id(10), id(11)]), (id(2), vec![id(20)])];
        let cited: HashSet<Uuid> = [id(11)].into_iter().collect();
        let marks = row_marks(&rows, Some(&cited));
        assert_eq!(marks[0].uncited, Some(false));
        assert_eq!(marks[1].uncited, Some(true));
    }

    #[test]
    fn interrupted_answer_marks_rounds_only() {
        let rows = vec![(id(1), vec![id(10)]), (id(2), vec![id(20)])];
        let marks = row_marks::<std::hash::RandomState>(&rows, None);
        assert_eq!(
            marks,
            vec![
                RowMark {
                    id: id(1),
                    search_round: 1,
                    uncited: None
                },
                RowMark {
                    id: id(2),
                    search_round: 2,
                    uncited: None
                },
            ]
        );
    }

    #[test]
    fn no_rows_no_marks() {
        assert!(row_marks(&[], Some(&HashSet::new())).is_empty());
    }
}
