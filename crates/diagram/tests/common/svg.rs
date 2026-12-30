//! 確認用の SVG。テストからだけ使う（製品の公開の関数にはしない）。

#![allow(dead_code)]

use std::fmt::Write;

use diagram::{CheckedDiagram, Direction, Layout, Rect};

/// 文字を SVG に埋め込める形にする。
pub(crate) fn escape(s: &str) -> String {
    s.chars().fold(String::new(), |mut out, c| {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
        out
    })
}

const COLORS: [&str; 8] = [
    "#1f5fa8", "#b4431f", "#2d7d46", "#7a3fa0", "#a87400", "#0f7f86", "#b0306a", "#55606e",
];

fn rect(out: &mut String, r: &Rect, style: &str) {
    let _ = write!(
        out,
        r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" {style}/>"#,
        r.x, r.y, r.width, r.height
    );
}

fn text(out: &mut String, r: &Rect, font: f64, color: &str, s: &str) {
    let _ = write!(
        out,
        r#"<text x="{:.2}" y="{:.2}" font-size="{font}" fill="{color}" text-anchor="middle">{}</text>"#,
        r.x + r.width / 2.0,
        r.y + r.height / 2.0 + font * 0.36,
        escape(s)
    );
}

/// 線ごとに色を変え、矢印は線の向きのとおりに付ける。
pub(crate) fn svg(d: &CheckedDiagram, l: &Layout) -> String {
    let src = d.diagram();
    let (w, h) = (l.size.width, l.size.height);
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0}" height="{h:.0}" viewBox="0 0 {w:.2} {h:.2}" font-family="IPAPGothic, sans-serif">"#
    );
    out.push_str("<defs>");
    for (i, c) in COLORS.iter().enumerate() {
        let _ = write!(
            out,
            r#"<marker id="a{i}" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="{c}"/></marker>"#
        );
    }
    out.push_str("</defs>");
    rect(
        &mut out,
        &Rect {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        },
        r##"fill="#fff""##,
    );
    for g in &l.groups {
        rect(
            &mut out,
            &g.rect,
            r##"fill="#f4f6f9" stroke="#9aa5b4" stroke-dasharray="5 3" rx="6""##,
        );
    }
    for (i, e) in l.edges.iter().enumerate() {
        let direction = src.edges.iter().find(|s| s.id == e.id).unwrap().direction;
        let points: Vec<String> = e
            .points
            .iter()
            .map(|p| format!("{:.2},{:.2}", p.x, p.y))
            .collect();
        let k = i % COLORS.len();
        let _ = write!(
            out,
            r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="1.5" {} {}/>"#,
            points.join(" "),
            COLORS[k],
            if direction == Direction::Undirected {
                String::new()
            } else {
                format!(r#"marker-end="url(#a{k})""#)
            },
            if direction == Direction::TwoWay {
                format!(r#"marker-start="url(#a{k})""#)
            } else {
                String::new()
            },
        );
    }
    let texts = d.edge_texts();
    for (i, e) in l.edges.iter().enumerate() {
        if let Some(r) = &e.text {
            rect(&mut out, r, r##"fill="#fff" fill-opacity="0.94" rx="2""##);
            let shown = texts.iter().find(|t| t.edge_id == e.id).unwrap();
            text(&mut out, r, 11.0, COLORS[i % COLORS.len()], &shown.text);
        }
    }
    for g in &l.groups {
        let name = &src.groups.iter().find(|s| s.id == g.id).unwrap().name;
        text(&mut out, &g.name, 12.0, "#4a5566", name);
    }
    for n in &l.nodes {
        let name = &src.nodes.iter().find(|s| s.id == n.id).unwrap().name;
        rect(
            &mut out,
            &n.rect,
            r##"fill="#fffdf5" stroke="#333" stroke-width="1.2" rx="5""##,
        );
        text(&mut out, &n.rect, 14.0, "#111", name);
    }
    out.push_str("</svg>");
    out
}
