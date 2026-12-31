//! 同梱画面だけが呼べるコマンド。権限は `capabilities/setup.json`。

use serde::Serialize;
use shiki_desktop_policy::{Policy, ServerAddress};
use tauri::{AppHandle, State, WebviewWindow};

use crate::probe::{self, Failure};
use crate::state::{AppState, Screen};
use crate::windows::{self, Opening};

#[derive(Serialize)]
pub struct SetupState {
    address: Option<String>,
    /// 開いたらすぐ、保存したアドレスへつなぎに行くか。
    connect_now: bool,
    /// Web の窓が後ろにあり、変えずに戻れるか。
    can_cancel: bool,
    lost: Option<String>,
}

#[tauri::command]
pub fn setup_state(state: State<'_, AppState>) -> SetupState {
    let state = state.lock();
    let address = state.settings.address().map(|a| a.as_str().to_owned());
    SetupState {
        connect_now: state.screen == Screen::Start && address.is_some(),
        can_cancel: state.screen == Screen::Edit && state.policy.is_some(),
        lost: match &state.screen {
            Screen::Lost(message) => Some(message.clone()),
            _ => None,
        },
        address,
    }
}

#[tauri::command]
pub async fn connect(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
) -> Result<(), Failure> {
    let refuse = |message: String| Failure { message, hint: "" };
    let server = ServerAddress::parse(&address).map_err(|error| refuse(error.to_string()))?;
    let (number, lost, unanswered) = {
        let mut inner = state.lock();
        let number = inner.restart_connection();
        inner.connecting = true;
        let same = inner.policy.as_ref().map(Policy::server) == Some(&server);
        (
            number,
            matches!(inner.screen, Screen::Lost(_)),
            same && inner.unanswered,
        )
    };
    let mut login = probe::find_login(&server).await;
    if unanswered && login.is_ok() {
        // 出ている画面を開き直したときの確認が失敗していた。その画面は読み込み直さないので、ログインの入口だけでなく、
        // 失敗したのと同じ所が答えることを、ここで確かめる。
        if let Err(failure) = probe::is_available(&server, server.url()).await {
            login = Err(failure);
        }
    }
    let opening = {
        let mut inner = state.lock();
        if inner.connection != number {
            // 待っているあいだに、もう一度頼まれたか（画面が読み込み直されると、WebView が自動で頼み直すこともある）、
            // 接続先を変え始めた。後の方に任せる。
            return Ok(());
        }
        inner.connecting = false;
        let login = login?;
        let changed = inner.policy.as_ref().map(Policy::server) != Some(&server);
        let resume = std::mem::take(&mut inner.resume);
        inner.screen = Screen::Start;
        inner.settings.set_address(server.clone());
        inner.unanswered = false;
        inner.policy = Some(Policy::new(server, login));
        match (changed, lost) {
            (true, _) => {
                // 前の Shiki を見ていた確認は、もう要らない。
                for (_, check) in std::mem::take(&mut inner.checks) {
                    check.task.abort();
                }
                Opening::NewServer
            }
            (false, true) => Opening::Retry(resume),
            (false, false) => Opening::Home,
        }
    };
    windows::show_web(&app, opening)
        .map_err(|error| refuse(format!("画面を開けませんでした（{error}）。")))
}

#[tauri::command]
pub fn cancel_setup(state: State<'_, AppState>, window: WebviewWindow) -> tauri::Result<()> {
    if state.lock().policy.is_some() {
        windows::close_setup(&window)?;
    }
    Ok(())
}
