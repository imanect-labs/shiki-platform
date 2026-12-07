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
import { Loader2 } from "lucide-react";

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
  MediaGrid,
  MediaTile,
  facetOptions,
  type FacetGroup,
  matchesQuery,
  useLoad,
  usePaged,
} from "./store-shared";
import { splitExample } from "./store-format";
import { SkillChatThumb, SkillComposerThumb } from "./store-thumbs";
import { SkillPosterThumb, SkillResultThumb } from "./store-skill-thumbs";
import { useSearchParams } from "next/navigation";

export { splitExample };

export type SkillItem = {
  name: string;
  guide: SkillGuide | null;
  /// 組織のレジストリの最新版（無ければ追加できない）。公式の案内には署名済みの公式版（first_party）だけを結ぶ。
  entry: SkillRegistryEntry | null;
  installed: boolean;
  /// 追加した版（追加していなければ null）。組織の最新版より古ければ更新できる。
  installedVersion: string | null;
  /// 公式の案内と同じ名前で社内に公開されたもの（公式とは別の項目として出し、詳細へは `?source=in_house` で移る）。
  shadowsOfficial?: boolean;
};

/// 一覧の項目の鍵（公式と同じ名前の社内版を公式と分ける）。
export function skillKey(s: SkillItem): string {
  return s.shadowsOfficial ? `in_house:${s.name}` : s.name;
}

/// 詳細のページへの道（公式と同じ名前の社内版は `?source=in_house` で区別する）。
export function skillHref(s: SkillItem): string {
  return `/store/skills/${encodeURIComponent(s.name)}${s.shadowsOfficial ? "?source=in_house" : ""}`;
}

/// 案内・レジストリ・追加済みを 1 つの一覧にする（公式の案内の順 → 社内の名前順）。
///
/// 案内（公式の説明）は名前が同じでも **署名済みの公式版（first_party）にだけ**結ぶ。社内（in_house）の公開は署名が
/// 要らないので、同じ名前で出されたものに公式の説明を付けたり、公式版を置き換えたりしない（公式と見誤って追加させない）。
export function joinSkills(
  guides: SkillGuide[],
  registry: SkillRegistryEntry[],
  installations: SkillInstallation[],
): SkillItem[] {
  const firstParty = new Map<string, SkillRegistryEntry>();
  const inHouseLatest = new Map<string, SkillRegistryEntry>();
  for (const e of registry) {
    if (e.yanked) continue;
    const into = e.trustTier === "first_party" ? firstParty : inHouseLatest;
    const prev = into.get(e.name);
    if (!prev || prev.createdAt < e.createdAt) into.set(e.name, e);
  }
  const installedAt = new Map(installations.map((i) => [i.name, i.registryVersion]));
  const guided = new Set(guides.map((g) => g.name));
  const official = guides.map((g) => ({
    name: g.name,
    guide: g,
    entry: firstParty.get(g.name) ?? null,
    installed: installedAt.has(g.name),
    installedVersion: installedAt.get(g.name) ?? null,
  }));
  // 案内の無い公式版（カタログより新しい公式スキル）も、社内版も、案内なしの項目として名前順に並べる。
  const unguided = [
    ...[...firstParty.values()].filter((e) => !guided.has(e.name)),
    ...inHouseLatest.values(),
  ]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((e) => ({
      name: e.name,
      guide: null,
      entry: e,
      installed: installedAt.has(e.name),
      installedVersion: installedAt.get(e.name) ?? null,
      shadowsOfficial: e.trustTier !== "first_party" && (guided.has(e.name) || firstParty.has(e.name)),
    }));
  return [...official, ...unguided];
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
  // 見本の見比べ中（?pv=result で出来上がり・?pv=poster でポスター・?pv=alt で入力欄の形）。
  const pv = useSearchParams().get("pv");
  const preview = pv === "result" || pv === "poster" ? pv : pv === "alt" ? "composer" : "chat";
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
          <MediaGrid label="スキル">
            {shown.map((s) => (
              <MediaTile
                key={skillKey(s)}
                href={skillHref(s)}
                testId="store-skill-card"
                title={titleOf(s)}
                description={s.guide?.summary ?? null}
                meta={
                  <>
                    <span className="font-mono">/{s.name}</span>
                    {s.guide ? ` · ${s.guide.category}` : ` · 社内 · v${s.entry?.version}`}
                  </>
                }
                action={
                  <SkillAction
                    s={s}
                    busy={actions.busy === s.name}
                    onInstall={() => void actions.install(s)}
                    onRemove={() => actions.remove(s)}
                  />
                }
                media={
                  preview === "result" ? (
                    <SkillResultThumb name={s.name} guide={s.guide} />
                  ) : preview === "poster" ? (
                    <SkillPosterThumb name={s.name} guide={s.guide} />
                  ) : preview === "composer" ? (
                    <SkillComposerThumb name={s.name} guide={s.guide} />
                  ) : (
                    <SkillChatThumb name={s.name} guide={s.guide} />
                  )
                }
              />
            ))}
          </MediaGrid>
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
      {actions.confirm}
    </KindSection>
  );
}
