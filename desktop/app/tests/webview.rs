//! 実物のアプリと、その OS の本物の WebView を動かす結合テスト。
//!
//! 偽の Shiki・認証サーバー・ほかのサイトを localhost に立て、アプリがどこまで開くか、画面の JavaScript が
//! 何を呼べるかを確かめる。`cargo test -p shiki-desktop --features e2e` で動く（画面が要る。Linux は xvfb-run）。
#![cfg(feature = "e2e")]
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use serde_json::{json, Value};
use support::{wait_for, App, Site, World};

/// 画面から呼べるはずのないもの: 同梱画面用のコマンドと、Tauri に組み込まれた全プラグインの全コマンド。
/// 一覧はビルドが書き出す権限の表から取るので、版を上げて増えたものも漏れない。
fn every_command() -> Vec<String> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/gen/schemas/acl-manifests.json"
    );
    let manifests: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut commands = Vec::new();
    for (plugin, manifest) in manifests.as_object().unwrap() {
        for permission in manifest["permissions"].as_object().unwrap().values() {
            for command in permission["commands"]["allow"].as_array().unwrap() {
                let command = command.as_str().unwrap();
                commands.push(if plugin == "__app-acl__" {
                    command.to_owned()
                } else {
                    format!("plugin:{}|{command}", plugin.trim_start_matches("core:"))
                });
            }
        }
    }
    commands.sort();
    commands.dedup();
    assert!(commands.iter().any(|c| c == "connect"), "{commands:?}");
    assert!(
        commands.iter().any(|c| c == "plugin:window|close"),
        "{commands:?}"
    );
    assert!(commands.len() > 100, "{}", commands.len());
    // 権限の表に載らない、Tauri の内側の口。
    commands.push("plugin:__TAURI_CHANNEL__|fetch".to_owned());
    commands
}

/// 画面の JavaScript からの呼び出しがすべて断られることを確かめる。`page` は `/ipc` を開いた画面の報告先の名前。
fn assert_ipc_is_closed(world: &World, page: &str) {
    let report = world.shiki.wait_report(page);
    let results = report.as_object().unwrap();
    assert_eq!(results.len(), every_command().len() + 1, "{page}");
    for (command, outcome) in results {
        let outcome = outcome.as_str().unwrap();
        // 引数の間違いで落ちたのではなく、権限で断られたことまで見る。
        let refused = outcome == "no bridge"
            || outcome.starts_with("rejected")
                && (outcome.contains("not allowed") || command.contains("__TAURI_CHANNEL__"))
            || command == "raw request" && outcome.starts_with("rejected");
        assert!(refused, "{page}: {command} → {outcome}");
    }
}

fn windows(app: &App) -> Vec<String> {
    let value = app.command(json!("windows"));
    value.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn remote_pages_cannot_call_anything_native() {
    let world = World::new();
    world.shiki.set_commands(&every_command());
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");

    app.go("web", "/ipc?page=top");
    assert_ipc_is_closed(&world, "top");

    // 画面の中の枠（ミニアプリや生成 UI の置き場所）と、画面から開いた窓でも同じ。
    app.act("web", "location.href = '/frames'");
    assert_ipc_is_closed(&world, "same-origin-frame");
    // Linux（対象外の OS）の WebView は枠と移動を区別できず、ほかの origin の枠は読み込まれない。
    if cfg!(not(target_os = "linux")) {
        world.other.wait_hit("/ipc");
        assert_ipc_is_closed(&world, "other-origin-frame");
    }

    app.act("web", "window.open('/ipc?page=child')");
    assert_ipc_is_closed(&world, "child");

    // 認証サーバーの画面でも同じ。
    app.act(
        "web",
        &format!(
            "location.href = '{}'",
            world.login.url("/realms/shiki/ipc?page=login")
        ),
    );
    assert_ipc_is_closed(&world, "login");

    // 呼び出しで窓が閉じたり開いたりしていない。
    assert_eq!(windows(&app), ["web", "web-1"]);
}

#[test]
fn only_shiki_and_its_login_open_inside_the_window() {
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    let home = world.shiki.url("/home");

    // ログインの行き来は窓の中で進む。
    app.act("web", "location.href = '/auth/login'");
    world
        .login
        .wait_hit("/realms/shiki/protocol/openid-connect/auth");
    app.wait_url("web", &home);

    let other = |path: &str| world.other.url(path);
    let admin = world.login.url("/admin/");
    let attempts = [
        (
            "リンク",
            format!("location.href = '{}'", other("/link")),
            other("/link"),
        ),
        (
            "リダイレクト",
            format!("location.href = '/redirect?to={}'", other("/redirect")),
            other("/redirect"),
        ),
        (
            "認証サーバーからのリダイレクト",
            format!(
                "location.href = '{}'",
                world.login.url(&format!(
                    "/realms/shiki/redirect?to={}",
                    other("/from-login")
                ))
            ),
            other("/from-login"),
        ),
        (
            "認証サーバーの管理画面",
            format!("location.href = '{admin}'"),
            admin.clone(),
        ),
        (
            "新しい窓",
            format!("window.open('{}')", other("/window")),
            other("/window"),
        ),
    ];
    for (number, (name, script, url)) in attempts.iter().enumerate() {
        app.act("web", script);
        app.wait_event(&format!("external {url}"));
        assert_eq!(windows(&app), ["web"], "{name}");
        assert_eq!(app.url("web"), home, "{name}");
        // ブラウザに渡す数には上限がある。次の試みが数えられないよう、間をあける。
        if number == 3 {
            std::thread::sleep(Duration::from_secs(11));
        }
    }

    // フォームの送信と、空の窓を開いてからの移動。
    app.act("web", &format!(
        "const f = document.createElement('form'); f.method = 'post'; f.action = '{}'; document.body.append(f); f.submit()",
        other("/form"),
    ));
    app.wait_event(&format!("external {}", other("/form")));
    app.act(
        "web",
        &format!(
            "window.w = window.open(''); setTimeout(() => w.location.href = '{}', 300)",
            other("/popup")
        ),
    );
    app.wait_event(&format!("external {}", other("/popup")));
    assert_eq!(app.url("web"), home);
    assert_ne!(app.url("web-1"), other("/popup"));

    // ほかのサイトの画面は、1 度も動いていない（どの画面も、動くと /ran を呼ぶ）。
    for site in [&world.other, &world.login] {
        assert!(!site.hits().contains(&"/ran".to_owned()));
    }
    // 要求も届いていない。Windows の WebView2 だけは、止めた移動の要求（GET）が先に相手へ届くことがある
    // （docs/desktop/webview-poc.md §4）。返事は捨てられ、窓には出ない。
    if cfg!(windows) {
        for request in world.other.requests() {
            assert!(request.starts_with("GET "), "{request}");
        }
    } else {
        assert_eq!(world.other.hits(), Vec::<String>::new());
        assert!(!world.login.hits().contains(&"/admin/".to_owned()));
    }
}

#[test]
fn schemes_that_reach_the_computer_are_never_opened() {
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    let home = world.shiki.url("/home");
    for url in [
        "file:///etc/hosts",
        "tauri://localhost/index.html",
        "http://tauri.localhost/",
        "ms-settings:display",
    ] {
        app.act("web", &format!("location.href = '{url}'"));
        app.act("web", &format!("window.open('{url}')"));
    }
    // 上のどれかが開くとしたら、この移動より前に起きている。
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(app.url("web"), home);
    assert_eq!(windows(&app), ["web"]);
    let opened: Vec<_> = app
        .events()
        .into_iter()
        .filter(|e| e.starts_with("external"))
        .collect();
    // http:// の住所はふつうの Web としてブラウザに渡るだけ（同梱画面は開かない）。
    assert!(
        opened
            .iter()
            .all(|e| e.starts_with("external http://tauri.localhost")),
        "{opened:?}"
    );
}

#[test]
fn a_child_window_of_shiki_keeps_its_opener() {
    // 発表者の画面（空の窓に書き込む）と、ミニアプリの許可（戻り先が opener に知らせる）が使う。
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    app.eval("web", "window.w = window.open('', 'presenter', 'width=640,height=480'); w.document.title = '発表者'");
    assert_eq!(app.eval("web", "w.document.title"), json!("発表者"));
    app.eval("web", "window.addEventListener('message', (e) => { window.got = e.data }); window.open('/opener')");
    wait_for("opener への知らせ", || {
        app.eval("web", "window.got") == json!("hello")
    });
}

#[test]
fn the_address_screen_refuses_unsafe_addresses_and_then_connects() {
    let world = World::new();
    let app = App::start(None);
    app.wait_text("form", "接続先の Shiki");
    let submit = |address: &str| {
        app.eval("setup", &format!(
            "document.getElementById('address').value = {}; document.querySelector('[type=submit]').click()",
            json!(address),
        ));
    };
    for (address, message) in [
        ("", "入力してください"),
        ("http://shiki.example.com", "http:// のアドレスは使えません"),
        ("file:///etc/passwd", "「file:」"),
        ("javascript:alert(1)", "「javascript:」"),
        ("http://tauri.localhost", "http:// のアドレスは使えません"),
    ] {
        submit(address);
        app.wait_text("form-error", message);
    }
    // Shiki ではないサイトにはつながない。
    submit(&world.other.origin());
    app.wait_text("form-error", "Shiki ではない");
    assert_eq!(windows(&app), ["setup"]);

    submit(&world.shiki.origin());
    world.shiki.wait_hit("/");
    wait_for("同梱画面が閉じる", || windows(&app) == ["web"]);

    // 次からは聞かずに開く。
    let dir = app.stop();
    let hits = world.shiki.hits().len();
    let app = App::start_in(dir);
    wait_for("Web の窓だけになる", || windows(&app) == ["web"]);
    wait_for("画面の読み込み", || world.shiki.hits().len() > hits);

    // あとから変えられる。
    let second = World::new();
    app.command(json!({ "menu": { "id": "change-address" } }));
    app.wait_text("form", "キャンセル");
    app.eval("setup", &format!(
        "document.getElementById('address').value = '{}'; document.querySelector('[type=submit]').click()",
        second.shiki.origin(),
    ));
    second.shiki.wait_hit("/");
    app.wait_url("web", &second.shiki.url("/"));
}

#[test]
fn a_stopped_server_shows_the_reason_and_can_be_retried() {
    let world = World::new();
    let port = world.shiki.port();
    world.shiki.stop();
    let app = App::start(Some(&world.shiki.origin()));
    app.wait_text("failure", "Shiki につながりません");
    app.wait_text("failure", "動いていない");
    app.wait_text("failure", "もう一度");
    let retry = "document.getElementById('retry').click()";

    // 止まったままなら、同じ案内に戻る。
    app.eval("setup", retry);
    app.wait_text("failure", "動いていない");

    let shiki = Site::shiki_on(port, &world.login);
    app.eval("setup", retry);
    shiki.wait_hit("/");
    wait_for("同梱画面が閉じる", || windows(&app) == ["web"]);

    // 使っている途中で止まったときも、白い画面のままにしない。戻ったら同じ画面から続ける。
    app.go("web", "/home");
    shiki.stop();
    app.command(json!({ "menu": { "id": "reload" } }));
    wait_for("つながらない案内", || {
        windows(&app).contains(&"setup".to_owned())
    });
    app.wait_text("failure", "動いていない");
    let shiki = Site::shiki_on(port, &world.login);
    app.eval("setup", retry);
    shiki.wait_hit("/home");
    wait_for("同梱画面が閉じる", || windows(&app) == ["web"]);
}

#[test]
fn a_proxy_error_is_retried_in_the_window_that_failed() {
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    app.act("web", "window.open('/child')");
    app.wait_url("web-1", &world.shiki.url("/child"));
    let count = |path: &str| world.shiki.hits().iter().filter(|hit| *hit == path).count();

    // 手前のプロキシは答えるが、Shiki は止まっている。開いた窓だけを読み込み直す。
    let fail_and_retry = |window: &str| {
        world.shiki.set_unavailable(true);
        app.act(window, "location.reload()");
        app.wait_text("failure", "エラー 503");
        world.shiki.set_unavailable(false);
        app.eval("setup", "document.getElementById('retry').click(); 1");
        wait_for("同梱画面が閉じる", || {
            windows(&app) == ["web", "web-1"]
        });
    };
    let (home, child) = (count("/home"), count("/child"));
    fail_and_retry("web-1");
    wait_for("開いた窓の読み直し", || {
        count("/child") >= child + 2
    });
    assert_eq!(app.url("web-1"), world.shiki.url("/child"));
    // 元の窓は、止まっていないので触られない。
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!(count("/home"), home);

    let child = count("/child");
    fail_and_retry("web");
    wait_for("元の窓の読み直し", || count("/home") >= home + 2);
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!(count("/child"), child);
}

const RETRY: &str = "document.getElementById('retry').click(); 1";

/// 元の窓に `/home`、開いた窓に `/child/1` から順に開いて始める。
fn start_with_children(world: &World, children: usize) -> App {
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    for number in 1..=children {
        app.act("web", &format!("window.open('/child/{number}')"));
        app.wait_url(
            &format!("web-{number}"),
            &world.shiki.url(&format!("/child/{number}")),
        );
    }
    app
}

/// 画面が受けた要求の数。アプリ自身の確認は含まない。
fn count(world: &World, path: &str) -> usize {
    world.shiki.hits().iter().filter(|hit| *hit == path).count()
}

#[test]
fn a_late_failure_does_not_reload_healthy_windows() {
    let world = World::new();
    let app = start_with_children(&world, 1);
    let (home, child) = (count(&world, "/home"), count(&world, "/child/1"));

    // 開いた窓の確認が遅れているあいだに、元の窓は正常に開き直せた。
    world.shiki.hold_checks(true);
    app.act("web-1", "location.reload()");
    let slow = world.shiki.wait_check("/", 0);
    world.shiki.hold_checks(false);
    app.act("web", "location.reload()");
    wait_for("元の窓の読み直し", || {
        count(&world, "/home") == home + 1
    });
    world.shiki.answer(slow, false);
    app.wait_text("failure", "エラー 503");
    app.eval("setup", RETRY);
    wait_for("開いた窓の読み直し", || {
        count(&world, "/child/1") >= child + 2
    });
    wait_for("同梱画面が閉じる", || {
        windows(&app) == ["web", "web-1"]
    });
    assert_eq!(count(&world, "/home"), home + 1);

    // 止まった窓を閉じてからの「もう一度」は、案内を閉じるだけにする。
    let top = count(&world, "/");
    world.shiki.set_unavailable(true);
    app.act("web-1", "location.reload()");
    app.wait_text("failure", "エラー 503");
    app.command(json!({ "close": { "window": "web-1" } }));
    wait_for("開いた窓が閉じる", || {
        windows(&app) == ["setup", "web"]
    });
    world.shiki.set_unavailable(false);
    app.eval("setup", RETRY);
    wait_for("同梱画面が閉じる", || windows(&app) == ["web"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!(
        (count(&world, "/"), count(&world, "/home")),
        (top, home + 1)
    );
}

#[test]
fn moving_on_or_closing_a_window_drops_its_old_failure() {
    let world = World::new();
    let app = start_with_children(&world, 1);

    // 止まった後に、同じ窓で別の画面を正常に開けた。その確認が終わる前に「もう一度」が通っても、巻き戻さない。
    world.shiki.set_unavailable(true);
    app.act("web", "location.reload()");
    app.wait_text("failure", "エラー 503");
    world.shiki.set_unavailable(false);
    let home = count(&world, "/home");
    world.shiki.hold_checks(true);
    // Chromium 系（Windows）は中身の無い 503 を自前のエラー画面に替え、そこからは相対の行き先へ移れない。
    let next = world.shiki.url("/next");
    app.act("web", &format!("location.href = '{next}'"));
    let check = world.shiki.wait_check("/", 0);
    app.eval("setup", RETRY);
    let retry = world.shiki.wait_check("/auth/login", 0);
    world.shiki.answer(retry, true);
    wait_for("同梱画面が閉じる", || {
        windows(&app) == ["web", "web-1"]
    });
    world.shiki.answer(check, true);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.url("web"), world.shiki.url("/next"));
    assert_eq!(count(&world, "/home"), home);

    // 確認の途中で認証サーバーの画面へ進んだ窓と、閉じた窓の失敗は、もう知らせない。
    app.act("web", "location.reload()");
    let moved = world.shiki.wait_check("/", 1);
    app.act("web-1", "location.reload()");
    let closed = world.shiki.wait_check("/", 2);
    let login = world.login.url("/realms/shiki/account");
    app.act("web", &format!("location.href = '{login}'"));
    app.wait_url("web", &login);
    app.command(json!({ "close": { "window": "web-1" } }));
    wait_for("開いた窓が閉じる", || windows(&app) == ["web"]);
    world.shiki.answer(moved, false);
    world.shiki.answer(closed, false);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(windows(&app), ["web"]);
    assert_eq!(app.url("web"), login);
}

#[test]
fn overlapping_retries_never_send_a_healthy_window_home() {
    let world = World::new();
    let app = start_with_children(&world, 2);
    let (top, home) = (count(&world, "/"), count(&world, "/home"));
    let children = (count(&world, "/child/1"), count(&world, "/child/2"));

    // 2 枚が時間差で止まる。1 枚目の案内から「もう一度」を押し、それが終わる前に 2 枚目が止まる。
    world.shiki.hold_checks(true);
    app.act("web-1", "location.reload()");
    let first = world.shiki.wait_check("/", 0);
    app.act("web-2", "location.reload()");
    let second = world.shiki.wait_check("/", 1);
    world.shiki.answer(first, false);
    app.wait_text("failure", "エラー 503");
    app.eval("setup", RETRY);
    let old = world.shiki.wait_check("/auth/login", 0);
    world.shiki.answer(second, false);
    // 案内の画面が読み込み直されて、もう一度押せてしまった場合。
    app.act("setup", "location.reload()");
    app.wait_text("failure", "もう一度");
    app.eval("setup", RETRY);
    world.shiki.wait_check("/auth/login", 1);
    world.shiki.answer(old, true);
    world.shiki.hold_checks(false);

    // 止まった 2 枚だけが続きから開き、元の窓は動かない。
    // 画面が読み込み直されると、WebView が途中の頼みを送り直すことがある。何回重なっても同じ結果になる。
    wait_for("止まった窓の読み直し", || {
        world.shiki.answer_all();
        count(&world, "/child/1") >= children.0 + 2 && count(&world, "/child/2") >= children.1 + 2
    });
    wait_for("同梱画面が閉じる", || {
        windows(&app) == ["web", "web-1", "web-2"]
    });
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(app.url("web"), world.shiki.url("/home"));
    assert_eq!((count(&world, "/"), count(&world, "/home")), (top, home));
}

#[test]
fn a_failed_login_entrance_can_be_retried() {
    let world = World::new();
    let app = start_with_children(&world, 0);
    // 画面は動いているが、ログインの入口だけが止まっている。
    world.shiki.set_login_down(true);
    let login = world.shiki.url("/auth/login");
    app.act("web", &format!("location.href = '{login}'"));
    app.wait_text("failure", "エラー 503");
    world.shiki.set_login_down(false);
    app.eval("setup", RETRY);
    world
        .login
        .wait_hit("/realms/shiki/protocol/openid-connect/auth");
    app.wait_url("web", &world.shiki.url("/home"));
}

/// Windows のダウンロードは WebView2 の画面に任せている（docs/desktop/webview-poc.md §4）。
#[cfg(not(windows))]
#[test]
fn only_shiki_can_save_files_from_the_app() {
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    // 枠の中のほかのサイトが添付ファイルを返しても、保存せずにブラウザへ渡す。
    app.go("web", "/attachment-frame");
    app.wait_event(&format!("external {}", world.other.url("/attachment")));
    // Shiki のファイルは保存できる。後から頼んだこちらが済んでも、上のファイルは無い。
    // Linux（対象外の OS）の WebView は保存の合図を出さないので、断る側だけを見る。
    if cfg!(target_os = "macos") {
        app.act(
        "web",
        "const a = document.createElement('a'); a.href = '/attachment'; a.download = 'file.bin'; document.body.append(a); a.click()",
    );
        wait_for("Shiki のファイルの保存", || {
            !app.downloads().is_empty()
        });
        assert_eq!(app.downloads(), ["file.bin"]);
    } else {
        assert!(app.downloads().is_empty());
    }
    assert_eq!(app.url("web"), world.shiki.url("/attachment-frame"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_closed_window_is_released() {
    let world = World::new();
    let app = App::start(Some(&world.shiki.origin()));
    world.shiki.wait_hit("/");
    app.go("web", "/home");
    app.act("web", "window.open('/child')");
    app.wait_url("web-1", &world.shiki.url("/child"));
    assert_eq!(app.command(json!("live_webviews")), json!(2));
    app.command(json!({ "close": { "window": "web-1" } }));
    wait_for("閉じた窓の解放", || {
        app.command(json!("live_webviews")) == json!(1)
    });
}
