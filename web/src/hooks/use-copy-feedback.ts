"use client";

import { useEffect, useRef, useState } from "react";

import { toast } from "@/components/ui/use-toast";

const COPIED_DURATION_MS = 1500;

export function useCopyFeedback() {
  const [copied, setCopied] = useState(false);
  const lifetime = useRef<{ timer?: number } | null>(null);

  useEffect(() => {
    const current: { timer?: number } = {};
    lifetime.current = current;
    return () => {
      lifetime.current = null;
      window.clearTimeout(current.timer);
    };
  }, []);

  async function copy(text: string) {
    const current = lifetime.current;
    if (!current) return;
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      if (lifetime.current === current) toast({ description: "コピーに失敗しました" });
      return;
    }

    // アンマウント後に解決した書き込みから、表示やタイマーを更新しない。
    if (lifetime.current !== current) return;
    window.clearTimeout(current.timer);
    setCopied(true);
    current.timer = window.setTimeout(() => {
      current.timer = undefined;
      setCopied(false);
    }, COPIED_DURATION_MS);
  }

  return { copied, copy };
}
