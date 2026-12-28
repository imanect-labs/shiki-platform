"use client";

import * as React from "react";

import { CopyLinkButton } from "@/components/share/copy-link-button";
import { SHARE_DIALOG_CONTENT, ShareDialogFooter } from "@/components/share/share-dialog-layout";
import {
  SharePeoplePanel,
  type PeopleEntry,
  type PeopleRoleOption,
} from "@/components/share/share-people-panel";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import {
  listThreadShares,
  shareThread,
  unshareThread,
  type ThreadRole,
  type ThreadShareEntry,
  type ThreadWorkspaceInfo,
  type WorkspaceAccess,
} from "@/lib/chat-api";
import { cn } from "@/lib/utils";

const ROLES: PeopleRoleOption<ThreadRole>[] = [
  { value: "viewer", label: "閲覧" },
  { value: "commenter", label: "コメント" },
  { value: "editor", label: "編集" },
];

const ACCESS_LABEL: Record<WorkspaceAccess, string> = {
  none: "なし",
  viewer: "閲覧",
  editor: "編集",
};

/// 会話の権限ごとに選べる、作業フォルダーの権限（サーバの決まりと同じ）。
const accessOptions = (role: ThreadRole): WorkspaceAccess[] =>
  role === "editor" ? ["viewer", "editor"] : ["none", "viewer"];

/// 会話の共有ダイアログ。同じテナントのメンバー・部署へ、会話の権限（閲覧・コメント・編集）を付ける。
///
/// 会話で AI エージェントが使う作業フォルダーの権限も、相手ごとにここで決める。編集で共有する相手は既定で閲覧だけ、
/// 閲覧・コメントの相手は既定でなし。何が見えるようになるかを、共有する前に検索欄の下で説明する。
/// 相手が会話を開くと、引用はその人自身の権限で見直される（他人の引用は見せない）。
export function ThreadShareDialog({
  open,
  onOpenChange,
  threadId,
  shareUrl,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  threadId: string | null;
  /// コピーするリンク（省略時は現在のページ URL＝会話ページから開くため妥当）。
  shareUrl?: string;
}) {
  const [workspace, setWorkspace] = React.useState<ThreadWorkspaceInfo | null>(null);
  // これから共有する相手に、既定より広い作業フォルダーの権限を許すか。どの権限のときに許したかも持ち、
  // 会話の権限を切り替えたらオフに戻す（閲覧の許可が編集の許可に化けないように）。
  const [widenFor, setWidenFor] = React.useState<ThreadRole | null>(null);
  // いま開いている会話。サイドバーでは 1 つのダイアログを使い回すので、前の会話の遅れた応答で説明を上書きしない。
  const threadRef = React.useRef(threadId);
  threadRef.current = threadId;

  React.useEffect(() => {
    if (!open) return;
    setWorkspace(null);
    setWidenFor(null);
  }, [open, threadId]);

  if (!threadId) return null;

  const load = async () => {
    const res = await listThreadShares(threadId);
    if (threadRef.current === threadId) setWorkspace(res.workspace);
    return res.shares;
  };

  /// 付けた後の作業フォルダーの権限。行の中で会話の権限を変えたときは、引き継げる分だけ引き継ぐ。
  const accessFor = (role: ThreadRole, previous?: PeopleEntry<ThreadRole>): WorkspaceAccess => {
    const base: WorkspaceAccess = role === "editor" ? "viewer" : "none";
    if (previous) {
      const before = (previous as ThreadShareEntry).workspace_access;
      return previous.role !== "editor" && before === "viewer" ? "viewer" : base;
    }
    if (widenFor !== role) return base;
    return role === "editor" ? "editor" : "viewer";
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className={SHARE_DIALOG_CONTENT}>
        <DialogHeader className="mb-4">
          <DialogTitle>会話を共有</DialogTitle>
          <DialogDescription>
            相手ごとに、会話と作業フォルダーの権限を決められます。引用は、相手が見られるものだけが出ます。
          </DialogDescription>
        </DialogHeader>

        <SharePeoplePanel<ThreadRole>
          open={open}
          resourceId={threadId}
          roles={ROLES}
          load={load}
          grant={async (target, role, { previous }) => {
            await shareThread(threadId, target, role, accessFor(role, previous));
            // 次の相手に、同じ許可をうっかり付けない。
            setWidenFor(null);
          }}
          revoke={(target, role) => unshareThread(threadId, target, role)}
          roleCaption="会話"
          onAddRoleChange={() => setWidenFor(null)}
          addExtra={(role) => (
            <WorkspaceNotice
              role={role}
              workspace={workspace}
              widened={widenFor === role}
              onWidenedChange={(on) => setWidenFor(on ? role : null)}
            />
          )}
          entryExtra={(entry, { name, disabled, run }) => (
            <EntryWorkspaceAccess
              entry={entry as ThreadShareEntry}
              name={name}
              disabled={disabled}
              onChange={(access) =>
                run(() => shareThread(threadId, entry.target, entry.role, access))
              }
            />
          )}
        />

        <ShareDialogFooter>
          <span className="min-w-0 text-xs text-muted-foreground">アクセス権のある人へリンクを渡す</span>
          <CopyLinkButton
            url={() => shareUrl ?? (typeof window !== "undefined" ? window.location.href : "")}
            className="shrink-0"
          />
        </ShareDialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/// 共有すると作業フォルダーの何が見えるようになるか。
function readableText(workspace: ThreadWorkspaceInfo | null): string {
  if (workspace?.shareable === false) {
    return "あなたはこの作業フォルダーの持ち主ではないため、会話だけが共有されます。相手に作業フォルダーの権限は付きません。";
  }
  if (workspace?.state === "absent") {
    return "作業フォルダーはまだありません。AI エージェントが作ると、相手もその中のファイルを見られるようになります。";
  }
  if (workspace?.state === "created") {
    return "相手は、この会話のために作られた作業フォルダーの中のファイルを見られるようになります。";
  }
  if (workspace?.name) {
    return `相手は、作業フォルダー「${workspace.name}」の中のすべてのファイルを見られるようになります。`;
  }
  return "相手は、この会話の作業フォルダーの中のファイルを見られるようになります。";
}

/// 共有する前の説明と、作業フォルダーの権限を広げるスイッチ。
function WorkspaceNotice({
  role,
  workspace,
  widened,
  onWidenedChange,
}: {
  role: ThreadRole;
  workspace: ThreadWorkspaceInfo | null;
  widened: boolean;
  onWidenedChange: (on: boolean) => void;
}) {
  const id = React.useId();
  const editing = role === "editor";
  // フォルダの持ち主でなければ権限を付けられない。選べないスイッチは出さない。
  const shareable = workspace?.shareable !== false;
  const effect = !editing || !shareable
    ? null
    : widened
      ? "相手は、作業フォルダーの中のすべてのファイルを編集・削除できるようになります。"
      : "オフのままだと、この共有だけでは、相手が AI エージェントに頼んでも作業フォルダーには書き込めません。";
  return (
    <section
      aria-label="作業フォルダー"
      data-testid="share-workspace-notice"
      className={cn(
        "flex flex-col gap-2 rounded-xl border px-3.5 py-3 text-[13px] transition-colors",
        widened ? "border-amber-500/30 bg-amber-500/5" : "border-border bg-muted/40",
      )}
    >
      <h3 className="font-semibold">作業フォルダー</h3>
      <p className="[overflow-wrap:anywhere]">
        {editing || widened || !shareable
          ? readableText(workspace)
          : "この共有では、作業フォルダーの権限は付きません。"}
      </p>
      {shareable ? (
        <div className="flex items-center justify-between gap-3">
          <label htmlFor={`${id}-switch`} className="min-w-0 cursor-pointer font-medium">
            {editing ? "作業フォルダーの編集も許可する" : "作業フォルダーの閲覧も許可する"}
          </label>
          <Switch
            id={`${id}-switch`}
            checked={widened}
            onCheckedChange={onWidenedChange}
            aria-describedby={effect ? `${id}-effect` : undefined}
            // 薄い面の上では既定のオフの色が背景に溶けるので、濃くする。
            className="data-[state=unchecked]:bg-muted-foreground/40"
          />
        </div>
      ) : null}
      {effect ? (
        <p
          id={`${id}-effect`}
          className={cn("text-xs", widened ? "text-amber-700 dark:text-amber-400" : "text-muted-foreground")}
        >
          {effect}
        </p>
      ) : null}
    </section>
  );
}

/// 共有中の相手の、作業フォルダーの権限（行の下の段）。
function EntryWorkspaceAccess({
  entry,
  name,
  disabled,
  onChange,
}: {
  entry: ThreadShareEntry;
  name: string;
  disabled: boolean;
  onChange: (access: WorkspaceAccess) => void;
}) {
  const access = entry.workspace_access;
  // 付けた直後の、一覧を読み直すまでの間は分からない。
  if (!access) return null;
  const choices = accessOptions(entry.role);
  const options = choices.includes(access) ? choices : [access, ...choices];
  const wider = entry.workspace_wider_access;
  return (
    <div className="flex w-full flex-col gap-1 pl-12 pr-12 pointer-coarse:pr-14">
      <div className="flex items-center justify-end gap-3">
        <span className="text-xs text-muted-foreground">作業フォルダー</span>
        <Select value={access} onValueChange={(v) => onChange(v as WorkspaceAccess)} disabled={disabled}>
          <SelectTrigger
            aria-label={`${name} の作業フォルダーの権限`}
            data-testid="share-workspace-access"
            className="h-8 w-[6.25rem] shrink-0 gap-1 px-2 text-xs pointer-coarse:h-9 pointer-coarse:text-[13px]"
          >
            <SelectValue>{ACCESS_LABEL[access]}</SelectValue>
          </SelectTrigger>
          <SelectContent align="end" className="min-w-[7rem]">
            {options.map((o) => (
              <SelectItem key={o} value={o} data-testid={`share-workspace-${o}`}>
                {ACCESS_LABEL[o]}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {entry.workspace_pending ? (
        <p className="text-xs text-muted-foreground" data-testid="share-workspace-pending">
          まだ反映されていません。あなたが作業フォルダーの持ち主なら、次に AI エージェントが使うときに付きます。
        </p>
      ) : null}
      {wider ? (
        <p className="text-xs text-muted-foreground" data-testid="share-workspace-wider">
          ドライブや部署の共有で、作業フォルダーの「{ACCESS_LABEL[wider]}」の権限があります。ここからは下げられません。
        </p>
      ) : null}
    </div>
  );
}
