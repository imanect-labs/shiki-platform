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
    html: '<section class="layout-message"><p class="eyebrow">MISSION</p><div class="cols"><div class="grow"><p class="statement">伝えたいことを一文で大きく言い切る</p></div><div><p>その一文を支える背景や理由を、ここに2〜3文で書きます。</p><p>具体的な数字や事例があれば添えます。</p></div></div></section>',
  },
  {
    id: "content",
    label: "見出しと箇条書き",
    html: '<section class="layout-content"><h2>結論を1文で言い切る見出し</h2><p class="lead">見出しを補う説明を1〜2文で書きます。読み手が前提をそろえられるよう、背景や対象を添えます。</p><ul><li>伝えたいポイントを1〜2行で書きます</li><li>数値や具体例を添えると説得力が増します</li><li>箇条書きは3〜5点に絞ります</li></ul></section>',
  },
  {
    id: "two-col",
    label: "2 カラム",
    html: '<section class="layout-content"><h2>結論を1文で言い切る見出し</h2><p class="lead">並べる論点の前提を1〜2文で書きます。</p><div class="cols"><div><h3>論点1</h3><p>要点と、それを裏づける数値や具体例を2〜3行で書きます。</p><h3>論点2</h3><p>要点と、それを裏づける数値や具体例を2〜3行で書きます。</p></div><div><h3>論点3</h3><p>要点と、それを裏づける数値や具体例を2〜3行で書きます。</p><h3>論点4</h3><p>要点と、それを裏づける数値や具体例を2〜3行で書きます。</p></div></div></section>',
  },
  {
    id: "cards",
    label: "3 つのカード",
    html: '<section class="layout-content"><h2>結論を1文で言い切る見出し</h2><p class="lead">3つのポイントに共通する前提を1〜2文で書きます。</p><div class="cols"><div class="card"><h3>ポイント1</h3><p>要点を1〜2文で書き、数値や具体例を添えます。</p></div><div class="card"><h3>ポイント2</h3><p>要点を1〜2文で書き、数値や具体例を添えます。</p></div><div class="card"><h3>ポイント3</h3><p>要点を1〜2文で書き、数値や具体例を添えます。</p></div></div></section>',
  },
  {
    id: "pillars",
    label: "見出し帯の 3 段",
    html: '<section class="layout-content"><h2>結論を1文で言い切る見出し</h2><p class="lead">3つの柱に共通する考え方を1〜2文で書きます。</p><div class="cols"><div><p class="heading-bar">柱1</p><p>この柱で取り組むことを1〜2文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div><div><p class="heading-bar">柱2</p><p>この柱で取り組むことを1〜2文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div><div><p class="heading-bar">柱3</p><p>この柱で取り組むことを1〜2文で書きます。</p><ul><li>裏づける数値</li><li>具体的な取り組み</li></ul></div></div><p class="takeaway">3つの柱から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "stats",
    label: "数値",
    html: '<section class="layout-content"><p class="eyebrow">02 成果</p><h2>数字で見る成果を1文で言い切る</h2><p class="lead">数値が何を示しているのかを、ここに1〜2文で説明します。</p><div class="cols"><div class="card"><p class="stat-value">98<span class="unit">%</span></p><p class="stat-label">顧客満足度</p><p>数値の根拠や内訳</p></div><div class="card"><p class="stat-value">3.2<span class="unit">倍</span></p><p class="stat-label">処理速度</p><p>数値の根拠や内訳</p></div><div class="card"><p class="stat-value">120<span class="unit">社</span></p><p class="stat-label">導入企業</p><p>数値の根拠や内訳</p></div></div><p class="takeaway">数字から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "steps",
    label: "ステップ",
    html: '<section class="layout-content"><h2>進め方</h2><div class="steps row"><div class="step"><p class="step-num">1</p><div><h3>調査</h3><p>現状の業務と課題を聞き取り、数字で整理する</p></div></div><div class="step"><p class="step-num">2</p><div><h3>設計</h3><p>解決策の範囲と効果を見積もり、優先順位を決める</p></div></div><div class="step"><p class="step-num">3</p><div><h3>実行</h3><p>1部署で小さく始め、効果を見て広げる</p></div></div></div></section>',
  },
  {
    id: "chart",
    label: "縦棒グラフ",
    html: '<section class="layout-content"><h2>数字の推移を見出しで言い切る</h2><div class="chart"><div class="chart-col dim"><p class="chart-value">40<span class="unit">社</span></p><div class="chart-bar h-40"></div><p class="chart-label">2023年</p></div><div class="chart-col dim"><p class="chart-value">65<span class="unit">社</span></p><div class="chart-bar h-65"></div><p class="chart-label">2024年</p></div><div class="chart-col"><p class="chart-value">100<span class="unit">社</span></p><div class="chart-bar h-100"></div><p class="chart-label">2025年</p></div></div><p class="takeaway">推移から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "line-chart",
    label: "折れ線グラフ",
    html: '<section class="layout-content"><h2>伸び続けている数字を見出しで言い切る</h2><div class="line-chart"><div class="line-col dim"><p class="line-value">120<span class="unit">万人</span></p><div class="line-dot h-26"></div><p class="line-label">2021年</p></div><div class="line-col dim"><p class="line-value">180<span class="unit">万人</span></p><div class="line-dot h-38"></div><p class="line-label">2022年</p></div><div class="line-col dim"><p class="line-value">260<span class="unit">万人</span></p><div class="line-dot h-55"></div><p class="line-label">2023年</p></div><div class="line-col dim"><p class="line-value">330<span class="unit">万人</span></p><div class="line-dot h-70"></div><p class="line-label">2024年</p></div><div class="line-col"><p class="line-value">470<span class="unit">万人</span></p><div class="line-dot h-100"></div><p class="line-label">2025年</p></div></div><p class="takeaway">推移から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "donut",
    label: "構成比",
    html: '<section class="layout-content"><h2>内訳の中でいちばん大きいものを見出しで言い切る</h2><div class="donut"><div class="donut-item"><div class="donut-slice p-42"></div><p class="donut-label">自社</p><p class="donut-value">42<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-42 p-27"></div><p class="donut-label">A社</p><p class="donut-value">27<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-69 p-18"></div><p class="donut-label">B社</p><p class="donut-value">18<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-87 p-13"></div><p class="donut-label">その他</p><p class="donut-value">13<span class="unit">%</span></p></div></div><p class="takeaway">内訳から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "timeline",
    label: "タイムライン",
    html: '<section class="layout-content"><h2>いまどの節目にいるかを見出しで言い切る</h2><div class="timeline"><div class="milestone dim"><p class="milestone-date">2023年</p><h3>β版を公開</h3><p>社内の 3 部署で試験運用を始める</p></div><div class="milestone dim"><p class="milestone-date">2024年</p><h3>正式版</h3><p>全社 1,200 名へ広げる</p></div><div class="milestone"><p class="milestone-date">2025年</p><h3>外部に提供</h3><p>取引先 40 社が使い始める</p></div><div class="milestone plan"><p class="milestone-date">2026年</p><h3>海外へ展開</h3><p>アジアの 3 拠点で提供する</p></div><div class="milestone plan"><p class="milestone-date">2027年</p><h3>年商 50 億円</h3><p>継続率 95% を保って届く</p></div></div><p class="takeaway">節目の並びから言えることを、1文で書きます。</p></section>',
  },
  {
    id: "org",
    label: "体制図",
    html: '<section class="layout-content"><h2>誰が決め、誰が進めるかを見出しで言い切る</h2><div class="org"><div class="org-node"><h3>オーナー</h3><p>最終の判断をする人</p></div><div class="org-node"><h3>責任者</h3><p>日々の進行を担う人</p></div><div class="org-row"><div class="org-node"><h3>チームA</h3><p>担当する範囲</p></div><div class="org-node"><h3>チームB</h3><p>担当する範囲</p></div><div class="org-node"><h3>チームC</h3><p>担当する範囲</p></div></div></div></section>',
  },
  {
    id: "hbars",
    label: "横棒グラフ",
    html: '<section class="layout-content"><h2>項目どうしの差を見出しで言い切る</h2><p class="lead">何を、どの条件で比べたかを1文で書きます。</p><div class="hbars"><div class="hbar"><p class="hbar-label">項目A</p><div class="hbar-fill w-80"></div><p class="hbar-value">80<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目B</p><div class="hbar-fill w-48"></div><p class="hbar-value">48<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目C</p><div class="hbar-fill w-28"></div><p class="hbar-value">28<span class="unit">%</span></p></div></div><p class="takeaway">差から言えることを、1文で書きます。</p></section>',
  },
  {
    id: "gantt",
    label: "工程表",
    html: '<section class="layout-content"><h2>スケジュール</h2><p class="lead">全体の期間と、節目になる時期を1文で書きます。</p><div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="from-7 span-3">7〜9月</p><p class="from-10 span-3">10〜12月</p></div><div class="gantt-row"><p class="gantt-label">工程1</p><p class="gantt-bar from-1 span-3">3カ月</p></div><div class="gantt-row"><p class="gantt-label">工程2</p><p class="gantt-bar from-4 span-4">4カ月</p></div><div class="gantt-row"><p class="gantt-label">工程3</p><p class="gantt-bar from-8 span-5">5カ月</p></div><div class="gantt-row"><p class="gantt-label">期限</p><p class="gantt-mark from-6 span-1">節目 6月末</p><p class="gantt-mark from-12 span-1">完了 12月末</p></div></div><p class="takeaway">進め方の要点を、1文で書きます。</p></section>',
  },
  {
    id: "breakdown",
    label: "内訳表",
    html: '<section class="layout-content"><h2>費用の内訳</h2><p class="lead">何の費用を、どの期間で集計したかを1文で書きます。</p><table><thead><tr><th>項目</th><th class="num">金額</th></tr></thead><tbody><tr><td>項目A</td><td class="num">1,000万円</td></tr><tr><td>項目B</td><td class="num">500万円</td></tr><tr class="total"><td>合計</td><td class="num">1,500万円</td></tr></tbody></table></section>',
  },
  {
    id: "table",
    label: "表",
    html: '<section class="layout-content"><h2>比較</h2><p class="lead">何を、どの観点で比べたかを1文で書きます。</p><table><thead><tr><th>項目</th><th>案A</th><th>案B</th></tr></thead><tbody><tr><td>費用</td><td>低</td><td>中</td></tr><tr><td>期間</td><td>3カ月</td><td>1カ月</td></tr><tr><td>拡張性</td><td>高</td><td>中</td></tr></tbody></table></section>',
  },
  {
    id: "split",
    label: "左右分割",
    html: '<section class="layout-split"><div class="panel"><p class="eyebrow">POINT</p><h2>強調したいメッセージ</h2></div><div><ul><li>根拠や詳細を右側に並べます。数値や具体例があれば添えます</li><li>左の色面が視線を集めます</li><li>結論を先に、理由を後に書きます</li></ul></div></section>',
  },
  {
    id: "photo",
    label: "写真と説明",
    html: '<section class="layout-photo"><div><p class="eyebrow">CASE</p><h2>写真で伝えたいことを1文で</h2><p class="lead">写真に写っているものと、その背景を1〜2文で補います。</p><ul><li>見てほしい点を短く添えます</li><li>数値や日付があれば書きます</li></ul></div><div class="image-slot"></div></section>',
  },
  {
    id: "cover",
    label: "全面写真",
    html: '<section class="layout-cover"><div class="image-slot"></div><div class="cover-text"><h1>写真に重ねる見出し</h1><p class="lead">短い補足を1行で添えます</p></div></section>',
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

/// 画像の枠（`.image-slot`）。空の枠は編集画面にだけ見え、閲覧・発表・書き出しには出ない。
export const IMAGE_SLOT_CLASS = "image-slot";

/// レイアウトの一覧に見せる HTML（空の画像の枠を見本の絵として見せる）。
export function layoutPreviewHtml(layout: SlideLayout): string {
  return layout.html.replaceAll(`class="${IMAGE_SLOT_CLASS}"`, `class="${IMAGE_SLOT_CLASS} sample"`);
}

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
  { id: "list", label: "箇条書き", html: "<ul><li>項目1</li><li>項目2</li><li>項目3</li></ul>" },
  { id: "numbered", label: "番号付きリスト", html: "<ol><li>項目1</li><li>項目2</li><li>項目3</li></ol>" },
  { id: "card", label: "カード", html: '<div class="card"><h3>カードの見出し</h3><p>短い説明</p></div>' },
  { id: "stat", label: "数値", html: '<div class="card"><p class="stat-value">100<span class="unit">%</span></p><p class="stat-label">指標の説明</p></div>' },
  {
    id: "columns",
    label: "2 カラム",
    html: '<div class="cols"><div><h3>左</h3><p>内容</p></div><div><h3>右</h3><p>内容</p></div></div>',
  },
  {
    id: "table",
    label: "表",
    html: '<table><thead><tr><th>項目</th><th class="num">値</th></tr></thead><tbody><tr><td>A</td><td class="num">1</td></tr><tr><td>B</td><td class="num">2</td></tr></tbody></table>',
  },
  { id: "quote", label: "引用", html: "<blockquote>引用文</blockquote>" },
  { id: "heading-bar", label: "見出し帯", html: '<p class="heading-bar">見出し帯</p>' },
  { id: "statement", label: "メッセージ文", html: '<p class="statement">結論を一文で言い切る</p>' },
  { id: "chart", label: "縦棒グラフ", html: '<div class="chart"><div class="chart-col dim"><p class="chart-value">40<span class="unit">社</span></p><div class="chart-bar h-40"></div><p class="chart-label">2023年</p></div><div class="chart-col dim"><p class="chart-value">65<span class="unit">社</span></p><div class="chart-bar h-65"></div><p class="chart-label">2024年</p></div><div class="chart-col"><p class="chart-value">100<span class="unit">社</span></p><div class="chart-bar h-100"></div><p class="chart-label">2025年</p></div></div>' },
  { id: "line-chart", label: "折れ線グラフ", html: '<div class="line-chart"><div class="line-col dim"><p class="line-value">120<span class="unit">万人</span></p><div class="line-dot h-26"></div><p class="line-label">2021年</p></div><div class="line-col dim"><p class="line-value">180<span class="unit">万人</span></p><div class="line-dot h-38"></div><p class="line-label">2022年</p></div><div class="line-col dim"><p class="line-value">260<span class="unit">万人</span></p><div class="line-dot h-55"></div><p class="line-label">2023年</p></div><div class="line-col dim"><p class="line-value">330<span class="unit">万人</span></p><div class="line-dot h-70"></div><p class="line-label">2024年</p></div><div class="line-col"><p class="line-value">470<span class="unit">万人</span></p><div class="line-dot h-100"></div><p class="line-label">2025年</p></div></div>' },
  { id: "donut", label: "構成比", html: '<div class="donut"><div class="donut-item"><div class="donut-slice p-42"></div><p class="donut-label">自社</p><p class="donut-value">42<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-42 p-27"></div><p class="donut-label">A社</p><p class="donut-value">27<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-69 p-18"></div><p class="donut-label">B社</p><p class="donut-value">18<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-87 p-13"></div><p class="donut-label">その他</p><p class="donut-value">13<span class="unit">%</span></p></div></div>' },
  { id: "timeline", label: "タイムライン", html: '<div class="timeline"><div class="milestone dim"><p class="milestone-date">2023年</p><h3>β版を公開</h3><p>社内の 3 部署で試験運用を始める</p></div><div class="milestone dim"><p class="milestone-date">2024年</p><h3>正式版</h3><p>全社 1,200 名へ広げる</p></div><div class="milestone"><p class="milestone-date">2025年</p><h3>外部に提供</h3><p>取引先 40 社が使い始める</p></div><div class="milestone plan"><p class="milestone-date">2026年</p><h3>海外へ展開</h3><p>アジアの 3 拠点で提供する</p></div><div class="milestone plan"><p class="milestone-date">2027年</p><h3>年商 50 億円</h3><p>継続率 95% を保って届く</p></div></div>' },
  { id: "org", label: "体制図", html: '<div class="org"><div class="org-node"><h3>オーナー</h3><p>最終の判断をする人</p></div><div class="org-node"><h3>責任者</h3><p>日々の進行を担う人</p></div><div class="org-row"><div class="org-node"><h3>チームA</h3><p>担当する範囲</p></div><div class="org-node"><h3>チームB</h3><p>担当する範囲</p></div><div class="org-node"><h3>チームC</h3><p>担当する範囲</p></div></div></div>' },
  { id: "hbars", label: "横棒グラフ", html: '<div class="hbars"><div class="hbar"><p class="hbar-label">項目A</p><div class="hbar-fill w-80"></div><p class="hbar-value">80<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目B</p><div class="hbar-fill w-48"></div><p class="hbar-value">48<span class="unit">%</span></p></div><div class="hbar dim"><p class="hbar-label">項目C</p><div class="hbar-fill w-28"></div><p class="hbar-value">28<span class="unit">%</span></p></div></div>' },
  { id: "gantt", label: "工程表", html: '<div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-3">1〜3月</p><p class="from-4 span-3">4〜6月</p><p class="from-7 span-3">7〜9月</p><p class="from-10 span-3">10〜12月</p></div><div class="gantt-row"><p class="gantt-label">工程1</p><p class="gantt-bar from-1 span-3">3カ月</p></div><div class="gantt-row"><p class="gantt-label">工程2</p><p class="gantt-bar from-4 span-4">4カ月</p></div><div class="gantt-row"><p class="gantt-label">工程3</p><p class="gantt-bar from-8 span-5">5カ月</p></div><div class="gantt-row"><p class="gantt-label">期限</p><p class="gantt-mark from-6 span-1">節目 6月末</p><p class="gantt-mark from-12 span-1">完了 12月末</p></div></div>' },
  { id: "breakdown", label: "内訳表", html: '<table><thead><tr><th>項目</th><th class="num">金額</th></tr></thead><tbody><tr><td>項目A</td><td class="num">1,000万円</td></tr><tr><td>項目B</td><td class="num">500万円</td></tr><tr class="total"><td>合計</td><td class="num">1,500万円</td></tr></tbody></table>' },
  { id: "takeaway", label: "結論の帯", html: '<p class="takeaway">このスライドから言えることを1文で</p>' },
  { id: "tag", label: "タグ", html: '<p><span class="tag">タグ</span></p>' },
  { id: "divider", label: "区切り線", html: "<hr>" },
];

/// スライドの HTML がどのレイアウトにあたるか（レイアウトの一覧で、いまのものに印を付ける）。
/// 最上位の section のクラスと、本文に置いた図・部品の種類から決める。どれとも言えなければ null。
export function layoutOf(html: string): string | null {
  const m = /^\s*<section\b[^>]*\bclass\s*=\s*"([^"]*)"/i.exec(html);
  if (!m) return null;
  const section = m[1].split(/\s+/);
  const byClass: Record<string, string> = {
    "layout-title": "title",
    "layout-section": "section",
    "layout-message": "message",
    "layout-split": "split",
    "layout-photo": "photo",
    "layout-cover": "cover",
    "layout-quote": "quote",
    "layout-center": "closing",
  };
  for (const c of section) if (byClass[c]) return byClass[c];
  if (!section.includes("layout-content")) return null;
  const body = html.slice(m[0].length);
  // クラス名の一語として含むか（chart-col の chart のような、語の一部は数えない）。
  const has = (cls: string) => new RegExp(`class\\s*=\\s*"(?:[^"]*\\s)?${cls}(?:\\s[^"]*)?"`, "i").test(body);
  if (has("agenda")) return "agenda";
  if (has("steps")) return "steps";
  if (has("chart")) return "chart";
  if (has("line-chart")) return "line-chart";
  if (has("donut")) return "donut";
  if (has("timeline")) return "timeline";
  if (has("org")) return "org";
  if (has("hbars")) return "hbars";
  if (has("gantt")) return "gantt";
  if (/<table\b/i.test(body)) return has("num") ? "breakdown" : "table";
  if (has("stat-value")) return "stats";
  if (has("heading-bar")) return "pillars";
  if (has("card")) return "cards";
  if (has("cols")) return "two-col";
  if (/<(ul|ol|p|h2)\b/i.test(body)) return "content";
  return /^[^>]*>\s*<\/section>/i.test(body) ? "blank" : null;
}
