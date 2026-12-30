//! 窓の中で開いてよい先。

use url::Url;

use crate::{LoginArea, ServerAddress};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// アプリの窓で開く。
    InApp,
    /// 窓では開かず、いつものブラウザに渡す。
    External,
    /// どこでも開かない（`file:` や、ほかのアプリを起動する方式）。
    Refuse,
}

/// 設定した Shiki と、そのログインに要る認証サーバーだけを窓の中で開く。
#[derive(Debug, Clone)]
pub struct Policy {
    server: ServerAddress,
    login: LoginArea,
}

impl Policy {
    pub fn new(server: ServerAddress, login: LoginArea) -> Self {
        Self { server, login }
    }

    pub fn server(&self) -> &ServerAddress {
        &self.server
    }

    pub fn decide(&self, url: &Url) -> Decision {
        // 中身を持たない窓（`window.open("")`）と、枠に直接書いた HTML。どちらも開いた側の画面の一部。
        if matches!(url.as_str(), "about:blank" | "about:srcdoc") {
            return Decision::InApp;
        }
        // `blob:` の origin は作った画面の origin になる。
        if self.server.is_same_origin(url) || self.login.contains(url) {
            return Decision::InApp;
        }
        Self::outside(url)
    }

    /// アプリの中でファイルを保存してよい先。Shiki 自身（画面が作った `blob:` を含む）だけにし、枠の中のほかの
    /// サイトが、利用者のフォルダへ直接保存できないようにする。`InApp` でなければ、その扱いに従う。
    pub fn decide_download(&self, url: &Url) -> Decision {
        if self.server.is_same_origin(url) {
            return Decision::InApp;
        }
        Self::outside(url)
    }

    fn outside(url: &Url) -> Decision {
        match url.scheme() {
            "http" | "https" | "mailto" => Decision::External,
            _ => Decision::Refuse,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        let server = ServerAddress::parse("https://shiki.example.com").unwrap();
        let login = LoginArea::from_redirect(
            &server,
            "https://id.example.com/realms/shiki/protocol/openid-connect/auth?response_type=code\
             &redirect_uri=https%3A%2F%2Fshiki.example.com%2Fauth%2Fcallback",
        )
        .unwrap();
        Policy::new(server, login)
    }

    fn decide(url: &str) -> Decision {
        policy().decide(&Url::parse(url).unwrap())
    }

    #[test]
    fn only_shiki_can_save_files_from_the_app() {
        for (url, decision) in [
            ("https://shiki.example.com/files/1", Decision::InApp),
            ("blob:https://shiki.example.com/6f1c", Decision::InApp),
            ("https://files.example.com/a.pdf", Decision::External),
            ("https://id.example.com/realms/shiki/x", Decision::External),
            ("blob:https://evil.example/1", Decision::Refuse),
            ("data:text/csv,x", Decision::Refuse),
            ("file:///etc/passwd", Decision::Refuse),
        ] {
            assert_eq!(
                policy().decide_download(&Url::parse(url).unwrap()),
                decision,
                "{url}"
            );
        }
    }

    #[test]
    fn shiki_and_its_login_open_in_the_app() {
        for url in [
            "https://shiki.example.com/",
            "https://shiki.example.com/chat/1?x=1",
            "https://shiki.example.com:443/",
            "blob:https://shiki.example.com/6f1c",
            "https://id.example.com/realms/shiki/login-actions/authenticate",
            "about:blank",
            "about:srcdoc",
        ] {
            assert_eq!(decide(url), Decision::InApp, "{url}");
        }
    }

    #[test]
    fn everything_else_on_the_web_goes_to_the_browser() {
        for url in [
            "https://example.com/",
            "http://shiki.example.com/",
            "https://shiki.example.com:8443/",
            "https://shiki.example.com.evil.example/",
            "https://shiki.example.com@evil.example/",
            "https://evil.example/https://shiki.example.com/",
            "https://id.example.com/admin/",
            "mailto:someone@example.com",
        ] {
            assert_eq!(decide(url), Decision::External, "{url}");
        }
    }

    #[test]
    fn local_files_scripts_and_other_apps_are_never_opened() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "blob:https://evil.example/1",
            "blob:null/1",
            "tauri://localhost/",
            "ms-settings:display",
            "vscode://file/etc/passwd",
            "about:config",
        ] {
            assert_eq!(decide(url), Decision::Refuse, "{url}");
        }
    }
}
