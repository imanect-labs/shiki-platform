"use client";

/// 一覧の画面（スキル・ワークフロー・アプリ）からストアの該当の種類へ移る口（#1482）。

import Link from "next/link";
import { Store } from "lucide-react";

import { Button } from "@/components/ui/button";

export function StoreLinkButton({
  kind,
  variant = "outline",
}: {
  kind: "skills" | "workflows" | "apps" | "templates";
  variant?: "outline" | "ghost" | "default";
}) {
  return (
    <Button variant={variant} asChild>
      <Link href={`/store?kind=${kind}`} data-testid={`store-link-${kind}`}>
        <Store className="size-4" aria-hidden />
        <span className="sm:hidden">ストア</span>
        <span className="hidden sm:inline">ストアで探す</span>
      </Link>
    </Button>
  );
}
