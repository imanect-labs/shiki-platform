use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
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
    stopped: AtomicBool,
    unavailable: AtomicBool,
    slow_failure: AtomicBool,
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

    /// 次の 1 回の接続の確認（`/auth/login`）だけ、遅れて 503 を返す。
    pub fn fail_next_check_slowly(&self) {
        self.shared.slow_failure.store(true, Ordering::SeqCst);
    }

    /// 上の 1 回が始まったか。
    pub fn slow_check_started(&self) -> bool {
        !self.shared.slow_failure.load(Ordering::SeqCst)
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

    /// 受けた要求のパス（クエリなし）。
    pub fn hits(&self) -> Vec<String> {
        self.shared.hits.lock().unwrap().clone()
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
        if path != "/favicon.ico" {
            state.hits.lock().unwrap().push(path.to_owned());
            state.requests.lock().unwrap().push(head);
        }
        let response = respond(port, kind, state, path, query, &body);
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

fn respond(port: u16, kind: &Kind, state: &Shared, path: &str, query: &str, body: &str) -> String {
    let origin = format!("http://127.0.0.1:{port}");
    let slow_failure = path == "/auth/login" && state.slow_failure.swap(false, Ordering::SeqCst);
    if slow_failure {
        std::thread::sleep(Duration::from_secs(4));
    }
    if slow_failure || state.unavailable.load(Ordering::SeqCst) {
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
