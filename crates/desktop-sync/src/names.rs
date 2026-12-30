//! 名前の規則: 同期できない名前、一時ファイル、大文字と小文字の違い、競合のコピーの名前。

use std::fmt;

use unicode_normalization::UnicodeNormalization;

/// 名前の長さの上限（UTF-16 の単位。Windows・macOS と Drive のどれでも入る長さ）。
const MAX_NAME_UNITS: usize = 255;
/// 競合のコピーの名前に入れる PC 名の長さの上限（文字）。
const MAX_PC_NAME_CHARS: usize = 40;
/// これより長いものは拡張子とみなさない（文字）。
const MAX_EXTENSION_CHARS: usize = 32;

/// 同期できない名前の理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NameProblem {
    /// `<>:"\|?*` か制御文字がある。
    ForbiddenCharacter,
    /// 名前の前後に空白があるか、`.` で終わる。
    EdgeSpaceOrDot,
    /// Windows の予約名（`CON`・`NUL`・`COM1` など。拡張子が付いていても使えない）。
    ReservedName,
    TooLong,
}

/// その名前が同期できない理由。同期できるなら `None`。
///
/// PC の OS に関わらず、いちばん厳しい Windows の規則に合わせる。Mac だけで使える名前を Drive に送ると、同じフォルダを
/// 同期する Windows の PC で開けなくなるため。
pub fn name_problem(name: &str) -> Option<NameProblem> {
    if name
        .chars()
        .any(|c| c.is_control() || r#"<>:"\|?*"#.contains(c))
    {
        return Some(NameProblem::ForbiddenCharacter);
    }
    if name != name.trim() || name.ends_with('.') {
        return Some(NameProblem::EdgeSpaceOrDot);
    }
    if is_reserved(name) {
        return Some(NameProblem::ReservedName);
    }
    (units(name) > MAX_NAME_UNITS).then_some(NameProblem::TooLong)
}

fn units(name: &str) -> usize {
    name.encode_utf16().count()
}

fn is_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    let number = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    number.is_some_and(|n| {
        let mut chars = n.chars();
        matches!(
            (chars.next(), chars.next()),
            (Some('1'..='9' | '¹' | '²' | '³'), None)
        )
    })
}

/// 一時ファイル・Office などのロックファイル・OS が置く管理用のファイル。どちらの側にあっても同期しない。
pub fn is_temporary(name: &str) -> bool {
    let lower = name.to_lowercase();
    let starts = ["~$", ".~lock.", "._"].iter().any(|p| lower.starts_with(p));
    let ends = [".tmp", ".temp", ".crdownload", ".partial", ".download"];
    starts || ends.iter().any(|s| lower.ends_with(s)) || is_os_managed(name)
}

/// OS が勝手に置く管理用のファイル。フォルダを消すときに、一緒に消してよい。
pub fn is_os_managed(name: &str) -> bool {
    [".ds_store", "thumbs.db", "desktop.ini"].contains(&name.to_lowercase().as_str())
}

/// 大文字と小文字、文字の合成と分解の違いを消した形。これが同じ 2 つの名前は、PC で同じフォルダに置けないとみなす。
pub(crate) fn fold(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let upper: String = name.nfc().flat_map(char::to_uppercase).collect();
    upper.to_lowercase().nfc().collect()
}

/// 日付（PC の地方時）。時計を読まないため、呼び出し側が渡す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// 競合のコピーの名前に入れるもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyNaming {
    pub pc_name: String,
    pub date: Date,
}

/// 別名のコピーの種類。名前に入る語で見分け、やり直したときに前に作ったコピーを見つける手がかりにもなる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyKind {
    /// 競合。新しいファイルとして Drive にも送る。
    Conflict,
    /// 閲覧だけできるファイルへの編集。**この名前のままなら、Drive に送らない**（元のファイルの権限が変わっても、
    /// 消えても、見分けられるように、名前そのものに持たせる）。
    KeptOnPc,
}

impl CopyKind {
    fn mark(self) -> &'static str {
        match self {
            Self::Conflict => " の競合 ",
            Self::KeptOnPc => " の未送信の編集 ",
        }
    }
}

impl CopyNaming {
    /// 「元の名前（PC 名 の競合 2026-12-30）.拡張子」。`number` が 2 以上なら日付の後に番号を足す。
    pub(crate) fn name(&self, original: &str, kind: CopyKind, number: usize) -> String {
        let (stem, extension) = split_extension(original);
        let number = if number > 1 {
            format!(" {number}")
        } else {
            String::new()
        };
        let mark = kind.mark();
        let tail = format!(
            "（{}{mark}{}{number}）{extension}",
            self.clean_pc_name(),
            self.date
        );
        let mut room = MAX_NAME_UNITS.saturating_sub(units(&tail));
        let fits = |c: &char| {
            let next = room.checked_sub(c.len_utf16());
            room = next.unwrap_or(0);
            next.is_some()
        };
        let stem: String = stem.chars().take_while(fits).collect();
        format!("{stem}{tail}")
    }

    fn clean_pc_name(&self) -> String {
        let clean = |c: char| match c {
            '（' => '(',
            '）' => ')',
            c if c.is_control() || r#"<>:"/\|?*"#.contains(c) => '_',
            c => c,
        };
        let name: String = self
            .pc_name
            .trim()
            .chars()
            .take(MAX_PC_NAME_CHARS)
            .map(clean)
            .collect();
        if name.is_empty() {
            "PC".to_owned()
        } else {
            name
        }
    }
}

/// `name` が、`original` の別名のコピーとして付けた名前か（PC 名・日付・番号は問わない）。
pub(crate) fn is_copy_of(name: &str, original: &str, kind: CopyKind) -> bool {
    let (stem, extension) = split_extension(original);
    let Some((head, tail)) = name.strip_suffix(extension).and_then(split_tail) else {
        return false;
    };
    let shortened = stem.starts_with(head) && units(name) + 1 >= MAX_NAME_UNITS;
    tail.contains(kind.mark()) && (head == stem || shortened)
}

/// 閲覧だけできるファイルへの編集を残したコピーの名前か。
pub(crate) fn is_kept_on_pc(name: &str) -> bool {
    has_mark(name, CopyKind::KeptOnPc)
}

/// 別名のコピーの名前か（元の名前は問わない）。
pub(crate) fn is_copy_name(name: &str) -> bool {
    has_mark(name, CopyKind::KeptOnPc) || has_mark(name, CopyKind::Conflict)
}

fn has_mark(name: &str, kind: CopyKind) -> bool {
    [name, split_extension(name).0]
        .iter()
        .any(|n| split_tail(n).is_some_and(|(_, tail)| tail.contains(kind.mark())))
}

/// 末尾の「（…）」で分ける。
fn split_tail(name: &str) -> Option<(&str, &str)> {
    name.ends_with('）')
        .then(|| name.rfind('（').map(|at| name.split_at(at)))?
}

/// 名前を、本体と `.` を含む拡張子に分ける。
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name[at..].chars().count() <= MAX_EXTENSION_CHARS => {
            name.split_at(at)
        }
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::CopyKind::{Conflict, KeptOnPc};
    use super::*;

    fn naming(pc: &str) -> CopyNaming {
        CopyNaming {
            pc_name: pc.into(),
            date: Date {
                year: 2026,
                month: 12,
                day: 30,
            },
        }
    }

    #[test]
    fn 同期できない名前を理由つきで見分ける() {
        use NameProblem::{EdgeSpaceOrDot, ForbiddenCharacter, ReservedName, TooLong};
        for (name, want) in [
            ("a?.txt", ForbiddenCharacter),
            ("a:b", ForbiddenCharacter),
            ("a\nb", ForbiddenCharacter),
            (" a", EdgeSpaceOrDot),
            ("a ", EdgeSpaceOrDot),
            ("a.", EdgeSpaceOrDot),
            ("con", ReservedName),
            ("NUL.txt", ReservedName),
            ("Com1.log", ReservedName),
            ("LPT³", ReservedName),
            (&"あ".repeat(256), TooLong),
        ] {
            assert_eq!(name_problem(name), Some(want), "{name:?}");
        }
        for ok in [
            "見積.xlsx",
            ".env",
            "console.log",
            "COM10",
            "COM",
            "a.b.c",
            &"あ".repeat(255),
        ] {
            assert_eq!(name_problem(ok), None, "{ok:?}");
        }
    }

    #[test]
    fn 一時ファイルとロックファイルを見分ける() {
        for name in [
            "~$見積.xlsx",
            ".~lock.a.odt#",
            "~WRL0001.tmp",
            "a.TMP",
            ".DS_Store",
            "Thumbs.db",
            "._a",
        ] {
            assert!(is_temporary(name), "{name}");
        }
        for name in ["tmp", "~a.txt", "template.docx", "a.tmp.docx"] {
            assert!(!is_temporary(name), "{name}");
        }
    }

    #[test]
    fn 大文字小文字と合成分解の違いを消す() {
        assert_eq!(fold("Report.TXT"), fold("report.txt"));
        assert_eq!(fold("か\u{3099}.txt"), fold("が.txt"));
        assert_eq!(fold("Ä.txt"), fold("a\u{308}.txt"));
        assert_ne!(fold("か.txt"), fold("が.txt"));
    }

    #[test]
    fn 競合のコピーの名前を付け_後から見つける() {
        let pc = naming("総務の PC");
        assert_eq!(
            pc.name("見積.xlsx", Conflict, 1),
            "見積（総務の PC の競合 2026-12-30）.xlsx"
        );
        assert_eq!(
            pc.name("見積.xlsx", Conflict, 2),
            "見積（総務の PC の競合 2026-12-30 2）.xlsx"
        );
        assert_eq!(
            pc.name(".env", Conflict, 1),
            ".env（総務の PC の競合 2026-12-30）"
        );
        for (original, number) in [
            ("見積.xlsx", 1),
            ("見積.xlsx", 12),
            (".env", 1),
            ("a（b）.txt", 1),
        ] {
            assert!(
                is_copy_of(&pc.name(original, Conflict, number), original, Conflict),
                "{original}"
            );
        }
        let kept = pc.name("見積.xlsx", KeptOnPc, 1);
        assert_eq!(kept, "見積（総務の PC の未送信の編集 2026-12-30）.xlsx");
        assert!(is_kept_on_pc(&kept) && is_kept_on_pc(&pc.name(".env", KeptOnPc, 2)));
        assert!(!is_kept_on_pc(&pc.name("見積.xlsx", Conflict, 1)));
        assert!(!is_copy_of(&kept, "見積.xlsx", Conflict));
        assert!(!is_copy_of("見積.xlsx", "見積.xlsx", Conflict));
        assert!(!is_copy_of("見積（最終）.xlsx", "見積.xlsx", Conflict));
        assert!(!is_copy_of(
            &pc.name("別.xlsx", Conflict, 1),
            "見積.xlsx",
            Conflict
        ));
        assert!(!is_copy_of(
            &pc.name("見積.docx", Conflict, 1),
            "見積.xlsx",
            Conflict
        ));
    }

    #[test]
    fn 競合のコピーの名前は必ず同期できる名前になる() {
        let long = format!("{}.xlsx", "見".repeat(250));
        let odd = format!("a.{}", "x".repeat(200));
        for pc in ["", "  ", "a/b:c（d）", &"長".repeat(300)] {
            for original in ["a.txt", ".env", &long, &odd] {
                let name = naming(pc).name(original, Conflict, 123);
                assert_eq!(name_problem(&name), None, "{name}");
                assert!(
                    !name.contains('/') && is_copy_of(&name, original, Conflict),
                    "{name}"
                );
            }
        }
    }
}
