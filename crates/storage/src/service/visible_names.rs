//! StorageService: ID の束から、本人が見られるノードの名前だけをまとめて引く。
//!
//! スキルが参考にするフォルダー・ファイルの案内のように、**ほかの人が書いた ID の列**を名前へ直すときに使う。
//! 1 件ずつ [`StorageService::get_metadata`] を呼ぶと、件数ぶんの往復（DB・OpenFGA・監査）になる。

use std::collections::HashMap;

use authz::{AuthContext, Relation};
use serde_json::json;
use uuid::Uuid;

use super::{post_filter::batch_decisions, NodeKind, StorageService};
use crate::audit::{AuditAction, AuditEntry, Decision};
use crate::error::StorageError;

impl StorageService {
    /// `targets` のうち、生きていて本人が viewer を持つノードの名前を `(種別, ID)` で返す。
    ///
    /// 見られない・消えた・種別が違うものは、区別せずに**入れない**（存在を知らせない）。DB は org・tenant で絞り、
    /// OpenFGA は BatchCheck でまとめて問う（強整合・1 問でも失敗したら全体がエラー）。期限の切れた共有リンクは、
    /// [`Self::get_metadata`] と同じく判定の前に失効させる。監査は 1 回で 1 行（ID と名前は載せず、件数だけ）。
    #[tracing::instrument(
        name = "storage.visible_names",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), count = targets.len()),
    )]
    pub async fn visible_names(
        &self,
        ctx: &AuthContext,
        targets: &[(NodeKind, Uuid)],
        trace_id: Option<&str>,
    ) -> Result<HashMap<(NodeKind, Uuid), String>, StorageError> {
        if targets.is_empty() {
            return Ok(HashMap::new());
        }
        crate::span_err::storage(self.visible_names_inner(ctx, targets, trace_id).await)
    }

    async fn visible_names_inner(
        &self,
        ctx: &AuthContext,
        targets: &[(NodeKind, Uuid)],
        trace_id: Option<&str>,
    ) -> Result<HashMap<(NodeKind, Uuid), String>, StorageError> {
        let ids: Vec<Uuid> = targets.iter().map(|(_, id)| *id).collect();
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, kind, name FROM node \
             WHERE org = $1 AND tenant_id = $2 AND id = ANY($3) AND deleted_at IS NULL",
        )
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(&ids)
        .fetch_all(&self.db)
        .await?;
        let alive: Vec<((NodeKind, Uuid), String)> = rows
            .into_iter()
            .filter_map(|(id, kind, name)| Some(((NodeKind::parse(&kind)?, id), name)))
            .filter(|(key, _)| targets.contains(key))
            .collect();
        let keys: Vec<(NodeKind, Uuid)> = alive.iter().map(|(key, _)| *key).collect();
        self.enforce_share_link_expiry_many(ctx, &keys).await?;
        let allowed = batch_decisions(self.authz.as_ref(), ctx, Relation::Viewer, &keys).await?;
        let visible: HashMap<(NodeKind, Uuid), String> = alive
            .into_iter()
            .zip(allowed)
            .filter_map(|(entry, ok)| ok.then_some(entry))
            .collect();
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::FileMetadataRead,
                    object_type: "node",
                    object_id: "names",
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "requested": targets.len(), "returned": visible.len() }),
                },
            )
            .await?;
        Ok(visible)
    }

    /// 期限の切れた有効な共有リンクを持つノードだけを、まとめて引いてから失効させる（ふつうは 0 件）。
    async fn enforce_share_link_expiry_many(
        &self,
        ctx: &AuthContext,
        nodes: &[(NodeKind, Uuid)],
    ) -> Result<(), StorageError> {
        let ids: Vec<Uuid> = nodes.iter().map(|(_, id)| *id).collect();
        let expired: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT node_id FROM node_share_link \
             WHERE node_id = ANY($1) AND tenant_id = $2 AND org = $3 \
               AND revoked_at IS NULL AND expires_at IS NOT NULL AND expires_at <= now()",
        )
        .bind(&ids)
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .fetch_all(&self.db)
        .await?;
        for (kind, id) in nodes.iter().filter(|(_, id)| expired.contains(id)) {
            self.enforce_share_link_expiry(ctx, *id, *kind).await?;
        }
        Ok(())
    }
}
