//! StorageService: ゴミ箱: soft delete と一覧。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;

impl StorageService {
    /// フォルダをサブツリーごと論理削除する（ゴミ箱）。
    ///
    /// closure の子孫（自身含む・生存分）を 1 txn でまとめて `deleted_at` する。refcount は
    /// soft-delete では減らさない（復元可能な間は本体を参照し続ける・LbvQZ と対称）。
    #[tracing::instrument(
        name = "storage.soft_delete",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "folder", node_id = %folder_id),
    )]
    pub async fn soft_delete_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(async {
        let node = self.load_node(ctx, folder_id, false).await?;
        if node.kind != NodeKind::Folder {
            return Err(StorageError::NotFound);
        }
        self.require(
            ctx,
            Relation::Editor,
            &ctx.ns().folder(&folder_id.to_string()),
            AuditAction::FolderDelete,
            "folder",
            &folder_id.to_string(),
            trace_id,
        )
        .await?;

        let mut tx = self.db.begin().await?;
        // 先に別の文で、配下（自身含む・生存分）を id の昇順に押さえる（PIT-16 の move と同じ順）。1 つの UPDATE の
        // 中で closure の配下を引くだけだと、その文の snapshot より後に commit した子（並行して作られたファイル・
        // 移されたノード）に印が付かず、削除したフォルダの下に生きたノードが残る。READ COMMITTED は文ごとに
        // snapshot を取り直すので、ロックを待った後の UPDATE は、並行の作成が commit した子も含めて印を付ける。
        // 作成は親と祖先を FOR SHARE で押さえる（upload::lock_parent_for_create）ので、ここで待ち合う。
        // FOR UPDATE ではなく FOR NO KEY UPDATE にするのは、作成の closure の挿入が外部キーで祖先に取る
        // FOR KEY SHARE と衝突させないため（衝突させると、親だけを押さえる作成とデッドロックになる）。
        sqlx::query(
            "SELECT id FROM node \
             WHERE org = $1 AND tenant_id = $2 AND deleted_at IS NULL \
               AND id IN (SELECT descendant FROM node_closure WHERE tenant_id = $2 AND ancestor = $3) \
             ORDER BY id FOR NO KEY UPDATE OF node",
        )
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(folder_id)
        .fetch_all(&mut *tx)
        .await?;
        // サブツリー（自身含む）の生存ノードをまとめて論理削除する。version も進めて、各書込
        // イベントの冪等キー (node_id, version) が move/delete/restore 間で衝突しないようにする。
        let affected: Vec<(Uuid, i64)> = sqlx::query_as(
            "UPDATE node SET deleted_at = now(), updated_at = now(), version = version + 1, \
             updated_by = $4 \
             WHERE org = $1 AND tenant_id = $2 AND deleted_at IS NULL \
               AND id IN (SELECT descendant FROM node_closure WHERE tenant_id = $2 AND ancestor = $3) \
             RETURNING id, version",
        )
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(folder_id)
        .bind(&ctx.principal().id)
        .fetch_all(&mut *tx)
        .await?;
        if affected.is_empty() {
            return Err(StorageError::NotFound);
        }
        // 進めた後のフォルダ自身の version（イベントに載せる）。
        let folder_version = affected
            .iter()
            .find(|(id, _)| *id == folder_id)
            .map(|(_, v)| *v)
            .ok_or(StorageError::NotFound)?;
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::FolderDelete,
                object_type: "folder",
                object_id: &folder_id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: json!({ "subtree_count": affected.len() }),
            },
            Chain::Yes,
        )
        .await?;
        // 書込イベント（Task 1.8）。サブツリーは 1 操作 1 イベントに留め、購読側が node_closure
        // （soft-delete でも残る）で配下ファイルを展開して索引を除去する。
        event::emit_on(
            &mut tx,
            ctx,
            WriteEvent {
                node_id: folder_id,
                version: folder_version,
                op: WriteOp::Delete,
                payload: json!({
                    "kind": "folder",
                    "subtree_count": affected.len(),
                }),
            },
            trace_id,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
        .await)
    }

    /// 論理削除（ゴミ箱）。blob refcount は減らさない（減らすのは完全削除 `purge` だけ）。
    #[tracing::instrument(
        name = "storage.soft_delete",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", node_id = %file_id),
    )]
    pub async fn soft_delete_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            async {
                let node = self.load_node(ctx, file_id, false).await?;
                if node.kind != NodeKind::File {
                    return Err(StorageError::NotFound);
                }
                self.require(
                    ctx,
                    Relation::Editor,
                    &ctx.ns().file(&file_id.to_string()),
                    AuditAction::FileDelete,
                    "file",
                    &file_id.to_string(),
                    trace_id,
                )
                .await?;

                let mut tx = self.db.begin().await?;
                // version も進めて書込イベントの冪等キー (node_id, version) を一意に保つ。
                let new_version: Option<i64> = sqlx::query_scalar(
            "UPDATE node SET deleted_at = now(), updated_at = now(), version = version + 1, \
             updated_by = $4 \
             WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL \
             RETURNING version",
        )
        .bind(file_id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .fetch_optional(&mut *tx)
        .await?;
                let Some(new_version) = new_version else {
                    return Err(StorageError::NotFound);
                };
                // 論理削除（ゴミ箱）では blob refcount を**減らさない**。復元可能な間は実体を参照し続ける
                // ため、ここで減らすと将来の refcount GC が復元可能ファイルの本体を消し得る（LbvQZ）。
                // 減算は完全削除（`purge::purge_locked`）でのみ行う。
                audit::record_on(
                    &mut tx,
                    ctx,
                    AuditEntry {
                        action: AuditAction::FileDelete,
                        object_type: "file",
                        object_id: &file_id.to_string(),
                        decision: Decision::Allow,
                        trace_id,
                        metadata: json!({}),
                    },
                    Chain::Yes,
                )
                .await?;
                // 書込イベント（Task 1.8）。購読側はベクタ/全文/メタを除去する。
                event::emit_on(
                    &mut tx,
                    ctx,
                    WriteEvent {
                        node_id: file_id,
                        version: new_version,
                        op: WriteOp::Delete,
                        payload: json!({ "kind": "file" }),
                    },
                    trace_id,
                )
                .await?;
                tx.commit().await?;
                Ok(())
            }
            .await,
        )
    }

    /// ゴミ箱一覧（削除の根ノードのみ）を新しい順に 1 ページ返す。
    ///
    /// 「削除の根」＝ `deleted_at` があり、かつ親が生存（または無い）ノード。フォルダ削除では
    /// サブツリーが丸ごと消えるが、ゴミ箱にはその根（フォルダ）だけを 1 件として見せる。
    /// 復元できる（editor）ものだけを post-filter で返す。keyset `(deleted_at, id)` 降順で
    /// ページングし、全件取得はしない。**システム領域（#392）は出さない** — ドライブに
    /// 見えなかったものがゴミ箱から現れると「隠す」意味が崩れるため。
    #[tracing::instrument(
        name = "storage.list_trash",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), limit = limit, count = tracing::field::Empty),
    )]
    pub async fn list_trash(
        &self,
        ctx: &AuthContext,
        cursor: Option<&str>,
        limit: usize,
        trace_id: Option<&str>,
    ) -> Result<ChildPage, StorageError> {
        crate::span_err::storage(
            async {
                // ゴミ箱閲覧は org メンバーであること（root 列挙と同格）。
                self.require(
                    ctx,
                    Relation::Member,
                    &ctx.ns().organization(ctx.org()),
                    AuditAction::TrashList,
                    "organization",
                    ctx.org(),
                    trace_id,
                )
                .await?;

                let limit = limit.clamp(1, 100);
                let batch: i64 = (limit as i64 * 2).clamp(16, 200);
                let (mut after_ts, mut after_id) = match cursor {
                    Some(c) => {
                        let (ts, id) = decode_ts_cursor(c)?;
                        (Some(ts), Some(id))
                    }
                    None => (None, None),
                };

                let mut items: Vec<Node> = Vec::with_capacity(limit);
                let mut exhausted = false;
                while items.len() < limit && !exhausted {
                    // 削除の根: deleted_at あり ＆ 親が生存/無し。keyset は (deleted_at, id) 降順。
                    let sql = format!(
                        "SELECT {NODE_COLS} FROM node n \
                 WHERE n.org = $1 AND n.tenant_id = $2 AND n.deleted_at IS NOT NULL \
                   AND n.system = false \
                   AND NOT EXISTS ( \
                     SELECT 1 FROM node p WHERE p.id = n.parent_id AND p.deleted_at IS NOT NULL) \
                   AND ($3::text IS NULL OR (n.deleted_at, n.id) < ($3::timestamptz, $4)) \
                 ORDER BY n.deleted_at DESC, n.id DESC LIMIT $5"
                    );
                    let rows: Vec<NodeRow> = sqlx::query_as(&sql)
                        .bind(ctx.org())
                        .bind(ctx.tenant_id())
                        .bind(after_ts.as_deref())
                        .bind(after_id)
                        .bind(batch)
                        .fetch_all(&self.db)
                        .await?;
                    if (rows.len() as i64) < batch {
                        exhausted = true;
                    }
                    if rows.is_empty() {
                        break;
                    }
                    // 復元可能（editor）なものだけ見せる。即時剥奪反映のため強整合。
                    // 判定は BatchCheck にまとめる（子ごとに check すると往復と span が行数ぶん増える）。
                    // ページ外の行の判定失敗で一覧全体を落とさない（post_filter_front）。
                    let mut pending = std::collections::VecDeque::from(rows);
                    while items.len() < limit && !pending.is_empty() {
                        let decisions = post_filter_front(
                            self.authz.as_ref(),
                            ctx,
                            Relation::Editor,
                            pending.make_contiguous(),
                            limit - items.len(),
                        )
                        .await?;
                        let chunk: Vec<NodeRow> = pending.drain(..decisions.len()).collect();
                        for (row, allowed) in chunk.into_iter().zip(decisions) {
                            after_ts =
                                Some(row.deleted_at.map(|d| d.to_rfc3339()).unwrap_or_default());
                            after_id = Some(row.id);
                            if !allowed {
                                continue;
                            }
                            items.push(row_to_node(row)?);
                            if items.len() == limit {
                                break;
                            }
                        }
                    }
                }
                let next_cursor = if items.len() == limit {
                    match (after_ts, after_id) {
                        (Some(ts), Some(i)) => Some(encode_ts_cursor(&ts, i)),
                        _ => None,
                    }
                } else {
                    None
                };
                self.audit
                    .record(
                        ctx,
                        AuditEntry {
                            action: AuditAction::TrashList,
                            object_type: "organization",
                            object_id: ctx.org(),
                            decision: Decision::Allow,
                            trace_id,
                            metadata: json!({ "returned": items.len() }),
                        },
                    )
                    .await?;
                tracing::Span::current().record("count", items.len());
                Ok(ChildPage { items, next_cursor })
            }
            .await,
        )
    }

    // --- バージョニング（Task 1.7） ---
}
