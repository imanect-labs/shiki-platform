//! Windows の Cloud Files の仕組み（OneDrive が使うもの）で作った、本物の「未ダウンロード」のファイル。
//!
//! OneDrive そのものではない。同じ仕組みの上で、中身の無いファイルを見分けられることを確かめる。
#![cfg(windows)]
#![allow(unsafe_code, clippy::expect_used, clippy::panic)]

mod common;

use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{entry, read, rel, Sandbox, INSIDE};
use shiki_outpost_fs::{EntryKind, Error, RelPath};
use windows_sys::core::GUID;
use windows_sys::Win32::Storage::CloudFilters::{
    CfConvertToPlaceholder, CfCreatePlaceholders, CfRegisterSyncRoot, CfUnregisterSyncRoot,
    CF_CONVERT_FLAG_MARK_IN_SYNC, CF_CREATE_FLAG_NONE, CF_FS_METADATA, CF_HYDRATION_POLICY,
    CF_HYDRATION_POLICY_FULL, CF_PLACEHOLDER_CREATE_INFO, CF_POPULATION_POLICY,
    CF_POPULATION_POLICY_ALWAYS_FULL, CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT,
    CF_SYNC_POLICIES, CF_SYNC_REGISTRATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
};

fn wide(text: &Path) -> Vec<u16> {
    text.as_os_str().encode_wide().chain([0]).collect()
}

struct SyncRoot(Vec<u16>);

impl Drop for SyncRoot {
    fn drop(&mut self) {
        // SAFETY: パスは NUL で終わる。
        unsafe { CfUnregisterSyncRoot(self.0.as_ptr()) };
    }
}

fn register(path: &Path) -> SyncRoot {
    let path = wide(path);
    let name = wide(Path::new("shiki-outpost-fs-test"));
    let version = wide(Path::new("1"));
    let registration = CF_SYNC_REGISTRATION {
        StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
        ProviderName: name.as_ptr(),
        ProviderVersion: version.as_ptr(),
        ProviderId: GUID::from_u128(0x6b1f_0a52_54b7_4a0e_9d0c_3c1f_2f6a_91d3),
        ..Default::default()
    };
    let policies = CF_SYNC_POLICIES {
        StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
        Hydration: CF_HYDRATION_POLICY {
            Primary: CF_HYDRATION_POLICY_FULL,
            Modifier: 0,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
            Modifier: 0,
        },
        ..Default::default()
    };
    // SAFETY: 渡すポインタはすべて、この呼び出しの間生きている。
    let result = unsafe {
        CfRegisterSyncRoot(
            path.as_ptr(),
            &raw const registration,
            &raw const policies,
            CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT,
        )
    };
    assert_eq!(result, 0, "CfRegisterSyncRoot: {result:#x}");
    SyncRoot(path)
}

fn create_placeholder(dir: &Path, name: &str, size: i64) {
    const TIME: i64 = 133_000_000_000_000_000;
    let dir = wide(dir);
    let name = wide(Path::new(name));
    let identity = [1_u8];
    let mut info = CF_PLACEHOLDER_CREATE_INFO {
        RelativeFileName: name.as_ptr(),
        FsMetadata: CF_FS_METADATA {
            BasicInfo: FILE_BASIC_INFO {
                CreationTime: TIME,
                LastAccessTime: TIME,
                LastWriteTime: TIME,
                ChangeTime: TIME,
                FileAttributes: FILE_ATTRIBUTE_NORMAL,
            },
            FileSize: size,
        },
        FileIdentity: identity.as_ptr().cast(),
        FileIdentityLength: 1,
        ..Default::default()
    };
    let mut processed = 0;
    // SAFETY: 渡すポインタはすべて、この呼び出しの間生きている。
    let result = unsafe {
        CfCreatePlaceholders(
            dir.as_ptr(),
            &raw mut info,
            1,
            CF_CREATE_FLAG_NONE,
            &raw mut processed,
        )
    };
    assert_eq!(
        (result, processed),
        (0, 1),
        "CfCreatePlaceholders: {result:#x}"
    );
}

/// 手元に中身のあるファイル・フォルダを、同期ソフトの管理下に置く（ダウンロード済みの状態）。
fn mark_as_synced(path: &Path) {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("開く");
    let identity = [1_u8];
    // SAFETY: 渡すポインタはすべて、この呼び出しの間生きている。
    let result = unsafe {
        CfConvertToPlaceholder(
            file.as_raw_handle(),
            identity.as_ptr().cast(),
            1,
            CF_CONVERT_FLAG_MARK_IN_SYNC,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(result, 0, "CfConvertToPlaceholder: {result:#x}");
}

#[test]
fn cloud_placeholder_is_not_downloaded_and_not_read() {
    let sb = Sandbox::new();
    let _sync_root = register(&sb.allowed);
    create_placeholder(&sb.allowed, "cloud.txt", 1234);
    sb.write("local.txt", INSIDE);
    let root = sb.root();
    let start = Instant::now();
    let found = entry(&root, &RelPath::root(), "cloud.txt");
    assert_eq!((found.kind, found.size), (EntryKind::NotDownloaded, 1234));
    assert_eq!(root.metadata(&rel("cloud.txt")), Err(Error::NotDownloaded));
    assert_eq!(read(&root, "cloud.txt"), Err(Error::NotDownloaded));
    assert!(start.elapsed() < Duration::from_secs(5), "待たされた");
    // 同じ同期フォルダにある、手元のファイルは読める。
    assert_eq!(read(&root, "local.txt").as_deref(), Ok(INSIDE));

    // 同期ソフトの管理下でも、ダウンロード済みなら読める。
    let synced = sb.write("dir/synced.txt", INSIDE);
    mark_as_synced(&synced);
    mark_as_synced(&sb.allowed.join("dir"));
    assert_eq!(entry(&root, &RelPath::root(), "dir").kind, EntryKind::Dir);
    assert_eq!(
        entry(&root, &rel("dir"), "synced.txt").kind,
        EntryKind::File
    );
    assert_eq!(read(&root, "dir/synced.txt").as_deref(), Ok(INSIDE));
}
