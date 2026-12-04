//! 図のボタンのワークフローを名前で解決する（#604）。
//!
//! ボタンは `-> workflow 名前` と名前だけを書く。回答が確定したときに**回答した主体**の
//! viewer 権限で引き、current の版に固定する（アンビエント権限なし・存在秘匿）。押した人の
//! 権限は起動時に workflow-engine が別に確かめる（ここでは昇格しない）。

use std::sync::Arc;

use artifact::{ArtifactError, ArtifactKind, ArtifactStore};
use authz::AuthContext;

use crate::action::WorkflowPin;

/// ワークフロー名の解決（会話の図のボタンの束縛に使う）。
#[derive(Clone)]
pub struct WorkflowResolver {
    artifacts: Arc<ArtifactStore>,
}

impl WorkflowResolver {
    pub fn new(artifacts: Arc<ArtifactStore>) -> Self {
        WorkflowResolver { artifacts }
    }

    /// ワークフローを名前で解決して current の版に固定する。
    ///
    /// 名前は内部名（`artifact.name`）か、現行版の表示名（`display_name`）。内部名が優先で、表示名は回答した主体に
    /// 見えるもの（持ち主のもの → 新しいもの）を選ぶ（[`ArtifactStore::get_by_display_name`]）。
    ///
    /// 不在・権限なし・他種のアーティファクトは区別せず `None`（存在秘匿）。
    pub async fn resolve_workflow_name(
        &self,
        ctx: &AuthContext,
        name: &str,
        trace_id: Option<&str>,
    ) -> Option<WorkflowPin> {
        // 内部名（`flow-…`）を先に引き、無ければ表示名で引く（AI も利用者も表示名で書くことが多い・shiki-test#110）。
        let found = match self
            .artifacts
            .get_by_name(ctx, ArtifactKind::Workflow, name.trim(), trace_id)
            .await
        {
            Err(ArtifactError::NotFound | ArtifactError::Forbidden) => {
                self.artifacts
                    .get_by_display_name(ctx, ArtifactKind::Workflow, name, trace_id)
                    .await
            }
            other => other,
        };
        let meta = match found {
            Ok(meta) => meta,
            Err(ArtifactError::NotFound | ArtifactError::Forbidden) => return None,
            Err(e) => {
                tracing::warn!(error = %e, "会話の図のワークフローを解決できない");
                return None;
            }
        };
        if meta.kind != ArtifactKind::Workflow {
            return None;
        }
        Some(WorkflowPin {
            name: Some(meta.name),
            artifact_id: Some(meta.id),
            version: Some(meta.current_version),
        })
    }

    /// ワークフローを id で読んで current の版に固定する（会話の図で解決できなかったボタンに、利用者が実行先を選んだとき・
    /// shiki-test#110）。
    ///
    /// 選んだ人の viewer 権限で読む（[`ArtifactStore::get`]・監査あり）。不在・権限なし・他種のアーティファクトは
    /// 区別せず `None`（存在秘匿）。
    pub async fn pin_workflow_id(
        &self,
        ctx: &AuthContext,
        id: uuid::Uuid,
        trace_id: Option<&str>,
    ) -> Option<WorkflowPin> {
        let meta = match self.artifacts.get(ctx, id, trace_id).await {
            Ok(meta) => meta,
            Err(ArtifactError::NotFound | ArtifactError::Forbidden) => return None,
            Err(e) => {
                tracing::warn!(error = %e, "会話の図の実行先に選んだワークフローを読めない");
                return None;
            }
        };
        (meta.kind == ArtifactKind::Workflow).then_some(WorkflowPin {
            name: Some(meta.name),
            artifact_id: Some(meta.id),
            version: Some(meta.current_version),
        })
    }
}
