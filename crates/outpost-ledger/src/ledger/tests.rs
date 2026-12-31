//! 書き込みの失敗・時間の経過・版上げ。外からは起こせないので、ここで試す。

#![allow(clippy::panic)]

use std::io;
use std::ops::Bound as Range;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use redb::BackendError;

use super::*;
use crate::error::Bound;
use crate::types::State;

const DAY: u64 = 24 * 60 * 60 * 1000;

fn binding() -> Binding {
    Binding::new("desktop", "env", "device", Some("root")).unwrap()
}

fn id(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn kind() -> Kind {
    Kind::new("k").unwrap()
}

fn digest() -> Digest {
    Digest::of(b"x")
}

/// 残りの回数を使い切ると、書き込み・伸長・同期が「空きが無い」で失敗し続けるファイル。
#[derive(Debug)]
struct Failing {
    file: FileBackend,
    left: Arc<AtomicU64>,
    gate: Option<Arc<Gate>>,
}

/// 決めた回数目の同期で止まり、合図を待つ。
#[derive(Debug)]
struct Gate {
    /// 止まるまでの残りの回数。0 なら止まらない。
    syncs: AtomicU64,
    reached: std::sync::mpsc::Sender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Gate {
    fn pass(&self) {
        let before = self
            .syncs
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if before == Ok(1) {
            self.reached.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
        }
    }
}

impl Failing {
    fn spend(&self) -> std::result::Result<(), BackendError> {
        self.left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .map(|_| ())
            .map_err(|_| io::Error::from(io::ErrorKind::StorageFull).into())
    }
}

impl StorageBackend for Failing {
    fn len(&self) -> std::result::Result<u64, BackendError> {
        self.file.len()
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> std::result::Result<(), BackendError> {
        self.file.read(offset, out)
    }
    fn set_len(&self, len: u64) -> std::result::Result<(), BackendError> {
        self.spend()?;
        self.file.set_len(len)
    }
    fn sync_data(&self) -> std::result::Result<(), BackendError> {
        self.spend()?;
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        self.file.sync_data()
    }
    fn write(&self, offset: u64, data: &[u8]) -> std::result::Result<(), BackendError> {
        self.spend()?;
        self.file.write(offset, data)
    }
    fn close(&self) -> std::result::Result<(), BackendError> {
        self.file.close()
    }
    fn try_lock_range(
        &self,
        start: Range<u64>,
        end: Range<u64>,
    ) -> std::result::Result<bool, BackendError> {
        self.file.try_lock_range(start, end)
    }
    fn unlock_range(
        &self,
        start: Range<u64>,
        end: Range<u64>,
    ) -> std::result::Result<(), BackendError> {
        self.file.unlock_range(start, end)
    }
}

/// 「始める」の書き込みを、何回目で失敗させても成功と返らず、前の記録も失わない。
#[test]
fn begin_fails_when_any_write_fails() {
    for allowed in 0.. {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger");
        let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
        assert_eq!(
            ledger.begin(&id("before"), &kind(), &digest()).unwrap(),
            Begin::New
        );
        ledger.close().unwrap();

        let file = open_file(&path).unwrap();
        let place = Place {
            path: &path,
            file: file.try_clone().unwrap(),
        };
        let left = Arc::new(AtomicU64::new(u64::MAX));
        let failing = Failing {
            file: FileBackend::new(file),
            left: left.clone(),
            gate: None,
        };
        let ledger = Ledger::open_with(
            failing,
            &place,
            &binding(),
            Limits::default(),
            format::STEPS,
            now_ms(),
        )
        .unwrap();
        left.store(allowed, Ordering::SeqCst);
        let begun = ledger.begin(&id("a"), &kind(), &digest());
        if begun.is_ok() {
            assert!(allowed >= 4, "失敗を試せていない（{allowed}）");
            return;
        }
        assert_eq!(begun, Err(Error::DiskFull), "{allowed} 回目");
        // 空きができても、開き直すまでは書かせない。
        left.store(u64::MAX, Ordering::SeqCst);
        let next = ledger.begin(&id("b"), &kind(), &digest());
        assert_eq!(next, Err(Error::ReopenRequired), "{allowed} 回目");
        assert_eq!(ledger.usage(), Err(Error::ReopenRequired), "{allowed} 回目");
        drop(ledger);

        let ledger = Ledger::open(&path, &binding(), Limits::default()).unwrap();
        let state = |name| ledger.operation(&id(name)).unwrap().map(|o| o.state);
        assert_eq!(state("before"), Some(State::Interrupted), "{allowed} 回目");
        assert!(
            matches!(state("a"), None | Some(State::Interrupted)),
            "{allowed} 回目"
        );
        assert_eq!(state("b"), None);
    }
}

#[test]
fn only_settled_operations_expire() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let limits = Limits {
        max_operations: 5,
        ..Limits::default()
    };
    let ledger = Ledger::create(&path, &binding(), limits).unwrap();
    let start = 100 * DAY;
    ledger
        .write(start, |tx| {
            for name in ["done", "not-done", "unknown", "running"] {
                assert_eq!(tx.begin(&id(name), &kind(), &digest())?, Begin::New);
            }
            assert_eq!(tx.enqueue(&id("queued"), &kind(), &digest())?, Begin::New);
            tx.finish(&id("done"), Outcome::Done, None)?;
            tx.finish(&id("not-done"), Outcome::NotDone, None)?;
            tx.finish(&id("unknown"), Outcome::Unknown, None)
        })
        .unwrap();
    let add = |at, name: &str| ledger.write(at, |tx| tx.begin(&id(name), &kind(), &digest()));
    // 期間のうちは、上限に達しても消さずに断る。
    assert_eq!(
        add(start + 30 * DAY, "new"),
        Err(Error::Full(Bound::Operations))
    );
    // 過ぎたら、決着したものだけが消えて空きができる。
    assert_eq!(add(start + 31 * DAY, "new"), Ok(Begin::New));
    let state = |name| ledger.operation(&id(name)).unwrap().map(|o| o.state);
    assert_eq!((state("done"), state("not-done")), (None, None));
    assert_eq!(state("unknown"), Some(State::Unknown));
    assert_eq!(state("running"), Some(State::Running));
    assert_eq!(state("queued"), Some(State::Queued));
    // 何十年たっても、決着していないものは消えない。
    assert_eq!(add(start + 20_000 * DAY, "newer"), Ok(Begin::New));
    assert_eq!(
        add(start + 20_000 * DAY, "newest"),
        Err(Error::Full(Bound::Operations))
    );
    assert_eq!(state("running"), Some(State::Running));
    assert_eq!(state("queued"), Some(State::Queued));

    // 消した分だけ、大きさの見積もりも戻る。
    let usage = ledger.usage().unwrap();
    assert_eq!((usage.operations, usage.unsettled, usage.queued), (5, 4, 1));
    let names = ["unknown", "running", "new", "newer", "queued"];
    let expected: usize = names.iter().map(|n| n.len() * 2 + 1 + 160).sum();
    assert_eq!(usage.bytes, expected as u64);
}

#[test]
fn opening_prunes_and_the_period_can_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    ledger
        .write(now_ms() - 2 * DAY, |tx| {
            assert_eq!(tx.begin(&id("a"), &kind(), &digest())?, Begin::New);
            tx.finish(&id("a"), Outcome::Done, None)
        })
        .unwrap();
    drop(ledger);
    let ledger = Ledger::open(&path, &binding(), Limits::default()).unwrap();
    assert_eq!(ledger.usage().unwrap().operations, 1);
    drop(ledger);
    let limits = Limits {
        keep_settled: Duration::from_hours(24),
        ..Limits::default()
    };
    let ledger = Ledger::open(&path, &binding(), limits).unwrap();
    assert_eq!(ledger.usage().unwrap().operations, 0);
}

fn open_steps(path: &Path, binding: &Binding, steps: &[Step]) -> Result<Ledger> {
    let file = open_file(path)?;
    let place = Place {
        path,
        file: file.try_clone()?,
    };
    Ledger::open_with(
        FileBackend::new(file),
        &place,
        binding,
        Limits::default(),
        steps,
        now_ms(),
    )
}

#[test]
fn a_newer_version_is_refused_and_an_older_one_is_upgraded_after_a_copy() {
    fn step(txn: &redb::WriteTransaction) -> Result<()> {
        txn.open_table(format::RECORDS)?
            .insert(&b"added"[..], &b"by step"[..])?;
        Ok(())
    }
    fn broken(txn: &redb::WriteTransaction) -> Result<()> {
        step(txn)?;
        Err(Error::DiskFull)
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let copy = format::backup_path(&path, 1, 1);
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    assert_eq!(
        ledger.begin(&id("a"), &kind(), &digest()).unwrap(),
        Begin::New
    );
    drop(ledger);

    // 束ねた相手が違えば、写しも作らずに断る。
    let other = Binding::new("other", "env", "device", Some("root")).unwrap();
    assert!(open_steps(&path, &other, &[step]).is_err());
    assert!(!copy.exists());

    // 途中で失敗したら、元の版のまま残る。
    let failed = open_steps(&path, &binding(), &[step, broken]);
    assert_eq!(failed.unwrap_err(), Error::DiskFull);
    let ledger = Ledger::open(&path, &binding(), Limits::default()).unwrap();
    assert_eq!(ledger.record(b"added").unwrap(), None);
    drop(ledger);

    // 同じ名前のファイルがあっても、上書きせずに次の番号で写す。写しも本人だけが読める。
    assert!(copy.exists());
    let first = fs::read(&copy).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let ledger = open_steps(&path, &binding(), &[step]).unwrap();
    assert!(ledger.record(b"added").unwrap().is_some());
    assert_eq!(ledger.unsettled().unwrap().len(), 1);
    drop(ledger);

    // 上げた後は、今の版のアプリからは開けない。
    let refused = Ledger::open(&path, &binding(), Limits::default());
    assert_eq!(refused.unwrap_err(), Error::TooNew { found: 2 });
    // 写しは古い版のまま開ける。
    assert_eq!(fs::read(&copy).unwrap(), first);
    let second = format::backup_path(&path, 1, 2);
    let old = Ledger::open(&second, &binding(), Limits::default()).unwrap();
    assert_eq!(old.unsettled().unwrap().len(), 1);
    assert_eq!(old.record(b"added").unwrap(), None);
}

/// 決着した操作を `PRUNE_WHEN_OVER` より多く残し、それより小さい上限で開き直す。まだ期間は過ぎていない。
fn over_limit(limits: Limits) -> (tempfile::TempDir, Ledger) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    let count = PRUNE_WHEN_OVER + 1_000;
    ledger
        .update(|tx| {
            for n in 0..count {
                let id = id(&n.to_string());
                assert_eq!(tx.begin(&id, &kind(), &digest())?, Begin::New);
                tx.finish(&id, Outcome::Done, None)?;
            }
            tx.put_record(b"kept", &[0; 2_000])
        })
        .unwrap();
    drop(ledger);
    let ledger = Ledger::open(&path, &binding(), limits).unwrap();
    assert_eq!(ledger.usage().unwrap().operations, count as u64);
    (dir, ledger)
}

/// 上限を下げて、期間を過ぎた記録が一度に消せる件数を超えて残っていても、断り続けない。
#[test]
fn expired_operations_never_block_new_ones() {
    let later = now_ms() + 31 * DAY;
    let few = Limits {
        max_operations: 10,
        ..Limits::default()
    };
    let (_dir, ledger) = over_limit(few);
    let begun = ledger.register(later, |tx| tx.begin(&id("new"), &kind(), &digest()));
    assert_eq!(begun, Ok(Begin::New));

    let small = Limits {
        max_bytes: 3_000,
        ..Limits::default()
    };
    let (_dir, ledger) = over_limit(small);
    let put = || ledger.write(later, |tx| tx.put_record(b"k", b"v"));
    assert_eq!(put(), Err(Error::CleanUpRequired));
    while ledger.clean_up_at(later).unwrap() {}
    put().unwrap();
    assert!(ledger.usage().unwrap().bytes <= 3_000);
}

/// 上限を大きく超えて期間を過ぎた記録が残っていても、起動と決着は掃除を待たず、登録の前にまとめて消す。
#[test]
fn opening_and_finishing_do_not_wait_for_cleaning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    let extra = 2 * PRUNE_WHEN_OVER;
    ledger
        .write(DAY, |tx| {
            for n in 0..PRUNE_ON_OPEN + extra {
                let id = id(&n.to_string());
                assert_eq!(tx.begin(&id, &kind(), &digest())?, Begin::New);
                tx.finish(&id, Outcome::Done, None)?;
            }
            assert_eq!(tx.enqueue(&id("q"), &kind(), &digest())?, Begin::New);
            tx.begin(&id("a"), &kind(), &digest())
        })
        .map(|begun| assert_eq!(begun, Begin::New))
        .unwrap();
    drop(ledger);
    let few = Limits {
        max_operations: 10,
        ..Limits::default()
    };
    let ledger = Ledger::open(&path, &binding(), few).unwrap();
    let left = || ledger.usage().unwrap().operations;
    let all = extra as u64 + 2;
    // 記録のある ID の照会・再投入・決着は、掃除をしない。
    let again = ledger.begin(&id("a"), &kind(), &digest()).unwrap();
    assert!(matches!(again, Begin::Unsettled(_)));
    let again = ledger.enqueue(&id("q"), &kind(), &digest()).unwrap();
    assert!(matches!(again, Begin::Unsettled(_)));
    ledger.finish(&id("a"), Outcome::Done, None).unwrap();
    assert_eq!(left(), all);

    // まとめて書く口は、掃除が要ることと、本当に空きが無いことを区別する。
    let add = |name: &str| ledger.update(|tx| tx.begin(&id(name), &kind(), &digest()));
    assert_eq!(add("b0"), Err(Error::CleanUpRequired));
    assert_eq!(left(), all);
    assert_eq!(ledger.clean_up(), Ok(true));
    assert_eq!(left(), all - PRUNE_WHEN_OVER as u64);
    assert_eq!(add("b0"), Err(Error::CleanUpRequired));
    assert_eq!(ledger.clean_up(), Ok(false));
    for n in 0..8 {
        assert_eq!(add(&format!("b{n}")), Ok(Begin::New));
    }
    assert_eq!(add("more"), Err(Error::Full(Bound::Operations)));
}

/// 製品ごとの記録だけで上限を超えていて断るときも、期間を過ぎた操作の掃除は残り、やり直しにならない。
#[test]
fn cleaning_up_survives_a_refusal() {
    let later = now_ms() + 31 * DAY;
    let small = Limits {
        max_bytes: 1_000,
        ..Limits::default()
    };
    let (_dir, ledger) = over_limit(small);
    let begun = ledger.register(later, |tx| tx.begin(&id("new"), &kind(), &digest()));
    assert_eq!(begun, Err(Error::Full(Bound::Bytes)));
    assert_eq!(ledger.usage().unwrap().operations, 0);
}

/// 上限に達していなくても、操作を足すたびに少しずつ消える。
#[test]
fn adding_an_operation_prunes_expired_ones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    let add = |at, name: &str| {
        ledger
            .write(at, |tx| {
                assert_eq!(tx.begin(&id(name), &kind(), &digest())?, Begin::New);
                tx.finish(&id(name), Outcome::Done, None)
            })
            .unwrap();
    };
    add(DAY, "old");
    add(40 * DAY, "new");
    assert_eq!(ledger.operation(&id("old")).unwrap(), None);
    assert_eq!(ledger.usage().unwrap().operations, 1);
}

/// 開く途中で redb が panic しても、アプリを落とさず「壊れている」と返す。
#[test]
fn a_panic_while_opening_is_reported_as_damage() {
    #[derive(Debug)]
    struct Panicking;
    impl StorageBackend for Panicking {
        fn len(&self) -> std::result::Result<u64, BackendError> {
            panic!("試験用")
        }
        fn read(&self, _: u64, _: &mut [u8]) -> std::result::Result<(), BackendError> {
            Err(BackendError::Unsupported)
        }
        fn set_len(&self, _: u64) -> std::result::Result<(), BackendError> {
            Err(BackendError::Unsupported)
        }
        fn sync_data(&self) -> std::result::Result<(), BackendError> {
            Err(BackendError::Unsupported)
        }
        fn write(&self, _: u64, _: &[u8]) -> std::result::Result<(), BackendError> {
            Err(BackendError::Unsupported)
        }
    }
    assert_eq!(
        database(Panicking).unwrap_err(),
        Error::Damaged(Damage::Corrupted)
    );
}

/// 写しの名前が全部埋まっていたら、どれも消さず、版も上げない。
#[test]
fn an_upgrade_never_overwrites_existing_files() {
    fn step(txn: &redb::WriteTransaction) -> Result<()> {
        txn.open_table(format::RECORDS)?;
        Ok(())
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
    let others: Vec<_> = (1..=10).map(|n| format::backup_path(&path, 1, n)).collect();
    for other in &others {
        fs::write(other, b"other").unwrap();
    }
    let refused = open_steps(&path, &binding(), &[step]);
    assert_eq!(refused.unwrap_err(), Error::AlreadyExists);
    for other in &others {
        assert_eq!(fs::read(other).unwrap(), b"other");
    }
    drop(Ledger::open(&path, &binding(), Limits::default()).unwrap());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 11);
}

/// 確定を重ねる途中（1 回目だけが済んだとき）の中身を、ほかのスレッドに返さない。
#[test]
fn a_half_confirmed_write_is_not_visible() {
    use std::sync::mpsc;
    const WAIT: Duration = Duration::from_millis(300);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
    let (reached, on_reached) = mpsc::channel();
    let (release, on_release) = mpsc::channel();
    let gate = Arc::new(Gate {
        syncs: AtomicU64::new(0),
        reached,
        release: Mutex::new(on_release),
    });
    let file = open_file(&path).unwrap();
    let place = Place {
        path: &path,
        file: file.try_clone().unwrap(),
    };
    let failing = Failing {
        file: FileBackend::new(file),
        left: Arc::new(AtomicU64::new(u64::MAX)),
        gate: Some(gate.clone()),
    };
    let limits = Limits::default();
    let ledger =
        Ledger::open_with(failing, &place, &binding(), limits, format::STEPS, now_ms()).unwrap();
    assert_eq!(
        ledger.begin(&id("a"), &kind(), &digest()).unwrap(),
        Begin::New
    );

    // 1 回の確定は同期 2 回。3 回目の同期は、重ねる確定の途中。
    gate.syncs.store(3, Ordering::SeqCst);
    let (seen, on_seen) = mpsc::channel();
    std::thread::scope(|s| {
        let finishing = s.spawn(|| ledger.finish(&id("a"), Outcome::Done, None));
        on_reached.recv().unwrap();
        s.spawn(|| {
            let found = ledger.operation(&id("a")).unwrap().unwrap();
            seen.send(found.state).unwrap();
        });
        s.spawn(|| {
            let Begin::Settled(found) = ledger.begin(&id("a"), &kind(), &digest()).unwrap() else {
                panic!("決着したはず");
            };
            seen.send(found.state).unwrap();
        });
        let early = on_seen.recv_timeout(WAIT);
        release.send(()).unwrap();
        assert!(early.is_err(), "確定を重ねる前の中身を返した");
        finishing.join().unwrap().unwrap();
        assert_eq!(on_seen.recv().unwrap(), State::Done);
        assert_eq!(on_seen.recv().unwrap(), State::Done);
    });
}
