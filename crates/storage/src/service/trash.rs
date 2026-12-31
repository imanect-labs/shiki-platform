//! StorageService: ゴミ箱: soft delete と一覧。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;

/// フォルダの論理削除に付ける条件（既定は条件なし）。両方を付けたら、版を先に比べる。
#[derive(Debug, Clone, Copy, Default)]
pub struct FolderDeleteCondition {
    /// フォルダ自身の版がこれと違えば [`StorageError::VersionConflict`]。中のノードの変更ではフォルダの版は
    /// 上がらないので、中を巻き込みたくないときは `only_if_empty` を使う。
    pub base_version: Option<i64>,
    /// 中（孫以下を含む）に生きているノードがあれば [`StorageError::FolderNotEmpty`]。ゴミ箱に入っている
    /// ノードは数えない。
    pub only_if_empty: bool,
}

impl StorageService {
    /// フォルダをサブツリーごと論理削除する（条件なしの
    /// [`soft_delete_folder_if`](Self::soft_delete_folder_if)）。
    pub async fn soft_delete_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        self.soft_delete_folder_if(ctx, folder_id, FolderDeleteCondition::default(), trace_id)
            .await
    }

    /// フォルダをサブツリーごと論理削除する（ゴミ箱）。`condition` を満たさなければ何も変えない。
    ///
    /// 条件は、認可を通した後、行を押さえた後、書き込む前に確かめる（権限の無い人に版や中の有無を返さない）。
    ///
    /// closure の子孫（自身含む・生存分）を 1 txn でまとめて `deleted_at` する。refcount は
    /// soft-delete では減らさない（復元可能な間は本体を参照し続ける・LbvQZ と対称）。
    #[tracing::instrument(
        name = "storage.soft_delete",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "folder", node_id = %folder_id),
    )]
    pub async fn soft_delete_folder_if(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        condition: FolderDeleteCondition,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            placement::until_settled(|consistency| {
                self.try_soft_delete_folder(ctx, folder_id, condition, consistency, trace_id)
            })
            .await,
        )
    }

    /// [`soft_delete_folder_if`](Self::soft_delete_folder_if) の 1 回分。
    /// 認可した後に対象の配置が変わっていれば、何も変えずに `None` を返す（呼ぶ側が認可からやり直す）。
    async fn try_soft_delete_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        condition: FolderDeleteCondition,
        consistency: Consistency,
        trace_id: Option<&str>,
    ) -> Result<Option<()>, StorageError> {
        let node = self.load_node(ctx, folder_id, false).await?;
        if node.kind != NodeKind::Folder {
            return Err(StorageError::NotFound);
        }
        // 認可の前に配置を読む（行を押さえた後に突き合わせる）。
        let placement =
            placement::Placement::read(&mut *self.db.acquire().await?, ctx, vec![folder_id])
                .await?;
        self.require_with(
            ctx,
            Relation::Editor,
            &ctx.ns().folder(&folder_id.to_string()),
            AuditAction::FolderDelete,
            "folder",
            &folder_id.to_string(),
            consistency,
            trace_id,
        )
        .await?;

        let mut tx = self.db.begin().await?;
        let affected = if condition.only_if_empty {
            delete_empty_folder_row(&mut tx, ctx, folder_id, condition.base_version, &placement)
                .await?
        } else {
            delete_subtree_rows(&mut tx, ctx, folder_id, condition.base_version, &placement).await?
        };
        let Some(affected) = affected else {
            return Ok(None);
        };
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
        Ok(Some(()))
    }

    /// ファイルの論理削除（条件なしの [`soft_delete_file_with_base`](Self::soft_delete_file_with_base)）。
    pub async fn soft_delete_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        self.soft_delete_file_with_base(ctx, file_id, None, trace_id)
            .await
    }

    /// 論理削除（ゴミ箱）。blob refcount は減らさない（減らすのは完全削除 `purge` だけ）。
    ///
    /// `base_version` があれば、行を押さえた後の版と比べ、違えば何も変えずに
    /// [`StorageError::VersionConflict`]（確かめた後に入った内容の更新をゴミ箱へ巻き込まない）。
    #[tracing::instrument(
        name = "storage.soft_delete",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", node_id = %file_id),
    )]
    pub async fn soft_delete_file_with_base(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        base_version: Option<i64>,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            placement::until_settled(|consistency| {
                self.try_soft_delete_file(ctx, file_id, base_version, consistency, trace_id)
            })
            .await,
        )
    }

    /// [`soft_delete_file_with_base`](Self::soft_delete_file_with_base) の 1 回分。
    /// 認可した後に対象の配置が変わっていれば、何も変えずに `None` を返す（呼ぶ側が認可からやり直す）。
    async fn try_soft_delete_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        base_version: Option<i64>,
        consistency: Consistency,
        trace_id: Option<&str>,
    ) -> Result<Option<()>, StorageError> {
        let node = self.load_node(ctx, file_id, false).await?;
        if node.kind != NodeKind::File {
            return Err(StorageError::NotFound);
        }
        // 認可の前に配置を読む（行を押さえた後に突き合わせる）。
        let placement =
            placement::Placement::read(&mut *self.db.acquire().await?, ctx, vec![file_id]).await?;
        self.require_with(
            ctx,
            Relation::Editor,
            &ctx.ns().file(&file_id.to_string()),
            AuditAction::FileDelete,
            "file",
            &file_id.to_string(),
            consistency,
            trace_id,
        )
        .await?;

        let mut tx = self.db.begin().await?;
        // 条件付きなら、内容の更新と同じ行ロックで直列にしてから版を比べる。
        let locked = if base_version.is_some() {
            upload::lock_file_for_content(&mut tx, ctx, file_id, base_version).await
        } else {
            lock_live_row(&mut tx, ctx, file_id).await.map(drop)
        };
        // 認可してから押さえるまでの間に、対象か祖先が動いていれば、認可からやり直す。
        if placement.settle(&mut tx, ctx, locked).await?.is_none() {
            return Ok(None);
        }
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
        Ok(Some(()))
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

/// 申告した版が今の版と違えば [`StorageError::VersionConflict`]（今の版つき）。申告が無ければ通す。
///
/// 呼ぶ側は、editor を確かめ、行を押さえてから `current` を読むこと。
pub(super) fn ensure_base_version(
    base_version: Option<i64>,
    current: i64,
) -> Result<(), StorageError> {
    match base_version {
        Some(base) if base != current => Err(StorageError::VersionConflict { current }),
        _ => Ok(()),
    }
}

/// commit 済みの今の版が申告した版と違えば [`StorageError::VersionConflict`]（申告が無ければ何も読まない）。
///
/// 行を押さえる前の早い断りに使う。認可を待っている間に版が上がることがあるので、認可の前に読んだ値を使わず、
/// ここで読み直す（古い版を「今の版」として返さない）。
pub(super) async fn reject_stale_base_version(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
    base_version: Option<i64>,
) -> Result<(), StorageError> {
    if base_version.is_none() {
        return Ok(());
    }
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM node \
         WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL",
    )
    .bind(node_id)
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .fetch_optional(&mut *conn)
    .await?;
    ensure_base_version(base_version, current.ok_or(StorageError::NotFound)?)
}

/// フォルダのサブツリー（自身を含む・生存分）をまとめて論理削除し、(id, 進めた版) を返す。認可した配置から動いて
/// いれば、何も変えずに `None`。
async fn delete_subtree_rows(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    folder_id: Uuid,
    base_version: Option<i64>,
    placement: &placement::Placement,
) -> Result<Option<Vec<(Uuid, i64)>>, StorageError> {
    // もう違う版は、配下を押さえる前に断る（大きなフォルダで、通らない要求が配下を待たせない）。
    // 並行の変更に対する判定は、押さえた後の比較がする。
    let early = reject_stale_base_version(&mut *conn, ctx, folder_id, base_version).await;
    if early.is_err() {
        return placement
            .settle(conn, ctx, early.map(|()| Vec::new()))
            .await;
    }
    // 先に別の文で、配下（自身含む・生存分）を id の昇順に押さえる（PIT-16 の move と同じ順）。1 つの UPDATE の
    // 中で closure の配下を引くだけだと、その文の snapshot より後に commit した子（並行して作られたファイル・
    // 移されたノード）に印が付かず、削除したフォルダの下に生きたノードが残る。READ COMMITTED は文ごとに
    // snapshot を取り直すので、ロックを待った後の UPDATE は、並行の作成が commit した子も含めて印を付ける。
    // 作成は親と祖先を FOR SHARE で押さえる（upload::lock_parent_for_create）ので、ここで待ち合う。
    // FOR UPDATE ではなく FOR NO KEY UPDATE にするのは、作成の closure の挿入が外部キーで祖先に取る
    // FOR KEY SHARE と衝突させないため（衝突させると、親だけを押さえる作成とデッドロックになる）。
    let locked: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, version FROM node \
         WHERE org = $1 AND tenant_id = $2 AND deleted_at IS NULL \
           AND id IN (SELECT descendant FROM node_closure \
                      WHERE tenant_id = $2 AND org = $1 AND ancestor = $3) \
         ORDER BY id FOR NO KEY UPDATE OF node",
    )
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(folder_id)
    .fetch_all(&mut *conn)
    .await?;
    // 押さえた後の値（ロックを待った行は、待った後の版が返る）。並行の削除が先に commit していれば行が無い。
    let current = locked
        .iter()
        .find(|(id, _)| *id == folder_id)
        .map(|(_, v)| *v)
        .ok_or(StorageError::NotFound)?;
    // 認可してから押さえるまでの間に、フォルダか祖先が動いていれば、認可からやり直す。
    let checked = ensure_base_version(base_version, current);
    if placement.settle(&mut *conn, ctx, checked).await?.is_none() {
        return Ok(None);
    }
    // サブツリー（自身含む）の生存ノードをまとめて論理削除する。version も進めて、各書込
    // イベントの冪等キー (node_id, version) が move/delete/restore 間で衝突しないようにする。
    let rows = sqlx::query_as::<_, (Uuid, i64)>(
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
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(rows))
}

/// 中に生きたノードが無いフォルダ自身の 1 行だけを論理削除し、(id, 進めた版) を返す。
///
/// 書き換えるのは自身だけなので、押さえる・書き換えるのどちらも id の等値で引き、配下（ゴミ箱のものを含む）を
/// 走査しない。作成・復元・移動はどれも入れる先のフォルダを押さえるので、自身を押さえた後に中へ生きたノードが
/// 増えることは無い。
async fn delete_empty_folder_row(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    folder_id: Uuid,
    base_version: Option<i64>,
    placement: &placement::Placement,
) -> Result<Option<Vec<(Uuid, i64)>>, StorageError> {
    let checked = check_empty_folder(&mut *conn, ctx, folder_id, base_version).await;
    // 認可してから押さえるまでの間に、フォルダか祖先が動いていれば、認可からやり直す（版や中の有無も返さない）。
    if placement.settle(&mut *conn, ctx, checked).await?.is_none() {
        return Ok(None);
    }
    let rows = sqlx::query_as(
        "UPDATE node SET deleted_at = now(), updated_at = now(), version = version + 1, \
         updated_by = $4 \
         WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL \
         RETURNING id, version",
    )
    .bind(folder_id)
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .bind(&ctx.principal().id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(rows))
}

/// フォルダ自身の行を押さえ、版と、中に生きたノードが無いことを確かめる。
async fn check_empty_folder(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    folder_id: Uuid,
    base_version: Option<i64>,
) -> Result<(), StorageError> {
    let current = lock_live_row(&mut *conn, ctx, folder_id).await?;
    ensure_base_version(base_version, current)?;
    // 押さえた文とは別の文で見る（READ COMMITTED は文ごとに snapshot を取り直すので、ロックを待っている間に
    // commit した作成も見える）。削除したフォルダの下に生きたノードは無い（論理削除がサブツリーごと印を付ける）ので、
    // 直下だけを、生きた子の部分索引（node_parent_idx）で見れば足りる。
    let has_live_child: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM node \
         WHERE tenant_id = $1 AND org = $2 AND parent_id = $3 AND deleted_at IS NULL)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(folder_id)
    .fetch_one(&mut *conn)
    .await?;
    if has_live_child {
        return Err(StorageError::FolderNotEmpty);
    }
    Ok(())
}

/// 生きているノードの 1 行を、書き換えのために押さえ、今の版を返す（外部キーの `FOR KEY SHARE` とは衝突させない）。
async fn lock_live_row(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node_id: Uuid,
) -> Result<i64, StorageError> {
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM node \
         WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL \
         FOR NO KEY UPDATE",
    )
    .bind(node_id)
    .bind(ctx.org())
    .bind(ctx.tenant_id())
    .fetch_optional(&mut *conn)
    .await?;
    current.ok_or(StorageError::NotFound)
}
