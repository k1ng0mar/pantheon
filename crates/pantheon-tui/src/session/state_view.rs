//! One surface for every activity that needs the operator.
//!
//! The strip sits directly above the composer and is drawn from
//! [`super::state::ActivityCenter`], so an approval, a question, a running step
//! and a delegated lane all look the same and take the same space. What makes
//! them one surface is the shape: a coloured gutter carrying the priority, one
//! headline, detail rows (two, except the trust pick, whose four scopes
//! each need their line), one hint row built from the interaction's
//! own key contract. No boxes - the body bans box-drawing chrome (see
//! `render_body`), so the gutter carries the emphasis instead.
//!
//! Placing it above the composer is also the priority rule made physical: an
//! approval can never be scrolled out of view by generated text, and a second
//! activity arriving does not move the composer.

use std::time::Duration;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{LineGauge, Paragraph},
    Frame,
};

use super::state::{Hint, Interaction, InteractionKind, Notice, Outcome, Priority};
use super::theme::Theme;
use super::TuiState;

/// Most rows the strip may take. The transcript keeps everything else.
/// Wrapped detail and option hints at phone width need more than the
/// old eight: clipping the trust contract or an approval scope is
/// worse than taking a few more rows above the composer.
pub const MAX_ROWS: u16 = 16;

/// How many rows the strip needs this frame. The layout reserves exactly this
/// many, from the same rows [`render`] draws, so the composer cannot be pushed
/// off screen by a longer message.
pub fn height(state: &TuiState, width: u16) -> u16 {
    rows(state, width as usize).len().min(MAX_ROWS as usize) as u16
}

/// Draw the strip into `area` (one row per row; extra rows are ignored).
pub fn render(f: &mut Frame, area: Rect, state: &TuiState) {
    if area.height == 0 || area.width < 24 {
        return;
    }
    for (i, row) in rows(state, area.width as usize)
        .into_iter()
        .take(area.height as usize)
        .enumerate()
    {
        let rect = Rect::new(area.x, area.y + i as u16, area.width, 1);
        match row {
            Row::Text(line) => f.render_widget(Paragraph::new(line), rect),
            Row::Meter {
                label,
                ratio,
                style,
            } => {
                let room = area.width.saturating_sub(12) as usize;
                let label: String = label.chars().take(room).collect();
                f.render_widget(
                    LineGauge::default()
                        .ratio(ratio.clamp(0.0, 1.0))
                        .label(label)
                        .filled_style(style),
                    rect,
                );
            }
        }
    }
}

/// One row of the strip: a line of text, or a capacity meter.
enum Row {
    Text(Line<'static>),
    Meter {
        label: String,
        ratio: f64,
        style: Style,
    },
}

fn rows(state: &TuiState, width: usize) -> Vec<Row> {
    let th = &state.theme;
    let center = &state.activity;
    let now = super::bg::now_ms();
    let mut out: Vec<Row> = Vec::new();

    let focused = center.focused();
    if let Some(interaction) = focused {
        out.push(Row::Text(headline(th, interaction)));
        // The trust pick's detail is the scope contract itself: one
        // line per scope plus the Always allow distinction. Clipping
        // it to two would hide exactly the choices that persist.
        let detail_cap = if interaction.is_trust() {
            interaction.detail.len()
        } else {
            2
        };
        for line in interaction.detail.iter().take(detail_cap) {
            out.extend(detail_rows(th, interaction, line, width));
        }
        // The approval decision is a list, not key letters: the option
        // rows sit between the detail and the hint, in the same rail.
        out.extend(approval_option_rows(state, th, interaction, width));
        out.extend(hint_rows(th, interaction, width));
    } else if let Some(settled) = center.settled_recent() {
        out.push(Row::Text(settled_row(th, settled)));
    }

    // A prompt already says what the turn is waiting on, so the step line
    // would only repeat it ("awaiting approval" then "waiting for tool").
    if focused.is_none() && center.execution().busy() {
        out.push(Row::Text(execution_row(state, now)));
    }
    if let Some(row) = lanes_row(state, now) {
        out.push(Row::Text(row));
    }
    if let Some(notice) = center.notices().first() {
        out.extend(notice_rows(th, notice, width));
    }
    out
}

/// Headline: priority gutter + the interaction's own title.
fn headline(th: &Theme, interaction: &Interaction) -> Line<'static> {
    Line::from(vec![
        gutter(interaction.priority(), th),
        Span::styled(
            format!(" {}", interaction.title),
            Style::default()
                .fg(kind_colour(interaction.priority(), th))
                .add_modifier(Modifier::BOLD),
        ),
    ])
}

/// Context rows: what the action is, and what it acts on. Long detail
/// wraps inside the gutter instead of clipping at the right edge.
fn detail_rows(th: &Theme, interaction: &Interaction, text: &str, width: usize) -> Vec<Row> {
    let budget = width.saturating_sub(4).max(12);
    super::error_banner::wrap_words(text, budget)
        .into_iter()
        .map(|line| {
            Row::Text(Line::from(vec![
                gutter(interaction.priority(), th),
                Span::styled(format!("   {line}"), Style::default().fg(th.body)),
            ]))
        })
        .collect()
}

/// Approval option rows: the vertical list the operator answers with.
/// At most four visible; past that the window follows the selection and
/// a scrollbar rides the right edge. The selection lives in the
/// ListState on `TuiState`, so the keys and this render read one source.
fn approval_option_rows(
    state: &TuiState,
    th: &Theme,
    interaction: &Interaction,
    width: usize,
) -> Vec<Row> {
    if interaction.kind != InteractionKind::Approval {
        return Vec::new();
    }
    let options = super::approval_options(state);
    if options.is_empty() {
        return Vec::new();
    }
    let sel = state
        .approval_list
        .selected()
        .unwrap_or(0)
        .min(options.len() - 1);
    let start = super::approval_list_window_start(sel, options.len());
    let visible = super::APPROVAL_LIST_VISIBLE;
    let end = (start + visible).min(options.len());
    let overflow = options.len() > visible;
    let thumb_h = if overflow {
        (visible * visible / options.len()).max(1)
    } else {
        0
    };
    let thumb_pos = if overflow && options.len() > visible {
        start * (visible - thumb_h) / (options.len() - visible)
    } else {
        0
    };
    let mut out = Vec::new();
    for (i, opt) in options.iter().enumerate().take(end).skip(start) {
        let win_row = i - start;
        let selected = i == sel;
        let label_style = if selected {
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.dim)
        };
        let marker = if selected { " ▸ " } else { "   " };
        let marker_style = if selected {
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let first_text = if opt.hint.is_empty() {
            opt.label.to_string()
        } else {
            format!("{} — {}", opt.label, opt.hint)
        };
        // Gutter (1) + marker (3) + optional scrollbar (1).
        let budget = width.saturating_sub(5).max(12);
        let wrapped = super::error_banner::wrap_words(&first_text, budget);
        for (line_idx, chunk) in wrapped.into_iter().enumerate() {
            let mut spans = vec![gutter(interaction.priority(), th)];
            if line_idx == 0 {
                spans.push(Span::styled(marker, marker_style));
                // Keep the label emphasis on the first chunk; the hint
                // portion is dim when it shares the line.
                if let Some((label, hint)) = chunk.split_once(" — ") {
                    spans.push(Span::styled(label.to_string(), label_style));
                    spans.push(Span::styled(
                        format!(" — {hint}"),
                        Style::default().fg(th.dim),
                    ));
                } else {
                    spans.push(Span::styled(chunk, label_style));
                }
            } else {
                spans.push(Span::styled("   ", Style::default()));
                spans.push(Span::styled(chunk, Style::default().fg(th.dim)));
            }
            if overflow && width >= 24 && line_idx == 0 {
                let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
                let pad = width.saturating_sub(used + 1);
                spans.push(Span::raw(" ".repeat(pad)));
                let thumb = win_row >= thumb_pos && win_row < thumb_pos + thumb_h;
                spans.push(Span::styled(
                    if thumb { "█" } else { "│" },
                    Style::default().fg(th.dim),
                ));
            }
            out.push(Row::Text(Line::from(spans)));
        }
    }
    if overflow {
        let mut notes = Vec::new();
        if start > 0 {
            notes.push(format!("↑ {start} more above"));
        }
        if end < options.len() {
            notes.push(format!("↓ {} more below", options.len() - end));
        }
        if !notes.is_empty() {
            out.push(Row::Text(Line::from(vec![
                gutter(interaction.priority(), th),
                Span::styled(
                    format!("   {}", notes.join(" · ")),
                    Style::default().fg(th.dim),
                ),
            ])));
        }
    }
    out
}

/// Hint rows: exactly the keys the handler accepts for this kind,
/// packed onto as many rows as the width needs.
fn hint_rows(th: &Theme, interaction: &Interaction, width: usize) -> Vec<Row> {
    let budget = width.saturating_sub(4).max(12);
    let mut rows = Vec::new();
    let mut spans = vec![
        gutter(interaction.priority(), th),
        Span::styled("   ", Style::default()),
    ];
    let mut used = 0usize;
    for Hint { key, action } in interaction.hints() {
        let text = format!("[{key}] {action}");
        let len = text.chars().count();
        let sep = if used == 0 { 0 } else { 3 };
        if used > 0 && used + sep + len > budget {
            rows.push(Row::Text(Line::from(spans)));
            spans = vec![
                gutter(interaction.priority(), th),
                Span::styled("   ", Style::default()),
            ];
            used = 0;
        }
        if used > 0 {
            spans.push(Span::styled("   ", Style::default().fg(th.dim)));
            used += 3;
        }
        spans.push(Span::styled(
            format!("[{key}]"),
            Style::default().fg(kind_colour(interaction.priority(), th)),
        ));
        spans.push(Span::styled(
            format!(" {action}"),
            Style::default().fg(th.dim),
        ));
        used += len;
    }
    rows.push(Row::Text(Line::from(spans)));
    rows
}

/// Outcome of an interaction that just settled, held for a beat so the answer
/// is acknowledged instead of vanishing.
fn settled_row(th: &Theme, interaction: &Interaction) -> Line<'static> {
    let outcome = interaction.outcome.unwrap_or(Outcome::Dismissed);
    let colour = match outcome {
        Outcome::Granted | Outcome::Answered | Outcome::Chosen | Outcome::Confirmed => th.success,
        Outcome::Failed => th.failure,
        Outcome::Denied | Outcome::Dismissed | Outcome::Cancelled => th.dim,
    };
    Line::from(vec![
        Span::styled(" ▌ ", Style::default().fg(colour)),
        Span::styled(
            format!("{} {}", outcome.glyph(), outcome.word()),
            Style::default().fg(colour),
        ),
        Span::styled(
            format!(" · {}", interaction.settled_title()),
            Style::default().fg(th.dim),
        ),
    ])
}

/// The live activity bar: one row, directly above the composer, and the
/// only place transient turn state lives. It says what the agent is
/// doing right now as a human verb plus its target (`Editing file ·
/// src/tui/composer.rs`), never a generic "thinking" while a tool runs,
/// with the elapsed time and the Esc interrupt hint on the right. When
/// the turn finishes the execution phase goes idle and this row is not
/// pushed at all, so the bar collapses to zero rows instead of going
/// stale - the footer never carries transient state, so there is nothing
/// to fall out of sync with.
///
/// The verb sweeps a light streak across its characters: a Gaussian
/// falloff around a centre that glides with the wall clock, lerped from
/// the theme body colour through the theme primary (the brand purple on
/// the default theme) to the theme heading colour. The phase is wall
/// clock, not the frame counter, so the streak glides at the same speed
/// whatever the event-loop poll rate is, and no extra timer runs while
/// idle - this row only exists while a turn is live.
fn execution_row(state: &TuiState, now: u64) -> Line<'static> {
    let th = &state.theme;
    let (action, target) = live_activity(state);
    let mut spans = vec![Span::styled(
        "✦ ",
        Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
    )];
    if crate::logo::reduced_motion() {
        spans.push(Span::styled(action.clone(), Style::default().fg(th.body)));
    } else {
        spans.extend(shimmer_spans(&action, now, th));
    }
    if let Some(target) = target {
        if !target.trim().is_empty() {
            spans.push(Span::styled(
                format!(" · {target}"),
                Style::default().fg(th.dim),
            ));
        }
    }
    let mut line = Line::from(spans);
    let width = state.term_width as usize;
    if width > 0 {
        let mut right = String::new();
        if let Some(ms) = state.activity.execution_elapsed_ms(now) {
            if ms >= 1_000 {
                right.push_str(&super::fmt_dur(Duration::from_millis(ms)));
            }
        }
        if !right.is_empty() {
            right.push_str(" · ");
        }
        right.push_str("Esc interrupt");
        let left_w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
        if left_w + right.chars().count() + 1 < width {
            let pad = width - left_w - right.chars().count();
            line.spans.push(Span::raw(" ".repeat(pad)));
            line.spans
                .push(Span::styled(right, Style::default().fg(th.dim)));
        }
    }
    line
}

/// What the foreground work is doing, as a verb plus an optional
/// target. A running tool call maps through the one verb table, so the
/// bar reads "Reading file · src/main.rs" while the tool runs; with no
/// tool running the phase itself is the verb.
fn live_activity(state: &TuiState) -> (String, Option<String>) {
    let center = &state.activity;
    if let Some((name, args)) = state.running_tool() {
        return super::activity::verb_for_tool(&name, &args);
    }
    let action = match center.execution() {
        super::state::ExecutionPhase::Reasoning => "Reasoning",
        super::state::ExecutionPhase::Generating => "Writing",
        super::state::ExecutionPhase::Compressing => "Compressing",
        super::state::ExecutionPhase::Retrying => "Retrying",
        _ => "Working",
    };
    (
        action.to_string(),
        center.execution_subject().map(str::to_string),
    )
}

/// Sweep a light streak across `text`: each character is coloured by a
/// Gaussian falloff around a centre gliding with the wall clock, lerped
/// body -> primary -> heading. Pure, so tests cover it directly.
fn shimmer_spans(text: &str, now_ms: u64, th: &Theme) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let span = chars.len() + 14;
    let centre = (now_ms / 60 % span.max(1) as u64) as f32 - 4.0;
    let radius = 3.8f32;
    chars
        .into_iter()
        .enumerate()
        .map(|(i, ch)| {
            let dist = (i as f32 - centre).abs();
            let intensity = (1.0 - (dist / radius)).clamp(0.0, 1.0).powi(2);
            let rgb = if intensity < 0.55 {
                lerp_rgb(rgb_of(th.body), rgb_of(th.primary), intensity / 0.55)
            } else {
                lerp_rgb(
                    rgb_of(th.primary),
                    rgb_of(th.heading),
                    (intensity - 0.55) / 0.45,
                )
            };
            let mut style = Style::default().fg(Color::Rgb(rgb.0, rgb.1, rgb.2));
            if intensity > 0.35 {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(ch.to_string(), style)
        })
        .collect()
}

fn rgb_of(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::Red => (255, 0, 0),
        Color::Green => (0, 255, 0),
        Color::Yellow => (255, 255, 0),
        Color::Blue => (0, 0, 255),
        Color::Magenta => (255, 0, 255),
        Color::Cyan => (0, 255, 255),
        Color::Gray => (128, 128, 128),
        Color::DarkGray => (169, 169, 169),
        Color::LightRed => (255, 127, 127),
        Color::LightGreen => (127, 255, 127),
        Color::LightYellow => (255, 255, 127),
        Color::LightBlue => (127, 127, 255),
        Color::LightMagenta => (255, 127, 255),
        Color::LightCyan => (127, 255, 255),
        Color::White => (255, 255, 255),
        // Reset / indexed: no channel to lerp from, so the streak reads
        // as the theme body colour instead of inventing a hue.
        Color::Reset | Color::Indexed(_) => (237, 237, 237),
    }
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    (
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * t).round() as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * t).round() as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * t).round() as u8,
    )
}

/// Delegated and background work, one chip each: the foreground turn can wait
/// on an approval while both keep running, and this row is how that stays
/// visible instead of being implied.
fn lanes_row(state: &TuiState, now: u64) -> Option<Line<'static>> {
    let th = &state.theme;
    let lanes = state.activity.lanes();
    if lanes.is_empty() {
        return None;
    }
    let mut spans = vec![Span::styled("  ", Style::default())];
    for (i, lane) in lanes.iter().take(3).enumerate() {
        if i > 0 {
            spans.push(Span::styled("   ", Style::default().fg(th.dim)));
        }
        spans.push(Span::styled("● ", Style::default().fg(th.emphasis)));
        spans.push(Span::styled(
            format!(
                "{} · {}",
                lane.label(),
                super::fmt_dur(Duration::from_millis(lane.elapsed_ms(now)))
            ),
            Style::default().fg(th.dim),
        ));
    }
    Some(Line::from(spans))
}

/// A notice: a bar when it carries a ratio (context), wrapped text
/// otherwise. The toast used to clip mid-word at the right edge
/// (complaint 63); it wraps word-wise like the error banner now.
fn notice_rows(th: &Theme, notice: &Notice, width: usize) -> Vec<Row> {
    match notice.ratio {
        Some(ratio) => vec![Row::Meter {
            label: format!("  {}", notice.detail),
            ratio,
            style: Style::default().fg(if ratio >= 0.95 {
                th.failure
            } else {
                th.warning
            }),
        }],
        None => {
            let budget = width.saturating_sub(2).max(12);
            super::error_banner::wrap_words(&notice.detail, budget)
                .into_iter()
                .map(|line| {
                    Row::Text(Line::from(vec![
                        Span::styled("  ", Style::default()),
                        Span::styled(line, Style::default().fg(th.warning)),
                    ]))
                })
                .collect()
        }
    }
}

/// The priority gutter every row of the strip shares.
fn gutter(priority: Priority, th: &Theme) -> Span<'static> {
    Span::styled("▌", Style::default().fg(kind_colour(priority, th)))
}

/// Colour for a priority: amber for what stops the session, quieter below it.
fn kind_colour(priority: Priority, th: &Theme) -> Color {
    match priority {
        Priority::Urgent => th.warning,
        Priority::High => th.emphasis,
        Priority::Normal => th.primary,
        Priority::Ambient => th.dim,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> TuiState {
        TuiState::new("s1".to_string(), "openai/gpt".to_string(), 0)
    }

    fn text(state: &TuiState) -> String {
        rows(state, 80)
            .into_iter()
            .map(|row| match row {
                Row::Text(line) => line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>(),
                Row::Meter { label, .. } => label,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn an_idle_session_draws_nothing() {
        let mut state = state();
        state.sync_activity();
        assert_eq!(height(&state, 80), 0, "no permanent empty chrome");
        assert!(text(&state).is_empty());
    }

    #[test]
    fn an_approval_shows_what_is_asked_and_how_to_answer_it() {
        let mut state = state();
        state.ready = false;
        state.pending_approval = Some((
            "s1".to_string(),
            "call-1:shell:{\"command\":\"cargo test\"}".to_string(),
        ));
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("Awaiting approval · shell"), "{drawn}");
        assert!(drawn.contains("cargo test"), "target missing: {drawn}");
        // A list, not key letters: four rows visible, the fifth windowed out.
        assert!(drawn.contains("Allow once"), "{drawn}");
        assert!(drawn.contains("Allow for session"), "{drawn}");
        assert!(drawn.contains("Always allow"), "{drawn}");
        assert!(drawn.contains("Trust this tool"), "{drawn}");
        assert!(!drawn.contains("Deny"), "fifth row must scroll: {drawn}");
        assert!(drawn.contains("Run this tool call once"), "{drawn}");
        assert!(
            drawn.contains("This exact call only, auto-approved until exit"),
            "{drawn}"
        );
        assert!(drawn.contains("↓ 1 more below"), "{drawn}");
        assert!(drawn.contains("[↑↓] move"), "{drawn}");
        assert!(drawn.contains("[enter] confirm"), "{drawn}");
        assert!(drawn.contains("[esc] deny"), "{drawn}");
        assert!(!drawn.contains("[y] once"), "no key letters: {drawn}");
        assert!(!drawn.contains("[d] deny"), "no key letters: {drawn}");
        assert!(drawn.contains('█'), "overflow needs a scrollbar: {drawn}");
        assert_eq!(
            height(&state, 80),
            9,
            "headline, 2 detail, 4 options, more-below, hints"
        );
    }

    #[test]
    fn approval_list_scrolls_to_the_last_row() {
        let mut state = state();
        state.ready = false;
        state.pending_approval = Some((
            "s1".to_string(),
            "call-1:shell:{\"command\":\"cargo test\"}".to_string(),
        ));
        state.sync_activity();
        state.approval_list.select(Some(4));
        let drawn = text(&state);
        assert!(drawn.contains("Deny"), "{drawn}");
        assert!(drawn.contains("Skip and tell the model why"), "{drawn}");
        assert!(
            !drawn.contains("Allow once"),
            "first row scrolled out: {drawn}"
        );
        assert_eq!(
            height(&state, 80),
            9,
            "window stays four rows plus more-above"
        );
    }

    #[test]
    fn a_running_tool_shows_the_step_and_not_a_prompt() {
        let mut state = state();
        state.ready = false;
        state.active_run = Some("s1".to_string());
        state.blocks.push(super::super::TranscriptBlock {
            kind: super::super::BlockKind::ToolCall {
                name: "shell".to_string(),
                args: "{\"command\":\"cargo test\"}".to_string(),
                ok: None,
                call_id: "c1".to_string(),
                started: None,
                duration: None,
                error: None,
                expanded: false,
                output: Vec::new(),
            },
        });
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("Writing command"), "{drawn}");
        assert!(drawn.contains("cargo test"), "{drawn}");
        assert!(!drawn.contains('['), "no hints without a prompt: {drawn}");
    }

    #[test]
    fn the_activity_bar_is_one_row_with_verb_target_and_esc_hint() {
        let mut state = state();
        state.ready = false;
        state.active_run = Some("s1".to_string());
        state.blocks.push(super::super::TranscriptBlock {
            kind: super::super::BlockKind::ToolCall {
                name: "read_file".to_string(),
                args: "{\"path\":\"src/main.rs\"}".to_string(),
                ok: None,
                call_id: "c1".to_string(),
                started: None,
                duration: None,
                error: None,
                expanded: false,
                output: Vec::new(),
            },
        });
        state.sync_activity();
        assert_eq!(height(&state, 80), 1, "the bar is exactly one row");
        let drawn = text(&state);
        assert!(drawn.contains("✦"), "{drawn}");
        assert!(drawn.contains("Reading"), "{drawn}");
        assert!(drawn.contains("src/main.rs"), "{drawn}");
        assert!(drawn.contains("Esc interrupt"), "{drawn}");
        assert!(!drawn.contains("Thinking"), "{drawn}");
    }

    #[test]
    fn the_activity_bar_collapses_when_the_turn_finishes() {
        let mut state = state();
        state.ready = false;
        state.active_run = Some("s1".to_string());
        state.sync_activity();
        assert!(height(&state, 80) >= 1, "a live turn shows the bar");
        state.active_run = None;
        state.ready = true;
        state.sync_activity();
        assert_eq!(height(&state, 80), 0, "idle shows no bar row");
        assert!(text(&state).is_empty());
    }

    #[test]
    fn the_shimmer_moves_with_the_wall_clock() {
        let th = Theme::pantheon();
        let early = shimmer_spans("Reading", 0, &th);
        let later = shimmer_spans("Reading", 600, &th);
        let colours = |spans: &[Span<'static>]| {
            spans
                .iter()
                .map(|s| s.style.fg.unwrap_or(Color::Reset))
                .collect::<Vec<_>>()
        };
        assert_ne!(
            colours(&early),
            colours(&later),
            "the streak must move between ticks"
        );
        assert_eq!(early.len(), 7, "one span per character");
        assert!(
            colours(&later)
                .iter()
                .any(|c| rgb_of(*c) == rgb_of(th.heading)),
            "the streak reaches the theme heading at its peak: {:?}",
            colours(&later)
        );
    }

    #[test]
    fn the_trust_pick_offers_all_four_scopes() {
        let mut state = state();
        state.pending_approval = Some(("s1".to_string(), "c1:shell:{}".to_string()));
        state.trust_choice = Some("shell".to_string());
        state.trust_workspace = Some(std::path::PathBuf::from("/work/project-a"));
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("Trust shell?"), "{drawn}");
        assert!(drawn.contains("[o] one time"), "{drawn}");
        assert!(drawn.contains("[s] session"), "{drawn}");
        assert!(drawn.contains("[p] project"), "{drawn}");
        assert!(drawn.contains("[g] global"), "{drawn}");
        assert!(drawn.contains("saved 90 days"), "{drawn}");
    }

    #[test]
    fn context_pressure_is_a_meter_not_a_prompt() {
        let mut state = state();
        state.tokens_max = 100;
        state.tokens_used = 90;
        state.sync_activity();
        let rows = rows(&state, 80);
        assert_eq!(rows.len(), 1, "one notice row");
        match &rows[0] {
            Row::Meter { label, ratio, .. } => {
                assert!((ratio - 0.9).abs() < 0.001, "ratio follows live use");
                assert!(label.contains("90%"), "{label}");
            }
            Row::Text(line) => panic!("expected a meter, got {line:?}"),
        }
    }

    #[test]
    fn a_startup_warning_is_one_row_and_can_go_away() {
        let mut state = state();
        state.startup_warning = Some((
            "extension 'x' quarantined: bad manifest".to_string(),
            std::time::Instant::now(),
        ));
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("extension 'x' quarantined"), "{drawn}");
        assert_eq!(height(&state, 80), 1, "a short warning is one line");
        // A long toast wraps instead of clipping (complaint 63).
        state.startup_warning = Some((
            "sandbox fallback is active because bubblewrap cannot mount proc on this host, so commands run with reduced isolation until the host is fixed"
                .to_string(),
            std::time::Instant::now(),
        ));
        state.sync_activity();
        assert!(height(&state, 60) > 1, "long toast wraps to more rows");
        let drawn = text(&state);
        assert!(drawn.contains("reduced isolation"), "{drawn}");
        // Expired or replaced: the strip keeps no stale line, and the
        // transcript never had one.
        state.startup_warning = None;
        state.sync_activity();
        assert!(text(&state).is_empty(), "the toast leaves nothing behind");
    }

    #[test]
    fn a_settled_approval_is_acknowledged_then_cleared() {
        let mut state = state();
        state.pending_approval = Some(("s1".to_string(), "c1:shell:{}".to_string()));
        state.sync_activity();
        assert!(text(&state).contains("Awaiting approval"));
        state.pending_approval = None;
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("withdrawn"), "{drawn}");
        assert!(
            !drawn.contains("Awaiting approval"),
            "the prompt is gone, only the acknowledgement remains: {drawn}"
        );
        assert_eq!(height(&state, 80), 1, "one acknowledgement row");
    }
}
