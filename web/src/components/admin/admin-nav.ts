import {
  Bug,
  Database,
  Home,
  type LucideIcon,
  ScrollText,
  Sparkles,
  Users,
  Workflow,
} from "lucide-react";

import type { MeResponse } from "@/lib/api";

/// 管理コンソールのナビの単一定義（レール・プロダクトメニュー・パンくず）。

export type AdminMenuItem = {
  label: string;
  href: string;
  /// API が未実装のモック画面（バッジを出す）。
  mock?: boolean;
  /// 配下のパスでは選択中にしない（下位の画面が別の項目として並ぶとき）。
  exact?: boolean;
  /// この機能が使える環境でだけ出す（`/me` の値で決める）。
  requires?: "desktop_devices_available";
};

/// パスがこの項目（またはその配下）か。
export function isMenuItemActive(
  item: AdminMenuItem,
  pathname: string,
): boolean {
  return (
    pathname === item.href ||
    (!item.exact && pathname.startsWith(`${item.href}/`))
  );
}

export type AdminMenuGroup = { label: string; items: AdminMenuItem[] };

export type AdminSection = {
  key: string;
  label: string;
  icon: LucideIcon;
  /// レールから飛ぶ先。
  href: string;
  /// このセクションに属するパスの接頭辞。
  prefix: string;
  /// 2 列目のプロダクトメニュー（無いセクションは 1 画面だけ）。
  menu?: AdminMenuGroup[];
  mock?: boolean;
  /// 誰が開けるか。`admin` は組織管理者（`organization#admin`）、`audit` は監査閲覧者
  /// （`organization#audit_viewer`・#634）。両者は独立で、互いに含意しない。
  access: AdminAccess;
};

export type AdminAccess = "admin" | "audit";

/// メニューのうち、この環境で使えるものだけ（空になったまとまりは落とす）。
export function visibleMenu(
  menu: AdminMenuGroup[],
  me: Pick<MeResponse, "desktop_devices_available"> | null | undefined,
): AdminMenuGroup[] {
  return menu
    .map((group) => ({
      ...group,
      items: group.items.filter((i) => !i.requires || me?.[i.requires]),
    }))
    .filter((group) => group.items.length > 0);
}

/// 管理コンソールの入口に必要な権限（`/me` の値）。
export type AdminPermissions = Pick<MeResponse, "is_admin" | "can_view_audit">;

export function canOpen(
  access: AdminAccess,
  me: AdminPermissions | null | undefined,
): boolean {
  if (!me) return false;
  return access === "audit" ? me.can_view_audit : me.is_admin;
}

export const ADMIN_SECTIONS: AdminSection[] = [
  {
    key: "home",
    label: "ホーム",
    icon: Home,
    href: "/admin",
    prefix: "/admin",
    access: "admin",
  },
  {
    key: "bug-reports",
    label: "不具合の報告と要望",
    icon: Bug,
    href: "/admin/bug-reports",
    prefix: "/admin/bug-reports",
    access: "admin",
    menu: [
      {
        label: "不具合の報告と要望",
        items: [
          { label: "受信箱", href: "/admin/bug-reports", exact: true },
          { label: "受付設定", href: "/admin/bug-reports/settings" },
        ],
      },
    ],
  },
  {
    key: "access",
    label: "アクセス管理",
    icon: Users,
    href: "/admin/members",
    prefix: "/admin/(members|roles|directory|devices)",
    access: "admin",
    menu: [
      {
        label: "メンバー",
        items: [
          { label: "メンバー", href: "/admin/members", mock: false },
          { label: "ロール", href: "/admin/roles", mock: false },
          { label: "AD連携", href: "/admin/directory", mock: false },
        ],
      },
      { label: "PC", items: [{
            label: "登録した PC",
            href: "/admin/devices",
            requires: "desktop_devices_available",
          }] },
    ],
  },
  {
    key: "ai",
    label: "AI",
    icon: Sparkles,
    href: "/admin/ai/usage",
    prefix: "/admin/ai",
    access: "admin",
    menu: [
      {
        label: "分析",
        items: [
          { label: "活用状況", href: "/admin/ai/insights", exact: true },
          { label: "利用者と部署", href: "/admin/ai/insights/adoption" },
          { label: "用途", href: "/admin/ai/insights/use-cases" },
          { label: "効果", href: "/admin/ai/insights/impact" },
          { label: "検索の取りこぼし", href: "/admin/ai/insights/search-misses" },
          { label: "見つからなかった文書", href: "/admin/ai/insights/missed-documents" },
          { label: "利用量", href: "/admin/ai/usage" },
        ],
      },
      {
        label: "設定",
        items: [
          { label: "モデル", href: "/admin/ai/models" },
          { label: "プロバイダ", href: "/admin/ai/providers" },
          { label: "分析の設定", href: "/admin/ai/insights/settings" },
        ],
      },
    ],
  },
  {
    key: "data",
    label: "データ",
    icon: Database,
    href: "/admin/data/settings",
    prefix: "/admin/data",
    access: "admin",
    menu: [
      {
        label: "業務データ",
        items: [
          { label: "設定", href: "/admin/data/settings" },
          { label: "クエリ最適化", href: "/admin/data/optimizer" },
        ],
      },
      {
        label: "社内文書の検索",
        items: [{ label: "取り込み", href: "/admin/data/search" }],
      },
    ],
  },
  {
    key: "workflows",
    label: "ワークフロー",
    icon: Workflow,
    href: "/admin/workflows/settings",
    prefix: "/admin/workflows",
    access: "admin",
    menu: [
      {
        label: "ワークフロー",
        items: [{ label: "設定", href: "/admin/workflows/settings" }],
      },
    ],
  },
  {
    key: "audit",
    label: "監査ログ",
    icon: ScrollText,
    href: "/admin/audit",
    prefix: "/admin/audit",
    access: "audit",
  },
];

/// その人が開けるセクション（レール・モバイルのメニューに出すもの）。
export function visibleSections(
  me: AdminPermissions | null | undefined,
): AdminSection[] {
  return ADMIN_SECTIONS.filter((s) => canOpen(s.access, me));
}

/// 管理コンソールの入口（管理者はホーム、監査閲覧者だけの人は監査ログ）。どちらでもなければ null。
export function adminEntry(
  me: AdminPermissions | null | undefined,
): string | null {
  if (me?.is_admin) return "/admin";
  if (me?.can_view_audit) return "/admin/audit";
  return null;
}

/// パスが属するセクション（最長一致・ホームは完全一致のみ）。
export function sectionFor(pathname: string): AdminSection {
  const hit = ADMIN_SECTIONS.find(
    (s) => s.key !== "home" && new RegExp(`^${s.prefix}(/|$)`).test(pathname),
  );
  return hit ?? ADMIN_SECTIONS[0];
}

/// パスに対応するメニュー項目（パンくずの末尾）。
export function menuItemFor(pathname: string): AdminMenuItem | undefined {
  return sectionFor(pathname)
    .menu?.flatMap((g) => g.items)
    .find((i) => isMenuItemActive(i, pathname));
}
