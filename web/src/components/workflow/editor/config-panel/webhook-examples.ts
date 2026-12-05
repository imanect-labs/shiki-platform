/// Webhook の署名の付け方の例（engine.md §5.7.3）。
///
/// 署名する文字列は `<UNIX 秒>.<Shiki-Idempotency-Key の値>.<本文のバイト列そのまま>`、方式は HMAC-SHA256 で、
/// HMAC の鍵は鍵の文字列（`whsec_…`）の UTF-8 のバイト列そのもの。例は鍵を環境変数から読む形で出し、画面に
/// 出した鍵を例の中へ埋めない（例をそのまま共有しても鍵が漏れない）。

/// 例で鍵を読む環境変数の名前。
export const SECRET_ENV = "SHIKI_WEBHOOK_SECRET";

/// シェルの単一引用符の中に置ける形にする（`'` を `'\''` に）。
function shellQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

export function curlExample(url: string): string {
  return [
    `URL=${shellQuote(url)}`,
    `SECRET="$${SECRET_ENV}"  # 発行のときに控えた鍵（whsec_…）`,
    `BODY='{"message":"hello"}'`,
    `KEY="order-123"  # 送り手の事象の id（送り直しでも同じ値・英数字と - _ だけ）`,
    `T="$(date +%s)"`,
    `SIG="$(printf '%s.%s.%s' "$T" "$KEY" "$BODY" | openssl dgst -sha256 -hmac "$SECRET" -hex | sed 's/^.* //')"`,
    `curl -X POST "$URL" \\`,
    `  -H 'Content-Type: application/json' \\`,
    `  -H "Shiki-Idempotency-Key: $KEY" \\`,
    `  -H "Shiki-Signature: t=$T,v1=$SIG" \\`,
    `  --data-raw "$BODY"`,
  ].join("\n");
}

export function nodeExample(url: string): string {
  return [
    `import crypto from "node:crypto";`,
    ``,
    `const url = ${JSON.stringify(url)};`,
    `const secret = process.env.${SECRET_ENV}; // 発行のときに控えた鍵（whsec_…）`,
    `const body = JSON.stringify({ message: "hello" });`,
    `const key = "order-123"; // 送り手の事象の id（送り直しでも同じ値・英数字と - _ だけ）`,
    `const t = Math.floor(Date.now() / 1000);`,
    `const sig = crypto.createHmac("sha256", secret).update(\`\${t}.\${key}.\${body}\`).digest("hex");`,
    ``,
    `const res = await fetch(url, {`,
    `  method: "POST",`,
    `  headers: {`,
    `    "Content-Type": "application/json",`,
    `    "Shiki-Idempotency-Key": key,`,
    `    "Shiki-Signature": \`t=\${t},v1=\${sig}\`,`,
    `  },`,
    `  body,`,
    `});`,
    `console.log(res.status, await res.json()); // 202 { delivery_id, duplicate }`,
  ].join("\n");
}
