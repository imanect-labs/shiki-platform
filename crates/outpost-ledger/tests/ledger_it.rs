//! 台帳の、外から見える動き。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Barrier;

use outpost_ledger::{
    Begin, Binding, BindingField, Bound, Digest, Error, Invalid, Kind, Ledger, Limits, Operation,
    OperationId, Outcome, State,
};

fn binding() -> Binding {
    Binding::new("desktop", "env", "device", Some("root")).unwrap()
}

fn id(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn kind() -> Kind {
    Kind::new("file.replace").unwrap()
}

fn digest() -> Digest {
    Digest::of(b"content")
}

struct Place {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    Place { _dir: dir, path }
}

fn create(path: &Path, limits: Limits) -> Ledger {
    Ledger::create(path, &binding(), limits).unwrap()
}

fn open(path: &Path) -> Ledger {
    Ledger::open(path, &binding(), Limits::default()).unwrap()
}

fn begin(ledger: &Ledger, name: &str) -> Begin {
    ledger.begin(&id(name), &kind(), &digest()).unwrap()
}

fn state(ledger: &Ledger, name: &str) -> Option<State> {
    ledger.operation(&id(name)).unwrap().map(|o| o.state)
}

fn names(operations: &[Operation]) -> Vec<&str> {
    operations.iter().map(|o| o.id.as_str()).collect()
}

#[test]
fn begin_tells_new_running_interrupted_settled_and_conflict_apart() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    assert_eq!(begin(&ledger, "a"), Begin::New);
    let Begin::Unsettled(again) = begin(&ledger, "a") else {
        panic!("二度目が新しいになった");
    };
    assert_eq!(again.state, State::Running);
    drop(ledger);

    let ledger = open(&p.path);
    let Begin::Unsettled(op) = begin(&ledger, "a") else {
        panic!("途中の操作が新しいになった");
    };
    assert_eq!(op.state, State::Interrupted);
    assert_eq!(ledger.unsettled().unwrap(), vec![op]);

    let result = Digest::of(b"result");
    ledger
        .finish(&id("a"), Outcome::Done, Some(&result))
        .unwrap();
    let Begin::Settled(op) = begin(&ledger, "a") else {
        panic!("済んだ操作が新しいになった");
    };
    assert_eq!((op.state, op.result), (State::Done, Some(result)));
    assert!(ledger.unsettled().unwrap().is_empty());

    let other_kind = ledger.begin(&id("a"), &Kind::new("file.trash").unwrap(), &digest());
    assert_eq!(other_kind.unwrap(), Begin::Conflict);
    let other_content = ledger.begin(&id("a"), &kind(), &Digest::of(b"other"));
    assert_eq!(other_content.unwrap(), Begin::Conflict);
}

#[test]
fn unknown_stays_unsettled_until_decided() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    assert_eq!(begin(&ledger, "a"), Begin::New);
    ledger.finish(&id("a"), Outcome::Unknown, None).unwrap();
    drop(ledger);

    let ledger = open(&p.path);
    assert_eq!(ledger.unsettled().unwrap()[0].state, State::Unknown);
    assert!(matches!(begin(&ledger, "a"), Begin::Unsettled(_)));
    ledger.finish(&id("a"), Outcome::NotDone, None).unwrap();
    assert_eq!(state(&ledger, "a"), Some(State::NotDone));
}

#[test]
fn finish_is_repeatable_but_cannot_be_rewritten() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    let finish = |outcome| ledger.finish(&id("a"), outcome, None);
    assert_eq!(finish(Outcome::Done), Err(Error::NotStarted));
    assert_eq!(begin(&ledger, "a"), Begin::New);
    finish(Outcome::Done).unwrap();
    finish(Outcome::Done).unwrap();
    assert_eq!(finish(Outcome::NotDone), Err(Error::AlreadySettled));
    assert_eq!(finish(Outcome::Unknown), Err(Error::AlreadySettled));
    let other = ledger.finish(&id("a"), Outcome::Done, Some(&digest()));
    assert_eq!(other, Err(Error::AlreadySettled));
}

#[test]
fn only_one_of_simultaneous_begins_is_new() {
    const THREADS: usize = 8;
    let p = place();
    let ledger = create(&p.path, Limits::default());
    for round in 0..20 {
        let name = format!("op-{round}");
        let barrier = Barrier::new(THREADS);
        let new = std::thread::scope(|s| {
            let threads: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        begin(&ledger, &name) == Begin::New
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|n| *n)
                .count()
        });
        assert_eq!(new, 1);
    }
}

#[test]
fn a_ledger_opens_only_for_what_it_is_bound_to() {
    let p = place();
    drop(create(&p.path, Limits::default()));
    let cases = [
        (
            ("connect", "env", "device", Some("root")),
            BindingField::Product,
        ),
        (
            ("desktop", "other", "device", Some("root")),
            BindingField::Environment,
        ),
        (
            ("desktop", "env", "other", Some("root")),
            BindingField::Device,
        ),
        (
            ("desktop", "env", "device", Some("other")),
            BindingField::Root,
        ),
        (("desktop", "env", "device", None), BindingField::Root),
    ];
    for ((product, environment, device, root), field) in cases {
        let other = Binding::new(product, environment, device, root).unwrap();
        let refused = Ledger::open(&p.path, &other, Limits::default());
        assert_eq!(refused.unwrap_err(), Error::WrongBinding(field));
    }
    drop(open(&p.path));
    assert_eq!(
        Binding::new("desktop", "", "device", None),
        Err(Error::Invalid(Invalid::Binding))
    );
}

#[test]
fn the_same_process_cannot_open_it_twice() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    let second = Ledger::open(&p.path, &binding(), Limits::default());
    assert_eq!(second.unwrap_err(), Error::InUse);
    ledger.close().unwrap();
    drop(open(&p.path));
}

#[test]
fn the_queue_keeps_order_and_resends_what_was_not_acknowledged() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    for name in ["c", "a", "b", "d"] {
        let queued = ledger.enqueue(&id(name), &kind(), &digest()).unwrap();
        assert_eq!(queued, Begin::New);
    }
    let finish = |ledger: &Ledger, name: &str, outcome| ledger.finish(&id(name), outcome, None);
    assert_eq!(finish(&ledger, "c", Outcome::Done), Err(Error::NotSent));
    assert_eq!(names(&ledger.send_next(2).unwrap()), ["c", "a"]);
    assert_eq!(names(&ledger.send_next(1).unwrap()), ["b"]);
    finish(&ledger, "a", Outcome::Done).unwrap();
    assert_eq!(
        finish(&ledger, "b", Outcome::Unknown),
        Err(Error::StillQueued)
    );

    // つなぎ直し: 届いていない c・b を、まだ送っていない d より先に、積んだ順で送り直す。
    ledger.resend_unacknowledged().unwrap();
    let resent = ledger.send_next(10).unwrap();
    assert_eq!(names(&resent), ["c", "b", "d"]);
    assert_eq!(
        resent.iter().map(|o| o.attempts).collect::<Vec<_>>(),
        [2, 2, 1]
    );
    assert!(ledger.send_next(10).unwrap().is_empty());
    drop(ledger);

    // 開き直しでも同じ。待ち行列は「途中で止まっている」には数えない。
    let ledger = open(&p.path);
    assert!(ledger.unsettled().unwrap().is_empty());
    assert_eq!(names(&ledger.send_next(10).unwrap()), ["c", "b", "d"]);
    // 相手が断ったもの・届いたものは、もう一度積めない。
    finish(&ledger, "c", Outcome::NotDone).unwrap();
    finish(&ledger, "b", Outcome::Done).unwrap();
    let again = ledger.enqueue(&id("b"), &kind(), &digest()).unwrap();
    assert!(matches!(again, Begin::Settled(_)));
    assert_eq!(ledger.usage().unwrap().queued, 1);
}

#[test]
fn an_update_is_all_or_nothing() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    let failed: Result<(), Error> = ledger.update(|tx| {
        assert_eq!(tx.begin(&id("a"), &kind(), &digest())?, Begin::New);
        tx.put_record(b"k", b"v")?;
        Err(Error::NotSent)
    });
    assert_eq!(failed, Err(Error::NotSent));
    assert_eq!(state(&ledger, "a"), None);
    assert_eq!(ledger.record(b"k").unwrap(), None);

    ledger
        .update(|tx| {
            assert_eq!(tx.begin(&id("a"), &kind(), &digest())?, Begin::New);
            tx.put_record(b"k", b"v")?;
            assert_eq!(
                tx.record(b"k")?.map(|r| r.value).as_deref(),
                Some(&b"v"[..])
            );
            Ok::<_, Error>(())
        })
        .unwrap();
    drop(ledger);
    let ledger = open(&p.path);
    assert_eq!(state(&ledger, "a"), Some(State::Interrupted));
    assert_eq!(
        ledger.record(b"k").unwrap().map(|r| r.value).as_deref(),
        Some(&b"v"[..])
    );
}

#[test]
fn records_are_listed_by_prefix_and_checked_for_size() {
    let p = place();
    let ledger = create(&p.path, Limits::default());
    let empty = ledger.usage().unwrap().bytes;
    ledger
        .update(|tx| {
            for key in ["a/1", "a/2", "a/3", "b/1"] {
                tx.put_record(key.as_bytes(), b"first")?;
                tx.put_record(key.as_bytes(), b"v")?;
            }
            assert_eq!(
                tx.put_record(b"", b"v"),
                Err(Error::Invalid(Invalid::RecordKey))
            );
            let (long_key, long_value) = (vec![0; 1025], vec![0; 4097]);
            assert_eq!(
                tx.put_record(&long_key, b""),
                Err(Error::Invalid(Invalid::RecordKey))
            );
            assert_eq!(
                tx.put_record(b"k", &long_value),
                Err(Error::Invalid(Invalid::RecordValue))
            );
            Ok::<_, Error>(())
        })
        .unwrap();
    let keys = |prefix: &[u8], after: Option<&[u8]>, limit| -> Vec<String> {
        let found = ledger.records(prefix, after, limit).unwrap();
        found
            .into_iter()
            .map(|r| String::from_utf8(r.key).unwrap())
            .collect()
    };
    assert_eq!(keys(b"a/", None, 2), ["a/1", "a/2"]);
    assert_eq!(keys(b"a/", Some(b"a/2"), 2), ["a/3"]);
    assert_eq!(keys(b"", None, 10).len(), 4);
    ledger
        .update(|tx| {
            for key in ["a/1", "a/2", "a/3", "b/1", "none"] {
                tx.remove_record(key.as_bytes())?;
            }
            Ok::<_, Error>(())
        })
        .unwrap();
    let usage = ledger.usage().unwrap();
    assert_eq!((usage.records, usage.bytes), (0, empty));
}

#[test]
fn full_ledgers_refuse_new_work_but_accept_endings() {
    let limits = |f: fn(&mut Limits)| {
        let mut l = Limits::default();
        f(&mut l);
        l
    };
    let cases = [
        (limits(|l| l.max_unsettled = 2), Bound::Unsettled),
        (limits(|l| l.max_operations = 2), Bound::Operations),
        (limits(|l| l.max_bytes = 400), Bound::Bytes),
    ];
    for (limits, bound) in cases {
        let p = place();
        let ledger = create(&p.path, limits);
        assert_eq!(begin(&ledger, "a"), Begin::New);
        assert_eq!(begin(&ledger, "b"), Begin::New);
        let third = ledger.begin(&id("c"), &kind(), &digest());
        assert_eq!(third.unwrap_err(), Error::Full(bound));
        // 決着していない記録を消して空きを作ってはいけない。
        assert_eq!(ledger.unsettled().unwrap().len(), 2);
        ledger.finish(&id("a"), Outcome::Done, None).unwrap();
        ledger.finish(&id("b"), Outcome::Unknown, None).unwrap();
    }

    let p = place();
    let ledger = create(&p.path, limits(|l| (l.max_queued, l.max_records) = (1, 1)));
    assert_eq!(
        ledger.enqueue(&id("a"), &kind(), &digest()).unwrap(),
        Begin::New
    );
    let second = ledger.enqueue(&id("b"), &kind(), &digest());
    assert_eq!(second.unwrap_err(), Error::Full(Bound::Queued));
    let put = |key: &[u8], value: &[u8]| ledger.update(|tx| tx.put_record(key, value));
    put(b"k", b"v").unwrap();
    put(b"k", b"longer").unwrap();
    assert_eq!(put(b"l", b"v"), Err(Error::Full(Bound::Records)));
    drop(ledger);
    let small = limits(|l| l.max_bytes = 0);
    let ledger = Ledger::open(&p.path, &binding(), small).unwrap();
    let put = |key: &[u8], value: &[u8]| ledger.update(|tx| tx.put_record(key, value));
    assert_eq!(put(b"k", b"longer still"), Err(Error::Full(Bound::Bytes)));
    put(b"k", b"short").unwrap();
}

/// ID・種類・digest・鍵・値・パスが、エラーと `Debug` の表示に出ない。
#[test]
fn nothing_private_is_displayed() {
    let secret = "secret-name";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(secret);
    let bound = Binding::new(secret, secret, secret, Some(secret)).unwrap();
    let ledger = Ledger::create(&path, &bound, Limits::default()).unwrap();
    let (op, op_kind) = (id(secret), Kind::new(secret).unwrap());
    assert_eq!(ledger.begin(&op, &op_kind, &digest()).unwrap(), Begin::New);
    ledger.finish(&op, Outcome::Done, Some(&digest())).unwrap();
    let settled = ledger.begin(&op, &op_kind, &digest()).unwrap();
    let conflict = ledger.finish(&op, Outcome::NotDone, None).unwrap_err();
    let in_use = Ledger::open(&path, &bound, Limits::default()).unwrap_err();
    let missing = Ledger::open(
        &dir.path().join("no-secret-name"),
        &bound,
        Limits::default(),
    );
    let bad_id = OperationId::new("secret-name/with/slash").unwrap_err();
    let tx = ledger
        .update(|tx| Ok::<_, Error>(format!("{tx:?}")))
        .unwrap();
    let put = |tx: &mut outpost_ledger::Tx<'_>| tx.put_record(secret.as_bytes(), b"v");
    ledger.update(put).unwrap();
    let one = ledger.record(secret.as_bytes()).unwrap().unwrap();
    let in_tx = ledger.update(|tx| tx.record(secret.as_bytes())).unwrap();
    assert_eq!(in_tx.as_ref(), Some(&one));
    let records = ledger.records(b"", None, 1).unwrap();
    assert_eq!(records[0].value, b"v");
    let errors = [conflict, in_use, missing.unwrap_err(), bad_id].map(|e| format!("{e} {e:?}"));
    let shown =
        format!("{ledger:?} {bound:?} {settled:?} {tx} {errors:?} {records:?} {one:?} {in_tx:?}");
    assert!(!shown.contains(secret), "{shown}");
    let first_byte = format!("{}, {}", digest().as_bytes()[0], digest().as_bytes()[1]);
    let key_bytes = format!("{}, {}", secret.as_bytes()[0], secret.as_bytes()[1]);
    assert!(!shown.contains(&key_bytes), "{shown}");
    assert!(!shown.contains(&first_byte), "{shown}");

    // 束ねた相手は、ファイルにも文字のまま残さない。
    let fresh = dir.path().join("fresh");
    drop(Ledger::create(&fresh, &bound, Limits::default()).unwrap());
    let bytes = std::fs::read(&fresh).unwrap();
    assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
}

#[cfg(unix)]
#[test]
fn the_file_is_readable_only_by_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let p = place();
    drop(create(&p.path, Limits::default()));
    let mode = std::fs::metadata(&p.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let left: Vec<_> = std::fs::read_dir(p.path.parent().unwrap())
        .unwrap()
        .collect();
    assert_eq!(left.len(), 1, "一時ファイルが残っている");
}

/// ほかの人にも読み取りを許したフォルダに置いても、台帳は本人しか読めない。
#[cfg(windows)]
#[test]
fn the_file_is_readable_only_by_its_owner() {
    use std::process::Command;
    let run = |program: &str, args: &[&std::ffi::OsStr]| {
        let output = Command::new(program).args(args).output().unwrap();
        assert!(output.status.success(), "{program}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let p = place();
    let dir = p.path.parent().unwrap();
    let everyone = ["/grant".as_ref(), "*S-1-1-0:(OI)(CI)R".as_ref()];
    run("icacls", &[dir.as_os_str(), everyone[0], everyone[1]]);
    drop(create(&p.path, Limits::default()));

    let entries = run("icacls", &[p.path.as_os_str()]);
    let entries: Vec<_> = entries.lines().filter(|l| l.contains(":(")).collect();
    let me = run("whoami", &[]).trim().to_lowercase();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(
        entries[0].to_lowercase().contains(&format!("{me}:(f)")),
        "{entries:?} {me}"
    );
}
