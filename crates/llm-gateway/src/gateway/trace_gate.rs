//! 既存の Langfuse trace への印付け（回答の確定後に、運用者が絞り込むためのタグ・スコア）。
use super::LlmGateway;
use crate::langfuse::TraceAnnotation;
use authz::{AuthContext, TenantId};
use std::{any::Any, sync::Arc};

/// Langfuse へ送る前に通す門。テナントを撤去している間の送信を止め、消した後に記録が増えないようにする。
///
/// 実装は上位の層が渡す（撤去の排他は storage が持ち、本クレートは storage に依存しないため）。
#[async_trait::async_trait]
pub trait TraceGate: Send + Sync {
    /// 送ってよければ通行証を返す（送り終わるまで持つ）。撤去中・確かめられないときは `None`。
    async fn enter(&self, tenant: &TenantId) -> Option<Box<dyn Any + Send>>;
}

impl LlmGateway {
    /// Langfuse の trace にタグ・数値スコアを付ける（best-effort・Langfuse 未設定なら何もしない）。
    ///
    /// 本文は送らない（trace の id と tags、スコアの名前と値だけ）。送るタグ・スコア名は呼び出し側の
    /// 固定の語彙に限ること（利用者の入力を入れない）。`annotation_id` は印を一意に指す id
    /// （回答の message_id）で、同じ値の再送は Langfuse 側で同じ score に upsert される。
    pub async fn annotate_trace(
        &self,
        ctx: &AuthContext,
        trace_id: &str,
        annotation_id: &str,
        tags: &[String],
        scores: &[(&str, f64)],
    ) {
        if let Some(lf) = &self.inner.langfuse {
            let Some(_pass) = self.enter_trace_gate(ctx).await else {
                return;
            };
            // 拒まれたイベントは langfuse 側で WARN 済み（best-effort なのでここでは捨てる）。
            let _ = lf
                .annotate_trace(TraceAnnotation {
                    trace_id,
                    tenant_id: ctx.tenant_id(),
                    annotation_id,
                    tags,
                    scores,
                })
                .await;
        }
    }

    /// Langfuse へ送る前に通す門を設定する（最初の 1 回だけ効く）。
    pub fn set_trace_gate(&self, gate: Arc<dyn TraceGate>) {
        let _ = self.inner.trace_gate.set(gate);
    }

    /// 門を通る。`None` なら送らない。門が未設定なら素通し。
    pub(super) async fn enter_trace_gate(&self, ctx: &AuthContext) -> Option<Box<dyn Any + Send>> {
        match self.inner.trace_gate.get() {
            Some(gate) => gate.enter(ctx.tenant()).await,
            None => Some(Box::new(())),
        }
    }

    /// Langfuse の計装が有効か（印を付ける前に、作る手間を省くため）。
    #[must_use]
    pub fn langfuse_enabled(&self) -> bool {
        self.inner.langfuse.is_some()
    }
}
