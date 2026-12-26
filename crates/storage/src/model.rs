//! ストレージのドメインモデル（ノード・アップロード結果の DTO）。

use authz::{Namespace, Relation, Subject};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// ノード種別（フォルダ or ファイル）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Folder,
    File,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "folder" => Some(NodeKind::Folder),
            "file" => Some(NodeKind::File),
            _ => None,
        }
    }
}

/// ストレージノード（ファイル/フォルダのメタデータ）。
#[derive(Debug, Clone)]
pub struct Node {
    pub id: Uuid,
    pub org: String,
    pub tenant_id: String,
    pub kind: NodeKind,
    pub name: String,
    pub parent_id: Option<Uuid>,
    pub blob_sha256: Option<String>,
    pub size_bytes: Option<i64>,
    pub content_type: Option<String>,
    pub version: i64,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_by: String,
    /// 最終更新者の subject（Task 11P.10）。内容更新/リネーム/移動/削除/復元で設定する
    /// （AI 編集は AI 主体名義）。作成時は created_by と一致する。
    pub updated_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// ファイルの内容版 1 件（Task 1.7・履歴一覧/特定版取得で使う）。
///
/// `version` は `Node::version` と一致し、内容を持つ版（create / 内容更新 / 版復元）だけが
/// 履歴に並ぶ（rename/move 等のメタ版は欠番になる）。同一内容の版は `blob_sha256` を共有する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersion {
    /// テナント境界を上流（集約/キャッシュ）まで運ぶため day-1 から保持する（API 層で落とす）。
    pub tenant_id: String,
    pub version: i64,
    pub blob_sha256: String,
    pub size_bytes: i64,
    pub content_type: String,
    /// この版を作成した subject。
    pub author: String,
    pub created_at: DateTime<Utc>,
    /// AI 提案バージョンか（Task 11.8・PIT-44）。true の間は current を進めておらず、
    /// RAG 索引にも乗らない。editor の「採用」で通常の新バージョンとして複製される。
    pub is_proposal: bool,
    /// 提案の実行主体（提案バージョンのみ Some・author と同じ subject 表現）。
    pub proposed_by: Option<String>,
}

/// `begin_upload`（declare）の結果＝アップロード用 presigned チケット。
///
/// クライアントは `upload_url` へバイトを直接 PUT し、`upload_id` で finalize する。
/// 重複排除は finalize 時（＝実バイトのアップロード＝所持証明の後）に行うため、
/// declare 段階では宣言ハッシュだけで他人の内容を取得できない（所持証明前の dedup を避ける）。
#[derive(Debug)]
pub struct UploadTicket {
    pub upload_id: Uuid,
    pub upload_url: String,
}

/// ダウンロード presigned URL（発行結果）。
#[derive(Debug)]
pub struct DownloadTicket {
    pub url: String,
    /// URL の有効秒数（クライアントが失効を判断するため）。
    pub expires_in_secs: u64,
}

/// 子一覧・名前の検索の 1 ページ（**権限フィルタ済み**・PIT-13）。
///
/// `items` は呼び出しユーザーが viewer 以上を持つノードのみ。`next_cursor` が
/// `Some` なら続きがあり、次回 `list_children`（名前の検索は `search_nodes_by_name`）に渡すと続きから取得できる
/// （keyset カーソル方式）。ページの後ろに見えるものがあるときだけ `Some` で、ちょうど `limit` 件で尽きたら `None`
/// （BUG-180）。OpenFGA に問う数の上限に届いたページは `limit` より少ないか空で、続きの位置は見えないノードを
/// 指しうる（このときは後ろに見えるものが無く、次のページが空で終わることもある・BUG-187）。中身は見えないノードの名前を含みうる内部の値
/// なので、外へ出す API はテナントと一覧の種類に束縛して暗号化する（`data::DataStore::seal_list_cursor`）。
#[derive(Debug)]
pub struct ChildPage {
    pub items: Vec<Node>,
    pub next_cursor: Option<String>,
}

/// 「共有されたもの」の続きの位置（並びのキー `(updated_at, id)` の最後の値・キーセット）。
///
/// 見えないノードを指すことがある（BUG-162）ので、外へ出すときは呼び出し側（API）がテナントに束縛して暗号化する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedPosition {
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
}

/// 「共有されたもの」の 1 ページ（新しい順）。`next` が `Some` なら続きがある（`items` が空でも続きがあることがある）。
#[derive(Debug)]
pub struct SharedPage {
    pub items: Vec<Node>,
    pub next: Option<SharedPosition>,
}

/// 子一覧の並び替えキー。keyset カーソルをこのキーに織り込み、サーバ側でソートする
/// （クライアント側の全件ソートは採らない＝全件取得の禁止・無限スクロール）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildSortKey {
    /// 名前（既定）。
    Name,
    /// 更新日時。
    Updated,
    /// サイズ（フォルダは 0 とみなす）。
    Size,
}

/// 子一覧の並び順（キー＋方向）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildSort {
    pub key: ChildSortKey,
    /// `true` で降順。
    pub desc: bool,
}

impl Default for ChildSort {
    fn default() -> Self {
        Self {
            key: ChildSortKey::Name,
            desc: false,
        }
    }
}

impl ChildSort {
    /// 続きの位置を使ってよい一覧を 1 つに決める文字列（並び ＋ `within`。`within` はフォルダーの id・検索の語など）。
    ///
    /// 外へ出す続きの位置の封（`data::DataStore::seal_list_cursor` の `scope`）に使い、並びやフォルダーを変えて
    /// 前の位置を使い回すと読めない位置として断る（BUG-187・D-131）。
    #[must_use]
    pub fn cursor_scope(self, within: &str) -> String {
        let key = match self.key {
            ChildSortKey::Name => "name",
            ChildSortKey::Updated => "updated",
            ChildSortKey::Size => "size",
        };
        let dir = if self.desc { "desc" } else { "asc" };
        format!("{key}:{dir}:{within}")
    }
}

/// パンくず 1 要素（祖先ノードの最小情報）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub id: Uuid,
    pub name: String,
    pub kind: NodeKind,
}

/// 共有先（subject）。個人ユーザー（`user`）とロール/部署（`role`）を対象とする。
///
/// `role` 共有（#76）は、共有先の識別子が呼び出し元の tenant で名前空間化される
/// （`role:<tenant>|<id>#member`・SAAS.1/#84）ためテナント境界を越えない。ロールメンバーシップは
/// Keycloak claim（roles/groups＝部署）由来のタプルが正本（role provisioning・[`ShareTarget::subject`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShareTarget {
    /// 個人ユーザー（`user:<tenant>|<id>`）。
    User { id: String },
    /// ロール/部署（`role:<tenant>|<id>#member`）。そのロールのメンバー（配下ロール込みの
    /// 階層展開）へ共有する。id は Keycloak の role/group 由来（AD の OU/部署を含む）。
    Role { id: String },
}

impl ShareTarget {
    /// OpenFGA タプル右辺の subject に変換する（tenant 名前空間化・SAAS.1）。
    /// 共有先も呼び出し元の tenant で名前空間化されるため、他テナントの user/role を
    /// 指定しても自テナント名前空間の識別子になり越境しない。
    pub fn subject(&self, ns: &Namespace<'_>) -> Subject {
        match self {
            ShareTarget::User { id } => ns.user(id),
            // role 共有は `role:<tenant>|<id>#member`（そのロールのメンバー集合）。
            ShareTarget::Role { id } => ns.role_member(id),
        }
    }

    /// 直接の共有の写し（`node_direct_share.subject`）に入れる、テナント名を含まない形。
    ///
    /// テナントは行の `tenant_id` 列が持つ。ここに含めると、列だけを付け替えるテナント移行で古い名前が残る。
    pub fn local_subject(&self) -> String {
        match self {
            ShareTarget::User { id } => format!("user:{id}"),
            ShareTarget::Role { id } => format!("role:{id}#member"),
        }
    }

    /// [`Self::local_subject`] の逆。解けなければ `None`。
    pub fn parse_local(subject: &str) -> Option<Self> {
        if let Some(id) = subject.strip_prefix("user:") {
            return Some(ShareTarget::User { id: id.to_owned() });
        }
        let id = subject.strip_prefix("role:")?.strip_suffix("#member")?;
        Some(ShareTarget::Role { id: id.to_owned() })
    }

    /// OpenFGA Read で得た subject 文字列を共有先へ戻す。
    /// `user:<tenant>|<id>` → User、`role:<tenant>|<id>#member` → Role。
    /// 共有相手として解釈できない subject（他テナント・owner の user・parent の folder 等）は `None`。
    pub fn parse_subject(ns: &Namespace<'_>, s: &str) -> Option<Self> {
        if let Some(id) = ns.parse_user_subject(s) {
            return Some(ShareTarget::User { id: id.to_string() });
        }
        if let Some(id) = ns.parse_role_member_subject(s) {
            return Some(ShareTarget::Role { id: id.to_string() });
        }
        None
    }
}

/// 共有で付与できる役割。owner/parent/member ではなく viewer/editor のみを許す
/// （閉じた共有語彙。design.md のストレージ ReBAC は viewer/editor）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareRole {
    Viewer,
    Editor,
}

impl ShareRole {
    /// OpenFGA relation へ写す（明示共有と同じ直接 relation・broad reconcile で使う）。
    pub fn relation(self) -> Relation {
        match self {
            ShareRole::Viewer => Relation::Viewer,
            ShareRole::Editor => Relation::Editor,
        }
    }

    /// 共有リンク redeem 由来の per-user relation へ写す（#366）。`viewer`/`editor` を含意する
    /// 専用 relation で、明示共有（`viewer`/`editor`）とタプルの出自を分ける。リンク失効時の
    /// per-user reconcile はこの relation のみを剥奪するため、既存の明示共有を誤って消さない。
    pub fn relation_via_link(self) -> Relation {
        match self {
            ShareRole::Viewer => Relation::ViewerViaLink,
            ShareRole::Editor => Relation::EditorViaLink,
        }
    }

    /// relation を共有役割へ戻す（viewer/editor 以外は `None`）。
    pub fn from_relation(relation: Relation) -> Option<Self> {
        match relation {
            Relation::Viewer => Some(ShareRole::Viewer),
            Relation::Editor => Some(ShareRole::Editor),
            _ => None,
        }
    }

    /// DB 保存用の文字列表現（`viewer`/`editor`）。
    pub fn as_str(self) -> &'static str {
        match self {
            ShareRole::Viewer => "viewer",
            ShareRole::Editor => "editor",
        }
    }

    /// DB 文字列から復元する（未知値は `None`）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "viewer" => Some(ShareRole::Viewer),
            "editor" => Some(ShareRole::Editor),
            _ => None,
        }
    }
}

/// 一覧に出すノードの共有の状態（表示用・認可には使わない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareState {
    /// このノードに、作成者以外の人・部署への共有か、有効な共有リンクがある。
    Direct,
    /// このノードには無く、上のフォルダの共有を受け継いでいる。
    Inherited,
    /// どちらも無い。
    None,
}

/// 共有リンクの公開範囲（audience・#342。旧 #338 の一般アクセスレベルを流用）。
///
/// broad な audience は共有先（subject）に写る: `organization` / `anyone` ともに
/// `organization:<tenant>|<org>#member`（社内＝現テナント）。#342 レビュー A-2 で `anyone`→`user:*`
/// を廃し、両者を organization#member に寄せた（`user:*` は将来の viewer 限定・跨ぎ閲覧 `authenticated`
/// 専用に予約）。`anyone` は互換のため列挙に残すが `organization` と同義に縮退している。
/// `restricted` は付与ゼロ（台帳ポインタのみ・タプルを書かない）。詳細は
/// [`crate::service::share_link_util::broad_subject`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeneralAccessLevel {
    /// 既存アクセス者のみ（付与ゼロの純ポインタ）。
    Restricted,
    /// 社内（現テナント/組織内）の全メンバー。
    Organization,
    /// 互換のための旧「すべての認証済みユーザー」。現在は `Organization` と同義に縮退（A-2）。
    Anyone,
}

impl GeneralAccessLevel {
    /// DB 保存用の文字列表現。`restricted` は行の不在で表すため DB には現れない。
    pub fn as_str(self) -> &'static str {
        match self {
            GeneralAccessLevel::Restricted => "restricted",
            GeneralAccessLevel::Organization => "organization",
            GeneralAccessLevel::Anyone => "anyone",
        }
    }

    /// DB 文字列から復元する（未知値は `None`）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "restricted" => Some(GeneralAccessLevel::Restricted),
            "organization" => Some(GeneralAccessLevel::Organization),
            "anyone" => Some(GeneralAccessLevel::Anyone),
            _ => None,
        }
    }
}

/// 共有リンク 1 件（作成の発行結果・一覧要素の両方に使う・#342）。
///
/// `audience` は [`GeneralAccessLevel`] を再利用する（`restricted` = 既存アクセス者のみの
/// 純ポインタ／`organization`／`anyone`）。パスワードは **`has_password` の真偽のみ**露出し、
/// ハッシュ・平文は決して返さない。`token` はリンクの URL/redeem 起点で、発行 owner にのみ返す
/// （URL 再表示のため一覧にも含める）。失効済み（`revoked_at` 有り）のリンクは一覧に含めない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ShareLink {
    pub link_id: Uuid,
    pub token: String,
    pub audience: GeneralAccessLevel,
    pub role: ShareRole,
    pub expires_at: Option<DateTime<Utc>>,
    pub has_password: bool,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    /// このリンクを redeem（解錠）した人数（#369 C-3）。パスワード付きリンクのみ増える
    /// （broad リンクは台帳を持たないため常に 0）。owner が「誰が使ったか」を把握する手がかり。
    pub redeem_count: i64,
}

/// 共有リンクを redeem（解錠）した 1 ユーザー（owner 向け可視化・個別取り消し・#369 C-3）。
///
/// `display_name` は `directory_user` から解決（無ければ `None`＝UI は user_id 表示にフォールバック）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ShareLinkGrant {
    pub user_id: String,
    pub display_name: Option<String>,
    pub granted_at: DateTime<Utc>,
}

/// 共有相手 1 件（誰に・どの役割で共有したか）。
///
/// `display_name` / `email` は呼び出し元テナント（＋ org）のディレクトリから解決した表示用の補助
/// （#741）。別テナント・未登録の相手は `None`（UI は短縮 ID でフォールバック表示する）。
/// `email` は user のみ（role は常に `None`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ShareEntry {
    pub target: ShareTarget,
    pub role: ShareRole,
    pub display_name: Option<String>,
    pub email: Option<String>,
}
