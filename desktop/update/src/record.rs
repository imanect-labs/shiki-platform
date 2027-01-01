//! 手元に残す記録。入れたことのある一番新しい版を覚え、古い版や同じ版を入れ直させない。
//!
//! 記録が無くなっても壊れても、動いている版が下限になる（[`Record::floor`]）。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use semver::Version;
use serde::{Deserialize, Serialize};

const MAX_RECORD: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Record {
    /// 動いたことのある一番新しい版。
    pub highest_installed: Option<Version>,
    /// 受け取った説明の、一番新しい発行時刻（UNIX 秒）。これより古い説明は受け付けない。
    pub latest_issued: u64,
    /// 確認とダウンロードの成否。
    pub checks: History,
    /// 入れようとした版。起動したときに版が上がっていなければ、失敗とする。
    pub attempt: Option<Attempt>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct History {
    pub last_success: Option<u64>,
    pub failures: u32,
    pub last_failure: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub version: Version,
    pub failures: u32,
    pub at: u64,
    /// 入れ替えを始めて、まだ結果を確かめていない。
    pub pending: bool,
}

impl History {
    // 成功は、新しい版が無いと分かったとき（[`CheckResult::NotNewer`](crate::CheckResult)）か、取り終えたときに
    // 記録する。確認だけ通った所で記録すると、ダウンロードの失敗の待ちが伸びていかない。

    pub fn succeeded(&mut self, now: u64) {
        *self = Self {
            last_success: Some(now),
            ..Self::default()
        };
    }

    pub fn failed(&mut self, now: u64) {
        self.failures = self.failures.saturating_add(1);
        self.last_failure = Some(now);
    }
}

impl Record {
    /// これより新しい版だけを受け付ける。
    pub fn floor<'a>(&'a self, running: &'a Version) -> &'a Version {
        match &self.highest_installed {
            Some(highest) if highest.cmp_precedence(running).is_gt() => highest,
            _ => running,
        }
    }

    /// 起動のたびに呼ぶ。動いている版を覚え、前の入れ替えの結果を確かめる。
    pub fn started(&mut self, running: &Version, now: u64) {
        if self.floor(running) == running {
            self.highest_installed = Some(running.clone());
        }
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        if running.cmp_precedence(&attempt.version).is_ge() {
            self.attempt = None;
        } else if attempt.pending {
            attempt.pending = false;
            attempt.failures = attempt.failures.saturating_add(1);
            attempt.at = now;
        }
    }

    /// 入れ替えを始める直前に呼び、保存する。
    pub fn installing(&mut self, version: &Version, now: u64) {
        let failures = match &self.attempt {
            Some(attempt) if attempt.version == *version => attempt.failures,
            _ => 0,
        };
        self.attempt = Some(Attempt {
            version: version.clone(),
            failures,
            at: now,
            pending: true,
        });
    }

    /// 入れ替えが始まらなかった（アプリは動き続けている）ときに呼ぶ。
    pub fn install_failed(&mut self, now: u64) {
        if let Some(attempt) = &mut self.attempt {
            attempt.pending = false;
            attempt.failures = attempt.failures.saturating_add(1);
            attempt.at = now;
        }
    }
}

/// 記録を読んだ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    Ok,
    Missing,
    /// 読めない。空の記録にした。
    Damaged,
}

/// 記録のファイル。`Debug` はパスを出さない。
#[derive(Clone)]
pub struct RecordFile(PathBuf);

impl std::fmt::Debug for RecordFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecordFile(…)")
    }
}

impl RecordFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn load(&self) -> (Record, Loaded) {
        let mut bytes = Vec::new();
        let read =
            File::open(&self.0).and_then(|file| file.take(MAX_RECORD).read_to_end(&mut bytes));
        match read {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (Record::default(), Loaded::Missing)
            }
            Err(_) => (Record::default(), Loaded::Damaged),
            Ok(_) => serde_json::from_slice(&bytes).map_or_else(
                |_| (Record::default(), Loaded::Damaged),
                |record| (record, Loaded::Ok),
            ),
        }
    }

    /// 途中で止まっても、前の記録か新しい記録のどちらかが残るように置き換える。
    pub fn save(&self, record: &Record) -> io::Result<()> {
        if let Some(parent) = self.0.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = self.0.with_extension("tmp");
        let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
        let mut file = File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn the_floor_is_the_newest_version_that_ever_ran() {
        let mut record = Record::default();
        assert_eq!(record.floor(&version("1.0.0")), &version("1.0.0"));
        record.started(&version("2.0.0"), 1);
        // 手で古い版を入れ直しても、下限は下がらない。
        record.started(&version("1.5.0"), 2);
        assert_eq!(record.floor(&version("1.5.0")), &version("2.0.0"));
        assert_eq!(record.highest_installed, Some(version("2.0.0")));
    }

    #[test]
    fn a_launch_without_the_new_version_counts_as_a_failure() {
        let mut record = Record::default();
        record.installing(&version("2.0.0"), 10);
        record.started(&version("1.0.0"), 20);
        record.started(&version("1.0.0"), 30);
        let attempt = record.attempt.clone().unwrap();
        assert_eq!((attempt.failures, attempt.at), (1, 20));

        record.installing(&version("2.0.0"), 40);
        record.install_failed(50);
        assert_eq!(record.attempt.as_ref().map(|a| a.failures), Some(2));

        record.installing(&version("2.0.0"), 60);
        record.started(&version("2.0.0"), 70);
        assert_eq!(record.attempt, None);
        assert_eq!(record.highest_installed, Some(version("2.0.0")));
    }

    #[test]
    fn a_lost_or_damaged_record_is_replaced_by_the_running_version() {
        let dir = tempfile::tempdir().unwrap();
        let file = RecordFile::new(dir.path().join("update.json"));
        assert_eq!(file.load(), (Record::default(), Loaded::Missing));

        let mut record = Record::default();
        record.started(&version("3.0.0"), 1);
        record.latest_issued = 100;
        file.save(&record).unwrap();
        file.save(&record).unwrap();
        assert_eq!(file.load(), (record, Loaded::Ok));

        for damage in [&b"{"[..], b"", br#"{"highestInstalled":"newest"}"#, &[0xff]] {
            fs::write(dir.path().join("update.json"), damage).unwrap();
            let (loaded, how) = file.load();
            assert_eq!(how, Loaded::Damaged);
            assert_eq!(loaded.floor(&version("1.0.0")), &version("1.0.0"));
        }
        assert!(!format!("{file:?}").contains("update.json"));
    }
}
