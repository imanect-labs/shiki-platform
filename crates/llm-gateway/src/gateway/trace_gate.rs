//! 既存の Langfuse trace への印付け（回答の確定後に、運用者が絞り込むためのタグ・スコア）。
use super::LlmGateway;
use crate::langfuse::TraceAnnotation;

impl LlmGateway {
    /// Langfuse の trace にタグ・数値スコアを付ける（best-effort・Langfuse 未設定なら何もしない）。
    ///
    /// 本文は送らない（trace の id と tags、スコアの名前と値だけ）。送るタグ・スコア名は呼び出し側の
    /// 固定の語彙に限ること（利用者の入力を入れない）。`annotation_id` は印を一意に指す id
    /// （回答の message_id）で、同じ値の再送は Langfuse 側で同じ score に upsert される。
    pub async fn annotate_trace(
        &self,
        trace_id: &str,
        annotation_id: &str,
        tags: &[String],
        scores: &[(&str, f64)],
    ) {
        if let Some(lf) = &self.inner.langfuse {
            // 拒まれたイベントは langfuse 側で WARN 済み（best-effort なのでここでは捨てる）。
            let _ = lf
                .annotate_trace(TraceAnnotation {
                    trace_id,
                    annotation_id,
                    tags,
                    scores,
                })
                .await;
        }
    }

    /// Langfuse の計装が有効か（印を付ける前に、作る手間を省くため）。
    #[must_use]
    pub fn langfuse_enabled(&self) -> bool {
        self.inner.langfuse.is_some()
    }
}
