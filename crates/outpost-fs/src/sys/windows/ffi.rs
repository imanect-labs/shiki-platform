//! Windows の API の呼び出し。**このクレートで `unsafe` を許すのは、このファイルだけ。**
//!
//! 外へは安全な関数だけを出す。判断はせず、OS の返した値をそのまま返す。
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_COMPLETE_IF_OPLOCKED, FILE_OPEN, FILE_OPEN_NO_RECALL,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE, NTSTATUS,
    OBJ_CASE_INSENSITIVE, STATUS_NAME_TOO_LONG, STATUS_OPLOCK_BREAK_IN_PROGRESS, STATUS_SUCCESS,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, FileBasicInfo, FileFullDirectoryInfo, FileFullDirectoryRestartInfo,
    FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// `dir` の直下の `name` を開く。`name` が空なら `dir` そのものを開き直す。
///
/// 名前は `dir` のハンドルを起点に解決され、パスの文字列には戻さない。`dir` が `None` なら、`name` は
/// `\??\` で始まる NT の絶対パス。必ず付ける指定:
/// - `OPEN_REPARSE_POINT`: リンク・ジャンクションをたどらず、それ自身を開く
/// - `OPEN_NO_RECALL`: 未取得のファイルのダウンロードを始めない
/// - `COMPLETE_IF_OPLOCKED`: ほかのプログラムが oplock を手放すのを待たない
///
/// `BACKUP_INTENT` は付けない。付けると、バックアップの特権を持つプロセスが DACL を素通りする。
pub(super) fn open_at(
    dir: Option<&File>,
    name: &[u16],
    access: u32,
    options: u32,
) -> Result<File, NTSTATUS> {
    let Ok(length) = u16::try_from(size_of_val(name)) else {
        return Err(STATUS_NAME_TOO_LONG);
    };
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.map_or(ptr::null_mut(), File::as_raw_handle),
        ObjectName: &raw const name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut handle: HANDLE = ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    // SAFETY: 渡すポインタはすべて、この関数の間生きているローカル変数か、呼び出し元から借りた `name` を指す。
    // OS は `name` の中身を書き換えない。
    let status = unsafe {
        NtCreateFile(
            &raw mut handle,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &raw const attributes,
            &raw mut io_status,
            ptr::null(),
            0,
            // ほかのプログラムの読み書き・削除・改名を妨げない。
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            options
                | FILE_OPEN_REPARSE_POINT
                | FILE_OPEN_NO_RECALL
                | FILE_COMPLETE_IF_OPLOCKED
                | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(status);
    }
    // SAFETY: 成功（0 以上）したので `handle` は有効で、ほかに持ち主はいない。
    let file = File::from(unsafe { OwnedHandle::from_raw_handle(handle) });
    match status {
        STATUS_SUCCESS => Ok(file),
        // 開けたが、相手がまだ手放していない。このまま読むと待たされるので、閉じて「使用中」にする。
        STATUS_OPLOCK_BREAK_IN_PROGRESS => Err(status),
        other => Err(other),
    }
}

pub(super) fn win32_code(status: NTSTATUS) -> u32 {
    // SAFETY: 値を変換するだけで、ポインタを受け取らない。
    unsafe { RtlNtStatusToDosError(status) }
}

/// `GetFileInformationByHandleEx` で取れる、固定長の情報。
///
/// # Safety
/// `CLASS` は、OS が `Self` の形で書き込む種類でなければならない。どのビット列でも有効な型に限る
/// （`bool` を含む型は、OS が 0 か 1 だけを書くものに限る）。
pub(super) unsafe trait Info: Default {
    const CLASS: FILE_INFO_BY_HANDLE_CLASS;
}

// SAFETY: いずれも、公式の文書にある型と種類の組み合わせ。
unsafe impl Info for FILE_ATTRIBUTE_TAG_INFO {
    const CLASS: FILE_INFO_BY_HANDLE_CLASS = FileAttributeTagInfo;
}
// SAFETY: 同上。
unsafe impl Info for FILE_STANDARD_INFO {
    const CLASS: FILE_INFO_BY_HANDLE_CLASS = FileStandardInfo;
}
// SAFETY: 同上。
unsafe impl Info for FILE_BASIC_INFO {
    const CLASS: FILE_INFO_BY_HANDLE_CLASS = FileBasicInfo;
}
// SAFETY: 同上。
unsafe impl Info for FILE_ID_INFO {
    const CLASS: FILE_INFO_BY_HANDLE_CLASS = FileIdInfo;
}

pub(super) fn query<T: Info>(file: &File) -> io::Result<T> {
    let mut info = T::default();
    // SAFETY: `info` は `T` の大きさの書き込める領域で、`T::CLASS` は `T` の形で書く（`Info` の約束）。
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            T::CLASS,
            (&raw mut info).cast(),
            size_of::<T>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(info)
    }
}

/// ファイルシステムの名前（`NTFS` など）。
pub(super) fn filesystem_name(file: &File) -> io::Result<String> {
    let mut name = [0_u16; 64];
    // SAFETY: `name` は書き込める領域で、大きさ（文字数）を正しく渡している。ほかは受け取らない。
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..end]))
}

/// 一覧を受け取る領域。OS は 8 バイト境界を求める。
#[repr(C, align(8))]
pub(super) struct DirBuf(pub(super) [u8; 16 * 1024]);

/// 一覧の続き（`FILE_FULL_DIR_INFO` の並び）を `buf` に受け取る。もう無ければ `false`。
pub(super) fn read_dir(dir: &File, buf: &mut DirBuf, restart: bool) -> io::Result<bool> {
    let class = if restart {
        FileFullDirectoryRestartInfo
    } else {
        FileFullDirectoryInfo
    };
    // SAFETY: `buf` は 8 バイト境界の書き込める領域で、大きさを正しく渡している。
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle(),
            class,
            (&raw mut buf.0).cast(),
            size_of::<DirBuf>() as u32,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(i32::cast_unsigned) {
        Some(ERROR_NO_MORE_FILES) => Ok(false),
        // 最初から 1 件も無い。`.` と `..` の無い、空のボリュームの最上位で起きる。
        Some(ERROR_FILE_NOT_FOUND) if restart => Ok(false),
        _ => Err(error),
    }
}
