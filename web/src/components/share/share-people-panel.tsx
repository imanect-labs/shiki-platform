"use client";

/// 共有ダイアログの「メンバー・部署」部分（ドライブ・データ表・アーティファクト・会話で共用）。
///
/// - 検索欄は 1 つで、メンバーと部署・ロールをまとめて探す（以前は種別の切り替えが要った）。
///   付ける権限（閲覧/編集）は検索欄の横で 1 回だけ選び、候補の「共有」で付ける。
/// - 検索欄の下は 1 つの領域で、検索語があれば候補、無ければ「共有中の相手」を出す（入れ替え）。
///   高さはダイアログ側で固定し、この領域だけがスクロールする（共有相手が多くても枠は伸びない）。
/// - 既に共有中の相手は候補側にも「閲覧で共有中」と出し、選んだ権限が違えばその場で変更できる
///   （同じ相手に閲覧と編集の 2 つの共有が並ばないように）。
/// - 共有中の相手は頭文字のアバター・表示名・メールで出し（ID は出さない）、行の中で権限を変えたり
///   解除したりできる。表示名・email は共有一覧 API がテナント内ディレクトリから解決して返す（#741）。
///   返らない相手は「名前を取得できないメンバー」＋短縮 ID で区別できるようにする。
/// - 検索は先頭ページのみ（全件取得しない）。別テナントの相手はサーバ側で出ない。
///
/// 付与・解除の API は呼び出し側から受け取る（ドライブ=ノード、アーティファクト=artifact、テーブル=table、会話=thread）。
/// 選べる権限は呼び出し側が `roles` で渡す（テーブルは追加だけも）。探せる相手の種別も `kinds` で絞れる
/// （アプリのテーブルを使える部署・グループは部署だけ・GAP-68）。
/// 共有中の相手の一覧が 403（共有を管理できるのは持ち主だけ）なら、空の一覧と付与の欄を出さず、そのことを知らせる
/// （黙って空に見せると、付与して初めて 403 になる・BUG-78）。403 以外で読み込めなかったときも、空の一覧
/// （まだ誰にも共有していません）に見せず、読み込めなかったことと、もう一度読み込むボタンを出す（BUG-120）。

import * as React from "react";
import { AlertCircle, Loader2, Lock, RotateCcw, Search, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { toast } from "@/components/ui/use-toast";
import type { ThreadRole } from "@/lib/chat-api";
import type { TableShareRole } from "@/lib/data-api";
import { searchDirectory, searchRoles, type ShareRole } from "@/lib/storage";
import { seasonAccentStyle } from "@/lib/season";
import { cn } from "@/lib/utils";

import { GROUP_SEASON, ReachTag, ROLE_SEASON, RoleTag, type ShareRoleKey } from "./role-color";

export type PrincipalKind = "user" | "role";
/// ドライブ・アーティファクトの共有の権限（既定・Rust の ShareRole から生成した型）。
export type BasicPeopleRole = ShareRole;
/// 共有の権限。submitter（追加だけ）はテーブルの共有だけが使う（D-113・Rust の TableShareRole から生成した型）。
/// commenter は会話の共有だけが使う。
export type PeopleRole = TableShareRole | BasicPeopleRole | ThreadRole;
/// 選べる権限の 1 つ（`hint` は一覧の中だけに出す補足）。
export type PeopleRoleOption<R extends PeopleRole = PeopleRole> = { value: R; label: string; hint?: string };
export type PeopleTarget = { type: PrincipalKind; id: string };
/// 共有一覧の 1 件。`display_name` / `email` はサーバが解決できた時だけ入る（email は user のみ）。
export type PeopleEntry<R extends PeopleRole = PeopleRole> = {
  target: PeopleTarget;
  role: R;
  display_name?: string | null;
  email?: string | null;
};

/// 付与の呼び出しに添える、相手のいまの共有（行の中で権限を変えたときだけ。検索から付けるときは無い）。
export type GrantContext<R extends PeopleRole = PeopleRole> = { previous?: PeopleEntry<R> };
/// 共有中の相手の行に足す操作（会話の共有の、作業フォルダーの権限）。
export type EntryExtra<R extends PeopleRole> = (
  entry: PeopleEntry<R>,
  helpers: {
    /// 相手の読み上げ用の名前。
    name: string;
    disabled: boolean;
    /// ほかの操作と重ならないように走らせ、終わったら一覧を読み直す。失敗は知らせる。
    run: (change: () => Promise<void>) => void;
  },
) => React.ReactNode;

/// ドライブ・アーティファクトの共有の権限（既定）。
const DEFAULT_ROLES: PeopleRoleOption<BasicPeopleRole>[] = [
  { value: "viewer", label: "閲覧" },
  { value: "editor", label: "編集" },
];

/// 権限の差し色（閲覧・編集だけ。追加だけは色を持たない）。
const roleSeason = (r: PeopleRole): number | undefined =>
  r === "viewer" || r === "editor" ? ROLE_SEASON[r as ShareRoleKey] : undefined;

/// 探せる相手の種別ごとの検索欄の文。
const SEARCH_PLACEHOLDER: Record<string, string> = {
  "user,role": "名前や部署で検索",
  user: "名前・メールで検索",
  role: "部署・ロール名で検索",
};
const NOT_FOUND: Record<string, string> = {
  "user,role": "該当するメンバー・部署がありません",
  user: "該当するメンバーがいません",
  role: "該当する部署・ロールがありません",
};
/// 1 回の検索で出す候補数（メンバー / 部署・ロール）。先頭ページのみで全件は取らない。
const USER_LIMIT = 8;
const ROLE_LIMIT = 8;

/// 検索結果を種別込みで正規化した 1 候補。
type Candidate = { kind: PrincipalKind; id: string; primary: string; secondary: string };

const entryKey = (e: { target: PeopleTarget; role: PeopleRole }) =>
  `${e.target.type}:${e.target.id}:${e.role}`;
const targetKey = (t: PeopleTarget) => `${t.type}:${t.id}`;

/// 共有を管理できない人（一覧が 403）に出す文（既定はテーブル・ドライブなどの持ち主）。
const DEFAULT_OWNER_ONLY = {
  title: "共有を管理できるのは持ち主だけです",
  body: "共有する相手を変えたいときは、持ち主に頼んでください。",
};

/// 相手を足す・外す操作の呼び名。共有でない画面（アプリのテーブルを使える部署・グループ・GAP-68）は、共有と
/// 言わずに足す・外すと言う（テーブルの共有の画面では渡せないものを「共有した」と言わない・付録 C の P2）。
export type SharePeopleWording = {
  /// 候補の行のボタン（足す前・足した後）。
  grant: string;
  granted: string;
  /// これから足す相手の権限の選び方の読み上げ。
  grantRoleLabel: string;
  /// 足したときと、足せなかったときの知らせの題。
  grantedToast: (name: string) => string;
  grantFailed: string;
  /// 相手の一覧の見出し・読めなかったときの題・空のとき。
  listTitle: string;
  listFailed: string;
  empty: string;
  /// 空のときに添える、次にすること。
  emptyHint: string;
  /// 一覧の行の外すボタンの読み上げと、外せなかったときの知らせの題。
  revokeLabel: (name: string) => string;
  revokeFailed: string;
  /// 候補の行に添える「（権限）で共有中」。
  sharedAs: (role: string) => string;
};

/// 共有の画面の呼び名（既定）。
const SHARE_WORDING: SharePeopleWording = {
  grant: "共有",
  granted: "共有済み",
  grantRoleLabel: "追加する相手の権限",
  grantedToast: (name) => `「${name}」と共有しました`,
  grantFailed: "共有に失敗しました",
  listTitle: "共有中の相手",
  listFailed: "共有している相手を読み込めませんでした",
  empty: "まだ誰にも共有していません。",
  emptyHint: "上の検索欄から、メンバーや部署を探して共有できます。",
  revokeLabel: (name) => `${name} の共有を解除`,
  revokeFailed: "解除に失敗しました",
  sharedAs: (role) => `${role}で共有中`,
};

export function SharePeoplePanel<R extends PeopleRole = BasicPeopleRole>({
  open,
  resourceId,
  load,
  grant,
  revoke,
  roles = DEFAULT_ROLES as PeopleRoleOption<R>[],
  kinds = ["user", "role"],
  ownerOnly = DEFAULT_OWNER_ONLY,
  wording = SHARE_WORDING,
  onChanged,
  onCountChange,
  addExtra,
  onAddRoleChange,
  roleCaption,
  entryExtra,
}: {
  /// 開いた時に状態を戻して共有中の相手を読み直す。
  open: boolean;
  resourceId: string;
  load: () => Promise<PeopleEntry<R>[]>;
  grant: (target: PeopleTarget, role: R, context: GrantContext<R>) => Promise<void>;
  revoke: (target: PeopleTarget, role: R) => Promise<void>;
  /// 選べる権限（先頭が既定）。省略時は閲覧・編集。
  roles?: PeopleRoleOption<R>[];
  /// 探せる相手の種別。部署だけにすると、メンバーは探さない（アプリのテーブルは部署だけ・GAP-68）。
  kinds?: PrincipalKind[];
  /// 共有を管理できない人に出す文。
  ownerOnly?: { title: string; body: string };
  /// 足す・外す操作の呼び名（省略時は共有の言い方）。
  wording?: SharePeopleWording;
  /// 相手を足した・外した・権限を変えた後（失敗したときも・使う人の権限の確かめを読み直す・GAP-37）。1 回の操作で 1 回だけ、操作を
  /// 始めたときの共有先の id で呼ぶ。
  onChanged?: (resourceId: string) => void;
  /// 共有中の相手の件数（読み込み中は null）。タブの件数表示に使う。
  onCountChange?: (count: number | null) => void;
  /// これから共有する相手への説明や設定（検索欄のすぐ下。付ける権限に応じて変える）。
  addExtra?: (role: R) => React.ReactNode;
  /// これから付ける権限を選び直したとき。
  onAddRoleChange?: (role: R) => void;
  /// 権限の選択の前に出す短い見出し（1 人に 2 種類の権限があるとき、どちらの権限かを示す）。
  roleCaption?: string;
  /// 共有中の相手の行の下に足す操作。
  entryExtra?: EntryExtra<R>;
}) {
  const defaultRole = (roles[0]?.value ?? "viewer") as R;
  const roleLabel = (r: R) => roles.find((o) => o.value === r)?.label ?? r;
  const kindsKey = kinds.join(",");
  const searchUsers = kinds.includes("user");
  const searchRoleKinds = kinds.includes("role");
  const [query, setQuery] = React.useState("");
  // 候補は「どの検索語の結果か」と一緒に持つ。いまの検索語の結果でなければ出さない（検索語を変えた直後に、
  // 前の語の候補を押して入力と違う相手に共有してしまわないように）。
  const [resultsFor, setResultsFor] = React.useState<{ q: string; items: Candidate[] }>({ q: "", items: [] });
  const [searching, setSearching] = React.useState(false);
  // これから付ける権限（検索欄の横で 1 回だけ選ぶ）。
  const [addRole, setAddRole] = React.useState<R>(defaultRole);
  const [shares, setShares] = React.useState<PeopleEntry<R>[]>([]);
  const [loadingShares, setLoadingShares] = React.useState(false);
  // 共有を管理する権限が無い（一覧が 403）。
  const [forbidden, setForbidden] = React.useState(false);
  // 一覧を 403 以外で読み込めなかった（空の一覧に見せない）。
  const [loadFailed, setLoadFailed] = React.useState(false);
  // 「もう一度読み込む」で一覧だけを読み直す印。
  const [loadKey, setLoadKey] = React.useState(0);
  const [pendingKey, setPendingKey] = React.useState<string | null>(null);
  const loadRef = React.useRef(load);
  loadRef.current = load;
  // いま開いている共有先。処理の途中で共有先が切り替わったら、前の共有先の結果で一覧を上書きしない。
  const resourceRef = React.useRef(resourceId);
  resourceRef.current = resourceId;
  const countRef = React.useRef(onCountChange);
  countRef.current = onCountChange;
  const changedRef = React.useRef(onChanged);
  changedRef.current = onChanged;

  // 開いたら状態リセット。
  React.useEffect(() => {
    if (!open) return;
    setQuery("");
    setResultsFor({ q: "", items: [] });
    setAddRole(defaultRole);
  }, [open, resourceId, defaultRole]);

  // 開いたら（と「もう一度読み込む」で）現在の共有相手を読む。
  React.useEffect(() => {
    if (!open) return;
    let active = true;
    setForbidden(false);
    setLoadFailed(false);
    setLoadingShares(true);
    loadRef
      .current()
      .then((s) => active && setShares(s))
      .catch((e: unknown) => {
        if (!active) return;
        setShares([]);
        const isForbidden = (e as { status?: number } | null)?.status === 403;
        setForbidden(isForbidden);
        setLoadFailed(!isForbidden);
      })
      .finally(() => active && setLoadingShares(false));
    return () => {
      active = false;
    };
  }, [open, resourceId, loadKey]);

  React.useEffect(() => {
    countRef.current?.(loadingShares || loadFailed || forbidden ? null : shares.length);
  }, [loadingShares, loadFailed, forbidden, shares.length]);

  // インクリメンタル検索（デバウンス。メンバーと部署・ロールを並行に先頭ページだけ引く）。
  // 検索語が空のときは候補を出さない。active フラグで世代を守り、古いクエリの遅延レスポンスが
  // 新しい結果を上書きしないようにする。片方の検索が失敗しても、もう片方の結果は出す。
  React.useEffect(() => {
    if (!open || forbidden) return;
    const q = query.trim();
    if (!q) {
      setResultsFor({ q: "", items: [] });
      setSearching(false);
      return;
    }
    let active = true;
    // 検索語が変わった時点で「検索中」にする（前の語の候補は下で隠れる）。
    setSearching(true);
    const handle = setTimeout(() => {
      Promise.allSettled([
        searchUsers ? searchDirectory({ q, limit: USER_LIMIT }) : Promise.resolve({ items: [] }),
        searchRoleKinds ? searchRoles({ q, limit: ROLE_LIMIT }) : Promise.resolve({ items: [] }),
      ])
        .then(([users, roles]) => {
          if (!active) return;
          const items: Candidate[] = [];
          if (users.status === "fulfilled") {
            for (const u of users.value.items) {
              items.push({ kind: "user", id: u.id, primary: u.display_name, secondary: u.email });
            }
          }
          if (roles.status === "fulfilled") {
            for (const r of roles.value.items) {
              items.push({ kind: "role", id: r.id, primary: r.display_name, secondary: "部署・ロール" });
            }
          }
          setResultsFor({ q, items });
        })
        .finally(() => active && setSearching(false));
    }, 200);
    return () => {
      active = false;
      clearTimeout(handle);
    };
  }, [open, query, forbidden, searchUsers, searchRoleKinds]);

  // 相手ごとの現在の共有（同じ相手に閲覧と編集の両方があれば編集を代表にする）。
  const sharedByTarget = React.useMemo(() => {
    const m = new Map<string, PeopleEntry<R>>();
    for (const s of shares) {
      const k = targetKey(s.target);
      const prev = m.get(k);
      if (!prev || (prev.role === "viewer" && s.role === "editor")) m.set(k, s);
    }
    return m;
  }, [shares]);
  const sharedKeys = React.useMemo(() => new Set(shares.map(entryKey)), [shares]);

  // 読み直せたら、読み込めなかった表示も消す（付与の後に、いま付与した相手も含めた一覧を見せる）。
  const refresh = async () => {
    const forResource = resourceRef.current;
    const next = await loadRef.current();
    if (resourceRef.current !== forResource) return;
    setShares(next);
    setLoadFailed(false);
  };

  /// 付与・変更が通ったあとの一覧の取り直し。取り直しに失敗しても操作は通っているので、操作の失敗とは
  /// 分けて知らせる（手元の一覧は操作の結果で先に更新済み）。
  const refreshAfterChange = async () => {
    try {
      await refresh();
    } catch {
      toast({ title: "一覧を最新にできませんでした", description: "閉じて開き直すと最新の共有が表示されます" });
    }
  };

  // 付与・変更・解除は同時に 1 つだけ（state の更新を待たずに弾けるよう ref で持つ）。処理中に権限を
  // 切り替えて同じ相手をもう一度押し、閲覧と編集を重ねて付けてしまうのを防ぐ。
  const opRef = React.useRef(false);
  const runExclusive = async (key: string, fn: () => Promise<void>) => {
    if (opRef.current) return;
    opRef.current = true;
    setPendingKey(key);
    try {
      await fn();
    } finally {
      opRef.current = false;
      setPendingKey(null);
    }
  };

  const share = async (candidate: Candidate) => {
    const role = addRole;
    const target = { type: candidate.kind, id: candidate.id };
    await runExclusive(entryKey({ target, role }), async () => {
      const forResource = resourceRef.current;
      try {
        await grant(target, role, {});
      } catch (e) {
        toast({
          variant: "destructive",
          title: wording.grantFailed,
          description: e instanceof Error ? e.message : String(e),
        });
        // 応答だけが失われ、サーバーでは通っていることがある。
        changedRef.current?.(forResource);
        return;
      }
      changedRef.current?.(forResource);
      if (resourceRef.current !== forResource) return;
      // 付与が通った時点で手元の一覧に足す。続く一覧の取り直しが失敗しても「共有中」として扱い、
      // 次の権限の切り替えが付与の重ねがけ（share）ではなく変更（changeRole）になるようにする。
      const entry: PeopleEntry<R> = {
        target,
        role,
        display_name: candidate.primary,
        email: candidate.kind === "user" ? candidate.secondary : null,
      };
      setShares((prev) => (prev.some((s) => entryKey(s) === entryKey(entry)) ? prev : [...prev, entry]));
      // 検索を閉じて共有中の相手の一覧へ戻す（いま足した相手がそこに見える）。
      setQuery("");
      toast({
        title: wording.grantedToast(candidate.primary),
        description: `権限: ${roleLabel(role)}`,
      });
      await refreshAfterChange();
    });
  };

  const remove = async (entry: PeopleEntry<R>) => {
    const k = entryKey(entry);
    await runExclusive(k, async () => {
      const forResource = resourceRef.current;
      try {
        await revoke(entry.target, entry.role);
        changedRef.current?.(forResource);
        if (resourceRef.current !== forResource) return;
        // 解除した (type, id, role) の行だけを消す。同相手の別ロール共有はサーバ側に残るため、
        // id だけで filter すると画面から消えて「完全に外せた」と誤認する（実際は残存）。
        setShares((prev) => prev.filter((s) => entryKey(s) !== k));
      } catch (e) {
        toast({
          variant: "destructive",
          title: wording.revokeFailed,
          description: e instanceof Error ? e.message : String(e),
        });
        changedRef.current?.(forResource);
      }
    });
  };

  /// 共有中の相手の権限を変える。途中で失敗したときは権限が小さい側に倒れる順序にする
  /// （編集への引き上げは付けてから外す、それ以外〔引き下げ・追加だけとの入れ替え〕は外してから付ける）。
  const changeRole = async (
    entry: PeopleEntry<R>,
    role: R,
    opts?: { clearQuery?: boolean },
  ) => {
    if (role === entry.role) return;
    const context = opts?.clearQuery ? {} : { previous: entry };
    await runExclusive(entryKey(entry), async () => {
      const forResource = resourceRef.current;
      try {
        const hasNew = sharedKeys.has(entryKey({ target: entry.target, role }));
        if (role === "editor") {
          // 引き上げ（閲覧→編集）: 先に編集を付けてから閲覧を外す（途中で失敗してもアクセスが消えない）。
          if (!hasNew) await grant(entry.target, role, context);
          await revoke(entry.target, entry.role);
        } else {
          // 引き下げ（編集→閲覧）: 先に編集を外してから閲覧を付ける。途中で失敗しても編集権限が残らない
          // （権限は小さい側に倒れる。閲覧の付与だけ失敗したら、一覧に出ないので付け直せる）。
          await revoke(entry.target, entry.role);
          if (!hasNew) await grant(entry.target, role, context);
        }
      } catch (e) {
        toast({
          variant: "destructive",
          title: "権限を変更できませんでした",
          description: e instanceof Error ? e.message : String(e),
        });
        changedRef.current?.(forResource);
        // 途中まで通った分を一覧に映す（知らせは、この読み直しを待たせない）。
        await refresh().catch(() => undefined);
        return;
      }
      changedRef.current?.(forResource);
      if (resourceRef.current !== forResource) return;
      // 変更が通った時点で手元の一覧を置き換え、取り直しの失敗とは分ける。
      const next: PeopleEntry<R> = { ...entry, role };
      setShares((prev) =>
        prev
          .filter((s) => entryKey(s) !== entryKey(next))
          .map((s) => (entryKey(s) === entryKey(entry) ? next : s)),
      );
      if (opts?.clearQuery) setQuery("");
      await refreshAfterChange();
    });
  };

  /// 行に足した操作（`entryExtra`）を、ほかの操作と重ならないように走らせる。
  const runEntryChange = (entry: PeopleEntry<R>, change: () => Promise<void>) =>
    runExclusive(entryKey(entry), async () => {
      const forResource = resourceRef.current;
      try {
        await change();
      } catch (e) {
        toast({
          variant: "destructive",
          title: "権限を変更できませんでした",
          description: e instanceof Error ? e.message : String(e),
        });
      }
      changedRef.current?.(forResource);
      if (resourceRef.current !== forResource) return;
      await refreshAfterChange();
    });

  const hasQuery = query.trim().length > 0;
  // いまの検索語の結果だけを出す（語を変えた直後の前の語の結果は出さない）。
  const results = resultsFor.q === query.trim() ? resultsFor.items : [];
  const userResults = results.filter((c) => c.kind === "user");
  const roleResults = results.filter((c) => c.kind === "role");
  // 処理中は全体の操作を止める。共有中の一覧を読み込み中は、既存の共有が分からないので候補から付けない。
  const anyPending = pendingKey !== null;
  const candidateLocked = anyPending || loadingShares;

  const renderCandidate = (c: Candidate) => {
    const existing = sharedByTarget.get(targetKey({ type: c.kind, id: c.id }));
    // 処理中の印は相手ごとに出す（権限を切り替えても同じ相手のボタンが押せるように戻らない）。
    const busy = pendingKey !== null && pendingKey.startsWith(`${targetKey({ type: c.kind, id: c.id })}:`);
    return (
      <li key={`${c.kind}:${c.id}`} className={ROW}>
        <PrincipalAvatar kind={c.kind} name={c.primary} />
        <div className="min-w-0 flex-1">
          <p className="truncate text-[13.5px] font-medium">{c.primary}</p>
          {/* 同名の相手を見分けられるよう、共有中でもメール等は消さずに状態を横に添える。 */}
          <p className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
            {c.kind === "role" ? (
              <ReachTag kind="role" />
            ) : (
              <span className="min-w-0 truncate">{c.secondary}</span>
            )}
            {existing ? (
              <span className="shrink-0">
                {existing.role === "viewer" || existing.role === "editor" ? (
                  <RoleTag role={existing.role}>{wording.sharedAs(roleLabel(existing.role))}</RoleTag>
                ) : (
                  <span className="rounded-full bg-muted px-2 py-px text-[11px] font-medium leading-4 text-foreground/85">
                    {wording.sharedAs(roleLabel(existing.role))}
                  </span>
                )}
              </span>
            ) : null}
          </p>
        </div>
        {existing && existing.role === addRole ? (
          <span className="shrink-0 px-2 text-xs text-muted-foreground">{wording.granted}</span>
        ) : existing ? (
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={candidateLocked}
            onClick={() => void changeRole(existing, addRole, { clearQuery: true })}
            className="shrink-0 pointer-coarse:h-9"
          >
            {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            {roleLabel(addRole)}に変更
          </Button>
        ) : (
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={candidateLocked}
            onClick={() => void share(c)}
            className="shrink-0 pointer-coarse:h-9"
          >
            {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            {wording.grant}
          </Button>
        )}
      </li>
    );
  };

  if (forbidden) {
    return (
      <div
        role="status"
        data-testid="share-owner-only"
        className="flex min-w-0 items-start gap-2.5 rounded-lg border border-border bg-muted/40 px-3 py-3 text-sm"
      >
        <Lock className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden />
        <div className="min-w-0">
          <p className="font-medium">{ownerOnly.title}</p>
          <p className="mt-0.5 text-muted-foreground">{ownerOnly.body}</p>
        </div>
      </div>
    );
  }

  return (
    // 高さはダイアログ側で固定し、ここは残りの高さを埋めて中だけスクロールする（検索・読み込み・
    // 件数の増減でダイアログの大きさが変わらない）。min-w-0: メール等の折り返さない文字で広がらないように。
    <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-3">
      {/* 追加: 検索欄＋これから付ける権限 */}
      <div className="flex shrink-0 items-center gap-2">
        <div className="relative min-w-0 flex-1">
          <Search
            className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            aria-hidden
          />
          <Input
            type="search"
            enterKeyHint="search"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              // 検索は打鍵に追従するので、確定はキーボードを閉じるだけ（フォーム送信させない）。
              // IME の変換確定の Enter（isComposing）は日本語の入力操作なので、何もしない。
              if (e.nativeEvent.isComposing) return;
              if (e.key === "Enter") {
                e.preventDefault();
                (e.target as HTMLInputElement).blur();
              }
            }}
            placeholder={SEARCH_PLACEHOLDER[kindsKey] ?? SEARCH_PLACEHOLDER["user,role"]}
            aria-label="共有する相手を検索"
            data-share-search=""
            className="pl-9 pr-9 max-md:h-11"
          />
          {searching ? (
            <Loader2
              className="absolute right-3 top-1/2 size-4 -translate-y-1/2 animate-spin text-muted-foreground"
              aria-label="検索中"
            />
          ) : null}
        </div>
        {/* スマホ幅では検索欄の案内文が切れるので出さない（読み上げの名前は選択の側にある）。 */}
        {roleCaption ? <RoleCaption className="max-sm:hidden">{roleCaption}</RoleCaption> : null}
        <RoleSelect
          value={addRole}
          roles={roles}
          onChange={(r) => {
            setAddRole(r);
            onAddRoleChange?.(r);
          }}
          disabled={anyPending}
          label={wording.grantRoleLabel}
          size="lg"
        />
      </div>

      {/* 検索欄の下は 1 つの領域を入れ替える（検索語があれば候補、無ければ共有中の相手）。
          候補を相手一覧の上に差し込まないので、打鍵のたびに一覧が上下しない。 */}
      <div
        data-testid="share-people-scroll"
        className="-mx-1 min-h-0 flex-1 overflow-y-auto overscroll-contain px-1 pb-1"
      >
        {addExtra ? <div className="mb-3">{addExtra(addRole)}</div> : null}
        {hasQuery ? (
          <div className="flex flex-col gap-3" aria-busy={searching || undefined}>
            {searching && results.length === 0 ? null : results.length === 0 ? (
              <Note>{NOT_FOUND[kindsKey] ?? NOT_FOUND["user,role"]}</Note>
            ) : (
              <>
                {userResults.length > 0 ? (
                  <Section title="メンバー">
                    <ul className={PANEL} aria-label="メンバーの候補">
                      {userResults.map(renderCandidate)}
                    </ul>
                  </Section>
                ) : null}
                {roleResults.length > 0 ? (
                  <Section title="部署・ロール">
                    <ul className={PANEL} aria-label="部署・ロールの候補">
                      {roleResults.map(renderCandidate)}
                    </ul>
                  </Section>
                ) : null}
              </>
            )}
          </div>
        ) : (
          <Section title={wording.listTitle} count={loadingShares || loadFailed ? null : shares.length}>
            {loadingShares ? (
              <div className="flex items-center gap-2 px-1 py-2 text-[13px] text-muted-foreground">
                <Loader2 className="size-4 animate-spin" aria-hidden />
                読み込み中…
              </div>
            ) : loadFailed ? (
              <div
                role="alert"
                data-testid="share-load-failed"
                className="flex min-w-0 flex-col items-start gap-2 rounded-xl border border-destructive/30 bg-destructive/5 px-3.5 py-3 text-[13px]"
              >
                <p className="flex items-start gap-2 font-medium text-destructive">
                  <AlertCircle className="mt-0.5 size-4 shrink-0" aria-hidden />
                  {wording.listFailed}
                </p>
                <p className="text-muted-foreground">少し待ってから、もう一度読み込んでください。</p>
                <Button type="button" size="sm" variant="outline" onClick={() => setLoadKey((k) => k + 1)}>
                  <RotateCcw className="size-4" aria-hidden />
                  もう一度読み込む
                </Button>
              </div>
            ) : shares.length === 0 ? (
              <Note>
                {wording.empty}
                <span className="mt-0.5 block text-xs">{wording.emptyHint}</span>
              </Note>
            ) : (
              <ul className={PANEL}>
                {shares.map((s) => {
                  const k = entryKey(s);
                  const name = s.display_name ?? undefined;
                  const fallback = s.target.type === "role" ? s.target.id : "名前を取得できないメンバー";
                  // 名前を引けないメンバーが複数いても行（と操作ボタンの読み上げ）を区別できるよう、短縮 ID を添える。
                  const shortId = !name && s.target.type !== "role" ? s.target.id.slice(0, 8) : null;
                  const a11yName = shortId ? `${fallback}（ID ${shortId}）` : (name ?? fallback);
                  const secondary = s.email ?? (shortId ? `メンバー · ID ${shortId}…` : "メンバー");
                  return (
                    <li
                      key={k}
                      data-testid="share-entry"
                      className={cn(ROW, "pr-1.5", entryExtra && "flex-wrap gap-y-1.5")}
                    >
                      <PrincipalAvatar kind={s.target.type} name={name} />
                      <div className="min-w-0 flex-1">
                        <p className="truncate text-[13.5px] font-medium">{name ?? fallback}</p>
                        {s.target.type === "role" ? (
                          <p className="mt-0.5 flex">
                            <ReachTag kind="role" />
                          </p>
                        ) : (
                          <p
                            className="truncate text-xs text-muted-foreground"
                            title={shortId ? s.target.id : undefined}
                          >
                            {secondary}
                          </p>
                        )}
                      </div>
                      {roleCaption ? <RoleCaption>{roleCaption}</RoleCaption> : null}
                      <RoleSelect
                        value={s.role}
                        roles={roles}
                        onChange={(r) => void changeRole(s, r)}
                        disabled={anyPending}
                        label={`${a11yName} の権限`}
                      />
                      <button
                        type="button"
                        aria-label={wording.revokeLabel(a11yName)}
                        title="共有を解除"
                        disabled={anyPending}
                        onClick={() => void remove(s)}
                        className="flex size-9 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-destructive/10 hover:text-destructive focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50 pointer-coarse:size-11"
                      >
                        {pendingKey === k ? (
                          <Loader2 className="size-4 animate-spin" aria-hidden />
                        ) : (
                          <X className="size-4" aria-hidden />
                        )}
                      </button>
                      {entryExtra
                        ? entryExtra(s, {
                            name: a11yName,
                            disabled: anyPending,
                            run: (change) => void runEntryChange(s, change),
                          })
                        : null}
                    </li>
                  );
                })}
              </ul>
            )}
          </Section>
        )}
      </div>
    </div>
  );
}

/// 一覧の面と行（設定画面と同じシキの作法: 角の大きい面・行の間は控えめな荒い破線）。
const PANEL = "rule-soft overflow-hidden rounded-xl border bg-card";
const ROW = "shiki-dash-top flex items-center gap-3 px-3.5 py-2.5 first:bg-none";

/// 権限の選択の見出し。読み上げには選択の側の名前を使う。
function RoleCaption({ className, children }: { className?: string; children: React.ReactNode }) {
  return (
    <span aria-hidden className={cn("shrink-0 text-xs text-muted-foreground", className)}>
      {children}
    </span>
  );
}

/// 見出し（面の外に置く）＋中身。
function Section({
  title,
  count,
  children,
}: {
  title: string;
  count?: number | null;
  children: React.ReactNode;
}) {
  return (
    <section className="flex flex-col gap-2">
      <h3 className="flex items-baseline gap-2 px-1 text-[13px] font-semibold tracking-[-0.01em]">
        {title}
        {count ? <span className="text-xs font-normal tabular-nums text-muted-foreground">{count} 件</span> : null}
      </h3>
      {children}
    </section>
  );
}

/// 空・該当なしの一言（破線の枠。設定画面の「準備中」の一言と同じ形）。
function Note({ children }: { children: React.ReactNode }) {
  return (
    <div className="rounded-xl border border-dashed px-4 py-3 text-[13px] text-muted-foreground">
      <p className="min-w-0">{children}</p>
    </div>
  );
}

/// 相手のアバター。メンバーは表示名の頭文字（管理コンソールのメンバー一覧と同じ）、部署・ロールは人の集まりのアイコン。
function PrincipalAvatar({ kind, name }: { kind: PrincipalKind; name?: string }) {
  const initial = name?.trim().charAt(0);
  if (kind === "role") {
    // 部署・ロールは複数人に届くので、夏（新緑）の淡い面で人（無彩色）と見分ける。頭文字は人と同じ。
    return (
      <span
        aria-hidden
        style={seasonAccentStyle(GROUP_SEASON)}
        className="flex size-9 shrink-0 items-center justify-center rounded-full bg-[var(--season)]/[0.2] text-[13px] font-semibold text-foreground/80"
      >
        {initial ?? ""}
      </span>
    );
  }
  return (
    <span
      aria-hidden
      className="flex size-9 shrink-0 items-center justify-center rounded-full bg-muted text-[13px] font-semibold text-foreground/80"
    >
      {initial ? initial.toUpperCase() : ""}
    </span>
  );
}

/// 権限の小さな選択。行の中に収まる幅で、タッチでは高さ 36px（行全体で 44px 超）。欄には名前だけを出し、
/// 補足（`hint`）は開いた一覧の中にだけ出す。`size="lg"` は検索欄の横に置く版（検索欄と同じ高さ）。
function RoleSelect<R extends PeopleRole>({
  value,
  roles,
  onChange,
  disabled,
  label,
  size = "sm",
}: {
  value: R;
  roles: PeopleRoleOption<R>[];
  onChange: (role: R) => void;
  disabled?: boolean;
  label: string;
  size?: "sm" | "lg";
}) {
  // 4 文字の名前（追加だけ）があるときだけ欄を広げる（閲覧・編集だけの共有は今の幅のまま）。
  const wide = roles.some((o) => o.label.length > 2);
  const season = roleSeason(value);
  return (
    <Select value={value} onValueChange={(v) => onChange(v as R)} disabled={disabled}>
      <SelectTrigger
        aria-label={label}
        // 権限の色（閲覧＝冬・編集＝秋）を枠と面にごく薄く敷き、一覧でも権限が一目で分かるようにする。
        style={season === undefined ? undefined : seasonAccentStyle(season)}
        className={cn(
          "shrink-0 gap-1",
          season === undefined ? "" : "border-[var(--season)]/40 bg-[var(--season)]/[0.08]",
          size === "lg"
            ? cn("h-9 px-3 text-sm max-md:h-11 pointer-coarse:h-11", wide ? "w-[7rem]" : "w-[6rem]")
            : cn(
                "h-8 px-2 text-xs pointer-coarse:h-9 pointer-coarse:text-[13px]",
                wide ? "w-[6.25rem]" : "w-[5.25rem]",
              ),
        )}
      >
        <SelectValue>{roles.find((o) => o.value === value)?.label ?? value}</SelectValue>
      </SelectTrigger>
      <SelectContent align="end" className={cn(wide ? "w-80 max-w-[calc(100vw-2rem)]" : "min-w-[7rem]")}>
        {roles.map((o) => (
          <SelectItem key={o.value} value={o.value} data-testid={`share-role-${o.value}`}>
            {o.hint ? (
              <span className="flex flex-col gap-0.5 py-0.5">
                <span>{o.label}</span>
                <span className="text-xs text-muted-foreground">{o.hint}</span>
              </span>
            ) : (
              o.label
            )}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
