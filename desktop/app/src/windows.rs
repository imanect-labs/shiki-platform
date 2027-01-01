//! 窓を開く・移動を見張る。

use std::collections::BTreeMap;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use shiki_desktop_policy::{Decision, Policy};
#[cfg(not(windows))]
use tauri::webview::DownloadEvent;
use tauri::webview::{NewWindowFeatures, NewWindowResponse, WebviewWindowBuilder};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, Wry};

use crate::load::{self, Verdict};
use crate::state::{AppState, Check, Inner, Screen, Setup};
use crate::{external, geometry, probe, residency};

pub const SETUP: &str = "setup";
pub const WEB: &str = "web";
/// Web の画面から開いた窓。発表者の画面・印刷・アプリの許可など、同時に使うのは数枚。
const MAX_CHILD_WINDOWS: usize = 10;
/// 前の接続先の窓が片付くのを待つ長さ。
const CLOSING: Duration = Duration::from_secs(10);
/// 隠した同梱画面の描画が止まるのを待つ長さ。
#[cfg(target_os = "macos")]
const SETTLING: Duration = Duration::from_millis(500);

fn blank() -> WebviewUrl {
    // `about:blank` は必ず読めるが、型の上では失敗しうるので同梱画面の URL に倒す（権限は付かない）。
    Url::parse("about:blank").map_or_else(|_| WebviewUrl::default(), WebviewUrl::External)
}

/// 主スレッドで行う。同梱画面を隠す・捨てる・開き直すは、どれもここを通して順番に行い、途中に割り込ませない。
fn on_main(
    app: &AppHandle,
    act: impl FnOnce(&AppHandle) -> tauri::Result<()> + Send + 'static,
) -> tauri::Result<()> {
    let handle = app.clone();
    app.run_on_main_thread(move || {
        if let Err(error) = act(&handle) {
            eprintln!("同梱画面を扱えませんでした: {error}");
        }
    })
}

/// 同梱画面を、今の状態で開き直す。
pub fn show_setup(app: &AppHandle) -> tauri::Result<()> {
    on_main(app, open_setup)
}

/// 主スレッドで呼び、窓を作れたかを受け取る。
pub fn open_setup(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(feature = "e2e")]
    crate::e2e::may_open_window()?;
    let existing = app.get_webview_window(SETUP);
    {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        match state.setup {
            Setup::Closing { .. } if existing.is_some() => {
                // もう捨てている。片付いてから開く（下の Destroyed）。
                state.setup = Setup::Closing { reopen: true };
                return Ok(());
            }
            _ => state.setup = Setup::Kept,
        }
    }
    if let Some(window) = existing {
        window.eval("location.reload()")?;
        return residency::bring(&window);
    }
    let builder = WebviewWindowBuilder::new(app, SETUP, WebviewUrl::App("index.html".into()))
        .title("Shiki")
        .inner_size(520.0, 460.0)
        .min_inner_size(400.0, 420.0)
        .center()
        // 同梱画面はどこへも移動しない。
        .on_navigation(is_bundled)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    #[cfg(feature = "e2e")]
    let builder = crate::e2e::configure(builder);
    let window = builder.build()?;
    let handle = app.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::CloseRequested { .. } => {
            let state = handle.state::<AppState>();
            let mut state = state.lock();
            // 途中で閉じられたら、つなぐのもやめる。後から窓が出てこないように。
            // 自分で閉じるときは、その後に頼まれた接続を巻き込まない。
            if !matches!(state.setup, Setup::Closing { .. }) {
                state.restart_connection();
                state.setup = Setup::Closing { reopen: false };
            }
        }
        tauri::WindowEvent::Destroyed => {
            let last = {
                let state = handle.state::<AppState>();
                let mut state = state.lock();
                std::mem::replace(&mut state.setup, Setup::Kept)
            };
            if last == (Setup::Closing { reopen: true }) {
                let app = handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = show_setup(&app) {
                        eprintln!("同梱画面を開けませんでした: {error}");
                    }
                });
            }
        }
        _ => {}
    });
    trim_context_menu(&window)?;
    #[cfg(not(target_os = "macos"))]
    window.hide_menu()?;
    window.set_focus()
}

fn trim_context_menu(window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(windows)]
    window.with_webview(|webview| crate::context_menu::trim(&webview))?;
    #[cfg(target_os = "macos")]
    window.with_webview(|webview| crate::macos::trim_context_menu(&webview))?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = window;
    Ok(())
}

fn is_bundled(url: &Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        // Windows では同梱画面がこの住所になる。
        "http" | "https" => cfg!(windows) && url.host_str() == Some("tauri.localhost"),
        _ => false,
    }
}

/// 接続の確認が済んだ後に、何を開くか。
pub enum Opening {
    /// 接続先が変わった。前の Shiki の画面を残さず、最初の画面から始める。
    NewServer,
    /// 同じ接続先を、もう一度選んだ。最初の画面へ戻る。
    Home,
    /// 途中で止まった窓を、それぞれの行き先から続ける。ここに無い窓は正常なので触らない。
    Retry(BTreeMap<String, Url>),
}

/// 確認の済んだ Shiki を Web の窓で開き、同梱画面を閉じる。主スレッドからは呼ばない（窓の後片付けを待つため）。
pub fn show_web(app: &AppHandle, opening: Opening) -> tauri::Result<()> {
    let Some(server) = app.state::<AppState>().server() else {
        return Ok(());
    };
    let home = server.url().clone();
    let mut targets = match opening {
        Opening::NewServer => {
            for window in child_windows(app) {
                window.close()?;
            }
            // 使い回すと、次の画面が届くまで前の Shiki が見えてしまう。
            discard_web(app)?;
            BTreeMap::from([(WEB.to_owned(), home.clone())])
        }
        Opening::Home => BTreeMap::from([(WEB.to_owned(), home.clone())]),
        Opening::Retry(resume) => resume,
    };
    let target = targets.remove(WEB);
    for (label, url) in targets {
        // 待っているあいだに閉じられた窓は、開き直さない。
        if let Some(child) = app.get_webview_window(&label) {
            child.navigate(url)?;
        }
    }
    match app.get_webview_window(WEB) {
        Some(window) => {
            if let Some(target) = target {
                window.navigate(target)?;
            }
            residency::reveal(&window)?;
        }
        None => {
            let builder = guard(app, WEB)
                .title("Shiki")
                .min_inner_size(geometry::MIN_SIZE.0, geometry::MIN_SIZE.1);
            let window = geometry::build(app, builder)?;
            finish(&window)?;
            app.state::<AppState>().lock().hiding = false;
            window.set_focus()?;
            // 見張りをすべて付け終えてから読み込みを始める。
            window.navigate(target.unwrap_or(home))?;
        }
    }
    // 開いているあいだに、どれかの窓が止まることもある。確かめて閉じるまでを主スレッドで一度に行い、読み込みの
    // 結果（主スレッドに届く）があいだに入って、出すはずの案内が閉じないようにする。
    on_main(app, |app| {
        if matches!(app.state::<AppState>().lock().screen, Screen::Lost(_)) {
            open_setup(app)
        } else {
            close_setup(app)
        }
    })
}

/// 同梱画面を閉じる。
///
/// macOS では、起動して本体の窓に替わるころに WebKit の中で落ちることが、まれにある
/// （`RemoteLayerTreeDrawingAreaProxy::commitLayerTree`。docs/desktop/webview-poc.md §4）。描いている最中の画面を
/// 捨てないよう、先に隠して描画を止めさせ、少し後に捨てる。
#[cfg(target_os = "macos")]
pub fn close_setup(app: &AppHandle) -> tauri::Result<()> {
    on_main(app, |app| {
        let Some(setup) = app.get_webview_window(SETUP) else {
            return Ok(());
        };
        let plan = {
            let state = app.state::<AppState>();
            let mut state = state.lock();
            state.next_check += 1;
            state.setup = Setup::Leaving(state.next_check);
            state.setup
        };
        setup.hide()?;
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(SETTLING).await;
            let discarded = on_main(&app, move |app| {
                // 待っているあいだに開き直されていたら、この予定はもう無い。
                if app.state::<AppState>().lock().setup == plan {
                    discard_setup(app)?;
                }
                Ok(())
            });
            if let Err(error) = discarded {
                eprintln!("同梱画面を閉じられませんでした: {error}");
            }
        });
        Ok(())
    })
}

/// 同梱画面を閉じる。
#[cfg(not(target_os = "macos"))]
pub fn close_setup(app: &AppHandle) -> tauri::Result<()> {
    on_main(app, discard_setup)
}

/// 閉じる知らせは後から届く。それまでに開き直されても使い回さないよう、先に印を付ける。
fn discard_setup(app: &AppHandle) -> tauri::Result<()> {
    let Some(setup) = app.get_webview_window(SETUP) else {
        return Ok(());
    };
    app.state::<AppState>().lock().setup = Setup::Closing { reopen: false };
    setup.close()
}

/// 本体の窓を捨て、片付くまで待つ。
fn discard_web(app: &AppHandle) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window(WEB) else {
        return Ok(());
    };
    geometry::remember(app);
    let (sender, receiver) = channel();
    app.state::<AppState>().lock().web_closed = Some(sender);
    window.destroy()?;
    receiver
        .recv_timeout(CLOSING)
        .map_err(|_| std::io::Error::other("前の画面を閉じられませんでした").into())
}

pub fn edit_address(app: &AppHandle) -> tauri::Result<()> {
    {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        state.restart_connection();
        state.screen = Screen::Edit;
    }
    residency::unhide(app)?;
    show_setup(app)
}

pub fn reload(app: &AppHandle) -> tauri::Result<()> {
    let focused = web_windows(app)
        .into_iter()
        .find(|window| window.is_focused().unwrap_or(false));
    match focused.or_else(|| app.get_webview_window(WEB)) {
        Some(window) => window.reload(),
        None => Ok(()),
    }
}

fn web_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    app.webview_windows()
        .into_values()
        .filter(|window| window.label() != SETUP)
        .collect()
}

fn child_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    let mut windows = web_windows(app);
    windows.retain(|window| window.label() != WEB);
    windows
}

pub type Builder<'a> = WebviewWindowBuilder<'a, Wry, AppHandle>;

/// Web を映すすべての窓に、同じ見張りを付ける。
fn guard<'a>(app: &'a AppHandle, label: &str) -> Builder<'a> {
    let (for_navigation, for_new_window) = (app.clone(), app.clone());
    let own_label = label.to_owned();
    let builder = WebviewWindowBuilder::new(app, label, blank())
        .on_navigation(move |url| allow_navigation(&for_navigation, &own_label, url))
        .on_new_window(move |url, features| open_window(&for_new_window, &url, features))
        .on_document_title_changed(|window, title| {
            let title = if title.is_empty() { "Shiki" } else { &title };
            if let Err(error) = window.set_title(title) {
                eprintln!("窓の題を変えられませんでした: {error}");
            }
        })
        // アプリ側で受けると、Web の画面へのファイルのドラッグが Windows で届かなくなる。
        .disable_drag_drop_handler();
    // Windows の WebView は拡大・縮小を自分で扱う。ほかの OS では画面にスクリプトとコマンドの許可を
    // 渡す作りになるので使わない。
    #[cfg(windows)]
    let builder = builder.zoom_hotkeys_enabled(true);
    // Windows は WebView が持つダウンロードの表示をそのまま使う。macOS は受け手がいないと保存されない。
    #[cfg(not(windows))]
    let builder = {
        let app = app.clone();
        builder.on_download(move |_, event| match event {
            #[cfg(feature = "e2e")]
            DownloadEvent::Requested { url, destination } => {
                crate::e2e::redirect_download(destination);
                allow_download(&app, &url)
            }
            #[cfg(not(feature = "e2e"))]
            DownloadEvent::Requested { url, .. } => allow_download(&app, &url),
            _ => true,
        })
    };
    #[cfg(feature = "e2e")]
    let builder = crate::e2e::configure(builder);
    builder
}

/// 窓ができた後の仕上げ。
fn finish(window: &WebviewWindow) -> tauri::Result<()> {
    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let main = label == WEB;
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Destroyed => {
            #[cfg(target_os = "macos")]
            crate::macos::forget(&label);
            let closed = {
                let state = app.state::<AppState>();
                let mut state = state.lock();
                state.forget(&label);
                main.then(|| state.web_closed.take()).flatten()
            };
            if let Some(closed) = closed {
                // 待ちきれずに去っていたら、知らせなくてよい。
                closed.send(()).ok();
            }
        }
        tauri::WindowEvent::CloseRequested { api, .. } if main => {
            api.prevent_close();
            if let Some(web) = app.get_webview_window(WEB) {
                residency::hide(&app, &web);
            }
        }
        tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) if main => {
            geometry::changed(&app);
        }
        _ => {}
    });
    trim_context_menu(window)?;
    watch_loads(window)
}

/// WebView が伝える読み込みの結果を受け取る。最初の移動の前に呼ぶ。
///
/// Linux（対象外の OS）には受け取り口を作らず、移動のたびに別の通信で確かめる（`allow_navigation`）。
fn watch_loads(window: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let (app, label) = (window.app_handle().clone(), window.label().to_owned());
        let report = move |report| loaded(&app, &label, &report);
        #[cfg(target_os = "macos")]
        {
            let label = window.label().to_owned();
            window.with_webview(move |webview| {
                crate::macos::watch_navigation(label, &webview, report);
            })?;
        }
        #[cfg(windows)]
        window.with_webview(move |webview| {
            if let Err(error) = load::webview2::observe(&webview.controller(), report) {
                eprintln!("読み込みの結果を受け取れません: {error}");
            }
        })?;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = window;
    Ok(())
}

/// 今の接続先の決まりに照らす。ブラウザに渡す数の上限もここで数える。
fn decide(app: &AppHandle, rule: impl FnOnce(&Policy) -> Decision) -> Decision {
    let state = app.state::<AppState>();
    let mut state = state.lock();
    let decision = state.policy.as_ref().map_or(Decision::Refuse, rule);
    if decision == Decision::External && !state.external.allow(Instant::now()) {
        return Decision::Refuse;
    }
    decision
}

/// 窓の中で進めてよいか。よくなければ、ブラウザに渡すか捨てる。
fn admit(decision: Decision, url: &Url) -> bool {
    match decision {
        Decision::InApp => return true,
        Decision::External => external::open(url),
        Decision::Refuse => {
            #[cfg(feature = "e2e")]
            crate::e2e::log("refused", url.as_str());
        }
    }
    false
}

/// 移動とリダイレクトのたびに呼ばれる。`false` なら窓はそのまま。
fn allow_navigation(app: &AppHandle, label: &str, url: &Url) -> bool {
    let allowed = admit(decide(app, |policy| policy.decide(url)), url);
    if allowed {
        if cfg!(any(windows, target_os = "macos")) {
            moved(&mut app.state::<AppState>().lock(), label);
        } else {
            watch(app, label, url, false);
        }
    }
    allowed
}

/// 窓が次の画面へ進み始めた。前の画面の失敗と確認は、もう関係ない。
fn moved(state: &mut Inner, label: &str) {
    state.forget(label);
    if label == WEB {
        state.unanswered = false;
    }
}

/// 枠の中のほかのサイトが返した添付ファイルは、移動の見張りを通らずにここへ来る。
#[cfg(not(windows))]
fn allow_download(app: &AppHandle, url: &Url) -> bool {
    admit(decide(app, |policy| policy.decide_download(url)), url)
}

/// `window.open`・`target="_blank"`。
fn open_window(app: &AppHandle, url: &Url, features: NewWindowFeatures) -> NewWindowResponse<Wry> {
    if !admit(decide(app, |policy| policy.decide(url)), url) {
        return NewWindowResponse::Deny;
    }
    match open_child(app, features) {
        Ok(window) => NewWindowResponse::Create { window },
        Err(error) => {
            eprintln!("新しい窓を開けませんでした: {error}");
            NewWindowResponse::Deny
        }
    }
}

fn open_child(app: &AppHandle, features: NewWindowFeatures) -> tauri::Result<WebviewWindow> {
    if child_windows(app).len() >= MAX_CHILD_WINDOWS {
        return Err(std::io::Error::other("開いている窓が多すぎます").into());
    }
    let label = {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        let number = state.next_window;
        state.next_window += 1;
        format!("{WEB}-{number}")
    };
    let size = features.size();
    let builder = guard(app, &label)
        .title("Shiki")
        .inner_size(1000.0, 760.0)
        // 開いた側の画面とのつながり（`window.opener`）を保つ。発表者の画面とアプリの許可が使う。
        .window_features(features);
    let builder = match size {
        Some(size) => builder.inner_size(size.width.max(320.0), size.height.max(240.0)),
        None => builder,
    };
    let window = builder.build()?;
    finish(&window)?;
    Ok(window)
}

/// WebView が伝えた読み込みの結果を受け取る（主スレッド）。直すのは止まった窓だけで、ほかには触らない。
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn loaded(app: &AppHandle, label: &str, report: &load::Report) {
    // 閉じた窓の結果は要らない。
    if app.get_webview_window(label).is_none() {
        return;
    }
    let quiet = {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        let Some(policy) = &state.policy else { return };
        match load::judge(policy, report) {
            Verdict::Ignore => return,
            Verdict::Shown => {
                state.resume.remove(label);
                return;
            }
            Verdict::Stopped { message, retry } => {
                state.resume.insert(label.to_owned(), retry);
                lose(&mut state, label, message)
            }
        }
    };
    if !quiet {
        // WebView の受け手の中で窓を作ると、Windows では固まる。いったん抜けてから開く。
        let app = app.clone();
        tauri::async_runtime::spawn(async move { tell(&app) });
    }
}

/// 止まった理由を案内に残し、今は知らせずにおくかを返す。
fn lose(state: &mut Inner, label: &str, message: String) -> bool {
    state.screen = Screen::Lost(message);
    // 隠している窓のことで、いきなり窓を出さない。開いたときに知らせる（residency::open）。
    let hidden = label == WEB && state.hiding;
    // 「もう一度」が進んでいる最中なら、案内はもう出ている。その接続が通れば、この窓も一緒に続ける。
    hidden || state.connecting
}

fn tell(app: &AppHandle) {
    if let Err(error) = show_setup(app) {
        eprintln!("つながらないことを知らせる画面を開けませんでした: {error}");
    }
}

/// 別の通信で、Shiki の画面を返せる状態かを裏で確かめる。確認は窓ごとに 1 つだけ進め、窓が次の画面へ進むか
/// 閉じたら、結果を待たずにやめる。
///
/// 使うのは、隠していた窓を開き直したとき（`shown`。読み込みが起きないので、WebView からは何も届かない）と、
/// 読み込みの受け取り口が無い Linux の移動のとき。
fn watch(app: &AppHandle, label: &str, url: &Url, shown: bool) {
    let state = app.state::<AppState>();
    let mut state = state.lock();
    moved(&mut state, label);
    let Some(server) = state.policy.as_ref().map(|p| p.server().clone()) else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https") || !server.is_same_origin(url) {
        return;
    }
    state.next_check += 1;
    let number = state.next_check;
    // 確認は、上の錠を放して番号が控えられてからしか結果を書けない。
    let task = tauri::async_runtime::spawn({
        let (app, label, url) = (app.clone(), label.to_owned(), url.clone());
        async move {
            let result = probe::is_available(&server, &url).await;
            report(&app, label, url, number, result);
        }
    });
    state.checks.insert(
        label.to_owned(),
        Check {
            number,
            shown,
            task,
        },
    );
}

/// 隠していた本体の窓を開いた。止まっていれば知らせるが、出ている画面と書きかけには触らない。
pub fn check_shown(app: &AppHandle) {
    if app.state::<AppState>().lock().checks.contains_key(WEB) {
        // 確認がもう進んでいる（Linux では読み込みの途中も）。その確認が知らせる。
        return;
    }
    let Some(server) = app.state::<AppState>().server() else {
        return;
    };
    // 出ているのが認証サーバーの画面でも、確かめるのは Shiki。
    watch(app, WEB, server.url(), true);
}

/// 確認の結果を受け取る。
fn report(
    app: &AppHandle,
    label: String,
    url: Url,
    number: u64,
    result: Result<(), probe::Failure>,
) {
    let quiet = {
        let state = app.state::<AppState>();
        let mut state = state.lock();
        // やめる合図と行き違いで届いた、古い結果。
        if state.checks.get(&label).map(|check| check.number) != Some(number) {
            return;
        }
        let shown = state.checks.remove(&label).is_some_and(|check| check.shown);
        let Err(failure) = result else { return };
        if shown {
            state.unanswered = true;
        } else {
            state.resume.insert(label.clone(), url);
        }
        lose(&mut state, &label, failure.message)
    };
    if quiet {
        return;
    }
    tell(app);
}
