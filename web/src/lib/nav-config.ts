import {
  ClipboardCheck,
  Clock,
  Database,
  File as FileIcon,
  FileText,
  FolderOpen,
  Home,
  LayoutGrid,
  type LucideIcon,
  MessageSquareText,
  MessagesSquare,
  Search,
  Settings,
  Share2,
  Sparkles,
  Star,
  Store,
  Trash2,
  Workflow,
} from "lucide-react";

/// ナビゲーションの単一定義（項目・ルート・アイコン）。
/// サイドバーと現在地判定（aria-current）はここを正本に組み立てる。

export type NavLeaf = {
  key: string;
  label: string;
  href: string;
  icon: LucideIcon;
};

/// ドライブの区画（本文上端のタブ・DriveTabs）。`backend` が false の項目は本 issue 時点で
/// API が無く、ページは「作り込んだ空状態」を表示する（フェイクデータを置かない）。
export type DriveChild = NavLeaf & { backend: boolean };

/// ドライブのルート。サイドバーの「ドライブ」はここ（ホーム）へ遷移する。
export const DRIVE_ROOT = "/drive";

export const DRIVE_CHILDREN: DriveChild[] = [
  { key: "home", label: "ホーム", href: "/drive", icon: Home, backend: true },
  { key: "recent", label: "最近使った", href: "/drive/recent", icon: Clock, backend: false },
  { key: "favorites", label: "お気に入り", href: "/drive/favorites", icon: Star, backend: false },
  { key: "shared", label: "共有済み", href: "/drive/shared", icon: Share2, backend: true },
  { key: "trash", label: "ゴミ箱", href: "/drive/trash", icon: Trash2, backend: true },
];

export const DRIVE_ICON: LucideIcon = FolderOpen;

/// スキル / ミニアプリ（Phase 6）。サイドバーのトップレベル項目。
export const SKILLS_NAV: NavLeaf = { key: "skills", label: "スキル", href: "/skills", icon: Sparkles };
export const APPS_NAV: NavLeaf = { key: "apps", label: "アプリ", href: "/apps", icon: LayoutGrid };

/// 職員間メッセージ（Phase 14）。チャンネル／DM の入口。
export const MESSAGES_NAV: NavLeaf = {
  key: "messages",
  label: "メッセージ",
  href: "/messages",
  icon: MessagesSquare,
};

/// ワークフロー（Phase 10）。dnd エディタと実行履歴の入口。
export const WORKFLOWS_NAV: NavLeaf = {
  key: "workflows",
  label: "ワークフロー",
  href: "/workflows",
  icon: Workflow,
};

/// 業務データ（Phase 15・構造化データのテーブル・ビュー）。
export const DATA_NAV: NavLeaf = { key: "data", label: "データ", href: "/data", icon: Database };

/// ストア（#1482）。テンプレート・ワークフロー・スキル・アプリを探して使い始める。サイドバーではナビのタイルの下の
/// 1 行（承認の受信箱の入口はベルへ移した）。
export const STORE_NAV: NavLeaf = { key: "store", label: "ストア", href: "/store", icon: Store };

/// 承認の受信箱（ワークフローの承認待ち・GAP-08）。サイドバーではベル（新しいチャットの横）から入る。
export const APPROVALS_NAV: NavLeaf = {
  key: "approvals",
  label: "承認",
  href: "/approvals",
  icon: ClipboardCheck,
};

/// あるパスがナビ項目のアクティブ対象かを判定する。
/// 完全一致、またはルート（"/" を除く）配下のサブパスを active とみなす。
export function isActivePath(href: string, pathname: string): boolean {
  if (href === "/") return pathname === "/";
  return pathname === href || pathname.startsWith(`${href}/`);
}

/// 没入エディタ（ノート/スライド/CSV/Office 文書）のルートか判定する。
///
/// これらのページは編集そのものが主役なので、シェル上部バーを隠しサイドバーを畳んで
/// 全画面に近い集中モードにする（下書き /notes/draft 等も含む）。ドライブ一覧や
/// チャットは対象外（ナビゲーションが主役）。
export function isEditorRoute(pathname: string): boolean {
  return /^\/(notes|slides|csv|office|pdf)\//.test(pathname);
}

/// シェルのサイドバーを一時的に畳むルートか判定する。
///
/// 没入エディタ（編集が主役）に加え、メッセージ画面も自前で 3 ペインを持つため、左端のサイドバーを
/// 開いたままだと 4 列になって本文が痩せる。畳むのは一時的で、離脱時に「入った時の状態」へ戻る
/// （手動 pref は書き換えない）。
export function collapsesSidebar(pathname: string): boolean {
  return isEditorRoute(pathname) || isActivePath(MESSAGES_NAV.href, pathname);
}

/// PC の上部の現在地バーを出さないルートか判定する（ページがクロームを登録していれば出す）。
///
/// 没入エディタに加え、メッセージ画面も各ペインが自前のヘッダを持つため、汎用バーを重ねると
/// 「双子のバー」になる。
export function hidesShellHeader(pathname: string): boolean {
  return isEditorRoute(pathname) || isActivePath(MESSAGES_NAV.href, pathname);
}

/// スマホの浮いた操作（左上のメニュー）をページ自身のヘッダに置くルートか判定する。
///
/// メッセージ画面はペインごとに上端のバーを持つので、浮いたボタンを重ねると本文の上に 4rem の空きができる。
/// このルートではメニューのボタンをページのヘッダに置き、ドロワへの導線を保つ（MobileMenuButton）。
export function ownsMobileChrome(pathname: string): boolean {
  return isActivePath(MESSAGES_NAV.href, pathname);
}

/// パスからヘッダのページタイトルを解決する（現在地表示）。
export function resolvePageTitle(pathname: string): string {
  if (pathname === "/") return "ホーム";
  if (pathname.startsWith("/c/")) return "チャット";
  if (pathname === "/settings") return "設定";
  if (pathname === "/search") return "文書検索";
  if (isActivePath(MESSAGES_NAV.href, pathname)) return "メッセージ";
  if (pathname.startsWith("/pdf/")) return "PDF";
  if (pathname.startsWith("/file/")) return "ファイル";
  if (isActivePath(SKILLS_NAV.href, pathname)) return "スキル";
  if (isActivePath(APPS_NAV.href, pathname)) return "アプリ";
  if (isActivePath(WORKFLOWS_NAV.href, pathname)) return "ワークフロー";
  if (isActivePath(DATA_NAV.href, pathname)) return "データ";
  if (isActivePath(APPROVALS_NAV.href, pathname)) return "承認";
  if (isActivePath(STORE_NAV.href, pathname)) return "ストア";
  const child = DRIVE_CHILDREN.find((c) => c.href === pathname);
  // ドライブのルート（home child）は単に「ドライブ」。下位ページのみ親付きで示す。
  if (child) return child.key === "home" ? "ドライブ" : `ドライブ・${child.label}`;
  if (pathname.startsWith(DRIVE_ROOT)) return "ドライブ";
  return "Shiki";
}

/// パスからヘッダのアイコンを解決する。
export function resolvePageIcon(pathname: string): LucideIcon {
  if (pathname === "/") return MessageSquareText;
  if (pathname.startsWith("/c/")) return MessageSquareText;
  if (pathname === "/settings") return Settings;
  if (pathname === "/search") return Search;
  if (isActivePath(MESSAGES_NAV.href, pathname)) return MESSAGES_NAV.icon;
  if (pathname.startsWith("/pdf/")) return FileText;
  if (pathname.startsWith("/file/")) return FileIcon;
  if (isActivePath(SKILLS_NAV.href, pathname)) return SKILLS_NAV.icon;
  if (isActivePath(APPS_NAV.href, pathname)) return APPS_NAV.icon;
  if (isActivePath(WORKFLOWS_NAV.href, pathname)) return WORKFLOWS_NAV.icon;
  if (isActivePath(DATA_NAV.href, pathname)) return DATA_NAV.icon;
  if (isActivePath(APPROVALS_NAV.href, pathname)) return APPROVALS_NAV.icon;
  if (isActivePath(STORE_NAV.href, pathname)) return STORE_NAV.icon;
  const child = DRIVE_CHILDREN.find((c) => c.href === pathname);
  if (child) return child.icon;
  return DRIVE_ICON;
}
