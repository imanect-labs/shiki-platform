"use client";

/// ストアのスキルの欄（#1482）。スキルは文章で頼むものなので絵の見本は描かず、短い行を PC で 2 列に流す: 題と
/// 呼び出しのコマンド・概要・頼み方の例を 1 つ、右端に追加の操作。押すと詳細のページへ。種類のページでは左で
/// 分類・提供元・状態（件数つき）で絞り、名前順・新しい順に並べ替えられる。スキルが増えても 24 件ずつ足して出す。
///
/// - 公式スキル（imanect）: 案内（例・読むもの・外へ送るもの）をストアのカタログから読む。管理者が署名つきで
///   組織に取り込んだ公式スキルは、その時点でみんなのチャットに載る（追加は要らない・#387）。
///   まだ取り込んでいない公式スキルは「未導入」とだけ出す。
/// - 社内で公開したスキル: レジストリにあって案内が無いもの。追加すると自分のカタログに載る（外すのは確かめてから）。

import * as React from "react";
import { Loader2, Sparkles } from "lucide-react";

import { Button } from "@/components/ui/button";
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
import { StatusDot } from "@/components/settings/settings-ui";
import {
  KindSection,
  SectionEmpty,
  SectionFailed,
  SectionLoading,
  ShowMore,
  SortSelect,
  EntryList,
  StoreEntry,
  facetOptions,
  type FacetGroup,
  matchesQuery,
  useLoad,
  usePaged,
} from "./store-shared";
import { splitExample } from "./store-format";
import { SkillThumb, StoreCollection, useStoreLayout } from "./store-layouts";

export { splitExample };

export type SkillItem = {
  name: string;
  guide: SkillGuide | null;
  /// 組織のレジストリの最新版（無ければ追加できない）。
  entry: SkillRegistryEntry | null;
  installed: boolean;
  /// 追加した版（追加していなければ null）。組織の最新版より古ければ更新できる。
  installedVersion: string | null;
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
  const installedAt = new Map(installations.map((i) => [i.name, i.registryVersion]));
  const guided = new Set(guides.map((g) => g.name));
  const official = guides.map((g) => ({
    name: g.name,
    guide: g,
    entry: latest.get(g.name) ?? null,
    installed: installedAt.has(g.name),
    installedVersion: installedAt.get(g.name) ?? null,
  }));
  const inHouse = [...latest.values()]
    .filter((e) => !guided.has(e.name))
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((e) => ({
      name: e.name,
      guide: null,
      entry: e,
      installed: installedAt.has(e.name),
      installedVersion: installedAt.get(e.name) ?? null,
    }));
  return [...official, ...inHouse];
}

export async function loadSkills(): Promise<SkillItem[]> {
  const [g, r, i] = await Promise.all([listSkillGuides(), listSkillRegistry(), listSkillInstallations()]);
  return joinSkills(g, r, i);
}

/// スキルの状態（公式で組織に入っている・追加済み・新しい版がある・追加できる・未導入）。
export type SkillState = "available" | "installed" | "updatable" | "addable" | "missing";

export function skillState(s: SkillItem): SkillState {
  if (s.entry?.trustTier === "first_party") return "available";
  if (s.entry && s.installed && s.installedVersion && s.installedVersion !== s.entry.version) return "updatable";
  if (s.entry && s.installed) return "installed";
  if (s.entry) return "addable";
  return "missing";
}

export const SKILL_STATE_LABEL: Record<SkillState, string> = {
  available: "利用可",
  installed: "追加済み",
  updatable: "新しい版があります",
  addable: "",
  missing: "未導入",
};

/// 追加（更新）・外したあとの項目（追加すると組織の最新版を使う）。
export function withInstalled(s: SkillItem, installed: boolean): SkillItem {
  return { ...s, installed, installedVersion: installed ? (s.entry?.version ?? null) : null };
}

/// 追加・更新・外すの操作（一覧と詳細で共用）。更新は最新版で追加し直す（同じ名前は置き換わる）。
export function useSkillActions(onChanged: (name: string, installed: boolean) => void) {
  const [busy, setBusy] = React.useState<string | null>(null);
  const [removing, setRemoving] = React.useState<SkillItem | null>(null);

  const install = async (s: SkillItem) => {
    if (!s.entry) return;
    const updating = skillState(s) === "updatable";
    setBusy(s.name);
    try {
      await installSkill(s.name, s.entry.version);
      onChanged(s.name, true);
      toast({
        title: updating
          ? `「${s.guide?.title ?? s.name}」を v${s.entry.version} に更新しました`
          : `「${s.guide?.title ?? s.name}」を追加しました`,
      });
    } catch (e) {
      toast({
        variant: "destructive",
        title: updating ? "更新できませんでした" : "追加できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setBusy(null);
    }
  };

  const confirm = (
    <ConfirmDialog
      open={removing !== null}
      onOpenChange={(open) => !open && setRemoving(null)}
      title="スキルを外しますか？"
      description={
        removing
          ? `「${removing.guide?.title ?? removing.name}」は、チャットとワークフローで使えなくなります。ストアからまた追加できます。`
          : undefined
      }
      confirmLabel="外す"
      destructive
      onConfirm={async () => {
        if (!removing) return;
        await uninstallSkill(removing.name);
        onChanged(removing.name, false);
        toast({ title: `「${removing.guide?.title ?? removing.name}」を外しました` });
      }}
    />
  );
  return { busy, install, remove: setRemoving, confirm };
}

/// 状態に応じた右端の表示（追加のボタン・追加済みと外す・状態の文字）。
export function SkillAction({
  s,
  busy,
  onInstall,
  onRemove,
  size = "sm",
}: {
  s: SkillItem;
  busy: boolean;
  onInstall: () => void;
  onRemove: () => void;
  size?: "sm" | "default";
}) {
  const title = s.guide?.title ?? s.name;
  const state = skillState(s);
  if (state === "addable") {
    return (
      <Button
        size={size}
        variant={size === "sm" ? "outline" : "default"}
        onClick={onInstall}
        disabled={busy}
        aria-label={`「${title}」を追加`}
        data-testid="store-skill-add"
      >
        {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
        追加
      </Button>
    );
  }
  if (state === "updatable") {
    return (
      <>
        <span className="text-[12.5px] tabular-nums text-muted-foreground" data-testid="store-skill-updatable">
          v{s.installedVersion} → v{s.entry?.version}
        </span>
        <Button
          size={size}
          variant="outline"
          onClick={onInstall}
          disabled={busy}
          aria-label={`「${title}」を v${s.entry?.version} に更新`}
          data-testid="store-skill-update"
        >
          {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          更新
        </Button>
        <Button size={size} variant="ghost" onClick={onRemove} aria-label={`「${title}」を外す`}>
          外す
        </Button>
      </>
    );
  }
  if (state === "installed") {
    return (
      <>
        <span data-testid="store-skill-installed">
          <StatusDot>追加済み</StatusDot>
        </span>
        <Button size={size} variant="ghost" onClick={onRemove} aria-label={`「${title}」を外す`}>
          外す
        </Button>
      </>
    );
  }
  // 追加の要らない公式スキル（組織に入っている）は何も出さない（どの行にも「利用可」と並べない）。
  if (state === "available") return null;
  return <span className="text-[12.5px] text-muted-foreground">{SKILL_STATE_LABEL[state]}</span>;
}

/// 社内で公開したスキル（案内が無い）の分類・提供元の呼び名。
const IN_HOUSE = "社内";

/// 頼み方の例を入力欄に打つ文のように見せる（コマンドは等幅）。
export function ExampleText({ text, className }: { text: string; className?: string }) {
  const { command, body } = splitExample(text);
  return (
    <span className={className}>
      {command ? <span className="mr-2 font-mono text-[0.9em] text-muted-foreground">{command}</span> : null}
      {body}
    </span>
  );
}

/// 状態の絞り込みの呼び名（追加の要らない公式スキルは「利用可」）。
const STATE_FACET_LABEL: Record<SkillState, string> = {
  available: "利用可",
  installed: "追加済み",
  updatable: "新しい版あり",
  addable: "追加できる",
  missing: "未導入",
};

type Sort = "recommended" | "name" | "new";
const SORTS: { value: Sort; label: string }[] = [
  { value: "recommended", label: "おすすめ順" },
  { value: "name", label: "名前順" },
  { value: "new", label: "新しい順" },
];

const categoryOf = (s: SkillItem) => s.guide?.category ?? IN_HOUSE;
const sourceOf = (s: SkillItem) => (s.guide ? "公式" : IN_HOUSE);
const titleOf = (s: SkillItem) => s.guide?.title ?? s.name;

export function StoreSkills({
  query,
  limit,
  onMore,
  onCount,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
  onCount?: (n: number) => void;
}) {
  const { data, error, reload } = useLoad(loadSkills, []);
  const [items, setItems] = React.useState<SkillItem[] | null>(null);
  React.useEffect(() => setItems(data), [data]);
  const [category, setCategory] = React.useState("all");
  const [source, setSource] = React.useState("all");
  const [state, setState] = React.useState("all");
  const [sort, setSort] = React.useState<Sort>("recommended");
  const layout = useStoreLayout();
  const actions = useSkillActions((name, installed) =>
    setItems((prev) => (prev ?? []).map((x) => (x.name === name ? withInstalled(x, installed) : x))),
  );

  const matched = (items ?? []).filter((s) =>
    matchesQuery(query, s.name, s.guide?.title, s.guide?.summary, s.guide?.category, ...(s.guide?.examples ?? [])),
  );
  React.useEffect(() => {
    if (items) onCount?.(matched.length);
  }, [items, matched.length, onCount, query]);

  // 絞り込みの数は、ほかの見出しで絞った後の数（選ぶと何件になるかがそのまま分かる）。
  const byCategory = (s: SkillItem) => category === "all" || categoryOf(s) === category;
  const bySource = (s: SkillItem) => source === "all" || sourceOf(s) === source;
  const byState = (s: SkillItem) => state === "all" || skillState(s) === state;
  const filtered = matched.filter((s) => byCategory(s) && bySource(s) && byState(s));
  const sorted =
    sort === "name"
      ? [...filtered].sort((a, b) => titleOf(a).localeCompare(titleOf(b), "ja"))
      : sort === "new"
        ? [...filtered].sort((a, b) => (b.entry?.createdAt ?? "").localeCompare(a.entry?.createdAt ?? ""))
        : filtered;
  const { visible, rest, more } = usePaged(sorted, `${query}|${category}|${source}|${state}|${sort}`);
  if (query && items && matched.length === 0 && onMore) return null;
  const overview = Boolean(onMore);
  const shown = overview ? matched.slice(0, limit) : visible;

  const facets: FacetGroup[] = [
    {
      title: "分類",
      options: facetOptions(matched.filter((s) => bySource(s) && byState(s)), categoryOf, category),
      value: category,
      onChange: setCategory,
    },
    {
      title: "提供元",
      options: facetOptions(matched.filter((s) => byCategory(s) && byState(s)), sourceOf, source),
      value: source,
      onChange: setSource,
    },
    {
      title: "状態",
      options: facetOptions(
        matched.filter((s) => byCategory(s) && bySource(s)),
        skillState,
        state,
        (k) => STATE_FACET_LABEL[k as SkillState] ?? k,
      ),
      value: state,
      onChange: setState,
    },
  ];

  return (
    <KindSection
      id="store-skills"
      title="スキル"
      testId="store-skills"
      overview={overview}
      count={query ? matched.length : undefined}
      onMore={onMore}
      facets={facets}
      total={items ? filtered.length : null}
      sort={<SortSelect value={sort} options={SORTS} onChange={setSort} />}
    >
      {error && !items ? (
        <SectionFailed what="スキル" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : shown.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うスキルはありません。` : "合うスキルはありません。"}</SectionEmpty>
      ) : (
        <>
          {layout !== "current" ? (
            <StoreCollection
              layout={layout}
              label="スキル"
              items={shown.map((s) => ({
                key: s.name,
                href: `/store/skills/${encodeURIComponent(s.name)}`,
                title: titleOf(s),
                meta: s.guide ? `/${s.name} · ${s.guide.category}` : `/${s.name} · 社内 · v${s.entry?.version}`,
                summary: s.guide?.summary,
                thumb: <SkillThumb name={s.name} example={s.guide?.examples[0]} />,
                group: categoryOf(s),
                testId: "store-skill-card",
                action: (
                  <SkillAction
                    s={s}
                    busy={actions.busy === s.name}
                    onInstall={() => void actions.install(s)}
                    onRemove={() => actions.remove(s)}
                  />
                ),
              }))}
            />
          ) : (
          <EntryList label="スキル">
            {shown.map((s, i) => (
              <StoreEntry
                key={s.name}
                href={`/store/skills/${encodeURIComponent(s.name)}`}
                icon={Sparkles}
                season={i}
                testId="store-skill-card"
                title={titleOf(s)}
                aside={
                  <>
                    <span className="font-mono">/{s.name}</span>
                    {s.guide ? ` · ${s.guide.category}` : ` · 社内 · v${s.entry?.version}`}
                  </>
                }
                description={s.guide?.summary ?? null}
                action={
                  <SkillAction
                    s={s}
                    busy={actions.busy === s.name}
                    onInstall={() => void actions.install(s)}
                    onRemove={() => actions.remove(s)}
                  />
                }
              >
                <FirstExample examples={s.guide?.examples ?? []} />
              </StoreEntry>
            ))}
          </EntryList>
          )}
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
      {actions.confirm}
    </KindSection>
  );
}

/// 頼み方の例を 1 つ（コマンドを除いた本文）。例が無ければ出さない。
function FirstExample({ examples }: { examples: string[] }) {
  const body = examples.length > 0 ? splitExample(examples[0]).body : "";
  if (!body) return null;
  return (
    <p className="flex gap-3 text-xs">
      <span className="shrink-0 text-muted-foreground">例</span>
      <span className="min-w-0 truncate text-foreground/80">{body}</span>
    </p>
  );
}
