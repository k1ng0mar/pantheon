//! One docked error rail above the composer.
//!
//! Plugin hook failures used to reach the screen as raw `eprintln!` lines
//! from the extension manager, written straight to the terminal while the
//! TUI owned it in raw/alternate-screen mode. The terminal driver painted
//! them over whatever Ratatui had drawn - green text slicing through the
//! live thinking row, the composer's top hairline and the prompt - twice
//! in one tick for one failure, with no Layout slot reserved and no Clear
//! first. This is the one place a plugin error becomes visible: the
//! manager queues it through the logging notice channel instead, the
//! frame drains it into the banner state, and the layout reserves exactly
//! the rows the banner draws, so nothing underneath is ever overwritten.
//!
//! The banner is crimson (`theme.failure`), never green: a crash must not
//! read as a success status. Repeated identical errors coalesce into one
//! entry with a `(×N)` badge instead of stacking duplicates. Esc
//! dismisses it. When nothing is active the height is 0 and the layout
//! slot collapses completely.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};

use super::theme::Theme;

/// One coalesced plugin error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerError {
    /// Subsystem or plugin name, e.g. "planning-with-files".
    pub source: String,
    /// Cleaned error message, with any duplicated `plugin <name>:` prefix stripped.
    pub message: String,
    /// How many identical errors this entry stands for.
    pub count: usize,
}

/// The banner's state: at most one error, coalesced by identity.
#[derive(Debug, Default, Clone)]
pub struct ErrorBannerState {
    pub active: Option<BannerError>,
}

impl ErrorBannerState {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Record a plugin error. An identical source + message bumps the
    /// badge on the existing entry instead of stacking a duplicate row.
    pub fn push(&mut self, source: impl Into<String>, raw_message: impl Into<String>) {
        let source = source.into();
        let cleaned = clean_error_message(&source, &raw_message.into());
        if cleaned.is_empty() {
            return;
        }
        if let Some(existing) = &mut self.active {
            if existing.source == source && existing.message == cleaned {
                existing.count += 1;
                return;
            }
        }
        self.active = Some(BannerError {
            source,
            message: cleaned,
            count: 1,
        });
    }

    /// Record one line drained from the logging notice queue. Plugin
    /// errors arrive as `plugin <name>: <message>`; anything else is not
    /// a plugin error and returns false so the caller can route it
    /// elsewhere (the startup warning toast).
    pub fn push_notice(&mut self, line: &str) -> bool {
        let Some(rest) = line.strip_prefix("plugin ") else {
            return false;
        };
        let (source, message) = match rest.split_once(": ") {
            Some((source, message)) => (source, message),
            None => (rest.trim(), ""),
        };
        if source.is_empty() {
            return false;
        }
        self.push(source, message);
        true
    }

    pub fn dismiss(&mut self) {
        self.active = None;
    }
}

/// Strip a duplicated `plugin <name>:` prefix before rendering, so the
/// banner never reads `Plugin error · planning-with-files` above a body
/// that repeats `plugin planning-with-files: ...`.
pub fn clean_error_message(source: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    let prefix = format!("plugin {source}:");
    trimmed
        .strip_prefix(&prefix)
        .map(str::trim)
        .unwrap_or(trimmed)
        .to_string()
}

/// Rows the banner needs at `width`: 0 when inactive, so the parent
/// Layout collapses the slot completely; otherwise a header row plus one
/// row per word-wrapped message line.
pub fn error_banner_height(state: &ErrorBannerState, width: u16) -> u16 {
    let Some(err) = &state.active else {
        return 0;
    };
    let budget = (width as usize).saturating_sub(5).max(12);
    1 + wrap_words(&err.message, budget).len() as u16
}

/// Render the banner into its reserved `area`. Clears first so no
/// transcript or spinner cell bleeds through, then a crimson rail with a
/// header row (source + repeat badge left, Esc dismiss right) and the
/// word-wrapped message under it on the same rail.
pub fn render_error_banner(f: &mut Frame, area: Rect, state: &ErrorBannerState, th: &Theme) {
    let Some(err) = &state.active else {
        return;
    };
    if area.width < 16 || area.height == 0 {
        return;
    }
    // Wipe the reserved slot before drawing: the banner owns these rows
    // outright, and nothing underneath may show through.
    f.render_widget(Clear, area);
    let bg = Style::default().bg(th.panel);
    let rail = Span::styled(
        "┃ ",
        Style::default().fg(th.failure).add_modifier(Modifier::BOLD),
    );

    let right_hint = if area.width >= 44 { "Esc dismiss " } else { "" };
    let count_badge = if err.count > 1 {
        format!(" (×{})", err.count)
    } else {
        String::new()
    };
    let left_budget = (area.width as usize)
        .saturating_sub(right_hint.chars().count() + 3)
        .max(1);
    let source_label = truncate_chars(&format!("{}{}", err.source, count_badge), left_budget);
    let [head_area, hint_area] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(right_hint.chars().count() as u16),
    ])
    .areas(area);
    let header = Line::from(vec![
        rail.clone(),
        Span::styled(
            "Plugin error",
            Style::default().fg(th.failure).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · ", Style::default().fg(th.dim)),
        Span::styled(source_label, Style::default().fg(th.body)),
    ]);
    f.render_widget(Paragraph::new(header).style(bg), head_area);
    if !right_hint.is_empty() {
        let hint =
            Line::from(Span::styled(right_hint, Style::default().fg(th.dim))).right_aligned();
        f.render_widget(Paragraph::new(hint).style(bg), hint_area);
    }

    let budget = (area.width as usize).saturating_sub(5).max(12);
    let mut lines = Vec::new();
    for wrapped in wrap_words(&err.message, budget) {
        lines.push(Line::from(vec![
            rail.clone(),
            Span::raw("  "),
            Span::styled(wrapped, Style::default().fg(th.dim)),
        ]));
    }
    if area.height > 1 && !lines.is_empty() {
        let body_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        f.render_widget(Paragraph::new(lines).style(bg), body_area);
    }
}

/// Word wrap: breaks between words, never inside one. A single word
/// wider than the line still splits char-wise, so a long token never
/// overflows - it just takes as many lines as it needs.
pub fn wrap_words(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![String::new()];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for word in text.split_whitespace() {
        // A word wider than the whole line: split it into line-sized
        // chunks instead of letting it overflow or vanish.
        let mut rest = word;
        while rest.chars().count() > max_width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let chunk: String = rest.chars().take(max_width).collect();
            lines.push(chunk);
            rest = &rest[chunk_len_bytes(rest, max_width)..];
        }
        let word_len = rest.chars().count();
        if word_len == 0 {
            continue;
        }
        if current_len == 0 {
            current.push_str(rest);
            current_len = word_len;
        } else if current_len + 1 + word_len <= max_width {
            current.push(' ');
            current.push_str(rest);
            current_len += 1 + word_len;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(rest);
            current_len = word_len;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn chunk_len_bytes(s: &str, max_chars: usize) -> usize {
    s.char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else if max_chars == 1 {
        "…".to_string()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(source: &str, message: &str) -> ErrorBannerState {
        let mut s = ErrorBannerState::default();
        s.push(source, message);
        s
    }

    #[test]
    fn identical_errors_coalesce_into_one_badge() {
        let mut s = ErrorBannerState::default();
        s.push(
            "planning-with-files",
            "RuntimeError: plugin has no register(ctx)",
        );
        s.push(
            "planning-with-files",
            "RuntimeError: plugin has no register(ctx)",
        );
        s.push(
            "planning-with-files",
            "RuntimeError: plugin has no register(ctx)",
        );
        let err = s.active.as_ref().expect("active");
        assert_eq!(err.count, 3, "three identical fires are one entry: {err:?}");
        assert_eq!(error_banner_height(&s, 60), 2, "header + one message row");
    }

    #[test]
    fn a_different_error_replaces_the_banner() {
        let mut s = state_with(
            "planning-with-files",
            "RuntimeError: plugin has no register(ctx)",
        );
        s.push("hookify", "timeout after 5s");
        let err = s.active.as_ref().expect("active");
        assert_eq!(err.source, "hookify");
        assert_eq!(err.count, 1);
    }

    #[test]
    fn duplicated_plugin_prefix_is_cleaned() {
        let s = state_with(
            "planning-with-files",
            "plugin planning-with-files: RuntimeError: plugin has no register(ctx)",
        );
        assert_eq!(
            s.active.as_ref().unwrap().message,
            "RuntimeError: plugin has no register(ctx)"
        );
    }

    #[test]
    fn dismiss_clears_and_height_collapses_to_zero() {
        let mut s = state_with("planning-with-files", "boom");
        assert_eq!(error_banner_height(&s, 60), 2);
        s.dismiss();
        assert!(!s.is_active());
        assert_eq!(error_banner_height(&s, 60), 0, "no error, no rows");
        assert_eq!(error_banner_height(&s, 20), 0);
    }

    #[test]
    fn notice_lines_route_plugin_errors_and_ignore_other_notices() {
        let mut s = ErrorBannerState::default();
        assert!(s.push_notice("plugin planning-with-files: RuntimeError: boom"));
        assert_eq!(s.active.as_ref().unwrap().source, "planning-with-files");
        assert_eq!(s.active.as_ref().unwrap().message, "RuntimeError: boom");
        assert!(!s.push_notice("config entry ignored: foo"));
        assert!(!s.push_notice("plugin "));
    }

    #[test]
    fn wrap_words_never_breaks_a_word() {
        let lines = wrap_words("RuntimeError: plugin has no register(ctx)", 20);
        assert_eq!(lines, vec!["RuntimeError: plugin", "has no register(ctx)"]);
        // A hyphenated token is one word: it stays whole when it fits.
        let lines = wrap_words("repo-authentic-policy broke", 40);
        assert_eq!(lines, vec!["repo-authentic-policy broke"]);
    }

    #[test]
    fn banner_renders_crimson_rail_and_wraps_message() {
        use ratatui::{backend::TestBackend, Terminal};
        let s = state_with(
            "planning-with-files",
            "RuntimeError: plugin has no register(ctx)",
        );
        let th = Theme::pantheon();
        let mut term = Terminal::new(TestBackend::new(40, 4)).unwrap();
        let h = error_banner_height(&s, 40);
        assert_eq!(h, 3, "header + two wrapped rows at 40 cols");
        term.draw(|f| render_error_banner(f, f.area(), &s, &th))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        assert!(lines[0].contains("Plugin error"), "header: {:?}", lines[0]);
        assert!(
            lines[0].contains("planning-with-files"),
            "source: {:?}",
            lines[0]
        );
        assert!(lines[1].contains("RuntimeError"), "message: {:?}", lines[1]);
        assert!(
            !lines[1].contains("registe"),
            "no mid-word split: {:?}",
            lines[1]
        );
        // Crimson rail, not green: the failure colour is the rail colour.
        let rail_cell = &buf[(0, 0)];
        assert_eq!(rail_cell.fg, th.failure, "rail is the failure colour");
        assert_ne!(rail_cell.fg, th.success, "never the success colour");
    }
}
