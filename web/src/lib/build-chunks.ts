/// このビルドが実際に出した JS（`.next/static/chunks`）の一覧。エラーの位置（`web-error.ts`）が、実在するファイルの
/// 名前かどうかを受け口で確かめるために使う（形だけの検査では、任意の名前が記録に入りうる）。サーバーだけで使う。
import { readdir } from "node:fs/promises";

let chunks: Promise<ReadonlySet<string>> | null = null;

/// `chunks/app/(auth)/drive/page-<hash>.js` の形の名前。最初に要るときに一度だけ読む（ビルドの後は変わらない）。
export function builtChunks(): Promise<ReadonlySet<string>> {
  chunks ??= list();
  return chunks;
}

async function list(): Promise<ReadonlySet<string>> {
  try {
    // `next start` も standalone の server.js も、作業ディレクトリは出力先の親。変数で組み立て、ビルド時の
    // ファイル追跡（standalone に含めるものの割り出し）に拾わせない。
    const dir = `${process.env.SHIKI_DIST_DIR}/static/chunks`;
    const files = await readdir(dir, { recursive: true });
    return new Set(files.filter((f) => f.endsWith(".js")).map((f) => `chunks/${f.replaceAll("\\", "/")}`));
  } catch {
    // 読めなければ、位置を載せないだけにする（エラーの記録は残す）。
    return new Set();
  }
}
