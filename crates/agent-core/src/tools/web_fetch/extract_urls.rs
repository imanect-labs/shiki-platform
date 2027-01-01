//! リンクと画像の相対 URL を絶対 URL にする。
//!
//! ふだんは本文特定（`dom_smoothie`）が行う。本文特定を省くときと、URL を書き換える手間が
//! [`MAX_URL_BYTES`] を超えるページでは、ここで上限を掛けて行う。上限を超えたぶんは行き先だけを外し、
//! リンクの文字と画像の説明は残す。

use dom_query::{Document, NodeRef};
use url::Url;

use super::extract_limits;

/// 相対 URL の解決で読み書きしてよい長さの合計（256KiB までのページ・バイト。長いページは比例して広げる）。
const MAX_URL_BYTES: usize = 4 * 1024 * 1024;

/// URL を持つ要素と属性。
const URL_ATTRS: [(&str, &str); 2] = [("a[href]", "href"), ("img[src]", "src")];

/// 相対 URL を解決する。`scored` は本文特定を行うか、`bytes` は元の HTML の長さ。
pub(super) fn resolve(doc: &Document, url: &str, scored: bool, bytes: usize) {
    resolve_within(
        doc,
        url,
        scored,
        extract_limits::scaled(MAX_URL_BYTES, bytes),
    );
}

fn resolve_within(doc: &Document, url: &str, scored: bool, max_bytes: usize) {
    let Ok(page) = Url::parse(url) else {
        return;
    };
    let base_tag = doc.select("base[href]").first().attr("href");
    let base = base_tag
        .and_then(|href| page.join(href.trim()).ok())
        .unwrap_or_else(|| page.clone());
    if scored && total_bytes(doc, &base) <= max_bytes {
        return;
    }
    let mut room = max_bytes;
    for (selector, name) in URL_ATTRS {
        for node in doc.select(selector).nodes() {
            let Some(value) = node.attr(name) else {
                continue;
            };
            let value = value.trim();
            // 取得したページの中へのリンクは、単体では開けないのでそのまま残す。
            if !is_relative(value) || (value.starts_with('#') && base == page) {
                continue;
            }
            let resolved = room
                .checked_sub(base.as_str().len() + value.len())
                .and_then(|left| {
                    room = left;
                    base.join(value).ok()
                });
            match resolved {
                Some(absolute) => node.set_attr(name, absolute.as_str()),
                None => node.remove_attr(name),
            }
        }
    }
    // ここで解決したので、本文特定には解決させない。srcset は Markdown に出ない。
    doc.select("base").remove();
    doc.select("[srcset]").remove_attr("srcset");
}

/// すべての相対 URL を解決するときの、読み書きの長さの合計。
fn total_bytes(doc: &Document, base: &Url) -> usize {
    let base = base.as_str().len();
    let attrs = URL_ATTRS.into_iter().flat_map(|(selector, name)| {
        let nodes = doc.select(selector);
        let values = nodes
            .nodes()
            .iter()
            .filter_map(|n: &NodeRef<'_>| n.attr(name));
        let bytes = values.map(|v| {
            let value = v.trim();
            if is_relative(value) {
                base + value.len()
            } else {
                value.len()
            }
        });
        bytes.collect::<Vec<_>>()
    });
    // srcset は候補ごとに解決される。
    let srcsets = doc.select("[srcset]");
    let srcsets = srcsets.nodes().iter().filter_map(|n| n.attr("srcset"));
    let srcsets = srcsets.map(|v| v.len() + base * (1 + v.matches(',').count()));
    attrs.chain(srcsets).fold(0, usize::saturating_add)
}

fn is_relative(value: &str) -> bool {
    !value.is_empty() && Url::parse(value) == Err(url::ParseError::RelativeUrlWithoutBase)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const PAGE: &str = "https://example.com/docs/a/";

    fn attrs(doc: &Document, selector: &str, name: &str) -> Vec<String> {
        let nodes = doc.select(selector);
        let values = nodes.nodes().iter();
        values
            .map(|n| n.attr(name).map_or_else(String::new, |v| v.to_string()))
            .collect()
    }

    #[test]
    fn urls_are_resolved_against_the_page_and_its_base() {
        let resolve = |head: &str| {
            let doc = Document::from(format!(
                "<head>{head}</head><body><a href=\"b?q=1\"></a><a href=\" /c \"></a><a href=\"#s\"></a>\
                 <a href=\"https://other.example/d\"></a><a href=\"mailto:a@example.com\"></a>\
                 <img src=\"../i.png\"><img src=\"//cdn.example/j.png\"></body>"
            ));
            resolve_within(&doc, PAGE, false, usize::MAX);
            (attrs(&doc, "a", "href"), attrs(&doc, "img", "src"))
        };
        let (links, images) = resolve("");
        assert_eq!(
            links,
            [
                "https://example.com/docs/a/b?q=1",
                "https://example.com/c",
                "#s",
                "https://other.example/d",
                "mailto:a@example.com"
            ]
        );
        assert_eq!(
            images,
            [
                "https://example.com/docs/i.png",
                "https://cdn.example/j.png"
            ]
        );
        // 基準が別のページなら、`#…` はそのページの中への行き先になる。
        let (links, images) = resolve("<base href=\"/base/\">");
        assert_eq!(links[0], "https://example.com/base/b?q=1");
        assert_eq!(links[2], "https://example.com/base/#s");
        assert_eq!(images[0], "https://example.com/i.png");
    }

    /// 上限ちょうどまでは解決し、超えたぶんは行き先だけを外す。絶対 URL は残る。
    #[test]
    fn urls_over_the_limit_lose_only_their_destination() {
        let html =
            "<a href=\"x\">一</a><a href=\"y\">二</a><a href=\"https://other.example/\">三</a>\
                    <img src=\"z\" alt=\"図\" srcset=\"z 1x, z 2x\">";
        let one = PAGE.len() + 1;
        let resolve = |max_bytes: usize| {
            let doc = Document::from(html);
            resolve_within(&doc, PAGE, false, max_bytes);
            assert_eq!(doc.select("a").text().as_ref(), "一二三");
            assert_eq!(attrs(&doc, "img", "alt"), ["図"]);
            (attrs(&doc, "a", "href"), attrs(&doc, "img", "src"))
        };
        let (x, y, z) = (format!("{PAGE}x"), format!("{PAGE}y"), format!("{PAGE}z"));
        let other = "https://other.example/".to_string();
        assert_eq!(
            resolve(one * 3),
            (vec![x.clone(), y.clone(), other.clone()], vec![z])
        );
        assert_eq!(
            resolve(one * 3 - 1),
            (vec![x.clone(), y, other.clone()], vec![String::new()])
        );
        assert_eq!(
            resolve(one),
            (vec![x, String::new(), other], vec![String::new()])
        );
    }

    /// 本文特定を行うときは任せる。ただし手間が上限を超えるページでは、先にここで解決する。
    #[test]
    fn scoring_resolves_urls_unless_they_exceed_the_limit() {
        let html = "<head><base href=\"/base/\"></head><a href=\"x\">一</a><img src=\"z\" srcset=\"z 1x, z 2x\">";
        let base = Url::parse("https://example.com/base/").unwrap();
        let total = total_bytes(&Document::from(html), &base);
        // 2 つの属性と、srcset の 2 つの候補。
        let length = base.as_str().len();
        assert_eq!(total, (length + 1) * 2 + length * 2 + "z 1x, z 2x".len());

        let doc = Document::from(html);
        resolve_within(&doc, PAGE, true, total);
        assert_eq!(doc.html(), Document::from(html).html());

        let doc = Document::from(html);
        resolve_within(&doc, PAGE, true, total - 1);
        assert_eq!(attrs(&doc, "a", "href"), ["https://example.com/base/x"]);
        assert!(!doc.select("base, [srcset]").exists());
    }
}
