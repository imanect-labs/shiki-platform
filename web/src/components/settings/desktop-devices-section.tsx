"use client";

import * as React from "react";
import { MonitorCheck, MonitorX, RotateCw, Unplug } from "lucide-react";

import { fetchMyDevices, type DesktopDevice, type MyDevices } from "@/lib/desktop-devices-api";
import { formatDateTime, relativeTime } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { devicePlatform, RevokeDeviceDialog } from "./revoke-device-dialog";
import { IconTile, SettingsEmpty, SettingsItem, SettingsSection, StatusDot } from "./settings-ui";

/// 設定 → 端末とセッション の「登録した PC」。Shiki Desktop を使えない環境では何も出さない。
export function DesktopDevicesSection() {
  const [data, setData] = React.useState<MyDevices | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [reloadKey, setReloadKey] = React.useState(0);
  const [target, setTarget] = React.useState<DesktopDevice | null>(null);
  const [now, setNow] = React.useState(0);
  const reload = () => setReloadKey((k) => k + 1);

  React.useEffect(() => {
    let active = true;
    setError(null);
    fetchMyDevices()
      .then((d) => {
        if (!active) return;
        setNow(Date.now());
        setData(d);
      })
      .catch((e: unknown) => active && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      active = false;
    };
  }, [reloadKey]);

  if (error) {
    return (
      <div className="flex flex-col items-start gap-3 rounded-2xl border border-dashed px-5 py-5 text-[13px]">
        <p className="text-muted-foreground">登録した PC を読み込めませんでした（{error}）</p>
        <Button variant="outline" size="sm" onClick={reload}>
          <RotateCw aria-hidden />
          再読み込み
        </Button>
      </div>
    );
  }
  if (!data) {
    return (
      <div className="flex flex-col gap-3" aria-busy="true" aria-label="登録した PC を読み込み中">
        <Skeleton className="ml-1 h-5 w-32" />
        <Skeleton className="h-20 w-full rounded-2xl" />
      </div>
    );
  }
  if (!data.available) return null;

  return (
    <>
      <SettingsSection
        title="登録した PC"
        description="Shiki Desktop（PC のアプリ）を使えるようにした PC です。なくした PC や使わない PC は外してください。"
      >
        {data.devices.length === 0 ? (
          <SettingsEmpty>登録した PC はありません。</SettingsEmpty>
        ) : (
          <ul aria-label="登録した PC">
            {data.devices.map((d) => (
              <SettingsItem
                key={d.id}
                icon={<IconTile icon={MonitorCheck} />}
                title={
                  <>
                    <span className="min-w-0 truncate">{d.name}</span>
                    {d.state === "login_required" ? <StatusDot on={false}>再ログインが必要</StatusDot> : null}
                  </>
                }
                meta={
                  <>
                    <span>{devicePlatform(d)}</span>
                    <span>最後に使った日 {relativeTime(d.last_used_at, now)}</span>
                    <span className="max-sm:hidden">登録 {formatDateTime(d.registered_at)}</span>
                  </>
                }
                action={
                  <Button variant="outline" size="sm" onClick={() => setTarget(d)} aria-label={`${d.name} を外す`}>
                    <Unplug aria-hidden />
                    <span className="max-sm:sr-only">外す</span>
                  </Button>
                }
              />
            ))}
          </ul>
        )}
      </SettingsSection>
      {data.revoked.length > 0 ? (
        <SettingsSection title="最近外した PC">
          <ul aria-label="最近外した PC">
            {data.revoked.map((d) => (
              <SettingsItem
                key={d.id}
                icon={<IconTile icon={MonitorX} />}
                title={<span className="min-w-0 truncate text-muted-foreground">{d.name}</span>}
                meta={
                  <>
                    <span>{devicePlatform(d)}</span>
                    <span>外した日 {d.revoked_at ? formatDateTime(d.revoked_at) : "—"}</span>
                  </>
                }
              />
            ))}
          </ul>
        </SettingsSection>
      ) : null}
      <RevokeDeviceDialog device={target} scope="me" onClose={() => setTarget(null)} onRevoked={reload} />
    </>
  );
}
