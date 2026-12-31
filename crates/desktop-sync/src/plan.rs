//! 判断の結果: 順番つきの「すること」、触らずに知らせるもの、全体を止める理由。
//!
//! 上書き・削除・移動の操作は、その操作が前提にしている状態（[`PcFile`]・[`DriveTarget`] など）を値として必ず持つ。
//! 条件はこのクレートの判断だけが作り、外からは読むことしかできない。

use crate::input::{Digest, DriveId, FileId, ItemKind, Mode, Version};
use crate::names::NameProblem;
use crate::path::RelPath;

/// 判断の結果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// **上から順に**実行する。条件が 1 つでも外れたら、そこでやめて残りは実行せず、一覧を取り直して判断し直す。
    /// 実行する前に [`crate::Ledger::prepare`]、終わったら [`crate::Ledger::commit`] で台帳に書く。
    pub steps: Vec<Step>,
    /// 触らなかったものと、その理由。次に判断しても、状況が変わるまで同じものが返る。
    pub held: Vec<Held>,
    /// 同期の全体を止める理由。**このときも、`steps` に残っているものは実行する。** `steps` に、ごみ箱へ入れる削除は 1 件も無い
    /// （[`Halt::TooManyDeletions`] のときだけ、権限を失ったものを消す操作と、その前の台帳の書き直しが残る）。
    pub halt: Option<Halt>,
}

/// すること 1 つと、その理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub action: Action,
    pub reason: StepReason,
}

/// 条件: PC のこのパスに、この内容のファイルがある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcFile {
    pub(crate) path: RelPath,
    pub(crate) digest: Digest,
}

impl PcFile {
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    pub fn digest(&self) -> Digest {
        self.digest
    }
}

/// 条件: PC のこのパスに、このファイル ID のフォルダがある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcFolder {
    pub(crate) path: RelPath,
    pub(crate) file_id: FileId,
}

impl PcFolder {
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    pub fn file_id(&self) -> &FileId {
        &self.file_id
    }
}

/// 条件: PC のこのパスに、このファイルかフォルダがある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcTarget {
    File(PcFile),
    Folder(PcFolder),
}

impl PcTarget {
    pub fn path(&self) -> &RelPath {
        match self {
            Self::File(file) => &file.path,
            Self::Folder(folder) => &folder.path,
        }
    }
}

/// 置き先のフォルダ。パスが同じでも、別のフォルダに差し替わっていたら置かないように、ID で指す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParentFolder<Id> {
    /// もとからあるフォルダ。同期するフォルダそのものも、その ID（[`crate::PcListing::root_id`]・
    /// [`crate::DriveListing::root_id`]）で指す。
    Existing(Id),
    /// この計画の、この番号（[`Plan::steps`] の添え字）の操作で作ったフォルダ。ID は、その操作の結果で分かる。
    CreatedByStep(usize),
}

/// 条件: PC のこのパスが空いていて（大文字と小文字だけが違う名前も無い。動かすもの自身は数えない）、入れる先のフォルダが
/// `parent` のままである。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcVacant {
    pub(crate) path: RelPath,
    pub(crate) parent: ParentFolder<FileId>,
}

impl PcVacant {
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    pub fn parent(&self) -> &ParentFolder<FileId> {
        &self.parent
    }
}

/// 条件: PC のこのパスに、ちょうどこの名前のものが無いままで（大文字と小文字だけが違うものは、あってもよい）、上のフォルダの
/// うち PC にあるいちばん近いものが、`folder_path` に `folder` のままである（フォルダごと動かして、中のものを戻したときに
/// 気づくため）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcMissing {
    pub(crate) path: RelPath,
    pub(crate) folder_path: Option<RelPath>,
    pub(crate) folder: ParentFolder<FileId>,
}

impl PcMissing {
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    /// `None` なら、同期するフォルダそのもの。
    pub fn folder_path(&self) -> Option<&RelPath> {
        self.folder_path.as_ref()
    }
    pub fn folder(&self) -> &ParentFolder<FileId> {
        &self.folder
    }
}

/// Drive の項目の、あるべき版。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedVersion {
    Exact(Version),
    /// この計画の、この番号（[`Plan::steps`] の添え字）の操作で Drive が返した版。
    ReturnedByStep(usize),
}

/// 条件: Drive のこの項目が、このパスに、この版である。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveTarget {
    pub(crate) id: DriveId,
    pub(crate) path: RelPath,
    pub(crate) kind: ItemKind,
    pub(crate) version: ExpectedVersion,
}

impl DriveTarget {
    pub fn id(&self) -> &DriveId {
        &self.id
    }
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    pub fn kind(&self) -> ItemKind {
        self.kind
    }
    pub fn version(&self) -> ExpectedVersion {
        self.version
    }
}

/// 条件: Drive のこのフォルダが、この版のままである（改名・移動・復元されていない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFolderVersion {
    pub(crate) id: DriveId,
    pub(crate) version: ExpectedVersion,
}

impl DriveFolderVersion {
    pub fn id(&self) -> &DriveId {
        &self.id
    }
    pub fn version(&self) -> ExpectedVersion {
        self.version
    }
}

/// 条件: Drive のこのファイルがこの版で、**だれも共同編集で開いていない**（開いただけでは版は進まない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveIdleFile {
    pub(crate) target: DriveTarget,
}

impl DriveIdleFile {
    pub fn target(&self) -> &DriveTarget {
        &self.target
    }
}

/// 条件: Drive のこのファイルがこの版で、取ってきた中身がこの内容である。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFile {
    pub(crate) target: DriveTarget,
    pub(crate) digest: Digest,
}

impl DriveFile {
    pub fn target(&self) -> &DriveTarget {
        &self.target
    }
    pub fn digest(&self) -> Digest {
        self.digest
    }
}

/// 条件: Drive のこのパスが空いていて（動かすもの自身は数えない）、入れる先のフォルダが `parent` のままである。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveVacant {
    pub(crate) path: RelPath,
    pub(crate) parent: ParentFolder<DriveId>,
}

impl DriveVacant {
    pub fn path(&self) -> &RelPath {
        &self.path
    }
    pub fn parent(&self) -> &ParentFolder<DriveId> {
        &self.parent
    }
}

/// 条件: この項目が、Drive から消えたままである（本人が見る権限を失ったままである）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveGone {
    pub(crate) id: DriveId,
}

impl DriveGone {
    pub fn id(&self) -> &DriveId {
        &self.id
    }
}

/// 削除するもの。フォルダは、**空であることも条件**にする（後から入ったものを巻き込まない）。PC では、OS が置く
/// 管理用のファイル（[`crate::is_os_managed`]）だけが残っていれば空とみなし、一緒に消す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal<File, Folder> {
    File(File),
    EmptyFolder(Folder),
}

/// 台帳に書く 1 項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub(crate) id: DriveId,
    pub(crate) path: RelPath,
    pub(crate) version: ExpectedVersion,
    pub(crate) file_id: FileId,
    /// ファイルなら内容。フォルダなら `None`。
    pub(crate) digest: Option<Digest>,
    /// 同じ場所で作り直されたフォルダの、前の ID。
    pub(crate) replaces: Option<DriveId>,
}

/// すること。条件の値が無ければ作れない。
///
/// ```compile_fail,E0451
/// // 条件の値は、外からは作れない。
/// let path = desktop_sync::RelPath::parse("a").unwrap();
/// let parent = desktop_sync::ParentFolder::CreatedByStep(0);
/// let vacant = desktop_sync::PcVacant { path, parent };
/// ```
///
/// ```compile_fail,E0308
/// use desktop_sync::{Action, DriveTarget, RelPath};
/// // パスだけでは、移動を書けない。
/// fn unconditional(item: DriveTarget) -> Action {
///     let to = RelPath::parse("a").unwrap();
///     Action::TrashOnDrive { item: desktop_sync::Removal::EmptyFolder(item), missing_on_pc: to, inside: Vec::new() }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// PC の新しいファイルを Drive に作る。
    SendNew { source: PcFile, to: DriveVacant },
    /// PC の内容を、Drive のファイルの新しい版にする。
    SendUpdate { source: PcFile, onto: DriveIdleFile },
    /// Drive にフォルダを作る。`replaces` は、Drive から消えていた前のフォルダ。
    CreateDriveFolder {
        source: PcFolder,
        to: DriveVacant,
        replaces: Option<DriveId>,
    },
    /// Drive の中で改名・移動する。`on_pc` は、PC で動かした後の姿。
    MoveOnDrive {
        item: DriveTarget,
        to: DriveVacant,
        on_pc: PcTarget,
    },
    /// Drive のごみ箱へ移す。`inside` は、入っているフォルダの全部（近いものから。同期するフォルダそのものは含まない）。
    /// どれかが Drive で変わっていれば、消さずに PC に戻すので、版が同じままであることも条件にする。
    TrashOnDrive {
        item: Removal<DriveIdleFile, DriveTarget>,
        missing_on_pc: PcMissing,
        inside: Vec<DriveFolderVersion>,
    },
    /// Drive のファイルを PC に置く。
    PlaceOnPc { source: DriveFile, to: PcVacant },
    /// PC のファイルを Drive の内容に置き換える。置き換える前に、今の内容を退避する。`copy` は、PC の編集を残した別名の
    /// コピー。あれば、これが今もあることも条件にする（本人がコピーのほうを書き換えると、編集が残る所が無くなるため）。
    ReplaceOnPc {
        source: DriveFile,
        over: PcFile,
        copy: Option<PcFile>,
    },
    /// PC にフォルダを作る。`with_contents` は、PC で消したフォルダが Drive で変わっていたので、中身ごと戻すとき。
    CreatePcFolder {
        source: DriveTarget,
        to: PcVacant,
        with_contents: bool,
    },
    /// PC の中で、別名のコピーを作る（元のファイルは残す）。
    CopyOnPc { source: PcFile, to: PcVacant },
    /// PC の中で改名・移動する。`on_drive` は、Drive で動かした後の姿。
    MoveOnPc {
        item: PcTarget,
        to: PcVacant,
        on_drive: DriveTarget,
    },
    /// PC のごみ箱へ移す。
    TrashOnPc {
        item: Removal<PcFile, PcFolder>,
        gone: DriveGone,
    },
    /// 権限を失ったものを PC から消す（一方向では、Drive から PC に置いたものだけ）。**ごみ箱にも退避にも残さず、アプリが残した前の版の退避も消す**（§5.4）。
    PurgeFromPc {
        item: Removal<PcFile, PcFolder>,
        lost: DriveGone,
    },
    /// 権限を失ったファイルについて、アプリが残した前の版の退避だけを消す（§5.4）。PC のファイルには触れない。
    /// `still_held` なら、送っていない編集などが PC に残っているので、台帳の項目は残す。
    PurgeBackups { lost: DriveGone, still_held: bool },
    /// 両側が一致しているので、台帳だけを今の姿に合わせる。
    RecordInLedger(Record),
    /// PC で置き換えて保存されていたので、台帳のファイル ID だけを今のものにする。置き始めの記録など、ほかは変えない。
    RecordFileIdInLedger { id: DriveId, file_id: FileId },
    /// どちらの側にも無いので、台帳から外す。
    ForgetInLedger { id: DriveId },
    /// 一方向の間に PC で消えた印を台帳に付ける。
    MarkMissingInLedger { id: DriveId },
    /// PC で消されたが、入っていたフォルダが Drive で変わっていたので、PC に戻す印を台帳に付ける。
    MarkRestoringInLedger { id: DriveId },
    /// 台帳のモードを変える。
    SetLedgerMode { mode: Mode },
}

/// することの理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StepReason {
    NewOnPc,
    NewOnDrive,
    ChangedOnPc,
    ChangedOnDrive,
    /// 両側が別の内容に変わった。Drive の版を元の名前に置き、PC の編集を別名で残す。
    ChangedOnBoth,
    /// 共同編集中なので、PC の編集を別名で残す。
    CoEditing,
    /// 閲覧だけできるファイルなので、PC の編集や改名を Drive に送らない。
    ViewOnly,
    RenamedOnPc,
    RenamedOnDrive,
    DeletedOnPc,
    DeletedOnDrive,
    /// PC で消されたが、Drive で変わっていた（または消す権限が無い）ので、PC に戻す。
    RestoredOnPc,
    /// 中に入れるファイルのために、消えていたフォルダを作り直す。
    NeededByContents,
    AccessLost,
    /// PC で置き換えて保存され、ファイル ID が変わっていた。
    SavedByReplacing,
    /// 両側が同じになっている。
    AlreadySame,
    DeletedOnBoth,
    /// 一方向では PC の削除を伝えない。
    OneWayDeletion,
    ModeChanged,
}

/// 触らなかったもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// 画面に出すパス（PC、Drive、台帳の順に、ある所のもの）。
    pub path: RelPath,
    pub kind: ItemKind,
    pub drive_id: Option<DriveId>,
    pub reason: HoldReason,
}

/// 触らなかった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HoldReason {
    /// PC で編集・改名したが、Drive では消えている。
    ChangedOnPcButDeletedOnDrive,
    /// PC のこのパスにあるのが、台帳の別のファイルである。更新なのか改名なのかを本人に確かめる。
    AnotherFileInItsPlace,
    /// 一方向の間に PC で消えていた。双方向にする前に、本人が [`OldDeletionChoice`] から選ぶ。
    ChooseForOldDeletion,
    /// PC のファイルを置き換えている途中で止まり、その後に、前でも後でもない内容になっていた（§4.3）。
    ChangedWhileReplacing,
    /// 権限を失ったが、Drive に送っていない編集か、新しいファイルがある。消さずに残してある。権限が戻れば、ふつうの
    /// 同期に戻る。
    AccessLostWithUnsentEdit,
    /// 一方向: 権限を失ったが、元から PC にあったものなので消さずに残し、同期の対象から外している。権限が戻れば、ふつうの
    /// 同期に戻る。
    AccessLostInOneWay,
    /// ファイルとフォルダ（またはリンク）が入れ替わっている。
    KindChanged,

    /// 一方向: PC の削除は Drive に伝えない。
    DeletionNotSent,
    /// 一方向: 前に一致した後で、Drive 側に変更がある。
    ChangedOnDriveFirst,
    /// 一方向: 同じ名前で中身の違うファイルが Drive にある。
    DifferentFileOnDrive,
    /// PC で拡張子を変えた。Drive は、拡張子の変わる改名を受け付けない。
    ExtensionChanged,
    /// 閲覧だけできるので、PC の変更を送れない。
    ViewOnly,
    /// 閲覧だけできるファイルへの編集を残したコピー。本人が名前を変えれば、新しいファイルとして送る。
    KeptOnPc,
    /// 入れる先のフォルダに、追加する権限が無い。
    CannotAddToFolder,
    /// 一方向: 共同編集中なので、PC の変更を送れない。
    CoEditing,
    /// 同じ名前か、大文字と小文字だけが違う名前が、すでにある。
    NameTaken,
    /// 使えない名前。
    BadName(NameProblem),
    /// ノートなど、まだ同期できない種類。
    UnsupportedKind,
    /// 中身を読めない。
    Unreadable,

    /// 一方向: Drive だけにある。
    OnlyOnDrive,
    /// 一時ファイル・ロックファイル・OS の管理用のファイル。
    Temporary,
    /// シンボリックリンクなど。PC の 2 か所以上に見えている同じファイル（ハードリンク）も含む。
    Link,
    /// まだ書き込まれている途中。
    Changing,
    /// 入っているフォルダが保留になっている。
    ParentHeld,
    /// 消すはずのフォルダに、消せないものが残っている。
    FolderNotEmpty,
    /// Drive の一覧にも、消えたものの一覧にも無い。または、入っているフォルダが見えない。
    DriveStateUnknown,
}

/// 保留を、画面でどう扱うか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Attention {
    /// 本人に聞く。答えがあるまで進まない。
    Ask,
    /// 同期できない項目として知らせる。
    Tell,
    /// ふだんは出さない。待てば進むか、もともと同期しないもの。
    Quiet,
}

impl HoldReason {
    pub fn attention(self) -> Attention {
        match self {
            Self::ChangedOnPcButDeletedOnDrive
            | Self::AnotherFileInItsPlace
            | Self::ChooseForOldDeletion
            | Self::AccessLostWithUnsentEdit
            | Self::ChangedWhileReplacing
            | Self::KindChanged => Attention::Ask,
            Self::AccessLostInOneWay
            | Self::DeletionNotSent
            | Self::ChangedOnDriveFirst
            | Self::DifferentFileOnDrive
            | Self::ViewOnly
            | Self::ExtensionChanged
            | Self::KeptOnPc
            | Self::FolderNotEmpty
            | Self::CannotAddToFolder
            | Self::CoEditing
            | Self::NameTaken
            | Self::BadName(_)
            | Self::UnsupportedKind
            | Self::Unreadable
            | Self::DriveStateUnknown => Attention::Tell,
            Self::OnlyOnDrive
            | Self::Temporary
            | Self::Link
            | Self::Changing
            | Self::ParentHeld => Attention::Quiet,
        }
    }
}

/// [`HoldReason::ChooseForOldDeletion`] で本人が選べること（§5.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldDeletionChoice {
    PutBackOnPc,
    StopSyncingOnPc,
    DeleteOnDriveToo,
}

impl OldDeletionChoice {
    pub const ALL: [Self; 3] = [
        Self::PutBackOnPc,
        Self::StopSyncingOnPc,
        Self::DeleteOnDriveToo,
    ];
}

/// 同期の全体を止める理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    LedgerMissing,
    LedgerUnreadable,
    /// 台帳の中身が食い違っている（同じパスや ID が 2 つある、親が無い）。
    LedgerBroken,
    PcFolderMissing,
    /// 同じ場所に、別のフォルダがある。
    PcFolderReplaced,
    PcListingIncomplete,
    DriveFolderMissing,
    DriveListingIncomplete,
    /// 渡された一覧の中身が食い違っている（同じパスや ID が 2 つある、親が無い）。
    ListingBroken,
    /// 消す件数が多すぎる。本人が確かめた後は、しきい値を上げて判断し直す。
    TooManyDeletions {
        deletions: usize,
        total: usize,
    },
}

impl Plan {
    pub(crate) fn halted(halt: Halt) -> Self {
        Self {
            halt: Some(halt),
            ..Self::default()
        }
    }

    /// 本人が [`OldDeletionChoice`] から選ぶものの一覧。
    pub fn old_deletions(&self) -> impl Iterator<Item = &Held> {
        self.held
            .iter()
            .filter(|h| h.reason == HoldReason::ChooseForOldDeletion)
    }
}
