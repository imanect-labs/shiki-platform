//! つなぐ Shiki のアドレス。

use std::fmt;

use url::{Host, Url};

/// 検査を通ったアドレス。origin だけを持つ（パス・クエリは捨てる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress(Url);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    Empty,
    /// アドレスとして読めない。
    Malformed,
    /// `http`（開発用の localhost を除く）。
    InsecureHttp,
    /// `https` / `http` 以外（`file`・`javascript` など）。
    UnsupportedScheme(String),
    /// `https://user:pass@…` の形。
    Credentials,
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "アドレスを入力してください。"),
            Self::Malformed => write!(
                f,
                "アドレスの形が正しくありません。例: https://shiki.example.com"
            ),
            Self::InsecureHttp => write!(
                f,
                "http:// のアドレスは使えません。https:// で始まるアドレスを入力してください。"
            ),
            Self::UnsupportedScheme(scheme) => write!(
                f,
                "「{scheme}:」のアドレスは使えません。https:// で始まるアドレスを入力してください。"
            ),
            Self::Credentials => {
                write!(f, "アドレスにユーザー名やパスワードを含めないでください。")
            }
        }
    }
}

impl std::error::Error for AddressError {}

/// 通信の方式が使ってよいものか。`https` だけを許し、開発用に自分の PC（localhost）の `http` を例外にする。
///
/// `*.localhost` は例外に入れない。Windows では `http://tauri.localhost` が同梱画面の住所なので、
/// リモートの画面がそこを名乗れないようにする。
pub fn is_allowed_transport(url: &Url) -> bool {
    match url.scheme() {
        "https" => !is_reserved_host(url),
        "http" => match url.host() {
            Some(Host::Domain(host)) => host == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// WebView が同梱画面・IPC に使う名前（`tauri.localhost`・`ipc.localhost` など）。
fn is_reserved_host(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.trim_end_matches('.').ends_with(".localhost"))
}

impl ServerAddress {
    /// 利用者が入れた文字列を読む。`shiki.example.com` のように方式を省いたものは `https` とみなす。
    pub fn parse(input: &str) -> Result<Self, AddressError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(AddressError::Empty);
        }
        let url = Url::parse(&with_scheme(input)).map_err(|_| AddressError::Malformed)?;
        match url.scheme() {
            "https" | "http" => {}
            other => return Err(AddressError::UnsupportedScheme(other.to_owned())),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AddressError::Credentials);
        }
        if !is_allowed_transport(&url) {
            return Err(if url.scheme() == "http" {
                AddressError::InsecureHttp
            } else {
                AddressError::Malformed
            });
        }
        // Shiki は origin の直下で動く。画面の URL を貼られても、つなぐ先は origin だけにする。
        let origin = url.origin().ascii_serialization();
        Url::parse(&origin)
            .map(Self)
            .map_err(|_| AddressError::Malformed)
    }

    pub fn url(&self) -> &Url {
        &self.0
    }

    /// 画面に出す・保存する形（末尾の `/` なし）。
    pub fn as_str(&self) -> &str {
        self.0.as_str().trim_end_matches('/')
    }

    pub fn login_url(&self) -> Url {
        let mut url = self.0.clone();
        url.set_path("/auth/login");
        url
    }

    pub fn is_same_origin(&self, url: &Url) -> bool {
        self.0.origin() == url.origin()
    }
}

/// 方式を省いた入力に補う。`localhost:3000` は URL としては「localhost という方式」と読めてしまうので、
/// 「ホスト:ポート番号」の形はここで拾う。
fn with_scheme(input: &str) -> String {
    if input.contains("://") {
        return input.to_owned();
    }
    let authority = input.split(['/', '?', '#']).next().unwrap_or(input);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    };
    // `javascript:…`・`file:…` など。補わずに渡し、方式の検査で断る。
    if port.is_none() && authority.contains(':') && !authority.starts_with('[') {
        return input.to_owned();
    }
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    format!("{}://{input}", if local { "http" } else { "https" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> String {
        ServerAddress::parse(input).unwrap().as_str().to_owned()
    }

    fn err(input: &str) -> AddressError {
        ServerAddress::parse(input).unwrap_err()
    }

    #[test]
    fn https_is_accepted_and_reduced_to_the_origin() {
        assert_eq!(ok("https://shiki.example.com"), "https://shiki.example.com");
        assert_eq!(
            ok("  https://Shiki.Example.com/chat?x=1#y "),
            "https://shiki.example.com"
        );
        assert_eq!(
            ok("https://shiki.example.com:8443/"),
            "https://shiki.example.com:8443"
        );
    }

    #[test]
    fn missing_scheme_means_https() {
        assert_eq!(ok("shiki.example.com"), "https://shiki.example.com");
        assert_eq!(
            ok("shiki.example.com:8443/chat"),
            "https://shiki.example.com:8443"
        );
    }

    #[test]
    fn plain_http_is_only_for_this_computer() {
        assert_eq!(ok("http://localhost:3000"), "http://localhost:3000");
        assert_eq!(ok("localhost:3000"), "http://localhost:3000");
        assert_eq!(ok("http://127.0.0.1:3000/"), "http://127.0.0.1:3000");
        assert_eq!(ok("http://[::1]:3000"), "http://[::1]:3000");
        for input in [
            "http://shiki.example.com",
            "http://192.168.0.10:3000",
            "http://localhost.example.com",
            "http://example.com#localhost",
        ] {
            assert_eq!(err(input), AddressError::InsecureHttp, "{input}");
        }
    }

    #[test]
    fn names_reserved_for_the_bundled_screen_are_refused() {
        // Windows では http://tauri.localhost が同梱画面、http://ipc.localhost が IPC の住所。
        assert_eq!(err("http://tauri.localhost"), AddressError::InsecureHttp);
        assert_eq!(err("http://ipc.localhost"), AddressError::InsecureHttp);
        assert_eq!(err("https://tauri.localhost"), AddressError::Malformed);
        assert_eq!(err("https://tauri.localhost."), AddressError::Malformed);
    }

    #[test]
    fn other_schemes_are_refused() {
        for (input, scheme) in [
            ("file:///etc/passwd", "file"),
            ("file:/etc/passwd", "file"),
            ("javascript:alert(1)", "javascript"),
            ("JavaScript:alert(1)", "javascript"),
            ("javascript://shiki.example.com/%0aalert(1)", "javascript"),
            ("data:text/html,<script>1</script>", "data"),
            ("blob:https://shiki.example.com/1", "blob"),
            ("tauri://localhost", "tauri"),
            ("ftp://shiki.example.com", "ftp"),
            ("about:blank", "about"),
        ] {
            assert_eq!(
                err(input),
                AddressError::UnsupportedScheme(scheme.into()),
                "{input}"
            );
        }
    }

    #[test]
    fn credentials_and_nonsense_are_refused() {
        assert_eq!(err(""), AddressError::Empty);
        assert_eq!(err("   "), AddressError::Empty);
        assert_eq!(err("https://"), AddressError::Malformed);
        assert_eq!(err("https://a b"), AddressError::Malformed);
        assert_eq!(
            err("https://user:pass@shiki.example.com"),
            AddressError::Credentials
        );
        assert_eq!(
            err("https://shiki.example.com@evil.example"),
            AddressError::Credentials
        );
    }

    #[test]
    fn messages_tell_what_to_type() {
        assert!(err("http://a.example").to_string().contains("https://"));
        assert!(err("file:///x").to_string().contains("「file:」"));
    }
}
