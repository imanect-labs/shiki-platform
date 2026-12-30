//! StorageService: メタ更新・移動/リネーム（closure 張り替え）。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
use super::lock_set::{lock_nodes, LockMode, LockSpec};
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::tuple_commit::run_to_end;

impl StorageService {
    /// ノード（ファイル/フォルダ）のリネーム・移動を **1 トランザクションで原子的に**適用する。
    ///
    /// `expect` でファイル/フォルダ種別を強制し（種別違いは存在秘匿の `NotFound`）、
    /// `new_name`: 指定でリネーム。`new_parent`: `Some(Some(p))` で `p` 配下へ、
    /// `Some(None)` でルートへ移動、`None` で移動しない。move と rename を一度に指定しても
    /// 部分適用にならない。
    ///
    /// 移動はサブツリー全体の closure を張り替え、**循環（自身の配下への移動）を拒否**する。
    /// PIT-16: 移動サブツリー ∪ 移動先の祖先列を id 昇順ロックした単一 txn で更新する。
    ///
    /// `base_version` があれば、押さえた後の版と比べ（改名と移動が一緒でも 1 回）、違えば何も変えずに
    /// [`StorageError::VersionConflict`]。対象と移動先の認可は先に済ませる（権限の無い人に版を返さない）。
    // `new_parent` は「移動しない / ルートへ / 指定親へ」の三状態を表す意図的な
    // Option<Option<_>>。単一 txn で closure 張り替え＋各種ゲートを行うため長くなるが、
    // 分割すると txn 境界と循環検出の不変条件が読みづらくなるため一体に保つ。
    #[allow(
        clippy::too_many_lines,
        clippy::option_option,
        clippy::too_many_arguments
    )]
    async fn update_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        expect: NodeKind,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        base_version: Option<i64>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        if new_name.is_none() && new_parent.is_none() {
            return Err(StorageError::Invalid("変更内容がありません".into()));
        }
        if let Some(name) = new_name {
            validate_name(name)?;
        }
        // 早期の存在＋種別＋tenant ゲート（最新状態はロック後に再読込する・Lb76B）。
        let existing = self.load_node(ctx, node_id, false).await?;
        if existing.kind != expect {
            return Err(StorageError::NotFound);
        }
        let self_obj = node_fga_object(&ctx.ns(), expect, node_id);
        let action = update_action(expect);
        let id_str = node_id.to_string();
        // 対象ノードの editor 権限。
        self.require(
            ctx,
            Relation::Editor,
            &self_obj,
            action,
            expect.as_str(),
            &id_str,
            trace_id,
        )
        .await?;
        // 移動する場合は移動先の権限＋実在を確認。
        if let Some(target) = new_parent {
            match target {
                Some(p) => {
                    if p == node_id {
                        return Err(StorageError::Invalid("自分自身へは移動できません".into()));
                    }
                    self.require(
                        ctx,
                        Relation::Editor,
                        &ctx.ns().folder(&p.to_string()),
                        action,
                        "folder",
                        &p.to_string(),
                        trace_id,
                    )
                    .await?;
                    self.ensure_folder(ctx, p).await?;
                }
                None => {
                    self.require(
                        ctx,
                        Relation::Member,
                        &ctx.ns().organization(ctx.org()),
                        action,
                        "organization",
                        ctx.org(),
                        trace_id,
                    )
                    .await?;
                }
            }
        }

        let mut tx = self.db.begin().await?;
        // もう違う版は、部分木を押さえる前に断る（並行の変更に対する判定は、押さえた後の比較がする）。
        trash::reject_stale_base_version(&mut tx, ctx, node_id, base_version).await?;
        // PIT-16: 移動時は「移動サブツリー ∪ 移動先の祖先列」を id 昇順ロック（祖先ロック下の単一 txn）。
        // rename だけなら対象 1 行で足りる。集合は押さえた後に読み直して確かめる（押さえる前に移動先の祖先が
        // 変わると、昇順を外れて新しい祖先を取りに行く・#1205）。
        let spec = match new_parent {
            Some(target) => LockSpec {
                ancestors_of: target,
                subtree_of: Some(node_id),
                extra: None,
            },
            None => LockSpec {
                extra: Some(node_id),
                ..LockSpec::default()
            },
        };
        lock_nodes(&mut tx, ctx, spec, LockMode::Update).await?;

        // Lb76B: ロック取得後に**最新状態を再読込**する。並行 move とオーバーラップした際、
        // ロック前に読んだ stale な親/名前を使うと、FGA の parent タプルが DB とずれる
        // （旧フォルダの継承アクセスが残る）ため、ロック下の最新行から計算する。
        let fresh_sql = format!(
            "SELECT {NODE_COLS} FROM node \
             WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL"
        );
        let fresh: NodeRow = sqlx::query_as(&fresh_sql)
            .bind(node_id)
            .bind(ctx.org())
            .bind(ctx.tenant_id())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StorageError::NotFound)?;
        trash::ensure_base_version(base_version, fresh.version)?;
        let old_parent = fresh.parent_id;
        let final_parent = match new_parent {
            Some(target) => target,
            None => fresh.parent_id,
        };
        // ファイルの拡張子は変えさせない（#617）。開く画面（ノート / Office 等）は拡張子で決まるが、
        // 改名では中身も content_type も変わらないため、拡張子だけ変えると中身と画面が食い違い、
        // 文字化けや別形式での上書きを招く。大文字小文字の違いだけは許す。ロック下の最新名と比べる。
        if let (NodeKind::File, Some(name)) = (expect, new_name) {
            ensure_same_extension(&fresh.name, name)?;
        }
        let final_name = new_name.unwrap_or(fresh.name.as_str());
        let parent_changed = new_parent.is_some() && final_parent != old_parent;

        // 移動先の生存を**ロック下で再確認**する（pre-txn の ensure_folder 後に移動先が
        // soft-delete される race を防ぐ。削除済みフォルダ配下へ生存ノードを移さない）。
        if parent_changed {
            if let Some(p) = final_parent {
                let target_live: Option<String> = sqlx::query_scalar(
                    "SELECT kind FROM node \
                     WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL",
                )
                .bind(p)
                .bind(ctx.org())
                .bind(ctx.tenant_id())
                .fetch_optional(&mut *tx)
                .await?;
                match target_live.as_deref() {
                    Some("folder") => {}
                    Some(_) => {
                        return Err(StorageError::Invalid(
                            "移動先がフォルダではありません".into(),
                        ))
                    }
                    None => return Err(StorageError::NotFound),
                }
            }
        }

        // 循環拒否: 移動先が自身の配下（closure で ancestor=self に含まれる）なら拒否する。
        // ロック下で判定し、並行移動でサブツリーが入れ替わっても閉路を作らせない。
        if parent_changed {
            if let Some(p) = final_parent {
                let is_descendant: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM node_closure \
                     WHERE tenant_id = $1 AND ancestor = $2 AND descendant = $3)",
                )
                .bind(ctx.tenant_id())
                .bind(node_id)
                .bind(p)
                .fetch_one(&mut *tx)
                .await?;
                if is_descendant {
                    return Err(StorageError::Invalid(
                        "フォルダを自身の配下へは移動できません".into(),
                    ));
                }
            }
        }

        // version をインクリメント（メタ変更を後段の write-event/索引が検知できるように）。
        let sql = format!(
            "UPDATE node SET name = $1, parent_id = $2, version = version + 1, \
             updated_by = $6, updated_at = now() \
             WHERE id = $3 AND org = $4 AND tenant_id = $5 AND deleted_at IS NULL RETURNING {NODE_COLS}"
        );
        let row: NodeRow = sqlx::query_as(&sql)
            .bind(final_name)
            .bind(final_parent)
            .bind(node_id)
            .bind(ctx.org())
            .bind(ctx.tenant_id())
            .bind(&ctx.principal().id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StorageError::NotFound)?;

        // closure 書換（親が変わった時のみ・サブツリー全体）:
        //   1. 移動サブツリーの各ノードから、移動ノードの旧祖先へのリンクを切る（サブツリー内部は保つ）。
        //   2. 新親（とその祖先）から移動サブツリー各ノードへ depth を足して張り直す（cross join）。
        // 葉（ファイル）はサブツリー＝自身のみなので既存挙動と一致する。
        if parent_changed {
            sqlx::query(
                "DELETE FROM node_closure \
                 WHERE tenant_id = $2 \
                   AND descendant IN (SELECT descendant FROM node_closure WHERE tenant_id = $2 AND ancestor = $1) \
                   AND ancestor IN (SELECT ancestor FROM node_closure WHERE tenant_id = $2 AND descendant = $1 AND ancestor <> $1)",
            )
            .bind(node_id)
            .bind(ctx.tenant_id())
            .execute(&mut *tx)
            .await?;
            if let Some(p) = final_parent {
                sqlx::query(
                    "INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) \
                     SELECT sup.tenant_id, sup.org, sup.ancestor, sub.descendant, sup.depth + sub.depth + 1 \
                     FROM node_closure sup CROSS JOIN node_closure sub \
                     WHERE sup.tenant_id = $3 AND sub.tenant_id = $3 \
                       AND sup.descendant = $1 AND sub.ancestor = $2",
                )
                .bind(p)
                .bind(node_id)
                .bind(ctx.tenant_id())
                .execute(&mut *tx)
                .await?;
            }
            // system 属性（#392）を新しい親から**サブツリー全体へ引き直す**。
            //
            // 作成時の継承だけだと、移動でシステム領域へ入った/出たノードの可視性が食い違う
            // （隠し領域の中に見えるファイルができる／出したのに検索に出てこない・
            // レビュー指摘 Codex P2）。closure を張り直した直後に、移動ノード自身と子孫へ
            // 新親の値を書く（新親なし＝ルート直下は false＝可視）。
            sqlx::query(
                "UPDATE node SET system = coalesce(                      (SELECT p.system FROM node p WHERE p.id = $2), false)                  WHERE tenant_id = $3                    AND id IN (SELECT descendant FROM node_closure                               WHERE tenant_id = $3 AND ancestor = $1)",
            )
            .bind(node_id)
            .bind(final_parent)
            .bind(ctx.tenant_id())
            .execute(&mut *tx)
            .await?;
        }
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action,
                object_type: expect.as_str(),
                object_id: &id_str,
                decision: Decision::Allow,
                trace_id,
                metadata: json!({
                    "renamed": new_name.is_some(),
                    "moved": parent_changed,
                    "old_parent": old_parent.map(|p| p.to_string()),
                    "new_parent": final_parent.map(|p| p.to_string()),
                }),
            },
            Chain::Yes,
        )
        .await?;
        // 書込イベント（Task 1.8）。move は authz_tags 再評価、rename はメタ更新を後段に伝える。
        event::emit_on(
            &mut tx,
            ctx,
            WriteEvent {
                node_id,
                version: row.version,
                op: if parent_changed {
                    WriteOp::Move
                } else {
                    WriteOp::Rename
                },
                payload: json!({
                    "kind": expect.as_str(),
                    "renamed": new_name.is_some(),
                    "moved": parent_changed,
                    "old_parent": old_parent.map(|p| p.to_string()),
                    "new_parent": final_parent.map(|p| p.to_string()),
                }),
            },
            trace_id,
        )
        .await?;
        // FGA parent タプルは過剰権限を生まない順序で更新する（DB と FGA は 2PC できないため、
        // どの失敗点でも fail-safe へ倒し、かつ**冪等な再試行で収束**できるようにする）:
        //   1. 旧親の剥奪は **コミット前**（剥奪失敗ならロールバック＝旧親経由の継続アクセスを残さない）。
        //   2. 新親の付与は **コミット後**かつ **final_parent がある限り常に**実行する。
        //      `write_tuple` は冪等（既存は成功扱い）なので、付与失敗時に同じ move を再試行すれば
        //      `parent_changed=false` でも新親タプルを張り直して修復できる（Lb76A）。
        //      コミット前付与は移動未確定時の先行アクセスを生むため避ける（Lb76C/LbiSj）。
        //      付与の失敗は、まずここで何度かやり直す（[`ParentSwap::regrant`]）。旧親から継承した editor だけで
        //      動かした人は、付与が無いと対象の editor を失い、送り直しても認可で止まるため。
        // 移動するのは**自ノードの parent タプルのみ**（子は OpenFGA の `from parent` 継承で追従）。
        // 完全失敗時の残留（新親未付与＝過小権限）は再試行 or 書込イベント/outbox（Task 1.8）で収束。
        // この区間（旧親を外す → commit → 新親を付ける）は別のタスクで最後まで走る。呼ぶ側が旧親を外した後に
        // 捨てられても、commit と新親の付与（commit に失敗したら旧親の付け直し）まで進める（BUG-134）。
        let folder_subject = |p: Uuid| Subject::object(&ctx.ns().folder(&p.to_string()));
        let parents = ParentSwap {
            old: old_parent.filter(|_| parent_changed).map(folder_subject),
            new: final_parent.map(folder_subject),
            object: self_obj,
            new_parent: final_parent,
            node_id,
            ctx: ctx.clone(),
            pool: self.db.clone(),
        };
        run_to_end(parents.commit(self.authz.clone(), tx)).await?;
        row_to_node(row)
    }

    /// ファイルのリネーム・移動（条件なしの
    /// [`update_file_with_base`](Self::update_file_with_base)）。
    pub async fn update_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_file_with_base(ctx, file_id, new_name, new_parent, None, trace_id)
            .await
    }

    /// ファイルのリネーム・移動（[`update_node`](Self::update_node) の種別固定ラッパ）。
    ///
    /// `base_version` が今の版と違えば [`StorageError::VersionConflict`]。
    #[tracing::instrument(
        name = "storage.update_node",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", node_id = %file_id),
    )]
    pub async fn update_file_with_base(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        base_version: Option<i64>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.update_node(
                    ctx,
                    file_id,
                    NodeKind::File,
                    new_name,
                    new_parent,
                    base_version,
                    trace_id,
                )
                .await
            }
            .await,
        )
    }

    /// フォルダのリネーム・移動（条件なしの
    /// [`update_folder_with_base`](Self::update_folder_with_base)）。
    pub async fn update_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_folder_with_base(ctx, folder_id, new_name, new_parent, None, trace_id)
            .await
    }

    /// フォルダのリネーム・移動（[`update_node`](Self::update_node) の種別固定ラッパ）。
    ///
    /// `base_version` が今の版と違えば [`StorageError::VersionConflict`]。
    #[tracing::instrument(
        name = "storage.update_node",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "folder", node_id = %folder_id),
    )]
    pub async fn update_folder_with_base(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        base_version: Option<i64>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.update_node(
                    ctx,
                    folder_id,
                    NodeKind::Folder,
                    new_name,
                    new_parent,
                    base_version,
                    trace_id,
                )
                .await
            }
            .await,
        )
    }

    /// リネーム（[`update_file`](Self::update_file) の薄いラッパ）。
    pub async fn rename_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        new_name: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_file(ctx, file_id, Some(new_name), None, trace_id)
            .await
    }

    /// 移動（[`update_file`](Self::update_file) の薄いラッパ）。
    pub async fn move_file(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        new_parent: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_file(ctx, file_id, None, Some(new_parent), trace_id)
            .await
    }

    /// フォルダのリネーム（[`update_folder`](Self::update_folder) の薄いラッパ）。
    pub async fn rename_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        new_name: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_folder(ctx, folder_id, Some(new_name), None, trace_id)
            .await
    }

    /// フォルダの移動（[`update_folder`](Self::update_folder) の薄いラッパ）。
    pub async fn move_folder(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        new_parent: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        self.update_folder(ctx, folder_id, None, Some(new_parent), trace_id)
            .await
    }
}

/// move の FGA の parent タプルの付け替え（別のタスクへ渡すので借りずに持つ）。
struct ParentSwap {
    /// 外す旧親（親が変わるときだけ）。
    old: Option<Subject>,
    /// 付ける今の親（フォルダの中にあるときは、親が変わらなくても冪等に付け直す）。
    new: Option<Subject>,
    object: FgaObject,
    /// 付与をやり直すときに、行の今の親と比べる。
    new_parent: Option<Uuid>,
    node_id: Uuid,
    ctx: AuthContext,
    pool: PgPool,
}

/// 確定した後の新親の付与に失敗したときの、やり直しの間隔（使い切ったら失敗を返す）。
const REGRANT_WAITS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_secs(1),
];

impl ParentSwap {
    /// 旧親を外す → commit → 新親を付ける（順と補償の理由は `update_node` の説明）。
    async fn commit(
        self,
        authz: Arc<dyn AuthzClient>,
        tx: sqlx::Transaction<'static, sqlx::Postgres>,
    ) -> Result<(), StorageError> {
        if let Some(old) = &self.old {
            // 失敗 → tx は drop でロールバック（移動なし＝整合）。
            authz
                .delete_tuple(old, Relation::Parent, &self.object)
                .await?;
        }
        if let Err(e) = tx.commit().await {
            // 移動が確定しなかったので、剥奪済みの旧親タプルを復元（冪等・best-effort）。
            if let Some(old) = &self.old {
                let _ = authz.write_tuple(old, Relation::Parent, &self.object).await;
            }
            return Err(StorageError::from(e));
        }
        // 現在の親（folder）への parent タプルを冪等に保証する（再試行で修復可能）。
        if let Some(new) = &self.new {
            if let Err(first) = authz.write_tuple(new, Relation::Parent, &self.object).await {
                return self.regrant(authz.as_ref(), new, first.into()).await;
            }
        }
        Ok(())
    }

    /// 確定した移動の新親の付与を、間を空けてやり直す。使い切ったら最後の失敗を返す。
    ///
    /// 待っている間に別の移動が確定していることがあるので、行を押さえて今の親を確かめてから付ける（移動は行を
    /// `FOR UPDATE` で押さえて旧親を外すので、押さえている間に外されることも無い）。親が変わっていれば、もう
    /// 旧親なので付けない（付けると余分な権限が残る）。
    async fn regrant(
        &self,
        authz: &dyn AuthzClient,
        new: &Subject,
        first: StorageError,
    ) -> Result<(), StorageError> {
        let mut last = first;
        for wait in REGRANT_WAITS {
            tokio::time::sleep(wait).await;
            match self.regrant_once(authz, new).await {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            }
        }
        tracing::error!(
            node_id = %self.node_id,
            error.kind = crate::span_err::storage_kind(&last),
            "確定した移動の新しい親のタプルを付けられませんでした（継承した権限が足りないまま残る）"
        );
        Err(last)
    }

    async fn regrant_once(
        &self,
        authz: &dyn AuthzClient,
        new: &Subject,
    ) -> Result<(), StorageError> {
        let tenant = TenantId::parse(self.ctx.tenant_id())
            .map_err(|e| StorageError::Invalid(e.to_string()))?;
        let mut tx = crate::db_tenant::begin_tenant_tx(&self.pool, &tenant).await?;
        let parent: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT parent_id FROM node WHERE id = $1 AND org = $2 AND tenant_id = $3 FOR SHARE",
        )
        .bind(self.node_id)
        .bind(self.ctx.org())
        .bind(self.ctx.tenant_id())
        .fetch_optional(&mut *tx)
        .await?;
        if parent == Some(self.new_parent) {
            authz
                .write_tuple(new, Relation::Parent, &self.object)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
