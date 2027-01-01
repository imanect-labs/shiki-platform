//! 通信の口。要求を出すのは [`Transport::get`] だけで、テストは差し替える。
//!
//! 転送は自分で追わない（行き先を 1 段ずつ確かめるため・`download` を参照）。

use std::fmt;
use std::future::Future;
use std::time::Duration;

use url::Url;

/// 1 回の GET。`Debug` は持たせない（転送先の URL には期限付きのトークンが付くことがある）。
pub struct Request {
    pub url: Url,
    /// この位置から先だけを頼む。
    pub range_from: Option<u64>,
}

pub struct Response<B> {
    pub status: u16,
    pub location: Option<String>,
    pub content_range: Option<String>,
    pub content_length: Option<u64>,
    pub body: B,
}

pub trait Body: Send {
    /// 次のかたまり。終わりは `None`。
    fn chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, TransportError>> + Send;
}

pub trait Transport: Sync {
    type Body: Body;

    /// 転送を追わずに、そのままの応答を返す。
    fn get(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Response<Self::Body>, TransportError>> + Send;
}

/// 通信の失敗。元の文言は URL を含むので持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Connect,
    Timeout,
    Other,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "更新の配布元につながりません。",
            Self::Timeout => "更新の配布元が応じません。",
            Self::Other => "更新の通信に失敗しました。",
        })
    }
}

impl From<reqwest::Error> for TransportError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Other
        }
    }
}

/// 1 回の要求の全体の上限。上限の大きさ（1GiB）を約 1.2Mbps で取り終える長さ。
const WHOLE: Duration = Duration::from_secs(2 * 60 * 60);

/// 実際の通信。TLS と proxy は OS のものを使う。`https` 以外は出さない。
pub struct HttpTransport(reqwest::Client);

impl HttpTransport {
    pub fn new() -> Result<Self, TransportError> {
        Self::build(reqwest::Client::builder())
    }

    /// proxy を通さない。閉じた網の中の配布元と、手元だけで動かすテスト向け。
    pub fn direct() -> Result<Self, TransportError> {
        Self::build(reqwest::Client::builder().no_proxy())
    }

    fn build(builder: reqwest::ClientBuilder) -> Result<Self, TransportError> {
        Ok(Self(
            builder
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .referer(false)
                .user_agent("shiki-desktop")
                .connect_timeout(Duration::from_secs(30))
                .read_timeout(Duration::from_secs(60))
                // 少しずつ返し続ける配布元に、いつまでも付き合わない。続きは次の回に取る
                .timeout(WHOLE)
                .build()?,
        ))
    }
}

impl Body for reqwest::Response {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        Ok(reqwest::Response::chunk(self)
            .await?
            .map(|bytes| bytes.to_vec()))
    }
}

impl Transport for HttpTransport {
    type Body = reqwest::Response;

    async fn get(&self, request: Request) -> Result<Response<Self::Body>, TransportError> {
        let mut builder = self.0.get(request.url);
        if let Some(from) = request.range_from {
            builder = builder.header(reqwest::header::RANGE, format!("bytes={from}-"));
        }
        let response = builder.send().await?;
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        Ok(Response {
            status: response.status().as_u16(),
            location: header(reqwest::header::LOCATION),
            content_range: header(reqwest::header::CONTENT_RANGE),
            content_length: response.content_length(),
            body: response,
        })
    }
}
