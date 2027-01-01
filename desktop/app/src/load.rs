//! WebView が伝える、一番外側の画面の読み込みの結果と、その扱い。
//!
//! OS ごとの受け取り口（Windows は `load/webview2.rs`、macOS は `macos/navigation.rs`）は、受け取ったものを
//! [`Report`] にするだけにする。止まったか・何を知らせるか・「もう一度」でどこを開くかは、ここで決める。
//! 枠の中の画面・画像・画面の通信の失敗は、受け取り口がそもそも渡さない。
// Linux（対象外の OS）には受け取り口が無く、案内の文だけを使う。
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

#[cfg(any(windows, test))]
use std::collections::HashMap;

use shiki_desktop_policy::{Decision, Policy};
use url::Url;

#[cfg(windows)]
pub mod webview2;

/// 移動が 1 つ終わった（か失敗した）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub url: Url,
    /// 応答の HTTP の状態。応答が無かった・分からないときは `None`。
    pub status: Option<u16>,
    /// WebView が失敗と伝えたときの理由。
    pub cause: Option<Cause>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Unreachable,
    TimedOut,
    HostNotFound,
    Certificate,
    /// 「接続を打ち切った」。WebView2 は、取りやめた移動やダウンロードに変わった移動もこう伝える。
    /// 応答の状態がサーバーのエラーでなければ、取りやめとみなす。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    Aborted,
    /// 取りやめた・ダウンロードに変わった・アプリが断った。
    Cancelled,
}

/// 進んでいる移動。Windows は移動に番号が付くので、番号と行き先を覚える（macOS は受け手の側で同じことをする）。
///
/// 後の移動が始まった後で前の移動が終わることがある。前の結果を伝えると、もう次へ進んだ窓を止まったとみなし、
/// 「もう一度」が前の画面へ巻き戻すので、捨てる。
#[cfg(any(windows, test))]
#[derive(Default)]
pub struct Navigations {
    latest: u64,
    pending: HashMap<u64, Url>,
}

#[cfg(any(windows, test))]
impl Navigations {
    /// 移動の始まりと、転送のたび（番号は同じ）に呼ぶ。アプリが断ったら `url` は `None`。
    pub fn started(&mut self, id: u64, url: Option<Url>) {
        let Some(url) = url else {
            self.pending.remove(&id);
            return;
        };
        // 転送は新しい移動ではない。最初に断った移動は、前の画面を置き換えないので数えない。
        if self.pending.insert(id, url).is_none() {
            self.latest = id;
        }
    }

    /// 知らせてよい移動なら、その行き先。
    pub fn completed(&mut self, id: u64) -> Option<Url> {
        self.pending.remove(&id).filter(|_| id == self.latest)
    }
}

/// 止まった側。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Shiki,
    /// 認証サーバー。
    Login,
}

/// 止まった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Status(u16),
    Unreachable,
    TimedOut,
    HostNotFound,
    Certificate,
}

impl Stop {
    /// 案内に出す文。URL は入れない（ログインの途中の値がクエリに載る）。
    pub fn message(self, side: Side) -> String {
        match side {
            Side::Shiki => match self {
                Self::Status(status) => {
                    format!("Shiki が応答できない状態です（エラー {status}）。")
                }
                Self::Unreachable => "Shiki が動いていないか、つなげない状態です。".to_owned(),
                Self::TimedOut => "Shiki から応答がありません。".to_owned(),
                Self::HostNotFound => "アドレスのサーバーが見つかりません。".to_owned(),
                Self::Certificate => {
                    "安全な接続を確かめられませんでした（証明書の問題）。".to_owned()
                }
            },
            Side::Login => {
                let detail = match self {
                    Self::Status(status) => format!("（エラー {status}）"),
                    Self::Unreachable => String::new(),
                    Self::TimedOut => "（応答がありません）".to_owned(),
                    Self::HostNotFound => "（サーバーが見つかりません）".to_owned(),
                    Self::Certificate => "（証明書の問題）".to_owned(),
                };
                format!("ログインの画面につながらない状態です{detail}。")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 何も変わっていない（取りやめなど）か、窓で開く先ではない。
    Ignore,
    /// サーバーが返した画面が出ている（4xx を含む）。
    Shown,
    Stopped {
        message: String,
        /// 「もう一度」で開く先。
        retry: Url,
    },
}

/// 止まったとみなすのは、つながらない・証明書のエラー・5xx だけ。
pub fn judge(policy: &Policy, report: &Report) -> Verdict {
    let url = &report.url;
    if !matches!(url.scheme(), "http" | "https") || policy.decide(url) != Decision::InApp {
        return Verdict::Ignore;
    }
    let server_error = report
        .status
        .filter(|status| (500..600).contains(status))
        .map(Stop::Status);
    let stop = match (report.cause, server_error) {
        (Some(Cause::Cancelled), _) | (Some(Cause::Aborted), None) => return Verdict::Ignore,
        (_, Some(stop)) => stop,
        // 中身の無い 4xx は、WebView2 が失敗として伝える。サーバーは答えている。
        _ if report
            .status
            .is_some_and(|status| (400..500).contains(&status)) =>
        {
            return Verdict::Shown
        }
        (None, None) => return Verdict::Shown,
        (Some(Cause::TimedOut), None) => Stop::TimedOut,
        (Some(Cause::HostNotFound), None) => Stop::HostNotFound,
        (Some(Cause::Certificate), None) => Stop::Certificate,
        (Some(Cause::Unreachable), None) => Stop::Unreachable,
    };
    let server = policy.server();
    let side = if server.is_same_origin(url) {
        Side::Shiki
    } else {
        Side::Login
    };
    let retry = if side == Side::Shiki && !single_use(url.path()) {
        url.clone()
    } else {
        server.login_url()
    };
    Verdict::Stopped {
        message: stop.message(side),
        retry,
    }
}

/// 1 回しか使えない値が付く Shiki の行き先。同じ URL は送り直さず、ログインを最初から始める。
/// 認証サーバーの画面の URL は、どれもこの扱いにする（呼ぶ側で分ける）。
fn single_use(path: &str) -> bool {
    path != "/auth/login" && (path.starts_with("/auth/") || path == "/apps/oauth/callback")
}

/// `COREWEBVIEW2_WEB_ERROR_STATUS` の値。番号が束縛と合うことは `load/webview2.rs` が確かめる。
#[cfg(any(windows, test))]
pub fn webview2_cause(status: i32) -> Cause {
    match status {
        // 証明書の名前違い・期限切れ・クライアント証明書・失効・不正。
        1..=5 => Cause::Certificate,
        7 => Cause::TimedOut,
        9 => Cause::Aborted,
        13 => Cause::HostNotFound,
        14 => Cause::Cancelled,
        _ => Cause::Unreachable,
    }
}

/// WKWebView が伝える `NSError` の種類と番号。
#[cfg(any(target_os = "macos", test))]
pub fn webkit_cause(domain: &str, code: isize) -> Cause {
    match (domain, code) {
        // 移動を取りやめた・ダウンロードに変わった・中身の無い応答・アプリが転送を断った、は WebKit の側の番号。
        ("WebKitErrorDomain", _) => Cause::Cancelled,
        // 取りやめと、認証の入力を本人がやめた。
        ("NSURLErrorDomain", -999 | -1012) => Cause::Cancelled,
        ("NSURLErrorDomain", -1001) => Cause::TimedOut,
        ("NSURLErrorDomain", -1003 | -1006) => Cause::HostNotFound,
        // TLS の失敗（-1200 台）と、安全でない接続の拒否（-1022）。
        ("NSURLErrorDomain", -1206..=-1200 | -1022) => Cause::Certificate,
        _ => Cause::Unreachable,
    }
}

#[cfg(test)]
mod tests {
    use shiki_desktop_policy::{LoginArea, ServerAddress};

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

    fn judged(url: &str, status: Option<u16>, cause: Option<Cause>) -> Verdict {
        let url = Url::parse(url).unwrap();
        judge(&policy(), &Report { url, status, cause })
    }

    fn retry_of(url: &str) -> String {
        match judged(url, Some(503), None) {
            Verdict::Stopped { retry, .. } => retry.into(),
            other => panic!("{url}: {other:?}"),
        }
    }

    const PAGE: &str = "https://shiki.example.com/chat/1?x=1";
    const LOGIN: &str = "https://shiki.example.com/auth/login";
    const ID: &str =
        "https://id.example.com/realms/shiki/login-actions/authenticate?session_code=s";

    #[test]
    fn only_server_errors_and_connection_failures_stop_a_window() {
        for status in [500, 501, 502, 503, 504, 599] {
            assert!(
                matches!(judged(PAGE, Some(status), None), Verdict::Stopped { .. }),
                "{status}"
            );
        }
        for status in [200, 204, 302, 400, 401, 403, 404, 407, 429, 499] {
            assert_eq!(judged(PAGE, Some(status), None), Verdict::Shown, "{status}");
        }
        // 中身の無い 4xx・5xx は、WebView2 が失敗としても伝える。
        assert_eq!(
            judged(PAGE, Some(404), Some(Cause::Unreachable)),
            Verdict::Shown
        );
        for cause in [Cause::Unreachable, Cause::Aborted] {
            assert!(matches!(
                judged(PAGE, Some(503), Some(cause)),
                Verdict::Stopped { .. }
            ));
        }
        for cause in [
            Cause::Unreachable,
            Cause::TimedOut,
            Cause::HostNotFound,
            Cause::Certificate,
        ] {
            assert!(
                matches!(judged(PAGE, None, Some(cause)), Verdict::Stopped { .. }),
                "{cause:?}"
            );
            // 途中で切れた。
            assert!(matches!(
                judged(PAGE, Some(200), Some(cause)),
                Verdict::Stopped { .. }
            ));
        }
        for (status, cause) in [
            (None, Cause::Cancelled),
            (Some(200), Cause::Cancelled),
            (Some(503), Cause::Cancelled),
            (None, Cause::Aborted),
            (Some(200), Cause::Aborted),
        ] {
            assert_eq!(judged(PAGE, status, Some(cause)), Verdict::Ignore);
        }
    }

    #[test]
    fn places_outside_the_window_are_not_judged() {
        for url in [
            "about:blank",
            "blob:https://shiki.example.com/6f1c",
            "https://example.com/",
            "https://id.example.com/admin/",
        ] {
            assert_eq!(judged(url, Some(503), None), Verdict::Ignore, "{url}");
        }
    }

    #[test]
    fn a_page_is_retried_where_it_stopped() {
        assert_eq!(retry_of(PAGE), PAGE);
        assert_eq!(retry_of(LOGIN), LOGIN);
        assert_eq!(
            retry_of("https://shiki.example.com/settings/security?action=otp&status=success"),
            "https://shiki.example.com/settings/security?action=otp&status=success"
        );
    }

    #[test]
    fn addresses_with_single_use_values_restart_the_login() {
        for url in [
            "https://shiki.example.com/auth/callback?code=c&state=s",
            "https://shiki.example.com/auth/action?action=password",
            "https://shiki.example.com/auth/logout",
            "https://shiki.example.com/apps/oauth/callback?code=c",
            "https://id.example.com/realms/shiki/protocol/openid-connect/auth?state=s",
            ID,
        ] {
            assert_eq!(retry_of(url), LOGIN, "{url}");
        }
    }

    #[test]
    fn the_message_says_which_side_stopped_without_the_address() {
        let message = |url, status, cause| match judged(url, status, cause) {
            Verdict::Stopped { message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(message(PAGE, Some(503), None).contains("エラー 503"));
        assert!(message(PAGE, None, Some(Cause::Unreachable)).contains("動いていない"));
        assert!(message(PAGE, None, Some(Cause::Certificate)).contains("証明書"));
        for (status, cause) in [
            (Some(502), None),
            (None, Some(Cause::Unreachable)),
            (None, Some(Cause::TimedOut)),
            (None, Some(Cause::HostNotFound)),
            (None, Some(Cause::Certificate)),
        ] {
            let message = message(ID, status, cause);
            assert!(
                message.contains("ログインの画面につながらない"),
                "{message}"
            );
            assert!(!message.contains("session_code"), "{message}");
            assert!(!message.contains("example.com"), "{message}");
        }
    }

    #[test]
    fn certificate_messages_do_not_break_inside_a_word() {
        // 案内の窓の既定の幅では、文末の「（…エラー）。」が「エラ」と「ー）。」に折れる。
        for side in [Side::Shiki, Side::Login] {
            let message = Stop::Certificate.message(side);
            assert!(message.contains("証明書"), "{message}");
            assert!(!message.contains("エラー）"), "{message}");
        }
    }

    #[test]
    fn a_replaced_navigation_is_not_reported() {
        let url = |path: &str| Url::parse(PAGE).unwrap().join(path).unwrap();
        let mut navigations = Navigations::default();
        // 前の移動（5xx の画面を読んでいる途中など）が、後の移動の始まった後で終わる。
        navigations.started(7, Some(url("/old")));
        navigations.started(8, Some(url("/new")));
        assert_eq!(navigations.completed(7), None);
        assert_eq!(navigations.completed(8), Some(url("/new")));
        // 転送は同じ番号で、行き先が替わる。
        navigations.started(9, Some(url("/auth/login")));
        navigations.started(9, Some(url("/auth/callback")));
        assert_eq!(navigations.completed(9), Some(url("/auth/callback")));
        // アプリが断った移動は、前の画面を置き換えない。
        navigations.started(10, Some(url("/slow")));
        navigations.started(11, None);
        assert_eq!(navigations.completed(11), None);
        assert_eq!(navigations.completed(10), Some(url("/slow")));
        // 途中の転送を断った移動も、知らせない。
        navigations.started(12, Some(url("/leave")));
        navigations.started(12, None);
        assert_eq!(navigations.completed(12), None);
    }

    #[test]
    fn webview2_errors_are_told_apart() {
        for status in 1..=5 {
            assert_eq!(webview2_cause(status), Cause::Certificate);
        }
        for status in [0, 6, 8, 10, 11, 12, 15, 16, 17, 18] {
            assert_eq!(webview2_cause(status), Cause::Unreachable, "{status}");
        }
        assert_eq!(webview2_cause(7), Cause::TimedOut);
        assert_eq!(webview2_cause(9), Cause::Aborted);
        assert_eq!(webview2_cause(13), Cause::HostNotFound);
        assert_eq!(webview2_cause(14), Cause::Cancelled);
    }

    #[test]
    fn webkit_errors_are_told_apart() {
        for (domain, code, cause) in [
            ("NSURLErrorDomain", -999, Cause::Cancelled),
            ("NSURLErrorDomain", -1012, Cause::Cancelled),
            ("WebKitErrorDomain", 102, Cause::Cancelled),
            ("NSURLErrorDomain", -1001, Cause::TimedOut),
            ("NSURLErrorDomain", -1003, Cause::HostNotFound),
            ("NSURLErrorDomain", -1004, Cause::Unreachable),
            ("NSURLErrorDomain", -1005, Cause::Unreachable),
            ("NSURLErrorDomain", -1009, Cause::Unreachable),
            ("NSURLErrorDomain", -1200, Cause::Certificate),
            ("NSURLErrorDomain", -1202, Cause::Certificate),
            ("NSPOSIXErrorDomain", 54, Cause::Unreachable),
        ] {
            assert_eq!(webkit_cause(domain, code), cause, "{domain} {code}");
        }
    }
}
