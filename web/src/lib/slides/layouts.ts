/// スライドのレイアウトひな形と挿入ブロック（design.ts のクラス語彙だけで組む）。
///
/// 「スライドを追加」のレイアウト選択と、エディタの「挿入」メニューの中身。AI 生成の
/// 指針（crates/chat/src/slide_templates.rs）と同じクラス語彙を使うので、人が足した
/// スライドと AI が作ったスライドが同じ見た目の系に乗り、テーマ切替にも一斉に追従する。
///
/// React/DOM に依存しない（砂箱バンドルからも相対 import する）。

export interface SlideLayout {
  id: string;
  /// メニューの表示名。
  label: string;
  html: string;
}

export const SLIDE_LAYOUTS: readonly SlideLayout[] = [
  {
    id: "title",
    label: "タイトル",
    html: '<section class="layout-title"><div class="accent-bar"></div><h1>プレゼンテーションのタイトル</h1><p class="lead">サブタイトルや発表者名</p></section>',
  },
  {
    id: "section",
    label: "セクション",
    html: '<section class="layout-section"><p class="section-num">01</p><h1>セクションの見出し</h1><p class="lead">この章で伝えること</p></section>',
  },
  {
    id: "agenda",
    label: "目次",
    html: '<section class="layout-content"><h2>目次</h2><ol class="agenda"><li><span class="agenda-num">01</span>現状と課題</li><li><span class="agenda-num">02</span>解決の方針</li><li><span class="agenda-num">03</span>進め方と体制</li><li><span class="agenda-num">04</span>今後の予定</li></ol></section>',
  },
  {
    id: "message",
    label: "メッセージ",
    html: '<section class="layout-message"><p class="eyebrow">MISSION</p><div class="cols"><div class="grow"><p class="statement">伝えたいことを一文で大きく言い切る</p></div><div><p>その一文を支える背景や理由を、ここに 2〜3 文で書きます。</p><p>具体的な数字や事例があれば添えます。</p></div></div></section>',
  },
  {
    id: "content",
    label: "見出しと箇条書き",
    html: '<section class="layout-content"><h2>結論を 1 文で言い切る見出し</h2><p class="lead">見出しを補う説明を 1〜2 文で書きます。読み手が前提をそろえられるよう、背景や対象を添えます。</p><ul><li>伝えたいポイントを 1〜2 行で書きます</li><li>数値や具体例を添えると説得力が増します</li><li>箇条書きは 3〜5 点に絞ります</li></ul></section>',
  },
  {
    id: "two-col",
    label: "2 カラム",
    html: '<section class="layout-content"><h2>結論を 1 文で言い切る見出し</h2><p class="lead">並べる論点の前提を 1〜2 文で書きます。</p><div class="cols"><div><h3>論点 1</h3><p>要点と、それを裏づける数値や具体例を 2〜3 行で書きます。</p><h3>論点 2</h3><p>要点と、それを裏づける数値や具体例を 2〜3 行で書きます。</p></div><div><h3>論点 3</h3><p>要点と、それを裏づける数値や具体例を 2〜3 行で書きます。</p><h3>論点 4</h3><p>要点と、それを裏づける数値や具体例を 2〜3 行で書きます。</p></div></div></section>',
  },
  {
    id: "cards",
    label: "3 つのカード",
    html: '<section class="layout-content"><h2>結論を 1 文で言い切る見出し</h2><p class="lead">3 つのポイントに共通する前提を 1〜2 文で書きます。</p><div class="cols"><div class="card"><h3>ポイント 1</h3><p>要点を 1〜2 文で書き、数値や具体例を添えます。</p></div><div class="card"><h3>ポイント 2</h3><p>要点を 1〜2 文で書き、数値や具体例を添えます。</p></div><div class="card"><h3>ポイント 3</h3><p>要点を 1〜2 文で書き、数値や具体例を添えます。</p></div></div></section>',
  },
  {
    id: "pillars",
    label: "見出し帯の 3 段",
    html: '<section class="layout-content"><h2>結論を 1 文で言い切る見出し</h2><p class="lead">3 つの柱に共通する考え方を 1〜2 文で書きます。</p><div class="cols"><div><p class="heading-bar">柱 1</p><p>この柱で取り組むことを 1〜2 文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div><div><p class="heading-bar">柱 2</p><p>この柱で取り組むことを 1〜2 文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div><div><p class="heading-bar">柱 3</p><p>この柱で取り組むことを 1〜2 文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div></div><p class="takeaway">3 つの柱から言えることを、1 文で書きます。</p></section>',
  },
  {
    id: "stats",
    label: "数値",
    html: '<section class="layout-content"><p class="eyebrow">02 成果</p><h2>数字で見る成果を 1 文で言い切る</h2><p class="lead">数値が何を示しているのかを、ここに 1〜2 文で説明します。</p><div class="cols"><div class="card"><p class="stat-value">98<span class="unit">%</span></p><p class="stat-label">顧客満足度</p><p>数値の根拠や内訳</p></div><div class="card"><p class="stat-value">3.2<span class="unit">倍</span></p><p class="stat-label">処理速度</p><p>数値の根拠や内訳</p></div><div class="card"><p class="stat-value">120<span class="unit">社</span></p><p class="stat-label">導入企業</p><p>数値の根拠や内訳</p></div></div><p class="takeaway">数字から言えることを、1 文で書きます。</p></section>',
  },
  {
    id: "steps",
    label: "ステップ",
    html: '<section class="layout-content"><h2>進め方</h2><div class="steps row"><div class="step"><p class="step-num">1</p><div><h3>調査</h3><p>現状の業務と課題を聞き取り、数字で整理する</p></div></div><div class="step"><p class="step-num">2</p><div><h3>設計</h3><p>解決策の範囲と効果を見積もり、優先順位を決める</p></div></div><div class="step"><p class="step-num">3</p><div><h3>実行</h3><p>1 部署で小さく始め、効果を見て広げる</p></div></div></div></section>',
  },
  {
    id: "chart",
    label: "縦棒グラフ",
    html: '<section class="layout-content"><h2>数字の推移を見出しで言い切る</h2><div class="chart"><div class="chart-col dim"><p class="chart-value">40<span class="unit">社</span></p><div class="chart-bar h-40"></div><p class="chart-label">2023年</p></div><div class="chart-col dim"><p class="chart-value">65<span class="unit">社</span></p><div class="chart-bar h-65"></div><p class="chart-label">2024年</p></div><div class="chart-col"><p class="chart-value">100<span class="unit">社</span></p><div class="chart-bar h-100"></div><p class="chart-label">2025年</p></div></div><p class="takeaway">推移から言えることを、1 文で書きます。</p></section>',
  },
  {
    id: "hbars",
    label: "横棒グラフ",
    html: '<section class="layout-content"><h2>項目どうしの差を見出しで言い切る</h2><p class="lead">何を、どの条件で比べたかを 1 文で書きます。</p><div class="hbars"><div class="hbar"><p class="hbar-label">項目 A</p><div class="hbar-fill w-100"></div><p class="hbar-value">80<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目 B</p><div class="hbar-fill w-60"></div><p class="hbar-value">48<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目 C</p><div class="hbar-fill w-35"></div><p class="hbar-value">28<span class="unit">%</span></p></div></div><p class="takeaway">差から言えることを、1 文で書きます。</p></section>',
  },
  {
    id: "gantt",
    label: "工程表",
    html: '<section class="layout-content"><h2>スケジュール</h2><p class="lead">全体の期間と、節目になる時期を 1 文で書きます。</p><div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="from-7 span-3">7〜9月</p><p class="from-10 span-3">10〜12月</p></div><div class="gantt-row"><p class="gantt-label">工程 1</p><p class="gantt-bar from-1 span-3">3か月</p></div><div class="gantt-row"><p class="gantt-label">工程 2</p><p class="gantt-bar from-4 span-4">4か月</p></div><div class="gantt-row"><p class="gantt-label">工程 3</p><p class="gantt-bar from-8 span-5">5か月</p></div></div><p class="takeaway">進め方の要点を、1 文で書きます。</p></section>',
  },
  {
    id: "breakdown",
    label: "内訳表",
    html: '<section class="layout-content"><h2>費用の内訳</h2><p class="lead">何の費用を、どの期間で集計したかを 1 文で書きます。</p><table><thead><tr><th>項目</th><th class="num">金額</th></tr></thead><tbody><tr><td>項目 A</td><td class="num">1,000万円</td></tr><tr><td>項目 B</td><td class="num">500万円</td></tr><tr class="total"><td>合計</td><td class="num">1,500万円</td></tr></tbody></table></section>',
  },
  {
    id: "table",
    label: "表",
    html: '<section class="layout-content"><h2>比較</h2><p class="lead">何を、どの観点で比べたかを 1 文で書きます。</p><table><thead><tr><th>項目</th><th>案 A</th><th>案 B</th></tr></thead><tbody><tr><td>費用</td><td>低</td><td>中</td></tr><tr><td>期間</td><td>3 か月</td><td>1 か月</td></tr><tr><td>拡張性</td><td>高</td><td>中</td></tr></tbody></table></section>',
  },
  {
    id: "split",
    label: "左右分割",
    html: '<section class="layout-split"><div class="panel"><p class="eyebrow">POINT</p><h2>強調したいメッセージ</h2></div><div><ul><li>根拠や詳細を右側に並べます。数値や具体例があれば添えます</li><li>左の色面が視線を集めます</li><li>結論を先に、理由を後に書きます</li></ul></div></section>',
  },
  {
    id: "quote",
    label: "引用",
    html: '<section class="layout-quote"><blockquote>「印象に残る一言や、お客様の声をここに大きく掲げます。」</blockquote><p class="quote-by">— 発言者の名前</p></section>',
  },
  {
    id: "closing",
    label: "まとめ",
    html: '<section class="layout-center"><div class="accent-bar"></div><h1>ありがとうございました</h1><p class="lead">お問い合わせ・次のアクション</p></section>',
  },
  {
    id: "blank",
    label: "白紙",
    html: '<section class="layout-content"></section>',
  },
];

/// 新規スライドの既定レイアウト（「＋」を押しただけの時）。
export const DEFAULT_LAYOUT_ID = "content";

export function layoutHtml(id: string): string {
  const layout =
    SLIDE_LAYOUTS.find((l) => l.id === id) ?? SLIDE_LAYOUTS.find((l) => l.id === DEFAULT_LAYOUT_ID);
  return layout?.html ?? "";
}

/// エディタの「挿入」メニューのブロック（選択位置の直後、無ければレイアウトの末尾に入る）。
export interface InsertBlock {
  id: string;
  label: string;
  html: string;
}

export const INSERT_BLOCKS: readonly InsertBlock[] = [
  { id: "heading", label: "見出し", html: "<h2>見出し</h2>" },
  { id: "subheading", label: "小見出し", html: "<h3>小見出し</h3>" },
  { id: "text", label: "テキスト", html: "<p>テキストを入力</p>" },
  { id: "list", label: "箇条書き", html: "<ul><li>項目 1</li><li>項目 2</li><li>項目 3</li></ul>" },
  { id: "numbered", label: "番号付きリスト", html: "<ol><li>項目 1</li><li>項目 2</li><li>項目 3</li></ol>" },
  { id: "card", label: "カード", html: '<div class="card"><h3>カードの見出し</h3><p>短い説明</p></div>' },
  { id: "stat", label: "数値", html: '<div class="card"><p class="stat-value">100%</p><p class="stat-label">指標の説明</p></div>' },
  {
    id: "columns",
    label: "2 カラム",
    html: '<div class="cols"><div><h3>左</h3><p>内容</p></div><div><h3>右</h3><p>内容</p></div></div>',
  },
  {
    id: "table",
    label: "表",
    html: "<table><thead><tr><th>項目</th><th>値</th></tr></thead><tbody><tr><td>A</td><td>1</td></tr><tr><td>B</td><td>2</td></tr></tbody></table>",
  },
  { id: "quote", label: "引用", html: "<blockquote>引用文</blockquote>" },
  { id: "heading-bar", label: "見出し帯", html: '<p class="heading-bar">見出し帯</p>' },
  { id: "statement", label: "メッセージ文", html: '<p class="statement">結論を一文で言い切る</p>' },
  { id: "chart", label: "縦棒グラフ", html: '<div class="chart"><div class="chart-col dim"><p class="chart-value">40<span class="unit">社</span></p><div class="chart-bar h-40"></div><p class="chart-label">2023年</p></div><div class="chart-col dim"><p class="chart-value">65<span class="unit">社</span></p><div class="chart-bar h-65"></div><p class="chart-label">2024年</p></div><div class="chart-col"><p class="chart-value">100<span class="unit">社</span></p><div class="chart-bar h-100"></div><p class="chart-label">2025年</p></div></div>' },
  { id: "hbars", label: "横棒グラフ", html: '<div class="hbars"><div class="hbar"><p class="hbar-label">項目 A</p><div class="hbar-fill w-100"></div><p class="hbar-value">80<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目 B</p><div class="hbar-fill w-60"></div><p class="hbar-value">48<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目 C</p><div class="hbar-fill w-35"></div><p class="hbar-value">28<span class="unit">%</span></p></div></div>' },
  { id: "gantt", label: "工程表", html: '<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="from-7 span-3">7〜9月</p><p class="from-10 span-3">10〜12月</p></div><div class="gantt-row"><p class="gantt-label">工程 1</p><p class="gantt-bar from-1 span-3">3か月</p></div><div class="gantt-row"><p class="gantt-label">工程 2</p><p class="gantt-bar from-4 span-4">4か月</p></div><div class="gantt-row"><p class="gantt-label">工程 3</p><p class="gantt-bar from-8 span-5">5か月</p></div></div>' },
  { id: "breakdown", label: "内訳表", html: '<table><thead><tr><th>項目</th><th class="num">金額</th></tr></thead><tbody><tr><td>項目 A</td><td class="num">1,000万円</td></tr><tr><td>項目 B</td><td class="num">500万円</td></tr><tr class="total"><td>合計</td><td class="num">1,500万円</td></tr></tbody></table>' },
  { id: "takeaway", label: "結論の帯", html: '<p class="takeaway">このスライドから言えることを 1 文で</p>' },
  { id: "tag", label: "タグ", html: '<p><span class="tag">タグ</span></p>' },
  { id: "divider", label: "区切り線", html: "<hr>" },
];
