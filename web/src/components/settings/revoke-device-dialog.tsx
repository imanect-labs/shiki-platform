"use client";

import * as React from "react";
import { Loader2, Unplug } from "lucide-react";

import { revokeDevice, type DesktopDevice } from "@/lib/desktop-devices-api";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Switch } from "@/components/ui/switch";
import { toast } from "@/components/ui/use-toast";

/// PC の OS とアプリの版（分かるものだけ）。
export function devicePlatform(device: DesktopDevice): string {
  const os = device.platform === "macos" ? "macOS" : "Windows";
  return [os, device.os_version].filter(Boolean).join(" ");
}

/// 「この PC を外す」の確認。設定（本人）と管理の画面が使う。
export function RevokeDeviceDialog({
  device,
  scope,
  owner,
  onClose,
  onRevoked,
}: {
  device: DesktopDevice | null;
  scope: "me" | "org-admin";
  /// 管理の画面で出す、持ち主の名前。
  owner?: string;
  onClose: () => void;
  onRevoked: (device: DesktopDevice) => void;
}) {
  const [everywhere, setEverywhere] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const mine = scope === "me";

  React.useEffect(() => {
    if (device) setEverywhere(false);
  }, [device]);

  const revoke = async () => {
    if (!device) return;
    setBusy(true);
    try {
      await revokeDevice(scope, device.id, everywhere);
      toast({ title: "PC を外しました", description: device.name });
      onRevoked(device);
      onClose();
    } catch (e) {
      toast({
        title: "完了できませんでした",
        description: e instanceof Error ? e.message : String(e),
        variant: "destructive",
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={device !== null} onOpenChange={(open) => !open && !busy && onClose()}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>この PC を外しますか？</DialogTitle>
          <DialogDescription>
            {owner ? `${owner} さんの` : ""}「{device?.name}」の Shiki Desktop
            は、すぐに使えなくなります。もう一度使うには、PC で登録し直します。
          </DialogDescription>
        </DialogHeader>
        <div className="flex items-start justify-between gap-4 rounded-xl border px-4 py-3">
          <label htmlFor="revoke-everywhere" className="min-w-0 text-[13px] font-medium">
            {mine ? "全部のログインも切る" : "この人の全部のログインも切る"}
            <span className="mt-0.5 block text-xs font-normal leading-relaxed text-muted-foreground">
              PC をなくしたときに選びます。
              {mine ? "このブラウザ" : "ブラウザ"}とほかの PC も、もう一度ログインが必要になります。
            </span>
          </label>
          <Switch id="revoke-everywhere" checked={everywhere} disabled={busy} onCheckedChange={setEverywhere} />
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose} disabled={busy}>
            キャンセル
          </Button>
          <Button variant="destructive" onClick={() => void revoke()} disabled={busy}>
            {busy ? <Loader2 className="animate-spin" aria-hidden /> : <Unplug aria-hidden />}
            この PC を外す
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
