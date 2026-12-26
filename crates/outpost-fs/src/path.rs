use std::fmt;

use crate::error::{Error, InvalidPath, OutsideReason, Result};

/// パス全体の長さの上限（UTF-8 のバイト数）。Windows の上限（UTF-16 で 32,767 文字）に合わせた桁。
const MAX_PATH_BYTES: usize = 32 * 1024;

/// 名前の決まり。Windows の決まりを macOS に当てはめると、`:` を含むような普通のファイルを読めなくなるので分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rules {
    Unix,
    Windows,
}

const RULES: Rules = if cfg!(windows) {
    Rules::Windows
} else {
    Rules::Unix
};

/// 許可したフォルダからの相対パス。区切りは、どの OS でも `/`。
///
/// 作れた時点で、構文の上では外を指さない。リンクなど、実物を見ないと分からないことは開くときに確かめる。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RelPath {
    components: Vec<String>,
}

impl fmt::Debug for RelPath {
    // 名前をログに出さない。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelPath")
            .field("depth", &self.components.len())
            .finish_non_exhaustive()
    }
}

impl RelPath {
    /// 許可したフォルダそのもの。
    pub fn root() -> Self {
        Self {
            components: Vec::new(),
        }
    }

    pub fn parse(path: &str) -> Result<Self> {
        parse_with(path, RULES)
    }

    pub(crate) fn components(&self) -> &[String] {
        &self.components
    }
}

fn parse_with(path: &str, rules: Rules) -> Result<RelPath> {
    if path.len() > MAX_PATH_BYTES {
        return Err(Error::InvalidPath(InvalidPath::TooLong));
    }
    if path.contains('\0') {
        return Err(Error::InvalidPath(InvalidPath::Nul));
    }
    if rules == Rules::Windows {
        check_windows_prefix(path)?;
    }
    if path.starts_with('/') {
        return Err(Error::Outside(OutsideReason::Absolute));
    }
    // 空の要素（`a//b`）と末尾の `/` は、OS によって「リンクをたどる」意味になる（GHSA-hp8f-xmx4-4qrg）ので断る。
    let components = path
        .split('/')
        .map(|name| check_component(name, rules).map(|()| name.to_owned()))
        .collect::<Result<Vec<_>>>()?;
    Ok(RelPath { components })
}

fn check_windows_prefix(path: &str) -> Result<()> {
    let bytes = path.as_bytes();
    let slash = |i: usize| matches!(bytes.get(i), Some(b'/' | b'\\'));
    if slash(0) && slash(1) {
        return Err(Error::Outside(OutsideReason::UncOrDevice));
    }
    if slash(0) {
        return Err(Error::Outside(OutsideReason::Absolute));
    }
    // `a:stream`（1 文字の名前のストリーム）とは区別できない。どちらも断るので問題ない。
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
        return Err(Error::Outside(OutsideReason::Drive));
    }
    Ok(())
}

fn check_component(name: &str, rules: Rules) -> Result<()> {
    match name {
        "" => return Err(Error::InvalidPath(InvalidPath::EmptyComponent)),
        "." => return Err(Error::InvalidPath(InvalidPath::CurrentDir)),
        ".." => return Err(Error::Outside(OutsideReason::Parent)),
        _ => {}
    }
    if rules == Rules::Unix {
        return Ok(());
    }
    // `..\..` のように `\` で区切った親への参照は、使えない文字ではなく「外」と返す。
    if name.split('\\').any(|part| part == "..") {
        return Err(Error::Outside(OutsideReason::Parent));
    }
    if name.contains(':') {
        return Err(Error::InvalidPath(InvalidPath::Stream));
    }
    if name
        .chars()
        .any(|c| c < ' ' || matches!(c, '\\' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(Error::InvalidPath(InvalidPath::Character));
    }
    if name.ends_with([' ', '.']) {
        return Err(Error::InvalidPath(InvalidPath::TrailingSpaceOrDot));
    }
    if is_reserved_on_windows(name) {
        return Err(Error::InvalidPath(InvalidPath::ReservedName));
    }
    Ok(())
}

/// `CON`・`nul.txt`・`COM1 .log` など。拡張子が付いていても、版によってはデバイスとして扱われる。
fn is_reserved_on_windows(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = rest.chars();
    matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(path: &str, rules: Rules) -> Error {
        parse_with(path, rules).expect_err(path)
    }

    #[test]
    fn どの_os_でも断る形() {
        for rules in [Rules::Unix, Rules::Windows] {
            for (path, want) in [
                ("", Error::InvalidPath(InvalidPath::EmptyComponent)),
                ("a//b", Error::InvalidPath(InvalidPath::EmptyComponent)),
                ("a/", Error::InvalidPath(InvalidPath::EmptyComponent)),
                ("./a", Error::InvalidPath(InvalidPath::CurrentDir)),
                ("a/.", Error::InvalidPath(InvalidPath::CurrentDir)),
                ("a\0b", Error::InvalidPath(InvalidPath::Nul)),
                ("..", Error::Outside(OutsideReason::Parent)),
                ("a/../../b", Error::Outside(OutsideReason::Parent)),
                ("/etc/passwd", Error::Outside(OutsideReason::Absolute)),
            ] {
                assert_eq!(err(path, rules), want, "{path:?} {rules:?}");
            }
            let long = "a".repeat(MAX_PATH_BYTES + 1);
            assert_eq!(
                parse_with(&long, rules),
                Err(Error::InvalidPath(InvalidPath::TooLong))
            );
        }
    }

    #[test]
    fn windows_でだけ断る形() {
        use InvalidPath::{Character, ReservedName, Stream, TrailingSpaceOrDot};
        use OutsideReason::{Absolute, Drive, Parent, UncOrDevice};
        for (path, want) in [
            (r"C:\Windows", Error::Outside(Drive)),
            ("C:/Windows", Error::Outside(Drive)),
            ("c:relative", Error::Outside(Drive)),
            (r"\Windows", Error::Outside(Absolute)),
            (r"\\server\share\f", Error::Outside(UncOrDevice)),
            ("//server/share/f", Error::Outside(UncOrDevice)),
            (r"\\?\C:\Windows", Error::Outside(UncOrDevice)),
            (r"\\.\PhysicalDrive0", Error::Outside(UncOrDevice)),
            (r"a\..\..\b", Error::Outside(Parent)),
            (r"a\b", Error::InvalidPath(Character)),
            ("a*", Error::InvalidPath(Character)),
            ("a\u{1}", Error::InvalidPath(Character)),
            ("file.txt:stream", Error::InvalidPath(Stream)),
            ("file.txt::$DATA", Error::InvalidPath(Stream)),
            ("dir:$I30:$INDEX_ALLOCATION/f", Error::InvalidPath(Stream)),
            ("CON", Error::InvalidPath(ReservedName)),
            ("a/nul.txt", Error::InvalidPath(ReservedName)),
            ("com1 .log", Error::InvalidPath(ReservedName)),
            ("LPT¹", Error::InvalidPath(ReservedName)),
            ("conin$", Error::InvalidPath(ReservedName)),
            ("a ", Error::InvalidPath(TrailingSpaceOrDot)),
            ("a./b", Error::InvalidPath(TrailingSpaceOrDot)),
            ("...", Error::InvalidPath(TrailingSpaceOrDot)),
        ] {
            assert_eq!(err(path, Rules::Windows), want, "{path:?}");
        }
    }

    #[test]
    fn 普通の名前は通す() {
        for rules in [Rules::Unix, Rules::Windows] {
            for path in [
                "a",
                "資料/見積 2026.xlsx",
                "📁/🗒.txt",
                ".git/config",
                "a..b",
                "..a",
                "CONSOLE",
                "COM10",
                "COM",
                "LPT",
                "PROGRA~1",
            ] {
                assert!(parse_with(path, rules).is_ok(), "{path:?} {rules:?}");
            }
        }
        // macOS では普通のファイル名（Finder の `/` は、ここでは `:` に見える）。
        for path in ["12:25 メモ", "CON", "a.", r"a\b"] {
            assert!(parse_with(path, Rules::Unix).is_ok(), "{path:?}");
        }
    }

    #[test]
    fn 要素に分かれる() {
        let path = RelPath::parse("a/b/c").expect("parse");
        assert_eq!(path.components(), ["a", "b", "c"]);
        assert!(RelPath::root().components().is_empty());
    }
}
