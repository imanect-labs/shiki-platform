"use client";

/// ストア（#1482）。テンプレート・ワークフロー・スキル・アプリを、種類ごとに合った見せ方で並べる。
///
/// - 上: 見出しと、名前・説明で探す検索（`/` で入る）。
/// - 検索していないとき: 「何を任せたいですか？」（目的から探す・AI に組み合わせを相談する）。
/// - 種類のタブ（`?kind=`）: すべて／テンプレート／ワークフロー／スキル／アプリ。「すべて」は各欄の先頭だけを出す。
///
/// ストアは中身を渡すだけで、作る・コピーする・追加する・申請するのは既存の口を呼ぶ人の権限で行う。

import * as React from "react";
import { useRouter, useSearchParams } from "next/navigation";
import { Loader2, Search, Sparkles, X } from "lucide-react";

import { PageContainer } from "@/components/shell/page-container";
import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";
import { startStoreConsult } from "@/lib/store-consult";
import { StoreTemplates } from "@/components/store/store-templates";
import { StoreWorkflows } from "@/components/store/store-workflows";
import { StoreSkills } from "@/components/store/store-skills";
import { StoreApps } from "@/components/store/store-apps";

type StoreKind = "all" | "templates" | "workflows" | "skills" | "apps";

const KINDS: { value: StoreKind; label: string; tone: string }[] = [
  { value: "all", label: "すべて", tone: "var(--muted-foreground)" },
  { value: "templates", label: "テンプレート", tone: "var(--season-spring)" },
  { value: "workflows", label: "ワークフロー", tone: "var(--season-summer)" },
  { value: "skills", label: "スキル", tone: "var(--season-autumn)" },
  { value: "apps", label: "アプリ", tone: "var(--season-winter)" },
];

function parseKind(v: string | null): StoreKind {
  return KINDS.some((k) => k.value === v) ? (v as StoreKind) : "all";
}

/// 目的から探す（押すとその言葉で検索する）。
const PURPOSES = [
  { label: "会議をまとめたい", q: "議事録" },
  { label: "週報・報告をラクにしたい", q: "報告" },
  { label: "提案書を作りたい", q: "提案" },
  { label: "契約書を確かめたい", q: "契約" },
  { label: "問い合わせに答えたい", q: "問い合わせ" },
  { label: "予算や案件を管理したい", q: "管理" },
];

/// 検索語を打ち終わるまで待つ時間。
const DEBOUNCE_MS = 250;

export default function StorePage() {
  return (
    <React.Suspense fallback={null}>
      <StoreInner />
    </React.Suspense>
  );
}

function StoreInner() {
  const router = useRouter();
  const params = useSearchParams();
  const kind = parseKind(params.get("kind"));
  const [input, setInput] = React.useState(params.get("q") ?? "");
  const [query, setQuery] = React.useState(input.trim());
  const searchRef = React.useRef<HTMLInputElement | null>(null);

  React.useEffect(() => {
    const t = window.setTimeout(() => setQuery(input.trim()), DEBOUNCE_MS);
    return () => window.clearTimeout(t);
  }, [input]);

  // 「/」で検索欄へ（入力中の欄にいるときは奪わない）。
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName))) return;
      e.preventDefault();
      searchRef.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const setKind = (next: StoreKind) => {
    const sp = new URLSearchParams(params.toString());
    if (next === "all") sp.delete("kind");
    else sp.set("kind", next);
    const s = sp.toString();
    router.replace(s ? `/store?${s}` : "/store", { scroll: false });
  };

  const searching = query.length > 0;
  const all = kind === "all";

  return (
    <PageContainer className="max-w-6xl">
      <header className="mb-5 flex flex-col gap-3 md:mb-6 md:flex-row md:items-center md:justify-between">
        <div>
          <h1 className="text-[26px] font-bold leading-tight tracking-tight md:text-xl md:font-semibold">ストア</h1>
          <p className="mt-1 text-sm text-muted-foreground">
            imanect の公式と社内で公開されたものから、すぐ使える形で始められます。
          </p>
        </div>
        <div role="search" className="relative w-full md:w-80">
          <Search
            className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            aria-hidden
          />
          <input
            ref={searchRef}
            type="search"
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape" && input) {
                e.preventDefault();
                setInput("");
              }
            }}
            aria-label="名前・説明で検索"
            placeholder="名前・説明で検索"
            data-testid="store-search"
            className="h-10 w-full rounded-xl border bg-card pl-9 pr-10 text-sm outline-none transition-shadow placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-search-cancel-button]:hidden"
          />
          {input ? (
            <button
              type="button"
              onClick={() => {
                setInput("");
                searchRef.current?.focus();
              }}
              aria-label="検索語を消す"
              className="absolute right-1.5 top-1/2 flex size-7 -translate-y-1/2 items-center justify-center rounded-md text-muted-foreground outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
            >
              <X className="size-4" aria-hidden />
            </button>
          ) : (
            <kbd className="pointer-events-none absolute right-2.5 top-1/2 hidden -translate-y-1/2 rounded border bg-muted px-1.5 text-[11px] text-muted-foreground md:block">
              /
            </kbd>
          )}
        </div>
      </header>

      {searching ? (
        <div role="status" className="mb-5 flex flex-wrap items-center justify-between gap-2 text-[13.5px]">
          <span>
            <b>「{query}」</b> の検索結果
          </span>
          <ConsultLink want={query} />
        </div>
      ) : (
        <AskPanel onPurpose={(q) => setInput(q)} />
      )}

      <div role="tablist" aria-label="種類" className="mb-6 flex gap-1 overflow-x-auto border-b scrollbar-none">
        {KINDS.map((k) => {
          const selected = k.value === kind;
          return (
            <button
              key={k.value}
              type="button"
              role="tab"
              aria-selected={selected}
              onClick={() => setKind(k.value)}
              data-testid={`store-tab-${k.value}`}
              className={cn(
                "-mb-px inline-flex h-10 shrink-0 items-center gap-2 border-b-2 px-3 text-[13.5px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                selected
                  ? "border-primary font-semibold text-foreground"
                  : "border-transparent text-muted-foreground hover:text-foreground",
              )}
            >
              <span className="size-2 rounded-full" style={{ background: k.tone }} aria-hidden />
              {k.label}
            </button>
          );
        })}
      </div>

      <div className="flex flex-col gap-10" role="tabpanel">
        {all || kind === "templates" ? (
          <StoreTemplates
            query={query}
            limit={all ? 6 : undefined}
            onMore={all ? () => setKind("templates") : undefined}
          />
        ) : null}
        {all || kind === "workflows" ? (
          <StoreWorkflows
            query={query}
            limit={all ? 3 : undefined}
            onMore={all ? () => setKind("workflows") : undefined}
          />
        ) : null}
        {all || kind === "skills" ? (
          <StoreSkills query={query} limit={all ? 4 : undefined} onMore={all ? () => setKind("skills") : undefined} />
        ) : null}
        {all || kind === "apps" ? (
          <StoreApps query={query} limit={all ? 4 : undefined} onMore={all ? () => setKind("apps") : undefined} />
        ) : null}
      </div>
    </PageContainer>
  );
}

/// 「何を任せたいですか？」: 目的の言葉で探すか、文章で AI に組み合わせを相談する。
function AskPanel({ onPurpose }: { onPurpose: (q: string) => void }) {
  const [want, setWant] = React.useState("");
  return (
    <section
      aria-labelledby="store-ask"
      className="mb-7 rounded-2xl border bg-[color-mix(in_oklab,var(--primary)_4%,var(--card))] p-4 md:p-5"
    >
      <h2 id="store-ask" className="flex items-center gap-2 text-[15px] font-semibold">
        <Sparkles className="size-4 text-[var(--season-autumn)]" aria-hidden />
        何を任せたいですか？
      </h2>
      <p className="mt-0.5 text-[13px] text-muted-foreground">
        やりたいことを書くと、AI がストアにあるものから組み合わせを提案します。
      </p>
      <form
        className="mt-3 flex flex-col gap-2 sm:flex-row"
        onSubmit={(e) => {
          e.preventDefault();
        }}
      >
        <label htmlFor="store-want" className="sr-only">
          やりたいこと
        </label>
        <input
          id="store-want"
          value={want}
          onChange={(e) => setWant(e.target.value)}
          placeholder="例: 毎週の定例の議事録を自動でまとめて、決まったことをみんなに知らせたい"
          className="h-11 min-w-0 shrink-0 sm:flex-1 rounded-xl border bg-card px-3.5 text-sm outline-none placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring"
        />
        <ConsultButton want={want} />
      </form>
      <div className="mt-3 flex flex-wrap gap-1.5" aria-label="目的から探す">
        {PURPOSES.map((p) => (
          <button
            key={p.q}
            type="button"
            onClick={() => onPurpose(p.q)}
            className="h-8 rounded-full border bg-card px-3 text-[12.5px] text-foreground/85 outline-none transition-colors hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
          >
            {p.label}
          </button>
        ))}
      </div>
    </section>
  );
}

function useConsult() {
  const router = useRouter();
  const [busy, setBusy] = React.useState(false);
  const run = async (want: string) => {
    if (!want.trim() || busy) return;
    setBusy(true);
    try {
      router.push(await startStoreConsult(want));
    } catch {
      toast({ variant: "destructive", description: "相談のチャットを始められませんでした。もう一度お試しください。" });
      setBusy(false);
    }
  };
  return { busy, run };
}

function ConsultButton({ want }: { want: string }) {
  const { busy, run } = useConsult();
  return (
    <button
      type="submit"
      onClick={() => void run(want)}
      disabled={!want.trim() || busy}
      data-testid="store-consult"
      className="inline-flex h-11 shrink-0 items-center justify-center gap-1.5 rounded-xl bg-primary px-4 text-[13.5px] font-semibold text-primary-foreground outline-none transition-colors hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 disabled:opacity-50"
    >
      {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : <Sparkles className="size-4" aria-hidden />}
      AI に相談する
    </button>
  );
}

function ConsultLink({ want }: { want: string }) {
  const { busy, run } = useConsult();
  return (
    <button
      type="button"
      onClick={() => void run(want)}
      disabled={busy}
      className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[13px] font-medium text-primary outline-none hover:bg-primary/5 focus-visible:ring-2 focus-visible:ring-ring"
    >
      {busy ? <Loader2 className="size-3.5 animate-spin" aria-hidden /> : <Sparkles className="size-3.5" aria-hidden />}
      この言葉で AI に相談する
    </button>
  );
}
