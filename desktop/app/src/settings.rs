//! 手元に残す設定。つなぐアドレスと、一度だけの知らせを出したかを持つ（秘密情報は置かない）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};
use shiki_desktop_policy::ServerAddress;
use tauri::{AppHandle, Manager};

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    address: Option<String>,
    /// 窓を閉じても動いていることを、もう知らせたか。
    #[serde(default)]
    residency_told: bool,
}

pub struct Settings {
    /// 設定の置き場所が分からない環境では `None`（毎回アドレスを聞く）。
    path: Option<PathBuf>,
    address: Option<ServerAddress>,
    residency_told: bool,
}

impl Settings {
    pub fn load(app: &AppHandle) -> Self {
        let path = dir(app).map(|dir| dir.join("settings.json"));
        let file = path.as_deref().and_then(read).unwrap_or_default();
        Self {
            path,
            // 今の決まりで許さないアドレスなら、入れ直してもらう。
            address: file.address.and_then(|a| ServerAddress::parse(&a).ok()),
            residency_told: file.residency_told,
        }
    }

    pub fn address(&self) -> Option<&ServerAddress> {
        self.address.as_ref()
    }

    /// 書き込みに失敗しても、動いているあいだは新しいアドレスを使う。「もう一度」が前の接続先を開かないように。
    pub fn set_address(&mut self, address: ServerAddress) -> io::Result<()> {
        self.address = Some(address);
        self.save()
    }

    /// まだ知らせていなければ `true`。次からは、アプリを開き直しても `false`。
    pub fn tell_residency_once(&mut self) -> bool {
        if std::mem::replace(&mut self.residency_told, true) {
            return false;
        }
        if let Err(error) = self.save() {
            eprintln!("知らせたことを保存できませんでした: {error}");
        }
        true
    }

    fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = File {
            address: self.address.as_ref().map(|a| a.as_str().to_owned()),
            residency_told: self.residency_told,
        };
        write_file(path, &serde_json::to_vec_pretty(&file)?)
    }
}

pub fn dir(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(feature = "e2e")]
    if let Some(dir) = crate::e2e::dir() {
        return Some(dir);
    }
    app.path().app_config_dir().ok()
}

/// 読めない・壊れているなら、無かったことにする。
fn read(path: &Path) -> Option<File> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// 途中で電源が落ちても半端な中身を残さないよう、書き終えてから名前を付ける。
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("partial");
    let mut file = fs::File::create(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&partial, path)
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
            residency_told: false,
        };
        let new = ServerAddress::parse("https://new.example.com").unwrap();
        assert!(settings.set_address(new.clone()).is_err());
        assert_eq!(settings.address(), Some(&new));
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_file_from_the_first_version_is_still_read() {
        let file: File = serde_json::from_str(r#"{"address":"https://a.example.com"}"#).unwrap();
        assert_eq!(file.address.as_deref(), Some("https://a.example.com"));
        assert!(!file.residency_told);
    }

    #[test]
    fn the_notice_is_given_once() {
        let mut settings = Settings {
            path: None,
            address: None,
            residency_told: false,
        };
        assert!(settings.tell_residency_once());
        assert!(!settings.tell_residency_once());
    }
}
