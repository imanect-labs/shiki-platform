//! 手元に残す設定。つなぐアドレスだけを持つ（秘密情報は置かない）。

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};
use shiki_desktop_policy::ServerAddress;
use tauri::{AppHandle, Manager};

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    address: Option<String>,
}

pub struct Settings {
    /// 設定の置き場所が分からない環境では `None`（毎回アドレスを聞く）。
    path: Option<PathBuf>,
    address: Option<ServerAddress>,
}

impl Settings {
    pub fn load(app: &AppHandle) -> Self {
        let path = dir(app).map(|dir| dir.join("settings.json"));
        let address = path.as_deref().and_then(read);
        Self { path, address }
    }

    pub fn address(&self) -> Option<&ServerAddress> {
        self.address.as_ref()
    }

    /// 書き込みに失敗しても、動いているあいだは新しいアドレスを使う。「もう一度」が前の接続先を開かないように。
    pub fn set_address(&mut self, address: ServerAddress) -> io::Result<()> {
        let written = match &self.path {
            Some(path) => write(path, &address),
            None => Ok(()),
        };
        self.address = Some(address);
        written
    }
}

fn dir(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(feature = "e2e")]
    if let Some(dir) = crate::e2e::dir() {
        return Some(dir);
    }
    app.path().app_config_dir().ok()
}

/// 読めない・壊れている・今の決まりで許さないアドレスなら、無かったことにして入れ直してもらう。
fn read(path: &Path) -> Option<ServerAddress> {
    let file: File = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    ServerAddress::parse(&file.address?).ok()
}

fn write(path: &Path, address: &ServerAddress) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = File {
        address: Some(address.as_str().to_owned()),
    };
    fs::write(path, serde_json::to_vec_pretty(&file)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_address_is_kept_even_if_it_cannot_be_saved() {
        // ファイルの下にはフォルダを作れないので、書き込みは必ず失敗する。
        let file =
            std::env::temp_dir().join(format!("shiki-desktop-settings-{}", std::process::id()));
        fs::write(&file, "").unwrap();
        let mut settings = Settings {
            path: Some(file.join("settings.json")),
            address: ServerAddress::parse("https://old.example.com").ok(),
        };
        let new = ServerAddress::parse("https://new.example.com").unwrap();
        assert!(settings.set_address(new.clone()).is_err());
        assert_eq!(settings.address(), Some(&new));
        fs::remove_file(file).unwrap();
    }
}
