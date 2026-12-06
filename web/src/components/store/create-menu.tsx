"use client";

/// 一覧の画面（ワークフロー・スキル・アプリ）の作成ボタン（#1482）。
///
/// 主ボタンはいままでどおり白紙から作る。右の ▾ で作り方を選べる:
/// - 空から作成: 主ボタンと同じ。
/// - AI と作る: 公式の「作るスキル」を付けたチャットを開く。最初のメッセージは AI 側の声掛け（スキルが持つ決まった文）。
/// - テンプレートから作成: ストアの該当の種類を開く。
///
/// 作るスキルは公式（first_party）としてこの組織に取り込まれているものだけを使う（取り込まれていなければ押せない）。

import * as React from "react";
import { useRouter } from "next/navigation";
import { ChevronDown, Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { toast } from "@/components/ui/use-toast";
import { createThread } from "@/lib/chat-api";
import { listSkillRegistry, type SkillRegistryEntry } from "@/lib/skill-registry-api";

export type CreateKind = "workflows" | "skills" | "apps";

const MAKER: Record<CreateKind, { skill: string; title: string; template: string }> = {
  workflows: { skill: "workflow-maker", title: "ワークフローを作る", template: "ストアのひな形をコピーする" },
  skills: { skill: "skill-maker", title: "スキルを作る", template: "ストアのスキルを追加する" },
  apps: { skill: "app-maker", title: "アプリを作る", template: "ストアのアプリを導入する" },
};

/// 組織に取り込まれた公式の作るスキル（取り下げたものは除く・同じ名前は新しい方）。
export function findMaker(entries: SkillRegistryEntry[], name: string): SkillRegistryEntry | null {
  return (
    entries
      .filter((e) => e.name === name && e.trustTier === "first_party" && !e.yanked)
      .sort((a, b) => b.createdAt.localeCompare(a.createdAt))[0] ?? null
  );
}

/// 作るスキルを付けて、AI の声掛けから始まるチャットを開く。開いた会話の URL を返す。
export async function startMakerChat(kind: CreateKind): Promise<string | null> {
  const maker = MAKER[kind];
  const entry = findMaker(await listSkillRegistry(), maker.skill);
  if (!entry) return null;
  const thread = await createThread(maker.title, false, {
    skills: [{ artifactId: entry.artifactId }],
    opening: true,
  });
  return `/c/${thread.id}`;
}

export function CreateMenu({
  kind,
  onBlank,
  disabled = false,
  children,
}: {
  kind: CreateKind;
  /// 空から作る（主ボタンと「空から作成」）。
  onBlank: () => void;
  disabled?: boolean;
  /// 主ボタンの中身（アイコンと文言）。
  children: React.ReactNode;
}) {
  const router = useRouter();
  // 作るスキルがあるか（▾ を開いたときに一度だけ調べる・null は調べている途中）。
  const [available, setAvailable] = React.useState<boolean | null>(null);
  const [starting, setStarting] = React.useState(false);

  const check = () => {
    if (available !== null) return;
    listSkillRegistry()
      .then((entries) => setAvailable(findMaker(entries, MAKER[kind].skill) !== null))
      .catch(() => setAvailable(false));
  };

  const startWithAi = async () => {
    setStarting(true);
    try {
      const href = await startMakerChat(kind);
      if (!href) {
        setAvailable(false);
        toast({ title: "公式の作るスキルがこの組織にありません", description: "管理者が公式スキルを取り込むと使えます。" });
        setStarting(false);
        return;
      }
      router.push(href);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "チャットを開始できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setStarting(false);
    }
  };

  return (
    <div className="inline-flex" data-testid={`create-menu-${kind}`}>
      <Button onClick={onBlank} disabled={disabled || starting} className="rounded-r-none">
        {children}
      </Button>
      <DropdownMenu onOpenChange={(open) => open && check()}>
        <DropdownMenuTrigger asChild>
          <Button
            size="icon"
            disabled={disabled || starting}
            aria-label="作り方を選ぶ"
            data-testid={`create-menu-${kind}-more`}
            className="w-9 rounded-l-none border-l border-primary-foreground/20"
          >
            {starting ? <Loader2 className="size-4 animate-spin" aria-hidden /> : <ChevronDown className="size-4" aria-hidden />}
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-64">
          <MenuItem title="空から作成" detail="白紙から自分で組み立てる" onSelect={onBlank} />
          <MenuItem
            title="AI と作る"
            detail={available === false ? "公式の作るスキルが取り込まれていません" : "チャットで相談しながら作る"}
            disabled={available === false}
            onSelect={() => void startWithAi()}
            testId={`create-menu-${kind}-ai`}
          />
          <MenuItem
            title="テンプレートから作成"
            detail={MAKER[kind].template}
            onSelect={() => router.push(`/store?kind=${kind}`)}
          />
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

function MenuItem({
  title,
  detail,
  onSelect,
  disabled,
  testId,
}: {
  title: string;
  detail: string;
  onSelect: () => void;
  disabled?: boolean;
  testId?: string;
}) {
  return (
    <DropdownMenuItem onSelect={onSelect} disabled={disabled} data-testid={testId} className="flex-col items-start gap-0 py-2">
      <span className="text-[13.5px]">{title}</span>
      <span className="text-[12px] text-muted-foreground">{detail}</span>
    </DropdownMenuItem>
  );
}
