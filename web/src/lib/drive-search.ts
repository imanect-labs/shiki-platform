/// ドライブ横断検索の統合レイヤ。
///
/// 検索結果 = **名前一致**（`GET /nodes?q=`・フォルダ/ファイル）∪ **内容一致**
/// （`POST /search`・permission-aware RAG のチャンクをファイル単位へ集約）。
/// どちらもサーバ側で権限フィルタ済み（読めないものは返らない）。
import * as React from "react";

import type { NodeResponse } from "./storage";
import { listChildrenUpTo } from "./storage";
import { searchDocuments, SearchApiError } from "./search";

/// 内容一致のファイル（チャンクを file 単位に集約した最良ヒット）。
export type ContentHit = {
  fileId: string;
  fileName: string;
  /// ドライブでの遷移先（親フォルダ）。ルート直下は null。
  folderId: string | null;
  /// 最良チャンクのスコア（0..1・rerank 順位由来）。
  score: number;
  /// 最良チャンクの本文（一覧のスニペット表示用）。
  snippet: string;
};

/// 統合結果の 1 行（フォルダ/ファイル混在・スコア降順で表示する）。
export type DriveSearchItem = {
  id: string;
  kind: "folder" | "file";
  name: string;
  /// 選択時の遷移先フォルダ（フォルダ自身 or ファイルの親）。
  targetFolderId: string | null;
  /// 内容一致のときのみ（名前一致のみの行は undefined）。
  snippet?: string;
  score: number;
};

/// 内容一致検索の状態。
/// - `failed`: 一時的な失敗（BFF の中継が上流に届かない `upstream_unavailable` などコード付きの 503・通信断など）。次の検索で再試行する。
/// - `unavailable`: サーバがコード無しの 503 を返した（RAG の無効設定か依存先の停止。サーバの本文では区別できない）。
///   少しの間だけ問い合わせを控え、その後の検索で再確認する（永久には止めない）。
export type ContentSearchStatus = "idle" | "loading" | "ok" | "failed" | "unavailable";

/// サーバの 503 のあと、問い合わせを控える時間（ミリ秒）。過ぎれば次の検索で再確認する。
export const CONTENT_SEARCH_RECHECK_MS = 60_000;

/// 失敗を一時的なもの（次の検索で再試行）とサーバが利用不可と答えたものに分ける。
/// 「利用不可」はサーバ自身のコード無しの 503（`rag.enabled=false` など）だけ。`upstream_unavailable` を含め、
/// コード付きの 503 は理由が分かる一時的な失敗として扱い、問い合わせを控えない。
export function classifyContentSearchError(e: unknown): "failed" | "unavailable" {
  if (e instanceof SearchApiError && e.status === 503 && e.code === null) {
    return "unavailable";
  }
  return "failed";
}

/// 一時的な失敗の `Retry-After` を守る上限（秒）。これより長い値でも、この時間を過ぎれば次の検索で送る。
export const CONTENT_SEARCH_MAX_RETRY_AFTER_SEC = 30;

/// 内容一致検索（RAG）。失敗しても以後の検索を止めない（失敗は `status` で返し、画面が「本文は検索できなかった」と出す）。
/// 一時的な失敗に `Retry-After` が付いていれば、次の検索語の問い合わせはその時刻まで遅らせる（捨てはしない）。
export function useContentSearch(query: string, enabled: boolean) {
  const [hits, setHits] = React.useState<ContentHit[]>([]);
  const [status, setStatus] = React.useState<ContentSearchStatus>("idle");
  const seq = React.useRef(0);
  /// サーバがコード無しの 503 を返した時刻（この時刻から CONTENT_SEARCH_RECHECK_MS の間は問い合わせない）。
  const unavailableAt = React.useRef<number | null>(null);
  /// 一時的な失敗の `Retry-After` が明ける時刻（ミリ秒）。それまでは次の問い合わせを待たせる。
  const retryNotBefore = React.useRef(0);

  React.useEffect(() => {
    const q = query.trim();
    // 検索語が変わったら前の結果は捨てる（新しい検索語の行に古い一致を混ぜない）。
    setHits([]);
    if (!enabled || !q) {
      ++seq.current;
      setStatus("idle");
      return;
    }
    const mySeq = ++seq.current;
    if (unavailableAt.current !== null) {
      if (Date.now() - unavailableAt.current < CONTENT_SEARCH_RECHECK_MS) {
        setStatus("unavailable");
        return;
      }
      unavailableAt.current = null;
    }
    setStatus("loading");
    const run = async () => {
      try {
        const res = await searchDocuments({ query: q, top_k: 20, mode: "hybrid" });
        if (mySeq !== seq.current) return;
        // チャンク → ファイル集約（最良スコアのチャンクを代表にする）。
        const byFile = new Map<string, ContentHit>();
        for (const r of res.results) {
          const prev = byFile.get(r.file_id);
          if (!prev || r.score > prev.score) {
            byFile.set(r.file_id, {
              fileId: r.file_id,
              fileName: r.file_name,
              folderId: r.folder_id ?? null,
              score: r.score,
              snippet: r.content,
            });
          }
        }
        setHits([...byFile.values()].sort((a, b) => b.score - a.score));
        setStatus("ok");
      } catch (e) {
        if (mySeq !== seq.current) return;
        setHits([]);
        const kind = classifyContentSearchError(e);
        if (kind === "unavailable") unavailableAt.current = Date.now();
        if (e instanceof SearchApiError && e.retryAfterSec !== null) {
          const sec = Math.min(e.retryAfterSec, CONTENT_SEARCH_MAX_RETRY_AFTER_SEC);
          retryNotBefore.current = Date.now() + sec * 1000;
        }
        setStatus(kind);
      }
    };
    const wait = retryNotBefore.current - Date.now();
    if (wait <= 0) {
      void run();
      return;
    }
    // 検索語がさらに変わったら、待っている問い合わせは送らずに捨てる。
    const timer = setTimeout(() => void run(), wait);
    return () => clearTimeout(timer);
  }, [query, enabled]);

  return { hits, status, loading: status === "loading" };
}

/// 名前一致（フォルダ/ファイル横断・パレット等の要約表示用）。先頭の `limit` 件だけを読む。
///
/// 見えるものが ListObjects の上限を超える人では、サーバーが 0 件のページに続きの位置だけを付けて返すことがある
/// （BUG-187）。ドライブの画面と同じく続きを数回たどり、それでも `limit` 件に届かずに続きが残ったら `incomplete` を
/// 立てる（パレットは名前一致が無いように見せず、ドライブで続きを探す口を出す）。語が変わったら前の読み込みを止める。
export function useNameSearch(query: string, enabled: boolean, limit = 6) {
  const [nodes, setNodes] = React.useState<NodeResponse[]>([]);
  const [incomplete, setIncomplete] = React.useState(false);
  const [loading, setLoading] = React.useState(false);
  const seq = React.useRef(0);

  React.useEffect(() => {
    const q = query.trim();
    if (!enabled || !q) {
      setNodes([]);
      setIncomplete(false);
      setLoading(false);
      return;
    }
    const mySeq = ++seq.current;
    const controller = new AbortController();
    setLoading(true);
    void (async () => {
      try {
        const page = await listChildrenUpTo({
          q,
          want: limit,
          sort: "name",
          desc: false,
          signal: controller.signal,
        });
        if (mySeq !== seq.current) return;
        const found = page.items.slice(0, limit);
        setNodes(found);
        setIncomplete(Boolean(page.next_cursor) && found.length < limit);
      } catch {
        if (mySeq !== seq.current) return;
        setNodes([]);
        setIncomplete(false);
      } finally {
        if (mySeq === seq.current) setLoading(false);
      }
    })();
    return () => controller.abort();
  }, [query, enabled, limit]);

  return { nodes, incomplete, loading };
}

/// 名前一致＋内容一致をスコア降順の単一リストへ統合する。
///
/// 名前一致はバックエンドがスコアを持たないため 1.0（最上位帯）として扱い、
/// 同一ファイルが両方に出た場合は名前一致の位置を保ちつつスニペットを付ける。
export function mergeSearchResults(
  nodes: NodeResponse[],
  hits: ContentHit[],
  max?: number,
): DriveSearchItem[] {
  const items: DriveSearchItem[] = nodes.map((n) => ({
    id: n.id,
    kind: n.kind === "folder" ? "folder" : "file",
    name: n.name,
    targetFolderId: n.kind === "folder" ? n.id : (n.parent_id ?? null),
    score: 1.0,
  }));
  const seen = new Set(items.map((i) => i.id));
  for (const h of hits) {
    const existing = items.find((i) => i.id === h.fileId);
    if (existing) {
      existing.snippet = h.snippet;
      continue;
    }
    if (seen.has(h.fileId)) continue;
    seen.add(h.fileId);
    items.push({
      id: h.fileId,
      kind: "file",
      name: h.fileName,
      targetFolderId: h.folderId,
      snippet: h.snippet,
      score: h.score,
    });
  }
  items.sort((a, b) => b.score - a.score);
  return max ? items.slice(0, max) : items;
}
