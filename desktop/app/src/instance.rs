//! 同時に動くのを 1 つだけにする（Windows は `tauri-plugin-single-instance`。main.rs で足す）。
//!
//! 公式のプラグインは macOS で、PC の全利用者に共通の `/tmp` にソケットを置く。別の利用者が先に置けば、アプリが
//! 起動のたびに黙って終わるので使わない。ここでは本人だけが書けるフォルダに置く。

use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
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
            let listening = app.clone();
            let open = move || residency::open_or_log(&listening);
            match socket(&dir).and_then(|socket| listen(&socket, open)) {
                Ok(()) => {
                    app.manage(lock);
                }
                // 錠だけを持つと、2 つ目が窓を出せずに終わってしまう。錠を放し、もう一度の起動でも使えるようにする。
                Err(error) => eprintln!("二重の起動を受け付けられません: {error}"),
            }
        }
        Ok(None) => {
            let hidden = residency::started_hidden();
            if let Err(error) = socket(&dir).and_then(|socket| tell(&socket, hidden)) {
                eprintln!("動いている Shiki に知らせられませんでした: {error}");
            }
            std::process::exit(0);
        }
        // 錠が使えない置き場所。二重に動くおそれはあるが、使えないよりよい。
        Err(error) => eprintln!("二重の起動を確かめられません: {error}"),
    }
}

/// ソケットの置き場所。
///
/// ソケットのパスは 104 バイト（macOS）までなので、利用者の名前が長いと設定のフォルダには置けない。本人だけが使える
/// 短いフォルダに、設定のフォルダごとに違う名前で置く。
fn socket(dir: &Path) -> io::Result<PathBuf> {
    // FNV-1a。版が変わっても同じ値になるよう、標準のハッシュは使わない。
    let hash = dir
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    Ok(runtime_dir()?.join(format!("shiki-{hash:016x}.sock")))
}

/// macOS が利用者ごとに作る、ほかの利用者が入れないフォルダ（`/var/folders/…/C/`）。
#[cfg(target_os = "macos")]
fn runtime_dir() -> io::Result<PathBuf> {
    crate::macos::user_cache_dir()
}

/// 対象外の OS（開発用）。
#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)]
fn runtime_dir() -> io::Result<PathBuf> {
    Ok(std::env::temp_dir())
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

fn listen(socket: &Path, open: impl Fn() + Send + 'static) -> io::Result<()> {
    // 錠を取れたので、残っているのは前に終わったもの。
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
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
                Ok(OPEN) => open(),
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_second_start_is_heard_even_with_a_long_home() {
        let dir = std::env::temp_dir().join(format!("shiki-{}", std::process::id()));
        let long = dir.join("a".repeat(120));
        let first = lock(&long).unwrap();
        assert!(first.is_some());
        assert!(lock(&long).unwrap().is_none());

        let path = socket(&long).unwrap();
        assert_ne!(path, socket(&dir).unwrap());
        let (sender, receiver) = channel();
        listen(&path, move || sender.send(()).unwrap()).unwrap();
        // ログイン時の起動が重なっただけなら、窓を出さない。
        tell(&path, true).unwrap();
        assert!(receiver.recv_timeout(Duration::from_millis(500)).is_err());
        tell(&path, false).unwrap();
        receiver.recv_timeout(Duration::from_secs(10)).unwrap();

        fs::remove_file(path).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
