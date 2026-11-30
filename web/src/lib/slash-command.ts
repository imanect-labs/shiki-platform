/// コンポーザのスラッシュコマンド（issue #387）。
///
/// **コマンド定義はフロントに持たない。** 候補はすべて `GET /skills/catalog`（＝モデルが
/// `skill` ツールで見ているカタログと同一の源）から来る。別の一覧をフロントで組み立てると
/// 「補完に出たのに呼べない」ずれが生まれる。
///
/// コマンドは**起動の入口を作るだけ**で、能力は一切増やさない。送信本文は
/// `/deep-research auto <依頼>` という**リテラル**にし、意味づけは skill の instructions が持つ
/// （フロントに指示文を書かない＝ skill が唯一の正）。

import { apiFetch } from "@/lib/api";
import type { components } from "@/generated/api";

/// カタログ 1 件（`GET /skills/catalog`）。**Rust → OpenAPI → TS の生成型**を使う
/// （手書き DTO を置くと optional/null の変更が型検査に出ない）。
export type SkillCatalogItem = components["schemas"]["SkillCatalogItem"];

/// 組み込みのスラッシュコマンド（スキルではなくアプリの操作・`gui::BUILTIN_COMMANDS`）。
/// スレッドの中でだけサーバが返す。
export type BuiltinCommand = components["schemas"]["BuiltinCommandDto"];

/// 補完候補 1 件（コマンド × 引数プリセットの直積）。
///
/// **`token` は一意ではない**: 別々のスキルが同じコマンド名を宣言できる（名前空間を
/// 強制すると first-party とテナント自作が衝突したときに片方を使えなくする）。
/// リストのキーには `key`（skill 単位で一意）を使い、どのスキルかは `skillName` で示す。
export type SlashSuggestion = {
  /// リスト描画用の一意キー（`<skillId>:<args>`）。
  key: string;
  /// `/` の後ろに入る全文（`deep-research auto`）。コマンド宣言の無いスキルは空文字。
  token: string;
  /// コマンド名（`deep-research`）。
  command: string;
  /// 引数（`auto`・無しは空文字）。
  args: string;
  /// 表示名（スキル名）。
  skillName: string;
  skillId: string;
  skillVersion: number;
  /// 候補の説明（variant があればその summary、無ければ skill の description）。
  summary: string;
  hint: string | null;
  /// 組み込みコマンドの名前（スキルではない）。送信すると発話ではなくアプリの操作を呼ぶ。
  builtin?: string;
};

/// 確定したコマンド（コンポーザがピルとして持つ）。`token` が空ならコマンド宣言の無いスキル。
export type ActiveCommand = {
  token: string;
  command: string;
  args: string;
  skillName: string;
  skillId: string;
  skillVersion: number;
  hint: string | null;
  /// 組み込みコマンドの名前（[`SlashSuggestion.builtin`]）。
  builtin?: string;
};

/// 実行主体から見える skill カタログ（モデルが `skill` ツールで見ているものと同一の源）。
///
/// `threadId` を渡すと、そのスレッドの**ピン済み skill もマージ**して返る。共有で読めて
/// ピンされているが本人が所有/インストールしていない skill は、モデルには適用済みなのに
/// 個人カタログには出ない — スレッド内のコンポーザではこれを渡さないと候補がずれる。
export async function fetchSkillCatalog(
  threadId?: string,
): Promise<{ skills: SkillCatalogItem[]; builtins: BuiltinCommand[] }> {
  const qs = threadId ? `?thread_id=${encodeURIComponent(threadId)}` : "";
  const res = await apiFetch(`/skills/catalog${qs}`);
  if (!res.ok) throw new Error(`API ${res.status}`);
  const data = (await res.json()) as components["schemas"]["SkillCatalogResponse"];
  return { skills: data.skills ?? [], builtins: data.builtin_commands ?? [] };
}

/// カタログを補完候補へ展開する。
///
/// コマンド宣言の無いスキル（画面で作ったスキルは宣言の編集欄が無いので必ずこれ）は、
/// **`/` 名を作らず**に `token` 空の 1 候補にする。`/` の後に打った語をスキル名で探して選び、
/// 送信は skill id のピン（`POST /threads/{id}/messages` の `skills`）だけで起動する。
/// 名前から `/` 名を作ると、サーバがコマンド名をスラグに限定している理由（コンポーザの
/// パースの曖昧さ・一覧での他コマンドへの視覚的な詐称を防ぐ）をフロントが迂回することになる。
export function toSuggestions(
  items: SkillCatalogItem[],
  builtins: BuiltinCommand[] = [],
): SlashSuggestion[] {
  // 組み込みコマンドを先に並べる（名前はスキル側で予約済みなので token は衝突しない）。
  const out: SlashSuggestion[] = builtins.map((b) => ({
    key: `builtin:${b.name}`,
    token: b.name,
    command: b.name,
    args: "",
    skillName: b.label,
    skillId: "",
    skillVersion: 0,
    summary: b.summary,
    hint: null,
    builtin: b.name,
  }));
  for (const item of items) {
    const cmd = item.command;
    if (!cmd?.name) {
      out.push({
        key: `${item.id}:`,
        token: "",
        command: "",
        args: "",
        skillName: item.name,
        skillId: item.id,
        skillVersion: item.version,
        summary: item.description,
        hint: null,
      });
      continue;
    }
    // variants が空なら「引数なし」の 1 候補として扱う。
    const variants =
      cmd.variants.length > 0 ? cmd.variants : [{ args: "", summary: item.description }];
    for (const v of variants) {
      const args = v.args.trim();
      out.push({
        key: `${item.id}:${args}`,
        token: args ? `${cmd.name} ${args}` : cmd.name,
        command: cmd.name,
        args,
        skillName: item.name,
        skillId: item.id,
        skillVersion: item.version,
        summary: v.summary.trim() || item.description,
        hint: cmd.hint ?? null,
      });
    }
  }
  return out;
}

/// 候補・ピルの表示名。コマンド宣言つきは `/<token>`、無いものはスキル名から先頭の `/` を除いたもの
/// （スキル名は自由文字列なので、`/deep-research auto` のような名前で別コマンドを装わせない。
/// 区別は表示側の「スキル」バッジも担う）。
export function commandLabel(c: { token: string; skillName: string }): string {
  return c.token ? `/${c.token}` : undeclaredName(c.skillName);
}

/// 宣言の無いスキルの表示名（先頭の `/` と空白を除く。空になったら「スキル」）。
function undeclaredName(skillName: string): string {
  return skillName.replace(/^[\s/／]+/, "") || "スキル";
}

const norm = (s: string) => s.normalize("NFKC").toLowerCase();

/// 入力欄の先頭がコマンド入力中かを判定し、絞り込み済みの候補を返す。
///
/// 補完を出すのは**先頭が `/` のときだけ**（文中の `/` は URL・パスなので拾わない）。
/// `firstLineOnly` のときは **1 行目だけ**で絞る（「スキルを検索」は書きかけの本文を 2 行目以降に
/// 残して `/` を入れる）。
/// コマンド宣言つきは token の前方一致を先に、続けてスキル名・説明に語がすべて含まれるものを拾う
/// （宣言の無いスキルは後者だけ）。
export function matchSuggestions(
  value: string,
  suggestions: SlashSuggestion[],
  firstLineOnly = false,
): SlashSuggestion[] | null {
  if (!value.startsWith("/")) return null;
  // 通常は改行が入ったら本文の一部（コマンドではない）。
  if (!firstLineOnly && value.includes("\n")) return null;
  const typed = value.slice(1).split("\n", 1)[0];
  const lower = typed.toLowerCase();
  // コマンド名を知らなくても探せるよう、スキル名・説明も見る（空白区切りの語がすべて含まれるか）。
  // コマンド名の前方一致を先に並べる（Enter で確定する先頭がコマンドの補完になるように）。
  const terms = norm(typed).split(/\s+/).filter(Boolean);
  const byText = (s: SlashSuggestion) => {
    const hay = norm(`${s.token} ${s.skillName} ${s.summary}`);
    return terms.every((t) => hay.includes(t));
  };
  const prefix = suggestions.filter((s) => s.token && s.token.toLowerCase().startsWith(lower));
  // 既知のコマンドに本文が続いている（`/summarize 四半期…`）なら引数を打っている最中。
  // 説明文で拾うと補完が開いたままになり、Enter が送信ではなく確定になって本文を失う。
  const typingArgs = suggestions.some(
    (s) => s.token && /\s/.test(lower.charAt(s.token.length)) && lower.startsWith(s.token.toLowerCase()),
  );
  if (typingArgs) return prefix;
  const seen = new Set(prefix);
  const hits = [...prefix, ...suggestions.filter((s) => !seen.has(s) && byText(s))];
  // 完全一致 1 件だけになっても候補は出し続ける（Enter で確定できることを示す）。
  return hits;
}

/// 入力欄に**直接打ち切られた/貼られた**コマンドを解決する（Codex P2）。
///
/// `matchSuggestions` は入力全体を token の prefix として比較するため、
/// `/research auto 調査対象` のように本文まで続けて打つと候補が 0 件になり、確定されない。
/// そのまま送ると skill のピン処理を通らないただのテキストになるので、送信時にもう一度
/// 「既知の token ＋ 続く本文」に分解して拾う。最長一致を採る（`x` と `x auto` の両方が
/// あるとき、`/x auto …` は `x auto` として解決したい）。
export function resolveTypedCommand(
  value: string,
  suggestions: SlashSuggestion[],
): { suggestion: SlashSuggestion; rest: string } | null {
  if (!value.startsWith("/")) return null;
  const head = value.slice(1);
  let best: { suggestion: SlashSuggestion; rest: string } | null = null;
  for (const s of suggestions) {
    // 宣言の無いスキルは打ち込みでは解決しない（補完から選ぶ）。
    if (!s.token) continue;
    if (head === s.token) {
      if (!best || s.token.length > best.suggestion.token.length) best = { suggestion: s, rest: "" };
      continue;
    }
    // token の直後は区切り（空白か改行）でなければならない（`/x` が `/xyz` に当たらないように）。
    if (head.startsWith(`${s.token} `) || head.startsWith(`${s.token}\n`)) {
      if (!best || s.token.length > best.suggestion.token.length) {
        best = { suggestion: s, rest: head.slice(s.token.length).trimStart() };
      }
    }
  }
  return best;
}

/// 送信本文を組み立てる。コマンドはリテラルとして本文の先頭に置く
/// （モデルは skill の instructions でこのリテラルを解釈する）。
export function composeText(command: ActiveCommand | null, body: string): string {
  const text = body.trim();
  if (!command) return text;
  // 宣言の無いスキルはリテラルを付けない（起動は skill のピンが担う）。本文が空ならスキル名を送る。
  if (!command.token) return text || undeclaredName(command.skillName);
  return text ? `/${command.token} ${text}` : `/${command.token}`;
}

/// 本文の先頭にあるコマンドリテラルを取り出す（トランスクリプトのチップ表示用）。
///
/// `variants[].args` は**空白を含み得る**ため、正規表現で「コマンド名＋1 語」を取ると
/// 引数の残りが本文へ漏れる。既知の token（現在のカタログ）で最長一致を取り、
/// 一致しなければコマンド名だけをチップにする（過去の発話は当時のカタログに依存するので、
/// 名前だけは常に復元できる形に留める）。
export function splitLeadingCommand(
  text: string,
  suggestions: SlashSuggestion[] = [],
): { token: string; rest: string } | null {
  if (!text.startsWith("/")) return null;
  const resolved = resolveTypedCommand(text.split("\n", 1)[0], suggestions);
  if (resolved) {
    return {
      token: resolved.suggestion.token,
      rest: text.slice(1 + resolved.suggestion.token.length).trimStart(),
    };
  }
  const m = /^\/([a-z0-9][a-z0-9-]*)/.exec(text.split("\n", 1)[0]);
  if (!m) return null;
  return { token: m[1], rest: text.slice(m[0].length).trimStart() };
}
