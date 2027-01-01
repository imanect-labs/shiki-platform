//! 本物の Windows の画面で、起動・日本語入力・通知を人と同じように操作し、写真を撮る試し。
//!
//! 必須の CI では動かさない（`#[ignore]`）。`.github/workflows/desktop-windows-screen.yml` が、使い捨ての
//! ランナーで動かす。入っている試作アプリの設定を消し、ほかの窓を最小化するので、手元の PC では動かさない。
//! 分かったことは docs/desktop/webview-poc.md。
#![cfg(all(windows, feature = "e2e"))]
#![allow(clippy::unwrap_used, clippy::panic, unsafe_code)]

mod screen;
#[allow(unused_imports)]
#[path = "../support/mod.rs"]
mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use screen::{Photo, Window};
use serde_json::{json, Value};
use support::{wait_for, App, World};

const ENTER: u16 = 0x0D;
const SPACE: u16 = 0x20;
const IME_ON: u16 = 0x16;
const BACKSPACE: u16 = 0x08;
/// 単独では何も起こさないキー。ここまでの入力が済んだ区切りに使う。
const CONTROL: u16 = 0x11;

/// 1 色だけの写真を「撮れた」にしない。いちばん多い色のほかが、これだけ（千分率）はあること。
const DETAIL: usize = 20;
/// 画面に出ている絵と窓の絵が、これだけ（千分率）は同じこと。変換の候補の一覧が重なる分は違ってよい。
const LIKENESS: usize = 800;

/// GitHub の使い捨てのランナーか。設定を消し、ほかの窓を閉じるので、手元の PC では何もせずに止める。
fn is_disposable(variable: impl Fn(&str) -> Option<String>) -> bool {
    variable("GITHUB_ACTIONS").as_deref() == Some("true")
        && variable("RUNNER_ENVIRONMENT").as_deref() == Some("github-hosted")
}

fn folder(variable: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(variable).unwrap())
}

/// インストーラーで入れた、配るビルドのアプリ。テスト用の口は無いので、画面とキー入力だけで動かす。
struct Installed;

impl Installed {
    /// 初めての人（`None`）か、前にアドレスを入れた人として、スタートメニューの項目から開く。
    fn open(address: Option<&str>) -> Self {
        let app = Self;
        app.close();
        for place in ["APPDATA", "LOCALAPPDATA"] {
            let dir = folder(place).join("app.imanect.shiki.desktop.preview");
            if dir.exists() {
                // 終わったばかりの WebView が、しばらくファイルを握っている。
                wait_for("前の設定の片付け", || {
                    std::fs::remove_dir_all(&dir).is_ok()
                });
            }
        }
        if let Some(address) = address {
            let dir = folder("APPDATA").join("app.imanect.shiki.desktop.preview");
            std::fs::create_dir_all(&dir).unwrap();
            let settings = json!({ "address": address }).to_string();
            std::fs::write(dir.join("settings.json"), settings).unwrap();
        }
        let shortcut = folder("APPDATA")
            .join("Microsoft/Windows/Start Menu/Programs/Shiki Desktop Preview.lnk");
        assert!(shortcut.exists(), "スタートメニューに無い: {shortcut:?}");
        Command::new("cmd")
            .args(["/c", "start", ""])
            .arg(shortcut)
            .status()
            .unwrap();
        app
    }

    fn close(&self) {
        // 動いていなければ失敗してよい。
        Command::new("taskkill")
            .args(["/F", "/T", "/IM", "shiki-desktop.exe"])
            .output()
            .unwrap();
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        self.close();
    }
}

fn app_window(title: &str) -> Window {
    let mut found = None;
    wait_for(&format!("アプリの窓「{title}」"), || {
        found = screen::windows()
            .into_iter()
            .find(|window| window.class == "Tauri Window" && window.title == title);
        found.is_some()
    });
    found.unwrap()
}

/// 画面全体と窓だけの写真を撮る。中身が描かれるまで待ち、描かれなければ落とす。
///
/// 画面の側だけを見ると、窓が描かれる前に透けて見える壁紙を、中身と取り違える。両方に中身があり、同じ絵であることを見る。
fn photograph(window: &Window, name: &str) {
    let [left, top, right, bottom] = window.area;
    // 枠と題の帯を除いた、アプリの中身のうち、画面に入っている所。
    let (width, height) = screen::size();
    let inside = [
        (left + 10).max(0),
        (top + 60).max(0),
        (right - 10).min(width),
        (bottom - 10).min(height),
    ];
    let inside_alone = [
        inside[0] - left,
        inside[1] - top,
        inside[2] - left,
        inside[3] - top,
    ];
    let mut photos = None;
    wait_for(&format!("{name} の中身が描かれる"), || {
        let (whole, alone) = (Photo::screen(), Photo::window(window));
        let (shown, body) = (whole.crop(inside), alone.crop(inside_alone));
        let drawn = shown.detail() >= DETAIL
            && body.detail() >= DETAIL
            && shown.likeness(&body) >= LIKENESS;
        photos = Some((whole, alone));
        drawn
    });
    let (whole, alone) = photos.unwrap();
    whole.save(&format!("{name}-screen"));
    alone.save(&format!("{name}-window"));
}

/// どのテストも、Windows の状態に触る前にここを通る。
fn prepare() -> World {
    assert!(
        is_disposable(|name| std::env::var(name).ok()),
        "GitHub の使い捨てのランナーだけで動かす（アプリの設定を消し、ほかの窓を閉じる）"
    );
    assert!(
        std::env::var_os("SHIKI_DESKTOP_SHOTS").is_some(),
        "写真の置き場所が無い"
    );
    screen::use_real_pixels();
    screen::clear_desktop();
    let world = World::new();
    world.shiki.set_home(include_str!("home.html"));
    world
}

/// 終わるときに証拠を残す。落ちたときの画面にアプリが写るよう、アプリより後に作る（先に片付く）。
struct Evidence<'a> {
    world: &'a World,
    name: &'static str,
}

impl Drop for Evidence<'_> {
    /// 画面に届いた出来事を残す。途中で落ちたときは、そのときの画面も残す。
    fn drop(&mut self) {
        let events = self.world.shiki.page_events();
        let lines: Vec<_> = events.iter().map(Value::to_string).collect();
        let path = folder("SHIKI_DESKTOP_SHOTS").join(format!("{}-events.jsonl", self.name));
        if let Err(error) = std::fs::write(path, lines.join("\n")) {
            eprintln!("出来事を残せない: {error}");
        }
        if std::thread::panicking() {
            Photo::screen().save(&format!("{}-failed", self.name));
        }
    }
}

#[test]
#[ignore = "使い捨ての Windows だけで動かす"]
fn the_installed_app_opens_and_connects() {
    let world = &prepare();
    let _app = Installed::open(None);
    let _evidence = Evidence {
        world,
        name: "start",
    };
    let setup = app_window("Shiki");
    wait_for("アプリが手前に出る", || {
        screen::foreground().process == setup.process
    });
    photograph(&setup, "start-1-first");

    // 入力欄には、開いたときから入力できる。
    screen::type_text(&world.shiki.origin());
    sleep(Duration::from_millis(500));
    photograph(&setup, "start-2-address");
    screen::press(ENTER);
    let web = app_window("テスト");
    world.shiki.wait_hit("/");
    wait_for("画面が動き始める", || {
        !world.shiki.page_events().is_empty()
    });
    photograph(&web, "start-3-connected");
}

/// 画面が送ってきた出来事を、`target` の入力欄の分だけ見る。
struct Field<'a> {
    world: &'a World,
    target: &'a str,
    /// この番号より後の出来事だけを見る。
    after: u64,
}

impl Field<'_> {
    fn events(&self, kind: &str) -> Vec<Value> {
        let mut events = self.world.shiki.page_events();
        events.retain(|event| {
            event["target"] == self.target
                && event["type"] == kind
                && event["seq"].as_u64().unwrap() >= self.after
        });
        events
    }

    fn wait(&self, what: &str, kind: &str, test: impl Fn(&Value) -> bool) -> Value {
        let mut found = None;
        wait_for(&format!("{}: {what}", self.target), || {
            found = self.events(kind).into_iter().rfind(&test);
            found.is_some()
        });
        found.unwrap()
    }
}

fn is_mark(event: &Value) -> bool {
    event["type"] == "keydown" && event["button"] == "ControlLeft"
}

/// 区切りのキーが `marks` 回を超えて届き、そこまでの記録に抜けが無いか。
fn has_caught_up(events: &[Value], marks: usize) -> bool {
    let arrived = events.iter().filter(|event| is_mark(event)).count() > marks;
    let whole = (0..).zip(events).all(|(at, event)| event["seq"] == at);
    arrived && whole
}

/// ここまでのキー入力と、それで起きたことの記録が、すべて届くのを待つ。「起きていない」を調べる前に呼ぶ。
///
/// 入力は順に処理され、記録も起きた順に届く。後から押した区切りのキーの記録が届けば、前の Enter が起こしたことは、
/// 送信も含めてすべて届いている。時間を置いて待つだけでは、遅れて届く送信を見落とす。
fn catch_up(world: &World) {
    let marks = world.shiki.page_events();
    let marks = marks.iter().filter(|event| is_mark(event)).count();
    screen::press(CONTROL);
    wait_for("ここまでの記録", || {
        has_caught_up(&world.shiki.page_events(), marks)
    });
}

#[test]
fn a_late_report_of_sending_is_waited_for() {
    let key = |seq: u64, button: &str| json!({ "seq": seq, "type": "keydown", "button": button });
    let (enter, sent) = (key(0, "Enter"), json!({ "seq": 1, "type": "send" }));
    let mark = key(2, "ControlLeft");
    // 変換を決める Enter で誤って送信され、その記録がまだ届いていない。
    assert!(!has_caught_up(std::slice::from_ref(&enter), 0));
    // 途中が抜けたまま、区切りだけが届いても、そろったとはみなさない。
    assert!(!has_caught_up(&[enter.clone(), mark.clone()], 0));
    let all = [enter, sent, mark];
    assert!(has_caught_up(&all, 0));
    assert!(!has_caught_up(&all, 1), "次の区切りは、まだ届いていない");
}

/// 候補の一覧が、変換中の文字のすぐ下かすぐ上にあり、横の範囲も重なっていること。
fn is_beside(
    [list_left, list_top, list_right, list_bottom]: [i32; 4],
    [left, top, right, bottom]: [i32; 4],
) -> bool {
    /// 文字の下線と行の高さの分。1 行（24 点ほど）より小さくする。
    const NEAR: i32 = 16;
    let level = (list_top - bottom).abs() <= NEAR || (list_bottom - top).abs() <= NEAR;
    level && list_left < right && list_right > left
}

/// 候補の一覧が出る前に測った位置を使わない。出来事の届く順にも左右されない。
#[test]
fn a_place_measured_before_the_list_is_not_used() {
    let world = World::new();
    let send = |path: &str, body: Value| {
        let body = body.to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", world.shiki.port())).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nUser-Agent: test\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        stream.read_to_string(&mut String::new()).unwrap();
    };
    let now = |seq: u64, text: &str, right: i32| json!({ "seq": seq, "text": text, "place": [44, 161, right, 185] });
    send("/now", now(0, "きょうのてんき", 173));
    let seen = world.shiki.page_now_count();
    // 一覧が出たときに届く途中だった、1 回目の変換の位置。
    send("/now", now(1, "今日の天気", 137));
    // 返事が失われて、もう一度届いた分は数えない。
    send("/now", now(1, "今日の天気", 137));
    // 2 回目の変換の `input` が、`compositionupdate` より先に届く。
    send(
        "/event",
        json!({ "seq": 17, "type": "input", "data": "きょうの天気" }),
    );
    send(
        "/event",
        json!({ "seq": 16, "type": "compositionupdate", "data": "きょうの天気" }),
    );
    send(
        "/event",
        json!({ "seq": 17, "type": "input", "data": "きょうの天気" }),
    );
    assert_eq!(world.shiki.page_events().len(), 2);
    assert_eq!(world.shiki.page_now_after(seen), None);
    send("/now", now(2, "きょうの天気", 131));
    let found = world.shiki.page_now_after(seen);
    assert_eq!(found, Some(now(2, "きょうの天気", 131)));
}

#[test]
fn a_candidate_list_away_from_the_text_is_noticed() {
    // 実際に撮れた位置（文字は幅 87 点、一覧は幅 132 点）。
    let text = [44, 245, 131, 269];
    assert!(is_beside([2, 269, 134, 525], text));
    assert!(is_beside([2, -11, 134, 245], text), "上に出る場合");
    assert!(!is_beside([381, 269, 513, 525], text), "右へ 250 点");
    assert!(!is_beside([2, 319, 134, 575], text), "下へ 50 点");
}

#[test]
fn only_a_hosted_runner_is_disposable() {
    let on = |actions: Option<&'static str>, kind: Option<&'static str>| {
        is_disposable(|name| match name {
            "GITHUB_ACTIONS" => actions.map(str::to_owned),
            "RUNNER_ENVIRONMENT" => kind.map(str::to_owned),
            _ => None,
        })
    };
    assert!(on(Some("true"), Some("github-hosted")));
    assert!(!on(None, None), "手元の PC");
    assert!(!on(Some("true"), Some("self-hosted")));
    assert!(!on(None, Some("github-hosted")));
}

/// 日本語入力をオンにし、1 文字打って本当に変換中になるのを確かめてから消す。次に起きる出来事の番号を返す。
///
/// 入れたばかりの IME は、アプリで初めて使うときに読み込みが遅れ、オンにするキーが効かずに英字が入ることがある。
fn turn_input_method_on(world: &World, target: &str) -> u64 {
    let next = || world.shiki.page_events().len() as u64;
    for attempt in 1..=10 {
        let field = Field {
            world,
            target,
            after: next(),
        };
        screen::press(IME_ON);
        sleep(Duration::from_millis(500));
        screen::type_keys("a");
        field.wait("打った文字が届く", "input", |_| true);
        let on = !field.events("compositionstart").is_empty();
        // Esc だと、1 回目は IME の予測の一覧が閉じるだけで、文字が残ることがある。
        screen::press(BACKSPACE);
        wait_for("打った文字が消える", || {
            let events = world.shiki.page_events();
            events.last().is_some_and(|event| event["text"] == "")
        });
        catch_up(world);
        if on {
            println!("{target}: 日本語入力が {attempt} 回目でオンになった");
            return next();
        }
    }
    panic!("日本語入力がオンにならない: {target}");
}

fn type_japanese(world: &World, target: &str, web: &Window) {
    let field = Field {
        world,
        target,
        after: turn_input_method_on(world, target),
    };

    screen::type_keys("kyounotenki");
    let typed = field.wait(
        "ひらがなが変換中になる",
        "compositionupdate",
        |event| event["data"] == "きょうのてんき",
    );
    sleep(Duration::from_millis(500));
    photograph(web, &format!("ime-{target}-1-composing"));

    // IME は前の回の選び方を覚えるので、どの漢字になるかは決めない（「今日の天気」「きょうの天気」など）。
    screen::press(SPACE);
    field.wait("漢字に変わる", "compositionupdate", |event| {
        let text = event["data"].as_str().unwrap();
        event["seq"].as_u64() > typed["seq"].as_u64() && text.contains("天気")
    });
    // 2 回目で候補の一覧が開く。
    screen::press(SPACE);
    let mut candidates = None;
    wait_for(&format!("{target}: 候補の一覧"), || {
        candidates = screen::windows()
            .into_iter()
            .find(|window| window.class == "mscandui40.candidate");
        candidates.is_some()
    });
    sleep(Duration::from_millis(500));
    photograph(web, &format!("ime-{target}-2-candidates"));
    // 一覧が出た後に測った、いま変換中の文字の位置と比べる。
    let seen = world.shiki.page_now_count();
    let mut shown = None;
    wait_for(&format!("{target}: 変換中の文字の位置"), || {
        shown = world.shiki.page_now_after(seen);
        shown.is_some()
    });
    let shown = shown.unwrap();
    assert_eq!(shown["target"], target);
    let text: [i32; 4] = serde_json::from_value(shown["place"].clone()).unwrap();
    let list = candidates.unwrap().area;
    println!(
        "変換中の文字 {} の位置 {text:?} 候補の一覧 {list:?}",
        shown["text"]
    );
    assert!(is_beside(list, text), "候補の一覧が文字から離れている");

    screen::press(ENTER);
    let settled = field.wait("変換が決まる", "compositionend", |_| true);
    catch_up(world);
    photograph(web, &format!("ime-{target}-3-settled"));
    assert!(
        field.events("send").is_empty(),
        "変換中の Enter で送信された"
    );
    let text = settled["data"].as_str().unwrap().to_owned();
    assert!(!text.is_empty());
    // 位置を測った文字は、一覧を出していた（いま決まった）文字そのものだった。
    assert_eq!(shown["text"], text);

    // 続けてもう 1 文。前の文と合わせて、二重も欠けも無いこと。
    screen::type_keys("desu");
    screen::press(ENTER);
    wait_for("2 つ目の文が決まる", || {
        field.events("compositionend").len() == 2
    });
    catch_up(world);
    assert!(
        field.events("send").is_empty(),
        "変換中の Enter で送信された"
    );
    screen::press(ENTER);
    catch_up(world);
    let sent = field.events("send");
    assert_eq!(sent.len(), 1, "1 回だけ送信される");
    assert_eq!(sent[0]["text"], format!("{text}です"));
    photograph(web, &format!("ime-{target}-4-sent"));
}

#[test]
#[ignore = "使い捨ての Windows だけで動かす"]
fn japanese_is_typed_with_the_real_input_method() {
    let world = &prepare();
    let _app = Installed::open(Some(&world.shiki.origin()));
    let _evidence = Evidence { world, name: "ime" };
    let web = app_window("テスト");
    let field = Field {
        world,
        target: "field",
        after: 0,
    };
    field.wait("画面が動き始める", "ready", |_| true);
    photograph(&web, "ime-0-ready");
    for target in ["field", "chat"] {
        let place = field.events("ready")[0][target].clone();
        let at = |index: usize| place[index].as_i64().unwrap() as i32;
        screen::click(((at(0) + at(2)) / 2, (at(1) + at(3)) / 2));
        Field {
            world,
            target,
            after: 0,
        }
        .wait("入力欄が選ばれる", "focus", |_| true);
        type_japanese(world, target, &web);
    }
}

#[test]
#[ignore = "使い捨ての Windows だけで動かす"]
fn a_notification_is_shown_and_opens_the_app() {
    const TEXT: &str = "承認待ちが 1 件あります";
    let world = &prepare();
    let app = App::start(Some(&world.shiki.origin()));
    let _evidence = Evidence {
        world,
        name: "notification",
    };
    let web = app_window("テスト");
    world.shiki.wait_hit("/");
    web.minimize();
    wait_for("アプリが後ろへ下がる", || {
        screen::foreground().process != web.process
    });

    let listed = |tag: &str| {
        let tags = app.command(json!("notifications"));
        tags.as_array().unwrap().iter().any(|listed| listed == tag)
    };
    // 途中で落ちた前の回の通知が残っていても、数え間違えない。
    app.command(json!("clear_notifications"));
    let tag = format!("test-{}", std::process::id());
    assert!(!listed(&tag));
    app.command(json!({ "notify": { "tag": tag, "text": TEXT, "path": "/approvals" } }));
    app.wait_event(&format!("notification submitted {tag}"));
    wait_for("今回の通知が一覧に残る", || listed(&tag));
    let mut toast = None;
    wait_for("通知が画面に出る", || {
        toast = screen::windows()
            .into_iter()
            .filter(|window| window.class == "Windows.UI.Core.CoreWindow")
            .find(|window| screen::texts(window).iter().any(|text| text.contains(TEXT)));
        toast.is_some()
    });
    // 右から滑り込んで止まるのを待つ。
    sleep(Duration::from_millis(800));
    let toast = toast.unwrap();
    println!("通知の窓: {toast:?}");
    let photo = Photo::screen();
    photo.save("notification-1-shown");
    assert!(photo.crop(toast.area).detail() >= DETAIL);

    screen::click(toast.center());
    app.wait_event(&format!("notification activated {tag}"));
    app.wait_url("web", &world.shiki.url("/approvals"));
    wait_for("アプリが前に出る", || {
        screen::foreground().process == web.process
    });
    world.shiki.wait_hit("/approvals");
    sleep(Duration::from_secs(1));
    Photo::screen().save("notification-2-opened");

    // 片付けが本当に効くことも、残した通知で確かめる。
    app.command(json!({ "notify": { "tag": "left", "text": "片付ける通知", "path": "/" } }));
    wait_for("片付ける前の通知", || listed("left"));
    app.command(json!("clear_notifications"));
    wait_for("通知の片付け", || {
        app.command(json!("notifications")) == json!([])
    });
}
