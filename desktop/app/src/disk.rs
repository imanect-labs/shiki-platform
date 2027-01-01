//! 設定のファイルへの書き込み。
//!
//! 置き場所がネットワークの先にあると、1 回の書き込みに時間がかかることがある。窓の操作を待たせないよう、
//! 専用のスレッドで 1 つずつ書く。

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::time::Duration;
use std::{fs, thread};

/// アプリが終わるときに、残った書き込みを待つ長さ。間に合わなければ、前の設定のまま終わる。
const LAST_WAIT: Duration = Duration::from_secs(1);

enum Job {
    Write(PathBuf, Vec<u8>),
    /// ここまでの書き込みが済んだら知らせる。
    Tell(Sender<()>),
}

fn worker() -> &'static Sender<Job> {
    static WORKER: OnceLock<Sender<Job>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = channel();
        thread::spawn(move || work(&receiver));
        sender
    })
}

fn work(jobs: &Receiver<Job>) {
    while let Ok(first) = jobs.recv() {
        // たまっていれば、同じファイルは最後の中身だけを書く。
        let mut writes = BTreeMap::new();
        let mut waiting = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            match job {
                Job::Write(path, bytes) => {
                    writes.insert(path, bytes);
                }
                Job::Tell(sender) => waiting.push(sender),
            }
        }
        for (path, bytes) in writes {
            if let Err(error) = write(&path, &bytes) {
                eprintln!("設定を保存できませんでした: {error}");
            }
        }
        for sender in waiting {
            // 待ちきれずに去っていたら、知らせなくてよい。
            sender.send(()).ok();
        }
    }
}

/// 書き込みを頼む。書けなくても、動いているあいだは今の値を使えるので、呼んだ側には知らせない。
pub fn save(path: PathBuf, bytes: Vec<u8>) {
    if worker().send(Job::Write(path, bytes)).is_err() {
        eprintln!("設定を保存できませんでした: 書き込みのスレッドが止まっています");
    }
}

/// 頼んだ書き込みが済むのを、少しだけ待つ。
pub fn finish() {
    let (sender, receiver) = channel();
    if worker().send(Job::Tell(sender)).is_ok() && receiver.recv_timeout(LAST_WAIT).is_err() {
        eprintln!("設定の保存が終わる前に、アプリを終わります");
    }
}

/// 途中で電源が落ちても半端な中身を残さないよう、書き終えてから名前を付ける。
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
    fn the_last_value_is_on_the_disk_when_the_wait_ends() {
        let dir = std::env::temp_dir().join(format!("shiki-disk-{}", std::process::id()));
        let path = dir.join("deep/settings.json");
        for number in 0..50 {
            save(path.clone(), format!("{number}").into_bytes());
        }
        finish();
        assert_eq!(fs::read_to_string(&path).unwrap(), "49");
        // 書けない所（ファイルの下）を頼んでも、次の書き込みは続く。
        save(path.join("below"), Vec::new());
        save(path.clone(), b"next".to_vec());
        finish();
        assert_eq!(fs::read_to_string(&path).unwrap(), "next");
        fs::remove_dir_all(dir).unwrap();
    }
}
