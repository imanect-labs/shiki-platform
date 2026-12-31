//! 別々に課された絞り込み（会話の検索フォルダ・モデルのツール引数）の**交差**（#423・#965）。
//!
//! `SearchScope` は「フォルダ配下全体 ∪ 個別ファイル」の和集合なので、2 つのスコープの交差は
//! 1 つの `SearchScope` で表せる。木の部分木どうしは「入れ子」か「交わらない」のどちらかで、
//! 交差は各組の内側の方になるため:
//!
//! 交差 = { 一方の要素のうち、もう一方の内側にあるもの }
//!      ∪ { その逆 }
//!
//! 「内側にあるか」は**同じ種別の一致**か、フォルダからの真の子孫（`node_closure` の depth > 0・
//! tenant 述語付き）で判定する。種別をまたいだ一致は認めない: 一方がフォルダの ID を誤って
//! `files` に入れていても（その場合 `file:` タグは何にも一致しない）、モデルが同じ ID を
//! `folder_ids` に渡して配下全体へ広げることはできない。
//!
//! **権限は一切広がらない**: 交差はどちらの部分集合でもあり、検索時にはさらに可読集合
//! （pre-filter）と OpenFGA の file check（post-filter）が掛かる。union にすると、会話の
//! 検索フォルダの外へモデルの指定で出られてしまうため、必ず交差を取る。

use std::collections::HashSet;

use authz::AuthContext;
use uuid::Uuid;

use crate::error::RagError;
use crate::search::{SearchOutput, SearchService};
use crate::search_types::{SearchDebug, SearchMode, SearchScope};
use crate::vector_store::ScoredChunk;

impl SearchService {
    /// 絞り込みを複数課して検索する（全部の内側だけを探す・#423 / #965）。
    ///
    /// 会話の検索フォルダとモデルの絞り込みのように、別々に課された絞り込みを**交差前のまま**渡す。
    /// 交差を先に 1 つへまとめて渡すと、その後にフォルダが移動されたとき、課した範囲の制約が失われる。
    ///
    /// - 空の絞り込みは捨てる。1 つも残らなければ、読める全体を [`Self::search`] と同じに探す。
    /// - 交差が空なら検索せずに 0 件を返す（空のスコープは「絞らない」になるため）。この場合も
    ///   `rag.search` の監査は残す（全検索操作の監査・NFR-6）。
    /// - 検索するときは、候補を全部の絞り込みで**検索時点の木に対して**再検証する。フォルダやファイルが
    ///   移動された直後（索引の再タグ付けは非同期）でも範囲を外れない。
    pub async fn search_narrowed_within(
        &self,
        ctx: &AuthContext,
        query: &str,
        top_k: Option<u32>,
        mode: SearchMode,
        narrows: &[&SearchScope],
        trail: impl Into<crate::AuditTrail<'_>>,
    ) -> Result<SearchOutput, RagError> {
        // 絞り込みの交差を取る前から検索の開始とする（並列の検索の回を開始順で数える）。
        let trail = trail.into().started_now();
        let narrows: Vec<&SearchScope> =
            narrows.iter().copied().filter(|n| !n.is_empty()).collect();
        if narrows.is_empty() {
            return self.search(ctx, query, top_k, mode, None, trail).await;
        }
        // 交差を順に取る（木の部分木どうしは入れ子か交わらないので、交差は 1 つで表せる）。
        let mut scope: Option<SearchScope> = None;
        for narrow in &narrows {
            // 検索に入る前の失敗も検索 1 回の失敗として数える（検索本体の失敗は search_bounded が数える）。
            let count_error = |e: &RagError| crate::search_observe::count_error(trail.source, e);
            let next = self
                .narrow_scope(ctx, scope.as_ref(), narrow)
                .await
                .inspect_err(count_error)?;
            if next.is_empty() {
                self.audit_citations(
                    ctx,
                    query,
                    &[],
                    &std::collections::HashMap::new(),
                    Some(&next),
                    trail,
                )
                .await
                .inspect_err(count_error)?;
                let debug = SearchDebug {
                    scope_empty: true,
                    ..SearchDebug::default()
                };
                let top_k = self.effective_top_k(top_k);
                self.record_search(ctx, &trail, mode, true, top_k, &debug, &[], true);
                let output = SearchOutput {
                    results: Vec::new(),
                    debug,
                };
                // 検索しないで返す経路も、検索 1 回として観測へ出す（理由は no_readable）。
                let span = crate::telemetry::search_span(top_k, mode, true);
                crate::telemetry::record_search(&span, &output.debug, 0);
                super::observe_outcome(&span, ctx, &trail, &output, top_k);
                return Ok(output);
            }
            scope = Some(next);
        }
        // 全部の絞り込みを検索時点の木で再検証する（全部の内側 = 交差の内側）。
        self.search_bounded(
            ctx,
            query,
            top_k,
            mode,
            scope.as_ref(),
            &narrows,
            trail,
            None,
        )
        .await
    }

    /// ファイルが `scope` の内側にあるか（検索時点の木で判定・`doc_read` の範囲限定・#425）。
    ///
    /// 会話の検索フォルダは利用者が選んだ制限なので、検索だけでなく本文の読み出しにも同じ範囲を課す。
    pub async fn file_in_scope(
        &self,
        ctx: &AuthContext,
        scope: &SearchScope,
        file_id: Uuid,
    ) -> Result<bool, RagError> {
        let probe = [ScoredChunk {
            chunk_id: file_id,
            node_id: file_id,
            score: 0.0,
        }];
        Ok(self
            .files_within(ctx, scope, &probe)
            .await?
            .contains(&file_id))
    }

    /// 候補のうち、ファイルが `bound` の内側にあるものの node_id 集合（検索時点の木で判定）。
    pub(super) async fn files_within(
        &self,
        ctx: &AuthContext,
        bound: &SearchScope,
        chunks: &[ScoredChunk],
    ) -> Result<HashSet<Uuid>, RagError> {
        let files: Vec<Uuid> = chunks
            .iter()
            .map(|c| c.node_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if files.is_empty() {
            return Ok(HashSet::new());
        }
        let mut inside: HashSet<Uuid> = files
            .iter()
            .filter(|f| bound.files.contains(f))
            .copied()
            .collect();
        if !bound.folders.is_empty() {
            let under: Vec<Uuid> = sqlx::query_scalar(
                "select descendant from node_closure \
                 where tenant_id = $1 and depth > 0 and ancestor = any($2) and descendant = any($3)",
            )
            .bind(ctx.tenant_id())
            .bind(&bound.folders)
            .bind(&files)
            .fetch_all(&self.pool)
            .await?;
            inside.extend(under);
        }
        Ok(inside)
    }

    /// これまでの範囲 `base`（None = 全可読範囲）を `narrow` で絞った実効スコープを返す。
    ///
    /// 返り値が空なら交差が空（＝検索しても何も返らない）。空の `SearchScope` は検索側で
    /// 「絞らない」と解釈されるので、呼び出し側は**空なら検索せずに 0 件を返す**こと（fail-closed）。
    /// `narrow` が空のときは `base` をそのまま返す（絞り込みの指定なし）。
    pub async fn narrow_scope(
        &self,
        ctx: &AuthContext,
        base: Option<&SearchScope>,
        narrow: &SearchScope,
    ) -> Result<SearchScope, RagError> {
        let base = base.filter(|b| !b.is_empty());
        if narrow.is_empty() {
            return Ok(base.cloned().unwrap_or_default());
        }
        let Some(base) = base else {
            // 範囲がまだ無い: 絞り込みがそのまま実効スコープ（存在しない id は何にも一致しない）。
            return Ok(dedup(narrow.clone()));
        };
        let ids: Vec<Uuid> = base
            .folders
            .iter()
            .chain(&base.files)
            .chain(&narrow.folders)
            .chain(&narrow.files)
            .copied()
            .collect();
        let edges: HashSet<(Uuid, Uuid)> = sqlx::query_as::<_, (Uuid, Uuid)>(
            "select ancestor, descendant from node_closure \
             where tenant_id = $1 and depth > 0 and ancestor = any($2) and descendant = any($2)",
        )
        .bind(ctx.tenant_id())
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        // `xs` のうち `scope` の内側にあるもの。`same_kind` は `scope` 側の同じ種別の列
        // （フォルダならフォルダ、ファイルならファイル）で、一致はその中でだけ認める。
        let pick = |xs: &[Uuid], same_kind: &[Uuid], scope: &SearchScope| -> Vec<Uuid> {
            xs.iter()
                .filter(|x| {
                    same_kind.contains(x)
                        || scope.folders.iter().any(|f| edges.contains(&(*f, **x)))
                })
                .copied()
                .collect()
        };
        let mut folders = pick(&narrow.folders, &base.folders, base);
        folders.extend(pick(&base.folders, &narrow.folders, narrow));
        let mut files = pick(&narrow.files, &base.files, base);
        files.extend(pick(&base.files, &narrow.files, narrow));
        Ok(dedup(SearchScope { folders, files }))
    }
}

/// 順序を保って重複を除く（監査ログとタグ数を無駄に膨らませない）。
fn dedup(scope: SearchScope) -> SearchScope {
    let uniq = |xs: Vec<Uuid>| {
        let mut seen = HashSet::new();
        xs.into_iter().filter(|x| seen.insert(*x)).collect()
    };
    SearchScope {
        folders: uniq(scope.folders),
        files: uniq(scope.files),
    }
}
