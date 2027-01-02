//! リクエストの期限の extractor。
//!
//! ルータの `TimeoutLayer` は、期限が来るとハンドラを止めて 408 を返す。取り消せない操作を済ませた後に何かを待つ
//! ハンドラは、期限までの残りをここで受け取り、応答を返す時間を残して待ちを切り上げる。

use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::{extract::FromRequestParts, http::request::Parts};

/// 応答を返すために残す時間。
const RESPONSE_RESERVE: Duration = Duration::from_secs(1);

/// request extension で期限を運ぶ newtype（`TimeoutLayer` と同じ所で挿入）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestDeadline(pub Instant);

/// 期限を取り出す extractor。期限の無い経路（ストリーミングなど）では `None`。
#[derive(Debug, Clone, Copy)]
pub struct DeadlineExt(Option<Instant>);

impl<S> FromRequestParts<S> for DeadlineExt
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<RequestDeadline>().map(|d| d.0)))
    }
}

impl DeadlineExt {
    /// いまから待ってよい時間。`limit` と、応答を返す時間を除いた残りの、短い方（残っていなければ 0）。
    pub fn wait_up_to(&self, limit: Duration) -> Duration {
        self.0.map_or(limit, |at| {
            let left = at.saturating_duration_since(Instant::now());
            limit.min(left.saturating_sub(RESPONSE_RESERVE))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_leaves_time_for_the_response() {
        let limit = Duration::from_secs(5);
        let after = |secs| DeadlineExt(Some(Instant::now() + Duration::from_secs(secs)));
        assert_eq!(DeadlineExt(None).wait_up_to(limit), limit);
        assert_eq!(after(30).wait_up_to(limit), limit);
        let near = after(3).wait_up_to(limit);
        assert!(
            near <= Duration::from_secs(2) && near > Duration::from_secs(1),
            "{near:?}"
        );
        assert_eq!(after(1).wait_up_to(limit), Duration::ZERO);
        assert_eq!(after(0).wait_up_to(limit), Duration::ZERO);
    }
}
