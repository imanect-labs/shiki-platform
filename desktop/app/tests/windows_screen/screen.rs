//! 本物の画面を、人と同じ入り口（キー入力・マウス・見た目）から扱う道具。
//!
//! 写真は `SHIKI_DESKTOP_SHOTS`（無ければ一時フォルダ）に置く。

use std::ffi::c_void;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Subtree};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW,
    SetCursorPos, ShowWindow, PW_RENDERFULLCONTENT, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE,
    WM_CLOSE,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    handle: isize,
    pub process: u32,
    pub class: String,
    pub title: String,
    /// 左・上・右・下（画面の点）。
    pub area: [i32; 4],
}

impl Window {
    fn read(handle: HWND) -> Self {
        let (mut class, mut title) = ([0; 256], [0; 256]);
        let (mut process, mut area) = (0, RECT::default());
        // SAFETY: 渡した長さの配列と変数に書かれるだけ。窓が消えていれば 0 が返り、空になる。
        let (class_length, title_length) = unsafe {
            GetWindowThreadProcessId(handle, Some(&mut process));
            GetWindowRect(handle, &mut area).ok();
            (
                GetClassNameW(handle, &mut class),
                GetWindowTextW(handle, &mut title),
            )
        };
        Self {
            handle: handle.0 as isize,
            process,
            class: String::from_utf16_lossy(&class[..class_length as usize]),
            title: String::from_utf16_lossy(&title[..title_length as usize]),
            area: [area.left, area.top, area.right, area.bottom],
        }
    }

    fn handle(&self) -> HWND {
        HWND(self.handle as *mut c_void)
    }

    pub fn minimize(&self) {
        // SAFETY: 窓が消えていれば何も起きない。
        unsafe { ShowWindow(self.handle(), SW_MINIMIZE).ok().ok() };
    }

    fn close(&self) {
        // SAFETY: 閉じるように頼むだけ。
        unsafe { PostMessageW(Some(self.handle()), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    }

    pub fn center(&self) -> (i32, i32) {
        let [left, top, right, bottom] = self.area;
        ((left + right) / 2, (top + bottom) / 2)
    }
}

/// 拡大率に左右されず、画面の点で数える。
pub fn use_real_pixels() {
    // SAFETY: 引数は決まった値だけ。2 回目からは断られるが、もう効いている。
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).ok() };
}

/// 見えている窓。通知や変換の候補のように、ふつうの一覧（EnumWindows）に載らない OS の窓も拾う。
pub fn windows() -> Vec<Window> {
    let mut list = Vec::new();
    let mut last = None;
    // SAFETY: 引数は、直前に OS が返した窓だけ。その窓が消えていたら失敗が返り、そこで終わる。
    while let Ok(handle) = unsafe { FindWindowExW(None, last, None, None) } {
        if unsafe { IsWindowVisible(handle).as_bool() && !IsIconic(handle).as_bool() } {
            list.push(Window::read(handle));
        }
        last = Some(handle);
    }
    list.retain(|window| window.area[2] > window.area[0] && window.area[3] > window.area[1]);
    list
}

/// 画面の幅と高さ。
pub fn size() -> (i32, i32) {
    // SAFETY: 引数は決まった値だけ。
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

pub fn foreground() -> Window {
    // SAFETY: 引数は無い。
    Window::read(unsafe { GetForegroundWindow() })
}

/// 作業用の黒い画面など、アプリと関係のない窓をどける。中身を写真に残さないためでもある。
pub fn clear_desktop() {
    // お知らせを閉じると、その元の設定の窓が次に出てくることがあるので、出なくなるまで繰り返す。
    for _ in 0..5 {
        let mut found = false;
        for window in windows() {
            match window.class.as_str() {
                "CASCADIA_HOSTING_WINDOW_CLASS" | "ConsoleWindowClass" => window.minimize(),
                // ランナーが起動したときから出ている、ページングファイルのお知らせ。
                "#32770" => window.close(),
                _ => continue,
            }
            found = true;
        }
        if !found {
            return;
        }
        sleep(Duration::from_secs(1));
    }
}

pub struct Photo {
    width: usize,
    height: usize,
    /// 赤・緑・青の順。
    pixels: Vec<u8>,
}

impl Photo {
    pub fn screen() -> Self {
        let (width, height) = size();
        Self::take(width, height, None)
    }

    /// 窓だけ。ほかの窓に隠れていても写る。
    pub fn window(window: &Window) -> Self {
        let [left, top, right, bottom] = window.area;
        Self::take(right - left, bottom - top, Some(window.handle()))
    }

    fn take(width: i32, height: i32, window: Option<HWND>) -> Self {
        let mut raw = vec![0_u8; (width * height * 4) as usize];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // 上の行から順に並べる。
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: 作ったものをこの中で片付ける。`raw` は幅×高さ×4 バイトで、書かれる大きさと同じ。
        unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let before = SelectObject(memory, bitmap.into());
            match window {
                Some(window) => {
                    PrintWindow(window, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT))
                        .ok()
                        .unwrap();
                }
                None => {
                    let mode = SRCCOPY | CAPTUREBLT;
                    BitBlt(memory, 0, 0, width, height, Some(screen), 0, 0, mode).unwrap();
                }
            }
            SelectObject(memory, before);
            let lines = GetDIBits(
                memory,
                bitmap,
                0,
                height as u32,
                Some(raw.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            assert_eq!(lines, height, "写真を読み出せない");
            DeleteObject(bitmap.into()).ok().unwrap();
            DeleteDC(memory).ok().unwrap();
            ReleaseDC(None, screen);
        }
        let pixels = raw.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]);
        Self {
            width: width as usize,
            height: height as usize,
            pixels: pixels.collect(),
        }
    }

    /// 写真の一部。範囲は写真の中の位置。
    pub fn crop(&self, [left, top, right, bottom]: [i32; 4]) -> Self {
        let clamp = |value: i32, most: usize| (value.max(0) as usize).min(most);
        let (left, right) = (clamp(left, self.width), clamp(right, self.width));
        let (top, bottom) = (clamp(top, self.height), clamp(bottom, self.height));
        let rows = (top..bottom).flat_map(|y| {
            let start = y * self.width;
            &self.pixels[(start + left) * 3..(start + right) * 3]
        });
        Self {
            width: right - left,
            height: bottom - top,
            pixels: rows.copied().collect(),
        }
    }

    /// 真っ黒・真っ白・1 色だけの写真ではないか。いちばん多い色を除いた点の割合（千分率）で見る。
    pub fn detail(&self) -> usize {
        let mut counts = std::collections::HashMap::new();
        for pixel in self.pixels.chunks_exact(3) {
            *counts.entry(pixel).or_insert(0_usize) += 1;
        }
        let most = counts.values().max().copied().unwrap_or_default();
        let all = self.pixels.len() / 3;
        (all - most) * 1000 / all.max(1)
    }

    /// 同じ大きさの写真と、同じ色の点の割合（千分率）。大きさが違えば 0。
    pub fn likeness(&self, other: &Self) -> usize {
        if (self.width, self.height) != (other.width, other.height) {
            return 0;
        }
        let pairs = self
            .pixels
            .chunks_exact(3)
            .zip(other.pixels.chunks_exact(3));
        let same = pairs.filter(|(a, b)| a == b).count();
        same * 1000 / (self.width * self.height).max(1)
    }

    pub fn save(&self, name: &str) {
        let dir =
            std::env::var_os("SHIKI_DESKTOP_SHOTS").map_or_else(std::env::temp_dir, PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        let file = BufWriter::new(File::create(dir.join(format!("{name}.png"))).unwrap());
        let mut encoder = png::Encoder::new(file, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&self.pixels).unwrap();
        println!("写真 {name}: 細かさ {}‰", self.detail());
    }
}

fn send(input: INPUT) {
    // SAFETY: 1 件の入力を渡すだけ。
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "入力が OS に断られた");
}

fn key_event(key: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) {
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key),
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
}

/// キーを 1 つ押して離す。人が打つくらいの間を空ける。
pub fn press(key: u16) {
    // SAFETY: 引数は値だけ。
    let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC) } as u16;
    key_event(key, scan, KEYBD_EVENT_FLAGS(0));
    sleep(Duration::from_millis(30));
    key_event(key, scan, KEYEVENTF_KEYUP);
    sleep(Duration::from_millis(70));
}

/// 英小文字のキーを順に押す。日本語入力がオンなら、ローマ字入力になる。
pub fn type_keys(letters: &str) {
    for letter in letters.to_ascii_uppercase().bytes() {
        press(u16::from(letter));
    }
}

/// 文字そのものを送る（記号の位置がキーボードの種類で変わらないように）。変換は通らない。
pub fn type_text(text: &str) {
    for unit in text.encode_utf16() {
        key_event(0, unit, KEYEVENTF_UNICODE);
        key_event(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        sleep(Duration::from_millis(20));
    }
}

pub fn click((x, y): (i32, i32)) {
    // SAFETY: 引数は値だけ。
    unsafe { SetCursorPos(x, y) }.unwrap();
    sleep(Duration::from_millis(300));
    for flags in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        sleep(Duration::from_millis(50));
    }
}

/// 窓に書かれている文（読み上げに使われる名前）。
pub fn texts(window: &Window) -> Vec<String> {
    // SAFETY: COM の決まった手順。初期化は同じ形なら何度してもよい。
    let found = unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
        automation
            .ElementFromHandle(window.handle())
            .and_then(|root| {
                let all = root.FindAll(TreeScope_Subtree, &automation.CreateTrueCondition()?)?;
                (0..all.Length()?)
                    .map(|index| {
                        all.GetElement(index)?
                            .CurrentName()
                            .map(|name| name.to_string())
                    })
                    .collect()
            })
    };
    // 読んでいる途中で窓が消えたら、何も無かったことにする。
    found.unwrap_or_default()
}
