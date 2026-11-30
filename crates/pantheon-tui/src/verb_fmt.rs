//! Shared output for every `pantheon` verb.
//!
//! A verb should not grow its own column arithmetic. Every list goes through
//! [`table`], every detail block through [`fields`], and both measure text the
//! only way a terminal does: after ANSI is stripped, by display width, not by
//! `len()`. That is what keeps CJK, emoji, coloured cells and long headers
//! aligned instead of shifting a table by a few characters per row.
//!
//! Narrow terminals are a first-class case, not an accident: columns shrink in
//! order, then collapse to one `label: value` line per field, so a phone-width
//! terminal gets a readable list rather than a broken grid. An empty collection
//! prints its header and `(none)`; it never produces zero-width columns.

use crate::sanitize::strip_control;

/// Which edge a column hugs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// Printable width of `s`, after ANSI escape sequences are removed.
///
/// `strip_control` consumes whole CSI/OSC sequences, so an escape sequence
/// contributes nothing; `unicode-width` then gives CJK and emoji width 2 and
/// combining marks width 0.
pub fn display_width(s: &str) -> usize {
    strip_control(s)
        .chars()
        .map(crate::markdown::char_width)
        .sum()
}

/// Terminal width for a verb's output: `COLUMNS` when the shell exports it,
/// else a readable 100 columns. A verb prints into a pipe as often as into a
/// terminal, so the fallback is a width rather than zero.
pub fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|w| *w >= 20)
        .unwrap_or(100)
}

/// Clip to `width` display cells, ending with an ellipsis when cut.
pub fn clip(s: &str, width: usize) -> String {
    let s = strip_control(s);
    if width == 0 {
        return String::new();
    }
    if display_width(&s) <= width {
        return s;
    }
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let w = crate::markdown::char_width(c);
        if used + w > width.saturating_sub(1) {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Pad `s` to exactly `width` display cells.
pub fn pad(s: &str, width: usize, align: Align) -> String {
    let cell = clip(s, width);
    let fill = width.saturating_sub(display_width(&cell));
    match align {
        Align::Left => format!("{cell}{}", " ".repeat(fill)),
        Align::Right => format!("{}{cell}", " ".repeat(fill)),
    }
}

/// Below this many columns a table stops being a table.
const NARROW: usize = 30;
/// Smallest a column may shrink to before it is dropped.
const MIN_COL: usize = 6;

/// Render a table: one header row, one row per record, padded to `width`.
///
/// `right` marks the columns that hug the right edge (counts, prices, ages).
/// When the terminal is too narrow, columns are shrunk widest-first; if even
/// that does not fit, the table degrades to one `label: value` line per cell.
pub fn table(headers: &[&str], rows: &[Vec<String>], right: &[usize], width: usize) -> Vec<String> {
    if headers.is_empty() {
        return Vec::new();
    }
    let cols = headers.len();
    let mut body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let mut r = row.clone();
            r.resize(cols, String::new());
            r
        })
        .collect();
    body.iter_mut().for_each(|r| r.truncate(cols));

    let narrow = width < NARROW;
    if narrow {
        return vertical(headers, &body, width);
    }

    // Natural width of each column: header and cells measured the same way.
    let mut widths: Vec<usize> = (0..cols)
        .map(|c| {
            body.iter()
                .map(|r| display_width(&r[c]))
                .chain(std::iter::once(display_width(headers[c])))
                .max()
                .unwrap_or(0)
                .min(40)
        })
        .collect();
    let gap = 2usize;
    let total = |w: &[usize]| w.iter().sum::<usize>() + gap * (cols.saturating_sub(1));
    // Shrink the widest column until the line fits, then drop columns from
    // the right if that is still not enough.
    while total(&widths) > width && widths.iter().any(|w| *w > MIN_COL) {
        if let Some((i, _)) = widths
            .iter()
            .enumerate()
            .filter(|(_, w)| **w > MIN_COL)
            .max_by_key(|(_, w)| **w)
        {
            widths[i] -= 1;
        } else {
            break;
        }
    }
    let mut cols_used = cols;
    while total(&widths[..cols_used]) > width && cols_used > 1 {
        cols_used -= 1;
    }
    if cols_used < cols {
        // Keep the first N columns; the dropped ones carry the least weight.
        widths.truncate(cols_used);
    }

    let mut out = Vec::new();
    let header: Vec<String> = (0..cols_used)
        .map(|c| {
            let align = if right.contains(&c) {
                Align::Right
            } else {
                Align::Left
            };
            pad(headers[c], widths[c], align)
        })
        .collect();
    out.push(header.join(&" ".repeat(gap)).trim_end().to_string());
    if body.is_empty() {
        out.push(format!("{} (none)", " ".repeat(2)));
        return out;
    }
    for row in body {
        let cells: Vec<String> = (0..cols_used)
            .map(|c| {
                let align = if right.contains(&c) {
                    Align::Right
                } else {
                    Align::Left
                };
                pad(&row[c], widths[c], align)
            })
            .collect();
        out.push(cells.join(&" ".repeat(gap)).trim_end().to_string());
    }
    out
}

/// The narrow-terminal form: one field per line, no grid to squeeze.
fn vertical(headers: &[&str], body: &[Vec<String>], width: usize) -> Vec<String> {
    let label_w = headers
        .iter()
        .map(|h| display_width(h))
        .max()
        .unwrap_or(0)
        .min(16);
    let mut out = Vec::new();
    if body.is_empty() {
        out.push(format!("{} (none)", " ".repeat(2)));
        return out;
    }
    for (i, row) in body.iter().enumerate() {
        if i > 0 {
            out.push(String::new());
        }
        for (c, header) in headers.iter().enumerate() {
            // Pad and clip by display cells, never by char count: a CJK label
            // is one char wider than one cell, and a label longer than its
            // column would push the line past the terminal width.
            let label = pad(header, label_w, Align::Left);
            let value = clip(&row[c], width.saturating_sub(label_w + 4));
            out.push(format!("  {label}  {value}").trim_end().to_string());
        }
    }
    out
}

/// A detail block: aligned `label  value` lines.
pub fn fields(pairs: &[(&str, String)], width: usize) -> Vec<String> {
    let label_w = pairs
        .iter()
        .map(|(label, _)| display_width(label))
        .max()
        .unwrap_or(0)
        .min(18);
    pairs
        .iter()
        .map(|(label, value)| {
            // Same rule as `vertical`: cells, not chars, decide the label
            // column, and a value gets what is left of the line.
            let label = pad(label, label_w, Align::Left);
            let value = clip(value, width.saturating_sub(label_w + 4));
            format!("  {label}  {value}").trim_end().to_string()
        })
        .collect()
}

/// A heading, preceded by a blank line when something came before it.
pub fn heading(out: &mut Vec<String>, title: &str) {
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(title.to_string());
}

/// `1 skill` / `3 skills`.
pub fn count(n: usize, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_sequences_do_not_count_as_visible_width() {
        assert_eq!(display_width("\x1b[1;31mopen\x1b[0m"), 4);
        assert_eq!(display_width("\x1b]8;;http://x\x07link\x1b]8;;\x07"), 4);
        assert_eq!(clip("\x1b[1;31mopened\x1b[0m", 4), "ope…");
    }

    #[test]
    fn wide_and_combining_characters_measure_as_they_render() {
        assert_eq!(display_width("日本語"), 6);
        assert_eq!(display_width("🚀"), 2);
        // e + combining acute is one cell.
        assert_eq!(display_width("e\u{301}"), 1);
        assert_eq!(pad("日", 3, Align::Left), "日 ");
    }

    #[test]
    fn headers_and_values_are_both_width_inputs() {
        let long_header = ["Very long provider name column"];
        let rows = vec![vec!["p".to_string()]];
        let out = table(&long_header, &rows, &[], 20);
        assert!(out.iter().all(|l| display_width(l) <= 20), "{out:?}");
        assert!(out[0].contains('…'), "the header must be clipped: {out:?}");

        let short_header = ["P"];
        let long_value = vec![vec!["x".repeat(200)]];
        let out = table(&short_header, &long_value, &[], 40);
        assert!(out.iter().all(|l| display_width(l) <= 40), "{out:?}");
    }

    #[test]
    fn a_narrow_terminal_gets_one_field_per_line() {
        let headers = ["Name", "Key", "Models"];
        let rows = vec![vec!["Anthropic".into(), "set".into(), "4".into()]];
        let out = table(&headers, &rows, &[2], 24);
        assert!(out.iter().all(|l| display_width(l) <= 24), "{out:?}");
        assert!(out.iter().any(|l| l.contains("Anthropic")), "{out:?}");
        assert!(!out[0].contains("Models"), "no grid at 24 columns: {out:?}");
    }

    #[test]
    fn an_empty_collection_still_aligns() {
        let out = table(&["Name", "Key"], &[], &[], 80);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out[1].contains("(none)"), "{out:?}");
        assert!(out.iter().all(|l| !l.ends_with(' ')), "{out:?}");
    }

    #[test]
    fn every_rendered_line_fits_the_target_width() {
        let headers = ["Id", "Title", "日本語", "Status"];
        let mut rows = Vec::new();
        for i in 0..40 {
            rows.push(vec![
                format!("session_{i}"),
                "a title that is quite long for a table cell".to_string(),
                "日本語の見出し".to_string(),
                "running".to_string(),
            ]);
        }
        for width in [20usize, 30, 40, 60, 80, 120, 200] {
            for line in table(&headers, &rows, &[0], width) {
                assert!(display_width(&line) <= width, "width {width}: {line:?}");
            }
        }
    }

    #[test]
    fn rows_with_more_cells_than_headers_are_trimmed_not_broken() {
        let headers = ["A", "B"];
        let rows = vec![vec!["1".into(), "2".into(), "3".into(), "4".into()]];
        let out = table(&headers, &rows, &[], 40);
        assert!(out.iter().all(|l| !l.contains('4')), "{out:?}");
    }

    #[test]
    fn fields_and_count_read_plainly() {
        let out = fields(
            &[
                ("default", "openai / gpt-5".to_string()),
                ("title_gen", "auto (default model)".to_string()),
            ],
            80,
        );
        assert!(out[0].starts_with("  default"), "{out:?}");
        assert_eq!(count(1, "skill", "skills"), "1 skill");
        assert_eq!(count(3, "skill", "skills"), "3 skills");
    }
}
