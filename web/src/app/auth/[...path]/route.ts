/// `/auth/*`（ログイン・callback・ログアウト・セッション）の BFF 中継。中身は `/api/*` の中継と同じで、shiki-server の
/// 同じパスへ渡す。宛先は起動時の `BACKEND_ORIGIN`。middleware の rewrite で素通しすると、上流の宛先（内部のホスト名）が
/// 応答ヘッダ `x-middleware-rewrite` でブラウザへ出るので、route handler で中継する。

// Next.js は次の 2 つを静的に読むので、中継元から再 export せずここに書く。
export const dynamic = "force-dynamic";
export const runtime = "nodejs";

export { DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT } from "@/app/api/[...path]/route";
