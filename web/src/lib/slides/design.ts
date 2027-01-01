/// スライドのデザインシステム（テーマ × レイアウト）の単一定義（design §4.8.3）。
///
/// スライド HTML を描画する 4 面 — 閲覧フレーム（slide-frame.tsx）・編集キャンバス
/// （editor-sandbox/src/main.ts）・pptx 計測ステージ（editor-sandbox/src/export.ts）・
/// PDF の印刷文書（print.ts）— はすべて本モジュールの [`slideCss`] を使う。面ごとに CSS を書き分けると
/// WYSIWYG とエクスポートの忠実度が崩れるため、ここ以外に描画用 CSS を持たない（印刷文書が足すのは
/// 用紙と改ページだけ）。
///
/// - **テーマ**（閉集合・`meta.theme_id`）は CSS 変数（`--slide-*`）の値の組。スライド HTML は
///   色を直書きせず `var(--slide-accent)` やクラスで参照するので、テーマを切り替えると
///   全スライドの配色・書体が一斉に変わる。テーマの値は themes.json が唯一の定義で、サーバの AI
///   指針（crates/chat/src/slide_templates.rs）も同じファイルを読む。
/// - **レイアウト/部品クラス**（閉集合）は AI 生成とエディタの挿入ブロックが共有する語彙。
///   pptx へネイティブ変換できる範囲（背景・角丸・枠線・テキスト）だけで組み、擬似要素や
///   transform は使わない（PIT-42）。グラデーションは表紙・章扉・締め・メッセージの地（スライド背景の
///   ネイティブなグラデーションに写す）に限る。
///
/// 本モジュールは React/DOM に依存しない（砂箱バンドルからも相対 import する）。

import { CHART_BAR_MAX, COLS_CHART_MIN, COLS_CHART_STEP, fitCss, FOOTNOTE_FONT, TABLE_ACCENT_EDGE, TABLE_FILL_CAP } from "./fit";
import { SANS, SERIF } from "./fonts";
import { DATE_CLASS, KANA_CLASS, NOBR_CLASS, WORD_CLASS } from "./nobr";
import themeCatalog from "./themes.json";

/// 論理キャンバス（px）。ビューア・エディタ・pptx 計測で共通。
export const SLIDE_WIDTH = 1280;
export const SLIDE_HEIGHT = 720;

export interface SlideTheme {
  id: string;
  /// 表示名（テーマ選択の UI）。
  name: string;
  /// 背景。
  bg: string;
  /// 本文の文字色。
  fg: string;
  /// 見出しの文字色。
  heading: string;
  /// アクセント（強調・図形・リストの記号）。
  accent: string;
  /// アクセント上の文字色。
  accentFg: string;
  /// 色面（セクション扉・左右分割の左・強調カード）。省略時はアクセント。
  panel?: string;
  /// 色面上の文字色。省略時は accentFg。
  panelFg?: string;
  /// 淡い地に置いた数値（stat-value）の色。省略時はアクセント。"heading" は見出しの色（赤のアクセントは、
  /// 増えた売上や改善した率まで赤字・悪化の警告に読ませるので、数値は見出しの紺で示す）。色面の上は色面の文字色。
  stat?: "accent" | "heading";
  /// アクセントの淡色（マーカー・タグの地）。不透明色で持つ（color-mix は pptx で解釈できない）。
  accentSoft: string;
  /// 補助テキスト。
  muted: string;
  /// カード・表見出しの地。
  surface: string;
  /// 罫線。
  border: string;
  /// 色面（表紙・章扉・締め・メッセージ）のグラデーションの 3 色（左下の締め → 中央 → 右上の抜け）。
  /// 締め・メッセージは文字が面の全体に載るので、締めと中央の 2 色だけを使う。省略時は色面の色から作る。
  hero?: [string, string, string];
  /// 見出しの書体（CSS font-family）。
  fontHeading: string;
  /// 本文の書体。
  fontBody: string;
  /// pptx に書く書体名（PowerPoint で解決できる名前・見出し/本文）。
  pptxHeading: string;
  pptxBody: string;
}

const FONT_STACKS = { sans: SANS, serif: SERIF } as const;

/// themes.json の 1 件（書体は sans/serif の鍵で持ち、CSS の font-family はここで当てる）。
type ThemeEntry = Omit<SlideTheme, "fontHeading" | "fontBody"> & {
  mood: string;
  fontHeading: keyof typeof FONT_STACKS;
  fontBody: keyof typeof FONT_STACKS;
};

/// テーマの閉集合（先頭が既定）。値の正本は themes.json（サーバの AI 指針
/// crates/chat/src/slide_templates.rs も同じファイルを読む）。
export const SLIDE_THEMES: readonly SlideTheme[] = (themeCatalog as ThemeEntry[]).map((t) => ({
  ...t,
  fontHeading: FONT_STACKS[t.fontHeading],
  fontBody: FONT_STACKS[t.fontBody],
}));

export const DEFAULT_THEME_ID = SLIDE_THEMES[0].id;

/// theme_id を解決する（未知・未指定は既定テーマ・fail-closed）。
export function resolveTheme(id: unknown): SlideTheme {
  return SLIDE_THEMES.find((t) => t.id === id) ?? SLIDE_THEMES[0];
}

/// 背景指定（`bg.color`）を安全な CSS 色として解釈する（url() 等の混入は拒否）。
export function safeBackground(bg: Record<string, unknown> | null | undefined): string | undefined {
  const color = bg?.color;
  if (typeof color !== "string") return undefined;
  const v = color.trim();
  return /^#[0-9a-fA-F]{3,8}$/.test(v) || /^(rgb|rgba|hsl|hsla)\([\d\s.,%/]+\)$/.test(v)
    ? v
    : undefined;
}

/// 描画面ごとに共通のサニタイズ設定（DOMPurify・サーバ ammonia と同方針・PIT-40 第2層）。
export const SLIDE_PURIFY_CONFIG = {
  FORBID_TAGS: ["script", "iframe", "object", "embed", "form", "input", "style", "link", "meta"],
  FORBID_ATTR: ["srcset", "formaction", "xlink:href"],
  USE_PROFILES: { html: true, svg: true },
};

/// 2 色（`#rrggbb`）を比 w（0〜1・b の割合）で混ぜる。読めなければ a を返す。
/// （CSS の color-mix は pptx の書き出しが読む計算値の形が違うので、ここで混ぜて渡す）
function mixHex(a: string, b: string, w: number): string {
  const rgb = (h: string) => (/^#[0-9a-f]{6}$/i.test(h) ? [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16)) : null);
  const x = rgb(a);
  const y = rgb(b);
  if (!x || !y) return a;
  return `#${x.map((v, i) => Math.round(v + (y[i] - v) * w).toString(16).padStart(2, "0")).join("")}`;
}

type Rgb = [number, number, number];

/// 色の値（[`safeBackground`] が通すもの: `#rgb[a]`・`#rrggbb[aa]`・`rgb[a]()`・`hsl[a]()`）を、白の下地に
/// 重ねた見た目の RGB にする（スライドの下地は白・半透明の地は白と混ざって見える）。読めない値は null。
function parseRgb(v: string): Rgb | null {
  const s = v.trim();
  let rgb: Rgb | null = null;
  let alpha = 1;
  const hex = /^#([0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.exec(s)?.[1];
  if (hex) {
    const full = hex.length <= 4 ? [...hex].map((c) => c + c).join("") : hex;
    rgb = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16)) as Rgb;
    if (full.length === 8) alpha = parseInt(full.slice(6, 8), 16) / 255;
  } else {
    const m = /^(rgba?|hsla?)\(([^)]*)\)$/i.exec(s);
    if (!m) return null;
    const parts = m[2].split(/[\s,/]+/).filter(Boolean);
    if (parts.length < 3 || parts.length > 4) return null;
    const num = (x: string, scale: number) => (x.endsWith("%") ? (parseFloat(x) / 100) * scale : parseFloat(x));
    const [a, b, c] = parts;
    if (m[1].toLowerCase().startsWith("rgb")) {
      rgb = [num(a, 255), num(b, 255), num(c, 255)].map((x) => Math.round(Math.min(255, Math.max(0, x)))) as Rgb;
    } else {
      const h = (((parseFloat(a) % 360) + 360) % 360) / 360;
      const sat = Math.min(1, Math.max(0, num(b, 1) / (b.endsWith("%") ? 1 : 100)));
      const light = Math.min(1, Math.max(0, num(c, 1) / (c.endsWith("%") ? 1 : 100)));
      const q = light < 0.5 ? light * (1 + sat) : light + sat - light * sat;
      const p = 2 * light - q;
      const ch = (t: number) => {
        const u = ((t % 1) + 1) % 1;
        if (u < 1 / 6) return p + (q - p) * 6 * u;
        if (u < 1 / 2) return q;
        if (u < 2 / 3) return p + (q - p) * (2 / 3 - u) * 6;
        return p;
      };
      rgb = [ch(h + 1 / 3), ch(h), ch(h - 1 / 3)].map((x) => Math.round(x * 255)) as Rgb;
    }
    if (parts[3] !== undefined) alpha = num(parts[3], 1);
  }
  if (!rgb || rgb.some((x) => !Number.isFinite(x)) || !Number.isFinite(alpha)) return null;
  const a = Math.min(1, Math.max(0, alpha));
  return rgb.map((x) => Math.round(x * a + 255 * (1 - a))) as Rgb;
}

/// WCAG の相対輝度。
function luminance([r, g, b]: Rgb): number {
  const ch = (c: number) => {
    const x = c / 255;
    return x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b);
}

/// 2 色のコントラスト比（WCAG）。
function contrast(a: Rgb, b: Rgb): number {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}

const toHex = (rgb: Rgb) => `#${rgb.map((c) => c.toString(16).padStart(2, "0")).join("")}`;
const hexRgb = (h: string): Rgb => parseRgb(h) ?? [0, 0, 0];

/// 小さな文字にも要るコントラスト（WCAG AA）。
const READABLE = 4.5;

/// `from` を `to` へ寄せる割合を `max` から 0 へ下げていき、すべての地 `grounds` に対して `min` 以上の
/// コントラストが取れる最初の色（寄せるほど穏やかになる・取れなければ `from` そのもの）。
function softest(from: string, to: string, max: number, grounds: Rgb[], min = READABLE): string {
  for (let t = max; t > 0; t -= 0.02) {
    const c = mixHex(from, to, t);
    if (grounds.every((g) => contrast(hexRgb(c), g) >= min)) return c;
  }
  return from;
}

/// [`bgTextVars`] が地に合わせて置き換える変数。
export const ADAPTED_VARS = [
  "--slide-heading",
  "--slide-fg",
  "--slide-muted",
  "--slide-surface",
  "--slide-border",
  "--slide-dim",
  "--slide-accent-soft",
  "--slide-accent",
  "--slide-accent-fg",
  "--slide-panel",
  "--slide-panel-fg",
] as const;

/// 色面（左右分割の左・強調カード）と地を見分けられるコントラスト。
const DISTINCT = 1.5;

/// スライドに指定した地の色に合わせた、文字・面・罫線・アクセントの変数（CSS 宣言の列・末尾の `;` なし）。
/// テーマの色がその地でそのまま読めるなら空。読めない（淡い地向けのテーマに濃い地・濃い地向けのテーマに
/// 淡い地・彩度の高い中間調の地）なら、読める側の文字色に切り替え、カードの面・罫線も地から作る
/// （地の色を選ぶと見出しが地と同じ濃さで消えていた・#1585）。アクセントは色味を残したまま、読めるところ
/// まで文字の芯の色へ寄せる。
export function bgTextVars(theme: SlideTheme, bg: string | undefined): string {
  const rgb = bg ? parseRgb(bg) : null;
  if (!rgb) return "";
  const readable = (c: string) => contrast(hexRgb(c), rgb) >= READABLE;
  const textOk = [theme.fg, theme.heading, theme.muted].every(readable);
  const accentOk = readable(theme.accent) && contrast(hexRgb(theme.accent), hexRgb(theme.accentSoft)) >= READABLE;
  const themePanel = theme.panel ?? theme.accent;
  const panelOk = contrast(hexRgb(themePanel), rgb) >= DISTINCT;
  if (textOk && accentOk && panelOk) return "";
  const ground = toHex(rgb);
  // 白と濃紺のうち、地とのコントラストが高い方を文字の芯にする。
  const ink = contrast(rgb, [255, 255, 255]) >= contrast(rgb, [15, 23, 42]) ? "#ffffff" : "#0f172a";
  // カードの面は地を文字の芯の色へ少し寄せる。中間調の地では寄せると文字との差が縮むので、寄せ幅を減らし、
  // それでも足りなければ逆（芯と反対の側）へ寄せる。
  const away = ink === "#ffffff" ? "#000000" : "#ffffff";
  const cards = [mixHex(ground, ink, 0.07), mixHex(ground, ink, 0.04), mixHex(ground, away, 0.08)];
  const inkOn = (c: string) => contrast(hexRgb(ink), hexRgb(c));
  const surface = textOk
    ? theme.surface
    : (cards.find((c) => inkOn(c) >= 5) ?? cards.reduce((a, b) => (inkOn(b) > inkOn(a) ? b : a)));
  const grounds = [rgb, hexRgb(surface)];
  // 本文・補助の文字は地の色へ少し寄せて穏やかにするが、地とカードの面の両方で読める範囲に留める。
  const fg = textOk ? theme.fg : softest(ink, ground, 0.14, grounds);
  const muted = textOk ? theme.muted : softest(ink, ground, 0.36, grounds);
  const border = textOk ? theme.border : mixHex(ground, ink, 0.18);
  // アクセント: 読めるところまで文字の芯の色へ寄せる（色味は残す）。アクセントの淡色（タグの地など）は、
  // その上のアクセントの文字が読める濃さに留める。
  let accent = theme.accent;
  for (let t = 0; !readable(accent) && t <= 1; t += 0.05) accent = mixHex(theme.accent, ink, t);
  if (!readable(accent)) accent = ink;
  let accentSoft = theme.accentSoft;
  if (!accentOk) {
    accentSoft = ground;
    for (let t = 0.28; t > 0; t -= 0.02) {
      const c = mixHex(ground, accent, t);
      if (contrast(hexRgb(accent), hexRgb(c)) >= READABLE) {
        accentSoft = c;
        break;
      }
    }
  }
  const accentRgb = hexRgb(accent);
  const accentFg = contrast(accentRgb, hexRgb(theme.accentFg)) >= READABLE
    ? theme.accentFg
    : contrast(accentRgb, rgb) >= contrast(accentRgb, hexRgb(ink)) ? ground : ink;
  // 色面が地と同じ色だと溶けて境目が消える。色味を残したまま、暗い地では明るく・それ以外では暗く寄せて
  // 地から離す（色面の上の文字は、離した色面で読める側にする）。
  let panel = themePanel;
  if (!panelOk) {
    const apart = luminance(rgb) < 0.05 ? "#ffffff" : "#000000";
    for (let t = 0.05; t <= 1 && contrast(hexRgb(panel), rgb) < DISTINCT; t += 0.05) {
      panel = mixHex(themePanel, apart, t);
    }
  }
  const panelRgb = hexRgb(panel);
  const themePanelFg = theme.panelFg ?? theme.accentFg;
  const panelFg = contrast(panelRgb, hexRgb(themePanelFg)) >= READABLE
    ? themePanelFg
    : contrast(panelRgb, [255, 255, 255]) >= contrast(panelRgb, [15, 23, 42]) ? "#ffffff" : "#0f172a";
  const values: Record<(typeof ADAPTED_VARS)[number], string> = {
    "--slide-heading": textOk ? theme.heading : ink,
    "--slide-fg": fg,
    "--slide-muted": muted,
    "--slide-surface": surface,
    "--slide-border": border,
    "--slide-dim": mixHex(border, muted, 0.3),
    "--slide-accent-soft": accentSoft,
    "--slide-accent": accent,
    "--slide-accent-fg": accentFg,
    "--slide-panel": panel,
    "--slide-panel-fg": panelFg,
  };
  return ADAPTED_VARS.map((k) => `${k}:${values[k]}`).join(";");
}

/// 表紙・章扉の地（締め・メッセージは暗い 2 色の `heroCalmGradient`）。左下を締めて右上へ抜く斜めの 3 色のグラデーション（単色の面は平板で、表紙が本文と
/// 同じ温度に見えていた）。文字は左下の暗い側に、枠（フッター・ページ番号）は下端の暗い側に乗る。
/// pptx でもスライド背景のネイティブなグラデーションに写せる形（線形・3 色）に限る（要素の画像化にしない・PIT-42）。
/// 62° は左下から右上へ向かう向き（118° では右下が最も明るく、ページ番号が読めなかった）。
export const HERO_ANGLE = 62;
function heroStops(t: SlideTheme): [string, string, string] {
  const base = t.panel ?? t.accent;
  return t.hero ?? [mixHex(base, "#000000", 0.28), base, mixHex(base, "#ffffff", 0.32)];
}
function heroGradient(t: SlideTheme): string {
  const [deep, mid, lift] = heroStops(t);
  return `linear-gradient(${HERO_ANGLE}deg, ${deep} 0%, ${mid} 50%, ${lift} 100%)`;
}
/// 締めとメッセージの地。文字が面の全体（右側・中央）に乗るので、明るい端を使わず暗い 2 色で組む
/// （明るい端の上では白い小さな文字が読めなかった）。
function heroCalmGradient(t: SlideTheme): string {
  const [deep, mid] = heroStops(t);
  return `linear-gradient(${HERO_ANGLE}deg, ${deep} 0%, ${mid} 100%)`;
}

/// テーマの CSS 変数宣言（`--slide-*`）。
function themeVars(t: SlideTheme): string {
  return [
    `--slide-bg:${t.bg}`,
    `--slide-fg:${t.fg}`,
    `--slide-heading:${t.heading}`,
    `--slide-accent:${t.accent}`,
    `--slide-accent-fg:${t.accentFg}`,
    `--slide-accent-soft:${t.accentSoft}`,
    `--slide-panel:${t.panel ?? t.accent}`,
    `--slide-panel-fg:${t.panelFg ?? t.accentFg}`,
    `--slide-muted:${t.muted}`,
    `--slide-surface:${t.surface}`,
    `--slide-border:${t.border}`,
    // 比較の相手（dim）の棒。罫線の色では地に溶けて形が見えないので、文字の淡色へ寄せる。
    `--slide-dim:${mixHex(t.border, t.muted, 0.3)}`,
    `--slide-hero:${heroGradient(t)}`,
    `--slide-hero-calm:${heroCalmGradient(t)}`,
    // 色面の上の弱めの文字。透明度は pptx に写らないので、地の中間色と混ぜた色で弱める。--slide-hero-soft は
    // グラフの強調しない値・済んだ節目の時期など 20px 以上の太字（大きな字・コントラスト 3 で足りる）に使い、強調する値
    // （色面の字の色）との差を残す。--slide-hero-text は年表の文・体制図の役職・色面のスライドのリード文・値の単位など
    // 小さな字に使うので、色面（--slide-panel）と色面のスライドの中間色のどちらにも 4.5 以上が残るところまでで弱めるのを
    // 止める（14% 混ぜると、明るめの色面のテーマで 4.1〜4.2 だった）。
    `--slide-hero-soft:${mixHex(t.panelFg ?? t.accentFg, heroStops(t)[1], 0.14)}`,
    `--slide-hero-text:${softest(t.panelFg ?? t.accentFg, heroStops(t)[1], 0.14, [hexRgb(heroStops(t)[1]), hexRgb(t.panel ?? t.accent)])}`,
    `--slide-hero-faint:${mixHex(t.panelFg ?? t.accentFg, heroStops(t)[1], 0.32)}`,
    // 色面に置いた表で強調する行の地。色面を文字の色と反対の側へ透かして寄せる（文字の色へ寄せると、明るくした地の上で
    // 白い字が読める濃さに届かなかった）。グラデーションのどこに乗っても地から一段濃く（淡く）見え、pptx も透明度で写る。
    `--slide-hero-row:${luminance(hexRgb(t.panelFg ?? t.accentFg)) > 0.4 ? "rgba(0, 0, 0, 0.22)" : "rgba(255, 255, 255, 0.45)"}`,
    `--slide-font-heading:${t.fontHeading}`,
    `--slide-font-body:${t.fontBody}`,
  ].join(";");
}

/// デッキの枠（全スライドに共通のフッターとページ番号）。値は `meta.footer` /
/// `meta.page_numbers`（"off" で消す）から [`deckChrome`] で読む。
export interface SlideChrome {
  /// 1 始まりのページ番号。
  page: number;
  /// フッターの文言（資料名・著作権表記など）。空なら出さない。
  footer?: string;
  /// ページ番号を出すか。
  pageNumbers: boolean;
}

/// フッターの文字数の上限（1 行に収める）。
export const FOOTER_MAX_CHARS = 80;

/// デッキのメタデータから枠の設定を読む（不正な値は出さない側に倒す）。
export function deckChrome(meta: Record<string, unknown> | null | undefined): Omit<SlideChrome, "page"> {
  // 入力欄にもこの値を出すので前後の空白は残し（打っている途中の空白を消さない）、描くときに落とす。
  const footer = typeof meta?.footer === "string" ? meta.footer.slice(0, FOOTER_MAX_CHARS) : "";
  return { footer: footer.trim() ? footer : undefined, pageNumbers: meta?.page_numbers !== "off" };
}

/// スライドの地として見えるもの（ツールバーの背景の見本用・CSS の background 値）。
/// 色面のレイアウトはそのグラデーション、それ以外はテーマの地。
export function slideSurface(html: string, theme: SlideTheme): string {
  const m = /^\s*<section\b[^>]*\bclass\s*=\s*"([^"]*)"/i.exec(html);
  const classes = (m?.[1] ?? "").split(/\s+/);
  if (classes.includes("layout-center") || classes.includes("layout-message")) return heroCalmGradient(theme);
  if (classes.includes("layout-title") || classes.includes("layout-section")) return heroGradient(theme);
  return theme.bg;
}

/// 枠の出し方（スライドの最上位のレイアウトで決まる）。表紙には出さない。色面の上では色面の文字色にする。
/// スライドに地（背景色）を指定したときは色面にならないので、本文と同じ色にする（`hasBg`）。
/// 左右分割は色面（`.panel`）の位置で分ける: 左端の段なら `split`（フッターが色面に乗る）、右端の段なら `split-right`
/// （ページ番号が色面に乗る）、色面が無い・端に無いなら `plain`。
export function chromeVariant(html: string, hasBg = false): "none" | "panel" | "split" | "split-right" | "cover" | "plain" {
  const m = /^\s*<section\b[^>]*\bclass\s*=\s*"([^"]*)"/i.exec(html);
  const classes = (m?.[1] ?? "").split(/\s+/);
  if (classes.includes("layout-title")) return "none";
  if (["layout-section", "layout-center", "layout-message"].some((c) => classes.includes(c))) {
    return hasBg ? "plain" : "panel";
  }
  if (classes.includes("layout-split")) {
    // 下端に別に置く注記（`.footnote`）は段に数えない（描画の CSS と同じ）。
    const cols = topLevelClasses(html).filter((c) => !c.includes("footnote"));
    if (cols[0]?.includes("panel")) return "split";
    if (cols.length > 1 && cols[cols.length - 1].includes("panel")) return "split-right";
    return "plain";
  }
  if (classes.includes("layout-cover")) return "cover";
  return "plain";
}

/// 自由なデザイン（位置と見た目を要素の `style` に書いたスライド）か。`layout-free` の印があるか、レイアウトのクラスを
/// 使わずに絶対配置で描いたもの（公式テンプレートなど）。色を個別に持つので、テーマを替えても色が変わらない。
/// サーバーの `design_of`（`crates/chat/src/slide_layout`）と同じ決め方で、`free-design-cases.json` で両方を確かめる。
export function isFreeDesign(html: string): boolean {
  const classes: string[] = [];
  let absolute = false;
  const tag = /<[a-zA-Z][\w-]*((?:[^>"']|"[^"]*"|'[^']*')*)>/g;
  for (let t = tag.exec(html); t; t = tag.exec(html)) {
    const attr = (name: string) => {
      const m = new RegExp(`(?:^|\\s)${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)')`, "i").exec(t[1]);
      return m?.[1] ?? m?.[2] ?? "";
    };
    classes.push(...attr("class").split(/\s+/));
    absolute ||= /(?:^|;)\s*position\s*:\s*absolute\s*(?:;|$)/i.test(attr("style"));
  }
  if (classes.includes("layout-free")) return true;
  return absolute && !classes.some((c) => c.startsWith("layout-"));
}

const VOID_TAGS = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"]);

/// 最上位の `<section>` の直下の要素それぞれの class（語の配列）。
function topLevelClasses(html: string): string[][] {
  const open = /^\s*<section\b[^>]*>/i.exec(html);
  if (!open) return [];
  const out: string[][] = [];
  let depth = 0;
  // 属性の値の中の `>`（代替テキストなど）で切らない。
  const tag = /<(\/?)([a-zA-Z][\w-]*)\b((?:[^>"']|"[^"]*"|'[^']*')*?)(\/?)>/g;
  tag.lastIndex = open[0].length;
  for (let t = tag.exec(html); t; t = tag.exec(html)) {
    const [, close, name, attrs, selfClose] = t;
    const lower = name.toLowerCase();
    if (close) {
      if (depth === 0) break; // </section>
      depth--;
      continue;
    }
    if (depth === 0) out.push((/\bclass\s*=\s*"([^"]*)"/i.exec(attrs)?.[1] ?? "").split(/\s+/));
    if (!selfClose && !VOID_TAGS.has(lower)) depth++;
  }
  return out;
}

/// スライドが色面（表紙・章扉・締め・メッセージの地のグラデーション）に乗るか。地を指定したスライドは色面にならない。
/// 枠を出さない表紙（`none`）も色面なので、`chromeVariant` の `panel` だけでは足りない。
export function onHeroGround(html: string, hasBg = false): boolean {
  const variant = chromeVariant(html, hasBg);
  return variant === "panel" || (variant === "none" && !hasBg);
}

/// スライドの描画文書に付ける CSP。サニタイズを抜けた参照があっても外へ取りに行かせない（サーバの
/// 許可と同じく画像は data: のみ。共同編集の WebSocket 経由の編集はサーバのサニタイザを通らない・PIT-40）。
export const SLIDE_CSP = "default-src 'none'; img-src data: blob:; style-src 'unsafe-inline'; font-src data:";

export const escapeHtml = (s: string): string =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/// スライド 1 枚の枠の HTML（出すものが無ければ空文字）。スライド本文の後ろ（重なり順で上）に置く。
export function slideChromeHtml(html: string, chrome: SlideChrome | undefined, hasBg = false): string {
  if (!chrome || (!chrome.footer?.trim() && !chrome.pageNumbers)) return "";
  const variant = chromeVariant(html, hasBg);
  if (variant === "none") return "";
  const text = chrome.footer?.trim();
  const footer = text ? `<span class="slide-footer">${escapeHtml(text)}</span>` : "";
  const page = chrome.pageNumbers ? `<span class="slide-page">${chrome.page}</span>` : "";
  return `<div class="slide-chrome" data-variant="${variant}" aria-hidden="true">${footer}${page}</div>`;
}

/// 枠の CSS（`el` = 枠の要素のセレクタ）。編集キャンバスでは枠を本文の外に置くため、テーマの変数も
/// ここで当てる（地の色を指定したスライドでは `bg` を渡し、その地で読める文字色にする）。
export function slideChromeCss(el: string, theme: SlideTheme, bg?: string): string {
  const adapt = bgTextVars(theme, bg);
  return `
${el} {
  ${themeVars(theme)};${adapt ? ` ${adapt};` : ""}
  position: absolute; left: 96px; right: 96px; bottom: 24px; z-index: 3; margin: 0;
  display: flex; align-items: baseline; gap: 24px; pointer-events: none; user-select: none;
  font-family: var(--slide-font-body); font-size: 12px; line-height: 1.2; color: var(--slide-muted);
}
${el} .slide-footer { flex: 1 1 auto; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
${el} .slide-page { flex: none; margin-left: auto; font-weight: 700; font-variant-numeric: tabular-nums; }
${el}[data-variant="panel"] { color: var(--slide-panel-fg); }
/* 全面写真では下端の暗い帯の上に載る。 */
${el}[data-variant="cover"] { color: rgba(255, 255, 255, 0.86); }
/* 左右分割ではフッターが左の色面（幅 42%）の上に載るので、色面の中に収める。 */
${el}[data-variant="split"] .slide-footer { color: var(--slide-panel-fg); max-width: 400px; }
/* 色面が右の段なら、フッターは左の地（色面の手前まで）に、ページ番号は右の色面に載る。 */
${el}[data-variant="split-right"] .slide-footer { max-width: 560px; }
${el}[data-variant="split-right"] .slide-page { color: var(--slide-panel-fg); }
`;
}

/// スライドの描画 CSS（`root` = スライド 1 枚を表す要素のセレクタ）。
///
/// root はキャンバス 1280×720 に固定し、既定は「余白つき・縦中央寄せ」の流し込み
/// （レイアウトクラスを使わない素の HTML でも整って見える）。`.layout-*` を持つ最上位要素は
/// キャンバス全面を占めて独自の配置をとる。
export function slideCss(root: string, theme: SlideTheme, bgOverride?: string): string {
  const r = root;
  const bg = bgOverride ?? "var(--slide-bg)";
  // 地の色を指定したら、その地で読める文字色にする（変数で渡す地は呼び出し側が同じ変数を当てる）。
  const adapt = bgTextVars(theme, bgOverride);
  // 淡い地に置いた数値の色（指定した地の上では、見出し・アクセントとも読める色へ差し替わる）。
  const statColor = theme.stat === "heading" ? "var(--slide-heading)" : "var(--slide-accent)";
  // 地を指定した色面のスライド（表紙・章扉・締め・メッセージ）は、その地を活かす（グラデーションで覆わず、文字は本文の色に戻す）。
  const hero = ":is(.layout-title, .layout-section, .layout-center, .layout-message)";
  /// 色面の上の、見出し帯で始まる段（淡い箱にする段）。色面のスライドは背景を差し替えていないときだけ。
  const headingBoxOnGround = `:is(.layout-split > .panel, .card-accent${bgOverride ? "" : `, ${hero}`}) .cols > div:not(.card):not(.card-accent):has(> .heading-bar:first-child)${onGround}`;
  // 本文の最後の要素か（下端に別に置く注記だけが後ろにあっても最後とみなす）。
  const bodyLast = ":not(:has(~ :not(.footnote)))";
  // 本文の最後の要素か、後ろに結論の帯（と注記）だけが続くか。
  const beforeTakeaway = ":not(:has(~ :not(.footnote, .takeaway)))";
  // 淡い地の箱にする横並びの手順（本文の最後のもの、と、結論の帯が続き箱にしても収まると見積もれたもの）。
  const stepsRow = [
    `${r} .layout-content > .steps.row${bodyLast}`,
    `${r}:is([data-fit="1"], [data-fit="2"], [data-fit="3"]) .layout-content > .steps.row${nextBand}${beforeTakeaway}`,
  ];
  // 結論の帯が続く横並びの手順のうち、字を一段上げるだけに留めるもの（fit.ts の contentRowStepsFit が 1・2 段。3 段は
  // 帯の続かない箱と同じ字にする）。
  const stepsRowSmallText = `${r}:is([data-fit="1"], [data-fit="2"]) .layout-content > .steps.row${nextBand}${beforeTakeaway}`;
  // 結論の帯が続く横並びの手順のうち、箱にするだけで字は既定のままにするもの（fit.ts の contentRowStepsFit が 1 段）。
  const stepsRowPlainText = `${r}[data-fit="1"] .layout-content > .steps.row${nextBand}${beforeTakeaway}`;
  // 残りの高さに均等に並べる縦の手順（本文の最後か結論の帯が続き、段が上限の高さに収まると見積もれたもの）。
  const columnSteps = `${r}[data-fit="1"] .layout-content > .steps:not(.row)${beforeTakeaway}`;
  // 見出しで始まる地の無い段だけの段組か（カード・見出し帯・図の段や、段でない子を含まない）。
  const headedCols = ":has(> div > h3:first-child):not(:has(> :not(div), > .card, > .card-accent, > .grow, > div > :first-child:not(h3)))";
  // 見出しで始まる段だけの段組を箱にする組み（本文の最後か、後ろに結論の帯だけが続く。fit.ts の contentColsFit）。
  // fit.ts の contentColsFit は、文が短ければ箱にしたうえで字を一段上げる 2 段を返す。
  const colsBox = [
    `${r}:is([data-fit="1"], [data-fit="2"]) .layout-content > .cols${headedCols}${bodyLast}`,
    `${r}:is([data-fit="1"], [data-fit="2"]) .layout-content > .cols${headedCols}${nextBand}${beforeTakeaway}`,
  ];
  // カードか見出し帯の箱だけを並べた段組で、本文の最後か後ろに結論の帯だけが続くもの（段がもとから箱なので、
  // 伸ばしても文の幅は変わらず、見積もり無しで伸ばせる）。`:has()` は入れ子にできないので、見出し帯で始まらない地の無い段を別に除く。
  // 画像・整形済みテキストのあるスライドは除く（それらは縮められるので、段を伸ばした分だけ画像や文が削られた）。
  // そのうち、どの段も見出しと文 1 つ（段落か箇条）だけのもの。見出しの行の高さを段どうしでそろえる（fit.ts の contentColsFit も同じ形で見積もる）。
  const colsHeadRow = colsBox.map((sel) => `${sel}:not(:has(> div > :nth-child(3), > div > h3:only-child, > div > h3 + :not(p, ul, ol)))`);
  const boxedColsBase = `${r} .layout-content:not(:has(> img, > pre)) > .cols:not(:has(> :not(.card, .card-accent, div), > div:not(.card, .card-accent) > :first-child:not(.heading-bar)))`;
  const boxedCols = [`${boxedColsBase}${bodyLast}`, `${boxedColsBase}${nextBand}${beforeTakeaway}`];
  // 表は地を持たず色面に直に乗るので、セル・見出し・罫線を色面の文字色にする（本文の暗い色のままでは読めない）。
  // 地を指定したスライドは色面にならないので、本文の表のままにする。
  const heroTable = bgOverride
    ? ""
    : `
${r} ${hero} :is(th, td, td strong, td b) { color: var(--slide-panel-fg); }
${r} ${hero} :is(th, td) { border-bottom-color: var(--slide-hero-faint); }
${r} ${hero} th { border-bottom-color: var(--slide-panel-fg); }
${r} ${hero} tbody > tr.accent { --row-fill: var(--slide-hero-row); }
${r} ${hero} tbody > tr.accent > * { color: var(--slide-panel-fg); }`;
  // 色面（表紙・章扉・締め・メッセージ）に置いたグラフは、地のアクセント色に沈まないよう、図の中の色を
  // 色面の文字の色に差し替える（棒・線は文字色、強調しない棒・軸は淡い色、構成比の灰色の片は透かす）。
  // 地を指定したスライドは色面にならないので、本文のグラフの色のままにする。
  const heroChart = bgOverride
    ? ""
    : `/* 色面に置いたグラフ */
${r} ${hero} :is(.chart, .line-chart, .hbars, .donut, .timeline, .org)${onGround} {
  --slide-accent: var(--slide-panel-fg); --slide-heading: var(--slide-panel-fg); --slide-muted: var(--slide-hero-text);
  --slide-dim-value: var(--slide-hero-soft); --slide-dim-unit: var(--slide-hero-text);
  --slide-border: var(--slide-hero-faint); --slide-dim: var(--slide-hero-faint); --figure-ground: transparent; --plan-fill: transparent;
}
${r} ${hero} .org${onGround} { --slide-surface: transparent; }
${r} ${hero} .org${onGround} > .org-node:nth-child(1 of .org-node) { background: var(--slide-panel-fg); border-color: var(--slide-panel-fg); }
${r} ${hero} .org${onGround} > .org-node:nth-child(1 of .org-node) > * { color: var(--slide-panel); }
${ganttOnPanel(`${r} ${hero}`)}`;
  // 色面のスライドに置いた手順の番号の丸も、地（既定はアクセント色）に溶けないよう色面の文字色の丸にする。
  const heroSteps = bgOverride ? "" : `\n${r} ${hero} { --step-num-bg: var(--slide-panel-fg); --step-num-fg: var(--slide-panel); }`;
  const coverOverride = bgOverride
    ? `${root} ${hero} { background: transparent; color: var(--slide-fg); }
${root} ${hero} :is(h1, h2, h3, .lead, .statement, .section-num, strong) { color: var(--slide-heading); }
${root} ${hero} .eyebrow, ${root} ${hero} > .eyebrow:first-child { color: var(--slide-accent); border-left-color: var(--slide-accent); }
${root} ${hero} :is(.lead, p:not([class])), ${root} ${hero} > .lead ~ p:not([class]) { color: var(--slide-muted); }
${root} ${hero} .accent-bar { background: var(--slide-accent); }
${root} ${hero} .footnote { color: var(--slide-muted); }`
    : "";
  return `
${r} { ${themeVars(theme)};${adapt ? ` ${adapt};` : ""} --figure-ground: ${bg};
  /* 色面が差し替える前の文字色（色面の中に置いた淡いカードで戻す）。 */
  --slide-heading-base: var(--slide-heading); --slide-fg-base: var(--slide-fg); --slide-muted-base: var(--slide-muted); }
${r}, ${r} *, ${r} *::before, ${r} *::after { box-sizing: border-box; }
${r} {
  position: relative; width: ${SLIDE_WIDTH}px; height: ${SLIDE_HEIGHT}px; overflow: hidden; margin: 0;
  display: flex; flex-direction: column; justify-content: center;
  padding: 72px 96px;
  font-family: var(--slide-font-body); color: var(--slide-fg); background: ${bg};
  font-size: 18px; line-height: 1.8;
  line-break: strict; word-break: auto-phrase; overflow-wrap: anywhere;
  /* 和文と数字・英字のあいだの間隔は表示側で入れる（空白で書くと数字と単位が行末で泣き別れる）。 */
  text-autospace: normal;
  /* 行頭の開き括弧（「『（など）の前の半角の空きは、段落・見出しの 1 行目でも詰める（既定では 1 行目だけ残り、
     左にそろえた文の頭が半角だけ右へ入って見えた）。 */
  text-spacing-trim: trim-start;
  -webkit-font-smoothing: antialiased; text-rendering: optimizeLegibility;
}
${r} h1, ${r} h2, ${r} h3, ${r} h4 {
  font-family: var(--slide-font-heading); color: var(--slide-heading);
  margin: 0; text-wrap: balance;
}
${r} h1 { font-size: 48px; font-weight: 800; line-height: 1.25; letter-spacing: -0.01em; margin-bottom: 24px; }
${r} h2 { font-size: 32px; font-weight: 700; line-height: 1.4; margin-bottom: 20px; }
${r} h3 { font-size: 22px; font-weight: 700; line-height: 1.45; margin-bottom: 8px; }
/* 本文の小見出しはアクセント色にし、見出し・小見出し・本文の段差を色でも付ける（同じ濃紺では本文に埋もれた）。 */
${r} :is(.layout-content, .layout-split) h3 { color: var(--slide-accent); }
${r} h4 { font-size: 18px; font-weight: 700; line-height: 1.5; margin-bottom: 6px; }
${r} p { margin: 0 0 10px; }
/* 本文の折り返しは文節の区切り（word-break: auto-phrase）に任せる。text-wrap: pretty を重ねると、
   最後の行を長くするために文節の途中（「問い｜合わせ」）で折ってしまう。
   リード文と箇条は行の長さをそろえ、最後の行に文節が 1 つだけ残らないようにする（balance は文節の区切りを守り、行の数も
   増やさないので fit.ts の見積もりは変わらない）。箇条は 2 行に折れるものが多く、「〜すること」の「こと」だけが次の行に
   残っていた。ただし見出しの下のリード文だけは pretty にする（理由と確かめたことは下の .layout-content > h2 + .lead）。 */
${r} .lead { text-wrap: balance; }
/* 段組の箱（cols の各段）の本文も行の長さをそろえる。箱は狭く、文が 2〜3 行に折れて「検知します。」「1名でした。」だけが
   次の行に残っていた（実 LLM のデッキの段の本文 234 本で、最後の行が幅の 3 割に満たないものが 20 本。balance では 0 本で、
   行の数が変わったものは無い）。同じ箱を組み直して伏せて比べると、balance が 18 対 6（同等 2）で選ばれた。
   幅の広い段（grow・1 段だけの段組）は除く: 見出しの下のリード文と同じく、2 行が幅の半ばで終わって不自然に見える。
   pptx では改行を固定せず PowerPoint に折り返させる（export.ts の isBalanced）。 */
${r} .cols > div:not(.grow, :only-child) > p:not([class]:not([class=""])) { text-wrap: balance; }
${r} ul, ${r} ol { margin: 0 0 10px; padding-left: 1.3em; }
${r} li { margin: 0 0 6px; padding-left: 0.2em; text-wrap: balance; }
${r} li::marker { color: var(--slide-accent); font-weight: 700; }
${r} a { color: var(--slide-accent); text-decoration: underline; text-underline-offset: 0.15em; }
${r} strong, ${r} b { font-weight: 700; color: var(--slide-heading); }
${r} mark { background: var(--slide-accent-soft); color: inherit; padding: 0 0.15em; border-radius: 4px; }
${r} img { max-width: 100%; height: auto; border-radius: 12px; }
/* 数字の前の 1 字の接頭語（第・約・計など）と数字を行末で分けない。かな 1 字と句読点（2回にし、の「し、」）で行を始めない
   （表示用の HTML だけに入る span。nobr.ts）。 */
${r} .${NOBR_CLASS}, ${r} .${KANA_CLASS} { white-space: nowrap; }
/* 年月日の日付は、年・月・日のあいだで行を分けない。漢字の語（部門・方法）も語の中で行を分けない（Chrome の文節の区切りが
   「部｜門間」と語の途中に切れ目を置いた）。日付は長いので nowrap にはせず、塊の中の区切りだけを止める
   （狭い表のセルでは overflow-wrap: anywhere で折れ、隣のセルに重ならない）。 */
${r} :is(.${DATE_CLASS}, .${WORD_CLASS}) { word-break: keep-all; }
/* ドライブの画像（ブロックとして入れたもの）は縦横比を保ったまま枠に収める（レイアウトの残りの高さまで
   縮み、はみ出さない）。縦に並べるレイアウトの中で横に引き伸ばされないよう、行の頭（中央寄せの
   レイアウトでは中央）に置く。それ以外の画像（文中の画像など）の見た目は変えない。 */
${r} img[data-shiki-node] { display: block; min-height: 0; object-fit: contain; align-self: flex-start; }
${r} .layout-center > img[data-shiki-node] { align-self: center; }
${r} hr { border: 0; height: 2px; background: var(--slide-border); margin: 24px 0; }
${r} blockquote {
  margin: 0 0 16px; padding: 4px 0 4px 28px; border-left: 6px solid var(--slide-accent);
  font-family: var(--slide-font-heading); color: var(--slide-heading);
}
${r} pre, ${r} code { font-family: ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace; }
${r} code { font-size: 0.9em; background: var(--slide-surface); border-radius: 6px; padding: 0.1em 0.35em; }
${r} pre { font-size: 15px; line-height: 1.6; background: var(--slide-surface); border-radius: 10px; padding: 16px 20px; margin: 0 0 16px; overflow: hidden; }
/* 整形済みテキストは字の位置で列をそろえるので、括弧の空きを詰めない（行頭の「だけ半角ずれて列が崩れる）。 */
${r} pre { text-spacing-trim: space-all; }
${r} pre code { background: none; padding: 0; font-size: inherit; }
/* 表は地を敷かない罫線だけの組み（角の無い形なので、角丸のカードと並べても不揃いにならない）。
   見出し行はアクセントの太い下罫、先頭列は行の見出しとして太字・狭めの固定幅にする。 */
${r} table { width: 100%; border-collapse: collapse; table-layout: fixed; font-size: 16px; line-height: 1.6; margin: 0 0 16px; }
${r} th, ${r} td { padding: 12px 16px; text-align: left; vertical-align: top; border-bottom: 1px solid var(--slide-border); }
${r} th { color: var(--slide-heading); font-weight: 700; padding-top: 0; border-bottom: 3px solid var(--slide-accent); }
/* 見出しの行（thead の行。thead の無い表は、先頭の行がすべて th ならその行）は下の罫にそろえる。1 つだけ折り返した
   見出しが罫の下へはみ出さず、ほかの 1 行の見出しが罫から浮かない。 */
${r} :is(thead > tr, tbody:first-child > tr:first-child:not(:has(> td))) > th:not(.layout-free *) { vertical-align: bottom; }
/* 空のセル（足したばかりの行・列）も 1 行の高さを保つ（行が潰れて見えない・押せない、を防ぐ）。 */
${r} :is(th, td):empty::before { content: "\\200b"; }
${r} tr > :first-child { width: 26%; padding-left: 0; }
/* 左端と同じく右端も表の罫線の端に揃える（右寄せの数値の列が、罫線の端から浮かない。強調の行のある表だけは、地の縁から
   字を離すため両端を少し空ける。下の tr.accent）。 */
${r} tr > :last-child { padding-right: 0; }
${r} td:first-child { color: var(--slide-heading); font-weight: 700; }
/* 値の列の強調は行見出しの太字と見分けがつくようアクセント色にする。 */
${r} td:not(:first-child) strong, ${r} td:not(:first-child) b { color: var(--slide-accent); }
${r} svg { max-width: 100%; }

/* ── レイアウト（最上位・キャンバス全面） ── */
${r} > [class*="layout-"] {
  position: absolute; inset: 0; display: flex; flex-direction: column;
  padding: 72px 96px; background: ${bgOverride ? "transparent" : bg};
}
/* 自由なデザイン（要素の style に位置と見た目を書く）。版面の余白と、テーマが要素に付ける飾り（段落の間・表の罫線と
   先頭列の太字・画像の角丸・強調の色）を外し、style に書いた見た目だけで描く。 */
${r} > .layout-free { padding: 0; display: block; }
${r} .layout-free :is(p, h1, h2, h3, h4, ul, ol, li, table, blockquote) { margin: 0; }
${r} .layout-free table { width: auto; font-size: inherit; line-height: 1.2; }
${r} .layout-free :is(th, td) {
  padding: 0; border: none; width: auto; color: inherit; font-weight: inherit; vertical-align: middle; text-align: left;
}
${r} .layout-free :is(th, td):empty::before { content: none; }
${r} .layout-free img { max-width: none; border-radius: 0; }
${r} .layout-free :is(strong, b, a), ${r} .layout-free td:not(:first-child) :is(strong, b) { color: inherit; }
/* 表紙と章扉は全面をグラデーションの色面にし、題を左下に置く（右上は地の光と章番号に空ける）。 */
${r} .layout-title, ${r} .layout-section {
  justify-content: flex-end; padding-bottom: 112px;
}
/* 締めとメッセージも同じ色面にし、章の区切り・言い切りが本文の淡い地と見分けられるようにする。 */
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message) { background: var(--slide-hero); color: var(--slide-panel-fg); }
${r} :is(.layout-center, .layout-message) { background: var(--slide-hero-calm); }
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message) .footnote { color: var(--slide-hero-faint); }
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message) :is(h1, h2, h3, .eyebrow, .lead, .statement, strong) { color: var(--slide-panel-fg); }
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message) :is(.lead, p:not([class])) { color: var(--slide-hero-text); }
/* 色面の中に置いたカードは、淡い地の上の本文と同じ色に戻す（色面の白い文字のまま淡い地に乗っていた）。
   淡いカードだけの規則は、色面のカードを「card card-accent」と重ねて書いたときに効かせない（数値が地と同じ差し色になって
   消え、本文・リードの色も色面のカードと変わっていた）。:where() で詳細度は .card のままにする。 */
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message, .layout-cover) .card:where(:not(.card-accent)) { color: var(--slide-fg); }${heroTable}
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message, .layout-cover) .card:where(:not(.card-accent)) :is(h1, h2, h3, h4, strong) { color: var(--slide-heading); }
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message, .layout-cover) .card:where(:not(.card-accent)) :is(.lead, p:not([class])) { color: var(--slide-fg); }
${bgOverride ? "" : `${r} :is(.layout-title, .layout-section, .layout-center, .layout-message, .layout-cover) .stat-value { color: var(--slide-panel-fg); }\n`}${r} :is(.layout-title, .layout-section, .layout-center, .layout-message, .layout-cover) .card:where(:not(.card-accent)) .stat-value { color: ${statColor}; }
${r} .layout-title h1 { font-size: 72px; line-height: 1.3; margin-bottom: 24px; }
${r} .layout-title .lead { font-size: 22px; }
${r} .layout-section h1 { font-size: 52px; margin-bottom: 16px; }
${r} .section-num {
  font-family: var(--slide-font-heading); font-size: 96px; font-weight: 800; line-height: 1;
  letter-spacing: -0.03em; color: var(--slide-accent); margin: 0 0 24px;
}
/* 章扉の番号は右上に大きく細く置き、章の区切りを遠目にも分かる目印にする。 */
${r} .layout-section .section-num {
  position: absolute; top: 40px; right: 96px; margin: 0;
  font-size: 220px; font-weight: 300; letter-spacing: -0.04em; color: var(--slide-panel-fg);
}
${r} :is(.layout-title, .layout-section, .layout-center, .layout-message) .accent-bar { background: var(--slide-panel-fg); }
${heroChart}${heroSteps}
/* 色面のカード・左右分割の色面に置いた図も、地（既定はアクセント色）に沈まないよう色面の文字の色で描く。
   地を指定しても、この 2 つは色面のまま残る。 */
${r} :is(.card-accent, .layout-split > .panel) :is(.chart, .line-chart, .hbars, .donut, .timeline, .org)${onGround} {
  --slide-accent: var(--slide-panel-fg); --slide-heading: var(--slide-panel-fg); --slide-muted: var(--slide-hero-text);
  --slide-dim-value: var(--slide-hero-soft); --slide-dim-unit: var(--slide-hero-text);
  --slide-border: var(--slide-hero-faint); --slide-dim: var(--slide-hero-faint); --figure-ground: transparent; --plan-fill: transparent;
}
/* 色面の体制図は、箱の地を抜いて淡い枠だけにし、先頭の箱は色面の文字の色で塗って地の色の字にする（地のままだと、先頭の
   箱が色面に溶け、ほかの箱は淡い地に白い字が乗って読めなかった）。 */
${r} :is(.card-accent, .layout-split > .panel) .org${onGround} { --slide-surface: transparent; }
${r} :is(.card-accent, .layout-split > .panel) .org${onGround} > .org-node:nth-child(1 of .org-node) { background: var(--slide-panel-fg); border-color: var(--slide-panel-fg); }
${r} :is(.card-accent, .layout-split > .panel) .org${onGround} > .org-node:nth-child(1 of .org-node) > * { color: var(--slide-panel); }
${ganttOnPanel(`${r} :is(.card-accent, .layout-split > .panel)`)}
${r} .layout-content { justify-content: flex-start; padding-top: 80px; }
/* 本文は種類によらず見出しの下から同じ間隔で始める（中央寄せと上詰めが混ざると、送るたびに位置が跳ねる）。 */
${r} .layout-content > h2 { margin-bottom: 32px; }
/* 見出しの直後の導入文は見出しを補う地の文として本文の色で置き、本文との間を空ける（淡い色では注記に見えた）。 */
${r} .layout-content > h2 + .lead { margin: -12px 0 32px; max-width: 62em; color: var(--slide-fg); font-size: 18px; line-height: 1.8; }
/* 見出しの下のリード文は行いっぱいに折り、最後の行だけを整える（pretty）。balance では 2 行に折れると 1 行目が本文の幅の
   5〜6 割で終わり、1 行で収まるリード文と幅がそろわず、文の途中で不自然に改行されたように見えた。本文の幅いっぱいの
   リード文では pretty も文節の区切りで折り、行の数も変えない（実 LLM のデッキのリード文 720 本・2 行以上は 298 本で、
   文節の途中で折れたものも行の数が変わったものも無かった。「問い｜合わせ」は狭い段の本文で起きていた）。pretty を
   解さない表示では上の balance のまま。 */
${r} .layout-content > h2 + .lead { text-wrap: pretty; }
/* 段落や箇条の後に続く小見出しは、前の項目との間を空けて項目の区切りを示す。 */
${r} :is(p, ul, ol) + :is(h3, h4) { margin-top: 24px; }
/* 見出しの上のラベルは見出しの位置を動かさない（ラベルの有無で見出しが上下しない）。 */
${r} .layout-message { justify-content: center; }
/* 見出しの後ろに書かれたラベルも、同じ左上の章ラベルとして扱う（書く順でラベルの位置が変わらない）。 */
${r} .layout-content > .eyebrow:is(:first-child, h2 + *), ${r} .layout-message > .eyebrow:first-child {
  position: absolute; top: 40px; left: 96px; right: 96px; margin: 0;
  border-left: 4px solid var(--slide-accent); padding-left: 12px; line-height: 1.2;
}
/* 色面の上のラベルは、縦棒も色面の文字色にする（アクセント色では地に沈んだ）。 */
${r} :is(.layout-center, .layout-message) .eyebrow, ${r} .layout-message > .eyebrow:first-child { border-left-color: var(--slide-panel-fg); }
${r} .layout-center { justify-content: center; align-items: center; text-align: center; }
/* 中央寄せの締めの言い切りと見出しは、句読点・括弧を半角の字形（OpenType の halt）で組む。全角の「、」「。」は字の右半分が
   空きで、行末に来ると行がその分（40px の字で 10〜20px）左へずれて見えた（2 行の言い切りのうち句点で終わる行だけ左に出た）。
   Chrome には行末の約物の空きを詰める text-spacing-trim: trim-both が無く、どこで行が折れるかは描くまで分からないので、
   文の約物をすべて詰める（大きな字の見出しの約物詰め）。小さな注記は「・」が詰まって読みにくくなるので詰めない。 */
${r} .layout-center > :is(h1, h2, .statement) { font-feature-settings: "halt"; }
/* 中央寄せは子を中身の幅に縮める。カード（幅のコンテナ）・幅 0 から割り付ける段組や図（列が minmax(0, 1fr)、段が
   flex-basis: 0、棒が %）は中身の幅が 0 になり、カードは左右の余白の幅（56px）まで潰れて字が 1 字ずつ折り返し、数値も
   0px、図は棒が消えて項目名がくっついていた。段組と図は本文の幅いっぱいに取り、単独のカード（div に包んだものも）は
   読める幅（640px）で中央に置く。 */
${r} .layout-center > :is(.cols, .chart, .hbars, .steps.row, .gantt, .org) { align-self: stretch; }
${r} .layout-center > :is(.card, .card-accent, div:not(.cols):has(> :is(.card, .card-accent))) { width: min(100%, 640px); }
/* カード・段組の前は、本文のスライドの見出しの下と同じく 32px 空ける（中央寄せの見出しやリードの下はリード向けの
   16〜24px で、カードの箱が詰まって見えた）。:has() の中に :has() は書けないので、div に包んだカードは子の結合子で拾う。
   カードを縦に重ねたときは、隣のカードどうしの間（16px）にする。 */
${r} .layout-center > :has(+ :is(.cols, .card, .card-accent), + div > :is(.card, .card-accent)) { margin-bottom: 32px; }
${r} .layout-center > :is(.card, .card-accent):has(+ :is(.card, .card-accent)) { margin-bottom: 16px; }
/* 締めの補足は下の段ほど弱く（リードの後ろの地の文がリードより明るく見えていた）。 */
${r} .layout-center > .lead ~ p:not([class]) { font-size: 16px; color: var(--slide-hero-faint); }
${r} .layout-message > .cols { gap: 64px; align-items: center; }
/* 言い切りと補足は 3:2（補足が 1 行 10 字ほどの細い段になっていた）。 */
${r} .layout-message > .cols > .grow { flex: 3 1 0; }
${r} .layout-message > .cols > :not(.grow) { flex: 2 1 0; }
${r} .layout-quote { justify-content: center; }
${r} .layout-quote blockquote { border: 0; padding: 0; font-size: 36px; font-weight: 700; line-height: 1.45; margin-bottom: 32px; max-width: 24em; text-wrap: balance; }
${r} .layout-split { flex-direction: row; padding: 0; }
/* 段はスライド直下の注記を除いた子（注記は .footnote の規則でスライドの下に置く）。:where で詳細度を上げず、段に置いた
   カードの余白（.card）を上書きしない。 */
${r} .layout-split > :where(:not(.footnote)) { position: relative; flex: 1 1 0; min-width: 0; display: flex; flex-direction: column; justify-content: center; padding: 72px 72px; }
${r} .layout-split > * > .footnote { left: 72px; right: 72px; }
/* スライドの外側の端は、ほかのスライドの左右の余白とページ番号の右端（96px）に揃える（2 つの段の間は 72px ずつ）。
   右の段の右を 72px にしていたときは、本文の字がページ番号より 24px 右まで来ていた。fit.ts の splitFit の幅も同じ余白で見積もる。
   最初・最後の段は、注記を除いて数える（スライド直下の注記が最後の子でも、右の段の右を 96px にする）。 */
${r} .layout-split > :where(:not(.footnote):not(:not(.footnote) ~ *)) { padding-left: 96px; }
${r} .layout-split > :where(:not(.footnote):not(:has(~ :not(.footnote)))) { padding-right: 96px; }
${r} .layout-split > :not(.footnote):not(:not(.footnote) ~ *) > .footnote { left: 96px; }
${r} .layout-split > :not(.footnote):not(:has(~ :not(.footnote))) > .footnote { right: 96px; }
${r} .layout-split > .panel .footnote { color: var(--slide-panel-fg); }
${r} .layout-split > .panel { background: var(--slide-panel); color: var(--slide-panel-fg); flex: 0 0 42%; }
/* 色面の中の文字（強調・本文・補助）は色面の文字色にする（地に合わせた文字色は色面の上では読めない）。 */
${r} :is(.layout-split > .panel, .card-accent) {
  --slide-heading: var(--slide-panel-fg); --slide-fg: var(--slide-panel-fg); --slide-muted: var(--slide-panel-fg);
}
${r} .layout-split > .panel h1, ${r} .layout-split > .panel h2, ${r} .layout-split > .panel h3,
${r} .layout-split > .panel .eyebrow, ${r} .layout-split > .panel .lead { color: var(--slide-panel-fg); }
/* 色面に直に置いた数値は色面の文字色（アクセントの数値は、アクセントが色面のテーマで地に溶けていた）。 */
${r} .layout-split > .panel .stat-value { color: var(--slide-panel-fg); }
/* 色面（左右分割の色面・色面のカード）の中の淡いカードは、淡い地の上の本文と同じ色に戻す（色面の白い文字のまま淡い地に
   乗っていた）。 */
${r} :is(.layout-split > .panel, .card-accent) .card:where(:not(.card-accent)) {
  --slide-heading: var(--slide-heading-base); --slide-fg: var(--slide-fg-base); --slide-muted: var(--slide-muted-base); color: var(--slide-fg);
}
${r} :is(.layout-split > .panel, .card-accent) .card:where(:not(.card-accent)) :is(h1, h2, h3, .eyebrow) { color: var(--slide-heading); }
/* 色面のカードの太字（色面の字の色）も戻す。表の値の列の太字は差し色のまま（td:not(:first-child) strong）。 */
${r} .card-accent .card:where(:not(.card-accent)) strong:where(:not(td:not(:first-child) strong)) { color: var(--slide-heading); }
${r} :is(.layout-split > .panel, .card-accent) .card:where(:not(.card-accent)) .lead { color: var(--slide-fg); }
${r} :is(.layout-split > .panel, .card-accent) .card:where(:not(.card-accent)) .stat-value { color: ${statColor}; }
/* 色面の言い切りは本文の見出しより一段大きく（本文側の段落と同じ大きさに見えていた）。 */
${r} .layout-split > .panel h2 { font-size: 40px; line-height: 1.4; }
/* 写真と説明: 左に文、右に写真（本文の余白の内側で、上下いっぱい・枠を埋めて切り抜く）。
   写真の枠が空のとき（編集中に画像を入れていない）は、閲覧・発表・書き出しでは文だけを全幅で見せる。 */
${r} .layout-photo { flex-direction: row; align-items: stretch; gap: 56px; }
${r} .layout-photo > div:not(.image-slot) { flex: 1 1 0; min-width: 0; display: flex; flex-direction: column; justify-content: center; }
${r} .layout-photo > :is(img[data-shiki-node], .image-slot) {
  flex: 0 0 50%; width: 50% !important; height: auto !important; max-width: none; min-height: 0;
  align-self: stretch; object-fit: cover; margin: 0; border-radius: 16px;
}
/* 全面写真: 写真をスライド全面に敷き、見出しを下端の暗い帯に重ねる（どの写真でも白い字が読めるように）。
   写真が無ければ色面の上に同じ帯で見せる。 */
${r} .layout-cover { padding: 0; justify-content: flex-end; }${
    // スライドに地を指定したら、その地を見せる（色面で覆わない）。
    bgOverride ? "" : `\n${r} .layout-cover { background: var(--slide-panel); }`
  }
${r} .layout-cover > :is(img[data-shiki-node], .image-slot) {
  position: absolute; inset: 0; width: 100% !important; height: 100% !important; max-width: none;
  object-fit: cover; margin: 0; border-radius: 0;
}
${r} .layout-cover > .cover-text {
  position: relative; padding: 160px 96px 72px;
  background: linear-gradient(to top, rgba(0, 0, 0, 0.66), rgba(0, 0, 0, 0.38) 55%, rgba(0, 0, 0, 0));
  --slide-heading: #fff; --slide-fg: #fff; --slide-muted: rgba(255, 255, 255, 0.86);
}
${r} .layout-cover > .cover-text h1 { color: #fff; font-size: 52px; line-height: 1.3; margin-bottom: 16px; text-wrap: balance; }
${r} .layout-cover > .cover-text .lead { color: rgba(255, 255, 255, 0.86); margin: 0; }
${r} .layout-cover > .cover-text .eyebrow { color: #fff; }
${r} .layout-cover > .cover-text .stat-value { color: #fff; }
/* 写真に重ねた文の段に置いた淡いカードは、淡い地の上の本文と同じ色に戻す（白に差し替えた見出し・本文の色を元に戻す）。 */
${r} .layout-cover > .cover-text .card:where(:not(.card-accent)) { --slide-heading: var(--slide-heading-base); --slide-fg: var(--slide-fg-base); --slide-muted: var(--slide-muted-base); color: var(--slide-fg); }
${r} .layout-cover > .cover-text .card:where(:not(.card-accent)) :is(h1, h2, h3, .eyebrow) { color: var(--slide-heading); }
${r} .layout-cover > .cover-text .card:where(:not(.card-accent)) .lead { color: var(--slide-fg); }
${r} .layout-cover > .cover-text .card:where(:not(.card-accent)) .stat-value { color: ${statColor}; }
/* 空の画像の枠は描かない（編集キャンバスだけが手がかりを出す）。レイアウトの一覧では見本の絵にする。 */
${r} .image-slot { display: none; }
${r} .image-slot.sample { display: block; background: linear-gradient(135deg, #b9c4d4, #8d9bb0); }

/* ── 部品 ── */
/* 字間は和文のラベルが間延びしない幅に留める（英字の大文字ラベルとも兼ねる）。 */
${r} .eyebrow { font-size: 14px; font-weight: 700; letter-spacing: 0.06em; color: var(--slide-accent); margin: 0 0 16px; }
${r} .lead { font-size: 20px; line-height: 1.7; color: var(--slide-muted); margin: 0 0 16px; }
${r} .muted { color: var(--slide-muted); }
${r} .accent { color: var(--slide-accent); }
${r} .small { font-size: 14px; }
${r} .accent-bar { width: 96px; height: 8px; border-radius: 4px; background: var(--slide-accent); margin: 0 0 32px; flex: none; }
${r} .cols { display: flex; gap: 40px; align-items: stretch; margin: 0 0 16px; }
${r} .cols > * { flex: 1 1 0; min-width: 0; }
/* 見出しで始まる地の無い段は、上罫で段の始まりを示す（カードの段には付けない）。 */
${r} .cols > div:not(.card):not(.card-accent):has(> h3:first-child) { border-top: 3px solid var(--slide-accent); padding-top: 24px; }
/* 数値のカード 1 枚と見出しで始まる文の段 1 つの 2 段組では、文の段をカードの縦の中ほどに置く（上にそろえると、2〜3 行の
   文の下にカードの高さの半分ほどが空き、右だけ軽く見えた）。上罫も文と一緒に下がる。文の段が 2 つ以上あると、段ごとに
   中ほどへ置いた上罫の高さがずれるので、2 段組に限る。 */
${r} .layout-content > .cols:not(:has(> :nth-child(3))):has(> :is(.card, .card-accent) > .stat-value) > div:not(.card):not(.card-accent):has(> h3:first-child) { align-self: center; }
${r} .cols > .grow { flex: 2 1 0; }
/* 見出しで始まる段だけの段組が本文の最後なら、段を淡い地の箱にする（地が無いと、段の文が短いスライドで段の区切りが見えず、
   上に詰まった文だけが残った）。箱は中身の高さにし、伸ばさない（340px まで伸ばすと 1〜2 行の文の下に箱の 6 割が、240px でも
   2 行の文の下に 4 割が空き、空の箱に見えた）。残りは箱の下に空ける。箱の余白の分だけ文の幅が狭まって行が増えるので、
   箱にしても下端に収まると見積もれたとき（fit.ts の contentColsFit が data-fit="1"）だけ箱にする。
   結論の帯が続くときも、帯まで含めて下端に収まると見積もれたときは箱にする。角は丸めない（上罫が角で曲がり、pptx の四角い
   塗りとも合わない）。投影で地の色が飛んでも段の輪郭が残るよう、手順の箱と同じく細い罫で囲む。 */
${colsBox.join(", ")} { flex: none; }
${colsBox.map((sel) => `${sel} > div`).join(", ")} {
  padding: 24px 24px 20px; background: var(--slide-surface); border: 1px solid var(--slide-border); border-top: 3px solid var(--slide-accent);
}
/* 箱の最後の文の下の空きは除き、箱の余白だけにする（中身の高さの箱では、段落の空きの分だけ下の余白が上より広く見えた）。 */
${colsBox.map((sel) => `${sel} > div > :last-child`).join(", ")} { margin-bottom: 0; }
/* どの段も見出しと文 1 つだけの箱は、見出しと文を 2 段の格子に置き、見出しの段の高さを段どうしでそろえる（subgrid）。
   1 つの段だけ見出しが 2 行に折り返すと、その段だけ文が 1 行下がって始まり、横に並ぶ文の頭がずれて見えた。 */
${colsHeadRow.join(", ")} { display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); grid-template-rows: auto auto; row-gap: 0; }
${colsHeadRow.map((sel) => `${sel} > div`).join(", ")} { display: grid; grid-row: span 2; grid-template-rows: subgrid; grid-template-columns: minmax(0, 1fr); row-gap: 0; }
/* 見出し・文は格子の段の高さに伸ばさない（伸ばすと 1 行の見出しが複数行の高さの箱になり、pptx で 1 行として置かれなくなる）。 */
${colsHeadRow.map((sel) => `${sel} > div > *`).join(", ")} { align-self: start; }
/* 文が短く字を一段上げた箱（data-fit="2"）は、上下の余白を広げる。上下の余白は fit.ts の COLS_BOX_PAD（2 段）と合わせる。 */
${colsBox.map((sel) => `${sel.replace(':is([data-fit="1"], [data-fit="2"])', '[data-fit="2"]')} > div`).join(", ")} { padding-top: 32px; padding-bottom: 28px; }
/* カード・見出し帯の箱だけの段組も、本文の最後か結論の帯だけが続くなら 340px を目安の高さにする（中身の高さで止めると、
   数値のカードや見出し帯の段の下、結論の帯の下が 100px 余り空いた）。残りが少なければ中身の高さまで縮む。
   数値のカードは、伸びた分を札の下と、表示で最後に来るもの（数値の後ろの説明の最後、説明が無ければ数値）の下に等しく分け、
   数値をカードの中ほどに置く（下に寄せたままだと札との間だけが空いた）。札の行数がカードごとに違うと、数値の高さは
   その差の半分だけずれる（下に寄せる組みでは揃っていた）。札が折り返すのは幅の狭い 4 枚並びの長い札に限られるので、中ほどに置く方を取る。 */
${boxedCols.join(", ")} { flex: 0 10000 340px; }
/* 数値の無い段（文のカード・見出し帯の箱）は中身の高さにする（340px まで伸ばすと、1〜2 行の文や 2 項目の箇条の下に
   箱の 4〜6 割が、240px でも 2 行の文の下に 4 割が空き、空の箱に見えた）。余白は変えない（この箱の文の量は見積もらないので、
   余白を広げると、長い文の箱が下端や注記に食い込む）。数値のカードは数値を中ほどに置くので、340px のまま。 */
${boxedCols.map((sel) => `${sel}:not(:has(> * > .stat-value))`).join(", ")} { flex: none; }
${boxedCols
  .flatMap((sel) => [
    `${sel} > :has(> .stat-value) > .stat-value ~ :not(.stat-label):not(:has(~ :not(.stat-label)))`,
    `${sel} > :has(> .stat-value):not(:has(> .stat-value ~ :not(.stat-label))) > .stat-value`,
  ])
  .join(", ")} { margin-bottom: auto; }
/* 箱の段では、説明の付いたカードの数値の下の 4px も伸びる分の外に残るので、説明の無いカードはその分も空ける
   （:has は入れ子にできないので、段の中のカードは :is で数える）。 */
${boxedCols
  .map(
    (sel) =>
      `${sel}:has(> :is(.card, .card-accent) > .stat-value ~ p:not(.stat-label)) > :is(.card, .card-accent):has(> .stat-value):not(:has(> .stat-value ~ :not(.stat-label)))`,
  )
  .join(", ")} { padding-bottom: calc(24px + 4px + 12px + 3.2 * var(--stat-note-size)); }

/* 3 列以上の段は 1 列の幅が 260px 前後になるので、本文を一段下げて 1 行の字数を確保する
   （26px のままでは 1 行 10 字で、文節が収まらず語の途中で折り返していた）。 */
${r} .cols:has(> :nth-child(3)) > * > p:not([class]), ${r} .cols:has(> :nth-child(3)) > * li { font-size: 16px; line-height: 1.75; }
${r} .cols > * > ul, ${r} .cols > * > ol { padding-left: 1.1em; }
/* 見出し帯のすぐ下の 1 行は、後ろに箇条や文が続くなら、その段の要約として後ろより強く太く置く（同じ太さだと箇条と区別が
   付かなかった）。どの段も帯の下に文が 1 つだけ（札などは除く）なら太くしない（帯の見出しと強さの差が無くなった）。
   要約の後ろに続くものがある段が 1 つでもあれば、隣の段の帯の下の文もそろえて太くする。色は段から継がせる
   （見出し色を当てると、色面のカードや帯の上で地と同色になる）。 */
${r} .cols:has(> * > .heading-bar + p:not([class]) ~ :is(ul, ol, p:not([class]))) > * > .heading-bar + p:not([class]) { font-weight: 700; }
/* 枠線は投影で地色が飛んでもカードの輪郭を残すため。「card card-accent」と重ねて書いた色面のカードには縁を付けない
   （淡い縁が残り、先頭の見出し帯が縁の分だけ下がって隣のカードの帯と 1px ずれていた）。 */
${r} .card:where(:not(.card-accent)) { background: var(--slide-surface); border: 1px solid var(--slide-border); border-radius: 12px; padding: 24px 28px; }
${r} :is(.card, .card-accent) > :last-child { margin-bottom: 0; }
${r} .card-accent { background: var(--slide-panel); color: var(--slide-panel-fg); border-radius: 12px; padding: 24px 28px; }
${r} .card-accent h1, ${r} .card-accent h2, ${r} .card-accent h3, ${r} .card-accent strong, ${r} .card-accent .stat-value, ${r} .card-accent .stat-label { color: var(--slide-panel-fg); }
${r} .stat-value { font-family: var(--slide-font-heading); font-size: 56px; font-weight: 800; line-height: 1.1; color: ${statColor}; margin: 0 0 8px; letter-spacing: -0.02em; }
/* カードの中の数値はカードの幅に応じて下げる。単位は途中で折り返さず、収まらなければ単位ごと次の行へ送る
   （3〜4 枚並びで「万円」が「万」と「円」に割れていた）。 */
${r} .card, ${r} .card-accent { container-type: inline-size; }
${r} .card .stat-value, ${r} .card-accent .stat-value { font-size: min(56px, 24cqi); }
/* 単位は数字との間を margin だけで決める（和文の単位では、和欧間の自動の空き（text-autospace）が単位の前に 1/8 字ほど足され、
   「4 件」「120 名」が「18.4%」より 10px ほど離れて見えた。pptx は和欧間を空けないので、書き出しとも揃う）。 */
${r} :is(.stat-value, .chart-value, .hbar-value, .line-value, .donut-value) .unit { text-autospace: no-autospace; }
${r} .stat-value .unit { white-space: nowrap; }
${r} .stat-value .unit { font-size: 0.5em; font-weight: 700; letter-spacing: 0; margin-left: 0.08em; }
${r} .stat-label { font-size: 16px; color: var(--slide-muted); margin: 0; }
/* 数値のカードは、何の数かを上の札で先に示し、数そのものは大きく置いて中央に揃える
   （太く小さい数の下に淡い説明が付く組みは、数が並んでも何の数かが目に入りにくかった）。
   数と単位は同じ太さ（600）にし、主従は字の大きさだけで付ける。数を細く（300）単位を太く（800）していたときは、
   小さい単位のほうが濃く見えて主従が逆になり、伏せて比べた 4 枚とも最も悪かった。 */
${r} :is(.card, .card-accent):has(> .stat-value) { display: flex; flex-direction: column; align-items: center; text-align: center; padding-top: 28px; }
/* 札が 2 行に折り返したカードがあっても、数値の高さが列ごとに揃うよう数値以下を下端に寄せる。 */
${r} :is(.card, .card-accent) > .stat-value { order: 1; font-size: min(96px, 30cqi); font-weight: 600; line-height: 1; letter-spacing: -0.03em; margin: auto 0 4px; padding-top: 20px; }
${r} :is(.card, .card-accent) > .stat-value .unit { font-size: 0.3em; font-weight: 600; margin-left: 0.12em; }
${r} .card-accent > .stat-value .unit { color: var(--slide-panel-fg); }
/* 札は地の色を敷かず、細い罫で数値と分ける。差し色は数値だけに使う（札まで差し色の地にすると、
   1 枚に差し色が札・数値・結論の帯と重なり、どこを見るかがぼやけていた）。 */
${r} :is(.card, .card-accent) > .stat-label {
  order: 0; align-self: stretch; padding: 0 0 12px; border-bottom: 1px solid var(--slide-border);
  color: var(--slide-heading); font-size: 15px; font-weight: 700; line-height: 1.5;
}
${r} .card-accent > .stat-label { color: var(--slide-panel-fg); border-bottom-color: var(--slide-hero-faint); }
/* 数値も見出しも無いカードの先頭の札は、カードの見出しとして h3 と同じ 22px にし、下の文と 12px 空ける（数値の札の 15px
   のままでは、下の 18px の文より小さく主従が逆になり、文も罫に付いていた）。見出し帯か h3 のあるカード、先頭でない札は変えない。 */
${r} :is(.card, .card-accent):not(:has(> .stat-value, > .heading-bar, > h3)) > .stat-label:first-child:not(:last-child) { font-size: 22px; line-height: 1.45; margin-bottom: 12px; }
${r} :is(.card, .card-accent) > .stat-value ~ :not(.stat-label) { order: 2; margin-top: 12px; color: var(--slide-muted); font-size: 14px; }
/* 説明は 2 行分の高さを取り、説明の行数が違っても数値の高さが列ごとに揃うようにする（行間を 1.6 に決め、2 行がちょうど 3.2em に収まるようにする）。 */
${r} :is(.card, .card-accent) > .stat-value ~ p:not(.stat-label) { min-height: 3.2em; line-height: 1.6; }
/* 説明の無いカードも、同じ段に説明の付いたカードがあれば説明の分（間 12px と 2 行分）を下に空け、数値の高さを揃える
   （説明の無いカードだけ数値が下に寄り、隣のカードより 30〜60px 低く見えた）。説明の字は、3 列以上の段の地の p では 16px になる
   （段ごとに決め直し、入れ子の段に持ち越さない）。説明を 2 つ以上持つカードの隣は、1 つ分しか空けない。 */
${r} .cols { --stat-note-size: 14px; }
${r} .cols:has(> :nth-child(3)):has(> :is(.card, .card-accent) > .stat-value ~ p:not([class])) { --stat-note-size: 16px; }
${r} .cols:has(> :is(.card, .card-accent) > .stat-value ~ p:not(.stat-label)) > :is(.card, .card-accent):has(> .stat-value):not(:has(> .stat-value ~ :not(.stat-label))) {
  padding-bottom: calc(24px + 12px + 3.2 * var(--stat-note-size));
}
${r} .card-accent > .stat-value ~ :not(.stat-label) { color: var(--slide-panel-fg); }
${r} .steps { display: flex; flex-direction: column; gap: 24px; margin: 0 0 16px; }
${r} .steps.row { flex-direction: row; gap: 0; }
${r} .steps.row > * { flex: 1 1 0; min-width: 0; }
/* 横並びの手順は番号の円を 1 本の線でつなぐ（各段の上罫を円の中心の高さに通す。擬似要素は pptx に
   変換できないので罫線で描く）。最後の段は線を持たず、線は最後の円で終わる。 */
${r} .steps.row > .step { border-top: 3px solid var(--slide-border); margin-top: 22px; padding-right: 32px; }
${r} .steps.row > .step:last-child { border-top: 0; padding-top: 3px; padding-right: 0; }
${r} .steps.row > .step > .step-num { margin-top: -23.5px; }
/* 横に並べた手順の本文も段組の箱と同じく行の長さをそろえる。段は狭く、文が 2〜3 行に折れて「展開。」「実施。」だけが
   次の行に残っていた（実 LLM のデッキの横並びの手順の本文 200 本で、最後の行が幅の 3 割に満たないものが 51 本。balance では
   0 本で、行の数が変わったものは無い）。同じスライドを組み直して伏せて比べると、balance が 12 対 2 で選ばれた。
   pptx では改行を固定せず PowerPoint に折り返させる（export.ts の isBalanced）。
   段の中の class の付いた文（図の値など nowrap のもの）は対象にしない（text-wrap は折り返しの有無も既定に戻す）。 */
${r} :is(.steps.row > .step, .steps.row > .step > div) > p:not([class]:not([class=""])) { text-wrap: balance; }
/* 横並びの手順が本文のすべてなら、手順を淡い地の箱にして見出しの下の残りの高さを使い、字を一段大きくする
   （上に詰めると下半分が空き、中央に置くと見出しから浮いて見えた）。箱が並ぶので、つなぐ線は引かない。
   段は残りの高さいっぱいに置き（中身より低くは縮めない）、箱はその残りか 340px の低い方まで伸ばす。
   上に導入文などがあって残りが少なければ箱も低くなり、下端からはみ出さない。文が長ければ箱ごと伸ばす。
   後ろに結論の帯が続くときも同じ箱にし、箱を帯の上まで伸ばす（帯が手順のすぐ下で止まり、下の 3 割が空いていた）。
   帯の分だけ残りが少ないので、帯まで含めて下端に収まると見積もれたとき（fit.ts の contentRowStepsFit が data-fit="1"〜"3"）だけにする。 */
${stepsRow.map((row) => `${row} { flex: 1 1 0; align-items: flex-start; gap: 32px; margin-bottom: 24px; }
${row} > .step {
  min-height: min(100%, 340px); margin: 0; padding: 32px 32px 28px; background: var(--slide-surface); border: 1px solid var(--slide-border); border-radius: 12px;
}
${row} > .step > .step-num { width: 56px; height: 56px; border-radius: 28px; line-height: 56px; font-size: 24px; margin: 0; }
${row} h3 { font-size: 28px; margin-bottom: 10px; }
${row} p:not(.step-num) { font-size: 20px; line-height: 1.6; }`).join("\n")}
/* 5 段以上は 1 段が狭いので、間と余白と字を一段下げる（帯が続く手順は 4 段までしか箱にしない）。 */
${stepsRow[0]}:has(> :nth-child(5)) { gap: 20px; }
${stepsRow[0]}:has(> :nth-child(5)) > .step { padding: 24px 20px; }
${stepsRow[0]}:has(> :nth-child(5)) h3 { font-size: 22px; }
${stepsRow[0]}:has(> :nth-child(5)) p:not(.step-num) { font-size: 16px; }
/* 帯が続くときは、箱を残りの高さいっぱいに伸ばして帯をそのすぐ下に置く。帯まで収まるなら字は帯の続かない箱と同じにし
   （data-fit="3"）、収まらなければ一段小さく留め（data-fit="2"）、それでも収まらなければ字は既定のまま箱にだけする
   （data-fit="1"。箱にしないと、手順が上に詰まり帯の下が 140px ほど空いた）。 */
${stepsRow[1]} { align-items: stretch; margin-bottom: 32px; }
${stepsRowSmallText} h3 { font-size: 24px; }
${stepsRowSmallText} p:not(.step-num) { font-size: 18px; }
${stepsRowPlainText} h3 { font-size: 22px; }
${stepsRowPlainText} p:not(.step-num) { font-size: 16px; }
/* 縦に並べた手順が本文のすべて（後ろは結論の帯だけでもよい）なら、目次と同じく段を見出しの下の残りの高さに均等に並べ、
   段の間を罫で区切り、字を一段大きくする（上に詰めると、段の文が短いスライドで下の 4 割が空いていた）。1 段の高さは
   150px までにし、段が少なくても間延びさせない。番号と文は段の中で縦の中央に揃える。段は高さで止めるので、どの段の
   中身もその高さに収まり、下端にも収まると見積もれたとき（fit.ts の contentColumnStepsFit が data-fit="1"）だけにする。 */
${columnSteps} { flex: 1 1 auto; gap: 0; margin-bottom: 24px; }
/* 段は 150px で止まるので、並べる入れ物も段の数 × 150px（＋先頭の罫）で止める（入れ物だけが伸びると、段が少ないとき
   最後の段と結論の帯の間が大きく空いた）。 */
${[2, 3, 4, 5, 6].map((n) => `${columnSteps}:has(> :nth-child(${n}):last-child) { max-height: ${n * 150 + 1}px; }`).join("\n")}
${columnSteps}${nextBand} { margin-bottom: 32px; }
/* 1 本目の帯の前では、32px のうち 16px を伸び縮みする空き（結論の帯の規則の ::after）にする。 */
${columnSteps}:where(:not(.takeaway ~ *))${nextBand} { margin-bottom: 16px; }
${r}[data-fit="1"] .layout-content:has(> .steps:not(.row) + ${FIRST_BAND}, > .steps:not(.row) + .footnote + ${FIRST_BAND})::after { flex-basis: 16px; }
${columnSteps} > .step { flex: 1 1 0; max-height: 150px; align-items: center; padding: 12px 0; border-bottom: 1px solid var(--slide-border); }
${columnSteps} > .step:first-child { border-top: 1px solid var(--slide-border); }
${columnSteps} > .step > .step-num { width: 48px; height: 48px; border-radius: 24px; line-height: 48px; font-size: 22px; }
${columnSteps} h3 { font-size: 24px; margin-bottom: 6px; }
${columnSteps} p:not(.step-num) { font-size: 18px; line-height: 1.6; }
${r} .step { display: flex; gap: 24px; align-items: flex-start; }
${r} .steps.row .step { flex-direction: column; gap: 16px; }
/* 段の文は段組（cols）の箱の文と同じく色を指定せず、本文の色を継ぐ（補助色だと、見出しと文の組が同じでも手順の箱だけ文が
   薄く見えた）。色を書かないので、段の中の p.muted などのクラスの色はそのまま効く。 */
${r} .step p { margin: 0; font-size: 16px; }
${r} .step .step-num {
  flex: none; width: 44px; height: 44px; border-radius: 22px; background: var(--step-num-bg, var(--slide-accent)); color: var(--step-num-fg, var(--slide-accent-fg));
  font-size: 20px; font-weight: 800; line-height: 44px; text-align: center; margin: 0;
}
/* 工程の名前は見出しの色にし、差し色は番号の丸だけに使う（名前まで差し色だと、工程が並ぶほど
   差し色が面を占めていた）。 */
${r} .step h3 { margin-bottom: 6px; }
${r} :is(.layout-content, .layout-split) .step h3 { color: var(--slide-heading); }
/* 色面（強調カード・分割の色帯）の上では、見出し色だと地と同色になるので色面の文字色にする。 */
${r} :is(.card-accent, .layout-split > .panel) .step h3 { color: var(--slide-panel-fg); }
/* 番号の丸も、色面の上では地と同じ差し色になって丸が消え、数字だけが浮くので、色面の文字色の丸に色面の色の数字で描く
   （色面のスライドの分は heroSteps）。色面の中の淡いカードでは、本文と同じ差し色の丸に戻す（白い丸だと淡い地に溶ける）。 */
${r} :is(.card-accent, .layout-split > .panel) { --step-num-bg: var(--slide-panel-fg); --step-num-fg: var(--slide-panel); }
${r} :is(.layout-split > .panel, .card-accent, .layout-title, .layout-section, .layout-center, .layout-message) .card:where(:not(.card-accent)) { --step-num-bg: initial; --step-num-fg: initial; }
/* 段・カードの先頭に置く色帯の見出し。 */
${r} .heading-bar {
  background: var(--slide-panel); color: var(--slide-panel-fg); font-size: 18px; font-weight: 700; line-height: 1.5;
  text-align: center; border-radius: 4px; padding: 10px 16px; margin: 0 0 16px;
}
/* 見出しは本文より小さくしない（3 列以上は本文が 16px に下がるので、帯も 1 段下げる）。 */
${r} .cols:has(> :nth-child(3)) > * > .heading-bar { font-size: 16px; }
/* 地の無い段の先頭に置いた見出し帯は、段ごと淡い箱にして帯をその見出しにする（段が伸びても列の輪郭が残る）。
   pptx で角の丸みがずれないよう、箱と帯は角を立てる。 */
${r} .cols > div:not(.card):not(.card-accent):has(> .heading-bar:first-child) {
  background: var(--slide-surface); border: 1px solid var(--slide-border); padding: 0 24px 24px;
}
/* カードの先頭に置いた場合も同じ箱にそろえる（角丸のカードの内側に帯が浮く形と混ざらないように）。 */
${r} :is(.card, .card-accent):has(> .heading-bar:first-child) { border-radius: 0; padding: 0 24px 24px; }
${r} .cols > div:has(> .heading-bar:first-child) > .heading-bar { margin: -1px -25px 20px; border-radius: 0; }
${r} .cols > .card-accent:has(> .heading-bar:first-child) > .heading-bar { margin: 0 -24px 20px; }
/* 色面のカードの中では地と同じ色になって帯が消えるので、反転させる。 */
${r} .card-accent .heading-bar { background: var(--slide-panel-fg); color: var(--slide-panel); }
/* 色面のカードの中の淡いカードでは、淡い地の上なので色面の帯に戻す（反転した白い帯は淡い地に溶ける）。 */
${r} .card-accent .card:where(:not(.card-accent)) .heading-bar { background: var(--slide-panel); color: var(--slide-panel-fg); }
/* 色面のカードの先頭の帯は、反転させるとスライドの白い地に溶けて、見出しがカードの外に浮いて見えた（隣の淡いカードの
   帯とも上端がずれて見えた）。先頭では色面のまま、細い罫で本文と分けてカードの見出しにする（数値のカードでも、
   帯は中央に縮めずカードの幅いっぱいに引く）。 */
${r} .card-accent > .heading-bar:first-child {
  align-self: stretch; background: transparent; color: var(--slide-panel-fg); border-bottom: 1px solid var(--slide-hero-faint);
}
/* 色面（左右分割の色面・色面のカード・色面のスライド）の上の見出し帯の段は、淡い箱にせず色面のまま細い罫で輪郭を引き、
   帯も色面のカードの先頭の帯と同じく色面のまま罫で分ける（淡い箱にすると、中の字・図が色面の字の色のまま淡い地に溶け、
   帯は色面に溶けた）。目標の線の値の下に敷く地も塗らない。色面のスライドは字の色の変数を色面の字の色に替えていないので、
   段の中で替える（小見出し・補助の字が暗いまま色面に沈む）。段の中に置いた淡いカードは、替えた字の色を受け継がず元に戻す。 */
${r} ${headingBoxOnGround} { background: transparent; border-color: var(--slide-hero-faint); --chart-ground: transparent; }
${bgOverride ? "" : `${r} ${hero} .cols > div:not(.card):not(.card-accent):has(> .heading-bar:first-child)${onGround} {
  --slide-heading: var(--slide-panel-fg); --slide-fg: var(--slide-panel-fg); --slide-muted: var(--slide-hero-text);
}
${r} ${hero} .cols > div:not(.card):not(.card-accent):has(> .heading-bar:first-child)${onGround} .card:where(:not(.card-accent)) {
  --slide-heading: var(--slide-heading-base); --slide-fg: var(--slide-fg-base); --slide-muted: var(--slide-muted-base);
}
`}${r} ${headingBoxOnGround} > .heading-bar {
  background: transparent; color: var(--slide-panel-fg); border-bottom: 1px solid var(--slide-hero-faint);
}
/* 本文スライドの結論の帯。本文の直後に続けて置く（下端に寄せると、本文の短いスライドで本文と帯の間が大きく空いた。
   上の段は中身の高さのまま、見出しの下から始める）。 */
${r} .takeaway {
  margin: 0 0 28px; padding: 18px 28px; background: var(--slide-surface); border-left: 6px solid var(--slide-accent);
  font-family: var(--slide-font-heading); font-size: 18px; font-weight: 700; line-height: 1.6; color: var(--slide-heading);
}
/* 帯の直前の部品は、帯との間を 48px あける。注記を挟んでも同じ。注記そのものは下端に置くので当てない（当てると下端から 48px 浮き、
   帯の前で広げた部品や帯に重なった）。48px のうち 32px は、帯の直前に並べる伸び縮みする空き（::after）にする。見出し・導入文・
   部品・帯の高さの合計が本文の高さを超えると、この空きから縮み（帯との間は 16px まで）、帯が下の余白へ押し出されない
   （数値のカードに説明と箇条を重ねたスライドなどで、帯がページ番号に接したりスライドの下端で切れたりしていた）。
   余裕があれば 48px のまま。空きは order で帯の前に並べる（擬似要素は子の最後にしか置けない）。導入文・章ラベルの後ろの
   帯は従来どおり導入文・見出しの間（32px）のままにし、空きを置かない（導入文の規則が帯の前の規則に勝つので、空きを
   足すと 64px になった）。長さを決めて縮める
   部品（数値のカードの段の 340px）は縮みやすさを大きくし、先に中身の高さまで縮ませてから空きを縮める（同じ縮みやすさでは
   長さに比べて縮み分を分け合い、収まっていたスライドでも帯との間が狭まった。空きを伸ばす形にすると、空いた高さを
   カードの段が取って帯との間が 16px になった）。最後に置いた帯の下の 28px も、margin ではなく
   帯の後ろに並べる空き（::before）にし、帯との間の空きより先に縮ませる（margin のままだと、帯が本文の下端に 28px より
   近づいただけで帯との間が縮み、下の余白は残っているのに狭まった。margin を 0 にするだけでは、残りの高さへ広げる部品が
   その 28px まで取って帯が下がった）。 */
${r} .layout-content > :where(:not(.footnote))${nextBand} { margin-bottom: 48px; }
/* 空きは 1 本目の帯の前にしか置けないので、16px にするのも 1 本目の帯の前の部品だけ（2 本目の帯の前は 48px のまま）。
   中身より縮められる部品（ドライブの画像・コード）は、カードの段と同じく空きより先に縮ませる（同じ縮みやすさでは、
   画像を縮めれば収まるスライドでも帯との間が狭まった）。 */
${r} .layout-content > :where(:not(.footnote, .takeaway, .takeaway ~ *))${nextBand} { margin-bottom: 16px; }
${r} .layout-content:has(> :not(${NO_BAND_SPACER}) + ${FIRST_BAND}, > :not(${NO_BAND_SPACER}) + .footnote + ${FIRST_BAND})::after {
  content: ""; order: 1; flex: 0 1 32px; min-height: 0;
}
${r} .layout-content > :is(img[data-shiki-node], pre) { flex-shrink: 10000; }
${r} .layout-content > .takeaway, ${r} .layout-content > .takeaway ~ * { order: 2; }
${r} .layout-content > .takeaway:is(:last-child, :has(+ .footnote:last-child)) { margin-bottom: 0; }
${r} .layout-content:has(> .takeaway:last-child, > .takeaway + .footnote:last-child)::before { content: ""; order: 3; flex: 0 100 28px; min-height: 0; }
/* 箱にした横並びの手順は帯との間を 32px に決めていて、収まると見積もれたときだけそうするので、伸び縮みする空きは置かない。 */
${r}:is([data-fit="1"], [data-fit="2"], [data-fit="3"]) .layout-content:has(> .steps.row + ${FIRST_BAND}, > .steps.row + .footnote + ${FIRST_BAND})::after { content: none; }
/* 結論を大きく言い切る一文（メッセージスライドの左など）。 */
${r} .statement {
  font-family: var(--slide-font-heading); font-size: 36px; font-weight: 800; line-height: 1.45;
  color: var(--slide-heading); margin: 0 0 16px; text-wrap: balance;
}
/* 目次。番号は span.agenda-num に書く（擬似要素の連番は pptx に変換できない）。
   番号と章名は縦の中央で揃える（ベースライン揃えでは、数字が和文より上に浮いて見えた）。 */
${r} .agenda { list-style: none; padding: 0; margin: 0; }
${r} .agenda > li {
  display: flex; align-items: center; gap: 32px; margin: 0; padding: 22px 0 22px;
  border-bottom: 1px solid var(--slide-border); font-family: var(--slide-font-heading);
  font-size: 26px; font-weight: 700; line-height: 1.5; color: var(--slide-heading);
}
${r} .agenda > li:first-child { padding-top: 0; }
${r} .agenda-num {
  flex: none; width: 2.2em; font-size: 40px; font-weight: 800; line-height: 1; color: var(--slide-accent);
  letter-spacing: -0.02em;
}
/* 目次が本文のすべてなら、項目を見出しの下の残りの高さに均等に並べる（4 項目では下半分が空いていた）。
   1 項目の高さは 128px までにし、項目が少なくても間延びさせない。最後の罫とフッターの間は空ける。 */
${r} .layout-content > .agenda${bodyLast} { flex: 1 1 auto; display: flex; flex-direction: column; min-height: 0; margin-bottom: 32px; }
${r} .layout-content > .agenda${bodyLast} > li { flex: 1 1 0; max-height: 128px; padding: 0; font-size: 28px; }
${r} .layout-content > .agenda${bodyLast} > li:first-child { border-top: 1px solid var(--slide-border); }
${r} .layout-content > .agenda${bodyLast} .agenda-num { font-size: 44px; }
/* 3 項目以下では、128px までの行では下の 4 割が空いていた。行の高さの上限を 200px に上げ（3 項目なら残りを 3 等分、
   2 項目なら 200px ずつ）、番号を大きくして面を埋める。章名は見出し（32px）より大きくしない。
   1 項目の目次は 1 行のままで下が空くが、AI の指針では 1 章なら目次を置かない。 */
${r} .layout-content > .agenda${bodyLast}:not(:has(> li:nth-child(4))) > li { max-height: 200px; font-size: 30px; }
${r} .layout-content > .agenda${bodyLast}:not(:has(> li:nth-child(4))) .agenda-num { font-size: 56px; }
${r} .tag { display: inline-block; font-size: 13px; font-weight: 700; color: var(--slide-accent); background: var(--slide-accent-soft); border-radius: 999px; padding: 6px 18px; margin: 0 8px 8px 0; }
${r} .quote-by { font-size: 16px; color: var(--slide-muted); margin: 0; }
${r} .footnote { position: absolute; left: 96px; right: 96px; bottom: 56px; font-size: ${FOOTNOTE_FONT}px; line-height: 1.6; color: var(--slide-muted); margin: 0; }
/* 注記は下端に置くので、本文はその上で止める（グラフが伸びて結論の帯が注記に接していた）。 */
${r} .layout-content:has(> .footnote) { padding-bottom: 104px; }
${r} .center { text-align: center; }
${r} .grow { flex: 1 1 auto; }
${chartCss(r, bodyLast, beforeTakeaway)}
${coverOverride}`;
}

/// 図の値の刻み（棒の長さ・高さは最大値を 100 とした 1 刻みの割合）。5 刻みに丸めると、近い値どうしの差が
/// 最大で 5 ポイント縮んだり広がったりし、伸び率が実際と違って見える。
const CHART_STEPS = Array.from({ length: 100 }, (_, i) => i + 1);
/// 工程表の列（1〜12）。列の数は、目盛りの行と棒のうち最も右で終わるもの（from-N + span-N - 1）で決まる。
/// 12 列に固定すると、6 カ月を 1カ月 = 1 列で書いた工程表が左半分に詰まり、右半分が空く。
const GANTT_COLS = Array.from({ length: 12 }, (_, i) => i + 1);
/// 工程表の高さの基準に数える子の数（目盛りを含む。2〜16。これより多い工程表は 16 として数える）。
const GANTT_ROWS = Array.from({ length: 15 }, (_, i) => i + 2);
/// 工程表の締切の菱形の幅（px）。
const GANTT_MARK = 20;
/// 列ごとの規則を作る表の列（数値の列の位置。先頭の列は行の見出しなので 2 列目から）。
const TABLE_COLS = Array.from({ length: 7 }, (_, i) => i + 2);
/// 表の見出しの行（thead の先頭の行、thead が無ければ tbody の先頭の行）のセルを、table:has() の中で選ぶ。
const headCell = (sel: string) => `> thead > tr:first-child > ${sel}, > tbody:first-child > tr:first-child > ${sel}`;
/// 表の本文の行のセルを、table:has() の中で選ぶ（thead が無い表は、見出しの行の分として tbody の先頭の行を除く）。
const bodyCell = (sel: string) => `> thead + tbody > tr > ${sel}, > tbody:first-child > tr:not(:first-child) > ${sel}`;
/// 本文と合計の行（tfoot）の空でないセルがすべて num の列（n は 1 始まり）のある表。行や列をまたぐセルのある表は選ばない
/// （列の番号を DOM の位置で数えるので、またいだセルの後ろのセルが隣の列のセルとして数えられる）。
const numOnly = (n: number) =>
  `table:not(:has([rowspan], [colspan])):has(${bodyCell(`td.num:nth-child(${n})`)}):not(:has(${bodyCell(`td:nth-child(${n}):not(.num, :empty)`)}, > tfoot > tr > td:nth-child(${n}):not(.num, :empty)))`;
/// すぐ後ろに結論の帯が続く本文の部品。間に注記が 1 つあってもよい（注記は下端に絶対配置で置くので、見た目では部品のすぐ下が帯に
/// なる）。詳細度は :has(+ .takeaway) と同じ (0,1,0) に保つ（:has() は引数のうち最も詳細なもので数えるので、2 つを 1 つの :has() に
/// 並べると (0,2,0) になり、導入文の下の間などを決める規則に勝ってしまう）。fit.ts の bandAfter と同じ範囲。
const nextBand = ":is(:has(+ .takeaway), :where(:has(+ .footnote + .takeaway)))";
/// 本文の 1 本目の結論の帯。帯の前の伸び縮みする空き（.layout-content::after）は 1 つしか置けないので、1 本目の帯の前に置く。
const FIRST_BAND = ".takeaway:not(.takeaway ~ .takeaway)";
/// 1 本目の帯の直前にあっても、帯の前の空きを置かない子。注記と、左上に置く章ラベル（どちらも位置を指定して並びから外す）、
/// 見出しの直後の導入文（導入文の規則が帯の前の規則に勝ち、帯との間は従来どおり 32px）。
const NO_BAND_SPACER = ".footnote, .eyebrow:is(:first-child, h2 + *), h2 + .lead";
/// 終わりの列が end になる from/span の組。span を書かない帯は span-1 と同じ。
const ganttEnds = (end: number) =>
  GANTT_COLS.filter((from) => from <= end).map((from) =>
    from === end ? `.from-${from}:not([class*="span-"]), .from-${from}.span-1` : `.from-${from}.span-${end - from + 1}`,
  );
/// 色面の上の図の色を色面の字の色に差し替える規則を、色面の中に置いた淡いカード（.card）の中の図には当てない
/// （カードの淡い地の上なので本文の色のまま描く。淡いカードの中にさらに置いた色面のカードの中の図は、また色面の上なので当てる。
/// :where() で詳細度は変えない）。
const onGround = ":where(:not(.card:not(.card-accent) *), .card:not(.card-accent) .card-accent *)";
/// 色面（色面のスライド・色面のカード・左右分割の色面）に置いた工程表の色。棒・期限の印・工程名・目盛りの字と罫を色面の字の色
/// にし（差し色の棒と印が差し色の色面に溶け、色面のスライドでは工程名が暗い地に暗い字で乗っていた）、棒の字は色面の色にする。
/// 月の目盛りの字は図の淡い字の色（--slide-hero-soft）では既定のテーマの色面で 4.5 に届かないので、色面の字の色にする。淡い棒
/// （dim）は地を抜いて淡い色の枠だけにする（淡い色で塗ると、その上の字が地の色でも色面の字の色でも読めるほど離れなかった）。
/// 枠の分だけ余白を詰め（--gantt-bar-edge）、棒の高さと字の位置は変えない。
/// 色面の中に置いた淡いカードの工程表は、カードの淡い地の上なので本文の色のまま（:where() で詳細度は .gantt のまま）。
function ganttOnPanel(scope: string): string {
  const g = `${scope} .gantt${onGround}`;
  return `${g} {
  --slide-accent: var(--slide-panel-fg); --slide-heading: var(--slide-panel-fg); --slide-muted: var(--slide-panel-fg);
  --slide-border: var(--slide-hero-faint); --slide-accent-fg: var(--slide-panel);
}
${g} .gantt-bar.dim {
  --gantt-bar-edge: 2px; background: transparent; border: 2px solid var(--slide-hero-faint); padding: 6px 10px; color: var(--slide-panel-fg);
}`;
}
/// 段組の中のグラフを低くする高さの段（px。COLS_CHART_MIN から CHART_BAR_MAX の手前まで）。
const COLS_CHART_PX = Array.from({ length: (CHART_BAR_MAX - COLS_CHART_MIN) / COLS_CHART_STEP }, (_, i) => COLS_CHART_MIN + i * COLS_CHART_STEP);
/// 目標の線の字を置く、縦棒の右の余白（px。「目標 6.0万」の 15px の字が収まる幅）。
const CHART_TARGET_GUTTER = 104;
/// 目標の線の上に取る高さ（px。目標の字と線の下の空き。棒の上の値 1 つ分と同じ: 22px の字の行の高さ＋棒との間 8px）。
const CHART_TARGET_ROOM = 35;
/// 残りの高さを使う縦棒の、100% の棒の高さの上限（px）。
const CHART_FILL_MAX = 320;
/// 縦棒の、棒の外の高さ（値の行 22px×1.2＋棒との間 8px、ラベル 16px×1.5 の行＋上の余白 10px＋軸 2px。px）。
/// 残りの高さから棒の高さを決めるときはラベル 4 行の分を除き、グラフの高さの下限にはラベル 1 行の分を足す。
const CHART_FRAME = 144;
const CHART_FRAME_MIN = 71;
/// 棒が 2 本の縦棒の、列の幅（px）。
const CHART_PAIR_COL = 360;
/// 残りの高さへ広げる横棒の、1 行の高さと棒の太さの上限（px）。
const HBAR_FILL_ROW = 88;
const HBAR_FILL_BAR = 52;
/// 構成比の刻み（1% 刻み。p-N は割合、at-N は始まりの位置）。
const SHARE_STEPS = Array.from({ length: 100 }, (_, i) => i + 1);
/// ドーナツの直径・凡例の幅・その間（px）。
const DONUT_SIZE = 300;
const DONUT_LEGEND = 480;
const DONUT_GAP = 80;
/// この幅以下の入れ物（2 段組みの段など）では、輪を小さくして凡例と横に並べる（DONUT_SIDE_RING・DONUT_SIDE_GAP）。
const DONUT_SIDE_MAX = 640;
/// この幅より狭い入れ物（3 段組みの段など）では、輪の下に凡例を積む（横に並べると凡例が 1 字ずつ折り返す）。
const DONUT_SIDE_MIN = 420;
/// 輪を凡例と横に並べる狭い入れ物での、輪の直径の上限（px）と入れ物の幅に対する割合（%）、輪と凡例の間（px）。
const DONUT_SIDE_RING = 200;
const DONUT_SIDE_RATIO = 38;
const DONUT_SIDE_GAP = 32;
/// 灰色の片の 2 つ目以降の順位（構成比の項目は、組み替え・データシートと同じく 8 つまで）。
const DONUT_DIM_RANKS = Array.from({ length: 7 }, (_, i) => i + 2);
/// 強調しない片を地の色へ寄せる割合（%）。最初の片は FROM、最後の片は FROM + SPAN で、その間を等分する。
const DONUT_TONE_FROM = 15;
const DONUT_TONE_SPAN = 45;
/// すべての片を強調した構成比で、2 つ目以降の片を地の色へ寄せる割合（%）。2 つ目から順に使い、8 つ目以降は最後の値にする。
const DONUT_ACCENT_TONES = [25, 42, 55, 65, 72, 78, 83];
/// 折れ線の点の直径（px）。
const LINE_DOT = 18;
/// タイムラインの点の直径（済み・予定）と、いまの節目の点の直径・外側の淡い輪の幅（px）。
const MILESTONE_DOT = 18;
const MILESTONE_NOW_DOT = 26;
const MILESTONE_HALO = 6;
/// いまの節目の点の、中心から外側の輪の縁までの長さ。
const MILESTONE_NOW_R = MILESTONE_NOW_DOT / 2 + MILESTONE_HALO;
/// 線分を、両端の点の縁から離す長さ（px）。
const MILESTONE_GAP = 7;
/// 時期の字の大きさの上限を決める、列に 1 行で入れたい「2025年」の幅（em）。和文の書体に数字があれば 3.4em ほど、
/// 数字だけ欧文の書体（DejaVu Sans の太字など）に落ちると 3.8em ほどになるので、広い方に合わせる。
const MILESTONE_DATE_EM = 3.9;
/// 時期の字の大きさを列の幅から決めるとき、数える節目の数の上限（年表の節目はこれより少ない前提）。
const MILESTONE_MAX_COLS = 12;
/// 太字が大きな字（コントラスト 3 で足りる）とみなされる下限（14pt = 18.66px）。
const LARGE_BOLD_PX = 18.66;
/// 節目の本文（見出し・説明・足された段落）を積む段の数。
const MILESTONE_BODY_ROWS = 6;
/// 体制図の上下の箱の間（線を引く高さ・px。上の箱が 2 つまでで結論の帯が続かなければ LARGE、リード文もあれば MEDIUM）・
/// 行の箱どうしの間（px）・線の太さ（px）。
const ORG_GAP = 32;
const ORG_GAP_MEDIUM = 36;
const ORG_GAP_LARGE = 56;
const ORG_COL_GAP = 24;
const ORG_LINE = 2;
/// 体制図の行に並べる箱の数として数える範囲（横の線の端を、両端の箱の中心に合わせる）。
const ORG_ROW_COUNTS = [2, 3, 4, 5, 6];
/// 折れ線の値の文字の幅の半分の目安（px）。値を線分に掛からない高さへ持ち上げるときに使う。
const LINE_LABEL_HALF = 44;
/// 折れ線の列の数として数える範囲（列の幅を求める。データシートの上限 8 より広く取り、これを超える列は
/// この数で割った幅とみなす）。
const LINE_COUNTS = Array.from({ length: 24 }, (_, i) => i + 1);
/// 折れ線の縦軸の下端（点の高さ h-N の何に当たるか）の候補。最小の点が [下端, 100] の 1/3 より上に来る
/// うちで一番高い候補を下端にする（点がどれも高いと、0 からの目盛りでは線が上端に平らに張り付き、下が空いた）。
const LINE_LO_STEPS = [20, 40, 50, 60, 70, 80, 85, 90];
/// 下端 lo を使ってよい最小の点の高さ（lo + (100 - lo) / 3 以上）。
const lineLoMin = (lo: number) => Math.ceil(lo + (100 - lo) / 3);
/// 下端 lo を使えなくする点（lo を使ってよい高さより低い点と、規則の無い高さ＝既定の 50 で描く点）。
const lineLowDots = (lo: number) =>
  [...CHART_STEPS.slice(0, lineLoMin(lo) - 1).map((n) => `.h-${n}`), `:not(${CHART_STEPS.map((n) => `.h-${n}`).join(", ")})`].join(", ");
/// 縦軸の下端を lo まで上げてよい折れ線（zoom を付け、lo を使えなくする点が無い）。
const lineZoomed = (lo: number) => `.line-chart.zoom:not(:has(> .line-col > .line-dot:is(${lineLowDots(lo)})))`;

/// 図の部品（縦棒・折れ線・横棒・構成比・工程表・内訳表）。値は style ではなく刻んだクラスで渡す（style を書かせない
/// 方針・テーマ追従・編集キャンバスで崩れない）。棒は地だけの要素なので、pptx でもそのまま図形になる。
/// 角は立てる（pptx の角丸は 4 隅一律で、片側だけの丸みを再現できない）。
function chartCss(r: string, bodyLast: string, beforeTakeaway: string): string {
  const each = (ns: number[], rule: (n: number) => string) => ns.map(rule).join("\n");
  // 残りの高さへ行を広げる表（本文の最後か、後ろに結論の帯だけが続く）。
  const tableFill = [`${r} .layout-content > table${bodyLast}`, `${r} .layout-content > table${nextBand}${beforeTakeaway}`];
  // 同じく残りの高さへ行を広げる横棒（2〜4 行。横棒を 2 つ並べたスライドは、見比べられるよう従来のまま）。
  const hbarsFill = [`${r} .layout-content:not(:has(> .hbars ~ .hbars)) > .hbars`].flatMap((h) =>
    [`${h}${bodyLast}`, `${h}${nextBand}${beforeTakeaway}`].map((f) => `${f}:has(> :nth-child(2)):not(:has(> :nth-child(5)))`),
  );
  // 同じく残りの高さへ行を広げる工程表（目盛りの行（年の行と月の行の 2 つまで）を除いて行が 5 つまで）。
  const ganttFill = [`${r} .layout-content > .gantt${bodyLast}`, `${r} .layout-content > .gantt${nextBand}${beforeTakeaway}`].map(
    (g) =>
      `${g}:not(:has(> :nth-child(8))):not(:has(> :nth-child(7)):not(:has(> .gantt-scale + .gantt-scale)))` +
      `:not(:has(> :nth-child(6)):not(:has(> .gantt-scale)))`,
  );
  // 残りの高さを使う縦棒（本文の最後で、前に見出し・小見出し・リード文しか無い）。前に画像やコードがあると、
  // それらが縮んでグラフに高さを譲れなくなる（グラフの高さの下限を決め打ちにするため）。
  const textAbove = ":not(:not(.eyebrow, h2, h3, .lead) ~ .chart)";
  const chartFill = `${r} .layout-content > .chart${bodyLast}${textAbove}`;
  return `
/* 縦棒（推移）。各列は 値・棒・ラベル の順で、ラベルの上罫が軸になる。ラベルの段は全列で共有し
   （subgrid）、1 列だけラベルが 2 行に折り返しても軸と棒の下端は揃ったままにする。値は棒の真上に置く
   （棒の高さを列の変数に写し、その分だけ値を持ち上げる）。 */
${r} .chart {
  --chart-max: ${CHART_BAR_MAX}px;
  display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); grid-template-rows: 1fr auto;
  margin: 0 0 16px;
}
${r} .chart-col {
  --chart-bar: calc(var(--chart-max) / 2);
  grid-row: span 2; display: grid; grid-template-rows: subgrid; grid-template-columns: minmax(0, 1fr);
  justify-items: center; min-width: 0;
}
${r} .chart-col > * { grid-row: 1; grid-column: 1; align-self: end; }
${r} .chart-value {
  margin: 0 0 calc(var(--chart-bar) + 8px); font-family: var(--slide-font-heading); font-size: 22px;
  font-weight: 800; line-height: 1.2; color: var(--slide-heading); white-space: nowrap;
}
${r} .chart-bar { width: 56%; max-width: 120px; height: calc(var(--chart-max) / 2); margin: 0; background: var(--slide-accent); }
${r} .chart-col > .chart-label {
  grid-row: 2; grid-column: 1; align-self: stretch; justify-self: stretch; margin: 0; padding-top: 10px;
  border-top: 2px solid var(--slide-border); font-size: 16px; line-height: 1.5; text-align: center;
  color: var(--slide-muted);
}
${each(CHART_STEPS, (n) => `${r} .chart-bar.h-${n} { height: calc(var(--chart-max) * ${n / 100}); }`)}
${each(CHART_STEPS, (n) => `${r} .chart-col:has(> .chart-bar.h-${n}) { --chart-bar: calc(var(--chart-max) * ${n / 100}); }`)}
/* 目標の線（p.chart-target・h-N で棒と同じ尺度の高さ）。軸の上の行（1 行目）を囲みにした絶対配置で、行の幅いっぱいに
   下罫を引き、字は右の余白（列の外）に線の上に置く（列の上に置くと、目標に近い棒の値と重なった）。線は棒の列を押し広げない
   （格子の列を取らない）。列を線より後ろの重なりにして、線は棒の奥に引く（pptx でも先に置いた線の上に棒が重なるので、
   目標を超えた棒の中で線が見えるかどうかが画面と pptx で揃う）。線が値を横切るときは、値を置き場所の地の色で抜く。 */
${r} .chart:has(> .chart-target) { position: relative; padding-right: ${CHART_TARGET_GUTTER}px; }
/* 線は行の高さに数えられない（絶対配置）ので、どの棒も目標に届かないと、線と字が行の上へはみ出して前の見出しに重なる。
   各列の軸の上の行に、目標の高さに値 1 つ分（字と棒との間）を足した高さの空の箱を置いて、その高さを必ず取る。
   棒の高さ（--chart-max）は列の中で決まる長さ（本文の最後のグラフでは、グラフを囲みにした cqh）なので、グラフの段では
   なく列の中で測る。 */
${each(CHART_STEPS, (n) => `${r} .chart:has(> .chart-target.h-${n}) { --chart-target: ${n / 100}; }`)}
${r} .chart:has(> .chart-target) > .chart-col::before {
  content: ""; grid-row: 1; grid-column: 1; height: calc(var(--chart-max) * var(--chart-target, 0.5) + ${CHART_TARGET_ROOM}px);
}
${r} .chart > .chart-target {
  position: absolute; grid-row: 1 / 2; left: 0; right: 0; bottom: calc(var(--chart-max) / 2); margin: 0; padding: 0 0 4px;
  border-bottom: 2px solid var(--slide-heading); font-size: 15px; font-weight: 700; line-height: 1.3; text-align: right;
  color: var(--slide-heading); white-space: nowrap;
}
${each(CHART_STEPS, (n) => `${r} .chart > .chart-target.h-${n} { bottom: calc(var(--chart-max) * ${n / 100} - 1px); }`)}
${r} .chart:has(> .chart-target) > .chart-col { position: relative; }
${r} .chart:has(> .chart-target) > .chart-col > .chart-value { padding: 0 4px; background: var(--chart-ground, var(--figure-ground)); }
${r} :is(.card:where(:not(.card-accent)), .cols > div:not(.card):not(.card-accent):has(> .heading-bar:first-child)) {
  --chart-ground: var(--slide-surface);
}
${r} :is(.card-accent, .layout-split > .panel) .chart${onGround} { --chart-ground: var(--slide-panel); }
/* 折れ線（連続的な推移）。列の組み方は縦棒と同じで、棒の代わりに点（line-dot）を値の高さに置く。
   点は列の幅いっぱい・高さ 0 の要素で、その中央に円（::after）を描き、次の列の点までの線分（::before）を
   引く。高さはクラス（h-N）から列の変数に写し、前後の列の高さは隣の列のクラスから読む（style を書かせない）。
   列の幅はグラフを幅のコンテナにして 100cqi ÷ 列の数で求め、線分の長さと傾きは列の幅と高さの差から決める。
   線分は円の縁で止め、白抜きの点（dim）の中を線が通らないようにする。
   列の幅は長さとして登録した変数に列の上で写し、px に確定させてから傾きの計算に渡す（transform の中の
   atan2 にコンテナ単位を渡すと、Chrome 131 はコンテナの幅ではない値で解き、線が急に傾く）。
   zoom を付けた折れ線は、縦軸を 0 からではなく点の高さの最小から決めた下端（--line-lo）から描く（点がどれも
   高い推移は、0 からだと上端で平らになり、伸びの鈍化・横ばい・落ち込みと回復といった形が見えなかった）。
   最小の点の高さは、それより低い h-N の点が無いことを :has で確かめて求める（style を書かせない）。下端を上げた
   ときは項目名の上の横線の左端に省略の印（//）を入れる（印が無いと横線が 0 と読まれ、変化の大きさが何倍にも
   見えた。横線を消すより印を入れる方が良いと盲検で 2 人とも判定した）。印は地で横線を塗り隠さず、最初の列の
   横線を印の右から引き直して切る（色面・グラデーションの地でも切れて見える）。疑似要素は visible にして、
   pptx で文字と罫を隠して線と点を画像にするときも印を画像に残す。点の無い列（既定の高さ 50）は下端より
   下に描かない（下端を上げると図の外へ出た）。変化の量（何%・何割）を見せる図は 0 から
   描く（下端を上げると量が誇張されると盲検で 2 人とも判定した）ので、既定では上げない。 */
@property --line-col-w { syntax: "<length>"; inherits: true; initial-value: 0px; }
${r} .line-chart {
  --chart-max: ${CHART_BAR_MAX}px; --n: ${LINE_COUNTS.length}; --col-w: calc(100cqi / var(--n)); --line-lo: 0;
  display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); grid-template-rows: 1fr auto;
  margin: 0 0 16px; container-type: inline-size;
  /* 幅のコンテナは中身の幅を 0 として扱うので、中央寄せの入れ物（締めのスライド・数値の箱）でも幅いっぱいに取る。 */
  align-self: stretch; justify-self: stretch;
}
${each(LINE_COUNTS, (n) => `${r} .line-chart:has(> .line-col:nth-child(${n} of .line-col):nth-last-child(1 of .line-col)) { --n: ${n}; }`)}
${each(LINE_LO_STEPS, (lo) => `${r} ${lineZoomed(lo)} { --line-lo: ${lo}; }`)}
${r} .line-col {
  --h: 50; --prev: 50; --next: 50; --line-y: calc(var(--chart-max) * (max(var(--h), var(--line-lo)) - var(--line-lo)) / (100 - var(--line-lo))); --line-col-w: var(--col-w);
  grid-row: span 2; display: grid; grid-template-rows: subgrid; grid-template-columns: minmax(0, 1fr);
  justify-items: center; min-width: 0;
}
${r} .line-col:nth-child(1 of .line-col) { --prev: var(--h); }
${r} .line-col:nth-last-child(1 of .line-col) { --next: var(--h); }
${r} .line-col > * { grid-row: 1; grid-column: 1; align-self: end; }
/* 値は点の上に置く。隣の点が高いと、点から上る線分が値の文字に掛かる（谷の点）。そこで、文字の端
   （中央から ${LINE_LABEL_HALF}px）での線分の高さを、急な側の傾き（tan(atan2(高さの差, 列の幅))）から求め、
   その上まで値を持ち上げる。 */
${r} .line-value {
  --rise: calc(var(--chart-max) * max(0, max(var(--prev), var(--line-lo)) - max(var(--h), var(--line-lo)), max(var(--next), var(--line-lo)) - max(var(--h), var(--line-lo))) / (100 - var(--line-lo)));
  margin: 0 0 calc(var(--line-y) + max(${LINE_DOT / 2 + 12}px, tan(atan2(var(--rise), var(--line-col-w))) * ${LINE_LABEL_HALF}px + 8px));
  font-family: var(--slide-font-heading); font-size: 22px;
  font-weight: 800; line-height: 1.2; color: var(--slide-heading); white-space: nowrap;
}
${r} .line-dot { justify-self: stretch; position: relative; height: 0; margin: 0 0 var(--line-y); }
${r} .line-dot::after {
  content: ""; position: absolute; box-sizing: border-box; left: calc(50% - ${LINE_DOT / 2}px); top: -${LINE_DOT / 2}px;
  width: ${LINE_DOT}px; height: ${LINE_DOT}px; border-radius: 50%; background: var(--slide-accent);
  border: 3px solid var(--slide-accent);
}
${r} .line-dot::before {
  --dy: calc(var(--chart-max) * (max(var(--h), var(--line-lo)) - max(var(--next), var(--line-lo))) / (100 - var(--line-lo)));
  content: ""; position: absolute; left: 50%; top: -2px; height: 4px; border-radius: 2px;
  width: calc(hypot(var(--line-col-w), var(--dy)) - ${LINE_DOT}px); background: var(--slide-accent);
  transform-origin: 0 50%; transform: rotate(atan2(var(--dy), var(--line-col-w))) translateX(${LINE_DOT / 2}px);
}
${r} .line-col:nth-last-child(1 of .line-col) > .line-dot::before { content: none; }
${r} .line-col > .line-label {
  grid-row: 2; grid-column: 1; align-self: stretch; justify-self: stretch; margin: 0; padding-top: 10px;
  border-top: 2px solid var(--slide-border); font-size: 16px; line-height: 1.5; text-align: center;
  color: var(--slide-muted);
}
${each(CHART_STEPS, (n) => `${r} .line-col:has(> .line-dot.h-${n}) { --h: ${n}; }`)}
${each(CHART_STEPS, (n) => `${r} .line-col:has(+ .line-col > .line-dot.h-${n}) { --next: ${n}; }`)}
${each(CHART_STEPS, (n) => `${r} .line-col:has(> .line-dot.h-${n}) + .line-col { --prev: ${n}; }`)}
${r} ${lineZoomed(LINE_LO_STEPS[0])} > .line-col:nth-child(1 of .line-col) > .line-label { position: relative; border-top-color: transparent; }
${r} ${lineZoomed(LINE_LO_STEPS[0])} > .line-col:nth-child(1 of .line-col) > .line-label::before {
  content: ""; position: absolute; left: 4px; top: -10px; width: 8px; height: 18px; box-sizing: border-box;
  border: solid var(--slide-muted); border-width: 0 2px; transform: skewX(-30deg); visibility: visible;
}
${r} ${lineZoomed(LINE_LO_STEPS[0])} > .line-col:nth-child(1 of .line-col) > .line-label::after {
  content: ""; position: absolute; left: 18px; right: 0; top: -2px; height: 2px; background: var(--slide-border); visibility: visible;
}
${r} .line-col.dim > .line-dot::after { background: transparent; }
${r} .line-col.dim > .line-value { color: var(--slide-dim-value, var(--slide-muted)); }
/* 見出しの下にリード文があるときは棒を低くし、結論の帯と注記の分を残す（帯が下余白まで押し出されていた）。 */
${r} .layout-content > .lead ~ :is(.chart, .line-chart) { --chart-max: ${CHART_BAR_MAX - 48}px; }
/* 段組の中のグラフは、見出し・導入文・結論の帯と合わせて下端に収まらないと見積もったスライド（fit の colsChartFit）だけ
   低くする（2 行の導入文・小見出し・帯と並べると、段組が縮まず、帯が下の余白に食い込んだ）。 */
${each(COLS_CHART_PX, (px) => `${r}[data-cchart="${px}"] .layout-content > .cols > div > :is(.chart, .line-chart) { --chart-max: ${px}px; }`)}
/* 本文の最後の縦棒は、残りの高さを使う（棒の高さを決め打ちにすると、グラフの下にスライドの 2 割ほどが
   空いた）。グラフを高さのコンテナにして、値の行とラベル 4 行の分を除いた高さを 100% の棒にし、
   ${CHART_FILL_MAX}px で止める。従来の高さ（${CHART_BAR_MAX}px、リード文があれば ${CHART_BAR_MAX - 48}px）より
   低くはせず、残りが足りなければ従来と同じ高さで描く。図は上に寄せる（本文はどのスライドも見出しの下から
   同じ間隔で始める）。結論の帯が続くものは変えない（帯が 2 行になると帯の下の余りは無く、伸ばすと帯が
   注記に迫った）。 */
${chartFill} {
  flex: 1 1 0; container-type: size; min-height: ${CHART_BAR_MAX + CHART_FRAME_MIN}px;
  grid-template-rows: auto auto; align-content: start;
  --chart-max: clamp(${CHART_BAR_MAX}px, 100cqh - ${CHART_FRAME}px, ${CHART_FILL_MAX}px);
}
${r} .layout-content > .lead ~ .chart${bodyLast}${textAbove} {
  min-height: ${CHART_BAR_MAX - 48 + CHART_FRAME_MIN}px;
  --chart-max: clamp(${CHART_BAR_MAX - 48}px, 100cqh - ${CHART_FRAME}px, ${CHART_FILL_MAX}px);
}
/* 棒が 2 本の縦棒は、列を狭めて中央に寄せる（幅いっぱいに 2 等分すると、2 本の棒が両端に離れて立った）。
   棒の太さは変えない（3 本以上のグラフと並べても太さがそろう）。段組みの中など本文の直下でないものは、
   もともと列が狭いので変えない。 */
${r} .layout-content > .chart:not(:has(> :nth-child(3 of .chart-col))) { grid-auto-columns: minmax(0, ${CHART_PAIR_COL}px); justify-content: center; }
/* 目標の線のある 2 本（1 本も）は、グラフを列と右の余白の幅にして中央に置く（幅いっぱいのままだと、中央に寄せた 2 本から
   離れた左端まで線が伸びる）。左にも右の余白と同じ幅を空け、棒の組をスライドの中央に置く。幅は中身から決めずに
   与える（本文の最後のグラフは大きさを中身から決めない囲み（container-type: size）なので、中身に合わせると潰れる）。 */
${r} .layout-content > .chart:has(> .chart-target):not(:has(> :nth-child(3 of .chart-col))) {
  align-self: center; width: ${2 * CHART_PAIR_COL + CHART_TARGET_GUTTER}px; max-width: calc(100% - ${CHART_TARGET_GUTTER}px);
  margin-left: ${CHART_TARGET_GUTTER}px;
}
${r} .layout-content > .chart:has(> .chart-target):not(:has(> :nth-child(2 of .chart-col))) {
  width: ${CHART_PAIR_COL + CHART_TARGET_GUTTER}px;
}
/* 構成比（ドーナツ）。各項目は凡例の 1 行（色見本・項目名・値）で、項目の中の片（donut-slice）を左の円に
   重ねて描く。片は円と同じ大きさの輪で、始まりの位置（at-N・前の片の割合の合計）から割合（p-N）の分だけを
   塗る（どちらも 1% 刻み）。強調する項目はアクセント色（すべてを強調した輪では 2 つ目から順に淡くする）、そうでない項目は灰色で、並びの順に一段ずつ淡くする
   （項目は大きい順に並べるので、濃さの順が割合の順になる。段の幅は灰色の片の数で等分し、2 つでも差が付く）。片の間は細く空ける（片が 1 つで一周するときは空けない）。
   グラフを幅のコンテナにし、輪と凡例をひとまとまりで中央に置く（輪の位置を幅から求めるため、入れ物の幅
   いっぱいに取る）。2 段組みの段など狭い所では輪を小さくして凡例と横に並べ、3 段組みの段などさらに狭い所では輪の下に凡例を積む
   （横に並べると凡例が 1 字ずつ折り返す）。 */
${r} .donut {
  --donut-size: ${DONUT_SIZE}px;
  position: relative; display: grid; grid-template-columns: minmax(0, ${DONUT_SIZE + DONUT_GAP + DONUT_LEGEND}px);
  justify-content: center; align-content: center; min-height: var(--donut-size); margin: 0 0 16px;
  container-type: inline-size; align-self: stretch; justify-self: stretch;
}
${r} .donut-item {
  --slice: var(--slide-accent);
  display: grid; grid-template-columns: 16px minmax(0, 1fr) auto; column-gap: 16px; align-items: center;
  margin-left: calc(var(--donut-size) + ${DONUT_GAP}px); padding: 14px 0; border-bottom: 1px solid var(--slide-border);
}
${r} .donut { --dim-last: 1; }
${each(DONUT_DIM_RANKS, (n) => `${r} .donut:has(> .donut-item.dim:nth-child(${n} of .donut-item.dim):nth-last-child(1 of .donut-item.dim)) { --dim-last: ${n - 1}; }`)}
${r} .donut-item.dim {
  --dim-at: 0;
  --slice: color-mix(in oklab, var(--slide-muted), var(--figure-ground) calc(${DONUT_TONE_FROM}% + ${DONUT_TONE_SPAN}% * var(--dim-at) / var(--dim-last)));
}
${each(DONUT_DIM_RANKS, (n) => `${r} .donut-item.dim:nth-child(${n} of .donut-item.dim) { --dim-at: ${n - 1}; }`)}
/* 9 つ目より後の灰色の片は、8 つ目と同じ最も淡い色にする（項目は 8 つまでだが、手で足されたときに濃い色へ戻らない）。 */
${r} .donut:has(> .donut-item.dim:nth-child(9 of .donut-item.dim)) { --dim-last: 7; }
${r} .donut-item.dim:nth-child(n + 9 of .donut-item.dim) { --dim-at: 7; }
/* dim の片が 1 つも無い（すべてを強調した）構成比は、2 つ目から順に差し色を地の色へ寄せる（どれも同じ差し色だと、
   片の境目が細い隙間だけになり、輪が 1 色の塊に見えた）。1 つ目は差し色のまま。灰色の片がある輪には掛けない
   （色面では地が透明で、淡くした差し色が灰色の片より薄く見え、強調が逆になる）。 */
${DONUT_ACCENT_TONES.map((t, i) => `${r} .donut:not(:has(> .donut-item.dim)) > .donut-item:nth-child(${i + 2} of .donut-item) { --slice: color-mix(in oklab, var(--slide-accent), var(--figure-ground) ${t}%); }`).join("\n")}
${r} .donut:not(:has(> .donut-item.dim)) > .donut-item:nth-child(n + ${DONUT_ACCENT_TONES.length + 2} of .donut-item) { --slice: color-mix(in oklab, var(--slide-accent), var(--figure-ground) ${DONUT_ACCENT_TONES[DONUT_ACCENT_TONES.length - 1]}%); }
${r} .donut-item::before { content: ""; width: 16px; height: 16px; border-radius: 4px; background: var(--slice); }
${r} .donut-slice {
  --p: 0; --at: 0; --gap: 0.4%;
  position: absolute; left: calc((100% - min(100%, ${DONUT_SIZE + DONUT_GAP + DONUT_LEGEND}px)) / 2);
  top: calc(50% - var(--donut-size) / 2); width: var(--donut-size); height: var(--donut-size);
  margin: 0; border-radius: 50%;
  background: conic-gradient(from calc(var(--at) * 3.6deg), var(--slice) 0 calc(var(--p) * 1% - var(--gap)), transparent 0);
  -webkit-mask: radial-gradient(closest-side, transparent 60%, #000 calc(60% + 1px));
  mask: radial-gradient(closest-side, transparent 60%, #000 calc(60% + 1px));
}
${each(SHARE_STEPS, (n) => `${r} .donut-slice.p-${n} { --p: ${n}; }`)}
${each(SHARE_STEPS.slice(0, -1), (n) => `${r} .donut-slice.at-${n} { --at: ${n}; }`)}
${r} .donut-slice.p-100 { --gap: 0%; }
${r} .donut-label { margin: 0; font-size: 18px; font-weight: 700; line-height: 1.4; color: var(--slide-heading); text-align: left; }
${r} .donut-value {
  margin: 0; font-family: var(--slide-font-heading); font-size: 24px; font-weight: 800; line-height: 1.2;
  color: var(--slide-heading); text-align: right; white-space: nowrap;
}
${r} .donut-item.dim > .donut-value { color: var(--slide-dim-value, var(--slide-muted)); }
${r} .layout-content > .lead ~ .donut { --donut-size: ${DONUT_SIZE - 40}px; }
/* 2 段組みの段・左右分割の片側（幅 ${DONUT_SIDE_MIN}〜${DONUT_SIDE_MAX}px）では、輪を小さくして凡例を右に並べる。輪の下に積むと、
   凡例 4 行で高さが 420px を超え、導入文と結論の帯のある本文ではその帯がスライドの下端を越えて切れた。高さの下限（.donut の
   min-height）も小さい輪に合わせる。構成比そのものの幅は自分の規則から問い合わせられないので、幅の狭くなる置き場所
   （段組の広げない段・左右分割の片側）の構成比に当てる。段組の広げる段（.grow）は ${DONUT_SIDE_MAX}px より広くなりうるので
   当てない（広い段では従来の 300px の輪のまま）。3 段以上の狭い段では凡例を積むので、下限は積んだ高さより小さく効かない。 */
${r} :is(.cols > :not(.grow), .layout-split > *) .donut, ${r} .cols > .donut:not(.grow) { --donut-size: ${DONUT_SIDE_RING}px; }
@container (min-width: ${DONUT_SIDE_MIN}px) and (max-width: ${DONUT_SIDE_MAX}px) {
  ${r} .donut > .donut-item {
    --donut-size: min(${DONUT_SIDE_RING}px, ${DONUT_SIDE_RATIO}cqi); margin-left: calc(var(--donut-size) + ${DONUT_SIDE_GAP}px); padding: 10px 0;
  }
  ${r} .donut-label { font-size: 16px; }
  ${r} .donut-value { font-size: 20px; }
}
@container (max-width: ${DONUT_SIDE_MIN - 0.02}px) {
  ${r} .donut > .donut-item { --donut-size: min(${DONUT_SIZE - 80}px, 70cqi); margin-left: 0; padding: 10px 0; }
  ${r} .donut > .donut-item:nth-child(1 of .donut-item) { margin-top: calc(var(--donut-size) + 24px); }
  ${r} .donut-slice { top: 0; left: calc(50% - var(--donut-size) / 2); }
  ${r} .donut-label { font-size: 16px; }
  ${r} .donut-value { font-size: 20px; }
}
/* タイムライン（沿革・ロードマップの節目）。節目（milestone）を等しい幅の列に並べ、各列は 時期・線・本文 の段で、
   段の高さは列どうしで揃える（subgrid）。本文（見出し・説明と、足された段落など）は線の下の段へ順に積む（段は
   ${MILESTONE_BODY_ROWS} 個まで。空の段は高さ 0）。線の段には、点（::after）と、次の節目の点までの線分（::before）を描く。
   線分は両端の点（いまの節目は外側の淡い輪）の縁から ${MILESTONE_GAP}px 離して止める。強調しない節目（dim・済んだ節目）は
   点を灰色に、これからの節目（plan）は点を白抜きにし、そこへ向かう線分を破線にする。いまの節目（印なし）は点を大きくする。 */
${r} .timeline {
  --timeline-date: 22px; --timeline-title: 20px; --timeline-text: 15px; --timeline-line: 32px;
  display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr);
  grid-template-rows: auto var(--timeline-line) repeat(${MILESTONE_BODY_ROWS}, auto);
  margin: 8px 0 24px; align-self: stretch; justify-self: stretch;
  /* 節目の列の幅（100cqi ÷ 節目の数）で時期の字を下げるための大きさの基準。節目（subgrid）の側には置けない
     （container-type は独立した整形の文脈を作り、subgrid が外れて節目どうしの段がそろわなくなる）。 */
  container-type: inline-size; --timeline-n: 1;
}
/* 大きさの基準にした年表は中身の幅を 0 と数えるので、中身の幅に縮む所（中央寄せのスライドで図や div に包んだとき）では
   本文の幅いっぱいに取る（取らないと包みごと幅 0 か注記の幅に潰れた）。 */
${r} .layout-center > :not(.timeline):has(> .timeline) { align-self: stretch; }
${Array.from({ length: MILESTONE_MAX_COLS - 1 }, (_, k) => `${r} .timeline:has(> :nth-child(${k + 2} of .milestone)) { --timeline-n: ${k + 2}; }`).join("\n")}
/* 本文の主役に置いたときは字を大きくし、見出しから離す。続く結論の帯が無ければ、残りの高さの中ほどに置く
   （本文が 1 段の線だけなので、上に寄せると下半分が空く）。節目が 6 つ以上なら列が狭いので字を戻す。
   段組み（cols）の中は狭いので、字を小さくする。 */
${r} .layout-content > .timeline {
  --timeline-date: 30px; --timeline-title: 24px; --timeline-text: 18px; --timeline-line: 64px; margin: 48px 0 24px;
}
${r} .layout-content > .timeline:has(> :nth-child(6 of .milestone)) {
  --timeline-date: 24px; --timeline-title: 20px; --timeline-text: 16px;
}
${r} .layout-content > .timeline${bodyLast} { flex: 1 1 auto; align-content: center; margin: 0 0 48px; }
/* 結論の帯が続くときは、ほかの本文と同じく帯との間を 48px 空ける（24px では説明の行が帯にほぼ接していた）。
   帯の後ろに注記しか無ければ、年表は残りの高さの中ほどに置き、帯を下へ送る（中身の高さで止めると、帯の下に
   スライドの 2〜3 割（150〜210px）が空いた）。 */
${r} .layout-content > .timeline${nextBand} { margin-bottom: 48px; }
${r} .layout-content > .timeline:where(:not(.takeaway ~ *))${nextBand} { margin-bottom: 16px; }
${r} .layout-content > .timeline${nextBand}${beforeTakeaway} { flex: 1 1 auto; align-content: center; }
/* 段組の中の時期は 18px で大きな字（太字 18.66px 以上）に届かないので、済んだ節目・予定の時期も小さな字の弱めの色にする
   （--slide-dim-value は色面の上で大きな字向けの淡い色になる）。 */
${r} .cols .timeline { --timeline-date: 18px; --timeline-title: 16px; --timeline-text: 13px; --timeline-dim-date: var(--slide-muted); }
${r} .milestone {
  --milestone-r: ${MILESTONE_DOT / 2}px; --milestone-next-r: ${MILESTONE_DOT / 2}px;
  grid-row: span ${MILESTONE_BODY_ROWS + 2}; display: grid; grid-template-rows: subgrid; grid-template-columns: minmax(0, 1fr);
  justify-items: center; text-align: center; min-width: 0;
}
${r} .milestone > * {
  margin: 0; padding: 6px 12px 0; max-width: 100%; font-size: var(--timeline-text); line-height: 1.6; color: var(--slide-muted);
}
${r} .milestone > :nth-child(1 of :not(.milestone-date)) { padding-top: 14px; }
/* 時期の字は、節目の列に「2025年」（書体により 3.4〜3.8em）が 1 行で入る大きさまでで下げる（色面・段組の中で節目が 4 つ
   並ぶと列が 90px ほどになり、22px の字では年の途中で折れた）。年・月の後ろでは折れる（nobr.ts）ので、月は次の行に回る。
   説明の字より小さくはしない（節目が 6 つ以上で列がさらに狭いときは、年の途中で折れるのを許す）。 */
${r} .milestone > .milestone-date {
  grid-row: 1; align-self: end; padding: 0 12px 10px; font-family: var(--slide-font-heading);
  font-size: max(var(--timeline-text), min(var(--timeline-date), calc((100cqi / var(--timeline-n) - 24px) / ${MILESTONE_DATE_EM})));
  font-weight: 800; line-height: 1.2; color: var(--slide-accent);
}
${r} .milestone > h3 { font-size: var(--timeline-title); font-weight: 700; line-height: 1.4; color: var(--slide-heading); }
${r} .milestone::after {
  content: ""; grid-row: 2; grid-column: 1; align-self: center; justify-self: center; z-index: 1; box-sizing: border-box;
  width: ${MILESTONE_DOT}px; height: ${MILESTONE_DOT}px; border-radius: 50%; background: var(--slide-accent);
}
${r} .milestone::before {
  content: ""; grid-row: 2; grid-column: 1; align-self: center; justify-self: start;
  margin-left: calc(50% + var(--milestone-r) + ${MILESTONE_GAP}px);
  width: calc(100% - var(--milestone-r) - var(--milestone-next-r) - ${MILESTONE_GAP * 2}px); height: 3px; border-radius: 2px;
  background: var(--slide-dim);
}
${r} .milestone:nth-last-child(1 of .milestone)::before { content: none; }
${r} .milestone:has(+ .milestone.plan)::before {
  background: repeating-linear-gradient(90deg, var(--slide-dim) 0 10px, transparent 10px 18px);
}
${r} .milestone:not(.dim, .plan) { --milestone-r: ${MILESTONE_NOW_R}px; }
${r} .milestone:has(+ .milestone:not(.dim, .plan)) { --milestone-next-r: ${MILESTONE_NOW_R}px; }
${r} .milestone:not(.dim, .plan)::after {
  width: ${MILESTONE_NOW_DOT}px; height: ${MILESTONE_NOW_DOT}px;
  box-shadow: 0 0 0 ${MILESTONE_HALO}px color-mix(in oklab, var(--slide-accent) 22%, transparent);
}
${r} .milestone.dim::after { background: var(--slide-dim); }
${r} .milestone.dim > .milestone-date { color: var(--timeline-dim-date, var(--slide-dim-value, var(--slide-muted))); }
${r} .milestone.plan::after { background: transparent; border: 3px solid var(--slide-dim); }
${r} .milestone.plan > .milestone-date { color: var(--timeline-dim-date, var(--slide-dim-value, var(--slide-muted))); }
/* 列が狭く時期の字が大きな字（太字 18.66px）より下がる年表では、済んだ節目・予定の時期も小さな字の弱めの色にする
   （--slide-dim-value は色面の上で大きな字向けの淡い色で、小さな字では差が 4.5 に届かない）。節目の数ごとに、
   字が下がり始める年表の幅を求めて切り替える。 */
${Array.from({ length: MILESTONE_MAX_COLS }, (_, i) => {
  const k = i + 1;
  const width = Math.round(k * (LARGE_BOLD_PX * MILESTONE_DATE_EM + 24));
  return `@container (width < ${width}px) { ${r} :where(.timeline:has(> :nth-child(${k} of .milestone)):not(:has(> :nth-child(${k + 1} of .milestone)))) > .milestone { --timeline-dim-date: var(--slide-muted); } }`;
}).join("\n")}
/* これからの予定だけのタイムライン（いまの節目も済んだ節目も無い）は、予定どうしを比べても強弱が無いので、時期を差し色に、
   点を差し色の輪に、線を実線にする（時期も点も線も灰色・破線になり、図全体が淡く沈んでいた）。 */
${r} .timeline:not(:has(> .milestone:not(.plan))) > .milestone > .milestone-date { color: var(--slide-accent); }
${r} .timeline:not(:has(> .milestone:not(.plan))) > .milestone::after { border-color: var(--slide-accent); }
${r} .timeline:not(:has(> .milestone:not(.plan))) > .milestone::before { background: var(--slide-dim); }
/* 体制図（会議体・チームの上下関係）。上の箱（org-node）から順に縦に積み、最後に並列の箱の行（org-row）を置く。
   上下の箱は縦の線で、行は上の箱の中心から下ろした線を横の線で分けて各箱の中心へつなぐ。線は疑似要素で描く
   （横の線は行に 1 本だけ引き、端を両端の箱の中心に合わせる。箱ごとに分けて引くと、継ぎ目に隙間が見えた）。
   先頭の箱（最終の決定者）は色面にし、行の箱は上端に差し色の線を引いて、上下の段を色でも分ける。
   本文の最後か結論の帯の前に置いたときは、残りの高さの中ほどに置く（中身の高さで上に寄せると下が空く）。
   上の箱が 2 つまでで本文の最後に置いたときだけ、箱と線の間を大きくする（結論の帯が続くか上の箱が 3 つあると、
   下端を越えた）。リード文もあるときは一段小さくする（同じ大きさでは、2 行のリード文で 35px 越えた）。注記があると
   本文の下の余白が広がるので、大きくしない（2 行の見出しで、行の箱が注記に接した）。 */
${r} .org {
  --org-gap: ${ORG_GAP}px; --org-line: ${ORG_LINE}px; --org-col-gap: ${ORG_COL_GAP}px; --org-n: 1;
  --org-pad: 12px 24px; --org-title: 22px; --org-text: 16px; --org-row-pad: 14px 16px; --org-row-title: 20px; --org-row-text: 16px;
  display: flex; flex-direction: column; align-items: center; justify-content: center; gap: var(--org-gap); margin: 16px 0 24px;
}
${r} .layout-content > .org${bodyLast} { flex: 1 1 auto; margin: 0 0 24px; }
${r} .layout-content:not(:has(> .footnote)) > .org:not(:has(> :nth-child(3 of .org-node)))${bodyLast} {
  --org-gap: ${ORG_GAP_LARGE}px; --org-pad: 20px 32px; --org-title: 24px; --org-text: 18px; --org-row-pad: 24px 20px; --org-row-title: 22px;
}
${r} .layout-content:has(> .lead):not(:has(> .footnote)) > .org:not(:has(> :nth-child(3 of .org-node)))${bodyLast} {
  --org-gap: ${ORG_GAP_MEDIUM}px; --org-pad: 12px 28px; --org-title: 22px; --org-text: 16px; --org-row-pad: 18px 16px; --org-row-title: 20px;
}
/* 結論の帯が続くときは、ほかの本文と同じく帯との間を 48px 空ける。1 本目の帯の前は、伸び縮みする空き（32px）と
   合わせて 48px にする（48px のままだと空きが足されて 80px になり、上の箱が 3 つのときに帯が下端を越えた）。
   上の 16px も詰める。 */
${r} .layout-content > .org${nextBand} { margin-bottom: 48px; }
${r} .layout-content > .org:where(:not(.takeaway ~ *))${nextBand} { margin: 0 0 16px; }
${r} .layout-content > .org${nextBand}${beforeTakeaway} { flex: 1 1 auto; }
${r} .org-node {
  position: relative; display: flex; flex-direction: column; justify-content: center; text-align: center;
  background: var(--slide-surface); border: 1px solid var(--slide-border); padding: var(--org-pad);
}
${r} .org-node > * { margin: 0; }
${r} .org-node > h3 { font-size: var(--org-title); line-height: 1.4; color: var(--slide-heading); }
${r} .org-node > :not(h3) { font-size: var(--org-text); line-height: 1.6; color: var(--slide-muted); }
${r} .org-node > * + * { margin-top: 4px; }
${r} .org > .org-node, ${r} .org-row:not(:has(> :nth-child(2 of .org-node))) > .org-node { width: min(480px, 100%); flex: 0 1 auto; }
/* 上の箱は名前と役職を 1 行に並べて低くする（積むと、リード文や結論の帯と並べたときに下端を越えた）。
   大きくする体制図（上の箱が 2 つまでで、結論の帯が続かない）だけ、名前の下に役職を積む。 */
${r} .org > .org-node { flex-flow: row wrap; justify-content: center; align-items: baseline; column-gap: 16px; }
${r} .org > .org-node > * + * { margin-top: 0; }
${r} .layout-content:not(:has(> .footnote)) > .org:not(:has(> :nth-child(3 of .org-node)))${bodyLast} > .org-node { flex-direction: column; align-items: stretch; }
${r} .layout-content:not(:has(> .footnote)) > .org:not(:has(> :nth-child(3 of .org-node)))${bodyLast} > .org-node > * + * { margin-top: 4px; }
${r} .org > .org-node:nth-child(1 of .org-node) { background: var(--slide-panel); border-color: var(--slide-panel); }
${r} .org > .org-node:nth-child(1 of .org-node) > * { color: var(--slide-panel-fg); }
/* 色面の箱の中の太字も箱の字の色にする（見出しの色のままだと、紺のテーマでは地と同じ色になって消えた）。 */
${r} .org > .org-node:nth-child(1 of .org-node) :is(strong, b) { color: inherit; }
${r} .org-row { position: relative; display: flex; justify-content: center; gap: var(--org-col-gap); align-self: stretch; }
${r} .org-row > .org-node { flex: 1 1 0; min-width: 0; border-top: 3px solid var(--slide-accent); padding: var(--org-row-pad); }
${r} .org-row > .org-node > h3 { font-size: var(--org-row-title); }
${r} .org-row > .org-node > :not(h3) { font-size: var(--org-row-text); }
${r} .org-row:has(> :nth-child(5 of .org-node)) > .org-node { --org-row-pad: 14px 12px; --org-row-title: 20px; }
${r} .org > :not(:first-child)::before {
  content: ""; position: absolute; left: calc(50% - var(--org-line) / 2); top: calc(-1 * var(--org-gap) - 1px);
  width: var(--org-line); height: calc(var(--org-gap) + 1px); background: var(--slide-dim);
}
${r} .org > .org-row:not(:first-child):has(> :nth-child(2 of .org-node))::before { top: calc(-1 * var(--org-gap)); height: calc(var(--org-gap) / 2 + 1px); }
${r} .org-row:has(> :nth-child(2 of .org-node)) > .org-node::before {
  content: ""; position: absolute; left: calc(50% - var(--org-line) / 2); top: calc(-1 * var(--org-gap) / 2 - 3px);
  width: var(--org-line); height: calc(var(--org-gap) / 2); background: var(--slide-dim);
}
${r} .org-row:has(> :nth-child(2 of .org-node))::after {
  content: ""; position: absolute; top: calc(-1 * var(--org-gap) / 2); height: var(--org-line); background: var(--slide-dim);
  left: calc((100% - (var(--org-n) - 1) * var(--org-col-gap)) / var(--org-n) / 2 - var(--org-line) / 2);
  right: calc((100% - (var(--org-n) - 1) * var(--org-col-gap)) / var(--org-n) / 2 - var(--org-line) / 2);
}
${ORG_ROW_COUNTS.map((n) => `${r} .org-row:has(> :nth-child(${n} of .org-node)) { --org-n: ${n}; }`).join("\n")}
/* 横棒（項目の比較）。ラベルと棒の 2 列で、値は棒の端のすぐ右に置く（値を右端の列に揃えると、短い棒の値が棒から離れて
   どの棒の値か追いにくく、伏せた比較で 20 組すべて棒の端が選ばれた）。ラベルの列幅は全行で共有し（subgrid）、中身の幅に
   合わせる（固定幅だと、短い項目名のあとに棒まで大きな空きが出ていた）。棒の長さは、棒の列から値の幅（--hbar-reserve・
   スライドの一番広い値を fit の hbarFit で測った幅）と間 12px を除いた長さに対する割合にし、一番長い棒の値も図の右端を
   越えないようにする。値の幅は既定の値の字の大きさ（--hbar-value-size）の倍数で .hbars で px に解く（em だと、値の字の
   大きさを書式で変えたとき値の側だけ変えた大きさで解かれ、棒と値の位置がずれて重なった）。
   棒の列が狭い置き場所（4 段のカードなど）でも、棒の長さの基準は棒の列の 4 割より短くしない（値の幅を引いて負になると、
   長い棒の値ほど左へずれて順が入れ替わり、項目名に重なった。値が右端を越えても、棒と値の順は保つ）。 */
${r} .hbars {
  display: grid; grid-template-columns: fit-content(34%) minmax(0, 1fr);
  row-gap: 24px; column-gap: 24px; margin: 0 0 16px;
  --hbar-value-size: 22px; --hbar-reserve: calc(4 * var(--hbar-value-size));
}
${r} .hbars > * { grid-column: 1 / -1; }
${r} .hbar { display: grid; grid-template-columns: subgrid; align-items: center; --hbar-w: 50; }
${r} .hbar > * { margin: 0; }
${r} .hbar-label { grid-area: 1 / 1; min-width: 4em; font-size: 18px; font-weight: 700; line-height: 1.4; color: var(--slide-heading); }
${r} .hbar-fill {
  grid-area: 1 / 2; height: 40px; background: var(--slide-accent);
  width: calc(max(40%, 100% - var(--hbar-reserve) - 12px) * var(--hbar-w) / 100);
}
${r} .hbar > .hbar-value {
  grid-area: 1 / 2; justify-self: start; margin-left: calc(max(40%, 100% - var(--hbar-reserve) - 12px) * var(--hbar-w) / 100 + 12px);
  font-family: var(--slide-font-heading); font-size: var(--hbar-value-size); font-weight: 800; line-height: 1.2;
  color: var(--slide-heading); text-align: left; white-space: nowrap;
}
${each(CHART_STEPS, (n) => `${r} .hbar:has(> .hbar-fill.w-${n}) { --hbar-w: ${n}; }`)}
/* 2〜4 行の横棒が本文の最後か結論の帯の前なら、表と同じく見出しの下の残りの高さへ行を広げ、棒を太く・値を大きくする
   （40px の棒が 3 本だけ上に並び、帯の下にスライドの 3 割ほどが空いていた）。行も図も中身より低くならないので、残りが
   足りなければ従来どおりの高さのまま（値の字だけは大きくなる）。間延びしないよう、1 行は ${HBAR_FILL_ROW}px まで、棒の太さは行の 60%・${HBAR_FILL_BAR}px までにする。
   項目名の字は上げない（折り返しが増えて行が伸び、帯や注記に重なる）。行は auto のまま、余りを各行へ均等に足す
   （1fr でそろえると、項目名の折り返す行に全行の高さがそろい、残りの無いスライドで帯を押し出した）。 */
${hbarsFill.join(", ")} {
  flex: 1 1 0; min-height: min-content; max-height: ${4 * HBAR_FILL_ROW + 3 * 24}px;
}
${hbarsFill.map((h) => `${h}:not(:has(> :nth-child(4)))`).join(", ")} { max-height: ${3 * HBAR_FILL_ROW + 2 * 24}px; }
${hbarsFill.map((h) => `${h}:not(:has(> :nth-child(3)))`).join(", ")} { max-height: ${2 * HBAR_FILL_ROW + 24}px; }
${hbarsFill[0]} { margin-bottom: 32px; }
${hbarsFill.map((h) => `${h} > .hbar`).join(", ")} { min-height: 40px; }
${hbarsFill.map((h) => `${h} .hbar-fill`).join(", ")} { height: clamp(40px, 60%, ${HBAR_FILL_BAR}px); }
/* 項目名の折り返す行（値の字を書式で大きくした行も）は中身のぶん高くなるので、行の 60% のままではその行の棒だけが太り、
   強調に見えた。余りは各行へ均等に足されるので、行の高さから中身（項目名と値の高い方）が棒の 40px を超えた高さを除いた値の
   60% にすると、全行で同じ太さになる。項目名と値の高さは anchor-size で読む（棒を行の中で絶対配置にし、行の中の項目名・値
   だけを基準にする。棒は行の高さに数えないので、行の下限 40px が棒の分を受け持つ）。anchor-size の無いブラウザは行の 60% のまま。 */
@supports (anchor-name: --a) {
  ${hbarsFill.map((h) => `${h} > .hbar`).join(", ")} { position: relative; }
  ${hbarsFill.map((h) => `${h} > .hbar > .hbar-label`).join(", ")} { anchor-name: --hbar-label; }
  ${hbarsFill.map((h) => `${h} > .hbar > .hbar-value`).join(", ")} { anchor-name: --hbar-value; }
  ${hbarsFill.map((h) => `${h} > .hbar > .hbar-fill`).join(", ")} {
    position: absolute; inset-inline-start: 0; inset-block: 0; margin-block: auto;
    height: clamp(40px, calc(0.6 * (100% - max(0px, max(anchor-size(--hbar-label height, 0px), anchor-size(--hbar-value height, 0px)) - 40px))), ${HBAR_FILL_BAR}px);
  }
}
${hbarsFill.join(", ")} { --hbar-value-size: 28px; }
${r} :is(.chart-value, .hbar-value, .line-value, .donut-value) .unit { font-size: 0.6em; font-weight: 700; margin-left: 0.08em; }
/* 強調しない列・行（比較の基準や過去の値）は棒を地の色に落とす。 */
${r} .chart-col.dim > .chart-bar, ${r} .hbar.dim > .hbar-fill { background: var(--slide-dim); }
${r} .chart-col.dim > .chart-value, ${r} .hbar.dim > .hbar-value { color: var(--slide-dim-value, var(--slide-muted)); }
/* 値の単位は 0.6em の小さな字なので、色面の上（--slide-dim-unit を置く図）では小さな字の弱めの色にする（--slide-dim-value は
   大きな字の色）。ほかの地では変数が無く、宣言が効かずに値の色を継ぐ（値に字の色を付けても、単位だけ元の色に残らない）。 */
${r} :is(.chart-col.dim > .chart-value, .hbar.dim > .hbar-value, .line-col.dim > .line-value, .donut-item.dim > .donut-value) .unit { color: var(--slide-dim-unit); }
/* 見込み・計画の列（chart-col.plan）は、実績の棒と見分けられるよう淡い地に破線の枠で描く（実績と同じ塗りでは、見込みの
   値が実績に見えた）。色面に置いた図では地を抜き、破線の枠だけにする。 */
${r} .chart-col.plan > .chart-bar { background: var(--plan-fill, var(--slide-accent-soft)); border: 2px dashed var(--slide-accent); }
/* 過去の見込み（dim と plan の両方）は、地を抜いて淡い色の破線の枠だけにし、いまの見込みより目立たせない。 */
${r} .chart-col.dim.plan > .chart-bar { background: transparent; border-color: var(--slide-dim); }
/* 工程表。期間を列に割り、開始（from-N）と長さ（span-N）で棒を置く。目盛りの行も同じクラスで書く。
   列の数（--gantt-cols）は最も右で終わるセルに合わせる。同じ詳細度の規則を終わりの小さい順に並べ、後に書いた
   大きい方が勝つ。 */
${r} .gantt { --gantt-cols: 12; margin: 0 0 16px; }
${each(GANTT_COLS, (n) => `${r} .gantt:has(> .gantt-row > :is(${ganttEnds(n).join(", ")})) { --gantt-cols: ${n}; }`)}
${r} .gantt-row {
  display: grid; grid-template-columns: 22% repeat(var(--gantt-cols, 12), minmax(0, 1fr)); align-items: center;
  min-height: 56px; padding: 8px 0; border-bottom: 1px solid var(--slide-border);
}
${r} .gantt-row > * { grid-row: 1; margin: 0; }
${r} .gantt-label { grid-column: 1; padding-right: 16px; font-size: 17px; font-weight: 700; line-height: 1.35; color: var(--slide-heading); }
${r} .gantt-bar {
  grid-column-end: span 1; padding: 8px 12px; background: var(--slide-accent); color: var(--slide-accent-fg);
  font-size: 14px; font-weight: 700; line-height: 1.3; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
${r} .gantt-bar.dim { background: var(--slide-accent-soft); color: var(--slide-heading); }
/* 同じ行で、ある帯が終わった次の列から次の帯が始まるとき（設計→試行→展開のような段階）は、後ろの帯の頭を 4px 空ける
   （続く帯が 1 本の帯に溶け、段階の区切りが見えなかった）。HTML の並びではなく列で選ぶので、列を空けた帯・重ねた帯・
   後ろに書いた左の帯は目盛りの区切りとそろえたまま。空けた分だけ左の余白を詰め、字の入る幅と字の位置は変えない
   （幅が減ると「10月末」のような 1 列の帯の字が「…」で切れた）。描いた矩形をそのまま pptx に写すので、間は pptx にも出る。 */
${each(GANTT_COLS.slice(1), (n) => `${r} .gantt-row:has(> .gantt-bar:is(${ganttEnds(n - 1).join(", ")})) > .gantt-bar.from-${n} { margin-left: 4px; padding-left: calc(8px - var(--gantt-bar-edge, 0px)); }`)}
/* 本文の工程表は、行を 56px にそろえたまま、見出し・導入文・結論の帯で残りの高さが足りないときだけ行を低くする（目盛りと
   6 行の工程表に 2 行の導入文と帯を置くと、行が 56px のまま縮まず、帯が下の余白に 48px 食い込んだ）。工程表の高さの基準を
   行の数 × 56px ＋ 目盛りの行の高さ（月の 1 行は 38px、年と月の 2 行は 65px）にして縮められるようにし、行は 0 から同じだけ
   伸ばす（どの行も同じ高さになる）。行は中身（帯と上下の余白 4px・折り返した工程名）より、工程表は行の中身の合計より低くしない。
   残りの高さへ広げる工程表（下の規則）は、伸び方と行の高さの下限をそちらで決める。 */
${r} .layout-content > .gantt {
  --gantt-n: 1; --gantt-s: 0; --gantt-sh: 0px; display: flex; flex-direction: column;
  flex: 0 1 calc((var(--gantt-n) - var(--gantt-s)) * 56px + var(--gantt-sh)); min-height: min-content;
}
${r} .layout-content > .gantt:has(> .gantt-scale) { --gantt-s: 1; --gantt-sh: 38px; }
${r} .layout-content > .gantt:has(> .gantt-scale + .gantt-scale) { --gantt-s: 2; --gantt-sh: 65px; }
${each(GANTT_ROWS, (n) => `${r} .layout-content > .gantt:has(> :nth-child(${n})) { --gantt-n: ${n}; }`)}
${r} .layout-content > .gantt > .gantt-row:not(.gantt-scale) { flex: 1 0 0; min-height: min-content; padding-block: 4px; }
/* 行の少ない工程表が本文の最後（か結論の帯の前）なら、表と同じく見出しの下の残りの高さへ行を広げる（3 行の工程表の下に
   160px ほど空いていた）。帯は行の上下の中央に置いたまま、行だけを高くする。目盛りの行は高くしない。
   行が 90px を超えると帯が細く浮いて間延びするので、工程表の高さは 行の数 × 88px ＋ 目盛りの行の高さ（--gantt-sh。月の 1 行は 40px、
   年と月の 2 行は 65px）までにする。
   行の数は子の数（--gantt-n）から目盛りの行（--gantt-s）を引いて数える。工程名が折り返して行が高いときや残りが足りないときは、
   中身の高さより低くしない（min-content。max-height より優先される）。行は中身の高さから同じだけ伸ばす。 */
${ganttFill.join(", ")} {
  --gantt-n: 1; --gantt-s: 0; display: flex; flex-direction: column; flex: 1 1 0; min-height: min-content;
  max-height: calc((var(--gantt-n) - var(--gantt-s)) * 88px + var(--gantt-sh, 0px));
}
${ganttFill.map((g) => `${g}:has(> .gantt-scale)`).join(", ")} { --gantt-s: 1; --gantt-sh: 40px; }
${ganttFill.map((g) => `${g}:has(> .gantt-scale + .gantt-scale)`).join(", ")} { --gantt-s: 2; --gantt-sh: 65px; }
${each([2, 3, 4, 5, 6, 7], (n) => `${ganttFill.map((g) => `${g}:has(> :nth-child(${n}))`).join(", ")} { --gantt-n: ${n}; }`)}
${ganttFill.map((g) => `${g} > .gantt-row:not(.gantt-scale)`).join(", ")} { flex: 1 0 auto; min-height: 56px; padding-block: 8px; }
${ganttFill[0]} { margin-bottom: 32px; }
${r} .gantt-scale { min-height: 0; padding: 0 0 8px; border-bottom: 3px solid var(--slide-accent); }
${r} .gantt-scale > :not(.gantt-label) { padding-left: 8px; border-left: 1px solid var(--slide-border); font-size: 15px; font-weight: 700; color: var(--slide-muted); white-space: nowrap; }
${each(GANTT_COLS, (n) => `${r} .gantt-row > .from-${n} { grid-column-start: ${n + 1}; }`)}
${each(GANTT_COLS, (n) => `${r} .gantt-row > .span-${n} { grid-column-end: span ${n}; }`)}
/* 年をまたぐ工程表は、月の目盛りの上に年の目盛り（同じ gantt-scale の行）を重ねる（「4〜6月 … 1〜3月」だけでは、
   1〜3月がどの年かが読めなかった）。差し色の太い罫は月の行の下にだけ引き、年の行は細い罫で区切って字を濃くする。 */
${r} .gantt-scale:has(+ .gantt-scale) { padding-bottom: 4px; border-bottom: 1px solid var(--slide-border); }
${r} .gantt-scale:has(+ .gantt-scale) > :not(.gantt-label) { line-height: 1.2; color: var(--slide-heading); }
${r} .gantt-scale + .gantt-scale { padding-top: 4px; }
/* 締切・節目（gantt-mark）。from/span で置いたセルの右端（期間の終わり）に菱形を置き、字はその左に右寄せで書く
   （「6月末までに業務フローを確認する」のような依頼の期限が、帯の字にしか無く図で読めなかった）。菱形の中心を列の
   区切りにそろえるため、セルを菱形の半分だけ右へはみ出させる。菱形は箱の内側に描くので、pptx ではセルを画像にし
   （字は隠す）、字は続けてテキストとして写す。最後の列で終わる印は、はみ出させると菱形が図の右端（本文の右の余白）を
   越えるので、菱形の右端を図の右端にそろえる（印の終わりの列 --gantt-end が列の数 --gantt-cols と同じなら、はみ出しは 0）。 */
${each(GANTT_COLS, (n) => `${r} .gantt-row > .gantt-mark:is(${ganttEnds(n).join(", ")}) { --gantt-end: ${n}; }`)}
${r} .gantt-mark {
  justify-self: end; position: relative; margin-right: calc(-${GANTT_MARK / 2}px * min(1, var(--gantt-cols, 12) - var(--gantt-end, 0)));
  padding: 6px ${GANTT_MARK + 8}px 6px 0;
  font-size: 15px; font-weight: 700; line-height: 1.3; color: var(--slide-heading); white-space: nowrap; text-align: right;
}
${r} .gantt-mark::after {
  content: ""; position: absolute; top: 50%; right: 0; width: ${GANTT_MARK}px; height: ${GANTT_MARK}px; margin-top: -${GANTT_MARK / 2}px;
  background: var(--slide-accent); clip-path: polygon(50% 0, 100% 50%, 50% 100%, 0 50%);
}
/* 内訳表。数値の列は右に揃え、合計行は直前の行の太い下罫と太字で区切る（地を塗ると、塗りの内側に字下げが要って
   項目の左端が合計行だけずれる。pptx の表は下罫しか写せないので、合計行の上罫ではなく直前の行の下罫で引く）。 */
${r} th.num, ${r} td.num { text-align: right; font-variant-numeric: tabular-nums; }
/* 見出しのセルに num が無く、本文に num の無い td がある列は、数値のセルも文と同じく左に寄せる（案ごとの比較表で、右寄せの
   数値と左寄せの文が同じ列に混ざり、右端に寄った数値が隣の列の値に見えた）。セルの中身は見ないので、num の無い「—」が
   1 つでもある列も左に寄る（見出しに num の付いた列は当たらない）。空のセルは数えない。列の番号を DOM の位置で数えるので、
   行や列をまたぐセル（rowspan・colspan）のある表には当てない（またいだセルの後ろのセルが、隣の列のセルとして数えられる）。 */
${TABLE_COLS.map((n) => `${r} table:not(:has([rowspan], [colspan])):has(${headCell(`:nth-child(${n}):not(.num)`)}):has(${bodyCell(`td:nth-child(${n}):not(.num, :empty)`)}) > :is(tbody, tfoot) > tr > td.num:nth-child(${n})`).join(",\n")} { text-align: left; }
/* 逆に見出しのセルに num の付いた列は、本文と合計の行の num の無い文のセル（「2フロア」「会議室が多い」など）も数値と同じく
   右に寄せる（数値の比較表の最後に文の行があると、右寄せの数値の下で文だけが列の左端に寄り、左の列の値に見えた）。上と同じく、
   行や列をまたぐセルのある表と、中央揃え（center）を付けたセルには当てない。 */
${TABLE_COLS.map((n) => `${r} table:not(:has([rowspan], [colspan])):has(${headCell(`:nth-child(${n}).num`)}) > :is(tbody, tfoot) > tr > td:nth-child(${n}):not(.num, .center)`).join(",\n")} { text-align: right; }
/* 見出しのセルに num が無くても、本文と合計の行の空でないセルがすべて num の列は、見出しも右に寄せ、すぐ右が文の列なら
   その間を見出しに num のある列と同じく広げる（見出しに num を付け忘れた比較表で、「5年総額」の見出しが列の左端に、金額が
   右端に離れ、見出しが左の列の値の見出しに見えた）。上と同じく、行や列をまたぐセルのある表には当てない。 */
${TABLE_COLS.map((n) => `${r} ${numOnly(n)} > :is(thead, tbody:first-child) > tr:first-child > th:nth-child(${n})`).join(",\n")} { text-align: right; }
${TABLE_COLS.map((n) => `${r} ${numOnly(n)}:has(${bodyCell(`td:nth-child(${n + 1}):not(.num, :empty)`)}) tr > :nth-child(${n + 1})`).join(",\n")} { padding-left: 32px; }
/* 項目と金額だけの内訳表は、項目の列を広く取る（既定の 26% では項目名が細かく折り返し、金額の列が空く）。
   列の幅を決める先頭の行（table-layout: fixed）が 3 セル以上の表は除く（年度の列を合計の行が colspan でまたぐと
   2 セルの行になり、項目の列が 68% に広がって年度の列が右端に詰まった）。 */
${r} table:has(tr > :first-child + .num:last-child):not(:has(> thead > tr:first-child > :nth-child(3), > tbody:first-child > tr:first-child > :nth-child(3))) tr > :first-child { width: 68%; }
/* 値の列に文の列が混ざる表は、途中の数値の列を狭く取る（残りの列と等分すると、右寄せの数値が項目名から離れて浮く）。
   見出しの行で値の列がすべて数値なら等分のままにする（途中の列だけを狭めると、最後の数値の列に残りの幅が寄り、
   年度の列の間が不揃いに空いた）。本文の行は見ない（区切りの行や空欄の「—」に num が無くても等分を崩さない）。 */
${r} table:has(${headCell(":not(:first-child):not(.num)")})
  tr > .num:not(:first-child):not(:last-child) { width: 16%; }
/* そのうえ途中に数値の列がある表は、行の見出しの列を既定の 26% から 20% に狭め、文の列に回す（「A案」のような短い
   見出しの右に 250px ほどの空きが出て、右寄せの数値が見出しから離れた。20px の字で 10 字を超える見出しは 2 行に折れる）。
   本文の幅いっぱいに置いた表に限る（左右分割の段や cols の中の細い表で狭めると、8 字ほどの見出しまで折れる）。 */
${r} .layout-content > table:has(> thead > tr:first-child > :not(:first-child):not(.num), > tbody:first-child > tr:first-child > :not(:first-child):not(.num)):has(> thead > tr:first-child > .num:not(:first-child):not(:last-child), > tbody:first-child > tr:first-child > .num:not(:first-child):not(:last-child))
  tr > :first-child { width: 20%; }
/* 右寄せの数値の列の後ろに文の列が続くときは、間を広げる（左右の余白だけの 32px では、数値が次の列の文の頭に付いて、
   後ろの文の一部に見えた）。列ごとに見出しの行で決める（本文の行の空欄の「—」などに num が無くても、列の左端をそろえる）。 */
${TABLE_COLS.map((n) => `${r} table:has(${headCell(`.num:nth-child(${n}) + :not(.num)`)}) tr > :nth-child(${n + 1}) { padding-left: 32px; }`).join("\n")}
/* 期限・担当・○× のように文の短い列のある表は、列の幅を中身の長さに応じて分け、長い文の列に幅を回す（等分のままでは、
   長い文の列が細かく折り返す横で、短い列の右が 300px ほど空いた）。短い列は折り返さない。短い列は fit.ts の tableNarrow が
   見積もり、描画面の地の data-tnarrow に列の番号を並べる（本文の幅いっぱいに置いた、数値の列の無い、行の見出しの長い表に限る）。
   短い列を中身の幅まで詰めると、短い列が右端に寄って長い文との間が大きく空いたので、余りは中身の長さに比例して配る。
   決まった列の幅では折り返すセルがあり、列の幅を中身の長さに比例して分ければどのセルも 1 行に収まる表（数値の列や強調の
   行のある表も含む）も、同じく中身の長さで分ける（data-tnarrow="0"。折り返しを止める列は無い）。26% の行の見出しや等分の
   列のままでは、短い行の見出しの右が大きく空く横で、強調の行の太字や長い列見出しが 2 行に折れた。数値の列の 16%・行の見出しの
   20%・68% の幅もここでは外す（中身に合わせた幅と食い違う）。 */
${r}[data-tnarrow] .layout-content > table { table-layout: auto; }
${r}[data-tnarrow] .layout-content > table tr > * { width: auto !important; }
${TABLE_COLS.map((n) => `${r}[data-tnarrow~="${n}"] .layout-content > table tr > :nth-child(${n})`).join(",\n")} { white-space: nowrap; }
/* 「あり」「なし」のような短い文の列の右に数値の列が続く、値の短い比較表は、値を中央にそろえ、値の列を等分する（左寄せの文と
   右寄せの数値の間が 500px ほど空き、表の右端の数値が行から離れて見えた）。fit.ts の tableCenter が見積もり、描画面の地に
   data-tcenter を付ける（文の値は 4 字・数値は 6 字まで、数値の列の桁がそろう 2 行以上の表に限る）。行の見出しの列の幅は変えない。セルに直に書いた
   寄せ（style の text-align）はそのまま。 */
${r}[data-tcenter] .layout-content > table tr > :not(:first-child) { width: auto !important; }
${r}[data-tcenter] .layout-content > table tr > :not(:first-child):not([style*="text-align"]) { text-align: center !important; }
/* 5 行以上の表は行の上下を詰め、結論の帯・注記と一緒に 1 枚へ収める。 */
${r} table:has(tbody > tr:nth-child(5)) td { padding-top: 8px; padding-bottom: 8px; }
/* 6 行までの表が本文の最後なら、見出しの下の残りの高さへ行を広げる（細い表の下にスライドの半分が空いていた）。
   後ろに結論の帯だけが続くときも同じく帯の上まで広げる（表のすぐ下で帯が止まり、帯の下が 80px ほど空いていた）。
   表の高さは中身より低くならないので、残りが足りなければ従来どおりの高さのまま（字や余白を足して下端を越えさせない）。
   5〜6 行の表は、上下を詰めた行の高さを下限にして広げる（4 行の表は広げ、合計の行を足した 5 行の表は詰めたままで、
   隣り合うスライドの表の密度がそろわず、5 行の表の下が 130px ほど空いた）。
   広げすぎて間延びしないよう、表の高さは 2 行までなら 220px・3 行 300px・4 行 360px・5 行 420px・6 行 460px までにし、行の中の文は上下の中央に置く
   （2 行の表を 300px まで広げると、1 行が 120px ほどになって行の間が空きすぎた。行の見出しを th で書いた表も、td と同じく中央に置く）。 */
${tableFill.map((t) => `${t}:not(:has(tbody > tr:nth-child(7)))`).join(", ")} { flex: 1 1 0; max-height: ${TABLE_FILL_CAP[0][1]}px; }
${TABLE_FILL_CAP.slice(1).map(([rows, cap]) => `${tableFill.map((t) => `${t}:has(tbody > tr:nth-child(${rows})):not(:has(tbody > tr:nth-child(${rows + 1})))`).join(", ")} { max-height: ${cap}px; }`).join("\n")}
${tableFill.map((t) => `${t}:not(:has(tbody > tr:nth-child(7))) tbody > tr:not(tbody:first-child > tr:first-child:not(:has(> td))) > *`).join(", ")} { vertical-align: middle; }
${tableFill[0]}:not(:has(tbody > tr:nth-child(7))) { margin-bottom: 32px; }
${r} tr:has(+ tr.total) > * { border-bottom: 2px solid var(--slide-heading); }
${r} tr.total > * { color: var(--slide-heading); font-weight: 800; border-bottom: 0; }
/* 比較表で当社・推す案の行（tbody の tr.accent）は、行全体を淡い地と太字で強調する（文字色だけを変える .accent が行に掛かると、
   1 列目のセルだけ色が変わらず強調が半端に見えた）。字は見出しの色にする（差し色の字は、テーマによって淡い地の上で読める濃さに
   届かない）。合計の行に重ねても、合計の太さ（800）は残す。
   表の両端のセルは左右の余白が 0 なので、強調の行のある表では、どの行も両端のセルの内側に 12px の余白を取り、字が地の縁に
   付かないようにする（字の左右の位置は行どうしでそろう）。地は表の罫の幅に収める（地を表の外へ 12px 伸ばすと、見出しの太い罫や
   行の罫より地だけが左右にはみ出し、独立した評価 2 回でどちらも崩れと読まれた）。 */
${r} tbody > tr.accent { --row-fill: var(--slide-surface); }
${r} tbody > tr.accent > * { background: var(--row-fill); color: var(--slide-heading); font-weight: 700; }
${r} tbody > tr.accent :is(strong, b) { color: inherit; }
${r} tbody > tr.total.accent > * { font-weight: 800; }
${r} table:has(> tbody > tr.accent) tr > :first-child { padding-left: ${TABLE_ACCENT_EDGE}px; }
${r} table:has(> tbody > tr.accent) tr > :last-child { padding-right: ${TABLE_ACCENT_EDGE}px; }
${fitCss(r)}
`;
}
