//! StorageService: 組織のテンプレートの写し（ストアのテンプレート・#1482）。
//!
//! ストアに「テンプレートにする」で出したファイルは、元のファイルをそのまま見せずに、その時点の写しを
//! **システム領域**（ドライブ一覧・検索に出ない・#392）に置き、写しにだけ `organization#member` の viewer を張る。
//! テンプレートから作る人は、その viewer で写しを読み、自分の権限で自分のドライブに書く（読み書きとも
//! StorageService を通る・OpenFGA のモデルは変えない。`file` の viewer は `organization#member` を受け付ける）。
//!
//! - 写しを置けるのは元のファイルの **owner** だけ（共有の管理と同じ関門・editor が組織全体へ広げる
//!   confused-deputy を防ぐ）。
//! - 外すのは viewer を剥がすだけ（権限を狭める向き）。だれが外してよいか（公開した人・組織の管理者）は
//!   ストアのテンプレートの台帳が決める。システム領域の写し以外には使えない。
//! - 付け外しは共有と同じく、監査に失敗したら実際に変えたときだけ戻す（[`run_to_end`]）。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::destination::SaveDestination;
use crate::tuple_commit::run_to_end;

impl StorageService {
    /// 元のファイル `source_id` の今の内容の写しを、組織のメンバー全員が読める場所に置く。
    /// `(写しのノード, 元のノード)` を返す。
    ///
    /// 呼ぶ人が `source_id` の owner でなければ `Forbidden`。`accept` が元のノードを受け付けなければ
    /// `Invalid`（写しを作る前に断る）。写しは呼ぶ人が持ち主のシステム領域のフォルダに 1 件ずつ置く
    /// （名前の衝突を起こさない）。
    #[tracing::instrument(
        name = "storage.publish_org_snapshot",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %source_id),
    )]
    pub(super) async fn publish_org_snapshot(
        &self,
        ctx: &AuthContext,
        source_id: Uuid,
        accept: impl FnOnce(&Node) -> Result<(), StorageError>,
        trace_id: Option<&str>,
    ) -> Result<(Node, Node), StorageError> {
        crate::span_err::storage(
            async {
                self.authorize_share_admin(
                    ctx,
                    source_id,
                    AuditAction::StoreTemplatePublish,
                    trace_id,
                )
                .await?;
                let source = self.load_node(ctx, source_id, false).await?;
                if source.kind != NodeKind::File {
                    return Err(StorageError::NotFound);
                }
                accept(&source)?;
                let (source, bytes) = self.read_file_internal(ctx, source_id, trace_id).await?;
                let folder = self
                    .create_system_folder(
                        ctx,
                        None,
                        &format!("store-template-{}", Uuid::new_v4().simple()),
                        trace_id,
                    )
                    .await?;
                let content_type = source
                    .content_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into());
                let node = self
                    .write_file_internal(
                        ctx,
                        SaveDestination::Folder(folder.id),
                        &source.name,
                        &bytes,
                        &content_type,
                        trace_id,
                    )
                    .await?;
                self.change_org_viewer(ctx, node.id, true, source_id, trace_id)
                    .await?;
                Ok((node, source))
            }
            .await,
        )
    }

    /// 写し `snapshot_id` から組織のメンバーの viewer を外す（取り下げ・冪等）。
    ///
    /// システム領域のファイルでなければ `NotFound`（利用者のファイルの共有をこの口で触らない）。
    #[tracing::instrument(
        name = "storage.withdraw_org_snapshot",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %snapshot_id),
    )]
    pub(super) async fn withdraw_org_snapshot(
        &self,
        ctx: &AuthContext,
        snapshot_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            async {
                let system: Option<bool> = sqlx::query_scalar(
                    "SELECT system FROM node \
                     WHERE id = $1 AND org = $2 AND tenant_id = $3 AND kind = 'file'",
                )
                .bind(snapshot_id)
                .bind(ctx.org())
                .bind(ctx.tenant_id())
                .fetch_optional(&self.db)
                .await?;
                if system != Some(true) {
                    return Err(StorageError::NotFound);
                }
                self.change_org_viewer(ctx, snapshot_id, false, snapshot_id, trace_id)
                    .await
            }
            .await,
        )
    }

    /// 写しの `organization#member` の viewer を付ける（`grant`）か外す。監査はハッシュチェーンに連結する。
    async fn change_org_viewer(
        &self,
        ctx: &AuthContext,
        snapshot_id: Uuid,
        grant: bool,
        source_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let authz = self.authz.clone();
        let recorder = self.audit.clone();
        let ctx = ctx.clone();
        let trace_id = trace_id.map(str::to_owned);
        run_to_end(async move {
            let ns = ctx.ns();
            let subject = ns.organization_member(ctx.org());
            let obj = ns.file(&snapshot_id.to_string());
            let changed = if grant {
                authz.write_tuple(&subject, Relation::Viewer, &obj).await?
            } else {
                authz.delete_tuple(&subject, Relation::Viewer, &obj).await?
            };
            let audit_result = recorder
                .record_chained(
                    &ctx,
                    AuditEntry {
                        action: if grant {
                            AuditAction::NodeShare
                        } else {
                            AuditAction::NodeUnshare
                        },
                        object_type: "file",
                        object_id: &snapshot_id.to_string(),
                        decision: Decision::Allow,
                        trace_id: trace_id.as_deref(),
                        metadata: json!({
                            "target": { "type": "organization" },
                            "role": "viewer",
                            "reason": "store_template",
                            "source_id": source_id,
                        }),
                    },
                )
                .await;
            if let Err(e) = audit_result {
                if changed {
                    let _ = if grant {
                        authz.delete_tuple(&subject, Relation::Viewer, &obj).await
                    } else {
                        authz.write_tuple(&subject, Relation::Viewer, &obj).await
                    };
                }
                return Err(e);
            }
            Ok(())
        })
        .await
    }
}
