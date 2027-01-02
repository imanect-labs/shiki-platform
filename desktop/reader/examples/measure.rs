//! 読めた割合・量・時間・位置のずれを測る。
//!
//! `cargo run --release -p shiki-desktop-reader --example measure -- <出力先のフォルダ>`
//!
//! 表は標準出力に、読んだ文字は出力先に書く。読んだ文字には画面の内容が入るので、試験用の機械だけで動かすこと。
#![allow(unsafe_code, clippy::unwrap_used, clippy::panic)]
// 開いたアプリは、測定が終わった後も開いたままでよい。
#![allow(clippy::zombie_processes)]

#[cfg(target_os = "macos")]
#[path = "../tests/support/macos.rs"]
mod macos;
#[cfg(windows)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(any(windows, target_os = "macos"))]
mod measure {
    use std::fmt::Write as _;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use shiki_desktop_reader::{
        Blocklist, Depth, Error, Limits, Options, Reader, Snapshot, Update, Window,
    };

    const ROUNDS: usize = 30;

    pub fn heading() {
        println!("| 画面 | 名前だけ 中央値 | 遅い方から 5% | 変わった所だけ 中央値 | 遅い方から 5% | 中身も 中央値 | 遅い方から 5% | 押せるもの | うち名前あり | 名前だけの字数 | 中身もの字数 | 途中まで |");
        println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    }

    fn times<T>(mut run: impl FnMut() -> Result<T, Error>) -> (String, Option<T>) {
        let mut all = Vec::with_capacity(ROUNDS);
        let mut last = None;
        for _ in 0..ROUNDS {
            let began = Instant::now();
            match run() {
                Ok(got) => last = Some(got),
                Err(error) => return (format!("{error} |"), None),
            }
            all.push(began.elapsed().as_secs_f64() * 1000.0);
        }
        all.sort_by(f64::total_cmp);
        // 遅い方から 5% の値（30 回なら、遅い方から 2 番目）。
        let slow = all[(ROUNDS * 95).div_ceil(100) - 1];
        (format!("{:.0} | {slow:.0}", all[ROUNDS / 2]), last)
    }

    pub fn window(name: &str, window: Window, out: &Path) -> Option<Snapshot> {
        let mut reader = Reader::new(Blocklist::default());
        // 1 回目は、OS と相手のアプリの準備の時間を含む。分けて出す。
        let began = Instant::now();
        let first = reader.read(window, &Options::new(Depth::Names));
        eprintln!("{name}: 1 回目 {:?} {first:?}", began.elapsed());
        std::thread::sleep(Duration::from_millis(500));

        let (names_time, names) = times(|| reader.read(window, &Options::new(Depth::Names)));
        let mut since = names.as_ref().map_or(0, |n| n.generation);
        let (changes_time, _) = times(|| {
            let update = reader.changes(since)?;
            since = match &update {
                Update::Changes(changes) => changes.generation,
                Update::Full(full) => full.generation,
            };
            Ok(())
        });
        let (contents_time, contents) =
            times(|| reader.read(window, &Options::new(Depth::Contents)));
        let mut row = format!("| {name} | {names_time} | {changes_time} | {contents_time} |");
        if let (Some(names), Some(contents)) = (&names, &contents) {
            let usable: Vec<_> = names.elements.iter().filter(|e| e.enabled).collect();
            let named = usable.iter().filter(|e| !e.name.is_empty() || e.withheld);
            let _ = write!(
                row,
                " {} | {} | {} | {} | {} |",
                usable.len(),
                named.count(),
                names.text().chars().count(),
                contents.text().chars().count(),
                names.incomplete.any() || contents.incomplete.any(),
            );
            std::fs::write(out.join(format!("{name}-names.txt")), names.text()).unwrap();
            std::fs::write(out.join(format!("{name}-contents.txt")), contents.text()).unwrap();
            // 位置は、画像に重ねて確かめるために別に出す。
            let mut places = String::new();
            for e in &names.elements {
                let _ = writeln!(places, "{} {:?} {:?} {:?}", e.id, e.kind, e.rect, e.name);
            }
            std::fs::write(out.join(format!("{name}-places.txt")), places).unwrap();
        }
        println!("{row}");
        // 時間の上限が無いときに、全部でどれだけあるか。
        let all = Options {
            limits: Limits {
                elements: usize::MAX,
                chars: usize::MAX,
                time: Duration::from_secs(20),
                ..Limits::default()
            },
            ..Options::new(Depth::Names)
        };
        reader.read(window, &all).ok()
    }
}

#[cfg(windows)]
fn main() {
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;
    use windows::Win32::UI::HiDpi::{
        GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, GetWindowRect, SetWindowPos, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST,
        SWP_SHOWWINDOW, SW_MINIMIZE, SW_RESTORE,
    };

    let argument = std::env::args().nth(1).unwrap();
    match argument.as_str() {
        "--win32" => return support::win32::run(),
        "--web" => support::web::run(),
        _ => {}
    }
    let out = PathBuf::from(argument);
    std::fs::create_dir_all(&out).unwrap();
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.ok();
    let own = |role: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg(role);
        support::App::open(&mut command)
    };
    let start = |program: &str, arguments: &[&str], class: &str| {
        Command::new(program).args(arguments).spawn().unwrap();
        support::wait(class, || support::find(|_, found| found == class))
    };
    measure::heading();
    let places = out.join("wpf-actual.txt");
    let win32 = own("--win32");
    let wpf = support::App::wpf(&["-Report", places.to_str().unwrap()]);
    let web = own("--web");
    let windows = [
        ("win32", win32.hwnd),
        ("wpf", wpf.hwnd),
        ("webview2", web.hwnd),
        ("notepad", start("notepad.exe", &[], "Notepad")),
        (
            "explorer",
            start("explorer.exe", &["C:\\Windows"], "CabinetWClass"),
        ),
        (
            "settings",
            start("explorer.exe", &["ms-settings:"], "ApplicationFrameWindow"),
        ),
        (
            "edge",
            start(
                "cmd.exe",
                &["/c", "start", "msedge", "--no-first-run", "about:blank"],
                "Chrome_WidgetWin_1",
            ),
        ),
    ];
    std::thread::sleep(Duration::from_secs(10));
    for (name, hwnd) in windows {
        let handle = windows::Win32::Foundation::HWND(hwnd as *mut _);
        // 画面に収まる大きさで手前に出し、画像と見比べられるようにする。
        unsafe {
            let _ = ShowWindow(handle, SW_RESTORE);
            for place in [HWND_TOPMOST, HWND_NOTOPMOST] {
                SetWindowPos(handle, Some(place), 0, 0, 1000, 700, SWP_SHOWWINDOW).ok();
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        let shot = out.join(format!("{name}.png"));
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/shot.ps1"))
            .arg(&shot)
            .status()
            .unwrap();
        let window = shiki_desktop_reader::Window::from_hwnd(hwnd);
        let got = measure::window(name, window, &out);
        eprintln!("{name}: dpi={}", unsafe { GetDpiForWindow(handle) });
        if let (Some(got), "win32") = (got, name) {
            for (label, id) in [
                ("Save", support::win32::SAVE),
                ("Your name", support::win32::NAME),
            ] {
                let mut rect = windows::Win32::Foundation::RECT::default();
                unsafe { GetWindowRect(GetDlgItem(Some(handle), id).unwrap(), &raw mut rect) }
                    .unwrap();
                let found = got.elements.iter().find(|e| e.name == label);
                eprintln!(
                    "位置 {label}: 実際 {rect:?} 読めた {:?}",
                    found.map(|e| e.rect)
                );
            }
        }
        let _ = unsafe { ShowWindow(handle, SW_MINIMIZE) };
    }
}

#[cfg(target_os = "macos")]
fn main() {
    use std::process::Command;
    use std::time::Duration;

    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    std::fs::create_dir_all(&out).unwrap();
    let file = out.join("sample.txt");
    std::fs::write(&file, "sample").unwrap();
    Command::new("open")
        .args(["-a", "TextEdit"])
        .arg(&file)
        .status()
        .unwrap();
    Command::new("open").arg("/Applications").status().unwrap();
    std::thread::sleep(Duration::from_secs(10));
    measure::heading();
    for app in ["TextEdit", "Finder"] {
        let Some(id) = macos::window_of(app) else {
            println!("| {app} | 窓が出なかった |");
            continue;
        };
        let shot = out.join(format!("{app}.png"));
        Command::new("screencapture")
            .arg("-x")
            .arg(format!("-l{id}"))
            .arg(shot)
            .status()
            .ok();
        measure::window(app, shiki_desktop_reader::Window::from_window_id(id), &out);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}
