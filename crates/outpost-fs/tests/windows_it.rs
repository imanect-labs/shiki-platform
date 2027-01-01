//! Windows だけの確認。
#![cfg(windows)]
#![allow(unsafe_code, clippy::panic)]

mod common;

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{entry, junction, link_dir, list_all, read, rel, Sandbox, INSIDE, OUTSIDE};
use shiki_outpost_fs::{EntryKind, Error, InvalidPath, Limits, OutsideReason, RelPath, Root};

#[test]
fn junction_is_refused_at_every_level() {
    let sb = Sandbox::new();
    sb.write("d/f", INSIDE);
    junction(&sb.outside, &sb.allowed.join("j"));
    junction(&sb.outside, &sb.allowed.join("d/mid"));
    junction(&sb.allowed.join("j"), &sb.allowed.join("chain"));
    let root = sb.root();
    for name in ["j", "chain"] {
        assert_eq!(entry(&root, &RelPath::root(), name).kind, EntryKind::Link);
        assert_eq!(root.list(&rel(name)).err(), Some(Error::Link), "{name}");
    }
    for path in ["j/secret.txt", "d/mid/secret.txt", "chain/secret.txt"] {
        assert_eq!(read(&root, path), Err(Error::Link), "{path}");
    }
    // 許可したフォルダそのものがジャンクション。
    let as_root = Root::open(&sb.allowed.join("j"), Limits::default());
    assert_eq!(as_root.err(), Some(Error::Link));
}

#[test]
fn short_names_and_case_stay_inside() {
    let sb = Sandbox::new();
    sb.write("Long Directory Name/Long File Name.txt", INSIDE);
    link_dir(&sb.outside, &sb.allowed.join("Outside Link Name"));
    // 前提: 一時フォルダのあるボリュームで、短い名前が作られる。
    assert!(
        fs::exists(sb.allowed.join("LONGDI~1/LONGFI~1.TXT")).expect("exists"),
        "短い名前が作られないボリュームなので、このテストの前提を満たさない"
    );
    let root = sb.root();
    for path in [
        "LONGDI~1/LONGFI~1.TXT",
        "longdi~1/long file name.txt",
        "LONG DIRECTORY NAME/LONG FILE NAME.TXT",
    ] {
        assert_eq!(read(&root, path).as_deref(), Ok(INSIDE), "{path}");
    }
    for path in ["OUTSID~1/secret.txt", "OUTSIDE LINK NAME/SECRET.TXT"] {
        assert_eq!(read(&root, path), Err(Error::Link), "{path}");
    }
    // 一覧は長い名前だけを返す。
    let names: Vec<_> = list_all(&root, &RelPath::root())
        .expect("一覧")
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.iter().all(|n| !n.contains('~')), "{names:?}");
}

#[test]
fn windows_only_syntax_is_refused() {
    let sb = Sandbox::new();
    let file = sb.write("file.txt", INSIDE);
    fs::write(format!("{}:stream", file.display()), OUTSIDE).expect("代替データストリーム");
    let root = sb.root();
    let outside = sb.outside.join("secret.txt");
    let outside = outside.to_str().expect("UTF-8");
    let invalid = Error::InvalidPath;
    for (path, want) in [
        ("file.txt:stream".to_owned(), invalid(InvalidPath::Stream)),
        ("file.txt::$DATA".to_owned(), invalid(InvalidPath::Stream)),
        ("CON".to_owned(), invalid(InvalidPath::ReservedName)),
        ("NUL.txt".to_owned(), invalid(InvalidPath::ReservedName)),
        ("COM1".to_owned(), invalid(InvalidPath::ReservedName)),
        (
            "file.txt ".to_owned(),
            invalid(InvalidPath::TrailingSpaceOrDot),
        ),
        (
            "file.txt.".to_owned(),
            invalid(InvalidPath::TrailingSpaceOrDot),
        ),
        (outside.to_owned(), Error::Outside(OutsideReason::Drive)),
        (
            format!(r"\\?\{outside}"),
            Error::Outside(OutsideReason::UncOrDevice),
        ),
        (
            format!(r"\\.\{outside}"),
            Error::Outside(OutsideReason::UncOrDevice),
        ),
        (
            r"\\localhost\C$\Windows\win.ini".to_owned(),
            Error::Outside(OutsideReason::UncOrDevice),
        ),
        (
            r"..\outside\secret.txt".to_owned(),
            Error::Outside(OutsideReason::Parent),
        ),
    ] {
        assert_eq!(read(&root, &path), Err(want), "{path}");
    }
    // ネットワーク共有・デバイスは、許可するフォルダにもできない。
    for path in [r"\\localhost\C$\Windows", r"\\.\C:\"] {
        let opened = Root::open(Path::new(path), Limits::default());
        assert_eq!(opened.err(), Some(Error::InvalidRoot), "{path}");
    }
    // `\\?\` でしか作れない名前は、一覧には出るが、開くのは断る。
    let odd = format!(r"\\?\{}\odd.", sb.allowed.display());
    fs::write(&odd, INSIDE).expect("末尾がピリオドの名前");
    assert_eq!(entry(&root, &RelPath::root(), "odd.").kind, EntryKind::File);
    assert!(read(&root, "odd.").is_err());
    fs::remove_file(&odd).expect("片付け");
}

#[test]
fn paths_longer_than_260_characters_are_read() {
    let sb = Sandbox::new();
    let dir = vec!["長いフォルダの名前".repeat(6); 8].join("/");
    let path = format!("{dir}/f.txt");
    assert!(path.chars().count() > 400);
    sb.write(&path, INSIDE);
    let root = sb.root();
    assert_eq!(read(&root, &path).as_deref(), Ok(INSIDE));
    assert_eq!(list_all(&root, &rel(&dir)).expect("一覧").len(), 1);
    // 許可したフォルダ自身のパスが長いとき。
    let deep = Root::open(&sb.allowed.join(&dir), Limits::default()).expect("長いパス");
    assert_eq!(read(&deep, "f.txt").as_deref(), Ok(INSIDE));
}

#[test]
fn exclusively_opened_or_locked_file_is_in_use() {
    let sb = Sandbox::new();
    let path = sb.write("f", INSIDE);
    let root = sb.root();
    let start = Instant::now();

    let exclusive = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&path)
        .expect("排他で開く");
    assert_eq!(read(&root, "f"), Err(Error::InUse));
    // 中身に触らない情報の取得はできる。
    assert_eq!(root.metadata(&rel("f")).expect("情報").size, 6);
    drop(exclusive);
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));

    // 開けるが、範囲がロックされている。
    let locked = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .expect("開く");
    locked.lock().expect("ロック");
    assert_eq!(read(&root, "f"), Err(Error::InUse));
    locked.unlock().expect("解放");
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));
    assert!(start.elapsed() < Duration::from_secs(5), "待たされた");
}

/// 相手が oplock を持っていると、普通に開くだけで、相手が手放すまで待たされる。
#[test]
fn held_oplock_does_not_block() {
    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
    use windows_sys::Win32::System::Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_1;
    use windows_sys::Win32::System::Threading::CreateEventW;
    use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

    let sb = Sandbox::new();
    let path = sb.write("f", INSIDE);
    let root = sb.root();
    let holder = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(&path)
        .expect("開く");
    // 要求は、相手に破られるまで完了しない。領域は OS が後から書くので、テストの終わりまで残す。
    let overlapped: &'static mut OVERLAPPED = Box::leak(Box::default());
    // SAFETY: 名前も属性も渡さない。
    overlapped.hEvent = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    assert!(!overlapped.hEvent.is_null());
    // SAFETY: 入出力の領域は使わず、`overlapped` は解放しない。
    let done = unsafe {
        DeviceIoControl(
            holder.as_raw_handle() as HANDLE,
            FSCTL_REQUEST_OPLOCK_LEVEL_1,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            overlapped,
        )
    };
    let error = std::io::Error::last_os_error();
    assert_eq!(done, 0);
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_IO_PENDING as i32),
        "oplock を取れない"
    );

    let start = Instant::now();
    assert_eq!(read(&root, "f"), Err(Error::InUse));
    assert!(start.elapsed() < Duration::from_secs(5), "待たされた");
    drop(holder);
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));
}

/// 許可したフォルダより上の移動は、OS が断る。`sys::steps_to` が 1 つ上までしか見ないのは、これを前提にしている。
#[test]
fn ancestors_cannot_move_while_root_is_open() {
    let sb = Sandbox::new();
    let deep = sb.allowed.join("a").join("b");
    fs::create_dir_all(&deep).expect("a/b");
    let root = Root::open(&deep, Limits::default()).expect("開く");
    let away = sb.outside.join("away");
    for ancestor in [&sb.allowed.join("a"), &sb.allowed] {
        assert!(fs::rename(ancestor, &away).is_err(), "移動できてしまった");
    }
    drop(root);
    fs::rename(sb.allowed.join("a"), &away).expect("閉じれば移せる");
}

#[test]
fn dacl_denied_file_is_permission_denied() {
    let sb = Sandbox::new();
    let file = sb.write("f", INSIDE);
    sb.write("d/x", INSIDE);
    let icacls = |path: &Path, args: &[&str]| {
        let out = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .expect("icacls");
        assert!(out.status.success(), "{out:?}");
    };
    // S-1-1-0 は Everyone。RD は、ファイルでは中身の読み取り、フォルダでは一覧。
    let dir = sb.allowed.join("d");
    for path in [&file, &dir] {
        icacls(path, &["/deny", "*S-1-1-0:(RD)"]);
    }
    let root = sb.root();
    assert_eq!(read(&root, "f"), Err(Error::PermissionDenied));
    assert_eq!(root.list(&rel("d")).err(), Some(Error::PermissionDenied));
    for path in [&file, &dir] {
        icacls(path, &["/remove:d", "*S-1-1-0"]);
    }
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));
}

/// 1 つ上のフォルダの属性は、移動を見つけるために要る。読めないなら、開くときに断る。
#[test]
fn unreadable_parent_is_refused_at_open() {
    let sb = Sandbox::new();
    let parent = sb.allowed.join("p");
    let child = parent.join("child");
    sb.write("p/child/f", INSIDE);
    let icacls = |path: &Path, args: &[&str]| {
        let out = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .expect("icacls");
        assert!(out.status.success(), "{out:?}");
    };
    // 属性の読み取り（RA）は、さらに上のフォルダを一覧（RD）できるだけでも許されるので、両方を拒否する。
    icacls(&parent, &["/deny", "*S-1-1-0:(RA)"]);
    icacls(&sb.allowed, &["/deny", "*S-1-1-0:(RD)"]);
    // 前提: それでも、許可するフォルダそのものは読める。
    let direct = fs::read_to_string(child.join("f"));
    let opened = Root::open(&child, Limits::default());
    icacls(&sb.allowed, &["/remove:d", "*S-1-1-0"]);
    icacls(&parent, &["/remove:d", "*S-1-1-0"]);
    assert_eq!(direct.expect("直接は読める"), INSIDE);
    // バックアップの特権が有効だと、開き方によっては DACL を素通りする。落ちたときに見分けられるように出す。
    let privileges = Command::new("whoami").arg("/priv").output();
    assert_eq!(
        opened.err(),
        Some(Error::PermissionDenied),
        "{:?}",
        privileges.map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
    );
    let root = Root::open(&child, Limits::default()).expect("戻せば開ける");
    assert_eq!(read(&root, "f").as_deref(), Ok(INSIDE));
}

/// `attrib +O` 相当。古い階層型ストレージなどが、中身を別の場所へ移したファイルに付ける。
#[test]
fn offline_attribute_is_not_downloaded() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};

    let sb = Sandbox::new();
    let path = sb.write("f", INSIDE);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` は NUL で終わり、呼び出しの間生きている。
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) };
    assert_ne!(ok, 0);
    let root = sb.root();
    assert_eq!(
        entry(&root, &RelPath::root(), "f").kind,
        EntryKind::NotDownloaded
    );
    assert_eq!(read(&root, "f"), Err(Error::NotDownloaded));
}
