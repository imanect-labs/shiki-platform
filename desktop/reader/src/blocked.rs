//! 読まない相手の一覧。ここ 1 か所に置く。
//!
//! 名前で見分けるので、名前を変えた実行ファイルや、ブラウザの中で動くもの（Web のパスワード管理や
//! リモートデスクトップ）は止められない。

use std::fmt;

/// 読まない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockReason {
    Shiki,
    Terminal,
    PasswordManager,
    RemoteDesktop,
    /// 呼ぶ側が足したもの。
    Added,
}

impl fmt::Display for BlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Shiki => "Shiki 自身",
            Self::Terminal => "ターミナル",
            Self::PasswordManager => "パスワード管理",
            Self::RemoteDesktop => "リモートデスクトップ",
            Self::Added => "読まないと決めたアプリ",
        })
    }
}

/// アプリの名前。Windows は実行ファイル名、macOS はバンドル ID。末尾の `*` は「で始まる」。小文字で書く。
const APPS: &[(BlockReason, &[&str])] = &[
    (
        BlockReason::Shiki,
        &["shiki-desktop*", "shiki desktop*", "app.imanect.shiki*"],
    ),
    (
        BlockReason::Terminal,
        &[
            // Windows
            "windowsterminal*",
            "openconsole.exe",
            "conhost.exe",
            "cmd.exe",
            "pwsh.exe",
            "powershell_ise.exe",
            "wezterm*",
            "alacritty*",
            "mintty.exe",
            "putty*",
            "kitty*",
            "hyper.exe",
            "tabby.exe",
            "warp.exe",
            "rio.exe",
            "ttermpro.exe",
            "rlogin.exe",
            "mobaxterm*",
            "securecrt.exe",
            "xshell.exe",
            // macOS
            "com.apple.terminal",
            "com.googlecode.iterm2",
            "com.github.wez.wezterm",
            "org.alacritty",
            "io.alacritty",
            "net.kovidgoyal.kitty",
            "com.mitchellh.ghostty",
            "dev.warp.*",
            "co.zeit.hyper",
            "org.tabby",
        ],
    ),
    (
        BlockReason::PasswordManager,
        &[
            // Windows（下の 3 つは OS のログイン・昇格の画面）
            "1password*",
            "bitwarden*",
            "keepass*",
            "lastpass*",
            "dashlane*",
            "enpass*",
            "keeperpasswordmanager*",
            "nordpass*",
            "protonpass*",
            "proton pass*",
            "roboform*",
            "credentialuibroker.exe",
            "consent.exe",
            "logonui.exe",
            // macOS
            "com.1password.*",
            "com.agilebits.*",
            "com.bitwarden.*",
            "org.keepassxc.*",
            "com.lastpass.*",
            "com.dashlane.*",
            "in.sinew.enpass*",
            "com.callpod.keepermac*",
            "com.nordpass.*",
            "me.proton.pass*",
            "com.apple.keychainaccess",
            "com.apple.passwords",
            "com.apple.securityagent",
        ],
    ),
    (
        BlockReason::RemoteDesktop,
        &[
            // Windows
            "mstsc.exe",
            "msrdc*",
            "vmconnect.exe",
            "teamviewer*",
            "anydesk*",
            "rustdesk*",
            "vncviewer*",
            "tvnviewer.exe",
            "parsecd.exe",
            "wfica32.exe",
            "cdviewer.exe",
            "vmware*",
            "horizon-*",
            "vmplayer.exe",
            "virtualboxvm.exe",
            // macOS
            "com.microsoft.rdc*",
            "com.apple.screensharing",
            "com.apple.remotedesktop",
            "com.teamviewer.*",
            "com.philandro.anydesk",
            "com.carriez.rustdesk",
            "com.realvnc.*",
            "tv.parsec.*",
            "com.citrix.receiver.*",
            "com.vmware.*",
            "com.parallels.*",
            "org.virtualbox.*",
        ],
    ),
];

/// 窓のクラス（Windows）。コンソールの窓は、中で動くプログラムの持ち物に見えるので、名前では見分けられない。
const CLASSES: &[(BlockReason, &str)] = &[
    (BlockReason::Terminal, "consolewindowclass"),
    (BlockReason::Terminal, "pseudoconsolewindow"),
    (BlockReason::Terminal, "cascadia_hosting_window_class"),
    (BlockReason::RemoteDesktop, "tscshellcontainerclass"),
    (BlockReason::PasswordManager, "credential dialog xaml host"),
];

/// 読まない相手。既定の一覧に足すことはできるが、減らすことはできない。
#[derive(Debug, Clone, Default)]
pub struct Blocklist {
    added: Vec<String>,
}

impl Blocklist {
    /// アプリを足す。Windows は実行ファイル名（`example.exe`）、macOS はバンドル ID。末尾の `*` は「で始まる」。
    #[must_use]
    pub fn with_app(mut self, name: &str) -> Self {
        let name = name.trim().to_lowercase();
        // 空と `*` だけの指定は、書き間違いとして捨てる（すべてのアプリが止まってしまう）。
        if !name.trim_end_matches('*').is_empty() {
            self.added.push(name);
        }
        self
    }

    pub(crate) fn app(&self, name: &str) -> Option<BlockReason> {
        let name = name.to_lowercase();
        APPS.iter()
            .find(|(_, rules)| rules.iter().any(|rule| matches(rule, &name)))
            .map(|(reason, _)| *reason)
            .or_else(|| {
                self.added
                    .iter()
                    .any(|rule| matches(rule, &name))
                    .then_some(BlockReason::Added)
            })
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn class(name: &str) -> Option<BlockReason> {
        let name = name.to_lowercase();
        CLASSES
            .iter()
            .find(|(_, class)| *class == name)
            .map(|(reason, _)| *reason)
    }
}

fn matches(rule: &str, name: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == rule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_apps_are_blocked_whatever_the_case() {
        let list = Blocklist::default();
        for (name, reason) in [
            ("WindowsTerminal.exe", BlockReason::Terminal),
            ("com.apple.Terminal", BlockReason::Terminal),
            ("1Password.exe", BlockReason::PasswordManager),
            ("mstsc.exe", BlockReason::RemoteDesktop),
            ("shiki-desktop.exe", BlockReason::Shiki),
        ] {
            assert_eq!(list.app(name), Some(reason), "{name}");
        }
        assert_eq!(list.app("notepad.exe"), None);
        assert_eq!(
            Blocklist::class("ConsoleWindowClass"),
            Some(BlockReason::Terminal)
        );
        assert_eq!(Blocklist::class("Notepad"), None);
    }

    #[test]
    fn rules_are_written_in_lower_case() {
        let apps = APPS.iter().flat_map(|(_, rules)| rules.iter());
        for rule in apps.chain(CLASSES.iter().map(|(_, class)| class)) {
            assert_eq!(*rule, rule.to_lowercase());
        }
    }

    #[test]
    fn callers_can_add_but_not_empty_the_list() {
        let list = Blocklist::default()
            .with_app("Payroll.exe")
            .with_app("com.example.*")
            .with_app("*")
            .with_app(" ");
        assert_eq!(list.app("payroll.EXE"), Some(BlockReason::Added));
        assert_eq!(list.app("com.example.app"), Some(BlockReason::Added));
        assert_eq!(list.app("notepad.exe"), None);
        assert_eq!(list.app("cmd.exe"), Some(BlockReason::Terminal));
    }
}
