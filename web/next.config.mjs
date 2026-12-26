import { existsSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";

/** @type {import('next').NextConfig} */

// BFF 同一オリジン化: ブラウザは web(:3000) だけを見て、API/認証はサーバ側で
// shiki-server へプロキシする。これでセッション Cookie が first-party になり、
// CORS + credential の複雑さを避けられる（docs/auth/browser-token-strategy.md §7.1）。
// 本番で BACKEND_ORIGIN の設定漏れがあると全 API/認証が localhost:8080 へ静かに流れて
// 失敗するため、フォールバック時は警告を出す（単一ホスト構成では既定値が正なので throw は
// しない — CI/デモの起動やビルドを壊さない）。実運用ではインフラ側で必ず設定すること。
if (!process.env.BACKEND_ORIGIN && process.env.NODE_ENV === "production") {
  console.warn(
    "[next.config] BACKEND_ORIGIN が未設定です。http://localhost:8080 にフォールバックします。" +
      "単一ホスト以外の本番では必ず BACKEND_ORIGIN を設定してください。",
  );
}
const backendOrigin = process.env.BACKEND_ORIGIN ?? "http://localhost:8080";

// 画面のひな形の一覧（`/drive/[id]` の形・グループ名は除く）。エラーの記録（src/lib/web-error.ts）が、載せてよい
// ひな形かどうかをこの一覧で確かめる。手で書かず src/app の page.tsx から作り、ビルド時に埋め込む。
const appDir = fileURLToPath(new URL("./src/app", import.meta.url));
const routeTemplates = (existsSync(appDir) ? readdirSync(appDir, { recursive: true }) : [])
  .map((file) => String(file).replaceAll("\\", "/").split("/"))
  .filter((parts) => parts.at(-1) === "page.tsx")
  .map((parts) => `/${parts.slice(0, -1).filter((p) => !p.startsWith("(")).join("/")}`)
  .sort();

// ブラウザ用の JS の対応表（source map）を、公開される `.next/static` ではなく `.next/source-maps` に作る。エラーの記録の
// 位置を元のファイルと行に戻すために、サーバーだけが読む（src/lib/source-position.ts）。`productionBrowserSourceMaps` は
// 対応表を `.next/static` に出して公開するので使わない。ソースの中身は入れず、JS に対応表の URL も書かない。
// SHIKI_SOURCE_MAPS=0 で作らない（記録は圧縮後の位置だけになる）。
const sourceMaps = process.env.SHIKI_SOURCE_MAPS !== "0";

const nextConfig = {
  // `webpack()` を書くと、Next.js はビルドを別プロセスに分けるのを既定でやめる。分けたままにして、メモリの山を抑える。
  experimental: { webpackBuildWorker: true },
  webpack(config, { dev, isServer, webpack }) {
    // 対応表の有無は、そのままではビルドのキャッシュの鍵に入らない（無しで作った分を使い回すと、対応表が出ない）。
    if (!dev && typeof config.cache === "object") config.cache.version += `|source-maps=${sourceMaps}`;
    if (sourceMaps && !dev && !isServer) {
      config.plugins.push(
        new webpack.SourceMapDevToolPlugin({
          test: /\.js$/,
          filename: "source-maps/[file].map",
          append: false,
          noSources: true,
          moduleFilenameTemplate: "[resource-path]",
        }),
      );
    }
    return config;
  },
  // ビルド時に定数として埋め込む値（どれも公開してよい）。
  env: {
    SHIKI_DIST_DIR: process.env.NEXT_DIST_DIR || ".next",
    SHIKI_ROUTE_TEMPLATES: routeTemplates.join(","),
    // このビルドのコミット（Dockerfile の ARG）。渡さなければ空で、記録の `release` が付かないだけ。
    SHIKI_BUILD_COMMIT: process.env.SHIKI_BUILD_COMMIT ?? "",
  },
  reactStrictMode: true,
  // 出力先の差し替え（既定は .next）。起動中の本番ビルドを壊さずに別ポートで dev/build を並走させるときだけ
  // NEXT_DIST_DIR=.next-xxx を渡す（.gitignore・eslint・tsconfig は .next-* を除外済み）。
  distDir: process.env.NEXT_DIST_DIR || ".next",
  // コンテナ用の自己完結出力。node_modules 全体ではなく実際に使うものだけを
  // .next/standalone へまとめるので、イメージが数百 MB 小さくなる。
  // **サーバは `node server.js` で起動する**（`next start` ではない）。
  output: "standalone",
  // 画像最適化 API（/_next/image）は使わない。next/image の利用箇所は unoptimized 指定で、
  // それ以外は素の img で署名付き URL を直接読む。15.1 系には画像最適化の RCE 勧告
  // （GHSA-2xp9-vwfh-vxw4・GHSA-2464-fhr4-w9xw）の修正版が無いので、口ごと閉じておく
  // （全体で unoptimized にすると standalone の /_next/image は 404 を返す）。
  images: { unoptimized: true },
  async rewrites() {
    // fallback: app の route handler（動的な `[id]` を含む）を先に解決し、無いものだけを素通しする。
    // 配列で返す既定（afterFiles）は動的ルートより先に効くため、/api/data/tables/[id]/stream などの
    // 中継（上流の切断を伝える・大きな取込を 413 で断る）が素通しに奪われていた。
    return {
      // WebSocket（共同編集の /api/collab/docs/{id}/ws）は route handler では受けられない。catch-all の
      // /api/[...path] が先に一致すると upgrade が切られるので、その経路だけファイルより先に素通しする
      // （collab の他の API は catch-all の中継に残し、上流停止時の 503 案内を保つ）。
      beforeFiles: [{ source: "/api/collab/docs/:id/ws", destination: `${backendOrigin}/collab/docs/:id/ws` }],
      fallback: [
        // フロントの API 呼び出し（/api/me 等）→ shiki-server のルート（/me 等）。
        { source: "/api/:path*", destination: `${backendOrigin}/:path*` },
        // BFF 認証エンドポイント（/auth/login・/auth/callback・/auth/logout・/auth/session）。
        { source: "/auth/:path*", destination: `${backendOrigin}/auth/:path*` },
      ],
    };
  },
};

export default nextConfig;
