//! 生成前の利用制限（月次コスト上限・プレビュー環境向け）の確かめ（gateway.rs から分割）。

use authz::AuthContext;

use super::LlmGateway;
use crate::config::ProviderConfig;
use crate::limits::LimitError;
use crate::provider::LlmError;

impl LlmGateway {
    /// 利用制限（月次コスト上限・プレビュー環境向け）を生成前に確かめる。
    ///
    /// 上限超過は [`LlmError::RateLimited`]（文言はそのままユーザーへ出す）。集計に失敗したら
    /// **生成しない**（fail-closed）。既定の無効設定では問い合わせ自体を行わない。
    pub(super) async fn check_limits(
        &self,
        ctx: &AuthContext,
        provider: &ProviderConfig,
    ) -> Result<(), LlmError> {
        let res = self
            .inner
            .limits
            .check(
                ctx,
                &self.inner.config.limits,
                provider.effective_id(),
                provider.label(),
            )
            .await;
        match res {
            Ok(()) => Ok(()),
            Err(LimitError::Exceeded(msg)) => {
                tracing::info!(
                    provider = provider.effective_id(),
                    user = %ctx.principal().id,
                    "llm usage limit reached; generation rejected"
                );
                Err(LlmError::RateLimited(msg))
            }
            Err(LimitError::Query(e)) => {
                // DB 詳細はユーザーへ出さない（tracing にのみ残す）。
                tracing::error!(error = %e, "llm usage limit lookup failed");
                Err(LlmError::Unavailable(
                    "利用量の確認に失敗しました。しばらく待ってからもう一度お試しください。".into(),
                ))
            }
        }
    }
}
