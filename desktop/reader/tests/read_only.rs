//! 押す・入力する・フォーカスを移す OS の関数を、ソースのどこからも呼んでいないことを確かめる。
//! （実際に読んでも窓の前後と入力中の欄が動かないことは、windows.rs で確かめる。）
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN: &[&str] = &[
    // Windows
    ".Invoke(",
    ".Toggle(",
    ".Select(",
    ".AddToSelection(",
    ".Expand(",
    ".Collapse(",
    ".SetValue(",
    ".SetFocus(",
    ".DoDefaultAction(",
    ".ScrollIntoView(",
    ".ShowContextMenu(",
    "SendInput",
    "SendMessage",
    "PostMessage",
    "SetForegroundWindow",
    // macOS
    "perform_action",
    "set_attribute_value",
    "post_keyboard_event",
    "AXIsProcessTrustedWithOptions(",
    "CGEvent",
];

fn sources(folder: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn nothing_presses_types_or_moves_the_focus() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 8);
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for word in FORBIDDEN {
            assert!(!text.contains(word), "{} に {word}", file.display());
        }
    }
}
