/* client-error.spec.ts が web のプロセスに先に読み込ませる（NODE_OPTIONS=--require）。
 * パスに目印が入っている要求だけ、画面のコード（.next/server の app と chunks）が `startsWith` を呼んだ所で例外を投げ、
 * 製品のコードを変えずに「サーバーでの描画の失敗」を起こす。文言には、記録に出てはいけない合成の秘密を入れる。 */
const original = String.prototype.startsWith;
String.prototype.startsWith = function (...args) {
  if (original.call(this, "/bug-reports/") && this.includes("ssr-boom")) {
    const caller = (new Error().stack ?? "").split("\n")[2] ?? "";
    if (/[\\/]server[\\/](app|chunks)[\\/]/.test(caller)) throw new RangeError(`synthetic-secret-ssr ${this}`);
  }
  return original.apply(this, args);
};
