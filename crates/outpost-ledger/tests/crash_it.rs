//! 別のプロセスを本当に落とす・書けなくするテスト。子は、このテストのプログラム自身をもう一度起動したもの。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use outpost_ledger::{
    Begin, Binding, Digest, Error, Kind, Ledger, Limits, OperationId, Outcome, State,
};

const ROLE: &str = "OUTPOST_LEDGER_CHILD";
const FILE: &str = "OUTPOST_LEDGER_CHILD_FILE";

fn binding() -> Binding {
    Binding::new("desktop", "env", "device", Some("root")).unwrap()
}

fn id(name: &str) -> OperationId {
    OperationId::new(name).unwrap()
}

fn open(path: &Path) -> Result<Ledger, Error> {
    Ledger::open(path, &binding(), Limits::default())
}

fn begin(ledger: &Ledger, name: &str) -> Result<Begin, Error> {
    ledger.begin(&id(name), &Kind::new("k").unwrap(), &Digest::of(b"x"))
}

/// 親に 1 行で知らせる。落とされる前に必ず届くよう、すぐ流す。
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "@{line}").unwrap();
    out.flush().unwrap();
}

/// 子の本体。親が環境変数で役を渡したときだけ動く。
#[test]
fn child() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let path = std::path::PathBuf::from(std::env::var_os(FILE).unwrap());
    match role.as_str() {
        // 始めて、終わりを書かずに待つ。
        "hold" => {
            let ledger = open(&path).unwrap();
            assert_eq!(begin(&ledger, "held").unwrap(), Begin::New);
            say("begun held");
            std::thread::sleep(Duration::from_mins(10));
        }
        // 落とされるまで、始める・終わるを繰り返す。
        "loop" => {
            let ledger = open(&path).unwrap();
            let run = std::process::id();
            for n in 0.. {
                let name = format!("{run}-{n}");
                assert_eq!(begin(&ledger, &name).unwrap(), Begin::New);
                say(&format!("begun {name}"));
                ledger.finish(&id(&name), Outcome::Done, None).unwrap();
                say(&format!("done {name}"));
            }
        }
        // 書けなくなるまで始める。
        "fill" => {
            let ledger = open(&path).unwrap();
            for n in 0.. {
                let name = format!("fill-{n}");
                match begin(&ledger, &name) {
                    Ok(b) => {
                        assert_eq!(b, Begin::New);
                        say(&format!("begun {name}"));
                    }
                    Err(e) => {
                        say(&format!("error {e:?}"));
                        break;
                    }
                }
            }
            // 失敗した後も「新しい」は返らない。
            assert!(begin(&ledger, "after").is_err());
            say("refused");
        }
        "open" => say(&format!("{:?}", open(&path).map(|_| ()))),
        "create" => {
            let made = Ledger::create(&path, &binding(), Limits::default());
            say(&format!("{:?}", made.map(|_| ())));
        }
        other => panic!("知らない役: {other}"),
    }
}

fn prepare(command: &mut Command, role: &str, path: &Path) {
    command
        .env(ROLE, role)
        .env(FILE, path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
}

fn spawn(role: &str, path: &Path) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["child", "--exact", "--nocapture"]);
    prepare(&mut command, role, path);
    command.spawn().unwrap()
}

/// 子が知らせた行。テストの枠組みの出力（`test child ... ` など）が前に付くことがある。
fn message(line: &str) -> Option<&str> {
    line.split_once('@').map(|(_, m)| m)
}

fn messages(child: Child) -> Vec<String> {
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines()
        .filter_map(message)
        .map(str::to_owned)
        .collect()
}

fn wait_for(child: &mut Child, wanted: &str) {
    let lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
    for line in lines {
        if message(&line.unwrap()) == Some(wanted) {
            return;
        }
    }
    panic!("子が知らせずに終わった");
}

#[test]
fn an_operation_killed_before_its_end_is_seen_as_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());

    let mut child = spawn("hold", &path);
    wait_for(&mut child, "begun held");
    // 生きている間は、別のプロセスからは開けない。
    assert_eq!(open(&path).unwrap_err(), Error::InUse);
    assert_eq!(messages(spawn("open", &path)), ["Err(InUse)"]);
    child.kill().unwrap();
    child.wait().unwrap();

    let ledger = open(&path).unwrap();
    let left = ledger.unsettled().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].id.as_str(), left[0].state),
        ("held", State::Interrupted)
    );
    let Begin::Unsettled(op) = begin(&ledger, "held").unwrap() else {
        panic!("途中の操作が新しいになった");
    };
    assert_eq!(op.state, State::Interrupted);
}

/// 「始めた」と返した直後に落とし、どちらの状態が最新かを選ぶビットだけを壊す。このビットには検査の値が無い。
#[test]
fn a_begin_survives_a_kill_and_a_flipped_primary_bit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
    let mut child = spawn("hold", &path);
    wait_for(&mut child, "begun held");
    child.kill().unwrap();
    child.wait().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[9] ^= 1;
    std::fs::write(&path, bytes).unwrap();

    match open(&path) {
        Ok(ledger) => assert!(matches!(
            begin(&ledger, "held").unwrap(),
            Begin::Unsettled(_)
        )),
        Err(e) => assert!(matches!(e, Error::Damaged(_)), "{e:?}"),
    }
}

/// 落とす時点を少しずつずらして繰り返す。同じ台帳を使い続けるので、前の回の記録が消えないことも見る。
#[test]
fn killing_at_any_moment_never_forgets_a_begin_or_an_end() {
    const ROUNDS: u64 = 60;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());

    let mut told: HashMap<String, bool> = HashMap::new();
    let mut interrupted = 0;
    for round in 0..ROUNDS {
        let mut child = spawn("loop", &path);
        let mut first = String::new();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        while message(&first).is_none() {
            first.clear();
            assert_ne!(
                out.read_line(&mut first).unwrap(),
                0,
                "子が始める前に終わった"
            );
        }
        std::thread::sleep(Duration::from_micros(round * 173));
        child.kill().unwrap();
        child.wait().unwrap();
        let mut rest = String::new();
        out.read_to_string(&mut rest).unwrap();
        // 途中で切れた最後の行は使わない。
        let whole = rest.rsplit_once('\n').map_or("", |(lines, _)| lines);
        for m in std::iter::once(first.trim_end())
            .chain(whole.lines())
            .filter_map(message)
        {
            let (what, name) = m.split_once(' ').unwrap();
            told.insert(name.to_owned(), what == "done");
        }

        let ledger = open(&path).unwrap();
        for (name, done) in &told {
            let state = ledger.operation(&id(name)).unwrap().map(|o| o.state);
            match (done, state) {
                // 終わりを書いた直後、知らせる前に落ちたものは、知らされていなくても Done でよい。
                (true | false, Some(State::Done)) | (false, Some(State::Interrupted)) => {}
                other => panic!("{round} 回目: {other:?}"),
            }
        }
        interrupted = ledger.unsettled().unwrap().len();
    }
    println!(
        "{} 件を記録し、{interrupted} 件が途中で止まった",
        told.len()
    );
    assert!(interrupted > 0, "途中で止まった操作を 1 つも作れていない");
}

/// ファイルの大きさの上限（ulimit）で、書き込みを本当に失敗させる。
#[cfg(unix)]
#[test]
fn when_writes_fail_begin_does_not_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
    let blocks = std::fs::metadata(&path).unwrap().len() / 512 + 2048;

    let mut command = Command::new("sh");
    // XFSZ を無視しておくと、上限を超えた書き込みはプロセスを落とさず、エラーになる。
    command
        .arg("-c")
        .arg(format!(
            "trap '' XFSZ; ulimit -f {blocks}; exec \"$0\" child --exact --nocapture"
        ))
        .arg(std::env::current_exe().unwrap());
    prepare(&mut command, "fill", &path);
    // カバレッジの計測でも、上限で切れた計測結果を残さない。
    command.env("LLVM_PROFILE_FILE", "/dev/null");
    let told = messages(command.spawn().unwrap());

    let begun: Vec<_> = told
        .iter()
        .filter_map(|m| m.strip_prefix("begun "))
        .collect();
    println!("{} 件の後に {:?}", begun.len(), &told[begun.len()..]);
    assert!(!begun.is_empty());
    assert_eq!(told[begun.len()..], ["error DiskFull", "refused"]);
    let ledger = open(&path).unwrap();
    for name in begun {
        let op = ledger.operation(&id(name)).unwrap().unwrap();
        assert_eq!(op.state, State::Interrupted);
    }
    assert_eq!(ledger.operation(&id("after")).unwrap(), None);
}

/// 書けないフォルダ・書けないファイル。root は権限を無視できるので、root なら子を別の利用者にする。
#[cfg(unix)]
#[test]
fn places_that_cannot_be_written_are_refused() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;

    const NOBODY: u32 = 65534;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger");
    drop(Ledger::create(&path, &binding(), Limits::default()).unwrap());
    let root = fs::metadata(&path).unwrap().uid() == 0;
    // 子が起動できるよう、プログラムも読める場所に写す。
    let program = dir.path().join("program");
    // 写すのは別のプロセスに任せる。ここで書くと、並行するテストが起動した子に書き込み中のファイルが引き継がれ、
    // 起動が「Text file busy」で失敗することがある。
    let copied = Command::new("cp")
        .arg(std::env::current_exe().unwrap())
        .arg(&program)
        .status();
    assert!(copied.unwrap().success());
    fs::set_permissions(&program, Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
    if root {
        chown(&path, Some(NOBODY), None).unwrap();
        chown(dir.path(), Some(NOBODY), None).unwrap();
    }
    fs::set_permissions(dir.path(), Permissions::from_mode(0o500)).unwrap();

    let run = |role: &str, file: &Path| {
        let mut command = Command::new(&program);
        command
            .args(["child", "--exact", "--nocapture"])
            .current_dir("/");
        prepare(&mut command, role, file);
        if root {
            command.uid(NOBODY).gid(NOBODY);
        }
        messages(command.spawn().unwrap())
    };
    assert_eq!(run("open", &path), ["Err(PermissionDenied)"]);
    assert_eq!(
        run("create", &dir.path().join("new")),
        ["Err(PermissionDenied)"]
    );
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
}
