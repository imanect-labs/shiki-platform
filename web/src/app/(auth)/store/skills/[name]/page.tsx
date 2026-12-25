"use client";

/// ストアのスキルの詳細（#1482）。何をするか・頼み方の例・読むもの・外へ送るものを見て、追加するか、そのスキルを
/// 付けたチャットを始める。

import * as React from "react";
import { useParams, useRouter, useSearchParams } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/use-toast";
import {
  AsideNote,
  DetailHero,
  DetailLoading,
  DetailMissing,
  DetailSection,
  DetailShell,
  FactList,
  SURFACE_ROW,
  useLoad,
} from "@/components/store/store-shared";
import { cn } from "@/lib/utils";
import {
  ExampleText,
  SkillAction,
  splitExample,
  loadSkills,
  skillState,
  withInstalled,
  useSkillActions,
  type SkillItem,
} from "@/components/store/store-skills";
import { createThread } from "@/lib/chat-api";
import { SkillPosterThumb } from "@/components/store/store-skill-thumbs";

export default function StoreSkillPage() {
  return (
    <React.Suspense fallback={<DetailLoading />}>
      <StoreSkillInner />
    </React.Suspense>
  );
}

function StoreSkillInner() {
  const params = useParams<{ name: string }>();
  const name = decodeURIComponent(params.name);
  // 公式と同じ名前の社内版は `?source=in_house` で開く（公式の項目と取り違えない）。
  const inHouse = useSearchParams().get("source") === "in_house";
  const router = useRouter();
  const { data, error } = useLoad(loadSkills, []);
  const [item, setItem] = React.useState<SkillItem | null>(null);
  const matches = React.useCallback(
    (s: SkillItem) => s.name === name && Boolean(s.shadowsOfficial) === inHouse,
    [name, inHouse],
  );
  React.useEffect(() => setItem(data?.find(matches) ?? null), [data, matches]);
  const actions = useSkillActions((_, installed) => setItem((s) => (s ? withInstalled(s, installed) : s)));
  const [starting, setStarting] = React.useState(false);

  if ((error && !data) || (data && !data.some(matches))) {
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

  const facts = ["スキル", item.guide ? "公式" : "社内", item.guide?.category ?? null].filter(Boolean).join(" · ");
  const command = item.guide?.examples.map((e) => splitExample(e).command).find(Boolean) ?? null;
  const reads = item.guide?.reads ?? [];
  const sends = item.guide?.sends ?? [];

  return (
    <DetailShell
      backHref="/store?kind=skills"
      title={title}
      facts={facts}
      description={item.guide ? <p>{item.guide.summary}</p> : null}
      actions={
        <>
          {usable ? (
            <Button variant={state === "available" ? "default" : "outline"} onClick={() => void startChat()} disabled={starting}>
              {starting ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              チャットで使う
            </Button>
          ) : null}
          {state === "available" ? null : (
            <SkillAction
              s={item}
              size="default"
              busy={actions.busy === item.name}
              onInstall={() => void actions.install(item)}
              onRemove={() => actions.remove(item)}
            />
          )}
        </>
      }
      aside={
        <>
          <FactList
            items={[
              ["呼び出し", <span key="c" className="font-mono">{command ?? `/${item.name}`}</span>],
              ...(item.entry ? ([["版", `v${item.entry.version}`]] as [string, string][]) : []),
              ...(state === "available"
                ? ([["状態", <span key="s" data-testid="store-skill-available">組織に入っていて、だれでも使えます</span>]] as [
                    string,
                    React.ReactNode,
                  ][])
                : []),
            ]}
          />
          {state === "missing" ? (
            <AsideNote>この組織には未導入です。管理者が公式スキルを取り込むと使えるようになります。</AsideNote>
          ) : null}
        </>
      }
    >
      <DetailHero>
        <SkillPosterThumb name={item.name} guide={item.guide} large />
      </DetailHero>

      {item.guide && item.guide.examples.length > 0 ? (
        <DetailSection title="頼み方の例">
          <ul aria-label="頼み方の例">
            {item.guide.examples.map((ex) => (
              <li key={ex} className={cn(SURFACE_ROW, "px-1 py-3.5 text-[14px] leading-relaxed [overflow-wrap:anywhere]")}>
                <ExampleText text={ex} />
              </li>
            ))}
          </ul>
        </DetailSection>
      ) : null}

      {item.guide ? (
        <DetailSection title="扱うデータ">
          <div className={cn(SURFACE_ROW, "grid gap-x-8 gap-y-4 px-1 py-4 md:grid-cols-2")}>
            <DataList label="読むもの" items={reads} />
            <DataList label="外部に送るもの" items={sends} />
          </div>
        </DetailSection>
      ) : null}
      {actions.confirm}
    </DetailShell>
  );
}

function DataList({ label, items }: { label: string; items: string[] }) {
  return (
    <div>
      <h3 className="text-xs text-muted-foreground">{label}</h3>
      {items.length === 0 ? (
        <p className="mt-1">なし</p>
      ) : (
        <ul className="mt-1 flex flex-col gap-1">
          {items.map((x) => (
            <li key={x}>{x}</li>
          ))}
        </ul>
      )}
    </div>
  );
}
