use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use super::wait_for;

/// 起動中のアプリ。設定・Cookie は使い捨てのフォルダに置く。
pub struct App {
    process: Child,
    dir: PathBuf,
    next: Cell<u32>,
}

impl App {
    /// `address` を渡すと、前にそのアドレスを入れた人として起動する。
    pub fn start(address: Option<&str>) -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("shiki-desktop-{}-{number}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        if let Some(address) = address {
            fs::write(
                dir.join("settings.json"),
                json!({ "address": address }).to_string(),
            )
            .unwrap();
        }
        Self::start_in(dir)
    }

    pub fn start_in(dir: PathBuf) -> Self {
        Self::start_with(dir, &[])
    }

    pub fn start_with(dir: PathBuf, arguments: &[&str]) -> Self {
        Self::own(launch(&dir, arguments), dir)
    }

    /// 設定の読み込みが遅い PC の代わりに、起動の準備を `wait` だけ止めて始める。
    pub fn start_slowly(dir: PathBuf, arguments: &[&str], wait: Duration) -> Self {
        let mut command = launch(&dir, arguments);
        command.env("SHIKI_DESKTOP_E2E_SLOW_START", wait.as_millis().to_string());
        Self::own(command, dir)
    }

    /// 窓を作れない PC の代わり。画面を開けないアプリを起動する。
    pub fn start_without_windows(dir: PathBuf) -> Self {
        let mut command = launch(&dir, &[]);
        command.env("SHIKI_DESKTOP_E2E_NO_WINDOW", "1");
        Self::own(command, dir)
    }

    /// 自分から終わるのを待ち、終わり方の番号を返す。
    pub fn wait_exit(&mut self) -> Option<i32> {
        wait_for("アプリの終了", || !self.is_running());
        self.process.wait().unwrap().code()
    }

    fn own(mut command: Command, dir: PathBuf) -> Self {
        // 前に動かしたときのやり取りを消す。
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("command-") || name.starts_with("result") {
                fs::remove_file(path).unwrap();
            }
        }
        let process = command.spawn().unwrap();
        Self {
            process,
            dir,
            next: Cell::new(1),
        }
    }

    /// 動いているあいだに、もう一度起動する。2 つ目が自分から終わるのを待つ。
    pub fn start_again(&self, arguments: &[&str]) {
        let mut second = launch(&self.dir, arguments).spawn().unwrap();
        wait_for("2 つ目が終わる", || {
            second.try_wait().unwrap().is_some()
        });
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn id(&self) -> u32 {
        self.process.id()
    }

    pub fn is_running(&mut self) -> bool {
        self.process.try_wait().unwrap().is_none()
    }

    pub fn menu(&self, id: &str) {
        self.command(json!({ "menu": { "id": id } }));
    }

    pub fn close(&self, window: &str) {
        self.command(json!({ "close": { "window": window } }));
    }

    pub fn look(&self, window: &str) -> Value {
        self.command(json!({ "look": { "window": window } }))
    }

    pub fn wait_look(&self, window: &str, key: &str, value: bool) {
        wait_for(&format!("{window} の {key} が {value}"), || {
            self.look(window)[key] == value
        });
    }

    pub fn windows(&self) -> Vec<String> {
        let value = self.command(json!("windows"));
        value.as_object().unwrap().keys().cloned().collect()
    }

    /// 終わるのを待ち、同じ設定で起動し直せるようにフォルダを返す。
    pub fn stop(mut self) -> PathBuf {
        // 終わるのが先で、答えは返らないことがある。
        self.send(&json!("exit"));
        wait_for("アプリの終了", || {
            self.process.try_wait().unwrap().is_some()
        });
        self.dir.clone()
    }

    /// 答えを待たずに頼み、答えの置き場所を返す。
    pub fn send(&self, command: &Value) -> PathBuf {
        let number = self.next.replace(self.next.get() + 1);
        let partial = self.dir.join("command.partial");
        fs::write(&partial, command.to_string()).unwrap();
        fs::rename(&partial, self.dir.join(format!("command-{number}.json"))).unwrap();
        self.dir.join(format!("result-{number}.json"))
    }

    fn try_command(&self, command: &Value) -> Result<Value, String> {
        let path = self.send(command);
        wait_for(&format!("{command} の結果"), || path.exists());
        let result: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        match result.get("error") {
            Some(error) => Err(error.to_string()),
            None => Ok(result["value"].clone()),
        }
    }

    pub fn command(&self, command: Value) -> Value {
        self.try_command(&command).unwrap()
    }

    fn try_eval(&self, window: &str, js: &str) -> Result<Value, String> {
        self.try_command(&json!({ "eval": { "window": window, "js": js } }))
    }

    /// 窓で JavaScript を動かす。
    pub fn eval(&self, window: &str, js: &str) -> Value {
        self.try_eval(window, js).unwrap()
    }

    /// 画面の移動を起こす。移動すると答えが返らないことがあるので、答えてから動かす。
    pub fn act(&self, window: &str, js: &str) {
        self.eval(window, &format!("setTimeout(() => {{ {js} }}, 100); 1"));
    }

    pub fn url(&self, window: &str) -> String {
        self.command(json!("windows"))[window]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    pub fn wait_url(&self, window: &str, url: &str) {
        wait_for(&format!("{window} が {url} になる"), || {
            self.url(window) == url
        });
    }

    /// 同じサイトの中で移動し、読み込みが終わるのを待つ。
    pub fn go(&self, window: &str, path: &str) {
        // 前の移動がまだ始まったばかりだと、消える側の画面（about:blank）で動いてしまう。
        wait_for("いまの画面の読み込み", || {
            self.try_eval(window, "document.readyState + location.protocol")
                == Ok(json!("completehttp:"))
        });
        self.act(window, &format!("location.href = '{path}'"));
        wait_for(&format!("{path} の読み込み"), || {
            self.try_eval(
                window,
                "document.readyState + location.pathname + location.search",
            ) == Ok(json!(format!("complete{path}")))
        });
    }

    /// 同梱画面の要素（id）に、見える文として `text` が出るのを待つ。
    pub fn wait_text(&self, id: &str, text: &str) {
        let js = format!(
            // 隠れている要素の innerText は中の文字をそのまま返すので、見えていることを先に確かめる。
            "(() => {{ const e = document.getElementById('{id}'); \
             return e?.offsetParent ? e.innerText : ''; }})()"
        );
        wait_for(&format!("#{id} の「{text}」"), || {
            self.try_eval("setup", &js)
                .is_ok_and(|value| value.as_str().is_some_and(|shown| shown.contains(text)))
        });
    }

    /// アプリの中で保存されたファイル。
    #[cfg(not(windows))]
    pub fn downloads(&self) -> Vec<String> {
        fs::read_dir(self.dir.join("downloads"))
            .map(|files| {
                files
                    .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn events(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn wait_event(&self, event: &str) {
        wait_for(&format!("記録「{event}」"), || {
            self.events().iter().any(|e| e == event)
        });
    }
}

fn launch(dir: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shiki-desktop"));
    command
        .args(arguments)
        .env("SHIKI_DESKTOP_E2E_DIR", dir)
        // 作業環境のプロキシを通さず、localhost へ直接つなぐ。
        .env("NO_PROXY", "127.0.0.1,localhost");
    command
}

impl Drop for App {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("プロセス: {:?}", self.process.try_wait());
            // 落ちた理由を CI の記録から追えるよう、最後の様子を残す。
            let answer = self.send(&json!("windows"));
            std::thread::sleep(Duration::from_secs(2));
            let windows = fs::read_to_string(answer).unwrap_or("答えない".to_owned());
            if cfg!(target_os = "macos") {
                // 主スレッドがどこで止まっているか。
                let sample = Command::new("sample")
                    .args([&self.process.id().to_string(), "1"])
                    .output();
                let sample = sample.map(|o| {
                    eprintln!("{}", String::from_utf8_lossy(&o.stderr));
                    String::from_utf8_lossy(&o.stdout).into_owned()
                });
                let sample = sample.unwrap_or_default();
                let lines: Vec<_> = sample
                    .lines()
                    .skip_while(|l| !l.contains("Thread_"))
                    .collect();
                eprintln!("{}", lines[..lines.len().min(60)].join("\n"));
            }
            eprintln!("最後の様子: {windows}\n{}", self.events().join("\n"));
        }
        // すでに終わっていれば失敗してよい。
        self.process.kill().ok();
        self.process.wait().ok();
    }
}
