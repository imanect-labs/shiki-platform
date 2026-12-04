"use client";

/// ストア（#1482）。テンプレート・ワークフロー・スキル・アプリを探して、自分の環境に取り込む。
///
/// - 上: 見出しと検索（`/` で入る）。種類のタブ（`?kind=`）: すべて／テンプレート／ワークフロー／スキル／アプリ。
///   「すべて」は各欄の先頭だけを見本つきのタイルで出し、検索中は合うものが無い欄を出さない。
/// - 種類のタブは左に絞り込み（分類・状態など・件数つき）、上に件数と並べ替え、24 件ずつ足して出す。
/// - 検索して何も無いときだけ、その言葉でチャットに相談する口を出す（AI が組み合わせを考える）。
///
/// ストアは中身を渡すだけで、作る・コピーする・追加する・申請するのは既存の口を呼ぶ人の権限で行う。

import * as React from "react";
import { useRouter, useSearchParams } from "next/navigation";
import { Loader2, Search, X } from "lucide-react";

import { PageContainer } from "@/components/shell/page-container";
import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";
import { startStoreConsult } from "@/lib/store-consult";
import { StoreTemplates } from "@/components/store/store-templates";
import { StoreWorkflows } from "@/components/store/store-workflows";
import { StoreSkills } from "@/components/store/store-skills";
import { StoreApps } from "@/components/store/store-apps";

type StoreKind = "all" | "templates" | "workflows" | "skills" | "apps";
type SectionKind = Exclude<StoreKind, "all">;

const KINDS: { value: StoreKind; label: string }[] = [
  { value: "all", label: "すべて" },
  { value: "templates", label: "テンプレート" },
  { value: "workflows", label: "ワークフロー" },
  { value: "skills", label: "スキル" },
  { value: "apps", label: "アプリ" },
];

function parseKind(v: string | null): StoreKind {
  return KINDS.some((k) => k.value === v) ? (v as StoreKind) : "all";
}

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
  const queryRef = React.useRef(query);
  // 検索に合った数（欄ごと）。検索語が変わったら数え直す。
  const [counts, setCounts] = React.useState<
    Partial<Record<SectionKind, number>>
  >({});
  const searchRef = React.useRef<HTMLInputElement | null>(null);

  React.useEffect(() => {
    // 検索語を替えるのと同時に数を捨てる（各欄が新しい語で数を言い直す）。
    const t = window.setTimeout(() => {
      const next = input.trim();
      if (next === queryRef.current) return;
      queryRef.current = next;
      setCounts({});
      setQuery(next);
    }, DEBOUNCE_MS);
    return () => window.clearTimeout(t);
  }, [input]);

  // 「/」で検索欄へ（入力中の欄にいるときは奪わない）。
  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (
        el &&
        (el.isContentEditable ||
          ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName))
      )
        return;
      e.preventDefault();
      searchRef.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const counters = React.useMemo(() => {
    const make = (k: SectionKind) => (n: number) =>
      setCounts((c) => (c[k] === n ? c : { ...c, [k]: n }));
    return {
      templates: make("templates"),
      workflows: make("workflows"),
      skills: make("skills"),
      apps: make("apps"),
    };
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
  const shownKinds: SectionKind[] = all
    ? ["templates", "workflows", "skills", "apps"]
    : [kind];
  const counted = shownKinds.every((k) => counts[k] !== undefined);
  const total = shownKinds.reduce((n, k) => n + (counts[k] ?? 0), 0);

  return (
    <PageContainer
      title="ストア"
      description="公式と社内で公開されたテンプレート・ワークフロー・スキル・アプリ"
      className="max-w-6xl"
    >
      {/* 検索は 1 つ。PC は種類のタブの右、スマホはタブの上に置く。 */}
      <div className="mb-6 flex flex-col gap-3 md:flex-row md:items-end md:gap-6 md:border-b">
        <div role="search" className="relative md:order-2 md:mb-1.5 md:w-64">
          <SearchInput ref={searchRef} value={input} onChange={setInput} />
        </div>

        <div
          role="tablist"
          aria-label="種類"
          className="flex min-w-0 gap-1 overflow-x-auto border-b scrollbar-none md:flex-1 md:border-b-0"
        >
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
                  "-mb-px inline-flex h-10 shrink-0 items-center border-b-2 px-3 text-[13.5px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                  selected
                    ? "border-foreground font-semibold text-foreground"
                    : "border-transparent text-muted-foreground hover:text-foreground",
                )}
              >
                {k.label}
              </button>
            );
          })}
        </div>
      </div>

      {searching && counted ? (
        <p role="status" data-testid="store-result-count" className="mb-5 text-[13px] text-muted-foreground">
          「{query}」{total} 件
        </p>
      ) : null}

      {searching && counted && total === 0 ? <NoResults query={query} /> : null}

      <div
        className={cn(
          "flex flex-col gap-14",
          searching && counted && total === 0 && "hidden",
        )}
        role="tabpanel"
      >
        {all || kind === "templates" ? (
          <StoreTemplates
            query={query}
            limit={all ? 6 : undefined}
            onMore={all ? () => setKind("templates") : undefined}
            onCount={counters.templates}
          />
        ) : null}
        {all || kind === "workflows" ? (
          <StoreWorkflows
            query={query}
            limit={all ? 2 : undefined}
            onMore={all ? () => setKind("workflows") : undefined}
            onCount={counters.workflows}
          />
        ) : null}
        {all || kind === "skills" ? (
          <StoreSkills
            query={query}
            limit={all ? 6 : undefined}
            onMore={all ? () => setKind("skills") : undefined}
            onCount={counters.skills}
          />
        ) : null}
        {all || kind === "apps" ? (
          <StoreApps
            query={query}
            limit={all ? 3 : undefined}
            onMore={all ? () => setKind("apps") : undefined}
            onCount={counters.apps}
          />
        ) : null}
      </div>
    </PageContainer>
  );
}

const SearchInput = React.forwardRef<
  HTMLInputElement,
  { value: string; onChange: (v: string) => void }
>(function SearchInput({ value, onChange }, ref) {
  const inner = React.useRef<HTMLInputElement | null>(null);
  return (
    <>
      <Search
        className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
        aria-hidden
      />
      <input
        ref={(el) => {
          inner.current = el;
          if (typeof ref === "function") ref(el);
          else if (ref) ref.current = el;
        }}
        type="search"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape" && value) {
            e.preventDefault();
            onChange("");
          }
        }}
        aria-label="ストアを検索"
        placeholder="ストアを検索"
        data-testid="store-search"
        className="h-9 w-full rounded-lg border bg-background pl-9 pr-9 text-sm outline-none transition-shadow placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-search-cancel-button]:hidden"
      />
      {value ? (
        <button
          type="button"
          onClick={() => {
            onChange("");
            inner.current?.focus();
          }}
          aria-label="検索語を消す"
          className="absolute right-1 top-1/2 flex size-7 -translate-y-1/2 items-center justify-center rounded-md text-muted-foreground outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
        >
          <X className="size-4" aria-hidden />
        </button>
      ) : (
        <kbd className="pointer-events-none absolute right-2.5 top-1/2 hidden -translate-y-1/2 rounded border px-1.5 text-[11px] text-muted-foreground md:block">
          /
        </kbd>
      )}
    </>
  );
});

/// 検索で何も見つからなかった: その言葉でチャットに相談する口を出す。
function NoResults({ query }: { query: string }) {
  const router = useRouter();
  const [busy, setBusy] = React.useState(false);
  const consult = async () => {
    if (busy) return;
    setBusy(true);
    try {
      router.push(await startStoreConsult(query));
    } catch {
      toast({
        variant: "destructive",
        description: "チャットを開始できませんでした。",
      });
      setBusy(false);
    }
  };
  return (
    <div className="border-y py-10 text-center">
      <p className="text-sm">「{query}」に合うものはありません。</p>
      <p className="mt-1 text-[13px] text-muted-foreground">
        別の言葉で探すか、やりたいことをチャットで相談してください。
      </p>
      <button
        type="button"
        onClick={() => void consult()}
        disabled={busy}
        data-testid="store-consult"
        className="mt-4 inline-flex h-9 items-center gap-2 rounded-lg border px-3.5 text-[13px] font-medium outline-none transition-colors hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-60"
      >
        {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
        チャットで相談
      </button>
    </div>
  );
}
