"use client";

import * as React from "react";
import { AlertCircle, Loader2, MonitorOff, Unplug } from "lucide-react";

import {
  fetchDevicePolicy,
  fetchOrgDevices,
  updateDevicePolicy,
  type DesktopDevice,
  type DevicePolicy,
} from "@/lib/desktop-devices-api";
import { formatDateTime, relativeTime } from "@/lib/format";
import { cachedUserName, resolveUserNames } from "@/lib/user-names";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { toast } from "@/components/ui/use-toast";
import { devicePlatform, RevokeDeviceDialog } from "@/components/settings/revoke-device-dialog";
import { AdminPage, Panel, SettingRow } from "./admin-page";

const TITLE = "登録した PC";
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/// アクセス管理 › 登録した PC（Shiki Desktop）。組織の PC の一覧と失効、登録を許すか。
export function DevicesView() {
  const [policy, setPolicy] = React.useState<DevicePolicy | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    fetchDevicePolicy()
      .then(setPolicy)
      .catch((e: unknown) => setError(message(e)));
  }, []);

  if (error) {
    return (
      <AdminPage title={TITLE}>
        <EmptyState icon={AlertCircle} title="設定を読み込めませんでした" description={error} />
      </AdminPage>
    );
  }
  if (!policy) {
    return (
      <AdminPage title={TITLE}>
        <Skeleton className="h-28" aria-busy="true" />
      </AdminPage>
    );
  }
  if (!policy.available) {
    return (
      <AdminPage title={TITLE}>
        <EmptyState
          icon={MonitorOff}
          title="この環境では PC を登録できません"
          description="サーバーの設定で、Shiki Desktop の機能が有効になっていません。"
        />
      </AdminPage>
    );
  }

  const toggle = async (allowed: boolean) => {
    setSaving(true);
    try {
      setPolicy(await updateDevicePolicy(allowed));
      toast({ title: allowed ? "PC の登録を許可しました" : "PC の登録を止めました" });
    } catch (e) {
      toast({ title: "保存できませんでした", description: message(e), variant: "destructive" });
    } finally {
      setSaving(false);
    }
  };

  return (
    <AdminPage
      title={TITLE}
      description="メンバーが Shiki Desktop（PC のアプリ）のために登録した PC です。変更は監査ログに残ります。"
    >
      <Panel title="設定">
        <SettingRow
          label="メンバーの PC の登録を許可する"
          htmlFor="device-registration-allowed"
          description="オフにすると、新しい PC を登録できません。登録済みの PC は使えるままです。"
        >
          <Switch
            id="device-registration-allowed"
            checked={policy.registration_allowed}
            disabled={saving}
            onCheckedChange={(v) => void toggle(v)}
          />
        </SettingRow>
      </Panel>
      <DeviceList />
    </AdminPage>
  );
}

type Tab = "registered" | "revoked";

function DeviceList() {
  const [tab, setTab] = React.useState<Tab>("registered");
  const [devices, setDevices] = React.useState<DesktopDevice[] | null>(null);
  const [next, setNext] = React.useState<string | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [loadingMore, setLoadingMore] = React.useState(false);
  const [target, setTarget] = React.useState<DesktopDevice | null>(null);
  const [now, setNow] = React.useState(0);
  const [, setNamesKey] = React.useState(0);
  const owner = (d: DesktopDevice) => cachedUserName(d.user_id) ?? d.user_id;
  // 表を切り替えた後に届いた、前の表の応答を捨てる。
  const current = React.useRef(tab);
  current.current = tab;

  React.useEffect(() => {
    let active = true;
    setDevices(null);
    setError(null);
    fetchOrgDevices(tab === "revoked")
      .then((page) => {
        if (!active) return;
        setNow(Date.now());
        setDevices(page.devices);
        setNext(page.next_cursor ?? null);
      })
      .catch((e: unknown) => active && setError(message(e)));
    return () => {
      active = false;
    };
  }, [tab]);

  // 持ち主の名前を後から引く（引けない間と、引けなかった人は id のまま出す）。
  React.useEffect(() => {
    let active = true;
    void resolveUserNames((devices ?? []).map((d) => d.user_id)).then(
      (found) => active && found && setNamesKey((k) => k + 1),
    );
    return () => {
      active = false;
    };
  }, [devices]);

  const more = async () => {
    if (!next) return;
    setLoadingMore(true);
    try {
      const page = await fetchOrgDevices(tab === "revoked", next);
      if (current.current !== tab) return;
      setDevices((prev) => [...(prev ?? []), ...page.devices]);
      setNext(page.next_cursor ?? null);
    } catch (e) {
      toast({ title: "続きを読み込めませんでした", description: message(e), variant: "destructive" });
    } finally {
      setLoadingMore(false);
    }
  };

  return (
    <Panel
      title="PC の一覧"
      actions={
        <SegmentedControl
          size="sm"
          aria-label="表示する PC"
          value={tab}
          onValueChange={(v) => setTab(v === "revoked" ? "revoked" : "registered")}
          options={[
            { value: "registered", label: "登録中" },
            { value: "revoked", label: "外した PC" },
          ]}
        />
      }
    >
      {error ? (
        <EmptyState icon={AlertCircle} title="一覧を読み込めませんでした" description={error} />
      ) : !devices ? (
        <div className="p-4" aria-busy="true" aria-label="読み込み中">
          <Skeleton className="h-24" />
        </div>
      ) : devices.length === 0 ? (
        <p className="px-4 py-8 text-center text-[13px] text-muted-foreground">
          {tab === "revoked" ? "外した PC はありません。" : "登録された PC はありません。"}
        </p>
      ) : (
        <ul className="divide-y" aria-label={tab === "revoked" ? "外した PC" : "登録中の PC"}>
          {devices.map((d) => (
            <li key={d.id} className="flex items-center gap-3 px-4 py-3">
              <div className="min-w-0 flex-1">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 text-[13px] font-medium">
                  <span className="min-w-0 truncate">{d.name}</span>
                  {d.state === "login_required" ? (
                    <span className="text-xs font-normal text-muted-foreground">再ログインが必要</span>
                  ) : null}
                </div>
                <div className="mt-0.5 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-muted-foreground">
                  <span className="min-w-0 truncate">{owner(d)}</span>
                  <span>{devicePlatform(d)}</span>
                  {d.app_version ? <span>アプリ {d.app_version}</span> : null}
                  <span>
                    {d.revoked_at
                      ? `外した日 ${formatDateTime(d.revoked_at)}`
                      : `最後に使った日 ${relativeTime(d.last_used_at, now)}`}
                  </span>
                  <span className="max-sm:hidden">登録 {formatDateTime(d.registered_at)}</span>
                </div>
              </div>
              {d.state === "revoked" ? null : (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => setTarget(d)}
                  aria-label={`${owner(d)} さんの ${d.name} を外す`}
                >
                  <Unplug aria-hidden />
                  <span className="max-sm:sr-only">外す</span>
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
      {next && devices ? (
        <div className="border-t p-3 text-center">
          <Button variant="ghost" size="sm" onClick={() => void more()} disabled={loadingMore}>
            {loadingMore ? <Loader2 className="animate-spin" aria-hidden /> : null}
            さらに表示
          </Button>
        </div>
      ) : null}
      <RevokeDeviceDialog
        device={target}
        scope="org-admin"
        owner={target ? owner(target) : undefined}
        onClose={() => setTarget(null)}
        onRevoked={(gone) => setDevices((prev) => prev?.filter((d) => d.id !== gone.id) ?? null)}
      />
    </Panel>
  );
}
