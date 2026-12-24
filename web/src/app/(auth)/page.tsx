"use client";

import * as React from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { ClipboardCheck, ExternalLink, Leaf } from "lucide-react";

import { useMe } from "@/hooks/use-me";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useHomeFeed } from "@/hooks/use-home-feed";
import { useApprovalCount } from "@/hooks/use-approval-count";
import { useStoreRequestCounts } from "@/hooks/use-store-request-counts";
import {
  createFromOrgTemplate,
  listOrgTemplates,
  listStoreTemplates,
  type OrgTemplate,
  type TemplateSummary,
} from "@/lib/store-api";
import { deleteFile } from "@/lib/storage";
import { createFromTemplate, orgTemplateKindOf, templateDraftPrompt, templateFormatOf } from "@/lib/store-create";
import {
  createThread,
  deleteThread,
  setAutonomousMode,
  type Attachment,
  type AutonomousMode,
  type WorkspaceChoice,
} from "@/lib/chat-api";
import type { ActiveCommand } from "@/lib/slash-command";
import { stashPending } from "@/lib/pending-message";
import { restorePendingSelection, type SelectionContext } from "@/lib/selection-context";
import { storageScopeGeneration } from "@/lib/user-storage";
import { HOME_SCOPE, moveModelChoice, readModelChoice, writeModelChoice } from "@/lib/model-choice";
import { usePreferences } from "@/lib/preferences";
import { moveToolChoice, readToolChoice, writeToolChoice } from "@/lib/tool-choice";
import { titleFrom } from "@/lib/chat-store";
import type { InputFormat } from "@/lib/preferences";
import { currentSeasonIndex, seasonVar } from "@/lib/season";
import { MICROSEASON_ABOUT_URL, microSeasonOf, type MicroSeason } from "@/lib/microseason";
import { notableDayOf } from "@/lib/notable-days";
import {
  createKindDef,
  createPrompt,
  homeModeDef,
  homeSuggestions,
  type CreateKind,
  type HomeMode,
  type Suggestion,
} from "@/lib/home-modes";
import { type ArtifactMeta } from "@/lib/artifact-api";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Skeleton } from "@/components/ui/skeleton";
import { Composer } from "@/components/chat/composer";
import { ComposerArrow } from "@/components/home/composer-arrow";
import { ContinueSection } from "@/components/home/continue-section";
import { HomeModeOptions, type SearchFolder } from "@/components/home/home-mode-options";
import { HomeModeTabs } from "@/components/home/home-mode-tabs";
import { PromptSuggestions } from "@/components/chat/prompt-suggestions";
import { ShortcutGrid } from "@/components/home/shortcut-grid";
import { toast } from "@/components/ui/use-toast";
import { cn } from "@/lib/utils";

/// ホーム＝新規チャットの起点。中央のコンポーザに入力するとスレッドを作成して会話画面へ
/// 遷移し、最初のメッセージは会話画面側で SSE 送信する。
///
/// 上から: 日付と七十二候 → あいさつ → モード切替 → コンポーザとその下に引き出すモードの設定 → 候補 →
/// 葉の区切り → 続きから／最近の共有 → ショートカット（#964）。
export default function HomePage() {
  const router = useRouter();
  const { data, loading } = useMe();
  const feed = useHomeFeed();
  const [starting, setStarting] = React.useState(false);
  const [mode, setModeState] = React.useState<HomeMode>("chat");
  // 選択中の skill（チャットモードで次に開始するチャットへ version 込みでピンされる・Phase 6）。
  const [skill, setSkill] = React.useState<ArtifactMeta | null>(null);
  // エージェントモードのワークスペースの作成場所と承認モード（Phase 6 UX・#350）。
  const [workspace, setWorkspace] = React.useState<WorkspaceChoice | null>(null);
  const [approvalMode, setApprovalMode] = React.useState<AutonomousMode>("require_approval");
  const [createKind, setCreateKindState] = React.useState<CreateKind>("note");
  // 作成モードで選んだテンプレート（ストアから・#1482）と、その配色（スライドだけ）。
  const [template, setTemplate] = React.useState<TemplateSummary | null>(null);
  const [templateTheme, setTemplateTheme] = React.useState<string | null>(null);
  const [templates, setTemplates] = React.useState<TemplateSummary[]>([]);
  // 社内のテンプレート（ドライブの Word・Excel から出したもの・ドキュメントと表の種類で選べる）。
  const [orgTemplate, setOrgTemplate] = React.useState<OrgTemplate | null>(null);
  const [orgTemplates, setOrgTemplates] = React.useState<OrgTemplate[]>([]);
  // 社内検索で探すフォルダ（#965・null は見られる社内文書すべて）。
  const [searchFolder, setSearchFolder] = React.useState<SearchFolder | null>(null);
  // 新しいチャットの既定（ユーザー設定・#952）。ホームを開いたときに 1 回だけ初期値にする:
  // モデル（選んでいなければ）・Web 検索（選択に足す）・エージェントのモードの承認モード。
  // 以後の付け外しは利用者に任せる。公開から外れたモデルは入力欄のモデル選択が Auto に戻す。
  // 承認モードは選択欄の初期値にとどめ、緩めるのは従来どおりエージェントのモードで送るときだけ。
  const { prefs, loaded: prefsLoaded, bypassAllowed } = usePreferences();
  const seeded = React.useRef(false);
  React.useEffect(() => {
    if (!prefsLoaded || seeded.current) return;
    seeded.current = true;
    const dm = prefs.default_model;
    if (dm && readModelChoice(HOME_SCOPE) === null) {
      writeModelChoice(HOME_SCOPE, { model: dm.model ?? null, effort: dm.effort });
    }
    const tools = readToolChoice(HOME_SCOPE);
    if (prefs.web_search_by_default && !tools.includes("web_search")) {
      writeToolChoice(HOME_SCOPE, [...tools, "web_search"]);
    }
    // 組織が全自動を禁止していれば承認必須から始める（選べない値を初期値にしない）。
    const mode = prefs.default_autonomous_mode;
    setApprovalMode(mode === "bypass" && !bypassAllowed ? "require_approval" : mode);
  }, [prefsLoaded, prefs, bypassAllowed]);
  // 表示名はメールのローカル部から導出する（表示名フィールドはサーバ側実装が入る後続 PR で対応）。
  const name = data?.email?.split("@")[0] ?? null;
  const desktop = useMediaQuery("(min-width: 768px)");
  // 会話画面へ移る前に画面を離れていたら、遷移で引き戻さない（承認モードの設定を待つ間に別の画面へ行った等）。
  // セットアップでも true に戻す（開発時の Strict Mode はセットアップ→後始末→セットアップと 2 回走る）。
  const mounted = React.useRef(true);
  React.useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // スキルはチャットのモードでだけ選べる。他のモードへ移ったら、見えない選択を残さない。
  // テンプレートも同じ（作成のモードと、その種類でだけ選べる）。
  const setMode = (next: HomeMode) => {
    if (next !== "chat") setSkill(null);
    if (next !== "create") pickTemplate(null);
    setModeState(next);
  };
  const setCreateKind = (next: CreateKind) => {
    if (template && templateFormatOf(next) !== template.format) pickTemplate(null);
    if (orgTemplate && orgTemplateKindOf(next) !== orgTemplate.kind) setOrgTemplate(null);
    setCreateKindState(next);
  };
  // 公式と社内のテンプレートはどちらか 1 つだけを選ぶ（白紙はどちらも外す）。
  const pickTemplate = (t: TemplateSummary | null, theme: string | null = null) => {
    setTemplate(t);
    setTemplateTheme(t ? theme : null);
    setOrgTemplate(null);
  };
  const pickOrgTemplate = (t: OrgTemplate) => {
    setTemplate(null);
    setTemplateTheme(null);
    setOrgTemplate(t);
  };

  // ストアのテンプレート（作成モードの列）。読めなければ列を出さない（白紙で作れる）。
  // ストアの「AI に下書きしてもらう」から来たら（`/?template=…&theme=…`）、作成のモードでそのテンプレートを選んでおく。
  React.useEffect(() => {
    let alive = true;
    listStoreTemplates()
      .then((items) => {
        if (!alive) return;
        setTemplates(items);
        const sp = new URLSearchParams(window.location.search);
        const wanted = items.find((t) => t.id === sp.get("template"));
        const kind = wanted ? createKindOf(wanted.format) : null;
        if (wanted && kind) {
          setModeState("create");
          setCreateKindState(kind);
          pickTemplate(wanted, sp.get("theme"));
          // 読み直しても同じ選択を繰り返さない（URL からは外す）。
          window.history.replaceState(window.history.state, "", "/");
        }
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);
  React.useEffect(() => {
    let alive = true;
    listOrgTemplates()
      .then((items) => alive && setOrgTemplates(items))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);
  const kindTemplates = React.useMemo(
    () => templates.filter((t) => t.format === templateFormatOf(createKind)),
    [templates, createKind],
  );
  const kindOrgTemplates = React.useMemo(
    () => orgTemplates.filter((t) => t.kind === orgTemplateKindOf(createKind)),
    [orgTemplates, createKind],
  );

  // テンプレートを選んでいたら、そのテンプレートでの頼み方を候補にする（押すとテンプレートから作って頼む）。
  const usingTemplate = mode === "create" && template !== null;
  const chosenTitle = mode === "create" ? (template?.title ?? orgTemplate?.title ?? null) : null;

  // モードや作るものをポインタで選んだら、入力欄へ移ってそのまま書き始められるようにする。
  // 指で操作する端末では移さない（ソフトキーボードが開いて、選んだ設定の段を隠してしまう）。
  const composerBox = React.useRef<HTMLDivElement>(null);
  const focusComposer = () => {
    if (!window.matchMedia("(pointer: fine)").matches) return;
    composerBox.current
      ?.querySelector<HTMLElement>('[aria-label="メッセージを入力"]')
      ?.focus({ preventScroll: true });
  };

  const suggestions = React.useMemo(
    () =>
      usingTemplate && template
        ? template.prompts.map((text) => ({ text }))
        : homeSuggestions(mode, feed.sharedFiles ?? []),
    [mode, feed.sharedFiles, usingTemplate, template],
  );

  const startChat = async (
    text: string,
    attachments: Attachment[],
    context?: SelectionContext,
    command?: ActiveCommand,
  ) => {
    // 入力欄は送信時に選択チップを消費する。送らなかったときは戻す（黙って捨てない）。
    if (starting || !text.trim()) {
      if (context) restorePendingSelection(context, context.kind === "pdf_selection" ? HOME_SCOPE : undefined, storageScopeGeneration());
      return;
    }
    setStarting(true);
    const startedAt = storageScopeGeneration();
    // テンプレートから作ったファイル。会話を始められなかったら片付ける（残ると、頼んでいないファイルがドライブに増える）。
    let fromTemplate: string | null = null;
    const discardTemplateFile = () => {
      if (fromTemplate) void deleteFile(fromTemplate).catch(() => undefined);
    };
    try {
      // スラッシュコマンドは skill を確実にピンし、長ホライズン（エージェントモード）で開始する。
      // 通常チャットは max_steps=6 で、質問→計画→調査のような多段の作法が途中で切れるため。
      const commanded = command != null;
      const asAutonomous = mode === "agent" || commanded;
      // 作成モードは作るものの種類を先頭に添える（会話に出る発話もこの文。隠れた指示は足さない）。
      // テンプレートを選んでいたら、テンプレートから自分のドライブに作って添付し、それを書き換えてもらう（#1482）。
      let body = mode === "create" && !commanded ? createPrompt(createKind, text) : text;
      let files = attachments;
      if (mode === "create" && !commanded && template) {
        const created = await createFromTemplate(template.id, { theme: templateTheme });
        fromTemplate = created.id;
        files = [...files, { node_id: created.id, name: created.name }];
        body = templateDraftPrompt(created.name, text);
      } else if (mode === "create" && !commanded && orgTemplate) {
        const created = await createFromOrgTemplate(orgTemplate.id);
        fromTemplate = created.file_id;
        files = [...files, { node_id: created.file_id, name: created.name }];
        body = templateDraftPrompt(created.name, text);
      }
      // スキルピッカー（チャットモード）の選択は**ピン**（このスレッドで最初からロード済み）。
      // コマンドは**その発話だけ**の適用なので、ピンにはせず送信時に渡す（#387）。
      const pinned = mode === "chat" ? skill : null;
      // 作業フォルダはエージェントのモードで選んだときだけ使う（他のモードでは見えていない選択）。
      const thread = await createThread(await threadTitle(body, prefs.input_format), asAutonomous, {
        skill: pinned ? { artifactId: pinned.id, version: pinned.currentVersion } : undefined,
        workspace: mode === "agent" ? workspace ?? undefined : undefined,
        // 探すフォルダは社内検索のモードで選んだときだけ使う（会話の社内文書検索をその配下に絞る）。
        searchFolderId: mode === "search" ? searchFolder?.id : undefined,
      });
      // 承認モードは、エージェントのモードで利用者が明示的に選んだときだけ緩める（Codex P1）。
      // コマンドを選ぶ行為は「長ホライズンで実行してよい」の同意であって「事前許可の範囲を
      // 広げてよい」の同意ではない。thread に永続する設定なので、最初の発話を送る前に確定させる。
      if (mode === "agent" && approvalMode !== "require_approval") {
        const applied = await setAutonomousMode(thread.id, approvalMode)
          .then((r) => r.mode)
          .catch(() => null);
        if (applied !== approvalMode) {
          // 失敗の応答でもサーバでは設定済みのことがある（更新後の監査書き込みの失敗・応答の通信断）。
          // 「承認必須で始める」と伝える以上、承認必須へ戻ったことを確かめてから送る。確かめられなければ
          // 発話を送らずに取りやめ、作った空のスレッドは片付ける。
          const reset =
            applied === "require_approval" ||
            (await setAutonomousMode(thread.id, "require_approval")
              .then((r) => r.mode === "require_approval")
              .catch(() => false));
          if (!reset) {
            void deleteThread(thread.id).catch(() => undefined);
            discardTemplateFile();
            toast({
              description: "承認モードを確かめられなかったため、開始を取りやめました。もう一度お試しください。",
            });
            setStarting(false);
            return;
          }
          toast({
            description:
              "選んだ承認モードにできませんでした（組織の設定で禁止されている可能性があります）。承認必須で始めます。",
          });
        }
      }
      stashPending(
        thread.id,
        {
          text: body,
          attachments: files,
          autonomous: asAutonomous,
          // CSV の「AI に依頼」の選択範囲（node_id 付き）を最初の発話へ載せる。
          context,
          skills: command
            ? [{ artifactId: command.skillId, version: command.skillVersion }]
            : undefined,
        },
        startedAt,
      );
      // ホームで選んだモデルを新しいスレッドへ引き継ぐ（ホーム側は Auto に戻る・#553）。
      moveModelChoice(HOME_SCOPE, thread.id);
      // ツールの選択も最初の発話に載せるため新しいスレッドへ移す（#734）。
      moveToolChoice(HOME_SCOPE, thread.id);
      // 社内検索のモードは、最初の発話で社内文書検索を必ず使う（その発話にだけ効く選択）。
      if (mode === "search") {
        const tools = readToolChoice(thread.id);
        if (!tools.includes("doc_search")) writeToolChoice(thread.id, [...tools, "doc_search"]);
      }
      if (mounted.current) router.push(`/c/${thread.id}`);
    } catch {
      discardTemplateFile();
      if (context && mounted.current) restorePendingSelection(context, context.kind === "pdf_selection" ? HOME_SCOPE : undefined, startedAt);
      toast({ description: "チャットを開始できませんでした。ログイン状態をご確認ください。" });
      setStarting(false);
    }
  };

  // スマホの入力欄は 1 行なので、短い文言にする（長い文は途中で切れて読めない）。
  const def = mode === "create" ? createKindDef(createKind) : homeModeDef(mode);
  const placeholder = desktop ? def.placeholder : def.short;
  // モード・作るものを切り替えたら、新しいプレースホルダをふわっと出す。
  // 2 つの同じアニメを交互に当てて、変わるたびに始め直す（最初の表示では動かさない）。
  // 文言そのものではなく選択で数える（PC 幅の判定が読み込み直後に変わって文言が替わるのは切替ではない）。
  const placeholderSwaps = useChangeCount(mode === "create" ? `create:${createKind}` : mode);
  const pick = (s: Suggestion) => startChat(s.text, s.attachment ? [s.attachment] : []);
  const placeholderText = chosenTitle ? `「${chosenTitle}」に入れる内容を書いてください` : placeholder;

  // 上寄せにする（縦の中央に寄せると、モードを切り替えて設定の段の高さが変わるたびに、あいさつ・切替・
  // 入力欄まで上下に動く）。設定の段は入力欄の下に引き出すので、入力欄から上は動かない。
  return (
    <div className="relative mx-auto flex min-h-full w-full max-w-3xl flex-col px-4 pb-10 pt-[12vh] sm:pt-[14vh]">
      <PendingApprovalsButton />
      {/* スマホは要素を絞る（説明文・候補の注記・最近の共有・ショートカットは出さない。ナビはサイドバーにある）。 */}
      <div className="flex flex-col items-center gap-6 sm:gap-8">
        <div className="shiki-rise text-center">
          <TodayLine />
          {loading ? (
            <Skeleton className="mx-auto h-9 w-72" />
          ) : (
            <h1 className="text-[28px] font-semibold tracking-tight text-foreground sm:text-[32px]">
              {name ? `${name} さん、${timeGreeting(new Date())}` : "Shiki へようこそ"}
            </h1>
          )}
          <p className="mt-2 hidden text-sm text-muted-foreground sm:block">
            何でも尋ねてください。社内文書も自動で検索して答えます。
          </p>
        </div>

        <div
          className="shiki-rise flex w-full flex-col items-center gap-3"
          style={{ ["--rise-delay" as string]: "70ms" }}
          aria-busy={starting || undefined}
        >
          <div className={cn("transition-opacity duration-[var(--duration-normal)]", starting && "opacity-60")}>
            <HomeModeTabs value={mode} onChange={setMode} onPicked={focusComposer} disabled={starting} />
          </div>
          <div
            ref={composerBox}
            className={cn(
              "relative mt-1 w-full max-w-2xl",
              placeholderSwaps > 0 && (placeholderSwaps % 2 ? "home-placeholder-a" : "home-placeholder-b"),
            )}
          >
            {/* 入力欄の右外から、手描き風の点線矢印で「ここから話しかけてね」を演出（文字に重ねない）。 */}
            <ComposerArrow className="absolute -right-28 -top-16 z-10 hidden xl:block" />
            <Composer
              onSubmit={startChat}
              // 書きかけは残す（別の画面へ行って戻っても続きから書ける）。
              draftKey="shiki.composer.draft:home"
              autoFocus
              disabled={starting}
              placeholder={placeholderText}
              className="w-full"
              // モードの切替は入力欄の外（上）に置くので、入力欄にはトグルを出さない。
              // エージェントのときは「+」の作成の保存先にワークスペースを使う。
              autonomous={mode === "agent"}
              workspace={workspace}
            />
            {/* モードの設定は入力欄の下から引き出す（切り替えで段の高さが変わっても入力欄が動かない）。
                会話を始めている間は設定を変えさせない（送った内容と画面の設定を食い違わせない）。
                薄める遷移は包みに付ける（設定の段の高さの遷移と同じ要素に付けると、片方が打ち消される）。 */}
            <div
              className={cn(
                "transition-opacity duration-[var(--duration-normal)]",
                starting && "pointer-events-none opacity-60",
              )}
            >
              <HomeModeOptions
                mode={mode}
                skill={skill}
                onSkillChange={setSkill}
                workspace={workspace}
                onWorkspaceChange={setWorkspace}
                approvalMode={approvalMode}
                onApprovalModeChange={setApprovalMode}
                createKind={createKind}
                onCreateKindChange={setCreateKind}
                searchFolder={searchFolder}
                onSearchFolderChange={setSearchFolder}
                bypassAllowed={bypassAllowed}
                onPicked={focusComposer}
                templates={kindTemplates}
                template={template}
                onTemplateChange={(t) => pickTemplate(t)}
                orgTemplates={kindOrgTemplates}
                orgTemplate={orgTemplate}
                onOrgTemplateChange={pickOrgTemplate}
              />
            </div>
          </div>
        </div>

        {usingTemplate && template ? (
          <p className="-mb-3 text-xs text-muted-foreground sm:-mb-5" data-testid="home-template-prompts">
            「{template.title}」で、こんな頼み方ができます
          </p>
        ) : null}
        <PromptSuggestions items={suggestions} onPick={pick} />

        <SeasonDivider />

        <ContinueSection feed={feed} />

        <div className="hidden w-full sm:block">
          <ShortcutGrid />
        </div>
      </div>
    </div>
  );
}

/// 作るものの種類（テンプレートの形式から）。テーブルは作成モードの種類に無いので選ばない。
function createKindOf(format: TemplateSummary["format"]): CreateKind | null {
  return format === "slide" ? "slide" : format === "note" ? "note" : null;
}

/// 右上の「承認待ち N 件」（ワークフローの承認と、判断できるストアの申請・#1482）。0 件なら出さない。
/// ベルと同じ数え方。ワークフローの承認が無くストアの申請だけなら、受信箱のストアの欄を開く。
function PendingApprovalsButton() {
  const approvals = useApprovalCount();
  const store = useStoreRequestCounts();
  const workflow = approvals?.count ?? 0;
  const requests = store?.inbox_pending ?? 0;
  const total = workflow + requests;
  if (total === 0) return null;
  const more = approvals?.more ?? false;
  const text = `${total > 99 ? 99 : total}${more || total > 99 ? "+" : ""}`;
  return (
    <Link
      href={workflow === 0 && !more ? "/approvals?tab=store" : "/approvals"}
      data-testid="home-pending-approvals"
      className="absolute right-4 top-3 inline-flex h-9 items-center gap-1.5 rounded-full border bg-card px-3.5 text-[13px] font-medium text-foreground/85 shadow-xs outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring max-sm:hidden sm:right-0 sm:top-6"
    >
      <ClipboardCheck className="size-4 text-[var(--season-autumn)]" aria-hidden />
      承認待ち
      <span className="tabular-nums">{text} 件</span>
    </Link>
  );
}

/// 値が最初の値から変わった回数（変わるたびに演出を始め直すのに使う）。
function useChangeCount<T>(value: T): number {
  const [state, setState] = React.useState({ value, count: 0 });
  if (!Object.is(state.value, value)) setState({ value, count: state.count + 1 });
  return Object.is(state.value, value) ? state.count : state.count + 1;
}

/// 時間帯のあいさつ（端末の時刻）。
function timeGreeting(now: Date): string {
  const h = now.getHours();
  if (h >= 4 && h < 11) return "おはようございます";
  if (h >= 11 && h < 18) return "こんにちは";
  return "こんばんは";
}

/// あいさつの上に添える今日の 1 行（日付・七十二候・「〜の日」）。
/// 日付はサーバと端末でずれるので、文字は端末で描いてから出す（hydration の食い違いを作らない）。
/// 描くまでも 1 行分の高さは取っておく（あいさつが後から下へずれない）。折り返したら伸びる。
/// 開いたまま日付をまたいでも、午前 0 時とタブに戻ったときに描き直す。
function TodayLine() {
  const [label, setLabel] = React.useState<{
    date: string;
    kou: MicroSeason;
    day: string | null;
  } | null>(null);
  React.useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const render = () => {
      const now = new Date();
      setLabel({ date: dateLabel(now), kou: microSeasonOf(now), day: notableDayOf(now) });
      // 次の午前 0 時に描き直す（数秒遅らせて日付の境目をまたいでから描く）。
      const next = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 0, 0, 5);
      clearTimeout(timer);
      timer = setTimeout(render, next.getTime() - now.getTime());
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") render();
    };
    render();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, []);

  return (
    <p className="mb-2 min-h-5 text-sm text-muted-foreground" data-testid="home-today-line">
      {label ? (
        <>
          <span className="tabular-nums">{label.date}</span>
          <span aria-hidden>・</span>
          <MicroSeasonButton kou={label.kou} />
          {label.day ? (
            <>
              <span aria-hidden>・</span>
              <span>{label.day}</span>
            </>
          ) : null}
        </>
      ) : null}
    </p>
  );
}

/// 候名（押すと読み・意味・節気を出す）。飾りの 1 行なので見た目は文字のまま、下線だけで押せると示す。
function MicroSeasonButton({ kou }: { kou: MicroSeason }) {
  return (
    <Popover>
      <PopoverTrigger
        className="rounded-sm underline decoration-dotted underline-offset-4 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        data-testid="home-microseason"
      >
        {kou.name}
      </PopoverTrigger>
      <PopoverContent
        align="start"
        collisionPadding={12}
        className="w-64 space-y-2 text-sm" data-testid="home-microseason-detail">
        <div>
          <p className="text-xs text-muted-foreground">七十二候</p>
          <p className="text-base font-medium">{kou.name}</p>
          <p className="text-muted-foreground">{kou.reading}</p>
        </div>
        <p>{kou.meaning}</p>
        <p className="text-xs text-muted-foreground">
          二十四節気「{kou.term}」の{kou.phase}
        </p>
        <a
          href={MICROSEASON_ABOUT_URL}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex items-center gap-1 text-xs text-primary underline-offset-4 hover:underline"
        >
          七十二候について
          <ExternalLink className="size-3" aria-hidden />
        </a>
      </PopoverContent>
    </Popover>
  );
}

const WEEKDAYS = ["日", "月", "火", "水", "木", "金", "土"] as const;

/// 「10月31日（金）」（端末の日付）。
function dateLabel(now: Date): string {
  return `${now.getMonth() + 1}月${now.getDate()}日（${WEEKDAYS[now.getDay()]}）`;
}

/// 荒い破線の区切り（中央に四季の葉を一つ・差し色＝今の季節・太枠のみ）。軽やかな「間」。
/// 季節の言葉はあいさつの上（[`TodayLine`]）に出すので、ここは葉だけにする。
function SeasonDivider() {
  return (
    <div className="flex w-full max-w-2xl items-center gap-3 px-2">
      <span className="shiki-dash-x h-4 flex-1" aria-hidden />
      <Leaf
        className="size-5 shrink-0"
        style={{ color: seasonVar(currentSeasonIndex()) }}
        strokeWidth={2.5}
        aria-hidden
      />
      <span className="shiki-dash-x h-4 flex-1" aria-hidden />
    </div>
  );
}

/// スレッドの仮タイトル。Markdown の入力欄で書いた本文は記法を外してから丸める
/// （記法を外す処理は marked を引くので、送るときに読み込む）。
async function threadTitle(body: string, format: InputFormat): Promise<string> {
  if (format !== "markdown") return titleFrom(body);
  try {
    const { markdownPlainText } = await import("@/lib/markdown-plain-text");
    return titleFrom(markdownPlainText(body));
  } catch {
    // 読み込みに失敗しても会話は始める（記法が残るだけで題名は作れる）。
    return titleFrom(body);
  }
}
