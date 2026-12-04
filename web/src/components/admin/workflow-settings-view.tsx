"use client";

import * as React from "react";
import { AlertCircle } from "lucide-react";

import { EmptyState } from "@/components/ui/empty-state";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { toast } from "@/components/ui/use-toast";
import {
  fetchWorkflowWebhookSettings,
  updateWorkflowWebhookSettings,
  type WorkflowWebhookSettings,
} from "@/lib/workflow-webhook-api";
import { AdminPage, Panel, SettingRow } from "./admin-page";

const TITLE = "ワークフローの設定";

/// ワークフロー › 設定（テナントの Webhook の停止スイッチ・engine.md §5.7.1）。切り替えたらすぐ保存する。
export function WorkflowSettingsView() {
  const [settings, setSettings] = React.useState<WorkflowWebhookSettings | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    fetchWorkflowWebhookSettings()
      .then(setSettings)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  if (error) {
    return (
      <AdminPage title={TITLE}>
        <EmptyState icon={AlertCircle} title="設定を読み込めませんでした" description={error} />
      </AdminPage>
    );
  }
  if (!settings) {
    return (
      <AdminPage title={TITLE}>
        <Skeleton className="h-28" aria-busy="true" />
      </AdminPage>
    );
  }

  const toggle = async (enabled: boolean) => {
    setSaving(true);
    try {
      setSettings(await updateWorkflowWebhookSettings(enabled));
      toast({ title: enabled ? "Webhook を許可しました" : "Webhook を止めました" });
    } catch (e) {
      toast({
        title: "保存できませんでした",
        description: e instanceof Error ? e.message : String(e),
        variant: "destructive",
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <AdminPage title={TITLE} description="組織のワークフローに効く設定。変更は監査ログに残ります。">
      <Panel title="外部からの呼び出し" description="既定はオフです。">
        <SettingRow
          label="Webhook を許可する"
          htmlFor="workflow-webhook-enabled"
          description={
            settings.available
              ? "ワークフローの作成者が URL を発行し、外部のシステムからの呼び出しでワークフローを動かせるようにします。オフにすると、届いた呼び出しでは動かず、URL の発行と作り直しもできません（発行済みの URL は残り、オンに戻せば同じ URL で受けます）。"
              : "この環境では Webhook を受けられません（サーバーの設定で受け口が有効になっていません）。"
          }
        >
          <Switch
            id="workflow-webhook-enabled"
            checked={settings.enabled}
            disabled={!settings.available || saving}
            onCheckedChange={(v) => void toggle(v)}
          />
        </SettingRow>
      </Panel>
    </AdminPage>
  );
}
