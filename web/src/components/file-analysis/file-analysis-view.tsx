"use client";

/// ファイルの「解析の結果」画面（#44）。
///
/// 文書が検索のためにどう区切られたか（区切り・見出しの文脈・ページ・本文）と、解析の出来
/// （表の構造が失われた・文字が取れないページがある など）を、文書を読める本人が確かめる。
/// 誤った回答の原因が「解析で壊れた」ことにあるかを、利用者自身が見分けられるようにする。
///
/// 索引は最新の版だけを持つので、表示するのは最新の版。チャンクは窓で読み足す（全件取らない）。
import * as React from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronRight,
  FileQuestion,
  FileWarning,
  Hourglass,
  Loader2,
  RefreshCw,
  ScanText,
} from "lucide-react";

import { useEditorBack, EditorUnavailable } from "@/components/shell/editor-loading";
import { usePageChrome } from "@/components/shell/page-header-context";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { toast } from "@/components/ui/use-toast";
import { useInfiniteSentinel } from "@/hooks/use-infinite-list";
import {
  getNode,
  getVersionChunks,
  StorageApiError,
  type DocChunk,
  type DocChunksPage,
  type NodeResponse,
} from "@/lib/storage";
import { cn } from "@/lib/utils";

import { CHUNK_KIND_LABEL, scalarLength, signalText } from "./quality-text";

/// 読めなくなった（共有の解除・削除）。取得済みの本文も画面から消す。
function lostAccess(e: unknown): boolean {
  return e instanceof StorageApiError && (e.status === 403 || e.status === 404);
}

/// 1 回に読む区切りの数。
const PAGE_SIZE = 50;

type Loaded = {
  node: NodeResponse;
  version: number;
  chunks: DocChunk[];
  nextFrom: number | null;
  quality: DocChunksPage["quality"];
  skipped: DocChunksPage["skipped"];
};

type State =
  | { phase: "loading" }
  | { phase: "unavailable" }
  | { phase: "error"; disabled: boolean; message: string }
  | { phase: "ready"; data: Loaded };

export function FileAnalysisView({ id }: { id: string }) {
  const [state, setState] = React.useState<State>({ phase: "loading" });
  const [reloadKey, setReloadKey] = React.useState(0);
  const [loadingMore, setLoadingMore] = React.useState(false);
  const [moreFailed, setMoreFailed] = React.useState(false);
  // 追加取得の排他。番兵と「続きを読み込む」が同時に走っても、同じ窓を二重に足さない
  //（loadingMore は描画後にしか反映されないので、同じ tick の 2 回目を止められない）。
  const loadingMoreRef = React.useRef(false);
  const [showContext, setShowContext] = React.useState(false);
  const back = useEditorBack();

  React.useEffect(() => {
    let active = true;
    setState({ phase: "loading" });
    setMoreFailed(false);
    (async () => {
      let node: NodeResponse;
      try {
        node = await getNode(id);
      } catch (e) {
        if (!active) return;
        // 読めない（403・404）ときだけ「開けません」。通信障害・5xx は再試行できるエラーにする。
        if (lostAccess(e)) setState({ phase: "unavailable" });
        else
          setState({
            phase: "error",
            disabled: false,
            message: e instanceof Error ? e.message : String(e),
          });
        return;
      }
      try {
        const page = await getVersionChunks(node.id, node.version, { from: 0, limit: PAGE_SIZE });
        if (!active) return;
        setState({
          phase: "ready",
          data: {
            node,
            version: node.version,
            chunks: page.chunks,
            nextFrom: page.next_from ?? null,
            quality: page.quality ?? null,
            skipped: page.skipped ?? null,
          },
        });
      } catch (e) {
        if (!active) return;
        if (lostAccess(e)) {
          setState({ phase: "unavailable" });
        } else {
          setState({
            phase: "error",
            disabled: e instanceof StorageApiError && e.status === 503,
            message: e instanceof Error ? e.message : String(e),
          });
        }
      }
    })();
    return () => {
      active = false;
    };
  }, [id, reloadKey]);

  const data = state.phase === "ready" ? state.data : null;
  const reload = React.useCallback(() => setReloadKey((k) => k + 1), []);

  usePageChrome(
    () => ({
      title: data?.node.name ?? "解析の結果",
      subtitle: data ? "解析の結果" : undefined,
      menuTitle: data?.node.name,
      back,
    }),
    [back, data?.node.name],
  );

  const loadMore = React.useCallback(async () => {
    if (!data || data.nextFrom == null || loadingMoreRef.current) return;
    loadingMoreRef.current = true;
    const from = data.nextFrom;
    setLoadingMore(true);
    setMoreFailed(false);
    try {
      const page = await getVersionChunks(data.node.id, data.version, { from, limit: PAGE_SIZE });
      setState((cur) =>
        // 窓の先頭が変わっていれば（別の取得が先に足した）捨てる。
        cur.phase === "ready" && cur.data.node.id === data.node.id && cur.data.nextFrom === from
          ? {
              phase: "ready",
              data: { ...cur.data, chunks: [...cur.data.chunks, ...page.chunks], nextFrom: page.next_from ?? null },
            }
          : cur,
      );
    } catch (e) {
      if (lostAccess(e)) setState({ phase: "unavailable" });
      else setMoreFailed(true);
    } finally {
      loadingMoreRef.current = false;
      setLoadingMore(false);
    }
  }, [data]);

  /// 20,000 文字で切れた本文の続きを読み、そのチャンクの本文に継ぎ足す。
  // 本文の続きを読んでいる ordinal（表示の切替で項目が作り直されても二重に読まない）。
  const readingRestRef = React.useRef(new Set<number>());
  const readRest = React.useCallback(
    async (chunk: DocChunk) => {
      if (!data || readingRestRef.current.has(chunk.ordinal)) return;
      readingRestRef.current.add(chunk.ordinal);
      const offset = chunk.content_offset + scalarLength(chunk.content);
      try {
        const page = await getVersionChunks(data.node.id, data.version, {
          from: chunk.ordinal,
          limit: 1,
          content_offset: offset,
        });
        const rest = page.chunks[0];
        if (!rest || rest.ordinal !== chunk.ordinal) return;
        setState((cur) =>
          cur.phase === "ready"
            ? {
                phase: "ready",
                data: {
                  ...cur.data,
                  // 足すのは、いまの本文の終わりが読み始めた位置と一致するときだけ（同じ続きを二重に足さない）。
                  chunks: cur.data.chunks.map((c) =>
                    c.ordinal === chunk.ordinal && c.content_offset + scalarLength(c.content) === offset
                      ? { ...c, content: c.content + rest.content, content_truncated: rest.content_truncated }
                      : c,
                  ),
                },
              }
            : cur,
        );
      } catch (e) {
        if (lostAccess(e)) {
          setState({ phase: "unavailable" });
          return;
        }
        toast({
          variant: "destructive",
          title: "本文の続きを読み込めませんでした",
          description: e instanceof Error ? e.message : undefined,
        });
      } finally {
        readingRestRef.current.delete(chunk.ordinal);
      }
    },
    [data],
  );

  const visible = React.useMemo(
    () => (data ? data.chunks.filter((c) => showContext || c.kind !== "parent") : []),
    [data, showContext],
  );
  const sentinelRef = useInfiniteSentinel(
    () => void loadMore(),
    !!data && data.nextFrom != null && !loadingMore && !moreFailed,
    data?.chunks.length,
  );

  if (state.phase === "loading") return <AnalysisSkeleton />;
  if (state.phase === "unavailable") {
    return (
      <EditorUnavailable
        icon={FileWarning}
        title="このファイルの解析の結果は開けません"
        description="ファイルが存在しないか、開く権限がありません。"
      />
    );
  }
  if (state.phase === "error") {
    return (
      <EditorUnavailable
        icon={FileWarning}
        title={state.disabled ? "文書の検索が無効になっています" : "解析の結果を読み込めませんでした"}
        description={
          state.disabled
            ? "この環境では文書の解析と検索が有効になっていないため、結果を表示できません。管理者に確認してください。"
            : state.message
        }
        actions={
          state.disabled ? undefined : (
            <Button onClick={reload} data-testid="analysis-retry">
              <RefreshCw aria-hidden />
              再試行
            </Button>
          )
        }
      />
    );
  }

  const { node, chunks, quality, skipped } = state.data;
  const hasParents = chunks.some((c) => c.kind === "parent");
  return (
    <div data-testid="file-analysis">
      <div className="mx-auto w-full max-w-3xl px-4 pb-24 pt-2 md:pt-6">
        <div className="mb-5 md:hidden">
          <p className="text-xs text-muted-foreground">解析の結果</p>
          <h1 className="break-words text-xl font-bold leading-snug tracking-tight [overflow-wrap:anywhere]">
            {node.name}
          </h1>
        </div>

        {chunks.length === 0 ? (
          <>
            {quality && quality.signals.length > 0 ? (
              <div className="mb-6">
                <QualitySection quality={quality} />
              </div>
            ) : null}
            <NoChunks skipped={skipped} parsed={quality != null} onReload={reload} />
          </>
        ) : (
          <>
            <p className="mb-5 text-sm text-muted-foreground">
              検索と AI の回答は、この文書を下の区切りごとに読んでいます。回答がおかしいときは、該当する箇所の区切り方や、表・見出しが崩れていないかを確かめてください。
            </p>
            <QualitySection quality={quality} />
            <section aria-labelledby="chunks-heading" className="mt-8">
              <div className="mb-3 flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
                <h2 id="chunks-heading" className="text-base font-semibold">
                  区切りの一覧
                </h2>
                {hasParents ? (
                  <label className="flex cursor-pointer items-center gap-2 text-sm text-muted-foreground">
                    <Switch
                      checked={showContext}
                      onCheckedChange={setShowContext}
                      data-testid="analysis-show-context"
                    />
                    前後の文脈用のまとまりも表示
                  </label>
                ) : null}
              </div>
              <ol className="flex flex-col gap-3" data-testid="chunk-list">
                {visible.map((c, i) => (
                  <ChunkItem key={c.id} chunk={c} position={i + 1} onReadRest={readRest} />
                ))}
              </ol>
              {state.data.nextFrom != null ? (
                <div ref={sentinelRef} className="mt-4 flex justify-center">
                  <Button variant="outline" onClick={() => void loadMore()} disabled={loadingMore}>
                    {loadingMore ? <Loader2 className="animate-spin" aria-hidden /> : null}
                    {moreFailed ? "読み込めませんでした。もう一度読み込む" : "続きを読み込む"}
                  </Button>
                </div>
              ) : (
                <p className="mt-4 text-center text-xs text-muted-foreground">最後の区切りまで表示しました</p>
              )}
            </section>
          </>
        )}
      </div>
    </div>
  );
}

function QualitySection({ quality }: { quality: DocChunksPage["quality"] }) {
  const metrics = quality?.metrics ?? null;
  const parse = metrics?.parse ?? null;
  const stats: { label: string; value: string }[] = [];
  if (parse && parse.page_count > 0)
    stats.push({ label: "文字が取れたページ", value: `${parse.pages_with_text} / ${parse.page_count}` });
  if (parse) stats.push({ label: "表", value: `${parse.table_count} 個` });
  if (parse) stats.push({ label: "見出し", value: `${parse.heading_count} 個` });
  if (metrics) stats.push({ label: "検索の区切り", value: `${metrics.chunks.count + metrics.chunks.table_count} 個` });

  return (
    <section aria-labelledby="quality-heading" data-testid="analysis-quality">
      <h2 id="quality-heading" className="mb-3 text-base font-semibold">
        解析の出来
      </h2>
      {quality == null ? (
        <p className="rounded-xl border border-border px-4 py-3 text-sm text-muted-foreground">
          この版は、解析の出来を記録する前に取り込まれました。新しい版を上げると記録されます。
        </p>
      ) : quality.signals.length === 0 ? (
        <p
          className="flex items-start gap-2 rounded-xl border border-border px-4 py-3 text-sm"
          data-testid="analysis-quality-ok"
        >
          <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-[oklch(0.55_0.12_150)]" aria-hidden />
          気になる点は見つかりませんでした。
        </p>
      ) : (
        <ul className="flex flex-col gap-2" data-testid="analysis-warnings">
          {quality.signals.map((s) => {
            const t = signalText(s, metrics);
            return (
              <li
                key={s}
                data-signal={s}
                className="flex items-start gap-3 rounded-xl border border-[oklch(0.85_0.08_80)] bg-[oklch(0.97_0.03_85)] px-4 py-3 dark:border-[oklch(0.4_0.06_80)] dark:bg-[oklch(0.25_0.03_80)]"
              >
                <AlertTriangle
                  className="mt-0.5 size-4 shrink-0 text-[oklch(0.55_0.13_70)] dark:text-[oklch(0.8_0.1_85)]"
                  aria-hidden
                />
                <div className="min-w-0">
                  <p className="text-sm font-medium">{t.title}</p>
                  <p className="mt-0.5 text-sm text-muted-foreground">{t.detail}</p>
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {stats.length > 0 ? (
        <dl className="mt-3 flex flex-wrap gap-2">
          {stats.map((s) => (
            <div key={s.label} className="min-w-[6.5rem] flex-1 rounded-lg bg-muted/60 px-3 py-2">
              <dt className="text-xs text-muted-foreground">{s.label}</dt>
              <dd className="text-sm font-semibold tabular-nums">{s.value}</dd>
            </div>
          ))}
        </dl>
      ) : null}
    </section>
  );
}

/// 長い本文はこの文字数を超えたら畳む。
const COLLAPSE_CHARS = 600;

function ChunkItem({
  chunk,
  position,
  onReadRest,
}: {
  chunk: DocChunk;
  /// 表示中の一覧での番号（文脈用のまとまりを隠すと ordinal が飛ぶため、見えている順で数える）。
  position: number;
  onReadRest: (c: DocChunk) => Promise<void>;
}) {
  const [expanded, setExpanded] = React.useState(false);
  const [reading, setReading] = React.useState(false);
  const long = chunk.content.length > COLLAPSE_CHARS;
  const isTable = chunk.kind === "table";
  const bodyId = `chunk-body-${chunk.ordinal}`;
  return (
    <li
      className={cn(
        "rounded-xl border border-border bg-card px-4 py-3",
        chunk.kind === "parent" && "border-dashed bg-transparent",
      )}
      data-testid="chunk-item"
      data-kind={chunk.kind}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
        <span className="tabular-nums">{position}</span>
        <Badge variant={isTable ? "warning" : chunk.kind === "parent" ? "outline" : "muted"}>
          {CHUNK_KIND_LABEL[chunk.kind]}
        </Badge>
        {chunk.page != null ? <span>{chunk.page} ページ</span> : null}
        <span className="tabular-nums">{chunk.char_count.toLocaleString()} 文字</span>
      </div>
      {chunk.heading_path.length > 0 ? (
        <p className="mt-1.5 flex flex-wrap items-center gap-x-1 text-xs font-medium text-foreground/80" data-testid="chunk-headings">
          {chunk.heading_path.map((h, i) => (
            <React.Fragment key={i}>
              {i > 0 ? <ChevronRight className="size-3 text-muted-foreground" aria-label="の下の" /> : null}
              <span className="break-words [overflow-wrap:anywhere]">{h}</span>
            </React.Fragment>
          ))}
        </p>
      ) : null}
      <div
        id={bodyId}
        className={cn(
          "mt-2 text-sm leading-relaxed",
          isTable
            ? "overflow-x-auto whitespace-pre rounded-md bg-muted/50 p-2 font-mono text-xs"
            : "whitespace-pre-wrap break-words [overflow-wrap:anywhere]",
          long && !expanded && "max-h-48 overflow-y-hidden [mask-image:linear-gradient(to_bottom,black_70%,transparent)]",
        )}
      >
        {chunk.content}
      </div>
      {long || chunk.content_truncated ? (
        <div className="mt-2 flex flex-wrap gap-2">
          {long ? (
            <Button variant="ghost" size="sm" aria-expanded={expanded} aria-controls={bodyId} onClick={() => setExpanded((v) => !v)}>
              {expanded ? "畳む" : "全文を表示"}
            </Button>
          ) : null}
          {chunk.content_truncated && (expanded || !long) ? (
            <Button
              variant="ghost"
              size="sm"
              disabled={reading}
              onClick={async () => {
                setReading(true);
                await onReadRest(chunk);
                setReading(false);
              }}
            >
              {reading ? <Loader2 className="animate-spin" aria-hidden /> : null}
              本文の続きを読み込む
            </Button>
          ) : null}
        </div>
      ) : null}
    </li>
  );
}

function NoChunks({
  skipped,
  parsed,
  onReload,
}: {
  skipped: DocChunksPage["skipped"];
  parsed: boolean;
  onReload: () => void;
}) {
  if (skipped === "unsupported_type") {
    return (
      <EmptyState
        icon={FileQuestion}
        title="この形式のファイルは解析の対象外です"
        description="PDF・Word・PowerPoint・Excel・テキスト・Markdown・HTML・CSV などの文書を解析し、検索に入れます。画像や動画などは検索に入りません。"
        data-testid="analysis-empty-unsupported"
      />
    );
  }
  if (skipped === "too_large") {
    return (
      <EmptyState
        icon={FileQuestion}
        title="ファイルが大きすぎるため解析していません"
        description="解析できる大きさの上限を超えています。分割して上げると検索に入ります。"
        data-testid="analysis-empty-too-large"
      />
    );
  }
  if (parsed) {
    return (
      <EmptyState
        icon={ScanText}
        title="本文を取り出せませんでした"
        description="解析は終わりましたが、検索に入れる文字が見つかりませんでした。画像だけの文書やパスワード付きの文書では、こうなることがあります。"
        data-testid="analysis-empty-no-text"
      />
    );
  }
  return (
    <EmptyState
      icon={Hourglass}
      title="まだ解析が終わっていません"
      description="ファイルを上げてから検索に入るまで、少し時間がかかります。しばらくしてから読み込み直してください。"
      data-testid="analysis-empty-pending"
      action={
        <Button variant="outline" onClick={onReload} data-testid="analysis-reload">
          <RefreshCw aria-hidden />
          読み込み直す
        </Button>
      }
    />
  );
}

function AnalysisSkeleton() {
  return (
    <div aria-busy role="status" data-testid="analysis-loading">
      <span className="sr-only">解析の結果を読み込んでいます</span>
      <div className="mx-auto w-full max-w-3xl px-4 pt-2 md:pt-6">
        <Skeleton className="mb-5 h-10 w-full" />
        <Skeleton className="mb-3 h-5 w-24" />
        <Skeleton className="h-16 w-full rounded-xl" />
        <Skeleton className="mb-3 mt-8 h-5 w-28" />
        {Array.from({ length: 4 }, (_, i) => (
          <Skeleton key={i} className="mb-3 h-24 w-full rounded-xl" />
        ))}
      </div>
    </div>
  );
}
