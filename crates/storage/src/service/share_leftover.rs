//! 会話の共有の付け外しが途中で失敗したときに残る、作業フォルダの写しと権限を探す（会話の削除が片付ける）。
//!
//! 会話の解除と削除は、会話のタプルから相手を見つける。会話から先に消えた相手はそこに出ないので、写しの行と監査を
//! 手がかりにする。

use authz::Relation;
use serde_json::json;
use uuid::Uuid;

use super::share_change::ShareSession;
use crate::audit::AuditAction;
use crate::error::StorageError;
use crate::model::ShareTarget;

impl ShareSession {
    /// 作業フォルダの写しに editor の行があるのに、OpenFGA にはもう権限の無い相手。
    ///
    /// 解除の結果が分からないまま確定にも失敗すると、権限は消えたのに行と監査だけが古いまま残る。そのとき会話の
    /// タプルも消えていれば、会話からは相手を見つけられない。行を手がかりに、会話の削除が片付ける。
    pub async fn stale_editors(
        &mut self,
        folder_id: Uuid,
    ) -> Result<Vec<ShareTarget>, StorageError> {
        let Some(org) = self.node_org(folder_id).await? else {
            return Ok(Vec::new());
        };
        let editor = Relation::Editor.as_str();
        let tenant = self.ctx.tenant_id().to_owned();
        let mut tx = self.tenant_tx().await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT subject FROM node_direct_share \
             WHERE tenant_id = $1 AND org = $2 AND node_id = $3 AND relation = $4",
        )
        .bind(tenant)
        .bind(org)
        .bind(folder_id)
        .bind(editor)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ns = self.ctx.ns();
        let tuples = self
            .authz
            .read_tuples(&ns.folder(&folder_id.to_string()), None)
            .await?;
        let held: Vec<ShareTarget> = tuples
            .iter()
            .filter(|t| t.relation == editor)
            .filter_map(|t| ShareTarget::parse_subject(&ns, &t.user))
            .collect();
        Ok(rows
            .iter()
            .filter_map(|subject| ShareTarget::parse_local(subject))
            .filter(|target| !held.contains(target))
            .collect())
    }

    /// 作業フォルダの editor のうち、この会話の共有から付いたのに、会話の編集者（`members`）ではなくなった相手。
    ///
    /// 解除が遅れて効いた・途中でサーバーが落ちた、などで残ったもの。最後の付け外しの監査が、この会話から導いたもの
    /// （解除も含む。解除の後で、前の付与が遅れて効くことがある）の相手だけを返す。ドライブで別に共有した相手は返さない。会話の削除が片付ける。
    pub async fn orphan_editors(
        &mut self,
        folder_id: Uuid,
        thread_id: Uuid,
        members: &[ShareTarget],
    ) -> Result<Vec<ShareTarget>, StorageError> {
        let Some(org) = self.node_org(folder_id).await? else {
            return Ok(Vec::new());
        };
        let ns = self.ctx.ns();
        let folder = ns.folder(&folder_id.to_string());
        let tuples = self.authz.read_tuples(&folder, None).await?;
        let others: Vec<ShareTarget> = tuples
            .iter()
            .filter(|t| t.object == folder.as_str() && t.relation == Relation::Editor.as_str())
            .filter_map(|t| ShareTarget::parse_subject(&ns, &t.user))
            .filter(|target| !members.contains(target))
            .collect();
        if others.is_empty() {
            return Ok(others);
        }
        let tenant = self.ctx.tenant_id().to_owned();
        let mut tx = self.tenant_tx().await?;
        let derived: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT target FROM ( \
                 SELECT DISTINCT ON (metadata -> 'target') \
                        metadata -> 'target' AS target, metadata ->> 'thread' AS thread \
                   FROM audit_log \
                  WHERE tenant_id = $1 AND org = $2 AND object_type = 'folder' AND object_id = $3 \
                    AND chained AND action IN ($4, $5) AND metadata ->> 'role' = $6 \
                    AND metadata -> 'target' = ANY($7) \
                  ORDER BY metadata -> 'target', id DESC) last \
              WHERE thread = $8",
        )
        .bind(tenant)
        .bind(org)
        .bind(folder_id.to_string())
        .bind(AuditAction::NodeShare.as_str())
        .bind(AuditAction::NodeUnshare.as_str())
        .bind(Relation::Editor.as_str())
        .bind(others.iter().map(|t| json!(t)).collect::<Vec<_>>())
        .bind(thread_id.to_string())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(others
            .into_iter()
            .filter(|t| derived.contains(&json!(t)))
            .collect())
    }
}
