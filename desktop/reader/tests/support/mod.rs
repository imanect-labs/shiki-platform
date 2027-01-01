//! 試験用の画面を別のプロセスで開き、その窓を探す。測定（examples/measure.rs）でも使う。
#![allow(dead_code)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use shiki_desktop_reader::Window;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
};

#[path = "../../fixtures/mute.rs"]
pub mod mute;
#[path = "../../fixtures/web.rs"]
pub mod web;
#[path = "../../fixtures/win32.rs"]
pub mod win32;

/// 開いた画面。捨てると閉じる。
pub struct App {
    pub process: Child,
    pub hwnd: isize,
}

impl App {
    pub fn window(&self) -> Window {
        Window::from_hwnd(self.hwnd)
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn open(command: &mut Command) -> Self {
        let process = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = process.id();
        let mut app = Self { process, hwnd: 0 };
        app.hwnd = wait("試験用の画面", || find(|owner, _| owner == pid));
        app
    }

    pub fn wpf(arguments: &[&str]) -> Self {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/wpf.ps1");
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-STA"]);
        command.args(["-File", script]).args(arguments);
        // 自分のコンソールの窓を開かせない（CREATE_NO_WINDOW）。
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        Self::open(&mut command)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // すでに終わっていれば失敗してよい。
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

pub fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(Instant::now() < end, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 題名のある、見えている窓のうち、（プロセスの番号, クラス）が合うもの。
pub fn find(mut wanted: impl FnMut(u32, &str) -> bool) -> Option<isize> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<HWND>) };
        out.push(hwnd);
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) }.unwrap();
    all.into_iter()
        .filter(|hwnd| unsafe {
            IsWindowVisible(*hwnd).as_bool() && GetWindowTextLengthW(*hwnd) > 0
        })
        .find(|hwnd| {
            let mut pid = 0;
            let mut class = [0; 256];
            let length = unsafe {
                GetWindowThreadProcessId(*hwnd, Some(&raw mut pid));
                GetClassNameW(*hwnd, &mut class)
            };
            wanted(pid, &String::from_utf16_lossy(&class[..length as usize]))
        })
        .map(|hwnd| hwnd.0 as isize)
}
