"use client";

/// ストアのスキルの詳細（#1482）。何をするか・頼み方の例・読むもの・外へ送るものを見て、追加するか、そのスキルを
/// 付けたチャットを始める。

import * as React from "react";
import { useParams, useRouter } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/use-toast";
import {
  DetailLoading,
  DetailMissing,
  DetailSection,
  DetailShell,
  useLoad,
} from "@/components/store/store-shared";
import {
  SkillAction,
  loadSkills,
  skillState,
  withInstalled,
  useSkillActions,
  type SkillItem,
} from "@/components/store/store-skills";
import { createThread } from "@/lib/chat-api";

export default function StoreSkillPage() {
  const params = useParams<{ name: string }>();
  const name = decodeURIComponent(params.name);
  const router = useRouter();
  const { data, error } = useLoad(loadSkills, []);
  const [item, setItem] = React.useState<SkillItem | null>(null);
  React.useEffect(() => setItem(data?.find((s) => s.name === name) ?? null), [data, name]);
  const actions = useSkillActions((_, installed) => setItem((s) => (s ? withInstalled(s, installed) : s)));
  const [starting, setStarting] = React.useState(false);

  if ((error && !data) || (data && !data.some((s) => s.name === name))) {
    return <DetailMissing what="スキル" backHref="/store?kind=skills" />;
  }
  if (!data || !item) return <DetailLoading />;

  const title = item.guide?.title ?? item.name;
  const state = skillState(item);
  const usable = state === "available" || state === "installed" || state === "updatable";

  const startChat = async () => {
    if (!item.entry) return;
    setStarting(true);
    try {
      const thread = await createThread(title, false, { skill: { artifactId: item.entry.artifactId } });
      router.push(`/c/${thread.id}`);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "チャットを開始できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setStarting(false);
    }
  };

  const facts = [
    "スキル",
    item.guide ? "公式" : "社内",
    item.entry ? `v${item.entry.version}` : null,
    item.guide?.category ?? null,
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <DetailShell
      backHref="/store?kind=skills"
      title={title}
      facts={facts}
      description={item.guide ? <p>{item.guide.summary}</p> : null}
      actions={
        <>
          <SkillAction
            s={item}
            size="default"
            busy={actions.busy === item.name}
            onInstall={() => void actions.install(item)}
            onRemove={() => actions.remove(item)}
          />
          {usable ? (
            <Button variant={state === "available" ? "default" : "outline"} onClick={() => void startChat()} disabled={starting}>
              {starting ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              チャットで使う
            </Button>
          ) : null}
        </>
      }
    >
      {item.guide && item.guide.examples.length > 0 ? (
        <DetailSection title="頼み方の例">
          <ul className="divide-y border-y">
            {item.guide.examples.map((ex) => (
              <li key={ex} className="py-2">
                {ex}
              </li>
            ))}
          </ul>
        </DetailSection>
      ) : null}

      {item.guide ? (
        <DetailSection title="扱うデータ">
          <dl className="divide-y border-y">
            <div className="grid grid-cols-[8rem_minmax(0,1fr)] gap-3 py-2">
              <dt className="text-muted-foreground">読むもの</dt>
              <dd>{item.guide.reads?.length ? item.guide.reads.join("、") : "なし"}</dd>
            </div>
            <div className="grid grid-cols-[8rem_minmax(0,1fr)] gap-3 py-2">
              <dt className="text-muted-foreground">外部に送るもの</dt>
              <dd>{item.guide.sends?.length ? item.guide.sends.join("、") : "なし"}</dd>
            </div>
          </dl>
        </DetailSection>
      ) : null}

      {state === "missing" ? (
        <p className="text-[13px] text-muted-foreground">
          この組織には未導入です。管理者が公式スキルを取り込むと使えるようになります。
        </p>
      ) : null}
      {actions.confirm}
    </DetailShell>
  );
}
