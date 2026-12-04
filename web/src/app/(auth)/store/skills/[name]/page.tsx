"use client";

/// ストアのスキルの詳細（#1482）。何をするか・頼み方の例・読むもの・外へ送るものを見て、追加するか、そのスキルを
/// 付けたチャットを始める。

import * as React from "react";
import { useParams, useRouter } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/use-toast";
import {
  AsideNote,
  DetailLoading,
  DetailMissing,
  DetailSection,
  DetailShell,
  FactList,
  useLoad,
} from "@/components/store/store-shared";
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
              ...(command ? ([["呼び出し", <span key="c" className="font-mono">{command}</span>]] as [string, React.ReactNode][]) : []),
              ...(item.entry ? ([["版", `v${item.entry.version}`]] as [string, string][]) : []),
              ["提供元", item.guide ? "公式" : "社内"],
              ...(state === "available"
                ? ([["状態", <span key="s" data-testid="store-skill-available">組織に入っていて、だれでも使えます</span>]] as [
                    string,
                    React.ReactNode,
                  ][])
                : []),
              ["名前", <span key="n" className="font-mono">{item.name}</span>],
            ]}
          />
          {state === "missing" ? (
            <AsideNote>この組織には未導入です。管理者が公式スキルを取り込むと使えるようになります。</AsideNote>
          ) : null}
        </>
      }
    >
      {item.guide && item.guide.examples.length > 0 ? (
        <DetailSection title="頼み方の例">
          <div className="rounded-xl border bg-muted/40 px-4 py-6 md:px-10 md:py-10">
            <ul className="flex flex-col items-end gap-3" aria-label="頼み方の例">
              {item.guide.examples.map((ex) => (
                <li
                  key={ex}
                  className="max-w-[88%] rounded-2xl bg-secondary px-4 py-2.5 text-[15px] leading-relaxed text-secondary-foreground [overflow-wrap:anywhere]"
                >
                  <ExampleText text={ex} />
                </li>
              ))}
            </ul>
          </div>
          {command ? (
            <p className="mt-2 text-[12.5px] text-muted-foreground">
              チャットの入力欄で <span className="font-mono text-foreground">{command}</span> に続けて頼みます。
            </p>
          ) : null}
        </DetailSection>
      ) : null}

      {item.guide ? (
        <DetailSection title="扱うデータ">
          <div className="grid gap-x-8 gap-y-5 border-y py-4 md:grid-cols-2">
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
      <h3 className="text-[12.5px] text-muted-foreground">{label}</h3>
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
