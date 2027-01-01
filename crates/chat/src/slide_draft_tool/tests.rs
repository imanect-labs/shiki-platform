//! 下書きの作成・一部の差し替え・崩れの差し戻しのテスト。

use super::*;

fn slides_in(outcome: &ToolOutcome) -> Vec<(String, String)> {
    let doc = collab::slide::SlideDoc::from_json(&outcome.slide_drafts[0].content).expect("json");
    doc.slides.into_iter().map(|s| (s.html, s.notes)).collect()
}

/// 数枚ずつ作れる: append は同じ run の下書きの末尾へ足し、全枚数の下書きを出す（S5）。
#[tokio::test]
async fn appendは同じ実行の下書きに足して全枚数を出す() {
    let tool = SaveSlideTool::default();
    let first = tool
        .call(
            &ctx(),
            serde_json::json!({"name": "研修", "slides": [{"html": "<h1>1</h1>", "notes": "n1"}]}),
            None,
        )
        .await
        .expect("first");
    assert_eq!(slides_in(&first).len(), 1);
    let more = tool
        .call(
            &ctx(),
            serde_json::json!({"name": "研修", "append": true,
                "slides": [{"html": "<h1>2</h1>"}, {"html": "<h1>3</h1>", "notes": "n3"}]}),
            None,
        )
        .await
        .expect("append");
    let got = slides_in(&more);
    assert_eq!(got.len(), 3);
    assert!(got[0].0.contains('1') && got[0].1 == "n1");
    assert!(got[2].0.contains('3') && got[2].1 == "n3");
    assert!(
        more.content.contains("2 枚追加") && more.content.contains("計 3 枚"),
        "{}",
        more.content
    );
    // 同じ実行の中でも、番号を付けずに一部だけを送り直した呼び出しで、ほかの枚を消さない。
    let m = invalid(
        call(
            &tool,
            serde_json::json!({"name": "研修", "slides": [{"html": "<h1>x</h1>"}]}),
        )
        .await,
    );
    assert!(m.contains("今 3 枚"), "{m}");
    // 作り直すと言えば置き換える。
    let replaced = tool
        .call(
            &ctx(),
            serde_json::json!({"name": "研修", "rebuild": true, "slides": [{"html": "<h1>x</h1>"}]}),
            None,
        )
        .await
        .expect("replace");
    assert_eq!(slides_in(&replaced).len(), 1);
}

/// 先に作った下書きが無い append は作らない（前半の無い下書きで上書きしない）。
#[tokio::test]
async fn 先の下書きが無いappendは拒否する() {
    let tool = SaveSlideTool::default();
    let err = tool
        .call(
            &ctx(),
            serde_json::json!({"name": "研修", "append": true, "slides": [{"html": "<h1>2</h1>"}]}),
            None,
        )
        .await
        .expect_err("no base draft");
    assert!(matches!(err, ToolError::Invalid(m) if m.contains("全スライドを指定して")));
}

fn ctx() -> authz::AuthContext {
    authz::AuthContext::new(
        authz::Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: None,
        },
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    )
}

/// save_slide は保存せず下書き（slide_draft）を出す・確認ゲートは不要（Task 11.3）。
/// content は正規化スライド JSON で、HTML はサニタイズ済み・theme_id がメタに載る。
#[tokio::test]
async fn save_slideは書き込まず下書きを出しhtmlをサニタイズする() {
    let tool = SaveSlideTool::default();
    assert!(!tool.requires_confirmation(), "下書きは確認ゲート不要");
    let out = tool
        .call(
            &ctx(),
            serde_json::json!({
                "name": "提案書.slide",
                "theme_id": "warm",
                "slides": [
                    { "html": "<h1>表紙</h1><script>alert(1)</script>", "notes": "挨拶" },
                    { "html": "<h2>本題</h2>" }
                ]
            }),
            None,
        )
        .await
        .expect("call");
    assert!(!out.is_error);
    assert!(out.artifacts.is_empty(), "保存はしない（成果物を出さない）");
    assert_eq!(out.slide_drafts.len(), 1, "下書きを 1 件出す");
    let draft = &out.slide_drafts[0];
    assert_eq!(draft.name, "提案書", ".slide を落として持つ");
    let doc = collab::slide::SlideDoc::from_json(&draft.content).expect("正規化 JSON");
    assert_eq!(doc.slides.len(), 2);
    assert!(!doc.slides[0].html.contains("script"), "サニタイズ済み");
    assert!(doc.slides[0].html.contains("表紙"));
    assert_eq!(doc.slides[0].notes, "挨拶");
    assert_eq!(doc.meta.title.as_deref(), Some("提案書"));
    assert_eq!(
        doc.meta.extra.get("theme_id").map(String::as_str),
        Some("warm")
    );
}

/// 空名・空 slides・未知 theme_id は Invalid（モデルに自己修正を促す・fail-closed）。
#[tokio::test]
async fn save_slideは不正入力を拒否する() {
    let tool = SaveSlideTool::default();
    for input in [
        serde_json::json!({ "name": " ", "slides": [{ "html": "<h1>x</h1>" }] }),
        serde_json::json!({ "name": "a", "slides": [] }),
        serde_json::json!({ "name": "a", "theme_id": "bogus", "slides": [{ "html": "<h1>x</h1>" }] }),
    ] {
        let err = tool.call(&ctx(), input, None).await;
        assert!(matches!(err, Err(ToolError::Invalid(_))));
    }
}

/// 指針に無いクラス（作った部品）を使った下書きは、クラスの名前を挙げて差し戻す（素の文字に崩れるため）。
#[tokio::test]
async fn save_slideは指針に無いクラスを差し戻す() {
    let tool = SaveSlideTool::default();
    let funnel = r#"<section class="layout-content"><h2>歩留まり</h2><div class="funnel"><div class="funnel-stage"><p class="funnel-label">応募</p></div><div class="funnel-stage"></div></div></section>"#;
    let err = tool
        .call(
            &ctx(),
            serde_json::json!({ "name": "採用", "slides": [
                { "html": "<section class=\"layout-title\"><h1>表紙</h1></section>" },
                { "html": funnel }
            ] }),
            None,
        )
        .await;
    assert!(
        matches!(&err, Err(ToolError::Invalid(m)) if m.contains("funnel, funnel-stage, funnel-label") && m.contains("組み直して")),
        "{err:?}"
    );
    // 単位の無い数値のカードも、保存の前に差し戻す。
    let err = tool
        .call(
            &ctx(),
            serde_json::json!({ "name": "採用", "slides": [
                { "html": "<section class=\"layout-content\"><div class=\"cols\"><div class=\"card\"><p class=\"stat-value\">2時間</p></div></div></section>" }
            ] }),
            None,
        )
        .await;
    assert!(
        matches!(&err, Err(ToolError::Invalid(m)) if m.contains("「2時間」")),
        "{err:?}"
    );
    // 語彙の内側だけなら通る。
    let ok = tool
        .call(
            &ctx(),
            serde_json::json!({ "name": "採用", "slides": [
                { "html": "<section class=\"layout-content\"><div class=\"hbars\"><div class=\"hbar dim\"><div class=\"hbar-fill w-42\"></div></div></div></section>" }
            ] }),
            None,
        )
        .await;
    assert!(ok.is_ok(), "{ok:?}");
}

/// description にテーマカタログ（閉集合）とデザイン指針が焼き込まれる（design §4.8.3）。
#[test]
fn ツールdescriptionにテーマ語彙が載る() {
    let save = SaveSlideTool::default();
    for t in THEMES.iter() {
        assert!(Tool::description(&save).contains(&t.id));
    }
    assert!(Tool::description(&save).contains("1280×720"));
    assert!(Tool::description(&save).contains("保存しない"));
}

/// 自由なデザインの 1 枚（見出しと本文。`top` は本文の上の位置）。
fn free(title: &str, top: i32) -> serde_json::Value {
    serde_json::json!({
        "html": format!(
            r#"<section class="layout-free"><h2 style="position:absolute;left:72px;top:64px;width:1100px;font-size:40px;line-height:1.3;color:#1f2a30">{title}</h2><p style="position:absolute;left:72px;top:{top}px;width:600px;font-size:22px;line-height:1.6;color:#1f2a30">新入社員研修の 1 日目で使う。</p></section>"#
        ),
        "bg": "#f6f1e7",
    })
}

async fn call(tool: &SaveSlideTool, input: serde_json::Value) -> Result<ToolOutcome, ToolError> {
    tool.call(&ctx(), input, None).await
}

fn doc_in(outcome: &ToolOutcome) -> SlideDoc {
    SlideDoc::from_json(&outcome.slide_drafts[0].content).expect("json")
}

fn invalid(result: Result<ToolOutcome, ToolError>) -> String {
    match result {
        Err(ToolError::Invalid(m)) => m,
        other => panic!("差し戻されない: {other:?}"),
    }
}

/// 自由なデザインは theme_id を持たず、地の色を持ち、自動のページ番号を付けない。テーマは今までどおり。
#[tokio::test]
async fn 自由なデザインとテーマの下書きを作る() {
    let tool = SaveSlideTool::default();
    let out = call(
        &tool,
        serde_json::json!({"name": "研修", "slides": [free("相談は早いほど小さい", 160)]}),
    )
    .await
    .expect("free");
    let doc = doc_in(&out);
    assert_eq!(
        doc.slides[0].bg,
        Some(serde_json::json!({"color": "#f6f1e7"}))
    );
    assert_eq!(
        doc.meta.extra.get("page_numbers").map(String::as_str),
        Some("off")
    );
    assert!(!doc.meta.extra.contains_key("theme_id"));
    assert!(out.slide_drafts[0].issues.is_empty() && out.slide_drafts[0].changed.is_none());

    // テーマは、先に theme_id だけで呼ぶと書き方が返る（下書きは作らない）。
    let guide = call(
        &tool,
        serde_json::json!({"name": "案内", "theme_id": "warm"}),
    )
    .await
    .expect("guide");
    assert!(guide.slide_drafts.is_empty());
    assert!(guide.content.contains("stat-value") && guide.content.contains("layout-title"));
    let out = call(
        &tool,
        serde_json::json!({"name": "案内", "theme_id": "warm",
        "slides": [{"html": "<section class=\"layout-title\"><h1>新商品の案内</h1></section>"}]}),
    )
    .await
    .expect("theme");
    let doc = doc_in(&out);
    assert_eq!(
        doc.meta.extra.get("theme_id").map(String::as_str),
        Some("warm")
    );
    assert!(!doc.meta.extra.contains_key("page_numbers"));

    // 自由なデザインに付いた theme_id は持たせず、結果の文で伝える。2 つの作り方の混在は差し戻す。
    let out = call(
        &tool,
        serde_json::json!({"name": "余分", "theme_id": "warm", "slides": [free("題", 160)]}),
    )
    .await
    .expect("theme_id を無視する");
    assert!(!doc_in(&out).meta.extra.contains_key("theme_id"));
    assert!(out.content.contains("theme_id は使っていません"));
    let mixed = call(
        &tool,
        serde_json::json!({"name": "混在", "slides": [free("題", 160), {"html": "<section class=\"layout-title\"><h1>x</h1></section>"}]}),
    )
    .await;
    assert!(invalid(mixed).contains("混ざっています"));
    let bg = call(
        &tool,
        serde_json::json!({"name": "色", "slides": [{"html": "<p>x</p>", "bg": "url(x)"}]}),
    )
    .await;
    assert!(invalid(bg).contains("#rrggbb"));
}

/// 数値の列のクラス（num）は、テーマの表だけに求める。
#[tokio::test]
async fn 自由なデザインの表にはテーマのクラスを求めない() {
    let table = |class: &str, style: &str| {
        format!(
            r#"<section class="{class}"><table style="{style}"><tr><th>店舗</th><th>件数</th></tr><tr><td>駅前</td><td>1,250件</td></tr><tr><td>本店</td><td>980件</td></tr></table></section>"#
        )
    };
    let tool = SaveSlideTool::default();
    let save = |html: String| {
        call(
            &tool,
            serde_json::json!({"name": "件数", "slides": [{"html": html}]}),
        )
    };
    let style = "position:absolute;left:80px;top:80px;width:600px;font-size:20px;color:#111111";
    assert!(save(table("layout-free", style)).await.is_ok());
    assert!(invalid(save(table("layout-content", "")).await).contains("num"));
}

/// 崩れはまとめて返し、2 回で止めて受け取り、残りを利用者に伝えさせる。
#[tokio::test]
async fn 崩れの差し戻しは二回で止まり残りを伝える() {
    let tool = SaveSlideTool::default();
    let bad = serde_json::json!({"name": "研修", "slides": [free("表紙", 160), free("本文が見出しに重なる", 70), free("下に出る", 700)]});
    for _ in 0..2 {
        let m = invalid(call(&tool, bad.clone()).await);
        assert!(
            m.contains("slides の 2 枚目: ") && m.contains("が重なる"),
            "{m}"
        );
        assert!(
            m.contains("slides の 3 枚目: ") && m.contains("スライドの下へ"),
            "{m}"
        );
        assert!(m.contains("直し方: "), "{m}");
    }
    let out = call(&tool, bad.clone()).await.expect("3 回目は受け取る");
    assert!(
        out.content.contains("必ず伝えてください") && out.content.contains("- 2 枚目: "),
        "{}",
        out.content
    );
    let issues = &out.slide_drafts[0].issues;
    assert!(
        issues.len() >= 2 && issues[0].starts_with("2 枚目: "),
        "{issues:?}"
    );
    // 足した分だけを調べ、残っている崩れは今の番号で伝え続ける。
    let more = call(
        &tool,
        serde_json::json!({"name": "研修", "append": true, "slides": [free("まとめ", 160)]}),
    )
    .await
    .expect("append");
    assert_eq!(more.slide_drafts[0].issues.len(), issues.len());
    // 直せば消える。
    let fixed = call(&tool, serde_json::json!({"name": "研修", "slides": [
        {"number": 2, "html": free("直した", 160)["html"]}, {"number": 3, "html": free("直した", 160)["html"]}]}))
        .await
        .expect("fix");
    assert!(
        fixed.slide_drafts[0].issues.is_empty(),
        "{:?}",
        fixed.slide_drafts[0].issues
    );
}

fn history(doc: &str) -> DraftShelf {
    let old = serde_json::json!({"name": "研修", "content": r#"{"version":1,"slides":[{"html":"<h1>古い</h1>"}]}"#});
    let new = serde_json::json!({"name": "研修", "content": doc});
    DraftShelf::from_history([
        &old,
        &new,
        &serde_json::json!({"name": "壊れた", "content": "{"}),
    ])
}

/// 履歴の上限より長い下書きでも、次の発話で 1 枚だけを直せて、ほかは id も中身もそのまま残る。
#[tokio::test]
async fn 長い下書きの一枚だけを直してもほかは変わらない() {
    let first = SaveSlideTool::default();
    let slides: Vec<_> = (1..=6)
        .map(|n| {
            let mut s = free(&format!("{n} 日目の進め方"), 160);
            let html = s["html"].as_str().expect("html").replace("</section>", &format!("{}</section>", "<div style=\"position:absolute;left:0px;top:0px;width:10px;height:10px\"></div>".repeat(30)));
            s["html"] = html.into();
            s["notes"] = format!("話す内容 {n}").into();
            s
        })
        .collect();
    let out = call(
        &first,
        serde_json::json!({"name": "研修", "slides": slides}),
    )
    .await
    .expect("create");
    let content = out.slide_drafts[0].content.clone();
    let before = doc_in(&out);
    assert!(content.chars().count() > 8_000);

    let draft = serde_json::json!({"name": "研修", "content": content});
    let text = history_text(&draft, &[], 8_000).expect("目次");
    let later = [ContentBlock::SlideDraft {
        draft: draft.clone(),
    }];
    assert!(
        history_text(&draft, &later, 8_000).is_none(),
        "最後の 1 つだけを載せる"
    );
    assert!(
        text.contains("3. 3 日目の進め方（自由なデザイン・") && text.contains("slide.read"),
        "{text}"
    );
    assert!(text.chars().count() < 1_000, "本文は載せない");

    let tool = SaveSlideTool::new(Arc::new(history(&content)));
    // 番号を付けずに 1 枚だけを送っても、全部が置き換わらない。
    let m = invalid(
        call(
            &tool,
            serde_json::json!({"name": "研修", "slides": [free("直した", 160)]}),
        )
        .await,
    );
    assert!(m.contains("今 6 枚") && m.contains("number"), "{m}");
    let out = call(
        &tool,
        serde_json::json!({"name": "研修.slide", "slides": [
        {"number": 3, "html": free("3 日目を直した", 160)["html"]}]}),
    )
    .await
    .expect("replace");
    let after = doc_in(&out);
    assert_eq!(after.slides.len(), 6);
    for (i, (a, b)) in before.slides.iter().zip(&after.slides).enumerate() {
        assert_eq!(a.id, b.id);
        assert_eq!(a == b, i != 2, "{i}");
    }
    assert!(after.slides[2].html.contains("3 日目を直した"));
    assert_eq!(
        (&after.slides[2].notes, &after.slides[2].bg),
        (&before.slides[2].notes, &before.slides[2].bg)
    );
    assert_eq!(after.meta, before.meta);
    assert_eq!(
        out.slide_drafts[0].changed,
        Some(vec![before.slides[2].id.clone()])
    );
}

/// 途中への追加・削除は変える前の番号で数え、範囲の外・作り方の混在・曖昧な指定は差し戻す。
#[tokio::test]
async fn 途中への追加と削除() {
    let doc = |titles: &[&str]| {
        let slides: Vec<_> = titles
            .iter()
            .map(|t| serde_json::json!({"id": t, "html": free(t, 160)["html"]}))
            .collect();
        serde_json::json!({"version": 1, "slides": slides}).to_string()
    };
    let titles = |out: &ToolOutcome| -> Vec<String> {
        doc_in(out)
            .slides
            .iter()
            .map(|s| heading(&s.html))
            .collect()
    };
    let tool = SaveSlideTool::new(Arc::new(history(&doc(&["A", "B", "C"]))));
    let insert = |title: &str, after: usize| serde_json::json!({"after": after, "html": free(title, 160)["html"]});
    let out = call(&tool, serde_json::json!({"name": "研修", "slides": [insert("X", 1), insert("先頭", 0), insert("Y", 1)], "remove": [2]}))
        .await
        .expect("insert");
    assert_eq!(titles(&out), ["先頭", "A", "X", "Y", "C"]);
    assert!(out.slide_drafts[0]
        .changed
        .as_ref()
        .is_some_and(|c| c.contains(&"B".to_string())));
    for (input, want) in [
        (
            serde_json::json!({"name": "研修", "slides": [{"number": 9, "html": free("Z", 160)["html"]}]}),
            "9 枚目はありません",
        ),
        (
            serde_json::json!({"name": "研修", "remove": [0]}),
            "0 枚目はありません",
        ),
        (
            serde_json::json!({"name": "研修", "remove": [1, 2, 3, 4, 5]}),
            "1 枚も残りません",
        ),
        (
            serde_json::json!({"name": "研修", "slides": [{"number": 1, "html": "<section class=\"layout-content\"><h2>x</h2></section>"}]}),
            "自由なデザインで作られて",
        ),
        (
            serde_json::json!({"name": "研修", "slides": [{"number": 1, "html": free("Z", 160)["html"]}, free("W", 160)]}),
            "すべてに number",
        ),
        (
            serde_json::json!({"name": "無い", "remove": [1]}),
            "見つからない",
        ),
    ] {
        let m = invalid(call(&tool, input).await);
        assert!(m.contains(want), "{m}");
    }
    let out = call(&tool, serde_json::json!({"name": "研修", "rebuild": true, "theme_id": "navy", "slides": [{"html": "<section class=\"layout-title\"><h1>作り直し</h1></section>"}]}))
        .await
        .expect("rebuild");
    assert_eq!(titles(&out), ["作り直し"]);
    assert_eq!(
        doc_in(&out).meta.extra.get("theme_id").map(String::as_str),
        Some("navy")
    );
}
