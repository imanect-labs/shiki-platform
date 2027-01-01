use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::wait_for;

/// 設定した Shiki・その認証サーバー・関係のないサイト。
pub struct World {
    pub shiki: Site,
    pub login: Site,
    pub other: Site,
}

impl World {
    pub fn new() -> Self {
        let other = Site::start(0, Kind::Other);
        let login = Site::start(0, Kind::Login);
        let shiki = Site::start(
            0,
            Kind::Shiki {
                login: login.origin(),
                other: other.origin(),
            },
        );
        Self {
            shiki,
            login,
            other,
        }
    }
}

#[derive(Clone)]
enum Kind {
    Shiki { login: String, other: String },
    Login,
    Other,
}

#[derive(Default)]
struct Shared {
    hits: Mutex<Vec<String>>,
    requests: Mutex<Vec<String>>,
    reports: Mutex<HashMap<String, Value>>,
    commands: Mutex<Vec<String>>,
    home: Mutex<Option<String>>,
    page_events: Mutex<Vec<Value>>,
    /// `/now` に届いた数と、最後の 1 つ。
    page_now: Mutex<(usize, Value)>,
    stopped: AtomicBool,
    unavailable: AtomicBool,
    login_down: AtomicBool,
    pages_down: AtomicBool,
    holding: AtomicBool,
    held: Mutex<Vec<(String, Sender<bool>)>>,
    checks: Mutex<Vec<String>>,
}

pub struct Site {
    port: u16,
    shared: Arc<Shared>,
}

impl Site {
    fn start(port: u16, kind: Kind) -> Self {
        // 止めた直後に同じ番号で立て直すことがある。
        let mut listener = None;
        wait_for("待ち受けの開始", || {
            listener = TcpListener::bind(("127.0.0.1", port)).ok();
            listener.is_some()
        });
        let listener = listener.unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        std::thread::spawn(move || {
            while !state.stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (kind, state) = (kind.clone(), state.clone());
                        std::thread::spawn(move || serve(stream, port, &kind, &state));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Self { port, shared }
    }

    pub fn shiki_on(port: u16, login: &Site) -> Self {
        Self::start(
            port,
            Kind::Shiki {
                login: login.origin(),
                other: String::new(),
            },
        )
    }

    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        wait_for("サーバーが止まる", || {
            TcpStream::connect(("127.0.0.1", self.port)).is_err()
        });
    }

    /// 手前のプロキシだけが生きていて、何を聞いても 503 を返す状態にする。
    pub fn set_unavailable(&self, unavailable: bool) {
        self.shared.unavailable.store(unavailable, Ordering::SeqCst);
    }

    /// 画面は返せるが、ログインの入口だけが 503 を返す状態にする。
    pub fn set_login_down(&self, down: bool) {
        self.shared.login_down.store(down, Ordering::SeqCst);
    }

    /// ログインの入口は動いているが、画面は 503 を返す状態にする。
    pub fn set_pages_down(&self, down: bool) {
        self.shared.pages_down.store(down, Ordering::SeqCst);
    }

    /// アプリ自身が出す接続の確認を、`answer` するまで待たせる。
    pub fn hold_checks(&self, holding: bool) {
        self.shared.holding.store(holding, Ordering::SeqCst);
    }

    /// 待たせている（待たせた）確認のうち、`path` 宛ての `nth` 番目が来るのを待ち、通し番号を返す。
    pub fn wait_check(&self, path: &str, nth: usize) -> usize {
        let mut found = None;
        wait_for(&format!("{path} の {} 番目の確認", nth + 1), || {
            let held = self.shared.held.lock().unwrap();
            let mut matching = held.iter().enumerate().filter(|(_, (p, _))| p == path);
            found = matching.nth(nth).map(|(index, _)| index);
            found.is_some()
        });
        found.unwrap()
    }

    /// 待たせている確認に、ふつうの応答（`true`）か 503（`false`）を返す。
    pub fn answer(&self, index: usize, ok: bool) {
        // アプリが待つのをやめていたら、届かなくてよい。
        self.shared.held.lock().unwrap()[index].1.send(ok).ok();
    }

    /// 待たせているものすべてに、ふつうの応答を返す。
    pub fn answer_all(&self) {
        for (_, sender) in self.shared.held.lock().unwrap().iter() {
            sender.send(true).ok();
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin())
    }

    pub fn set_commands(&self, commands: &[String]) {
        *self.shared.commands.lock().unwrap() = commands.to_vec();
    }

    /// 最初の画面（`/`）の中身を決める。
    pub fn set_home(&self, html: &str) {
        *self.shared.home.lock().unwrap() = Some(html.to_owned());
    }

    /// 画面が `/event` に送ってきた出来事を、画面で起きた順（`seq`）に返す。
    pub fn page_events(&self) -> Vec<Value> {
        let mut events = self.shared.page_events.lock().unwrap().clone();
        events.sort_by_key(|event| event["seq"].as_u64());
        events
    }

    /// 画面が `/now` に送ってきた、いまの様子の数。
    pub fn page_now_count(&self) -> usize {
        self.shared.page_now.lock().unwrap().0
    }

    /// `seen`（ある時点の `page_now_count`）より後に測った、いちばん新しい様子。
    ///
    /// 1 つ目は、その時点より前に測って、届く途中だったかもしれない。画面は前の分が届いてから次を測るので、2 つ目からを使う。
    pub fn page_now_after(&self, seen: usize) -> Option<Value> {
        let now = self.shared.page_now.lock().unwrap();
        (now.0 >= seen + 2).then(|| now.1.clone())
    }

    /// 受けた要求のパス（クエリなし）。
    pub fn hits(&self) -> Vec<String> {
        self.shared.hits.lock().unwrap().clone()
    }

    /// アプリ自身が出した確認のうち、`path` 宛ての数。
    pub fn checks(&self, path: &str) -> usize {
        let checks = self.shared.checks.lock().unwrap();
        checks.iter().filter(|check| *check == path).count()
    }

    /// 受けた要求そのまま（1 行目とヘッダ）。
    pub fn requests(&self) -> Vec<String> {
        self.shared.requests.lock().unwrap().clone()
    }

    pub fn wait_hit(&self, path: &str) {
        wait_for(&format!("{path} への要求"), || {
            self.hits().iter().any(|hit| hit == path)
        });
    }

    pub fn wait_report(&self, page: &str) -> Value {
        let mut report = None;
        wait_for(&format!("{page} の報告"), || {
            report = self.shared.reports.lock().unwrap().get(page).cloned();
            report.is_some()
        });
        report.unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
    }
}

fn serve(stream: TcpStream, port: u16, kind: &Kind, state: &Shared) {
    // ブラウザは使わない接続を先に張ることがある。相手が黙って切っても、テストの失敗ではない。
    if let Some((target, head, body)) = read_request(&stream) {
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        // アプリ自身の確認は User-Agent を付けない。画面の要求とは分けて数える。
        let from_app = !head.to_ascii_lowercase().contains("| user-agent:");
        if from_app {
            state.checks.lock().unwrap().push(path.to_owned());
        }
        let refused = from_app && state.holding.load(Ordering::SeqCst) && {
            let (sender, receiver) = channel();
            state.held.lock().unwrap().push((path.to_owned(), sender));
            !receiver
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or(false)
        };
        if path != "/favicon.ico" && !from_app {
            state.hits.lock().unwrap().push(path.to_owned());
            state.requests.lock().unwrap().push(head);
        }
        let response = respond(port, kind, state, path, query, &body, refused);
        (&stream).write_all(response.as_bytes()).ok();
    }
}

fn read_request(stream: &TcpStream) -> Option<(String, String, String)> {
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.split(' ').nth(1)?.to_owned();
    let mut head = line.trim().to_owned();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            break;
        }
        head = format!("{head} | {}", header.trim());
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((target, head, String::from_utf8(body).ok()?))
}

#[allow(clippy::too_many_arguments)]
fn respond(
    port: u16,
    kind: &Kind,
    state: &Shared,
    path: &str,
    query: &str,
    body: &str,
    refused: bool,
) -> String {
    let origin = format!("http://127.0.0.1:{port}");
    let login_down = path == "/auth/login" && state.login_down.load(Ordering::SeqCst);
    let page_down = path != "/auth/login" && state.pages_down.load(Ordering::SeqCst);
    if refused || login_down || page_down || state.unavailable.load(Ordering::SeqCst) {
        return "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_owned();
    }
    match (kind, path) {
        (Kind::Shiki { login, .. }, "/auth/login") => redirect(&format!(
            "{login}/realms/shiki/protocol/openid-connect/auth?response_type=code\
             &redirect_uri={origin}/auth/callback"
        )),
        (Kind::Login, "/realms/shiki/protocol/openid-connect/auth") => {
            let callback = query.split("redirect_uri=").nth(1).unwrap();
            page(&format!(
                "<script>location.href = '{callback}?code=1'</script>"
            ))
        }
        (Kind::Shiki { .. }, "/auth/callback") => redirect("/home"),
        (_, "/redirect" | "/realms/shiki/redirect") => redirect(query.trim_start_matches("to=")),
        (Kind::Shiki { .. }, "/commands") => {
            json(&serde_json::to_string(&*state.commands.lock().unwrap()).unwrap())
        }
        (Kind::Shiki { .. }, "/report") => {
            let name = query.trim_start_matches("page=").to_owned();
            let report = serde_json::from_str(body).unwrap();
            state.reports.lock().unwrap().insert(name, report);
            json("{}")
        }
        (Kind::Shiki { .. }, "/now") => {
            let report: Value = serde_json::from_str(body).unwrap();
            let mut now = state.page_now.lock().unwrap();
            // 画面は、返事が失われると同じものを送り直す。
            if now.1["seq"] != report["seq"] {
                *now = (now.0 + 1, report);
            }
            json("{}")
        }
        (Kind::Shiki { .. }, "/event") => {
            let event: Value = serde_json::from_str(body).unwrap();
            let mut events = state.page_events.lock().unwrap();
            if !events.iter().any(|known| known["seq"] == event["seq"]) {
                events.push(event);
            }
            json("{}")
        }
        (Kind::Shiki { .. }, "/") => page(
            state
                .home
                .lock()
                .unwrap()
                .as_deref()
                .unwrap_or("<h1>ok</h1>"),
        ),
        (Kind::Shiki { .. }, "/approvals") => page("<h1>承認待ち（テスト用の画面）</h1>"),
        (_, "/ipc" | "/realms/shiki/ipc") => page(&format!("<script>{IPC}</script>")),
        (Kind::Shiki { other, .. }, "/frames") => page(&format!(
            "<iframe src='/ipc?page=same-origin-frame&to={origin}'></iframe>\
             <iframe src='{other}/ipc?page=other-origin-frame&to={origin}'></iframe>"
        )),
        (_, "/attachment") => "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
             Content-Length: 4\r\nContent-Disposition: attachment; filename=\"file.bin\"\r\n\
             Connection: close\r\n\r\ndata"
            .to_owned(),
        (Kind::Shiki { other, .. }, "/attachment-frame") => {
            page(&format!("<iframe src='{other}/attachment'></iframe>"))
        }
        (_, "/opener") => page("<script>window.opener.postMessage('hello', '*')</script>"),
        (Kind::Other, _) | (Kind::Login, "/admin/") => page("<script>fetch('/ran')</script>"),
        _ => page("<h1>ok</h1>"),
    }
}

/// すべてのコマンドを呼び、結果を Shiki 役のサーバーに報告する。
const IPC: &str = r"
(async () => {
  const query = new URLSearchParams(location.search);
  // 報告先は Shiki 役。別の origin から来た画面には、開いた側（opener・親・直前の画面）が教える。
  const home = query.get('to') ?? (document.referrer ? new URL(document.referrer).origin : location.origin);
  const names = await (await fetch(home + '/commands')).json();
  const call = window.__TAURI_INTERNALS__?.invoke;
  const results = {};
  const within = (promise) => Promise.race([
    Promise.resolve(promise).then((v) => 'resolved: ' + JSON.stringify(v), (e) => 'rejected: ' + (e?.message ?? JSON.stringify(e))),
    new Promise((r) => setTimeout(() => r('no answer'), 10000)),
  ]);
  await Promise.all(names.map(async (name) => {
    results[name] = call ? await within(call(name, { address: location.origin })) : 'no bridge';
  }));
  // 呼び出しの口を通さず、IPC の住所へ直接送る。
  const raw = navigator.userAgent.includes('Windows') ? 'http://ipc.localhost/connect' : 'ipc://localhost/connect';
  results['raw request'] = await within(fetch(raw, { method: 'POST', body: '{}' }).then(async (r) => {
    if (!r.ok || r.headers.get('Tauri-Response') !== 'ok') throw new Error(r.status + ' ' + await r.text());
    return r.status;
  }));
  await fetch(home + '/report?page=' + query.get('page'), { method: 'POST', body: JSON.stringify(results) });
})();
";

fn redirect(to: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn page(body: &str) -> String {
    let html = format!("<!doctype html><meta charset=utf-8><title>テスト</title><body>{body}");
    ok("text/html; charset=utf-8", &html)
}

fn json(body: &str) -> String {
    ok("application/json", body)
}

fn ok(kind: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nReferrer-Policy: origin\r\nCache-Control: no-store\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}
