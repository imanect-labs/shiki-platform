//! StorageService: メタ更新・移動/リネーム（closure 張り替え）。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
use super::lock_set::{lock_nodes, LockMode, LockSpec};
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::tuple_commit::run_to_end;
use tokio::sync::OwnedSemaphorePermit;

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
    #[allow(clippy::option_option, clippy::too_many_arguments)] // `try_update_node` と同じ引数。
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
        placement::until_settled(|consistency| {
            self.try_update_node(
                ctx,
                node_id,
                expect,
                new_name,
                new_parent,
                base_version,
                consistency,
                trace_id,
            )
        })
        .await
    }

    /// [`update_node`](Self::update_node) の 1 回分。認可した後に対象か移動先の配置が変わっていれば、何も変えずに
    /// `None` を返す（呼ぶ側が認可からやり直す）。
    // `new_parent` は「移動しない / ルートへ / 指定親へ」の三状態を表す意図的な
    // Option<Option<_>>。単一 txn で closure 張り替え＋各種ゲートを行うため長くなるが、
    // 分割すると txn 境界と循環検出の不変条件が読みづらくなるため一体に保つ。
    #[allow(
        clippy::too_many_lines,
        clippy::option_option,
        clippy::too_many_arguments
    )]
    async fn try_update_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        expect: NodeKind,
        new_name: Option<&str>,
        new_parent: Option<Option<Uuid>>,
        base_version: Option<i64>,
        consistency: Consistency,
        trace_id: Option<&str>,
    ) -> Result<Option<Node>, StorageError> {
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
        // 認可の前に、対象と移動先の配置を読む（行を押さえた後に突き合わせる）。
        let mut placed = vec![node_id];
        placed.extend(new_parent.flatten());
        let placement =
            placement::Placement::read(&mut *self.db.acquire().await?, ctx, placed).await?;
        // 対象ノードの editor 権限。
        self.require_with(
            ctx,
            Relation::Editor,
            &self_obj,
            action,
            expect.as_str(),
            &id_str,
            consistency,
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
                    self.require_with(
                        ctx,
                        Relation::Editor,
                        &ctx.ns().folder(&p.to_string()),
                        action,
                        "folder",
                        &p.to_string(),
                        consistency,
                        trace_id,
                    )
                    .await?;
                    self.ensure_folder(ctx, p).await?;
                }
                None => {
                    self.require_with(
                        ctx,
                        Relation::Member,
                        &ctx.ns().organization(ctx.org()),
                        action,
                        "organization",
                        ctx.org(),
                        consistency,
                        trace_id,
                    )
                    .await?;
                }
            }
        }

        // 移動は commit の前に旧親のタプルを外す（DB の接続と行のロックを持って OpenFGA を待つ）ので、接続を取る前に
        // 並行数の枠を取り、付与が終わるまで持つ。改名は commit の後の付け直しの前に取る。
        let slot = match new_parent {
            Some(_) => swap_slot(&self.parent_swaps).await,
            None => None,
        };
        let mut tx = self.db.begin().await?;
        // もう違う版は、部分木を押さえる前に断る（並行の変更に対する判定は、押さえた後の比較がする）。
        let early = trash::reject_stale_base_version(&mut tx, ctx, node_id, base_version).await;
        if early.is_err() {
            return placement
                .settle(&mut tx, ctx, early.map(|()| None))
                .await
                .map(Option::flatten);
        }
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
        let locked = lock_nodes(&mut tx, ctx, spec, LockMode::Update).await;
        // 認可してから押さえるまでの間に、対象・移動先かその祖先が動いていれば、認可からやり直す。
        if placement.settle(&mut tx, ctx, locked).await?.is_none() {
            return Ok(None);
        }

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
        // 親のタプルは確定の後に付く。差分を読む側が、付いたのを確かめてから先へ進めるよう、移動と一緒に残す。親が
        // 変わらないのは、同じ移動のやり直しでタプルを直すとき（中の行は変わらないので、出し直させる）。
        if parent_changed {
            folder_change_record::touch_barrier(&mut tx, ctx, node_id).await?;
        } else if new_parent.is_some() {
            folder_change_record::touch_access(
                &mut tx,
                ctx.tenant_id(),
                ctx.org(),
                node_id,
                folder_change_record::MOVED_SUBJECT,
            )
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
        //      付けるのは、行を押さえて読んだ DB の今の親（[`ParentSwap::write_current_parent`]）。commit から付与
        //      までの間に別の移動が確定しても、もう親でないフォルダのタプルを残さない。失敗は何度かやり直す。旧親から継承した editor だけで
        //      動かした人は、付与が無いと対象の editor を失い、送り直しても認可で止まるため。
        // 移動するのは**自ノードの parent タプルのみ**（子は OpenFGA の `from parent` 継承で追従）。
        // やり直しを使い切る・途中でプロセスが落ちると、新親の未付与（足りない側）が残り、自動では直らない。対象と
        // 今の親フォルダの両方に editor を持つ人が、今の親への move か改名を送ると、ここに届いて付け直される。
        // この区間（旧親を外す → commit → 新親を付ける）は別のタスクで最後まで走る。呼ぶ側が旧親を外した後に
        // 捨てられても、commit と新親の付与（commit に失敗したら旧親の付け直し）まで進める（BUG-134）。
        let folder_subject = |p: Uuid| Subject::object(&ctx.ns().folder(&p.to_string()));
        let parents = ParentSwap {
            old: old_parent.filter(|_| parent_changed).map(folder_subject),
            object: self_obj,
            node_id,
            ctx: ctx.clone(),
            pool: self.db.clone(),
            slot,
            slots: Arc::clone(&self.parent_swaps),
            noted: parent_changed,
            granted: false,
        };
        run_to_end(parents.commit(self.authz.clone(), tx)).await?;
        row_to_node(row).map(Some)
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
    object: FgaObject,
    node_id: Uuid,
    ctx: AuthContext,
    pool: PgPool,
    /// 移動が始めから持っている並行数の枠（1 回目の付与まで使う）。
    slot: Option<OwnedSemaphorePermit>,
    /// 並行数の枠（改名の後の付け直しと、付与のやり直しで、DB の接続を取る前に取る）。
    slots: Arc<Semaphore>,
    /// 差分を読む側への印を、移動と同じ Tx で残してある（付け直しで残さなくてよい）。
    noted: bool,
    /// 親のタプルを新しく付けた（付いたか分からない失敗を含む）。
    granted: bool,
}

/// 並行数の枠を取る。枠は閉じないので待つだけ（閉じていたら `None` で、絞らずに進む）。
async fn swap_slot(slots: &Arc<Semaphore>) -> Option<OwnedSemaphorePermit> {
    Arc::clone(slots).acquire_owned().await.ok()
}

/// 今の親のタプルの付与を試す前の待ち（1 回目は待たない。使い切ったら失敗を返す）。
const ENSURE_WAITS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_secs(1),
];

impl ParentSwap {
    /// 旧親を外す → commit → 今の親を付ける（順と補償の理由は `update_node` の説明）。
    async fn commit(
        mut self,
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
            // 移動が確定しなかったので、剥奪済みのタプルを付け直す（冪等・best-effort。失敗は中で記録する）。応答だけ
            // 失われて確定していることもあるので、旧親を決め打ちせず DB の今の親に合わせる。DB を読めないままなら
            // 付けない（余分な権限を残すより、足りない側で終える）。
            if self.old.is_some() {
                // 移動と一緒に残した印は、確定しなかったので無い。
                self.noted = false;
                let _ = self.ensure_current_parent(authz.as_ref()).await;
            }
            return Err(StorageError::from(e));
        }
        // 親が変わらない改名や、ルートの直下のものでも合わせる（前の移動が残した余分なタプルを、ここで外せる）。
        self.ensure_current_parent(authz.as_ref()).await
    }

    /// parent のタプルを DB の今の親に合わせる。失敗したら間を空けてやり直し、使い切ったら最後の失敗を返す。
    async fn ensure_current_parent(&mut self, authz: &dyn AuthzClient) -> Result<(), StorageError> {
        let mut result = Ok(());
        for wait in ENSURE_WAITS {
            tokio::time::sleep(wait).await;
            // 1 回目は移動が始めから持っている枠を使う。待っている間は枠を持たない。
            let slot = match self.slot.take() {
                Some(held) => Some(held),
                None => swap_slot(&self.slots).await,
            };
            result = self.write_current_parent(authz).await;
            drop(slot);
            if result.is_ok() {
                return Ok(());
            }
        }
        if let Err(e) = &result {
            tracing::error!(
                node_id = %self.node_id,
                error.kind = crate::span_err::storage_kind(e),
                "移動の後の親のタプルを DB の今の親に合わせられませんでした（自動では直らない）"
            );
        }
        result
    }

    /// 行を押さえて DB の今の親を読み、押さえている間に、違う親のタプルを外してから今の親のタプルを付ける。
    ///
    /// commit で行のロックが外れた後、付けるまでの間に、別の移動が確定することがある。自分の移動先を確かめずに
    /// 付けると、もう親でないフォルダのタプルが残り、そこから継承した余分な権限になる。移動は行を `FOR UPDATE` で
    /// 押さえてから旧親を外すので、押さえている間に読んだ親は、付け終わるまで変わらない。
    ///
    /// 違う親のタプルを毎回外すのは、付けている途中で DB の接続が切れると行のロックも外れ、その間に別の移動が確定した
    /// 後で、先の付与が成立していることがあるため。前の試行だけでなく、前の移動の最後の試行が残したものも、次の移動・
    /// 改名・送り直しで外れる。
    ///
    /// DB の接続と行のロックを持ったまま OpenFGA を待つので、呼ぶ側が先に並行数の枠を取っておく。
    async fn write_current_parent(&mut self, authz: &dyn AuthzClient) -> Result<(), StorageError> {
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
        // 行が無い（完全に削除された）・ルートの直下なら、付けるタプルは無い。
        let ns = self.ctx.ns();
        let current = parent
            .flatten()
            .map(|p| Subject::object(&ns.folder(&p.to_string())));
        for t in authz
            .read_tuples(&self.object, Some(Relation::Parent))
            .await?
        {
            if current.as_ref().is_some_and(|c| c.as_str() == t.user) {
                continue;
            }
            let folder_id = t
                .user
                .strip_prefix("folder:")
                .and_then(|id| ns.strip_object_id(id));
            if let Some(id) = folder_id {
                let stale = Subject::object(&ns.folder(id));
                authz
                    .delete_tuple(&stale, Relation::Parent, &self.object)
                    .await?;
            }
        }
        if let Some(current) = &current {
            let written = authz
                .write_tuple(current, Relation::Parent, &self.object)
                .await;
            self.granted |= !matches!(written, Ok(false));
            written?;
            // 無かったタプルを付け直した（改名などでの修復・確定しなかった移動の戻し）。その間に「見えない」
            // 「編集できない」と読んだ人がいれば、その下を出し直させる。
            if self.granted && !self.noted {
                folder_change_record::touch_access(
                    &mut tx,
                    self.ctx.tenant_id(),
                    self.ctx.org(),
                    self.node_id,
                    folder_change_record::MOVED_SUBJECT,
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}
