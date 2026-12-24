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

/// id で上書き（無ければ足して `(created_at, id)` の順に並べ直す）。`updated_at` が同じなら後から
/// 渡した版を残すので、ページの取り込みでは一覧 API・単体取得の版（閲覧者の今の権限で作った版）を
/// 後に渡す。
function upsert(list: MessageView[], m: MessageView): MessageView[] {
  const i = list.findIndex((x) => x.id === m.id);
  if (i >= 0) {
    // 古い版で新しい版を上書きしない（配信と操作の応答が前後しても戻らない）。
    if (compareTime(list[i].updated_at, m.updated_at) > 0) return list;
    const next = list.slice();
    next[i] = m;
    return next;
  }
  const next = [...list, m];
  next.sort(compareKey);
  return next;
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

/// 引き直した結果（id → 今の版。null は読めなくなった＝表示から外す）。取得に失敗したものは入れず、
/// 預かりへ戻す（ページの版のまま表示し、次にその発言を含むページを読み込んだときに引き直す）。
type Fresh = Map<string, MessageView | null>;

/// 発言を単体で引き直す（単体取得は閲覧者の今の権限で添付の見え方を決める）。同時取得数を絞る。
async function refetch(ids: string[], held: Held): Promise<Fresh> {
  const out: Fresh = new Map();
  let next = 0;
  const worker = async () => {
    while (next < ids.length) {
      const id = ids[next++];
      try {
        out.set(id, await getMessage(id));
      } catch (e) {
        // 削除は論理削除で単体取得に残るので、404・403 は読めなくなった（期限切れ・権限の剥奪）。
        if (e instanceof MessagingError && (e.status === 404 || e.status === 403)) out.set(id, null);
        else hold(held, id);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(REFETCH_CONCURRENCY, ids.length) }, worker));
  return out;
}

/// 引き直した版を重ねる（読めなくなったものは外す）。
function applyFresh(list: MessageView[], fresh: Fresh): MessageView[] {
  let acc = list;
  fresh.forEach((m, id) => {
    acc = m ? upsert(acc, m) : acc.some((x) => x.id === id) ? acc.filter((x) => x.id !== id) : acc;
  });
  return acc;
}

/// 一覧 API のページを取り込み、引き直した版を重ねる（`upsert` が `updated_at` の新しい版を残すので、
/// 取得中に配信で反映した新しい版がページの古い版に戻らない。同じ版ならページ・引き直しの版を残す）。
function mergePage(list: MessageView[], page: MessageView[], fresh: Fresh): MessageView[] {
  return applyFresh(
    page.reduce((acc, m) => upsert(acc, m), list),
    fresh,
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
        getMessage(parentId)
          .then((p) => {
            setMessages((list) => (list.some((x) => x.id === p.id) ? upsert(list, p) : list));
            if (threadRef.current === p.id) setThread((t) => (t.length > 0 ? upsert(t, p) : t));
          })
          .catch(() => undefined);
      }, 300),
    );
  }, []);

  /// 発言の追加・変更を画面へ反映する（配信と、自分の操作の応答の両方から呼ぶ）。
  const apply = React.useCallback(
    (m: MessageView) => {
      // 表示先を切り替えた後に届いた古い応答（前のチャンネルの投稿・編集）を混ぜない。
      if (m.channel_id !== channelRef.current) return;
      if (!m.parent_id) {
        setMessages((list) => {
          if (inWindow(list, history.current, m)) return upsert(list, m);
          hold(held.current, m.id);
          return list;
        });
        if (threadRef.current === m.id) setThread((t) => (t.length > 0 ? upsert(t, m) : t));
      } else {
        if (threadRef.current === m.parent_id) setThread((t) => upsert(t, m));
        refreshParent(m.parent_id);
      }
    },
    [refreshParent],
  );

  /// 取り込む前のページについて、預かっていた発言を引き直す（`since` は取得を始めたときの `dropped`）。
  /// 引き直しの間に届いた配信は、取り込んだ後に `followUp` で拾う（返す `since` は引き直しを始めた
  /// ときの `dropped`）。
  const settle = React.useCallback(async (page: MessageView[], since: number) => {
    const ids = takeHeld(held.current, page, since);
    const next = held.current.dropped;
    const fresh = ids.length > 0 ? await refetch(ids, held.current) : new Map<string, MessageView | null>();
    return { fresh, since: next };
  }, []);

  /// 取り込んだページについて、引き直しの間（まだ範囲外だった間）に届いた配信の発言を引き直す。
  /// 取り込んだ後はそのページの配信は直接反映されるので、拾うのはこの一度だけでよい。
  const followUp = React.useCallback((target: string, page: MessageView[], since: number) => {
    const ids = takeHeld(held.current, page, since);
    if (ids.length === 0) return;
    const gen = historyGen.current;
    void refetch(ids, held.current).then((fresh) => {
      if (channelRef.current !== target || historyGen.current !== gen) return;
      setMessages((list) => {
        // 表示から外れた発言（範囲の作り直し）は足し戻さない。
        const known = new Map([...fresh].filter(([id]) => list.some((x) => x.id === id)));
        return applyFresh(list, known);
      });
    });
  }, []);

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
      const page = await listMessages(channelId, undefined, PAGE);
      if (channelRef.current !== channelId || historyGen.current !== gen || page.length === 0) return;
      const { fresh, since: settled } = await settle(page, since);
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
        setMessages((current) => mergePage(keepWindow(current, h, store), page, fresh));
      } else {
        const cur = history.current;
        history.current = {
          ...cur,
          newest: cur.newest === null || (newest !== null && compareKey(newest, cur.newest) > 0) ? newest : cur.newest,
        };
        setMessages((current) => mergePage(current, page, fresh));
      }
      followUp(channelId, page, settled);
    } catch {
      // 次の繋ぎ直しで引き直す。
    }
    if (parentId && threadRef.current === parentId) {
      try {
        const t = await getThread(channelId, parentId);
        if (threadRef.current === parentId) setThread((cur) => t.reduce(upsert, cur));
      } catch {
        // スレッドは開き直せば読み直す。
      }
    }
  }, [channelId, settle, followUp]);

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
    setThreadId(null);
    setThread([]);
    settleAgent();
    if (!channelId) return;
    let active = true;
    setLoading(true);
    const since = held.current.dropped;
    Promise.all([getChannel(channelId), listMessages(channelId, undefined, PAGE)])
      .then(async ([c, page]) => {
        if (!active) return;
        setChannel(c);
        const { fresh, since: settled } = await settle(page, since);
        if (!active) return;
        const h: History = { oldest: pageOldest(page), newest: pageNewest(page), more: page.length >= PAGE };
        history.current = h;
        // 先に配信で反映した新しい版を、古いスナップショットで上書きしない（id と updated_at で合わせる）。
        // 読み込み前に配信で届いた範囲外の古い発言は預かりへ移す（範囲が決まるまでは振り分けられないため）。
        const store = held.current;
        setMessages((current) => mergePage(keepWindow(current, h, store), page, fresh));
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
      const page = await listMessages(channelId, before.created_at, PAGE, before.id);
      if (channelRef.current !== channelId || historyGen.current !== gen) return;
      const { fresh, since: settled } = await settle(page, since);
      if (channelRef.current !== channelId || historyGen.current !== gen) return;
      const oldest = pageOldest(page);
      const more = page.length >= PAGE;
      history.current = {
        ...history.current,
        oldest: oldest !== null && compareKey(oldest, before) < 0 ? oldest : before,
        more,
      };
      setMessages((list) => mergePage(list, page, fresh));
      setHasMore(more);
      followUp(channelId, page, settled);
      // 全部読み込んだら範囲外は無い（預かりの残りは消えた発言への配信）。
      if (!more) held.current.ids.clear();
    } catch {
      // 次のスクロールで引き直す。
    } finally {
      setLoadingOlder(false);
    }
  }, [channelId, loadingOlder, hasMore, settle, followUp]);

  const openThread = React.useCallback(
    (parentId: string | null) => {
      setThreadId(parentId);
      setThread([]);
      setThreadError(null);
      if (!parentId || !channelId) return;
      setThreadLoading(true);
      getThread(channelId, parentId)
        .then((t) => {
          // 取得中に配信で届いた返信・編集を失わないよう、上書きではなく取り込む（新しい版を残す）。
          if (threadRef.current === parentId) setThread((cur) => t.reduce(upsert, cur));
        })
        .catch((e: unknown) => {
          if (threadRef.current === parentId) setThreadError(e instanceof Error ? e.message : String(e));
        })
        .finally(() => setThreadLoading(false));
    },
    [channelId],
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
