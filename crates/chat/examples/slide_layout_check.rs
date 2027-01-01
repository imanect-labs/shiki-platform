//! 自由なデザインの崩れの検査を 1 つのファイルに掛ける（`eval/slide-layout` から呼ぶ）。
//!
//! 引数は `.slide` の正規化 JSON のパスか、`templates`（公式テンプレートの全スライド・全配色）。
//! 出力は 1 枚ごとの `{deck, index, design, bg, html, problems}` の JSON 配列で、`html` はサニタイズ済み。
#![allow(clippy::print_stdout, clippy::expect_used)]

use chat::slide_layout::{check, design_of, Design};
use serde_json::{json, Value};
use store_catalog::{Catalog, TemplateBody, TemplateFormat};

fn slides(deck: &str, content: &Value, out: &mut Vec<Value>) {
    for (i, slide) in content["slides"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let html = collab::slide::sanitize_html(slide["html"].as_str().unwrap_or_default());
        let bg = slide["bg"]["color"].as_str();
        let free = design_of(&html) == Design::Free;
        let problems: Vec<Value> = if free {
            check(&html, bg, "#ffffff")
                .problems
                .into_iter()
                .map(|p| json!({ "kind": format!("{:?}", p.kind), "text": p.text, "detail": p.detail }))
                .collect()
        } else {
            Vec::new()
        };
        out.push(json!({
            "deck": deck, "index": i + 1, "design": if free { "free" } else { "theme" },
            "bg": bg, "html": html, "problems": problems,
        }));
    }
}

fn main() {
    let mut out = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg != "templates" {
            let text = std::fs::read_to_string(&arg).expect("読めないファイル");
            slides(&arg, &serde_json::from_str(&text).expect("JSON"), &mut out);
            continue;
        }
        let catalog = Catalog::bundled();
        for t in catalog.templates(Some(TemplateFormat::Slide), "") {
            let detail = catalog.template(&t.id, None).expect("テンプレート");
            if let TemplateBody::Slide { content, .. } = detail.body {
                slides(&t.id, &content, &mut out);
            }
        }
    }
    println!("{}", serde_json::to_string(&out).expect("JSON"));
}
