//! 本物の UI Automation で、試験用の画面を読む。
#![cfg(windows)]
#![allow(unsafe_code, clippy::unwrap_used, clippy::panic)]

use std::io::Write as _;
use std::process::Command;
use std::time::{Duration, Instant};

use shiki_desktop_reader::{
    BlockReason, Blocklist, Checked, Depth, Element, Error, Kind, Limits, Options, Reader, Rect,
    Snapshot, Update, Window,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowTextW, PostMessageW,
    SendMessageW, ShowWindow, GUITHREADINFO, SW_MINIMIZE,
};

mod support;
use support::{mute, wait, win32, App};

/// このテストの実行ファイル自身を、試験用の画面や、権限を落とした読み手として動かす。
const ROLE: &str = "READER_TEST_ROLE";

fn role(name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "act_as", "--ignored", "--nocapture"])
        .env(ROLE, name);
    command
}

#[test]
#[ignore = "ほかのテストが、別のプロセスとして呼ぶ"]
fn act_as() {
    let role = std::env::var(ROLE).unwrap_or_default();
    match role.as_str() {
        "win32" => win32::run(),
        "web" => support::web::run(),
        "mute" => mute::run(false),
        "mute-document" => mute::run(true),
        _ => {
            if let Some(hwnd) = role.strip_prefix("low:") {
                low::read(hwnd.parse().unwrap());
            }
        }
    }
}

fn reader() -> Reader {
    Reader::new(Blocklist::default())
}

/// 遅い CI の機械で、上限の時間に触れずに中身を確かめるための設定。
fn patient(depth: Depth) -> Options {
    Options {
        limits: Limits {
            time: Duration::from_secs(20),
            ..Limits::default()
        },
        ..Options::new(depth)
    }
}

/// 画面ができあがり、続けて読んでも変わらなくなるまで待ってから返す。
///
/// Chromium 系は、読まれ始めてから部品の木を作るので、部品が出そろった後にも状態が変わることがある。
/// 途中で変わったものは表示に残す。落ち着いた後の値が違えば、呼んだ側の確認で落ちる。
fn settled(reader: &mut Reader, window: Window, depth: Depth) -> Snapshot {
    let began = Instant::now();
    let mut last: Option<Snapshot> = None;
    let mut same = 0;
    wait("画面が落ち着く", || {
        let got = reader.read(window, &patient(depth)).unwrap();
        if !got.elements.iter().any(|e| e.name == "Detail") {
            return None;
        }
        if let Some(last) = &last {
            if last.same_content(&got) {
                same += 1;
            } else {
                same = 0;
                let state = |s: &Snapshot| {
                    let states = s.elements.iter();
                    let states = states.map(|e| (e.kind, e.checked, e.selected, e.enabled));
                    states.collect::<Vec<_>>()
                };
                // 通った試験でも CI のログに残るように、試験の道具に隠されない口へ直接書く。
                let _ = writeln!(
                    std::io::stderr(),
                    "{:?} 後に変わった: 部品 {} → {}、状態だけの変化 {}\n前 {:?}\n後 {:?}",
                    began.elapsed(),
                    last.elements.len(),
                    got.elements.len(),
                    last.elements.len() == got.elements.len() && state(last) != state(&got),
                    state(last),
                    state(&got),
                );
            }
        }
        last = Some(got.clone());
        (same >= 5).then_some(got)
    })
}

fn named<'a>(snapshot: &'a Snapshot, kind: Kind, name: &str) -> &'a Element {
    let found = snapshot
        .elements
        .iter()
        .find(|e| e.kind == kind && e.name == name);
    found.unwrap_or_else(|| panic!("{kind:?} {name} が無い:\n{}", snapshot.text()))
}

/// 3 つの試験用の画面に共通の部品。
fn common(snapshot: &Snapshot) {
    let save = named(snapshot, Kind::Button, "Save");
    assert!(save.enabled && save.actions.press && save.rect.is_some());
    assert!(!named(snapshot, Kind::Button, "Locked").enabled);
    let auto = named(snapshot, Kind::Checkbox, "Auto save");
    assert_eq!(auto.checked, Some(Checked::On));
    assert!(auto.actions.toggle);
    assert!(
        named(snapshot, Kind::TextBox, "Your name")
            .actions
            .set_value
    );
    named(snapshot, Kind::Password, "Secret code");
    named(snapshot, Kind::MenuItem, "File");
    assert_eq!(named(snapshot, Kind::Tab, "General").selected, Some(true));
    assert_eq!(named(snapshot, Kind::Tab, "Detail").selected, Some(false));
    assert!(!snapshot.incomplete.any(), "{:?}", snapshot.incomplete);
}

fn everything(snapshot: &Snapshot) -> String {
    let fields: String = snapshot
        .elements
        .iter()
        .map(|e| format!("{}{:?}\n", e.name, e.value))
        .collect();
    format!("{}{:?}{fields}", snapshot.text(), snapshot.title)
}

/// 目印が、出てよい深さでだけ出ることを確かめる。
fn marks(window: Window, contents: &[&str]) {
    let mut reader = reader();
    let names = settled(&mut reader, window, Depth::Names);
    common(&names);
    assert!(!everything(&names).contains("MARK"), "{}", names.text());

    let all = settled(&mut reader, window, Depth::Contents);
    common(&all);
    let shown = everything(&all);
    for mark in contents {
        assert!(shown.contains(mark), "{mark} が無い:\n{}", all.text());
    }
    assert!(!shown.contains("HIDDEN"), "{}", all.text());
    // 伏せ字の並びも出さない（長さが分かってしまう）。
    assert!(!shown.contains('•') && !shown.contains('●'));
    assert!(!format!("{names:?}{all:?}{:?}{:?}", names.elements, all.elements).contains("MARK"));
}

fn at(parent: HWND, id: i32) -> Rect {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(GetDlgItem(Some(parent), id).unwrap(), &raw mut rect) }.unwrap();
    Rect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    }
}

#[test]
fn win32_controls_match_the_screen() {
    let app = App::open(&mut role("win32"));
    marks(
        app.window(),
        &["TITLE-MARK", "VALUE-MARK", "ITEM-MARK", "BODY-MARK"],
    );
    let got = settled(&mut reader(), app.window(), Depth::Names);
    for (kind, name, id) in [
        (Kind::Button, "Save", win32::SAVE),
        (Kind::Checkbox, "Auto save", win32::AUTO),
        (Kind::TextBox, "Your name", win32::NAME),
        (Kind::Password, "Secret code", win32::SECRET),
    ] {
        assert_eq!(named(&got, kind, name).rect, Some(at(app.hwnd(), id)));
    }
    assert!(!named(&got, Kind::MenuItem, "Edit").enabled);
}

#[test]
fn wpf_controls_match_the_screen() {
    let app = App::wpf(&[]);
    let marked = ["TITLE", "VALUE", "ITEM", "CELL", "BODY", "COLUMN"].map(|m| format!("{m}-MARK"));
    marks(app.window(), &marked.each_ref().map(String::as_str));
    let got = settled(&mut reader(), app.window(), Depth::Names);
    assert_eq!(named(&got, Kind::Radio, "Fast").selected, Some(true));
    let section = named(&got, Kind::ComboBox, "Section");
    assert_eq!(section.expanded, Some(false));
    assert!(section.value.is_none());
}

#[test]
fn a_settings_page_inside_its_tab_keeps_its_names() {
    // 設定画面のように、選ばれたタブがページの中身を子に持つ。
    let app = App::wpf(&["-Pages"]);
    let got = settled(&mut reader(), app.window(), Depth::Names);
    common(&got);
    named(&got, Kind::Button, "General options");
    named(&got, Kind::TextBox, "General name");
}

#[test]
fn tabs_with_a_close_button_are_withheld_with_their_page() {
    let app = App::wpf(&["-Pages", "-Closable"]);
    let mut reader = reader();
    let got = wait("閉じるボタン", || {
        let got = reader.read(app.window(), &patient(Depth::Names)).unwrap();
        got.elements.iter().any(|e| e.name == "x").then_some(got)
    });
    let shown = everything(&got);
    assert!(
        !shown.contains("General") && !shown.contains("Detail"),
        "{shown}"
    );
    let withheld = |kind| {
        let of = got.elements.iter().filter(move |e| e.kind == kind);
        of.filter(|e| e.withheld).count()
    };
    assert_eq!(withheld(Kind::Tab), 2);
    assert_eq!(withheld(Kind::Button), 1);
    assert_eq!(withheld(Kind::TextBox), 1);
}

#[test]
fn a_numeric_slider_has_a_value() {
    let app = App::wpf(&["-Slider"]);
    let mut reader = reader();
    let all = settled(&mut reader, app.window(), Depth::Contents);
    let knob = named(&all, Kind::Slider, "Volume");
    assert_eq!(knob.value.as_deref(), Some("37.5"));
    assert!(knob.actions.set_value);
    let names = settled(&mut reader, app.window(), Depth::Names);
    assert_eq!(named(&names, Kind::Slider, "Volume").value, None);
}

#[test]
fn webview_controls_match_the_screen() {
    // 開いた直後の読み取りを何度か通す（1 度きりだと、作りかけの木に当たるかが運になる）。
    for _ in 0..4 {
        let app = App::open(&mut role("web"));
        common(&settled(&mut reader(), app.window(), Depth::Names));
    }
    let app = App::open(&mut role("web"));
    let marked = ["VALUE", "ITEM", "CELL", "BODY", "COLUMN", "LINK"].map(|m| format!("{m}-MARK"));
    marks(app.window(), &marked.each_ref().map(String::as_str));
}

#[test]
fn changes_match_a_full_read_and_old_refs_are_refused() {
    let app = App::open(&mut role("win32"));
    let mut reader = reader();
    let mut held = settled(&mut reader, app.window(), Depth::Names);
    let watch = reader.watch(app.window()).unwrap();
    // 準備の間に届いた知らせを捨てる。
    while watch.wait(Duration::from_millis(500)) {}

    let save = named(&held, Kind::Button, "Save").id;
    let locked = named(&held, Kind::Button, "Locked").id;
    let auto = named(&held, Kind::Checkbox, "Auto save").id;
    assert_eq!(reader.check(auto).unwrap().checked, Some(Checked::On));

    unsafe { SendMessageW(app.hwnd(), win32::CHANGE, None, None) };
    assert!(watch.wait(Duration::from_secs(10)), "知らせが来ない");
    // 読み直していなくても、別の物に変わった番号と消えた番号は断る。
    assert_eq!(reader.check(save), Err(Error::Stale));
    assert_eq!(reader.check(locked), Err(Error::Stale));
    assert!(reader.check(auto).is_ok());

    let since = held.generation;
    let Update::Changes(changes) = reader.changes(since).unwrap() else {
        panic!("全部が返った");
    };
    assert_eq!(changes.removed, [locked]);
    assert_eq!(changes.added.len(), 1);
    assert_eq!(changes.changed.len(), 1);
    held.apply(&changes).unwrap();
    assert_eq!(reader.check(auto), Err(Error::Stale));
    assert!(reader
        .check(named(&held, Kind::Checkbox, "Auto save").id)
        .is_ok());

    let full = reader.read(app.window(), &patient(Depth::Names)).unwrap();
    assert!(held.same_content(&full), "{}\n{}", held.text(), full.text());
    named(&full, Kind::Button, "Store");
    named(&full, Kind::Button, "New");
}

/// 上限の時間で戻ったか。共有の機械では OS が起こすのが遅れるので、上限の 1.5 倍までを許す。相手を待ってしまった
/// とき（数秒から 30 秒）とは、はっきり違う。落ちたときに、読み取りと機械のどちらが遅いかを見分けられるように、
/// 結果と、同じ時間だけ眠ってみたときの実際の時間も出す。
fn in_time<T: std::fmt::Debug>(took: Duration, got: &T) {
    let limit = Limits::default().time;
    println!("{took:?} {got:?}");
    if took >= limit.mul_f32(1.5) {
        let began = Instant::now();
        std::thread::sleep(limit);
        panic!(
            "上限 {limit:?} に対して {took:?}。結果 {got:?}。{limit:?} 眠ると {:?} かかる機械",
            began.elapsed()
        );
    }
}

/// 相手の画面の処理が、すぐに動くか（頼んだ仕事を抱えたまま固まっていないか）。
fn answers_soon(app: &App) {
    let began = Instant::now();
    unsafe { SendMessageW(app.hwnd(), 0, None, None) };
    let took = began.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "相手が {took:?} 固まっていた"
    );
}

/// 部品を 1 万個並べた画面を開き、初めて読むときから測る。
///
/// 初めて尋ねられた WPF は、並びの全部の部品の用意をするので、相手が応えるまでの時間は機械で変わる。CI のログに出す。
fn ten_thousand(arguments: &[&str]) -> (App, Reader) {
    let app = App::wpf(&[&["-Many", "10000"], arguments].concat());
    // 読まずに待つ。読んで待つと、初めての読み取りが測れない。
    wait("画面の用意", || (title(&app) == "READY").then_some(()));
    let mut reader = reader();
    let began = Instant::now();
    let got = reader.read(app.window(), &Options::new(Depth::Names));
    let took = began.elapsed();
    in_time(took, &got);
    assert!(matches!(got, Ok(_) | Err(Error::NotResponding)), "{got:?}");
    let began = Instant::now();
    unsafe { SendMessageW(app.hwnd(), 0, None, None) };
    let _ = writeln!(
        std::io::stderr(),
        "初めての読み取り {arguments:?}: 戻るまで {took:?}、その後に相手が応えるまで {:?}、{got:?}",
        began.elapsed()
    );
    (app, reader)
}

#[test]
fn ten_thousand_parts_come_back_in_time() {
    let (app, mut reader) = ten_thousand(&[]);
    for depth in [Depth::Names, Depth::Contents, Depth::Names] {
        let began = Instant::now();
        let got = reader.read(app.window(), &Options::new(depth)).unwrap();
        in_time(began.elapsed(), &got);
        // 途中まででも、読めた分が返る。
        assert!(got.incomplete.any() && got.elements.len() > 10);
        answers_soon(&app);
    }
}

#[test]
fn ten_thousand_texts_do_not_freeze_the_app() {
    let (app, mut reader) = ten_thousand(&["-Texts"]);
    let names = Options::new(Depth::Names);
    // 「名前だけ」では返さない文ばかりが並んでいても、途中でやめられる。
    for _ in 0..3 {
        let began = Instant::now();
        let got = reader.read(app.window(), &names).unwrap();
        in_time(began.elapsed(), &got);
        answers_soon(&app);
    }
}

#[test]
fn a_small_window_that_grows_does_not_freeze_the_app() {
    let signal = std::env::temp_dir().join(format!("reader-grow-{}", std::process::id()));
    let app = App::wpf(&["-GrowWhen", signal.to_str().unwrap()]);
    let mut reader = reader();
    let window = app.window();
    // 小さい画面を何度も読んで、読み方が落ち着いた後に大きくする。
    settled(&mut reader, window, Depth::Names);
    let small = reader.read(window, &Options::new(Depth::Names)).unwrap();
    std::fs::write(&signal, "").unwrap();
    wait("大きくなる", || (title(&app) == "GROWN").then_some(()));
    // 組み立てている間は応答しないことがある。そのときも、同じ世代から続けられる。
    let mut since = small.generation;
    let full = wait("大きくなった後の読み直し", || {
        let began = Instant::now();
        let got = reader.changes(since);
        in_time(began.elapsed(), &got);
        match got {
            Ok(Update::Full(full)) if full.incomplete.any() && full.elements.len() > 20 => {
                return Some(full);
            }
            // まだ前の画面が見えている。
            Ok(Update::Full(full)) => since = full.generation,
            Ok(Update::Changes(changes)) => since = changes.generation,
            // 固まっている間に何度も読むと、見捨てたスレッドの数の上限に当たることもある。
            Err(Error::NotResponding | Error::Busy) => {}
            Err(error) => panic!("{error}"),
        }
        None
    });
    std::fs::remove_file(&signal).ok();
    println!("{full:?}");
    answers_soon(&app);
    let began = Instant::now();
    let again = reader.read(window, &Options::new(Depth::Names));
    in_time(began.elapsed(), &again);
    answers_soon(&app);
}

fn title(app: &App) -> String {
    let mut title = [0; 256];
    let length = unsafe { GetWindowTextW(app.hwnd(), &mut title) };
    String::from_utf16_lossy(&title[..length as usize])
}

#[test]
fn a_field_that_does_not_say_whether_it_is_secret_is_never_asked_for_its_value() {
    // 文書の種類で出す欄も、同じに扱う。
    for (name, kind) in [("mute", Kind::TextBox), ("mute-document", Kind::Document)] {
        let app = App::open(&mut role(name));
        let mut reader = reader();
        let all = wait("答えない欄", || {
            let got = reader
                .read(app.window(), &patient(Depth::Contents))
                .unwrap();
            got.elements
                .iter()
                .any(|e| e.name == mute::FIELD)
                .then_some(got)
        });
        let field = named(&all, kind, mute::FIELD);
        assert_eq!(field.value, None);
        assert_eq!(reader.check(field.id).unwrap().value, None);
        reader.changes(all.generation).unwrap();
        assert!(!everything(&all).contains("MARK"));
        // 値を尋ねられていたら、題名が変わっている。
        assert_eq!(title(&app), mute::TITLE);
    }
}

/// 速さの目標の記録。機械による差が大きいので、値では落とさない。CI のログに出す。
#[test]
fn reading_times_are_reported() {
    let apps = [
        ("win32", App::open(&mut role("win32"))),
        ("wpf", App::wpf(&[])),
        ("webview2", App::open(&mut role("web"))),
    ];
    for (name, app) in &apps {
        let mut reader = reader();
        let mut since = settled(&mut reader, app.window(), Depth::Names).generation;
        let mut names = Vec::new();
        let mut changes = Vec::new();
        for _ in 0..20 {
            let began = Instant::now();
            since = match reader.changes(since).unwrap() {
                Update::Changes(changes) => changes.generation,
                Update::Full(full) => full.generation,
            };
            changes.push(began.elapsed().as_millis());
        }
        for _ in 0..20 {
            let began = Instant::now();
            reader.read(app.window(), &patient(Depth::Names)).unwrap();
            names.push(began.elapsed().as_millis());
        }
        names.sort_unstable();
        changes.sort_unstable();
        let _ = writeln!(
            std::io::stderr(),
            "時間（ms）{name}: 名前だけ 中央値 {} 95% {} ／ 変わった所だけ 中央値 {} 95% {}",
            names[10],
            names[18],
            changes[10],
            changes[18],
        );
    }
}

#[test]
fn a_hung_app_does_not_hold_the_caller() {
    let app = App::open(&mut role("win32"));
    let other = App::open(&mut role("win32"));
    let mut reader = reader();
    settled(&mut reader, app.window(), Depth::Names);
    let (none_w, none_l) = (Default::default(), Default::default());
    unsafe { PostMessageW(Some(app.hwnd()), win32::HANG, none_w, none_l) }.unwrap();
    std::thread::sleep(Duration::from_millis(200));
    for _ in 0..3 {
        let began = Instant::now();
        let got = reader.read(app.window(), &Options::new(Depth::Names));
        in_time(began.elapsed(), &got);
        assert!(got.map_or_else(|e| e == Error::NotResponding, |got| got.incomplete.any()));
    }
    // 応答しないアプリがあっても、ほかのアプリは読める。
    settled(&mut reader, other.window(), Depth::Names);
}

#[test]
fn windows_that_must_not_be_read_say_why() {
    let mut app = App::open(&mut role("win32"));
    let names = Options::new(Depth::Names);

    let file = std::env::current_exe().unwrap();
    let file = file.file_name().unwrap().to_str().unwrap();
    let mut added = Reader::new(Blocklist::default().with_app(file));
    let blocked = |reason| Err(Error::Blocked(reason));
    assert_eq!(
        added.read(app.window(), &names),
        blocked(BlockReason::Added)
    );
    assert_eq!(
        added.watch(app.window()).err(),
        Some(Error::Blocked(BlockReason::Added))
    );

    let mut reader = reader();
    let _ = unsafe { ShowWindow(app.hwnd(), SW_MINIMIZE) };
    wait("最小化", || {
        (reader.read(app.window(), &names) == Err(Error::NotVisible)).then_some(())
    });

    app.process.kill().unwrap();
    app.process.wait().unwrap();
    wait("窓が閉じる", || {
        (reader.read(app.window(), &names) == Err(Error::WindowClosed)).then_some(())
    });

    // コンソールの窓は、クラスで見分ける。
    let mut console = Command::new("cmd.exe");
    // CREATE_NEW_CONSOLE。機械の設定で、昔からの窓か Windows Terminal のどちらかが開く。
    std::os::windows::process::CommandExt::creation_flags(&mut console, 0x10);
    let mut console = console.spawn().unwrap();
    let hwnd = wait("コンソール", || {
        support::find(|_, class| {
            ["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS"].contains(&class)
        })
    });
    let got = reader.read(Window::from_hwnd(hwnd), &names);
    console.kill().ok();
    console.wait().ok();
    assert_eq!(got, blocked(BlockReason::Terminal));

    let remote = App::open(&mut Command::new("mstsc.exe"));
    assert_eq!(
        reader.read(remote.window(), &names),
        blocked(BlockReason::RemoteDesktop)
    );

    // 自分のプロセスの窓。
    std::thread::spawn(win32::run);
    let own = wait("自分の窓", || {
        support::find(|pid, class| pid == std::process::id() && class == win32::CLASS)
    });
    assert_eq!(
        reader.read(Window::from_hwnd(own), &names),
        blocked(BlockReason::Shiki)
    );
}

#[test]
fn reading_does_not_move_the_focus() {
    let app = App::open(&mut role("win32"));
    let state = || unsafe {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(0, &raw mut info).ok();
        (GetForegroundWindow().0, info.hwndFocus.0, info.hwndCaret.0)
    };
    let mut reader = reader();
    settled(&mut reader, app.window(), Depth::Names);
    // 読んでいる間に、ほかのプログラムが窓を出すことがある。読み取りのせいなら毎回変わるので、3 回のうち 1 回でも
    // 変わらなければよい。
    let mut seen = Vec::new();
    for _ in 0..3 {
        let before = state();
        let got = settled(&mut reader, app.window(), Depth::Contents);
        reader.changes(got.generation).unwrap();
        let after = state();
        if before == after {
            return;
        }
        seen.push((before, after));
    }
    panic!("読むたびに変わった（前面の窓, フォーカス, 入力位置）: {seen:?}");
}

/// 弱い権限で動く読み手から、強い権限の窓を読む。
mod low {
    use super::*;
    use windows::core::{w, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::*;

    pub fn read(hwnd: isize) {
        let got = reader().read(Window::from_hwnd(hwnd), &Options::new(Depth::Names));
        // 親のプロセスには、終わりの番号で伝える。
        std::process::exit(match got {
            Err(Error::Elevated) => 42,
            Err(_) => 2,
            Ok(_) => 3,
        });
    }

    #[test]
    fn a_window_with_stronger_rights_is_refused() {
        let app = App::open(&mut role("win32"));
        let program = std::env::current_exe().unwrap();
        let line = format!("\"{}\" --exact act_as --ignored", program.display());
        let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        let environment: Vec<u16> = std::env::vars()
            .filter(|(name, _)| name != ROLE)
            .chain([(ROLE.to_owned(), format!("low:{}", app.hwnd))])
            .flat_map(|(name, value)| {
                format!("{name}={value}\0")
                    .encode_utf16()
                    .collect::<Vec<_>>()
            })
            .chain([0])
            .collect();
        unsafe {
            let mut mine = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &raw mut mine).unwrap();
            let mut token = HANDLE::default();
            DuplicateTokenEx(
                mine,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &raw mut token,
            )
            .unwrap();
            // 「低」にする。CI は管理者で動くので「中」でも足りるが、手元の普通の権限でも試せる。
            let mut sid = PSID::default();
            ConvertStringSidToSidW(w!("S-1-16-4096"), &raw mut sid).unwrap();
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid,
                    // SE_GROUP_INTEGRITY
                    Attributes: 0x20,
                },
            };
            SetTokenInformation(
                token,
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32 + GetLengthSid(sid),
            )
            .unwrap();
            let start = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut child = PROCESS_INFORMATION::default();
            CreateProcessAsUserW(
                Some(token),
                None,
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT,
                Some(environment.as_ptr().cast()),
                None,
                &raw const start,
                &raw mut child,
            )
            .unwrap();
            WaitForSingleObject(child.hProcess, 60_000);
            let mut code = 0;
            GetExitCodeProcess(child.hProcess, &raw mut code).unwrap();
            CloseHandle(child.hProcess).unwrap();
            CloseHandle(child.hThread).unwrap();
            assert_eq!(code, 42);
        }
    }
}
