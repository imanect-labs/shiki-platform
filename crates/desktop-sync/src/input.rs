//! 判断に渡すもの: PC の今、Drive の今、モード、しきい値。

use std::collections::{BTreeMap, BTreeSet};

use crate::ledger::Ledger;
use crate::names::CopyNaming;
use crate::path::RelPath;

/// 内容の SHA-256。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest(pub [u8; 32]);

/// Drive の項目の ID。中身は解釈しない。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DriveId(pub Box<str>);

/// Drive の項目の版。改名や移動でも進む。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub i64);

/// OS のファイル ID（ボリュームの番号も含めて 1 つにしたもの）。中身は解釈しない。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub Box<str>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemKind {
    Folder,
    File,
}

/// PC の 1 項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcItem {
    pub path: RelPath,
    pub file_id: FileId,
    pub content: PcContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcContent {
    Folder,
    File(Digest),
    /// まだ書き込まれている途中のファイル。落ち着いたかどうかは呼び出し側が決め、ここでは今回は触らない。
    Changing,
    /// ファイルはあるが、中身を読めない（使用中など）。削除とはみなさない。
    Unreadable,
    /// シンボリックリンク・ジャンクションなど。同期しない。
    Link,
}

/// PC の一覧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcSnapshot {
    /// 同期するフォルダが見つからない（ドライブの取り外し、フォルダの移動）。
    FolderMissing,
    Listed(PcListing),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcListing {
    /// 同期するフォルダそのもののファイル ID。同じ場所に別のドライブが現れたことに気づくために使う。
    pub root_id: FileId,
    /// 見えた項目の全部。同期しないもの（一時ファイル・リンクなど）も落とさずに渡す。
    pub items: Vec<PcItem>,
    /// 最後まで一覧できたか。読めないフォルダが 1 つでもあれば `false`。
    pub complete: bool,
}

/// Drive の項目に対して本人ができること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ViewOnly,
    Edit,
}

/// Drive の 1 項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveItem {
    pub id: DriveId,
    pub path: RelPath,
    pub version: Version,
    pub access: Access,
    pub content: DriveContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveContent {
    Folder,
    File {
        digest: Digest,
        /// 今、だれかが共同編集で開いている。
        co_editing: bool,
    },
    /// ノートなど、共同編集の記録（Yjs）を正とする文書。まだ同期できない（docs/design-caveats.md PIT-37）。
    Collaborative,
}

/// 台帳にあるのに、Drive の一覧に無い理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// ごみ箱に入ったか、消えたか、同期するフォルダの外へ動いた。
    Deleted,
    /// 本人が見る権限を失った。
    AccessLost,
}

/// Drive の一覧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveSnapshot {
    /// 同期する Drive のフォルダが見つからない（消えたのか、権限を失ったのかも分からないときを含む）。
    FolderMissing,
    /// 同期する Drive のフォルダそのものを見る権限を失った。中の全部の権限を失ったものとして扱う。
    AccessLost,
    Listed(DriveListing),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveListing {
    /// 同期する Drive のフォルダそのものの ID。
    pub root_id: DriveId,
    pub root_access: Access,
    /// 本人が見られる項目の全部。親のフォルダが見えない項目も入れてよい（触らずに返す）。
    pub items: Vec<DriveItem>,
    /// 台帳にあって `items` に無いものの理由。**理由の分からないものは入れない**（消えたとはみなさず、触らない）。
    pub gone: BTreeMap<DriveId, Gone>,
    /// 空いているように見えたのに、前に作ろうとして「同じ名前がある」と Drive に断られたパス（本人に見えない項目が
    /// ある）と、空に見えるのに「空でない」と断られたフォルダのパス。渡さないと、同じ操作で毎回止まり、その先へ進めない。
    pub refused: BTreeSet<RelPath>,
    /// 最後まで一覧できたか。
    pub complete: bool,
}

/// 同期の向き。既定は一方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// PC から Drive への一方向。PC の削除は送らない。Drive 側にも変更があるものは保留にする。
    #[default]
    OneWay,
    /// 双方向。
    TwoWay,
}

/// 大量の削除とみなすしきい値。どちらかを超えたら、同期の全体を止める。PC と Drive のごみ箱へ移すものを合わせて、
/// フォルダも 1 件と数える。権限を失ったものを消す操作は数えない（止めると、見せてはいけない内容が残る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletionLimits {
    /// 1 回に消してよい件数。
    pub max_count: usize,
    /// 1 回に消してよい割合（台帳の件数に対する百分率）。
    pub max_percent: usize,
    /// 消す件数がこれより少なければ、割合は見ない（数件しか無いフォルダで毎回止まらないように）。
    pub percent_applies_from: usize,
}

impl Default for DeletionLimits {
    fn default() -> Self {
        Self {
            max_count: 50,
            max_percent: 20,
            percent_applies_from: 10,
        }
    }
}

impl DeletionLimits {
    pub(crate) fn exceeded(&self, deletions: usize, total: usize) -> bool {
        let percent = deletions >= self.percent_applies_from
            && deletions.saturating_mul(100) > total.saturating_mul(self.max_percent);
        deletions > self.max_count || percent
    }
}

/// 台帳を読んだ結果。
#[derive(Debug, Clone, Copy)]
pub enum LedgerSource<'a> {
    /// あるはずの台帳が無い。初めて同期するときは、空の台帳（[`Ledger::new`]）を [`LedgerSource::Loaded`] で渡す。
    Missing,
    /// 台帳を読めない。
    Unreadable,
    Loaded(&'a Ledger),
}

/// [`crate::decide`] に渡すもの。
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    pub ledger: LedgerSource<'a>,
    pub pc: &'a PcSnapshot,
    pub drive: &'a DriveSnapshot,
    pub mode: Mode,
    pub limits: DeletionLimits,
    pub naming: &'a CopyNaming,
}

/// 一覧の中身が食い違っていないか。
pub(crate) fn listings_are_consistent(pc: &PcListing, drive: &DriveListing) -> bool {
    let pc_kind = |content| match content {
        PcContent::Folder => ItemKind::Folder,
        _ => ItemKind::File,
    };
    let drive_kind = |content| match content {
        DriveContent::Folder => ItemKind::Folder,
        _ => ItemKind::File,
    };
    let mut ids = BTreeSet::from([&drive.root_id]);
    is_tree(pc.items.iter().map(|i| (&i.path, pc_kind(i.content))))
        && has_no_file_above(drive.items.iter().map(|i| (&i.path, drive_kind(i.content))))
        && drive.items.iter().all(|i| ids.insert(&i.id))
}

/// パスの重なりが無く、ファイルの中に項目が無いか。Drive では、個別に共有された項目だけが見えて、親のフォルダが
/// 見えないことがあるので、親が無いのは食い違いとみなさない。
fn has_no_file_above<'a>(items: impl Iterator<Item = (&'a RelPath, ItemKind)> + Clone) -> bool {
    let mut kinds = BTreeMap::new();
    items
        .clone()
        .all(|(path, kind)| kinds.insert(path.as_str(), kind).is_none())
        && items.into_iter().all(|(path, _)| {
            path.parent()
                .is_none_or(|p| kinds.get(p) != Some(&ItemKind::File))
        })
}

/// パスの重なりが無く、どの項目の親もフォルダとして一覧にあるか。
pub(crate) fn is_tree<'a>(items: impl Iterator<Item = (&'a RelPath, ItemKind)> + Clone) -> bool {
    let mut paths = BTreeSet::new();
    let mut folders = BTreeSet::new();
    for (path, kind) in items.clone() {
        if !paths.insert(path.as_str()) {
            return false;
        }
        if kind == ItemKind::Folder {
            folders.insert(path.as_str());
        }
    }
    items
        .into_iter()
        .all(|(path, _)| path.parent().is_none_or(|p| folders.contains(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 大量の削除は件数か割合のどちらかで決まる() {
        let limits = DeletionLimits::default();
        // 件数: 50 件までは進め、51 件で止める。
        assert!(!limits.exceeded(50, 1000));
        assert!(limits.exceeded(51, 1000));
        // 割合: 10 件以上で 20% を超えたら止める。ちょうど 20% は進める。
        assert!(!limits.exceeded(10, 50));
        assert!(limits.exceeded(10, 49));
        assert!(!limits.exceeded(9, 9));
        assert!(!limits.exceeded(0, 0));
    }
}
