//! 同時に動くのを 1 つだけにする（Windows は `tauri-plugin-single-instance`。main.rs で足す）。
//!
//! 公式のプラグインは macOS で、PC の全利用者に共通の `/tmp` にソケットを置く。別の利用者が先に置けば、アプリが
//! 起動のたびに黙って終わるので使わない。ここでは本人だけが書けるフォルダに置く。

use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use crate::{residency, settings};

/// 先に動いている方が、受け付けを始めるまで待つ長さ。
const STARTING: Duration = Duration::from_secs(5);
/// 黙ったままの相手に、受け付けを止められないように。
const READING: Duration = Duration::from_secs(1);
/// 窓を前に出してほしい・出さなくてよい（ログイン時の起動）。
const OPEN: u8 = 1;
const NOTHING: u8 = 0;

/// 動いているあいだ握っておく錠。異常終了しても OS が放すので、残って起動を妨げることは無い。
struct Lock(#[allow(dead_code)] File);

/// 先に動いているものがあれば、知らせてここで終わる。
pub fn claim(app: &AppHandle) {
    let Some(dir) = settings::dir(app) else {
        return;
    };
    match lock(&dir) {
        Ok(Some(lock)) => {
            app.manage(lock);
            if let Err(error) = listen(app, &socket(&dir)) {
                eprintln!("二重の起動を受け付けられません: {error}");
            }
        }
        Ok(None) => {
            if let Err(error) = tell(&socket(&dir), residency::started_hidden()) {
                eprintln!("動いている Shiki に知らせられませんでした: {error}");
            }
            std::process::exit(0);
        }
        // 錠が使えない置き場所。二重に動くおそれはあるが、使えないよりよい。
        Err(error) => eprintln!("二重の起動を確かめられません: {error}"),
    }
}

fn socket(dir: &Path) -> PathBuf {
    dir.join("instance.sock")
}

fn lock(dir: &Path) -> io::Result<Option<Lock>> {
    fs::create_dir_all(dir)?;
    let file = File::create(dir.join("instance.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn listen(app: &AppHandle, socket: &Path) -> io::Result<()> {
    // 錠を取れたので、残っているのは前に終わったもの。
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    let app = app.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let asked = stream.and_then(|mut stream| {
                // macOS は、相手がもう閉じていると断る。そのときは届いた分を読むだけなので、待たされない。
                stream.set_read_timeout(Some(READING)).ok();
                let mut asked = [NOTHING];
                stream.read_exact(&mut asked)?;
                Ok(asked[0])
            });
            match asked {
                Ok(OPEN) => residency::open_or_log(&app),
                Ok(_) => {}
                Err(error) => {
                    eprintln!("二重の起動の知らせを読めませんでした: {error}");
                    // 開けるファイルが尽きたときに、空回りしない。
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    });
    Ok(())
}

fn tell(socket: &Path, hidden: bool) -> io::Result<()> {
    let start = Instant::now();
    let mut stream = loop {
        match UnixStream::connect(socket) {
            Ok(stream) => break stream,
            Err(error) if start.elapsed() > STARTING => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    stream.write_all(&[if hidden { NOTHING } else { OPEN }])
}
