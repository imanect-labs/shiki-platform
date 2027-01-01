//! 窓を開く前の接続の確認。
//!
//! 設定した Shiki の `/auth/login` を 1 回だけ取りに行き、つながるか・Shiki か・認証サーバーはどこかを確かめる。
//! WebView に任せると、つながらないときに白い画面や英語のエラーになる。

use std::error::Error;
use std::io;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Serialize;
use shiki_desktop_policy::{LoginArea, ServerAddress};
use url::Url;

use crate::load::{Side, Stop};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// 何が起きたか。
    pub message: String,
    /// 利用者が次にすること。
    pub hint: &'static str,
}

impl Failure {
    fn new(message: impl Into<String>, hint: &'static str) -> Self {
        Self {
            message: message.into(),
            hint,
        }
    }
}

pub async fn find_login(server: &ServerAddress) -> Result<LoginArea, Failure> {
    let response = ask(server.login_url()).await?;
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .filter(|_| response.status().is_redirection())
        .unwrap_or_default();
    LoginArea::from_redirect(server, location).map_err(|error| Failure::new(error.to_string(), ""))
}

/// 読み込みが起きないときの確認（隠していた窓を開き直した・受け取り口の無い Linux）。Shiki の画面を返せる
/// 状態かだけを見る。ふだんの移動の成否は、WebView から受け取る（`load`）。
///
/// 窓と同じ画面の側（`/`）に聞く。ログインの入口だけが落ちているときに、開けている画面まで止まったとみなさないため。
///
/// ログインの入口へ進むときだけは、入口そのものに聞く。画面の側が動いていても、入口だけが止まることがある。
pub async fn is_available(server: &ServerAddress, target: &Url) -> Result<(), Failure> {
    let login = server.login_url();
    let asked = if target.path() == login.path() {
        login
    } else {
        server.url().clone()
    };
    ask(asked).await.map(|_| ())
}

/// 1 回だけ取りに行く。手前のプロキシだけが生きている（502・503 など）ときも、つながらないとみなす。
async fn ask(url: Url) -> Result<reqwest::Response, Failure> {
    let response = client()
        .map_err(|error| describe(&error))?
        .get(url)
        .send()
        .await
        .map_err(|error| describe(&error))?;
    if response.status().is_server_error() {
        return Err(Failure::new(
            Stop::Status(response.status().as_u16()).message(Side::Shiki),
            "少し待ってから、もう一度試してください。続くときは管理者に知らせてください。",
        ));
    }
    Ok(response)
}

/// 証明書の検査は既定（OS の設定）のまま。リダイレクトは追わない（行き先そのものを見る）。
fn client() -> reqwest::Result<reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

fn describe(error: &reqwest::Error) -> Failure {
    const NETWORK: &str = "ネットワークや VPN の接続と、アドレスを確かめてください。";
    // 言い回しは、WebView の読み込みが止まったときと同じにする。
    let failure = |stop: Stop, hint| Failure::new(stop.message(Side::Shiki), hint);
    if error.is_timeout() {
        return failure(Stop::TimedOut, NETWORK);
    }
    let mut source: Option<&(dyn Error + 'static)> = error.source();
    while let Some(cause) = source {
        if cause.is::<native_tls::Error>() {
            return failure(
                Stop::Certificate,
                "アドレスを確かめてください。正しいときは管理者に知らせてください。",
            );
        }
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            if io.kind() == io::ErrorKind::ConnectionRefused {
                return failure(
                    Stop::Unreachable,
                    "少し待ってから、もう一度試してください。続くときは管理者に知らせてください。",
                );
            }
        }
        if cause.to_string().contains("dns error") {
            return failure(Stop::HostNotFound, NETWORK);
        }
        source = cause.source();
    }
    Failure::new("Shiki につながりませんでした。", NETWORK)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// 1 回だけ決まった応答を返すサーバー。
    fn serve(response: &'static str) -> ServerAddress {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
        });
        ServerAddress::parse(&address).unwrap()
    }

    fn find(server: &ServerAddress) -> Result<LoginArea, Failure> {
        tauri::async_runtime::block_on(find_login(server))
    }

    #[test]
    fn a_stopped_server_is_explained() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let server = ServerAddress::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let failure = find(&server).unwrap_err();
        assert!(failure.message.contains("動いていない"), "{failure:?}");
        assert!(tauri::async_runtime::block_on(is_available(&server, server.url())).is_err());
    }

    #[test]
    fn an_unknown_host_is_explained() {
        let server = ServerAddress::parse("https://shiki.invalid").unwrap();
        // プロキシの内側の環境では名前解決がプロキシ側になるので、断られることだけを確かめる。
        assert!(find(&server).is_err());
    }

    #[test]
    fn a_server_error_and_a_non_shiki_page_are_told_apart() {
        let down = serve("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        assert!(find(&down).unwrap_err().message.contains("502"));
        // 使っている途中でも、手前のプロキシが返す 5xx はつながらない扱いにする。
        let down = serve("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
        let lost = tauri::async_runtime::block_on(is_available(&down, down.url()));
        assert!(lost.unwrap_err().message.contains("503"));
        let page = serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
        assert!(find(&page).unwrap_err().message.contains("Shiki ではない"));
    }

    #[test]
    fn plain_http_where_tls_is_expected_is_a_certificate_error() {
        // TLS を話さない相手に https でつなぐ。検査を切っていれば別のエラーになる。
        let plain = serve("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        let https = plain.as_str().replacen("http://", "https://", 1);
        let failure = find(&ServerAddress::parse(&https).unwrap()).unwrap_err();
        assert!(failure.message.contains("証明書"), "{failure:?}");
    }
}
