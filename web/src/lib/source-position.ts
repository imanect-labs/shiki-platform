/// 圧縮後の JS の位置を、ビルドの対応表（source map）で `src/` 以下のファイルと行に戻す。サーバーだけで使う。
///
/// 対応表は next.config.mjs がブラウザから取れない `.next/source-maps` に作る。`file` は受け口の検査
/// （`parseClientError`）を通った、このビルドに実在する名前だけを渡す。対応表が無い・壊れている・上限を超えるときは
/// undefined を返し、記録は圧縮後の位置だけになる。
import { readFile, stat } from "node:fs/promises";
import { SourceMap, type SourceMapPayload } from "node:module";

import type { ClientErrorReport, ErrorPosition } from "./web-error";

/// 元の位置。`src_file` は `src/` で始まる、web/ からのパス。
export type SourcePosition = { src_file: string; src_line: number; src_column: number };

export type SourcePositionLimits = {
  /// 読む対応表 1 つの大きさ（バイト）。
  maxFileBytes: number;
  /// 覚えておく対応表の合計（ファイルの大きさで数える。展開すると、メモリでは 20 倍近くになる）。
  maxCachedBytes: number;
  /// 1 分間に新しく読む数。覚えておける量を超える種類の名前を送り続けられても、展開で CPU を使い切らせない。
  maxLoadsPerMinute: number;
  /// 新しい対応表の読み込みを待つ数と時間（ms）。超えた分は、記録を遅らせずに圧縮後の位置だけにする。
  maxWaiting: number;
  maxWaitMs: number;
};

/// いまのビルドでは、最大の対応表が 0.4MB・全部（634 個）で 9.4MB・いちばん重いものの展開が 20ms 弱（2026-12 に計測）。
const DEFAULT_LIMITS: SourcePositionLimits = {
  maxFileBytes: 2 * 1024 * 1024,
  maxCachedBytes: 4 * 1024 * 1024,
  maxLoadsPerMinute: 20,
  maxWaiting: 8,
  maxWaitMs: 1000,
};

/// 元のファイル名の形。対応表の中身も、そのままは信用しない。
const SRC_FILE = /^src\/[A-Za-z0-9_\-./()[\]]{1,200}$/;

type Entry = { map: SourceMap | null; bytes: number };

/// `root`（対応表の置き場所）から読む関数を作る。覚えておく分はこの関数ごとに持つ。
export function sourcePositions(
  root: string,
  limits: SourcePositionLimits = DEFAULT_LIMITS,
): (position: ErrorPosition) => Promise<SourcePosition | undefined> {
  // Map は入れた順を保つので、使うたびに入れ直せば先頭がいちばん長く使っていないものになる。
  const cache = new Map<string, Entry>();
  let cachedBytes = 0;
  let windowStart = 0;
  let loads = 0;
  // 読み込みは 1 つずつにする（同じ対応表を同時に二重に読まない・一度に多くのメモリを使わない）。
  let queue: Promise<unknown> = Promise.resolve();
  let waiting = 0;

  function cached(file: string): Entry | undefined {
    const hit = cache.get(file);
    if (hit) {
      cache.delete(file);
      cache.set(file, hit);
    }
    return hit;
  }

  async function load(file: string): Promise<SourceMap | null> {
    // 順番を待つ間に、同じ対応表が読み終わっていることがある。
    const hit = cached(file);
    if (hit) return hit.map;
    const now = Date.now();
    if (now - windowStart >= 60_000) {
      windowStart = now;
      loads = 0;
    }
    if (loads >= limits.maxLoadsPerMinute) return null;
    loads += 1;
    const entry = await read(`${root}/static/${file}.map`, limits.maxFileBytes);
    cache.set(file, entry);
    cachedBytes += entry.bytes;
    for (const [oldest, { bytes }] of cache) {
      if (cachedBytes <= limits.maxCachedBytes) break;
      cache.delete(oldest);
      cachedBytes -= bytes;
    }
    return entry.map;
  }

  /// 順番を待って読む。待つ数か時間の上限を超えたら null（読み込みは続け、終われば次から使う）。
  async function loadInTurn(file: string): Promise<SourceMap | null> {
    if (waiting >= limits.maxWaiting) return null;
    waiting += 1;
    const loading = queue.then(() => load(file)).finally(() => (waiting -= 1));
    queue = loading.catch(() => {});
    let timer: NodeJS.Timeout | undefined;
    const timeout = new Promise<null>((resolve) => (timer = setTimeout(() => resolve(null), limits.maxWaitMs)));
    try {
      return await Promise.race([loading, timeout]);
    } finally {
      clearTimeout(timer);
    }
  }

  return async (position) => {
    try {
      // 覚えているものは、ほかの対応表の読み込みを待たずに使う。
      const hit = cached(position.file);
      const map = hit ? hit.map : await loadInTurn(position.file);
      return map ? originOf(map, position) : undefined;
    } catch {
      return undefined;
    }
  };
}

/// 読めなかったことも覚える（ビルドの後は変わらないので、同じ失敗をくり返さない）。
async function read(path: string, maxBytes: number): Promise<Entry> {
  try {
    const { size } = await stat(path);
    if (size > maxBytes) return { map: null, bytes: 0 };
    return { map: new SourceMap(JSON.parse(await readFile(path, "utf8")) as SourceMapPayload), bytes: size };
  } catch {
    return { map: null, bytes: 0 };
  }
}

function originOf(map: SourceMap, { line, column }: ErrorPosition): SourcePosition | undefined {
  // スタックの行・列は 1 から、`findEntry` は 0 から数える。
  const entry = map.findEntry(line - 1, column - 1);
  if (!("originalSource" in entry) || entry.generatedLine !== line - 1) return undefined;
  const file = String(entry.originalSource).replace(/^\.\//, "");
  if (!SRC_FILE.test(file) || file.split("/").includes("..")) return undefined;
  // 壊れた対応表は、例外にならずに負の行・列を返すことがある。
  const { originalLine, originalColumn } = entry;
  if (![originalLine, originalColumn].every((n) => Number.isInteger(n) && n >= 0)) return undefined;
  return { src_file: file, src_line: originalLine + 1, src_column: originalColumn + 1 };
}

let shared: ReturnType<typeof sourcePositions> | null = null;

/// 動いているビルドの対応表で戻す。
export function sourcePositionOf(position: ErrorPosition): Promise<SourcePosition | undefined> {
  // 変数で組み立て、ビルド時のファイル追跡に拾わせない（`build-chunks.ts` と同じ）。
  shared ??= sourcePositions(`${process.env.SHIKI_DIST_DIR}/source-maps`);
  return shared(position);
}

/// 受け口の検査を通った記録に、元の位置を足す。
///
/// `release` は動いているビルドのコミット（`currentRelease`）。同じビルドの画面と受け口には同じ値が埋まるので、食い違う
/// （片方だけに無いのも含む）ときは別の版の画面からの記録で、位置は戻さない。改行やコメントだけの変更では JS の中身と名前が
/// 変わらず、別の版の行が付いてしまうため、名前の一致だけでは決められない。
export async function withSourcePosition(
  report: ClientErrorReport,
  release: string | undefined,
  positionOf: (position: ErrorPosition) => Promise<SourcePosition | undefined> = sourcePositionOf,
): Promise<ClientErrorReport & Partial<SourcePosition>> {
  const { file, line, column } = report;
  if (file === undefined || line === undefined || column === undefined || report.release !== release) return report;
  return { ...report, ...(await positionOf({ file, line, column })) };
}
