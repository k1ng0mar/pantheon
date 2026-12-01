//! One surface for every activity that needs the operator.
//!
//! The strip sits directly above the composer and is drawn from
//! [`super::state::ActivityCenter`], so an approval, a question, a running step
//! and a delegated lane all look the same and take the same space. What makes
//! them one surface is the shape: a coloured gutter carrying the priority, one
//! headline, at most two detail rows, one hint row built from the interaction's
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

use super::state::{Hint, Interaction, Notice, Outcome, Priority};
use super::theme::Theme;
use super::TuiState;

/// Most rows the strip may take. The transcript keeps everything else.
pub const MAX_ROWS: u16 = 7;

/// How many rows the strip needs this frame. The layout reserves exactly this
/// many, from the same rows [`render`] draws, so the composer cannot be pushed
/// off screen by a longer message.
pub fn height(state: &TuiState) -> u16 {
    rows(state).len().min(MAX_ROWS as usize) as u16
}

/// Draw the strip into `area` (one row per row; extra rows are ignored).
pub fn render(f: &mut Frame, area: Rect, state: &TuiState) {
    if area.height == 0 || area.width < 24 {
        return;
    }
    for (i, row) in rows(state)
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

fn rows(state: &TuiState) -> Vec<Row> {
    let th = &state.theme;
    let center = &state.activity;
    let now = super::bg::now_ms();
    let mut out: Vec<Row> = Vec::new();

    let focused = center.focused();
    if let Some(interaction) = focused {
        out.push(Row::Text(headline(th, interaction)));
        for line in interaction.detail.iter().take(2) {
            out.push(Row::Text(detail_row(th, interaction, line)));
        }
        out.push(Row::Text(hint_row(th, interaction)));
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
        out.push(notice_row(th, notice));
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

/// Context row: what the action is, and what it acts on.
fn detail_row(th: &Theme, interaction: &Interaction, text: &str) -> Line<'static> {
    Line::from(vec![
        gutter(interaction.priority(), th),
        Span::styled(format!("   {text}"), Style::default().fg(th.body)),
    ])
}

/// Hint row: exactly the keys the handler accepts for this kind.
fn hint_row(th: &Theme, interaction: &Interaction) -> Line<'static> {
    let mut spans = vec![
        gutter(interaction.priority(), th),
        Span::styled("   ", Style::default()),
    ];
    for (i, Hint { key, action }) in interaction.hints().into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("   ", Style::default().fg(th.dim)));
        }
        spans.push(Span::styled(
            format!("[{key}]"),
            Style::default().fg(kind_colour(interaction.priority(), th)),
        ));
        spans.push(Span::styled(
            format!(" {action}"),
            Style::default().fg(th.dim),
        ));
    }
    Line::from(spans)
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

/// The running step: a spinner, the phase word, what it is acting on, and the
/// elapsed time once it has run for a second.
fn execution_row(state: &TuiState, now: u64) -> Line<'static> {
    let th = &state.theme;
    let center = &state.activity;
    let mut spans = vec![Span::styled(
        format!(" {} ", super::bg::spinner_frame(now)),
        Style::default().fg(th.primary),
    )];
    spans.push(Span::styled(
        center.execution().word().to_string(),
        Style::default().fg(th.body),
    ));
    if let Some(subject) = center.execution_subject() {
        spans.push(Span::styled(
            format!(" · {subject}"),
            Style::default().fg(th.body),
        ));
    }
    if let Some(ms) = center.execution_elapsed_ms(now) {
        if ms >= 1_000 {
            spans.push(Span::styled(
                format!(" · {}", super::fmt_dur(Duration::from_millis(ms))),
                Style::default().fg(th.dim),
            ));
        }
    }
    Line::from(spans)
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

/// A notice: a bar when it carries a ratio (context), text otherwise.
fn notice_row(th: &Theme, notice: &Notice) -> Row {
    match notice.ratio {
        Some(ratio) => Row::Meter {
            label: format!("  {}", notice.detail),
            ratio,
            style: Style::default().fg(if ratio >= 0.95 {
                th.failure
            } else {
                th.warning
            }),
        },
        None => Row::Text(Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(notice.detail.clone(), Style::default().fg(th.warning)),
        ])),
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
        rows(state)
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
        assert_eq!(height(&state), 0, "no permanent empty chrome");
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
        assert!(drawn.contains("[y] once"), "{drawn}");
        assert!(drawn.contains("[s] session"), "{drawn}");
        assert!(drawn.contains("[a] always"), "{drawn}");
        assert!(drawn.contains("[d] deny"), "{drawn}");
        assert!(drawn.contains("[t] trust"), "{drawn}");
        assert!(drawn.contains("[esc] cancel"), "{drawn}");
        assert_eq!(height(&state), 4, "headline, detail, detail, hints");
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
                tokens: None,
                expanded: false,
                output: Vec::new(),
            },
        });
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("executing"), "{drawn}");
        assert!(drawn.contains("cargo test"), "{drawn}");
        assert!(!drawn.contains('['), "no hints without a prompt: {drawn}");
    }

    #[test]
    fn the_trust_pick_offers_the_two_scopes_that_exist() {
        let mut state = state();
        state.pending_approval = Some(("s1".to_string(), "c1:shell:{}".to_string()));
        state.trust_choice = Some("shell".to_string());
        state.sync_activity();
        let drawn = text(&state);
        assert!(drawn.contains("Trust shell?"), "{drawn}");
        assert!(drawn.contains("this session"), "{drawn}");
        assert!(drawn.contains("policy.toml"), "{drawn}");
        assert!(drawn.contains("[s] this session"), "{drawn}");
        assert!(drawn.contains("[a] always"), "{drawn}");
    }

    #[test]
    fn context_pressure_is_a_meter_not_a_prompt() {
        let mut state = state();
        state.tokens_max = 100;
        state.tokens_used = 90;
        state.sync_activity();
        let rows = rows(&state);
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
        assert_eq!(height(&state), 1, "a warning is a line, not a card");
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
        assert_eq!(height(&state), 1, "one acknowledgement row");
    }
}
