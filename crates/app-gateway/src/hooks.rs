//! hooks リスナ（Webhook の受け口・hooks オリジン・engine.md §5.7.1）。
//!
//! 認証の無い面なので、ここに置くのは **HTTP の作法だけ**（メソッド・大きさ・Content-Type・応答の形）。URL の引き当て・
//! 署名・レート制限・冪等・発火・監査は [`WebhookIntake`]（受信の単一チョークポイント）に閉じる。
//!
//! - `AuthContext` を作らず、cookie と `Authorization` を読まない。CORS の応答ヘッダーを返さない。
//! - 宛先は URL のトークンからだけ決まる（本文・クエリ・ヘッダーの値を宛先に使わない）。
//! - URL のトークンはログ・trace に残さない（このリスナは要求のパスを記録しない）。
//! - 本文は 256 KiB（[`MAX_BODY_BYTES`]）を超えたら読み切らずに 413。読む時間にも上限を置く（遅い送信で接続を
//!   握らせない）。同時に処理する要求の数にも上限を置き、溢れたら待たせずに 503 で断る。1 つの送り元が枠を
//!   使い切れないよう、送り元ごとの同時数にも上限を置く（溢れたら 429）。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, Path, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::json;
use tokio::sync::Semaphore;
use workflow_engine::webhook::{IncomingWebhook, WebhookIntake, MAX_BODY_BYTES};

use crate::client_ip::TrustedProxies;

/// 本文を読み終えるまでの時間の上限（256 KiB を読むのに毎秒 26 KB あれば足りる）。
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 同時に処理する要求の数の上限（プロセスあたり）。
pub const MAX_IN_FLIGHT: usize = 256;
/// 1 つの送り元（クライアントの IP）が同時に処理させられる数の上限（プロセスあたり）。
pub const MAX_IN_FLIGHT_PER_IP: usize = 32;

/// 送り元ごとの処理中の数。
#[derive(Default)]
struct PerIp {
    counts: Mutex<HashMap<IpAddr, usize>>,
}

/// 送り元ごとの枠（落とすと返す）。
struct PerIpSlot {
    per_ip: Arc<PerIp>,
    ip: IpAddr,
}

impl PerIp {
    fn try_acquire(self: &Arc<Self>, ip: IpAddr, max: usize) -> Option<PerIpSlot> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = counts.entry(ip).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(PerIpSlot {
            per_ip: Arc::clone(self),
            ip,
        })
    }
}

impl Drop for PerIpSlot {
    fn drop(&mut self) {
        let mut counts = self
            .per_ip
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = counts.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

/// hooks リスナの状態。
#[derive(Clone)]
pub struct HooksState {
    intake: Arc<WebhookIntake>,
    proxies: Arc<TrustedProxies>,
    in_flight: Arc<Semaphore>,
    per_ip: Arc<PerIp>,
    max_per_ip: usize,
    read_timeout: Duration,
}

impl HooksState {
    #[must_use]
    pub fn new(intake: Arc<WebhookIntake>, proxies: TrustedProxies) -> Self {
        HooksState {
            intake,
            proxies: Arc::new(proxies),
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            per_ip: Arc::default(),
            max_per_ip: MAX_IN_FLIGHT_PER_IP,
            read_timeout: BODY_READ_TIMEOUT,
        }
    }

    /// 本文を読む時間の上限を変える（テスト用）。
    #[must_use]
    pub fn with_read_timeout(mut self, d: Duration) -> Self {
        self.read_timeout = d;
        self
    }

    /// 同時に処理する数の上限を変える（テスト用）。
    #[must_use]
    pub fn with_max_in_flight(mut self, n: usize) -> Self {
        self.in_flight = Arc::new(Semaphore::new(n));
        self
    }

    /// 送り元ごとに同時に処理する数の上限を変える（テスト用）。
    #[must_use]
    pub fn with_max_in_flight_per_ip(mut self, n: usize) -> Self {
        self.max_per_ip = n;
        self
    }
}

/// hooks リスナの router。`into_make_service_with_connect_info::<SocketAddr>()` で立てる（相手の番地が要る）。
pub fn build_hooks_router(state: HooksState) -> Router {
    Router::new()
        .route("/w/{token}", any(receive))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not_found") })
        .with_state(state)
}

fn error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

/// `Content-Type` が JSON か（`application/json` に `; charset=utf-8` などの引数が付いてもよい）。
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

enum ReadError {
    TooLarge,
    Unreadable,
    Timeout,
}

/// 本文を上限つきで読む（超えたらその場でやめる・読み捨てない）。
async fn read_body(body: Body, limit: usize, timeout: Duration) -> Result<Bytes, ReadError> {
    let read = async {
        let mut stream = body.into_data_stream();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let data = chunk.map_err(|_| ReadError::Unreadable)?;
            if buf.len() + data.len() > limit {
                return Err(ReadError::TooLarge);
            }
            buf.extend_from_slice(&data);
        }
        Ok(Bytes::from(buf))
    };
    tokio::time::timeout(timeout, read)
        .await
        .unwrap_or(Err(ReadError::Timeout))
}

async fn receive(
    State(state): State<HooksState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    method: Method,
    token: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // 読めないパス（壊れた percent-encoding など）は、引き当てられない URL と同じ答えにする。
    let Ok(Path(token)) = token else {
        return error(StatusCode::NOT_FOUND, "not_found");
    };
    if method != Method::POST {
        let mut res = error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        res.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return res;
    }
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type");
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large");
    }
    let client_ip = state.proxies.client_ip(peer.ip(), &headers);
    // 溢れたら待たせない（匿名の面で接続を積ませない）。先に送り元の枠を取り、1 つの送り元が全体の枠を
    // 使い切れないようにする。
    let Some(_ip_slot) = state.per_ip.try_acquire(client_ip, state.max_per_ip) else {
        let mut res = error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return res;
    };
    let Ok(_slot) = state.in_flight.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    let bytes = match read_body(body, MAX_BODY_BYTES, state.read_timeout).await {
        Ok(b) => b,
        Err(ReadError::TooLarge) => {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large")
        }
        Err(ReadError::Unreadable) => return error(StatusCode::BAD_REQUEST, "bad_request"),
        Err(ReadError::Timeout) => return error(StatusCode::REQUEST_TIMEOUT, "timeout"),
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid_json");
    };
    let query: Vec<(String, String)> = query
        .as_deref()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let header_pairs: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let outcome = state
        .intake
        .receive(IncomingWebhook {
            token: &token,
            client_ip,
            body: &bytes,
            json,
            query,
            headers: header_pairs,
        })
        .await;
    let status = StatusCode::from_u16(outcome.status()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let mut res = (status, Json(outcome.body())).into_response();
    if let Some(secs) = outcome.retry_after_secs() {
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_content_types() {
        let mut h = HeaderMap::new();
        assert!(!is_json(&h));
        for (v, ok) in [
            ("application/json", true),
            ("Application/JSON; charset=utf-8", true),
            ("text/plain", false),
            ("application/json-patch+json", false),
            ("application/x-www-form-urlencoded", false),
        ] {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(v));
            assert_eq!(is_json(&h), ok, "{v}");
        }
    }

    #[test]
    fn each_sender_has_its_own_slots() {
        let per_ip = Arc::new(PerIp::default());
        let a: IpAddr = "198.51.100.7".parse().unwrap();
        let b: IpAddr = "2001:db8::1".parse().unwrap();
        let first = per_ip.try_acquire(a, 2).unwrap();
        let _second = per_ip.try_acquire(a, 2).unwrap();
        assert!(per_ip.try_acquire(a, 2).is_none());
        // 他の送り元は使える。
        assert!(per_ip.try_acquire(b, 2).is_some());
        // 返せばまた取れる。使い終えた送り元の行は残さない。
        drop(first);
        let _third = per_ip.try_acquire(a, 2).unwrap();
        assert_eq!(per_ip.counts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn bodies_are_bounded_in_size_and_time() {
        let small = read_body(Body::from("{}"), 4, Duration::from_secs(1)).await;
        assert!(matches!(small, Ok(b) if b.as_ref() == b"{}"));
        let big = read_body(Body::from(vec![b'a'; 5]), 4, Duration::from_secs(1)).await;
        assert!(matches!(big, Err(ReadError::TooLarge)));
        // 終わらない本文は時間の上限で切る。
        let (_tx, rx) = futures::channel::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
        let slow = read_body(Body::from_stream(rx), 4, Duration::from_millis(50)).await;
        assert!(matches!(slow, Err(ReadError::Timeout)));
        let failing = futures::stream::iter(vec![Err::<Bytes, _>(std::io::Error::other("x"))]);
        let bad = read_body(Body::from_stream(failing), 4, Duration::from_secs(1)).await;
        assert!(matches!(bad, Err(ReadError::Unreadable)));
    }
}
