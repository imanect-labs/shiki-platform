//! 作る時点で権限を付ける。作ってから絞ると、その間に開かれうる。
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    LocalFree, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// OS が `LocalAlloc` で確保したもの。捨てるときに返す。
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: OS の関数が確保して返したポインタで、ほかでは解放しない。
        unsafe { LocalFree(self.0) };
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn create_new(path: &Path) -> io::Result<File> {
    let user = current_user_sid()?;
    // 持ち主を本人にし、本人だけに全部の操作を許す。P は、フォルダの権限を継がない印。
    let sddl: Vec<u16> = format!("O:{user}D:P(A;;FA;;;{user})\0")
        .encode_utf16()
        .collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: sddl は NUL で終わり、descriptor は書き込める。大きさは要らないので null を渡してよい。
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    })?;
    let descriptor = Local(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };

    // 長いパスも開けるよう、フォルダを `\\?\` の形に直す。
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let full = fs::canonicalize(dir)?.join(name);
    let mut wide: Vec<u16> = full.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    // SAFETY: wide は NUL で終わり、attributes とその中の descriptor は呼び出しの間生きている。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &raw const attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 今開いた、ほかに持ち主のいないハンドル。
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// SID の文字列の長さの上限（NUL を含む・OS の `SECURITY_MAX_SID_STRING_CHARACTERS`）。
const MAX_SID_TEXT: usize = 187;

/// このプロセスを動かしている利用者の SID（`S-1-5-…`）。
fn current_user_sid() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: GetCurrentProcess の値は閉じなくてよい。token は書き込める。
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
    // SAFETY: 今開いた、ほかに持ち主のいないハンドル。
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // TOKEN_USER（16 バイト）と、いちばん長い SID（68 バイト）が入る。u64 の並びなので、境界もそろう。
    let mut buffer = [0_u64; 16];
    let mut written = 0;
    // SAFETY: buffer は渡した大きさだけ書き込める。
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &raw mut written,
        )
    })?;
    // SAFETY: 成功したので、buffer の先頭は TOKEN_USER で、境界もそろっている。
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = ptr::null_mut();
    // SAFETY: sid は buffer の中を指し、buffer はまだ生きている。
    check(unsafe { ConvertSidToStringSidW(sid, &raw mut text) })?;
    let text = Local(text.cast());
    let start = text.0.cast::<u16>();
    // SAFETY: OS が返した NUL で終わる文字列なので、NUL までは読める。
    let units: Vec<u16> = (0..MAX_SID_TEXT)
        .map(|i| unsafe { *start.add(i) })
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16(&units).map_err(|_| io::ErrorKind::InvalidData.into())
}
