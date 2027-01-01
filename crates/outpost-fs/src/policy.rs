//! 何を読ませ、何を断るか。**安全側の既定は、すべてこのファイルで決める。**
//!
//! OS ごとのコード（`sys`）は事実（[`Facts`]）を集めるだけで、断る・通すを決めない。

use std::time::SystemTime;

use crate::error::{Error, OutsideReason, Result};

/// 1 回の呼び出しで使うメモリを抑えるための上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 1 回の範囲読み取りで返す最大のバイト数。
    pub max_read_bytes: usize,
    /// 一覧の 1 ページの件数。
    pub page_entries: usize,
    /// 1 つのフォルダから返す件数の合計。超えたら一覧を失敗にする（途中までを全部と取り違えさせない）。
    pub max_dir_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_read_bytes: 8 * 1024 * 1024,
            page_entries: 1_000,
            max_dir_entries: 100_000,
        }
    }
}

/// ボリュームとその中の番号。同じ実体なら、名前や大文字・小文字が違っても同じ値になる。
///
/// ファイルが消えた後は、別のファイルに使い回されることがある。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub(crate) volume: u64,
    pub(crate) file: u128,
}

/// OS から見た種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    File,
    Dir,
    /// シンボリックリンク、ジャンクション、ボリュームのマウントポイントなど、別の場所を指すもの。
    Link,
    /// 別のボリュームがマウントされている。越える前に OS が断ったので、中身は分からない。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Mount,
    /// デバイス、パイプ、ソケット、見分けられないもの。
    Other,
}

/// 開いたハンドル（または、たどらずに調べた名前）から集めた事実。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts {
    pub(crate) class: Class,
    pub(crate) id: FileId,
    /// この実体を指す名前の数。
    pub(crate) links: u64,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
    /// 最後に変わった時刻（1970 年からのナノ秒）。利用者が書き換えられる更新日時とは別のもので、
    /// 移動があったかを見るために使う（`trail`）。
    pub(crate) changed: i128,
    /// 中身がこの端末に無く、読むとダウンロードが始まる。
    pub(crate) not_downloaded: bool,
}

/// 一覧に出す種類。
///
/// `File` でも、開くときに断ることがある（ハードリンクの数や権限は、一覧だけでは分からない OS がある）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Link,
    NotDownloaded,
    /// 別のボリュームがマウントされている。
    OtherVolume,
    Other,
}

/// 種類を決める。`volume` は、分かるときだけ（許可したフォルダのもの, 対象のもの）を渡す。
pub(crate) fn classify(
    class: Class,
    not_downloaded: bool,
    volume: Option<(u64, u64)>,
) -> EntryKind {
    match class {
        Class::Link => EntryKind::Link,
        Class::Mount => EntryKind::OtherVolume,
        Class::Other => EntryKind::Other,
        Class::File | Class::Dir if volume.is_some_and(|(root, own)| root != own) => {
            EntryKind::OtherVolume
        }
        Class::File | Class::Dir if not_downloaded => EntryKind::NotDownloaded,
        Class::File => EntryKind::File,
        Class::Dir => EntryKind::Dir,
    }
}

/// 開いてよいもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Allowed {
    File,
    Dir,
}

/// 開いてよいかを決める。
pub(crate) fn judge(facts: &Facts, root_volume: u64) -> Result<Allowed> {
    let volume = Some((root_volume, facts.id.volume));
    match classify(facts.class, facts.not_downloaded, volume) {
        // 名前が 2 つ以上あるファイルは、もう 1 つの名前が許可したフォルダの外にあるかもしれない。
        EntryKind::File if facts.links > 1 => Err(Error::HardLinked),
        EntryKind::File => Ok(Allowed::File),
        // フォルダのリンク数は子フォルダの数などを表すので、見ない。
        EntryKind::Dir => Ok(Allowed::Dir),
        EntryKind::Link => Err(Error::Link),
        EntryKind::NotDownloaded => Err(Error::NotDownloaded),
        EntryKind::OtherVolume => Err(Error::Outside(OutsideReason::OtherVolume)),
        EntryKind::Other => Err(Error::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(class: Class) -> Facts {
        Facts {
            class,
            id: FileId { volume: 1, file: 2 },
            links: 1,
            size: 0,
            modified: None,
            changed: 0,
            not_downloaded: false,
        }
    }

    #[test]
    fn 安全側の既定() {
        assert_eq!(judge(&facts(Class::File), 1), Ok(Allowed::File));
        assert_eq!(judge(&facts(Class::Dir), 1), Ok(Allowed::Dir));
        assert_eq!(judge(&facts(Class::Link), 1), Err(Error::Link));
        assert_eq!(judge(&facts(Class::Other), 1), Err(Error::Unsupported));
        assert_eq!(
            judge(&facts(Class::Mount), 1),
            Err(Error::Outside(OutsideReason::OtherVolume))
        );
        assert_eq!(
            judge(&facts(Class::Dir), 9),
            Err(Error::Outside(OutsideReason::OtherVolume))
        );
        for class in [Class::File, Class::Dir] {
            let cloud = Facts {
                not_downloaded: true,
                ..facts(class)
            };
            assert_eq!(judge(&cloud, 1), Err(Error::NotDownloaded));
        }
    }

    #[test]
    fn リンク数はファイルだけで見る() {
        let two = |class| Facts {
            links: 2,
            ..facts(class)
        };
        assert_eq!(judge(&two(Class::File), 1), Err(Error::HardLinked));
        assert_eq!(judge(&two(Class::Dir), 1), Ok(Allowed::Dir));
    }
}
