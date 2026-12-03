"use client";

/// ストアのワークフローの詳細（#1482）。流れ・コピー後に設定すること・有効にするときに同意する権限を見て、
/// 自分用にコピーする（無効のまま作る。有効にするのはワークフローの画面の同意から）。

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
  publisherLabel,
  useLoad,
} from "@/components/store/store-shared";
import { TRIGGER_KIND_LABEL } from "@/components/store/store-workflows";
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
      facts={`ワークフロー · ${publisherLabel(data.publisher)} · ${TRIGGER_KIND_LABEL[data.trigger.kind]}`}
      description={<p>{data.description}</p>}
      actions={
        <Button onClick={() => void copy()} disabled={copying} data-testid="store-workflow-copy">
          {copying ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          コピーして編集
        </Button>
      }
    >
      <DetailSection title="流れ">
        <ol className="flex flex-col">
          <FlowStep n="起動" text={data.trigger.label} />
          {data.steps.map((s, i) => (
            <FlowStep key={s} n={String(i + 1)} text={s} />
          ))}
          <FlowStep n="結果" text={data.result} strong />
        </ol>
      </DetailSection>

      {data.setup.length > 0 ? (
        <DetailSection title="コピー後に設定すること">
          <ul className="list-disc space-y-1 pl-5 marker:text-muted-foreground">
            {data.setup.map((s) => (
              <li key={s}>{s}</li>
            ))}
          </ul>
        </DetailSection>
      ) : null}

      <DetailSection title="有効にするときに同意する権限">
        {data.declared_scopes.length === 0 ? (
          <p className="text-muted-foreground">なし</p>
        ) : (
          <dl className="divide-y border-y">
            {data.declared_scopes.map((s) => (
              <div key={s} className="flex flex-wrap items-baseline justify-between gap-x-4 py-2">
                <dt>{scopeLabel(s)}</dt>
                <dd className="font-mono text-[12px] text-muted-foreground">{s}</dd>
              </div>
            ))}
          </dl>
        )}
      </DetailSection>

      {data.connections.length > 0 ? (
        <DetailSection title="使うもの">
          <p>{data.connections.join("、")}</p>
        </DetailSection>
      ) : null}

      <p className="text-[13px] text-muted-foreground">
        コピーは無効の状態で作成されます。有効にすると、同意した権限の範囲で、あなたの権限で動きます。
      </p>
    </DetailShell>
  );
}

function FlowStep({ n, text, strong }: { n: string; text: string; strong?: boolean }) {
  return (
    <li className="grid grid-cols-[3rem_minmax(0,1fr)] gap-3 border-b py-2 first:border-t">
      <span className="text-[12.5px] tabular-nums text-muted-foreground">{n}</span>
      <span className={strong ? "font-medium" : undefined}>{text}</span>
    </li>
  );
}
