//! 読み込みが止まったとき、理由と「もう一度」を出すことの結合テスト。動かし方は `tests/webview.rs` と同じ。
//!
//! Linux（対象外の OS）には WebView の読み込みの結果の受け取り口が無いので、Windows と macOS だけで回す。
#![cfg(all(feature = "e2e", any(windows, target_os = "macos")))]
#![allow(clippy::unwrap_used)]

mod fake;
#[allow(unused_imports)]
#[path = "../support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use fake::{Fake, World};
use serde_json::{json, Value};
use support::{wait_for, App};

const RETRY: &str = "document.getElementById('retry').click(); 1";
const DRAFT: &str = "document.querySelector('textarea')?.value";

/// 元の窓に `/home`、開いた窓に `/child/1` から順に開いて始める。
fn start(world: &World, children: usize) -> App {
    let app = App::start(Some(&world.shiki.origin()));
    wait_for("最初の画面", || world.shiki.count("/") == 1);
    app.go("web", "/home");
    for number in 1..=children {
        app.act("web", &format!("window.open('/child/{number}')"));
        app.go(&format!("web-{number}"), &format!("/child/{number}?ready"));
    }
    app
}

fn go_to(app: &App, window: &str, url: &str) {
    app.act(window, &format!("location.href = '{url}'"));
}

fn wait_windows(app: &App, windows: &[&str]) {
    wait_for(&format!("窓が {windows:?} になる"), || {
        app.windows() == windows
    });
}

/// 移動の応答を待っているあいだに、次の移動を始める。
/// 応答を待つ窓では、WebView2 が JavaScript の結果を返さないので、次の分も先に頼んでおく。
fn go_to_then(app: &App, window: &str, first: &str, second: &str) {
    app.act(
        window,
        &format!(
            "location.href = '{first}'; setTimeout(() => {{ location.href = '{second}'; }}, 1500)"
        ),
    );
}

/// 案内が出ないことは、少し待って確かめる。
fn assert_no_notice(app: &App, windows: &[&str]) {
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(app.windows(), windows);
}

fn write_draft(app: &App, window: &str) {
    app.eval(
        window,
        "document.querySelector('textarea').value = '書きかけ'; 1",
    );
}

/// 認証サーバーの画面で、`nth` 回目のログインを済ませて戻る。
fn finish_login(world: &World, nth: usize) {
    let waiting = world.login.wait_held("/go", nth);
    world.login.answer(waiting, true);
}

/// 戻り先は 1 回ずつ違う値で、どれも 1 回だけ送られる。
fn assert_callbacks_sent_once(shiki: &Fake, count: usize) {
    let hits = shiki.hits();
    let callbacks: Vec<_> = hits
        .iter()
        .filter(|hit| hit.starts_with("/auth/callback?"))
        .collect();
    let distinct: BTreeSet<_> = callbacks.iter().collect();
    assert_eq!(
        (callbacks.len(), distinct.len()),
        (count, count),
        "{hits:?}"
    );
}

#[test]
fn a_server_stopped_during_login_restarts_the_login() {
    let world = World::new();
    let app = start(&world, 0);
    go_to(&app, "web", "/auth/login");
    let waiting = world.login.wait_held("/go", 0);
    // 認証サーバーの画面にいるあいだに、Shiki の側だけが止まる。
    world.shiki.set_down(&["*"]);
    world.login.answer(waiting, true);
    app.wait_text("failure", "エラー 503");
    app.wait_text("failure", "もう一度");

    world.shiki.set_down(&[]);
    app.eval("setup", RETRY);
    finish_login(&world, 1);
    app.wait_url("web", &world.shiki.url("/home"));
    wait_windows(&app, &["web"]);
    assert_callbacks_sent_once(&world.shiki, 2);
    assert_eq!(world.shiki.count("/auth/login"), 2);
}

#[test]
fn a_server_stopped_during_an_account_action_restarts_the_login() {
    let world = World::new();
    let app = start(&world, 0);
    // 操作の入口が止まっている。
    world.shiki.set_down(&["/auth/action"]);
    go_to(&app, "web", "/auth/action?action=password");
    app.wait_text("failure", "エラー 503");
    world.shiki.set_down(&[]);
    app.eval("setup", RETRY);
    finish_login(&world, 0);
    app.wait_url("web", &world.shiki.url("/home"));
    wait_windows(&app, &["web"]);
    assert_eq!(world.shiki.count("/auth/action"), 1);

    // 認証サーバーの画面で操作しているあいだに止まる。
    app.go("web", "/settings");
    go_to(&app, "web", "/auth/action?action=otp");
    let waiting = world.login.wait_held("/go", 1);
    world.shiki.set_down(&["*"]);
    world.login.answer(waiting, true);
    app.wait_text("failure", "エラー 503");
    world.shiki.set_down(&[]);
    app.eval("setup", RETRY);
    finish_login(&world, 2);
    app.wait_url("web", &world.shiki.url("/home"));
    wait_windows(&app, &["web"]);
    assert_eq!(world.shiki.count("/auth/action"), 2);
    assert_callbacks_sent_once(&world.shiki, 3);
}

#[test]
fn a_stopped_login_server_is_named() {
    let world = World::new();
    let app = start(&world, 0);
    world.login.set_down(&["*"]);
    go_to(&app, "web", "/auth/login");
    app.wait_text("failure", "ログインの画面につながらない");
    world.login.set_down(&[]);
    app.eval("setup", RETRY);
    finish_login(&world, 0);
    app.wait_url("web", &world.shiki.url("/home"));
    wait_windows(&app, &["web"]);
}

#[test]
fn only_the_stopped_window_is_loaded_again() {
    let world = World::new();
    let app = start(&world, 2);
    write_draft(&app, "web");
    write_draft(&app, "web-2");
    let counts = || (world.shiki.count("/home"), world.shiki.count("/child/2"));
    let before = counts();

    let stopped = world.shiki.count("/child/1");
    world.shiki.set_down(&["/child/1"]);
    app.act("web-1", "location.reload()");
    app.wait_text("failure", "エラー 503");
    world.shiki.set_down(&[]);
    app.eval("setup", RETRY);
    wait_windows(&app, &["web", "web-1", "web-2"]);
    wait_for("止まった窓の読み直し", || {
        world.shiki.count("/child/1") == stopped + 2
    });
    assert_eq!(counts(), before);
    assert_eq!(app.eval("web", DRAFT), json!("書きかけ"));
    assert_eq!(app.eval("web-2", DRAFT), json!("書きかけ"));

    // 最初の画面とログインの入口だけが止まっていても、ほかの画面を開いている窓には何も出ない。
    world.shiki.set_down(&["/", "/auth/login"]);
    app.go("web-1", "/other");
    app.act("web-1", "location.reload()");
    assert_no_notice(&app, &["web", "web-1", "web-2"]);
    assert_eq!(app.eval("web", DRAFT), json!("書きかけ"));
    assert_eq!(app.eval("web-2", DRAFT), json!("書きかけ"));
}

#[test]
fn only_real_stops_are_reported() {
    let world = World::new();
    let app = start(&world, 0);
    let home = world.shiki.url("/home");

    // 4xx。
    go_to(&app, "web", "/missing");
    app.wait_url("web", &world.shiki.url("/missing"));
    assert_no_notice(&app, &["web"]);

    // アプリが断った移動（直接と、転送の先）。
    app.go("web", "/home");
    go_to(&app, "web", "https://example.invalid/link");
    app.wait_event("external https://example.invalid/link");
    go_to(&app, "web", "/leave");
    app.wait_event("external https://example.invalid/redirected");
    assert_no_notice(&app, &["web"]);

    // ダウンロードと、中身の無い応答。
    go_to(&app, "web", "/file");
    wait_for("添付の要求", || world.shiki.count("/file") == 1);
    assert_no_notice(&app, &["web"]);
    go_to(&app, "web", "/empty");
    wait_for("空の応答の要求", || world.shiki.count("/empty") == 1);
    assert_no_notice(&app, &["web"]);
    assert_eq!(app.url("web"), home);

    // 取りやめた移動と、別の移動に置き換わった移動。
    world.shiki.hold("/slow");
    app.act(
        "web",
        "location.href = '/slow'; setTimeout(() => window.stop(), 1000)",
    );
    let first = world.shiki.wait_held("/slow", 0);
    // 画面が取りやめるのを待ってから、失敗を返す。
    std::thread::sleep(Duration::from_secs(2));
    world.shiki.answer(first, false);
    assert_no_notice(&app, &["web"]);
    go_to_then(&app, "web", "/slow", "/next");
    let second = world.shiki.wait_held("/slow", 1);
    app.wait_url("web", &world.shiki.url("/next"));
    world.shiki.answer(second, false);
    assert_no_notice(&app, &["web"]);

    // 画面の中の枠・画像・通信の失敗。
    let parts = ["/part-frame", "/part-image", "/part-fetch"];
    world.shiki.set_down(&parts);
    app.go("web", "/parts");
    wait_for("中の部品の要求", || {
        parts.iter().all(|part| world.shiki.count(part) >= 1)
    });
    assert_no_notice(&app, &["web"]);
}

#[test]
fn ordinary_navigation_sends_no_extra_request() {
    let world = World::new();
    let app = start(&world, 1);
    for path in ["/one", "/two"] {
        app.go("web", path);
        app.go("web-1", path);
    }
    go_to(&app, "web", "/auth/login");
    finish_login(&world, 0);
    app.wait_url("web", &world.shiki.url("/home"));
    std::thread::sleep(Duration::from_secs(2));
    // アプリ自身の要求は、開くときの接続の確認だけ。
    assert_eq!(world.shiki.app_requests(), ["/auth/login"]);
    assert_eq!(world.login.app_requests(), Vec::<String>::new());
    assert_eq!(app.command(json!("checks")), Value::from(0));
}

#[test]
fn a_late_failure_does_not_reload_healthy_windows() {
    let world = World::new();
    let app = start(&world, 1);

    // 開いた窓の応答が遅れているあいだに、元の窓は正常に読み直せた。
    world.shiki.hold("/slow");
    go_to(&app, "web-1", "/slow");
    let slow = world.shiki.wait_held("/slow", 0);
    let home = world.shiki.count("/home");
    app.act("web", "location.reload()");
    wait_for("元の窓の読み直し", || {
        world.shiki.count("/home") == home + 1
    });
    world.shiki.unhold("/slow");
    world.shiki.answer(slow, false);
    app.wait_text("failure", "エラー 503");
    app.eval("setup", RETRY);
    wait_for("止まった窓の読み直し", || {
        world.shiki.count("/slow") == 2
    });
    wait_windows(&app, &["web", "web-1"]);
    assert_eq!(world.shiki.count("/home"), home + 1);

    // 止まった窓を閉じてからの「もう一度」は、案内を閉じるだけにする。
    world.shiki.set_down(&["/slow"]);
    app.act("web-1", "location.reload()");
    app.wait_text("failure", "エラー 503");
    app.close("web-1");
    wait_windows(&app, &["setup", "web"]);
    world.shiki.set_down(&[]);
    app.eval("setup", RETRY);
    wait_windows(&app, &["web"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(world.shiki.count("/home"), home + 1);
}

#[test]
fn moving_on_or_closing_a_window_drops_its_old_failure() {
    let world = World::new();
    let app = start(&world, 1);

    // 止まった後に、同じ窓で別の画面を開けた。「もう一度」で巻き戻さない。
    world.shiki.set_down(&["/home"]);
    app.act("web", "location.reload()");
    app.wait_text("failure", "エラー 503");
    world.shiki.set_down(&[]);
    // 前の画面はエラーの応答なので、行き先は丸ごと書く。
    let next = world.shiki.url("/next");
    go_to(&app, "web", &next);
    app.wait_url("web", &next);
    std::thread::sleep(Duration::from_secs(1));
    let home = world.shiki.count("/home");
    app.eval("setup", RETRY);
    wait_windows(&app, &["web", "web-1"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.url("web"), next);
    assert_eq!(world.shiki.count("/home"), home);

    // 読み込みの途中で別の画面へ進んだ窓と、閉じた窓の失敗は知らせない。
    world.shiki.hold("/slow");
    let login = world.login.url("/realms/shiki/account");
    go_to_then(&app, "web", "/slow", &login);
    let moved = world.shiki.wait_held("/slow", 0);
    go_to(&app, "web-1", "/slow");
    let closed = world.shiki.wait_held("/slow", 1);
    app.wait_url("web", &login);
    app.close("web-1");
    wait_windows(&app, &["web"]);
    world.shiki.answer(moved, false);
    world.shiki.answer(closed, false);
    assert_no_notice(&app, &["web"]);
    assert_eq!(app.url("web"), login);
}

#[test]
fn overlapping_retries_never_send_a_healthy_window_home() {
    let world = World::new();
    let app = start(&world, 2);
    let home = (world.shiki.count("/"), world.shiki.count("/home"));
    let children = (world.shiki.count("/child/1"), world.shiki.count("/child/2"));

    // 2 枚が時間差で止まる。1 枚目の案内から「もう一度」を押し、それが終わる前に 2 枚目が止まる。
    world.shiki.set_down(&["/child/1"]);
    app.act("web-1", "location.reload()");
    app.wait_text("failure", "エラー 503");
    world.shiki.set_down(&[]);
    world.shiki.hold("/auth/login");
    app.eval("setup", RETRY);
    let old = world.shiki.wait_held("/auth/login", 0);
    world.shiki.set_down(&["/child/2"]);
    app.act("web-2", "location.reload()");
    wait_for("2 枚目の読み込み", || {
        world.shiki.count("/child/2") == children.1 + 1
    });
    std::thread::sleep(Duration::from_secs(1));
    world.shiki.set_down(&[]);
    // 案内の画面が読み込み直されて、もう一度押せてしまった場合。
    app.act("setup", "location.reload()");
    app.wait_text("failure", "もう一度");
    app.eval("setup", RETRY);
    world.shiki.wait_held("/auth/login", 1);
    world.shiki.answer(old, true);
    world.shiki.unhold("/auth/login");

    // 止まった 2 枚だけが続きから開き、元の窓は動かない。
    // 画面が読み込み直されると、WebView が途中の頼みを送り直すことがある。何回重なっても同じ結果になる。
    wait_for("止まった窓の読み直し", || {
        world.shiki.answer_all();
        world.shiki.count("/child/1") >= children.0 + 2
            && world.shiki.count("/child/2") >= children.1 + 2
    });
    wait_windows(&app, &["web", "web-1", "web-2"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!((world.shiki.count("/"), world.shiki.count("/home")), home);
}
