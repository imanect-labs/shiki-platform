"use client";

/// ストアのスキルの欄（#1482）。「チャットでこう頼めます」の例文で並べる。
///
/// - 公式スキル（imanect）: 案内（例文・読むもの・外へ送るもの）をストアのカタログから読む。管理者が署名つきで
///   組織に取り込んだ公式スキルは、その時点でみんなのチャットに載る（追加は要らない・#387）ので「使えます」と出す。
///   まだ取り込んでいない公式スキルは、案内だけ出す。
/// - 社内で公開したスキル: レジストリにあって案内が無いもの。追加すると自分のカタログに載る（外すのは確かめてから）。

import * as React from "react";
import Link from "next/link";
import { Check, Loader2, Plus } from "lucide-react";

import { ConfirmDialog } from "@/components/drive/dialogs";
import { toast } from "@/components/ui/use-toast";
import {
  installSkill,
  listSkillInstallations,
  listSkillRegistry,
  uninstallSkill,
  type SkillInstallation,
  type SkillRegistryEntry,
} from "@/lib/skill-registry-api";
import { listSkillGuides, type SkillGuide } from "@/lib/store-api";
import {
  FilterChips,
  SectionEmpty,
  SectionFailed,
  SectionHead,
  SectionLoading,
  matchesQuery,
  useLoad,
} from "./store-shared";

type SkillItem = {
  name: string;
  guide: SkillGuide | null;
  /// 組織のレジストリの最新版（無ければ追加できない）。
  entry: SkillRegistryEntry | null;
  installed: boolean;
};

/// 案内・レジストリ・追加済みを 1 つの一覧にする（公式の案内の順 → 社内の名前順）。
export function joinSkills(
  guides: SkillGuide[],
  registry: SkillRegistryEntry[],
  installations: SkillInstallation[],
): SkillItem[] {
  const latest = new Map<string, SkillRegistryEntry>();
  for (const e of registry) {
    if (e.yanked) continue;
    const prev = latest.get(e.name);
    if (!prev || prev.createdAt < e.createdAt) latest.set(e.name, e);
  }
  const installed = new Set(installations.map((i) => i.name));
  const guided = new Set(guides.map((g) => g.name));
  const official = guides.map((g) => ({
    name: g.name,
    guide: g,
    entry: latest.get(g.name) ?? null,
    installed: installed.has(g.name),
  }));
  const inHouse = [...latest.values()]
    .filter((e) => !guided.has(e.name))
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((e) => ({ name: e.name, guide: null, entry: e, installed: installed.has(e.name) }));
  return [...official, ...inHouse];
}

const CATEGORY_ALL = "すべて";

export function StoreSkills({
  query,
  limit,
  onMore,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
}) {
  const { data, error, reload } = useLoad(
    () =>
      Promise.all([listSkillGuides(), listSkillRegistry(), listSkillInstallations()]).then(([g, r, i]) =>
        joinSkills(g, r, i),
      ),
    [],
  );
  const [items, setItems] = React.useState<SkillItem[] | null>(null);
  React.useEffect(() => setItems(data), [data]);
  const [category, setCategory] = React.useState(CATEGORY_ALL);
  const [busy, setBusy] = React.useState<string | null>(null);

  const categories = React.useMemo(() => {
    const seen = new Set<string>();
    for (const s of items ?? []) seen.add(s.guide?.category ?? "社内");
    return [CATEGORY_ALL, ...seen].map((c) => ({ value: c, label: c }));
  }, [items]);

  const shown = (items ?? []).filter(
    (s) =>
      (category === CATEGORY_ALL || (s.guide?.category ?? "社内") === category) &&
      matchesQuery(query, s.name, s.guide?.title, s.guide?.summary, ...(s.guide?.examples ?? [])),
  );
  const visible = limit ? shown.slice(0, limit) : shown;

  const setInstalled = (name: string, installed: boolean) =>
    setItems((prev) => (prev ?? []).map((x) => (x.name === name ? { ...x, installed } : x)));

  const install = async (s: SkillItem) => {
    if (!s.entry) return;
    setBusy(s.name);
    try {
      await installSkill(s.name, s.entry.version);
      setInstalled(s.name, true);
      toast({
        title: `「${s.guide?.title ?? s.name}」を追加しました`,
        description: "チャットで頼むと、AI がこのスキルを使います。",
      });
    } catch (e) {
      toast({
        variant: "destructive",
        title: "追加できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setBusy(null);
    }
  };

  // 外すのは確かめてから（「追加済み」の表示を押しただけで外れる事故を作らない・スキルの一覧と同じ）。
  const [removing, setRemoving] = React.useState<SkillItem | null>(null);

  return (
    <section aria-labelledby="store-skills" data-testid="store-skills">
      <SectionHead
        id="store-skills"
        title="スキル"
        note="チャットでこう頼むと、AI が使います。公式スキルは組織に入っていればそのまま使えます"
        onMore={onMore}
      >
        {onMore || categories.length <= 2 ? null : (
          <FilterChips label="目的" options={categories} value={category} onChange={setCategory} />
        )}
      </SectionHead>
      {error && !items ? (
        <SectionFailed what="スキル" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading rows={2} />
      ) : visible.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うスキルはありません。` : "スキルはまだありません。"}</SectionEmpty>
      ) : (
        <ul className="grid grid-cols-1 gap-3 md:grid-cols-2" aria-label="スキル">
          {visible.map((s) => (
            <li key={s.name}>
              <SkillCard
                s={s}
                busy={busy === s.name}
                onInstall={() => void install(s)}
                onRemove={() => setRemoving(s)}
              />
            </li>
          ))}
        </ul>
      )}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title="スキルを外しますか？"
        description={
          removing
            ? `「${removing.guide?.title ?? removing.name}」を外します。チャットのスキル一覧とワークフローから使えなくなります（ストアからいつでも入れ直せます）。`
            : undefined
        }
        confirmLabel="外す"
        destructive
        onConfirm={async () => {
          if (!removing) return;
          await uninstallSkill(removing.name);
          setInstalled(removing.name, false);
          toast({ title: `「${removing.guide?.title ?? removing.name}」を外しました` });
        }}
      />
    </section>
  );
}

function SkillCard({
  s,
  busy,
  onInstall,
  onRemove,
}: {
  s: SkillItem;
  busy: boolean;
  onInstall: () => void;
  onRemove: () => void;
}) {
  const title = s.guide?.title ?? s.name;
  const official = s.guide !== null;
  return (
    <div
      data-testid="store-skill-card"
      className="flex h-full flex-col gap-2.5 rounded-xl border bg-card p-4"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <p className="truncate text-[15px] font-semibold">{title}</p>
          <p className="mt-0.5 text-[12px] text-muted-foreground">
            {official ? "imanect 公式" : "社内"}
            {s.entry ? `・v${s.entry.version}` : ""}
            {s.guide?.category ? `・${s.guide.category}` : ""}
          </p>
        </div>
        {s.entry?.trustTier === "first_party" ? (
          // 署名つきの公式スキルは、組織に取り込まれた時点でみんなのチャットに載る（追加は要らない・#387）。
          <span
            className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full border border-[color-mix(in_oklab,var(--season-summer)_35%,transparent)] bg-[color-mix(in_oklab,var(--season-summer)_10%,transparent)] px-3 text-[12.5px] font-medium text-[var(--season-summer)]"
            data-testid="store-skill-available"
          >
            <Check className="size-3.5" aria-hidden />
            使えます
          </span>
        ) : s.entry && s.installed ? (
          <span className="flex shrink-0 items-center gap-1">
            <span
              className="inline-flex h-8 items-center gap-1 rounded-full border border-[color-mix(in_oklab,var(--season-summer)_35%,transparent)] bg-[color-mix(in_oklab,var(--season-summer)_10%,transparent)] px-3 text-[12.5px] font-medium text-[var(--season-summer)]"
              data-testid="store-skill-installed"
            >
              <Check className="size-3.5" aria-hidden />
              追加済み
            </span>
            <button
              type="button"
              onClick={onRemove}
              aria-label={`「${title}」を外す`}
              className="h-8 rounded-full px-2 text-[12px] text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
            >
              外す
            </button>
          </span>
        ) : s.entry ? (
          <button
            type="button"
            onClick={onInstall}
            disabled={busy}
            aria-label={`「${title}」を追加`}
            data-testid="store-skill-add"
            className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-primary px-3 text-[12.5px] font-medium text-primary-foreground outline-none transition-colors hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-60"
          >
            {busy ? <Loader2 className="size-3.5 animate-spin" aria-hidden /> : <Plus className="size-3.5" aria-hidden />}
            追加
          </button>
        ) : null}
      </div>
      {s.guide ? <p className="text-[13px] leading-relaxed text-foreground/85">{s.guide.summary}</p> : null}
      {s.guide && s.guide.examples.length > 0 ? (
        <div>
          <p className="mb-1 text-[11.5px] font-semibold text-muted-foreground">こう頼めます</p>
          <ul className="flex flex-col gap-1">
            {s.guide.examples.slice(0, 2).map((ex) => (
              <li key={ex} className="rounded-lg bg-muted/60 px-2.5 py-1.5 text-[12.5px] leading-snug">
                「{ex}」
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      <div className="mt-auto flex flex-wrap gap-x-3 gap-y-1 pt-1 text-[11.5px] text-muted-foreground">
        {s.guide?.reads?.length ? <span>読むもの: {s.guide.reads.join("・")}</span> : null}
        {s.guide ? <span>外へ送るもの: {s.guide.sends?.length ? s.guide.sends.join("・") : "なし"}</span> : null}
        {!s.entry ? (
          <span className="text-foreground/70">
            この組織ではまだ使えません（管理者が公式スキルを取り込むと追加できます）
          </span>
        ) : null}
        {!official ? (
          <Link href="/skills" className="text-primary hover:underline">
            スキルの一覧で見る
          </Link>
        ) : null}
      </div>
    </div>
  );
}
