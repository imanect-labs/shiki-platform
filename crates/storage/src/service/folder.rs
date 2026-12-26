//! StorageService: フォルダ作成。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
use super::upload::lock_parent_for_create;
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::tuple_commit::{commit_tx_with_tuples, owned_creation_tuples};

/// 作成の監査に残す中身へ、指定された持ち主を足す（指定が無ければそのまま）。
pub(super) fn creation_metadata(
    mut metadata: serde_json::Value,
    owner: Option<&str>,
) -> serde_json::Value {
    if let (Some(owner), Some(map)) = (owner, metadata.as_object_mut()) {
        map.insert("owner".into(), json!(owner));
    }
    metadata
}

impl StorageService {
    /// フォルダに対する指定 relation を本人 ctx で検証する（deny は監査つき Forbidden）。
    ///
    /// エージェントのワークスペース候補の**選択時点 fail-fast 検証**に公開する:
    /// 既存フォルダをそのままワークスペースにする場合は `Owner`（そのフォルダの既存内容が
    /// スレッド共有相手へ波及するため、所有者だけが「共有ワークスペース化」を決められる）、
    /// 親の配下に新規作成する場合は `Editor`（隔離された新フォルダを作るだけ）を要求する。
    /// **ソフト削除済みフォルダは拒否**する（FGA タプルは削除後も残るため DB 側で存在も確かめる）。
    pub async fn require_folder_access(
        &self,
        ctx: &AuthContext,
        folder_id: Uuid,
        relation: Relation,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        // 存在＆非削除を先に確かめる（picker 表示後に削除された等）。存在秘匿で NotFound。
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM node \
             WHERE id = $1 AND org = $2 AND tenant_id = $3 AND kind = 'folder' AND deleted_at IS NULL)",
        )
        .bind(folder_id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .fetch_one(&self.db)
        .await?;
        if !exists {
            return Err(StorageError::NotFound);
        }
        self.require(
            ctx,
            relation,
            &ctx.ns().folder(&folder_id.to_string()),
            AuditAction::WorkspaceSelect,
            "folder",
            &folder_id.to_string(),
            trace_id,
        )
        .await
    }

    /// このノードが**システム領域**（#392・`node.system`）かを返す。
    ///
    /// 「見せない/索引しない」属性そのものであり、権限判断には使わない（認可は system でも同一）。
    /// 呼び出し側は「自律エージェントの使い捨てワークスペースか」の判定に使う。
    /// 読み取り認可は当該ノードの `viewer`（存在秘匿のため読めなければ `NotFound`）。
    pub async fn is_system_node(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
    ) -> Result<bool, StorageError> {
        self.require_read(
            ctx,
            &ctx.ns().folder(&node_id.to_string()),
            AuditAction::NodeSystemGet,
            "folder",
            &node_id.to_string(),
            None,
        )
        .await?;
        let system: Option<bool> = sqlx::query_scalar(
            "SELECT system FROM node \
             WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL",
        )
        .bind(node_id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .fetch_optional(&self.db)
        .await?;
        system.ok_or(StorageError::NotFound)
    }

    /// フォルダを作成する（親フォルダ配下 or org ルート直下）。
    ///
    /// 認可は upload と対称: フォルダ配下は `editor@parent`、ルートは `member@org`。
    /// closure（親継承 ＋ self depth0）を張り、FGA に owner（＋folder 配下なら parent）
    /// タプルを書く。DB と FGA は 2PC できないため、tuple は **commit 前**に書き、
    /// parent 失敗・commit 失敗のどちらでも書けた tuple を revoke して不整合を残さない。
    #[tracing::instrument(
        name = "storage.create_folder",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "folder"),
    )]
    pub async fn create_folder(
        &self,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        name: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.create_folder_inner(ctx, parent_id, name, false, None, trace_id)
                    .await
            }
            .await,
        )
    }

    /// **システム領域**のフォルダを作成する（issue #392・migration 0060）。
    ///
    /// 自律エージェントのワークスペースのような「使い捨ての作業領域」用。ドライブ一覧・名前検索・
    /// ゴミ箱一覧に出さず、書込イベントを RAG へ relay しない（配下は `system` を継承する）。
    /// 認可・監査・版管理は通常フォルダと**完全に同一**（隠すことを権限の代わりにしない）。
    #[tracing::instrument(
        name = "storage.create_folder",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "folder"),
    )]
    pub async fn create_system_folder(
        &self,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        name: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.create_folder_inner(ctx, parent_id, name, true, None, trace_id)
                    .await
            }
            .await,
        )
    }

    /// 持ち主を `owner` にしてフォルダを作る（会話の作業フォルダ用）。
    ///
    /// 作る認可は `ctx` の主体で通常どおり行い、`owner` も作成先を使えることを確かめる。持ち主のタプルは作成と同じ区間で
    /// 書くので、作った人が持ち主になる瞬間は無い。
    pub async fn create_folder_owned_by(
        &self,
        ctx: &AuthContext,
        owner: &str,
        parent_id: Option<Uuid>,
        name: &str,
        system: bool,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.create_folder_inner(ctx, parent_id, name, system, Some(owner), trace_id)
                    .await
            }
            .await,
        )
    }

    /// 作成するノードの持ち主を決める。本人以外にするなら、その人が作成先を編集できる（ルートなら組織の一員である）
    /// ことを確かめる。作成先に関わりの無い人へノードを押し付けない。
    pub(crate) async fn require_new_owner(
        &self,
        ctx: &AuthContext,
        owner: Option<&str>,
        parent_id: Option<Uuid>,
    ) -> Result<authz::Subject, StorageError> {
        let Some(owner) = owner.filter(|o| *o != ctx.principal().id) else {
            return Ok(ctx.subject());
        };
        let subject = ctx.ns().user(owner);
        let (relation, object) = match parent_id {
            Some(p) => (Relation::Editor, ctx.ns().folder(&p.to_string())),
            None => (Relation::Member, ctx.ns().organization(ctx.org())),
        };
        let allowed = self
            .authz
            .check(
                &subject,
                relation,
                &object,
                authz::Consistency::HigherConsistency,
            )
            .await?;
        if allowed {
            Ok(subject)
        } else {
            Err(StorageError::Forbidden)
        }
    }

    /// `create_folder` / `create_system_folder` の実体。`force_system` は「この 1 段を
    /// システム領域の起点にする」指定で、親が既に system なら継承で自動的に true になる。
    // DB↔FGA の 2PC 不能を補償する commit 前 tuple 書き込み＋失敗時 revoke の一連を
    // 一体で追えるようにするため長め。分割せずグランドファーザ許容する。
    #[allow(clippy::too_many_lines)]
    async fn create_folder_inner(
        &self,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        name: &str,
        force_system: bool,
        owner: Option<&str>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        validate_name(name)?;
        match parent_id {
            Some(p) => {
                self.require(
                    ctx,
                    Relation::Editor,
                    &ctx.ns().folder(&p.to_string()),
                    AuditAction::FolderCreate,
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
                    AuditAction::FolderCreate,
                    "organization",
                    ctx.org(),
                    trace_id,
                )
                .await?;
            }
        }

        let owner_subject = self.require_new_owner(ctx, owner, parent_id).await?;
        let tx_result: Result<Node, StorageError> = async {
            let mut tx = self.db.begin().await?;
            // 親の生存を **txn 内で行ロックして再確認**する（pre-txn の ensure_folder 後に親が
            // soft-delete される race を防ぐ。削除済み親の下に生存子を作らない）。ファイルの作成と同じく、
            // 親と祖先を id の昇順に FOR SHARE で押さえる（ロックの順を移動・論理削除・完全削除にそろえる。
            // 親だけを FOR UPDATE で押さえ、closure の挿入で祖先に FOR KEY SHARE を取りに行くと、祖先を
            // id の昇順に押さえる移動と互いに待ち合ってデッドロックになりうる）。
            if let Some(p) = parent_id {
                lock_parent_for_create(&mut tx, ctx, p).await?;
            }
            // system は**親から継承**する（#392）。親が system なら配下も一律 system になり、
            // 「隠し領域の中に見えるフォルダ」という食い違いが構造的に起きない。
            let sql = format!(
                "INSERT INTO node (org, tenant_id, kind, name, parent_id, created_by, updated_by, system) \
                 VALUES ($1, $2, 'folder', $3, $4, $5, $5, \
                         $6 OR coalesce((SELECT n.system FROM node n WHERE n.id = $4), false)) \
                 RETURNING {NODE_COLS}"
            );
            let row: NodeRow = sqlx::query_as(&sql)
                .bind(ctx.org())
                .bind(ctx.tenant_id())
                .bind(name)
                .bind(parent_id)
                .bind(&ctx.principal().id)
                .bind(force_system)
                .fetch_one(&mut *tx)
                .await?;
            let folder_id = row.id;
            // 祖先リンク（親の closure を +1 で引き継ぐ）。
            if let Some(p) = parent_id {
                sqlx::query(
                    "INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) \
                     SELECT tenant_id, org, ancestor, $1, depth + 1 FROM node_closure \
                     WHERE tenant_id = $3 AND descendant = $2",
                )
                .bind(folder_id)
                .bind(p)
                .bind(ctx.tenant_id())
                .execute(&mut *tx)
                .await?;
            }
            // 自分自身（depth 0）。
            sqlx::query(
                "INSERT INTO node_closure (tenant_id, org, ancestor, descendant, depth) VALUES ($1, $2, $3, $3, 0)",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;

            // 監査・書込イベントは **FGA tuple を書く前**に済ませる（post-tuple の失敗で FGA
            // tuple だけが孤立するのを防ぐ。外部副作用の手前で DB 側を全て確定させる）。
            audit::record_on(
                &mut tx,
                ctx,
                AuditEntry {
                    action: AuditAction::FolderCreate,
                    object_type: "folder",
                    object_id: &folder_id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: creation_metadata(json!({ "parent_id": parent_id.map(|p| p.to_string()) }), owner),
                },
                Chain::Yes,
            )
            .await?;
            // 書込イベント（Task 1.8）。フォルダ作成は索引対象外だが、move/authz 再評価の
            // 将来配線のため経路を統一する（1 行で安価）。
            event::emit_on(
                &mut tx,
                ctx,
                WriteEvent {
                    node_id: folder_id,
                    version: row.version,
                    op: WriteOp::Create,
                    payload: json!({
                        "kind": "folder",
                        "parent_id": parent_id.map(|p| p.to_string()),
                    }),
                },
                trace_id,
            )
            .await?;
            // DB 側が確定したので owner・parent の FGA tuple を書いてから commit する。区間は別の
            // タスクで最後まで走る（補償の決まりは tuple_commit・BUG-134）。
            let folder_obj = ctx.ns().folder(&folder_id.to_string());
            commit_tx_with_tuples(
                self.authz.clone(),
                tx,
                owned_creation_tuples(ctx, &owner_subject, parent_id, &folder_obj),
            )
            .await?;
            row_to_node(row)
        }
        .await;
        tx_result
    }

    /// 親が存在する生存フォルダであることを確認する（org + tenant スコープ）。
    pub(crate) async fn ensure_folder(
        &self,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<(), StorageError> {
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM node \
             WHERE id = $1 AND org = $2 AND tenant_id = $3 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .fetch_optional(&self.db)
        .await?;
        match kind.as_deref() {
            Some("folder") => Ok(()),
            Some(_) => Err(StorageError::Invalid("親がフォルダではありません".into())),
            None => Err(StorageError::NotFound),
        }
    }
}
