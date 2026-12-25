// ```ui ブロック（Yui・#530）を図にして描く。チャットの回答の Markdown の中に置かれる。
// 解析・描画は @imanect/yui に任せる（文字と数値だけを描き、HTML・URL・スクリプトを持たない）。
// 生成途中のブロックは、呼び出し側が確定した行だけを渡す（書きかけの値は描かない）。
"use client";

import * as React from "react";
import { AppWindow, BarChart3, Check, Copy, Download, FileSpreadsheet, FileText, Loader2, Table2 } from "lucide-react";
import { isEmpty, parseBlock, toText, type Kind, type MapFigure } from "@imanect/yui";
import { copyFigure, downloadFigure } from "@imanect/yui/export";
import { YuiFigure } from "@imanect/yui/react";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import Link from "next/link";

import { DrivePicker } from "@/components/chat/drive-picker";
import { BasemapMap } from "@/components/map/basemap-map";
import { useOfficeTarget } from "@/components/office/office-target";
import { toast } from "@/components/ui/use-toast";
import { ChartInsertError, figureToChartInsert, insertChart, officeTargetKind } from "@/lib/office/chart-insert";
import { cn } from "@/lib/utils";
import { figureDropNote } from "@/lib/yui-map-dropped";
import { CodeBlock } from "./code-block";
import { useYuiActions } from "./yui-actions";
import { WorkflowPickDialog, type WorkflowPickTarget } from "./workflow-pick-dialog";
import { YuiRunList } from "./yui-run-result";

/// SVG ではなく HTML の部品で描く種類（@imanect/yui/react の YuiFigure と同じ分け方）。
const HTML_KINDS: ReadonlySet<Kind> = new Set(["app", "ask", "plan", "calc"]);

/// 図を本文の左端に揃えるための className。SVG の図は内側の余白（幅 400px 未満は 12px、それ以上は 16px）
/// だけ外へ広げる。HTML で描く図（入力・ボタンを持つ種類）は余白を持たないので広げない
/// （広げるとスマホで画面の端からはみ出す）。ノートの図も同じ揃え方にする。
export function figureBleed(kind: Kind): string | undefined {
  return HTML_KINDS.has(kind) ? undefined : "-mx-3 sm:-mx-4";
}

/// 地図（map）は背景地図を重ねて描く（地図データが無ければ Yui の背景なしの図に戻る・design.md §4.7）。
function renderBasemap(figure: MapFigure) {
  return <BasemapMap figure={figure} fallbackClassName={figureBleed("map")} />;
}

/// app の図の、選択肢の多い choice（select で描かれる）を欄の見出しと結び付ける（BUG-297）。
///
/// `@imanect/yui` 0.10.1 は choice の見出しを `{id}-l` の span に置き、select に aria-labelledby を付けない
/// （読み上げの名前が無い。2 択のボタンや数の欄の group は付けている）。誤りの文（`{id}-e`）とも結び付けない。
/// y-ui で直るまで、図の中の select に見出しと誤りの文の id を足す。React は yui が書かない属性を消さないので、
/// 描き直しで select が作り直されたときだけ付け直す。
function useYuiSelectLabels(root: React.RefObject<HTMLElement | null>, active: boolean) {
  React.useEffect(() => {
    const el = root.current;
    if (!active || !el) return;
    const link = () => {
      for (const select of el.querySelectorAll<HTMLSelectElement>('[data-yui="app"] [data-field="choice"] select[id]')) {
        const label = `${select.id}-l`;
        if (!select.hasAttribute("aria-labelledby") && document.getElementById(label)) {
          select.setAttribute("aria-labelledby", label);
        }
        const error = `${select.id}-e`;
        if (document.getElementById(error)) {
          if (select.getAttribute("aria-describedby") !== error) select.setAttribute("aria-describedby", error);
        } else if (select.hasAttribute("aria-describedby")) {
          select.removeAttribute("aria-describedby");
        }
      }
    };
    link();
    if (typeof MutationObserver === "undefined") return;
    // 部品の出し入れ（その他の欄・誤りの文・描き直し）だけを見る（属性の変更は見ないので、ここでの書き換えで回らない）。
    const observer = new MutationObserver(link);
    observer.observe(el, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [root, active]);
}

/// 生成中の本文はトークンごとに再描画されるので、props が変わらない限り描き直さない
/// （確定済みの図・書きかけの行しか変わっていない図の解析とレイアウトを繰り返さない）。
export const UiFigure = React.memo(function UiFigure({
  source,
  raw,
  complete,
  closed,
  truncated,
  kind,
  lang,
  renderTable,
  actions,
}: {
  /// 図の記述（確定した行だけ。complete なら全体）。
  source: string;
  /// ブロックが書き終わっているか（フェンスが閉じた・生成完了）。
  complete: boolean;
  /// フェンスが閉じ行で閉じているか（省略時は complete と同じ）。閉じていないブロックはサーバーが
  /// 操作の対象にしないので、ボタンを押せなくする。
  closed?: boolean;
  /// 生成が途中で終わり（停止・閉じ忘れ）、書きかけの最終行を落としたか。
  truncated?: boolean;
  /// 図にできないときにそのまま見せる記述（書きかけの最終行も含む全体）。省略時は source。
  raw?: string;
  /// フェンスの情報文字列で指定された種類（```ui:bar）。
  kind?: Kind;
  /// 図にできないときに表示するコードブロックの言語名。
  lang?: string;
  /// 「表で表示」の中身（テキスト化した Markdown）を描く。
  renderTable: (markdown: string) => React.ReactNode;
  /// 図の操作欄の末尾に足すボタン（ノートの「ソース」切り替えなど）。
  actions?: React.ReactNode;
}) {
  const result = React.useMemo(
    () => parseBlock(source, kind ? { final: complete, kind } : { final: complete }),
    [source, complete, kind],
  );
  const figure = result.figure;
  // 書き終わっても描けない（種類が分からない・データが 1 件も無い）ときは、記述をそのまま見せる。
  const failed = complete && (!figure || result.diagnostics.some((d) => d.severity === "error"));
  const text = React.useMemo(() => (figure && !failed ? toText(figure) : ""), [figure, failed]);
  // 描けなかった行の文。上限を超えた地図は数え直しがあるので、書き終わってから 1 度だけ作る。
  const dropNote = React.useMemo(
    () => (complete && figure && !failed ? figureDropNote(source, figure, result.diagnostics) : null),
    [complete, figure, failed, source, result.diagnostics],
  );
  const [asTable, setAsTable] = React.useState(false);
  const [copied, setCopied] = React.useState(false);
  // 操作を持つ図（app・ask・plan）のボタン。確定した回答の中でだけ押せる（#604）。
  const actions_ = useYuiActions(failed ? null : figure, source, complete, closed ?? complete);
  // 実行先を選んでいるボタン（解決できなかったワークフローのボタン・shiki-test#110）。
  const [pickingWorkflow, setPickingWorkflow] = React.useState<WorkflowPickTarget | null>(null);
  // 棒・折れ線・円の図は、Excel・Word へグラフとして入れられる（#731）。Office の画面のチャットでは
  // 開いている文書へ、それ以外（通常のチャット・ノート）ではドライブから選んだ文書へ入れる。
  const office = useOfficeTarget();
  const chart = React.useMemo(
    () => (complete && figure && !failed ? figureToChartInsert(figure) : null),
    [complete, figure, failed],
  );
  const [inserting, setInserting] = React.useState(false);
  const [picking, setPicking] = React.useState(false);
  const frame = React.useRef<HTMLElement>(null);
  useYuiSelectLabels(frame, !failed && figure != null && !isEmpty(figure) && figure.kind === "app" && !asTable);

  if (failed) {
    return (
      <div data-testid="ui-figure-fallback">
        <CodeBlock code={(raw ?? source).replace(/\n$/, "")} lang={lang} />
        <p className="-mt-1.5 mb-3 text-[11px] text-muted-foreground">
          図にできなかったため、記述をそのまま表示しています。
        </p>
      </div>
    );
  }
  if (!figure || isEmpty(figure)) {
    // 生成中で、まだ描ける行が届いていない。見出しだけの空の図は出さない。
    return (
      <div
        className="my-3 flex h-24 items-center justify-center rounded-xl border border-dashed border-border bg-secondary/30 text-xs text-muted-foreground"
        data-testid="ui-figure-pending"
      >
        図を作成しています…
      </div>
    );
  }

  const note = complete
    ? [
        truncated ? "生成が途中で終わったため、最後の行は表示していません" : null,
        dropNote,
      ]
        .filter(Boolean)
        .join("。")
    : null;
  const copy = async () => {
    try {
      // 画像（PNG）・画像と表の HTML・表と箇条書きのテキスト・Yui のソースを一度に入れる。
      // 貼り付け先が形式を選ぶ（Word やメールは画像、Slack やエディタは表）。画像を書けない
      // 環境では、テキストだけが入る。
      await copyFigure(figure);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      /* クリップボード不可は無視 */
    }
  };
  const insert = async (fileId: string, kind: "sheet" | "doc", name?: string) => {
    if (!chart || inserting) return;
    setInserting(true);
    try {
      const r = await insertChart(fileId, chart);
      const where = r.sheet
        ? `シート「${r.sheet}」に表とグラフを置きました`
        : "文書の末尾にグラフを入れました";
      const open = office ? null : (
        <Link href={`/office/${fileId}`} className="underline underline-offset-2">
          {kind === "sheet" ? "Excel を開く" : "Word を開く"}
        </Link>
      );
      if (r.save === "failed") {
        // 誰も開いていない文書では、保存できなかった編集は残らない。
        toast({
          variant: "destructive",
          title: "グラフを入れましたが、保存できませんでした",
          description: office
            ? "文書の保存ボタンから保存してください"
            : "誰も開いていない文書には残りません。時間をおいてもう一度試してください",
        });
        return;
      }
      toast({
        title: name ? `「${name}」にグラフを入れました` : "グラフを入れました",
        // 開いていない文書へ入れたときは、その文書を開けるようにする。
        description: (
          <>
            {where}
            {r.save === "unverified" ? "（保存は確認中です）" : ""}
            {open ? <>。 {open}</> : null}
          </>
        ),
      });
    } catch (e) {
      toast({
        variant: "destructive",
        title: "グラフを入れられませんでした",
        description: e instanceof ChartInsertError ? e.message : "時間をおいてもう一度試してください",
      });
    } finally {
      setInserting(false);
    }
  };
  // 書き出す図は明るい配色で色を焼き込む（画面がダークでも、文書に貼る前提の見た目にする）。
  const save = (format: "png" | "svg") => {
    void downloadFigure(figure, format).catch(() => {
      /* 保存できない環境は無視 */
    });
  };

  return (
    <figure
      ref={frame}
      className="my-3 min-w-0"
      data-testid="ui-figure"
      data-ui-kind={figure.kind}
      // 図のボタンが押されたら、前に起動したときの図の下の文を消す（図の中の文と同じく、次に押すまで出す）。
      onClickCapture={
        actions_?.onFigureButton
          ? (e) => {
              if ((e.target as Element).closest?.('[data-yui="app"] button')) actions_.onFigureButton?.();
            }
          : undefined
      }
    >
      {asTable ? (
        <div className="text-[14px]">{renderTable(text)}</div>
      ) : (
        <YuiFigure
          // 起動できたら描き直して入力を空にする（GAP-151）。
          key={actions_?.formKey ?? 0}
          figure={figure}
          className={figureBleed(figure.kind)}
          // 生成中は地点が増えるたびに地図を作り直さないよう、書き終わってから背景地図を重ねる。
          {...(complete ? { renderMap: renderBasemap } : {})}
          {...(actions_?.onAction ? { onAction: actions_.onAction } : {})}
          {...(actions_?.actionDisabledReason ? { actionDisabledReason: actions_.actionDisabledReason } : {})}
          {...(actions_?.invokedActions ? { invokedActions: actions_.invokedActions } : {})}
        />
      )}
      {actions_?.blockedNotes?.length ? (
        <ul className="mt-1 space-y-0.5 text-xs text-amber-700 dark:text-amber-400" data-testid="ui-figure-blocked">
          {actions_.blockedNotes.map((n, i) => (
            <li key={i} className="[overflow-wrap:anywhere]">
              「{n.label}」はいまは使えません。{n.reason}
              {n.pick && actions_.bindWorkflow ? (
                <button
                  type="button"
                  className="ml-1 rounded font-medium text-primary underline underline-offset-2 hover:no-underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  onClick={() => n.pick && setPickingWorkflow({ actionId: n.pick.actionId, label: n.label, name: n.pick.name })}
                >
                  実行先を選ぶ
                </button>
              ) : null}
            </li>
          ))}
          {actions_.blockedHint ? <li className="text-muted-foreground">{actions_.blockedHint}</li> : null}
        </ul>
      ) : null}
      {actions_?.bindWorkflow ? (
        <WorkflowPickDialog
          target={pickingWorkflow}
          onOpenChange={(open) => !open && setPickingWorkflow(null)}
          onPick={actions_.bindWorkflow}
        />
      ) : null}
      {actions_?.sentNote ? (
        // 文があるときだけ置く（図の中の状態の欄と並ぶので、空の欄を増やさない）。結果の読み上げは記録の一覧が受け持つ。
        <p role="status" className="mt-2 text-[13px] text-foreground/80 [overflow-wrap:anywhere]" data-testid="yui-sent-note">
          ✓ {actions_.sentNote}
        </p>
      ) : null}
      {actions_ ? <YuiRunList runs={actions_.runs} follow={actions_.follow} /> : null}
      <figcaption
        // 狭い幅（スマホ）に収まらないときはボタンごとに次の行へ送る（ボタンの文字の途中では折り返さない）。
        className="mt-1 flex flex-wrap items-center justify-end gap-1 text-[11px] text-muted-foreground"
      >
        {note ? <span className="mr-auto">{note}</span> : null}
        {actions_?.saveAsApp ? (
          <ToolbarButton onClick={actions_.saveAsApp} label="アプリとして保存">
            <AppWindow className="size-3.5" />
            アプリとして保存
          </ToolbarButton>
        ) : null}
        {complete ? (
          <>
            <ToolbarButton onClick={() => setAsTable((v) => !v)} pressed={asTable}>
              {asTable ? <BarChart3 className="size-3.5" /> : <Table2 className="size-3.5" />}
              {asTable ? "図で表示" : "表で表示"}
            </ToolbarButton>
            <ToolbarButton onClick={copy} label="図を画像と表としてコピー">
              {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
              {copied ? "コピー済み" : "コピー"}
            </ToolbarButton>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <ToolbarButton label="図を画像で保存">
                  <Download className="size-3.5" />
                  保存
                </ToolbarButton>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="min-w-[9rem]">
                <DropdownMenuItem onSelect={() => save("png")}>PNG で保存</DropdownMenuItem>
                <DropdownMenuItem onSelect={() => save("svg")}>SVG で保存</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
            {chart ? (
              <ToolbarButton
                onClick={() => (office ? void insert(office.fileId, office.kind) : setPicking(true))}
                disabled={inserting}
                // 見えている文字をそのまま読ませ、補足はツールチップにする（aria-label で上書きしない）。
                title={
                  !office
                    ? "ドライブの Excel・Word を選んで、グラフを入れる"
                    : office.kind === "sheet"
                      ? "開いている Excel に、表とグラフを入れる"
                      : "開いている Word の末尾に、グラフを入れる"
                }
                data-testid="ui-figure-insert"
                className="disabled:opacity-60"
              >
                {inserting ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : office?.kind === "doc" ? (
                  <FileText className="size-3.5" />
                ) : (
                  <FileSpreadsheet className="size-3.5" />
                )}
                {!office ? "Excel / Word に挿入…" : office.kind === "sheet" ? "Excel に挿入" : "Word に挿入"}
              </ToolbarButton>
            ) : null}
          </>
        ) : null}
        {actions}
      </figcaption>
      {chart && !office ? (
        <DrivePicker
          open={picking}
          onOpenChange={setPicking}
          title="グラフを入れる文書"
          description="Excel は新しいシートに表とグラフを、Word は末尾にグラフを入れます。"
          accept={(n) => officeTargetKind(n.name) !== null}
          onSelect={(n) => {
            const kind = officeTargetKind(n.name);
            if (kind) void insert(n.id, kind, n.name);
          }}
        />
      ) : null}
    </figure>
  );
});

/// メニューの開閉ボタン（Radix の asChild）にも使うので、ref と残りの属性をそのまま渡す。
/// ノートの図（```ui の NodeView）の切り替えボタンも同じ見た目にするため公開する。
export function ToolbarButton({
  pressed,
  label,
  className,
  children,
  ...props
}: React.ComponentProps<"button"> & {
  pressed?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      aria-pressed={pressed}
      aria-label={label}
      className={cn(
        "flex shrink-0 items-center gap-1 whitespace-nowrap rounded-md px-1.5 py-1 transition-colors hover:bg-secondary hover:text-foreground",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        "data-[state=open]:bg-secondary data-[state=open]:text-foreground",
        className,
      )}
      {...props}
    >
      {children}
    </button>
  );
}
