/// チャットの id と題名を作る小さな関数。

function isBrowser(): boolean {
  return typeof window !== "undefined";
}

/// 衝突しにくい id（crypto.randomUUID が無い環境はタイムスタンプ＋乱数）。
export function newId(): string {
  if (isBrowser() && "randomUUID" in crypto) return crypto.randomUUID();
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/// 先頭メッセージからセッションタイトルを作る（長すぎる場合は丸める）。
export function titleFrom(text: string): string {
  const trimmed = text.trim().replace(/\s+/g, " ");
  if (!trimmed) return "新しいチャット";
  return trimmed.length > 40 ? `${trimmed.slice(0, 40)}…` : trimmed;
}
