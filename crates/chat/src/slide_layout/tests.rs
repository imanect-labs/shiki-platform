//! 崩れの検査のテスト。例は架空の社内研修・新商品の案内。
use std::time::{Duration, Instant};

use store_catalog::{Catalog, TemplateBody, TemplateFormat};

use super::*;

/// 段落 1 つ（左 80・上 `top`・幅 `w`・字 `size`・行間 1.5）。
fn p(top: i32, w: i32, size: i32, text: &str) -> String {
    format!(
        r#"<p style="position:absolute;left:80px;top:{top}px;width:{w}px;font-size:{size}px;line-height:1.5;color:#1f2a30">{text}</p>"#
    )
}

fn found_on(bg: &str, body: &str) -> Vec<Problem> {
    let html =
        collab::slide::sanitize_html(&format!("<section class=\"layout-free\">{body}</section>"));
    check(&html, Some(bg), "#ffffff").problems
}

fn found(body: &str) -> Vec<Problem> {
    found_on("#ffffff", body)
}

fn kinds(body: &str) -> Vec<Kind> {
    found(body).into_iter().map(|p| p.kind).collect()
}

#[test]
fn 画面側と同じ決め方で作り方を見分ける() {
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../web/src/lib/slides/free-design-cases.json"
    ))
    .expect("JSON");
    for case in cases.as_array().expect("配列") {
        let free = design_of(case["html"].as_str().expect("html")) == Design::Free;
        assert_eq!(
            free,
            case["free"].as_bool().expect("free"),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn 収まっている文字は何も返さない() {
    let body = [
        p(80, 800, 40, "相談は早いほど小さい"),
        p(160, 600, 22, "新入社員研修の 1 日目で使う資料です。"),
    ]
    .concat();
    assert_eq!(found(&body), []);
}

#[test]
fn スライドの外へ出る文字を返す() {
    let found = found(&p(700, 800, 24, "出典は社内アンケート"));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, Kind::OutOfSlide);
    assert!(
        found[0]
            .detail
            .contains("「出典は社内アンケート」がスライドの下へ"),
        "{}",
        found[0].detail
    );
    let right = r#"<p style="position:absolute;left:1100px;top:80px;width:400px;font-size:30px;color:#111111">案内の日程は来月の初めです</p>"#;
    assert_eq!(kinds(right), [Kind::OutOfSlide]);
}

#[test]
fn 箱の高さと幅に入らない文字を返す() {
    let tall = r#"<div style="position:absolute;left:80px;top:80px;width:200px;height:60px;font-size:20px;line-height:1.5;color:#111111">新商品の案内を、来月の初めに全店へ送ります。届いたら棚に置いてください。</div>"#;
    let out = found(tall);
    assert_eq!(out[0].kind, Kind::TooTall, "{out:?}");
    assert!(out[0].detail.contains("箱 60px"), "{}", out[0].detail);
    let wide = r#"<p style="position:absolute;left:80px;top:80px;width:100px;font-size:20px;white-space:nowrap;color:#111111">来月の初めに送ります</p>"#;
    assert_eq!(kinds(wide), [Kind::TooWide]);
}

/// 面（カード）は文字と別の要素なので、後ろに敷いた面からのはみ出しも見る。
#[test]
fn 後ろの面からはみ出す文字を返す() {
    let card = |h: i32| {
        format!(
            r#"<div style="position:absolute;left:60px;top:60px;width:340px;height:{h}px;background:#f1ece0;border-radius:12px"></div>{}"#,
            p(80, 300, 20, "申し込みは店頭とウェブの両方で受け付けます。締め切りの前日までに、担当者へ人数を伝えてください。")
        )
    };
    let out = found(&card(90));
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].kind, Kind::OutOfCard);
    assert!(out[0].detail.contains("340×90px"), "{}", out[0].detail);
    assert_eq!(found(&card(220)), []);
}

#[test]
fn 文字どうしの重なりを返し_色の面の上の文字は重なりにしない() {
    let body = [
        p(80, 300, 32, "申し込みは店頭とウェブの両方で受け付けます"),
        p(140, 300, 20, "締め切りは月末"),
    ]
    .concat();
    let out = found(&body);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].kind, Kind::Overlap);
    assert!(
        out[0].detail.contains("「締め切りは月末」が重なる"),
        "{}",
        out[0].detail
    );
    let panel = r#"<div style="position:absolute;left:0px;top:0px;width:600px;height:720px;background:#fce9c8"></div><img src="data:image/png;base64,AA" style="position:absolute;left:620px;top:0px;width:660px;height:720px">"#;
    let caption = r#"<p style="position:absolute;left:660px;top:80px;width:400px;font-size:24px;color:#ffffff">写真の上の説明</p>"#;
    let panel = format!("{panel}{}{caption}", p(80, 500, 32, "新商品の案内"));
    assert_eq!(found(&panel), []);
}

/// 大きな数字の後ろの単位だけが折り返した行も、大きな字の行の高さを持つ。
#[test]
fn 折り返した単位が下の文字に重なるのを返す() {
    let body = [
        p(
            80,
            300,
            84,
            r#"4,820<span style="font-size:36px">万円増</span>"#,
        ),
        p(275, 300, 20, "計画の 5,000万円に届かなかった"),
    ]
    .concat();
    assert_eq!(kinds(&body), [Kind::Overlap]);
}

/// 地に溶かした大きな数字は飾りなので、重なりにも対比にもしない。
#[test]
fn 背景の淡い大きな数字は飾りとみなす() {
    let body = r#"<p style="position:absolute;left:60px;top:40px;width:400px;font-size:200px;line-height:1;color:#f1f1ee">01</p>"#;
    let body = format!("{body}{}", p(120, 500, 32, "はじめに知っておくこと"));
    assert_eq!(found(&body), []);
}

#[test]
fn 後に書いた面に隠れる文字を返す() {
    let cover = r#"<div style="position:absolute;left:60px;top:60px;width:500px;height:200px;background:#224466"></div>"#;
    let text = p(80, 400, 24, "受付は 9 時から");
    let out = found(&format!("{text}{cover}"));
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].kind, Kind::Hidden);
    let raised = text.replace("position:absolute", "position:absolute;z-index:2");
    assert!(!found(&format!("{raised}{cover}"))
        .iter()
        .any(|p| p.kind == Kind::Hidden));
}

#[test]
fn 小さい字と足りない対比を返す() {
    let out = found(&p(80, 400, 12, "注記は小さく書く"));
    assert_eq!(out.len(), 1);
    assert!(out[0].kind == Kind::TooSmall && out[0].detail.contains("12px"));

    let pale = p(80, 400, 20, "淡い色の説明").replace("#1f2a30", "#b9c0c4");
    let out = found(&pale);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, Kind::LowContrast);
    assert!(
        out[0].detail.contains("#b9c0c4") && out[0].detail.contains("#ffffff"),
        "{}",
        out[0].detail
    );
    assert!(found_on("#10202a", &pale).is_empty(), "暗い地なら読める");
    // 段落の一部だけが読めない色でも見つける。
    let part = p(
        80,
        400,
        20,
        r##"満足度は<span style="color:#eeeeee">上がった</span>"##,
    );
    assert_eq!(kinds(&part), [Kind::LowContrast]);
}

#[test]
fn グラデーションの地は文字の下の色で対比を見る() {
    let at = |left: i32| {
        format!(
            r#"<div style="position:absolute;left:0px;top:0px;width:1280px;height:720px;background:linear-gradient(90deg, #0b1b2b 0%, #f4f4f4 100%)"></div><p style="position:absolute;left:{left}px;top:80px;width:200px;font-size:24px;color:#ffffff">案内</p>"#
        )
    };
    assert_eq!(kinds(&at(40)), []);
    assert_eq!(kinds(&at(1150)), [Kind::LowContrast]);
}

/// 読めない書き方は「問題なし」にせず、理由を返す。
#[test]
fn 測れない書き方は理由を付けて返す() {
    for (body, why) in [
        (
            r#"<p style="font-size:20px;color:#111111">位置が無い</p>"#,
            "位置",
        ),
        (
            r#"<div style="display:flex;gap:20px"><p>左</p><p>右</p></div>"#,
            "位置",
        ),
        (
            r#"<div style="position:absolute;left:0px;top:0px;width:600px;display:flex"><p>左</p><p>右</p></div>"#,
            "flex",
        ),
        (
            r#"<p style="position:absolute;left:10px;top:10px;width:calc(50% - 10px);color:#111111">幅</p>"#,
            "px で読めない",
        ),
        (
            r#"<p style="position:absolute;left:10px;top:10px;width:200px;transform:rotate(3deg)">傾き</p>"#,
            "transform",
        ),
        (
            r#"<svg style="position:absolute;left:0px;top:0px" width="10" height="10"><text x="1" y="1">図</text></svg>"#,
            "SVG",
        ),
        (
            r#"<p style="position:absolute;left:10px;top:10px;width:200px;font:20px serif">一括</p>"#,
            "font の一括指定",
        ),
    ] {
        let out = found(body);
        assert!(
            out.iter()
                .any(|p| p.kind == Kind::Unmeasured && p.detail.contains(why)),
            "{body}: {out:?}"
        );
    }
    let report = check(
        r#"<section class="layout-free"><div class="chart" style="position:absolute;left:0px;top:0px;width:400px;height:300px"><div class="chart-col"><p class="chart-value">3</p></div></div></section>"#,
        None,
        "#ffffff",
    );
    assert_eq!((report.unchecked, report.problems.len()), (1, 0));
}

/// 1 つの箱の中の縦積み・中央寄せ・下端からの配置・表を測れる。
#[test]
fn 箱の中の積み方と表を測る() {
    let stack = r#"<div style="position:absolute;left:80px;bottom:40px;width:400px;height:200px;background:#eef2f4;padding:20px;color:#111111;display:flex;align-items:center;justify-content:center;font-size:24px">中央の文</div>"#;
    assert_eq!(found(stack), []);
    let list = r#"<ul style="position:absolute;left:80px;top:600px;width:400px;font-size:24px;line-height:1.6;color:#111111"><li>受付</li><li>説明</li><li>質疑</li><li>片付け</li></ul>"#;
    assert_eq!(kinds(list), [Kind::OutOfSlide]);
    let table = |h: i32, top: i32| {
        format!(
            r#"<table style="position:absolute;left:80px;top:{top}px;width:600px;border-collapse:collapse;table-layout:fixed;font-size:20px;color:#111111"><tr><th style="width:400px;height:{h}px">項目</th><th style="width:200px;text-align:right">件数</th></tr><tr><td style="height:{h}px;vertical-align:middle">申し込み</td><td style="text-align:right">1,250件</td></tr></table>"#
        )
    };
    assert_eq!(found(&table(60, 80)), []);
    assert_eq!(kinds(&table(60, 660)), [Kind::OutOfSlide; 2]);
}

#[test]
fn 編集の前からあった崩れは新しい崩れにしない() {
    let before = found(&p(80, 400, 12, "注記は小さく書く"));
    let same = found(&p(80, 400, 12, "注記の言い方を変えた"));
    assert!(
        new_only(same, &before).is_empty(),
        "同じ場所の文字の差し替え"
    );
    let worse = found(&p(80, 400, 5, "注記は小さく書く"));
    assert_eq!(new_only(worse, &before).len(), 1, "目立って悪くなった");
    let other = found(&p(300, 400, 12, "別の注記"));
    assert_eq!(new_only(other, &before).len(), 1);
}

#[test]
fn まとめた文に場所と直し方が載る() {
    let problems: Vec<(String, Problem)> = (0..20)
        .flat_map(|i| {
            found(&p(80, 400, 12, &format!("注記 {i}")))
                .into_iter()
                .map(move |p| (format!("{i} 枚目"), p))
        })
        .collect();
    let text = describe(&problems);
    assert!(text.contains("- 0 枚目: 「注記 0」の字が 12px"), "{text}");
    assert!(text.ends_with("- ほか 4 件"), "{text}");
    assert_eq!(advices(&problems).matches("16px").count(), 1);
}

/// 公式テンプレートは全部のスライド・全部の配色で、1 つも止めない。
#[test]
fn 公式テンプレートを誤って止めない() {
    let catalog = Catalog::bundled();
    let (mut decks, mut slides) = (0, 0);
    for summary in catalog.templates(Some(TemplateFormat::Slide), "") {
        let first = catalog.template(&summary.id, None).expect("template");
        let palettes: Vec<String> = first.summary.themes.iter().map(|p| p.id.clone()).collect();
        assert!(!palettes.is_empty());
        decks += 1;
        for palette in palettes {
            let detail = catalog
                .template(&summary.id, Some(&palette))
                .expect("template");
            let TemplateBody::Slide { slides: pages, .. } = detail.body else {
                panic!("スライドでない");
            };
            for (i, page) in pages.iter().enumerate() {
                let html = collab::slide::sanitize_html(&page.html);
                assert_eq!(design_of(&html), Design::Free, "{} {i}", summary.id);
                let report = check(&html, page.bg["color"].as_str(), "#ffffff");
                assert_eq!(report.problems, [], "{} {palette} {}", summary.id, i + 1);
                slides += 1;
            }
        }
    }
    assert_eq!(decks, 7);
    assert!(slides >= 7 * 3 * 5, "{slides}");
}

/// 崩れた style・極端な値・大量の要素でも落ちず、長く掛からない。
#[test]
fn 壊れた入力でも落ちず長く掛からない() {
    let odd = [
        "",
        ":::",
        ";;;;",
        "left",
        "left:",
        "left:px",
        "left:1e999px",
        "left:-99999999999px",
        "left:NaNpx",
        "width:-50px",
        "width:0px",
        "font-size:-3px",
        "font-size:0",
        "font-size:99999px",
        "line-height:-1",
        "line-height:1e308",
        "letter-spacing:-9999px",
        "padding:9999999px",
        "margin:-9999999px auto",
        "background:linear-gradient(",
        "background:linear-gradient()",
        "background:linear-gradient(90deg, #fff)",
        "background:linear-gradient(NaNdeg, #fff 9%, #000 -5%)",
        "color:#12",
        "color:rgb(",
        "color:rgb(1)",
        "color:hsl(900,200%,-3%)",
        "border:solid",
        "opacity:NaN",
        "opacity:-4",
        "z-index:99999999999999999999",
        "border-radius:-5px",
        "height:あ",
        "font-size:１２px",
        "width:50%;height:50%",
        "left:\"",
        "left:'(((",
    ];
    for style in odd {
        for tag in ["p", "div", "table", "h1", "ul"] {
            let _ = found(&format!(
                r#"<{tag} style='position:absolute;left:10px;top:10px;width:100px;{style}'>文字 abc <span style='{style}'>中</span></{tag}>"#
            ));
        }
    }
    for html in [
        "<",
        "<p",
        "<p style=\"",
        "</p></p>",
        "<p>a</section></div>b",
        "<table><tr><td colspan=99999 rowspan=99999>x",
    ] {
        let _ = check(html, Some("bogus"), "bogus");
        let _ = design_of(html);
    }
    let start = Instant::now();
    let many: String = (0..3_500)
        .map(|i| p(i % 700, 300, 20, "申し込みの案内"))
        .collect();
    let _ = found(&many);
    let _ = found(&p(0, 1, 20, &"長い文".repeat(10_000)));
    assert!(found(&"<div>".repeat(5_000))
        .iter()
        .all(|p| p.kind == Kind::Unmeasured));
    let over = found(&p(0, 300, 20, "案内").repeat(6_000));
    assert!(
        over.len() == 1 && over[0].detail.contains("多すぎる"),
        "{over:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "{:?}",
        start.elapsed()
    );
}
