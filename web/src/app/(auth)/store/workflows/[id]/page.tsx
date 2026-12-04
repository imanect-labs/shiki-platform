"use client";

/// ストアのワークフローの詳細（#1482）。エディタと同じブロックの見本・手順・コピー後に設定すること・有効にする
/// ときに同意する権限を見て、自分用にコピーする（無効のまま作る。有効にするのはワークフローの画面の同意から）。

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
  publisherLabel,
  useLoad,
} from "@/components/store/store-shared";
import { TRIGGER_KIND_LABEL } from "@/components/store/store-workflows";
import { WorkflowPreview } from "@/components/store/workflow-preview";
import { getStoreWorkflow } from "@/lib/store-api";
import { copyStoreWorkflow } from "@/lib/store-create";
import { scopeLabel } from "@/lib/workflow-scopes";

export default function StoreWorkflowPage() {
  const params = useParams<{ id: string }>();
  const id = decodeURIComponent(params.id);
  const router = useRouter();
  const { data, error } = useLoad(() => getStoreWorkflow(id), [id]);
  const [copying, setCopying] = React.useState(false);

  if (error && !data) return <DetailMissing what="ワークフロー" backHref="/store?kind=workflows" />;
  if (!data) return <DetailLoading />;

  const copy = async () => {
    setCopying(true);
    try {
      const created = await copyStoreWorkflow(data.id);
      toast({ title: `「${created.name}」を作成しました`, description: "無効の状態です。設定を確認してから有効にしてください。" });
      router.push(created.href);
    } catch (e) {
      toast({
        variant: "destructive",
        title: "コピーできませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
      setCopying(false);
    }
  };

  return (
    <DetailShell
      backHref="/store?kind=workflows"
      title={data.title}
      facts={`ワークフロー · ${data.category} · ${publisherLabel(data.publisher)}`}
      description={<p>{data.description}</p>}
      actions={
        <Button onClick={() => void copy()} disabled={copying} data-testid="store-workflow-copy">
          {copying ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          コピーして編集
        </Button>
      }
      aside={
        <>
          <FactList
            items={[
              ["起動", `${data.trigger.label}（${TRIGGER_KIND_LABEL[data.trigger.kind]}）`],
              ...(data.connections.length > 0 ? ([["使うもの", data.connections.join("、")]] as [string, string][]) : []),
              ["できるもの", data.result],
              ["作成先", "自分のワークフロー（無効）"],
            ]}
          />
          <AsideNote>
            コピーは無効の状態で作成されます。有効にすると、同意した権限の範囲で、あなたの権限で動きます。
          </AsideNote>
        </>
      }
    >
      {/* エディタで開いたときと同じブロック（繰り返しの枠・分かれ道・合流）。ドラッグで動かし、ボタンで拡大できる。 */}
      <section aria-label="ブロック" className="-mx-4 md:mx-0">
        <WorkflowPreview
          ir={data.ir}
          interactive
          className="h-[320px] border-y bg-muted/20 md:h-[380px] md:rounded-md md:border"
        />
      </section>

      <DetailSection title="手順">
        <NumberedList items={data.steps} />
      </DetailSection>

      {data.setup.length > 0 ? (
        <DetailSection title="コピー後に設定すること">
          <NumberedList items={data.setup} />
        </DetailSection>
      ) : null}

      <DetailSection title="有効にするときに同意する権限">
        {data.declared_scopes.length === 0 ? (
          <p className="text-muted-foreground">なし</p>
        ) : (
          <dl className="divide-y border-y">
            {data.declared_scopes.map((s) => (
              <div key={s} className="flex flex-wrap items-baseline justify-between gap-x-4 py-2.5">
                <dt>{scopeLabel(s)}</dt>
                <dd className="font-mono text-[12px] text-muted-foreground">{s}</dd>
              </div>
            ))}
          </dl>
        )}
      </DetailSection>
    </DetailShell>
  );
}

/// 番号つきの行（手順・設定すること）。
function NumberedList({ items }: { items: string[] }) {
  return (
    <ol className="divide-y border-y">
      {items.map((s, i) => (
        <li key={`${i}-${s}`} className="grid grid-cols-[1.5rem_minmax(0,1fr)] gap-3 py-2.5">
          <span className="text-[12.5px] tabular-nums leading-6 text-muted-foreground">{i + 1}</span>
          <span>{s}</span>
        </li>
      ))}
    </ol>
  );
}
