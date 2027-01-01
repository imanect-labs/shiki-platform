"use client";

/// 開いているチャンネルの状態（発言・スレッド・参加者・自分だけの回答）と配信（SSE）の購読。
///
/// 配信の `message` は発言の追加・変更（編集・削除・リアクション）で、id で上書きする。返信が届いたら
/// 親の返信数を引き直す（親の行は配信に乗らないため）。`leave` を受けたら購読を止め、画面に知らせる。

import * as React from "react";

import {
  getChannel,
  getMessage,
  getThread,
  listAgentReplies,
  listMembers,
  listMessages,
  MessagingError,
  subscribeChannel,
  type AgentReplyView,
  type ChannelView,
  type MemberView,
  type MessageView,
} from "@/lib/messaging-api";

const PAGE = 50;
/// 読み込んだ範囲より古い発言への配信を預かっておく id の上限（超えたら預からず、溢れたことだけ数える）。
const HOLD_MAX = 2000;
/// 預かっていた発言を引き直すときの同時取得数（1 ページは高々 `PAGE` 件）。
const REFETCH_CONCURRENCY = 6;
/// ページを取り込む前に、引き直しの間に届いた配信の発言を引き直す回数の上限。
const SETTLE_ROUNDS = 3;
/// 引き直しに失敗した発言を取り直すまでの間隔（ミリ秒）。使い切ったら最後の間隔で取り直し続ける。
const RETRY_DELAYS = [2_000, 5_000, 15_000, 30_000];

const TS = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2})$/i;

/// RFC 3339 の時刻を `[秒（エポック）, 小数部（ナノ秒）]` にする。小数部の桁数（".123Z" と
/// ".123456Z"）が違っても正しく比べられるよう、ミリ秒に丸めずに 9 桁へ揃える。読めなければ null。
function timeKey(t: string): [number, number] | null {
  const m = TS.exec(t);
  if (!m) return null;
  const sec = Date.parse(`${m[1]}${m[3]}`);
  if (Number.isNaN(sec)) return null;
  return [sec / 1000, Number((m[2] ?? "").slice(0, 9).padEnd(9, "0"))];
}

/// 時刻の比較（負・0・正）。読めない形式は文字列で比べる。
function compareTime(a: string, b: string): number {
  const ka = timeKey(a);
  const kb = timeKey(b);
  if (!ka || !kb) return a < b ? -1 : a > b ? 1 : 0;
  return ka[0] - kb[0] || ka[1] - kb[1];
}

/// 一覧の並びの位置（サーバと同じ `(created_at, id)`）。
type Cursor = { created_at: string; id: string };

/// サーバの並び `(created_at, id)` での比較。同じ時刻なら id（uuid の小文字 16 進は文字列順＝バイト順）。
function compareKey(a: Cursor, b: Cursor): number {
  const c = compareTime(a.created_at, b.created_at);
  if (c !== 0) return c;
  const x = a.id.toLowerCase();
  const y = b.id.toLowerCase();
  return x < y ? -1 : x > y ? 1 : 0;
}

/// 同じ版（`updated_at` が同じ）の上書きで、今の版が伏せている添付（`available: false`）を伏せたまま
/// にする。権限の剥奪は `updated_at` を動かさないので、後から届いた閲覧者の今の権限で作ったとは限らない
/// 版（配信・操作の応答）が剥奪前の見え方を持っていても、伏せた添付は戻さない（安全側に倒す）。添付の
/// 共有し直しは、閲覧者の今の権限で取り直した版（`authoritative`）・発言が更新されて新しい版が届いた
/// ときに反映される。
function keepMasked(cur: MessageView, m: MessageView): MessageView {
  const masked = cur.files.filter((f) => !f.available);
  if (masked.length === 0) return m;
  const idx = new Set(masked.map((f) => f.block_index));
  const files = [...m.files.filter((f) => !idx.has(f.block_index)), ...masked].sort(
    (a, b) => a.block_index - b.block_index,
  );
  const blocks = m.blocks.map((b, i) => (idx.has(i) && i < cur.blocks.length ? cur.blocks[i] : b));
  return { ...m, files, blocks };
}

/// 取得の世代（取得を始めた順の番号）。権限で取り直した版のうち、後から始めた取得の結果を残す。
let fetchSeq = 0;

/// 取得を始めるときに呼ぶ（その取得の世代）。
function nextSeq(): number {
  fetchSeq += 1;
  return fetchSeq;
}

/// 発言ごとの、添付の見え方の確定（いちばん後に始めた、閲覧者の今の権限での取得の結果）。本文の版
/// （`updated_at`）とは別に持ち、一覧・単体・取り直し・スレッドの取得で共有する。`gone` はその取得で読めなく
/// なった（403・404）。`files`・`blocks` はその取得で伏せていた添付と、伏せた形のブロック。
type AuthState = {
  seq: number;
  updated_at: string;
  gone: boolean;
  files: MessageView["files"];
  blocks: Map<number, MessageView["blocks"][number]>;
};
type AuthStore = Map<string, AuthState>;

function authStateOf(seq: number, m: MessageView): AuthState {
  const files = m.files.filter((f) => !f.available);
  const blocks = new Map<number, MessageView["blocks"][number]>();
  for (const f of files) {
    const b = m.blocks[f.block_index];
    if (b !== undefined) blocks.set(f.block_index, b);
  }
  return { seq, updated_at: m.updated_at, gone: false, files, blocks };
}

/// `st` が伏せていた添付を `m` でも伏せる（安全側。戻すのは、より後に始めた取得だけ）。
function applyMask(m: MessageView, st: AuthState): MessageView {
  if (st.files.length === 0) return m;
  const idx = new Set(st.files.map((f) => f.block_index));
  const files = [...m.files.filter((f) => !idx.has(f.block_index)), ...st.files].sort(
    (a, b) => a.block_index - b.block_index,
  );
  const blocks = m.blocks.map((b, i) => st.blocks.get(i) ?? b);
  return { ...m, files, blocks };
}

/// 上書きする版の出どころ。`seq` があるのは閲覧者の今の権限で取り直した版（一覧 API のページ・単体取得・
/// スレッドの取得）で、その取得を始めた世代。より後に始めた取得の結果（`store`）が無ければ、同じ版でも添付の
/// 見え方（伏せる・戻す）をこの版で置き換え、`store` を進める。後から始めた取得の結果があれば、本文は新しい
/// 版を使っても、その結果が伏せた添付は伏せたままにし、読めなくなった発言は足し戻さない（共有の解除は
/// `updated_at` を動かさないので、解除前に始めた取得が後に届くと伏せた添付が戻る）。
/// `seq` が無い版（配信・操作の応答）は、同じ版なら `store` と表示の伏せた添付を伏せたままにする。
/// `mismatch` は、本文の版と添付の判定がそろわず重ねられなかった発言を知らせる（取り直しに回す）。
type UpsertOpts = { store?: AuthStore; seq?: number; mismatch?: (id: string) => void };

/// id で上書き（無ければ足して `(created_at, id)` の順に並べ直す）。古い版（`updated_at`）では新しい版を
/// 上書きしない。添付の見え方は [`UpsertOpts`] の規則で決める。
function upsert(list: MessageView[], m: MessageView, opts: UpsertOpts = {}): MessageView[] {
  const st = opts.store?.get(m.id);
  const i = list.findIndex((x) => x.id === m.id);
  const cur = i >= 0 ? list[i] : undefined;
  let v = m;
  let auth = false;
  if (opts.seq !== undefined && opts.store) {
    if (st && st.seq > opts.seq) {
      // 後から始めた取得の結果がある（この応答は遅れて届いた）。読めなくなった発言は足し戻さない。
      if (st.gone) return list;
      // 本文の版が添付の判定と違うと、添付の位置を合わせられない（本文を失う）。重ねずに取り直す。
      if (st.updated_at !== m.updated_at) {
        opts.mismatch?.(m.id);
        return list;
      }
      v = applyMask(m, st);
    } else {
      opts.store.set(m.id, authStateOf(opts.seq, m));
      auth = true;
      // 表示が新しい版で、この判定（古い版の）をその版に当てられない。取り直してそろえる。
      if (cur && compareTime(cur.updated_at, m.updated_at) > 0) {
        opts.mismatch?.(m.id);
        return list;
      }
    }
  } else if (st) {
    // 配信・操作の応答。後から始めた取得で読めなくなっていたら出さず、取り直して確かめる。
    if (st.gone) {
      opts.mismatch?.(m.id);
      return list;
    }
    if (st.updated_at === m.updated_at) v = applyMask(m, st);
  }
  if (cur) {
    // 古い版で新しい版を上書きしない（配信と操作の応答が前後しても戻らない）。
    const c = compareTime(cur.updated_at, m.updated_at);
    if (c > 0) return list;
    const next = list.slice();
    next[i] = c === 0 && !auth ? keepMasked(cur, v) : v;
    return next;
  }
  const next = [...list, v];
  next.sort(compareKey);
  return next;
}

/// 取り直した発言を本流の一覧に反映する。返信（`parent_id` がある）は本流に足さない（スレッドの側で扱う）。
/// 別のチャンネルの発言（取り直しの登録の後に表示先が変わった）も足さない。範囲外の最上位の発言は預かる。
/// 読めなくなった（403・404）発言は外す（後から始めた取得の結果があればそちらに任せる）。
function retriedIntoList(
  list: MessageView[],
  own: Fresh,
  target: string | null,
  h: History,
  held: Held,
  auth: UpsertOpts,
): MessageView[] {
  let acc = list;
  own.forEach(({ m }, id) => {
    if (m === null) acc = removeAuth(acc, id, auth);
    else if (m.channel_id !== target || m.parent_id) return;
    else if (inWindow(acc, h, m)) acc = upsert(acc, m, auth);
    else hold(held, id);
  });
  return acc;
}

/// 取り直した発言を開いているスレッド（親 `open`）に反映する。親とその返信だけを足し・上書きし、スレッドに
/// 無い親も足す（遅れて届いたスレッドの取得で親が抜けても戻す）。読めなくなった発言は外す。スレッドが
/// まだ読み込まれていなければ触らない（スレッドの取得に任せる）。
function retriedIntoThread(
  thread: MessageView[],
  own: Fresh,
  open: string,
  target: string | null,
  auth: UpsertOpts,
): MessageView[] {
  if (thread.length === 0) return thread;
  let acc = thread;
  own.forEach(({ m }, id) => {
    if (m === null) {
      if (acc.some((x) => x.id === id)) acc = removeAuth(acc, id, auth);
    } else if (m.channel_id === target && (m.id === open || m.parent_id === open)) {
      acc = upsert(acc, m, auth);
    }
  });
  return acc;
}

/// 世代 `seq` の取得で読めなくなった（403・404）発言を外す。より後に始めた取得が読めた版を反映していたら、
/// そちらに任せる（外さない）。
function removeAuth(list: MessageView[], id: string, opts: UpsertOpts): MessageView[] {
  const st = opts.store?.get(id);
  if (opts.seq === undefined || !opts.store) return list.filter((x) => x.id !== id);
  if (st && st.seq > opts.seq) return list;
  opts.store.set(id, { seq: opts.seq, updated_at: "", gone: true, files: [], blocks: new Map() });
  return list.some((x) => x.id === id) ? list.filter((x) => x.id !== id) : list;
}

/// 世代 `seq` の取得に失敗した（503 など）発言を、変わったと分かっているので表示から外す。より後に始めた
/// 取得の結果があれば、そちらに任せる（外さない）。
function dropFailed(list: MessageView[], ids: ReadonlySet<string>, opts: UpsertOpts): MessageView[] {
  if (ids.size === 0) return list;
  return list.filter((x) => {
    if (!ids.has(x.id)) return true;
    const st = opts.store?.get(x.id);
    return opts.seq !== undefined && st !== undefined && st.seq > opts.seq;
  });
}

/// 一覧 API で読み込んだ範囲（履歴のカーソル）。`oldest`・`newest` は一覧 API の応答で確かめた最古・
/// 最新の発言の位置（一覧は `(created_at, id)` で `(before, before_id)` より前を返す）。配信で表示が
/// 変わってもこれは動かさない。
type History = { oldest: Cursor | null; newest: Cursor | null; more: boolean };

const EMPTY_HISTORY: History = { oldest: null, newest: null, more: false };

/// 配信で届いた発言を一覧に反映してよいか。読み込んだ範囲より古い発言（未読み込みのページの中の
/// 編集・削除・リアクション）を差し込むと、表示の先頭が範囲の境界とずれて次のページを飛ばすので反映
/// せず、預かっておく（そのページを読み込んだときに、預かった版が新しければそちらを残す）。
function inWindow(list: MessageView[], h: History, m: MessageView): boolean {
  if (h.oldest === null || !h.more) return true;
  return compareKey(m, h.oldest) >= 0 || list.some((x) => x.id === m.id);
}

function cursorOf(m: MessageView): Cursor {
  return { created_at: m.created_at, id: m.id };
}

/// 一覧 API のページの最古の位置。
function pageOldest(page: MessageView[]): Cursor | null {
  return page.reduce<Cursor | null>((min, m) => (min === null || compareKey(m, min) < 0 ? cursorOf(m) : min), null);
}

/// 一覧 API のページの最新の位置。
function pageNewest(page: MessageView[]): Cursor | null {
  return page.reduce<Cursor | null>((max, m) => (max === null || compareKey(m, max) > 0 ? cursorOf(m) : max), null);
}

/// 範囲外の発言への配信の預かり。配信の版（その時点の添付の見え方を含む）は持たず、id だけを預かって
/// そのページを読み込んだときにサーバから引き直す（権限の剥奪は `updated_at` を動かさないので、配信の
/// 版を重ねると見えなくなった添付が戻る）。`dropped` は上限で預かれなかった配信の数（増えたら、どの
/// 発言への配信を捨てたか分からないので、そのページの全部を引き直す）。
type Held = { ids: Set<string>; dropped: number };

function newHeld(): Held {
  return { ids: new Set(), dropped: 0 };
}

/// 範囲外の発言への配信を預かる（同じ発言は一つ・上限を超えたら預からず数える）。
function hold(held: Held, id: string) {
  if (held.ids.has(id)) return;
  if (held.ids.size >= HOLD_MAX) {
    held.dropped += 1;
    return;
  }
  held.ids.add(id);
}

/// ページのうち引き直す発言の id を取り出す（取り出した分は預かりから外す）。`since`（取得を始めた
/// ときの `dropped`）から溢れていたら、ページの全部を引き直す。状態の更新関数は二度呼ばれうるので、
/// 預かりの操作はその外で済ませる。
function takeHeld(held: Held, page: MessageView[], since: number): string[] {
  const all = held.dropped !== since;
  const out: string[] = [];
  for (const m of page) {
    if (held.ids.delete(m.id) || all) out.push(m.id);
  }
  return out;
}

/// 引き直した結果（id → 今の版と、その取得の世代。null は読めなくなった＝表示から外す）。
type Fresh = Map<string, { m: MessageView | null; seq: number }>;

/// 引き直しの結果。`failed` は取得に失敗した（503 など）発言で、変わったと分かっているのでページの
/// 古い版（削除前の本文など）では表示せず、取り直しに回す（`useChannel` の `pending`）。
type Refetched = { fresh: Fresh; failed: string[]; seq: number };

/// 発言を単体で引き直す（単体取得は閲覧者の今の権限で添付の見え方を決める）。同時取得数を絞る。
async function refetch(ids: string[]): Promise<Refetched> {
  // 世代は取得を始める前に取る（この取得の結果は、これより後に始めた取得に負ける）。
  const seq = nextSeq();
  const fresh: Fresh = new Map();
  const failed: string[] = [];
  let next = 0;
  const worker = async () => {
    while (next < ids.length) {
      const id = ids[next++];
      try {
        fresh.set(id, { m: await getMessage(id), seq });
      } catch (e) {
        // 削除は論理削除で単体取得に残るので、404・403 は読めなくなった（期限切れ・権限の剥奪）。
        if (e instanceof MessagingError && (e.status === 404 || e.status === 403)) fresh.set(id, { m: null, seq });
        else failed.push(id);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(REFETCH_CONCURRENCY, ids.length) }, worker));
  return { fresh, failed, seq };
}

/// 引き直した版（単体取得＝閲覧者の今の権限で作った版）を重ねる（読めなくなったものは外す）。
function applyFresh(list: MessageView[], fresh: Fresh, base: UpsertOpts): MessageView[] {
  let acc = list;
  fresh.forEach(({ m, seq }, id) => {
    // 読めなくなった（403・404）なら外す。どちらも、後から始めた取得の結果があればそちらに任せる。
    const opts = { ...base, seq };
    acc = m ? upsert(acc, m, opts) : removeAuth(acc, id, opts);
  });
  return acc;
}

/// 一覧 API のページを取り込み、引き直した版を重ねる（`upsert` が `updated_at` の新しい版を残すので、
/// 取得中に配信で反映した新しい版がページの古い版に戻らない。同じ版ならページ・引き直しの版を、添付の
/// 見え方も含めて残す）。
/// `skip`（変わったと分かっているのに引き直せなかった発言）はページの版を使わず、表示からも外す
/// （取り直しが成功したら `upsert` で戻る）。
function mergePage(
  list: MessageView[],
  page: MessageView[],
  fresh: Fresh,
  skip: ReadonlySet<string>,
  auth: UpsertOpts,
): MessageView[] {
  const base = dropFailed(list, skip, auth);
  return applyFresh(
    page.reduce((acc, m) => (skip.has(m.id) ? acc : upsert(acc, m, auth)), base),
    fresh,
    auth,
  );
}

/// 範囲 `h` に入る発言だけを残し、外れたものは id を預かりへ移す（範囲を作り直したとき）。
function keepWindow(list: MessageView[], h: History, held: Held): MessageView[] {
  return list.filter((m) => {
    if (inWindow([], h, m)) return true;
    hold(held, m.id);
    return false;
  });
}

export type StreamStatus = "connecting" | "open" | "reconnecting";

export function useChannel(channelId: string | null, initial: ChannelView | null) {
  const [channel, setChannel] = React.useState<ChannelView | null>(initial);
  const [messages, setMessages] = React.useState<MessageView[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [hasMore, setHasMore] = React.useState(false);
  const [loadingOlder, setLoadingOlder] = React.useState(false);
  const [members, setMembers] = React.useState<MemberView[]>([]);
  const [agentReplies, setAgentReplies] = React.useState<AgentReplyView[]>([]);
  const [left, setLeft] = React.useState(false);
  const [stream, setStream] = React.useState<StreamStatus>("connecting");
  const [threadId, setThreadId] = React.useState<string | null>(null);
  const [thread, setThread] = React.useState<MessageView[]>([]);
  const [threadLoading, setThreadLoading] = React.useState(false);
  const [threadError, setThreadError] = React.useState<string | null>(null);
  /// 自分のエージェントを呼んだ発言（応答＝その後のエージェントの発言・自分だけの回答が届くまで「作成中」）。
  const [agentCall, setAgentCall] = React.useState<{ trigger: string; at: string } | null>(null);

  const threadRef = React.useRef<string | null>(null);
  threadRef.current = threadId;
  const channelRef = React.useRef(channelId);
  channelRef.current = channelId;
  const parentTimers = React.useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const agentTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const history = React.useRef<History>(EMPTY_HISTORY);
  /// 読み込んだ範囲より古い発言への配信の id。そのページを読み込んだときに引き直す。
  const held = React.useRef<Held>(newHeld());
  /// 読み込んだ範囲を作り直すたびに進める（作り直す前に始めた古いページの取得を捨てる）。
  const historyGen = React.useRef(0);
  /// 変わったと分かっている（預かっていた）のに引き直しに失敗した発言（id → 失敗の回数・次に取り直す
  /// 時刻）。表示から外しておき、間隔を空けて取り直す。チャンネルを切り替えたら作り直す。
  const pending = React.useRef(new Map<string, { attempt: number; due: number }>());
  const retryTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const retryRun = React.useRef<() => void>(() => undefined);
  // 発言ごとの、添付の見え方の確定（遅れて届いた古い取得で上書きしない・一覧／単体／スレッドで共有）。
  const authStore = React.useRef<AuthStore>(new Map());
  /// `seq`（取得を始めたときの世代）の取得の結果として上書きする。
  // 本文の版と添付の判定がそろわなかった発言を取り直しに回す（reducer の外で・`markPending` は後で定義）。
  const markPendingRef = React.useRef<(ids: string[]) => void>(() => undefined);
  const mismatch = React.useCallback((id: string) => {
    setTimeout(() => markPendingRef.current([id]), 0);
  }, []);
  const authAt = React.useCallback(
    (seq: number): UpsertOpts => ({ store: authStore.current, seq, mismatch }),
    [mismatch],
  );
  /// 配信・操作の応答の上書き（権限で取り直した結果が伏せた添付を伏せたままにする）。
  const live = React.useCallback((): UpsertOpts => ({ store: authStore.current, mismatch }), [mismatch]);
  /// 権限で取り直した結果を、一覧と開いているスレッドの両方に反映する（表示に出ている側だけ）。
  /// `m` が null なら読めなくなった（403・404）。
  const applyEverywhere = React.useCallback((id: string, m: MessageView | null, opts: UpsertOpts) => {
    const put = (list: MessageView[]) =>
      !list.some((x) => x.id === id) ? list : m ? upsert(list, m, opts) : removeAuth(list, id, opts);
    setMessages(put);
    const open = threadRef.current;
    // スレッドには、親とその返信なら無くても足す（遅れて届いたスレッドの取得で抜けた親を戻す）。
    if (open && (id === open || m?.parent_id === open))
      setThread((t) =>
        t.length === 0 ? t : m ? upsert(t, m, opts) : t.some((x) => x.id === id) ? removeAuth(t, id, opts) : t,
      );
  }, []);

  const refreshChannel = React.useCallback(async () => {
    if (!channelId) return;
    try {
      const c = await getChannel(channelId);
      if (channelRef.current === channelId) setChannel(c);
    } catch (e) {
      if (e instanceof MessagingError && e.status === 404 && channelRef.current === channelId) setLeft(true);
    }
  }, [channelId]);

  const refreshMembers = React.useCallback(async () => {
    if (!channelId) return;
    try {
      const m = await listMembers(channelId);
      if (channelRef.current === channelId) setMembers(m);
    } catch {
      // 参加者が読めない（外された）なら leave で知らせる。ここでは黙る。
    }
  }, [channelId]);

  // 回答一覧は開いた直後・配信の再接続・合図のたびに取り直す。応答の届く順は前後するので、
  // いちばん新しく始めた取得の結果だけを反映する（遅れて届いた古い一覧で上書きしない）。
  const agentRepliesSeq = React.useRef(0);
  const refreshAgentReplies = React.useCallback(async () => {
    if (!channelId) return;
    const seq = ++agentRepliesSeq.current;
    try {
      const r = await listAgentReplies(channelId);
      if (channelRef.current === channelId && agentRepliesSeq.current === seq) setAgentReplies(r);
    } catch {
      // 出せないだけ（チャンネル自体は読める）。
    }
  }, [channelId]);

  const settleAgent = React.useCallback(() => {
    setAgentCall(null);
    if (agentTimer.current) clearTimeout(agentTimer.current);
    agentTimer.current = null;
  }, []);

  /// 親の返信数・最終返信時刻を引き直す（返信が届くたびに呼ぶので少しまとめる）。
  const refreshParent = React.useCallback((parentId: string) => {
    const timers = parentTimers.current;
    const prev = timers.get(parentId);
    if (prev) clearTimeout(prev);
    timers.set(
      parentId,
      setTimeout(() => {
        timers.delete(parentId);
        const target = channelRef.current;
        const auth = authAt(nextSeq());
        getMessage(parentId)
          .then((p) => {
            // 表示先を切り替えた後に届いた前のチャンネルの発言を混ぜない。
            if (p.channel_id !== channelRef.current || channelRef.current !== target) return;
            setMessages((list) => (list.some((x) => x.id === p.id) ? upsert(list, p, auth) : list));
            if (threadRef.current === p.id) setThread((t) => (t.length > 0 ? upsert(t, p, auth) : t));
          })
          .catch(() => undefined);
      }, 300),
    );
  }, [authAt]);

  /// 発言の追加・変更を画面へ反映する（配信と、自分の操作の応答の両方から呼ぶ）。
  const apply = React.useCallback(
    (m: MessageView) => {
      // 表示先を切り替えた後に届いた古い応答（前のチャンネルの投稿・編集）を混ぜない。
      if (m.channel_id !== channelRef.current) return;
      if (!m.parent_id) {
        setMessages((list) => {
          if (inWindow(list, history.current, m)) return upsert(list, m, live());
          hold(held.current, m.id);
          return list;
        });
        if (threadRef.current === m.id) setThread((t) => (t.length > 0 ? upsert(t, m, live()) : t));
      } else {
        if (threadRef.current === m.parent_id) setThread((t) => upsert(t, m, live()));
        refreshParent(m.parent_id);
      }
    },
    [refreshParent, live],
  );

  /// 取り直しの時計を、いちばん早く取り直す発言に合わせて掛け直す。
  const scheduleRetry = React.useCallback(() => {
    if (retryTimer.current) clearTimeout(retryTimer.current);
    retryTimer.current = null;
    let due = Infinity;
    pending.current.forEach((p) => {
      due = Math.min(due, p.due);
    });
    if (due === Infinity) return;
    retryTimer.current = setTimeout(() => retryRun.current(), Math.max(0, due - Date.now()));
  }, []);

  /// 引き直しに失敗した発言を取り直しに回す（既に回っていれば失敗の回数を引き継ぐ）。
  const markPending = React.useCallback(
    (ids: string[]) => {
      if (ids.length === 0) return;
      const store = pending.current;
      for (const id of ids) {
        const attempt = (store.get(id)?.attempt ?? -1) + 1;
        store.set(id, { attempt, due: Date.now() + RETRY_DELAYS[Math.min(attempt, RETRY_DELAYS.length - 1)] });
      }
      scheduleRetry();
    },
    [scheduleRetry],
  );
  markPendingRef.current = markPending;

  // 取り直す時刻になった発言を引き直す。成功したら（今の範囲に入るなら）表示へ足し、403・404 なら外す。
  // 引き直した版はその発言の今の版なので、範囲を作り直していても捨てず、範囲に入るかだけ確かめ直す
  // （外れていれば預かり、そのページを読み込んだときに引き直す）。
  retryRun.current = () => {
    retryTimer.current = null;
    const store = pending.current;
    const target = channelRef.current;
    const now = Date.now();
    const ids: string[] = [];
    store.forEach((p, id) => {
      if (p.due > now) return;
      ids.push(id);
      p.due = Infinity; // 取得中は二重に取り直さない。
    });
    scheduleRetry();
    if (ids.length === 0) return;
    void refetch(ids).then(({ fresh, failed, seq }) => {
      const auth = authAt(seq);
      if (channelRef.current !== target || pending.current !== store) return;
      // ページの取り込み（`settle`）が先に引き取った発言は、そちらの結果に任せる。
      const own = new Map([...fresh].filter(([id]) => store.has(id)));
      own.forEach((_, id) => store.delete(id));
      markPending(failed.filter((id) => store.has(id)));
      if (own.size === 0) return;
      const h = history.current;
      const hs = held.current;
      // 最上位の発言は本流の一覧へ、返信は開いているスレッドへだけ反映する（返信を本流に足さない）。
      setMessages((list) => retriedIntoList(list, own, target, h, hs, auth));
      const open = threadRef.current;
      if (open) setThread((t) => retriedIntoThread(t, own, open, target, auth));
    });
  };

  /// 取り込む前のページについて、預かっていた発言（と取り直し待ちの発言）を引き直す（`since` は取得を
  /// 始めたときの `dropped`）。引き直しの間（まだ範囲外の間）に別の発言への配信が届いて預かられたら、
  /// ページの版（削除前の本文など）で表示しないよう、取り込む前にその発言も引き直す（`SETTLE_ROUNDS`
  /// 回まで。使い切っても預かりが増えたら、その発言は取り直しに回す）。引き直せなかった発言は `skip`
  /// に入れ、ページの版で表示せず取り直しに回す（取り直しが成功したら表示へ足す）。返す `since` は最後に
  /// 預かりを確かめたときの `dropped`（取り込んだ後に `followUp` で拾う）。
  const settle = React.useCallback(
    async (page: MessageView[], since: number) => {
      const fresh: Fresh = new Map();
      const skip = new Set<string>();
      // 取り込みを始めたときの表示先と取り直しの登録先。引き直しを待つ間に表示先が変わったら、前の
      // チャンネルの発言を今の取り直しに登録しない（呼び出し側も表示先を確かめて取り込みをやめる）。
      const target = channelRef.current;
      const store = pending.current;
      const moved = () => channelRef.current !== target || pending.current !== store;
      // 預かり（と取り直し待ち）から、このページの引き直す発言を取り出す。この取り込みで引き直せず
      // 取り直しに回した発言（`skip`）は、取り直しの間隔を守ってそちらに任せる。
      const take = (from: number) => {
        const ids = takeHeld(held.current, page, from).filter((id) => !skip.has(id));
        for (const m of page) {
          if (store.has(m.id) && !skip.has(m.id) && !ids.includes(m.id)) ids.push(m.id);
        }
        ids.forEach((id) => store.delete(id));
        return ids;
      };
      let from = since;
      for (let round = 0; ; round++) {
        const ids = take(from);
        from = held.current.dropped;
        if (ids.length === 0) break;
        if (round >= SETTLE_ROUNDS) {
          // 引き直す間にも配信が届き続けた。ページの版では表示せず、取り直しに回す。
          for (const id of ids) {
            fresh.delete(id);
            skip.add(id);
          }
          markPending(ids);
          break;
        }
        const r = await refetch(ids);
        if (moved()) break;
        r.fresh.forEach((entry, id) => {
          fresh.set(id, entry);
          skip.delete(id);
        });
        for (const id of r.failed) {
          fresh.delete(id);
          skip.add(id);
        }
        markPending(r.failed);
      }
      return { fresh, skip: skip as ReadonlySet<string>, since: from };
    },
    [markPending],
  );

  /// 取り込んだページについて、引き直しの間（まだ範囲外だった間）に届いた配信の発言を引き直す。
  /// 取り込んだ後はそのページの配信は直接反映されるので、拾うのはこの一度だけでよい。引き直せなかった
  /// 発言はページの古い版で表示されているので、表示から外して取り直しに回す。
  const followUp = React.useCallback(
    (target: string, page: MessageView[], since: number) => {
      const ids = takeHeld(held.current, page, since);
      if (ids.length === 0) return;
      const gen = historyGen.current;
      void refetch(ids).then(({ fresh, failed, seq }) => {
        if (channelRef.current !== target) return;
        markPending(failed);
        const gone = new Set(failed);
        setMessages((list) => dropFailed(list, gone, authAt(seq)));
        if (historyGen.current !== gen) return;
        setMessages((list) => {
          // 表示から外れた発言（範囲の作り直し）は足し戻さない。
          const known = new Map([...fresh].filter(([id]) => list.some((x) => x.id === id)));
          return applyFresh(list, known, live());
        });
        // 開いているスレッドの親も同じ結果にそろえる（一覧とスレッドで表示の状態を共有する）。
        const open = threadRef.current;
        const e = open ? fresh.get(open) : undefined;
        if (open && e) applyEverywhere(open, e.m, { ...live(), seq: e.seq });
      });
    },
    [markPending, authAt, live, applyEverywhere],
  );

  /// 最新のページと開いているスレッドを引き直して取り込む（配信の繋ぎ直しの後）。読み込み済みの
  /// 古いページは残す。ただし最新のページが読み込み済みの範囲と繋がらない（切れていた間に 1 ページ
  /// 以上投稿された）ときは、間が抜けたまま次のページの境界を決められないので、範囲を最新のページから
  /// 作り直す（古いページはスクロールで読み直す）。
  const resync = React.useCallback(async () => {
    if (!channelId) return;
    const gen = historyGen.current;
    const parentId = threadRef.current;
    try {
      const since = held.current.dropped;
      const auth = authAt(nextSeq());
      const page = await listMessages(channelId, undefined, PAGE);
      if (channelRef.current !== channelId || historyGen.current !== gen || page.length === 0) return;
      const { fresh, skip, since: settled } = await settle(page, since);
      if (channelRef.current !== channelId || historyGen.current !== gen) return;
      const oldest = pageOldest(page);
      const newest = pageNewest(page);
      // 繋がるかは表示（配信で最新の発言が先に入りうる）ではなく、一覧 API で確かめた最新の発言と比べる。
      const known = history.current.newest;
      const gap = page.length >= PAGE && oldest !== null && known !== null && compareKey(oldest, known) > 0;
      if (gap || history.current.oldest === null) {
        const h: History = { oldest, newest, more: page.length >= PAGE };
        history.current = h;
        historyGen.current += 1;
        setHasMore(h.more);
        const store = held.current;
        setMessages((current) => mergePage(keepWindow(current, h, store), page, fresh, skip, auth));
      } else {
        const cur = history.current;
        history.current = {
          ...cur,
          newest: cur.newest === null || (newest !== null && compareKey(newest, cur.newest) > 0) ? newest : cur.newest,
        };
        setMessages((current) => mergePage(current, page, fresh, skip, auth));
      }
      followUp(channelId, page, settled);
    } catch {
      // 次の繋ぎ直しで引き直す。
    }
    if (parentId && threadRef.current === parentId) {
      try {
        const tauth = authAt(nextSeq());
        const t = await getThread(channelId, parentId);
        if (threadRef.current === parentId && channelRef.current === channelId) {
          setThread((cur) => t.reduce((acc, m) => upsert(acc, m, tauth), cur));
          // スレッドの取得で分かった親の添付の見え方を、一覧の親にも当てる。
          const parent = t.find((m) => m.id === parentId);
          if (parent) setMessages((list) => (list.some((x) => x.id === parentId) ? upsert(list, parent, tauth) : list));
        }
      } catch {
        // スレッドは開き直せば読み直す。
      }
    }
  }, [channelId, settle, followUp, authAt]);

  // チャンネルを開いたら読み込み、購読する。
  React.useEffect(() => {
    setChannel(initial && initial.id === channelId ? initial : null);
    setMessages([]);
    setMembers([]);
    setAgentReplies([]);
    setLeft(false);
    setError(null);
    setHasMore(false);
    history.current = EMPTY_HISTORY;
    held.current = newHeld();
    historyGen.current += 1;
    pending.current = new Map();
    if (retryTimer.current) clearTimeout(retryTimer.current);
    retryTimer.current = null;
    setThreadId(null);
    setThread([]);
    settleAgent();
    if (!channelId) return;
    let active = true;
    setLoading(true);
    const since = held.current.dropped;
    const auth = authAt(nextSeq());
    Promise.all([getChannel(channelId), listMessages(channelId, undefined, PAGE)])
      .then(async ([c, page]) => {
        if (!active) return;
        setChannel(c);
        const { fresh, skip, since: settled } = await settle(page, since);
        if (!active) return;
        const h: History = { oldest: pageOldest(page), newest: pageNewest(page), more: page.length >= PAGE };
        history.current = h;
        // 先に配信で反映した新しい版を、古いスナップショットで上書きしない（id と updated_at で合わせる）。
        // 読み込み前に配信で届いた範囲外の古い発言は預かりへ移す（範囲が決まるまでは振り分けられないため）。
        const store = held.current;
        setMessages((current) => mergePage(keepWindow(current, h, store), page, fresh, skip, auth));
        setHasMore(h.more);
        followUp(channelId, page, settled);
      })
      .catch((e: unknown) => {
        if (!active) return;
        if (e instanceof MessagingError && e.status === 404) setError("このチャンネルは見つからないか、読む権限がありません。");
        else setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => active && setLoading(false));
    void refreshMembers();
    void refreshAgentReplies();

    setStream("connecting");
    const close = subscribeChannel(channelId, {
      onMessage: (m) => active && apply(m),
      onAgentReply: () => {
        if (!active) return;
        void refreshAgentReplies();
      },
      onChannel: () => {
        if (!active) return;
        void refreshChannel();
        void refreshMembers();
      },
      onLeave: () => active && setLeft(true),
      onOpen: (reconnected) => {
        if (!active) return;
        setStream("open");
        // 切れていた間に届いた自分だけの回答を拾い直す。
        void refreshAgentReplies();
        // 配信の再開点（`since`）は端末の時計に依るので、切れていた間の発言を取りこぼしうる。
        // 繋ぎ直したら最新のページと開いているスレッドを引き直して取り込む。
        if (reconnected) void resync();
      },
      onError: () => active && setStream("reconnecting"),
    });
    const timers = parentTimers.current;
    return () => {
      active = false;
      close();
      timers.forEach(clearTimeout);
      timers.clear();
      if (retryTimer.current) clearTimeout(retryTimer.current);
      retryTimer.current = null;
    };
    // `initial` は開いた瞬間の表示用（変わっても読み直さない）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [channelId]);

  const loadOlder = React.useCallback(async () => {
    if (!channelId || loadingOlder || !hasMore) return;
    // 次のページの境界は表示の先頭ではなく、一覧 API から得た最古の発言（配信の反映で動かない）。
    const before = history.current.oldest;
    if (!before) return;
    const gen = historyGen.current;
    setLoadingOlder(true);
    try {
      // 境界は `(created_at, id)`（同じ時刻の発言をページの継ぎ目で落とさない）。
      const since = held.current.dropped;
      const auth = authAt(nextSeq());
      const page = await listMessages(channelId, before.created_at, PAGE, before.id);
      if (channelRef.current !== channelId || historyGen.current !== gen) return;
      const { fresh, skip, since: settled } = await settle(page, since);
      if (channelRef.current !== channelId || historyGen.current !== gen) return;
      const oldest = pageOldest(page);
      const more = page.length >= PAGE;
      history.current = {
        ...history.current,
        oldest: oldest !== null && compareKey(oldest, before) < 0 ? oldest : before,
        more,
      };
      setMessages((list) => mergePage(list, page, fresh, skip, auth));
      setHasMore(more);
      followUp(channelId, page, settled);
      // 全部読み込んだら範囲外は無い（預かりの残りは消えた発言への配信）。
      if (!more) held.current.ids.clear();
    } catch {
      // 次のスクロールで引き直す。
    } finally {
      setLoadingOlder(false);
    }
  }, [channelId, loadingOlder, hasMore, settle, followUp, authAt]);

  const openThread = React.useCallback(
    (parentId: string | null) => {
      setThreadId(parentId);
      setThread([]);
      setThreadError(null);
      if (!parentId || !channelId) return;
      setThreadLoading(true);
      const auth = authAt(nextSeq());
      getThread(channelId, parentId)
        .then((t) => {
          // 取得中に配信で届いた返信・編集を失わないよう、上書きではなく取り込む（新しい版を残す）。
          if (threadRef.current === parentId && channelRef.current === channelId) {
            setThread((cur) => t.reduce((acc, m) => upsert(acc, m, auth), cur));
            // スレッドの取得で分かった親の添付の見え方を、一覧の親にも当てる。
            const parent = t.find((m) => m.id === parentId);
            if (parent) setMessages((list) => (list.some((x) => x.id === parentId) ? upsert(list, parent, auth) : list));
          }
        })
        .catch((e: unknown) => {
          if (threadRef.current === parentId) setThreadError(e instanceof Error ? e.message : String(e));
        })
        .finally(() => setThreadLoading(false));
    },
    [channelId, authAt],
  );

  /// 自分のエージェントを呼んだ（応答が届くまで「作成中」を出す・届かなければ 2 分で消す）。
  /// 応答は投稿の応答より先に配信で届くことがあるので、「届いたか」は状態から導く。
  const expectAgent = React.useCallback((trigger: MessageView) => {
    setAgentCall({ trigger: trigger.id, at: trigger.created_at });
    if (agentTimer.current) clearTimeout(agentTimer.current);
    agentTimer.current = setTimeout(() => setAgentCall(null), 120_000);
  }, []);

  const agentPending =
    agentCall !== null &&
    !agentReplies.some((r) => r.trigger_message_id === agentCall.trigger) &&
    ![...messages, ...thread].some((m) => m.author.kind === "assistant" && compareTime(m.created_at, agentCall.at) >= 0);

  return {
    channel,
    setChannel,
    messages,
    loading,
    error,
    hasMore,
    loadingOlder,
    loadOlder,
    members,
    setMembers,
    agentReplies,
    left,
    stream,
    threadId,
    thread,
    threadLoading,
    threadError,
    openThread,
    agentPending,
    expectAgent,
    apply,
    refreshChannel,
    refreshMembers,
    refreshAgentReplies,
  };
}
