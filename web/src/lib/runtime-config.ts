/// 画面が使う接続先。**起動時の環境変数**で決まる（同じイメージをホスト名の違う環境で使うため・Phase 8.8）。
///
/// `NEXT_PUBLIC_*` を `process.env.NEXT_PUBLIC_X` の形で読むと、Next.js がビルド時の値をバンドルへ焼き込む。
/// ここでは焼き込まれない読み方をし、ブラウザへは `/runtime-config.js`（`app/runtime-config.js/route.ts`）が渡す。
/// ルートのレイアウトがそのスクリプトを画面より先に読むので、呼び出し側は同期の関数のまま使える。

/// ブラウザへ渡してよい接続先だけを並べる（公開される値。秘密やクラスタ内の宛先は足さない）。
export type PublicConfig = {
  /// ゲートウェイ（第2リスナ）のオリジン。
  gatewayOrigin: string;
  /// B1 配信（第3リスナ）のオリジン。
  b1Origin: string;
  /// Keycloak realm の issuer（ブラウザから到達できる URL）。
  oidcIssuer: string;
  /// 共同編集の WebSocket の直結先。空なら画面と同じオリジンの中継を使う。
  collabWsOrigin: string;
};

declare global {
  interface Window {
    __SHIKI_PUBLIC_CONFIG__?: PublicConfig;
  }
}

/// shiki-server の宛先（サーバー側だけが使う）。未設定なら単一ホスト構成の既定。中継の route handler と同じ値にする。
export const DEFAULT_BACKEND_ORIGIN = "http://localhost:8080";

/// 環境変数から作る。空は未設定として扱い、単一ホストの開発構成の既定へ倒す。末尾の `/` は落とす。
export function publicConfigFromEnv(env: Record<string, string | undefined>): PublicConfig {
  const read = (name: string, fallback: string) => (env[name]?.trim() || fallback).replace(/\/+$/, "");
  return {
    gatewayOrigin: read("NEXT_PUBLIC_GATEWAY_ORIGIN", "http://localhost:8090"),
    b1Origin: read("NEXT_PUBLIC_B1_ORIGIN", "http://localhost:8091"),
    oidcIssuer: read("NEXT_PUBLIC_OIDC_ISSUER", "http://localhost:8081/realms/shiki"),
    collabWsOrigin: read("NEXT_PUBLIC_COLLAB_WS_ORIGIN", ""),
  };
}

/// 今の環境の接続先。ブラウザでは `/runtime-config.js` が置いた値だけを使う。読めなかったときに既定（localhost）へ倒すと、
/// 閲覧者の端末の別のサービスへ通信するので、倒さずに失敗させる。
export function publicConfig(): PublicConfig {
  if (typeof window === "undefined") return publicConfigFromEnv(process.env);
  if (!window.__SHIKI_PUBLIC_CONFIG__) throw new Error("接続先の設定を読めませんでした。画面を再読み込みしてください。");
  return window.__SHIKI_PUBLIC_CONFIG__;
}
