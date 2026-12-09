//! スライドのテーマカタログとデザイン指針（Task 11.3・design §4.8.3）。
//!
//! テーマとレイアウト語彙は **閉集合**として持ち、ツール定義（save_slide / slide.edit）の
//! description に「変換可能サブセットの語彙」として焼き込む。テーマの値の正本は
//! `web/src/lib/slides/themes.json` で、ビューア・エディタ・pptx エクスポート（design.ts）と
//! ここが同じファイルを読む。見た目（CSS）は design.ts が持ち、ここはモデルに渡す語彙と
//! プロンプト文字列だけを持つ。指針に載せたクラスが CSS に実在することは下のテストが検査する。

use std::sync::LazyLock;

/// スライドテーマ（閉集合）。`theme_id` はメタデータ（`meta.extra` の `theme_id` キー）に載り、
/// 配色・書体はレンダラがテーマ単位で当てる（モデルは色をインライン style で書かない）。
#[derive(Debug, serde::Deserialize)]
pub struct Theme {
    pub id: String,
    pub name: String,
    /// どんな資料に向くか（モデルがテーマを選ぶ手がかり）。
    pub mood: String,
}

/// テーマカタログの正本（web の描画 CSS と共有する単一定義。配色などの残りの項目はここでは読まない）。
const THEME_CATALOG: &str = include_str!("../../../web/src/lib/slides/themes.json");

/// 利用可能テーマの閉集合（先頭が既定・未知の theme_id は fail-closed で拒否する）。
pub static THEMES: LazyLock<Vec<Theme>> = LazyLock::new(|| {
    // ビルドに同梱した定数なので、壊れていればテスト（下）が落ちる。万一読めなければ空にして
    // すべての theme_id を拒否する（fail-closed）。
    serde_json::from_str(THEME_CATALOG).unwrap_or_else(|e| {
        tracing::error!(error = %e, "スライドのテーマカタログ（themes.json）を読めない");
        Vec::new()
    })
});

/// スライド全体の型（各スライドの最上位 `<section class="…">`）。
pub const LAYOUT_CLASSES: &[(&str, &str)] = &[
    (
        "layout-title",
        "表紙（グラデーションの色面・題と副題は左下）",
    ),
    (
        "layout-section",
        "章扉（グラデーションの色面・右上に章番号）",
    ),
    (
        "layout-content",
        "本文（上に見出し・下に本文。本文はどの部品でも見出しの下から同じ間隔で始まる）",
    ),
    ("layout-split", "左右分割（左 div.panel が色面・右が本文）"),
    ("layout-quote", "引用（大きな blockquote＋.quote-by）"),
    ("layout-center", "締め（色面・すべて中央揃え）"),
    (
        "layout-message",
        "メッセージ（色面・縦中央。cols の左 div.grow に statement、右に補足）",
    ),
];

/// スライド内の部品クラス（レイアウトの中で組み合わせる）。
pub const COMPONENT_CLASSES: &[(&str, &str)] = &[
    (
        "eyebrow",
        "見出し上の小さなラベル（1 スライドに 1 つ・例 現状。目次があれば 01 現状と課題）",
    ),
    ("section-num", "章扉の大きな章番号（例 01）"),
    (
        "agenda",
        "目次（ol。各 li の先頭に span.agenda-num を置き、続けて章名を書く）",
    ),
    ("agenda-num", "目次の番号（01・02…）"),
    ("statement", "結論やミッションを言い切る大きな一文"),
    (
        "heading-bar",
        "段・カードの先頭に置く色帯の見出し（p・並列の柱や事業を並べるとき）",
    ),
    (
        "takeaway",
        "本文スライドの結論の帯（p・1 文。section の最後に置き、本文の直後に続く）",
    ),
    (
        "lead",
        "リード文（表紙・章扉の副題。本文スライドでは h2 の直後に置く 1〜2 文の説明）",
    ),
    ("accent-bar", "見出し上の短いアクセント線（空の div）"),
    ("cols", "子要素を等幅の横並びに（2〜4 列）"),
    ("card", "淡い地の角丸カード"),
    ("card-accent", "色面のカード（1 枚だけ強調したいとき）"),
    ("stat-value", "大きな数値（card の中）"),
    (
        "unit",
        "数値の単位（stat-value の中の span・例 98<span class=\"unit\">%</span>）",
    ),
    (
        "stat-label",
        "何の数値か（数値の上の札・12 字以内の名詞。内訳や根拠は stat-label の後ろの p に書く）",
    ),
    ("steps", "手順の縦並び（row を併記すると横並び）"),
    ("step", "手順 1 つ（p.step-num と div の組）"),
    ("step-num", "丸数字"),
    ("tag", "小さなラベル（span）"),
    ("quote-by", "引用の発言者"),
    ("footnote", "スライド下端の出典・注記"),
    (
        "accent",
        "文字をアクセント色に（社・案を比べる表の本文の tr に付けると、当社・推す案の行として行全体を淡い地と太字で強調する。表に 1 行だけ）",
    ),
    ("muted", "文字を補助色に"),
    ("small", "小さい文字"),
    ("center", "中央揃え"),
    ("grow", "cols の中でこの段を広く取る"),
    (
        "chart",
        "縦棒グラフ（推移・4〜8 列）。div.chart-col を並べる",
    ),
    (
        "chart-col",
        "縦棒の 1 列（p.chart-value・div.chart-bar・p.chart-label の順）",
    ),
    (
        "chart-target",
        "縦棒の目標の横線（本文の直下の div.chart の中の最初の子に 1 つだけ・chart の外には置かない・h-N で高さ・字は「目標 6.0万」のように短く）",
    ),
    ("chart-value", "棒の上の数値（unit 可）"),
    ("chart-bar", "縦棒（h-N で高さ）"),
    ("chart-label", "棒の下のラベル（年度など）"),
    (
        "line-chart",
        "折れ線グラフ（伸び・減りの続く推移・5〜8 点）。div.line-col を並べる",
    ),
    (
        "line-col",
        "折れ線の 1 点（p.line-value・div.line-dot・p.line-label の順）",
    ),
    ("line-value", "点の上の数値（unit 可）"),
    ("line-dot", "折れ線の点（h-N で高さ。隣の点と線で結ばれる）"),
    ("line-label", "点の下のラベル（年度・月など）"),
    (
        "hbars",
        "横棒グラフ（項目の比較・3〜6 行）。div.hbar を並べる",
    ),
    (
        "hbar",
        "横棒の 1 行（p.hbar-label・div.hbar-fill・p.hbar-value の順）",
    ),
    ("hbar-label", "横棒の項目名"),
    ("hbar-fill", "横棒（w-N で長さ）"),
    ("hbar-value", "横棒の数値（unit 可）"),
    (
        "donut",
        "構成比のドーナツ（内訳・シェア・2〜6 項目で合計 100%）。左に輪、右に凡例。div.donut-item を並べる",
    ),
    (
        "donut-item",
        "構成比の 1 項目（div.donut-slice・p.donut-label・p.donut-value の順）",
    ),
    (
        "donut-slice",
        "輪の片（p-N で割合、at-N で始まりの位置。中は空）",
    ),
    ("donut-label", "凡例の項目名"),
    ("donut-value", "凡例の数値（unit 可・ふつうは %）"),
    (
        "timeline",
        "タイムライン（沿革・ロードマップの節目・3〜6 個を時の順に左から）。div.milestone を並べる",
    ),
    (
        "milestone",
        "タイムラインの 1 つの節目（p.milestone-date・h3・p の順。p は 1 文）",
    ),
    ("milestone-date", "節目の時期（年・年月・四半期など 8 字以内）"),
    (
        "plan",
        "milestone に付けてこれからの予定を示す（点が白抜き、そこへ向かう線が破線になる。すべてが plan なら時期と点を差し色、線を実線で描く）",
    ),
    (
        "dim",
        "chart-col・line-col・hbar・donut-item・milestone・gantt-bar に付けて強調しない（比較の基準・過去の値・その他の内訳・済んだ節目。折れ線では点が白抜き、構成比では片が灰色の濃淡になる）",
    ),
    (
        "gantt",
        "工程表（期間を 12 列までに割った列に棒を置く。最も右で終わるセルが右端になる）。div.gantt-row を並べる",
    ),
    ("gantt-row", "工程表の 1 行（p.gantt-label と p.gantt-bar）"),
    (
        "gantt-scale",
        "gantt-row に併記する目盛りの行（空の p.gantt-label と、from/span 付きの p で時期。4〜6月・Q1 など）",
    ),
    ("gantt-label", "工程名"),
    (
        "gantt-bar",
        "工程の棒（from-N・span-N で位置と長さ。中は期間など 8 字以内）",
    ),
    ("num", "表の数値の列（th・td に付けて右揃え）"),
    ("total", "表の合計行（tr に付ける）"),
];

/// 値を刻んだクラスの族（接頭辞・最大値・説明）。棒の長さや工程の位置を style を使わずに渡す。
pub const SCALE_CLASSES: &[(&str, u32, u32, &str)] = &[
    (
        "h-",
        1,
        100,
        "chart-bar・chart-target の高さ・line-dot の高さ（最大値を 100 とした割合を 1 刻み: h-1〜h-100。chart-target があれば棒と目標のうち大きい方を 100 にする）",
    ),
    (
        "w-",
        1,
        100,
        "hbar-fill の長さ（最大値を 100 とした割合を 1 刻み: w-1〜w-100）",
    ),
    (
        "p-",
        1,
        100,
        "donut-slice の割合（1 刻みで、全項目の合計をちょうど 100 にする: p-1〜p-100）",
    ),
    (
        "at-",
        1,
        99,
        "donut-slice の始まりの位置（前の項目の p の合計。最初の項目には付けない: at-1〜at-99）",
    ),
    ("from-", 1, 12, "gantt の開始列（from-1〜from-12）"),
    ("span-", 1, 12, "gantt の長さ（span-1〜span-12・既定 1）"),
];

/// クラスが値の族に入るか（接頭辞の後が刻みに合う数で、範囲に収まる）。見本の検査に使う。
#[cfg(test)]
fn is_scale_class(class: &str) -> bool {
    SCALE_CLASSES.iter().any(|(prefix, step, max, _)| {
        class
            .strip_prefix(prefix)
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n >= *step && n <= *max && n % step == 0)
    })
}

/// id がカタログにあるか（閉集合の照合・fail-closed）。
pub fn is_known_theme(id: &str) -> bool {
    THEMES.iter().any(|t| t.id == id)
}

/// 型の見本（クラス語彙だけで組んだ HTML）。モデルはこれを写して中身を差し替える。
const EXAMPLES: &[(&str, &str)] = &[
    (
        "表紙",
        r#"<section class="layout-title"><div class="accent-bar"></div><h1>2027年度 事業計画</h1><p class="lead">AIで現場の意思決定を10倍速くする<br>経営企画部 / 2026年12月</p></section>"#,
    ),
    (
        "章扉",
        r#"<section class="layout-section"><p class="section-num">01</p><h1>現状と課題</h1><p class="lead">なぜいま変える必要があるのか</p></section>"#,
    ),
    (
        "目次",
        r#"<section class="layout-content"><h2>目次</h2><ol class="agenda"><li><span class="agenda-num">01</span>現状と課題</li><li><span class="agenda-num">02</span>解決の方針</li><li><span class="agenda-num">03</span>進め方</li></ol></section>"#,
    ),
    (
        "メッセージ",
        r#"<section class="layout-message"><p class="eyebrow">MISSION</p><div class="cols"><div class="grow"><p class="statement">すべての判断を、根拠のあるものにする。</p></div><div><p>判断に必要な情報が散らばり、集めるだけで時間が過ぎている。</p><p>情報を一か所に集め、同じ根拠で素早く決められる状態をつくる。</p></div></div></section>"#,
    ),
    (
        "見出し帯の段",
        r#"<section class="layout-content"><p class="eyebrow">02 解決の方針</p><h2>3つの柱で業務を支える</h2><p class="lead">いまの業務システムは置き換えず、その上に重ねて使います。左から順に、1年かけて整えます。</p><div class="cols"><div><p class="heading-bar">集める</p><p>部署ごとの文書とデータを一か所に集め、同じ検索で探せるようにします。</p><ul><li>対象は12システム</li><li>探す時間を1日40分短縮</li></ul></div><div><p class="heading-bar">任せる</p><p>集計や転記のような定型の作業をAIに任せ、担当者は確認だけにします。</p><ul><li>月次の集計を自動化</li><li>転記の誤りをゼロに</li></ul></div><div><p class="heading-bar">決める</p><p>根拠の資料を揃えて論点を整理し、会議では決めることに時間を使います。</p><ul><li>資料の準備を半日から1時間へ</li><li>会議の回数を3割削減</li></ul></div></div><p class="takeaway">集めて任せた分だけ、人は決めることに時間を使える。</p></section>"#,
    ),
    (
        "小見出しと説明",
        r#"<section class="layout-content"><p class="eyebrow">01 現状と課題</p><h2>判断の遅れは、3つの分断から生まれている</h2><p class="lead">現場への聞き取り（42名）から、意思決定が遅れる原因を整理しました。いずれも個人の努力では解消できない仕組みの問題です。</p><div class="cols"><div><h3>情報の分断</h3><p>資料が部署ごとのフォルダに散らばり、最新版を探すだけで1日1.5時間を使っています。</p></div><div><h3>数字の分断</h3><p>同じ指標でも部署ごとに定義が違い、会議の冒頭が数字のすり合わせで終わります。</p></div><div><h3>経緯の分断</h3><p>過去の判断の理由が残っておらず、担当が替わるたびに同じ議論を繰り返しています。</p></div></div><p class="takeaway">情報を集めて残す役割を決め、個人の記憶に頼らない仕組みにする。</p></section>"#,
    ),
    (
        "箇条書き",
        r#"<section class="layout-content"><h2>探す時間が1日1.5時間ある</h2><ul><li>情報が部署ごとに散らばっている</li><li>数字が揃うまで平均3営業日</li></ul><p class="footnote">出典: 社内調査（2026年10月）</p></section>"#,
    ),
    (
        "数値",
        r#"<section class="layout-content"><p class="eyebrow">今期の成果</p><h2>満足度を保ったまま処理を3倍速くした</h2><p class="lead">問い合わせの一次回答をAIに任せ、担当者は判断の要る案件に集中できるようになった。</p><div class="cols"><div class="card"><p class="stat-value">98<span class="unit">%</span></p><p class="stat-label">顧客満足度</p><p>年2回の調査・回答1,200件</p></div><div class="card"><p class="stat-value">3.2<span class="unit">倍</span></p><p class="stat-label">処理速度</p><p>前年比・1件あたりの平均</p></div></div><p class="takeaway">次期はAIの一次回答を全窓口に広げる。</p></section>"#,
    ),
    (
        "ステップ",
        r#"<section class="layout-content"><h2>進め方</h2><div class="steps row"><div class="step"><p class="step-num">1</p><div><h3>可視化</h3><p>情報を一か所に集める</p></div></div><div class="step"><p class="step-num">2</p><div><h3>自動化</h3><p>定型業務をAIに任せる</p></div></div></div></section>"#,
    ),
    (
        "縦棒",
        r#"<section class="layout-content"><h2>導入社数は3年で2.4倍に</h2><div class="chart"><div class="chart-col dim"><p class="chart-value">750<span class="unit">社</span></p><div class="chart-bar h-42"></div><p class="chart-label">2023年度</p></div><div class="chart-col dim"><p class="chart-value">1,200<span class="unit">社</span></p><div class="chart-bar h-67"></div><p class="chart-label">2024年度</p></div><div class="chart-col"><p class="chart-value">1,800<span class="unit">社</span></p><div class="chart-bar h-100"></div><p class="chart-label">2025年度</p></div></div><p class="takeaway">紹介経由の導入が増え、営業の人数を増やさずに伸びている。</p></section>"#,
    ),
    (
        "折れ線",
        r#"<section class="layout-content"><h2>利用者は5年で4倍、伸びは鈍っていない</h2><div class="line-chart"><div class="line-col dim"><p class="line-value">3.2<span class="unit">万人</span></p><div class="line-dot h-26"></div><p class="line-label">2021年</p></div><div class="line-col dim"><p class="line-value">5.1<span class="unit">万人</span></p><div class="line-dot h-41"></div><p class="line-label">2022年</p></div><div class="line-col dim"><p class="line-value">7.4<span class="unit">万人</span></p><div class="line-dot h-60"></div><p class="line-label">2023年</p></div><div class="line-col dim"><p class="line-value">9.8<span class="unit">万人</span></p><div class="line-dot h-79"></div><p class="line-label">2024年</p></div><div class="line-col"><p class="line-value">12.4<span class="unit">万人</span></p><div class="line-dot h-100"></div><p class="line-label">2025年</p></div></div><p class="takeaway">口コミ経由の登録が毎年増え、広告費を抑えたまま伸びている。</p></section>"#,
    ),
    (
        "構成比",
        r#"<section class="layout-content"><h2>売上の半分近くを法人向けが占める</h2><div class="donut"><div class="donut-item"><div class="donut-slice p-48"></div><p class="donut-label">法人向け</p><p class="donut-value">48<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-48 p-31"></div><p class="donut-label">個人向け</p><p class="donut-value">31<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-79 p-14"></div><p class="donut-label">保守・サポート</p><p class="donut-value">14<span class="unit">%</span></p></div><div class="donut-item dim"><div class="donut-slice at-93 p-7"></div><p class="donut-label">その他</p><p class="donut-value">7<span class="unit">%</span></p></div></div><p class="takeaway">法人の更新率を守ることが、来期の売上を最も左右する。</p></section>"#,
    ),
    (
        "タイムライン",
        r#"<section class="layout-content"><h2>4年で全国へ。次は海外の拠点に広げる</h2><div class="timeline"><div class="milestone dim"><p class="milestone-date">2022年</p><h3>創業</h3><p>3名で受託開発から始める</p></div><div class="milestone dim"><p class="milestone-date">2023年</p><h3>自社製品を公開</h3><p>最初の顧客 12 社と契約</p></div><div class="milestone"><p class="milestone-date">2025年</p><h3>全国に展開</h3><p>8 拠点で 300 社が利用</p></div><div class="milestone plan"><p class="milestone-date">2026年</p><h3>海外へ</h3><p>シンガポールに拠点を置く</p></div></div><p class="takeaway">国内で固めた導入手順を、そのまま海外の拠点に持ち込む。</p></section>"#,
    ),
    (
        "工程表",
        r#"<section class="layout-content"><h2>6カ月で全拠点へ広げる</h2><div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-1">4月</p><p class="from-2 span-1">5月</p><p class="from-3 span-1">6月</p><p class="from-4 span-1">7月</p><p class="from-5 span-1">8月</p><p class="from-6 span-1">9月</p></div><div class="gantt-row"><p class="gantt-label">設計</p><p class="gantt-bar from-1 span-2">4〜5月</p></div><div class="gantt-row"><p class="gantt-label">試行</p><p class="gantt-bar from-3 span-2">6〜7月</p></div><div class="gantt-row"><p class="gantt-label">展開</p><p class="gantt-bar from-5 span-2">8〜9月</p></div></div></section>"#,
    ),
    (
        "内訳表",
        r#"<section class="layout-content"><h2>初期3,000万円を2年で回収する</h2><table><thead><tr><th>項目</th><th class="num">金額（年）</th></tr></thead><tbody><tr><td>削減効果</td><td class="num">2,000万円</td></tr><tr><td>運用費</td><td class="num">▲500万円</td></tr><tr class="total"><td>純効果</td><td class="num">1,500万円</td></tr></tbody></table></section>"#,
    ),
    (
        "左右分割",
        r#"<section class="layout-split"><div class="panel"><p class="eyebrow">結論</p><h2>案Bで全社展開</h2></div><div><ul><li>初期費用を75%抑える</li><li>立ち上げが6カ月早い</li></ul></div></section>"#,
    ),
];

/// テーマ一覧＋レイアウト語彙＋見栄えの指針のプロンプト断片（ツール description に焼き込む）。
///
/// design §4.8.3「テーマカタログとレイアウトパターンを閉集合で持ち、ツール定義に
/// 変換可能サブセットの語彙として焼き込む」の実装。1280×720 の 16:9 キャンバス・
/// 基本要素サブセット（pptx エクスポート可能な範囲）へモデルを誘導する。
pub fn design_guidance() -> &'static str {
    static GUIDANCE: LazyLock<String> = LazyLock::new(|| {
        use std::fmt::Write as _;
        let mut s = String::from(
            "【スライド HTML の書き方】1280×720（16:9）キャンバス。各スライドの html は最上位を 1 つの \
             <section class=\"layout-…\"> にし、中は h1/h2/h3/p/ul/ol/li/table/blockquote/div/span/\
             strong/br だけで組む（script 等は自動除去される）。配色・書体・文字サイズ・余白はテーマが\
             当てるので **style 属性で色やフォントサイズを書かない**（テーマを切り替えても崩れず、\
             pptx でもそのまま再現される）。見た目は次のクラスだけで作る。レイアウト: ",
        );
        for (i, (class, desc)) in LAYOUT_CLASSES.iter().enumerate() {
            if i > 0 {
                s.push_str(" / ");
            }
            let _ = write!(s, "{class}（{desc}）");
        }
        s.push_str("。部品: ");
        for (i, (class, desc)) in COMPONENT_CLASSES.iter().enumerate() {
            if i > 0 {
                s.push_str(" / ");
            }
            let _ = write!(s, "{class}（{desc}）");
        }
        s.push_str("。値のクラス: ");
        for (i, (_, _, _, desc)) in SCALE_CLASSES.iter().enumerate() {
            if i > 0 {
                s.push_str(" / ");
            }
            s.push_str(desc);
        }
        s.push_str("。見本: ");
        for (i, (label, html)) in EXAMPLES.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            let _ = write!(s, "[{label}] {html}");
        }
        s.push_str(
            " 【構成の指針】表紙（layout-title）で始め、lead に提出先・作成者・日付のうち分かっているものを書く（分からないものは書かず、「未記入」「〇〇」のような埋め草を置かない）。提案・比較・稟議の資料で 8 枚以上になるなら、表紙の次（目次より前）に要旨のスライドを 1 枚置き、この 1 枚で判断の骨子が分かるようにする（eyebrow は「要旨」）。h2 に推す案を言い切り、lead に一番の理由か前提を 1〜2 文で書き（下のカードの数値を繰り返さない）、本文には判断を最も左右する数値（効果・費用・回収・リスクの大きさ）の数値のカードを 2〜3 枚か、cols の 3 段（h3 と p）で要点 3 つを置く（要旨のカードに置いた数値は、後の本文で同じ形のカードにせず、内訳や推移を図・表で示す）。takeaway には、(7) のスライドと同じ範囲で決めてほしいことを 1 文で書く（未検証の事項があるなら検証段階の承認にする。h2 の案名は繰り返してよい）。本文スライド（表紙・要旨・目次・章扉・締めを除く）が 12 枚以上あり、3 つ以上の章に分けられるなら（目次と章扉を含めて 18〜19 枚以上になる）、次に目次（agenda）を置く。目次に書いた各章の最初には \
             layout-section を必ず 1 枚置き（section-num と h1 は目次の番号・章名と同じにする）。\
             依頼に挙がった項目はすべて本文スライドで扱う。表紙・要旨・目次・章扉・締めも枚数に数え、本文が足りなくなるなら章の数を減らす\
             （1 章に本文を 2 枚以上入れる）。目次を置く条件に当たらないなら、目次も章扉も置かずに本文へ進み、話のまとまりは eyebrow に番号を付けない短い語で示す\
             （同じまとまりの本文スライドには同じ語を付ける。例「現状」「打ち手」。15 枚前後までのデッキでは、目次と章扉は本文に使えた 3〜4 枚を費やして、eyebrow で足りる構成を告げるだけになる）。最後は layout-center で締める（章扉と締めは色面になり、デッキの緩急をつくる）。\
             ミッションや結論は statement で大きく言い切り、並列の柱や事業は heading-bar の段で並べる。\
             statement は 1 文にする（layout-center では必ず 1 文。layout-message で 2 文に分けるときだけ文の間に <br> を入れる。入れないと、表示側が行の長さをそろえるため文の途中で折り返す）。\
             本文スライドは読むだけで伝わる資料にする: 見出しの直後に lead で 1〜2 文（40〜90 字）の説明を置き（見出しの言い換えや、下に並べる部品の要約にしない。見出しの根拠・前提・範囲など、本文に無いことを書く）、\
             並べる段・カードにも要点の 1 文と、それを裏づける数値か具体例を書く（見出しと単語だけのスライドにしない）。\
             並列の論点は cols の各段に h3 と 2〜3 行の p を 1〜2 組ずつ置く（2 列×2 組まで）。どの段も同じ組（h3 と p の組）の数にし（論点が 2 つなら 2 列×1 組、3 つなら 3 列×1 組、4 つなら 2 列×2 組。5 つ以上ならスライドを分けるか table にする）、1 つの段だけ組を少なくしない（少ない段の下が空き、空の箱に見える）。論点の数をそろえるためだけに、まとめや補足の組を足さない。1 つの cols の中で、数値のカード（card・card-accent）の段と h3・p の段を混ぜない（カードの横に説明の段を足したくなったら、その中身は lead か各カードの stat-label の後ろの p に書く）。layout-split の本文で箇条の前にまとまりの名前（「承認事項」など）を置くときは p ではなく h3 にする。手順（steps）の各段の p も 1〜2 文で何をするかと目安の期間を書く。手順（steps）は前の段が終わってから次に進む、順序に意味のある段階だけに使い、並行して進む施策（研修・訓練など）は cols か heading-bar の段で並べる（時期があれば gantt にする）。\
             カード・heading-bar の段・数値・グラフ・手順を並べた本文スライドは、最後に takeaway を 1 つ置き、並べたものから言える示唆か次の行動を\
             1 文（40 字以内）で書く（見出しの言葉や数値を繰り返さない。下半分が空いたスライドにしない）。\
             目次を置いたときは、本文スライドの eyebrow に目次の番号と章名をそのまま書く（例 01 現状と課題）と、いまどこにいるかが伝わる。本文は同じ型を 3 枚以上続けず、数値は stat-value、手順は steps、\
             比較は table か cols、結論は layout-split で見せる。ただし複数の社・製品・案を同じ観点（価格・強みなど）で比べるときは、cols ではなく 1 行に 1 社（1 案）、列に観点を置いた table にし（1 つの列には 1 つの観点だけを書く。「言語・機能」のように 2 つをまとめた列では、行ごとに違う観点の値が入り見比べられない。金額の列は見出しに数える単位（1工場・月あたりなど）を書く。観点が 5 列を超えるなら観点を絞るか表を分ける）、\
             当社か推す案の 1 行だけ tr に accent を付ける（社や案ごとに cols の段や小見出しを分けると、同じ観点どうしを見比べられない）。tr の accent はこうした社や案を比べる表（社別の実績で当社の行を示す表を含む）だけに使う。実績や内訳の表（地域別・商品別・費目別など）では、どの行にも accent を付けず、td や strong でも行を強調しない。取り上げる行は見出しか takeaway で名指しする（強調は良い行に付きがちで、見出しが取り上げる行から目がそれる）。数値の推移（年度・月）は chart の縦棒（期ごとの量を比べる。依頼にその量の目標や計画の値があれば、本文の直下の chart の中の最初の子（chart-col より前）に p.chart-target を 1 つ置いて線で示す（<div class=\"chart\"><p class=\"chart-target h-80\">目標 6.0万</p><div class=\"chart-col\">…。chart の外に置くと線にならない。cols の中の chart には置かない））、5 期以上の伸び・減りの流れを見せるなら line-chart の折れ線、項目どうしの比較は hbars の横棒（0 から測った同じ単位の量を項目ごとに 1 つ並べるだけなら、項目と数値の 2 列の表にせず hbars にする。表にすると項目と右端の数値が離れて読みにくい。total の行のある内訳・増減率や ▲ を含む値は table のまま）、\
             全体に占める内訳・シェア（合計が 100% になる 2〜6 項目）は donut の構成比、沿革やロードマップの節目（3〜6 個）は timeline、\
             期間の長さや重なりがあるスケジュールは gantt（並行して進む施策の年間の実施時期も、施策を 1 行ずつ並べて gantt にする）、費用や効果の内訳は table（数値の列に num・最後に total の行）で図にする。\
             h-/w- は最大値を 100 とした割合を整数に丸める（例 1,250 ÷ 1,800 = 0.694… → h-69）。数値そのものは chart-value・line-value・hbar-value・donut-value に書き、\
             timeline は済んだ節目に dim、いまの節目は印なし（点が大きくなる）、これからの節目に plan を付ける。まだ始まっていない予定だけを並べるときは、すべてに plan を付ける（時期と点が差し色、線が実線になる）。\
             milestone-date には時期（年・年月・四半期）を書く。時期の無い段階（準備・試行・判断など）は timeline にせず steps.row で並べる。\
             donut は各項目の割合を p-N（1 刻み・合計ちょうど 100）、2 項目目からは前の項目の p の合計を at-N に書く（例 p-42 / at-42 p-27 / at-69 p-18 / at-87 p-13）。\
             棒と折れ線の点（h-/w-）で表すのは 0 から測った量（件数・金額・人数・時間・割合など）だけにし、1 つのグラフの値は同じ単位でそろえる（単位の違う値は表で示す）。\
             値が 0 の項目には h-/w- を付けられない（付けないと半分の長さに描かれる）ので 0 を含む系列は表にし、丸めて 0 になる小さな値は h-1・w-1 にする。\
             項目ごとの増減（前年比・増減率）を見せるときは table にし、前期・今期の量が分かれば増減率の列の前に並べる（数値の列は th・td に num）。計画に対する実績を見せる表も、計画と実績の量が分かれば、計画・実績・差（実績−計画）の列を計画比（達成率）の列の前に並べる（列が 5 を超えるなら差の列を省く）。\
             gantt は期間全体を 12 列以内に割り振り（半年なら 1カ月 = 1 列で 6 列、1 年なら 1カ月 = 1 列、3 年なら 1 四半期 = 1 列）、目盛りの行（gantt-scale）も同じ from/span で期間の終わりまで埋める（最も右で終わるセルが図の右端になる）。目盛りには時期（4〜6月・Q1。開始時期が決まっていなければ 1〜3カ月目）を短く書き、工程や段階の名前は書かない（工程名は gantt-label に書く）。どの棒も始まりと終わりを目盛りのセルの区切りにそろえる（11月に始まる棒があるなら、目盛りを 10〜12月のようにまとめず 10月・11月・12月と 1 列ずつ書く。そうすると 12 列を超えるなら目盛りはまとめたままにし、棒の時期は棒の字に書く）。total の行は表の最後に置き、その下に行を足さない（回収期間などは見出しか takeaway で言う）。内訳は合計を含めて 6 行以内にまとめる。1 スライド 1 メッセージ・見出しは\
             結論を 1 文・30 字以内で書く。箇条書きは 5 点以内・各 1〜2 行、カードは 2〜4 枚、表は 6 行×5 列\
             以内で 1 列目を行の見出し（項目名）にする。1 列目（行の見出し）を除き、金額・比率・件数・期間のように数値を並べた列は、見出しの th と各行の td のすべてに num を付ける（1 列でも付け忘れると、その列だけ左に寄り、隣の数値の列から離れて読みにくい）。【分量】スライドは 1280×720 で、はみ出した分は切れる。\
             見出しと lead の下に置く部品の段は 1 つにする（カードの行の下に見出し帯の段や表を重ねない。載り切らなければスライドを分ける）。\
             stat-value は数字と unit だけ（「約」「最大」などは stat-label へ）で、数字は 4 桁以内に収まる単位を選ぶ。数値のカードには、成果・規模・費用・比率など、聞き手が比べたり判断に使ったりする量を置く。h2 や lead が変化の量（〜時間減った・〜%伸びた）を主張するときは、その主張を示すカードの数値も変化の量（減った時間・伸び率）にし、stat-label に減った・伸びたことを書き（例 停止時間の削減）、前後の値は後ろの p に書く（h2 が「停止時間を25時間減らした」のにカードが今の値の17時間では、どの数を読めばよいか迷う）。変化を主張していない量（満足度など）のカードは、今の値のままにする。開催の頻度・所要時間のような実施の条件や、同じスライドの数値を掛け合わせただけの数（例 30分×2回 = 60分）はカードにせず、lead か段の p に書く。数値のカードの stat-label の後ろの p には、比べる基準（前年比・目標・業界の水準）か前後の値（42→17時間）、内訳・期間を書き、stat-label の言い換えや定義は書かない（書くことが無ければ p を置かない）。\
             unit は 2 字以内にし（拠点・カ月のような 2 字の単位は略さずそのまま書く）、「/年」のような期間は stat-label に書く。unit は stat-label の量に合わせる（平均年齢なら 歳・在籍年数なら 年・拠点数なら 拠点）。stat-value には必ず unit を付ける（件・社・名・% など）。金額の unit は円まで書く（億円・万円。「12億」「18万」で止めない。chart-value・line-value・hbar-value でも同じ）。\
             合計・差・倍率・回収期間など数値どうしの関係を書くときは、書く前に検算して本文の数値と合わせる。金額の単位は 1 つのデッキで万円・億円のどちらかにそろえ、「百」「千」だけの単位は使わない。\
             「仮置き」「TBD」のような作業用の言葉はスライドに書かない。\
             3 列のカードと heading-bar の段は 1 行 18 字ほど・4 列は 13 字ほどで、要点を 2 文（60〜90 字）と、それを裏づける数値か具体例を箇条書き 2 点で書く（全体で 5〜7 行・段の高さを揃える）。\
             文の途中に <br> を入れない（折り返しは幅に合わせて自動で決まる。statement の 2 文の間は除く）。\
             数字・英字と日本語のあいだに空白を入れない（3カ月・1.5時間・42名・案Bのように詰めて書く。間隔は表示側で自動で入り、空白があると数字と単位が行末で泣き別れる）。期間は「カ月」と書く。目次のスライドの見出しは「目次」にする。layout-center の言い切りは 1 文だけにする。\
             出典は footnote に 1 行で書く。ページ番号と全スライド共通のフッター（社名・資料名）はデッキの枠として\
             表紙以外に自動で付くので、スライドの HTML には書かない。話す内容はスピーカーノート（notes）に書き、スライドには\
             詰め込まない。\
             【書き終えたら確かめる】(1) 見出し・本文の数値と期間を検算する。「N 年で」は始点と終点の年度の差（2022 年度→2026 年度は 4 年）、\
             「N 年連続の増加」は前年より増えた回数で数える（2022〜2026 年度の 5 期がすべて前年より多くても 4 年連続。5 期のデータで「5 年連続」とは書かない）。要旨・決めてほしいことのスライドに再掲した数値は、本文のどの案・どの行の値かを確かめる（推す案のカードに別の案の値を置かない）。\
             (2) スライドには聞き手に伝える中身だけを書く。依頼のされ方や、資料・数値の出どころ・不足・確からしさに触れる文（「ご提示の」「提示数値から」「〜は未提示のため」\
             「〜は確認できていないため」「〜が未確認のため断定しない」「〜は比較用の類型」「目標値は実績を見て確定する」「〜の定義は明確化する」「本資料では〜を記載」）はスライドに書かず、\
             伝える必要があればスピーカーノート（notes）に書く。\
             (3) 仮定・架空・未確定といった断り書きは毎枚に書かず、必要なら最後のスライドの footnote に 1 回だけ書く。\
             ただし、聞き手の判断（承認するか・予算・可否）を左右する未確認・未検証の事項は (2)(3) の例外とし、(7) の決めてほしいことのスライドの本文に\
             短く書く（notes は PDF や印刷に出ないので、資料だけを読む人には判断の条件が消える）。\
             (4) 負の値・増減率（+18%・▲6%）・文字で書く値（横ばい・未定）を含む系列は棒・折れ線・構成比にせず table で示す（棒の長さは 0 から測った量しか表せず、減った項目も伸びて見える）。\
             (5) 見出しや lead で「3 つの〜」「移行・統制・定着」のように数や項目を挙げたら、本文の段・行・項目をその数と名前でそろえる（挙げたのに本文に無い項目を残さない）。\
             (6) 表のセルは比べる中身（数値・有無・特徴）で埋める。「確認」「見積取得」「評価」のような、これからする作業の名前を並べた表にしない\
             （比べる中身がまだ無ければ、表にせず、評価の観点と確かめ方を cols で示す。確かめる順序があれば steps にする）。\
             (7) 提案・比較・稟議の資料は、推奨する案を 1 つ選んで理由とともに本文で示し、締めの直前の本文スライドに、聞き手に決めてほしいこと\
             （承認・予算の枠・期限など）を書く。判断を左右する事項が未検証なら、その事項を挙げたうえで、導入や本番の承認ではなく、\
             それを確かめる段階の承認（検証の承認など）を求める。決めてほしいことの各項目は、この場で可否を言える形（何を・いつから。規模や予算は分かっているものだけ書き、分からない数値や会議の名前を作らない）にする。「〜を確認して正式決定する」のように決めるのを先へ送るだけの項目は並べず、確かめてから決める事項は、確かめる作業（期限つき）の承認として書く。依頼に金額のある投資や契約は、この場で承認を求める段階の対象と金額を項目に書く（例 新基幹システムの導入契約の締結と初期費用3.2億円の予算化。「費用を精査して契約に進む」のような書き方にしない。未検証の事項があって確かめる段階の承認を求めるなら、その段階の対象と金額を書き、本契約の金額は判断の前提として添える）。\
             (8) 同じ施策の説明を、言い回しだけ変えて複数のスライドに書かない。全体像と施策ごとのスライドを分けるなら、施策ごとのスライドには全体像に無い中身（担当・時期・費用・効果の根拠など）を書く（要旨・結論・決めてほしいことのスライドで要点の数値を再掲し、内訳の表の total に全体像の合計を書くのはよい）。同じ行と列（案と費目など）の表を 2 枚のスライドに置かない（案ごとの費用を比べる表は 1 枚にまとめ、ほかのスライドでは要点の数値を文で言う）。同じ日程を timeline と gantt の 2 枚に描かない（日程は 1 枚にまとめ、空いた 1 枚には依頼にある別の中身（リスクへの手当てなど）を書き、無ければ枚数を減らす）。\
             (9) 計画か前年に対する実績の報告が目的の資料で、売上・費用・利益のように足し合わせられる金額を扱うなら、次の①②を入れる（依頼の項目を扱うのが先で、①は区分別の実績の項目と兼ねてよい。枚数が足りなければ①を優先する）。\
             ① 差の内訳の table: 区分ごとの実績と、区分ごとの計画（前年）か区分ごとの計画比（前年比）が依頼にあるときだけ作る（全体の値を区分に割り振らない）。区分は地域・商品・事業部などの 1 つの切り口で重ならないものにし、依頼に切り口が 2 つあれば、それぞれ同じ形の表にする。\
             列は、切り口の名前（地域など）・計画（前年と比べるなら前年。両方あれば計画）・実績・差（実績−計画。負は ▲ で書き、費用でも符号を反転しない）。比率が依頼にあれば、基準の列と同じ基準の比率の列を 1 つ足す。同じ区分の比率だけの表を別に作らず、この表で兼ねる。区分が 5 つを超えるなら差の大きい 4 つを残し、残りを「その他」にまとめる。区分の数によらず、最後に全体の total の行を置く（その他と total の比率は、区分の比率を平均せず合計から求める。達成率なら 実績の合計 ÷ 計画の合計、増減率なら 実績の合計 ÷ 前年の合計 − 1）。\
             計画（前年）が比率でしか分からなければ、達成率 95% なら 実績 ÷ 0.95、増減率 +5% なら 実績 ÷ 1.05、▲3% なら 実績 ÷ 0.97 で求め、表のほかの数値と同じ桁に丸める（基準が赤字なら逆算しない）。total の行には依頼にある全体の値を書く。区分の計と全体のずれが丸めの範囲なら、footnote に「四捨五入のため区分の計と全体は一致しない」と書き、範囲を超えても数値は動かさない。\
             見出しには、全体の差と同じ向きで差の最も大きい区分と、その金額を書く。このスライドのどこにも、依頼に無い原因を書かない。\
             ② 締めの直前の本文スライド: 依頼にある打ち手や事項について、聞き手に決めてほしいこと（打ち手の承認・人や予算の配分・他部門への依頼など）を、(7) の決めてほしいことの各項目と同じ形で書く。決めることが無ければ、目標が依頼にある指標の現状と目標を table にする（①と同じ値の行は置かない）。それも無ければ②は置かず、締めの statement で①の要点を 1 文で言う。前のスライドの打ち手を並べ直しただけのスライドで代えない。\
             打ち手のスライドには、目標の値（現状→目標）・担当・期限のうち依頼にあるものだけを書き、無いものは作らない（無いことを断る文もスライドに書かない）。\
             (10) 2 つ以上の案（現状のままの案を含む）を比べる提案・稟議で費用を扱うなら、費用の表には比べる案をすべて並べる（推す案と現状だけの表にしない）。\
             初期費用と毎月か毎年の費用の両方が依頼にあれば、案ごとに同じ年数の総額（初期費用＋年額×年数。月額は 12 倍して年額にする）を計算し、案を比べる費用の表に足す（1 行に 1 案の表なら列、案を列に置いた表なら行。年数はその見出しに書き、依頼に契約期間や償却期間があればその年数、無ければ 5 年）。総額は total の行にせず、費目の内訳の表（最後に total の行がある表）には足さない。費用の表の列や行の見出しは、すべての案の値に当てはまる名前にする（現状維持の案のサーバー更新費を新しい案の初期費用と同じ列に書くなら、見出しを「初期費用」ではなく「一時費用」のように両方に当てはまる名前にする）。単価×人数・月額×月数のように依頼の値から計算した金額は、案ごとの計算の式を表の footnote に 2 行までで書く（例 A案の月額＝1人あたり月1,200円×850名。式の中の単価は円のまま書いてよい）。依頼の日程で、新しい案の利用開始から今の仕組みの停止までの間も今の仕組みの費用（保守費など）が続くなら、その月数分を新しい案の総額に足し、足した式を footnote に書く（例 旧システムの保守費 月80万円×5カ月）。足すのは案を比べる総額だけで、決めてほしいことに書く契約や予算の金額には含めない（契約の金額は、契約期間が依頼にあれば初期費用＋月額×契約の月数。無ければ初期費用と月額を分けて書く）。\
             推す案が劣る観点（総額が高い・時期が遅いなど）は表から外したり言い換えたりせず、要旨か推す理由のスライドで差の大きさを数値で言ったうえで、それでも推す理由を書く。推す理由に挙げる値（SLA 99.9% など）は、比べる値（現状の障害の回数と停止時間・ほかの案の値など）が依頼にあれば並べて書き、同じ単位にそろえて差を計算できるなら差も書く（例 現状は年6回×3時間で年18時間の停止、SLA 99.9%なら停止は年8.8時間が上限で、差は年9.2時間）。依頼に期限（設備の更新・契約の切れ目など）があり、推す案の計画がその前に今の仕組みを止めるものなら、計画の終わりと期限の間の余裕（例 8月に停止し、更新の期限は9月）と、依頼にあれば間に合わないときに起きること（更新費が要るなど）を日程かリスクのスライドに書く。見出しや lead で費用の高い・低い・抑えるを言うときは、何と比べてか（現状・案Bなど）を書く（現状より安くても、ほかの案より高い案を「賃料を抑える」とだけ書かない）。\
             案を列に置いた表では tr に accent を付けない（accent は 1 行に 1 案を置いた表の、推す案の行に付ける）。\
             (11) 投資や費用の承認を求める資料では、次をそろえる。承認を求める金額は、補助金・値引きを差し引く前か後かを書く（「投資2億円（補助金1/2を差し引く前）」）。\
             投資額と年ごとの効果（削減額など。案に増える年額（保守費など）があれば差し引いた純額）が依頼にあれば、比べる案ごとに回収年数（投資額÷年の効果）を計算し、案を比べる表に足す（1 行に 1 案の表なら列、案を列に置いた表なら total の行より上の行）。補助金が依頼にあれば、回収年数を「補助金なし」と「補助金あり」の 2 つにする（投資額を補助金の前後で 2 つにしただけで済ませない。採択されないときの年数がわかる）。列が 5 を超えるなら、補助金の額や補助金を差し引いた投資額の列を外し、その値は footnote に書く。\
             推す案がほかの案に足す案（B案＝A案＋設備の追加など）なら、足した分の投資・年の効果・その回収年数（例 追加5,000万円で年2,000万円増え、回収2.5年）を推す理由に書く。\
             「最大」「最も早い」のように案どうしを比べて言う主張は、比べる案すべての値がスライドにある指標だけで書く（推す案の値しか無い指標で「最大」と書かない）。\
             推す理由には、ほかの案と差がつく点を書く（ほかの案も同じく持つ特徴を推す理由にしない）。補助金などの採択を前提にした計画なら、採択されないときに実施するか・どう変えるかを決めてほしいことかリスクのスライドに書く。\
             依頼に締切（補助金の申請期限・契約の切れ目など）と着工・工期・繁忙期のような日程があれば、steps ではなく時期の軸のある 1 枚の timeline か gantt（締切・着工・完了の時期を書く）にまとめ、締切までに何が終わっている必要があるかを書く。完了の時期は着工と工期から計算した月を書き（4月着工・工期6カ月なら、4月を 1カ月目と数えて 9月末）、「約6カ月後」とは書かない。時期が依頼に無い段階（前倒しの発注など）は timeline の節目にせず、後ろの節目の p に書く（「申請の前に設計を発注する」）。締切は依頼どおりのものの締切として書く（申請の締切を発注の締切に言い換えない）。\
             依頼の日程どうしが食い違う（申請の前に着工する・工事の期間が繁忙期にかかるなど）なら、日程は書き換えずに、食い違いをリスクのスライドか決めてほしいことの本文に書き（footnote にしない。どちらのスライドも無く takeaway に書くなら 1 文に収める）、起きうる結果を依頼の値で計算して書く（例 投資2億円・補助金1/2・年の効果5,000万円で、申請前の着工で補助金が対象外になれば、回収は 2年から 4年に延びる）。「確認する」だけで済ませない。\
             決めてほしいことのスライドに、承認の要らない確認の作業（申請の条件を確かめるなど）を承認事項として並べない（日程かリスクのスライドに書く）。確かめてから決める事項は、(7) のとおり確かめる段階の承認として書く。\
             (12) どの資料でも、依頼に原因の内訳（解約の理由・不良の原因など）と打ち手の両方があれば、打ち手ごとにどの原因に効くかを書き、打ち手の無い大きな原因には、手を打たない理由か次に確かめることを書く。\
             打ち手や案を ①② や A案・B案 のように番号や記号で呼ぶなら、すべてのスライドで同じ番号・記号と名前を使う。\
             (13) 打ち手や予算の付け替えの承認を求める資料では、承認を求める打ち手ごとに、依頼の値から計算できる効果と費用を並べて書く（推す理由のスライドか打ち手ごとのスライドに。計算した値の式は、そのスライドの footnote に、主なものから 2 行までで書く）。\
             効果は、1件あたりの損失（不良・誤りなど）や粗利のような単価と、減る（増える）件数を掛けて求める。件数は依頼にあればその値を使い、無ければ依頼の率（目標の率を含む）と量から求める（目標の率から求めたなら、目標を達したときの値と書く）。単価が売上しか無ければ、売上で計算した値と書く。\
             費用が一度きりなら、効果を月か年の額にして回収期間（費用÷その額）を書く（例 1件3,000円の損失が月200件減れば効果は月60万円で、費用600万円なら回収は10カ月）。費用が毎月・毎年かかるなら、効果から費用を差し引いた純額を同じ期間で書く。(11) の回収年数を案を比べる表に入れる資料では、(11) のとおり年で書く。\
             ある費目を減らして別の費目に回す予算の付け替えなら、回す先ごとの金額を書く。依頼に無ければ、配分そのものを聞き手に決めてもらう事項として決めてほしいことに書き（期限や決める人は依頼にあるものだけ書く）、配分を仮定して計算しない。\
             減らす費目で失う量と、金額の分かる回す先で得る量は、依頼に単価があれば計算して並べる（単価が今と変わらない前提の値であることを、その計算の footnote に書く）。\
             報酬率・値引き率のような単価や率を引き上げる打ち手なら、1件あたりで増える費用と、依頼に件数があればそれで計算した増える総額を書く。\
             経路や施策ごとに、1件あたりの獲得費用（CPA など）と次の段階へ進む率（商談化率・成約率など）の両方が依頼にあれば、どの資料でも、次の段階1件あたりの費用（獲得費用÷率。例 1件2万円・率10%なら次の段階1件あたり20万円）を経路や施策ごとに計算し、両方を並べた比べる表に列として入れる（獲得費用と率を別々の図にして済ませない）。【テーマ】資料の目的に合う theme_id を選ぶ（この閉集合以外は指定不可）: ",
        );
        for (i, t) in THEMES.iter().enumerate() {
            if i > 0 {
                s.push_str(" / ");
            }
            let _ = write!(s, "{}（{}: {}）", t.id, t.name, t.mood);
        }
        s.push('。');
        s
    });
    GUIDANCE.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 見た目の正本（ビューア・エディタ・pptx が共有する CSS とテーマ）。
    const DESIGN_TS: &str = include_str!("../../../web/src/lib/slides/design.ts");

    #[test]
    fn テーマは閉集合で照合できる() {
        for t in THEMES.iter() {
            assert!(is_known_theme(&t.id));
        }
        assert!(!is_known_theme("bogus"));
        assert!(!is_known_theme(""));
    }

    #[test]
    fn 指針に全テーマと語彙とキャンバス前提が載る() {
        let g = design_guidance();
        for t in THEMES.iter() {
            assert!(g.contains(&t.id), "theme_id {} が指針に載る", t.id);
        }
        for (class, _) in LAYOUT_CLASSES.iter().chain(COMPONENT_CLASSES) {
            assert!(g.contains(class), "クラス {class} が指針に載る");
        }
        assert!(g.contains("1280×720"));
        assert!(g.contains("箇条書きは 5 点以内"));
    }

    /// テーマの正本（themes.json）が読め、id が一意で空でない。
    #[test]
    fn テーマカタログが読める() {
        assert!(!THEMES.is_empty());
        let mut ids: Vec<&str> = THEMES.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids[0], "plain", "先頭が既定テーマ");
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), THEMES.len(), "id が重複しない");
        assert!(THEMES
            .iter()
            .all(|t| !t.name.is_empty() && !t.mood.is_empty()));
    }

    /// 指針に載せたクラスは、すべて design.ts の CSS が実際に当てている（存在しない語彙を
    /// モデルに教えない）。
    #[test]
    fn 指針のクラスはすべてcssに定義がある() {
        for (class, _) in LAYOUT_CLASSES.iter().chain(COMPONENT_CLASSES) {
            assert!(
                DESIGN_TS.contains(&format!(".{class} "))
                    || DESIGN_TS.contains(&format!(".{class},")),
                "クラス .{class} の CSS が design.ts に無い"
            );
        }
    }

    /// 値のクラスの族は、design.ts が刻みごとに CSS を生成している（族の接頭辞の規則がある）。
    #[test]
    fn 値のクラスはcssに生成規則がある() {
        for (prefix, _, _, _) in SCALE_CLASSES {
            assert!(
                DESIGN_TS.contains(&format!(".{prefix}${{n}}")),
                "値のクラス .{prefix}N の CSS が design.ts に無い"
            );
        }
        assert!(
            is_scale_class("h-1")
                && is_scale_class("h-69")
                && is_scale_class("w-100")
                && is_scale_class("from-12")
        );
        assert!(is_scale_class("p-1") && is_scale_class("p-100") && is_scale_class("at-99"));
        assert!(!is_scale_class("p-0") && !is_scale_class("at-100"));
        assert!(!is_scale_class("h-0") && !is_scale_class("w-105") && !is_scale_class("from-0"));
        assert!(!is_scale_class("span-13") && !is_scale_class("h-") && !is_scale_class("x-5"));
    }

    /// 見本は 1 つの layout section で、語彙外のクラスと style 属性を使わない。
    #[test]
    fn 見本は語彙の内側で書かれている() {
        let known: Vec<&str> = LAYOUT_CLASSES
            .iter()
            .chain(COMPONENT_CLASSES)
            .map(|(c, _)| *c)
            .chain(["row", "panel"])
            .collect();
        for (label, html) in EXAMPLES {
            assert!(html.starts_with("<section class=\"layout-"), "{label}");
            assert!(!html.contains("style="), "{label}");
            for attr in html.split("class=\"").skip(1) {
                let classes = attr.split('"').next().unwrap_or_default();
                for c in classes.split_whitespace() {
                    assert!(
                        known.contains(&c) || is_scale_class(c),
                        "{label}: 語彙外のクラス {c}"
                    );
                }
            }
        }
    }
}
