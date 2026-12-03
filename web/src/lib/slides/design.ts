/// スライドのデザインシステム（テーマ × レイアウト）の単一定義（design §4.8.3）。
///
/// スライド HTML を描画する 3 面 — 閲覧フレーム（slide-frame.tsx）・編集キャンバス
/// （editor-sandbox/src/main.ts）・pptx 計測ステージ（editor-sandbox/src/export.ts）— は
/// すべて本モジュールの [`slideCss`] を使う。面ごとに CSS を書き分けると WYSIWYG と
/// エクスポートの忠実度が崩れるため、ここ以外に描画用 CSS を持たない。
///
/// - **テーマ**（閉集合・`meta.theme_id`）は CSS 変数（`--slide-*`）の値の組。スライド HTML は
///   色を直書きせず `var(--slide-accent)` やクラスで参照するので、テーマを切り替えると
///   全スライドの配色・書体が一斉に変わる。id の閉集合はサーバ（crates/chat/src/slide_templates.rs）
///   と一致させる（Rust 側のテストが本ファイルと照合する）。
/// - **レイアウト/部品クラス**（閉集合）は AI 生成とエディタの挿入ブロックが共有する語彙。
///   pptx へネイティブ変換できる範囲（背景・角丸・枠線・テキスト）だけで組み、擬似要素や
///   transform・グラデーションは使わない（PIT-42）。
///
/// 本モジュールは React/DOM に依存しない（砂箱バンドルからも相対 import する）。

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
  /// アクセントの淡色（マーカー・タグの地）。不透明色で持つ（color-mix は pptx で解釈できない）。
  accentSoft: string;
  /// 補助テキスト。
  muted: string;
  /// カード・表見出しの地。
  surface: string;
  /// 罫線。
  border: string;
  /// 見出しの書体（CSS font-family）。
  fontHeading: string;
  /// 本文の書体。
  fontBody: string;
  /// pptx に書く書体名（PowerPoint で解決できる名前・見出し/本文）。
  pptxHeading: string;
  pptxBody: string;
}

const SANS =
  '"Hiragino Sans", "Hiragino Kaku Gothic ProN", "Noto Sans JP", "Noto Sans CJK JP", "Yu Gothic", "YuGothic", Meiryo, system-ui, sans-serif, "Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji"';
const SERIF =
  '"Hiragino Mincho ProN", "Noto Serif JP", "Noto Serif CJK JP", "Yu Mincho", "YuMincho", serif';

/// テーマの閉集合（先頭が既定）。
export const SLIDE_THEMES: readonly SlideTheme[] = [
  {
    id: "plain",
    name: "ホワイト",
    bg: "#ffffff",
    fg: "#334155",
    heading: "#0f172a",
    accent: "#2563eb",
    accentFg: "#ffffff",
    accentSoft: "#dbeafe",
    muted: "#64748b",
    surface: "#f1f5f9",
    border: "#e2e8f0",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
  {
    id: "navy",
    name: "コーポレート",
    bg: "#ffffff",
    fg: "#334155",
    heading: "#0b2545",
    accent: "#c8102e",
    accentFg: "#ffffff",
    panel: "#0b2545",
    panelFg: "#ffffff",
    accentSoft: "#fbe0e4",
    muted: "#5b6b80",
    surface: "#eef2f7",
    border: "#d7dee8",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
  {
    id: "dark",
    name: "ダーク",
    bg: "#0b1120",
    fg: "#cbd5e1",
    heading: "#f8fafc",
    accent: "#38bdf8",
    accentFg: "#0b1120",
    accentSoft: "#0c3a52",
    muted: "#94a3b8",
    surface: "#172033",
    border: "#2a3650",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
  {
    id: "warm",
    name: "和紙",
    bg: "#faf6ef",
    fg: "#44403c",
    heading: "#1c1917",
    accent: "#b45309",
    accentFg: "#ffffff",
    accentSoft: "#f6e3c6",
    muted: "#78716c",
    surface: "#f2e9da",
    border: "#e5d8c3",
    fontHeading: SERIF,
    fontBody: SANS,
    pptxHeading: "Yu Mincho",
    pptxBody: "Yu Gothic",
  },
  {
    id: "forest",
    name: "深緑",
    bg: "#f5f8f4",
    fg: "#1f2937",
    heading: "#14532d",
    accent: "#15803d",
    accentFg: "#ffffff",
    accentSoft: "#d5ecd9",
    muted: "#4b5563",
    surface: "#e5efe5",
    border: "#cfe0d1",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
  {
    id: "mono",
    name: "モノクロ",
    bg: "#fafafa",
    fg: "#404040",
    heading: "#0a0a0a",
    accent: "#0a0a0a",
    accentFg: "#fafafa",
    accentSoft: "#e5e5e5",
    muted: "#737373",
    surface: "#efefef",
    border: "#e0e0e0",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
  {
    id: "ocean",
    name: "オーシャン",
    bg: "#ffffff",
    fg: "#28403f",
    heading: "#0f3d3e",
    accent: "#0d9488",
    accentFg: "#ffffff",
    accentSoft: "#ccf0eb",
    muted: "#5b7372",
    surface: "#e8f4f2",
    border: "#cfe5e2",
    fontHeading: SANS,
    fontBody: SANS,
    pptxHeading: "Yu Gothic",
    pptxBody: "Yu Gothic",
  },
];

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
    `--slide-font-heading:${t.fontHeading}`,
    `--slide-font-body:${t.fontBody}`,
  ].join(";");
}

/// スライドの描画 CSS（`root` = スライド 1 枚を表す要素のセレクタ）。
///
/// root はキャンバス 1280×720 に固定し、既定は「余白つき・縦中央寄せ」の流し込み
/// （レイアウトクラスを使わない素の HTML でも整って見える）。`.layout-*` を持つ最上位要素は
/// キャンバス全面を占めて独自の配置をとる。
export function slideCss(root: string, theme: SlideTheme, bgOverride?: string): string {
  const r = root;
  const bg = bgOverride ?? "var(--slide-bg)";
  return `
${r} { ${themeVars(theme)}; }
${r}, ${r} *, ${r} *::before, ${r} *::after { box-sizing: border-box; }
${r} {
  position: relative; width: ${SLIDE_WIDTH}px; height: ${SLIDE_HEIGHT}px; overflow: hidden; margin: 0;
  display: flex; flex-direction: column; justify-content: center;
  padding: 72px 96px;
  font-family: var(--slide-font-body); color: var(--slide-fg); background: ${bg};
  font-size: 26px; line-height: 1.55;
  line-break: strict; word-break: auto-phrase; overflow-wrap: anywhere;
  -webkit-font-smoothing: antialiased; text-rendering: optimizeLegibility;
}
${r} h1, ${r} h2, ${r} h3, ${r} h4 {
  font-family: var(--slide-font-heading); color: var(--slide-heading);
  margin: 0; text-wrap: balance;
}
${r} h1 { font-size: 64px; font-weight: 800; line-height: 1.2; letter-spacing: -0.01em; margin-bottom: 24px; }
${r} h2 { font-size: 44px; font-weight: 700; line-height: 1.25; margin-bottom: 28px; }
${r} h3 { font-size: 30px; font-weight: 700; line-height: 1.35; margin-bottom: 12px; }
${r} h4 { font-size: 24px; font-weight: 700; line-height: 1.4; margin-bottom: 8px; }
${r} p { margin: 0 0 14px; }
${r} ul, ${r} ol { margin: 0 0 14px; padding-left: 1.3em; }
${r} li { margin: 0 0 12px; padding-left: 0.2em; }
${r} li::marker { color: var(--slide-accent); font-weight: 700; }
${r} a { color: var(--slide-accent); text-decoration: underline; text-underline-offset: 0.15em; }
${r} strong, ${r} b { font-weight: 700; color: var(--slide-heading); }
${r} mark { background: var(--slide-accent-soft); color: inherit; padding: 0 0.15em; border-radius: 4px; }
${r} img { max-width: 100%; height: auto; border-radius: 12px; }
${r} hr { border: 0; height: 2px; background: var(--slide-border); margin: 24px 0; }
${r} blockquote {
  margin: 0 0 16px; padding: 4px 0 4px 28px; border-left: 6px solid var(--slide-accent);
  font-family: var(--slide-font-heading); color: var(--slide-heading);
}
${r} pre, ${r} code { font-family: ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace; }
${r} code { font-size: 0.9em; background: var(--slide-surface); border-radius: 6px; padding: 0.1em 0.35em; }
${r} pre { font-size: 20px; line-height: 1.5; background: var(--slide-surface); border-radius: 14px; padding: 20px 24px; margin: 0 0 16px; overflow: hidden; }
${r} pre code { background: none; padding: 0; font-size: inherit; }
${r} table { width: 100%; border-collapse: collapse; font-size: 22px; line-height: 1.45; margin: 0 0 16px; }
${r} th, ${r} td { padding: 14px 18px; text-align: left; vertical-align: top; border-bottom: 1px solid var(--slide-border); }
${r} th { background: var(--slide-surface); color: var(--slide-heading); font-weight: 700; }
${r} svg { max-width: 100%; }

/* ── レイアウト（最上位・キャンバス全面） ── */
${r} > [class*="layout-"] {
  position: absolute; inset: 0; display: flex; flex-direction: column;
  padding: 72px 96px; background: ${bg};
}
${r} .layout-title { justify-content: center; }
${r} .layout-title h1 { font-size: 72px; margin-bottom: 28px; }
${r} .layout-section { justify-content: center; background: var(--slide-panel); color: var(--slide-panel-fg); }
${r} .layout-section h1, ${r} .layout-section h2, ${r} .layout-section h3,
${r} .layout-section .eyebrow, ${r} .layout-section .lead, ${r} .layout-section strong { color: var(--slide-panel-fg); }
${r} .layout-section h1 { font-size: 72px; }
${r} .layout-section .accent-bar { background: var(--slide-panel-fg); }
${r} .layout-content { justify-content: flex-start; padding-top: 80px; }
/* 見出しの下の主役（カード列・ステップ・表）は残りの高さの中央に置く（上に詰めて下が空かない）。 */
${r} .layout-content > .cols, ${r} .layout-content > .steps, ${r} .layout-content > table { margin-top: auto; margin-bottom: auto; }
${r} .layout-center { justify-content: center; align-items: center; text-align: center; }
${r} .layout-quote { justify-content: center; padding-left: 140px; padding-right: 140px; }
${r} .layout-quote blockquote { border: 0; padding: 0; font-size: 46px; font-weight: 700; line-height: 1.45; margin-bottom: 32px; }
${r} .layout-split { flex-direction: row; padding: 0; }
${r} .layout-split > * { flex: 1 1 0; min-width: 0; display: flex; flex-direction: column; justify-content: center; padding: 72px 72px; }
${r} .layout-split > .panel { background: var(--slide-panel); color: var(--slide-panel-fg); flex: 0 0 42%; }
${r} .layout-split > .panel h1, ${r} .layout-split > .panel h2, ${r} .layout-split > .panel h3,
${r} .layout-split > .panel .eyebrow, ${r} .layout-split > .panel .lead { color: var(--slide-panel-fg); }

/* ── 部品 ── */
${r} .eyebrow { font-size: 20px; font-weight: 700; letter-spacing: 0.14em; color: var(--slide-accent); margin: 0 0 16px; }
${r} .lead { font-size: 30px; line-height: 1.55; color: var(--slide-muted); margin: 0 0 16px; }
${r} .muted { color: var(--slide-muted); }
${r} .accent { color: var(--slide-accent); }
${r} .small { font-size: 20px; }
${r} .accent-bar { width: 96px; height: 8px; border-radius: 4px; background: var(--slide-accent); margin: 0 0 32px; flex: none; }
${r} .cols { display: flex; gap: 40px; align-items: stretch; margin: 0 0 16px; }
${r} .cols > * { flex: 1 1 0; min-width: 0; }
${r} .card { background: var(--slide-surface); border-radius: 20px; padding: 32px 36px; }
${r} .card > :last-child { margin-bottom: 0; }
${r} .card-accent { background: var(--slide-panel); color: var(--slide-panel-fg); border-radius: 20px; padding: 32px 36px; }
${r} .card-accent h1, ${r} .card-accent h2, ${r} .card-accent h3, ${r} .card-accent strong, ${r} .card-accent .stat-value, ${r} .card-accent .stat-label { color: var(--slide-panel-fg); }
${r} .stat-value { font-family: var(--slide-font-heading); font-size: 72px; font-weight: 800; line-height: 1.1; color: var(--slide-accent); margin: 0 0 8px; letter-spacing: -0.02em; }
${r} .stat-label { font-size: 22px; color: var(--slide-muted); margin: 0; }
${r} .steps { display: flex; flex-direction: column; gap: 24px; margin: 0 0 16px; }
${r} .steps.row { flex-direction: row; gap: 32px; }
${r} .steps.row > * { flex: 1 1 0; min-width: 0; }
${r} .step { display: flex; gap: 24px; align-items: flex-start; }
${r} .steps.row .step { flex-direction: column; gap: 16px; }
${r} .step p { margin: 0; color: var(--slide-muted); font-size: 22px; }
${r} .step .step-num {
  flex: none; width: 56px; height: 56px; border-radius: 28px; background: var(--slide-accent); color: var(--slide-accent-fg);
  font-size: 26px; font-weight: 800; line-height: 56px; text-align: center; margin: 0;
}
${r} .step h3 { margin-bottom: 6px; }
${r} .tag { display: inline-block; font-size: 18px; font-weight: 700; color: var(--slide-accent); background: var(--slide-accent-soft); border-radius: 999px; padding: 6px 18px; margin: 0 8px 8px 0; }
${r} .quote-by { font-size: 24px; color: var(--slide-muted); margin: 0; }
${r} .footnote { position: absolute; left: 96px; right: 96px; bottom: 36px; font-size: 16px; color: var(--slide-muted); margin: 0; }
${r} .center { text-align: center; }
${r} .grow { flex: 1 1 auto; }
`;
}
