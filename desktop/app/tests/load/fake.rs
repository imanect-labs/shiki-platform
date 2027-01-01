//! 読み込みの失敗を起こす、偽の Shiki と認証サーバー。パスごとに止め・待たせ、画面の要求をクエリごと数える。

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::support::wait_for;

const AUTHORIZE: &str = "/realms/shiki/protocol/openid-connect/auth";

/// 設定した Shiki と、その認証サーバー。
pub struct World {
    pub shiki: Fake,
    pub login: Fake,
}

impl World {
    pub fn new() -> Self {
        let login = Fake::start(None);
        // 認証サーバーの画面は、ここが答えるまで戻らない。戻る前に Shiki を止められるようにする。
        login.hold("/go");
        let shiki = Fake::start(Some(login.origin()));
        Self { shiki, login }
    }
}

struct Held {
    path: String,
    answer: Sender<bool>,
}

#[derive(Default)]
struct Shared {
    /// 画面が送った要求（パスとクエリ）。
    hits: Mutex<Vec<String>>,
    /// アプリ自身が送った要求（User-Agent を付けない）。
    from_app: Mutex<Vec<String>>,
    /// 503 を返すパス。`*` はすべて。
    down: Mutex<Vec<String>>,
    holding: Mutex<Vec<String>>,
    held: Mutex<Vec<Held>>,
    codes: AtomicU32,
}

pub struct Fake {
    port: u16,
    shared: Arc<Shared>,
}

impl Fake {
    /// `login` を渡すと Shiki、渡さなければ認証サーバー。
    fn start(login: Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        // テストのプロセスが終わるまで受け続ける。
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (login, state) = (login.clone(), state.clone());
                std::thread::spawn(move || serve(&stream, port, login.as_deref(), &state));
            }
        });
        Self { port, shared }
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin())
    }

    pub fn set_down(&self, paths: &[&str]) {
        *self.shared.down.lock().unwrap() = paths.iter().map(|&p| p.to_owned()).collect();
    }

    /// `path` への要求を、`answer` するまで待たせる。
    pub fn hold(&self, path: &str) {
        self.shared.holding.lock().unwrap().push(path.to_owned());
    }

    pub fn unhold(&self, path: &str) {
        self.shared.holding.lock().unwrap().retain(|p| p != path);
    }

    /// 待たせた要求のうち、`path` 宛ての `nth` 番目が来るのを待ち、通し番号を返す。
    pub fn wait_held(&self, path: &str, nth: usize) -> usize {
        let mut found = None;
        wait_for(&format!("{path} の {} 番目の要求", nth + 1), || {
            let held = self.shared.held.lock().unwrap();
            let mut matching = held.iter().enumerate().filter(|(_, h)| h.path == path);
            found = matching.nth(nth).map(|(index, _)| index);
            found.is_some()
        });
        found.unwrap()
    }

    /// 待たせた要求に、ふつうの応答（`true`）か 503（`false`）を返す。
    pub fn answer(&self, index: usize, ok: bool) {
        // 相手が待つのをやめていたら、届かなくてよい。
        self.shared.held.lock().unwrap()[index].answer.send(ok).ok();
    }

    pub fn answer_all(&self) {
        for held in self.shared.held.lock().unwrap().iter() {
            held.answer.send(true).ok();
        }
    }

    pub fn hits(&self) -> Vec<String> {
        self.shared.hits.lock().unwrap().clone()
    }

    /// 画面が `path` を読んだ回数（クエリは問わない）。
    pub fn count(&self, path: &str) -> usize {
        let hits = self.hits();
        hits.iter().filter(|hit| path_of(hit) == path).count()
    }

    pub fn app_requests(&self) -> Vec<String> {
        self.shared.from_app.lock().unwrap().clone()
    }
}

fn path_of(target: &str) -> &str {
    target.split('?').next().unwrap_or(target)
}

/// 要求の行き先と、User-Agent があるか。
fn read(stream: &TcpStream) -> Option<(String, bool)> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.split(' ').nth(1)?.to_owned();
    let mut browser = false;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            return Some((target, browser));
        }
        browser |= header.to_ascii_lowercase().starts_with("user-agent:");
    }
}

fn serve(mut stream: &TcpStream, port: u16, login: Option<&str>, state: &Shared) {
    // ブラウザは使わない接続を先に張ることがある。
    let Some((target, browser)) = read(stream) else {
        return;
    };
    let path = path_of(&target).to_owned();
    let query = target.split_once('?').map_or("", |(_, query)| query);
    if path != "/favicon.ico" {
        let list = if browser {
            &state.hits
        } else {
            &state.from_app
        };
        list.lock().unwrap().push(target.clone());
    }
    let mut refused = false;
    if state.holding.lock().unwrap().contains(&path) {
        let (answer, answered) = channel();
        state.held.lock().unwrap().push(Held {
            path: path.clone(),
            answer,
        });
        refused = !answered
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or(false);
    }
    let down = state.down.lock().unwrap();
    refused |= down.iter().any(|d| d == "*" || *d == path);
    drop(down);
    let response = if refused {
        respond(
            "503 Service Unavailable",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<h1>down</h1>",
        )
    } else {
        route(port, login, state, &path, query)
    };
    // 取りやめた要求には届かない。
    stream.write_all(response.as_bytes()).ok();
}

fn route(port: u16, login: Option<&str>, state: &Shared, path: &str, query: &str) -> String {
    let origin = format!("http://127.0.0.1:{port}");
    let Some(login) = login else {
        if path != AUTHORIZE {
            return page("ok");
        }
        // 戻り先の値は、そのたびに変える。
        let number = state.codes.fetch_add(1, Ordering::SeqCst);
        let back = query.split("redirect_uri=").nth(1).unwrap_or_default();
        let callback = format!("{back}?code=c{number}&state=s{number}");
        return page(&format!(
            "<script>fetch('/go').then((r) => {{ if (r.ok) location.href = '{callback}' }})</script>"
        ));
    };
    let authorize =
        format!("{login}{AUTHORIZE}?response_type=code&redirect_uri={origin}/auth/callback");
    match path {
        "/auth/login" | "/auth/action" => redirect(&authorize),
        "/auth/callback" => redirect("/home"),
        "/leave" => redirect("https://example.invalid/redirected"),
        // 中身の無いエラーの応答は、Chromium 系では自前のエラー画面になるので、中身を付ける。
        "/missing" => respond(
            "404 Not Found",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<h1>not found</h1>",
        ),
        "/empty" => "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned(),
        "/file" => respond(
            "200 OK",
            "Content-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=\"file.bin\"\r\n",
            "data",
        ),
        "/parts" => page(
            "<iframe src='/part-frame'></iframe><img src='/part-image'>\
                 <script>fetch('/part-fetch')</script>",
        ),
        _ => page("<h1>ok</h1><textarea></textarea>"),
    }
}

fn redirect(to: &str) -> String {
    respond("302 Found", &format!("Location: {to}\r\n"), "")
}

fn page(body: &str) -> String {
    let html = format!("<!doctype html><meta charset=utf-8><title>テスト</title><body>{body}");
    respond(
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\n",
        &html,
    )
}

fn respond(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nCache-Control: no-store\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}
