//! PDF -> per-page text spans via `pdftotext -bbox` (poppler). The word box
//! height is a font-size proxy, which the cleaner uses to drop footnotes/headers.

use crate::clean::Span;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::process::Command;

/// Poppler emits the outline after all pages. Entries have page destinations,
/// but no vertical coordinates. Keep the first (outermost) label on a page.
pub fn outline(pdf: &str, pages: usize, depth: u8) -> BTreeMap<usize, String> {
    if depth == 0 {
        return BTreeMap::new();
    }
    // The outline is document-wide even if Poppler converts only page one.
    let Ok(out) = Command::new("pdftohtml")
        .args(["-xml", "-i", "-stdout", "-q", "-l", "1", pdf])
        .output()
    else {
        return BTreeMap::new();
    };
    if !out.status.success() {
        return BTreeMap::new();
    }
    parse_outline(&String::from_utf8_lossy(&out.stdout), pages, depth)
}

fn parse_outline(xml: &str, pages: usize, depth: u8) -> BTreeMap<usize, String> {
    let mut marks = BTreeMap::new();
    let Some(start) = xml.find("<outline>") else {
        return marks;
    };
    let dom = scraper::Html::parse_fragment(&xml[start..]);
    let selector = scraper::Selector::parse("item[page]").unwrap();
    for item in dom.select(&selector) {
        let level = item
            .ancestors()
            .filter_map(scraper::ElementRef::wrap)
            .filter(|e| e.value().name() == "outline")
            .count();
        if !(1..=usize::from(depth)).contains(&level) {
            continue;
        }
        let Some(page) = item.attr("page").and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        let label = crate::clean::squeeze(&item.text().collect::<String>());
        if (1..=pages).contains(&page) && !label.is_empty() {
            marks.entry(page).or_insert(label);
        }
    }
    // A lone mark (often just the title, or many links to the same page)
    // isn't enough evidence to suppress all layout-based chapter breaks.
    if marks.len() < 2 {
        marks.clear();
    }
    marks
}

fn attr(line: &str, name: &str) -> Option<f64> {
    let key = format!("{name}=\"");
    let i = line.find(&key)? + key.len();
    let rest = &line[i..];
    let j = rest.find('"')?;
    rest[..j].parse::<f64>().ok().filter(|v| v.is_finite())
}

fn unescape(s: &str) -> String {
    scraper::Html::parse_fragment(s)
        .root_element()
        .text()
        .collect()
}

/// Extract spans grouped by page. Coordinates are top-down (yMin from top).
pub fn extract(pdf: &str) -> Result<Vec<Vec<Span>>> {
    let out = Command::new("pdftotext")
        .args(["-bbox", pdf, "-"])
        .output()
        .context("pdftotext failed to run (is poppler installed?)")?;
    anyhow::ensure!(
        out.status.success(),
        "pdftotext failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let xml = String::from_utf8_lossy(&out.stdout);
    let mut pages: Vec<Vec<Span>> = vec![];
    let mut cur: Vec<Span> = vec![];
    let mut in_page = false;
    for line in xml.lines() {
        let l = line.trim();
        if l.starts_with("<page") {
            if in_page {
                pages.push(std::mem::take(&mut cur));
            }
            in_page = true;
        } else if l.starts_with("<word") {
            let (Some(xmin), Some(ymin), Some(_xmax), Some(ymax)) = (
                attr(l, "xMin"),
                attr(l, "yMin"),
                attr(l, "xMax"),
                attr(l, "yMax"),
            ) else {
                continue;
            };
            let text = match (l.find('>'), l.rfind("</word>")) {
                (Some(a), Some(b)) if b > a + 1 => unescape(&l[a + 1..b]),
                _ => continue,
            };
            cur.push(Span {
                text,
                size: ymax - ymin,
                x: xmin,
                y: ymin,
            });
        }
    }
    if in_page {
        pages.push(cur);
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_outline_ignores_bad_destinations_and_preserves_parent() {
        let xml = r#"<outline><item page="1">A &amp; B</item>
        <outline><item page="1">also A</item><item page="2">Sub</item></outline>
        <item page="4">Last</item><item page="0">Bad</item><item page="5">Bad</item></outline>"#;
        let top = parse_outline(xml, 4, 1);
        assert_eq!(top.len(), 2);
        assert_eq!(top[&1], "A & B");
        let nested = parse_outline(xml, 4, 2);
        assert_eq!(nested[&1], "A & B");
        assert_eq!(nested[&2], "Sub");
        assert!(parse_outline(xml, 4, 0).is_empty());
        assert!(parse_outline(xml, 1, 2).is_empty());
    }
    #[test]
    fn entities_decode_once_including_numeric_unicode() {
        assert_eq!(
            unescape("A &amp; B &amp;lt; &#x2014; &lt;tag&gt;"),
            "A & B &lt; — <tag>"
        );
    }
}
