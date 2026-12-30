//! ログインに要る認証サーバーの範囲。
//!
//! 利用者に入れさせず、設定した Shiki の `/auth/login` が返すリダイレクト先から 1 つだけ割り出す。

use std::fmt;

use url::Url;

use crate::address::{is_allowed_transport, ServerAddress};

/// 窓の中で開いてよい認証サーバーの範囲（origin ＋ パスの接頭辞）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginArea {
    base: Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    /// ログインの入口の応答が Shiki のものではない。
    NotShiki,
    /// 認証サーバーが `https` でない。
    InsecureLogin,
    /// 認証サーバーが Shiki と同じアドレスにある。移動の行き先が Shiki の画面か、認証サーバーの管理画面やほかの
    /// realm かを、アドレスから見分けられない。
    SameOrigin,
    /// ログインの戻り先が、入れたアドレスと違う。ログインしても元の窓へ戻れない。
    DifferentAddress(String),
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotShiki => write!(
                f,
                "つながりましたが、Shiki ではないようです。アドレスを確かめてください。"
            ),
            Self::InsecureLogin => write!(
                f,
                "ログイン画面のアドレスが https:// ではないため、開けません。管理者に知らせてください。"
            ),
            Self::SameOrigin => write!(
                f,
                "ログイン画面が Shiki と同じアドレスにあるため、この試作では開けません。管理者に知らせてください。"
            ),
            Self::DifferentAddress(address) => write!(
                f,
                "この Shiki のログインは {address} に戻ります。アドレスに {address} を入力してください。"
            ),
        }
    }
}

impl std::error::Error for LoginError {}

impl LoginArea {
    /// `/auth/login` の `Location` から範囲を決める。
    pub fn from_redirect(server: &ServerAddress, location: &str) -> Result<Self, LoginError> {
        let authorize = server
            .url()
            .join(location)
            .map_err(|_| LoginError::NotShiki)?;
        let query = |name: &str| {
            authorize
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        // 社内の認証プロキシや Wi-Fi のログイン画面への転送を、Shiki のログインと取り違えない。
        if query("response_type").as_deref() != Some("code") {
            return Err(LoginError::NotShiki);
        }
        let callback = query("redirect_uri")
            .and_then(|value| Url::parse(&value).ok())
            .ok_or(LoginError::NotShiki)?;
        if !is_allowed_transport(&authorize) {
            return Err(LoginError::InsecureLogin);
        }
        if !server.is_same_origin(&callback) {
            return Err(LoginError::DifferentAddress(
                callback.origin().ascii_serialization(),
            ));
        }
        if server.is_same_origin(&authorize) {
            return Err(LoginError::SameOrigin);
        }
        let mut base = authorize.clone();
        base.set_query(None);
        base.set_fragment(None);
        base.set_path(&realm_prefix(authorize.path()).unwrap_or_else(|| "/".to_owned()));
        Ok(Self { base })
    }

    pub fn contains(&self, url: &Url) -> bool {
        self.base.origin() == url.origin() && url.path().starts_with(self.base.path())
    }
}

/// Keycloak の `/realms/<名前>/`（前に `/auth` などが付くこともある）。同じサーバーの管理画面や、ほかの
/// realm を窓の中で開かないように、ここまでで区切る。Keycloak でなければ `None`（origin 全体を許す）。
fn realm_prefix(path: &str) -> Option<String> {
    let (before, after) = path.split_once("/realms/")?;
    let (realm, _) = after.split_once('/')?;
    (!realm.is_empty()).then(|| format!("{before}/realms/{realm}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYCLOAK: &str = "https://id.example.com/realms/shiki/protocol/openid-connect/auth\
        ?response_type=code&client_id=web&redirect_uri=https%3A%2F%2Fshiki.example.com%2Fauth%2Fcallback";

    fn server() -> ServerAddress {
        ServerAddress::parse("https://shiki.example.com").unwrap()
    }

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn keycloak_is_limited_to_its_realm() {
        let area = LoginArea::from_redirect(&server(), KEYCLOAK).unwrap();
        assert!(area.contains(&url(
            "https://id.example.com/realms/shiki/login-actions/authenticate?x=1"
        )));
        for outside in [
            "https://id.example.com/admin/master/console/",
            "https://id.example.com/realms/master/account",
            "https://id.example.com/realms/shiki-evil/x",
            "https://id.example.com/realms/shiki/../master/account",
            "https://id.example.com/realms/shiki/%2e%2e/master/account",
            "https://id.example.com.evil.example/realms/shiki/x",
            "https://id.example.com:444/realms/shiki/x",
            "http://id.example.com/realms/shiki/x",
        ] {
            assert!(!area.contains(&url(outside)), "{outside}");
        }
    }

    #[test]
    fn other_identity_providers_are_limited_to_their_origin() {
        let location = "https://login.example.com/oauth2/authorize?response_type=code\
            &redirect_uri=https%3A%2F%2Fshiki.example.com%2Fauth%2Fcallback";
        let area = LoginArea::from_redirect(&server(), location).unwrap();
        assert!(area.contains(&url("https://login.example.com/mfa")));
        assert!(!area.contains(&url("https://other.example.com/mfa")));
    }

    #[test]
    fn redirects_that_are_not_a_shiki_login_are_refused() {
        for location in [
            "/login",
            "https://portal.example.com/wifi?next=shiki",
            "https://id.example.com/realms/shiki/x?response_type=code",
            "https://id.example.com/x?response_type=code&redirect_uri=nonsense",
            "http://[",
        ] {
            assert_eq!(
                LoginArea::from_redirect(&server(), location),
                Err(LoginError::NotShiki),
                "{location}"
            );
        }
    }

    #[test]
    fn login_over_plain_http_is_refused() {
        let location = KEYCLOAK.replacen("https://id", "http://id", 1);
        assert_eq!(
            LoginArea::from_redirect(&server(), &location),
            Err(LoginError::InsecureLogin)
        );
    }

    #[test]
    fn a_login_on_the_same_origin_as_shiki_is_refused() {
        // 同じ origin だと、realm の外（管理画面など）も Shiki の画面として通ってしまう。
        for location in [
            KEYCLOAK.replacen("https://id.example.com", "https://shiki.example.com", 1),
            KEYCLOAK.replacen("https://id.example.com", "", 1),
        ] {
            assert_eq!(
                LoginArea::from_redirect(&server(), &location),
                Err(LoginError::SameOrigin),
                "{location}"
            );
        }
    }

    #[test]
    fn a_login_that_returns_elsewhere_names_the_right_address() {
        let other = ServerAddress::parse("https://alias.example.com").unwrap();
        let error = LoginArea::from_redirect(&other, KEYCLOAK).unwrap_err();
        assert_eq!(
            error,
            LoginError::DifferentAddress("https://shiki.example.com".into())
        );
        assert!(error.to_string().contains("https://shiki.example.com"));
    }
}
