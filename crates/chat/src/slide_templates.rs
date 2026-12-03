//! スライドのテーマカタログとデザイン指針（Task 11.3・design §4.8.3）。
//!
//! テーマとレイアウト語彙は **閉集合**として持ち、ツール定義（save_slide / slide.edit）の
//! description に「変換可能サブセットの語彙」として焼き込む。見た目（CSS）の正本は
//! `web/src/lib/slides/design.ts`（ビューア・エディタ・pptx エクスポートが共有する単一定義）で、
//! ここはモデルに渡す語彙とプロンプト文字列だけを持つ。両者の id・クラス語彙が一致することは
//! 下のテストが design.ts を読んで検査する（片方だけ足すと落ちる）。

use std::sync::LazyLock;

/// スライドテーマ（閉集合）。`theme_id` はメタデータ（`meta.extra` の `theme_id` キー）に載り、
/// 配色・書体はレンダラがテーマ単位で当てる（モデルは色をインライン style で書かない）。
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    /// どんな資料に向くか（モデルがテーマを選ぶ手がかり）。
    pub mood: &'static str,
}

/// 利用可能テーマの閉集合（先頭が既定・未知の theme_id は fail-closed で拒否する）。
pub const THEMES: &[Theme] = &[
    Theme {
        id: "plain",
        name: "ホワイト",
        mood: "白地に青のアクセント。汎用・社内報告",
    },
    Theme {
        id: "navy",
        name: "コーポレート",
        mood: "紺の色面と赤のアクセント。経営・社外提案",
    },
    Theme {
        id: "dark",
        name: "ダーク",
        mood: "濃紺の地に水色。技術発表・製品紹介",
    },
    Theme {
        id: "warm",
        name: "和紙",
        mood: "生成りの地に明朝の見出し。ブランド・ストーリー",
    },
    Theme {
        id: "forest",
        name: "深緑",
        mood: "淡い緑の地。サステナビリティ・人事・教育",
    },
    Theme {
        id: "mono",
        name: "モノクロ",
        mood: "白黒のみ。デザイン・ミニマルな提案",
    },
    Theme {
        id: "ocean",
        name: "オーシャン",
        mood: "白地にティール。医療・金融・データ報告",
    },
];

/// スライド全体の型（各スライドの最上位 `<section class="…">`）。
pub const LAYOUT_CLASSES: &[(&str, &str)] = &[
    ("layout-title", "表紙（左寄せ・縦中央）"),
    ("layout-section", "章扉（全面がテーマの色面）"),
    (
        "layout-content",
        "本文（上に見出し・下に本文。カード列/ステップ/表は残りの高さの中央に置かれる）",
    ),
    ("layout-split", "左右分割（左 div.panel が色面・右が本文）"),
    ("layout-quote", "引用（大きな blockquote＋.quote-by）"),
    ("layout-center", "締め・メッセージ（すべて中央揃え）"),
];

/// スライド内の部品クラス（レイアウトの中で組み合わせる）。
pub const COMPONENT_CLASSES: &[(&str, &str)] = &[
    (
        "eyebrow",
        "見出し上の小さなラベル（例 SECTION 01・KEY METRICS）",
    ),
    ("lead", "大きめのリード文"),
    ("accent-bar", "見出し上の短いアクセント線（空の div）"),
    ("cols", "子要素を等幅の横並びに（2〜4 列）"),
    ("card", "淡い地の角丸カード"),
    ("card-accent", "色面のカード（1 枚だけ強調したいとき）"),
    ("stat-value", "大きな数値（card の中）"),
    ("stat-label", "数値の説明"),
    ("steps", "手順の縦並び（row を併記すると横並び）"),
    ("step", "手順 1 つ（p.step-num と div の組）"),
    ("step-num", "丸数字"),
    ("tag", "小さなラベル（span）"),
    ("quote-by", "引用の発言者"),
    ("footnote", "スライド下端の出典・注記"),
    ("accent", "文字をアクセント色に"),
    ("muted", "文字を補助色に"),
    ("small", "小さい文字"),
    ("center", "中央揃え"),
];

/// id がカタログにあるか（閉集合の照合・fail-closed）。
pub fn is_known_theme(id: &str) -> bool {
    THEMES.iter().any(|t| t.id == id)
}

/// 型の見本（クラス語彙だけで組んだ HTML）。モデルはこれを写して中身を差し替える。
const EXAMPLES: &[(&str, &str)] = &[
    (
        "表紙",
        r#"<section class="layout-title"><div class="accent-bar"></div><h1>2027年度 事業計画</h1><p class="lead">AI で現場の意思決定を 10 倍速くする<br>経営企画部 / 2026年12月</p></section>"#,
    ),
    (
        "章扉",
        r#"<section class="layout-section"><p class="eyebrow">SECTION 01</p><h1>現状と課題</h1></section>"#,
    ),
    (
        "箇条書き",
        r#"<section class="layout-content"><h2>探す時間が 1 日 1.5 時間ある</h2><ul><li>情報が部署ごとに散らばっている</li><li>数字が揃うまで平均 3 営業日</li></ul><p class="footnote">出典: 社内調査（2026年10月）</p></section>"#,
    ),
    (
        "数値",
        r#"<section class="layout-content"><p class="eyebrow">KEY METRICS</p><h2>今期の成果</h2><div class="cols"><div class="card"><p class="stat-value">98%</p><p class="stat-label">顧客満足度</p></div><div class="card"><p class="stat-value">3.2倍</p><p class="stat-label">処理速度</p></div></div></section>"#,
    ),
    (
        "ステップ",
        r#"<section class="layout-content"><h2>進め方</h2><div class="steps row"><div class="step"><p class="step-num">1</p><div><h3>可視化</h3><p>情報を一か所に集める</p></div></div><div class="step"><p class="step-num">2</p><div><h3>自動化</h3><p>定型業務を AI に任せる</p></div></div></div></section>"#,
    ),
    (
        "左右分割",
        r#"<section class="layout-split"><div class="panel"><p class="eyebrow">結論</p><h2>案 B で全社展開</h2></div><div><ul><li>初期費用を 75% 抑える</li><li>立ち上げが 6 か月早い</li></ul></div></section>"#,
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
             strong だけで組む（script 等は自動除去される）。配色・書体・文字サイズ・余白はテーマが\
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
        s.push_str("。見本: ");
        for (i, (label, html)) in EXAMPLES.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            let _ = write!(s, "[{label}] {html}");
        }
        s.push_str(
            " 【構成の指針】表紙（layout-title）で始め、章の区切りに layout-section、最後は \
             layout-center で締める。本文は同じ型を 3 枚以上続けず、数値は stat-value、手順は steps、\
             比較は table か cols、結論は layout-split で見せる。1 スライド 1 メッセージ・見出しは\
             結論を 25 字以内で書く。箇条書きは 5 点以内・各 1〜2 行、カードは 2〜4 枚、表は 6 行×5 列\
             以内。出典は footnote に書く。話す内容はスピーカーノート（notes）に書き、スライドには\
             詰め込まない。【テーマ】資料の目的に合う theme_id を選ぶ（この閉集合以外は指定不可）: ",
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
        for t in THEMES {
            assert!(is_known_theme(t.id));
        }
        assert!(!is_known_theme("bogus"));
        assert!(!is_known_theme(""));
    }

    #[test]
    fn 指針に全テーマと語彙とキャンバス前提が載る() {
        let g = design_guidance();
        for t in THEMES {
            assert!(g.contains(t.id), "theme_id {} が指針に載る", t.id);
        }
        for (class, _) in LAYOUT_CLASSES.iter().chain(COMPONENT_CLASSES) {
            assert!(g.contains(class), "クラス {class} が指針に載る");
        }
        assert!(g.contains("1280×720"));
        assert!(g.contains("箇条書きは 5 点以内"));
    }

    /// テーマの id・表示名・順序がフロントの正本（design.ts の SLIDE_THEMES）と一致する。
    #[test]
    fn テーマはフロントの定義と一致する() {
        let ids: Vec<&str> = DESIGN_TS
            .lines()
            .filter_map(|l| l.trim().strip_prefix("id: \""))
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let names: Vec<&str> = DESIGN_TS
            .lines()
            .filter_map(|l| l.trim().strip_prefix("name: \""))
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let expect_ids: Vec<&str> = THEMES.iter().map(|t| t.id).collect();
        let expect_names: Vec<&str> = THEMES.iter().map(|t| t.name).collect();
        assert_eq!(
            ids, expect_ids,
            "design.ts の SLIDE_THEMES と THEMES の id を揃える"
        );
        assert_eq!(names, expect_names, "表示名も揃える");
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
                    assert!(known.contains(&c), "{label}: 語彙外のクラス {c}");
                }
            }
        }
    }
}
