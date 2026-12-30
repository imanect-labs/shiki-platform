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
    let login = probe::find_login(&server).await?;
    let opening = {
        let mut inner = state.lock();
        let changed = inner.policy.as_ref().map(Policy::server) != Some(&server);
        let lost = matches!(inner.screen, Screen::Lost(_));
        let resume = std::mem::take(&mut inner.resume);
        inner.screen = Screen::Start;
        if let Err(error) = inner.settings.set_address(server.clone()) {
            // 覚えられなくても、今回つなぐことはできる。次に開いたときにもう一度聞くだけ。
            eprintln!("アドレスを保存できませんでした: {error}");
        }
        inner.policy = Some(Policy::new(server, login));
        match (changed, lost) {
            (true, _) => Opening::NewServer,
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
        window.close()?;
    }
    Ok(())
}
