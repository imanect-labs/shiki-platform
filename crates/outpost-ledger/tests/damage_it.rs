//! 壊れた・切れた・空・無い台帳を、空の台帳として開かないこと。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]

use std::fs;
use std::path::Path;

use outpost_ledger::{
    Begin, Binding, Damage, Digest, Error, Kind, Ledger, Limits, OperationId, Outcome, State,
};

const DONE: usize = 3;
const STARTED: usize = 6;

fn binding() -> Binding {
    Binding::new("desktop", "env", "device", Some("root")).unwrap()
}

fn id(n: usize) -> OperationId {
    OperationId::new(&format!("op-{n}")).unwrap()
}

fn open(path: &Path) -> Result<Ledger, Error> {
    Ledger::open(path, &binding(), Limits::default())
}

/// 済んだ操作と、始めただけの操作を持つ台帳。閉じた後の中身と、開いたまま（＝落ちたとき）の中身を返す。
fn samples(dir: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let path = dir.join("original");
    let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
    let kind = Kind::new("file.replace").unwrap();
    for n in 0..STARTED {
        assert_eq!(
            ledger.begin(&id(n), &kind, &Digest::of(b"x")).unwrap(),
            Begin::New
        );
        if n < DONE {
            ledger.finish(&id(n), Outcome::Done, None).unwrap();
        }
    }
    // Windows では、開いている間はほかから読めない。
    let crashed = cfg!(unix).then(|| ("落ちた後", fs::read(&path).unwrap()));
    ledger.close().unwrap();
    let closed = ("閉じた後", fs::read(&path).unwrap());
    std::iter::once(closed).chain(crashed).collect()
}

fn is_intact(ledger: &Ledger) -> bool {
    (0..STARTED).all(|n| {
        let want = if n < DONE {
            State::Done
        } else {
            State::Interrupted
        };
        ledger.operation(&id(n)).unwrap().map(|o| o.state) == Some(want)
    }) && ledger.unsettled().unwrap().len() == STARTED - DONE
}

#[test]
fn undamaged_samples_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy");
    for (name, bytes) in samples(dir.path()) {
        fs::write(&path, bytes).unwrap();
        assert!(is_intact(&open(&path).unwrap()), "{name}");
    }
}

/// どこを 1 バイト壊しても、断るか、記録が全部そろって開くかのどちらか。
///
/// どちらの状態が最新かを選ぶビット（9 番目のバイト）には検査の値が無いので、そこも含めて確かめる。
#[test]
fn a_damaged_byte_never_loses_a_record() {
    const WORKERS: usize = 8;
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in samples(dir.path()) {
        // 先頭 320 バイトは、どの記録が最新かを持つ見出し。全部のバイトを試す。
        let places: Vec<_> = (0..320)
            .chain((320..bytes.len()).step_by(211))
            .flat_map(|at| [(at, 0x01), (at, 0xff)])
            .collect();
        let refused: usize = std::thread::scope(|s| {
            let workers: Vec<_> = (0..WORKERS)
                .map(|worker| {
                    let path = dir.path().join(format!("copy-{worker}"));
                    let mine = places.iter().skip(worker).step_by(WORKERS);
                    let bytes = &bytes;
                    s.spawn(move || {
                        mine.filter(|&&(at, flip)| refuses(&path, name, bytes, at, flip))
                            .count()
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).sum()
        });
        println!("{name}: {} 通りのうち {refused} 通りを断った", places.len());
        assert!(refused > 100, "{name}: 検査が効いていない（{refused}）");
    }
}

/// `at` 番目のバイトを壊して開く。断れば `true`。開いたら、記録がそろっていることを確かめる。
fn refuses(path: &Path, name: &str, bytes: &[u8], at: usize, flip: u8) -> bool {
    let mut damaged = bytes.to_vec();
    damaged[at] ^= flip;
    fs::write(path, damaged).unwrap();
    match open(path) {
        Ok(ledger) => {
            assert!(is_intact(&ledger), "{name}: {at} 番目 ^{flip:#x}");
            false
        }
        Err(Error::Damaged(_)) => true,
        Err(e) => panic!("{name}: {at} 番目 ^{flip:#x}: {e:?}"),
    }
}

#[test]
fn a_truncated_ledger_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy");
    for (name, bytes) in samples(dir.path()) {
        for len in [
            1,
            9,
            100,
            320,
            4095,
            4096,
            8192,
            bytes.len() / 2,
            bytes.len() - 4096,
            bytes.len() - 1,
        ] {
            fs::write(&path, &bytes[..len]).unwrap();
            match open(&path) {
                Err(Error::Damaged(_)) => {}
                // 使っていない末尾だけが無くなったときは、記録が全部そろっていれば開いてよい。
                Ok(ledger) => assert!(is_intact(&ledger), "{name}: {len} バイト"),
                Err(e) => panic!("{name}: {len} バイト: {e:?}"),
            }
        }
    }
}

#[test]
fn empty_foreign_and_missing_files_are_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");

    assert_eq!(open(&path).unwrap_err(), Error::Missing);
    assert!(!path.exists(), "開くだけで作ってはいけない");

    fs::write(&path, b"").unwrap();
    assert_eq!(open(&path).unwrap_err(), Error::Damaged(Damage::Empty));
    assert_eq!(fs::read(&path).unwrap(), b"");

    let text = vec![b'a'; 100_000];
    fs::write(&path, &text).unwrap();
    assert_eq!(open(&path).unwrap_err(), Error::Damaged(Damage::NotALedger));
    assert_eq!(fs::read(&path).unwrap(), text);

    // 「作る」も、今あるファイルを上書きしない。
    let again = Ledger::create(&path, &binding(), Limits::default());
    assert_eq!(again.unwrap_err(), Error::AlreadyExists);
    assert_eq!(fs::read(&path).unwrap(), text);

    assert_eq!(
        open(dir.path()).unwrap_err(),
        Error::Damaged(Damage::NotALedger)
    );
}

/// 開いている間に消された・置き換えられたら、どの時点でも成功と返らない。
#[test]
fn a_ledger_replaced_while_open_never_reports_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    let kind = Kind::new("k").unwrap();
    let replace = |with_other: bool| {
        fs::rename(&path, dir.path().join("moved")).unwrap();
        if with_other {
            drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
        }
    };
    for with_other in [false, true] {
        for during in [false, true] {
            let ledger = Ledger::create(&path, &binding(), Limits::default()).unwrap();
            if !during {
                replace(with_other);
            }
            let begun = ledger.update(|tx| {
                let begun = tx.begin(&id(0), &kind, &Digest::of(b"x"))?;
                if during {
                    replace(with_other);
                }
                Ok::<_, Error>(begun)
            });
            assert_eq!(begun, Err(Error::Missing), "{with_other} {during}");
            drop(ledger);
            let _ = fs::remove_file(&path);
        }
    }
}
