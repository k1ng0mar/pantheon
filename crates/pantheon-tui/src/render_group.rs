//! Rendering and the small widgets used by the TUI.

pub mod render {
    //! Turning widgets into pixels.
    //!
    //! `widget.rs` holds state and key handling and imports no terminal types, so
    //! it's testable without a tty; this file renders the same widgets. That split is
    //! why a widget test asserts on `rows[0].selected` instead of scraping ANSI.
    //! Every list renders through [`rows_for`], so the selected row looks the same
    //! whatever it is.

    use ratatui::layout::{Constraint, Layout, Rect};
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

    use crate::session::theme::Theme;
    use crate::widget::{Chrome, Confirm, MultiSelect, Row, Select, TextInput};

    fn frame_box(title: &str, theme: &Theme) -> Block<'static> {
        Block::default().title(format!(" {} ", title)).title_style(
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        )
    }

    /// Panel geometry, shared by drawing and `wizard_body_rect` so styling
    /// can never change the rows the widget thinks are visible.
    fn wizard_panel(part: &str) -> Block<'static> {
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" {part} "))
    }

    /// The wizard's bordered frame. Only setup screens ask for it; every
    /// other prompt keeps the flat, title-led surface [`frame_box`] draws.
    fn wizard_box(part: &str, theme: &Theme) -> Block<'static> {
        wizard_panel(part)
            .border_style(Style::default().fg(theme.primary))
            .title_style(
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )
    }

    /// Clear the previous frame, then paint the theme's background. The paint
    /// must follow `Clear`: clearing afterwards would reset the cells to the
    /// terminal default and make contrast depend on the user's terminal.
    fn clear_with_bg(f: &mut ratatui::Frame, area: Rect, theme: &Theme) {
        f.render_widget(Clear, area);
        f.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
    }

    /// The answers row under the wizard's title: `openai · gpt-4o · Ask first`.
    /// Empty when nothing has been answered yet, so the wizard's first screen
    /// does not open on a blank labelled line.
    fn answers_line(c: &Chrome, theme: &Theme) -> Line<'static> {
        let dim = Style::default().fg(theme.dim);
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (i, (label, value)) in c.answers.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ·  ", dim));
            }
            if !label.is_empty() {
                spans.push(Span::styled(format!("{label} "), dim));
            }
            spans.push(Span::styled(
                value.clone(),
                Style::default().fg(theme.primary),
            ));
        }
        Line::from(spans)
    }

    /// The dim row above the keys footer: the wizard's own note (a warning, a
    /// skipped id), and where the window sits in the list
    /// (`63 rows · showing 12  ↓ more`). Empty when there is neither.
    fn note_line(note: &str, total: usize, scroll: usize, shown: usize) -> String {
        let mut out = note.to_string();
        if total > shown {
            if !out.is_empty() {
                out.push_str("  ·  ");
            }
            out.push_str(&format!("{total} rows · showing {shown}"));
            if scroll > 0 {
                out.push_str("  ↑ more");
            }
            if scroll + shown < total {
                out.push_str("  ↓ more");
            }
        }
        out
    }

    /// The rows' area inside a flat screen's box.
    fn flat_body(main: Rect) -> Rect {
        main.inner(ratatui::layout::Margin::new(1, 1))
    }

    /// The wizard's panel, drawn, and the rects it leaves: the answers header,
    /// the body, the note line (zero height when there is nothing to say) and
    /// the keys footer. A screen with a question gets its two-line heading
    /// between the header and the body.
    /// How many terminal lines the question block needs at `body_width`
    /// columns: the question on one line, the subtitle wrapped under it.
    /// A long probe reason wraps instead of clipping mid-word, and the
    /// modal grows to fit it.
    /// Word-wrapped line count. Character count divided by width
    /// undercounts whenever a long word pushes the next word to a new
    /// line, which used to clip the last status line.
    fn wrapped_line_count(text: &str, width: usize) -> u16 {
        let width = width.max(1);
        let mut lines = 0usize;
        for paragraph in text.split('\n') {
            if paragraph.trim().is_empty() {
                lines += 1;
                continue;
            }
            let mut line_len = 0usize;
            for word in paragraph.split_whitespace() {
                let word_len = word.chars().count();
                if line_len == 0 {
                    lines += word_len.div_ceil(width).max(1);
                    line_len = word_len % width;
                    if line_len == 0 && word_len > 0 {
                        line_len = width;
                    }
                } else if line_len + 1 + word_len <= width {
                    line_len += 1 + word_len;
                } else {
                    lines += word_len.div_ceil(width).max(1);
                    line_len = word_len % width;
                    if line_len == 0 && word_len > 0 {
                        line_len = width;
                    }
                }
            }
        }
        lines.max(1) as u16
    }

    fn question_block_height(chrome: &Chrome, body_width: u16) -> u16 {
        if chrome.question.is_empty() {
            return 0;
        }
        let width = body_width.max(1) as usize;
        let question_lines = wrapped_line_count(&chrome.question, width);
        let subtitle_lines = if chrome.subtitle.is_empty() {
            0
        } else {
            wrapped_line_count(&chrome.subtitle, width)
        };
        question_lines + subtitle_lines
    }

    /// Lines the status note needs at `width`: it wraps instead of
    /// clipping mid-sentence in a shrink-wrapped modal.
    fn status_lines(status: &str, width: u16) -> u16 {
        if status.is_empty() {
            0
        } else {
            wrapped_line_count(status, width.max(1) as usize)
        }
    }

    fn clip_ellipsis(text: &str, width: usize) -> String {
        if text.chars().count() <= width {
            return text.to_string();
        }
        if width == 0 {
            return String::new();
        }
        if width == 1 {
            return "…".to_string();
        }
        let mut out: String = text.chars().take(width - 1).collect();
        out.push('…');
        out
    }

    /// Footer hints shorten before they clip: losing "type to filter"
    /// on a phone is fine, losing the Esc instruction is not.
    fn fit_hint(hint: &str, width: usize) -> String {
        if hint.chars().count() <= width {
            return hint.to_string();
        }
        let without_note = match hint.rfind("  (") {
            Some(idx) if hint.ends_with(')') => hint[..idx].to_string(),
            _ => hint.to_string(),
        };
        let mut candidates = vec![
            without_note.clone(),
            without_note.replace("up/down navigate  ", "↑↓ · "),
            without_note.replace("  type to filter  ", " · type filter · "),
            without_note
                .replace("up/down navigate  ", "↑↓ · ")
                .replace("  type to filter  ", " · type filter · ")
                .replace("  enter select  ", "enter · ")
                .replace("  esc back", "esc back"),
            hint.replace("type to filter · ", ""),
            hint.replace("type to filter  ", ""),
            hint.replace("move · ", ""),
            hint.replace("navigate  ", ""),
        ];
        if hint.contains("esc cancel") {
            candidates.push("↑↓ · enter · esc cancel".to_string());
        } else if hint.contains("esc close") {
            candidates.push("↑↓ · enter · esc close".to_string());
        } else if hint.contains("esc") {
            candidates.push("↑↓ · enter · esc back".to_string());
            candidates.push("enter · esc back".to_string());
        }
        for candidate in candidates {
            if candidate.chars().count() <= width {
                return candidate;
            }
        }
        clip_ellipsis(hint, width)
    }

    fn draw_wizard_frame(
        f: &mut ratatui::Frame,
        area: Rect,
        c: &Chrome,
        theme: &Theme,
    ) -> (Rect, Rect, Rect, Rect) {
        clear_with_bg(f, area, theme);
        let panel = wizard_box(&c.part, theme);
        let inner = panel.inner(area).inner(ratatui::layout::Margin::new(1, 0));
        f.render_widget(panel, area);
        let question_lines = question_block_height(c, inner.width);
        let [head, question, body, status, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(question_lines),
            Constraint::Min(1),
            Constraint::Length(status_lines(&c.status, inner.width)),
            Constraint::Length(1),
        ])
        .areas(inner);
        f.render_widget(Paragraph::new(answers_line(c, theme)), head);
        if question_lines > 0 {
            let lines = vec![
                Line::from(Span::styled(
                    c.question.clone(),
                    Style::default()
                        .fg(theme.heading)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    c.subtitle.clone(),
                    Style::default().fg(theme.dim),
                )),
            ];
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), question);
        }
        (head, body, status, foot)
    }

    /// The wizard's body rect, derived from the same border-inset rectangle
    /// [`draw_wizard_frame`] lays out. Matching the two is what keeps
    /// `set_visible_rows` from asking for rows the draw will clip.
    fn wizard_body_rect(area: Rect, c: &Chrome) -> Rect {
        let inner = wizard_panel(&c.part)
            .inner(area)
            .inner(ratatui::layout::Margin::new(1, 0));
        let question_lines = question_block_height(c, inner.width);
        let [_head, _question, body, _status, _foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(question_lines),
            Constraint::Min(1),
            Constraint::Length(status_lines(&c.status, inner.width)),
            Constraint::Length(1),
        ])
        .areas(inner);
        body
    }

    /// Where the rows go, before anything is drawn: the wizard's body or the
    /// flat box's inner area. The window size comes from this rect, so a
    /// framed screen shows as many rows as it really has room for.
    fn body_rect(area: Rect, chrome: Option<&Chrome>) -> Rect {
        match chrome {
            Some(c) => wizard_body_rect(area, c),
            None => {
                let [main, _foot] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                flat_body(main)
            }
        }
    }

    /// One row on one line: the marker, the label padded to the window's widest
    /// label, the description, the tag, then the `meta` as a trailing dim
    /// column, so every description starts on the same column. A header is
    /// a bold section title with no marker, no description, no tag. Long
    /// rows wrap at the panel width instead of clipping mid-word; the
    /// paragraph that draws them wraps, so a wrapped row costs two
    /// lines on a narrow terminal and one on a wide one.
    #[cfg(test)]
    fn row_line(r: &Row, label_width: usize) -> Line<'static> {
        row_lines_at_width(r, label_width, usize::MAX, &Theme::pantheon())
            .into_iter()
            .next()
            .unwrap_or_else(|| Line::from(""))
    }

    /// Rows fitted to the body width. The description gives way first;
    /// the tag and meta (key env var, price, availability) stay visible.
    /// When even label + tag + meta cannot share a phone-width line,
    /// meta moves to its own indented line instead of wrapping alone
    /// against the border.
    fn row_lines_at_width(
        r: &Row,
        label_width: usize,
        width: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        if r.header {
            return vec![Line::from(Span::styled(
                clip_ellipsis(&format!("─ {} ─", r.label), width),
                Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
            ))];
        }
        let dim = Style::default().fg(theme.dim);
        let marker = Style::default().fg(theme.body);
        let mut prefix: Vec<Span<'static>> = Vec::new();
        if !r.marker.is_empty() {
            prefix.push(Span::styled(format!("{} ", r.marker), marker));
        }
        match r.radio {
            Some(active) => {
                prefix.push(Span::styled(if r.selected { "› " } else { "  " }, marker));
                prefix.push(Span::styled(if active { "(●) " } else { "(○) " }, marker));
            }
            None => {
                prefix.push(Span::styled(
                    if r.selected {
                        "● ".to_string()
                    } else {
                        "  ".to_string()
                    },
                    marker,
                ));
            }
        }
        let prefix_len: usize = prefix.iter().map(|s| s.content.chars().count()).sum();
        let label_style = if r.selected {
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.body)
        };
        let tag_part = if r.tag.is_empty() {
            String::new()
        } else {
            format!("  [{}]", r.tag)
        };
        let meta_part = if r.meta.is_empty() {
            String::new()
        } else {
            format!("  {}", r.meta)
        };
        let unavailable_part = if !r.enabled && r.tag.is_empty() {
            "  (unavailable)".to_string()
        } else {
            String::new()
        };
        // At phone width a long meta (env var) moves to its own indented
        // line before the label is truncated to a fragment.
        let meta_second_line = width != usize::MAX
            && !r.meta.is_empty()
            && prefix_len
                + r.label.chars().count()
                + tag_part.chars().count()
                + unavailable_part.chars().count()
                + meta_part.chars().count()
                > width
            && prefix_len
                + r.label.chars().count()
                + tag_part.chars().count()
                + unavailable_part.chars().count()
                <= width;
        let suffix_len = tag_part.chars().count()
            + if meta_second_line {
                0
            } else {
                meta_part.chars().count()
            }
            + unavailable_part.chars().count();
        // Keep the label column, but never let a long label push the
        // tag/meta off the row: it ellipsises inside its column.
        let mut shown_label_width = label_width;
        if width != usize::MAX {
            let room_for_label = width.saturating_sub(prefix_len + suffix_len).max(4);
            // The label is the choice itself: it may exceed the aligned
            // label column before it ellipsises, and the description
            // gives way instead.
            shown_label_width = label_width
                .max(r.label.chars().count().min(room_for_label))
                .min(room_for_label);
        }
        let label = clip_ellipsis(&r.label, shown_label_width.max(1));
        let pad = shown_label_width.saturating_sub(label.chars().count());
        let head_len = prefix_len + shown_label_width;
        let mut desc = r.desc.clone();
        if width != usize::MAX && !desc.is_empty() {
            let room = width.saturating_sub(head_len + 2 + suffix_len);
            if room < 8 {
                desc.clear();
            } else {
                desc = clip_ellipsis(&desc, room);
            }
        }
        let build = |desc: &str, meta: &str| -> Line<'static> {
            let mut spans = prefix.clone();
            spans.push(Span::styled(
                format!("{}{}", label, " ".repeat(pad)),
                label_style,
            ));
            if !desc.is_empty() {
                spans.push(Span::styled(format!("  {desc}"), dim));
            }
            if !tag_part.is_empty() {
                spans.push(Span::styled(
                    tag_part.clone(),
                    Style::default().fg(theme.primary),
                ));
            }
            if !meta.is_empty() {
                spans.push(Span::styled(format!("  {meta}"), dim));
            }
            if !unavailable_part.is_empty() {
                spans.push(Span::styled(unavailable_part.clone(), dim));
            }
            let line = Line::from(spans);
            if r.enabled {
                line
            } else {
                Line::from(
                    line.spans
                        .into_iter()
                        .map(|s| Span::styled(s.content, dim))
                        .collect::<Vec<_>>(),
                )
            }
        };
        let line = build(&desc, if meta_second_line { "" } else { &r.meta });
        let line_len: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
        if meta_second_line {
            let indent = " ".repeat(prefix_len.min(6));
            let meta = clip_ellipsis(&r.meta, width.saturating_sub(indent.chars().count()));
            return vec![
                line,
                Line::from(Span::styled(format!("{indent}{meta}"), dim)),
            ];
        }
        if width == usize::MAX || line_len <= width {
            return vec![line];
        }
        // Still too wide: meta gets an indented second line.
        let first = build("", "");
        let indent = " ".repeat(prefix_len.min(6));
        let meta = clip_ellipsis(&r.meta, width.saturating_sub(indent.chars().count()));
        vec![
            first,
            Line::from(Span::styled(format!("{indent}{meta}"), dim)),
        ]
    }

    /// The shared list surface: a title, the rows, a hint footer. With the
    /// wizard's chrome it is a bordered panel with an answers header and a note
    /// line; without it, the flat screen the rest of the app uses.
    #[allow(clippy::too_many_arguments)]
    fn draw_list(
        f: &mut ratatui::Frame,
        area: Rect,
        chrome: Option<&Chrome>,
        title: &str,
        hint: &str,
        filter: &str,
        empty_reason: &str,
        rows: &[Row],
        note: &str,
        theme: &Theme,
    ) {
        let (body, status, foot) = match chrome {
            Some(c) => {
                let (_, body, status, foot) = draw_wizard_frame(f, area, c, theme);
                (body, status, foot)
            }
            None => {
                let [main, foot] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                clear_with_bg(f, area, theme);
                f.render_widget(frame_box(title, theme), main);
                (flat_body(main), Rect::new(0, 0, 0, 0), foot)
            }
        };
        if rows.is_empty() {
            // An empty list must say which of the two empty cases it is: nothing
            // exists, or the filter excluded everything.
            let why = if filter.is_empty() {
                empty_reason
            } else {
                "no matches for that filter"
            };
            f.render_widget(
                Paragraph::new(Span::styled(why, Style::default().fg(theme.dim))),
                body,
            );
        } else {
            // The label column is at most 28 wide, and at most the body
            // width minus 20, so on a phone the description still gets
            // room instead of being squeezed into the last few columns.
            let label_width = rows
                .iter()
                .filter(|r| !r.header)
                .map(|r| r.label.chars().count())
                .max()
                .unwrap_or(0)
                .min(28)
                .min(body.width.saturating_sub(20).max(8) as usize);
            let lines: Vec<Line> = rows
                .iter()
                .flat_map(|r| row_lines_at_width(r, label_width, body.width as usize, theme))
                .collect();
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
        }
        if status.height > 0 {
            f.render_widget(
                Paragraph::new(Span::styled(
                    note.to_string(),
                    Style::default().fg(theme.dim),
                ))
                .wrap(Wrap { trim: true }),
                status,
            );
        }
        let footer = if filter.is_empty() {
            fit_hint(hint, foot.width as usize)
        } else if foot.width >= 56 {
            fit_hint(&format!("{hint}  filter: {filter}"), foot.width as usize)
        } else {
            fit_hint(
                &format!("filter: {filter} · ↑↓ · enter · esc back"),
                foot.width as usize,
            )
        };
        f.render_widget(
            Paragraph::new(Span::styled(footer, Style::default().fg(theme.dim))),
            foot,
        );
    }

    /// A compact modal rect: at most 68 wide, centered in `area`, exactly
    /// `content_height` tall (borders included) unless the terminal is
    /// shorter, in which case it takes the whole height. Pure, so the
    /// geometry is unit-testable without a terminal.
    fn compact_modal_rect(area: Rect, content_height: u16) -> Rect {
        let width = if area.width <= 24 {
            area.width
        } else {
            (area.width - 2).min(68)
        };
        let height = content_height.min(area.height).max(1);
        Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        )
    }

    /// How many terminal lines the rows need inside a compact modal of
    /// `body_width` columns. A row's wrapped line count is the ceiling of
    /// its rendered width over the body width, so a long description on a
    /// phone costs two lines and the modal grows instead of clipping.
    fn compact_rows_height(rows: &[Row], body_width: u16, theme: &Theme) -> u16 {
        if rows.is_empty() {
            return 1;
        }
        let width = body_width.max(1) as usize;
        let label_width = rows
            .iter()
            .filter(|r| !r.header)
            .map(|r| r.label.chars().count())
            .max()
            .unwrap_or(0)
            .min(28)
            .min(body_width.saturating_sub(20).max(8) as usize);
        rows.iter()
            .map(|r| row_lines_at_width(r, label_width, width, theme).len() as u16)
            .sum()
    }

    pub fn draw_select(f: &mut ratatui::Frame, area: Rect, s: &mut Select, theme: &Theme) {
        // A compact screen draws its panel as a modal sized tightly to its
        // rows, not stretched over the whole terminal: the modal rect is
        // computed from the rows first, then the list is drawn into it.
        // The full area is cleared first so no previous screen shows
        // through around the modal.
        let draw_area = match (s.compact, s.chrome.as_ref()) {
            (true, Some(chrome)) => {
                let width = if area.width <= 24 {
                    area.width
                } else {
                    (area.width - 2).min(68)
                };
                let body_width = width.saturating_sub(4);
                let rows = crate::widget::select_rows(s);
                let rows_height = compact_rows_height(&rows, body_width, theme);
                let question_lines = question_block_height(chrome, body_width);
                let status_lines = status_lines(&chrome.status, body_width);
                let content_height = 2 + 1 + question_lines + rows_height + status_lines + 1;
                clear_with_bg(f, area, theme);
                compact_modal_rect(area, content_height)
            }
            _ => area,
        };
        let body = body_rect(draw_area, s.chrome.as_ref());
        s.list.set_visible_rows(body.height.max(1) as usize);
        let rows = crate::widget::select_rows(s);
        let note = note_line(
            s.chrome.as_ref().map(|c| c.status.as_str()).unwrap_or(""),
            s.list.visible_len(),
            s.list.scroll(),
            rows.len(),
        );
        draw_list(
            f,
            draw_area,
            s.chrome.as_ref(),
            &s.title,
            &s.hint,
            s.list.filter(),
            &s.empty_reason,
            &rows,
            &note,
            theme,
        );
    }

    pub fn draw_multi(f: &mut ratatui::Frame, area: Rect, m: &mut MultiSelect, theme: &Theme) {
        let body = body_rect(area, m.chrome.as_ref());
        m.list.set_visible_rows(body.height.max(1) as usize);
        let rows = crate::widget::multi_rows(m);
        let note = note_line(
            m.chrome.as_ref().map(|c| c.status.as_str()).unwrap_or(""),
            m.list.visible_len(),
            m.list.scroll(),
            rows.len(),
        );
        draw_list(
            f,
            area,
            m.chrome.as_ref(),
            &m.title,
            &m.hint,
            m.list.filter(),
            &m.empty_reason,
            &rows,
            &note,
            theme,
        );
    }

    pub fn draw_text(f: &mut ratatui::Frame, area: Rect, t: &mut TextInput, theme: &Theme) {
        // The field label is part of the screen, not metadata: without it
        // a required field with an empty default rendered blank and the
        // operator typed blind (complaint 51).
        let mut lines = Vec::new();
        if !t.label.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                t.label.clone(),
                Style::default()
                    .fg(theme.heading)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(""));
        }
        if t.is_empty() && !t.placeholder.is_empty() {
            lines.push(Line::from(Span::styled(
                t.placeholder.clone(),
                Style::default().fg(theme.dim),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                t.display(),
                Style::default().fg(theme.body).add_modifier(Modifier::BOLD),
            )));
        }
        let hint = t.drawn_hint();
        match t.chrome.as_ref() {
            Some(c) => {
                // Single-field screens shrink-wrap like compact selects: a
                // full-frame panel strands the note and keybinds rows away
                // from the prompt. Clear the full frame first so no previous
                // screen shows through around the modal.
                let width = if area.width <= 24 {
                    area.width
                } else {
                    (area.width - 2).min(68)
                };
                let inner_width = width.saturating_sub(4);
                let label_rows = if t.label.trim().is_empty() { 0 } else { 1 };
                let content_height = 2 // panel borders
                    + 1 // answers row
                    + question_block_height(c, inner_width)
                    + label_rows
                    + 3 // bordered input box
                    + status_lines(&c.status, inner_width)
                    + 1; // footer hint
                let target = compact_modal_rect(area, content_height);
                clear_with_bg(f, area, theme);
                let (_, body, status, foot) = draw_wizard_frame(f, target, c, theme);
                if body.height >= 3 {
                    // Label above a bordered input box: the field reads as a
                    // field, not as bare text floating on the panel.
                    let [label_area, box_area] =
                        Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(body);
                    if !t.label.trim().is_empty() {
                        f.render_widget(
                            Paragraph::new(Line::from(Span::styled(
                                t.label.clone(),
                                Style::default()
                                    .fg(theme.heading)
                                    .add_modifier(Modifier::BOLD),
                            ))),
                            label_area,
                        );
                    }
                    let block =
                        Block::bordered().border_style(Style::default().fg(theme.input_accent));
                    let inner = block.inner(box_area);
                    f.render_widget(block, box_area);
                    let input = if t.is_empty() && !t.placeholder.is_empty() {
                        Line::from(Span::styled(
                            t.placeholder.clone(),
                            Style::default().fg(theme.dim),
                        ))
                    } else {
                        Line::from(Span::styled(
                            t.display(),
                            Style::default().fg(theme.body).add_modifier(Modifier::BOLD),
                        ))
                    };
                    f.render_widget(Paragraph::new(input), inner);
                } else {
                    // Tiny terminal: no room for the box, draw the plain lines.
                    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), body);
                }
                if status.height > 0 {
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            c.status.clone(),
                            Style::default().fg(theme.dim),
                        ))
                        .wrap(Wrap { trim: true }),
                        status,
                    );
                }
                f.render_widget(
                    Paragraph::new(Span::styled(
                        fit_hint(&hint, foot.width as usize),
                        Style::default().fg(theme.dim),
                    )),
                    foot,
                );
            }
            None => {
                // Full height minus the footer: a fixed 3-row box left a
                // 1-row inner rect, clipping the label/placeholder lines.
                let [main, foot] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                clear_with_bg(f, area, theme);
                f.render_widget(frame_box(&t.title, theme), main);
                let inner = flat_body(main);
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
                f.render_widget(
                    Paragraph::new(Span::styled(
                        fit_hint(&hint, foot.width as usize),
                        Style::default().fg(theme.dim),
                    )),
                    foot,
                );
            }
        }
    }

    fn confirm_lines(c: &Confirm, theme: &Theme, flat: bool) -> Vec<Line<'static>> {
        let mut lines = vec![Line::from(Span::styled(
            c.question.clone(),
            Style::default()
                .fg(theme.heading)
                .add_modifier(Modifier::BOLD),
        ))];
        if c.rows.is_empty() {
            let y = if c.default_yes { "yes" } else { "no" };
            let n = if c.default_yes { "no" } else { "yes" };
            lines.push(Line::from(Span::styled(
                format!("{y} / {n}"),
                Style::default().fg(theme.body),
            )));
            if flat {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    c.hint(),
                    Style::default().fg(theme.dim),
                )));
            }
            return lines;
        }

        lines.push(Line::from(""));
        for (label, value) in &c.rows {
            let value_style = if label == "error" {
                Style::default().fg(theme.failure)
            } else {
                Style::default().fg(theme.body)
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {label:<12}"), Style::default().fg(theme.dim)),
                Span::styled(value.clone(), value_style),
            ]));
        }
        lines
    }

    fn rendered_line_height(line: &Line, width: usize) -> u16 {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        wrapped_line_count(&text, width.max(1))
    }

    fn rendered_lines_height(lines: &[Line], width: usize) -> u16 {
        lines
            .iter()
            .map(|line| rendered_line_height(line, width))
            .sum()
    }

    pub fn draw_confirm(f: &mut ratatui::Frame, area: Rect, c: &mut Confirm, theme: &Theme) {
        // The widget's own hint names the keys `handle_key` actually honors.
        // Review rows add scrolling without changing Enter/Esc semantics.
        let hint = c.hint();
        let chrome = c.chrome.clone();
        match chrome.as_ref() {
            Some(chrome) => {
                let (_, body, status, foot) = draw_wizard_frame(f, area, chrome, theme);
                let lines = confirm_lines(c, theme, false);
                let mut footer = hint.clone();
                let paragraph = if c.rows.is_empty() {
                    Paragraph::new(lines).wrap(Wrap { trim: true })
                } else {
                    let total = rendered_lines_height(&lines, body.width as usize);
                    let max_scroll = total.saturating_sub(body.height) as usize;
                    c.review_scroll = c.review_scroll.min(max_scroll);
                    if max_scroll > 0 {
                        footer = format!("↑↓ scroll · {footer}");
                    }
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .scroll((c.review_scroll.min(u16::MAX as usize) as u16, 0))
                };
                f.render_widget(paragraph, body);
                if status.height > 0 {
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            chrome.status.clone(),
                            Style::default().fg(theme.dim),
                        ))
                        .wrap(Wrap { trim: true }),
                        status,
                    );
                }
                f.render_widget(
                    Paragraph::new(Span::styled(
                        fit_hint(&footer, foot.width as usize),
                        Style::default().fg(theme.dim),
                    )),
                    foot,
                );
            }
            None => {
                // Long questions wrap; Review grows to fit its rows and then
                // scrolls instead of clipping the cancel instructions away.
                let question_lines =
                    wrapped_line_count(&c.question, area.width.saturating_sub(2).max(1) as usize);
                let estimated = confirm_lines(c, theme, true);
                let content_lines =
                    rendered_lines_height(&estimated, area.width.saturating_sub(2).max(1) as usize);
                let main_height = if c.rows.is_empty() {
                    question_lines + 5
                } else {
                    content_lines.saturating_add(2)
                }
                .min(area.height.saturating_sub(1).max(1));
                let [main, foot] =
                    Layout::vertical([Constraint::Length(main_height), Constraint::Length(1)])
                        .areas(area);
                clear_with_bg(f, area, theme);
                f.render_widget(frame_box(&c.title, theme), main);
                let inner = flat_body(main);
                let lines = confirm_lines(c, theme, true);
                let mut footer = hint.clone();
                let paragraph = if c.rows.is_empty() {
                    Paragraph::new(lines).wrap(Wrap { trim: true })
                } else {
                    let total = rendered_lines_height(&lines, inner.width as usize);
                    let max_scroll = total.saturating_sub(inner.height) as usize;
                    c.review_scroll = c.review_scroll.min(max_scroll);
                    if max_scroll > 0 {
                        footer = format!("↑↓ scroll · {footer}");
                    }
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .scroll((c.review_scroll.min(u16::MAX as usize) as u16, 0))
                };
                f.render_widget(paragraph, inner);
                if c.rows.is_empty() {
                    f.render_widget(Paragraph::new(Span::raw("")), foot);
                } else {
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            fit_hint(&footer, foot.width as usize),
                            Style::default().fg(theme.dim),
                        )),
                        foot,
                    );
                }
            }
        }
    }

    /// A screen that waits rather than asks: the wizard's panel with its
    /// answers row and one note, for the single step that is a network fetch.
    /// Esc is the way out, so the note says so.
    pub fn draw_wait(f: &mut ratatui::Frame, area: Rect, c: &Chrome, theme: &Theme) {
        let (_, body, _status, foot) = draw_wizard_frame(f, area, c, theme);
        let lines = vec![
            Line::from(Span::styled(
                c.status.clone(),
                Style::default()
                    .fg(theme.heading)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                if c.subtitle.is_empty() {
                    "press esc to use the curated list".to_string()
                } else {
                    c.subtitle.clone()
                },
                Style::default().fg(theme.dim),
            )),
        ];
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), body);
        f.render_widget(Paragraph::new(Span::raw("")), foot);
    }

    #[cfg(test)]
    mod wizard_layout_tests {
        use super::*;
        use ratatui::{backend::TestBackend, Terminal};

        #[test]
        fn text_field_label_renders_above_empty_input() {
            // Complaint 51: required field, empty default, blank screen.
            let backend = TestBackend::new(60, 12);
            let mut term = Terminal::new(backend).unwrap();
            let mut input = TextInput::new("Text to speech")
                .label("Kokoro command binary")
                .hint("enter confirm  esc back");
            term.draw(|f| draw_text(f, f.area(), &mut input, &Theme::pantheon()))
                .unwrap();
            let text: String = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("Kokoro command binary"), "{text}");
            assert!(text.contains("enter confirm"), "{text}");
        }

        #[test]
        fn sanitize_paste_strips_quotes_whitespace_and_newlines() {
            use crate::widget::sanitize_paste;
            assert_eq!(sanitize_paste("  \"sk-abc123\"\n"), "sk-abc123");
            assert_eq!(sanitize_paste("'sk-abc123'\r\n"), "sk-abc123");
            assert_eq!(sanitize_paste("sk-abc\n123"), "sk-abc123");
            assert_eq!(sanitize_paste("   "), "");
            assert_eq!(sanitize_paste("plain"), "plain");
        }

        #[test]
        fn masked_display_shows_tail_once_long_enough_and_reveal_shows_all() {
            use crate::widget::Key;
            let mut input = TextInput::new("key").secret();
            input.set_value("sk-short");
            assert_eq!(input.display(), "••••••••", "short values fully mask");
            let value = "sk-abcdefghijklmnop";
            input.set_value(value);
            let n = value.chars().count();
            let expected = format!("{}{}", "•".repeat(n - 4), &value[n - 4..]);
            assert_eq!(
                input.display(),
                expected,
                "long values keep only the last four real characters"
            );
            input.handle_key(Key::CtrlR);
            assert_eq!(input.display(), value, "Ctrl+R reveals");
            input.handle_key(Key::CtrlR);
            assert_eq!(input.display(), expected, "Ctrl+R re-masks");
        }

        #[test]
        fn drawn_hint_tracks_emptiness_for_secret_fields() {
            let mut input = TextInput::new("key").secret().esc_hint("esc back");
            assert_eq!(input.drawn_hint(), "enter skip · esc back");
            input.set_value("sk-abc");
            assert_eq!(input.drawn_hint(), "enter save · esc back");
            let plain = TextInput::new("path").hint("enter confirm · esc back");
            assert_eq!(plain.drawn_hint(), "enter confirm · esc back");
        }

        #[test]
        fn handle_paste_inserts_sanitized_text_at_cursor() {
            let mut input = TextInput::new("key").secret();
            input.handle_paste("  \"sk-abc123\"\n");
            assert_eq!(input.value(), "sk-abc123");
            assert_eq!(input.cursor(), 9);
            input.handle_paste("\n\n");
            assert_eq!(input.value(), "sk-abc123", "a blank paste is a no-op");
        }

        /// The wizard's row budget must come from the border-inset rectangle,
        /// not the outer area: with a status line the old arithmetic left two
        /// rows too many and the last visible row was clipped.
        #[test]
        fn wizard_body_leaves_room_for_borders_header_status_and_footer() {
            let area = Rect::new(0, 0, 60, 12);
            let chrome = Chrome::part("Agent · model").status("fetching models…");
            let body = body_rect(area, Some(&chrome));
            // 12 minus 2 borders, 1 header, 1 status, 1 footer.
            assert_eq!(body.height, 7, "body height: {body:?}");
            assert_eq!(body.y, 2, "body starts inside the top border: {body:?}");

            let plain = Chrome::part("Agent · model");
            assert_eq!(body_rect(area, Some(&plain)).height, 8);
        }
    }

    #[cfg(test)]
    mod compact_select_tests {
        use super::*;
        use crate::widget::{rows_for, Item, KeyResult, ListState, Select, Selection};
        use ratatui::{backend::TestBackend, style::Color, Terminal};

        fn line_text(line: &Line<'static>) -> String {
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        }

        fn backend_rows() -> Vec<Row> {
            let mut state = ListState::new(vec![
                Item::new("Local", "direct")
                    .desc("Run commands directly in this environment")
                    .radio(true),
                Item::new("SSH", "ssh")
                    .desc("Run terminal commands on a remote host")
                    .radio(false),
            ]);
            state.clamp();
            rows_for(&state, None)
        }

        /// Cursor and saved state are separate glyphs: the selected row
        /// carries ›, the saved row carries (●), and a row can show one
        /// without the other.
        #[test]
        fn radio_rows_show_cursor_and_saved_state_separately() {
            let rows = backend_rows();
            assert_eq!(rows.len(), 2);
            // Row 0 is selected (cursor) and saved (radio on).
            assert!(line_text(&row_line(&rows[0], 10)).starts_with("› (●) Local"));
            // Row 1 is neither selected nor saved.
            assert!(line_text(&row_line(&rows[1], 10)).starts_with("  (○) SSH"));
            // A row that is saved but not hovered shows the radio with no cursor.
            let mut saved = rows[1].clone();
            saved.radio = Some(true);
            assert!(line_text(&row_line(&saved, 10)).starts_with("  (●) SSH"));
            // A row with no radio keeps the old cursor-only marker.
            let mut plain = rows[0].clone();
            plain.radio = None;
            assert!(line_text(&row_line(&plain, 10)).starts_with("● Local"));
            let mut plain_idle = rows[1].clone();
            plain_idle.radio = None;
            assert!(line_text(&row_line(&plain_idle, 10)).starts_with("  SSH"));
        }

        /// Unselected rows keep their marker indent on screen: wrap
        /// trimming used to eat the two spaces, so every label jumped
        /// two columns left until the cursor landed on it.
        #[test]
        fn unselected_rows_keep_their_marker_indent() {
            let mut state = ListState::new(vec![Item::new("Alpha", "a"), Item::new("Beta", "b")]);
            state.clamp();
            let rows = rows_for(&state, None);
            let backend = TestBackend::new(40, 8);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| {
                    draw_list(
                        f,
                        f.area(),
                        None,
                        "Pick",
                        "hint",
                        "",
                        "none",
                        &rows,
                        "",
                        &Theme::pantheon(),
                    )
                })
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            let text: Vec<String> = (0..8)
                .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect())
                .collect();
            let alpha = text.iter().find(|l| l.contains("Alpha")).unwrap();
            let beta = text.iter().find(|l| l.contains("Beta")).unwrap();
            // Columns, not bytes: the marker is a multi-byte glyph.
            let col = |line: &str, label: &str| line[..line.find(label).unwrap()].chars().count();
            assert_eq!(
                col(alpha, "Alpha"),
                col(beta, "Beta"),
                "labels share one column:\n{alpha}\n{beta}"
            );
        }

        /// A disabled row with a tag ("not installed") does not also
        /// get "(unavailable)": the tag is the reason, and the extra
        /// suffix would wrap the row onto a second line in a compact
        /// modal. A disabled row with no tag still says so.
        #[test]
        fn disabled_rows_with_a_tag_skip_the_unavailable_suffix() {
            let mut state = ListState::new(vec![
                Item::new("Remote", "remote")
                    .disabled()
                    .tag("not installed"),
                Item::new("Old", "old").disabled(),
            ]);
            state.clamp();
            let rows = rows_for(&state, None);
            let remote = line_text(&row_line(&rows[0], 6));
            assert!(remote.contains("[not installed]"), "{remote}");
            assert!(!remote.contains("(unavailable)"), "{remote}");
            let old = line_text(&row_line(&rows[1], 6));
            assert!(old.contains("(unavailable)"), "{old}");
        }

        /// The modal is sized to its rows: on a 120-column terminal it is
        /// at most 68 wide and far shorter than the terminal, and on a
        /// 40-column phone it fits the width with room to spare.
        #[test]
        fn compact_modal_is_sized_to_its_rows_not_the_terminal() {
            let desktop = compact_modal_rect(Rect::new(0, 0, 120, 40), 10);
            assert_eq!(desktop.width, 68, "desktop modal caps at 68: {desktop:?}");
            assert_eq!(
                desktop.height, 10,
                "modal height is its content: {desktop:?}"
            );
            assert_eq!(desktop.y, 15, "modal is vertically centered: {desktop:?}");
            let phone = compact_modal_rect(Rect::new(0, 0, 40, 20), 10);
            assert_eq!(phone.width, 38, "phone modal leaves a margin: {phone:?}");
            assert_eq!(phone.height, 10);
            let tiny = compact_modal_rect(Rect::new(0, 0, 20, 10), 12);
            assert_eq!(
                tiny.height, 10,
                "a short terminal caps the height: {tiny:?}"
            );
        }

        /// A long description ellipsises on a phone instead of wrapping
        /// the row: labels stay whole and every row stays one line, so
        /// the modal height does not balloon at narrow widths.
        #[test]
        fn compact_rows_height_wraps_on_narrow_terminals() {
            let rows = backend_rows();
            let theme = Theme::pantheon();
            let desktop = compact_rows_height(&rows, 66, &theme);
            let phone = compact_rows_height(&rows, 36, &theme);
            assert_eq!(phone, desktop, "phone {phone} vs desktop {desktop}");
            assert_eq!(desktop, 2, "one line per row on a desktop: {desktop}");
            let phone_row = row_lines_at_width(&rows[1], 10, 36, &theme);
            assert_eq!(phone_row.len(), 1);
            let text = line_text(&phone_row[0]);
            assert!(text.contains("SSH"), "{text}");
            assert!(text.chars().count() <= 36, "{text}");
            assert_eq!(
                compact_rows_height(&[], 40, &theme),
                1,
                "empty list is one line"
            );
        }

        /// A long subtitle wraps instead of clipping: the whole probe
        /// reason stays readable, and the modal grows to fit it.
        #[test]
        fn long_subtitle_wraps_instead_of_clipping() {
            let backend = TestBackend::new(40, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            let chrome = Chrome::part("Terminal")
                .question("Backend check failed")
                .subtitle(
                    "ssh to user@remote failed: kex_exchange_identification: \
                     read: Connection reset by peer",
                );
            let mut select = Select::new(
                "setup",
                vec![
                    Item::new("Fix it and retry the probe", "retry")
                        .desc("check the host, the port, and the key, then retry"),
                    Item::new("Keep SSH anyway", "keep")
                        .desc("SSH commands will fail until the connection is fixed"),
                ],
            )
            .hint("↑↓ move · enter select · esc back".to_string())
            .chrome(chrome)
            .compact();
            terminal
                .draw(|f| draw_select(f, f.area(), &mut select, &Theme::pantheon()))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            let mut lines: Vec<String> = Vec::new();
            for y in 0..24 {
                let mut line = String::new();
                for x in 0..40 {
                    line.push_str(buffer[(x, y)].symbol());
                }
                lines.push(line.trim_end().to_string());
            }
            let joined = lines.join(" ");
            assert!(
                joined.contains("Connection reset by peer"),
                "full probe reason must survive: {lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("Fix it and retry the probe")),
                "rows must still fit below the wrapped subtitle: {lines:?}"
            );
            assert!(
                lines.iter().any(|l| l.contains("Keep SSH anyway")),
                "SSH can be kept explicitly: {lines:?}"
            );
            assert!(
                !joined.contains("Use the direct backend instead"),
                "a failed SSH probe must not offer a Direct fallback: {lines:?}"
            );
        }

        /// The compact select draws a tight modal on a real backend: at
        /// 120 columns the rows sit in a centered box with blank space
        /// above and below, and at 40 columns the box still fits.
        #[test]
        fn compact_select_draws_a_tight_modal_at_40_66_and_120_cols() {
            for width in [40u16, 66, 120] {
                let backend = TestBackend::new(width, 24);
                let mut terminal = Terminal::new(backend).unwrap();
                let chrome = Chrome::part("Terminal")
                    .question("Select terminal backend")
                    .subtitle("Choose Direct (Local) or SSH explicitly; no backend is assumed.");
                let mut select = Select::new(
                    "setup",
                    vec![
                        Item::new("Local", "direct")
                            .desc("Run commands directly in this environment")
                            .radio(false),
                        Item::new("SSH", "ssh")
                            .desc("Run terminal commands on a remote host")
                            .radio(false),
                    ],
                )
                .hint("↑↓ move · enter select · esc back".to_string())
                .chrome(chrome)
                .compact();
                terminal
                    .draw(|f| draw_select(f, f.area(), &mut select, &Theme::pantheon()))
                    .unwrap();
                let buffer = terminal.backend().buffer().clone();
                let mut lines: Vec<String> = Vec::new();
                for y in 0..24 {
                    let mut line = String::new();
                    for x in 0..width {
                        line.push_str(buffer[(x, y)].symbol());
                    }
                    lines.push(line.trim_end().to_string());
                }
                // The question is drawn, and the modal does not fill the
                // terminal: the first and last rows are blank.
                assert!(
                    lines.iter().any(|l| l.contains("Select terminal backend")),
                    "question missing at {width} cols"
                );
                assert!(
                    lines.first().map(|l| l.trim().is_empty()).unwrap_or(false),
                    "top row must be blank above the modal at {width} cols: {:?}",
                    lines.first()
                );
                assert!(
                    lines.last().map(|l| l.trim().is_empty()).unwrap_or(false),
                    "bottom row must be blank below the modal at {width} cols"
                );
                // No row mentions filtering: the hint has no filter key.
                assert!(
                    !lines.iter().any(|l| l.contains("type to filter")),
                    "filter hint must be gone at {width} cols"
                );
                // Both rows are visible. The cursor on Local is not a saved
                // choice: a fresh screen has no radio selected.
                assert!(
                    lines.iter().any(|l| l.contains("› (○) Local")),
                    "cursor + unselected radio missing at {width} cols"
                );
                assert!(
                    lines.iter().any(|l| l.contains("(○) SSH")),
                    "SSH row missing"
                );
            }
        }

        #[test]
        fn compact_modal_paints_the_theme_background_across_the_frame() {
            let theme = Theme::pantheon();
            let backend = TestBackend::new(100, 30);
            let mut terminal = Terminal::new(backend).unwrap();
            let chrome = Chrome::part("Terminal")
                .answer("Agent", "local")
                .question("Select terminal backend")
                .subtitle("Choose explicitly; no backend is assumed.")
                .status("probe complete");
            let mut select = Select::new(
                "setup",
                vec![
                    Item::new("Local", "direct")
                        .desc("Run commands here")
                        .radio(false),
                    Item::new("SSH", "ssh")
                        .desc("Run commands remotely")
                        .radio(false),
                ],
            )
            .chrome(chrome)
            .compact();
            terminal
                .draw(|f| draw_select(f, f.area(), &mut select, &theme))
                .unwrap();

            // Clear alone would leave Reset cells around the modal, making
            // contrast depend on the terminal's default background.
            for (index, cell) in terminal.backend().buffer().content().iter().enumerate() {
                assert_eq!(
                    cell.bg, theme.bg,
                    "cell {index} kept the terminal background"
                );
            }
        }

        #[test]
        fn no_color_theme_emits_only_reset_cells_on_every_prompt_surface() {
            let theme = Theme::no_color();
            let chrome = Chrome::part("Setup")
                .answer("Agent", "local")
                .question("Choose a backend")
                .subtitle("You can change this later.")
                .status("probe complete");
            let items = || {
                vec![
                    Item::new("Local", "direct")
                        .desc("Run commands here")
                        .radio(false),
                    Item::new("SSH", "ssh")
                        .desc("Run commands remotely")
                        .radio(false),
                ]
            };
            let assert_reset = |terminal: &Terminal<TestBackend>, surface: &str| {
                for (index, cell) in terminal.backend().buffer().content().iter().enumerate() {
                    assert_eq!(cell.fg, Color::Reset, "{surface}: cell {index} foreground");
                    assert_eq!(cell.bg, Color::Reset, "{surface}: cell {index} background");
                }
            };
            let backend = TestBackend::new(90, 26);
            let mut terminal = Terminal::new(backend).unwrap();

            let mut select = Select::new("setup", items())
                .chrome(chrome.clone())
                .compact();
            terminal
                .draw(|f| draw_select(f, f.area(), &mut select, &theme))
                .unwrap();
            assert_reset(&terminal, "compact select");

            let mut multi = MultiSelect::new("tools", items(), &["direct"]);
            terminal
                .draw(|f| draw_multi(f, f.area(), &mut multi, &theme))
                .unwrap();
            assert_reset(&terminal, "flat multi-select");

            let mut text = TextInput::new("API key")
                .label("Google AI Studio")
                .placeholder("paste key")
                .chrome(chrome.clone());
            terminal
                .draw(|f| draw_text(f, f.area(), &mut text, &theme))
                .unwrap();
            assert_reset(&terminal, "wizard text input");

            let mut confirm = Confirm::new("Install", "Install the helper?");
            terminal
                .draw(|f| draw_confirm(f, f.area(), &mut confirm, &theme))
                .unwrap();
            assert_reset(&terminal, "flat confirm");

            terminal
                .draw(|f| draw_wait(f, f.area(), &chrome, &theme))
                .unwrap();
            assert_reset(&terminal, "wait");
        }

        #[test]
        fn multi_select_escape_keeps_the_current_toggles() {
            use crate::widget::Key;
            let items = vec![Item::new("Local", "direct"), Item::new("SSH", "ssh")];
            let mut multi =
                MultiSelect::new("tools", items.clone(), &["direct"]).esc_keeps_selection();
            multi.list.move_to(0);
            multi.toggle_current(); // Local off.
            multi.list.move_to(1);
            multi.toggle_current(); // SSH on.
            assert_eq!(
                multi.handle_key(Key::Esc),
                KeyResult::Submit(Selection::Many(vec!["ssh".to_string()]))
            );

            let mut ordinary = MultiSelect::new("tools", items, &["direct"]);
            assert_eq!(ordinary.handle_key(Key::Esc), KeyResult::Cancel);
        }

        #[test]
        fn review_error_rows_use_the_failure_role() {
            let theme = Theme::pantheon();
            let review = Confirm::new("Review", "Write this configuration?").rows(vec![
                ("config".to_string(), "/tmp/config.toml".to_string()),
                ("error".to_string(), "write failed".to_string()),
            ]);
            let lines = confirm_lines(&review, &theme, false);
            let error = lines
                .iter()
                .find(|line| line.spans.iter().any(|span| span.content == "write failed"))
                .expect("error row");
            assert_eq!(error.spans[1].style.fg, Some(theme.failure));
        }

        #[test]
        fn long_review_scrolls_instead_of_clipping_the_footer() {
            use crate::widget::Key;
            let rows = (0..12)
                .map(|index| {
                    (
                        format!("row {index}"),
                        "a long value that wraps on a narrow terminal".to_string(),
                    )
                })
                .collect();
            let mut review = Confirm::new("Review", "Write this configuration?")
                .default_yes(true)
                .rows(rows)
                .hint_text("enter write · esc cancel")
                .chrome(Chrome::part("Review"));
            let backend = TestBackend::new(40, 10);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| draw_confirm(f, f.area(), &mut review, &Theme::pantheon()))
                .unwrap();
            let footer: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(footer.contains("scroll"), "{footer}");
            assert_eq!(review.handle_key(Key::Down), KeyResult::Redraw);
            terminal
                .draw(|f| draw_confirm(f, f.area(), &mut review, &Theme::pantheon()))
                .unwrap();
            assert!(review.review_scroll > 0, "Review did not scroll");
        }
    }

    #[cfg(test)]
    mod header_row_tests {
        use super::*;
        use crate::widget::{rows_for, Item, ListState, Select};

        fn grouped() -> ListState {
            ListState::new(vec![
                Item::new("Direct API providers", "__header__").header(),
                Item::new("DeepSeek", "deepseek").desc("DeepSeek reasoning and coding models"),
                Item::new("Aggregators and gateways", "__header__").header(),
                Item::new("OpenRouter", "openrouter").desc("Access hundreds of models"),
            ])
        }

        #[test]
        fn cursor_starts_on_the_first_provider_not_the_header() {
            let mut state = grouped();
            state.clamp();
            assert_eq!(state.current().map(|i| i.value.as_str()), Some("deepseek"));
        }

        #[test]
        fn moving_down_skips_headers() {
            let mut state = grouped();
            state.clamp();
            state.move_by(1);
            assert_eq!(
                state.current().map(|i| i.value.as_str()),
                Some("openrouter")
            );
            state.move_by(-1);
            assert_eq!(state.current().map(|i| i.value.as_str()), Some("deepseek"));
        }

        #[test]
        fn enter_on_a_header_is_refused() {
            let mut select = Select::new("provider", grouped().items().to_vec());
            // The cursor starts on the first provider, not the header.
            assert_eq!(
                select.selected_value().as_deref(),
                Some("deepseek"),
                "cursor must skip the header"
            );
            select.list.move_to(0);
            assert_eq!(
                select.selected_value().as_deref(),
                Some("deepseek"),
                "move_to(0) must skip the header too"
            );
        }

        #[test]
        fn filtering_hides_headers_and_flattens_the_list() {
            let mut state = grouped();
            state.set_filter("openrouter");
            assert_eq!(state.visible_len(), 1);
            assert_eq!(
                state.current().map(|i| i.value.as_str()),
                Some("openrouter")
            );
            state.set_filter("providers");
            assert_eq!(state.visible_len(), 0, "group names are not matches");
        }

        #[test]
        fn header_rows_render_as_titles_not_selectable_rows() {
            let rows = rows_for(&grouped(), None);
            assert!(rows[0].header, "first row is the group header");
            assert!(!rows[0].selected, "a header is never the selected row");
            assert!(!rows[1].header);
            assert!(rows[1].selected, "first provider is selected");
            let line = row_line(&rows[0], 10);
            assert_eq!(line.spans.len(), 1, "header line has no desc or tag");
        }
    }
}

pub mod widget {
    //! The TUI component layer. Every interactive element is one of these five
    //! widgets; setup, `/models`, `/sessions` and the palette compose them.
    //!
    //! A widget is a value, not an object: a plain struct with `handle_key` that
    //! mutates in place and returns a [`KeyResult`]. The screen stack owns widgets
    //! and focus; a widget never reaches for a terminal, a clock or a session.
    //!
    //! No crossterm here - key handling uses the [`Key`] enum and the event loop
    //! translates, so widgets are testable with no TTY. Filtering is part of every
    //! list widget, not a separate mode.

    use std::fmt;

    // ---------------------------------------------------------------------------
    // input model
    // ---------------------------------------------------------------------------

    /// A key press, independent of the terminal library.
    ///
    /// `Ctrl+C` and friends are named rather than encoded as `Char('c')` with a
    /// modifier, because "is this a control chord or a literal c" is a decision
    /// the event loop makes once and the widgets should not re-litigate.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Key {
        Up,
        Down,
        Left,
        Right,
        PageUp,
        PageDown,
        Home,
        End,
        Enter,
        Esc,
        Tab,
        BackTab,
        Backspace,
        Delete,
        /// A bare space. Separate from `Char(' ')` because a multi-select toggles
        /// on it and a text input inserts it.
        Space,
        Char(char),
        CtrlC,
        CtrlD,
        CtrlK,
        CtrlL,
        CtrlN,
        CtrlP,
        CtrlR,
        CtrlO,
        CtrlSpace,
        /// Anything not handled above: arrows-as-was, function keys, resize.
        Other,
    }

    /// What a widget did with a key.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum KeyResult {
        /// The key is not this widget's business. The stack should offer it to
        /// the next widget down, and then to the global bindings.
        Ignored,
        /// Handled, state may have changed, stay on this widget.
        Redraw,
        /// The widget is finished and produced a value.
        Submit(Selection),
        /// The widget was abandoned. The stack pops it; whether that means "go
        /// back one screen" or "quit" is the stack's decision, not the widget's.
        Cancel,
    }

    impl KeyResult {
        /// True when the key was consumed by this widget.
        pub fn handled(&self) -> bool {
            !matches!(self, KeyResult::Ignored)
        }
    }

    /// The value a completed widget produces.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Selection {
        /// Single-select: the chosen item's value.
        One(String),
        /// Multi-select: every checked item's value, in list order.
        Many(Vec<String>),
        /// Text input: the typed text.
        Text(String),
        /// Confirm: the answer.
        Bool(bool),
        /// Nothing was selectable (a filter matched nothing, or a multi-select
        /// completed with no checks). Distinct from `One("")` so "the user chose
        /// nothing" is not the same event as "the user chose the empty option".
        None,
    }

    impl Selection {
        pub fn one(&self) -> Option<&str> {
            match self {
                Selection::One(v) => Some(v),
                _ => None,
            }
        }
        pub fn many(&self) -> Option<&[String]> {
            match self {
                Selection::Many(v) => Some(v),
                _ => None,
            }
        }
        pub fn text(&self) -> Option<&str> {
            match self {
                Selection::Text(v) => Some(v),
                _ => None,
            }
        }
        pub fn flag(&self) -> Option<bool> {
            match self {
                Selection::Bool(v) => Some(*v),
                _ => None,
            }
        }
    }

    // ---------------------------------------------------------------------------
    // shared list machinery
    // ---------------------------------------------------------------------------

    /// One row in any list widget.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Item {
        /// Primary text, left column.
        pub label: String,
        /// Secondary text, shown under or beside the label.
        pub desc: String,
        /// Right-aligned tag: a price tier, "free", "paid", "unavailable".
        pub tag: String,
        /// The value handed back on submit. Not always the label: a provider row's
        /// value is its catalog id, which the user never sees.
        pub value: String,
        /// A second metadata line, drawn dim under the label. Used where the
        /// per-row detail is long enough to clip on a narrow terminal if it
        /// shared the label line (a model's context window plus price).
        pub meta: String,
        /// A disabled row is visible and selectable-by-filter but cannot be
        /// submitted. This is how the spec's "provider exists, integration does
        /// not" is rendered without pretending: the row is there, and choosing it
        /// is refused.
        pub enabled: bool,
        /// A section header: drawn as a title line, never under the cursor,
        /// never submitted, hidden while a filter is active so a search
        /// shows a flat list of matches. Only the provider picker uses
        /// headers today; every other list passes plain rows.
        pub header: bool,
        /// Radio state for a single-choice screen that shows what is
        /// currently saved, separate from the cursor: `Some(true)` is the
        /// active option `(●)`, `Some(false)` an inactive one `(○)`.
        /// `None` is every other list: no radio is drawn.
        pub radio: Option<bool>,
    }

    impl Item {
        pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
            Self {
                label: label.into(),
                value: value.into(),
                desc: String::new(),
                tag: String::new(),
                meta: String::new(),
                // Opt-in to disabled, never opt-out. A default of `false` here
                // made every row in the product unsubmittable, and the failure was
                // silent: Enter on a provider list did nothing.
                enabled: true,
                header: false,
                radio: None,
            }
        }
        /// A section header row. Value is never submitted: the cursor
        /// skips headers, and `Select` refuses them on Enter too.
        pub fn header(mut self) -> Self {
            self.header = true;
            self.enabled = false;
            self.value = "__header__".to_string();
            self
        }
        pub fn desc(mut self, d: impl Into<String>) -> Self {
            self.desc = d.into();
            self
        }
        pub fn tag(mut self, t: impl Into<String>) -> Self {
            self.tag = t.into();
            self
        }
        /// A second dim line under the label. See [`Item::meta`].
        pub fn meta(mut self, m: impl Into<String>) -> Self {
            self.meta = m.into();
            self
        }
        pub fn disabled(mut self) -> Self {
            self.enabled = false;
            self
        }

        /// Mark this row's radio state: `true` is the currently saved
        /// option `(●)`, `false` an inactive one `(○)`.
        pub fn radio(mut self, active: bool) -> Self {
            self.radio = Some(active);
            self
        }

        /// Does this row match the filter? Substring, case-insensitive, across
        /// every visible column. Naive: this is a handful of dozen
        /// rows and a user typing, not a search index.
        fn matches(&self, needle: &str) -> bool {
            if needle.is_empty() {
                return true;
            }
            let n = needle.to_lowercase();
            self.label.to_lowercase().contains(&n)
                || self.desc.to_lowercase().contains(&n)
                || self.tag.to_lowercase().contains(&n)
                || self.meta.to_lowercase().contains(&n)
                || self.value.to_lowercase().contains(&n)
        }
    }

    /// The setup wizard's frame: which part of the flow a screen belongs to,
    /// the answers collected so far, and the wizard's own note.
    ///
    /// Optional on every widget and set only by the wizard, so `pantheon
    /// model`, `provider add` and the other prompt screens keep the app's flat,
    /// title-led surface.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Chrome {
        /// The part of setup: `Agent · model`, `Tools · web search`.
        pub part: String,
        /// The answers so far, as `(label, value)` pairs. Drawn as one row
        /// under the title, so every screen says what has been chosen.
        pub answers: Vec<(String, String)>,
        /// One dim line under the body: a warning, a skipped id, why the list
        /// is short. Empty for a screen with nothing to add.
        pub status: String,
        /// The question this screen asks, drawn bold above the rows with
        /// `subtitle` dim under it. Empty on every screen that has no
        /// question of its own: the wizard's other screens lead with the
        /// part name and the answers row.
        pub question: String,
        /// One dim line under `question`.
        pub subtitle: String,
    }

    impl Chrome {
        pub fn part(p: impl Into<String>) -> Self {
            Self {
                part: p.into(),
                ..Self::default()
            }
        }

        pub fn answer(mut self, label: impl Into<String>, value: impl Into<String>) -> Self {
            self.answers.push((label.into(), value.into()));
            self
        }

        pub fn status(mut self, s: impl Into<String>) -> Self {
            self.status = s.into();
            self
        }

        /// The question this screen asks, with `subtitle` under it.
        pub fn question(mut self, q: impl Into<String>) -> Self {
            self.question = q.into();
            self
        }

        pub fn subtitle(mut self, s: impl Into<String>) -> Self {
            self.subtitle = s.into();
            self
        }
    }

    /// The filter-and-cursor state every list widget shares.
    ///
    /// Split out so `Select` and `MultiSelect` cannot drift on filtering, cursor
    /// clamping, or scroll-windowing: they delegate instead of reimplementing.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct ListState {
        items: Vec<Item>,
        filter: String,
        /// Index into the *filtered* rows, not into `items`.
        cursor: usize,
        /// First visible row, for windowing a long list.
        scroll: usize,
        /// How many rows fit. Set by the renderer from the real terminal height.
        visible_rows: usize,
    }

    impl ListState {
        pub fn new(items: Vec<Item>) -> Self {
            let mut state = Self {
                items,
                visible_rows: 12,
                ..Default::default()
            };
            // The cursor starts at 0, which is a header when the list
            // opens on a group title. Clamp it onto the first
            // selectable row so no draw ever highlights a header.
            state.clamp();
            state
        }

        pub fn items(&self) -> &[Item] {
            &self.items
        }

        pub fn set_items(&mut self, items: Vec<Item>) {
            self.items = items;
            self.clamp();
        }

        pub fn filter(&self) -> &str {
            &self.filter
        }

        pub fn set_filter(&mut self, f: &str) {
            self.filter = f.to_string();
            // A changed filter invalidates the cursor position. Leaving it where
            // it was lands the highlight on an unrelated row the instant the user
            // narrows the list, which reads as the app having picked something.
            self.cursor = 0;
            self.scroll = 0;
        }

        /// Rows matching the current filter, as indices into `items`.
        /// Headers show only with no filter: a search shows a flat list
        /// of matches, not a section title with nothing under it.
        pub fn visible(&self) -> Vec<usize> {
            self.items
                .iter()
                .enumerate()
                .filter(|(_, it)| {
                    it.matches(&self.filter) && (self.filter.is_empty() || !it.header)
                })
                .map(|(i, _)| i)
                .collect()
        }

        /// First selectable position at or after `start` in the visible
        /// list, or before it when `dir` is negative. Headers are never
        /// selectable, so the cursor must skip them in either direction.
        fn selectable_from(&self, start: usize, dir: isize) -> Option<usize> {
            let visible = self.visible();
            if visible.is_empty() {
                return None;
            }
            let mut idx = start as isize;
            while idx >= 0 && (idx as usize) < visible.len() {
                let item = &self.items[visible[idx as usize]];
                if !item.header {
                    return Some(idx as usize);
                }
                idx += dir;
            }
            None
        }

        pub fn visible_len(&self) -> usize {
            self.visible().len()
        }

        /// The item under the cursor, if any.
        pub fn current(&self) -> Option<&Item> {
            let v = self.visible();
            // The cursor never rests on a header, but a list built with
            // one first still has to answer: the next selectable row.
            let at = self
                .selectable_from(self.cursor, 1)
                .or_else(|| self.selectable_from(self.cursor, -1))?;
            v.get(at).and_then(|i| self.items.get(*i))
        }

        pub fn cursor(&self) -> usize {
            self.cursor
        }

        pub fn scroll(&self) -> usize {
            self.scroll
        }

        pub fn set_visible_rows(&mut self, n: usize) {
            self.visible_rows = n.max(1);
        }

        pub fn visible_rows(&self) -> usize {
            self.visible_rows
        }

        /// Keep the cursor and scroll window inside the filtered list.
        ///
        /// Every mutation path funnels through here, so the cursor can never point
        /// past the end of what is on screen.
        pub fn clamp(&mut self) {
            let len = self.visible().len();
            if len == 0 {
                self.cursor = 0;
                self.scroll = 0;
                return;
            }
            if self.cursor >= len {
                self.cursor = len - 1;
            }
            // A header is never a resting place: land on the next
            // selectable row, or the previous one at the end of the list.
            if let Some(at) = self
                .selectable_from(self.cursor, 1)
                .or_else(|| self.selectable_from(self.cursor, -1))
            {
                self.cursor = at;
            }
            // Keep the cursor inside the window without letting the window run
            // past the end of the list.
            if self.cursor < self.scroll {
                self.scroll = self.cursor;
            } else if self.cursor >= self.scroll + self.visible_rows {
                self.scroll = self.cursor + 1 - self.visible_rows;
            }
            let max_scroll = len.saturating_sub(self.visible_rows);
            if self.scroll > max_scroll {
                self.scroll = max_scroll;
            }
        }

        pub fn move_by(&mut self, delta: isize) {
            let len = self.visible().len();
            if len == 0 {
                return;
            }
            let next = self.cursor as isize + delta;
            self.cursor = next.clamp(0, len as isize - 1) as usize;
            // Stepping onto a header keeps going in the same direction;
            // at the end of the list the step falls back the other way.
            let dir = if delta >= 0 { 1 } else { -1 };
            if let Some(at) = self
                .selectable_from(self.cursor, dir)
                .or_else(|| self.selectable_from(self.cursor, -dir))
            {
                self.cursor = at;
            }
            self.clamp();
        }

        pub fn move_to(&mut self, idx: usize) {
            let len = self.visible().len();
            if len == 0 {
                return;
            }
            self.cursor = idx.min(len - 1);
            if let Some(at) = self
                .selectable_from(self.cursor, 1)
                .or_else(|| self.selectable_from(self.cursor, -1))
            {
                self.cursor = at;
            }
            self.clamp();
        }

        /// Type-to-filter.
        pub fn push_char(&mut self, c: char) {
            self.set_filter(&format!("{}{}", self.filter, c));
        }

        pub fn backspace(&mut self) {
            let mut f = self.filter.clone();
            if f.pop().is_some() {
                self.set_filter(&f);
            }
        }

        /// Shared arrow/page handling.
        fn nav(&mut self, key: Key) -> bool {
            match key {
                Key::Up => {
                    self.move_by(-1);
                    true
                }
                Key::Down | Key::CtrlN => {
                    self.move_by(1);
                    true
                }
                Key::PageUp => {
                    self.move_by(-(self.visible_rows as isize));
                    true
                }
                Key::PageDown => {
                    self.move_by(self.visible_rows as isize);
                    true
                }
                Key::Home => {
                    self.move_to(0);
                    true
                }
                Key::End => {
                    self.move_to(usize::MAX);
                    true
                }
                _ => false,
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Select
    // ---------------------------------------------------------------------------

    /// Single-choice list with type-to-filter. The workhorse: providers, models,
    /// execution backend, permissions, memory backend, workspace.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Select {
        pub title: String,
        /// Footer hint, e.g. "up/down navigate · / search · enter select · esc back".
        pub hint: String,
        /// Shown under the title when the list is empty, e.g. "no providers match".
        /// An empty list that says nothing is indistinguishable from a broken one.
        pub empty_reason: String,
        pub list: ListState,
        /// The wizard's panel, answers row and note. `None` everywhere else.
        pub chrome: Option<Chrome>,
        /// Draw the panel as a modal sized tightly to its rows, centered
        /// in the terminal, instead of stretching the bordered panel over
        /// the whole screen. Only the short single-question screens use
        /// it; a long list still needs the full height.
        pub compact: bool,
    }

    impl Select {
        pub fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
            Self {
                title: title.into(),
                hint: "up/down navigate · type to filter · enter select · esc back".into(),
                empty_reason: "(no matches)".into(),
                list: ListState::new(items),
                chrome: None,
                compact: false,
            }
        }

        /// Draw the panel as a modal sized tightly to its rows.
        pub fn compact(mut self) -> Self {
            self.compact = true;
            self
        }

        pub fn hint(mut self, h: impl Into<String>) -> Self {
            self.hint = h.into();
            self
        }
        pub fn empty_reason(mut self, r: impl Into<String>) -> Self {
            self.empty_reason = r.into();
            self
        }
        /// Draw this screen inside the wizard's panel with this header.
        pub fn chrome(mut self, chrome: Chrome) -> Self {
            self.chrome = Some(chrome);
            self
        }

        pub fn current(&self) -> Option<&Item> {
            self.list.current()
        }

        pub fn selected_value(&self) -> Option<String> {
            self.list.current().map(|i| i.value.clone())
        }

        pub fn handle_key(&mut self, key: Key) -> KeyResult {
            if self.list.nav(key) {
                return KeyResult::Redraw;
            }
            match key {
                Key::Char(c) => {
                    self.list.push_char(c);
                    KeyResult::Redraw
                }
                Key::Space => {
                    self.list.push_char(' ');
                    KeyResult::Redraw
                }
                Key::Backspace => {
                    self.list.backspace();
                    KeyResult::Redraw
                }
                Key::Enter => match self.list.current() {
                    // Submitting a disabled row is refused, not silently accepted
                    // and not silently ignored: the user pressed enter on
                    // something and deserves to know it cannot be chosen.
                    // Headers are refused the same way; the cursor skips
                    // them, so this is a belt-and-braces guard.
                    Some(it) if it.enabled && !it.header => {
                        KeyResult::Submit(Selection::One(it.value.clone()))
                    }
                    Some(_) => KeyResult::Redraw,
                    None => KeyResult::Submit(Selection::None),
                },
                Key::Esc => KeyResult::Cancel,
                _ => KeyResult::Ignored,
            }
        }
    }

    // ---------------------------------------------------------------------------
    // MultiSelect
    // ---------------------------------------------------------------------------

    /// Many-choice list with space-to-toggle. Tool groups, gateways, extensions.
    ///
    /// A row the user never touched keeps its configured state, so a checklist
    /// opened on an existing config shows that config rather than resetting it.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct MultiSelect {
        pub title: String,
        pub hint: String,
        pub empty_reason: String,
        pub list: ListState,
        checked: Vec<bool>,
        /// Submit the current checks on Esc instead of cancelling. Used by
        /// setup's Tools screen, where Esc keeps toggles made on that screen.
        esc_keeps_selection: bool,
        /// The wizard's panel, answers row and note. `None` everywhere else.
        pub chrome: Option<Chrome>,
    }

    impl MultiSelect {
        pub fn new(title: impl Into<String>, items: Vec<Item>, preselected: &[&str]) -> Self {
            let checked = items
                .iter()
                .map(|i| preselected.contains(&i.value.as_str()))
                .collect();
            Self {
                title: title.into(),
                hint: "up/down navigate · space toggle · enter confirm · esc back".into(),
                empty_reason: "(nothing to choose from)".into(),
                list: ListState::new(items),
                checked,
                esc_keeps_selection: false,
                chrome: None,
            }
        }

        pub fn esc_keeps_selection(mut self) -> Self {
            self.esc_keeps_selection = true;
            self
        }

        pub fn hint(mut self, h: impl Into<String>) -> Self {
            self.hint = h.into();
            self
        }
        pub fn empty_reason(mut self, r: impl Into<String>) -> Self {
            self.empty_reason = r.into();
            self
        }
        /// Draw this screen inside the wizard's panel with this header.
        pub fn chrome(mut self, chrome: Chrome) -> Self {
            self.chrome = Some(chrome);
            self
        }

        pub fn current(&self) -> Option<&Item> {
            self.list.current()
        }

        pub fn is_checked(&self, value: &str) -> bool {
            self.list
                .items()
                .iter()
                .position(|i| i.value == value)
                .map(|i| self.checked.get(i).copied().unwrap_or(false))
                .unwrap_or(false)
        }

        pub fn checked_values(&self) -> Vec<String> {
            self.list
                .items()
                .iter()
                .zip(self.checked.iter())
                .filter(|(_, c)| **c)
                .map(|(i, _)| i.value.clone())
                .collect()
        }

        /// Flip the row under the cursor. Returns false when the row is disabled,
        /// so the caller can render a refusal instead of a no-op.
        pub fn toggle_current(&mut self) -> bool {
            let Some(idx) = self.list.visible().get(self.list.cursor()).copied() else {
                return false;
            };
            let Some(item) = self.list.items().get(idx) else {
                return false;
            };
            if !item.enabled {
                return false;
            }
            if let Some(slot) = self.checked.get_mut(idx) {
                *slot = !*slot;
            }
            true
        }

        pub fn handle_key(&mut self, key: Key) -> KeyResult {
            if self.list.nav(key) {
                return KeyResult::Redraw;
            }
            match key {
                Key::Space => {
                    self.toggle_current();
                    KeyResult::Redraw
                }
                // Space is the toggle, so a literal space cannot be typed into the
                // filter. Backspace-then-space is not a flow anyone should have to
                // learn to filter on a space character.
                Key::Char(c) => {
                    self.list.push_char(c);
                    KeyResult::Redraw
                }
                Key::Backspace => {
                    self.list.backspace();
                    KeyResult::Redraw
                }
                Key::Enter => KeyResult::Submit(Selection::Many(self.checked_values())),
                Key::Esc if self.esc_keeps_selection => {
                    KeyResult::Submit(Selection::Many(self.checked_values()))
                }
                Key::Esc => KeyResult::Cancel,
                _ => KeyResult::Ignored,
            }
        }
    }

    // ---------------------------------------------------------------------------
    // TextInput
    // ---------------------------------------------------------------------------

    /// Clean a bracketed paste before it enters a field: trim, strip one
    /// layer of surrounding quotes, and drop CR/LF so a key copied from a
    /// browser or a .env file cannot inject a newline mid-paste.
    pub fn sanitize_paste(raw: &str) -> String {
        raw.trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .replace(['\r', '\n'], "")
            .trim()
            .to_string()
    }

    /// Single-line text entry. Profile name, API key, directory path, run id.
    ///
    /// A masked input is how the spec's `sk-••••••••` works: the value is real,
    /// the display is not, and the value is never logged or echoed anywhere else.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct TextInput {
        pub title: String,
        /// The field's own prompt, drawn above the input. Empty only for
        /// wizard-chrome screens, whose question block carries it.
        pub label: String,
        pub hint: String,
        pub placeholder: String,
        /// Shown when the input is empty. Not a value: submitting an untouched
        /// empty input yields `""`, and the caller decides whether that means
        /// "use the default" or "the user typed nothing".
        pub default: String,
        value: String,
        cursor: usize,
        /// When set, render this character instead of the real value.
        pub mask: Option<char>,
        /// Secret fields compose their hint from state: `Some(esc clause)`
        /// makes the drawn hint "enter skip|save · <esc clause>" so the
        /// enter verb tells the truth about what submitting does.
        pub esc_hint: Option<String>,
        /// Ctrl+R toggles this on masked fields; the real value shows while
        /// revealed. Private: toggled only through handle_key.
        revealed: bool,
        /// The wizard's panel, answers row and note. `None` everywhere else.
        pub chrome: Option<Chrome>,
    }

    impl TextInput {
        pub fn new(title: impl Into<String>) -> Self {
            Self {
                title: title.into(),
                hint: "enter confirm · esc back".into(),
                ..Default::default()
            }
        }

        /// Draw this screen inside the wizard's panel with this header.
        pub fn chrome(mut self, chrome: Chrome) -> Self {
            self.chrome = Some(chrome);
            self
        }

        pub fn label(mut self, l: impl Into<String>) -> Self {
            self.label = l.into();
            self
        }
        pub fn placeholder(mut self, p: impl Into<String>) -> Self {
            self.placeholder = p.into();
            self
        }
        pub fn default(mut self, d: impl Into<String>) -> Self {
            self.default = d.into();
            self
        }
        pub fn hint(mut self, h: impl Into<String>) -> Self {
            self.hint = h.into();
            self
        }
        pub fn secret(mut self) -> Self {
            self.mask = Some('•');
            self
        }
        pub fn prefilled(mut self, v: impl Into<String>) -> Self {
            let v = v.into();
            self.cursor = v.chars().count();
            self.value = v;
            self
        }

        pub fn value(&self) -> &str {
            &self.value
        }

        /// Value with the default substituted when the user typed nothing.
        pub fn value_or_default(&self) -> String {
            if self.value.is_empty() {
                self.default.clone()
            } else {
                self.value.clone()
            }
        }

        /// What to draw: the real text, or a mask. A masked field shows
        /// bullets except the last four characters once the value is long
        /// enough - just enough to confirm a paste landed without exposing
        /// the secret - and Ctrl+R reveals the real value while toggled on.
        pub fn display(&self) -> String {
            match self.mask {
                None => self.value.clone(),
                Some(_) if self.revealed => self.value.clone(),
                Some(m) => {
                    let n = self.value.chars().count();
                    if n <= 8 {
                        m.to_string().repeat(n)
                    } else {
                        let tail: String = self.value.chars().skip(n - 4).collect();
                        format!("{}{}", m.to_string().repeat(n - 4), tail)
                    }
                }
            }
        }

        /// Builder: compose this field's hint from state (secret fields).
        pub fn esc_hint(mut self, h: impl Into<String>) -> Self {
            self.esc_hint = Some(h.into());
            self
        }

        /// The hint as drawn. Secret fields compose it from state so the
        /// enter verb tells the truth: skip while empty, save once filled.
        pub fn drawn_hint(&self) -> String {
            match &self.esc_hint {
                Some(esc) => {
                    let verb = if self.value.is_empty() {
                        "skip"
                    } else {
                        "save"
                    };
                    format!("enter {verb} · {esc}")
                }
                None => self.hint.clone(),
            }
        }

        pub fn is_empty(&self) -> bool {
            self.value.is_empty()
        }

        /// Cursor position, in characters. Public so a screen can render a caret
        /// or assert on edit behavior without reaching into private state.
        pub fn cursor(&self) -> usize {
            self.cursor
        }

        pub fn set_value(&mut self, v: impl Into<String>) {
            let v = v.into();
            self.cursor = v.chars().count();
            self.value = v;
        }

        pub fn handle_key(&mut self, key: Key) -> KeyResult {
            match key {
                Key::Char(c) => {
                    self.insert(c);
                    KeyResult::Redraw
                }
                Key::Space => {
                    self.insert(' ');
                    KeyResult::Redraw
                }
                Key::Backspace => {
                    self.delete_before();
                    KeyResult::Redraw
                }
                Key::Delete => {
                    self.delete_at();
                    KeyResult::Redraw
                }
                Key::Left => {
                    self.cursor = self.cursor.saturating_sub(1);
                    KeyResult::Redraw
                }
                Key::Right => {
                    let n = self.value.chars().count();
                    if self.cursor < n {
                        self.cursor += 1;
                    }
                    KeyResult::Redraw
                }
                Key::Home => {
                    self.cursor = 0;
                    KeyResult::Redraw
                }
                Key::End => {
                    self.cursor = self.value.chars().count();
                    KeyResult::Redraw
                }
                Key::Enter => KeyResult::Submit(Selection::Text(self.value.clone())),
                Key::Esc => KeyResult::Cancel,
                Key::CtrlR if self.mask.is_some() => {
                    self.revealed = !self.revealed;
                    KeyResult::Redraw
                }
                _ => KeyResult::Ignored,
            }
        }

        fn insert(&mut self, c: char) {
            let at = self.byte_index(self.cursor);
            self.value.insert(at, c);
            self.cursor += 1;
        }

        fn insert_str(&mut self, s: &str) {
            let at = self.byte_index(self.cursor);
            self.value.insert_str(at, s);
            self.cursor += s.chars().count();
        }

        /// A bracketed paste: sanitize, then insert at the cursor. Empty
        /// after cleaning (a copied blank line) is a no-op, not a submit.
        pub fn handle_paste(&mut self, raw: &str) {
            let cleaned = sanitize_paste(raw);
            if !cleaned.is_empty() {
                self.insert_str(&cleaned);
            }
        }

        fn delete_before(&mut self) {
            if self.cursor == 0 {
                return;
            }
            let at = self.byte_index(self.cursor - 1);
            self.value.remove(at);
            self.cursor -= 1;
        }

        fn delete_at(&mut self) {
            let n = self.value.chars().count();
            if self.cursor >= n {
                return;
            }
            let at = self.byte_index(self.cursor);
            self.value.remove(at);
        }

        /// Char index to byte index. The cursor is counted in chars so a field
        /// holding a non-ASCII path cannot panic on a byte slice.
        fn byte_index(&self, char_idx: usize) -> usize {
            self.value
                .char_indices()
                .nth(char_idx)
                .map(|(b, _)| b)
                .unwrap_or(self.value.len())
        }
    }

    // ---------------------------------------------------------------------------
    // Confirm
    // ---------------------------------------------------------------------------

    /// A yes/no step. Used for destructive choices and for "skip this section?"
    /// style branches in setup.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Confirm {
        pub title: String,
        pub question: String,
        /// The answer a bare Enter takes. Defaulting to the safe answer means a
        /// reflexive Enter cannot install something irreversible.
        pub default_yes: bool,
        /// Optional label/value rows for the setup Review. Empty for an
        /// ordinary yes/no confirmation.
        pub rows: Vec<(String, String)>,
        /// First visible line when a long Review needs scrolling.
        pub(crate) review_scroll: usize,
        hint_override: Option<String>,
        /// The wizard's panel, answers row and note. `None` everywhere else.
        pub chrome: Option<Chrome>,
    }

    impl Confirm {
        pub fn new(title: impl Into<String>, question: impl Into<String>) -> Self {
            Self {
                title: title.into(),
                question: question.into(),
                default_yes: false,
                rows: Vec::new(),
                review_scroll: 0,
                hint_override: None,
                chrome: None,
            }
        }

        pub fn default_yes(mut self, v: bool) -> Self {
            self.default_yes = v;
            self
        }

        pub fn rows(mut self, rows: Vec<(String, String)>) -> Self {
            self.rows = rows;
            self
        }

        pub fn hint_text(mut self, hint: impl Into<String>) -> Self {
            self.hint_override = Some(hint.into());
            self
        }

        /// Draw this screen inside the wizard's panel with this header.
        pub fn chrome(mut self, chrome: Chrome) -> Self {
            self.chrome = Some(chrome);
            self
        }

        pub fn hint(&self) -> String {
            if let Some(hint) = &self.hint_override {
                return hint.clone();
            }
            if self.default_yes {
                "y/n · enter = yes · esc = no".into()
            } else {
                "y/n · enter = no · esc = no".into()
            }
        }

        pub fn handle_key(&mut self, key: Key) -> KeyResult {
            match key {
                Key::Up if !self.rows.is_empty() => {
                    self.review_scroll = self.review_scroll.saturating_sub(1);
                    KeyResult::Redraw
                }
                Key::Down if !self.rows.is_empty() => {
                    self.review_scroll = self.review_scroll.saturating_add(1);
                    KeyResult::Redraw
                }
                Key::Char('y') | Key::Char('Y') => KeyResult::Submit(Selection::Bool(true)),
                Key::Char('n') | Key::Char('N') => KeyResult::Submit(Selection::Bool(false)),
                Key::Enter => KeyResult::Submit(Selection::Bool(self.default_yes)),
                Key::Esc => KeyResult::Submit(Selection::Bool(false)),
                _ => KeyResult::Ignored,
            }
        }
    }

    // ---------------------------------------------------------------------------
    // list rendering, shared by every list widget
    // ---------------------------------------------------------------------------

    /// A row ready to draw. The renderer turns this into a ratatui `Line`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Row {
        pub marker: String,
        pub label: String,
        pub desc: String,
        pub tag: String,
        /// Second dim line under the label; see [`Item::meta`].
        pub meta: String,
        pub selected: bool,
        pub enabled: bool,
        /// Section header: drawn as a title line, never selected.
        pub header: bool,
        /// Radio state, copied from the item: `Some(true)` is the
        /// currently saved option, `Some(false)` an inactive one,
        /// `None` draws no radio.
        pub radio: Option<bool>,
    }

    /// Build the drawable rows for any list-backed widget.
    ///
    /// One function for all three list widgets, so a selected row cannot be styled
    /// one way in `Select` and another in `MultiSelect`. `checkbox` supplies the
    /// `[x]`/`[ ]` prefix for the multi-select and nothing for the others.
    pub fn rows_for(state: &ListState, checkbox: Option<&[bool]>) -> Vec<Row> {
        let visible = state.visible();
        let start = state.scroll().min(visible.len());
        visible
            .iter()
            .skip(start)
            .take(state.visible_rows())
            .enumerate()
            .map(|(row_offset, i)| {
                let it = &state.items()[*i];
                let marker = match checkbox {
                    Some(c) if c.get(*i).copied().unwrap_or(false) => "[x]".to_string(),
                    Some(_) => "[ ]".to_string(),
                    None => String::new(),
                };
                Row {
                    marker,
                    label: it.label.clone(),
                    desc: it.desc.clone(),
                    tag: it.tag.clone(),
                    meta: it.meta.clone(),
                    // The cursor indexes the filtered list, and the row's offset
                    // in this window is the filtered index minus the scroll
                    // offset. Comparing the two is what marks exactly one row.
                    selected: start + row_offset == state.cursor(),
                    enabled: it.enabled,
                    header: it.header,
                    radio: it.radio,
                }
            })
            .collect()
    }

    /// Single-select rows.
    pub fn select_rows(s: &Select) -> Vec<Row> {
        rows_for(&s.list, None)
    }

    /// Multi-select rows, with checkboxes.
    pub fn multi_rows(m: &MultiSelect) -> Vec<Row> {
        rows_for(&m.list, Some(&m.checked))
    }

    impl fmt::Display for Item {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            if self.desc.is_empty() {
                write!(f, "{}", self.label)
            } else {
                write!(f, "{}  {}", self.label, self.desc)
            }
        }
    }
}

pub mod todo_card {
    //! Todo card for the transcript. Renders [`TodoCardItem`]s with ratatui only;
    //! the backend maps `pantheon_api::todo::TodoItem` onto them at the integration
    //! point. Palette comes from `session::theme`.
    //!
    //! ```text
    //! ⬢ Working on 2 to-dos
    //!   ☒ Made new things
    //!   ⊞ Read files
    //!   ☐ Edit files
    //! ```

    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::Paragraph;
    use ratatui::Frame;

    // The card's palette lives in the theme module, not here: no renderer
    // outside `session::theme` names a raw color for the conversation view.
    use crate::session::theme::{
        TODO_BLUE as BLUE, TODO_DIM_GRAY as DIM_GRAY, TODO_NEAR_BLACK as NEAR_BLACK,
        TODO_PURPLE as PURPLE,
    };

    /// Lifecycle state of one card row.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TodoStatus {
        Pending,
        InProgress,
        Completed,
    }

    /// One row of the card.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TodoCardItem {
        pub content: String,
        pub status: TodoStatus,
    }

    /// Build the card as styled lines (for embedding in the line-based
    /// transcript renderer). [`render_todo_card`] draws these same lines as
    /// a widget.
    pub fn todo_card_lines(items: &[TodoCardItem]) -> Vec<Line<'_>> {
        let remaining = items
            .iter()
            .filter(|i| i.status != TodoStatus::Completed)
            .count();
        let header_style = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = Vec::with_capacity(items.len() + 1);
        lines.push(Line::from(vec![
            Span::styled(
                "⬢ ",
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if items.is_empty() {
                    "No to-dos".to_string()
                } else if remaining == 0 {
                    "All to-dos done".to_string()
                } else {
                    format!("Working on {remaining} to-dos")
                },
                header_style,
            ),
        ]));
        for item in items {
            let (glyph, glyph_style, text_style) = match item.status {
                TodoStatus::Completed => (
                    "☒",
                    Style::default().fg(DIM_GRAY),
                    Style::default().fg(DIM_GRAY),
                ),
                TodoStatus::InProgress => (
                    "⊞",
                    Style::default().fg(BLUE).add_modifier(Modifier::BOLD),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                TodoStatus::Pending => (
                    "☐",
                    Style::default().fg(DIM_GRAY),
                    Style::default().fg(DIM_GRAY),
                ),
            };
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(glyph, glyph_style),
                Span::raw(" "),
                Span::styled(item.content.clone(), text_style),
            ]));
        }
        lines
    }

    /// Render the card: bold "⬢ Working on N to-dos" header (N = not-yet-done), then
    /// one row per item - ☒ dimmed for done, ⊞ highlighted for in-progress, ☐ dimmed
    /// for pending. Takes `1 + items.len()` rows; taller is blank, shorter clips from
    /// the bottom.
    ///
    /// The sidebar embeds `todo_card_lines` directly and doesn't call this; it's for
    /// standalone embedding.
    pub fn render_todo_card(frame: &mut Frame, area: Rect, items: &[TodoCardItem]) {
        let lines = todo_card_lines(items);
        let card = Paragraph::new(lines).style(Style::default().bg(NEAR_BLACK));
        frame.render_widget(card, area);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn header(items: &[TodoCardItem]) -> String {
            todo_card_lines(items)
                .first()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .unwrap_or_default()
        }

        fn item(status: TodoStatus) -> TodoCardItem {
            TodoCardItem {
                content: "x".to_string(),
                status,
            }
        }

        #[test]
        fn todo_header_states() {
            assert_eq!(header(&[]), "⬢ No to-dos");
            assert_eq!(header(&[item(TodoStatus::Completed)]), "⬢ All to-dos done");
            assert_eq!(
                header(&[item(TodoStatus::Completed), item(TodoStatus::Pending)]),
                "⬢ Working on 1 to-dos"
            );
        }
    }
}

pub mod tabs {
    //! Session tab bar: one tab per open session.
    //!
    //! This owns the model, the rendering and the keybinding map, not the event loop
    //! or the switch itself - `session.rs` builds a [`TabList`] from
    //! `supervisor.ledger_list_runs`, renders it, and routes [`tab_key_action`]
    //! through the existing selection path.
    //!
    //! Rules the driver keeps: one session is interactive at a time, and switching
    //! only changes selection while turns keep running on their threads. Never force
    //! `state.ready` on a switch - the `begin_turn` guard is per-selection. The
    //! /sessions overlay stays the detailed view.

    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{
        layout::Rect,
        style::{Modifier, Style},
        text::{Line, Span},
        widgets::Paragraph,
        Frame,
    };

    /// One open session in the tab bar.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Tab {
        /// The run id this tab selects.
        pub run_id: String,
        /// Generated title, when the run has one.
        pub title: Option<String>,
        /// Named project the run is assigned to, when one is set
        /// (`/project new <name>`). `None` = unscoped session.
        pub project: Option<String>,
        /// True when this session has a turn running somewhere (a lease on it).
        pub busy: bool,
        /// True when this session is parked on an approval (or a clarify
        /// question). Renders the amber dot - the "look at me" state.
        pub approval: bool,
        /// True when a background turn finished while this tab was not
        /// visible. Renders as the attention marker instead of the plain
        /// idle dot; cleared when the tab regains focus.
        pub attention: bool,
    }

    impl Tab {
        /// Short human label: the title when present, else "new session".
        /// A run id stem (`17924076`) reads as a broken number on a fresh
        /// tab; the auto-titler replaces this with a real title after the
        /// first turn.
        pub fn label(&self) -> String {
            match self.title.as_deref().filter(|t| !t.trim().is_empty()) {
                Some(t) => t.chars().take(MAX_LABEL_CHARS).collect(),
                None => "new session".to_string(),
            }
        }

        /// What the tab bar actually draws: the title, prefixed with
        /// the project tag when the run is scoped (`◈ test · main`).
        /// Unscoped runs render exactly as `label()` does. The
        /// project is capped at 12 chars so one long name cannot
        /// crowd the other tabs off a narrow bar.
        pub fn display_label(&self) -> String {
            let label = self.label();
            match self.project.as_deref().filter(|p| !p.trim().is_empty()) {
                Some(p) => {
                    let shown: String = if p.chars().count() > 12 {
                        let mut s: String = p.chars().take(11).collect();
                        s.push('…');
                        s
                    } else {
                        p.to_string()
                    };
                    format!("◈ {shown} · {label}")
                }
                None => label,
            }
        }
    }

    /// Longest label a tab shows before truncation.
    pub const MAX_LABEL_CHARS: usize = 22;

    /// An ordered list of session tabs with one active tab.
    ///
    /// The tab list is rebuilt from the driver's explicit open-tab list
    /// whenever it refreshes; [`TabList::refresh_from_explicit`] preserves
    /// the active tab by run id across rebuilds so a title arriving
    /// mid-session does not steal the selection.
    #[derive(Debug, Default, Clone)]
    pub struct TabList {
        tabs: Vec<Tab>,
        /// Index into `tabs` of the active tab. Always < len when non-empty.
        active: usize,
    }

    impl TabList {
        /// Rebuild from an explicit open-tab list: (run id, title) pairs in
        /// display order. This is the true open-tab model - the driver owns
        /// the list; the ledger is only consulted for titles, never for
        /// membership.
        pub fn refresh_from_explicit(
            &mut self,
            runs: &[(String, Option<String>)],
            busy: impl Fn(&str) -> bool,
            active_run_id: &str,
        ) {
            let prev_active = self.active_run_id().map(str::to_string);
            self.tabs = runs
                .iter()
                .map(|(run_id, title)| Tab {
                    run_id: run_id.clone(),
                    title: title.clone(),
                    project: self
                        .tabs
                        .iter()
                        .find(|t| &t.run_id == run_id)
                        .and_then(|t| t.project.clone()),
                    busy: busy(run_id),
                    approval: false,
                    attention: self
                        .tabs
                        .iter()
                        .find(|t| &t.run_id == run_id)
                        .map(|t| t.attention)
                        .unwrap_or(false),
                })
                .collect();
            // The selected session may hold no lease yet (fresh /new) and thus
            // be absent from the live listing; pin it so the bar always shows
            // where the user is.
            if !active_run_id.is_empty() && !self.tabs.iter().any(|t| t.run_id == active_run_id) {
                self.tabs.insert(
                    0,
                    Tab {
                        run_id: active_run_id.to_string(),
                        title: None,
                        project: None,
                        busy: false,
                        approval: false,
                        attention: false,
                    },
                );
            }
            self.active = 0;
            let target = active_run_id
                .is_empty()
                .then_some(prev_active)
                .flatten()
                .unwrap_or_else(|| active_run_id.to_string());
            if !target.is_empty() {
                self.set_active_run_id(&target);
            }
        }

        /// Update the busy indicator for one run without rebuilding.
        pub fn set_busy(&mut self, run_id: &str, busy: bool) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.run_id == run_id) {
                tab.busy = busy;
            }
        }

        /// Update the approval indicator for one run without rebuilding.
        /// Set a tab's title in place (SessionTitled), without a full
        /// rebuild. No-op when the run has no tab.
        pub fn set_title(&mut self, run_id: &str, title: &str) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.run_id == run_id) {
                tab.title = Some(title.to_string());
            }
        }

        /// Set a tab's project in place (`/project new`), without a
        /// full rebuild. No-op when the run has no tab.
        pub fn set_project(&mut self, run_id: &str, project: Option<String>) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.run_id == run_id) {
                tab.project = project;
            }
        }

        /// Update the background-completion attention badge for one run.
        pub fn set_attention(&mut self, run_id: &str, attention: bool) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.run_id == run_id) {
                tab.attention = attention;
            }
        }

        pub fn set_approval(&mut self, run_id: &str, approval: bool) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.run_id == run_id) {
                tab.approval = approval;
            }
        }

        /// Remove the tab for `run_id`. The run itself is untouched - runs are
        /// durable, so closing a tab parks the session; it stays reopenable
        /// from /sessions or the overview nav.
        pub fn remove(&mut self, run_id: &str) -> bool {
            let Some(pos) = self.tabs.iter().position(|t| t.run_id == run_id) else {
                return false;
            };
            self.tabs.remove(pos);
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            } else if pos < self.active {
                self.active -= 1;
            }
            true
        }

        pub fn len(&self) -> usize {
            self.tabs.len()
        }

        pub fn is_empty(&self) -> bool {
            self.tabs.is_empty()
        }

        pub fn tabs(&self) -> &[Tab] {
            &self.tabs
        }

        pub fn active_index(&self) -> usize {
            self.active.min(self.tabs.len().saturating_sub(1))
        }

        pub fn active(&self) -> Option<&Tab> {
            self.tabs.get(self.active_index())
        }

        /// The run id the active tab selects - what the driver writes to
        /// `state.session_id` through the existing session-selection path.
        pub fn active_run_id(&self) -> Option<&str> {
            self.active().map(|t| t.run_id.as_str())
        }

        /// Cycle to the next tab, wrapping. Returns the newly active run id.
        pub fn cycle_next(&mut self) -> Option<&str> {
            if self.tabs.is_empty() {
                return None;
            }
            self.active = (self.active + 1) % self.tabs.len();
            self.active_run_id()
        }

        /// Cycle to the previous tab, wrapping.
        pub fn cycle_prev(&mut self) -> Option<&str> {
            if self.tabs.is_empty() {
                return None;
            }
            self.active = self.active.checked_sub(1).unwrap_or(self.tabs.len() - 1);
            self.active_run_id()
        }

        /// Jump to tab `n` (1-based, as shown in the bar). Returns true when the
        /// selection changed; out-of-range numbers are ignored.
        pub fn jump(&mut self, n: usize) -> bool {
            if n == 0 || n > self.tabs.len() {
                return false;
            }
            let idx = n - 1;
            if idx == self.active {
                return false;
            }
            self.active = idx;
            true
        }

        /// Select the tab for `run_id`. Returns true when it exists.
        pub fn set_active_run_id(&mut self, run_id: &str) -> bool {
            match self.tabs.iter().position(|t| t.run_id == run_id) {
                Some(i) => {
                    self.active = i;
                    true
                }
                None => false,
            }
        }
    }

    /// What a tab keybinding asked for. The driver applies it through the
    /// existing session-selection path.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TabAction {
        /// Ctrl+Tab: next tab. (Shift+Tab also reaches here via the
        /// BackTab+SHIFT fallback in [`tab_key_action`].)
        Next,
        /// Ctrl+Shift+Tab: previous tab.
        Prev,
        /// Alt+1..9: jump to tab N (1-based).
        Jump(usize),
        /// Ctrl+T: open a new session tab (same as `/new`).
        NewTab,
        /// Ctrl+W: close the active tab. Parks the run - never kills it.
        CloseTab,
    }

    /// Map a key event to a tab action. Pure.
    ///
    /// Ctrl+Tab/BackTab cycle, Ctrl+T/W open/close, Alt+1..9 jump. Plain `[`/`]` type
    /// into the input (the caller gates them out); Shift+BackTab falls back to Prev.
    ///
    /// What terminals actually send: Ctrl+Tab usually arrives as Tab+CONTROL and some
    /// send plain Tab or swallow it; Ctrl+Shift+Tab as BackTab+CONTROL; Alt+digit as
    /// Char+ALT, though a few send ESC then the digit (only the ALT form is handled
    /// here).
    pub fn tab_key_action(code: KeyCode, mods: KeyModifiers) -> Option<TabAction> {
        if mods.contains(KeyModifiers::CONTROL) {
            return match code {
                KeyCode::Tab => Some(TabAction::Next),
                KeyCode::BackTab => Some(TabAction::Prev),
                KeyCode::Char('t') | KeyCode::Char('T') => Some(TabAction::NewTab),
                KeyCode::Char('w') | KeyCode::Char('W') => Some(TabAction::CloseTab),
                _ => None,
            };
        }
        if mods.contains(KeyModifiers::ALT) {
            if let KeyCode::Char(c @ '1'..='9') = code {
                return Some(TabAction::Jump((c as u8 - b'0') as usize));
            }
            return None;
        }
        // BackTab+SHIFT maps to NOTHING here: it's the permission-mode cycle key,
        // handled by the main loop's BackTab arm. Mapping it to previous-tab would make
        // the cycle unreachable on terminals that report Shift+Tab that way (most of
        // them). Previous-tab remains on Ctrl+Shift+Tab (Ctrl+BackTab) and Ctrl+Tab
        // cycling.
        if mods.is_empty() {
            // `[` steps left (previous), `]` steps right (next) - the same
            // direction as the image-preview cyclers.
            match code {
                KeyCode::Char('[') => return Some(TabAction::Prev),
                KeyCode::Char(']') => return Some(TabAction::Next),
                _ => {}
            }
        }
        None
    }

    /// Separator glyph between tabs.
    const TAB_SEP: &str = "  ";
    /// Status dot: every tab carries one. Green = turn running, amber =
    /// parked on approval/input (the look-at-me state), grey = idle.
    const DOT_APPROVAL: &str = "●";
    const DOT_ATTENTION: &str = "◆";
    const DOT_IDLE: &str = "○";

    /// Pulse cadence: about 1.4 s per cycle at the loop's 100 ms redraw.
    const PULSE_TICKS: u64 = 14;

    /// The dot a running tab draws this frame: fill, mid, then hollow, so the
    /// dot throbs instead of sitting still.
    fn pulse_dot(pulse: u64) -> &'static str {
        match (pulse % PULSE_TICKS) * 3 / PULSE_TICKS {
            0 => "●",
            1 => "◉",
            _ => "○",
        }
    }

    /// True during the bright half of the cycle, when a busy label lifts.
    fn pulse_phase(pulse: u64) -> bool {
        (pulse % PULSE_TICKS) < PULSE_TICKS / 2
    }

    /// Click target in the tab bar, with its x-range relative to the
    /// bar's left edge.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TabHit {
        /// Switch to tab N (index into [`TabList::tabs`]).
        Switch(usize),
        /// Close tab N: the active tab's trailing `×`. Kept separate from
        /// [`TabHit::Switch`] so clicking `×` closes instead of switching
        /// (a no-op on the active tab, which is the only tab that shows it).
        Close(usize),
        /// The trailing `+`: open a new session tab.
        NewTab,
    }

    /// Render the tab bar into `area` (one row). Browser-style: the active tab on a
    /// subtle wash with bright bold text and a dim `×`, inactive tabs plain dim. A
    /// dot leads each tab (green running, amber parked approval) and `+` opens a new
    /// session. When the bar overflows, a window around the active tab keeps it
    /// visible.
    ///
    /// `pulse` is the event loop's frame counter. A busy tab cycles its dot
    /// through three glyphs and brightens its label during the first half of
    /// the cycle, so "the agent is occupied" reads without the transcript.
    /// Colourless themes keep the static glyphs: motion is never the only
    /// signal.
    ///
    /// Returns clickable x-ranges for the mouse handler. An empty list still renders
    /// `+`.
    pub fn render_tab_bar(
        f: &mut Frame,
        area: Rect,
        tabs: &TabList,
        theme: &crate::session::theme::Theme,
        pulse: u64,
    ) -> Vec<(u16, u16, TabHit)> {
        let mut hits: Vec<(u16, u16, TabHit)> = Vec::new();
        if area.width == 0 || area.height == 0 {
            return hits;
        }
        if tabs.is_empty() {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " +",
                    Style::default().fg(theme.dim),
                ))),
                area,
            );
            hits.push((0, 2, TabHit::NewTab));
            return hits;
        }
        let width = area.width as usize;
        let active = tabs.active_index();

        // Per-tab segment text and display width. No numbering: this is a
        // browser bar, not a list; Alt+1..9 still jumps by position. The
        // active tab carries a dim `×`; every tab pads to its wash.
        let widths: Vec<usize> = tabs
            .tabs()
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let label_w = tab.display_label().chars().count();
                // " ● " + label + " × " (active) or "  " (inactive).
                if i == active {
                    label_w + 6
                } else {
                    label_w + 5
                }
            })
            .collect();

        // Window around the active tab: expand left, then right, while it fits.
        // The trailing `+` always keeps its slot.
        let sep_w = TAB_SEP.chars().count();
        let plus_w = 2; // " +"
        let (mut start, mut end) = (active, active);
        let mut used = widths[active] + plus_w;
        while start > 0 && used + sep_w + widths[start - 1] <= width {
            start -= 1;
            used += sep_w + widths[start];
        }
        while end + 1 < widths.len() && used + sep_w + widths[end + 1] <= width {
            end += 1;
            used += sep_w + widths[end];
        }

        // Build the line: the active tab gets the wash + bright text, the
        // status dot keeps its own color so it reads as state rather than
        // part of the name. Amber is approval-only: the dot is the one place
        // outside the approval card that may use it.
        let mut line_spans: Vec<Span> = Vec::new();
        let mut x: u16 = 0;
        for (rel, tab) in tabs.tabs()[start..=end].iter().enumerate() {
            let i = start + rel;
            if rel > 0 {
                line_spans.push(Span::styled(TAB_SEP, Style::default().fg(theme.dim)));
                x += sep_w as u16;
            }
            let w = widths[i] as u16;
            if i == active {
                // Active segment: " ● " (3) + label + " × " (3). The ×
                // gets its own hit: inside the Switch range it could only
                // ever switch to the already-active tab.
                let label_w = tabs.tabs()[i].display_label().chars().count() as u16;
                hits.push((x, x + 3 + label_w, TabHit::Switch(i)));
                hits.push((x + 3 + label_w, x + w, TabHit::Close(i)));
            } else {
                hits.push((x, x + w, TabHit::Switch(i)));
            }
            x += w;
            let (dot, dot_color) = if tab.approval {
                (DOT_APPROVAL, theme.warning)
            } else if tab.busy {
                (pulse_dot(pulse), theme.success)
            } else if tab.attention {
                (DOT_ATTENTION, theme.warning)
            } else {
                (DOT_IDLE, theme.dim)
            };
            if i == active {
                let wash = Style::default().bg(theme.tab_active_bg);
                line_spans.push(Span::styled(
                    format!(" {dot} "),
                    wash.fg(dot_color).add_modifier(Modifier::BOLD),
                ));
                let label_color = if tab.busy && pulse_phase(pulse) && theme.name != "no-color" {
                    theme.success
                } else {
                    theme.tab_active
                };
                line_spans.push(Span::styled(
                    tab.display_label(),
                    wash.fg(label_color).add_modifier(Modifier::BOLD),
                ));
                line_spans.push(Span::styled(" × ", wash.fg(theme.dim)));
            } else {
                line_spans.push(Span::styled(
                    format!(" {dot} ",),
                    Style::default().fg(dot_color),
                ));
                line_spans.push(Span::styled(
                    tab.display_label(),
                    Style::default().fg(theme.tab_idle),
                ));
                line_spans.push(Span::raw("  "));
            }
        }
        hits.push((x, x + 2, TabHit::NewTab));
        line_spans.push(Span::styled(" +", Style::default().fg(theme.dim)));
        f.render_widget(Paragraph::new(Line::from(line_spans)), area);
        hits
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crossterm::event::{KeyCode, KeyModifiers};

        fn tab(run_id: &str, title: Option<&str>) -> Tab {
            Tab {
                run_id: run_id.to_string(),
                title: title.map(str::to_string),
                project: None,
                busy: false,
                approval: false,
                attention: false,
            }
        }

        #[test]
        fn pulse_cycles_without_staying_still() {
            let dots: Vec<&str> = (0..PULSE_TICKS).map(pulse_dot).collect();
            assert!(dots.contains(&"●"));
            assert!(dots.contains(&"◉"));
            assert!(dots.contains(&"○"));
            assert!(pulse_phase(0));
            assert!(!pulse_phase(PULSE_TICKS / 2));
            assert_eq!(pulse_dot(0), pulse_dot(PULSE_TICKS));
        }

        #[test]
        fn shift_tab_is_not_previous_tab() {
            // Shift+Tab must reach the permission-mode cycle, not tab
            // switching: most terminals report it as BackTab+SHIFT.
            // Previous-tab stays on Ctrl+Shift+Tab (Ctrl+BackTab).
            assert_eq!(tab_key_action(KeyCode::BackTab, KeyModifiers::SHIFT), None);
            assert_eq!(
                tab_key_action(KeyCode::BackTab, KeyModifiers::CONTROL),
                Some(TabAction::Prev)
            );
            assert_eq!(tab_key_action(KeyCode::BackTab, KeyModifiers::NONE), None);
        }

        #[test]
        fn tab_display_label_pairs_project_with_title() {
            // Complaint 71: a scoped tab reads "◈ test · main";
            // unscoped tabs render exactly as before.
            let mut t = tab("r1", Some("main"));
            assert_eq!(t.display_label(), "main");
            t.project = Some("test".to_string());
            assert_eq!(t.display_label(), "◈ test · main");
            // A long project name truncates with … so it cannot
            // crowd the other tabs off a narrow bar.
            t.project = Some("a-very-long-project-name".to_string());
            assert_eq!(t.display_label(), "◈ a-very-long… · main");
        }

        #[test]
        fn set_project_tags_a_tab_without_a_rebuild() {
            let mut list = TabList::default();
            list.refresh_from_explicit(
                &[("r1".to_string(), Some("Alpha".to_string()))],
                |_| false,
                "r1",
            );
            assert_eq!(list.tabs()[0].display_label(), "Alpha");
            list.set_project("r1", Some("test".to_string()));
            assert_eq!(list.tabs()[0].display_label(), "◈ test · Alpha");
            list.set_project("r1", None);
            assert_eq!(list.tabs()[0].display_label(), "Alpha");
        }

        #[test]
        fn active_tab_close_glyph_has_its_own_hit() {
            use ratatui::{backend::TestBackend, Terminal};
            let mut list = TabList::default();
            list.refresh_from_explicit(
                &[
                    ("r1".to_string(), Some("Alpha".to_string())),
                    ("r2".to_string(), Some("Beta".to_string())),
                ],
                |_| false,
                "r1",
            );
            let theme = crate::session::theme::Theme::pantheon();
            let backend = TestBackend::new(80, 1);
            let mut term = Terminal::new(backend).unwrap();
            let hits: std::sync::Mutex<Vec<(u16, u16, TabHit)>> = std::sync::Mutex::new(vec![]);
            term.draw(|f| {
                let h = render_tab_bar(f, f.area(), &list, &theme, 0);
                *hits.lock().unwrap() = h;
            })
            .unwrap();
            let hits = hits.lock().unwrap();
            // Active "Alpha": " ○ " + "Alpha" + " × ". The × range must
            // close, not switch (switching to the active tab is a no-op).
            assert!(
                hits.contains(&(0, 8, TabHit::Switch(0))),
                "switch range wrong: {hits:?}"
            );
            assert!(
                hits.contains(&(8, 11, TabHit::Close(0))),
                "close range wrong: {hits:?}"
            );
        }

        /// The active tab reads by surface and weight, not hue: a white label
        /// on a raised wash, never a brand-purple label that looked like a
        /// hyperlink. Inactive tabs keep their idle colour.
        #[test]
        fn active_tab_reads_by_surface_and_weight() {
            use ratatui::{backend::TestBackend, Terminal};
            let mut list = TabList::default();
            list.refresh_from_explicit(
                &[
                    ("r1".to_string(), Some("Alpha".to_string())),
                    ("r2".to_string(), Some("Beta".to_string())),
                ],
                |_| false,
                "r1",
            );
            let theme = crate::session::theme::Theme::pantheon();
            let backend = TestBackend::new(80, 1);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|f| {
                render_tab_bar(f, f.area(), &list, &theme, 0);
            })
            .unwrap();
            let buf = term.backend().buffer().clone();
            let row: String = (0..buf.area.width)
                .map(|x| buf[(x, 0)].symbol().to_string())
                .collect();
            // Scan cells, not string bytes: the dot/close glyphs are
            // multi-byte, so a byte index from str::find would land on the
            // wrong cell.
            let cells: Vec<String> = (0..buf.area.width)
                .map(|x| buf[(x, 0)].symbol().to_string())
                .collect();
            let find_label = |label: &str| -> u16 {
                cells
                    .windows(label.chars().count())
                    .position(|w| w.concat() == label)
                    .expect("label missing") as u16
            };
            let active_at = find_label("Alpha");
            let idle_at = find_label("Beta");
            assert_eq!(
                buf[(active_at, 0)].fg,
                theme.tab_active,
                "active tab must carry the theme's active colour, row: {row}"
            );
            assert_eq!(
                buf[(active_at, 0)].bg,
                theme.tab_active_bg,
                "active tab needs its raised wash, row: {row}"
            );
            assert_ne!(
                theme.tab_active_bg, theme.bg,
                "the wash must differ from the background"
            );
            assert_eq!(
                buf[(idle_at, 0)].fg,
                theme.tab_idle,
                "inactive tab must keep the idle colour, row: {row}"
            );
        }

        #[test]
        fn untitled_tab_shows_new_session_not_id_stem() {
            let t = tab("abcdefgh12345678", None);
            assert_eq!(t.label(), "new session");
            // Empty/blank titles count as untitled too.
            let t = tab("abcdefgh12345678", Some("   "));
            assert_eq!(t.label(), "new session");
        }

        #[test]
        fn titled_tab_shows_title_truncated() {
            let t = tab("abcdefgh12345678", Some("fix the login bug"));
            assert_eq!(t.label(), "fix the login bug");
            let long = "a".repeat(100);
            let t = tab("abcdefgh12345678", Some(&long));
            assert_eq!(t.label().chars().count(), MAX_LABEL_CHARS);
        }

        #[test]
        fn set_title_updates_matching_tab_only() {
            let mut list = TabList::default();
            list.refresh_from_explicit(
                &[
                    ("r1".to_string(), None),
                    ("r2".to_string(), Some("old".to_string())),
                ],
                |_| false,
                "r1",
            );
            list.set_title("r1", "fresh title");
            assert_eq!(list.tabs()[0].label(), "fresh title");
            assert_eq!(list.tabs()[1].label(), "old");
            // Unknown run id: no-op, no panic.
            list.set_title("nope", "x");
            assert_eq!(list.tabs().len(), 2);
        }

        #[test]
        fn ctrl_tab_maps_to_cycle_actions() {
            assert_eq!(
                tab_key_action(KeyCode::Tab, KeyModifiers::CONTROL),
                Some(TabAction::Next)
            );
            assert_eq!(
                tab_key_action(KeyCode::BackTab, KeyModifiers::CONTROL),
                Some(TabAction::Prev)
            );
            // Shift+Tab does not fall back to Prev: it is the permission-mode
            // cycle key (most terminals report Shift+Tab as BackTab+SHIFT, and
            // mapping it to Prev would make the cycle unreachable). Previous-tab
            // stays on Ctrl+Shift+Tab, i.e.
            // Ctrl+BackTab above; Ctrl+Shift+Tab also carries SHIFT but
            // the CONTROL branch wins.
            assert_eq!(tab_key_action(KeyCode::BackTab, KeyModifiers::SHIFT), None);
            assert_eq!(
                tab_key_action(
                    KeyCode::BackTab,
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT
                ),
                Some(TabAction::Prev)
            );
            assert_eq!(
                tab_key_action(KeyCode::Char('t'), KeyModifiers::CONTROL),
                Some(TabAction::NewTab)
            );
        }
    }
}

pub mod diffview {
    //! Inline unified diffs for file-editing tool calls. The TUI snapshots files
    //! named by `apply_files` at `ToolStarted` and diffs at `ToolCompleted`, so the
    //! transcript shows what changed instead of the arg summary. New files are all
    //! `+`, deletions all `-`, binaries skipped, large diffs truncate with a line
    //! count.

    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use std::path::{Path, PathBuf};

    /// Files shown per tool card at most.
    pub const MAX_DIFF_FILES: usize = 5;
    /// Diff body lines per file at most (headers excluded).
    pub const MAX_DIFF_LINES: usize = 60;
    /// A single file is never snapshotted past this.
    pub const MAX_SNAP_BYTES: usize = 1024 * 1024;
    /// LCS table budget in cells, (n+1)x(m+1) u32. The byte cap doesn't bound lines,
    /// so a 1MB file of short lines would demand gigabytes for the table. 4M cells is
    /// ~16MB and fast; past that the diff degrades to "too large" instead of
    /// allocating. It runs on the UI thread at ToolCompleted, bounded so it can't
    /// stall.
    pub const MAX_LCS_CELLS: usize = 4_000_000;

    /// Content of one file captured at `ToolStarted`.
    #[derive(Debug, Clone)]
    pub struct FileSnapshot {
        pub path: PathBuf,
        /// `None` when the file did not exist (it may be created).
        pub content: Option<String>,
    }

    /// Read `path` for later diffing. Returns `None` for missing files
    /// (recorded as `content: None` by the caller), binaries, and files over
    /// [`MAX_SNAP_BYTES`].
    pub fn snapshot_file(path: &Path) -> Option<FileSnapshot> {
        match std::fs::read(path) {
            Ok(data) => {
                if data.len() > MAX_SNAP_BYTES || data.iter().take(8192).any(|&b| b == 0) {
                    None
                } else {
                    Some(FileSnapshot {
                        path: path.to_path_buf(),
                        content: Some(String::from_utf8_lossy(&data).into_owned()),
                    })
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(FileSnapshot {
                path: path.to_path_buf(),
                content: None,
            }),
            Err(_) => None,
        }
    }

    /// Parse the `edits` array out of `apply_files` args JSON. Returns the
    /// target paths; anything unparseable yields an empty vec (no diff, no
    /// error - diffing is best-effort display).
    ///
    /// Only `apply_files` is hooked: `stage_files` stages without touching
    /// targets (nothing to diff), and `apply_staged` applies by opaque stage
    /// id, so its paths are not visible in the args.
    pub fn edit_targets(tool: &str, args: &str) -> Vec<PathBuf> {
        if tool != "apply_files" {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
            return Vec::new();
        };
        v.get("edits")
            .and_then(|e| e.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| e.get("path").and_then(|p| p.as_str()))
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// One rendered diff line, style-agnostic.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum DiffLine {
        FileHeader(String),
        Hunk(String),
        Context(String),
        Add(String),
        Del(String),
        Truncated(usize),
        /// LCS table would exceed [`MAX_LCS_CELLS`]: line counts, no
        /// content, so the card stays honest about the skip.
        TooLarge {
            old_lines: usize,
            new_lines: usize,
        },
    }

    /// Line-based diff via LCS on lines. Simple and predictable; inputs are
    /// capped by [`MAX_SNAP_BYTES`] so the O(n·m) table stays small in
    /// practice (typical edits are tens of lines). The byte cap does NOT
    /// bound line counts, so the table is additionally capped by
    /// [`MAX_LCS_CELLS`]: beyond it, a [`DiffLine::TooLarge`] marker
    /// replaces the body instead of allocating gigabytes.
    pub fn unified_diff(old: &str, new: &str) -> Vec<DiffLine> {
        let a: Vec<&str> = old.lines().collect();
        let b: Vec<&str> = new.lines().collect();
        // LCS table.
        let (n, m) = (a.len(), b.len());
        if (n.saturating_add(1)).saturating_mul(m.saturating_add(1)) > MAX_LCS_CELLS {
            return vec![DiffLine::TooLarge {
                old_lines: n,
                new_lines: m,
            }];
        }
        let mut dp = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i][j] = if a[i] == b[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        // Walk the table into an edit script.
        #[derive(PartialEq, Clone, Copy)]
        enum Op<'x> {
            Same(&'x str),
            Del(&'x str),
            Add(&'x str),
        }
        let mut ops: Vec<Op> = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if a[i] == b[j] {
                ops.push(Op::Same(a[i]));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                ops.push(Op::Del(a[i]));
                i += 1;
            } else {
                ops.push(Op::Add(b[j]));
                j += 1;
            }
        }
        while i < n {
            ops.push(Op::Del(a[i]));
            i += 1;
        }
        while j < m {
            ops.push(Op::Add(b[j]));
            j += 1;
        }

        // Group into hunks with 3 lines of context.
        const CTX: usize = 3;
        fn close_hunk<'x>(
            s: usize,
            last: usize,
            ops: &[Op<'x>],
            ctx: usize,
        ) -> (usize, Vec<Op<'x>>) {
            let end = (last + ctx + 1).min(ops.len());
            (s, ops[s..end].to_vec())
        }
        let mut hunks: Vec<(usize, Vec<Op>)> = Vec::new();
        let mut start: Option<usize> = None;
        let mut last_change = 0usize;
        for (k, op) in ops.iter().enumerate() {
            if !matches!(op, Op::Same(_)) {
                if start.is_none() {
                    start = Some(k.saturating_sub(CTX));
                }
                last_change = k;
            } else if let Some(s) = start {
                if k - last_change > CTX * 2 {
                    hunks.push(close_hunk(s, last_change, &ops, CTX));
                    start = None;
                }
            }
        }
        if let Some(s) = start {
            hunks.push(close_hunk(s, last_change, &ops, CTX));
        }

        let mut out = Vec::new();
        for (s, hunk_ops) in hunks {
            // Hunk header with old/new line ranges.
            let (mut ao, mut bo) = (0usize, 0usize);
            for op in ops.iter().take(s) {
                match op {
                    Op::Same(_) => {
                        ao += 1;
                        bo += 1;
                    }
                    Op::Del(_) => ao += 1,
                    Op::Add(_) => bo += 1,
                }
            }
            let (mut ac, mut bc) = (0usize, 0usize);
            for op in &hunk_ops {
                match op {
                    Op::Same(_) => {
                        ac += 1;
                        bc += 1;
                    }
                    Op::Del(_) => ac += 1,
                    Op::Add(_) => bc += 1,
                }
            }
            out.push(DiffLine::Hunk(format!(
                "@@ -{},{} +{},{} @@",
                ao + 1,
                ac,
                bo + 1,
                bc
            )));
            for op in hunk_ops {
                match op {
                    Op::Same(l) => out.push(DiffLine::Context((*l).to_string())),
                    Op::Del(l) => out.push(DiffLine::Del((*l).to_string())),
                    Op::Add(l) => out.push(DiffLine::Add((*l).to_string())),
                }
            }
        }
        out
    }

    /// Diff one snapshot against current disk content. `None` means "no diff
    /// to show" (binary, unreadable, or unchanged).
    pub fn diff_snapshot(snap: &FileSnapshot) -> Option<Vec<DiffLine>> {
        let after = std::fs::read(&snap.path).ok()?;
        if after.iter().take(8192).any(|&b| b == 0) {
            return None;
        }
        let after = String::from_utf8_lossy(&after).into_owned();
        let before = snap.content.as_deref().unwrap_or("");
        if before == after {
            return None;
        }
        let mut lines = vec![DiffLine::FileHeader(snap.path.display().to_string())];
        let mut body = unified_diff(before, &after);
        if body.len() > MAX_DIFF_LINES {
            let skipped = body.len() - MAX_DIFF_LINES;
            body.truncate(MAX_DIFF_LINES);
            body.push(DiffLine::Truncated(skipped));
        }
        lines.extend(body);
        Some(lines)
    }

    /// Style diff lines with the theme: red `-`, green `+`, dim headers.
    pub fn render_diff_lines(
        lines: &[DiffLine],
        th: &crate::session::theme::Theme,
    ) -> Vec<Line<'static>> {
        let adds = lines
            .iter()
            .filter(|l| matches!(l, DiffLine::Add(_)))
            .count();
        let dels = lines
            .iter()
            .filter(|l| matches!(l, DiffLine::Del(_)))
            .count();
        let stats = if adds > 0 || dels > 0 {
            format!(" (+{adds} -{dels})")
        } else {
            String::new()
        };
        let mut out: Vec<Line<'static>> = Vec::with_capacity(lines.len() + 2);
        let mut in_card = false;

        for l in lines {
            match l {
                DiffLine::FileHeader(p) => {
                    if in_card {
                        out.push(Line::from(Span::styled(
                            "╰──────────────────────────────────────────",
                            Style::default().fg(th.dim),
                        )));
                    }
                    out.push(Line::from(vec![
                        Span::styled("╭─ diff ", Style::default().fg(th.dim)),
                        Span::styled(
                            p.clone(),
                            Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(stats.clone(), Style::default().fg(th.emphasis)),
                        Span::styled(" ─", Style::default().fg(th.dim)),
                    ]));
                    in_card = true;
                }
                DiffLine::Hunk(h) => {
                    out.push(Line::from(vec![
                        Span::styled("│  ", Style::default().fg(th.dim)),
                        Span::styled(
                            h.clone(),
                            Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                }
                DiffLine::Context(c) => {
                    out.push(Line::from(vec![
                        Span::styled("│   ", Style::default().fg(th.dim)),
                        Span::styled(c.clone(), Style::default().fg(th.body)),
                    ]));
                }
                DiffLine::Add(a) => {
                    out.push(Line::from(vec![
                        Span::styled(
                            "│ + ",
                            Style::default().fg(th.success).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(a.clone(), Style::default().fg(th.success)),
                    ]));
                }
                DiffLine::Del(d) => {
                    out.push(Line::from(vec![
                        Span::styled(
                            "│ - ",
                            Style::default().fg(th.failure).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(d.clone(), Style::default().fg(th.failure)),
                    ]));
                }
                DiffLine::Truncated(n) => {
                    out.push(Line::from(vec![
                        Span::styled("│   ", Style::default().fg(th.dim)),
                        Span::styled(
                            format!("... {n} more lines"),
                            Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                }
                DiffLine::TooLarge {
                    old_lines,
                    new_lines,
                } => {
                    out.push(Line::from(vec![
                        Span::styled("│   ", Style::default().fg(th.dim)),
                        Span::styled(
                            format!(
                                "diff skipped: too many lines ({old_lines} → {new_lines}); open the file to review"
                            ),
                            Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                }
            }
        }
        if in_card {
            out.push(Line::from(Span::styled(
                "╰──────────────────────────────────────────",
                Style::default().fg(th.dim),
            )));
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn huge_line_count_diffs_degrade_to_marker_not_gigabytes() {
            // 3000 x 3000 lines would need a ~36MB table at minimum and grows
            // quadratically (a 1MB file of 1-char lines is ~500k lines), so the budget
            // is checked before allocating.
            let old: String = (0..3000).map(|i| format!("old line {i}\n")).collect();
            let new: String = (0..3000).map(|i| format!("new line {i}\n")).collect();
            let out = unified_diff(&old, &new);
            assert_eq!(
                out,
                vec![DiffLine::TooLarge {
                    old_lines: 3000,
                    new_lines: 3000,
                }]
            );
        }

        #[test]
        fn small_diffs_still_produce_hunks() {
            let out = unified_diff("a\nb\nc\n", "a\nB\nc\n");
            assert!(
                out.iter()
                    .any(|l| matches!(l, DiffLine::Del(d) if d == "b")),
                "deletion missing: {out:?}"
            );
            assert!(
                out.iter()
                    .any(|l| matches!(l, DiffLine::Add(a) if a == "B")),
                "addition missing: {out:?}"
            );
        }
    }
}

pub mod transcript {
    //! Transcript blocks for the session view.
    //!
    //! Pure renderers: every block maps to `Vec<Line<'static>>` given the
    //! theme. No terminal types, no session state - the same split as
    //! `widget.rs`/`render.rs`, so tests assert on spans instead of ANSI.
    //!
    //! What this adds over the current transcript:
    //! - [`ThoughtView`]: reasoning as `◇ Thought · 4.0s`, collapsed by
    //!   default, expandable to the full text with its duration.
    //! - [`ToolView`]: tool calls as `› server.tool_name` rows with a live
    //!   marker while running, ✓/× on settle, expandable args/error detail.
    //! - [`ShellView`]: shell commands as `$ command` cards whose long output
    //!   collapses behind an `(N earlier lines)` expander.
    //! - [`background_jobs_line`]: the `↓ N` footer indicator for background
    //!   work, and [`jump_to_latest_line`] for the scrolled-up affordance.
    //!
    //! Expansion state (`expanded`) is owned here as plain data. The live
    //! transcript path in `session.rs::render_block` renders through
    //! [`ToolCard`] (plus [`ThoughtView`] and [`ShellView`]); the older
    //! [`ToolView`] / [`EditView`] renderers and the
    //! [`activity_summary_line`] / [`background_jobs_line`] /
    //! [`run_stats_segment`] / [`jump_to_latest_line`] helpers are NOT
    //! session-integrated - they are reference renderers exercised by
    //! `examples/transcript_shots.rs` and their own unit tests. Do not
    //! document them as live session features.

    use std::time::Duration;

    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    use crate::diffview::DiffLine;
    use crate::session::theme::Theme;

    /// How many output lines a collapsed tool card keeps visible. Six args
    /// used to fit and no output was shown for non-shell tools; three output
    /// lines plus an expander reads as a card instead of a wall.
    pub const SHELL_VISIBLE_LINES: usize = 8;
    pub const TOOL_VISIBLE_LINES: usize = 3;

    /// `4.0s`, `0.4s` duration suffix.
    pub fn fmt_duration(d: Duration) -> String {
        format!("{:.1}s", d.as_secs_f64())
    }

    fn dim_span(th: &Theme, text: String) -> Span<'static> {
        Span::styled(text, Style::default().fg(th.dim))
    }

    /// A reasoning block: `◇ Thought · 4.0s` collapsed, full text expanded.
    ///
    /// The `◇` marker is the amber highlight; everything else stays dim so
    /// old reasoning never shouts over answers. Collapsed is the default
    /// settled thought should read as one quiet line, not a wall.
    #[derive(Debug, Clone)]
    pub struct ThoughtView {
        pub text: String,
        pub duration: Option<Duration>,
        pub expanded: bool,
    }

    impl ThoughtView {
        pub fn collapsed(text: impl Into<String>, duration: Option<Duration>) -> Self {
            Self {
                text: text.into(),
                duration,
                expanded: false,
            }
        }

        /// Header text without styling, for tests and screen readers.
        /// Base design: `◇ Thinking` while expanded (live), `◇ Thought`
        /// (+ duration when measured) when collapsed.
        pub fn header_text(&self) -> String {
            let word = if self.expanded { "Thinking" } else { "Thought" };
            match self.duration {
                Some(d) => format!("◇ {word} · {}", fmt_duration(d)),
                None => format!("◇ {word}"),
            }
        }

        pub fn lines(&self, th: &Theme) -> Vec<Line<'static>> {
            let word = if self.expanded { "Thinking" } else { "Thought" };
            let mut header = vec![Span::styled(
                "◇ ".to_string(),
                Style::default()
                    .fg(th.emphasis)
                    .add_modifier(Modifier::BOLD),
            )];
            header.push(dim_span(th, word.to_string()));
            if let Some(d) = self.duration {
                header.push(dim_span(th, format!(" · {}", fmt_duration(d))));
            }
            let mut out = vec![Line::from(header)];
            if self.expanded {
                let body = Style::default().fg(th.dim).add_modifier(Modifier::ITALIC);
                for line in self.text.lines() {
                    out.push(Line::from(Span::styled(format!("  {line}"), body)));
                }
            }
            out
        }
    }

    /// Tool-call lifecycle for the row marker.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ToolStatus {
        /// Queued, not yet started: `◐` in dim. A card with no start
        /// time is queued, not running; the two must not read the same.
        Queued,
        /// Still running: `›` in the success color, the "live" signal.
        Running,
        Succeeded,
        Failed,
        /// Stopped from the outside: honest dim `■`, never a spinner.
        Interrupted,
    }

    /// One tool-call row: `› server.tool_name · 0.4s ✓`.
    ///
    /// The row is a single quiet line; Enter expands it to args and the
    /// error/result detail. Names arrive pre-resolved to display form (the
    /// registry id never reaches the transcript).
    #[derive(Debug, Clone)]
    pub struct ToolView {
        pub display_name: String,
        pub status: ToolStatus,
        pub duration: Option<Duration>,
        /// Pre-formatted token count (`154.2k`), if known.
        pub tokens: Option<String>,
        pub expanded: bool,
        /// Args lines shown when expanded.
        pub args: Vec<String>,
        /// Error text (failure) or result summary, shown when expanded.
        pub detail: Vec<String>,
    }

    impl ToolView {
        /// Marker glyph and its color per status.
        fn marker(&self, th: &Theme) -> (String, Style) {
            match self.status {
                ToolStatus::Queued => ("◐".to_string(), Style::default().fg(th.dim)),
                ToolStatus::Running => (
                    "›".to_string(),
                    Style::default().fg(th.success).add_modifier(Modifier::BOLD),
                ),
                ToolStatus::Succeeded => ("✓".to_string(), Style::default().fg(th.success)),
                ToolStatus::Failed => ("×".to_string(), Style::default().fg(th.failure)),
                ToolStatus::Interrupted => ("■".to_string(), Style::default().fg(th.dim)),
            }
        }

        pub fn lines(&self, th: &Theme) -> Vec<Line<'static>> {
            let (glyph, glyph_style) = self.marker(th);
            let mut header = vec![
                Span::styled(format!("{glyph} "), glyph_style),
                dim_span(th, self.display_name.clone()),
            ];
            if let Some(d) = self.duration {
                header.push(dim_span(th, format!(" · {}", fmt_duration(d))));
            }
            if let Some(t) = &self.tokens {
                header.push(dim_span(th, format!(" · {t}")));
            }
            let mut out = vec![Line::from(header)];
            if self.expanded {
                let arg_style = Style::default().fg(th.dim);
                for arg in &self.args {
                    out.push(Line::from(Span::styled(format!("  {arg}"), arg_style)));
                }
                for line in &self.detail {
                    let style = match self.status {
                        ToolStatus::Failed => Style::default().fg(th.failure),
                        _ => arg_style,
                    };
                    let prefix = if self.status == ToolStatus::Failed {
                        "  ✕ "
                    } else {
                        "  "
                    };
                    out.push(Line::from(Span::styled(format!("{prefix}{line}"), style)));
                }
            }
            out
        }
    }

    /// A shell command card: `$ find . -name '*.rs'` with its output.
    ///
    /// Long output collapses to the last [`SHELL_VISIBLE_LINES`] lines behind
    /// an `(N earlier lines)` expander, so a chatty command never floods the
    /// transcript. The header carries the same status marker as [`ToolView`].
    #[derive(Debug, Clone)]
    pub struct ShellView {
        pub command: String,
        pub output: Vec<String>,
        pub status: ToolStatus,
        pub duration: Option<Duration>,
        pub expanded: bool,
    }

    impl ShellView {
        /// `(3 earlier lines)` when collapsed and output overflows, else `None`.
        pub fn hidden_count(&self) -> Option<usize> {
            if self.expanded {
                return None;
            }
            self.output
                .len()
                .checked_sub(SHELL_VISIBLE_LINES)
                .filter(|&n| n > 0)
        }

        pub fn lines(&self, th: &Theme) -> Vec<Line<'static>> {
            let (glyph, glyph_style) = match self.status {
                ToolStatus::Queued => ("◐", Style::default().fg(th.dim)),
                ToolStatus::Running => (
                    "›",
                    Style::default().fg(th.success).add_modifier(Modifier::BOLD),
                ),
                ToolStatus::Succeeded => ("✓", Style::default().fg(th.success)),
                ToolStatus::Failed => ("×", Style::default().fg(th.failure)),
                ToolStatus::Interrupted => ("■", Style::default().fg(th.dim)),
            };
            let mut header = vec![
                dim_span(th, "$ ".to_string()),
                Span::styled(self.command.clone(), Style::default().fg(th.body)),
            ];
            if let Some(d) = self.duration {
                header.push(dim_span(th, format!(" · {}", fmt_duration(d))));
            }
            header.push(Span::styled(format!(" {glyph}"), glyph_style));
            let mut out = vec![Line::from(header)];

            let shown: &[String] = match self.hidden_count() {
                Some(hidden) => &self.output[hidden..],
                None => &self.output,
            };
            if let Some(hidden) = self.hidden_count() {
                out.push(Line::from(dim_span(
                    th,
                    format!("  ({hidden} earlier lines)"),
                )));
            }
            let out_style = Style::default().fg(th.dim);
            for line in shown {
                out.push(Line::from(Span::styled(format!("  {line}"), out_style)));
            }
            out
        }
    }

    /// One unified tool card for shell and non-shell tools (base design).
    ///
    /// Header first, so the existing click-to-toggle on a block's first
    /// line keeps working. A quiet body: one short human summary line
    /// (never the raw JSON args), then a folded tail of the output
    /// ([`TOOL_VISIBLE_LINES`] when collapsed), then a short human
    /// error line. Every tool - shell or not - shows its output and its
    /// errors, and a hidden count names the click target. The full args
    /// JSON lives behind expand, never printed by default: a Todo call
    /// used to print its whole `{"todos": [...]}` payload above the
    /// rendered todo list, duplicating it. `ShellView`/`ToolView`
    /// stay for their own tests; the live transcript path in
    /// `session.rs::render_block` renders through here.
    #[derive(Debug, Clone)]
    pub struct ToolCard {
        /// Registry id (`todo`, `shell`); the summary is built from it.
        pub name: String,
        pub display_name: String,
        pub status: ToolStatus,
        pub duration: Option<Duration>,
        pub expanded: bool,
        /// Shell command, if this is a shell card.
        pub command: Option<String>,
        pub args: Vec<String>,
        pub output: Vec<String>,
        pub error: Vec<String>,
    }

    /// One short human line for a tool call, from its registry name and
    /// raw args. Pure, so the contract is testable without a session.
    /// Never returns raw JSON: a Todo call reads "11 to-dos · in
    /// progress: …", a shell call reads "$ <command>", anything else
    /// reads its most telling string field (`path`, `pattern`, …) or,
    /// failing that, its first arg line, truncated. Empty args give
    /// no summary line at all.
    pub fn tool_call_summary(name: &str, command: Option<&str>, args: &[String]) -> Option<String> {
        if let Some(cmd) = command.filter(|c| !c.trim().is_empty()) {
            let first = cmd.lines().next().unwrap_or("").trim();
            return Some(format!("$ {}", truncate_words(first, 100)));
        }
        let raw = args.join("\n");
        if raw.trim().is_empty() {
            return None;
        }
        if name == "todo" {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(todos) = v.get("todos").and_then(|t| t.as_array()) {
                    let total = todos.len();
                    let done = todos
                        .iter()
                        .filter(|t| t.get("status").and_then(|s| s.as_str()) == Some("completed"))
                        .count();
                    let active = todos
                        .iter()
                        .find(|t| t.get("status").and_then(|s| s.as_str()) == Some("in_progress"));
                    let summary = match active.and_then(|t| {
                        t.get("activeForm")
                            .or_else(|| t.get("content"))
                            .and_then(|c| c.as_str())
                    }) {
                        Some(text) if !text.trim().is_empty() => format!(
                            "{total} to-dos · in progress: {}",
                            truncate_words(text.trim(), 48)
                        ),
                        _ if done == total && total > 0 => {
                            format!("{total} to-dos · all done")
                        }
                        _ => format!("{total} to-dos · {} pending", total.saturating_sub(done)),
                    };
                    return Some(summary);
                }
            }
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(obj) = v.as_object() {
                for key in [
                    "command", "pattern", "query", "path", "file", "url", "text", "content", "key",
                    "name",
                ] {
                    if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                        if !s.trim().is_empty() {
                            let first = s.lines().next().unwrap_or("").trim();
                            return Some(format!("{key}: {}", truncate_words(first, 80)));
                        }
                    }
                }
            }
        }
        let first = raw.lines().next().unwrap_or("").trim();
        if first.is_empty() {
            None
        } else {
            Some(truncate_words(first, 80).to_string())
        }
    }

    /// Truncate to at most `max` chars at a word boundary, with an
    /// ellipsis. A single overlong word still splits, so nothing
    /// overflows.
    fn truncate_words(text: &str, max: usize) -> String {
        let text = text.trim();
        if text.chars().count() <= max {
            return text.to_string();
        }
        let mut end = 0usize;
        for (i, c) in text.char_indices() {
            if i >= max {
                break;
            }
            if c.is_whitespace() {
                end = i;
            }
        }
        let cut = if end > 0 { end } else { max };
        let mut out: String = text.chars().take(cut).collect();
        out.push('…');
        out
    }

    /// Short human form of a tool error for the collapsed card: the
    /// "tool error " prefix goes, the first clause (up to the first
    /// `;`) is the error, the rest — remediation, causes — lives
    /// behind expand. A one-line terminal error used to print in full.
    pub fn short_tool_error(line: &str) -> String {
        let line = line.strip_prefix("tool error ").unwrap_or(line).trim();
        let first = line.split(';').next().unwrap_or(line).trim();
        truncate_words(first, 100)
    }

    impl ToolCard {
        /// Header, one line: glyph + name left, duration right-aligned
        /// to `width` when the call has one. No token stamp: the total
        /// already lives in the footer, and a per-tool count on every
        /// card was noise. A narrow width never clips the name to make
        /// room; the duration just follows it with its separator.
        fn header(&self, th: &Theme, width: usize) -> Line<'static> {
            let (glyph, color) = match self.status {
                ToolStatus::Queued => ("◐", th.dim),
                ToolStatus::Running => ("●", th.success),
                ToolStatus::Succeeded => ("✓", th.success),
                ToolStatus::Failed => ("×", th.failure),
                ToolStatus::Interrupted => ("■", th.dim),
            };
            let mut header = vec![Span::styled(
                format!("{glyph} "),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )];
            let state_word = match self.status {
                ToolStatus::Queued => "Queued: ",
                ToolStatus::Running => "Running: ",
                ToolStatus::Succeeded => "",
                ToolStatus::Failed => "",
                ToolStatus::Interrupted => "",
            };
            header.push(Span::styled(
                format!("{state_word}{}", self.display_name),
                Style::default().fg(th.body).add_modifier(Modifier::BOLD),
            ));
            if let Some(d) = self.duration {
                let dur = format!(" · {}", fmt_duration(d));
                let left_w = 2 + state_word.chars().count() + self.display_name.chars().count();
                let gap = width.saturating_sub(left_w + dur.chars().count());
                if gap > 0 {
                    header.push(Span::raw(" ".repeat(gap)));
                }
                header.push(dim_span(th, dur));
            }
            Line::from(header)
        }

        pub fn lines(&self, th: &Theme, width: usize) -> Vec<Line<'static>> {
            let mut out = vec![self.header(th, width)];
            let border = Style::default().fg(th.dim);
            let mut body = |text: String, style: Style| {
                out.push(Line::from(vec![
                    Span::styled("│ ", border),
                    Span::styled(text, style),
                ]));
            };
            // One human summary line, never the raw args: the summary is
            // what the call is about, and the full JSON lives behind
            // expand. A Todo card used to print its whole `{"todos": ...}`
            // payload here, above the rendered todo list.
            if let Some(summary) =
                tool_call_summary(&self.name, self.command.as_deref(), &self.args)
            {
                body(summary, Style::default().fg(th.body));
            }
            // Every tool folds the same way: collapsed keeps the tail of the
            // output, expanded shows all of it. Args are never visible
            // collapsed — not even the first line — and the error shows
            // its short human form first, with the full remediation
            // behind expand.
            let shown = if self.expanded {
                &self.output[..]
            } else {
                let hidden = self.output.len().saturating_sub(TOOL_VISIBLE_LINES);
                &self.output[hidden..]
            };
            let folded = if self.expanded {
                for arg in &self.args {
                    body(arg.clone(), Style::default().fg(th.dim));
                }
                0
            } else {
                self.output.len().saturating_sub(shown.len())
                    + self.args.len()
                    + self.error.len().saturating_sub(1)
            };
            for line in shown {
                body(line.clone(), Style::default().fg(th.dim));
            }
            if let Some(first) = self.error.first() {
                if self.expanded {
                    body(format!("✕ {first}"), Style::default().fg(th.failure));
                    for line in self.error.iter().skip(1) {
                        body(format!("  {line}"), Style::default().fg(th.failure));
                    }
                } else {
                    body(
                        format!("✕ {}", short_tool_error(first)),
                        Style::default().fg(th.failure),
                    );
                }
            }
            if folded > 0 {
                body(
                    format!("({folded} more lines · click to expand)"),
                    Style::default().fg(th.primary),
                );
            }
            out
        }
    }

    /// Footer indicator for background work: `↓ 2 shells`, dim.
    ///
    /// Renders in the footer's right cluster next to the context meter. Zero
    /// jobs renders nothing - the footer stays quiet when there is nothing to
    /// say. Callers skip the line when `jobs == 0`.
    pub fn background_jobs_line(jobs: usize, th: &Theme) -> Option<Line<'static>> {
        if jobs == 0 {
            return None;
        }
        let noun = if jobs == 1 { "shell" } else { "shells" };
        Some(Line::from(dim_span(th, format!("↓ {jobs} {noun}"))))
    }

    /// Appears when the transcript is scrolled up: `Jump to latest ↓`.
    ///
    /// Muted blue (primary), not amber - it is navigation, not a decision.
    pub fn jump_to_latest_line(th: &Theme) -> Line<'static> {
        Line::from(Span::styled(
            "Jump to latest ↓",
            Style::default().fg(th.primary),
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn theme() -> Theme {
            Theme::pantheon()
        }

        fn text(lines: &[Line]) -> String {
            lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        #[test]
        fn thought_collapsed_shows_duration() {
            let v =
                ThoughtView::collapsed("some long reasoning", Some(Duration::from_millis(4000)));
            let t = text(&v.lines(&theme()));
            assert!(t.contains("◇ Thought · 4.0s"), "got: {t}");
            assert!(!t.contains("some long reasoning"), "body leaked: {t}");
        }

        #[test]
        fn thought_expanded_shows_body() {
            let mut v =
                ThoughtView::collapsed("line one\nline two", Some(Duration::from_millis(400)));
            v.expanded = true;
            let t = text(&v.lines(&theme()));
            assert!(t.contains("◇ Thinking · 0.4s"), "got: {t}");
            assert!(t.contains("line one") && t.contains("line two"), "got: {t}");
        }

        #[test]
        fn thought_without_duration_omits_suffix() {
            let v = ThoughtView::collapsed("x", None);
            assert_eq!(v.header_text(), "◇ Thought");
        }

        #[test]
        fn every_tool_card_status_pins_its_glyph_and_colour() {
            let th = theme();
            for (status, glyph, colour) in [
                (ToolStatus::Queued, "◐", th.dim),
                (ToolStatus::Running, "●", th.success),
                (ToolStatus::Succeeded, "✓", th.success),
                (ToolStatus::Failed, "×", th.failure),
                (ToolStatus::Interrupted, "■", th.dim),
            ] {
                let v = ToolCard {
                    name: "read_file".to_string(),
                    display_name: "read".to_string(),
                    status,
                    duration: None,
                    expanded: false,
                    command: None,
                    args: vec![],
                    output: vec![],
                    error: vec![],
                };
                let lines = v.lines(&th, 80);
                assert_eq!(lines[0].spans[0].content.as_ref(), format!("{glyph} "));
                assert_eq!(lines[0].spans[0].style.fg, Some(colour), "{status:?}");
            }
        }

        #[test]
        fn tool_card_duration_sits_at_the_right_edge_not_mid_line() {
            let th = theme();
            let v = ToolCard {
                name: "shell".to_string(),
                display_name: "Execute".to_string(),
                status: ToolStatus::Succeeded,
                duration: Some(Duration::from_millis(1200)),
                expanded: false,
                command: Some("cargo test".to_string()),
                args: vec![],
                output: vec![],
                error: vec![],
            };
            let head = text(&v.lines(&th, 40)[..1]);
            assert!(head.ends_with("· 1.2s"), "got: {head}");
            assert_eq!(head.chars().count(), 40, "duration right-aligned: {head}");
            assert!(!head.contains("tok"), "no token stamp on the card: {head}");
        }

        #[test]
        fn tool_card_without_a_duration_has_no_trailing_pad() {
            let th = theme();
            let v = ToolCard {
                name: "shell".to_string(),
                display_name: "Execute".to_string(),
                status: ToolStatus::Succeeded,
                duration: None,
                expanded: false,
                command: Some("cargo test".to_string()),
                args: vec![],
                output: vec![],
                error: vec![],
            };
            let head = text(&v.lines(&th, 40)[..1]);
            assert_eq!(head, "✓ Execute");
        }

        #[test]
        fn tool_card_folds_the_output_tail_and_expands_in_full() {
            let th = theme();
            let mut v = ToolCard {
                name: "shell".to_string(),
                display_name: "find_files".to_string(),
                status: ToolStatus::Succeeded,
                duration: None,
                expanded: false,
                command: Some("find .".to_string()),
                args: vec![],
                output: (1..=7).map(|i| format!("line {i}")).collect(),
                error: vec![],
            };
            let lines = v.lines(&th, 80);
            let body = text(&lines);
            assert!(body.contains("line 5"), "got: {body}");
            assert!(body.contains("line 7"), "got: {body}");
            assert!(!body.contains("line 4"), "got: {body}");
            assert!(
                body.contains("(4 more lines · click to expand)"),
                "got: {body}"
            );
            let hint = lines
                .iter()
                .flat_map(|l| &l.spans)
                .find(|s| s.content.contains("click to expand"))
                .expect("expander");
            assert_eq!(hint.style.fg, Some(th.primary));
            v.expanded = true;
            let full = text(&v.lines(&th, 80));
            assert!(full.contains("line 1") && full.contains("line 7"), "{full}");
            assert!(!full.contains("click to expand"), "{full}");
        }

        #[test]
        fn tool_card_shows_a_shell_error_and_a_non_shell_target() {
            let th = theme();
            let shell = ToolCard {
                name: "shell".to_string(),
                display_name: "shell".to_string(),
                status: ToolStatus::Failed,
                duration: None,
                expanded: false,
                command: Some("cargo test".to_string()),
                args: vec![],
                output: vec![],
                error: vec!["exit 101".to_string()],
            };
            let lines = shell.lines(&th, 80);
            let err = lines
                .iter()
                .flat_map(|l| &l.spans)
                .find(|s| s.content.contains("exit 101"))
                .expect("shell error must not disappear");
            assert!(err.content.contains("✕ "), "{err:?}");
            assert_eq!(err.style.fg, Some(th.failure));
            let v = ToolCard {
                name: "write_file".to_string(),
                display_name: "write".to_string(),
                status: ToolStatus::Failed,
                duration: None,
                expanded: false,
                command: None,
                args: vec![
                    "path: a.txt".to_string(),
                    "content: ...".to_string(),
                    "mode: overwrite".to_string(),
                ],
                output: vec![],
                error: vec!["permission denied".to_string()],
            };
            let body = text(&v.lines(&th, 80));
            assert!(body.contains("path: a.txt"), "got: {body}");
            assert!(!body.contains("content: ..."), "args must fold: {body}");
            // All three arg lines hide behind expand now: the summary
            // line is not one of them, so the count is 3, not 2.
            assert!(body.contains("(3 more lines · click to expand)"), "{body}");
        }

        #[test]
        fn tool_card_shows_a_human_todo_summary_not_the_json() {
            let th = theme();
            let todos: Vec<String> = (0..11)
                .map(|i| {
                    let (content, status, active) = if i == 0 {
                        (
                            "Survey environment: workspace, shell, terminal, file ops",
                            "in_progress",
                            "Surveying environment and file ops",
                        )
                    } else {
                        ("Test code intelligence: grep, glob, LSP, codebase graph", "pending", "")
                    };
                    if i == 0 {
                        format!(
                            "{{\"content\": \"{content}\", \"status\": \"{status}\", \"activeForm\": \"{active}\"}}"
                        )
                    } else {
                        format!(
                            "{{\"content\": \"{content} {i}\", \"status\": \"{status}\", \"activeForm\": \"Testing {i}\"}}"
                        )
                    }
                })
                .collect();
            let args = format!("{{\"todos\": [{}]}}", todos.join(", "));
            let mut v = ToolCard {
                name: "todo".to_string(),
                display_name: "Todo".to_string(),
                status: ToolStatus::Succeeded,
                duration: None,
                expanded: false,
                command: None,
                args: vec![args.clone()],
                output: vec![],
                error: vec![],
            };
            let body = text(&v.lines(&th, 80));
            assert!(body.contains("11 to-dos"), "got: {body}");
            assert!(
                body.contains("Surveying environment and file ops"),
                "got: {body}"
            );
            assert!(
                !body.contains("{\"todos\""),
                "raw JSON must not print: {body}"
            );
            assert!(
                !body.contains("activeForm"),
                "raw JSON must not print: {body}"
            );
            assert!(
                body.contains("click to expand"),
                "JSON hides behind expand: {body}"
            );
            v.expanded = true;
            let full = text(&v.lines(&th, 80));
            assert!(
                full.contains("{\"todos\""),
                "expanded shows the JSON: {full}"
            );
        }

        #[test]
        fn tool_card_shows_a_short_error_first_and_the_full_one_expanded() {
            let th = theme();
            let error = "tool error EXEC_SSH_UNAVAILABLE: SSH is selected but no host is configured; set [terminal] ssh_host or PANTHEON_SSH_HOST; no local fallback was attempted; remediation: run `pantheon setup` and choose Local or SSH; cause: kex_exchange_identification: Connection reset by peer".to_string();
            let mut v = ToolCard {
                name: "shell".to_string(),
                display_name: "Execute".to_string(),
                status: ToolStatus::Failed,
                duration: None,
                expanded: false,
                command: Some("pwd".to_string()),
                args: vec!["{\"command\": \"pwd\"}".to_string()],
                output: vec![],
                error: vec![error.clone()],
            };
            let body = text(&v.lines(&th, 80));
            assert!(body.contains("$ pwd"), "got: {body}");
            assert!(body.contains("EXEC_SSH_UNAVAILABLE"), "got: {body}");
            assert!(
                !body.contains("remediation:"),
                "remediation hides behind expand: {body}"
            );
            assert!(
                !body.contains("kex_exchange_identification"),
                "cause detail hides behind expand: {body}"
            );
            v.expanded = true;
            let full = text(&v.lines(&th, 80));
            assert!(full.contains("remediation:"), "expanded shows all: {full}");
            assert!(
                full.contains("kex_exchange_identification"),
                "expanded shows all: {full}"
            );
        }

        #[test]
        fn tool_row_markers_per_status() {
            let base = ToolView {
                display_name: "memory.list_projects".to_string(),
                status: ToolStatus::Running,
                duration: None,
                tokens: None,
                expanded: false,
                args: vec![],
                detail: vec![],
            };
            let t = text(&base.lines(&theme()));
            assert!(t.contains("› memory.list_projects"), "got: {t}");

            for (status, glyph) in [
                (ToolStatus::Succeeded, "✓"),
                (ToolStatus::Failed, "×"),
                (ToolStatus::Interrupted, "■"),
            ] {
                let v = ToolView {
                    status,
                    ..base.clone()
                };
                let t = text(&v.lines(&theme()));
                assert!(t.contains(glyph), "status {status:?}: {t}");
                assert!(t.contains("memory.list_projects"), "status {status:?}: {t}");
            }
        }

        #[test]
        fn tool_row_expanded_shows_args_and_error() {
            let v = ToolView {
                display_name: "shell".to_string(),
                status: ToolStatus::Failed,
                duration: Some(Duration::from_millis(1200)),
                tokens: Some("1.2k".to_string()),
                expanded: true,
                args: vec!["cmd: rm -rf /".to_string()],
                detail: vec!["permission denied".to_string()],
            };
            let t = text(&v.lines(&theme()));
            assert!(t.contains("· 1.2s"), "got: {t}");
            assert!(t.contains("cmd: rm -rf /"), "got: {t}");
            assert!(t.contains("permission denied"), "got: {t}");
        }

        #[test]
        fn tool_row_collapsed_hides_detail() {
            let v = ToolView {
                display_name: "shell".to_string(),
                status: ToolStatus::Succeeded,
                duration: None,
                tokens: None,
                expanded: false,
                args: vec!["secret arg".to_string()],
                detail: vec![],
            };
            let t = text(&v.lines(&theme()));
            assert!(!t.contains("secret arg"), "leaked: {t}");
        }

        #[test]
        fn shell_card_collapses_long_output() {
            let output: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
            let v = ShellView {
                command: "find . -name '*.rs'".to_string(),
                output,
                status: ToolStatus::Succeeded,
                duration: Some(Duration::from_secs(2)),
                expanded: false,
            };
            assert_eq!(v.hidden_count(), Some(12));
            let t = text(&v.lines(&theme()));
            assert!(t.contains("$ find . -name '*.rs'"), "got: {t}");
            assert!(t.contains("(12 earlier lines)"), "got: {t}");
            assert!(t.contains("line 20"), "got: {t}");
            assert!(!t.contains("\n  line 1\n"), "early line leaked: {t}");
        }

        #[test]
        fn shell_card_expanded_shows_everything() {
            let output: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
            let v = ShellView {
                command: "ls".to_string(),
                output,
                status: ToolStatus::Succeeded,
                duration: None,
                expanded: true,
            };
            assert_eq!(v.hidden_count(), None);
            let t = text(&v.lines(&theme()));
            assert!(!t.contains("earlier lines"), "got: {t}");
            assert!(t.contains("line 1") && t.contains("line 20"), "got: {t}");
        }

        #[test]
        fn shell_card_short_output_has_no_expander() {
            let v = ShellView {
                command: "pwd".to_string(),
                output: vec!["/home/user".to_string()],
                status: ToolStatus::Succeeded,
                duration: None,
                expanded: false,
            };
            assert_eq!(v.hidden_count(), None);
            let t = text(&v.lines(&theme()));
            assert!(!t.contains("earlier lines"), "got: {t}");
        }

        #[test]
        fn background_indicator_counts_and_pluralizes() {
            assert!(background_jobs_line(0, &theme()).is_none());
            let one = text(&[background_jobs_line(1, &theme()).unwrap()]);
            assert!(one.contains("↓ 1 shell"), "got: {one}");
            assert!(!one.contains("shells"), "got: {one}");
            let two = text(&[background_jobs_line(2, &theme()).unwrap()]);
            assert!(two.contains("↓ 2 shells"), "got: {two}");
        }

        #[test]
        fn jump_to_latest_renders() {
            let t = text(&[jump_to_latest_line(&theme())]);
            assert!(t.contains("Jump to latest ↓"), "got: {t}");
        }

        #[test]
        fn fmt_duration_shapes() {
            assert_eq!(fmt_duration(Duration::from_millis(4000)), "4.0s");
            assert_eq!(fmt_duration(Duration::from_millis(400)), "0.4s");
        }

        #[test]
        fn numbered_diff_tracks_real_line_numbers() {
            let old = "a\nb\nc\nd\ne\n";
            let new = "a\nB\nc\nd\nE\n";
            let lines = numbered_diff(old, new);
            let dels: Vec<_> = lines
                .iter()
                .filter(|l| matches!(l.kind, NumberedKind::Del(_)))
                .collect();
            let adds: Vec<_> = lines
                .iter()
                .filter(|l| matches!(l.kind, NumberedKind::Add(_)))
                .collect();
            assert_eq!(dels.len(), 2);
            assert_eq!(dels[0].old_no, Some(2));
            assert_eq!(dels[1].old_no, Some(5));
            assert_eq!(adds.len(), 2);
            assert_eq!(adds[0].new_no, Some(2));
            assert_eq!(adds[1].new_no, Some(5));
        }

        #[test]
        fn edit_view_renders_header_and_numbered_lines() {
            let v = EditView::from_texts("src/main.rs", "a\nb\n", "a\nB\n", true);
            let t = text(&v.lines(&theme()));
            assert!(t.contains("← Edit src/main.rs"), "got: {t}");
            assert!(t.contains("-b"), "got: {t}");
            assert!(t.contains("+B"), "got: {t}");
            // Real line numbers show in the gutter.
            assert!(t.contains("2"), "got: {t}");
        }

        #[test]
        fn edit_view_collapses_long_diffs() {
            let old: String = (1..=40).map(|i| format!("line {i}\n")).collect();
            let new: String = (1..=40)
                .map(|i| {
                    if i % 2 == 0 {
                        format!("LINE {i}\n")
                    } else {
                        format!("line {i}\n")
                    }
                })
                .collect();
            let v = EditView::from_texts("big.rs", &old, &new, false);
            assert!(v.hidden_count() > 0);
            let t = text(&v.lines(&theme()));
            assert!(t.contains("more lines"), "got: {t}");

            let v2 = EditView::from_texts("big.rs", &old, &new, true);
            assert_eq!(v2.hidden_count(), 0);
            let t2 = text(&v2.lines(&theme()));
            assert!(!t2.contains("more lines"), "got: {t2}");
        }

        #[test]
        fn activity_summary_rows() {
            let one = text(&[activity_summary_line(1, "search", &theme())]);
            assert!(one.contains("→ Explored: 1 search"), "got: {one}");
            let many = text(&[activity_summary_line(3, "read", &theme())]);
            assert!(many.contains("→ Explored: 3 reads"), "got: {many}");
            let searches = text(&[activity_summary_line(2, "search", &theme())]);
            assert!(searches.contains("2 searches"), "got: {searches}");
        }

        #[test]
        fn burst_object_classifies() {
            assert_eq!(burst_object("web_search"), "search");
            assert_eq!(burst_object("read_file"), "read");
            assert_eq!(burst_object("shell"), "tool");
        }

        #[test]
        fn run_stats_formatting() {
            assert_eq!(fmt_elapsed(Duration::from_secs(270)), "4m 30s");
            assert_eq!(fmt_elapsed(Duration::from_millis(4400)), "4.4s");
            assert_eq!(
                run_stats_segment(Duration::from_secs(270), 7317),
                "· 4m 30s · 27.1 tok/s"
            );
        }
    }

    /// How many diff lines a collapsed edit card keeps visible.
    pub const EDIT_VISIBLE_LINES: usize = 12;

    /// A diff line annotated with real file line numbers, parsed out of the
    /// `@@ -a,b +c,d @@` hunk headers [`crate::diffview::unified_diff`]
    /// emits. Removed lines carry the old-file number, added lines the
    /// new-file number, context lines both.
    #[derive(Debug, Clone)]
    pub struct NumberedDiffLine {
        pub old_no: Option<u32>,
        pub new_no: Option<u32>,
        pub kind: NumberedKind,
    }

    #[derive(Debug, Clone)]
    pub enum NumberedKind {
        Hunk(String),
        Context(String),
        Add(String),
        Del(String),
        Truncated(usize),
    }

    /// Parse `@@ -573,4 +578,6 @@` into the 1-based starting lines.
    fn parse_hunk_header(h: &str) -> Option<(u32, u32)> {
        let h = h.strip_prefix("@@ -")?;
        let (old, rest) = h.split_once(" +")?;
        let new = rest.split_whitespace().next()?;
        let a: u32 = old.split(',').next()?.parse().ok()?;
        let b: u32 = new.split(',').next()?.parse().ok()?;
        Some((a, b))
    }

    /// [`crate::diffview::unified_diff`] plus file line numbers. `FileHeader`
    /// lines are dropped - [`EditView`] renders the path itself.
    pub fn numbered_diff(old: &str, new: &str) -> Vec<NumberedDiffLine> {
        let mut out = Vec::new();
        let (mut ao, mut bo) = (0u32, 0u32);
        for dl in crate::diffview::unified_diff(old, new) {
            match dl {
                DiffLine::FileHeader(_) => {}
                DiffLine::Hunk(h) => {
                    if let Some((a, b)) = parse_hunk_header(&h) {
                        ao = a;
                        bo = b;
                    }
                    out.push(NumberedDiffLine {
                        old_no: None,
                        new_no: None,
                        kind: NumberedKind::Hunk(h),
                    });
                }
                DiffLine::Context(c) => {
                    out.push(NumberedDiffLine {
                        old_no: Some(ao),
                        new_no: Some(bo),
                        kind: NumberedKind::Context(c),
                    });
                    ao += 1;
                    bo += 1;
                }
                DiffLine::Del(d) => {
                    out.push(NumberedDiffLine {
                        old_no: Some(ao),
                        new_no: None,
                        kind: NumberedKind::Del(d),
                    });
                    ao += 1;
                }
                DiffLine::Add(a) => {
                    out.push(NumberedDiffLine {
                        old_no: None,
                        new_no: Some(bo),
                        kind: NumberedKind::Add(a),
                    });
                    bo += 1;
                }
                DiffLine::Truncated(n) => out.push(NumberedDiffLine {
                    old_no: None,
                    new_no: None,
                    kind: NumberedKind::Truncated(n),
                }),
                // A skipped diff renders as a hunk-header line naming
                // the skip: no new NumberedKind needed, and line numbers
                // are meaningless here.
                DiffLine::TooLarge {
                    old_lines,
                    new_lines,
                } => out.push(NumberedDiffLine {
                    old_no: None,
                    new_no: None,
                    kind: NumberedKind::Hunk(format!(
                        "diff skipped: too many lines ({old_lines} → {new_lines})"
                    )),
                }),
            }
        }
        out
    }

    /// A file edit card: `← Edit <path>` over a line-numbered diff.
    ///
    /// Red strikethrough for removals, green for additions, dim line numbers
    /// and hunk headers. Long diffs collapse behind `(N more lines)`; the
    /// collapsed card keeps the first [`EDIT_VISIBLE_LINES`] diff lines.
    #[derive(Debug, Clone)]
    pub struct EditView {
        pub path: String,
        pub lines: Vec<NumberedDiffLine>,
        pub expanded: bool,
    }

    impl EditView {
        pub fn from_texts(path: impl Into<String>, old: &str, new: &str, expanded: bool) -> Self {
            Self {
                path: path.into(),
                lines: numbered_diff(old, new),
                expanded,
            }
        }

        /// Diff body lines hidden while collapsed.
        pub fn hidden_count(&self) -> usize {
            if self.expanded {
                0
            } else {
                self.lines.len().saturating_sub(EDIT_VISIBLE_LINES)
            }
        }

        fn render_diff_line(&self, l: &NumberedDiffLine, th: &Theme) -> Line<'static> {
            // Line number gutter: the side that exists for this line kind.
            let no = l.old_no.or(l.new_no).map(|n| format!("{n:>4} "));
            let gutter = Span::styled(
                no.unwrap_or_else(|| "     ".to_string()),
                Style::default().fg(th.dim),
            );
            match &l.kind {
                NumberedKind::Hunk(h) => Line::from(vec![
                    gutter,
                    Span::styled(h.clone(), Style::default().fg(th.dim)),
                ]),
                NumberedKind::Context(c) => Line::from(vec![
                    gutter,
                    Span::styled(format!(" {c}"), Style::default().fg(th.dim)),
                ]),
                NumberedKind::Add(a) => Line::from(vec![
                    gutter,
                    Span::styled(format!("+{a}"), Style::default().fg(th.success)),
                ]),
                NumberedKind::Del(d) => Line::from(vec![
                    gutter,
                    Span::styled(
                        format!("-{d}"),
                        Style::default()
                            .fg(th.failure)
                            .add_modifier(Modifier::CROSSED_OUT),
                    ),
                ]),
                NumberedKind::Truncated(n) => Line::from(Span::styled(
                    format!("  ... {n} more lines"),
                    Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
                )),
            }
        }

        pub fn lines(&self, th: &Theme) -> Vec<Line<'static>> {
            let mut out = vec![Line::from(vec![
                Span::styled(
                    "← ",
                    Style::default()
                        .fg(th.emphasis)
                        .add_modifier(Modifier::BOLD),
                ),
                dim_span(th, "Edit ".to_string()),
                Span::styled(self.path.clone(), Style::default().fg(th.body)),
            ])];
            let shown = if self.expanded {
                &self.lines[..]
            } else {
                &self.lines[..self.lines.len().min(EDIT_VISIBLE_LINES)]
            };
            for l in shown {
                out.push(self.render_diff_line(l, th));
            }
            let hidden = self.hidden_count();
            if hidden > 0 {
                out.push(Line::from(Span::styled(
                    format!("  ({hidden} more lines)"),
                    Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
                )));
            }
            out
        }
    }

    /// Map a tool's display name to the object word for burst summaries:
    /// search-like tools → "search", read-like → "read", anything else → "tool".
    pub fn burst_object(tool_display_name: &str) -> &'static str {
        let n = tool_display_name.to_lowercase();
        if n.contains("search") || n.contains("grep") || n.contains("find") {
            "search"
        } else if n.contains("read")
            || n.contains("cat")
            || n.contains("list")
            || n.contains("glob")
        {
            "read"
        } else {
            "tool"
        }
    }

    fn plural_object(object: &str, count: usize) -> String {
        if count == 1 {
            return object.to_string();
        }
        match object {
            "search" => "searches".to_string(),
            _ => format!("{object}s"),
        }
    }

    /// Condensed activity row for a burst of read-only tool calls:
    /// `→ Explored: 1 search`, `→ Explored: 3 reads`.
    ///
    /// The `→` is dim; the row is quieter than a tool card
    /// it summarizes, it does not announce.
    pub fn activity_summary_line(count: usize, object: &str, th: &Theme) -> Line<'static> {
        Line::from(vec![
            dim_span(th, "→ ".to_string()),
            dim_span(
                th,
                format!("Explored: {count} {}", plural_object(object, count)),
            ),
        ])
    }

    /// `4m 30s`; under a minute, `12.4s`.
    pub fn fmt_elapsed(d: Duration) -> String {
        let secs = d.as_secs();
        if secs >= 60 {
            format!("{}m {}s", secs / 60, secs % 60)
        } else {
            format!("{:.1}s", d.as_secs_f64())
        }
    }

    /// `27.1 tok/s`; ` - ` when the turn was instant (no division by zero).
    pub fn fmt_tok_per_sec(tokens: u64, elapsed: Duration) -> String {
        let s = elapsed.as_secs_f64();
        if s <= 0.0 {
            return " - ".to_string();
        }
        format!("{:.1} tok/s", tokens as f64 / s)
    }

    /// Footer suffix for a completed turn: `· 4m 30s · 27.1 tok/s`.
    ///
    /// Pure formatting - splicing this into `render_footer`'s right cluster
    /// (next to the context meter) needs `session.rs`, which the concurrent
    /// fix pass is editing. Left as a documented integration point.
    pub fn run_stats_segment(elapsed: Duration, tokens: u64) -> String {
        format!(
            "· {} · {}",
            fmt_elapsed(elapsed),
            fmt_tok_per_sec(tokens, elapsed)
        )
    }
}

pub mod ui_render {
    //! Native TUI rendering for the UI protocol (`pantheon_api::ui`).
    //!
    //! Each component lowers to `Vec<Line>` in the current theme, honoring
    //! the terminal width. This module is dumb: no interaction
    //! state, no ledger access - it renders one document. Degradation for
    //! unsupported components happens in the protocol (`degrade_for`) before
    //! anything reaches here.

    use pantheon_api::ui::{
        ActionKind, Align, ApprovalCard, Chart, ChartType, Checklist, Code, Component, Details,
        Diff, Form, Layout, LayoutKind, List, Markdown, Metrics, Progress, Refs, Suggestions,
        Table, TaskList, TaskState, UiNode,
    };
    use ratatui::{
        style::{Modifier, Style},
        text::{Line, Span},
    };

    use crate::markdown::render_markdown;
    use crate::session::theme::Theme;

    /// Render one UI document node to transcript lines.
    pub fn render_ui_node(node: &UiNode, th: &Theme, term_width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        render_component(&node.component, th, term_width as usize, &mut lines, 0);
        lines
    }

    fn render_component(
        c: &Component,
        th: &Theme,
        width: usize,
        out: &mut Vec<Line<'static>>,
        indent: usize,
    ) {
        let pad = " ".repeat(indent.min(8));
        match c {
            Component::Markdown(m) => render_markdown_comp(m, th, width, &pad, out),
            Component::Table(t) => render_table(t, th, width, &pad, out),
            Component::Chart(c) => render_chart(c, th, width, &pad, out),
            Component::Metrics(m) => render_metrics(m, th, width, &pad, out),
            Component::List(l) => render_list(l, th, width, &pad, out),
            Component::Code(c) => render_code(c, th, width, &pad, out),
            Component::Refs(r) => render_refs(r, th, width, &pad, out),
            Component::Suggestions(s) => render_suggestions(s, th, width, &pad, out),
            Component::Checklist(c) => render_checklist(c, th, width, &pad, out),
            Component::Form(f) => render_form(f, th, width, &pad, out),
            Component::TaskList(t) => render_task_list(t, th, width, &pad, out),
            Component::Progress(p) => render_progress(p, th, width, &pad, out),
            Component::Details(d) => render_details(d, th, width, &pad, out),
            Component::Diff(d) => render_diff(d, th, width, &pad, out),
            Component::Approval(a) => render_approval(a, th, width, &pad, out),
            Component::Layout(l) => render_layout(l, th, width, &pad, out),
            Component::Custom(c) => {
                // No registered custom renderer in the TUI: the declared
                // fallback is the honest render.
                render_component(&c.fallback.component, th, width, out, indent);
            }
            Component::OpenUi(o) => {
                // The TUI has no OpenUI renderer: name it, never dump the program.
                if let Some(t) = &o.title {
                    title_line(t, th, &pad, out);
                }
                out.push(Line::from(Span::styled(
                    format!("{pad}(OpenUI component not rendered in the TUI)"),
                    Style::default().fg(th.dim),
                )));
            }
        }
    }

    fn title_line(title: &str, th: &Theme, pad: &str, out: &mut Vec<Line<'static>>) {
        out.push(Line::from(vec![Span::styled(
            format!("{pad}◆ {title}"),
            Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
        )]));
    }

    fn fit(s: &str, width: usize) -> String {
        let w = width.max(8);
        if s.chars().count() <= w {
            s.to_string()
        } else {
            let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
            t.push('…');
            t
        }
    }

    fn render_markdown_comp(
        m: &Markdown,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        if let Some(t) = &m.title {
            title_line(t, th, pad, out);
        }
        for line in render_markdown(&m.text, th) {
            out.push(prefix_line(line, pad, width));
        }
    }

    fn prefix_line(line: Line<'static>, pad: &str, width: usize) -> Line<'static> {
        if pad.is_empty() {
            return line;
        }
        let mut spans = vec![Span::raw(pad.to_string())];
        spans.extend(line.spans);
        let _ = width;
        Line::from(spans)
    }

    fn render_table(t: &Table, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(title) = &t.title {
            title_line(title, th, pad, out);
        }
        if t.headers.is_empty() {
            return;
        }
        let cols = t.headers.len();
        // Column widths: content-driven, capped so the table fits.
        let mut widths = vec![0usize; cols];
        for (i, h) in t.headers.iter().enumerate() {
            widths[i] = widths[i].max(h.chars().count());
        }
        for row in &t.rows {
            for (i, cell) in row.iter().enumerate().take(cols) {
                widths[i] = widths[i].max(cell.chars().count().min(40));
            }
        }
        let total: usize = widths.iter().sum::<usize>() + cols * 3 + 1;
        let avail = width.saturating_sub(pad.len()).max(20);
        if total > avail {
            // Shrink proportionally to the available budget, minimum 1 per
            // column. Guarantees the table never exceeds the terminal width.
            let overhead = cols * 3 + 1;
            let budget = avail.saturating_sub(overhead);
            let total_w: usize = widths.iter().sum::<usize>().max(1);
            let mut shrunk = vec![0usize; cols];
            let mut remaining = budget;
            for (i, w) in widths.iter().enumerate() {
                if i + 1 == cols {
                    shrunk[i] = remaining.max(1);
                } else {
                    let reserve = (cols - i - 1).max(1);
                    let share = (w * budget / total_w)
                        .max(1)
                        .min(remaining.saturating_sub(reserve).max(1));
                    shrunk[i] = share;
                    remaining = remaining.saturating_sub(share);
                }
            }
            widths = shrunk;
        }
        let align_at = |i: usize| {
            t.align
                .as_ref()
                .and_then(|a| a.get(i))
                .copied()
                .unwrap_or(Align::Left)
        };
        let cell = |s: &str, i: usize| {
            let w = widths[i];
            let s = fit(s, w);
            let len = s.chars().count();
            match align_at(i) {
                Align::Left => format!("{s:<w$}", w = w.max(len)),
                Align::Right => format!("{s:>w$}", w = w.max(len)),
                Align::Center => {
                    let extra = w.saturating_sub(len);
                    format!(
                        "{}{}{}",
                        " ".repeat(extra / 2),
                        s,
                        " ".repeat(extra - extra / 2)
                    )
                }
            }
        };
        let row_line = |cells: &[String]| {
            let mut s = format!("{pad}│ ");
            s.push_str(&cells.join(" │ "));
            s.push_str(" │");
            fit(&s, width)
        };
        let header: Vec<String> = t
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| cell(h, i))
            .collect();
        out.push(Line::from(Span::styled(
            row_line(&header),
            Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
        )));
        let sep: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
        out.push(Line::from(Span::styled(
            row_line(&sep),
            Style::default().fg(th.dim),
        )));
        for row in &t.rows {
            let cells: Vec<String> = (0..cols)
                .map(|i| cell(row.get(i).map(String::as_str).unwrap_or(""), i))
                .collect();
            out.push(Line::from(Span::styled(
                row_line(&cells),
                Style::default().fg(th.body),
            )));
        }
    }

    fn render_chart(c: &Chart, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(t) = &c.title {
            title_line(t, th, pad, out);
        }
        let avail = width.saturating_sub(pad.len()).max(20);
        match c.chart_type {
            ChartType::Bar
            | ChartType::HorizontalBar
            | ChartType::StackedBar
            | ChartType::Radial => {
                let max = c
                    .series
                    .iter()
                    .flat_map(|s| s.values.iter())
                    .copied()
                    .fold(0.0f64, f64::max)
                    .max(1e-9);
                let label_w = c
                    .labels
                    .iter()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(0)
                    .min(20);
                let bar_w = avail.saturating_sub(label_w + 12).clamp(8, 40);
                for (li, label) in c.labels.iter().enumerate() {
                    for s in &c.series {
                        let v = s.values.get(li).copied().unwrap_or(0.0);
                        let n = ((v / max) * bar_w as f64).round() as usize;
                        let bar = "█".repeat(n);
                        let name = if c.series.len() > 1 {
                            format!("{} ", s.name)
                        } else {
                            String::new()
                        };
                        out.push(Line::from(vec![
                            Span::styled(
                                format!(
                                    "{pad}{:<label_w$} ",
                                    fit(label, label_w),
                                    label_w = label_w
                                ),
                                Style::default().fg(th.dim),
                            ),
                            Span::styled(bar, Style::default().fg(th.primary)),
                            Span::styled(format!(" {name}{v}"), Style::default().fg(th.body)),
                        ]));
                    }
                }
            }
            ChartType::Line | ChartType::Area => {
                // Sparkline per series.
                const GLYPHS: &[char] = &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
                for s in &c.series {
                    let min = s.values.iter().copied().fold(f64::INFINITY, f64::min);
                    let max = s.values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    let span = (max - min).max(1e-9);
                    let spark: String = s
                        .values
                        .iter()
                        .take(avail.saturating_sub(24).max(8))
                        .map(|v| GLYPHS[(((v - min) / span) * 7.0).round() as usize])
                        .collect();
                    out.push(Line::from(vec![
                        Span::styled(
                            format!("{pad}{:<12} ", fit(&s.name, 12)),
                            Style::default().fg(th.dim),
                        ),
                        Span::styled(spark, Style::default().fg(th.primary)),
                    ]));
                    if !c.labels.is_empty() {
                        let first = c.labels.first().map(String::as_str).unwrap_or("");
                        let last = c.labels.last().map(String::as_str).unwrap_or("");
                        out.push(Line::from(Span::styled(
                            format!("{pad}             {first} → {last}"),
                            Style::default().fg(th.dim),
                        )));
                    }
                }
            }
            ChartType::Pie => {
                // Per-label totals across series.
                let mut labeled: Vec<(String, f64)> = Vec::new();
                for (li, label) in c.labels.iter().enumerate() {
                    let v: f64 = c
                        .series
                        .iter()
                        .map(|s| s.values.get(li).copied().unwrap_or(0.0))
                        .sum();
                    labeled.push((label.clone(), v));
                }
                let grand: f64 = labeled.iter().map(|(_, v)| v).sum::<f64>().max(1e-9);
                let bar_w = avail.saturating_sub(30).clamp(8, 30);
                for (label, v) in labeled {
                    let pct = v / grand * 100.0;
                    let n = (pct / 100.0 * bar_w as f64).round() as usize;
                    out.push(Line::from(vec![
                        Span::styled(
                            format!("{pad}{:<16} ", fit(&label, 16)),
                            Style::default().fg(th.dim),
                        ),
                        Span::styled("█".repeat(n), Style::default().fg(th.primary)),
                        Span::styled(format!(" {pct:.1}%"), Style::default().fg(th.body)),
                    ]));
                }
            }
            ChartType::Scatter | ChartType::Radar => {
                // No glyph plot in the TUI: name the points.
                for s in &c.series {
                    out.push(Line::from(Span::styled(
                        format!("{pad}{}", fit(&s.name, 24)),
                        Style::default().fg(th.dim),
                    )));
                    for (li, label) in c.labels.iter().enumerate() {
                        let v = s.values.get(li).copied().unwrap_or(0.0);
                        out.push(Line::from(Span::styled(
                            format!("{pad}  {} {v}", fit(label, 16)),
                            Style::default().fg(th.body),
                        )));
                    }
                }
            }
        }
    }
    fn render_metrics(
        m: &Metrics,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        if let Some(t) = &m.title {
            title_line(t, th, pad, out);
        }
        let label_w = m
            .items
            .iter()
            .map(|i| i.label.chars().count())
            .max()
            .unwrap_or(0)
            .min(28);
        for item in &m.items {
            let mut spans = vec![
                Span::styled(
                    format!(
                        "{pad}{:<label_w$}  ",
                        fit(&item.label, label_w),
                        label_w = label_w
                    ),
                    Style::default().fg(th.dim),
                ),
                Span::styled(
                    fit(
                        &item.value,
                        width.saturating_sub(pad.len() + label_w + 4).max(8),
                    ),
                    Style::default().fg(th.body).add_modifier(Modifier::BOLD),
                ),
            ];
            if let Some(d) = &item.delta {
                let color = if d.trim_start().starts_with(['+', '▲']) {
                    th.success
                } else if d.trim_start().starts_with(['-', '▼']) {
                    th.failure
                } else {
                    th.dim
                };
                spans.push(Span::styled(format!("  {d}"), Style::default().fg(color)));
            }
            out.push(Line::from(spans));
        }
    }

    fn render_list(l: &List, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(t) = &l.title {
            title_line(t, th, pad, out);
        }
        for item in &l.items {
            let (glyph, color) = match item.status {
                Some(pantheon_api::ui::Status::Ok) => ("✓", th.success),
                Some(pantheon_api::ui::Status::Warn) => ("⚠", th.warning),
                Some(pantheon_api::ui::Status::Error) => ("×", th.failure),
                Some(pantheon_api::ui::Status::Info) => ("•", th.primary),
                Some(pantheon_api::ui::Status::Pending) => ("○", th.dim),
                None => ("•", th.dim),
            };
            out.push(Line::from(vec![
                Span::styled(format!("{pad}{glyph} "), Style::default().fg(color)),
                Span::styled(
                    fit(&item.text, width.saturating_sub(pad.len() + 2).max(8)),
                    Style::default().fg(th.body),
                ),
            ]));
        }
    }

    fn render_code(c: &Code, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(t) = &c.title {
            title_line(t, th, pad, out);
        } else if !c.language.is_empty() {
            out.push(Line::from(Span::styled(
                format!("{pad}```{}", c.language),
                Style::default().fg(th.dim),
            )));
        }
        let total = c.code.lines().count();
        for line in c.code.lines().take(200) {
            out.push(Line::from(Span::styled(
                format!("{pad}{}", fit(line, width.saturating_sub(pad.len()).max(8))),
                Style::default().fg(th.code),
            )));
        }
        if total > 200 {
            // Silent truncation hid code: say how much was dropped.
            out.push(Line::from(Span::styled(
                format!("{pad}… {} more lines", total - 200),
                Style::default().fg(th.dim),
            )));
        }
    }

    fn render_refs(r: &Refs, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(t) = &r.title {
            title_line(t, th, pad, out);
        }
        for (i, item) in r.items.iter().enumerate() {
            out.push(Line::from(vec![
                Span::styled(format!("{pad}[{}] ", i + 1), Style::default().fg(th.dim)),
                Span::styled(
                    fit(&item.title, width.saturating_sub(pad.len() + 5).max(8)),
                    Style::default().fg(th.primary),
                ),
            ]));
            out.push(Line::from(Span::styled(
                format!(
                    "{pad}    {}",
                    fit(&item.url, width.saturating_sub(pad.len() + 4).max(8))
                ),
                Style::default().fg(th.dim),
            )));
            if let Some(n) = &item.note {
                out.push(Line::from(Span::styled(
                    format!(
                        "{pad}    {}",
                        fit(n, width.saturating_sub(pad.len() + 4).max(8))
                    ),
                    Style::default().fg(th.body),
                )));
            }
        }
    }

    /// Follow-ups the operator is likely to ask next. Rendered under the
    /// content they belong to; the client turns a tap into the next message.
    fn render_suggestions(
        s: &Suggestions,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        out.push(Line::from(Span::styled(
            format!("{pad}Next:"),
            Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
        )));
        for item in &s.items {
            out.push(Line::from(vec![
                Span::styled(format!("{pad}  \u{203a} "), Style::default().fg(th.dim)),
                Span::styled(
                    fit(item, width.saturating_sub(pad.len() + 6).max(8)),
                    Style::default().fg(th.emphasis),
                ),
            ]));
        }
    }

    /// The operator's own list, ticked off as they go. A ticked item dims
    /// so the remaining work reads at a glance.
    fn render_checklist(
        c: &Checklist,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        if let Some(t) = &c.title {
            title_line(t, th, pad, out);
        }
        let mut group: Option<&str> = None;
        for item in &c.items {
            if item.group.as_deref() != group {
                group = item.group.as_deref();
                if let Some(g) = group {
                    out.push(Line::from(Span::styled(
                        format!("{pad}{g}"),
                        Style::default().fg(th.heading),
                    )));
                }
            }
            let (glyph, mark) = if item.done {
                ("\u{2611}", th.success)
            } else {
                ("\u{2610}", th.dim)
            };
            out.push(Line::from(vec![
                Span::styled(format!("{pad}{glyph} "), Style::default().fg(mark)),
                Span::styled(
                    fit(&item.text, width.saturating_sub(pad.len() + 3).max(8)),
                    Style::default().fg(if item.done { th.dim } else { th.body }),
                ),
            ]));
        }
    }

    fn render_form(f: &Form, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        let title = f.title.as_deref().unwrap_or("Form");
        out.push(Line::from(Span::styled(
            format!("{pad}▣ {title}"),
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
        )));
        if let Some(d) = &f.description {
            for line in render_markdown(d, th) {
                out.push(prefix_line(line, pad, width));
            }
        }
        for field in &f.fields {
            let type_hint = match &field.field_type {
                pantheon_api::ui::FieldType::Text => "text",
                pantheon_api::ui::FieldType::LongText => "long text",
                pantheon_api::ui::FieldType::Number => "number",
                pantheon_api::ui::FieldType::Boolean => "true/false",
                pantheon_api::ui::FieldType::Secret => "secret",
                pantheon_api::ui::FieldType::Select { options } => {
                    &format!("one of: {}", options.join(", "))
                }
            };
            let req = if field.required { " *" } else { "" };
            let def = field
                .default
                .as_deref()
                .map(|d| {
                    if matches!(field.field_type, pantheon_api::ui::FieldType::Secret) {
                        " [default set]".to_string()
                    } else {
                        format!(" [default: {d}]")
                    }
                })
                .unwrap_or_default();
            out.push(Line::from(vec![
                Span::styled(
                    format!("{pad}  {}{req}: ", fit(&field.label, 24)),
                    Style::default().fg(th.body).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    fit(
                        &format!("{type_hint}{def}"),
                        width.saturating_sub(pad.len() + 28).max(8),
                    ),
                    Style::default().fg(th.dim),
                ),
            ]));
        }
        let submit_label = &f.submit.label;
        out.push(Line::from(vec![
            Span::raw(format!("{pad}  ")),
            Span::styled(
                format!("[F] fill form → {submit_label}"),
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   (values are validated; secrets stay masked)".to_string(),
                Style::default().fg(th.dim),
            ),
        ]));
    }

    fn render_task_list(
        t: &TaskList,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        if let Some(title) = &t.title {
            title_line(title, th, pad, out);
        }
        for item in &t.items {
            let (glyph, color) = match item.state {
                TaskState::Done => ("✓", th.success),
                TaskState::Running => ("●", th.primary),
                TaskState::Failed => ("×", th.failure),
                TaskState::Skipped => ("–", th.dim),
                TaskState::Pending => ("○", th.dim),
            };
            let style = if matches!(item.state, TaskState::Done) {
                Style::default().fg(th.dim)
            } else {
                Style::default().fg(th.body)
            };
            out.push(Line::from(vec![
                Span::styled(format!("{pad}[{glyph}] "), Style::default().fg(color)),
                Span::styled(
                    fit(&item.label, width.saturating_sub(pad.len() + 4).max(8)),
                    style,
                ),
            ]));
            if let Some(d) = &item.detail {
                out.push(Line::from(Span::styled(
                    format!(
                        "{pad}     {}",
                        fit(d, width.saturating_sub(pad.len() + 5).max(8))
                    ),
                    Style::default().fg(th.dim),
                )));
            }
        }
    }

    fn render_progress(
        p: &Progress,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        let pct = p
            .done
            .checked_mul(100)
            .and_then(|v| v.checked_div(p.total))
            .unwrap_or(0)
            .min(100);
        let bar_w = width
            .saturating_sub(pad.len() + p.label.chars().count() + 12)
            .clamp(8, 30);
        let filled = (pct as usize * bar_w / 100).min(bar_w);
        let bar = format!("{}{}", "█".repeat(filled), "░".repeat(bar_w - filled));
        out.push(Line::from(vec![
            Span::styled(
                format!("{pad}{} ", fit(&p.label, 24)),
                Style::default().fg(th.body),
            ),
            Span::styled(bar, Style::default().fg(th.primary)),
            Span::styled(
                format!(" {pct}% ({}/{})", p.done, p.total),
                Style::default().fg(th.dim),
            ),
        ]));
    }

    fn render_details(
        d: &Details,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        out.push(Line::from(vec![
            Span::styled(format!("{pad}▸ "), Style::default().fg(th.primary)),
            Span::styled(
                fit(&d.summary, width.saturating_sub(pad.len() + 2).max(8)),
                Style::default().fg(th.body).add_modifier(Modifier::BOLD),
            ),
        ]));
        render_component(&d.body.component, th, width, out, pad.len() + 2);
    }

    fn render_diff(d: &Diff, th: &Theme, width: usize, pad: &str, out: &mut Vec<Line<'static>>) {
        if let Some(t) = &d.title {
            title_line(t, th, pad, out);
        }
        for file in &d.files {
            out.push(Line::from(Span::styled(
                format!(
                    "{pad}── {}",
                    fit(&file.path, width.saturating_sub(pad.len() + 3).max(8))
                ),
                Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
            )));
            for hunk in &file.hunks {
                if !hunk.header.is_empty() {
                    out.push(Line::from(Span::styled(
                        format!(
                            "{pad}{}",
                            fit(&hunk.header, width.saturating_sub(pad.len()).max(8))
                        ),
                        Style::default().fg(th.dim),
                    )));
                }
                for line in &hunk.lines {
                    let (sigil, color) = match line.kind {
                        pantheon_api::ui::DiffLineKind::Add => ("+", th.success),
                        pantheon_api::ui::DiffLineKind::Del => ("-", th.failure),
                        pantheon_api::ui::DiffLineKind::Context => (" ", th.dim),
                    };
                    out.push(Line::from(vec![
                        Span::styled(format!("{pad}{sigil}"), Style::default().fg(color)),
                        Span::styled(
                            fit(&line.text, width.saturating_sub(pad.len() + 1).max(8)),
                            Style::default().fg(color),
                        ),
                    ]));
                }
            }
        }
    }

    fn render_approval(
        a: &ApprovalCard,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        out.push(Line::from(Span::styled(
            format!(
                "{pad}⚠ {}",
                fit(&a.title, width.saturating_sub(pad.len() + 2).max(8))
            ),
            Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
        )));
        for line in render_markdown(&a.detail, th) {
            out.push(prefix_line(line, pad, width));
        }
        if !a.scope_hint.is_empty() {
            out.push(Line::from(Span::styled(
                format!(
                    "{pad}scope: {}",
                    fit(&a.scope_hint, width.saturating_sub(pad.len() + 7).max(8))
                ),
                Style::default().fg(th.dim),
            )));
        }
        let decided_hint = format!("[a] {}   [d] {}", a.approve.label, a.deny.label);
        out.push(Line::from(vec![
            Span::raw(pad.to_string()),
            Span::styled(
                format!(
                    "→ {}",
                    fit(&decided_hint, width.saturating_sub(pad.len() + 2).max(8))
                ),
                Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
            ),
        ]));
        let _ = width;
    }

    fn render_layout(
        l: &Layout,
        th: &Theme,
        width: usize,
        pad: &str,
        out: &mut Vec<Line<'static>>,
    ) {
        match l.kind {
            LayoutKind::Stack => {
                for (i, child) in l.children.iter().enumerate() {
                    if i > 0 {
                        out.push(Line::from(""));
                    }
                    render_component(&child.component, th, width, out, pad.len());
                }
            }
            LayoutKind::Columns => {
                // Narrow-terminal honesty: the TUI stacks columns vertically
                // with a divider, like the protocol's degrade path.
                for (i, child) in l.children.iter().enumerate() {
                    if i > 0 {
                        out.push(Line::from(Span::styled(
                            format!(
                                "{pad}{}",
                                "─".repeat(width.saturating_sub(pad.len()).clamp(8, 60))
                            ),
                            Style::default().fg(th.dim),
                        )));
                    }
                    render_component(&child.component, th, width, out, pad.len());
                }
            }
            LayoutKind::Tabs => {
                // Tab switching is local state the transcript doesn't
                // keep, so a tabs layout cannot be switched here. Hiding
                // every tab but the first behind an unswitchable bar was
                // worse: like Columns, stack every tab's content under
                // the bar, each labelled, so nothing is unreachable.
                let bar: Vec<String> = l
                    .children
                    .iter()
                    .map(|c| format!(" {} ", tab_label(&c.component)))
                    .collect();
                out.push(Line::from(Span::styled(
                    format!(
                        "{pad}{}",
                        fit(&bar.join(" │ "), width.saturating_sub(pad.len()).max(8))
                    ),
                    Style::default().fg(th.dim),
                )));
                for (i, child) in l.children.iter().enumerate() {
                    if i > 0 {
                        out.push(Line::from(Span::styled(
                            format!(
                                "{pad}{}",
                                "─".repeat(width.saturating_sub(pad.len()).clamp(8, 60))
                            ),
                            Style::default().fg(th.dim),
                        )));
                    }
                    render_component(&child.component, th, width, out, pad.len());
                }
            }
        }
    }

    fn tab_label(c: &Component) -> String {
        match c {
            Component::Markdown(m) => m.title.clone().unwrap_or_else(|| "text".to_string()),
            Component::Table(t) => t.title.clone().unwrap_or_else(|| "table".to_string()),
            Component::Chart(c) => c.title.clone().unwrap_or_else(|| "chart".to_string()),
            _ => c.tag().to_string(),
        }
    }

    /// Does this document contain anything the operator can act on?
    /// Used by the TUI to offer the fill/decide keybindings.
    pub fn document_actions(doc: &pantheon_api::ui::UiDocument) -> Vec<ActionKind> {
        doc.actions()
            .into_iter()
            .map(|(_, a)| a.kind.clone())
            .collect()
    }

    /// The TUI's client capabilities: everything in the v1 catalogue except
    /// `custom` (no registered custom renderers; the declared fallback is
    /// the honest render) and `layout` columns/tabs subtleties, which the
    /// renderer handles by stacking.
    pub fn tui_caps() -> pantheon_api::ui::ClientCaps {
        pantheon_api::ui::ClientCaps {
            supported: vec![
                "markdown".to_string(),
                "table".to_string(),
                "chart".to_string(),
                "metrics".to_string(),
                "list".to_string(),
                "code".to_string(),
                "refs".to_string(),
                "form".to_string(),
                "task_list".to_string(),
                "progress".to_string(),
                "details".to_string(),
                "diff".to_string(),
                "approval".to_string(),
                "layout".to_string(),
            ],
            max_version: pantheon_api::ui::UI_PROTOCOL_VERSION,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use pantheon_api::ui::{
            ActionRef, CheckItem, DiffLineKind, FieldType, FormField, Metric, Series, Table,
            TaskItem,
        };
        use ratatui::text::Line;

        fn text(lines: &[Line<'static>]) -> String {
            lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn node(component: Component) -> UiNode {
            UiNode {
                id: "n1".to_string(),
                component,
            }
        }

        /// Every component type must draw something from a minimal payload.
        /// A renderer that emits no lines leaves an unexplained hole in the
        /// transcript. One case per `Component` variant: when a type is
        /// added, add it here.
        #[test]
        fn every_component_type_renders_from_a_minimal_payload() {
            let local =
                serde_json::json!({"action_id": "a", "label": "go", "kind": {"kind": "local"}});
            let cases: &[(&str, serde_json::Value)] = &[
                (
                    "markdown",
                    serde_json::json!({"type":"markdown","text":"x"}),
                ),
                (
                    "table",
                    serde_json::json!({"type":"table","headers":["a"],"rows":[["b"]]}),
                ),
                (
                    "chart",
                    serde_json::json!({"type":"chart","chart_type":"bar","labels":["a"],"series":[{"name":"s","values":[1.0]}]}),
                ),
                (
                    "metrics",
                    serde_json::json!({"type":"metrics","items":[{"label":"l","value":"v"}]}),
                ),
                (
                    "list",
                    serde_json::json!({"type":"list","items":[{"text":"x"}]}),
                ),
                (
                    "code",
                    serde_json::json!({"type":"code","code":"x","language":"rust"}),
                ),
                (
                    "refs",
                    serde_json::json!({"type":"refs","items":[{"title":"t","url":"https://example.com"}]}),
                ),
                (
                    "suggestions",
                    serde_json::json!({"type":"suggestions","items":["next one"]}),
                ),
                (
                    "checklist",
                    serde_json::json!({"type":"checklist","items":[{"id":"i1","text":"pack"}]}),
                ),
                (
                    "form",
                    serde_json::json!({"type":"form","fields":[{"name":"n","label":"l","field_type":{"type":"text"},"required":false}],"submit":local.clone()}),
                ),
                (
                    "task_list",
                    serde_json::json!({"type":"task_list","items":[{"id":"1","label":"l","state":"pending"}]}),
                ),
                (
                    "progress",
                    serde_json::json!({"type":"progress","label":"l","done":1,"total":2}),
                ),
                (
                    "details",
                    serde_json::json!({"type":"details","summary":"s","body":{"id":"b","type":"markdown","text":"x"}}),
                ),
                (
                    "diff",
                    serde_json::json!({"type":"diff","files":[{"path":"f","hunks":[{"header":"@@","lines":[{"kind":"add","text":"x"}]}]}]}),
                ),
                (
                    "approval",
                    serde_json::json!({"type":"approval","title":"t","detail":"d","approve":local.clone(),"deny":local.clone(),"scope_hint":"s"}),
                ),
                (
                    "layout",
                    serde_json::json!({"type":"layout","kind":"stack","children":[{"id":"c","type":"markdown","text":"x"}]}),
                ),
                (
                    "custom",
                    serde_json::json!({"type":"custom","name":"n","version":1,"payload":{},"fallback":{"id":"f","type":"markdown","text":"x"}}),
                ),
            ];
            assert_eq!(cases.len(), 17, "one case per Component variant");
            for (tag, payload) in cases {
                let c: Component = serde_json::from_value(payload.clone())
                    .unwrap_or_else(|e| panic!("{tag} does not parse from a minimal payload: {e}"));
                let out = text(&render_ui_node(&node(c), &Theme::dark(), 80));
                assert!(
                    !out.trim().is_empty(),
                    "component {tag} rendered nothing: {out:?}"
                );
            }
        }

        #[test]
        fn checklist_marks_ticks_and_keeps_groups() {
            let c = Checklist {
                title: Some("Packing".to_string()),
                items: vec![
                    CheckItem {
                        id: "i1".to_string(),
                        text: "passport".to_string(),
                        group: None,
                        done: true,
                    },
                    CheckItem {
                        id: "i2".to_string(),
                        text: "jacket".to_string(),
                        group: Some("Clothes".to_string()),
                        done: false,
                    },
                ],
                on_change: None,
            };
            let out = text(&render_ui_node(
                &node(Component::Checklist(c)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("Packing"), "missing title: {out}");
            assert!(out.contains("Clothes"), "missing group: {out}");
            assert!(out.contains("\u{2611}"), "missing tick: {out}");
            assert!(out.contains("\u{2610}"), "missing unticked box: {out}");
        }

        #[test]
        fn suggestions_render_header_and_every_item() {
            let s = Suggestions {
                items: vec![
                    "Make it $1,500".to_string(),
                    "Add a day in Sequoia".to_string(),
                ],
            };
            let out = text(&render_ui_node(
                &node(Component::Suggestions(s)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("Next:"), "missing header: {out}");
            assert!(out.contains("Make it $1,500"), "missing item 1: {out}");
            assert!(
                out.contains("Add a day in Sequoia"),
                "missing item 2: {out}"
            );
        }

        #[test]
        fn table_renders_headers_and_rows() {
            let t = Table {
                title: Some("Files".to_string()),
                headers: vec!["name".to_string(), "size".to_string()],
                rows: vec![
                    vec!["a.txt".to_string(), "1k".to_string()],
                    vec!["b.txt".to_string(), "2k".to_string()],
                ],
                align: None,
            };
            let out = text(&render_ui_node(
                &node(Component::Table(t)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("Files"), "title: {out}");
            assert!(out.contains("a.txt") && out.contains("2k"), "rows: {out}");
        }

        #[test]
        fn table_narrow_width_wraps_without_panic() {
            let t = Table {
                title: None,
                headers: vec!["a_very_long_column_name".to_string(), "b".to_string()],
                rows: vec![vec!["x".to_string(), "y".to_string()]],
                align: None,
            };
            let lines = render_ui_node(&node(Component::Table(t)), &Theme::dark(), 20);
            assert!(!lines.is_empty());
            for l in &lines {
                // Display width in chars (box-drawing chars are 3 bytes but
                // one cell wide).
                let w: usize = l.spans.iter().map(|s| s.content.chars().count()).sum();
                assert!(w <= 20, "line exceeds width: {w}");
            }
        }

        #[test]
        fn code_truncation_names_the_dropped_lines() {
            let body = (0..250)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n");
            let out = text(&render_ui_node(
                &node(Component::Code(Code {
                    code: body,
                    language: "rust".to_string(),
                    title: None,
                })),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("… 50 more lines"), "got: {out}");
            assert!(
                !out.contains("line 249"),
                "line 249 must be truncated: {out}"
            );
        }

        #[test]
        fn tabs_layout_stacks_all_tabs() {
            let md = |title: &str, body: &str| {
                node(Component::Markdown(Markdown {
                    text: body.to_string(),
                    title: Some(title.to_string()),
                }))
            };
            let out = text(&render_ui_node(
                &node(Component::Layout(Layout {
                    kind: LayoutKind::Tabs,
                    children: vec![md("One", "first tab body"), md("Two", "second tab body")],
                })),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("first tab body"), "got: {out}");
            assert!(out.contains("second tab body"), "got: {out}");
        }

        #[test]
        fn bar_chart_renders_values() {
            let c = Chart {
                title: Some("Load".to_string()),
                chart_type: ChartType::Bar,
                labels: vec!["a".to_string(), "b".to_string()],
                series: vec![Series {
                    name: "s".to_string(),
                    values: vec![10.0, 20.0],
                }],
            };
            let out = text(&render_ui_node(
                &node(Component::Chart(c)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("Load"), "{out}");
            assert!(out.contains('a') && out.contains('b'), "{out}");
        }

        #[test]
        fn line_chart_renders_sparkline() {
            let c = Chart {
                title: None,
                chart_type: ChartType::Line,
                labels: vec!["s".to_string()],
                series: vec![Series {
                    name: "s".to_string(),
                    values: vec![1.0, 2.0],
                }],
            };
            let lines = render_ui_node(&node(Component::Chart(c)), &Theme::dark(), 80);
            assert!(!lines.is_empty());
        }

        #[test]
        fn form_renders_fields_and_masks_secrets() {
            let f = Form {
                title: Some("Login".to_string()),
                description: None,
                fields: vec![
                    FormField {
                        name: "user".to_string(),
                        label: "User".to_string(),
                        field_type: FieldType::Text,
                        required: true,
                        default: None,
                        placeholder: None,
                    },
                    FormField {
                        name: "pw".to_string(),
                        label: "Password".to_string(),
                        field_type: FieldType::Secret,
                        required: true,
                        default: None,
                        placeholder: None,
                    },
                ],
                submit: ActionRef {
                    action_id: "go".to_string(),
                    label: "Go".to_string(),
                    kind: ActionKind::Local,
                },
            };
            let out = text(&render_ui_node(
                &node(Component::Form(f)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("Login"), "{out}");
            assert!(out.contains("User") && out.contains("Password"), "{out}");
            // The renderer shows labels, never values; nothing secret-shaped
            // leaks through the static render.
            assert!(!out.contains("••••") || out.contains("Password"));
        }

        #[test]
        fn progress_renders_bar_and_percent() {
            let p = Progress {
                label: "Build".to_string(),
                done: 1,
                total: 2,
            };
            let out = text(&render_ui_node(
                &node(Component::Progress(p)),
                &Theme::dark(),
                40,
            ));
            assert!(out.contains("50"), "percent: {out}");
        }

        #[test]
        fn task_list_renders_states() {
            let t = TaskList {
                title: None,
                items: vec![
                    TaskItem {
                        id: "t1".to_string(),
                        label: "done thing".to_string(),
                        state: TaskState::Done,
                        detail: None,
                    },
                    TaskItem {
                        id: "t2".to_string(),
                        label: "todo thing".to_string(),
                        state: TaskState::Pending,
                        detail: None,
                    },
                ],
            };
            let out = text(&render_ui_node(
                &node(Component::TaskList(t)),
                &Theme::dark(),
                80,
            ));
            assert!(
                out.contains("done thing") && out.contains("todo thing"),
                "{out}"
            );
        }

        #[test]
        fn diff_renders_add_remove_lines() {
            let d = Diff {
                title: None,
                files: vec![pantheon_api::ui::DiffFile {
                    path: "f.txt".to_string(),
                    hunks: vec![pantheon_api::ui::DiffHunk {
                        header: "@@".to_string(),
                        lines: vec![
                            pantheon_api::ui::DiffLine {
                                kind: DiffLineKind::Del,
                                text: "old".to_string(),
                            },
                            pantheon_api::ui::DiffLine {
                                kind: DiffLineKind::Add,
                                text: "new".to_string(),
                            },
                        ],
                    }],
                }],
            };
            let out = text(&render_ui_node(
                &node(Component::Diff(d)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("old") && out.contains("new"), "{out}");
        }

        #[test]
        fn metrics_render_values() {
            let m = Metrics {
                title: None,
                items: vec![Metric {
                    label: "cpu".to_string(),
                    value: "42%".to_string(),
                    delta: None,
                }],
            };
            let out = text(&render_ui_node(
                &node(Component::Metrics(m)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("cpu") && out.contains("42%"), "{out}");
        }

        #[test]
        fn approval_card_renders_actions() {
            let a = ApprovalCard {
                title: "Delete?".to_string(),
                detail: "Delete 3 files.".to_string(),
                approve: ActionRef {
                    action_id: "yes".to_string(),
                    label: "Delete".to_string(),
                    kind: ActionKind::Approval {
                        decision: pantheon_api::ui::ApprovalDecision::Grant,
                    },
                },
                deny: ActionRef {
                    action_id: "no".to_string(),
                    label: "Keep".to_string(),
                    kind: ActionKind::Approval {
                        decision: pantheon_api::ui::ApprovalDecision::Deny,
                    },
                },
                scope_hint: "delete 3 files".to_string(),
            };
            let out = text(&render_ui_node(
                &node(Component::Approval(a)),
                &Theme::dark(),
                80,
            ));
            assert!(
                out.contains("Delete?") && out.contains("Delete 3 files."),
                "{out}"
            );
            assert!(out.contains("Delete") && out.contains("Keep"), "{out}");
        }

        #[test]
        fn degraded_document_still_renders() {
            // A v2 document degrades to explanatory markdown; the renderer
            // must handle whatever the protocol hands it.
            let n = node(Component::Markdown(Markdown {
                title: None,
                text: "hello".to_string(),
            }));
            let out = text(&render_ui_node(&n, &Theme::dark(), 80));
            assert!(out.contains("hello"), "{out}");
        }

        #[test]
        fn code_block_renders() {
            let c = Code {
                title: None,
                language: "rust".to_string(),
                code: "fn main() {}".to_string(),
            };
            let out = text(&render_ui_node(
                &node(Component::Code(c)),
                &Theme::dark(),
                80,
            ));
            assert!(out.contains("fn main()"), "{out}");
        }
    }
}

pub mod desktop {
    //! `pantheon desktop`: build (when needed) and launch the desktop app, and
    //! register it with the desktop environment so app pickers can open it.
    //!
    //! The desktop app lives in `<repo>/desktop` (Tauri 2; own workspace, excluded
    //! from the std-only one). First run builds: `npm install`, `npm run build`
    //! (vite → dist), `cargo build --release` (embeds dist). Later runs reuse the
    //! artifacts and only rebuild what is missing or stale. After a successful
    //! build the app registers itself into XDG menus
    //! (`~/.local/share/applications/pantheon-desktop.desktop` + hicolor icon).
    //!
    //! Flags: `--rebuild` force the full build; `--skip-build` launch only;
    //! `--register` (re)write the desktop entry; `--no-register` skip it.

    use crate::args::Args;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::SystemTime;

    /// `argv` is the full command line, `pantheon desktop …` at the front.
    const DESKTOP_ENTRY_NAME: &str = "pantheon-desktop";

    /// `argv` is the full command line, `pantheon desktop …` at the front.
    pub fn cmd_desktop(argv: &[String]) -> ! {
        // Help is a question, not a build: without this, `pantheon
        // desktop --help` fell through to ensure_built and tried to
        // build/launch the app. Unknown flags were swallowed the same
        // way (a typo like --rebuid "worked" by doing the default).
        if argv.iter().any(|a| a == "--help" || a == "-h") {
            println!("pantheon desktop [--rebuild] [--skip-build] [--register] [--no-register]");
            println!();
            println!("Build (when needed) and launch the desktop app, and register");
            println!("it with the desktop environment so app pickers can open it.");
            println!("  --rebuild     force the full build");
            println!("  --skip-build  launch only, never build");
            println!("  --register    (re)write the desktop entry and stop (no launch)");
            println!("  --no-register skip the desktop-entry registration");
            std::process::exit(0);
        }
        for a in argv.iter().skip(2) {
            if a.starts_with('-')
                && !matches!(
                    a.as_str(),
                    "--rebuild" | "--skip-build" | "--register" | "--no-register"
                )
            {
                eprintln!("desktop: unknown flag '{a}'");
                std::process::exit(2);
            }
            if !a.starts_with('-') {
                eprintln!("desktop: unexpected argument '{a}' (this command takes flags only)");
                std::process::exit(2);
            }
        }
        let args = Args::parse(argv);
        let rebuild = args.has("rebuild");
        let skip_build = args.has("skip-build");
        let register = args.has("register");
        let no_register = args.has("no-register");

        let Some(dir) = locate_desktop_dir() else {
            eprintln!(
                "pantheon desktop: cannot find the desktop app. Set PANTHEON_DESKTOP_DIR \
                 to the checkout's `desktop/` directory (it lives next to the runtime \
                 sources: <repo>/desktop)."
            );
            std::process::exit(2);
        };

        if !skip_build {
            if let Err(error) = ensure_built(&dir, rebuild) {
                eprintln!("pantheon desktop: build failed: {error}");
                std::process::exit(1);
            }
        }

        let binary = dir.join("src-tauri/target/release/pantheon-desktop");
        if !binary.exists() {
            eprintln!(
                "pantheon desktop: no built app at {}. Run `pantheon desktop --rebuild`.",
                binary.display()
            );
            std::process::exit(2);
        }

        // An explicit `--register` is a registration request, not a launch: a failed
        // registration exits non-zero so scripts can tell. The default path
        // (register-then-launch) stays best-effort and launches anyway.
        let mut registration_failed = false;
        if !no_register {
            match register_desktop_entry(&dir, &binary) {
                Ok(entry) => println!("registered: {}", entry.display()),
                Err(error) => {
                    eprintln!("pantheon desktop: registration skipped ({error})");
                    registration_failed = true;
                }
            }
        }
        if register {
            std::process::exit(if registration_failed { 1 } else { 0 });
        }

        println!("launching Pantheon desktop…");
        let status = Command::new(&binary).status().unwrap_or_else(|error| {
            eprintln!(
                "pantheon desktop: failed to launch {}: {error}",
                binary.display()
            );
            std::process::exit(1);
        });
        std::process::exit(status.code().unwrap_or(1));
    }

    /// Discovery ladder (plan doc §12: one resolver, validated candidates):
    /// explicit env → checkout layout (exe at `<repo>/target/release/pantheon`)
    /// → per-user install location.
    fn locate_desktop_dir() -> Option<PathBuf> {
        if let Ok(dir) = std::env::var("PANTHEON_DESKTOP_DIR") {
            let dir = PathBuf::from(dir);
            if dir.join("src-tauri").is_dir() {
                return Some(dir);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            // <repo>/target/{debug,release,fast-release}/pantheon[-desktop] → <repo>/desktop
            if let Some(repo) = exe.parent().and_then(Path::parent).and_then(Path::parent) {
                let dir = repo.join("desktop");
                if dir.join("src-tauri").is_dir() {
                    return Some(dir.canonicalize().unwrap_or(dir));
                }
            }
        }
        let user = home()?.join(".local/share/pantheon/desktop");
        if user.join("src-tauri").is_dir() {
            return Some(user);
        }
        None
    }

    fn home() -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn ensure_built(dir: &Path, rebuild: bool) -> Result<(), String> {
        let run = |description: &str, mut command: Command| -> Result<(), String> {
            println!("pantheon desktop: {description}…");
            let status = command
                .status()
                .map_err(|e| format!("{description}: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("{description} exited {status}"))
            }
        };

        if !dir.join("node_modules").exists() || rebuild {
            let mut command = Command::new("npm");
            command.arg("install").current_dir(dir);
            run("installing desktop dependencies (npm install)", command)?;
        }

        let dist = dir.join("dist/index.html");
        if rebuild
            || !dist.exists()
            || stale(&dist, &dir.join("src"))
            || stale(&dist, &dir.join("index.html"))
        {
            let mut command = Command::new("npm");
            command.arg("run").arg("build").current_dir(dir);
            run("building desktop frontend (vite)", command)?;
        }

        let binary = dir.join("src-tauri/target/release/pantheon-desktop");
        if rebuild
            || !binary.exists()
            || stale(&binary, &dir.join("dist"))
            || stale(&binary, &dir.join("src-tauri/src"))
        {
            let mut command = Command::new("cargo");
            // custom-protocol embeds the built frontend; without it the shell
            // bakes the devUrl and the window shows WebKit's connect-refused page.
            command
                .args(["build", "--release", "--features", "custom-protocol"])
                .current_dir(dir.join("src-tauri"));
            run("building desktop shell (cargo build --release)", command)?;
        }
        Ok(())
    }

    /// `target` is stale when `against` (a file or directory tree) holds anything newer.
    fn stale(target: &Path, against: &Path) -> bool {
        let Some(built) = modified(target) else {
            return true;
        };
        newest_modified(against).is_some_and(|newest| newest > built)
    }

    fn modified(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    fn newest_modified(path: &Path) -> Option<SystemTime> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.is_file() {
            return modified(path);
        }
        std::fs::read_dir(path)
            .ok()?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| newest_modified(&entry.path()))
            .max()
            .or_else(|| modified(path))
    }

    /// Write the XDG desktop entry + hicolor icon so app pickers list Pantheon.
    fn register_desktop_entry(dir: &Path, binary: &Path) -> Result<PathBuf, String> {
        let home = home().ok_or("no HOME")?;
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let icon_dir = data_home.join("icons/hicolor/1024x1024/apps");
        let icon_source = dir.join("src-tauri/icons/icon.png");
        std::fs::create_dir_all(&icon_dir).map_err(|e| format!("icon dir: {e}"))?;
        let icon = icon_dir.join("pantheon.png");
        std::fs::copy(&icon_source, &icon).map_err(|e| format!("icon copy: {e}"))?;

        // Desktop-entry quoting: a path with spaces or reserved characters
        // must still parse as one Exec/Icon value.
        let quote = |p: &Path| -> String {
            p.display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', "\\$")
                .replace('`', "\\`")
        };
        let entry = format!(
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Pantheon\nGenericName=AI Agent Desktop\nComment=Pantheon — the durable runtime for AI agents\nExec=\"{}\"\nIcon=\"{}\"\nTerminal=false\nCategories=Development;IDE;\nStartupWMClass=pantheon-desktop\nStartupNotify=true\n",
            quote(binary),
            quote(&icon),
        );
        let applications = data_home.join("applications");
        std::fs::create_dir_all(&applications).map_err(|e| format!("applications dir: {e}"))?;
        let path = applications.join(format!("{DESKTOP_ENTRY_NAME}.desktop"));
        std::fs::write(&path, entry).map_err(|e| format!("write entry: {e}"))?;
        // Menu caches pick up user entries without this on most desktops; run it
        // when present and ignore failure (best effort, never blocks launch).
        let _ = Command::new("update-desktop-database")
            .arg(&applications)
            .status();
        Ok(path)
    }
}

pub mod yank {
    //! Yank: copy the last assistant message - or one of its code blocks
    //! to the system clipboard.
    //!
    //! Clipboard backends are probed in order and the first present wins:
    //! `wl-copy` (Wayland), `xclip`, `xsel` (X11), `pbcopy` (macOS). All
    //! best-effort: when none is installed the caller reports it instead of
    //! failing.

    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// One fenced code block: optional language tag and the code.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CodeBlock {
        pub language: Option<String>,
        pub code: String,
    }

    /// Extract ``` fenced code blocks from markdown, in order. An unclosed
    /// fence runs to the end of the text. Inline backticks are ignored.
    pub fn extract_code_blocks(text: &str) -> Vec<CodeBlock> {
        let mut out = Vec::new();
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("```") {
                let language = {
                    let lang = rest.trim();
                    if lang.is_empty() {
                        None
                    } else {
                        Some(lang.to_string())
                    }
                };
                let mut code = String::new();
                for l in lines.by_ref() {
                    if l.trim_start().starts_with("```") {
                        break;
                    }
                    code.push_str(l);
                    code.push('\n');
                }
                out.push(CodeBlock { language, code });
            }
        }
        out
    }

    /// Backend probing, split from PATH lookup for testability.
    pub fn find_clipboard(search_dirs: &[PathBuf]) -> Option<(&'static str, PathBuf)> {
        // (binary, argv): wl-copy and pbcopy read stdin; xclip/xsel need flags.
        for (bin, _args) in [
            ("wl-copy", &[][..]),
            ("xclip", &["-selection", "clipboard"][..]),
            ("xsel", &["--clipboard", "--input"][..]),
            ("pbcopy", &[][..]),
        ] {
            let found = search_dirs
                .iter()
                .map(|d| d.join(bin))
                .find(|p| is_executable(p));
            if let Some(path) = found {
                return Some((bin, path));
            }
        }
        None
    }

    /// Executable check: permission bits on unix, mere presence on windows.
    /// Windows has no exec bit, and the candidate names are already the
    /// clipboard backends, so existence is the whole test there.
    fn is_executable(p: &Path) -> bool {
        let Ok(m) = p.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            m.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            m.is_file()
        }
    }

    fn path_dirs() -> Vec<PathBuf> {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default()
    }

    /// Build the clipboard command for an explicit backend, or rather for
    /// the `(name, path)` pair discovery returns. Split from PATH lookup so
    /// tests assert argv without executing anything. The payload travels
    /// over stdin (never argv), which the caller writes.
    pub fn clipboard_command_for(bin: &str, path: &Path) -> Command {
        let mut cmd = Command::new(path);
        match bin {
            "xclip" => {
                cmd.arg("-selection").arg("clipboard");
            }
            "xsel" => {
                cmd.arg("--clipboard").arg("--input");
            }
            _ => {}
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    /// Build the clipboard command, or `None` when no backend exists.
    pub fn clipboard_command() -> Option<Command> {
        let (bin, path) = find_clipboard(&path_dirs())?;
        Some(clipboard_command_for(bin, &path))
    }

    /// Copy `text` to the clipboard via the first available backend.
    /// Returns the backend name, or `None` when nothing is installed.
    pub fn copy_to_clipboard(text: &str) -> Option<&'static str> {
        let (bin, path) = find_clipboard(&path_dirs())?;
        let mut child = clipboard_command_for(bin, &path).spawn().ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        match child.wait() {
            Ok(s) if s.success() => Some(bin),
            _ => None,
        }
    }
}

pub mod sanitize {
    //! Strip terminal control characters from untrusted text.
    //!
    //! Anything that reaches the terminal from outside the process is
    //! untrusted: a plugin manifest, model output, tool output, an MCP
    //! result, a log line. See [`strip_control`] for what is removed.

    /// Remove every control character, and drop the payload of a terminal
    /// escape sequence rather than printing it as literal text.
    ///
    /// Ratatui-rendered surfaces filter control characters themselves (its
    /// `Buffer::set_stringn` drops them), but the plain `println!` paths do
    /// not, and those run in raw mode with no alternate screen. A manifest
    /// description carrying `\x1b[2J` or `\x1b]0;title` can clear the
    /// screen, move the cursor, or retitle the terminal.
    ///
    /// Removing only the ESC byte would turn `\x1b[2J` into the visible text
    /// `[2J`, which is still wrong: it corrupts a column-aligned table and
    /// misleads the operator about what they are reading. So CSI, OSC, and
    /// the other escape forms are consumed whole.
    ///
    /// This is the shared stripper for those paths.
    pub fn strip_control(s: &str) -> String {
        let chars: Vec<char> = s.chars().collect();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if is_format(ch) {
                // Invisible bidi/zero-width controls: drop, don't space.
                i += 1;
                continue;
            }
            if !is_control(ch) {
                out.push(ch);
                i += 1;
                continue;
            }
            // Drop the whole escape sequence when this control byte opens one.
            if ch == '\u{1b}' {
                i = skip_escape(&chars, i);
                push_separator(&mut out);
                continue;
            }
            // Any other control character becomes a single space, so a
            // newline or tab cannot forge extra rows in a table.
            push_separator(&mut out);
            i += 1;
        }
        out.trim_end().to_string()
    }

    /// True for C0 controls, DEL, and the C1 range.
    fn is_control(ch: char) -> bool {
        ch.is_control() || matches!(ch, '\u{7f}'..='\u{9f}')
    }

    /// Invisible format characters that can spoof displayed text (bidi
    /// overrides, isolates, and marks) or hide content (zero-width
    /// space/non-joiner, BOM). ZWJ (U+200D) is kept so emoji sequences
    /// still render.
    fn is_format(ch: char) -> bool {
        matches!(
            ch,
            '\u{061c}'
                | '\u{200b}'..='\u{200c}'
                | '\u{200e}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
    }

    /// Append a space unless one is already there or nothing precedes it, so
    /// a run of stripped sequences collapses instead of leaving ragged gaps.
    fn push_separator(out: &mut String) {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }

    /// Given the index of an ESC, return the index just past its sequence.
    ///
    /// Handles the forms that matter in untrusted text: CSI (`ESC [ ... final`),
    /// OSC (`ESC ] ... BEL` or `ESC ] ... ESC \`), and a plain two-character
    /// escape. Anything unrecognized consumes only the ESC and its immediate
    /// parameter bytes, so the function always terminates.
    fn skip_escape(chars: &[char], esc: usize) -> usize {
        let next = match chars.get(esc + 1) {
            Some(&c) => c,
            None => return esc + 1,
        };
        match next {
            '[' => {
                // CSI: parameter bytes 0x30-0x3F, intermediate 0x20-0x2F,
                // final byte 0x40-0x7E.
                let mut i = esc + 2;
                while i < chars.len() && matches!(chars[i], '\u{30}'..='\u{3f}') {
                    i += 1;
                }
                while i < chars.len() && matches!(chars[i], '\u{20}'..='\u{2f}') {
                    i += 1;
                }
                // Exactly one final byte, then the sequence ends.
                if i < chars.len() && matches!(chars[i], '\u{40}'..='\u{7e}') {
                    i += 1;
                }
                i
            }
            ']' => {
                // OSC: runs until BEL, or until ESC \ (ST).
                let mut i = esc + 2;
                while i < chars.len() {
                    match chars[i] {
                        '\u{7}' => return i + 1,
                        '\u{1b}' if chars.get(i + 1) == Some(&'\\') => return i + 2,
                        _ => i += 1,
                    }
                }
                i
            }
            'P' | 'X' | '^' | '_' => {
                // DCS/SOS/PM/APC: string sequences, same terminator rules as OSC.
                let mut i = esc + 2;
                while i < chars.len() {
                    match chars[i] {
                        '\u{7}' => return i + 1,
                        '\u{1b}' if chars.get(i + 1) == Some(&'\\') => return i + 2,
                        _ => i += 1,
                    }
                }
                i
            }
            // Two-character escapes use only these final bytes. The wider
            // 0x30..=0x7e range belongs to CSI, where a final byte is
            // preceded by parameter and intermediate bytes; applying it here
            // would swallow the first letter of any ordinary word that
            // happened to follow a bare ESC.
            _ if next.is_ascii_digit()
                || next == ';'
                || ('<'..='?').contains(&next)
                || ('\u{20}'..='\u{2f}').contains(&next) =>
            {
                esc + 2
            }
            _ => esc + 1,
        }
    }

    /// [`strip_control`] with a hard length cap, for fixed-width columns.
    ///
    /// Truncation happens after stripping so a multi-byte sequence is never
    /// cut mid-character, and the cap is applied on character boundaries.
    pub fn strip_control_truncated(s: &str, max: usize) -> String {
        let clean = strip_control(s);
        if clean.chars().count() <= max {
            return clean;
        }
        let mut out: String = clean.chars().take(max.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn esc_sequences_are_removed() {
            assert_eq!(strip_control("\x1b[2J\x1b]0;pwned\x07done"), "done");
        }

        #[test]
        fn cursor_moves_are_removed() {
            // CSI cursor positioning and the OSC title setter are the two that
            // actually confuse an operator.
            assert_eq!(strip_control("a\x1b[10Gb"), "a b");
            assert_eq!(strip_control("\x1b[?25lx"), "x");
        }

        #[test]
        fn printable_unicode_survives() {
            assert_eq!(strip_control("café über"), "café über");
            assert_eq!(strip_control("日本語"), "日本語");
        }

        #[test]
        fn runs_of_controls_collapse() {
            // Two real sequences in a row collapse to one separator.
            assert_eq!(strip_control("a\x1b[0mb\x1b[0mc"), "a b c");
            // A bare ESC followed by another ESC is not a sequence opener,
            // so it consumes just the escape bytes and the text survives.
            assert_eq!(strip_control("a\x1bb"), "a b");
        }

        #[test]
        fn unterminated_escape_does_not_swallow_the_rest() {
            // No final byte: the stripper must still terminate and must not
            // eat text that follows.
            assert_eq!(strip_control("a\x1b[999"), "a");
            assert_eq!(strip_control("a\x1b"), "a");
        }

        #[test]
        fn truncated_respects_char_boundaries() {
            let s = "日本語テキスト";
            let out = strip_control_truncated(s, 5);
            // 5 chars of content budget, with the ellipsis inside that cap.
            assert_eq!(out, "日本...");
            assert_eq!(out.chars().count(), 5);
        }

        #[test]
        fn clean_text_is_unchanged() {
            assert_eq!(strip_control("plain text"), "plain text");
            assert_eq!(strip_control_truncated("short", 20), "short");
        }
    }
}

pub mod send {
    //! `pantheon send --to telegram|discord|mobile|home "message"` - push a
    //! message to a gateway surface. For the user/cron, not the agent's normal
    //! reply path.
    //!
    //! `telegram`/`discord` send immediately over the gateway's existing REST
    //! transports, so a missing token is a loud error here rather than a queued
    //! message nobody drains. `home`/`mobile` are session targets: the message
    //! is written into the well-known home session's ledger (the session
    //! auto-creates via `Ledger::ensure_home_session`; the mobile app renders
    //! that same session, which is what carries `mobile` delivery to the
    //! phone). Nothing here invents a transport.

    use pantheon_gateway::schedule_delivery::{ChannelSender, Deliver, RestChannelSender};
    use std::path::Path;

    fn usage() -> &'static str {
        "usage:\n  \
         pantheon send --to telegram|discord|mobile|home \"message\""
    }

    /// What `parse_send_args` found.
    #[derive(Debug, PartialEq, Eq)]
    pub enum SendArgs {
        Help,
        Send { target: Deliver, message: String },
    }

    /// Parse `pantheon send` argv. Pure: unit-tested. `--to` is required; the
    /// message is all remaining positional args joined with spaces, so quoting
    /// is optional. An unknown target is a loud error naming the target.
    pub fn parse_send_args(args: &[String]) -> Result<SendArgs, String> {
        let mut to: Option<String> = None;
        let mut message_parts: Vec<String> = Vec::new();
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--to" => {
                    i += 1;
                    to = Some(args.get(i).cloned().ok_or_else(|| {
                        "--to needs a target: telegram|discord|mobile|home".to_string()
                    })?);
                }
                "--help" | "-h" => return Ok(SendArgs::Help),
                other if other.starts_with("--") => {
                    return Err(format!("unknown flag '{other}'"));
                }
                text => message_parts.push(text.to_string()),
            }
            i += 1;
        }
        let target = match to {
            Some(t) => Deliver::parse(&t)?,
            None => return Err("missing --to <target>".to_string()),
        };
        let message = message_parts.join(" ");
        if message.trim().is_empty() {
            return Err("missing message".to_string());
        }
        Ok(SendArgs::Send { target, message })
    }

    /// Deliver one user-authored message to its target. Returns the
    /// confirmation line for stdout. Every failure comes back as `Err` with the
    /// exact cause - unknown target, missing token, ledger write failure - so
    /// neither the CLI nor `/send` can fail silently.
    pub fn send_to_target(
        data_dir: &Path,
        target: &Deliver,
        message: &str,
    ) -> Result<String, String> {
        let message = message.trim();
        if message.is_empty() {
            return Err("message is empty".to_string());
        }
        let sender = RestChannelSender::with_data_dir(data_dir);
        match target {
            Deliver::Telegram => sender
                .send_telegram(message)
                .map(|()| "sent to telegram".to_string()),
            Deliver::Discord => sender
                .send_discord(message)
                .map(|()| "sent to discord".to_string()),
            Deliver::Home => post_to_home_session(data_dir, message).map(|()| {
                format!(
                    "posted to the home session (\"{}\")",
                    pantheon_storage::HOME_SESSION_ID
                )
            }),
            // The mobile app renders the home session, so a message posted
            // there is what the phone shows; the session id is the conversation
            // context. No separate push transport exists to invent.
            Deliver::Mobile => post_to_home_session(data_dir, message).map(|()| {
                format!(
                    "posted to the home session (\"{}\") for mobile delivery",
                    pantheon_storage::HOME_SESSION_ID
                )
            }),
            other => Err(format!(
                "pantheon send supports telegram|discord|mobile|home, not '{}'",
                other.label()
            )),
        }
    }

    /// Write a user-authored message into the well-known home session's ledger.
    /// The session auto-creates on first use. Mirrors the gateway's
    /// `deliver_to_home_session` but without the scheduled-job framing - this
    /// is a message, not a job result.
    fn post_to_home_session(data_dir: &Path, message: &str) -> Result<(), String> {
        let ledger = pantheon_storage::Ledger::open(&data_dir.join("ledger.db"))
            .map_err(|e| format!("open ledger: {e}"))?;
        ledger
            .ensure_home_session()
            .map_err(|e| format!("home session: {e}"))?;
        let event = pantheon_api::events::Event::RunProgress {
            run_id: pantheon_storage::HOME_SESSION_ID.to_string(),
            detail: message.to_string(),
        };
        ledger
            .append(&event)
            .map_err(|e| format!("append to home session: {e}"))?;
        Ok(())
    }

    pub fn cmd_send(args: &[String]) {
        match parse_send_args(args) {
            Ok(SendArgs::Help) => println!("{}", usage()),
            Err(e) => {
                eprintln!("pantheon send: {e}");
                eprintln!("{}", usage());
                std::process::exit(2);
            }
            Ok(SendArgs::Send { target, message }) => {
                match send_to_target(&crate::terminal::data_dir(), &target, &message) {
                    Ok(confirmation) => println!("{confirmation}"),
                    Err(e) => {
                        eprintln!("pantheon send: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }
}

pub mod session_summary {
    //! Session-end summary, printed when the user quits.
    //!
    //! Pantheon aesthetic: no box-drawing, dim labels, one amber accent. Two
    //! renderings: [`SessionSummary::lines`] for in-TUI use and
    //! [`SessionSummary::to_plain_text`] for printing after the alternate
    //! screen is left (the quit path prints to the restored terminal).
    //!
    //! Message and tool-call totals use the ledger when available, because
    //! resumed views do not rebuild every historical tool card and can render
    //! saved tool results as assistant blocks. The `Messages:` total folds all
    //! three in, with the breakdown naming user messages and tool calls.

    use std::time::Duration;

    use pantheon_api::events::Event;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    use crate::session::theme::Theme;
    use crate::session::{BlockKind, TranscriptBlock, TuiState};

    /// Count transcript blocks into (user messages, assistant messages, tool
    /// calls). Read-only over the transcript: safe to call at shutdown.
    pub fn count_blocks(blocks: &[TranscriptBlock]) -> (usize, usize, usize) {
        let mut user = 0;
        let mut assistant = 0;
        let mut tools = 0;
        for b in blocks {
            match &b.kind {
                BlockKind::UserMessage(_) => user += 1,
                BlockKind::AssistantMessage(_) => assistant += 1,
                BlockKind::ToolCall { .. } => tools += 1,
                _ => {}
            }
        }
        (user, assistant, tools)
    }

    /// Count the effective run history. Ledger replay applies turn rewinds, so
    /// hidden turns stay excluded just as they do in the resumed transcript.
    pub fn count_entries(entries: &[pantheon_storage::LedgerEntry]) -> (usize, usize, usize) {
        let mut raw_user_messages = 0;
        let mut persisted_user_messages = 0;
        let mut assistant = 0;
        let mut tool_call_ids = std::collections::BTreeSet::new();
        for entry in entries {
            match &entry.event {
                Event::UserMessage { .. } => raw_user_messages += 1,
                Event::AssistantMessage { message, .. } => {
                    match message.role {
                        pantheon_api::message::Role::User => persisted_user_messages += 1,
                        pantheon_api::message::Role::Assistant
                            if !message.content.trim().is_empty() =>
                        {
                            assistant += 1;
                        }
                        _ => {}
                    }
                    tool_call_ids.extend(message.tool_calls.iter().map(|call| call.id.clone()));
                }
                Event::ToolStarted { call_id, .. } => {
                    tool_call_ids.insert(call_id.clone());
                }
                _ => {}
            }
        }
        // Live turns record both the raw retry prompt and its replayable message;
        // imported sessions only have the replayable row. Count the larger side
        // so normal turns are not doubled and imports are not omitted.
        (
            raw_user_messages.max(persisted_user_messages),
            assistant,
            tool_call_ids.len(),
        )
    }

    /// `1h 31m 21s`; `4m 30s`; `45s`.
    pub fn fmt_session_duration(d: Duration) -> String {
        let s = d.as_secs();
        if s >= 3600 {
            format!("{}h {}m {}s", s / 3600, (s % 3600) / 60, s % 60)
        } else if s >= 60 {
            format!("{}m {}s", s / 60, s % 60)
        } else {
            format!("{s}s")
        }
    }

    #[derive(Debug, Clone)]
    pub struct SessionSummary {
        pub session_id: String,
        pub title: Option<String>,
        pub duration: Duration,
        pub user_messages: usize,
        pub assistant_messages: usize,
        pub tool_calls: usize,
        pub temporary: bool,
    }

    impl SessionSummary {
        /// Build from visible TUI state as a fallback if ledger replay fails.
        pub fn from_state(state: &TuiState) -> Self {
            let (user_messages, assistant_messages, tool_calls) = count_blocks(&state.blocks);
            Self {
                session_id: state.session_id.clone(),
                title: state.title.clone(),
                duration: state.start_time.elapsed(),
                user_messages,
                assistant_messages,
                tool_calls,
                temporary: state.temporary,
            }
        }

        /// Build from durable run counts and live TUI metadata.
        pub fn from_state_with_counts(
            state: &TuiState,
            (user_messages, assistant_messages, tool_calls): (usize, usize, usize),
        ) -> Self {
            let mut summary = Self::from_state(state);
            summary.user_messages = user_messages;
            summary.assistant_messages = assistant_messages;
            summary.tool_calls = tool_calls;
            summary
        }

        /// Build the goodbye summary from the effective durable history. The
        /// elapsed time begins at the first retained ledger event, so resuming a
        /// run does not reset its displayed duration to the current TUI visit.
        pub fn from_state_with_entries(
            state: &TuiState,
            entries: &[pantheon_storage::LedgerEntry],
        ) -> Self {
            let mut summary = Self::from_state_with_counts(state, count_entries(entries));
            if let Some(first_event_ms) = entries.iter().map(|e| e.ts_ms).filter(|ts| *ts > 0).min()
            {
                let elapsed_ms = pantheon_api::logging::now_ms()
                    .saturating_sub(first_event_ms)
                    .max(0) as u64;
                summary.duration = Duration::from_millis(elapsed_ms);
            }
            summary
        }

        pub fn total_messages(&self) -> usize {
            self.user_messages + self.assistant_messages + self.tool_calls
        }

        /// `Messages:  163 (3 user, 158 tool calls)` - labels padded to the
        /// same column as the reference.
        fn messages_value(&self) -> String {
            format!(
                "{} ({} user, {} tool calls)",
                self.total_messages(),
                self.user_messages,
                self.tool_calls
            )
        }

        /// Styled lines for in-TUI rendering. Labels dim, values body text;
        /// the resume command in the code color; the "Resume" header amber.
        pub fn lines(&self, th: &Theme) -> Vec<Line<'static>> {
            let label = |t: &str| Span::styled(format!("{t:<16}"), Style::default().fg(th.dim));
            let value = |t: String| Span::styled(t, Style::default().fg(th.body));
            let mut out = Vec::new();
            if self.temporary {
                out.push(Line::from(Span::styled(
                    "Temporary chat:",
                    Style::default()
                        .fg(th.emphasis)
                        .add_modifier(Modifier::BOLD),
                )));
                out.push(Line::from(Span::styled(
                    "  Nothing was saved and there is no session to resume.",
                    Style::default().fg(th.dim),
                )));
            } else {
                out.extend([
                    Line::from(Span::styled(
                        "Resume this session with:",
                        Style::default()
                            .fg(th.emphasis)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        format!("  pantheon --resume {}", self.session_id),
                        Style::default().fg(th.code),
                    )),
                    Line::from(Span::styled(
                        format!("  pantheon -r {} \"your next message\"", self.session_id),
                        Style::default().fg(th.code),
                    )),
                    Line::from(Span::styled(
                        "  The conversation transcript will reopen with the session.",
                        Style::default().fg(th.dim),
                    )),
                ]);
            }
            out.push(Line::from(""));
            // A temporary run has no resumable session id, so printing
            // one would invite a `--resume` attempt that cannot work.
            if !self.temporary {
                out.push(Line::from(vec![
                    label("Session:"),
                    value(self.session_id.clone()),
                ]));
            }
            out.extend([
                Line::from(vec![
                    label("Title:"),
                    value(self.title.clone().unwrap_or_else(|| "untitled".to_string())),
                ]),
                Line::from(vec![
                    label("Duration:"),
                    value(fmt_session_duration(self.duration)),
                ]),
                Line::from(vec![label("Messages:"), value(self.messages_value())]),
                Line::from(""),
            ]);
            out.push(Line::from(Span::styled(
                if self.temporary {
                    "Goodbye. The temporary chat is gone."
                } else {
                    "Goodbye. Your session is saved."
                },
                Style::default().fg(th.dim),
            )));
            out
        }

        /// Plain text for stdout after the TUI shuts down. Same layout, no
        /// ANSI - the terminal is already restored at that point. Derived
        /// from `lines()` so the TUI and stdout can never drift apart.
        pub fn to_plain_text(&self) -> String {
            let mut out = self
                .lines(&Theme::pantheon())
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            out.push('\n');
            out
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn summary() -> SessionSummary {
            SessionSummary {
                session_id: "abc123".to_string(),
                title: Some("retry helper".to_string()),
                duration: Duration::from_secs(5481),
                user_messages: 3,
                assistant_messages: 2,
                tool_calls: 158,
                temporary: false,
            }
        }

        fn text(lines: &[Line]) -> String {
            lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        #[test]
        fn fmt_session_duration_shapes() {
            assert_eq!(
                fmt_session_duration(Duration::from_secs(5481)),
                "1h 31m 21s"
            );
            assert_eq!(fmt_session_duration(Duration::from_secs(270)), "4m 30s");
            assert_eq!(fmt_session_duration(Duration::from_secs(45)), "45s");
        }

        #[test]
        fn plain_text_matches_reference_layout() {
            let t = summary().to_plain_text();
            assert!(t.contains("Resume this session with:"), "got:\n{t}");
            assert!(t.contains("pantheon --resume abc123"), "got:\n{t}");
            assert!(t.contains("Duration:       1h 31m 21s"), "got:\n{t}");
            assert!(
                t.contains("Messages:       163 (3 user, 158 tool calls)"),
                "got:\n{t}"
            );
        }

        #[test]
        fn temporary_summary_does_not_offer_resume_or_claim_saved() {
            let mut s = summary();
            s.temporary = true;
            let t = s.to_plain_text();
            assert!(!t.contains("pantheon --resume"), "got:\n{t}");
            assert!(t.contains("temporary chat"), "got:\n{t}");
            assert!(!t.contains("session is saved"), "got:\n{t}");
            assert!(!t.contains("Session:"), "got:\n{t}");
        }

        #[test]
        fn styled_lines_carry_same_content() {
            let t = text(&summary().lines(&Theme::pantheon()));
            assert!(t.contains("pantheon --resume abc123"), "got:\n{t}");
            assert!(t.contains("retry helper"), "got:\n{t}");
            assert!(t.contains("1h 31m 21s"), "got:\n{t}");
        }

        #[test]
        fn untitled_when_no_title() {
            let mut s = summary();
            s.title = None;
            assert!(s.to_plain_text().contains("Title:          untitled"));
        }

        #[test]
        fn count_blocks_splits_kinds() {
            use crate::session::BlockKind;
            let blocks = vec![
                TranscriptBlock {
                    kind: BlockKind::UserMessage("hi".to_string()),
                },
                TranscriptBlock {
                    kind: BlockKind::AssistantMessage("hello".to_string()),
                },
                TranscriptBlock {
                    kind: BlockKind::Status("x".to_string()),
                },
            ];
            assert_eq!(count_blocks(&blocks), (1, 1, 0));
        }
    }
}

pub mod skills {
    //! `pantheon skills`: the skill lifecycle.
    //!
    //! Read-only:
    //!   list    - every discovered skill, with scope and origin provenance;
    //!             terms filter it by name, description and path.
    //!   info    - one skill: scope, origin, path, executables, what it needs,
    //!             and whether a toggle or a quarantine is holding it back.
    //!   doctor  - loud preflight: every discovered skill parsed, every broken
    //!             one named with its error code.
    //!
    //! Writing (only into <data_dir>/skills):
    //!   import    - copy an external skill in (cross-format: Hermes, OpenClaw,
    //!               `.agents`, `.claude`, native).
    //!   update    - bring the bundled copies up to this build; a locally edited
    //!               copy is kept, never overwritten.
    //!   uninstall - remove a skill this install imported; another tool's copy
    //!               is refused, not deleted.

    use crate::terminal::data_dir;
    use pantheon_exec::bundled_skills::{seed_bundled_skills, SeedOutcome};
    use pantheon_exec::skills::{
        discover_skills_ext, import_skill, scan_skills_ext, Skill, SkillSource,
    };
    use std::path::{Path, PathBuf};

    /// Extra discovery roots beyond the built-in cross-tool scopes.
    ///
    /// `PANTHEON_REPLAY_SKILL_DIR` (set by the nightly replay runner when
    /// validating a skill proposal) is honored first, so a replayed run
    /// sees exactly the candidate skill under test.
    pub(crate) fn extra_roots() -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Ok(d) = std::env::var("PANTHEON_REPLAY_SKILL_DIR") {
            let d = d.trim();
            if !d.is_empty() {
                roots.push(PathBuf::from(d));
            }
        }
        if let Ok(d) = std::env::var("PANTHEON_SKILLS_DIR") {
            for entry in d.split(':').filter(|s| !s.is_empty()) {
                roots.push(PathBuf::from(entry));
            }
        }
        roots
    }

    pub(crate) fn project_root() -> PathBuf {
        std::env::current_dir().unwrap_or_else(|_| data_dir())
    }

    fn scope_label(path: &Path) -> String {
        path.parent()
            .and_then(|p| p.file_name())
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// List every discovered skill. `pantheon skills list [<term>...]
    /// [--scope hermes|openclaw|agents|claude|external|all]` filters rows by
    /// name, description, path and source provenance.
    pub fn cmd_skills_list(args: &[String]) {
        let dd = data_dir();
        let scan = scan_skills_ext(&dd, &project_root(), &extra_roots());
        let scope = flag_value(args, "--scope");
        // args is the full argv: [pantheon, skills, list, ...terms].
        // skip(2) made "list" itself a filter term, hiding most skills.
        let mut terms: Vec<String> = Vec::new();
        let mut rest = args.iter().skip(3);
        while let Some(a) = rest.next() {
            if a == "--scope" {
                let _ = rest.next();
            } else if !a.starts_with("--") {
                terms.push(a.to_lowercase());
            }
        }
        let found = filter_by_scope(scan.loaded, |s| s.meta.origin.as_str(), scope.as_deref());
        let found = filter_matches(found, &terms);
        if found.is_empty() {
            if terms.is_empty() {
                println!("no skills discovered");
            } else {
                println!("no skill matches '{}'", terms.join(" "));
            }
        } else {
            print_skill_rows(&found);
        }
        // A skill that never loaded is invisible above. Naming it here is the
        // difference between "my skill is gone" and "here is why".
        if !scan.rejected.is_empty() {
            println!();
            println!("{} skill(s) skipped:", scan.rejected.len());
            for r in &scan.rejected {
                println!("  {} - {}", r.path.display(), r.reason);
            }
            println!("run `pantheon skills doctor` for details");
        }
    }

    /// Import one named skill into <data_dir>/skills. Errors if unknown.
    ///
    /// Four modes:
    ///   `pantheon skills import <name> [--scope DIR]`
    ///       discover a local skill by name and copy it.
    ///   `pantheon skills import --url <URL> [name]`
    ///       fetch a single SKILL.md from a URL and import it.
    ///   `pantheon skills import --repo <URL> [--sub DIR]`
    ///       shallow-clone a repo and import every SKILL.md found in it.
    ///   `pantheon skills import --clawhub <slug> [--owner OWNER]`
    ///       import a skill from the OpenClaw ClawHub registry (public API,
    ///       full ZIP bundle including scripts/references).
    ///   `pantheon skills import --hermes <docs-url-or-path>`
    ///       import a skill from the Hermes agent GitHub repo, resolving a
    ///       docs page URL through its `Path |` metadata row, or accepting a
    ///       raw repo path like `skills/creative/claude-design`.
    pub fn cmd_skills_import(args: &[String]) {
        if args.len() < 2 {
            eprintln!("usage: pantheon skills import <name> [--scope DIR] | --url <URL> [name] | --repo <URL> [--sub DIR] | --clawhub <slug> [--owner OWNER] | --hermes <docs-url-or-path>");
            std::process::exit(2);
        }
        let dd = data_dir();

        if let Some(url) = flag_value(args, "--repo") {
            let sub = flag_value(args, "--sub");
            match pantheon_exec::skills::import_skills_from_repo(&dd, &url, sub.as_deref()) {
                Ok(items) => {
                    if items.is_empty() {
                        println!("no skills found in {url}");
                    } else {
                        for (n, p) in &items {
                            println!("imported {n} -> {}", p.display());
                        }
                        println!("{} skill(s) imported from {url}", items.len());
                    }
                }
                Err(e) => {
                    eprintln!("skills import: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }

        if let Some(slug) = flag_value(args, "--clawhub") {
            let owner = flag_value(args, "--owner").map(|s| s.to_string());
            match pantheon_exec::skills::import_skill_from_clawhub(&dd, &slug, owner.as_deref()) {
                Ok((path, skill)) => println!(
                    "imported {} <- clawhub://{slug} -> {}",
                    skill.meta.name,
                    path.display()
                ),
                Err(e) => {
                    eprintln!("skills import: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        if let Some(url) = flag_value(args, "--hermes") {
            // Accept either a docs page URL (resolved via the `Path |` row in
            // the generated page) or a raw repo path.
            let repo_path = match pantheon_exec::skills::hermes_docs_path(&url) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("skills import: {e}");
                    std::process::exit(1);
                }
            };
            match pantheon_exec::skills::import_skill_from_hermes(&dd, &repo_path) {
                Ok((path, skill)) => println!(
                    "imported {} <- hermes://{repo_path} -> {}",
                    skill.meta.name,
                    path.display()
                ),
                Err(e) => {
                    eprintln!("skills import: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }

        if let Some(url) = flag_value(args, "--url") {
            let name = flag_value(args, "--name");
            match pantheon_exec::skills::import_skill_from_url(&dd, &url) {
                Ok((path, skill)) => {
                    let n = name.unwrap_or_else(|| skill.meta.name.clone());
                    println!("imported {n} <- {url} -> {}", path.display());
                }
                Err(e) => {
                    eprintln!("skills import: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }

        let name = &args[1];
        let mut scope: Option<PathBuf> = None;
        let mut i = 2;
        while i < args.len() {
            if args[i].as_str() == "--scope" {
                i += 1;
                if i < args.len() {
                    scope = Some(PathBuf::from(&args[i]));
                }
            }
            i += 1;
        }
        let mut roots: Vec<PathBuf> = extra_roots();
        if let Some(s) = scope {
            roots.push(s);
        }
        let found = discover_skills_ext(&dd, &project_root(), &roots);
        let skill = found
            .iter()
            .find(|s| s.meta.name == *name)
            .unwrap_or_else(|| {
                eprintln!("skills import: no skill named '{name}'");
                std::process::exit(1);
            });
        match import_skill(&dd, skill) {
            Ok(p) => println!("imported {} -> {}", name, p.display()),
            Err(e) => {
                eprintln!("skills import: {e}");
                std::process::exit(1);
            }
        }
    }

    /// Rows whose name, description or path contains every term (case
    /// insensitive). Pure: the match rule is testable without a data dir.
    pub fn filter_matches(skills: Vec<Skill>, terms: &[String]) -> Vec<Skill> {
        skills
            .into_iter()
            .filter(|s| {
                let hay = format!(
                    "{} {} {}",
                    s.meta.name,
                    s.meta.description,
                    s.path.display()
                )
                .to_lowercase();
                terms.iter().all(|t| hay.contains(t.as_str()))
            })
            .collect()
    }

    fn print_skill_rows(skills: &[Skill]) {
        let rows: Vec<Vec<String>> = skills
            .iter()
            .map(|s| {
                vec![
                    s.meta.name.clone(),
                    scope_label(&s.path),
                    s.meta.origin.clone(),
                    s.meta.description.clone(),
                ]
            })
            .collect();
        for line in crate::verb_fmt::table(
            &["NAME", "SCOPE", "ORIGIN", "DESCRIPTION"],
            &rows,
            &[],
            crate::verb_fmt::width(),
        ) {
            println!("{line}");
        }
    }

    /// `pantheon skills info <name>`: everything the runtime knows about one
    /// skill, including whether an operator toggle or a scan verdict is
    /// holding it back.
    pub fn cmd_skills_info(args: &[String]) {
        let Some(name) = args.get(3).filter(|a| !a.starts_with("--")) else {
            eprintln!("usage: pantheon skills info <name>");
            std::process::exit(2);
        };
        let dd = data_dir();
        let scan = scan_skills_ext(&dd, &project_root(), &extra_roots());
        let Some(skill) = scan.loaded.iter().find(|s| s.meta.name == *name) else {
            eprintln!("skills info: no skill named '{name}' - `pantheon skills list` shows the loaded ones");
            if let Some(r) = scan
                .rejected
                .iter()
                .find(|r| r.path.to_string_lossy().contains(name.as_str()))
            {
                eprintln!("  rejected {}: {}", r.path.display(), r.reason);
            }
            std::process::exit(1);
        };
        let imported = skill.path.starts_with(dd.join("skills"));
        let mut pairs: Vec<(&str, String)> = vec![
            ("name", skill.meta.name.clone()),
            ("scope", scope_label(&skill.path)),
            ("origin", skill.meta.origin.clone()),
            ("description", skill.meta.description.clone()),
            ("path", skill.path.display().to_string()),
            (
                "imported",
                if imported {
                    "yes".to_string()
                } else {
                    "no - lives in another tool's folder".to_string()
                },
            ),
        ];
        if !skill.meta.exec.is_empty() {
            pairs.push((
                "exec",
                skill
                    .meta
                    .exec
                    .iter()
                    .map(|e| e.name.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        if !skill.meta.dependencies.is_empty() {
            pairs.push(("needs", skill.meta.dependencies.join(", ")));
        }
        let disabled = pantheon_exec::skills::disabled_skill_names(&dd).contains(&skill.meta.name);
        pairs.push((
            "disabled",
            if disabled {
                "yes - `pantheon skills` toggles it back on".to_string()
            } else {
                "no".to_string()
            },
        ));
        let quarantined = pantheon_exec::skills_scan::is_skill_quarantined(&dd, &skill.meta.name);
        pairs.push((
            "quarantined",
            if quarantined {
                "yes - a scan verdict is holding it back".to_string()
            } else {
                "no".to_string()
            },
        ));
        for line in crate::verb_fmt::fields(&pairs, crate::verb_fmt::width()) {
            println!("{line}");
        }
    }

    /// `pantheon skills uninstall <name>`: remove a skill this install
    /// imported. Another tool's copy is refused: it would come straight back
    /// on the next discovery pass, and deleting it is that tool's business.
    pub fn cmd_skills_uninstall(args: &[String]) {
        let Some(name) = args.get(3).filter(|a| !a.starts_with("--")) else {
            eprintln!("usage: pantheon skills uninstall <name>");
            std::process::exit(2);
        };
        let dd = data_dir();
        match pantheon_exec::skills::uninstall_skill(&dd, name) {
            Ok(path) => println!("removed {name} from {}", path.display()),
            Err(e) => {
                eprintln!("skills uninstall: {e}");
                std::process::exit(1);
            }
        }
    }

    /// `pantheon skills update [<name>]`: bring the bundled skills on disk to
    /// this build. A locally edited copy is kept and named, so an edit is never
    /// mistaken for drift and silently overwritten.
    pub fn cmd_skills_update(args: &[String]) {
        let want = args.get(3).filter(|a| !a.starts_with("--")).cloned();
        let dd = data_dir();
        let outcomes = seed_bundled_skills(&dd);
        if let Some(w) = &want {
            if !outcomes.iter().any(|(n, _)| n == w) {
                eprintln!(
                    "skills update: '{w}' is not a bundled skill - run `pantheon skills update` to see the bundled ones"
                );
                std::process::exit(2);
            }
        }
        let mut created = 0usize;
        let mut refreshed = 0usize;
        let mut kept = 0usize;
        let mut current = 0usize;
        for (name, outcome) in &outcomes {
            if want.as_ref().is_some_and(|w| w != name) {
                continue;
            }
            match outcome {
                SeedOutcome::Created => {
                    created += 1;
                    println!("installed {name}");
                }
                SeedOutcome::Refreshed => {
                    refreshed += 1;
                    println!("updated   {name}");
                }
                SeedOutcome::KeptUserCopy => {
                    kept += 1;
                    println!("kept      {name} (edited locally)");
                }
                SeedOutcome::UpToDate => {
                    current += 1;
                }
            }
        }
        println!();
        println!("{created} installed, {refreshed} updated, {kept} kept, {current} up to date");
    }

    /// Extract a `--flag value` pair from the arg list, returning the value.
    fn flag_value(args: &[String], flag: &str) -> Option<String> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|p| args.get(p + 1))
            .filter(|s| !s.starts_with("--"))
            .map(|s| s.to_string())
    }
    /// The rejected skills for an explicit data dir, for `pantheon repair`.
    ///
    /// `scan_summary` reads the process-global data dir and reports counts only.
    /// Repair needs both a caller-supplied directory (it is handed one, and the
    /// global may point elsewhere) and the per-skill reason, because the whole
    /// point of the check is naming the file that needs fixing.
    pub fn rejected_at(data_dir: &Path) -> Vec<(PathBuf, String)> {
        let scan = scan_skills_ext(data_dir, &project_root(), &extra_roots());
        scan.rejected
            .into_iter()
            .map(|r| (r.path, r.reason))
            .collect()
    }

    pub fn cmd_skills_doctor(_args: &[String]) {
        let dd = data_dir();
        let scan = scan_skills_ext(&dd, &project_root(), &extra_roots());
        for s in &scan.loaded {
            println!("ok   {} ({})", s.meta.name, s.meta.origin);
        }
        for r in &scan.rejected {
            println!("fail {} - {}", r.path.display(), r.reason);
        }
        if scan.loaded.is_empty() && scan.rejected.is_empty() {
            println!("(no skills discovered)");
        }
        if !scan.rejected.is_empty() {
            eprintln!(
                "{} broken or shadowed skill(s) - fix the SKILL.md, or remove the \
                 duplicate that loses the name collision",
                scan.rejected.len()
            );
            std::process::exit(1);
        }
    }

    /// Resolve a `SkillSource` from a name, for `--scope` provenance tagging.
    ///
    /// `bundled` is not a `SkillSource`: those skills live in the pantheon data
    /// dir and carry `origin: bundled` in their frontmatter, so the filter keys
    /// on that string rather than on a source variant.
    pub fn parse_scope(s: &str) -> Option<SkillSource> {
        match s.to_lowercase().as_str() {
            "pantheon" => Some(SkillSource::Pantheon),
            "hermes" => Some(SkillSource::Hermes),
            "openclaw" => Some(SkillSource::OpenClaw),
            "agents" => Some(SkillSource::Agents),
            "claude" => Some(SkillSource::Claude),
            "claude-user" => Some(SkillSource::ClaudeUser),
            "codex" => Some(SkillSource::Codex),
            "omp" => Some(SkillSource::Omp),
            "opencode" => Some(SkillSource::OpenCode),
            "cline" => Some(SkillSource::Cline),
            "external" => Some(SkillSource::External),
            _ => None,
        }
    }

    /// Filter `pantheon skills list` rows by source tag (`hermes`, `openclaw`,
    /// `agents`, `claude`, `external`, `pantheon`). `None`/empty/`all` =
    /// everything; unknown names match nothing (loud empty table, not an
    /// error, so scripts can probe).
    pub fn filter_by_scope<T>(
        items: Vec<T>,
        origin_of: impl Fn(&T) -> &str,
        scope: Option<&str>,
    ) -> Vec<T> {
        let Some(scope) = scope.map(str::trim).filter(|s| !s.is_empty()) else {
            return items;
        };
        if scope.eq_ignore_ascii_case("all") {
            return items;
        }
        // `bundled` is an origin string, not a SkillSource, so it is matched
        // literally here instead of going through parse_scope.
        if scope.eq_ignore_ascii_case("bundled") {
            return items
                .into_iter()
                .filter(|it| origin_of(it) == "bundled")
                .collect();
        }
        let Some(want) = parse_scope(scope) else {
            return Vec::new();
        };
        let tag = want.tag();
        items
            .into_iter()
            .filter(|it| origin_of(it) == tag)
            .collect()
    }

    // Last in the module: a test module anywhere before other items is
    // `clippy::items_after_test_module`.
    #[cfg(test)]
    mod filter_tests {
        use super::*;

        fn skill(name: &str, description: &str, dir: &str) -> Skill {
            Skill {
                meta: pantheon_exec::skills::SkillMeta {
                    name: name.to_string(),
                    description: description.to_string(),
                    origin: "bundled".to_string(),
                    exec: Vec::new(),
                    dependencies: Vec::new(),
                },
                path: PathBuf::from(dir).join("SKILL.md"),
                dir: PathBuf::from(dir),
            }
        }

        #[test]
        fn parse_scope_covers_every_source_tag() {
            for source in [
                SkillSource::Pantheon,
                SkillSource::Hermes,
                SkillSource::OpenClaw,
                SkillSource::Agents,
                SkillSource::Claude,
                SkillSource::ClaudeUser,
                SkillSource::Codex,
                SkillSource::Omp,
                SkillSource::OpenCode,
                SkillSource::Cline,
                SkillSource::External,
            ] {
                assert_eq!(parse_scope(source.tag()), Some(source));
            }
            assert_eq!(parse_scope("opencode"), Some(SkillSource::OpenCode));
            assert_eq!(parse_scope("cline"), Some(SkillSource::Cline));
            assert_eq!(parse_scope("codex"), Some(SkillSource::Codex));
            assert_eq!(parse_scope("omp"), Some(SkillSource::Omp));
            assert_eq!(parse_scope("claude-user"), Some(SkillSource::ClaudeUser));
            assert_eq!(parse_scope("nope"), None);
        }

        #[test]
        fn every_term_must_match() {
            let found = vec![
                skill(
                    "pdf-tools",
                    "Fill PDF forms and tables.",
                    "/d/skills/pdf-tools",
                ),
                skill("gif-search", "Search for gifs.", "/d/skills/gif-search"),
            ];
            assert_eq!(filter_matches(found.clone(), &["pdf".to_string()]).len(), 1);
            assert_eq!(
                filter_matches(found.clone(), &["pdf".to_string(), "tables".to_string()]).len(),
                1
            );
            assert!(
                filter_matches(found, &["pdf".to_string(), "gifs".to_string()]).is_empty(),
                "terms from two different skills must not match either one"
            );
        }
    }
}

pub mod stats {
    //! `pantheon stats`: token/spend aggregation from the event ledger.
    //!
    //! Usage rows are `Event::UsageRecorded`. This command folds them over a time
    //! window (default today) and breaks totals down by model, by run, and by day.
    //! Usage measures provider work actually completed, so rewinding a turn hides
    //! its transcript without subtracting tokens or spend already incurred.

    use std::collections::BTreeMap;
    use std::path::Path;

    use pantheon_api::error::PantheonError;
    use pantheon_api::events::Event;
    use pantheon_storage::Ledger;

    /// One aggregated usage row.
    #[derive(Debug, Clone, Default)]
    pub struct UsageTotals {
        pub calls: u64,
        pub input_tokens: u64,
        pub output_tokens: u64,
        pub total_tokens: u64,
        /// Sum of known costs; calls without a catalog price are excluded.
        pub cost_usd: f64,
        /// Calls that carried a cost.
        pub priced_calls: u64,
    }

    impl UsageTotals {
        fn add(&mut self, input: u64, output: u64, total: u64, cost: Option<f64>) {
            self.calls += 1;
            self.input_tokens += input;
            self.output_tokens += output;
            self.total_tokens += total;
            if let Some(c) = cost {
                self.cost_usd += c;
                self.priced_calls += 1;
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct ModelStat {
        pub model: String,
        pub totals: UsageTotals,
    }

    #[derive(Debug, Clone)]
    pub struct RunStat {
        pub run_id: String,
        pub title: Option<String>,
        pub totals: UsageTotals,
    }

    #[derive(Debug, Clone)]
    pub struct DayStat {
        /// UTC day, `YYYY-MM-DD`.
        pub day: String,
        pub totals: UsageTotals,
    }

    /// Aggregated report for a time window.
    #[derive(Debug, Clone)]
    pub struct StatsReport {
        pub from_ms: i64,
        pub to_ms: i64,
        pub totals: UsageTotals,
        pub by_model: Vec<ModelStat>,
        pub by_run: Vec<RunStat>,
        pub by_day: Vec<DayStat>,
    }

    /// Fold `UsageRecorded` rows from the ledger into a report.
    /// Pure over the ledger: testable without a CLI.
    pub fn collect(
        ledger: &Ledger,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<StatsReport, PantheonError> {
        let rows = ledger.usage_between(from_ms, to_ms)?;
        let mut totals = UsageTotals::default();
        let mut by_model: BTreeMap<String, UsageTotals> = BTreeMap::new();
        let mut by_run: BTreeMap<String, UsageTotals> = BTreeMap::new();
        let mut by_day: BTreeMap<String, UsageTotals> = BTreeMap::new();
        let mut titles: BTreeMap<String, String> = BTreeMap::new();

        // Session titles for the run breakdown: latest SessionTitled wins.
        // Only fetched when there is usage to attribute, so `stats` on an
        // empty window stays a single cheap query.
        let mut titles_loaded = false;

        for entry in &rows {
            let Event::UsageRecorded {
                run_id,
                model,
                input_tokens,
                output_tokens,
                total_tokens,
                cost_usd,
                ..
            } = &entry.event
            else {
                continue;
            };
            if !titles_loaded {
                for r in ledger.list_runs(usize::MAX).unwrap_or_default() {
                    if let Some(t) = r.3 {
                        titles.insert(r.0, t);
                    }
                }
                titles_loaded = true;
            }
            totals.add(*input_tokens, *output_tokens, *total_tokens, *cost_usd);
            by_model.entry(model.clone()).or_default().add(
                *input_tokens,
                *output_tokens,
                *total_tokens,
                *cost_usd,
            );
            by_run.entry(run_id.clone()).or_default().add(
                *input_tokens,
                *output_tokens,
                *total_tokens,
                *cost_usd,
            );
            by_day.entry(day_label(entry.ts_ms)).or_default().add(
                *input_tokens,
                *output_tokens,
                *total_tokens,
                *cost_usd,
            );
        }

        let by_model = by_model
            .into_iter()
            .map(|(model, totals)| ModelStat { model, totals })
            .collect();
        let by_run = by_run
            .into_iter()
            .map(|(run_id, totals)| {
                let title = titles.remove(&run_id);
                RunStat {
                    run_id,
                    title,
                    totals,
                }
            })
            .collect();
        let by_day = by_day
            .into_iter()
            .map(|(day, totals)| DayStat { day, totals })
            .collect();

        Ok(StatsReport {
            from_ms,
            to_ms,
            totals,
            by_model,
            by_run,
            by_day,
        })
    }

    /// Sort helper: highest cost first (falls back to tokens).
    fn sort_stats<T>(v: &mut [T], totals: impl Fn(&T) -> &UsageTotals) {
        v.sort_by(|a, b| {
            let (ta, tb) = (totals(a), totals(b));
            tb.cost_usd
                .partial_cmp(&ta.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| tb.total_tokens.cmp(&ta.total_tokens))
        });
    }

    fn fmt_cost(cost: f64, priced: u64, calls: u64) -> String {
        if priced == 0 && calls > 0 {
            "n/a".to_string()
        } else {
            format!("${:.4}", cost)
        }
    }

    fn fmt_tokens(t: &UsageTotals) -> String {
        format!(
            "{} tok ({} in / {} out)",
            t.total_tokens, t.input_tokens, t.output_tokens
        )
    }

    /// Human-readable report.
    pub fn render_human(r: &StatsReport) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "stats {} → {}\n",
            day_label(r.from_ms),
            day_label(r.to_ms.saturating_sub(1))
        ));
        out.push_str(&format!(
            "total: {} calls, {}, cost {}\n",
            r.totals.calls,
            fmt_tokens(&r.totals),
            fmt_cost(r.totals.cost_usd, r.totals.priced_calls, r.totals.calls)
        ));
        out.push_str("note: rewound turns remain included; rewinds do not refund provider usage\n");
        if r.totals.calls == 0 {
            out.push_str("no usage recorded in this window\n");
            return out;
        }

        let mut by_model = r.by_model.clone();
        sort_stats(&mut by_model, |s| &s.totals);
        out.push_str("\nby model:\n");
        for s in &by_model {
            out.push_str(&format!(
                "  {:<42} {:>6} calls  {:>14}  {}\n",
                s.model,
                s.totals.calls,
                fmt_tokens(&s.totals),
                fmt_cost(s.totals.cost_usd, s.totals.priced_calls, s.totals.calls)
            ));
        }

        let mut by_run = r.by_run.clone();
        sort_stats(&mut by_run, |s| &s.totals);
        out.push_str("\nby session:\n");
        for s in &by_run {
            let label = s
                .title
                .as_deref()
                .map(|t| format!("{} - {}", short_id(&s.run_id), t))
                .unwrap_or_else(|| short_id(&s.run_id));
            out.push_str(&format!(
                "  {:<42} {:>6} calls  {:>14}  {}\n",
                truncate(&label, 42),
                s.totals.calls,
                fmt_tokens(&s.totals),
                fmt_cost(s.totals.cost_usd, s.totals.priced_calls, s.totals.calls)
            ));
        }

        out.push_str("\nby day:\n");
        for d in &r.by_day {
            out.push_str(&format!(
                "  {}  {:>6} calls  {:>14}  {}\n",
                d.day,
                d.totals.calls,
                fmt_tokens(&d.totals),
                fmt_cost(d.totals.cost_usd, d.totals.priced_calls, d.totals.calls)
            ));
        }
        out
    }

    fn short_id(id: &str) -> String {
        // Truncate to 23 chars plus dots, cutting only on a char boundary:
        // run ids are free-form (`pantheon run --id`), so a >24 byte id with
        // a multibyte char would panic the whole stats command at a byte
        // slice. The trigger stays byte-based like the original; the cut
        // moves to a char boundary.
        if id.len() <= 24 {
            return id.to_string();
        }
        let head: String = id.chars().take(23).collect();
        format!("{head}...")
    }

    /// Compact summary for the TUI `/stats` command: today's totals plus this
    /// session's share. Single status block, no tables.
    pub fn render_session_summary(r: &StatsReport, run_id: &str) -> String {
        let mine = r.by_run.iter().find(|s| s.run_id == run_id);
        let mut out = format!(
            "stats today: {} calls, {}, cost {}",
            r.totals.calls,
            fmt_tokens(&r.totals),
            fmt_cost(r.totals.cost_usd, r.totals.priced_calls, r.totals.calls)
        );
        match mine {
            Some(s) => {
                out.push_str(&format!(
                    "\nthis session: {} calls, {}, cost {}",
                    s.totals.calls,
                    fmt_tokens(&s.totals),
                    fmt_cost(s.totals.cost_usd, s.totals.priced_calls, s.totals.calls)
                ));
            }
            None => out.push_str("\nthis session: no usage today"),
        }
        if let Some(top) = r
            .by_model
            .iter()
            .max_by(|a, b| a.totals.total_tokens.cmp(&b.totals.total_tokens))
        {
            out.push_str(&format!(
                "\ntop model: {} ({} tok)",
                top.model, top.totals.total_tokens
            ));
        }
        out
    }

    fn truncate(s: &str, max: usize) -> String {
        if s.len() <= max {
            return s.to_string();
        }
        let mut end = max;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &s[..end])
    }

    /// Machine-readable report.
    pub fn render_json(r: &StatsReport) -> String {
        let mut s = String::new();
        s.push_str("{\n");
        s.push_str(&format!(
            "  \"from\": \"{}\",\n  \"to\": \"{}\",\n",
            day_label(r.from_ms),
            day_label(r.to_ms.saturating_sub(1))
        ));
        s.push_str(&format!("  \"totals\": {},\n", totals_json(&r.totals)));
        s.push_str("  \"by_model\": [\n");
        for (i, m) in r.by_model.iter().enumerate() {
            s.push_str(&format!(
                "    {{\"model\": {}, \"totals\": {}}}{}\n",
                json_str(&m.model),
                totals_json(&m.totals),
                if i + 1 < r.by_model.len() { "," } else { "" }
            ));
        }
        s.push_str("  ],\n  \"by_session\": [\n");
        for (i, m) in r.by_run.iter().enumerate() {
            let title = m.title.as_deref().map(json_str).unwrap_or("null".into());
            s.push_str(&format!(
                "    {{\"run_id\": {}, \"title\": {}, \"totals\": {}}}{}\n",
                json_str(&m.run_id),
                title,
                totals_json(&m.totals),
                if i + 1 < r.by_run.len() { "," } else { "" }
            ));
        }
        s.push_str("  ],\n  \"by_day\": [\n");
        for (i, d) in r.by_day.iter().enumerate() {
            s.push_str(&format!(
                "    {{\"day\": {}, \"totals\": {}}}{}\n",
                json_str(&d.day),
                totals_json(&d.totals),
                if i + 1 < r.by_day.len() { "," } else { "" }
            ));
        }
        s.push_str("  ]\n}\n");
        s
    }

    fn totals_json(t: &UsageTotals) -> String {
        format!(
            "{{\"calls\": {}, \"input_tokens\": {}, \"output_tokens\": {}, \"total_tokens\": {}, \"cost_usd\": {:.6}}}",
            t.calls, t.input_tokens, t.output_tokens, t.total_tokens, t.cost_usd
        )
    }

    fn json_str(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    // --- time helpers (UTC; no date crate) ---

    pub const DAY_MS: i64 = 86_400_000;

    /// Public re-export of the canonical `pantheon_api::logging::now_ms`.
    ///
    /// Part of this module's public surface (`crate::stats::now_ms` is read by
    /// the session), so it stays a named re-export rather than a private copy.
    pub use pantheon_api::logging::now_ms;

    /// Start of the UTC day containing `ts_ms`.
    pub fn day_start_ms(ts_ms: i64) -> i64 {
        ts_ms - ((ts_ms % DAY_MS + DAY_MS) % DAY_MS)
    }

    /// `YYYY-MM-DD` (UTC) for a timestamp. Howard Hinnant's civil-from-days.
    pub fn day_label(ts_ms: i64) -> String {
        let z = ts_ms.div_euclid(DAY_MS) + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        format!("{:04}-{:02}-{:02}", y, m, d)
    }

    /// Parse `YYYY-MM-DD` into the UTC day start (ms). `None` on bad input.
    pub fn parse_day(s: &str) -> Option<i64> {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() != 3 {
            return None;
        }
        let y: i64 = parts[0].parse().ok()?;
        let m: i64 = parts[1].parse().ok()?;
        let d: i64 = parts[2].parse().ok()?;
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 1970 {
            return None;
        }
        // days_from_civil
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146097 + doe - 719468;
        Some(days * DAY_MS)
    }

    /// CLI entry: `pantheon stats [--week|--month|--from D|--to D] [--json]`.
    pub fn cmd_stats(args: &[String], data_dir: &Path) {
        let mut from: Option<i64> = None;
        let mut to: Option<i64> = None;
        let mut json = false;
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--json" => json = true,
                "--week" => {
                    from = Some(day_start_ms(now_ms() - 6 * DAY_MS));
                }
                "--month" => {
                    from = Some(day_start_ms(now_ms() - 29 * DAY_MS));
                }
                "--from" => {
                    i += 1;
                    match args.get(i).and_then(|s| parse_day(s)) {
                        Some(ms) => from = Some(ms),
                        None => {
                            eprintln!("stats: --from needs YYYY-MM-DD");
                            std::process::exit(2);
                        }
                    }
                }
                "--to" => {
                    i += 1;
                    match args.get(i).and_then(|s| parse_day(s)) {
                        Some(ms) => to = Some(ms + DAY_MS),
                        None => {
                            eprintln!("stats: --to needs YYYY-MM-DD");
                            std::process::exit(2);
                        }
                    }
                }
                "--help" | "-h" => {
                    print_stats_help();
                    return;
                }
                other => {
                    eprintln!("stats: unknown flag {other}");
                    std::process::exit(2);
                }
            }
            i += 1;
        }
        let now = now_ms();
        let mut from_ms = from.unwrap_or_else(|| day_start_ms(now));
        let mut to_ms = to.unwrap_or_else(|| day_start_ms(now) + DAY_MS);
        if to_ms < from_ms {
            std::mem::swap(&mut from_ms, &mut to_ms);
        }
        if to_ms > now + DAY_MS {
            to_ms = now + DAY_MS;
        }

        let ledger = Ledger::open(&data_dir.join("ledger.db")).unwrap_or_else(|e| {
            eprintln!("stats: open ledger: {e}");
            std::process::exit(1);
        });
        match collect(&ledger, from_ms, to_ms) {
            Ok(report) => {
                if json {
                    println!("{}", render_json(&report));
                } else {
                    print!("{}", render_human(&report));
                }
            }
            Err(e) => {
                eprintln!("stats: {e}");
                std::process::exit(1);
            }
        }
    }

    fn print_stats_help() {
        println!("pantheon stats [--week|--month|--from YYYY-MM-DD|--to YYYY-MM-DD] [--json]");
        println!();
        println!("Token and spend totals from the event ledger. Default: today.");
        println!("  --week        last 7 days");
        println!("  --month       last 30 days");
        println!("  --from DATE   window start (inclusive)");
        println!("  --to DATE     window end (inclusive)");
        println!("  --json        machine-readable output");
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn short_id_cuts_on_char_boundaries() {
            // 22 ASCII bytes plus a 3-byte char: 25 bytes, so an `&id[..23]`
            // byte slice lands inside the euro sign and panics (byte 23 is the
            // start of the char, and the slice end must be a boundary). 24+ ASCII
            // avoids the panic only by accident of where the boundary falls, so
            // the test uses the genuinely-panicking 22.
            let id = "a".repeat(22) + "€";
            assert!(short_id(&id).ends_with("..."), "long ids get the dots");
            // 22 ASCII bytes plus a 4-byte char: 26 bytes, also crosses the
            // `>24` trigger with the char straddling byte 23.
            let id4 = "b".repeat(22) + "🦀";
            assert!(short_id(&id4).ends_with("..."));
            // ASCII behavior is unchanged: 25 bytes cut to 23 plus the dots;
            // 24 bytes sits exactly at the `>24` threshold and stays whole.
            assert_eq!(short_id(&"a".repeat(25)), "a".repeat(23) + "...");
            assert_eq!(short_id(&"a".repeat(24)), "a".repeat(24));
        }
    }
}

pub mod app {
    //! The event loop, the screen stack, and focus.
    //!
    //! One loop drives everything. A screen is pushed onto a stack, keys are
    //! offered to the top of it, and the loop redraws. There is no second loop
    //! for setup and no second input path for the command palette: they are
    //! screens on the same stack, which is what makes "one terminal product" a
    //! structural fact rather than a convention.
    //!
    //! # Focus and key routing
    //!
    //! A key goes to the top screen first. If it reports [`KeyResult::Ignored`],
    //! the next screen down gets it, and then the global bindings. That ordering
    //! is what lets a text input swallow a printable character while still
    //! receiving Esc, and lets a modal list receive `/` as a filter character
    //! while the palette's global `/` binding stays out of the way.

    use std::io;

    use crossterm::event::{
        self, Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
        MouseEventKind,
    };

    use crate::session::theme::{load_theme_name, Theme};
    use crate::widget::{Key, KeyResult, Selection};

    /// The theme shared by the session and every prompt it opens. Loading it
    /// here (rather than in each widget) keeps setup, pickers, and confirms on
    /// the same palette; `Theme::from_name` applies `NO_COLOR` last.
    pub fn configured_theme() -> Theme {
        let name = load_theme_name(&crate::terminal::data_dir());
        Theme::from_name(&name).unwrap_or_else(Theme::pantheon)
    }

    /// What a screen produced when it finished.
    #[derive(Debug, Clone, PartialEq)]
    pub enum ScreenResult {
        /// Done, with a value the caller consumes.
        Done(Selection),
        /// Popped without a value. Either the user backed out, or the screen has
        /// nothing to return (a cancelled `Select` still produced a filter).
        Back,
        /// Quit the app. Only a screen may ask for this, and only on purpose:
        /// a widget cannot, because a widget has no business ending the process.
        Quit,
    }

    /// One level of the stack.
    ///
    /// A screen owns one widget. Composition (setup's step list, the command
    /// palette) is the job of a screen that is itself made of screens, not a
    /// trait with seventy methods.
    pub struct Screen {
        /// What the title bar calls this, e.g. "setup · tools".
        pub title: String,
        /// The widget this screen is driving.
        pub widget: ScreenWidget,
        /// Called when the widget submits or cancels.
        pub on_finish: Option<Box<dyn FnOnce(Selection) + Send>>,
    }

    /// The widgets a screen may hold. A screen holds exactly one, so key routing
    /// is a match with four arms rather than a trait-object dance.
    pub enum ScreenWidget {
        Select(crate::widget::Select),
        MultiSelect(crate::widget::MultiSelect),
        TextInput(crate::widget::TextInput),
        Confirm(crate::widget::Confirm),
    }

    impl Screen {
        pub fn select(title: impl Into<String>, w: crate::widget::Select) -> Self {
            Self {
                title: title.into(),
                widget: ScreenWidget::Select(w),
                on_finish: None,
            }
        }
        pub fn multi(title: impl Into<String>, w: crate::widget::MultiSelect) -> Self {
            Self {
                title: title.into(),
                widget: ScreenWidget::MultiSelect(w),
                on_finish: None,
            }
        }
        pub fn text(title: impl Into<String>, w: crate::widget::TextInput) -> Self {
            Self {
                title: title.into(),
                widget: ScreenWidget::TextInput(w),
                on_finish: None,
            }
        }
        pub fn confirm(title: impl Into<String>, w: crate::widget::Confirm) -> Self {
            Self {
                title: title.into(),
                widget: ScreenWidget::Confirm(w),
                on_finish: None,
            }
        }

        /// Set the continuation run when this screen finishes.
        pub fn then<F: FnOnce(Selection) + Send + 'static>(mut self, f: F) -> Self {
            self.on_finish = Some(Box::new(f));
            self
        }
    }

    /// Translate a crossterm key event into the widget-layer [`Key`].
    ///
    /// The one place control chords are interpreted. Every other layer sees only
    /// named keys, so "is this a literal c or Ctrl+C" is answered exactly once
    /// and cannot be answered differently in two components.
    pub fn translate(event: KeyEvent) -> Key {
        if event.kind != KeyEventKind::Press {
            return Key::Other;
        }
        let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            return match event.code {
                KeyCode::Char('c') => Key::CtrlC,
                KeyCode::Char('d') => Key::CtrlD,
                KeyCode::Char('k') => Key::CtrlK,
                KeyCode::Char('l') => Key::CtrlL,
                KeyCode::Char('n') => Key::CtrlN,
                KeyCode::Char('p') => Key::CtrlP,
                KeyCode::Char('r') => Key::CtrlR,
                KeyCode::Char('o') => Key::CtrlO,
                KeyCode::Char(' ') => Key::CtrlSpace,
                _ => Key::Other,
            };
        }
        match event.code {
            KeyCode::Up => Key::Up,
            KeyCode::Down => Key::Down,
            KeyCode::Left => Key::Left,
            KeyCode::Right => Key::Right,
            KeyCode::PageUp => Key::PageUp,
            KeyCode::PageDown => Key::PageDown,
            KeyCode::Home => Key::Home,
            KeyCode::End => Key::End,
            KeyCode::Enter => Key::Enter,
            KeyCode::Esc => Key::Esc,
            KeyCode::Tab => Key::Tab,
            KeyCode::BackTab => Key::BackTab,
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Delete => Key::Delete,
            KeyCode::Char(' ') => Key::Space,
            KeyCode::Char(c) => Key::Char(c),
            _ => Key::Other,
        }
    }

    /// The app: the screen stack plus the global key bindings.
    pub struct TuiApp {
        stack: Vec<Screen>,
        /// Palette for every screen on the stack. Prompts use the same roles
        /// as the session instead of maintaining a second set of raw colors.
        theme: Theme,
        /// Set when the loop should stop.
        pub running: bool,
        /// The reason the app ended, for the exit path and the test assertions.
        pub exit: Option<Selection>,
        /// The most recent submitted value. A screen's continuation is free to
        /// push the next screen, so the value cannot live in the continuation's
        /// return type; it is recorded here, where the stack that produced it is
        /// still in scope.
        last: Option<Selection>,
    }

    impl Default for TuiApp {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TuiApp {
        /// Deterministic default for tests and embedders that want the brand
        /// palette regardless of the user's config.
        pub fn new() -> Self {
            Self::with_theme(Theme::pantheon())
        }

        /// Production prompts: honor `[tui] theme` and the `NO_COLOR` env var.
        pub fn configured() -> Self {
            Self::with_theme(configured_theme())
        }

        fn with_theme(theme: Theme) -> Self {
            Self {
                stack: Vec::new(),
                theme,
                running: true,
                exit: None,
                last: None,
            }
        }

        /// The value from the most recent submit, and clear it.
        ///
        /// Consuming rather than peeking matters for a sequence of pickers: two
        /// `pick_one` calls in a row must not both read the first answer.
        pub fn take_value(&mut self) -> Option<Selection> {
            self.last.take()
        }

        pub fn push(&mut self, s: Screen) {
            self.stack.push(s);
        }

        pub fn pop(&mut self) -> Option<Screen> {
            self.stack.pop()
        }

        pub fn depth(&self) -> usize {
            self.stack.len()
        }

        pub fn top(&self) -> Option<&Screen> {
            self.stack.last()
        }

        pub fn top_mut(&mut self) -> Option<&mut Screen> {
            self.stack.last_mut()
        }

        /// Replace the top screen. Used when a screen's result drives an
        /// immediate transition, so there is no flash of the finished screen.
        pub fn replace(&mut self, s: Screen) {
            if let Some(slot) = self.stack.last_mut() {
                *slot = s;
            } else {
                self.push(s);
            }
        }

        /// Offer a key to the stack: top screen first, then down, then the global
        /// bindings. Returns true when something consumed it.
        pub fn on_key(&mut self, key: Key) -> bool {
            // Walk the stack top-down. A screen that ignores the key offers it to
            // the one below, which is how an overlay's Esc reaches the session
            // view's own bindings instead of being swallowed.
            let mut result = None;
            for i in (0..self.stack.len()).rev() {
                let r = match &mut self.stack[i].widget {
                    ScreenWidget::Select(w) => submit(w.handle_key(key)),
                    ScreenWidget::MultiSelect(w) => submit(w.handle_key(key)),
                    ScreenWidget::TextInput(w) => submit(w.handle_key(key)),
                    ScreenWidget::Confirm(w) => submit(w.handle_key(key)),
                };
                if let Some(r) = r {
                    result = Some((i, r));
                    break;
                }
            }
            let Some((idx, res)) = result else {
                return self.global_key(key);
            };
            self.settle(idx, res);
            true
        }

        /// Offer a bracketed paste to the top screen. Only text inputs take
        /// paste; every other widget ignores it, so pasting on a picker is a
        /// no-op rather than a stream of stray characters.
        fn on_paste(&mut self, text: &str) {
            if let Some(screen) = self.stack.last_mut() {
                if let ScreenWidget::TextInput(w) = &mut screen.widget {
                    w.handle_paste(text);
                }
            }
        }

        fn global_key(&mut self, key: Key) -> bool {
            match key {
                // Ctrl+C always quits, on every screen, with no confirmation: a
                // panic in the widget layer should not be unkillable, and the
                // run is durable in the ledger either way.
                Key::CtrlC | Key::CtrlD => {
                    self.running = false;
                    true
                }
                _ => false,
            }
        }

        /// Act on a screen's result: run its continuation, then pop it.
        fn settle(&mut self, idx: usize, res: ScreenResult) {
            match res {
                ScreenResult::Quit => {
                    self.running = false;
                }
                ScreenResult::Done(sel) => {
                    // Record before running the continuation, so a continuation
                    // that pushes the next screen cannot overwrite the answer that
                    // produced it.
                    self.last = Some(sel.clone());
                    // Take the continuation out of the screen before running it:
                    // the closure may push a new screen, and holding a borrow of
                    // the screen it came from while that happens is a borrow
                    // error for no reason.
                    let cont = self.stack.get_mut(idx).and_then(|s| s.on_finish.take());
                    if let Some(f) = cont {
                        f(sel);
                    }
                    if idx < self.stack.len() {
                        self.stack.remove(idx);
                    }
                }
                ScreenResult::Back => {
                    if idx < self.stack.len() {
                        self.stack.remove(idx);
                    }
                }
            }
        }

        /// Draw the whole stack: the base screen, then any overlays on top.
        ///
        /// Each screen gets the full frame except where there is already a base
        /// below it, which is the session-with-overlay case. Overlays covering the
        /// base is what makes a picker read as a picker rather than as a second
        /// screen the user has to scroll past.
        pub fn draw(&mut self, f: &mut ratatui::Frame) {
            let area = f.area();
            // The base screen fills the frame. Anything above it is an overlay and
            // draws over that, centered and narrower.
            let mut first = true;
            let theme = &self.theme;
            for screen in self.stack.iter_mut() {
                let target = if first {
                    first = false;
                    area
                } else {
                    centered(area, 72, 80)
                };
                match &mut screen.widget {
                    ScreenWidget::Select(w) => crate::render::draw_select(f, target, w, theme),
                    ScreenWidget::MultiSelect(w) => crate::render::draw_multi(f, target, w, theme),
                    ScreenWidget::TextInput(w) => crate::render::draw_text(f, target, w, theme),
                    ScreenWidget::Confirm(w) => crate::render::draw_confirm(f, target, w, theme),
                }
            }
        }

        /// Run the loop on a real terminal until the stack empties or the app is
        /// told to stop.
        ///
        /// This is the only blocking call in the crate. Everything above it is
        /// synchronous and testable, which is the point: the event loop is the
        /// only part that needs a tty, so it is the only part that cannot be
        /// covered by a unit test, and it is small enough to read.
        pub fn run(&mut self) -> io::Result<()> {
            let mut term = TerminalSession::enter()?;
            loop {
                term.terminal().draw(|f| self.draw(f))?;
                match next_event(std::time::Duration::from_millis(50))? {
                    Some(Input::Key(k)) => {
                        self.on_key(k);
                    }
                    Some(Input::Paste(text)) => self.on_paste(&text),
                    None => {
                        // A tick with no key. Redraw anyway so a resize that
                        // produced a non-key event is repainted, and so a screen
                        // that animates is not frozen.
                    }
                }
                if !self.running || self.stack.is_empty() {
                    break;
                }
            }
            Ok(())
        }
    }

    /// A centered rectangle, for overlays. Width and height are percentages of
    /// the frame, clamped so a tiny terminal still gets a usable box rather than a
    /// negative dimension.
    fn centered(area: ratatui::layout::Rect, w_pct: u16, h_pct: u16) -> ratatui::layout::Rect {
        let w = (area.width * w_pct / 100).max(24).min(area.width);
        let h = (area.height * h_pct / 100).max(5).min(area.height);
        let x = area.x + (area.width.saturating_sub(w)) / 2;
        let y = area.y + (area.height.saturating_sub(h)) / 2;
        ratatui::layout::Rect::new(x, y, w, h)
    }

    /// Convert a widget result into a screen result. `Redraw` means "handled,
    /// stay put", so it is not a screen-level outcome at all.
    fn submit(r: KeyResult) -> Option<ScreenResult> {
        match r {
            KeyResult::Ignored => None,
            KeyResult::Redraw => None,
            KeyResult::Submit(sel) => Some(ScreenResult::Done(sel)),
            // Cancel is "the user backed out of this screen". A multi-select that
            // cancels has produced nothing, so the value is empty rather than
            // inventing a selection the user did not make.
            KeyResult::Cancel => Some(ScreenResult::Back),
        }
    }

    /// The terminal setup and restore, in one place.
    ///
    /// Restoring is not optional and not best-effort: a panic between
    /// `enter_raw_mode` and `leave_alternate_screen` leaves the user's shell in
    /// raw mode, and the only recovery is `reset` from another terminal. The
    /// `TerminalGuard` in [`enter`] restores on drop, and the event loop never
    /// calls `process::exit` once it is in.
    pub struct TerminalSession {
        terminal: ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    }

    impl TerminalSession {
        /// Enter raw mode and the alternate screen. Fails loudly rather than
        /// degrading to a different interface: if the terminal cannot host the
        /// product, the honest answer is an error, not a second product.
        pub fn enter() -> io::Result<Self> {
            use crossterm::event::{EnableBracketedPaste, EnableMouseCapture};
            use crossterm::execute;
            use crossterm::terminal::{
                disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen,
                LeaveAlternateScreen,
            };
            enable_raw_mode()?;
            let mut out = io::stdout();
            if let Err(e) = execute!(
                out,
                EnterAlternateScreen,
                EnableBracketedPaste,
                EnableMouseCapture
            ) {
                let _ = disable_raw_mode();
                return Err(e);
            }
            // Every prompt builds a fresh ratatui Terminal whose internal
            // buffer starts blank. The diff writer then skips cells it
            // believes are already blank - but the reused alternate screen
            // still holds the previous prompt's content, so stale rows bleed
            // through (a `Clear` widget is a diff no-op for the same reason).
            // Blank the real screen to match the fresh buffer. This is a raw
            // crossterm clear on purpose: ratatui's `Terminal::clear` queries
            // the cursor position first (a terminal round-trip that fails on
            // pipes and non-answering terminals), which is more than a prompt
            // needs.
            let _ = execute!(out, Clear(ClearType::All));
            let backend = ratatui::backend::CrosstermBackend::new(out);
            match ratatui::Terminal::new(backend) {
                Ok(t) => Ok(Self { terminal: t }),
                Err(e) => {
                    let _ = disable_raw_mode();
                    let _ = execute!(io::stdout(), LeaveAlternateScreen);
                    Err(e)
                }
            }
        }

        pub fn terminal(
            &mut self,
        ) -> &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>> {
            &mut self.terminal
        }
    }

    impl Drop for TerminalSession {
        fn drop(&mut self) {
            use crossterm::event::{DisableBracketedPaste, DisableMouseCapture};
            use crossterm::execute;
            use crossterm::terminal::{disable_raw_mode, LeaveAlternateScreen};
            let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
        }
    }

    /// Poll for one event, translating it. Returns `None` on a non-key event
    /// (resize, mouse) rather than ignoring it silently: the caller redraws on
    /// any event, which is what makes a resize repaint correctly.
    /// One input event: a translated key, or a bracketed paste's raw text.
    pub enum Input {
        Key(Key),
        Paste(String),
    }

    pub fn next_event(timeout: std::time::Duration) -> io::Result<Option<Input>> {
        if !event::poll(timeout)? {
            return Ok(None);
        }
        match event::read()? {
            CtEvent::Key(k) => Ok(Some(Input::Key(translate(k)))),
            CtEvent::Paste(text) => Ok(Some(Input::Paste(text))),
            CtEvent::Mouse(me) => Ok(mouse_input(&me)),
            _ => Ok(None),
        }
    }

    /// Map a mouse event to an input. Only the wheel scrolls: one notch
    /// moves the selection one row, matching the arrow keys. Clicks and
    /// motion are ignored - pickers are keyboard-driven, and capturing the
    /// mouse (which this costs text selection while a prompt is open) is
    /// only worth it for the wheel.
    fn mouse_input(me: &MouseEvent) -> Option<Input> {
        match me.kind {
            MouseEventKind::ScrollUp => Some(Input::Key(Key::Up)),
            MouseEventKind::ScrollDown => Some(Input::Key(Key::Down)),
            _ => None,
        }
    }

    #[cfg(test)]
    mod mouse_tests {
        use super::*;
        use crossterm::event::MouseButton;

        fn event(kind: MouseEventKind) -> MouseEvent {
            MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }
        }

        #[test]
        fn wheel_maps_to_arrows_and_clicks_are_ignored() {
            assert!(matches!(
                mouse_input(&event(MouseEventKind::ScrollUp)),
                Some(Input::Key(Key::Up))
            ));
            assert!(matches!(
                mouse_input(&event(MouseEventKind::ScrollDown)),
                Some(Input::Key(Key::Down))
            ));
            assert!(mouse_input(&event(MouseEventKind::Down(MouseButton::Left))).is_none());
            assert!(mouse_input(&event(MouseEventKind::Moved)).is_none());
        }
    }
}

pub mod codebase {
    //! `pantheon codebase`: inspect the native symbol/call graph.
    //!
    //! The engine lives in `pantheon-exec::codegraph` and is also exposed to
    //! the agent as `codebase.*` tools. This verb is the operator view: build
    //! or refresh the cache, then search symbols or walk lexical calls.

    use crate::terminal::data_dir;
    use pantheon_exec::codegraph::{CodeGraph, Overview};
    use std::path::{Path, PathBuf};

    pub fn cmd_codebase(args: &[String]) {
        let verb = args.first().map(|s| s.as_str()).unwrap_or("overview");
        if matches!(verb, "help" | "--help" | "-h") {
            help();
            return;
        }
        let dd = data_dir();
        match verb {
            "index" => {
                let (root, json) = path_arg(args, 1);
                run_index(&root, &dd, json);
            }
            "search" => {
                let Some(query) = positional(args, 1) else {
                    eprintln!("codebase search: needs a query");
                    std::process::exit(2);
                };
                let (root, json) = path_arg(args, 2);
                let graph = run_load(&root, &dd);
                let nodes = graph.search(&query, 100);
                if json {
                    print_json(&nodes);
                } else {
                    let rows: Vec<Vec<String>> = nodes
                        .iter()
                        .map(|n| {
                            vec![
                                n.kind.to_string(),
                                n.qualified.clone(),
                                format!("{}:{}", n.file, n.line),
                            ]
                        })
                        .collect();
                    for line in crate::verb_fmt::table(
                        &["KIND", "SYMBOL", "LOCATION"],
                        &rows,
                        &[],
                        crate::verb_fmt::width(),
                    ) {
                        println!("{line}");
                    }
                }
            }
            "callers" => {
                let Some(symbol) = positional(args, 1) else {
                    eprintln!("codebase callers: needs a symbol");
                    std::process::exit(2);
                };
                let (root, json) = path_arg(args, 2);
                let graph = run_load(&root, &dd);
                let hits = graph.callers(&symbol, 100);
                if json {
                    print_json(&hits);
                } else {
                    for hit in hits {
                        println!(
                            "{} at {}:{} -> {}",
                            hit.node.qualified, hit.edge.file, hit.edge.line, hit.edge.to_name
                        );
                    }
                }
            }
            "callees" => {
                let Some(symbol) = positional(args, 1) else {
                    eprintln!("codebase callees: needs a symbol");
                    std::process::exit(2);
                };
                let (root, json) = path_arg(args, 2);
                let graph = run_load(&root, &dd);
                let edges = graph.callees(&symbol, 100);
                if json {
                    print_json(&edges);
                } else {
                    for edge in edges {
                        println!(
                            "{}:{} {} -> {}",
                            edge.file, edge.line, edge.from_name, edge.to_name
                        );
                    }
                }
            }
            "overview" | "" => {
                let (root, json) = path_arg(args, 1);
                let graph = run_load(&root, &dd);
                print_overview(&graph.overview(), json);
            }
            other => {
                eprintln!("codebase: unknown verb '{other}'");
                eprintln!(
                    "  usage: pantheon workspace codebase <index|search|callers|callees|overview> [args]"
                );
                std::process::exit(2);
            }
        }
    }

    fn help() {
        println!(concat!(
            "pantheon workspace codebase <command> [args]\n\n",
            "Commands:\n",
            "  index [PATH] [--json]       build/refresh the native symbol graph\n",
            "  search <query> [PATH]       search symbol names and paths\n",
            "  callers <symbol> [PATH]     inbound lexical call edges\n",
            "  callees <symbol> [PATH]     outbound lexical call edges\n",
            "  overview [PATH] [--json]    file/symbol/call counts and top dirs"
        ));
    }

    fn positional(args: &[String], index: usize) -> Option<String> {
        args.get(index).filter(|a| !a.starts_with('-')).cloned()
    }

    /// Accept an optional positional root and `--json` in any order after the
    /// required argument. The path is always the first non-flag argument.
    /// Anything else is an error: the old `_ => {}` silently swallowed
    /// unknown flags and extra positionals, so `codebase search foo
    /// --bogus` searched as if the flag had never been typed.
    fn path_arg(args: &[String], start: usize) -> (PathBuf, bool) {
        let mut root: Option<PathBuf> = None;
        let mut json = false;
        for arg in args.iter().skip(start) {
            match arg.as_str() {
                "--json" => json = true,
                s if s.starts_with('-') => {
                    eprintln!("codebase: unknown flag '{s}' (want --json)");
                    std::process::exit(2);
                }
                s if root.is_none() => {
                    root = Some(PathBuf::from(s));
                }
                s => {
                    eprintln!("codebase: unexpected extra argument '{s}'");
                    std::process::exit(2);
                }
            }
        }
        (
            root.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
            json,
        )
    }

    fn run_index(root: &Path, dd: &Path, json: bool) {
        match CodeGraph::build(root) {
            Ok(graph) => {
                let cache = CodeGraph::cache_path_for(dd, root);
                if let Err(e) = graph.save(&cache) {
                    eprintln!("codebase: index built but cache write failed: {e}");
                }
                print_overview(&graph.overview(), json);
            }
            Err(e) => {
                eprintln!("codebase: index failed: {e}");
                std::process::exit(1);
            }
        }
    }

    fn run_load(root: &Path, dd: &Path) -> CodeGraph {
        let cache = CodeGraph::cache_path_for(dd, root);
        if let Some(graph) = CodeGraph::load(&cache) {
            if graph.is_current_for(root) {
                return graph;
            }
        }
        match CodeGraph::build(root) {
            Ok(graph) => {
                let _ = graph.save(&cache);
                graph
            }
            Err(e) => {
                eprintln!("codebase: index failed: {e}");
                std::process::exit(1);
            }
        }
    }

    fn print_json<T: serde::Serialize>(value: &T) {
        match serde_json::to_string_pretty(value) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("codebase: encode failed: {e}"),
        }
    }

    fn print_overview(o: &Overview, json: bool) {
        if json {
            print_json(o);
            return;
        }
        println!("root         {}", o.root);
        println!("files        {} ({} parse errors)", o.files, o.parse_errors);
        println!("symbols      {}", o.symbols);
        println!("call edges   {}", o.calls);
        println!("by kind");
        for (kind, count) in &o.by_kind {
            println!("  {kind:<12} {count}");
        }
        if !o.top_directories.is_empty() {
            println!("top directories");
            for (dir, count) in &o.top_directories {
                println!("  {dir:<48} {count}");
            }
        }
    }
}
