//! 名前で探す一覧（AI のツール `list_workflows`・GAP-31）。`store.rs` から分離。
//!
//! 名前・現行版の表示名・説明の部分一致まで SQL で絞った候補（テナント・組織・種類・自分が持ち主のものを先に・
//! 新しい順）を、「自分が owner」か OpenFGA の viewer の判定（BatchCheck）で絞る（全件取得→フィルタをしない・
//! 二段の認可）。候補は ListObjects を引かずに DB から出す（ListObjects の上限で、共有された分が黙って欠けない・
//! BUG-149・[`crate::visible`]）。

use authz::{AuthContext, Consistency, Relation};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::model::{Artifact, ArtifactKind};
use crate::store::{artifact_columns, ArtifactRow, ArtifactStore};
use crate::visible::{in_order, Candidate, CHUNK, MAX_CHECKS};
use crate::{map_db, ArtifactError};

/// 名前で絞る候補の上限（これより多く当たったら、自分のもの以外を新しい順に打ち切る）。
const MAX_CANDIDATES: i64 = 1_000;
/// 探す語の上限（文字数）。
pub const MAX_SEARCH_QUERY_CHARS: usize = 100;

/// [`ArtifactStore::search_visible`] の結果。
#[derive(Debug, Clone)]
pub struct SearchPage {
    /// 見えるもの（更新の新しい順・`limit` 件まで）。
    pub items: Vec<Artifact>,
    /// ほかにも当たるものがある（かもしれない）。`limit` を超えて見つかったか、候補か OpenFGA に問う数の上限で
    /// 打ち切った。
    pub more: bool,
}

/// [`ArtifactStore::search_visible`] の頼み。
#[derive(Debug, Clone, Copy)]
pub struct SearchRequest<'a> {
    pub kind: ArtifactKind,
    /// 名前・現行版の表示名（`display_name`）・説明（`description`）に含む語（大文字小文字を区別しない・
    /// 空白だけ・省略は絞らない）。
    pub query: Option<&'a str>,
    /// 共有されたもの（viewer）も含めるか（偽なら自分が持ち主のものだけ）。
    pub include_shared: bool,
    /// 件数（1〜100）。
    pub limit: i64,
}

impl ArtifactStore {
    /// 名前で探す（自分が持ち主のもの・`include_shared` なら共有されたものも・新しい順）。
    ///
    /// 語は SQL の部分一致（`ILIKE`・`%` `_` `\` は文字として扱う）で絞り、見えるかは一覧と同じ判定（持ち主の列か
    /// OpenFGA の viewer）で決める。行ごとの監査は書かない（一覧と同じ・中身を読むときに `artifact.read` が残る）。
    pub async fn search_visible(
        &self,
        ctx: &AuthContext,
        req: SearchRequest<'_>,
    ) -> Result<SearchPage, ArtifactError> {
        let query = req.query.map(str::trim).filter(|q| !q.is_empty());
        if query.is_some_and(|q| q.chars().count() > MAX_SEARCH_QUERY_CHARS) {
            return Err(ArtifactError::Invalid(format!(
                "探す語は {MAX_SEARCH_QUERY_CHARS} 字までです"
            )));
        }
        let needle = query.map(|q| format!("%{}%", escape_like(q)));
        let limit = usize::try_from(req.limit.clamp(1, 100)).unwrap_or(1);
        let mut candidates: Vec<Candidate> = sqlx::query_as(
            "SELECT a.id, a.owner, a.updated_at \
             FROM artifact a \
             JOIN artifact_version v \
               ON v.tenant_id = a.tenant_id AND v.artifact_id = a.id AND v.version = a.current_version \
             WHERE a.tenant_id = $1 AND a.org = $2 AND a.kind = $3 AND a.deleted_at IS NULL \
               AND ($4 OR a.owner = $5) \
               AND ($6::text IS NULL OR a.name ILIKE $6 ESCAPE '\\' \
                    OR v.body->>'display_name' ILIKE $6 ESCAPE '\\' \
                    OR v.body->>'description' ILIKE $6 ESCAPE '\\') \
             ORDER BY (a.owner = $5) DESC, a.updated_at DESC, a.id DESC LIMIT $7",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(req.kind.as_str())
        .bind(req.include_shared)
        .bind(&ctx.principal().id)
        .bind(needle)
        .bind(MAX_CANDIDATES)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let cut_candidates = i64::try_from(candidates.len()).unwrap_or(i64::MAX) >= MAX_CANDIDATES;
        // 打ち切りは自分のものを後回しにしない（SQL の並び）。選ぶ順は持ち主を問わず新しい順。
        candidates.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
        let picked = self.pick_visible(ctx, &candidates, limit + 1).await?;
        let more = picked.ids.len() > limit || cut_candidates || picked.checks >= MAX_CHECKS;
        let mut ids = picked.ids;
        ids.truncate(limit);
        if ids.is_empty() {
            return Ok(SearchPage {
                items: Vec::new(),
                more,
            });
        }
        let rows: Vec<ArtifactRow> = sqlx::query_as(concat!(
            "SELECT ",
            artifact_columns!(),
            " FROM artifact \
             WHERE tenant_id = $1 AND org = $2 AND id = ANY($3) AND deleted_at IS NULL"
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ids)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let items = rows
            .into_iter()
            .map(ArtifactRow::into_artifact)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SearchPage {
            items: in_order(&ids, items, |a| a.id),
            more,
        })
    }

    /// それぞれを本人が編集できるか（入力順）。持ち主なら編集できる。ほかは editor を OpenFGA にまとめて問う
    /// （BatchCheck・見える一覧の注記に使う。保存の可否は保存の口が改めて確かめる）。
    pub async fn editable_flags(
        &self,
        ctx: &AuthContext,
        items: &[Artifact],
    ) -> Result<Vec<bool>, ArtifactError> {
        let ns = ctx.ns();
        let ask: Vec<authz::FgaObject> = items
            .iter()
            .filter(|a| a.owner != ctx.principal().id)
            .map(|a| ns.artifact(&a.id.to_string()))
            .collect();
        let mut held = authz::visible::holds_any(
            self.authz.as_ref(),
            &ctx.subject(),
            &[Relation::Editor],
            &ask,
            Consistency::MinimizeLatency,
        )
        .await
        .map_err(|e| ArtifactError::Internal(format!("authz: {e}")))?
        .into_iter();
        Ok(items
            .iter()
            .map(|a| a.owner == ctx.principal().id || held.next().unwrap_or(false))
            .collect())
    }
}

/// 表示名の照合（自分が持ち主のもの・新しい 1 件）。版の表を表示名の列の索引（`artifact_version_display_key_idx`・
/// migration 0175）から引き、現行の版だけを残す。結合テストが RLS の下でこの索引を使うことを実行計画で確かめるので
/// 公開している（それ以外から使わない）。
/// `$1` テナント・`$2` 組織・`$3` 種類・`$4` 表示名（前後の空白を除いたもの）・`$5` 本人。
#[doc(hidden)]
// querylint: allow(schema/unknown-column) display_key は migration 0175 の DO の中で足す（事前に流した DB で表のロックを取らないため）
pub const DISPLAY_NAME_OWN_SQL: &str = "SELECT a.id \
             FROM artifact_version v \
             JOIN artifact a \
               ON a.tenant_id = v.tenant_id AND a.id = v.artifact_id AND a.current_version = v.version \
             WHERE v.tenant_id = $1 AND v.display_key = $4 \
               AND a.tenant_id = $1 AND a.org = $2 AND a.kind = $3 AND a.deleted_at IS NULL AND a.owner = $5 \
             ORDER BY a.updated_at DESC, a.id DESC LIMIT 1";

/// 表示名の照合（ほかの人のもの・新しい順の 1 ページ）。[`DISPLAY_NAME_OWN_SQL`] と同じく索引から引く。
/// `$6`・`$7` は続きの位置（`updated_at`・`id`・最初のページは NULL）、`$8` は件数。
#[doc(hidden)]
// querylint: allow(schema/unknown-column) display_key は migration 0175 の DO の中で足す（事前に流した DB で表のロックを取らないため）
pub const DISPLAY_NAME_OTHERS_SQL: &str = "SELECT a.id, a.owner, a.updated_at \
                 FROM artifact_version v \
                 JOIN artifact a \
                   ON a.tenant_id = v.tenant_id AND a.id = v.artifact_id AND a.current_version = v.version \
                 WHERE v.tenant_id = $1 AND v.display_key = $4 \
                   AND a.tenant_id = $1 AND a.org = $2 AND a.kind = $3 AND a.deleted_at IS NULL AND a.owner <> $5 \
                   AND ($6::timestamptz IS NULL OR (a.updated_at, a.id) < ($6, $7)) \
                 ORDER BY a.updated_at DESC, a.id DESC LIMIT $8";

/// Unicode の White_Space の文字すべて（`char::is_whitespace` と同じ集合）。migration 0175 の列 `display_key`（トリガーで埋める）が、保存した表示名の
/// 前後から探す名前の側（`str::trim`）と同じ空白を除く。
#[cfg(test)]
const UNICODE_WHITESPACE: &str = "\u{9}\u{a}\u{b}\u{c}\u{d}\u{20}\u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";

impl ArtifactStore {
    /// 現行版の表示名（`display_name`）が `display_name` と一致する、見える 1 件を引く（会話の図のボタンが
    /// ワークフローを表示名で書いたときの解決・shiki-test#110）。
    ///
    /// 前後の空白は無視して完全一致で比べる。除く空白は Rust の `str::trim`（Unicode の White_Space）と同じ集合
    /// （全角空白・ノーブレークスペース・タブ・改行など）で、探す名前の側と保存した表示名の側で同じ。候補は SQL でテナント・組織・種類・表示名まで絞り（全件取得→フィルタ
    /// をしない）、見えるか（持ち主の列か OpenFGA の viewer）で絞る。同じ表示名が複数見えるときは、自分が持ち主の
    /// もの → 新しいもの の順で選ぶ。ほかの人のものは新しい順に少しずつ読み、見えるものが見つかるまで続ける（件数で
    /// 打ち切らない）。最後に [`Self::get`]（viewer の確認・`artifact.read` の監査）を通す。
    /// 見つからない・見えないものは区別せず [`ArtifactError::NotFound`]（存在秘匿）。
    pub async fn get_by_display_name(
        &self,
        ctx: &AuthContext,
        kind: ArtifactKind,
        display_name: &str,
        trace_id: Option<&str>,
    ) -> Result<Artifact, ArtifactError> {
        let wanted = display_name.trim();
        if wanted.is_empty() || wanted.chars().count() > MAX_SEARCH_QUERY_CHARS {
            return Err(ArtifactError::NotFound);
        }
        // 1. 自分が持ち主のもの（新しいもの）。持ち主の列で見えるので OpenFGA に問わない。
        let own: Option<Uuid> = sqlx::query_scalar(DISPLAY_NAME_OWN_SQL)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(kind.as_str())
            .bind(wanted)
            .bind(&ctx.principal().id)
            .fetch_optional(&self.db)
            .await
            .map_err(map_db)?;
        if let Some(id) = own {
            return self.get(ctx, id, trace_id).await;
        }
        // 2. ほかの人のもの（新しい順）を [`CHUNK`] 件ずつ読み、見える 1 件が見つかるまで続ける（件数で打ち切って、
        //    見える古いものを取りこぼさない）。
        let mut after: Option<(DateTime<Utc>, Uuid)> = None;
        loop {
            let page: Vec<Candidate> = sqlx::query_as(DISPLAY_NAME_OTHERS_SQL)
                .bind(ctx.tenant_id())
                .bind(ctx.org())
                .bind(kind.as_str())
                .bind(wanted)
                .bind(&ctx.principal().id)
                .bind(after.map(|(t, _)| t))
                .bind(after.map(|(_, id)| id))
                .bind(i64::try_from(CHUNK).unwrap_or(200))
                .fetch_all(&self.db)
                .await
                .map_err(map_db)?;
            let picked = self.pick_visible(ctx, &page, 1).await?;
            if let Some(id) = picked.ids.first().copied() {
                return self.get(ctx, id, trace_id).await;
            }
            match page.last() {
                Some(last) if page.len() >= CHUNK => after = Some((last.updated_at, last.id)),
                _ => return Err(ArtifactError::NotFound),
            }
        }
    }
}

/// `LIKE` の特殊文字（`%`・`_`・`\`）を文字として扱うように逃がす（`ESCAPE '\'`）。
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_key_column_trims_the_same_whitespace() {
        // 列 display_key（migration 0175 のトリガー・埋め戻し）が除く空白は、Rust の空白の集合（探す名前の側・`str::trim`）と同じ。
        let migration = include_str!("../../../migrations/0175_artifact_display_name_idx.sql");
        let escaped = UNICODE_WHITESPACE
            .chars()
            .fold(String::new(), |mut out, c| {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
                out
            });
        assert!(migration.contains(&format!("E'{escaped}'")), "{escaped}");
    }

    #[test]
    fn whitespace_set_matches_rust_trim() {
        let expected: String = (0..=0x0010_FFFF_u32)
            .filter_map(char::from_u32)
            .filter(|c| c.is_whitespace())
            .collect();
        assert_eq!(UNICODE_WHITESPACE, expected);
    }

    #[test]
    fn like_wildcards_are_matched_literally() {
        assert_eq!(escape_like("経費_100%"), "経費\\_100\\%");
        assert_eq!(escape_like("a\\b"), "a\\\\b");
        assert_eq!(escape_like("経費フロー"), "経費フロー");
    }
}
