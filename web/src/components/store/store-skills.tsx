"use client";

/// ストアのスキルの欄（#1482）。罫線の一覧で、題・概要・頼み方の例・提供元と、追加の操作を並べる。押すと詳細のページへ。
/// スキルの一覧（「すべて」の分類・検索なし）は、分類ごとに見出しを付けて分ける。
///
/// - 公式スキル（imanect）: 案内（例・読むもの・外へ送るもの）をストアのカタログから読む。管理者が署名つきで
///   組織に取り込んだ公式スキルは、その時点でみんなのチャットに載る（追加は要らない・#387）。
///   まだ取り込んでいない公式スキルは「未導入」とだけ出す。
/// - 社内で公開したスキル: レジストリにあって案内が無いもの。追加すると自分のカタログに載る（外すのは確かめてから）。

import * as React from "react";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/drive/dialogs";
import { SegmentedControl } from "@/components/ui/segmented-control";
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
  SectionEmpty,
  SectionFailed,
  SectionHead,
  SectionLoading,
  StoreList,
  StoreRow,
  matchesQuery,
  useLoad,
} from "./store-shared";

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
        <span className="text-[12.5px] text-muted-foreground" data-testid="store-skill-installed">
          追加済み
        </span>
        <Button size={size} variant="ghost" onClick={onRemove} aria-label={`「${title}」を外す`}>
          外す
        </Button>
      </>
    );
  }
  return (
    <span
      className="text-[12.5px] text-muted-foreground"
      data-testid={state === "available" ? "store-skill-available" : undefined}
    >
      {SKILL_STATE_LABEL[state]}
    </span>
  );
}

const CATEGORY_ALL = "すべて";

/// 社内で公開したスキル（案内が無い）の分類の呼び名。
const IN_HOUSE = "社内";

/// 頼み方の例を「/コマンド」と本文に分ける（コマンドが無ければ本文だけ）。
export function splitExample(text: string): { command: string | null; body: string } {
  const m = /^(\/[^\s]+)\s*(.*)$/s.exec(text.trim());
  return m ? { command: m[1], body: m[2] } : { command: null, body: text.trim() };
}

/// 頼み方の例を入力欄に打つ文のように見せる（コマンドは等幅）。
export function ExampleText({ text, className }: { text: string; className?: string }) {
  const { command, body } = splitExample(text);
  return (
    <span className={className}>
      {command ? <span className="mr-1.5 font-mono text-[0.92em] font-medium text-foreground">{command}</span> : null}
      {body}
    </span>
  );
}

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
  const [category, setCategory] = React.useState(CATEGORY_ALL);
  const actions = useSkillActions((name, installed) =>
    setItems((prev) => (prev ?? []).map((x) => (x.name === name ? withInstalled(x, installed) : x))),
  );

  const categories = React.useMemo(() => {
    const seen = new Set<string>();
    for (const s of items ?? []) seen.add(s.guide?.category ?? IN_HOUSE);
    return [CATEGORY_ALL, ...seen].map((c) => ({ value: c, label: c }));
  }, [items]);

  const matched = (items ?? []).filter((s) =>
    matchesQuery(query, s.name, s.guide?.title, s.guide?.summary, ...(s.guide?.examples ?? [])),
  );
  React.useEffect(() => {
    if (items) onCount?.(matched.length);
  }, [items, matched.length, onCount, query]);
  if (query && items && matched.length === 0 && onMore) return null;
  const shown = matched.filter((s) => category === CATEGORY_ALL || (s.guide?.category ?? IN_HOUSE) === category);
  const visible = limit ? shown.slice(0, limit) : shown;
  // 分類ごとの見出しは、そのページで全部を並べるときだけ（「すべて」の欄の先頭だけ・検索中・分類で絞ったときは 1 列）。
  const grouped = !limit && !query && category === CATEGORY_ALL;
  const groups: { name: string; items: SkillItem[] }[] = [];
  for (const s of visible) {
    const name = s.guide?.category ?? IN_HOUSE;
    const g = groups.find((x) => x.name === name);
    if (g) g.items.push(s);
    else groups.push({ name, items: [s] });
  }
  const row = (s: SkillItem) => (
    <StoreRow
      key={s.name}
      href={`/store/skills/${encodeURIComponent(s.name)}`}
      title={s.guide?.title ?? s.name}
      description={s.guide?.summary}
      testId="store-skill-card"
      detail={
        s.guide?.examples[0] ? (
          <ExampleText
            text={s.guide.examples[0]}
            className="block truncate border-l-2 pl-2.5 text-[12.5px] leading-5 text-muted-foreground"
          />
        ) : null
      }
      facts={
        <>
          {grouped || !s.guide?.category ? null : <span>{s.guide.category}</span>}
          <span>{s.guide ? "公式" : IN_HOUSE}</span>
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
    />
  );

  return (
    <section aria-labelledby="store-skills" data-testid="store-skills">
      <SectionHead id="store-skills" title="スキル" count={query ? matched.length : undefined} onMore={onMore}>
        {onMore || categories.length <= 2 ? null : (
          <SegmentedControl
            size="sm"
            aria-label="分類"
            options={categories}
            value={category}
            onValueChange={setCategory}
          />
        )}
      </SectionHead>
      {error && !items ? (
        <SectionFailed what="スキル" onRetry={reload} />
      ) : items === null ? (
        <SectionLoading />
      ) : visible.length === 0 ? (
        <SectionEmpty>{query ? `「${query}」に合うスキルはありません。` : "スキルはありません。"}</SectionEmpty>
      ) : grouped ? (
        <div className="flex flex-col gap-8">
          {groups.map((g) => (
            <div key={g.name} className="md:grid md:grid-cols-[6rem_minmax(0,1fr)] md:gap-6">
              <h3 className="mb-2 flex items-baseline gap-2 text-[13px] font-medium md:sticky md:top-4 md:mb-0 md:flex-col md:gap-0.5 md:self-start md:pt-4">
                {g.name}
                <span className="text-[12px] font-normal tabular-nums text-muted-foreground">{g.items.length}</span>
              </h3>
              <StoreList label={`スキル（${g.name}）`}>{g.items.map(row)}</StoreList>
            </div>
          ))}
        </div>
      ) : (
        <StoreList label="スキル">{visible.map(row)}</StoreList>
      )}
      {actions.confirm}
    </section>
  );
}
