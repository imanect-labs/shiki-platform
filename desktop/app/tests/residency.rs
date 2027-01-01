//! 窓が無くても動き続けることの結合テスト。動かし方は `tests/webview.rs` と同じ。
#![cfg(feature = "e2e")]
#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use support::{wait_for, App, Site, World};

const RETRY: &str = "document.getElementById('retry').click(); 1";
const DRAFT: &str = "document.querySelector('textarea')?.value";

fn connected(world: &World) -> App {
    let app = App::start(Some(&world.shiki.origin()));
    settle(world, &app);
    app
}

fn settle(world: &World, app: &App) {
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    wait_checked(app);
}

/// 画面を読み込んだときの確認が済むのを待つ。残っていると、この後に起こす障害をそちらが先に見つけてしまう。
fn wait_checked(app: &App) {
    wait_for("読み込みの確認", || {
        app.command(json!("checks")) == json!(0)
    });
}

fn write_draft(app: &App) {
    app.eval(
        "web",
        "document.body.innerHTML = '<textarea></textarea>'; \
         document.querySelector('textarea').value = '書きかけ'; 1",
    );
}

fn hide(app: &App) {
    app.close("web");
    app.wait_look("web", "visible", false);
}

fn notices(app: &App) -> usize {
    let events = app.events();
    events.iter().filter(|e| e.starts_with("notice ")).count()
}

#[test]
fn closing_the_window_keeps_the_page_and_the_draft() {
    let world = World::new();
    let mut app = connected(&world);
    write_draft(&app);
    let hits = world.shiki.hits().len();

    hide(&app);
    assert!(app.is_running());
    // 窓が消えてから知らせるので、少し遅れて記録される。
    wait_for("知らせ", || notices(&app) == 1);

    app.menu("open");
    app.wait_look("web", "visible", true);
    assert_eq!(app.eval("web", DRAFT), json!("書きかけ"));
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!(world.shiki.hits().len(), hits);
    assert_eq!(app.windows(), ["web"]);

    // 知らせるのは初めての 1 回だけ。アプリを開き直した後も同じ。
    hide(&app);
    let app = App::start_in(app.stop());
    wait_for("本体の窓", || app.windows() == ["web"]);
    hide(&app);
    assert_eq!(notices(&app), 1);
}

#[test]
fn a_window_opened_by_the_page_still_closes() {
    let world = World::new();
    let app = connected(&world);
    app.act("web", "window.open('/child')");
    app.wait_url("web-1", &world.shiki.url("/child"));
    app.close("web-1");
    wait_for("開いた窓が閉じる", || app.windows() == ["web"]);
    app.wait_look("web", "visible", true);
    assert_eq!(notices(&app), 0);
}

#[test]
fn closing_the_address_screen_leaves_the_app_running() {
    let mut app = App::start(None);
    app.wait_text("form", "接続先の Shiki");
    app.close("setup");
    wait_for("窓が無くなる", || app.windows().is_empty());
    assert!(app.is_running());
    // 窓が消えてから知らせるので、少し遅れて記録される。
    wait_for("知らせ", || notices(&app) == 1);
    app.menu("open");
    app.wait_text("form", "接続先の Shiki");
}

#[test]
fn closing_while_connecting_does_not_bring_a_window_back() {
    let world = World::new();
    world.shiki.hold_checks(true);
    let app = App::start(Some(&world.shiki.origin()));
    let check = world.shiki.wait_check("/auth/login", 0);
    app.close("setup");
    wait_for("窓が無くなる", || app.windows().is_empty());
    world.shiki.answer(check, true);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(app.windows(), Vec::<String>::new());
    world.shiki.hold_checks(false);
    app.menu("open");
    wait_for("本体の窓", || app.windows() == ["web"]);
}

#[test]
fn a_second_start_brings_the_hidden_window_forward() {
    let world = World::new();
    let mut app = connected(&world);
    hide(&app);

    // ログイン時の起動が重なっただけなら、窓は出さない。
    app.start_again(&["--hidden"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.look("web")["visible"], json!(false));

    app.start_again(&["shiki://something", "/some/file"]);
    app.wait_look("web", "visible", true);
    // CI の macOS は、画面の前にいる人がいないので前面かどうかが決まらない。
    if cfg!(windows) {
        app.wait_look("web", "focused", true);
    }
    assert!(app.is_running());
    assert_eq!(app.windows(), ["web"]);
    assert_eq!(app.url("web"), world.shiki.url("/home"));
}

#[test]
fn a_start_at_login_shows_no_window() {
    let world = World::new();
    let dir = App::start(Some(&world.shiki.origin())).stop();
    let hits = world.shiki.hits().len();
    let app = App::start_with(dir, &["--hidden"]);
    // 答えが返るのは、起動が終わってから。
    assert_eq!(app.windows(), Vec::<String>::new());
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(app.windows(), Vec::<String>::new());
    assert_eq!(world.shiki.hits().len(), hits);
    app.menu("open");
    wait_for("本体の窓", || app.windows() == ["web"]);
    app.wait_look("web", "visible", true);
}

fn near(look: &Value, key: &str, expected: f64) -> bool {
    look[key]
        .as_f64()
        .is_some_and(|value| (value - expected).abs() <= 2.0)
}

fn saved(dir: &Path) -> Value {
    let bytes = fs::read(dir.join("window.json")).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

#[test]
fn the_size_and_place_come_back() {
    let world = World::new();
    let app = connected(&world);
    let place = json!({ "window": "web", "x": 90, "y": 70, "width": 700, "height": 520 });
    app.command(json!({ "place": place }));
    let placed = |app: &App| {
        let look = app.look("web");
        let near = |key, expected| near(&look, key, expected);
        near("x", 90.0) && near("y", 70.0) && near("width", 700.0) && near("height", 520.0)
    };
    wait_for("窓が動く", || placed(&app));
    wait_for("覚える", || near(&saved(app.dir()), "width", 700.0));

    let app = App::start_in(app.stop());
    wait_for("本体の窓", || app.windows() == ["web"]);
    wait_for("前の場所", || placed(&app));

    app.command(json!({ "maximize": { "window": "web" } }));
    app.wait_look("web", "maximized", true);
    // 動きが落ち着いてから閉じる。
    std::thread::sleep(Duration::from_secs(1));
    hide(&app);
    let app = App::start_in(app.stop());
    wait_for("本体の窓", || app.windows() == ["web"]);
    app.wait_look("web", "maximized", true);
    std::thread::sleep(Duration::from_secs(1));
    // 元に戻したときの大きさは、最大化する前のもの。
    let dir = app.stop();
    let saved = saved(&dir);
    assert_eq!(saved["maximized"], json!(true));
    assert!(near(&saved, "width", 700.0), "{saved}");
}

#[test]
fn a_lost_or_broken_place_still_opens_on_the_screen() {
    let world = World::new();
    let mut dir = App::start(Some(&world.shiki.origin())).stop();
    let far = json!({ "x": 90000, "y": -90000, "width": 700, "height": 520 });
    for file in [far.to_string(), "{\"x\":".to_owned(), String::new()] {
        fs::write(dir.join("window.json"), &file).unwrap();
        let app = App::start_in(dir);
        wait_for("本体の窓", || app.windows() == ["web"]);
        app.wait_look("web", "visible", true);
        let look = app.look("web");
        for key in ["x", "y"] {
            let at = look[key].as_f64().unwrap();
            assert!((-100.0..3000.0).contains(&at), "{file}: {look}");
        }
        dir = app.stop();
    }
}

#[test]
fn a_new_server_leaves_nothing_of_the_old_one() {
    let (first, second) = (World::new(), World::new());
    let app = connected(&first);
    write_draft(&app);
    app.eval("web", "window.name = 'old'; sessionStorage.old = 1");
    hide(&app);
    app.menu("change-address");
    app.wait_text("form", "キャンセル");
    // やめたら、隠れたまま。
    app.eval("setup", "document.getElementById('cancel').click(); 1");
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    assert_eq!(app.look("web")["visible"], json!(false));

    app.menu("change-address");
    app.wait_text("form", "キャンセル");
    app.eval("setup", &format!(
        "document.getElementById('address').value = '{}'; document.querySelector('[type=submit]').click(); 1",
        second.shiki.origin(),
    ));
    second.shiki.wait_hit("/");
    app.wait_url("web", &second.shiki.url("/"));
    app.wait_look("web", "visible", true);
    app.go("web", "/home");
    // 窓を作り直したので、前の画面の名残（戻る先と窓の名前）が無い。
    assert_eq!(app.eval("web", "window.name"), json!(""));
    assert_eq!(app.eval("web", DRAFT), Value::Null);
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
}

#[test]
fn opening_while_the_server_is_down_shows_the_reason() {
    let world = World::new();
    let app = connected(&world);
    write_draft(&app);
    hide(&app);
    let port = world.shiki.port();
    world.shiki.stop();
    app.menu("open");
    app.wait_text("failure", "動いていない");
    app.wait_text("failure", "もう一度");

    // 戻ったら、出ていた画面と書きかけのまま続けられる。
    let shiki = Site::shiki_on(port, &world.login);
    app.eval("setup", RETRY);
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    assert_eq!(app.eval("web", DRAFT), json!("書きかけ"));
    assert_eq!(shiki.hits(), Vec::<String>::new());

    // 隠れているあいだに読み込みが失敗しても、窓は出さない。開いたときに知らせる。
    hide(&app);
    shiki.set_unavailable(true);
    app.act("web", "location.reload()");
    shiki.wait_hit("/home");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(app.windows(), ["web"]);
    app.menu("open");
    app.wait_text("failure", "エラー 503");
    shiki.set_unavailable(false);
    app.eval("setup", RETRY);
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    wait_for("画面の読み直し", || {
        app.eval("web", "document.querySelector('h1')?.innerText") == json!("ok")
    });
}

/// 手前のプロキシとログインの入口は動いていて、画面だけが止まっているとき。
#[test]
fn a_retry_checks_the_page_that_failed() {
    let world = World::new();
    let app = connected(&world);
    write_draft(&app);
    hide(&app);
    let checks = world.shiki.checks("/");
    world.shiki.set_pages_down(true);
    app.menu("open");
    app.wait_text("failure", "エラー 503");
    // 見つけたのは、開き直したときの新しい確認。
    assert_eq!(world.shiki.checks("/"), checks + 1);
    app.eval("setup", RETRY);
    // 止まったままなら、案内は消えない。
    std::thread::sleep(Duration::from_secs(2));
    app.wait_text("failure", "エラー 503");
    world.shiki.set_pages_down(false);
    app.eval("setup", RETRY);
    wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    assert_eq!(app.eval("web", DRAFT), json!("書きかけ"));
}

#[test]
fn opening_on_the_login_page_also_checks_the_server() {
    let world = World::new();
    let app = connected(&world);
    let login = world.login.url("/realms/shiki/account");
    app.act("web", &format!("location.href = '{login}'"));
    app.wait_url("web", &login);
    wait_checked(&app);
    hide(&app);
    world.shiki.stop();
    app.menu("open");
    app.wait_text("failure", "動いていない");
    assert_eq!(app.url("web"), login);
}

/// トレイのメニューが開いた記録。そのとき置かれていた、ログイン時の起動の項目の id。
fn menus(app: &App) -> Vec<String> {
    let events = app.events();
    let menus = events.iter().filter_map(|e| e.strip_prefix("tray-menu "));
    menus.map(str::to_owned).collect()
}

/// 始まった切り替え。
fn changes(app: &App) -> Vec<String> {
    let events = app.events();
    let changes = events.iter().filter_map(|e| e.strip_prefix("autostart "));
    changes.map(str::to_owned).collect()
}

/// トレイのメニューを開いて閉じ、置かれていた項目の id を返す。
fn open_menu(app: &App) -> String {
    let opened = menus(app).len();
    // 前のメニューの後片付けが済むまで、押しても開かない。
    wait_for("トレイのメニュー", || {
        app.command(json!("click_tray"));
        std::thread::sleep(Duration::from_millis(100));
        menus(app).len() > opened
    });
    app.command(json!("close_tray_menu"));
    menus(app).pop().unwrap()
}

fn answer(app: &App, after_ms: u64, on: bool) {
    app.command(json!({ "answer_autostart": { "after_ms": after_ms, "on": on } }));
}

#[test]
fn only_one_tray_menu_opens_and_a_late_answer_is_ignored() {
    let app = App::start(None);
    app.wait_text("form", "接続先の Shiki");
    let click = || app.command(json!("click_tray"));
    // 返事が間に合わない。待っているあいだと、開いているあいだに押した分は、重ねて開かない。
    answer(&app, 1500, true);
    click();
    click();
    wait_for("メニュー", || menus(&app) == ["autostart-unknown"]);
    click();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(menus(&app), ["autostart-unknown"]);
    // 確かめられなかった項目は、選んでも動かない。
    app.menu("autostart-unknown");
    app.command(json!("close_tray_menu"));
    answer(&app, 0, false);
    assert_eq!(open_menu(&app), "autostart-on");
    assert_eq!(changes(&app), Vec::<String>::new());
}

/// 選んだ知らせがメニューを閉じた後に届き、その間に状態が変わっていても、見えていた印の反対になる。
#[test]
fn a_late_choice_does_what_its_menu_showed() {
    let app = App::start(None);
    app.wait_text("form", "接続先の Shiki");
    // 2 つのメニューが、どちらも「入っている」と見せて閉じた。
    answer(&app, 0, true);
    let first = open_menu(&app);
    answer(&app, 0, true);
    let second = open_menu(&app);
    app.menu(&first);
    wait_for("1 つ目の切り替え", || changes(&app) == ["off"]);
    // 1 つ目の切り替えが済み、次のメニューが「外れている」を見せた後に、2 つ目の知らせが届く。
    wait_for("切り替えの終わり", || {
        answer(&app, 0, false);
        open_menu(&app) == "autostart-on"
    });
    app.menu(&second);
    wait_for("2 つ目の切り替え", || {
        changes(&app) == ["off", "off"]
    });
}

/// 切り替えに時間がかかっても、メニューは開き、「終了」を選べる。
#[test]
fn a_slow_change_does_not_block_the_tray_menu() {
    let mut app = App::start(None);
    app.wait_text("form", "接続先の Shiki");
    app.command(json!({ "slow_autostart": { "ms": 20000 } }));
    app.menu("autostart-on");
    wait_for("切り替えの始まり", || changes(&app) == ["on"]);
    let start = Instant::now();
    assert_eq!(open_menu(&app), "autostart-unknown");
    assert!(start.elapsed() < Duration::from_secs(5));
    app.send(&json!({ "menu": { "id": "quit" } }));
    wait_for("アプリの終了", || !app.is_running());
    assert!(start.elapsed() < Duration::from_secs(15));
}

/// 起動の準備中に届いた「開いてほしい」を、準備が済んだ後に果たす。
#[test]
fn a_second_start_during_the_first_one_is_not_lost() {
    let world = World::new();
    let dir = App::start(Some(&world.shiki.origin())).stop();
    // 1 つ目はログイン時の起動なので、自分からは窓を出さない。出たら、2 つ目が頼んだもの。
    let mut app = App::start_slowly(dir, &["--hidden"], Duration::from_secs(3));
    app.wait_event("starting ");
    app.start_again(&[]);
    wait_for("本体の窓", || app.windows() == ["web"]);
    wait_checked(&app);
    hide(&app);
    app.start_again(&[]);
    app.wait_look("web", "visible", true);
    assert!(app.is_running());
}

/// 最初の画面を作れなければ、理由を知らせて終わる。見えないまま残って、次の起動を妨げない。
#[test]
fn a_start_without_a_window_ends_with_a_reason() {
    let world = World::new();
    let dir = App::start(Some(&world.shiki.origin())).stop();
    let mut app = App::start_without_windows(dir.clone());
    assert_eq!(app.wait_exit(), Some(1));
    app.wait_event("alert Shiki を起動できませんでした");
    let app = App::start_in(dir);
    wait_for("本体の窓", || app.windows() == ["web"]);
}

/// 閉じるのと開き直すのが同時でも、「あるのに見えない」同梱画面を残さない。
#[test]
fn closing_and_reopening_the_address_screen_together_never_hides_it() {
    let world = World::new();
    let app = connected(&world);
    for round in 0..12 {
        app.menu("change-address");
        app.wait_text("form", "キャンセル");
        assert_eq!(app.command(json!("race_setup")), json!(true));
        std::thread::sleep(Duration::from_secs(1));
        if app.windows() == ["setup", "web"] {
            assert_eq!(app.look("setup")["visible"], json!(true), "{round}");
            app.close("setup");
        }
        wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    }
}

/// 閉じかけの同梱画面を開き直しても、前の閉じる予定に巻き込まれない。
#[test]
fn the_address_screen_can_be_reopened_while_it_is_closing() {
    let world = World::new();
    let app = connected(&world);
    for wait in [0, 100, 450, 500, 550] {
        app.menu("change-address");
        app.wait_text("form", "キャンセル");
        app.eval("setup", "document.getElementById('cancel').click(); 1");
        std::thread::sleep(Duration::from_millis(wait));
        app.menu("change-address");
        std::thread::sleep(Duration::from_secs(1));
        wait_for(&format!("{wait} ミリ秒後に開き直した窓"), || {
            app.windows() == ["setup", "web"]
        });
        app.wait_look("setup", "visible", true);
        app.wait_text("form", "キャンセル");
        app.close("setup");
        wait_for("同梱画面が閉じる", || app.windows() == ["web"]);
    }
}

/// このアプリの WebView の子プロセス。同じ PC で動いている、ほかのアプリの分は数えない。
fn webview_processes(app: &App) -> BTreeSet<u32> {
    if cfg!(target_os = "macos") {
        let ids = app.command(json!("webview_processes"));
        // 聞く口が無くなったら、確かめたことにせずに落とす。GPU の分は、使うまで無いことがある。
        assert!(ids["web"] != 0 && ids["network"] != 0, "{ids}");
        let ids = ids.as_object().unwrap().values();
        let ids = ids.map(|id| u32::try_from(id.as_u64().unwrap()).unwrap());
        return ids.filter(|id| *id != 0).collect();
    }
    let output = if cfg!(windows) {
        // WebView2 のプロセスは、どれも起動の引数にデータの置き場所（テストごとに違う）を持つ。
        let name = app.dir().file_name().unwrap().to_string_lossy();
        let command = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | \
             Where-Object {{ $_.CommandLine -like '*\\{name}\\*' }} | ForEach-Object {{ $_.ProcessId }}"
        );
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &command])
            .output()
    } else {
        Command::new("ps")
            .args(["-o", "pid=", "--ppid", &app.id().to_string()])
            .output()
    };
    let output = String::from_utf8(output.unwrap().stdout).unwrap();
    let ids = output.split_whitespace();
    ids.map(|id| id.parse().unwrap()).collect()
}

fn is_alive(process: u32) -> bool {
    let id = process.to_string();
    let output = if cfg!(windows) {
        let filter = format!("PID eq {id}");
        Command::new("tasklist")
            .args(["/NH", "/FO", "CSV", "/FI", &filter])
            .output()
    } else {
        Command::new("ps").args(["-o", "pid=", "-p", &id]).output()
    };
    String::from_utf8_lossy(&output.unwrap().stdout).contains(&id)
}

/// `end` で終わり、WebView の子プロセスも残らないことを確かめる。
fn assert_ends_cleanly(end: impl FnOnce(&App)) {
    let world = World::new();
    let mut app = connected(&world);
    hide(&app);
    let own = webview_processes(&app);
    assert!(!own.is_empty());
    assert!(own.iter().all(|id| is_alive(*id)), "{own:?}");
    end(&app);
    wait_for("アプリの終了", || !app.is_running());
    wait_for("WebView の子プロセスの終了", || {
        !own.iter().any(|id| is_alive(*id))
    });
}

#[test]
fn quitting_leaves_no_process() {
    // 終わるのが先で、答えは返らないことがある。
    assert_ends_cleanly(|app| {
        app.send(&json!({ "menu": { "id": "quit" } }));
    });
}

/// ログアウトと PC の終了のとき、OS がアプリに送るもの。
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn the_computer_can_shut_down_without_being_asked() {
    assert_ends_cleanly(|app| end_session(app.id()));
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn end_session(process: u32) {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_NORMAL, WM_ENDSESSION,
        WM_QUERYENDSESSION,
    };

    unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
        let found = &mut *(found.0 as *mut Vec<HWND>);
        found.push(window);
        true.into()
    }
    // SAFETY: 渡した Vec は、この呼び出しの中でだけ使われる。
    unsafe {
        let mut windows: Vec<HWND> = Vec::new();
        EnumWindows(Some(collect), LPARAM(&raw mut windows as isize)).unwrap();
        windows.retain(|window| {
            let mut owner = 0;
            GetWindowThreadProcessId(*window, Some(&mut owner));
            owner == process
        });
        assert!(!windows.is_empty());
        let send = |window: HWND, message, end: usize| {
            let mut answer = 0;
            let sent = SendMessageTimeoutW(
                window,
                message,
                WPARAM(end),
                LPARAM(0),
                SMTO_NORMAL,
                5000,
                Some(&mut answer),
            );
            (sent.0 != 0).then_some(answer)
        };
        // 1 つでも断れば、Windows は終了を止めて利用者に尋ねる。
        for window in &windows {
            assert_eq!(send(*window, WM_QUERYENDSESSION, 0), Some(1));
        }
        // 途中でプロセスが終わるので、返事は無くてよい。
        for window in &windows {
            send(*window, WM_ENDSESSION, 1);
        }
    }
}

#[cfg(target_os = "macos")]
fn end_session(process: u32) {
    let id = i32::try_from(process).unwrap();
    let app = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(id);
    assert!(app.unwrap().terminate());
}

#[cfg(windows)]
#[test]
fn starting_at_login_follows_the_windows_settings() {
    use windows_registry::{Type, CURRENT_USER};

    let app = App::start(None);
    let name = format!(
        "app.imanect.shiki.desktop.preview.{}",
        app.dir().file_name().unwrap().to_string_lossy()
    );
    let windows = r"Software\Microsoft\Windows\CurrentVersion";
    let run = CURRENT_USER.create(format!(r"{windows}\Run")).unwrap();
    let approved = CURRENT_USER
        .create(format!(r"{windows}\Explorer\StartupApproved\Run"))
        .unwrap();
    // メニューを開くたびに、OS の今の設定が出る。
    assert_eq!(open_menu(&app), "autostart-on");
    app.menu("autostart-on");
    wait_for("入る", || run.get_string(&name).is_ok());
    let command = run.get_string(&name).unwrap();
    assert!(
        command.ends_with("shiki-desktop.exe\" --hidden"),
        "{command}"
    );
    wait_for("入った印", || open_menu(&app) == "autostart-off");

    // タスクマネージャーで外したときに付く印。
    let mark = [3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    approved.set_bytes(&name, Type::Bytes, &mark).unwrap();
    assert_eq!(open_menu(&app), "autostart-on");
    app.menu("autostart-on");
    wait_for("外された印が消える", || {
        approved.get_value(&name).is_err()
    });
    wait_for("入った印", || open_menu(&app) == "autostart-off");

    app.menu("autostart-off");
    wait_for("外れる", || run.get_value(&name).is_err());
    wait_for("外れた印", || open_menu(&app) == "autostart-on");
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn the_right_click_menu_has_no_browser_items() {
    let world = World::new();
    let app = connected(&world);
    // 戻る先を作っておく（無いと「戻る」は元から出ない）。
    app.go("web", "/next");
    app.eval(
        "web",
        "document.body.style.margin = 0; document.body.innerHTML = '\
         <a href=\"/link\" style=\"display:block;height:150px\">リンク</a>\
         <textarea style=\"display:block;height:150px;width:300px\">文字</textarea>\
         <div style=\"height:200px\"></div>'; 1",
    );
    let logged = |kind: &str| -> Vec<String> {
        let events = app.events();
        let of_kind = events.iter().filter_map(|e| e.strip_prefix(kind));
        of_kind.map(str::to_owned).collect()
    };
    let mut before = String::new();
    // 何も残らず、メニューが出なかった後も、次の右クリックが効くことまで見る。
    for (number, y) in [450, 75, 225, 450].into_iter().enumerate() {
        // 前のメニューが閉じ切るのを待つ。閉じる途中の右クリックは、WebKit が捨てる。
        std::thread::sleep(Duration::from_secs(1));
        app.command(json!({ "right_click": { "window": "web", "x": 20, "y": y } }));
        wait_for("右クリックのメニュー", || {
            logged("context-menu ").len() > number
        });
        before = logged("context-menu-before ")[number].to_lowercase();
        let after = logged("context-menu ")[number].to_lowercase();
        println!("{y}: {before} → {after}");
        // Windows は項目の名前、macOS は識別子がそのまま並ぶ。
        for item in after.split(',') {
            let item = item.trim_start_matches("wkmenuitemidentifier");
            let browser = [
                "back",
                "goback",
                "forward",
                "goforward",
                "reload",
                "inspectelement",
                "print",
                "saveas",
                "openlinkinnewwindow",
                "searchweb",
            ];
            assert!(!browser.contains(&item), "{item}: {after}");
        }
        match y {
            75 => assert!(after.contains("copylink"), "{after}"),
            225 => assert!(after.contains("paste"), "{after}"),
            _ => assert_eq!(after, ""),
        }
    }
    // 元のメニューには出ていたことも確かめる（出ていないものを「外せた」と数えない）。
    assert!(before.contains("reload"), "{before}");

    // ページが独自のメニューを出したときは、何もしない。
    app.eval(
        "web",
        "addEventListener('contextmenu', (e) => { e.preventDefault(); window.own = true }); 1",
    );
    app.command(json!({ "right_click": { "window": "web", "x": 20, "y": 450 } }));
    wait_for("画面のメニュー", || {
        app.eval("web", "window.own") == json!(true)
    });
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(logged("context-menu ").len(), 4);
}

#[cfg(target_os = "macos")]
#[test]
fn a_full_screen_window_is_hidden_after_it_leaves_full_screen() {
    let world = World::new();
    let app = connected(&world);
    app.command(json!({ "fullscreen": { "window": "web" } }));
    app.wait_look("web", "fullscreen", true);
    std::thread::sleep(Duration::from_secs(3));
    hide(&app);
    app.menu("open");
    app.wait_look("web", "visible", true);
    assert_eq!(app.look("web")["fullscreen"], json!(false));
}
