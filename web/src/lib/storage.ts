/// Drive（ストレージ）API クライアント。生成型（OpenAPI）を使い手書き型は持たない。
/// 全リストは `next_cursor` を返すカーソルページング（全件取得しない・無限スクロール前提）。
import type { components } from "@/generated/api";

import { apiFetch } from "./api";
import { measureSearch } from "./client-timing";
import { numberedName } from "./file-name";
import { sha256Hex } from "./sha256";
import { storageScopeGeneration } from "./user-storage";

function assertUploadScope(expected: number) {
  if (storageScopeGeneration() !== expected) throw new Error("ログイン状態が変わったためアップロードを中止しました");
}

export type NodeResponse = components["schemas"]["NodeResponse"];
export type ChannelShareEntry = components["schemas"]["ChannelShareEntry"];
export type ChildrenResponse = components["schemas"]["ChildrenResponse"];
/// ゴミ箱の 1 項目（ノード ＋ 完全に削除できるか・フォルダの配下のファイルの数・GAP-108b）。
export type TrashItem = components["schemas"]["TrashItemResponse"];
export type TrashResponse = components["schemas"]["TrashResponse"];
export type EmptyTrashResponse = components["schemas"]["EmptyTrashResponse"];
export type CrumbResponse = components["schemas"]["CrumbResponse"];
type ChildByNameResponse = components["schemas"]["ChildByNameResponse"];
export type UploadTicketResponse = components["schemas"]["UploadTicketResponse"];
export type DownloadUrlResponse = components["schemas"]["DownloadUrlResponse"];
export type FileVersionResponse = components["schemas"]["FileVersionResponse"];
export type FileVersionsResponse = components["schemas"]["FileVersionsResponse"];
export type TextFileResponse = components["schemas"]["TextFileResponse"];
export type ReindexResponse = components["schemas"]["ReindexResponse"];
export type SaveTextFileRequest = components["schemas"]["SaveTextFileRequest"];
export type DocBlock = components["schemas"]["DocBlock"];
export type DocBlocksPage = components["schemas"]["DocBlocksPage"];
export type DocChunk = components["schemas"]["DocChunk"];
export type DocChunksPage = components["schemas"]["DocChunksPage"];
export type QualitySignal = components["schemas"]["QualitySignal"];
export type VersionQuality = components["schemas"]["VersionQuality"];
export type ShareEntry = components["schemas"]["ShareEntry"];
export type ShareRole = components["schemas"]["ShareRole"];
export type ShareTarget = components["schemas"]["ShareTarget"];
export type ShareLink = components["schemas"]["ShareLink"];
export type ShareLinkGrant = components["schemas"]["ShareLinkGrant"];
/// リンクの公開範囲（audience）。restricted=既存アクセス者のみ / organization=組織内 / anyone=社内全員。
export type GeneralAccessLevel = components["schemas"]["GeneralAccessLevel"];
export type CreateShareLinkBody = components["schemas"]["CreateShareLinkRequest"];
export type DirectoryUserResponse = components["schemas"]["DirectoryUserResponse"];
export type DirectorySearchResponse = components["schemas"]["DirectorySearchResponse"];
export type DirectoryRoleResponse = components["schemas"]["DirectoryRoleResponse"];
export type DirectoryRoleSearchResponse = components["schemas"]["DirectoryRoleSearchResponse"];

/// 並び替えキー（サーバ側 keyset ソート）。
export type SortField = "name" | "updated" | "size";

/// API エラー（HTTP ステータスを保持。UI のメッセージ分岐に使う）。
export class StorageApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
    this.name = "StorageApiError";
  }
}

async function okJson<T>(res: Response): Promise<T> {
  if (!res.ok) {
    throw new StorageApiError(res.status, await errorMessage(res));
  }
  return (await res.json()) as T;
}

async function okEmpty(res: Response): Promise<void> {
  if (!res.ok) {
    throw new StorageApiError(res.status, await errorMessage(res));
  }
}

async function errorMessage(res: Response): Promise<string> {
  try {
    const body = await res.json();
    if (body && typeof body === "object" && "message" in body) {
      return String((body as { message: unknown }).message);
    }
  } catch {
    /* JSON でなければステータス由来の文言にフォールバック */
  }
  return statusMessage(res.status);
}

/// サーバのエラー本文は `{status,title}`（英語の reason）だけで理由を含まないため、
/// 利用者に読める文言はステータスから組む。「リクエストが失敗しました (409)」のような
/// 番号だけの表示にしない。操作ごとに文脈のある言い方が要る箇所（同名アップロード・
/// フォルダ作成）は呼び出し側が `isConflict` で分岐して上書きする。
function statusMessage(status: number): string {
  switch (status) {
    case 400:
      return "入力内容を受け付けられませんでした。名前や内容を確認してください。";
    case 401:
      return "ログインの有効期限が切れました。再度ログインしてください。";
    case 403:
      return "この操作を行う権限がありません。";
    case 404:
      return "対象が見つかりません。削除または移動された可能性があります。";
    case 409:
      return "同じ名前のファイルまたはフォルダが既にあります。";
    case 413:
      return "ファイルが大きすぎます。";
    case 429:
      return "操作が集中しています。しばらく待ってから再試行してください。";
    default:
      return status >= 500
        ? `サーバでエラーが発生しました。しばらく待ってから再試行してください (${status})。`
        : `操作に失敗しました (${status})。`;
  }
}

/// 名前の衝突（同じフォルダに同名がある・409）か。
export function isConflict(e: unknown): boolean {
  return e instanceof StorageApiError && e.status === 409;
}

function qs(params: Record<string, string | number | undefined>): string {
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== "") sp.set(k, String(v));
  }
  const s = sp.toString();
  return s ? `?${s}` : "";
}

// --- ブラウズ -------------------------------------------------------------

/// フォルダ（未指定はルート）の子を 1 ページ取得する（サーバ側ソート＋keyset）。
export function listChildren(opts: {
  parentId?: string;
  sort?: SortField;
  desc?: boolean;
  cursor?: string;
  limit?: number;
  /// 名前の部分一致検索。指定時はフォルダ階層を跨いで横断検索する。
  q?: string;
  /// 読み込みを止める合図（検索の語が変わった・画面を離れた）。
  signal?: AbortSignal;
}): Promise<ChildrenResponse> {
  const send = () =>
    apiFetch(
      `/nodes${qs({
        parent_id: opts.parentId,
        sort: opts.sort,
        desc: opts.desc ? "true" : undefined,
        cursor: opts.cursor,
        limit: opts.limit,
        q: opts.q,
      })}`,
      { signal: opts.signal },
    );
  // 名前検索（q 指定時）だけ、ブラウザでの受信時間を問い合わせ番号つきで記録する（BFF の分類と同じ条件）。
  if (opts.q?.trim()) return measureSearch("drive_name_search", send, (r) => okJson<ChildrenResponse>(r));
  return send().then((r) => okJson<ChildrenResponse>(r));
}

/// 続きを読みにいく回数の上限（[`listChildrenUpTo`]）。
const CHILDREN_MAX_PAGES = 5;

/// フォルダーの中身（`q` があれば名前の検索）を、`want` 件たまるか続きが無くなるまで読む（往復は最大 5 回）。
///
/// 見えないものが多い場所（ドライブのトップ・名前の検索）では、1 ページが `limit` より少ないか 0 件のまま、続きの
/// 位置だけが付いて返ることがある（サーバーが OpenFGA に問う数を抑えるため・BUG-187）。往復の上限で止まったら
/// `next_cursor` を返す（画面は「さらに読み込む」で続きを読む）。
///
/// `signal` が止まったら次の往復に進まない（打ち直す前の語の頼みが、残りの往復でサーバーに 1 回あたり最大 1,000 問を
/// 投げ続けない）。止まった読み込みは AbortError で失敗する（呼び出し側は結果を捨てる）。
export async function listChildrenUpTo(
  opts: Parameters<typeof listChildren>[0] & { want?: number },
): Promise<ChildrenResponse> {
  const { want: wantOpt, ...rest } = opts;
  const want = wantOpt ?? rest.limit ?? 50;
  const items: NodeResponse[] = [];
  let cursor = rest.cursor;
  for (let page = 0; page < CHILDREN_MAX_PAGES; page += 1) {
    rest.signal?.throwIfAborted();
    const p = await listChildren({ ...rest, cursor, limit: Math.min(100, Math.max(1, want - items.length)) });
    items.push(...p.items);
    cursor = p.next_cursor ?? undefined;
    if (!cursor || items.length >= want) break;
  }
  return { items, next_cursor: cursor ?? null };
}

/// ノードのパンくず（root→自身。読める接頭のみ）。
export function breadcrumb(nodeId: string): Promise<CrumbResponse[]> {
  return apiFetch(`/nodes/${nodeId}/breadcrumb`).then((r) => okJson<CrumbResponse[]>(r));
}

/// 同じフォルダにある同名ノードを探す（アップロード前の衝突確認）。サーバーが名前の完全一致で 1 件を引く
/// （`GET /nodes/by-name`・フォルダの子を全件読まない・OpenFGA に問うのは高々 1 回）。名前の一意制約は
/// 大文字小文字を区別するため比較も完全一致。見つからなければ null（読めない同名は見えないので、
/// その場合は finalize の 409 で気付く）。
///
/// 名前の検索（`GET /nodes?q=`）の先頭のページは使わない。見えるものが多い人では 0 件で続きの位置だけが返り、
/// 同じ名前があっても見つからなかった（BUG-199）。
export async function findSiblingByName(
  parentId: string | null,
  name: string,
): Promise<NodeResponse | null> {
  const res = await apiFetch(`/nodes/by-name${qs({ parent_id: parentId ?? undefined, name })}`);
  return (await okJson<ChildByNameResponse>(res)).node ?? null;
}

// --- フォルダ操作 ---------------------------------------------------------

export function createFolder(name: string, parentId?: string): Promise<NodeResponse> {
  return apiFetch("/folders", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, parent_id: parentId ?? null }),
  }).then((r) => okJson<NodeResponse>(r));
}

/// フォルダのリネーム/移動。`move` 省略=移動しない、`null`=ルートへ、文字列=そのフォルダへ。
export function updateFolder(
  id: string,
  patch: { name?: string; move?: string | null },
): Promise<NodeResponse> {
  return apiFetch(`/folders/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(buildUpdateBody(patch)),
  }).then((r) => okJson<NodeResponse>(r));
}

export function deleteFolder(id: string): Promise<void> {
  return apiFetch(`/folders/${id}`, { method: "DELETE" }).then(okEmpty);
}

export function restoreFolder(id: string): Promise<NodeResponse> {
  return apiFetch(`/folders/${id}/restore`, { method: "POST" }).then((r) =>
    okJson<NodeResponse>(r),
  );
}

// --- ファイル操作 ---------------------------------------------------------

export function updateFile(
  id: string,
  patch: { name?: string; move?: string | null },
): Promise<NodeResponse> {
  return apiFetch(`/files/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(buildUpdateBody(patch)),
  }).then((r) => okJson<NodeResponse>(r));
}

export function deleteFile(id: string): Promise<void> {
  return apiFetch(`/files/${id}`, { method: "DELETE" }).then(okEmpty);
}

export function restoreFile(id: string): Promise<NodeResponse> {
  return apiFetch(`/files/${id}/restore`, { method: "POST" }).then((r) =>
    okJson<NodeResponse>(r),
  );
}

/// ファイルを社内文書の検索に取り込み直す（ファイルを編集できる人・D-126）。積んだときは `queued`、取り込み中・
/// 取り込み済みのときは積まずにそう答える。断られたときの文言（サーバーが返す `message`）は StorageApiError に入る。
export function reindexFile(id: string): Promise<ReindexResponse> {
  return apiFetch(`/files/${id}/reindex`, { method: "POST" }).then((r) => okJson<ReindexResponse>(r));
}

export function downloadUrl(id: string): Promise<DownloadUrlResponse> {
  return apiFetch(`/files/${id}/download-url`).then((r) => okJson<DownloadUrlResponse>(r));
}

/// テキストの中身を読む（文字コードはサーバーが決める・BOM は含めない・D-119）。決められないときは `encoding` が
/// `null`（見るだけ）。テキストでない・大きすぎるときは 400 で、画面に出せる文言が `message` に入る。
export function getTextFile(id: string): Promise<TextFileResponse> {
  return apiFetch(`/files/${id}/text`).then((r) => okJson<TextFileResponse>(r));
}

/// テキストを、元の文字コードと BOM のまま新しい版として保存する（D-119）。開いた後にほかの保存が入っていれば 409、
/// 元の文字コードに無い文字があれば 400（画面に出せる文言が `message` に入る）。
export function saveTextFile(id: string, body: SaveTextFileRequest): Promise<NodeResponse> {
  return apiFetch(`/files/${id}/text`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  }).then((r) => okJson<NodeResponse>(r));
}

/// 1 ファイルのメタ情報（名前・content_type・サイズ等）を取得する。ビューアで使う。
export function getNode(id: string): Promise<NodeResponse> {
  return apiFetch(`/files/${id}`).then((r) => okJson<NodeResponse>(r));
}

// --- アップロード（2 段: declare → presigned PUT → finalize） --------------

/// 1 ファイルをアップロードする。`targetNodeId` 指定で既存ファイルへの新バージョン。
/// `name` 指定でファイル名を差し替える（同名衝突時に「両方残す」で連番名にする）。
/// `baseVersion` は新バージョンの元にした版（#827）。今の版と違えば 409 の StorageApiError になる。
const MAX_FREE_NAME_TRIES = 50;

/// 新しいファイルとして置く（同じ名前があれば空いている連番名で保存する・#880）。
///
/// チャットの添付やスライドの書き出しのように「このファイルを置きたい」意図がはっきりしている
/// ときに使う（ドライブのアップロードは、利用者に新しいバージョン／両方残す／スキップを聞く）。
/// 送る前に同じフォルダの同名を確かめ、見えない同名（読めない・直前に作られた）は finalize の
/// 409 で気付いて次の番号へ進む。iPhone の写真は `IMG_xxxx.jpeg` や `image.jpg` で重なりやすい。
export async function uploadNewFile(opts: {
  file: File;
  parentId?: string;
  /// 呼び出し元のユーザー世代（順番待ちのアップロードは、受け取った時点の世代）。省けば呼んだ時点の世代。
  expectedScopeGeneration?: number;
  onProgress?: (fraction: number) => void;
}): Promise<NodeResponse> {
  const startedAt = opts.expectedScopeGeneration ?? storageScopeGeneration();
  assertUploadScope(startedAt);
  const parent = opts.parentId ?? null;
  const candidates = [
    opts.file.name,
    ...Array.from({ length: MAX_FREE_NAME_TRIES }, (_, i) => numberedName(opts.file.name, i + 1)),
  ];
  for (const name of candidates) {
    const sibling = await findSiblingByName(parent, name).catch(() => null);
    assertUploadScope(startedAt);
    if (sibling) continue;
    try {
      return await uploadFile({ ...opts, name, expectedScopeGeneration: startedAt });
    } catch (e) {
      if (!isConflict(e)) throw e;
    }
  }
  throw new Error("空いている名前が見つかりませんでした");
}

export async function uploadFile(opts: {
  file: File;
  parentId?: string;
  targetNodeId?: string;
  baseVersion?: number;
  /// 呼び出し元のユーザー世代。同名検索・ハッシュ計算・転送中のログアウトを遮断する。
  expectedScopeGeneration?: number;
  name?: string;
  onProgress?: (fraction: number) => void;
}): Promise<NodeResponse> {
  const { file } = opts;
  const startedAt = opts.expectedScopeGeneration ?? storageScopeGeneration();
  assertUploadScope(startedAt);
  const name = opts.name ?? file.name;
  const buffer = await file.arrayBuffer();
  const sha256 = await sha256Hex(buffer);
  const contentType = file.type || "application/octet-stream";

  assertUploadScope(startedAt);
  // 1. declare（presigned PUT URL を得る）。
  const ticket = await apiFetch("/files", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      parent_id: opts.parentId ?? null,
      name: opts.targetNodeId ? null : name,
      content_type: contentType,
      size: file.size,
      sha256,
      target_node_id: opts.targetNodeId ?? null,
      base_version: opts.targetNodeId ? (opts.baseVersion ?? null) : null,
    }),
  }).then((r) => okJson<UploadTicketResponse>(r));

  assertUploadScope(startedAt);
  // 2. presigned PUT で実体をオブジェクトストアへ直接転送（BFF を経由しない）。
  await putWithProgress(ticket.upload_url, buffer, contentType, opts.onProgress);

  assertUploadScope(startedAt);
  // 3. finalize（server-side で再ハッシュ照合し node を確定）。
  const node = await apiFetch(`/files/${ticket.upload_id}/finalize`, { method: "POST" }).then((r) =>
    okJson<NodeResponse>(r),
  );
  assertUploadScope(startedAt);
  return node;
}

/// presigned PUT を進捗付きで送る（XHR で upload.onprogress を取る）。
function putWithProgress(
  url: string,
  body: ArrayBuffer,
  contentType: string,
  onProgress?: (fraction: number) => void,
): Promise<void> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url);
    xhr.setRequestHeader("Content-Type", contentType);
    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable && onProgress) onProgress(e.loaded / e.total);
    };
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) resolve();
      else reject(new StorageApiError(xhr.status, `アップロードに失敗しました (${xhr.status})`));
    };
    xhr.onerror = () => reject(new StorageApiError(0, "アップロードの通信に失敗しました"));
    // ネットワーク停止や極端な低速で onload/onerror のどちらも発火せずハングするのを防ぐ。
    xhr.timeout = 120_000;
    xhr.ontimeout = () => reject(new StorageApiError(0, "アップロードがタイムアウトしました"));
    xhr.send(body);
  });
}

// --- バージョニング -------------------------------------------------------

export function listVersions(
  fileId: string,
  opts?: { cursor?: string; limit?: number },
): Promise<FileVersionsResponse> {
  return apiFetch(`/files/${fileId}/versions${qs({ cursor: opts?.cursor, limit: opts?.limit })}`).then(
    (r) => okJson<FileVersionsResponse>(r),
  );
}

export function versionDownloadUrl(fileId: string, version: number): Promise<DownloadUrlResponse> {
  return apiFetch(`/files/${fileId}/versions/${version}/download-url`).then((r) =>
    okJson<DownloadUrlResponse>(r),
  );
}

/// 版のブロック列を ordinal 順の窓で取る（出典パネル・#508）。
export function getVersionBlocks(
  fileId: string,
  version: number,
  opts: { from: number; limit: number; page?: number; page_end?: number },
): Promise<DocBlocksPage> {
  return apiFetch(`/files/${fileId}/versions/${version}/blocks${qs({ from: opts.from, limit: opts.limit, page: opts.page, page_end: opts.page_end })}`).then(
    (r) => okJson<DocBlocksPage>(r),
  );
}

/// 版のチャンク列（検索に入った区切り）と解析品質を ordinal 順の窓で取る（#44）。
/// `content_offset` は先頭チャンクの本文の読み始め（20,000 文字で切れた本文の続き）。
export function getVersionChunks(
  fileId: string,
  version: number,
  opts: { from?: number; limit?: number; content_offset?: number } = {},
): Promise<DocChunksPage> {
  return apiFetch(
    `/files/${fileId}/versions/${version}/chunks${qs({ from: opts.from, limit: opts.limit, content_offset: opts.content_offset })}`,
  ).then((r) => okJson<DocChunksPage>(r));
}

export function restoreVersion(fileId: string, version: number): Promise<NodeResponse> {
  return apiFetch(`/files/${fileId}/versions/${version}/restore`, { method: "POST" }).then((r) =>
    okJson<NodeResponse>(r),
  );
}

/// 編集の取り消し結果（#1049）。型は OpenAPI 生成。
export type RevertEditResponse = components["schemas"]["RevertEditResponse"];

/// 取り消す編集の後に別の内容版がある（409 `version_conflict`）。`force` で上書きできる。
export class RevertConflict extends Error {
  constructor(public currentVersion: number) {
    super("このファイルは編集の後に更新されています");
    this.name = "RevertConflict";
  }
}

/// ブラウザの Office エディタで開かれているため戻せない（409 `locked`）。閉じてからやり直す。
export class RevertLocked extends Error {
  constructor() {
    super("このファイルは Office エディタで開かれています。エディタを閉じてから元に戻してください。");
    this.name = "RevertLocked";
  }
}

/// `versions`（取り消す編集が作った版・同じファイルへの複数回の編集はまとめて渡す）を取り消す。
/// 最も古い編集の直前の版を新しい版として復元する（editor のみ・#1049）。既に編集前の内容なら
/// `reverted: false` で何もしない。
export async function revertEdit(
  fileId: string,
  versions: number[],
  opts: { force?: boolean } = {},
): Promise<RevertEditResponse> {
  const [first, ...also] = [...versions].sort((a, b) => a - b);
  const res = await apiFetch(`/files/${fileId}/versions/${first}/revert`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ force: opts.force ?? false, also_versions: also }),
  });
  if (res.status === 409) {
    const body = (await res.json().catch(() => null)) as
      | { code?: string; current_version?: number }
      | null;
    if (body?.code === "locked") throw new RevertLocked();
    throw new RevertConflict(body?.current_version ?? first);
  }
  return okJson<RevertEditResponse>(res);
}

/// AI 提案バージョンを採用して通常の新バージョンへ昇格する（Task 11.8・editor のみ）。
export function adoptVersion(fileId: string, version: number): Promise<NodeResponse> {
  return apiFetch(`/files/${fileId}/versions/${version}/adopt`, { method: "POST" }).then((r) =>
    okJson<NodeResponse>(r),
  );
}

// --- 共有 -----------------------------------------------------------------

export function listShares(nodeId: string): Promise<ShareEntry[]> {
  return apiFetch(`/nodes/${nodeId}/shares`).then((r) => okJson<ShareEntry[]>(r));
}

/// 共有相手（個人 user / ロール・部署 role）へ権限を付与する。
export function shareNode(nodeId: string, target: ShareTarget, role: ShareRole): Promise<void> {
  return apiFetch(`/nodes/${nodeId}/shares`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ target, role }),
  }).then(okEmpty);
}

export function unshareNode(nodeId: string, target: ShareTarget, role: ShareRole): Promise<void> {
  return apiFetch(`/nodes/${nodeId}/shares`, {
    method: "DELETE",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ target, role }),
  }).then(okEmpty);
}

// --- 資料のチャンネル共有（閲覧だけ・owner かつチャンネルの参加者・design §4.14） ---

export function listChannelShares(nodeId: string): Promise<ChannelShareEntry[]> {
  return apiFetch(`/nodes/${nodeId}/channel-shares`).then((r) => okJson<ChannelShareEntry[]>(r));
}

export function shareWithChannel(nodeId: string, channelId: string): Promise<void> {
  return apiFetch(`/nodes/${nodeId}/channel-shares/${channelId}`, { method: "PUT" }).then(okEmpty);
}

export function unshareFromChannel(nodeId: string, channelId: string): Promise<void> {
  return apiFetch(`/nodes/${nodeId}/channel-shares/${channelId}`, { method: "DELETE" }).then(okEmpty);
}

// --- 共有リンク（複数発行・個別失効/延長・#342） --------------------------

/// 共有リンクを発行する（owner のみ）。発行結果（token 含む）を返す。
export function createShareLink(nodeId: string, body: CreateShareLinkBody): Promise<ShareLink> {
  return apiFetch(`/nodes/${nodeId}/share-links`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  }).then((r) => okJson<ShareLink>(r));
}

/// ノードの active な共有リンク一覧を取得する（owner のみ）。
export function listShareLinks(nodeId: string): Promise<ShareLink[]> {
  return apiFetch(`/nodes/${nodeId}/share-links`).then((r) => okJson<ShareLink[]>(r));
}

/// 共有リンクを失効する（owner のみ）。
export function revokeShareLink(linkId: string): Promise<void> {
  return apiFetch(`/share-links/${linkId}`, { method: "DELETE" }).then(okEmpty);
}

/// 共有リンクの有効期限を延長/変更する（owner のみ・null で無期限化）。
export function extendShareLink(linkId: string, expiresAt: string | null): Promise<void> {
  return apiFetch(`/share-links/${linkId}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ expires_at: expiresAt }),
  }).then(okEmpty);
}

/// パスワード付き共有リンクを token で解錠する（認証済みなら誰でも・失敗は一律 403）。
export function redeemShareLink(token: string, password?: string): Promise<void> {
  return apiFetch(`/share-links/redeem`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ token, password }),
  }).then(okEmpty);
}

/// リンクを redeem（解錠）した user 一覧を取得する（owner のみ・#369 C-3）。
export function listShareLinkGrants(linkId: string): Promise<ShareLinkGrant[]> {
  return apiFetch(`/share-links/${linkId}/grants`).then((r) => okJson<ShareLinkGrant[]>(r));
}

/// 特定 user の redeem を個別に取り消す（owner のみ・#375）。取消は durable で、対象ユーザーは
/// 同じ URL＋パスワードでもこのリンクからは再解錠できない（deny 台帳）。
export function revokeShareLinkGrant(linkId: string, userId: string): Promise<void> {
  return apiFetch(`/share-links/${linkId}/grants/${encodeURIComponent(userId)}`, {
    method: "DELETE",
  }).then(okEmpty);
}

/// 自分に共有されたノード一覧（keyset ページング）。
export function sharedWithMe(opts?: { cursor?: string; limit?: number }): Promise<ChildrenResponse> {
  return apiFetch(`/shares/shared-with-me${qs({ cursor: opts?.cursor, limit: opts?.limit })}`).then(
    (r) => okJson<ChildrenResponse>(r),
  );
}

/// 続きを読みにいく回数の上限（[`sharedWithMeUpTo`]）。
const SHARED_MAX_PAGES = 5;

/// 自分に共有されたノードを、`want` 件たまるか続きが無くなるまで読む（新しい順・往復は最大 5 回）。
///
/// 共有されたものが多い人では、1 ページが `limit` より少ないか 0 件のまま、続きの位置だけが付いて返ることがある
/// （サーバーが OpenFGA に問う数を抑えるため・BUG-162）。往復の上限で止まったら `next_cursor` を返す。
///
/// `keepOnError` を立てると、2 ページ目より後の取得に失敗したとき、それまでに集めた分を返す（`next_cursor` は失敗した
/// ページの位置）。1 ページ目の失敗は立てても失敗にする。
export async function sharedWithMeUpTo(
  opts: { cursor?: string; want?: number; keepOnError?: boolean } = {},
): Promise<ChildrenResponse> {
  const want = opts.want ?? 50;
  const items: NodeResponse[] = [];
  let cursor = opts.cursor;
  for (let page = 0; page < SHARED_MAX_PAGES; page += 1) {
    let p: ChildrenResponse;
    try {
      p = await sharedWithMe({ cursor, limit: Math.min(100, Math.max(1, want - items.length)) });
    } catch (e) {
      if (page === 0 || !opts.keepOnError) throw e;
      break;
    }
    items.push(...p.items);
    cursor = p.next_cursor ?? undefined;
    if (!cursor || items.length >= want) break;
  }
  return { items, next_cursor: cursor ?? null };
}

// --- ディレクトリ（共有相手検索。自テナントのみ） -------------------------

export function searchDirectory(opts: {
  q: string;
  cursor?: string;
  limit?: number;
}): Promise<DirectorySearchResponse> {
  return apiFetch(`/directory/users${qs({ q: opts.q, cursor: opts.cursor, limit: opts.limit })}`).then(
    (r) => okJson<DirectorySearchResponse>(r),
  );
}

/// ロール/部署の相手検索（共有ダイアログのオートコンプリート・#76）。同テナントに絞られる。
export function searchRoles(opts: {
  q: string;
  cursor?: string;
  limit?: number;
}): Promise<DirectoryRoleSearchResponse> {
  return apiFetch(`/directory/roles${qs({ q: opts.q, cursor: opts.cursor, limit: opts.limit })}`).then(
    (r) => okJson<DirectoryRoleSearchResponse>(r),
  );
}

// --- ゴミ箱 ---------------------------------------------------------------

export function listTrash(opts?: { cursor?: string; limit?: number }): Promise<TrashResponse> {
  return apiFetch(`/trash${qs({ cursor: opts?.cursor, limit: opts?.limit })}`).then((r) =>
    okJson<TrashResponse>(r),
  );
}

/// 完全に削除しなかった理由（409 の `code`・Rust の `PurgeRefusalCode` から生成）。
export type PurgeRefusal = components["schemas"]["PurgeRefusalCode"];
type PurgeRefusalBody = components["schemas"]["PurgeRefusalBody"];

/// 完全削除で何も消さなかった（409）。`code` で画面の文言を出し分ける（読めない本文なら `undefined`）。
export class PurgeRefusedError extends StorageApiError {
  constructor(
    public code: PurgeRefusal | undefined,
    message: string,
  ) {
    super(409, message);
    this.name = "PurgeRefusedError";
  }
}

/// ゴミ箱の根（ファイルかフォルダ）を、配下ごと完全に削除する（元に戻せない・GAP-108b）。
export async function purgeTrashItem(id: string): Promise<void> {
  const res = await apiFetch(`/trash/${id}`, { method: "DELETE" });
  if (res.status === 409) {
    const body = (await res.json().catch(() => null)) as Partial<PurgeRefusalBody> | null;
    // 知らない値は画面の switch の default（サーバーの title）へ回る。
    throw new PurgeRefusedError(
      typeof body?.code === "string" ? body.code : undefined,
      typeof body?.title === "string" ? body.title : statusMessage(409),
    );
  }
  return okEmpty(res);
}

/// 「ゴミ箱を空にする」を 1 回呼ぶ（続きがあれば `next_cursor` を返す。null になるまで繰り返す）。
export function emptyTrash(cursor?: string): Promise<EmptyTrashResponse> {
  return apiFetch("/trash/empty", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ cursor: cursor ?? null }),
  }).then((r) => okJson<EmptyTrashResponse>(r));
}

/// kind に応じた復元（file/folder で別エンドポイント）。
export function restoreNode(node: NodeResponse): Promise<NodeResponse> {
  return node.kind === "folder" ? restoreFolder(node.id) : restoreFile(node.id);
}

// --- 補助 -----------------------------------------------------------------

/// `name`/`move` を PATCH ボディへ変換する。`move` 未指定なら parent_id を載せない（移動しない）。
function buildUpdateBody(patch: { name?: string; move?: string | null }): Record<string, unknown> {
  const body: Record<string, unknown> = {};
  if (patch.name !== undefined) body.name = patch.name;
  if (patch.move !== undefined) body.parent_id = patch.move; // null=ルート / 文字列=移動先
  return body;
}

/// presigned ダウンロード URL でブラウザのダウンロードを起動する。
///
/// `window.open` は使わない: URL の取得（await）を挟むとユーザー操作の文脈が切れ、
/// iOS Safari ではポップアップとしてブロックされて何も起きない。presigned GET は
/// `Content-Disposition: attachment` 付きで署名されるため（StorageService の presign_get）、
/// 同じタブでの遷移でも画面は離れずにダウンロードだけが始まる。
export function startDownload(url: string): void {
  const a = document.createElement("a");
  a.href = url;
  a.rel = "noopener noreferrer";
  // 別オリジン（オブジェクトストア）では download 属性は無視されるが、同一オリジン配信の
  // 構成でも保存として扱わせるために付けておく（ファイル名はヘッダ側が正）。
  a.download = "";
  a.style.display = "none";
  document.body.appendChild(a);
  a.click();
  a.remove();
}

/// presigned ダウンロード URL を取り、ブラウザのダウンロードを起動する。
export async function triggerDownload(fileId: string): Promise<void> {
  const { url } = await downloadUrl(fileId);
  startDownload(url);
}
