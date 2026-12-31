/// チャットのクライアント側データ層（実 backend 配線）。
///
/// backend（Phase 3 / #70）の `/threads` REST ＋ `/threads/:id/stream` SSE を叩く。生成は
/// **接続非依存ジョブ**（Task 3.11）で、送信は 202 を受けて即返し、SSE は replay-then-subscribe
/// で購読する（`Last-Event-ID`=seq で再接続時に途中から・重複しない）。ページ離脱しても生成は
/// 継続し、再訪時に `generation_event` から途中経過/確定/失敗/キャンセルを復元表示する。
///
/// 公開 API（型・関数シグネチャ）はモック時代から不変に保つ（UI 側は無改修）。

"use client";

import type { UserSelectableTool } from "@/generated/gui-spec";
import type { EffortLevel } from "@/lib/admin-ai-api";
import type { ModelChoice } from "@/lib/model-choice";
import { apiFetch } from "@/lib/api";
import { okWithReason } from "@/lib/artifact-api";
import type { components } from "@/generated/api";
import { newId } from "@/lib/chat-store";
import type { SelectionContext } from "@/lib/selection-context";

// ── content-block / SSE イベント（backend の単一定義から生成）───────────────

/// メッセージ本文の構造化ブロック。**`crates/chat` の `ContentBlock` から生成**した型を使う
/// （utoipa `ToSchema` → OpenAPI → openapi-typescript）。手書きのミラーは作らない —
/// CLAUDE.md の「codegen が正」に従い、Rust 側にフィールドを足したらここは自動で追随する。
export type ContentBlock = components["schemas"]["ContentBlock"];

/// 直前の LLM リクエストのコンテキスト使用量（チャット画面のコンテキスト表示）。
/// **`agent-core` の `ContextUsage` から生成**した型を使う。
export type ContextUsage = components["schemas"]["ContextUsage"];
export type ContextCategory = components["schemas"]["ContextCategory"];

/// 未保存の下書きノート（save_note の下書き確定型・issue #282）。
export type NoteDraft = { name: string; markdown: string };

/// 未保存の下書きスライド（save_slide の下書き確定型・Task 11.3）。content=正規化スライド JSON。
export type SlideDraft = { name: string; content: string };

/// 未保存の下書き CSV（save_csv の下書き確定型・Task 11.11）。csv=CSV 本文。
export type CsvDraft = { name: string; csv: string };

/// AI が作った・直したテーブル・保存ビュー・ミニアプリ・ワークフローへの参照（builder_ref・D-204）。
/// **`crates/chat` の `builder_obs::BuilderRef` から生成**した型（kind の語彙も backend が単一の定義）。
export type BuilderRef = components["schemas"]["BuilderRef"];
export type BuilderKind = components["schemas"]["BuilderKind"];

/// AI が作成/編集した文書への参照（#381）。kind=office/note/slide/csv/file。
export type DocumentRefPayload = {
  id: string;
  name: string;
  kind: string;
  version: number | null;
  created: boolean;
};

export type ChatRole = "user" | "assistant" | "system" | "tool";
/// 生成 run の状態（backend の `RunStatus` から生成）。手書きミラーには
/// `waiting_approval`（承認待ち・#350）が欠落していた。
export type RunStatus = components["schemas"]["RunStatus"];

/// 自律 run の承認モード（backend chat::AutonomousMode と一致・#350）。
/// require_approval=承認必須（既定）/ auto=版管理で復元可能な書込＋隔離サンドボックスの shell を自動 / bypass=全自動（危険）。
export type AutonomousMode = "require_approval" | "auto" | "bypass";

/// skill のバージョンピン 1 件（thread の「最初からロード済み」スキル・#344）。
export type SkillPin = { skillId: string; skillVersion: number };

export type Thread = {
  id: string;
  title: string;
  agentMode: boolean;
  /// 自律 run の承認モード（#350・実行中トグル可）。
  autonomousMode: AutonomousMode;
  /// 最初からロード済みにする skill のピン（順序付き・複数可・#344）。
  skillPins: SkillPin[];
  miniAppId?: string | null;
  miniAppVersion?: number | null;
  /// 由来ノート（ノートの分割ビューから作られたスレッド・issue #282）。通常チャットは null。
  originNoteId?: string | null;
  originNoteName?: string | null;
  /// ピン留めした時刻（null＝ピン留めなし）。サイドバー履歴の先頭に出す。
  pinnedAt: string | null;
  /// 検索フォルダ（ホームの「社内検索」でフォルダを選んで始めた会話・#965）。社内文書の検索を
  /// このフォルダの配下に絞る。名前は作成時点のもの。
  searchFolderId?: string | null;
  searchFolderName?: string | null;
  /// 進行中の run の状態（queued / running / waiting_approval）。無ければ null。
  /// 別の画面へ移った後も裏で生成が続いている会話を、サイドバー履歴で「実行中」と示すのに使う。
  runStatus: RunStatus | null;
  /// 自分がこのスレッドで最後に送った発話のモデル選択（単体取得でだけ載る・別端末で開いたときの
  /// 入力欄の初期値）。`undefined` はまだ送っていない、`null` は Auto。
  lastModelChoice?: ModelChoice;
  createdAt: string;
  updatedAt: string;
};

/// スレッド作成時の skill / ミニアプリ選択（version 省略は current をピン）。
export type ArtifactPin = { artifactId: string; version?: number | null };

/// エージェントモードのワークスペース作成場所（Phase 6 UX）。
/// `existing`＝選んだフォルダをそのままワークスペースにする、`new_under`＝選んだ親の配下に新規作成。
export type WorkspaceChoice = {
  mode: "existing" | "new_under";
  folderId: string;
  /// 表示用のフォルダ名（送信はしない）。
  folderName: string;
};

export type Message = {
  id: string;
  role: ChatRole;
  content: ContentBlock[];
  agentMode?: boolean;
  /// このメッセージで実行済みの単発 UI アクション id（#410）。
  /// 質問カード・計画カードの「送信済み」表示の根拠（ローカル state では再描画で消える）。
  invokedActions?: string[];
  /// 本文の図（```ui）のワークフローのボタンのうち、押せるもの（回答の確定時に束縛を解決できたもの）の id（#604）。
  boundActions?: string[];
  /// 本文の図のボタンで起動したワークフローの記録（押した順・メッセージごとに新しい 20 件まで）。
  uiRuns?: UiActionRun[];
  /// 回答が途中で止まった理由（出力の上限・手数や費用の上限など・GAP-106）。自然に終わった回答は null。
  /// 回答の下に注記を出す（生成の直後は done イベントの値、読み直したときはメッセージの値）。
  stopReason?: StopReason | null;
  /// 生成直後に画面で確定した仮のメッセージ（id はサーバーのものではない）。読み直すまで図のボタンは押せない。
  /// `reloading` はすぐ読み直す（生成の完了）、`stopped` は読み直さない（生成の停止）。
  provisional?: "reloading" | "stopped";
  createdAt: string;
  /// 同じ位置の枝（過去の発話を編集して送り直したもの・古い順・自分を含む・#1166）。
  /// 枝が無ければ空。発話の下の「< 2/3 >」の切り替えに使う。
  siblingIds?: string[];
  /// 画面で楽観的に足した発話（id はサーバーのものではない）。読み直すまで編集できない。
  local?: boolean;
  /// 仮の行（`provisional`）のときの、サーバ上の回答 ID（`id` は画面内の仮 ID）。
  /// 評価（👍/👎）など保存済みの回答を指す操作に使う。読み込んだ行では未設定（`id` がそれ）。
  serverId?: string;
};

/// 本文の図のボタンで起動したワークフロー 1 件（#604・codegen）。
export type UiActionRun = components["schemas"]["UiActionRun"];

/// 回答が途中で止まった理由（GAP-106・codegen。Rust の `chat::StopReason`）。
export type StopReason = components["schemas"]["StopReason"];

/// 本人が会話の図のボタンで起動した 1 件を、画面に返した結果つきで読む（古い行を開いたとき・GAP-09）。
export async function getChatUiRun(threadId: string, runId: string): Promise<UiActionRun> {
  return ok<UiActionRun>(await apiFetch(`/threads/${threadId}/ui-runs/${runId}`));
}

export type Attachment = { node_id: string; name: string };
export type Citation = Extract<ContentBlock, { type: "citation" }>;
export type HelpCitation = Extract<ContentBlock, { type: "help_citation" }>;

/// 共有語彙（backend chat::ThreadRole / storage::ShareTarget と一致）。
export type ThreadRole = "viewer" | "commenter" | "editor";
export type ShareTarget = { type: "user"; id: string } | { type: "role"; id: string };
/// 共有一覧の 1 件（表示名・email はサーバがテナント内ディレクトリから解決・#741）。
export type ThreadShareEntry = components["schemas"]["ThreadShareEntry"];

// ── スレッド一覧の購読（サイドバー履歴）────────────────────────────────

const threadListeners = new Set<() => void>();

/// スレッド一覧が変わったことを購読者へ通知する（作成・更新時に呼ぶ）。
export function notifyThreadsChanged(): void {
  for (const l of threadListeners) l();
}

const DAY_MS = 86_400_000;
const GROUP_ORDER = ["今日", "昨日", "過去 7 日間", "それ以前"] as const;
export type ThreadGroupLabel = (typeof GROUP_ORDER)[number];

/// スレッドを更新日で「今日 / 昨日 / 過去 7 日間 / それ以前」に分ける（サイドバー共用）。
export function groupThreadsByDate<T extends { updatedAt: string }>(
  threads: T[],
  now = Date.now(),
): { label: ThreadGroupLabel; threads: T[] }[] {
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  const today = start.getTime();
  const yesterday = today - DAY_MS;
  const week = today - 6 * DAY_MS;
  const buckets: Record<ThreadGroupLabel, T[]> = {
    今日: [],
    昨日: [],
    "過去 7 日間": [],
    それ以前: [],
  };
  for (const t of threads) {
    const ts = Date.parse(t.updatedAt);
    if (ts >= today) buckets["今日"].push(t);
    else if (ts >= yesterday) buckets["昨日"].push(t);
    else if (ts >= week) buckets["過去 7 日間"].push(t);
    else buckets["それ以前"].push(t);
  }
  return GROUP_ORDER.map((label) => ({ label, threads: buckets[label] })).filter(
    (g) => g.threads.length > 0,
  );
}

/// 履歴行の右端に出す更新時刻。今日は HH:mm、今年は M/D、それより前は YYYY/M/D。
export function formatThreadTime(updatedAt: string, now = Date.now()): string {
  const d = new Date(updatedAt);
  if (Number.isNaN(d.getTime())) return "";
  const today = new Date(now);
  if (d.toDateString() === today.toDateString()) {
    return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  }
  const md = `${d.getMonth() + 1}/${d.getDate()}`;
  return d.getFullYear() === today.getFullYear() ? md : `${d.getFullYear()}/${md}`;
}

/// スレッド一覧の変更通知を購読する（作成・更新時に `notifyThreadsChanged` から呼ばれる）。
export function subscribeThreadsChanged(listener: () => void): () => void {
  threadListeners.add(listener);
  return () => {
    threadListeners.delete(listener);
  };
}

// ── REST ──────────────────────────────────────────────────────────────

/// スレッドの API 表現（**`crates/chat` の `Thread` から生成**した型）。
type ApiThread = components["schemas"]["Thread"];

function toThread(t: ApiThread): Thread {
  return {
    id: t.id,
    title: t.title,
    agentMode: t.agent_mode,
    autonomousMode: t.autonomous_mode ?? "require_approval",
    skillPins: (t.skill_pins ?? []).map((p) => ({
      skillId: p.skill_id,
      skillVersion: p.skill_version,
    })),
    miniAppId: t.mini_app_id ?? null,
    miniAppVersion: t.mini_app_version ?? null,
    originNoteId: t.origin_note_id ?? null,
    originNoteName: t.origin_note_name ?? null,
    pinnedAt: t.pinned_at ?? null,
    searchFolderId: t.search_folder_id ?? null,
    searchFolderName: t.search_folder_name ?? null,
    runStatus: t.run_status ?? null,
    lastModelChoice: toModelChoice(t.last_model_choice),
    createdAt: t.created_at,
    updatedAt: t.updated_at,
  };
}

const EFFORTS: readonly EffortLevel[] = ["low", "medium", "high"];

/// サーバの記録を入力欄の選択の形にする。モデルも思考の深さも無ければ Auto、モデルが無く
/// 思考の深さだけあれば「既定のまま思考の深さだけ変える」。モデルがあって思考の深さが無い
/// （モデルが対応しない）ときは送っても使われないので中間を入れておく。
function toModelChoice(
  c: components["schemas"]["LastModelChoice"] | null | undefined,
): ModelChoice | undefined {
  if (!c) return undefined;
  const effort = EFFORTS.find((e) => e === c.effort);
  if (!c.model) return effort ? { model: null, effort } : null;
  return { model: c.model, effort: effort ?? "medium" };
}

async function ok<T>(res: Response): Promise<T> {
  if (!res.ok) throw new Error(`API ${res.status}`);
  return (await res.json()) as T;
}

/// スレッド一覧の 1 ページ。`q` はタイトルの部分一致（サーバ側で全件から探す・#591）。
/// `pinned` はピン留めだけ（ピン留めの新しい順・1 ページで全件）。
export async function listThreads(
  cursor?: string,
  opts?: { originNoteId?: string; q?: string; pinned?: boolean; limit?: number },
): Promise<{ threads: Thread[]; nextCursor: string | null }> {
  const params = new URLSearchParams();
  if (cursor) params.set("cursor", cursor);
  if (opts?.limit) params.set("limit", String(opts.limit));
  if (opts?.originNoteId) params.set("origin_note_id", opts.originNoteId);
  if (opts?.q?.trim()) params.set("q", opts.q.trim());
  if (opts?.pinned) params.set("pinned", "true");
  const qs = params.toString() ? `?${params.toString()}` : "";
  const data = await ok<{ threads: ApiThread[]; next_cursor: string | null }>(
    await apiFetch(`/threads${qs}`),
  );
  return { threads: data.threads.map(toThread), nextCursor: data.next_cursor };
}

/// 自分に共有された会話 1 件（一覧に出す分だけ）。
export type SharedThread = {
  id: string;
  title: string;
  /// 持ち主の表示名（引けなければ null）。
  ownerName: string | null;
  /// 自分の実効の権限。
  myRole: ThreadRole;
  updatedAt: string;
};

/// 続きを読みにいく回数の上限（[`listSharedThreads`]）。
const SHARED_MAX_PAGES = 5;
const SHARED_PAGE_SIZE = 30;

/// 自分に共有された会話を、1 画面分たまるか続きが無くなるまで読む（新しい順・往復は最大 5 回）。
///
/// 見られる会話が多い人では、1 ページが短いか 0 件のまま続きの位置だけが付いて返ることがある（サーバーが OpenFGA に
/// 問う数を抑えるため）。往復の上限で止まったら `next_cursor` を返す。
export async function listSharedThreads(
  cursor?: string,
  signal?: AbortSignal,
): Promise<{ items: SharedThread[]; next_cursor: string | null }> {
  const items: SharedThread[] = [];
  let next = cursor;
  for (let page = 0; page < SHARED_MAX_PAGES; page += 1) {
    const params = new URLSearchParams({ limit: String(SHARED_PAGE_SIZE - items.length) });
    if (next) params.set("cursor", next);
    let data: components["schemas"]["SharedThreadListResponse"];
    try {
      data = await ok(await apiFetch(`/threads/shared-with-me?${params.toString()}`, { signal }));
    } catch (e) {
      // 途中の往復で失敗したら、それまでに見つけた分を返す（続きは失敗したページから読み直せる）。
      if (items.length === 0 || signal?.aborted) throw e;
      break;
    }
    for (const t of data.items) {
      items.push({
        id: t.id,
        title: t.title,
        ownerName: t.owner_name ?? null,
        myRole: t.my_role,
        updatedAt: t.updated_at,
      });
    }
    next = data.next_cursor ?? undefined;
    if (!next || items.length >= SHARED_PAGE_SIZE) break;
  }
  return { items, next_cursor: next ?? null };
}

export async function createThread(
  title?: string,
  agentMode = false,
  pins?: {
    skill?: ArtifactPin;
    /// 複数 skill（順序付き・#344）。`skill` と併用時はこちらが優先。
    skills?: ArtifactPin[];
    miniApp?: ArtifactPin;
    workspace?: WorkspaceChoice;
    /// 由来ノート（ノートの分割ビューから作るスレッド・issue #282）。
    originNoteId?: string;
    /// 検索フォルダ（ホームの「社内検索」・#965）。社内文書の検索をこのフォルダの配下に絞る。
    searchFolderId?: string;
    /// 声掛けで始める（新規作成の「AI と作る」・#1482）。付けたスキルの声掛けを AI の最初のメッセージにする。
    opening?: boolean;
  },
): Promise<Thread> {
  const toPin = (p?: ArtifactPin) =>
    p ? { artifact_id: p.artifactId, version: p.version ?? undefined } : undefined;
  const workspace = pins?.workspace
    ? { mode: pins.workspace.mode, folder_id: pins.workspace.folderId }
    : undefined;
  const skills = pins?.skills?.length ? pins.skills.map((p) => toPin(p)) : undefined;
  // 誤りは本文の code・message を添えて投げる（アプリを付けた会話で、公開したバージョンが変わった 409 や、束ねた
  // スキルを使えない 400 を画面が言い分ける）。
  const data = await okWithReason<ApiThread>(
    await apiFetch("/threads", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        title: title?.trim() || undefined,
        agent_mode: agentMode,
        skill: toPin(pins?.skill),
        skills,
        mini_app: toPin(pins?.miniApp),
        workspace,
        origin_note_id: pins?.originNoteId,
        search_folder_id: pins?.searchFolderId,
        opening: pins?.opening || undefined,
      }),
    }),
  );
  notifyThreadsChanged();
  return toThread(data);
}

/// スレッドの skill ピン集合を置き換える（owner のみ・途中変更・#344）。
/// ミニアプリ経由のスレッドはバンドル定義のピンが正のため 400 になる。
export async function setThreadSkills(threadId: string, skills: ArtifactPin[]): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}/skills`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      skills: skills.map((p) => ({ artifact_id: p.artifactId, version: p.version ?? undefined })),
    }),
  });
  if (!res.ok) throw new Error(`API ${res.status}`);
  notifyThreadsChanged();
}

/// スレッドの更新リクエスト（**`UpdateThreadRequest` から生成**した型）。
type UpdateThreadRequest = components["schemas"]["UpdateThreadRequest"];

/// スレッドを更新する（PATCH /threads/{id}）。失敗は利用者向けの文言で投げる。
/// サーバは 400 の理由を本文に載せないので、操作ごとに 400 の意味を `invalid` で渡す。
async function patchThread(
  threadId: string,
  body: UpdateThreadRequest,
  failure: string,
  invalid = failure,
): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error(res.status === 400 ? invalid : failure);
  notifyThreadsChanged();
}

/// スレッドの名前を変える（owner のみ）。以後は自動タイトルで上書きされない。
export function renameThread(threadId: string, title: string): Promise<void> {
  return patchThread(
    threadId,
    { title },
    "名前を変更できませんでした。",
    "名前は 1〜200 文字で入力してください。",
  );
}

/// ピン留めを付け外しする（owner のみ）。
export function setThreadPinned(threadId: string, pinned: boolean): Promise<void> {
  return patchThread(
    threadId,
    { pinned },
    pinned ? "ピン留めできませんでした。" : "ピン留めを外せませんでした。",
    // 付けるときの 400 はピン留めの上限（MAX_PINNED・50 件）。
    "ピン留めは 50 件までです。ほかのピン留めを外してください。",
  );
}

/// スレッドを削除する（owner のみ）。共有相手も開けなくなり、生成中の応答は止まる。
export async function deleteThread(threadId: string): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}`, { method: "DELETE" });
  if (!res.ok) throw new Error("削除できませんでした。時間をおいてもう一度お試しください。");
  notifyThreadsChanged();
}

/// スレッドの由来ノートを設定する（下書き確定→ノート実体化の紐付け・issue #282）。
/// これでこの会話が「ノート由来」になり、ノートの会話一覧・サイドバー履歴に反映される。
export async function setThreadOriginNote(threadId: string, noteId: string): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ note_id: noteId }),
  });
  if (!res.ok) throw new Error(`API ${res.status}`);
  notifyThreadsChanged();
}

/// スレッドの承認モードを取得する（bypass の org 許可も返す・#350）。
export async function getAutonomousMode(
  threadId: string,
): Promise<{ mode: AutonomousMode; bypassAllowed: boolean }> {
  const data = await ok<{ mode: AutonomousMode; bypass_allowed: boolean }>(
    await apiFetch(`/threads/${threadId}/autonomous-mode`),
  );
  return { mode: data.mode, bypassAllowed: data.bypass_allowed };
}

/// スレッドの承認モードを設定する（editor・実行中トグル可・#350）。
/// bypass が org ポリシで禁止されている場合は 400（明示エラー）。
export async function setAutonomousMode(
  threadId: string,
  mode: AutonomousMode,
): Promise<{ mode: AutonomousMode; bypassAllowed: boolean }> {
  const data = await ok<{ mode: AutonomousMode; bypass_allowed: boolean }>(
    await apiFetch(`/threads/${threadId}/autonomous-mode`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ mode }),
    }),
  );
  return { mode: data.mode, bypassAllowed: data.bypass_allowed };
}

/// 会話の手動の圧縮の結果（手元の概算トークン）。
export type CompactResult = { beforeTokens: number; afterTokens: number };

/// 会話を圧縮する（これまでのやり取りを要約に置き換え、次の回答から文脈を空ける）。
///
/// 画面のメッセージは消えない。要約の生成を待つので数十秒かかることがある。失敗時は
/// サーバの理由（生成中・やり取りが無い等）を `Error.message` に入れて投げる。
export async function compactThread(
  threadId: string,
  model?: string | null,
): Promise<CompactResult> {
  const body: components["schemas"]["CompactThreadRequest"] = { model: model ?? undefined };
  const res = await apiFetch(`/threads/${threadId}/compact`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!res.ok) {
    let message = "会話を圧縮できませんでした。しばらくしてからもう一度お試しください。";
    if (res.status === 403) message = "この会話を圧縮する権限がありません。";
    try {
      // 理由は検証エラーなら `message`、モデルの解決の失敗なら `detail` に入る。
      const data = (await res.json()) as { message?: string; detail?: string };
      const reason = data.message ?? data.detail;
      if (res.status === 400 && reason) message = reason;
    } catch {
      /* 本文が JSON でなければ定型文のまま */
    }
    throw new Error(message);
  }
  const data = (await res.json()) as components["schemas"]["CompactThreadResponse"];
  return { beforeTokens: data.before_tokens, afterTokens: data.after_tokens };
}

export class ThreadNotFound extends Error {
  constructor() {
    super("スレッドが見つかりません");
    this.name = "ThreadNotFound";
  }
}

export async function getThread(id: string): Promise<Thread> {
  const res = await apiFetch(`/threads/${id}`);
  if (res.status === 404 || res.status === 403) throw new ThreadNotFound();
  return toThread(await ok<ApiThread>(res));
}

/// メッセージのワイヤ型は **Rust の `chat::Message`（utoipa）から生成**したものを使う
/// （手書きミラーを増やさない・codegen が正）。フィールドの必須性・名前・要素型が変われば
/// ここが型エラーになる。
type ApiMessage = components["schemas"]["Message"];

export async function getThreadMessages(
  id: string,
): Promise<{
  messages: Message[];
  activeRunId: string | null;
  activeRunAutonomous: boolean;
  /// 進行中 run の生成先 assistant メッセージ id。
  activeAssistantMessageId: string | null;
  /// 進行中 run でこの時点までに追記済みの最新イベントの seq（再訪時に、これ以下を畳む・#1152）。
  activeRunLastSeq: number | null;
  /// まだ生成が始まっていない発話（順番待ち・投入順）。
  queuedRuns: { userMessageId: string; runId: string }[];
  /// 最後の LLM リクエストのコンテキスト使用量（まだ生成していなければ null）。
  contextUsage: ContextUsage | null;
}> {
  const res = await apiFetch(`/threads/${id}/messages`);
  if (res.status === 404 || res.status === 403) throw new ThreadNotFound();
  const data = await ok<{
    messages: ApiMessage[];
    active_run_id?: string | null;
    active_run_autonomous?: boolean | null;
    active_assistant_message_id?: string | null;
    active_run_last_seq?: number | null;
    queued_runs?: { user_message_id: string; run_id: string }[] | null;
    context_usage?: ContextUsage | null;
  }>(res);
  return {
    messages: data.messages.map((m) => ({
      id: m.id,
      role: m.role,
      content: m.content,
      agentMode: m.agent_mode,
      invokedActions: m.invoked_actions ?? [],
      boundActions: m.bound_actions ?? [],
      uiRuns: m.ui_runs ?? [],
      stopReason: m.stop_reason ?? null,
      siblingIds: m.sibling_ids ?? [],
      createdAt: m.created_at,
    })),
    activeRunId: data.active_run_id ?? null,
    activeRunAutonomous: data.active_run_autonomous ?? false,
    activeAssistantMessageId: data.active_assistant_message_id ?? null,
    activeRunLastSeq: data.active_run_last_seq ?? null,
    queuedRuns: (data.queued_runs ?? []).map((q) => ({
      userMessageId: q.user_message_id,
      runId: q.run_id,
    })),
    contextUsage: data.context_usage ?? null,
  };
}

// ── ストリーミング（SSE・replay-then-subscribe）─────────────────────────

/// 計画のサブタスク（自律エージェント・Task 5.2）。
export type PlanSubtask = { id: string; title: string; status: string };

/// skill ツールの発動記録 1 件（skill_invoked イベント・#344）。
export type SkillInvocation = {
  skill_id: string;
  skill_version: number;
  name: string;
};

/// `skill_invoked` の payload を検査する（生成型では `unknown`）。
function parseSkillInvocation(raw: unknown): SkillInvocation | null {
  if (!raw || typeof raw !== "object") return null;
  const o = raw as Record<string, unknown>;
  if (typeof o.skill_id !== "string" || typeof o.name !== "string") return null;
  if (typeof o.skill_version !== "number") return null;
  return { skill_id: o.skill_id, skill_version: o.skill_version, name: o.name };
}

/// サブエージェント委譲の記録 1 件（subagent_run イベント・#391）。
///
/// 子の生イベント（取得本文・思考）は親へ流れない。UI が出せるのは**この要約だけ**で、
/// 「どの範囲を担当し、何ステップ・何回のツール呼び出しで調べたか」を展開時に見せる。
export type SubagentRun = {
  tool_call_id: string;
  objective: string;
  boundary: string;
  steps: number;
  tool_calls: string[];
};

/// `subagent_run` の payload を検査する（生成型では `unknown`）。
function parseSubagentRun(raw: unknown): SubagentRun | null {
  if (!raw || typeof raw !== "object") return null;
  const o = raw as Record<string, unknown>;
  if (typeof o.tool_call_id !== "string" || typeof o.boundary !== "string") return null;
  return {
    tool_call_id: o.tool_call_id,
    objective: typeof o.objective === "string" ? o.objective : "",
    boundary: o.boundary,
    steps: typeof o.steps === "number" ? o.steps : 0,
    tool_calls: Array.isArray(o.tool_calls) ? o.tool_calls.filter((t) => typeof t === "string") : [],
  };
}

/// 承認要求（破壊系/egress/高コスト・Task 5.6）。
export type ApprovalRequest = {
  tool_call_id: string;
  name: string;
  input: unknown;
  reason: string;
};

export type StreamHandlers = {
  onToken?: (text: string) => void;
  onThinking?: (text: string) => void;
  onToolCall?: (call: {
    id: string;
    name: string;
    input: unknown;
    step?: number;
    /// サブエージェントが中継した呼び出し（#391）。親の step 空間には属さない。
    viaSubagent?: boolean;
  }) => void;
  /// ツール結果。`content` は観測テキスト（成功要約 or エラー）。UI は成否と要約を出す（#358/#386）。
  onToolResult?: (res: { id: string; ok: boolean; content: string }) => void;
  onCitation?: (c: Citation) => void;
  onReportRef?: (block: Extract<ContentBlock, { type: "help_case_ref" | "bug_report_draft" }>) => void;
  onHelpCitation?: (c: HelpCitation) => void;
  onFileRef?: (f: Attachment) => void;
  /// 検証済み generative UI スペック（Phase 6・emit_ui）。
  /// 保存済みワークフローへの参照（Task 10.13・emit_workflow）。
  onWorkflowRef?: (workflow: unknown) => void;
  onNoteRef?: (note: unknown) => void;
  /// 未保存の下書きノート（save_note の下書き確定型・issue #282）。下書き画面を開く/流し込む。
  onNoteDraft?: (draft: unknown) => void;
  /// Web ページの訳文（web_translate）。会話に訳文のカードとして出す。
  onTranslation?: (translation: unknown) => void;
  /// 未保存の下書きスライド（save_slide の下書き確定型・Task 11.3）。下書き画面を開く/流し込む。
  onSlideDraft?: (draft: unknown) => void;
  /// 未保存の下書き CSV（save_csv の下書き確定型・Task 11.11）。下書き画面を開く/流し込む。
  onCsvDraft?: (draft: unknown) => void;
  /// 未保存の下書きスキル（save_skill の下書き確定型・#919）。スキルエディタを開く/流し込む。
  onSkillDraft?: (draft: unknown) => void;
  /// AI が作成/編集した文書への参照（#381）。カード化し、新規作成ならエディタへ遷移する。
  onDocumentRef?: (document: unknown) => void;
  /// AI が作った・直したテーブル・保存ビュー・ミニアプリ・ワークフローへの参照（D-204）。カードにする。
  /// 値は backend が JSON のまま持つので、描く側が形を確かめる（`parseBuilderRef`）。
  onBuilderRef?: (item: unknown) => void;
  /// skill ツールの発動記録（#344）。会話中に読み込んだスキルのチップ表示に使う。
  onSkillInvoked?: (skill: SkillInvocation) => void;
  /// サブエージェント委譲の記録（#391）。担当範囲とステップ数を展開表示に足す。
  onSubagentRun?: (run: SubagentRun) => void;
  onStatus?: (status: RunStatus) => void;
  // 自律エージェント（Phase 5）。
  onPlan?: (subtasks: PlanSubtask[]) => void;
  onBudgetWarning?: (w: { kind: string; used: number; limit: number }) => void;
  onApprovalRequested?: (req: ApprovalRequest) => void;
  onApprovalResolved?: (res: { tool_call_id: string; approved: boolean }) => void;
  onFailureRecovery?: (r: { detail: string; action: string }) => void;
  /// 直前の LLM リクエストのコンテキスト使用量（生成のたびに届く・後のものが最新）。
  onContextUsage?: (usage: ContextUsage) => void;
  /// 生成 run_id（承認 API 呼び出しに使う）。
  onRunId?: (runId: string) => void;
  /// 生成先の assistant メッセージ id（**まだ本文は保存されていない**・本文の図のボタンは
  /// run 完了後に読み直してから押せる）。
  onAssistantMessageId?: (messageId: string) => void;
  /// 投稿が受理された発話の、サーバ上の ID（画面で足した仮の発話を置き換える・#1166）。
  onUserMessageId?: (messageId: string) => void;
  /// 生成の終わり（done・取り消し・失敗）。`stopReason` は done で届く、回答が途中で止まった理由
  /// （自然に終わった回答・取り消し・失敗では null・GAP-106）。
  onDone?: (stopReason: StopReason | null) => void;
  onError?: (message: string) => void;
  /// 1 件のイベントを処理し終えた（`seq` は SSE の id）。再訪時の送り直しの終わりを知るのに使う（#1152）。
  onApplied?: (seq: number) => void;
};

/// 生成イベント種別。**`crates/chat` の `StreamEventKind` から生成**した型を使う（同上）。
/// 追加 variant を握りつぶすのは `subscribe` の `default` 分岐が担う。
type StreamEventKind = components["schemas"]["StreamEventKind"];

/// SSE 購読を開始し、イベントを handlers へ振り分ける。返り値でストリームを閉じる。
function subscribe(threadId: string, handlers: StreamHandlers, runId?: string): () => void {
  const query = runId ? `?run_id=${encodeURIComponent(runId)}` : "";
  const es = new EventSource(`/api/threads/${threadId}/stream${query}`, { withCredentials: true });
  let closed = false;
  const finish = () => {
    if (closed) return;
    closed = true;
    es.close();
  };
  es.onmessage = (ev) => {
    let kind: StreamEventKind;
    try {
      kind = JSON.parse(ev.data) as StreamEventKind;
    } catch {
      return;
    }
    const seq = Number(ev.lastEventId);
    try {
      dispatch(kind);
    } finally {
      if (Number.isFinite(seq) && seq > 0) handlers.onApplied?.(seq);
    }
  };
  const dispatch = (kind: StreamEventKind) => {
    switch (kind.type) {
      case "token":
        handlers.onToken?.(kind.text);
        break;
      case "thinking":
        handlers.onThinking?.(kind.text);
        break;
      case "tool_call":
        handlers.onToolCall?.({
          id: kind.id,
          name: kind.name,
          input: kind.input,
          // 旧 run の replay では step が無い。**0 で埋めない**（逐次実行だった過去の
          // ツール群が「並行して N 件」に化ける）。不明は undefined のまま流す。
          step: kind.step ?? undefined,
          viaSubagent: kind.via_subagent ?? false,
        });
        break;
      case "tool_result":
        handlers.onToolResult?.({
          id: kind.tool_call_id,
          ok: kind.ok,
          content: kind.content,
        });
        break;
      case "help_case_ref":
      case "bug_report_draft":
        handlers.onReportRef?.(kind);
        break;
      case "help_citation":
        handlers.onHelpCitation?.(kind);
        break;
      case "citation":
        handlers.onCitation?.({
          type: "citation",
          cite_id: kind.cite_id,
          node_id: kind.node_id,
          chunk_id: kind.chunk_id,
          snippet: kind.snippet,
          page: kind.page,
          heading_path: kind.heading_path,
          score: kind.score,
          version: kind.version,
          anchor: kind.anchor,
          quote: kind.quote,
          boxes: kind.boxes,
          // 閲覧者が読めない文書の引用は、サーバが番号だけの出典に置き換えて送る（#513）。
          withheld: kind.withheld,
          // Web の出典（web_search / web_fetch・#891）。
          web: kind.web,
        });
        break;
      case "file_ref":
        handlers.onFileRef?.({ node_id: kind.node_id, name: kind.name });
        break;
      case "workflow_ref":
        handlers.onWorkflowRef?.(kind.workflow);
        break;
      case "note_ref":
        handlers.onNoteRef?.(kind.note);
        break;
      case "note_draft":
        handlers.onNoteDraft?.(kind.draft);
        break;
      case "translation":
        handlers.onTranslation?.(kind.translation);
        break;
      case "slide_draft":
        handlers.onSlideDraft?.(kind.draft);
        break;
      case "csv_draft":
        handlers.onCsvDraft?.(kind.draft);
        break;
      case "skill_draft":
        handlers.onSkillDraft?.(kind.draft);
        break;
      case "document_ref":
        handlers.onDocumentRef?.(kind.document);
        break;
      case "builder_ref":
        handlers.onBuilderRef?.(kind.item);
        break;
      case "subagent_run": {
        // payload は serde_json::Value（生成型では unknown）。形を検査してから渡す。
        const run = parseSubagentRun(kind.subagent);
        if (run) handlers.onSubagentRun?.(run);
        break;
      }
      case "skill_invoked": {
        // payload は serde_json::Value（生成型では unknown）。形を検査してから渡す。
        const skill = parseSkillInvocation(kind.skill);
        if (skill) handlers.onSkillInvoked?.(skill);
        break;
      }
      case "plan":
        handlers.onPlan?.(kind.subtasks);
        break;
      case "budget_warning":
        handlers.onBudgetWarning?.({ kind: kind.kind, used: kind.used, limit: kind.limit });
        break;
      case "approval_requested":
        handlers.onApprovalRequested?.({
          tool_call_id: kind.tool_call_id,
          name: kind.name,
          input: kind.input,
          reason: kind.reason,
        });
        break;
      case "approval_resolved":
        handlers.onApprovalResolved?.({
          tool_call_id: kind.tool_call_id,
          approved: kind.approved,
        });
        break;
      case "failure_recovery":
        handlers.onFailureRecovery?.({ detail: kind.detail, action: kind.action });
        break;
      case "context_usage":
        handlers.onContextUsage?.(kind.usage);
        break;
      case "thread_title":
        // 自動タイトルが付いた。履歴と会話の見出しは一覧の変更通知で読み直す。
        notifyThreadsChanged();
        break;
      case "status":
        handlers.onStatus?.(kind.status);
        // キャンセル/失敗は端末状態。途中までを確定させて閉じる。
        if (kind.status === "cancelled" || kind.status === "failed") {
          handlers.onDone?.(null);
          finish();
        }
        break;
      case "error":
        handlers.onError?.(kind.message);
        finish();
        break;
      case "done":
        handlers.onDone?.(kind.stop_reason ?? null);
        finish();
        break;
      default:
        break;
    }
  };
  // ネットワーク断は EventSource が Last-Event-ID 付きで自動再接続する（接続非依存）。
  // 端末イベントで既に閉じている場合のみ、無駄な再接続を止める。
  es.onerror = () => {
    if (closed) es.close();
  };
  return finish;
}

/// メッセージを送信し、生成イベントを SSE で受け取る（返り値で停止できる）。
/// `cancelServer=true`（明示停止）ではサーバ側もキャンセルする。ページ離脱（既定）は継続する。
export function streamMessage(
  threadId: string,
  text: string,
  attachments: Attachment[],
  handlers: StreamHandlers,
  agentMode?: boolean,
  autonomous?: boolean,
  // エディタの選択コンテキスト（選択→AI 指示・Task 11.10）。
  context?: SelectionContext,
  /// **この発話にだけ**適用する skill（スラッシュコマンド起動・#387）。
  /// thread のピンは変えない＝次の発話へ持ち越さない。
  skills?: ArtifactPin[],
  /// モデルと思考の深さ（#553）。`null`/省略は Auto（組織の既定）。
  model?: ModelChoice,
  /// **この発話にだけ**優先して使うツール（#734）。空・省略は指定なし。
  tools?: UserSelectableTool[],
  /// 発話を置く位置（#1166）。`editOf`＝編集して送り直す元の発話（元とその続きは別の版として
  /// 残る）、`after`＝続ける先（画面に出ている枝の末尾）。
  branch?: BranchTarget,
): (opts?: { cancelServer?: boolean }) => void {
  let unsub: (() => void) | null = null;
  let runId: string | null = null;
  let stopped = false;

  postMessage(threadId, text, attachments, {
    agentMode,
    autonomous,
    context,
    skills,
    model,
    tools,
    editOf: branch?.editOf,
    after: branch?.after,
  })
    .then((posted) => {
      runId = posted.runId;
      // 承認 API 呼び出しのため run_id を UI へ渡す（自律プロファイル・Task 5.6）。
      handlers.onRunId?.(runId);
      handlers.onAssistantMessageId?.(posted.assistantMessageId);
      handlers.onUserMessageId?.(posted.userMessageId);
      if (stopped) return;
      unsub = subscribe(threadId, handlers);
    })
    .catch((e) => handlers.onError?.(e instanceof Error ? e.message : "送信に失敗しました"));

  return (opts) => {
    stopped = true;
    unsub?.();
    if (opts?.cancelServer && runId) void cancelRun(threadId, runId);
  };
}

/// 発話を投入する（**購読しない**）。
///
/// 生成中に送った発話は「順番待ち」としてサーバが受理し、先行 run が終わってから走る
/// （直列化はワーカー側・`blocked_by_earlier_run`）。購読対象はスレッドで 1 本なので、
/// 積むだけのときは SSE を開かず、先行 run の完了後に張り直す。
export async function postMessage(
  threadId: string,
  text: string,
  attachments: Attachment[],
  opts: {
    agentMode?: boolean;
    autonomous?: boolean;
    context?: SelectionContext;
    skills?: ArtifactPin[];
    /// モデルと思考の深さ（#553）。`null`/省略は Auto。
    model?: ModelChoice;
    /// この発話にだけ優先して使うツール（#734）。
    tools?: UserSelectableTool[];
    /// 編集して送り直す元の発話（#1166）。
    editOf?: string;
    /// 続ける先（画面に出ている枝の末尾・#1166）。別のタブで版を切り替えられても、見ていた会話に続ける。
    after?: string;
  } = {},
): Promise<{ runId: string; userMessageId: string; assistantMessageId: string }> {
  const res = await apiFetch(`/threads/${threadId}/messages`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      text,
      attachments,
      context: opts.context ?? null,
      agent_mode: opts.agentMode,
      autonomous: opts.autonomous,
      skills: opts.skills?.map((p) => ({
        artifact_id: p.artifactId,
        version: p.version ?? undefined,
      })),
      model: opts.model?.model ?? undefined,
      effort: opts.model?.effort,
      tools: opts.tools && opts.tools.length > 0 ? opts.tools : undefined,
      edit_of: opts.editOf,
      after: opts.after,
    }),
  });
  if (!res.ok) {
    // 組織で使えないモデル等の 400 は理由を出す（「モデルが使えない」と分かるように）。
    let detail = "";
    try {
      detail = ((await res.json()) as { detail?: string }).detail ?? "";
    } catch {
      // 本文なし
    }
    throw new Error(detail || `送信に失敗しました (${res.status})`);
  }
  const body = (await res.json()) as {
    run_id: string;
    user_message_id: string;
    assistant_message_id: string;
  };
  // 投稿で更新日が進み run が積まれた。履歴を読み直して先頭へ上げ、「実行中」を出す
  // （このまま別の画面へ移っても、サイドバーが裏の生成を追える）。
  notifyThreadsChanged();
  return {
    runId: body.run_id,
    userMessageId: body.user_message_id,
    assistantMessageId: body.assistant_message_id,
  };
}

/// 失敗応答の理由（`{detail}`）。本文が無ければ `fallback`。
async function errorDetail(res: Response, fallback: string): Promise<string> {
  try {
    return ((await res.json()) as { detail?: string }).detail || fallback;
  } catch {
    return fallback;
  }
}

/// 発話を置く位置（#1166）。
export type BranchTarget = { editOf?: string; after?: string };

/// 表示する枝を切り替える（そのメッセージを含む枝の、最も新しい続きを表示中にする・#1166）。
export async function selectBranch(threadId: string, messageId: string): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}/branch`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ message_id: messageId }),
  });
  if (!res.ok) throw new Error(await errorDetail(res, `枝の切り替えに失敗しました (${res.status})`));
}

/// その回答までの会話を新しいチャットへ複製する（「新しいチャットに分岐」・#1166）。
export async function forkThread(threadId: string, messageId: string): Promise<Thread> {
  const res = await apiFetch(`/threads/${threadId}/fork`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ message_id: messageId }),
  });
  if (!res.ok) throw new Error(`新しいチャットへの分岐に失敗しました (${res.status})`);
  const thread = toThread(await ok<ApiThread>(res));
  notifyThreadsChanged();
  return thread;
}

/// 既存 run の生成イベントを購読して復元表示する（ページ再訪・POST しない）。
/// `runId` を渡すとその run を購読する（読み込みが返した進行中の run。省略時はいま映すべき run）。
export function resumeMessage(
  threadId: string,
  handlers: StreamHandlers,
  runId?: string,
): () => void {
  return subscribe(threadId, handlers, runId);
}

/// 生成をユーザー明示停止する（サーバ側キャンセル）。
export async function cancelRun(threadId: string, runId: string): Promise<void> {
  await apiFetch(`/threads/${threadId}/runs/${runId}/cancel`, { method: "POST" });
}

/// 自律エージェントの承認要求へ決定を下す（承認/却下・Task 5.6）。
export async function submitApproval(
  threadId: string,
  runId: string,
  decision: { toolCallId: string; toolName: string; approved: boolean },
): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}/runs/${runId}/approvals`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      tool_call_id: decision.toolCallId,
      tool_name: decision.toolName,
      approved: decision.approved,
    }),
  });
  // 失敗（監査の書き込みに失敗して決定ごと取り消された 500 など）は呼び出し側へ伝える。
  // 既決の二重送信は 204（no-op）なので、ここでは失敗にならない。
  if (!res.ok) throw new Error(`承認の送信に失敗しました (${res.status})`);
}

// ── 共有（ReBAC）───────────────────────────────────────────────────────

export async function shareThread(
  threadId: string,
  target: ShareTarget,
  role: ThreadRole,
): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}/shares`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ target, role }),
  });
  if (!res.ok) throw new Error(`共有に失敗しました (${res.status})`);
}

export async function unshareThread(
  threadId: string,
  target: ShareTarget,
  role: ThreadRole,
): Promise<void> {
  const res = await apiFetch(`/threads/${threadId}/shares`, {
    method: "DELETE",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ target, role }),
  });
  if (!res.ok) throw new Error(`共有解除に失敗しました (${res.status})`);
}

export async function listThreadShares(threadId: string): Promise<ThreadShareEntry[]> {
  const data = await ok<{ shares: ThreadShareEntry[] }>(
    await apiFetch(`/threads/${threadId}/shares`),
  );
  return data.shares;
}

/// content-block が空（生成前のプレースホルダ）か。復元判定に使う。
export function isEmptyContent(content: ContentBlock[]): boolean {
  return content.length === 0;
}

export { newId };
