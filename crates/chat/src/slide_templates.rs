//! スライドのテーマカタログとデザイン指針（Task 11.3・design §4.8.3）。
//!
//! スライドの作り方は、位置と見た目を style に書く**自由なデザイン**（新しく作るときの標準）と、**テーマ**の 2 つ。
//! 内容の書き方は共通で、指針の文は `slide_guide/` に置く。テーマとレイアウト語彙は **閉集合**として持ち、
//! テーマを使うときだけモデルに渡す（[`theme_guidance`]）。テーマの値の正本は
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
    /// スライドの地の色（自由なデザインの検査で、地の指定が無いスライドの対比を見るのに使う）。
    pub bg: String,
}

/// デッキのテーマの地の色（未知・未指定は既定テーマ）。
pub fn theme_background(id: Option<&str>) -> &'static str {
    THEMES
        .iter()
        .find(|t| Some(t.id.as_str()) == id)
        .or_else(|| THEMES.first())
        .map_or("#ffffff", |t| t.bg.as_str())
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
        "縦棒の 1 列（p.chart-value・div.chart-bar・p.chart-label の順。まだ実績の出ていない期の見込み・計画・予測の値の列には plan を付ける。実績のある期の計画は chart-target の線か計画・実績の表で示し、同じ値を線と plan の列の両方に描かない）",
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
        "zoom",
        "line-chart に付けて、縦軸を 0 からでなく最小の点の近くから描く（h-N は付けないときと同じく最大を 100 とした割合）。点がどれも h-50 以上で、見出しが推移の形（伸びの鈍化・頭打ち・落ち込みと回復）を言うときだけ付ける。見出しが変化の量（何%増・何割減・何ポイント）や水準を言うなら付けない（量が誇張される）",
    ),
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
        "milestone に付けてこれからの予定を示す（点が白抜き、そこへ向かう線が破線になる。すべてが plan なら時期と点を差し色、線を実線で描く）。chart-col に付けるとまだ実績の出ていない期の見込み・計画・予測の値の列になる（棒が淡い地と破線の枠になり、実績の棒と見分けられる）",
    ),
    (
        "dim",
        "chart-col・line-col・hbar・donut-item・milestone・gantt-bar に付けて強調しない（比較の基準・過去の値・その他の内訳・済んだ節目・工程表の繁忙期。折れ線では点が白抜き、構成比では片が灰色の濃淡になる）",
    ),
    (
        "gantt",
        "工程表（期間を 12 列までに割った列に棒を置く。最も右で終わるセルが右端になる）。div.gantt-row を並べ、依頼に期限（〜月末までに・稼働日）があれば最後に期限の行（gantt-mark）を置く",
    ),
    ("gantt-row", "工程表の 1 行（p.gantt-label と p.gantt-bar。期限の行は p.gantt-mark）"),
    (
        "gantt-scale",
        "gantt-row に併記する目盛りの行（空の p.gantt-label と、from/span 付きの p で時期。4〜6月・Q1 など）。時期のセルはどれも同じ span にする（工程の長さに合わせて 3カ月と 5カ月の列を混ぜない。工程の区切りが 3カ月ごとでなければ、12 列を超えない限り 1カ月 1 列）。年をまたぐ期間は、その上に年の目盛りの行をもう 1 つ置く（年のセルはその年の月の列だけを覆うので、長さが違ってよい）",
    ),
    ("gantt-label", "工程名"),
    (
        "gantt-bar",
        "工程の棒（from-N・span-N で位置と長さ。中は期間など 8 字以内）",
    ),
    (
        "gantt-mark",
        "期限の印（from-N span-1 で期限の時期の列 N を選び、その列の終わりに菱形を置き、その左に何の期限か 6 字までと時期を書く。字は左の列へはみ出して書けるので、字の幅のために span を広げない。月の初めの期限は前の月の列）。gantt-label が「期限」の gantt-row に置き、期限どうしは 3 列以上離す",
    ),
    (
        "org",
        "体制図（会議体・チームの上下関係）。div.org-node を決定する側から順に 1〜3 個、最後に div.org-row を 1 つ置く",
    ),
    (
        "org-node",
        "体制図の箱（h3 に会議体・チーム・役の名前、p に役職・人数・担当を短く 1 つ。先頭の箱は色面になる）",
    ),
    (
        "org-row",
        "体制図の最後の行。並列の会議体・チームの div.org-node を 2〜6 個（上の箱から線で分けてつなぐ）",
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
        "chart-bar・chart-target の高さ・line-dot の高さ（最大値を 100 とした割合を 1 刻み: h-1〜h-100。chart-target があれば目標の値も含めて決め、棒と目標のうち大きい方を 100 にする。目標も含めた値がすべて % で最大が 50〜100% なら % の値のまま）",
    ),
    (
        "w-",
        1,
        100,
        "hbar-fill の長さ（最大値を 100 とした割合を 1 刻み: w-1〜w-100。値がすべて % で最大が 50〜100% なら % の値のまま）",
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

/// 語彙表に説明を持たない補助のクラス（`steps.row`・`layout-split` の `div.panel`）。
const AUX_CLASSES: &[&str] = &["row", "panel"];

/// 自由なデザインのスライドの印（最上位の section に付ける。見た目は style に書く）。
pub const FREE_CLASS: &str = "layout-free";

/// AI には教えないが、エディタのレイアウト（写真と説明・全面写真）が書き、描画の CSS もあるクラス。
/// 人が足したスライドを AI が読み直して書き戻すときに差し戻さない。
const EDITOR_CLASSES: &[&str] = &["layout-photo", "layout-cover", "image-slot", "cover-text"];

fn is_known_class(class: &str) -> bool {
    LAYOUT_CLASSES
        .iter()
        .chain(COMPONENT_CLASSES)
        .any(|(known, _)| *known == class)
        || AUX_CLASSES.contains(&class)
        || EDITOR_CLASSES.contains(&class)
        || class == FREE_CLASS
        || is_scale_class(class)
}

/// HTML の class 属性に書かれたクラスのうち、語彙（レイアウト・部品・刻み）に無いものを、出てきた順に重複なく返す。
/// 語彙に無いクラスには描画の CSS が当たらず、作った部品が素の文字の縦並びに崩れるので、AI の出力を差し戻すのに使う。
pub fn unknown_classes(html: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for value in class_values(html) {
        // HTML はクラスを ASCII の空白で区切る（全角の空白は区切りではなく、クラス名の一部になる）。
        for class in value.split(|c: char| c.is_ascii_whitespace()) {
            if !class.is_empty() && !is_known_class(class) && !found.iter().any(|f| f == class) {
                found.push(class.to_string());
            }
        }
    }
    found
}

/// タグの中の class 属性の値を、出てきた順に返す（属性名は大文字小文字を区別せず、`=` の前後の空白・引用符の
/// 無い値も読む）。タグの外の本文（`class="` と書いた説明文）とコメントは読まない。
fn class_values(html: &str) -> Vec<&str> {
    classed_tags(html)
        .into_iter()
        .map(|tag| tag.class)
        .collect()
}

/// class 属性を持つ開始タグ。`start` は `<` の位置、`end` は開始タグの `>` の次の位置（閉じないタグは本文の終わり）。
pub(crate) struct ClassedTag<'a> {
    pub name: &'a str,
    pub class: &'a str,
    pub start: usize,
    pub end: usize,
}

/// class 属性を持つ開始タグを、出てきた順に返す（読み方は [`class_values`] と同じ）。
/// 区切りに使うのは ASCII の字だけなので、切り出す位置は常に文字の境目になる。
pub(crate) fn classed_tags(html: &str) -> Vec<ClassedTag<'_>> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let space = |i: usize| i < len && bytes[i].is_ascii_whitespace();
    let mut out = Vec::new();
    let mut i = 0;
    while i < len {
        if bytes[i..].starts_with(b"<!--") {
            i = html[i + 4..].find("-->").map_or(len, |end| i + 4 + end + 3);
            continue;
        }
        if bytes[i] != b'<' || !bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
            i += 1;
            continue;
        }
        // タグ名を読み、`>` まで属性を読む。
        i += 1;
        let name_start = i;
        while i < len && !space(i) && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &html[name_start..i];
        let mut class = None;
        loop {
            while space(i) || (i < len && bytes[i] == b'/') {
                i += 1;
            }
            if i >= len || bytes[i] == b'>' {
                i += 1;
                if let Some(class) = class {
                    out.push(ClassedTag {
                        name,
                        class,
                        start: name_start - 1,
                        end: i.min(len),
                    });
                }
                break;
            }
            let start = i;
            while i < len && !space(i) && !matches!(bytes[i], b'=' | b'>' | b'/') {
                i += 1;
            }
            let attr = &html[start..i];
            if attr.is_empty() {
                // `=` で始まる崩れた属性。1 字進めて読み続ける。
                i += 1;
                continue;
            }
            let mut after = i;
            while space(after) {
                after += 1;
            }
            if after >= len || bytes[after] != b'=' {
                continue;
            }
            i = after + 1;
            while space(i) {
                i += 1;
            }
            let value = if let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) {
                let start = i + 1;
                i = html[start..]
                    .find(quote as char)
                    .map_or(len, |end| start + end);
                let value = &html[start..i];
                i += 1;
                value
            } else {
                let start = i;
                while i < len && !space(i) && bytes[i] != b'>' {
                    i += 1;
                }
                &html[start..i]
            };
            // 同じタグに class が 2 つあれば、ブラウザと同じく先の値を使う。
            if attr.eq_ignore_ascii_case("class") && class.is_none() {
                class = Some(value);
            }
        }
    }
    out
}

/// クラスが値の族に入るか（接頭辞の後が刻みに合う数で、範囲に収まる）。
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
        "体制図",
        r#"<section class="layout-content"><h2>推進室が 3 つの部会を束ね、月 1 回経営会議に諮る</h2><div class="org"><div class="org-node"><h3>経営会議</h3><p>社長・役員</p></div><div class="org-node"><h3>推進室</h3><p>経営企画部</p></div><div class="org-row"><div class="org-node"><h3>営業部会</h3><p>商談の進め方をそろえる</p></div><div class="org-node"><h3>生産部会</h3><p>段取りを短くする</p></div><div class="org-node"><h3>物流部会</h3><p>在庫を減らす</p></div></div></div></section>"#,
    ),
    (
        "工程表",
        r#"<section class="layout-content"><h2>6カ月で全拠点へ広げる</h2><div class="gantt"><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-2">2026年</p><p class="from-3 span-4">2027年</p></div><div class="gantt-row gantt-scale"><p class="gantt-label"></p><p class="from-1 span-1">11月</p><p class="from-2 span-1">12月</p><p class="from-3 span-1">1月</p><p class="from-4 span-1">2月</p><p class="from-5 span-1">3月</p><p class="from-6 span-1">4月</p></div><div class="gantt-row"><p class="gantt-label">設計</p><p class="gantt-bar from-1 span-2">11〜12月</p></div><div class="gantt-row"><p class="gantt-label">試行</p><p class="gantt-bar from-3 span-2">1〜2月</p></div><div class="gantt-row"><p class="gantt-label">展開</p><p class="gantt-bar from-5 span-2">3〜4月</p></div><div class="gantt-row"><p class="gantt-label">期限</p><p class="gantt-mark from-2 span-1">設計の承認 12月末</p><p class="gantt-mark from-6 span-1">全拠点で稼働 4月末</p></div></div></section>"#,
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

/// 内容の書き方（見出し・数字の表記・出典など）。作り方によらず同じ。
const CONTENT_GUIDE: &str = include_str!("slide_guide/content.md");
/// 自由なデザインの作り方と、その見本。
const FREE_GUIDE: &str = include_str!("slide_guide/free.md");
const FREE_SAMPLES: &str = include_str!("slide_guide/free_samples.txt");
/// テーマの部品を使った組み立て方。
const THEME_GUIDE: &str = include_str!("slide_guide/theme.md");

/// 新しくスライドを作るときの指針（`save_slide` の description に焼き込む）: 自由なデザインの作り方・見本・
/// 内容の書き方。テーマの語彙は長いので、使うと決まったときに [`theme_guidance`] で渡す。
pub fn free_guidance() -> &'static str {
    static GUIDANCE: LazyLock<String> =
        LazyLock::new(|| format!("{FREE_GUIDE}{FREE_SAMPLES}\n{CONTENT_GUIDE}"));
    GUIDANCE.as_str()
}

/// 今あるスライドを直すときの指針（`slide.edit` の description）。見本は、直すスライドそのものが担う。
pub fn edit_guidance() -> &'static str {
    static GUIDANCE: LazyLock<String> = LazyLock::new(|| {
        let free = FREE_GUIDE
            .rsplit_once("\n\n見本（")
            .map_or(FREE_GUIDE, |(body, _)| body);
        format!("{free}\n\n{CONTENT_GUIDE}")
    });
    GUIDANCE.as_str()
}

/// テーマで作る・直すときの指針: レイアウトと部品の語彙・見本・組み立て方・テーマの一覧。
///
/// `save_slide` に theme_id だけを渡したときと、テーマのスライドを `slide.read` で読んだときに返す。内容の書き方は
/// ツールの description にあるので、ここでは繰り返さず、言葉と部品の対応だけを書く。
pub fn theme_guidance() -> &'static str {
    static GUIDANCE: LazyLock<String> = LazyLock::new(|| {
        use std::fmt::Write as _;
        let mut s = String::from(
            "【テーマのスライドの書き方】1280×720（16:9）キャンバス。各スライドの html は最上位を 1 つの \
             <section class=\"layout-…\"> にし、中は h1/h2/h3/p/ul/ol/li/table/blockquote/div/span/\
             strong/br だけで組む（script 等は自動除去される）。配色・書体・文字サイズ・余白はテーマが\
             当てるので **style 属性で色やフォントサイズを書かない**（テーマを切り替えても崩れず、\
             pptx でもそのまま再現される）。見た目は次のクラスだけで作る（自由なデザインの寸法の決まりは使わない）。\
             内容の書き方の言葉は、見出しの下の説明＝lead、結論の 1 文＝takeaway、注記＝footnote、言い切りの一文＝statement、\
             数値のカード＝card（stat-label・stat-value・unit・補足の p）、合計の行＝tr.total、手順の図＝steps、\
             節目の年表＝timeline、工程表＝gantt、体制図＝org、構成比の図＝donut に当たる。レイアウト: ",
        );
        let mut list = |head: &str, items: &[(&str, &str)]| {
            s.push_str(head);
            for (i, (class, desc)) in items.iter().enumerate() {
                let sep = if i > 0 { " / " } else { "" };
                let _ = write!(s, "{sep}{class}（{desc}）");
            }
        };
        list("", LAYOUT_CLASSES);
        list("。部品: ", COMPONENT_CLASSES);
        s.push_str("。値のクラス: ");
        for (i, (_, _, _, desc)) in SCALE_CLASSES.iter().enumerate() {
            if i > 0 {
                s.push_str(" / ");
            }
            s.push_str(desc);
        }
        s.push_str("。見本:");
        for (label, html) in EXAMPLES {
            let _ = write!(s, " [{label}] {html}");
        }
        let _ = write!(
            s,
            "\n{THEME_GUIDE}【テーマ】資料の目的に合う theme_id を選ぶ（この閉集合以外は指定不可）: {}。",
            theme_list()
        );
        s
    });
    GUIDANCE.as_str()
}

/// テーマの一覧（id・名前・向く資料）。
pub fn theme_list() -> String {
    THEMES
        .iter()
        .map(|t| format!("{}（{}: {}）", t.id, t.name, t.mood))
        .collect::<Vec<_>>()
        .join(" / ")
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
        let g = theme_guidance();
        for t in THEMES.iter() {
            assert!(g.contains(&t.id), "theme_id {} が指針に載る", t.id);
        }
        for (class, _) in LAYOUT_CLASSES.iter().chain(COMPONENT_CLASSES) {
            assert!(g.contains(class), "クラス {class} が指針に載る");
        }
        assert!(g.contains("1280×720"));
        assert!(g.contains("箇条書きは 5 点以内"));
    }

    /// 標準の指針は自由なデザインの作り方と内容の書き方だけを持ち、テーマの語彙を持たない（毎回の入力を増やさない）。
    #[test]
    fn 標準の指針はテーマの語彙を持たない() {
        for g in [free_guidance(), edit_guidance()] {
            assert!(g.contains(FREE_CLASS) && g.contains("1280×720"));
            assert!(g.contains("箇条書きは 5 点以内") && g.contains("【書き終えたら確かめる】"));
            for class in [
                "stat-value",
                "takeaway",
                "gantt",
                "hbar-fill",
                "layout-content",
            ] {
                assert!(!g.contains(class), "{class} は theme_guidance だけに書く");
            }
        }
        assert!(free_guidance().contains("[表紙"));
        assert!(!edit_guidance().contains("見本（"));
        assert!(free_guidance().chars().count() < 24_000);
    }

    /// 見本は自由なデザインと見分けられ、差し戻しの検査にそのまま通る。
    #[test]
    fn 自由なデザインの見本は検査を通る() {
        use crate::slide_layout::{check, design_of, Design};
        let mut seen = 0;
        for line in FREE_SAMPLES.lines().filter(|l| !l.is_empty()) {
            let (label, html) = line.split_once("] ").expect("[名前・bg #色] html");
            let bg = label.rsplit_once("bg ").expect("bg").1;
            assert_eq!(collab::slide::sanitize_html(html), html, "{label}");
            assert_eq!(design_of(html), Design::Free, "{label}");
            assert!(unknown_classes(html).is_empty(), "{label}");
            let report = check(html, Some(bg), "#ffffff");
            assert_eq!(report.problems, [], "{label}");
            seen += 1;
        }
        assert_eq!(seen, 3);
    }

    #[test]
    fn テーマの地の色を返す() {
        assert_eq!(theme_background(Some("dark")), "#0b1120");
        assert_eq!(theme_background(None), "#ffffff");
        assert_eq!(theme_background(Some("bogus")), "#ffffff");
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
                    || DESIGN_TS.contains(&format!(".{class},"))
                    || DESIGN_TS.contains(&format!(".{class}:")),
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
        for (label, html) in EXAMPLES {
            assert!(html.starts_with("<section class=\"layout-"), "{label}");
            assert!(!html.contains("style="), "{label}");
            let unknown = unknown_classes(html);
            assert!(unknown.is_empty(), "{label}: 語彙外のクラス {unknown:?}");
            let units = crate::slide_values::value_unit_problems(html);
            assert!(units.is_empty(), "{label}: 単位の誤り {units:?}");
            let scales = crate::slide_gantt::gantt_scale_problems(html);
            assert!(scales.is_empty(), "{label}: 工程表の目盛り {scales:?}");
            let marks = crate::slide_gantt::gantt_mark_problems(html);
            assert!(marks.is_empty(), "{label}: 工程表の期限の印 {marks:?}");
        }
    }

    #[test]
    fn 語彙に無いクラスを出てきた順に重複なく返す() {
        let html = r#"<section class="layout-content"><div class="funnel"><div class='funnel-stage dim'><p class="funnel-label">応募</p></div><div class="funnel-stage"><div class="hbar-fill w-42 w-0"></div></div></div><div class="steps row"></div><div class="panel"></div></section>"#;
        assert_eq!(
            unknown_classes(html),
            ["funnel", "funnel-stage", "funnel-label", "w-0"]
        );
        assert!(unknown_classes(
            r#"<p class="lead">x</p><p class=lead>y</p><p>class="とは</p><p data-class="z">w</p>"#
        )
        .is_empty());
    }

    #[test]
    fn 本文やコメントに書いた_class_は読まない() {
        let html = r#"<section class="layout-content"><p>HTML では class="hero" と書く</p><pre><code>&lt;div class="hero"&gt;</code></pre><!-- <div class="hero"> --><p>a<b と b>c class="x"</p></section>"#;
        assert!(
            unknown_classes(html).is_empty(),
            "{:?}",
            unknown_classes(html)
        );
    }

    #[test]
    fn 属性の書き方が違っても_class_を読む() {
        for (html, expected) in [
            (r#"<div CLASS="funnel"></div>"#, vec!["funnel"]),
            (r#"<div class = "funnel"></div>"#, vec!["funnel"]),
            (r#"<div class=funnel></div>"#, vec!["funnel"]),
            (r#"<div id="a" class='funnel'/>"#, vec!["funnel"]),
            (r#"<img alt="写真" class="funnel">"#, vec!["funnel"]),
            // 全角の空白はクラスの区切りではない（1 つのクラス名になる）。
            (
                "<p class=\"lead\u{3000}card\">x</p>",
                vec!["lead\u{3000}card"],
            ),
            (
                r#"<div data-class="funnel" title="class=funnel"></div>"#,
                vec![],
            ),
        ] {
            assert_eq!(unknown_classes(html), expected, "{html}");
        }
    }

    #[test]
    fn 閉じない引用符や途中で終わる_html_でも落ちない() {
        for html in [
            r#"<div class="cols"#,
            r#"<div class="#,
            "<div class",
            "<div ",
            "<",
            "<p>あ class=\"é\"</p><div class=\"é\">",
            "<div =x class=\"funnel\">",
        ] {
            let _ = unknown_classes(html);
        }
        assert_eq!(unknown_classes("<div =x class=\"funnel\">"), ["funnel"]);
    }

    /// エディタのレイアウト・部品の挿入が書くクラスは差し戻さない（人が足したスライドを AI が書き戻せる）。
    #[test]
    fn エディタが書くクラスは語彙の内側にある() {
        const LAYOUTS_TS: &str = include_str!("../../../web/src/lib/slides/layouts.ts");
        let mut seen = 0;
        for line in LAYOUTS_TS.lines() {
            let Some(at) = line.find("html: ") else {
                continue;
            };
            let rest = &line[at + "html: ".len()..];
            let Some(quote) = rest.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
                continue;
            };
            let Some(end) = rest[1..].find(quote) else {
                continue;
            };
            let html = &rest[1..1 + end];
            seen += 1;
            assert!(
                unknown_classes(html).is_empty(),
                "{html}: {:?}",
                unknown_classes(html)
            );
        }
        assert!(
            seen >= 30,
            "layouts.ts の html を {seen} 件しか読めなかった"
        );
    }
}
