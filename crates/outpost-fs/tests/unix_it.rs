//! Linux / macOS だけの確認。
#![cfg(unix)]
#![allow(clippy::panic)]

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{entry, read, rel, Sandbox, INSIDE};
use shiki_outpost_fs::{EntryKind, Error, Limits, RelPath, Root};

#[test]
fn fifo_socket_and_device_are_not_opened() {
    let sb = Sandbox::new();
    let fifo = sb.allowed.join("fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(made.success());
    let _socket = UnixListener::bind(sb.allowed.join("socket")).expect("ソケット");
    let root = sb.root();
    let start = Instant::now();
    for name in ["fifo", "socket"] {
        assert_eq!(
            entry(&root, &RelPath::root(), name).kind,
            EntryKind::Other,
            "{name}"
        );
        assert_eq!(read(&root, name), Err(Error::Unsupported), "{name}");
    }
    // /dev は、確かめていないファイルシステムなので、許可するフォルダにできない。
    let dev = Root::open(Path::new("/dev"), Limits::default());
    assert_eq!(dev.err(), Some(Error::InvalidRoot));
    assert!(start.elapsed() < Duration::from_secs(5), "待たされた");
}

#[test]
fn unreadable_file_and_directory_are_permission_denied() {
    const CHILD: &str = "OUTPOST_FS_UNPRIVILEGED_CHILD";
    let sb = Sandbox::new();
    let file = sb.write("f", INSIDE);
    let dir = sb.allowed.join("d");
    fs::create_dir(&dir).expect("d");
    // root は権限の検査を受けないので、このテストだけを一般の利用者として起こし直す（スキップはしない）。
    if fs::metadata(&file).expect("所有者").uid() == 0 {
        assert!(
            std::env::var_os(CHILD).is_none(),
            "一般の利用者になれていない"
        );
        let exe = sb.base.join("test-exe");
        fs::copy(std::env::current_exe().expect("exe"), &exe).expect("複製");
        for path in [&sb.base, &exe] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("権限");
        }
        let out = Command::new(exe)
            .args([
                "--exact",
                "unreadable_file_and_directory_are_permission_denied",
            ])
            .env(CHILD, "1")
            .current_dir("/")
            .uid(65534)
            .gid(65534)
            .output()
            .expect("起こし直す");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{out:?}"
        );
        return;
    }
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("権限");
    };
    mode(&file, 0o000);
    mode(&dir, 0o000);
    let root = sb.root();
    assert_eq!(read(&root, "f"), Err(Error::PermissionDenied));
    assert_eq!(root.list(&rel("d")).err(), Some(Error::PermissionDenied));
    assert_eq!(read(&root, "d/x"), Err(Error::PermissionDenied));
    mode(&dir, 0o700);
}

/// 開けるファイルの数の上限より深いパスでも読める。途中のフォルダを開いたままにしない。
#[test]
fn path_deeper_than_the_open_file_limit_is_read() {
    const CHILD: &str = "OUTPOST_FS_FEW_FILES_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // 上限はプロセス全体に効くので、このテストだけを、上限を下げたプロセスで起こし直す。
        let out = Command::new("sh")
            .args(["-c", "ulimit -n 40 && exec \"$0\" --exact \"$1\""])
            .arg(std::env::current_exe().expect("exe"))
            .arg("path_deeper_than_the_open_file_limit_is_read")
            .env(CHILD, "1")
            .output()
            .expect("起こし直す");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{out:?}"
        );
        return;
    }
    let sb = Sandbox::new();
    let dir = ["d"; 100].join("/");
    let path = format!("{dir}/f");
    sb.write(&path, INSIDE);
    let root = sb.root();
    assert_eq!(read(&root, &path).as_deref(), Ok(INSIDE));
    assert_eq!(root.metadata(&rel(&path)).expect("情報").size, 6);
    assert_eq!(common::list_all(&root, &rel(&dir)).expect("一覧").len(), 1);
}

/// Linux では名前がただのバイト列なので、UTF-8 でない名前が作れる（macOS の APFS では作れない）。
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_name_is_listed_as_lossy() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let sb = Sandbox::new();
    fs::write(sb.allowed.join(OsStr::from_bytes(b"a\xff")), INSIDE).expect("書く");
    let root = sb.root();
    let found = entry(&root, &RelPath::root(), "a\u{fffd}");
    assert!(found.name_is_lossy);
    assert_eq!(read(&root, &found.name), Err(Error::NotFound));
}

/// 移動で変更時刻が変わるかを確かめていないファイルシステムは、許可するフォルダにできない。
#[cfg(target_os = "linux")]
#[test]
fn unverified_filesystem_is_refused_as_root() {
    for path in ["/proc", "/sys"] {
        let opened = Root::open(Path::new(path), Limits::default());
        assert_eq!(opened.err(), Some(Error::InvalidRoot), "{path}");
    }
}

/// マウントポイントは、越える前に断る。応答しないネットワークのマウントで待たされないため。
#[cfg(target_os = "linux")]
#[test]
fn mount_point_is_refused_without_crossing() {
    use shiki_outpost_fs::OutsideReason;

    let root = Root::open(Path::new("/"), Limits::default()).expect("/");
    let found = entry(&root, &RelPath::root(), "proc");
    // 越えて調べていれば、更新日時が付く。
    assert_eq!((found.kind, found.modified), (EntryKind::OtherVolume, None));
    let other = Error::Outside(OutsideReason::OtherVolume);
    assert_eq!(root.metadata(&rel("proc")), Err(other));
    assert_eq!(read(&root, "proc/version"), Err(other));
}

/// 上のフォルダが後からリンクに替わると、リンクの先の動きを見張れない。同じ実体に着いても断る。
#[test]
fn ancestor_replaced_by_a_link_is_refused() {
    let sb = Sandbox::new();
    let upper = sb.base.join("upper");
    let allowed = upper.join("allowed");
    fs::create_dir_all(&allowed).expect("upper/allowed");
    fs::write(allowed.join("f"), INSIDE).expect("f");
    let root = Root::open(&allowed, Limits::default()).expect("開く");
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));

    let moved = sb.outside.join("upper");
    fs::rename(&upper, &moved).expect("移す");
    std::os::unix::fs::symlink(&moved, &upper).expect("リンク");
    assert_eq!(read(&root, "f"), Err(Error::RootUnavailable));
}
