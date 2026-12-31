//! Turning positioned glyphs back into text, and searching inside it.
//!
//! Rendering and text extraction share one interpreter, so the text AcroForge
//! searches is exactly the text it draws — no second parser, no drift.

use acroforge_cos::Result;
use acroforge_render::TextItem;

use crate::session::Session;

/// One match inside a page.
#[derive(Clone, Debug)]
pub struct Hit {
    pub page: usize,
    /// Byte offset of the match inside the page's extracted text.
    pub start: usize,
    pub end: usize,
    /// A short excerpt around the match, for the results list.
    pub line: String,
}

/// Rebuild readable text from positioned glyphs.
///
/// Glyphs are emitted one per character, in content-stream order, positioned in
/// device pixels with `y` growing downward. Grouping them by `y` and filling
/// horizontal gaps recovers the visual lines and the word breaks between them.
pub fn items_to_text(items: &[TextItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut order: Vec<&TextItem> = items.iter().collect();
    order.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut out = String::with_capacity(order.len() + 64);
    let mut prev: Option<&TextItem> = None;
    for item in order {
        if let Some(p) = prev {
            let size = p.size.max(item.size).max(1.0);
            let dy = (item.y - p.y).abs();
            if dy > size * 0.6 {
                // A new line. Blank lines are worth keeping when the gap is
                // more than two lines deep, which is how paragraph breaks
                // survive in generated text.
                if dy > size * 2.2 {
                    out.push('\n');
                }
                out.push('\n');
            } else if item.x - p.end_x > size * 0.18 {
                out.push(' ');
            }
        }
        out.push_str(&item.text);
        prev = Some(item);
    }
    out
}

/// All occurrences of `needle` in `text`, as byte ranges.
pub fn find_all(text: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        return text
            .match_indices(needle)
            .map(|(i, m)| (i, i + m.len()))
            .collect();
    }

    // Case-insensitive: lower-case a copy and remember where each lowered
    // stretch came from, so offsets still index the original. Fold final Greek
    // sigma (ς) to medial sigma (σ) on both sides so "ΟΣ" matches both "ΟΣ"
    // and "ος" consistently with per-character lowercasing.
    let mut lowered = String::with_capacity(text.len());
    let mut offsets: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (i, ch) in text.char_indices() {
        offsets.push((lowered.len(), i));
        for lc in fold_case_char(ch) {
            lowered.push(lc);
        }
    }
    offsets.push((lowered.len(), text.len()));

    let mut want = String::with_capacity(needle.len());
    for ch in needle.chars() {
        for lc in fold_case_char(ch) {
            want.push(lc);
        }
    }
    lowered
        .match_indices(&want)
        .map(|(i, m)| {
            let start = map_back(text, &offsets, i);
            let end = map_back(text, &offsets, i + m.len());
            if end <= start {
                return None;
            }
            Some((start, start.max(end.min(text.len()))))
        })
        .flatten()
        .collect()
}

fn fold_case_char(ch: char) -> impl Iterator<Item = char> {
    ch.to_lowercase()
        .map(|lc| if lc == '\u{03C2}' { '\u{03C3}' } else { lc })
}

fn map_back(text: &str, offsets: &[(usize, usize)], pos: usize) -> usize {
    let idx = offsets.partition_point(|&(low, _)| low <= pos);
    if idx == 0 {
        return 0;
    }
    let (low, orig) = offsets[idx - 1];
    let mut at = (orig + (pos - low)).min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The line containing a byte offset.
fn line_at(text: &str, at: usize) -> String {
    let start = text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = text[at..].find('\n').map(|i| at + i).unwrap_or(text.len());
    text[start..end].trim().to_string()
}

fn make_hit(page: usize, text: &str, start: usize, end: usize) -> Hit {
    let line = line_at(text, start);
    Hit {
        page,
        start,
        end,
        line: if line.len() > 240 {
            let mut s: String = line.chars().take(240).collect();
            s.push('…');
            s
        } else {
            line
        },
    }
}

/// Search every page, returning matches in reading order.
pub fn search(session: &Session, needle: &str, case_sensitive: bool) -> Result<Vec<Hit>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for index in 0..session.page_count() {
        let items = session.page_text(index)?;
        let text = items_to_text(&items);
        for (start, end) in find_all(&text, needle, case_sensitive) {
            hits.push(make_hit(index, &text, start, end));
        }
    }
    Ok(hits)
}

/// Search one page only — what the find bar uses while typing.
pub fn search_page(
    session: &Session,
    page: usize,
    needle: &str,
    case_sensitive: bool,
) -> Result<Vec<Hit>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let items = session.page_text(page)?;
    let text = items_to_text(&items);
    Ok(find_all(&text, needle, case_sensitive)
        .into_iter()
        .map(|(s, e)| make_hit(page, &text, s, e))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_occurrence() {
        let text = "The quick brown fox. The Quick blue fox.";
        let hits = find_all(text, "The", false);
        assert_eq!(hits.len(), 2);
        assert_eq!(&text[hits[1].0..hits[1].1], "The");
        assert_eq!(find_all(text, "The", true).len(), 2);
        assert_eq!(find_all(text, "the", true).len(), 0);
        assert_eq!(find_all(text, "Quick", true).len(), 1);
        assert!(find_all(text, "", false).is_empty());
    }

    #[test]
    fn reports_the_containing_line() {
        let text = "alpha\nbeta gamma beta\ndelta";
        let hit = make_hit(0, text, 8, 12);
        assert_eq!(hit.line, "beta gamma beta");
        assert_eq!(hit.page, 0);
    }

    #[test]
    fn blank_document_text_is_searchable() {
        let session = Session::from_bytes(crate::blank_document(), None).unwrap();
        let hits = search(&session, "acroforge", false).unwrap();
        assert!(!hits.is_empty(), "the generated page says AcroForge");
        assert_eq!(hits[0].page, 0);
    }

    #[test]
    fn case_insensitive_greek_final_sigma_matches() {
        let upper = "ΛΟΓΟΣ";
        let lower = "λόγος";
        let hits_u = find_all(upper, "ΟΣ", false);
        assert_eq!(hits_u.len(), 1);
        assert_eq!(&upper[hits_u[0].0..hits_u[0].1], "ΟΣ");

        let hits_l = find_all(lower, "ΟΣ", false);
        assert_eq!(hits_l.len(), 1);
        assert_eq!(&lower[hits_l[0].0..hits_l[0].1], "ος");

        let hits_rev = find_all(upper, "ος", false);
        assert_eq!(hits_rev.len(), 1);
        assert_eq!(&upper[hits_rev[0].0..hits_rev[0].1], "ΟΣ");
    }
}
