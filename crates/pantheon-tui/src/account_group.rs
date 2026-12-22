pub mod secrets {
    //! `pantheon secrets migrate`: move plaintext dotenv stores into the vault.
    //! backup first, migrate, verify by reopening, never delete plaintext. deleting
    //! plaintext is a separate human-approved step after restart.

    use std::path::PathBuf;

    fn flag_val(args: &[String], name: &str) -> Option<String> {
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            if a == name {
                return it.next().cloned();
            }
            if let Some(v) = a.strip_prefix(&format!("{name}=")) {
                return Some(v.to_string());
            }
        }
        None
    }

    pub fn cmd_secrets(args: &[String]) {
        if args.iter().any(|a| a == "--help" || a == "-h") || args.len() < 3 {
            println!("usage: pantheon secrets migrate [--file FILE] [--dir DIR]");
            println!("  migrate gateway.env and logins.env into the encrypted vault");
            println!("  backup is written before migration, plaintext is left in place");
            return;
        }
        match args[2].as_str() {
            "migrate" => {
                let data_dir = flag_val(args, "--dir")
                    .map(PathBuf::from)
                    .unwrap_or_else(crate::terminal::data_dir);
                let files: Vec<String> = if let Some(f) = flag_val(args, "--file") {
                    vec![f]
                } else {
                    vec!["gateway.env".to_string(), "logins.env".to_string()]
                };
                let vault = data_dir.join("secrets.json");
                let key = data_dir.join(".secrets.key");
                for file in &files {
                    if !data_dir.join(file).exists() {
                        println!("{file}: not present, skipping");
                        continue;
                    }
                    match pantheon_secrets::migration::migrate_dotenv_to_filevault(
                        &data_dir, file, &vault, &key,
                    ) {
                        Ok(report) => {
                            println!(
                                "{}: migrated {} entries, verified {}",
                                report.file,
                                report.migrated,
                                if report.verified { "yes" } else { "no" }
                            );
                        }
                        Err(e) => {
                            eprintln!("{file}: migration failed: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                println!(
                    "plaintext originals left in place. delete only after a verified restart."
                );
            }
            other => {
                eprintln!("secrets: unknown subcommand {other}");
                eprintln!("usage: pantheon secrets migrate [--file FILE] [--dir DIR]");
                std::process::exit(2);
            }
        }
    }
}

pub mod secrets_form {
    //! secure secret entry form. plain data state machine so it's testable
    //! without a terminal; the session maps crossterm keys onto [`FormKey`]
    //! and renders [`render_secret_modal`] as an overlay.
    //!
    //! security contract, enforced here and nowhere else:
    //! * value only ever held as a [`pantheon_secrets::SecretValue`] (zeroizing,
    //!   `Debug` prints `***`)
    //! * [`MaskedInput::render`] shows one bullet per char, never the value;
    //!   [`SecretsForm::modal_lines`] never includes it
    //! * value never hits the transcript, status line, or a log - the session
    //!   submits it straight to [`pantheon_secrets::SecureFormStore`] and the
    //!   form drops it on close/cancel/submit

    use pantheon_secrets::{SecretScope, SecretValue};
    use ratatui::layout::{Margin, Rect};
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
    use ratatui::Frame;

    /// Modal chrome for the secrets overlay. Fixed colours, not theme
    /// fields: `theme.rs` sanctions raw colours for modal widget chrome
    /// (pickers and overlays), and the spec fixes this palette. Brand
    /// purple is strictly for the active border, the focus marker, and the
    /// selected scope pill; off-white for user input; muted gray for
    /// labels and descriptions; dim slate for placeholders, footer verbs,
    /// and unselected pills.
    pub const MODAL_BG: Color = Color::Rgb(17, 17, 21);
    pub const MODAL_ACCENT: Color = Color::Rgb(147, 95, 255);
    pub const MODAL_TEXT: Color = Color::Rgb(244, 244, 245);
    pub const MODAL_MUTED: Color = Color::Rgb(161, 161, 170);
    pub const MODAL_DIM: Color = Color::Rgb(148, 148, 158);
    pub const MODAL_RULE: Color = Color::Rgb(63, 63, 70);
    pub const MODAL_FAILURE: Color = Color::Rgb(248, 113, 113);

    /// char-safe tail of `text`, at most `max` chars wide. long secrets
    /// and names scroll so the cursor never overflows the right border.
    pub fn visible_tail(text: &str, max: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max {
            return text.to_string();
        }
        chars[chars.len() - max..].iter().collect()
    }

    /// one key in form terms; the session maps crossterm events onto this
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FormKey {
        Char(char),
        Backspace,
        Delete,
        Enter,
        Esc,
        Tab,
        Up,
        Down,
    }

    /// masked single-line input; renders bullets only
    pub struct MaskedInput {
        value: SecretValue,
        len: usize,
    }

    impl Default for MaskedInput {
        fn default() -> Self {
            Self {
                value: SecretValue::new(String::new()),
                len: 0,
            }
        }
    }

    impl std::fmt::Debug for MaskedInput {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "MaskedInput(***)")
        }
    }

    impl MaskedInput {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn push(&mut self, c: char) {
            let mut s = self.value.expose().to_string();
            s.push(c);
            self.len = s.chars().count();
            self.value = SecretValue::new(s);
        }

        pub fn backspace(&mut self) {
            let mut s = self.value.expose().to_string();
            if s.pop().is_some() {
                self.len = s.chars().count();
                self.value = SecretValue::new(s);
            }
        }

        pub fn clear(&mut self) {
            self.value = SecretValue::new(String::new());
            self.len = 0;
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }

        /// bullets only. never the value, never a prefix of it
        pub fn render(&self) -> String {
            "•".repeat(self.len)
        }

        /// consume the value for submission; the input is empty afterwards
        pub fn take(&mut self) -> SecretValue {
            let v = std::mem::replace(&mut self.value, SecretValue::new(String::new()));
            self.len = 0;
            v
        }
    }

    /// which field the form is on
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FormStep {
        Name,
        Scope,
        Value,
        /// verification ran; form shows outcome and offers retry (back to Value)
        /// or done. set by the session after submission
        Outcome,
    }

    /// outcome the session reports back after submitting
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum SubmitOutcome {
        Verified,
        Failed(String),
        Unavailable(String),
        Error(String),
    }

    /// the secure entry form itself
    pub struct SecretsForm {
        pub name: String,
        pub scope_index: usize,
        pub value: MaskedInput,
        pub step: FormStep,
        pub outcome: Option<SubmitOutcome>,
        /// set when the user confirms submission; the session reads the value
        /// out with [`SecretsForm::take_submission`] and clears it
        pub submit_ready: bool,
    }

    impl std::fmt::Debug for SecretsForm {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("SecretsForm")
                .field("name", &self.name)
                .field("scope", &self.scope())
                .field("step", &self.step)
                .field("value_len", &self.value.len)
                .finish()
        }
    }

    impl Default for SecretsForm {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SecretsForm {
        pub fn new() -> Self {
            Self {
                name: String::new(),
                scope_index: 0,
                value: MaskedInput::new(),
                step: FormStep::Name,
                outcome: None,
                submit_ready: false,
            }
        }

        /// prefilled for rotating an existing secret - name and scope are set,
        /// user only types the new value
        pub fn prefilled(name: &str, scope: SecretScope) -> Self {
            let mut form = Self::new();
            form.name = name.to_string();
            form.scope_index = SecretScope::all()
                .iter()
                .position(|s| *s == scope)
                .unwrap_or(0);
            form.step = FormStep::Value;
            form
        }

        pub fn scope(&self) -> SecretScope {
            SecretScope::all()[self.scope_index % SecretScope::all().len()]
        }

        fn advance(&mut self) {
            self.step = match self.step {
                FormStep::Name => FormStep::Scope,
                FormStep::Scope => FormStep::Value,
                FormStep::Value => FormStep::Value,
                FormStep::Outcome => FormStep::Outcome,
            };
        }

        fn retreat(&mut self) {
            self.step = match self.step {
                FormStep::Name => FormStep::Name,
                FormStep::Scope => FormStep::Name,
                FormStep::Value => FormStep::Scope,
                FormStep::Outcome => FormStep::Value,
            };
        }

        /// true when the form should close (Esc, or Enter on outcome step)
        pub fn on_key(&mut self, key: FormKey) -> bool {
            match key {
                FormKey::Esc => return true,
                FormKey::Tab => {
                    if self.step == FormStep::Scope {
                        self.scope_index = (self.scope_index + 1) % SecretScope::all().len();
                    } else {
                        self.advance();
                    }
                    return false;
                }
                FormKey::Up => {
                    if self.step == FormStep::Scope {
                        self.scope_index = self
                            .scope_index
                            .checked_sub(1)
                            .unwrap_or(SecretScope::all().len() - 1);
                    }
                    return false;
                }
                FormKey::Down => {
                    if self.step == FormStep::Scope {
                        self.scope_index = (self.scope_index + 1) % SecretScope::all().len();
                    }
                    return false;
                }
                FormKey::Enter => {
                    match self.step {
                        FormStep::Name => {
                            if !self.name.trim().is_empty() {
                                self.advance();
                            }
                        }
                        FormStep::Scope => self.advance(),
                        FormStep::Value => {
                            if !self.value.is_empty() {
                                self.submit_ready = true;
                            }
                        }
                        FormStep::Outcome => return true,
                    }
                    return false;
                }
                FormKey::Backspace => match self.step {
                    FormStep::Name => {
                        self.name.pop();
                    }
                    FormStep::Value => self.value.backspace(),
                    _ => self.retreat(),
                },
                FormKey::Delete => match self.step {
                    FormStep::Name => {
                        self.name.clear();
                    }
                    FormStep::Value => self.value.clear(),
                    _ => {}
                },
                FormKey::Char(c) => match self.step {
                    FormStep::Name => {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            self.name.push(c);
                        }
                    }
                    FormStep::Value => self.value.push(c),
                    _ => {}
                },
            }
            false
        }

        /// take the submission out; None unless Enter was pressed on Value step
        /// with a non-empty value
        pub fn take_submission(&mut self) -> Option<(String, SecretScope, SecretValue)> {
            if !self.submit_ready {
                return None;
            }
            self.submit_ready = false;
            self.step = FormStep::Outcome;
            Some((
                self.name.trim().to_string(),
                self.scope(),
                self.value.take(),
            ))
        }

        /// feed a verification outcome back in for display
        pub fn set_outcome(&mut self, outcome: SubmitOutcome) {
            self.outcome = Some(outcome);
            self.step = FormStep::Outcome;
        }

        /// retry after failed verification: back to Value with a cleared value,
        /// so the failed value is never re-submitted or displayed
        pub fn retry(&mut self) {
            self.value.clear();
            self.outcome = None;
            self.step = FormStep::Value;
        }

        /// styled content lines for the modal, already wrapped to
        /// `inner_width` (the width inside border + 2-col side padding).
        /// the caller renders these into a `Block` inner area with
        /// `Margin::new(2, 1)` for the padding, so no line here is wider
        /// than `inner_width` cells. value never appears: bullets only.
        ///
        /// four-tier hierarchy: the accent is only the active border, the
        /// `▸` focus marker, and the selected scope pill. input is
        /// off-white, labels and the description are muted gray, and
        /// placeholders, footer verbs, and unselected pills are dim.
        /// the active field is unmistakable without reading any prose:
        /// its label is bold accent and its row starts with `▸` and ends
        /// with a block cursor `█`.
        pub fn modal_lines(&self, inner_width: u16) -> Vec<Line<'static>> {
            let w = inner_width.max(12) as usize;
            let accent = Style::default()
                .fg(MODAL_ACCENT)
                .add_modifier(Modifier::BOLD);
            let accent_plain = Style::default().fg(MODAL_ACCENT);
            let muted = Style::default().fg(MODAL_MUTED);
            let mut lines: Vec<Line<'static>> = Vec::new();
            // description, wrapped to the content width, never clipped
            for chunk in crate::session::wrap_words(
                "Values are masked and stored in the secrets broker, never in config.",
                w,
            ) {
                lines.push(Line::from(Span::styled(chunk, muted)));
            }
            lines.push(Line::from(""));
            // NAME
            let name_focused = self.step == FormStep::Name;
            lines.push(Line::from(Span::styled(
                "NAME".to_string(),
                if name_focused { accent } else { muted },
            )));
            lines.push(input_row(name_focused, &self.name, "OPENAI_API_KEY", w));
            lines.push(Line::from(""));
            // SCOPE: inline radio pills over the real scopes, never the
            // example's invented Global/Workspace
            let scope_focused = self.step == FormStep::Scope;
            lines.push(Line::from(Span::styled(
                "SCOPE".to_string(),
                if scope_focused { accent } else { muted },
            )));
            lines.extend(scope_rows(self, scope_focused, w));
            lines.push(Line::from(""));
            // VALUE, masked
            let value_focused = self.step == FormStep::Value;
            lines.push(Line::from(Span::styled(
                "VALUE".to_string(),
                if value_focused { accent } else { muted },
            )));
            lines.push(input_row(value_focused, &self.value.render(), "sk-...", w));
            // outcome, only after submission: the value row above is empty
            // by then (the value was consumed), so this line carries it
            if self.step == FormStep::Outcome {
                lines.push(Line::from(""));
                let (msg, style) = match &self.outcome {
                    Some(SubmitOutcome::Verified) => (
                        "Saved and verified. Enter to close.".to_string(),
                        accent_plain,
                    ),
                    Some(SubmitOutcome::Failed(reason)) => (
                        format!(
                            "Saved, but verification failed: {reason}. Press r to retry (value cleared) or Enter to close."
                        ),
                        Style::default().fg(MODAL_FAILURE),
                    ),
                    Some(SubmitOutcome::Unavailable(reason)) => (
                        format!("Saved. No verification available: {reason}. Enter to close."),
                        muted,
                    ),
                    Some(SubmitOutcome::Error(reason)) => (
                        format!("Not saved: {reason}. Press r to retry or Enter to close."),
                        Style::default().fg(MODAL_FAILURE),
                    ),
                    None => ("Enter to close.".to_string(), muted),
                };
                for chunk in crate::session::wrap_words(&msg, w) {
                    lines.push(Line::from(Span::styled(chunk, style)));
                }
            }
            lines.push(Line::from(""));
            // divider, then the keybind footer: keys bold, verbs dim.
            // the footer splits over two lines rather than clipping when
            // the modal is narrow.
            lines.push(Line::from(Span::styled(
                "─".repeat(w),
                Style::default().fg(MODAL_RULE),
            )));
            lines.extend(footer_lines(w));
            lines
        }

        /// plain-text form of [`SecretsForm::modal_lines`] at a default
        /// width, for callers and tests that need lines without a
        /// terminal. the value never appears: bullets only.
        pub fn render_lines(&self) -> Vec<String> {
            self.modal_lines(52)
                .into_iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect()
        }
    }

    /// one input row: `▸ <value>█` when focused, `  <value>` when not,
    /// with a dim placeholder when empty and the cursor before it. the
    /// shown value is tailed to fit, so a long secret never runs past
    /// the right border.
    fn input_row(focused: bool, shown: &str, placeholder: &str, width: usize) -> Line<'static> {
        let mut spans: Vec<Span<'static>> = Vec::new();
        if focused {
            spans.push(Span::styled(
                "▸ ".to_string(),
                Style::default().fg(MODAL_ACCENT),
            ));
        } else {
            spans.push(Span::raw("  ".to_string()));
        }
        let room = width.saturating_sub(if focused { 3 } else { 2 });
        if shown.is_empty() {
            if focused {
                spans.push(Span::styled(
                    "█".to_string(),
                    Style::default().fg(MODAL_ACCENT),
                ));
            }
            spans.push(Span::styled(
                format!(" {placeholder}"),
                Style::default().fg(MODAL_DIM),
            ));
        } else {
            spans.push(Span::styled(
                visible_tail(shown, room),
                Style::default().fg(MODAL_TEXT),
            ));
            if focused {
                spans.push(Span::styled(
                    "█".to_string(),
                    Style::default().fg(MODAL_ACCENT),
                ));
            }
        }
        Line::from(spans)
    }

    /// scope as inline radio pills, wrapped over as many rows as the
    /// width needs: `[● provider]  [○ mcp]  [○ browser_vault] …`.
    /// the selected pill is bold accent, the rest are dim, and the
    /// focused step prefixes the first row with `▸`.
    fn scope_rows(form: &SecretsForm, focused: bool, width: usize) -> Vec<Line<'static>> {
        let selected_style = Style::default()
            .fg(MODAL_ACCENT)
            .add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(MODAL_DIM);
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut current: Vec<Span<'static>> = vec![if focused {
            Span::styled("▸ ".to_string(), Style::default().fg(MODAL_ACCENT))
        } else {
            Span::raw("  ".to_string())
        }];
        let mut used = 2usize;
        for scope in SecretScope::all() {
            let selected = *scope == form.scope();
            let pill = format!("[{} {}]", if selected { "●" } else { "○" }, scope.as_str());
            let pill_w = pill.chars().count();
            if used > 2 && used + 2 + pill_w > width {
                rows.push(Line::from(std::mem::take(&mut current)));
                current = vec![Span::raw("  ".to_string())];
                used = 2;
            }
            if used > 2 {
                current.push(Span::raw("  ".to_string()));
                used += 2;
            }
            current.push(Span::styled(
                pill,
                if selected { selected_style } else { dim },
            ));
            used += pill_w;
        }
        rows.push(Line::from(current));
        rows
    }

    /// keybind footer: key names bold off-white, action verbs dim.
    /// the three key groups pack onto as many lines as the width needs,
    /// one line when it fits, rather than clipping when the modal is
    /// narrow. a single group is at most 10 cells, so this always fits
    /// the minimum content width.
    fn footer_lines(width: usize) -> Vec<Line<'static>> {
        let key = Style::default().fg(MODAL_TEXT).add_modifier(Modifier::BOLD);
        let verb = Style::default().fg(MODAL_DIM);
        let groups: [(&str, &str); 3] = [("Tab", " cycle"), ("Enter", " next"), ("Esc", " cancel")];
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut current: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for (name, action) in groups {
            let group_w = name.chars().count() + action.chars().count();
            if !current.is_empty() && used + 3 + group_w > width {
                rows.push(Line::from(std::mem::take(&mut current)));
                used = 0;
            }
            if !current.is_empty() {
                current.push(Span::styled("   ".to_string(), verb));
                used += 3;
            }
            current.push(Span::styled(name.to_string(), key));
            current.push(Span::styled(action.to_string(), verb));
            used += group_w;
        }
        if !current.is_empty() {
            rows.push(Line::from(current));
        }
        rows
    }

    /// draw the secrets overlay: centered with integer division, width
    /// clamped 36..58 so narrow terminals wrap instead of clipping,
    /// height from the lines actually drawn, background cleared so the
    /// transcript never bleeds through. title is "Add Secret" per the
    /// spec; the form is a new-secret entry even when prefilled for a
    /// rotate, the name and scope are already set there.
    pub fn render_secret_modal(f: &mut Frame, area: Rect, form: &SecretsForm) {
        let modal_width = area.width.saturating_sub(4).clamp(36, 58).min(area.width);
        let inner_width = modal_width.saturating_sub(6).max(12);
        let lines = form.modal_lines(inner_width);
        let height = (lines.len() as u16 + 4).min(area.height);
        let x = area.x + area.width.saturating_sub(modal_width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, modal_width, height);
        f.render_widget(Clear, popup);
        let block = Block::default()
            .title(Line::from(vec![
                Span::raw(" ".to_string()),
                Span::styled(
                    "Add Secret".to_string(),
                    Style::default()
                        .fg(MODAL_ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" ".to_string()),
            ]))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(MODAL_ACCENT))
            .style(Style::default().bg(MODAL_BG));
        let content = block.inner(popup).inner(Margin::new(2, 1));
        f.render_widget(block, popup);
        f.render_widget(Paragraph::new(lines), content);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn masked_input_never_renders_the_value() {
            let mut input = MaskedInput::new();
            for c in "hunter2-secret".chars() {
                input.push(c);
            }
            let rendered = input.render();
            assert_eq!(rendered, "•".repeat(14));
            assert!(!rendered.contains("hunter"));
            let dbg = format!("{input:?}");
            assert!(!dbg.contains("hunter"));
        }

        #[test]
        fn form_flow_name_scope_value_submit() {
            let mut form = SecretsForm::new();
            for c in "MY_KEY".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            assert_eq!(form.step, FormStep::Scope);
            form.on_key(FormKey::Enter);
            assert_eq!(form.step, FormStep::Value);
            for c in "s3cr3t".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            let (name, scope, value) = form.take_submission().expect("submission");
            assert_eq!(name, "MY_KEY");
            assert_eq!(scope, SecretScope::Provider);
            assert_eq!(value.expose(), "s3cr3t");
            assert!(form.value.is_empty());
        }

        #[test]
        fn form_render_never_contains_value() {
            let mut form = SecretsForm::new();
            for c in "MY_KEY".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            form.on_key(FormKey::Enter);
            for c in "do-not-show-me".chars() {
                form.on_key(FormKey::Char(c));
            }
            let joined = form.render_lines().join("\n");
            assert!(!joined.contains("do-not-show-me"));
            assert!(joined.contains("•"));
        }

        #[test]
        fn retry_clears_value_and_returns_to_value_step() {
            let mut form = SecretsForm::new();
            for c in "K".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            form.on_key(FormKey::Enter);
            for c in "bad".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            let _ = form.take_submission();
            form.set_outcome(SubmitOutcome::Failed(
                "provider returned HTTP 401".to_string(),
            ));
            form.retry();
            assert_eq!(form.step, FormStep::Value);
            assert!(form.value.is_empty());
            assert!(form.outcome.is_none());
        }

        #[test]
        fn name_rejects_non_env_characters() {
            let mut form = SecretsForm::new();
            for c in "A-B C".chars() {
                form.on_key(FormKey::Char(c));
            }
            assert_eq!(form.name, "ABC");
        }

        /// plain text of the styled modal lines, for assertions that do
        /// not need a terminal
        fn modal_plain(form: &SecretsForm, width: u16) -> Vec<String> {
            form.modal_lines(width)
                .into_iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect()
        }

        #[test]
        fn modal_lines_never_exceed_the_content_width() {
            let form = SecretsForm::new();
            for width in [20u16, 30, 40, 52] {
                for line in modal_plain(&form, width) {
                    assert!(
                        line.chars().count() <= width as usize,
                        "width {width}: {line:?} overflows"
                    );
                }
            }
        }

        #[test]
        fn modal_lines_wrap_the_description() {
            let lines = modal_plain(&SecretsForm::new(), 20);
            // the description is the first lines, wrapped, never clipped
            assert!(lines[0].contains("Values are masked"));
            assert!(
                lines.iter().any(|l| l.contains("never in config.")),
                "description must wrap, not clip: {lines:?}"
            );
            assert!(!lines.iter().any(|l| l.contains("never sh")));
        }

        #[test]
        fn modal_lines_mark_only_the_active_field() {
            let mut form = SecretsForm::new();
            for c in "MY_KEY".chars() {
                form.on_key(FormKey::Char(c));
            }
            // Name step: the name row carries ▸ and █, the scope row does not
            let lines = modal_plain(&form, 52);
            let name_row = lines.iter().find(|l| l.contains("MY_KEY")).unwrap();
            assert!(name_row.starts_with("▸ ") && name_row.ends_with('█'));
            assert!(!lines
                .iter()
                .any(|l| l.contains("[● provider]") && l.starts_with("▸ ")));
            // Scope step: the marker moves to the pills
            form.on_key(FormKey::Enter);
            let lines = modal_plain(&form, 52);
            let pill_row = lines.iter().find(|l| l.contains("[● provider]")).unwrap();
            assert!(pill_row.starts_with("▸ "));
            assert!(!lines
                .iter()
                .any(|l| l.contains("MY_KEY") && l.starts_with("▸ ")));
            // Value step: the marker moves to the masked value row
            form.on_key(FormKey::Enter);
            for c in "abc".chars() {
                form.on_key(FormKey::Char(c));
            }
            let lines = modal_plain(&form, 52);
            let value_row = lines.iter().find(|l| l.contains("•••")).unwrap();
            assert!(value_row.starts_with("▸ ") && value_row.ends_with('█'));
        }

        #[test]
        fn modal_lines_show_the_real_scopes_as_pills() {
            let lines = modal_plain(&SecretsForm::new(), 52);
            let joined = lines.join("\n");
            for pill in [
                "[● provider]",
                "[○ mcp]",
                "[○ browser_vault]",
                "[○ bot_token]",
                "[○ custom]",
            ] {
                assert!(joined.contains(pill), "missing pill {pill}: {joined}");
            }
            assert!(!joined.contains("global"));
            assert!(!joined.contains("workspace"));
            // no inline keybind hint cluttering the scope row
            assert!(!joined.contains("Tab/Up/Down"));
        }

        #[test]
        fn modal_lines_tail_long_values_and_keep_the_cursor_visible() {
            let mut form = SecretsForm::new();
            for c in "K".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            form.on_key(FormKey::Enter);
            for _ in 0..100 {
                form.on_key(FormKey::Char('x'));
            }
            let lines = modal_plain(&form, 40);
            for line in &lines {
                assert!(line.chars().count() <= 40, "{line:?} overflows");
            }
            let value_row = lines.iter().find(|l| l.contains('•')).unwrap();
            assert_eq!(value_row.chars().count(), 40);
            assert!(value_row.ends_with('█'));
            assert!(value_row.chars().all(|c| "•▸█ ".contains(c)));
        }

        #[test]
        fn modal_lines_never_contain_the_value() {
            let mut form = SecretsForm::new();
            for c in "MY_KEY".chars() {
                form.on_key(FormKey::Char(c));
            }
            form.on_key(FormKey::Enter);
            form.on_key(FormKey::Enter);
            for c in "do-not-show-me".chars() {
                form.on_key(FormKey::Char(c));
            }
            let joined = modal_plain(&form, 52).join("\n");
            assert!(!joined.contains("do-not-show-me"));
            assert!(joined.contains('•'));
        }

        #[test]
        fn modal_renders_centered_with_a_title_and_no_clipped_text() {
            use ratatui::{backend::TestBackend, Terminal};
            let mut form = SecretsForm::new();
            for c in "MY_KEY".chars() {
                form.on_key(FormKey::Char(c));
            }
            let mut term = Terminal::new(TestBackend::new(60, 30)).unwrap();
            term.draw(|f| render_secret_modal(f, f.area(), &form))
                .unwrap();
            let buf = term.backend().buffer().clone();
            let mut joined = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    joined.push_str(buf[(x, y)].symbol());
                }
                joined.push('\n');
            }
            assert!(joined.contains("Add Secret"), "missing title");
            assert!(joined.contains("MY_KEY"), "missing typed name");
            assert!(joined.contains("[● provider]"), "missing scope pill");
            assert!(
                joined.contains('╭') && joined.contains('╮'),
                "missing rounded border"
            );
            // the description renders in full, never clipped mid-word
            assert!(joined.contains("never in config."));
            assert!(!joined.contains("never sh"));
        }

        #[test]
        fn visible_tail_keeps_the_end_of_a_long_string() {
            assert_eq!(visible_tail("abcdef", 10), "abcdef");
            assert_eq!(visible_tail("abcdef", 3), "def");
            assert_eq!(visible_tail("aéb✕d", 2), "✕d");
        }
    }
}

pub mod oauth {
    //! `pantheon oauth`: connect hosted apps via local OAuth2.
    //!
    //! tokens live in local durable vaults (OS keychain, else the encrypted file
    //! vault) - no server side. client ids come from `PANTHEON_OAUTH_<APP>_CLIENT_ID`;
    //! every flow is the RFC 8252 public-client loopback flow with PKCE S256, so
    //! no client secret is needed (notion additionally honors
    //! `PANTHEON_OAUTH_NOTION_CLIENT_SECRET` for confidential integrations).
    //!
    //! nothing here prints token material - status shows presence, scopes, expiry only.

    use pantheon_secrets::{oauth, SecretsBroker};
    use std::time::{Duration, SystemTime};

    /// `pantheon oauth <login|status|logout> [app]`; `args[0]` argv[0],
    /// `args[1]` verb, `args[2]` subcommand - same shape as `cmd_gateway`
    pub fn cmd_oauth(args: &[String]) {
        match args.get(2).map(String::as_str) {
            Some("login") => cmd_login(args.get(3).map(String::as_str)),
            Some("status") => cmd_status(),
            Some("logout") => cmd_logout(args.get(3).map(String::as_str)),
            _ => {
                eprintln!("usage: pantheon oauth <login|status|logout> [app]");
                eprintln!("  apps: github, google, notion, spotify");
                std::process::exit(2);
            }
        }
    }

    fn broker() -> SecretsBroker {
        SecretsBroker::durable(&crate::terminal::data_dir()).unwrap_or_else(|e| {
            eprintln!("oauth: cannot open secret store: {e}");
            std::process::exit(1);
        })
    }

    /// non-exiting variants for the TUI: the CLI helpers above print and
    /// `process::exit` on error, which would kill (or corrupt the screen of) a
    /// running TUI. the TUI dispatch arm uses these and reports via transcript
    /// status lines instead
    fn broker_result() -> Result<SecretsBroker, String> {
        SecretsBroker::durable(&crate::terminal::data_dir())
            .map_err(|e| format!("cannot open secret store: {e}"))
    }

    fn resolve_app_result(app: Option<&str>) -> Result<oauth::OAuthProvider, String> {
        let id = app.unwrap_or("").to_lowercase();
        oauth::provider(&id).ok_or_else(|| {
            format!("unknown oauth app '{id}'; choose github, google, notion, or spotify")
        })
    }

    /// one status line per provider, or an error string. shared by the CLI
    /// `status` (which prints) and the TUI `/oauth status` arm
    pub fn status_lines() -> Result<Vec<String>, String> {
        let broker = broker_result()?;
        let store = oauth::OAuthStore::new(&broker);
        let mut out = Vec::new();
        for prov in oauth::PROVIDERS {
            match store.status(prov.id) {
                Ok(s) if s.connected => {
                    let scopes = if s.scopes.is_empty() {
                        "(none required)".to_string()
                    } else {
                        s.scopes.join(" ")
                    };
                    out.push(format!(
                        "{}: connected (scopes: {scopes}; expires {})",
                        prov.id,
                        describe_expiry(s.expires_at)
                    ));
                }
                Ok(_) => out.push(format!("{}: not connected", prov.id)),
                Err(e) => return Err(format!("{}: status error: {e}", prov.id)),
            }
        }
        Ok(out)
    }

    /// disconnect one app, returning the report line or an error string
    pub fn logout_line(app: Option<&str>) -> Result<String, String> {
        let prov = resolve_app_result(app)?;
        let broker = broker_result()?;
        let store = oauth::OAuthStore::new(&broker);
        store
            .delete(prov.id)
            .map(|_| format!("{}: disconnected", prov.id))
            .map_err(|e| format!("oauth: logout failed: {e}"))
    }

    fn resolve_app(app: Option<&str>) -> oauth::OAuthProvider {
        let id = app.unwrap_or("").to_lowercase();
        oauth::provider(&id).unwrap_or_else(|| {
            eprintln!("unknown oauth app '{id}'; choose github, google, notion, or spotify");
            std::process::exit(2);
        })
    }

    /// where the oauth client comes from and which redirect URI to allowlist
    /// (any 127.0.0.1 port works for loopback; exact URI printed at login)
    fn registration_hint(prov: oauth::OAuthProvider) -> &'static str {
        match prov.id {
            "github" => "GitHub Settings > Developer settings > OAuth Apps (Authorization callback URL: http://127.0.0.1)",
            "google" => "Google Cloud Console > APIs & Services > Credentials > OAuth client ID, application type Desktop",
            "notion" => "Notion Developers > your integration > Distribution: public, add http://127.0.0.1 as a redirect URI",
            "spotify" => "Spotify Developer Dashboard > your app > Settings > add http://127.0.0.1 as a redirect URI",
            _ => "your provider's developer console",
        }
    }

    fn cmd_login(app: Option<&str>) {
        let prov = resolve_app(app);
        let client_id = std::env::var(prov.client_id_env)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                eprintln!(
                    "missing {}: create an OAuth client first.",
                    prov.client_id_env
                );
                eprintln!("  {}", registration_hint(prov));
                eprintln!(
                    "then run: {}=YOUR_CLIENT_ID pantheon oauth login {}",
                    prov.client_id_env, prov.id
                );
                std::process::exit(2);
            });
        let broker = broker();
        match oauth::login_flow(prov, &client_id) {
            Ok(token) => {
                let store = oauth::OAuthStore::new(&broker);
                if let Err(e) = store.save(prov.id, &token) {
                    eprintln!("oauth: failed to store token: {e}");
                    std::process::exit(1);
                }
                let scopes = if token.scopes.is_empty() {
                    "(none required)".to_string()
                } else {
                    token.scopes.join(" ")
                };
                println!("{} connected (scopes: {scopes})", prov.display);
            }
            Err(e) => {
                eprintln!("oauth: login failed: {e}");
                std::process::exit(1);
            }
        }
    }

    fn describe_expiry(expires_at: Option<SystemTime>) -> String {
        match expires_at {
            None => "never".to_string(),
            Some(t) => match t.duration_since(SystemTime::now()) {
                Ok(d) => format!("in {}", human_duration(d)),
                Err(_) => "expired".to_string(),
            },
        }
    }

    fn human_duration(d: Duration) -> String {
        let secs = d.as_secs();
        if secs < 90 {
            format!("{secs}s")
        } else if secs < 5400 {
            format!("{}m", secs / 60)
        } else if secs < 172_800 {
            format!("{}h", secs / 3600)
        } else {
            format!("{}d", secs / 86_400)
        }
    }

    fn cmd_status() {
        match status_lines() {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }

    fn cmd_logout(app: Option<&str>) {
        match logout_line(app) {
            Ok(line) => println!("{line}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
}

pub mod backup {
    //! `pantheon backup`: atomic snapshots of every SQLite db pantheon owns,
    //! plus restore.
    //!
    //! snapshots go to `<data_dir>/backups/<UTC-timestamp>/` (`--dir`
    //! overrides), one file per db plus `manifest.json`. each snapshot is
    //! `VACUUM INTO`, so it's transactionally consistent even while the
    //! gateway or a session is writing.
    //!
    //! recommended schedule (a scheduled job runs agent task text, so the job
    //! is a task that runs the verb):
    //!   pantheon schedule "run `pantheon backup` in the shell" --every 24h --deliver log

    use std::path::{Path, PathBuf};

    pub fn usage() -> &'static str {
        "usage: pantheon backup [--dir DIR] [--list] [--restore DIR --yes]\n\
         \n\
         Snapshot every SQLite database under the data dir (ledger, memory,\n\
         collaboration, claims, ideas, ...) into backups/<UTC-timestamp>/ via\n\
         atomic VACUUM INTO copies, with a manifest.json per backup.\n\
         \n\
         --dir DIR       backup root (default: <data_dir>/backups)\n\
         --list          list existing backups, newest first\n\
         --restore DIR   copy a backup's databases back over the live ones.\n\
                         Destructive: requires --yes, and stop every Pantheon\n\
                         process first (serve, gateway, sessions).\n\
         \n\
         usage: pantheon backup import <archive.tar.gz> [--name <name>]\n\
         \n\
         Install a profile archive (a gzip tarball holding profile.toml\n\
         at its root) as a new agent profile. The name comes from --name\n\
         or the archive file name; an existing profile is never\n\
         overwritten, and 'default' cannot be imported as. Writes the\n\
         profile into config.toml and a `pantheon-<name>` launcher into\n\
         <data_dir>/bin.\n\
         \n\
         Recommended schedule:\n\
           pantheon schedule \"run `pantheon backup` in the shell\" --every 24h --deliver log"
    }

    fn utc_stamp() -> String {
        // no chrono in this crate; UTC from the system clock, formatted by hand
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // days since epoch -> civil date (Howard Hinnant's algorithm)
        let days = (secs / 86400) as i64;
        let z = days + 719468;
        let era = z.div_euclid(146097);
        let doe = z.rem_euclid(146097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        let t = secs % 86400;
        let hh = t / 3600;
        let mm = (t % 3600) / 60;
        let ss = t % 60;
        format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
    }

    fn stamp_dir_name() -> String {
        utc_stamp().replace([':', '-'], "").replace('T', "-")
    }

    fn manifest(_backup_dir: &Path, files: &[(String, u64)]) -> String {
        let entries: Vec<String> = files
            .iter()
            .map(|(n, b)| format!("    {{\"name\": \"{n}\", \"bytes\": {b}}}"))
            .collect();
        format!(
            "{{\n  \"created_utc\": \"{}\",\n  \"pantheon_version\": \"{}\",\n  \"files\": [\n{}\n  ]\n}}\n",
            utc_stamp(),
            env!("CARGO_PKG_VERSION"),
            entries.join(",\n")
        )
    }

    fn list_backups(root: &Path) {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir() && p.join("manifest.json").is_file())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        dirs.reverse();
        if dirs.is_empty() {
            println!("no backups in {}", root.display());
            return;
        }
        for d in dirs {
            let name = d.file_name().unwrap_or_default().to_string_lossy();
            let manifest_text =
                std::fs::read_to_string(d.join("manifest.json")).unwrap_or_default();
            let created: String = manifest_text
                .lines()
                .find_map(|l| {
                    let l = l.trim();
                    l.strip_prefix("\"created_utc\":")
                        .map(|v| v.trim().trim_matches(['"', ',', ' ']).to_string())
                })
                .unwrap_or_default();
            let count = manifest_text.matches("\"name\":").count();
            println!("{name}  {created}  {count} databases");
        }
    }

    fn cmd_restore(dir: &str, yes: bool, data_dir: &Path) {
        let src = PathBuf::from(dir);
        let manifest_path = src.join("manifest.json");
        if !manifest_path.is_file() {
            eprintln!("backup: {dir} is not a pantheon backup (no manifest.json)");
            std::process::exit(1);
        }
        if !yes {
            eprintln!("backup: --restore overwrites the live databases.");
            eprintln!("stop every Pantheon process first (serve, gateway, sessions),");
            eprintln!("then re-run with --yes to confirm.");
            std::process::exit(2);
        }
        // refuse while a live db looks open-for-write by someone else:
        // best-effort guard, not a lock - operator stops the processes
        let manifest_text = std::fs::read_to_string(&manifest_path).unwrap_or_else(|e| {
            eprintln!("backup: cannot read {}: {e}", manifest_path.display());
            std::process::exit(1);
        });
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest_text).unwrap_or_else(|e| {
                eprintln!("backup: cannot parse {}: {e}", manifest_path.display());
                std::process::exit(1);
            });
        let mut names: Vec<String> = Vec::new();
        for f in manifest
            .get("files")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            if let Some(n) = f.get("name").and_then(|v| v.as_str()) {
                names.push(n.to_string());
            }
        }
        if names.is_empty() {
            eprintln!("backup: manifest lists no databases; nothing to restore");
            std::process::exit(1);
        }
        for name in &names {
            // stay inside the backup dir: manifest names are plain file names
            if name.contains('/') || name.contains('\\') || name == "manifest.json" {
                eprintln!("backup: refusing suspicious manifest entry {name:?}");
                std::process::exit(1);
            }
            let from = src.join(name);
            let to = data_dir.join(name);
            if !from.is_file() {
                eprintln!("backup: backup is missing {name}; aborting (nothing restored)");
                std::process::exit(1);
            }
            pantheon_storage::backup::restore_db(&from, &to).unwrap_or_else(|e| {
                eprintln!("backup: {e}");
                std::process::exit(1);
            });
            println!("restored {name}");
        }
        println!("restore complete from {}", src.display());
    }

    /// A profile archive installed by `pantheon backup import`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ImportedProfile {
        /// The profile name, from `--name` or the archive file name.
        pub name: String,
        /// The shell wrapper written for it (`<data_dir>/bin/pantheon-<name>`).
        pub wrapper: PathBuf,
        /// The config file the profile was written into.
        pub config_path: PathBuf,
    }

    /// Name an archive infers when `--name` is absent: the file stem
    /// with the `.tar.gz` / `.tgz` suffix stripped.
    pub fn infer_profile_name(archive: &Path) -> Option<String> {
        let file = archive.file_name()?.to_string_lossy().into_owned();
        let stem = file
            .strip_suffix(".tar.gz")
            .or_else(|| file.strip_suffix(".tgz"))?;
        if stem.is_empty() {
            None
        } else {
            Some(stem.to_string())
        }
    }

    /// Install a profile archive as a new agent profile.
    ///
    /// The archive is a gzip tarball holding `profile.toml` at its root:
    /// one agent identity (the fields of an `[agents.<name>]` table, or
    /// the same fields under an `[agent]` table). The name comes from
    /// `--name` or the archive file name. The import refuses to
    /// overwrite an existing profile. On success the profile lands in config.toml and
    /// a shell wrapper `<data_dir>/bin/pantheon-<name>` launches it
    /// (`pantheon --profile <name>`); the wrapper is only written when
    /// no file already sits at that path.
    ///
    /// Archive members are listed and checked before anything is
    /// extracted, so a hostile archive cannot carry absolute paths or
    /// `..` members out of the staging dir.
    pub fn import_profile_archive(
        archive: &Path,
        name_override: Option<&str>,
        data_dir: &Path,
    ) -> Result<ImportedProfile, String> {
        if !archive.is_file() {
            return Err(format!(
                "backup import: no such archive {}",
                archive.display()
            ));
        }
        let name = match name_override {
            Some(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => infer_profile_name(archive).ok_or_else(|| {
                format!(
                    "backup import: cannot infer a profile name from {} (use --name <name>)",
                    archive.display()
                )
            })?,
        };
        // "default" names the anonymous profile; an imported profile
        // under that name would shadow it everywhere a profile is
        // resolved by name.
        if name == "default" {
            return Err(
                "backup import: \"default\" is reserved for the anonymous profile;                  import under another name with --name <name>"
                    .to_string(),
            );
        }
        if !pantheon_api::agent_profile::AgentProfile::is_slug(&name) {
            return Err(format!(
                "backup import: {name:?} is not a valid profile name (lowercase letters, digits and hyphens only)"
            ));
        }
        let list = std::process::Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .map_err(|e| {
                format!("backup import: could not run `tar` ({e}); install tar and re-run")
            })?;
        if !list.status.success() {
            return Err(format!(
                "backup import: `tar` could not list {} (not a gzip tarball?)",
                archive.display()
            ));
        }
        // Reject symlink, hardlink, device, fifo and other special members:
        // only regular files and directories may be extracted.
        let types = std::process::Command::new("tar")
            .arg("-tvzf")
            .arg(archive)
            .output()
            .map_err(|e| {
                format!("backup import: could not run `tar` ({e}); install tar and re-run")
            })?;
        if !types.status.success() {
            return Err(format!(
                "backup import: `tar` could not list {} (not a gzip tarball?)",
                archive.display()
            ));
        }
        for line in String::from_utf8_lossy(&types.stdout).lines() {
            let kind = line.as_bytes().first().copied();
            if !matches!(kind, Some(b'-') | Some(b'd')) {
                return Err(format!(
                    "backup import: archive member is not a regular file or directory: {:?}",
                    line.trim_end()
                ));
            }
        }
        let mut has_profile = false;
        for line in String::from_utf8_lossy(&list.stdout).lines() {
            let entry = line.trim();
            if entry.is_empty() {
                continue;
            }
            if entry.starts_with('/') || entry.starts_with('\\') {
                return Err(format!("backup import: absolute archive member {entry:?}"));
            }
            if entry.split(['/', '\\']).any(|seg| seg == "..") {
                return Err(format!(
                    "backup import: archive member escapes its directory: {entry:?}"
                ));
            }
            if entry == "profile.toml" || entry == "./profile.toml" {
                has_profile = true;
            }
        }
        if !has_profile {
            return Err(format!(
                "backup import: {} has no profile.toml at its root",
                archive.display()
            ));
        }
        // Refuse before extracting: an existing profile must never be
        // half-replaced by an import that later fails.
        let mut cfg = pantheon_api::config::Config::load_for_save(data_dir)
            .map_err(|e| format!("backup import: cannot read config: {}", e.cause))?;
        if cfg.agents.contains_key(&name) {
            return Err(format!(
                "backup import: profile {name:?} already exists - refusing to overwrite"
            ));
        }
        let stage = data_dir
            .join("profiles")
            .join(format!(".import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage)
            .map_err(|e| format!("backup import: cannot create {}: {e}", stage.display()))?;
        let extracted = (|| -> Result<PathBuf, String> {
            let status = std::process::Command::new("tar")
                .arg("-xzf")
                .arg(archive)
                .arg("-C")
                .arg(&stage)
                .status()
                .map_err(|e| format!("backup import: could not run `tar` ({e})"))?;
            if !status.success() {
                return Err(format!(
                    "backup import: `tar` could not extract {}",
                    archive.display()
                ));
            }
            let profile_path = stage.join("profile.toml");
            if !profile_path.is_file() {
                return Err(format!(
                    "backup import: {} has no profile.toml at its root",
                    archive.display()
                ));
            }
            Ok(profile_path)
        })();
        let profile_path = match extracted {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return Err(e);
            }
        };
        let text = match std::fs::read_to_string(&profile_path) {
            Ok(t) => t,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return Err(format!(
                    "backup import: cannot read {}: {e}",
                    profile_path.display()
                ));
            }
        };
        let profile: pantheon_api::agent_profile::AgentProfile = match toml::from_str(&text)
            .or_else(|_| {
                #[derive(serde::Deserialize)]
                struct Wrapped {
                    agent: pantheon_api::agent_profile::AgentProfile,
                }
                toml::from_str::<Wrapped>(&text).map(|w| w.agent)
            }) {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return Err(format!(
                    "backup import: profile.toml does not describe an agent profile: {e}"
                ));
            }
        };
        cfg.agents.insert(name.clone(), profile);
        if let Err(e) = cfg.profile_registry() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!(
                "backup import: profile {name:?} is not usable: {e}"
            ));
        }
        if let Err(e) = cfg.save(data_dir) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!("backup import: cannot save config: {}", e.cause));
        }
        let config_path = pantheon_api::config::Config::path(data_dir);
        // The wrapper is the launchable half: `pantheon-<name>` runs
        // this profile. Written only when the name is free, so an
        // import never clobbers a wrapper the operator placed by hand.
        let bin_dir = data_dir.join("bin");
        let wrapper = bin_dir.join(format!("pantheon-{name}"));
        if wrapper.exists() {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!(
                "backup import: wrapper {} already exists - profile {name:?} was saved, but no wrapper was written",
                wrapper.display()
            ));
        }
        if let Err(e) = std::fs::create_dir_all(&bin_dir) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!(
                "backup import: cannot create {}: {e}",
                bin_dir.display()
            ));
        }
        let script = format!(
            "#!/bin/sh\n# profile launcher installed by `pantheon backup import`\nexec pantheon --profile {name} \"$@\"\n"
        );
        if let Err(e) = std::fs::write(&wrapper, script) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!(
                "backup import: cannot write {}: {e}",
                wrapper.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755));
        }
        let _ = std::fs::remove_dir_all(&stage);
        Ok(ImportedProfile {
            name,
            wrapper,
            config_path,
        })
    }

    pub fn cmd_backup(args: &[String]) {
        if args.iter().any(|a| a == "--help" || a == "-h") {
            println!("{}", usage());
            return;
        }
        let flag_val = |name: &str| {
            let mut it = args.iter().peekable();
            while let Some(a) = it.next() {
                if a == name {
                    return it.next().cloned();
                }
                if let Some(v) = a.strip_prefix(&format!("{name}=")) {
                    return Some(v.to_string());
                }
            }
            None
        };
        // `pantheon backup import <archive.tar.gz> [--name <name>]`: CLI
        // only, installing a profile archive as a new profile.
        if args.get(2).map(String::as_str) == Some("import") {
            let Some(archive) = args.get(3).cloned() else {
                eprintln!("backup import: an archive path is required");
                eprintln!("{}", usage());
                std::process::exit(2);
            };
            if archive.starts_with("--") {
                eprintln!("backup import: an archive path is required (got {archive:?})");
                eprintln!("{}", usage());
                std::process::exit(2);
            }
            let data_dir = crate::terminal::data_dir();
            match import_profile_archive(
                std::path::Path::new(&archive),
                flag_val("--name").as_deref(),
                &data_dir,
            ) {
                Ok(imported) => {
                    println!(
                        "imported profile {:?} into {}",
                        imported.name,
                        imported.config_path.display()
                    );
                    println!(
                        "wrapper: {} (run it, or pantheon --profile {})",
                        imported.wrapper.display(),
                        imported.name
                    );
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        let data_dir = crate::terminal::data_dir();
        let root = flag_val("--dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("backups"));

        if args.iter().any(|a| a == "--list") {
            list_backups(&root);
            return;
        }
        if let Some(dir) = flag_val("--restore") {
            let yes = args.iter().any(|a| a == "--yes");
            cmd_restore(&dir, yes, &data_dir);
            return;
        }
        if let Some(other) = args.iter().skip(2).find(|a| a.starts_with("--")) {
            eprintln!("backup: unknown flag '{other}'");
            eprintln!("{}", usage());
            std::process::exit(2);
        }

        let dbs = pantheon_storage::backup::discover_dbs(&data_dir);
        if dbs.is_empty() {
            println!("no databases found under {}", data_dir.display());
            return;
        }
        let dest = root.join(stamp_dir_name());
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dest) {
            eprintln!("backup: cannot create {}: {e}", dest.display());
            std::process::exit(1);
        }
        let mut files: Vec<(String, u64)> = Vec::new();
        for src in &dbs {
            let name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let target = dest.join(&name);
            match pantheon_storage::backup::snapshot_db(src, &target) {
                Ok(()) => {
                    let bytes = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                    println!("snapshotted {name} ({bytes} bytes)");
                    files.push((name, bytes));
                }
                Err(e) => {
                    eprintln!("backup: {e}");
                    std::process::exit(1);
                }
            }
        }
        if let Err(e) = std::fs::write(dest.join("manifest.json"), manifest(&dest, &files)) {
            eprintln!("backup: snapshots taken but manifest failed: {e}");
            std::process::exit(1);
        }
        println!("backup complete: {}", dest.display());
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Build a profile archive in a temp dir: `profile.toml` at the
        /// root, packed with the system `tar` the import itself uses.
        fn make_archive(dir: &Path, file_name: &str, profile_toml: &str) -> PathBuf {
            let src = dir.join("src");
            std::fs::create_dir_all(&src).expect("src dir");
            std::fs::write(src.join("profile.toml"), profile_toml).expect("profile.toml");
            let archive = dir.join(file_name);
            let status = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&src)
                .arg("profile.toml")
                .status()
                .expect("tar runs");
            assert!(status.success(), "tar must pack the test archive");
            archive
        }

        fn data_dir(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-backup-import-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("data dir");
            dir
        }

        #[test]
        fn infer_profile_name_strips_the_archive_suffix() {
            assert_eq!(
                infer_profile_name(Path::new("/tmp/scout.tar.gz")).as_deref(),
                Some("scout")
            );
            assert_eq!(
                infer_profile_name(Path::new("/tmp/scout.tgz")).as_deref(),
                Some("scout")
            );
            assert_eq!(infer_profile_name(Path::new("/tmp/scout.zip")), None);
            assert_eq!(infer_profile_name(Path::new("/tmp/.tar.gz")), None);
        }

        #[test]
        fn import_installs_profile_and_wrapper() {
            let tmp = data_dir("ok");
            let archive = make_archive(
                &tmp,
                "scout.tar.gz",
                "display_name = \"Scout\"\nmodel = \"gpt-4o\"\n",
            );
            let imported = import_profile_archive(&archive, None, &tmp).expect("import succeeds");
            assert_eq!(imported.name, "scout");
            assert!(imported.wrapper.is_file(), "wrapper must exist");
            let script = std::fs::read_to_string(&imported.wrapper).expect("wrapper reads");
            assert!(script.contains("pantheon --profile scout"), "{script}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&imported.wrapper)
                    .expect("wrapper metadata")
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o111, 0o111, "wrapper must be executable");
            }
            let cfg = pantheon_api::config::Config::load(&tmp).expect("config loads");
            assert!(
                cfg.agents.contains_key("scout"),
                "profile must be in config"
            );
            assert_eq!(cfg.agents["scout"].display_name.as_deref(), Some("Scout"));
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn import_refuses_an_existing_profile_and_default() {
            let tmp = data_dir("refuse");
            let archive = make_archive(&tmp, "scout.tar.gz", "display_name = \"Scout\"\n");
            import_profile_archive(&archive, None, &tmp).expect("first import succeeds");
            let again = import_profile_archive(&archive, None, &tmp);
            assert!(again.is_err(), "second import must refuse");
            assert!(
                again.unwrap_err().contains("already exists"),
                "refusal must name the existing profile"
            );
            let as_default = import_profile_archive(&archive, Some("default"), &tmp);
            assert!(as_default.is_err(), "default must refuse");
            assert!(
                as_default.unwrap_err().contains("default"),
                "refusal must name default"
            );
            let bad_name = import_profile_archive(&archive, Some("Not A Slug"), &tmp);
            assert!(bad_name.is_err(), "a non-slug name must refuse");
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn import_rejects_archives_without_a_profile() {
            let tmp = data_dir("noprofile");
            let src = tmp.join("src");
            std::fs::create_dir_all(&src).expect("src dir");
            std::fs::write(src.join("notes.txt"), "not a profile").expect("notes");
            let archive = tmp.join("empty.tar.gz");
            let status = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&src)
                .arg("notes.txt")
                .status()
                .expect("tar runs");
            assert!(status.success());
            let err = import_profile_archive(&archive, None, &tmp).unwrap_err();
            assert!(err.contains("profile.toml"), "{err}");
            assert!(
                !tmp.join("config.toml").exists(),
                "a rejected import must not write config"
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn import_with_explicit_name_beats_the_file_name() {
            let tmp = data_dir("named");
            let archive = make_archive(&tmp, "whatever.tar.gz", "display_name = \"Renamed\"\n");
            let imported = import_profile_archive(&archive, Some("renamed"), &tmp)
                .expect("named import succeeds");
            assert_eq!(imported.name, "renamed");
            let cfg = pantheon_api::config::Config::load(&tmp).expect("config loads");
            assert!(cfg.agents.contains_key("renamed"));
            assert!(!cfg.agents.contains_key("whatever"));
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
}

pub mod checkpoint {
    //! `/checkpoint`, `/checkpoints`, `/restore` - named durable session snapshots.
    //!
    //! a checkpoint is a `CheckpointCreated { run_id, turn_id, name }` ledger
    //! event: append-only and durable across restarts, following the
    //! `TurnRewound` pattern. `/restore` rewinds to a checkpoint by emitting
    //! `TurnRewound` at the first turn *after* the checkpoint's turn, reusing
    //! the same marker-then-truncate path as double-Esc rewind.
    //!
    //! the pure cores (`effective_turn_ids`, `list_checkpoints`, `plan_restore`)
    //! operate on replayed ledger entries so they're directly testable.

    use pantheon_api::events::Event;
    use pantheon_storage::LedgerEntry;
    use std::sync::Arc;

    use crate::session::{BlockKind, TuiState};
    use pantheon_runtime::session::Session;

    /// one checkpoint as listed by `/checkpoints`
    ///
    /// `turn_no` is 1-based in the effective (post-rewind) turn order; `0`
    /// means the checkpoint's turn is no longer in the effective history
    /// (it was rewound over) and it cannot be restored
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CheckpointInfo {
        pub name: String,
        pub turn_id: String,
        pub turn_no: usize,
    }

    /// a validated restore: what to rewind and where to truncate the view
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RestorePlan {
        pub name: String,
        /// 1-based turn number kept (the checkpoint's turn).
        pub keep_turn_no: usize,
        /// 1-based turn number of the first dropped turn.
        pub drop_from_turn_no: usize,
        /// turn id to use in the `TurnRewound` marker: the first turn after the
        /// checkpoint. naming it (rather than the checkpoint turn) keeps the
        /// checkpoint turn itself in the replay
        pub rewind_target: String,
        pub dropped: usize,
    }

    /// turn ids of the effective history, in order (1-based by position)
    pub fn effective_turn_ids(entries: &[LedgerEntry]) -> Vec<String> {
        entries
            .iter()
            .filter_map(|e| match &e.event {
                Event::TurnStarted { turn_id, .. } => Some(turn_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// all checkpoints in the effective history, oldest first
    ///
    /// `turn_no == 0` means the checkpoint's turn is not in the supplied entries.
    /// only happens for raw (un-replayed) entries: on `/checkpoints` the entries
    /// come from `replay()`, which applies `TurnRewound` by truncating at the
    /// rewound turn - so a checkpoint rewound over vanishes from the list instead
    /// of showing `turn_no == 0`. the `0` branch stays as the honest answer for
    /// raw-entry callers (and for `plan_restore`'s error path); `/checkpoints`
    /// cannot reach it
    pub fn list_checkpoints(entries: &[LedgerEntry]) -> Vec<CheckpointInfo> {
        let turns = effective_turn_ids(entries);
        entries
            .iter()
            .filter_map(|e| match &e.event {
                Event::CheckpointCreated { name, turn_id, .. } => {
                    let turn_no = turns
                        .iter()
                        .position(|t| t == turn_id)
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    Some(CheckpointInfo {
                        name: name.clone(),
                        turn_id: turn_id.clone(),
                        turn_no,
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// true when a checkpoint with this name exists in the effective history
    pub fn checkpoint_exists(entries: &[LedgerEntry], name: &str) -> bool {
        list_checkpoints(entries).iter().any(|c| c.name == name)
    }

    /// next free auto-name: `cp-1`, `cp-2`, ... (skips taken names)
    pub fn next_auto_name(entries: &[LedgerEntry]) -> String {
        let mut n = list_checkpoints(entries).len() + 1;
        loop {
            let candidate = format!("cp-{n}");
            if !checkpoint_exists(entries, &candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// validate a restore: resolve the checkpoint, ensure its turn is still in
    /// the effective history and there's at least one later turn to drop
    pub fn plan_restore(entries: &[LedgerEntry], name: &str) -> Result<RestorePlan, String> {
        let turns = effective_turn_ids(entries);
        let cp = list_checkpoints(entries)
            .into_iter()
            .find(|c| c.name == name)
            .ok_or_else(|| format!("no checkpoint named '{name}'"))?;
        let idx = turns.iter().position(|t| t == &cp.turn_id).ok_or_else(|| {
            format!("checkpoint '{name}' was rewound over and cannot be restored")
        })?;
        if idx + 1 >= turns.len() {
            return Err(format!("already at checkpoint '{name}'; nothing to rewind"));
        }
        let keep_turn_no = idx + 1;
        Ok(RestorePlan {
            name: name.to_string(),
            keep_turn_no,
            drop_from_turn_no: keep_turn_no + 1,
            rewind_target: turns[idx + 1].clone(),
            dropped: turns.len() - keep_turn_no,
        })
    }

    /// block index of the Nth (1-based) user message in the live view
    fn user_message_block(
        blocks: &[crate::session::TranscriptBlock],
        turn_no: usize,
    ) -> Option<usize> {
        let mut n = 0;
        for (i, b) in blocks.iter().enumerate() {
            if matches!(b.kind, BlockKind::UserMessage(_)) {
                n += 1;
                if n == turn_no {
                    return Some(i);
                }
            }
        }
        None
    }

    fn replay_entries(state: &mut TuiState, session: &Arc<Session>) -> Option<Vec<LedgerEntry>> {
        match session.supervisor.replay(&state.session_id) {
            Ok(e) => Some(e),
            Err(err) => {
                state.add_status(format!("ledger replay failed: {err}"));
                None
            }
        }
    }

    /// `/checkpoint [name]` - snapshot the current turn under a durable name
    pub fn cmd_checkpoint(state: &mut TuiState, session: &Arc<Session>, cmd: &str) {
        if !state.ready || state.active_run.is_some() {
            state.add_status("/checkpoint: wait for the turn to finish".into());
            return;
        }
        let arg = cmd.strip_prefix("/checkpoint").unwrap_or("").trim();
        let entries = match replay_entries(state, session) {
            Some(e) => e,
            None => return,
        };
        let turns = effective_turn_ids(&entries);
        let Some(turn_id) = turns.last().cloned() else {
            state.add_status("/checkpoint: no turn yet to snapshot".into());
            return;
        };
        let name = if arg.is_empty() {
            next_auto_name(&entries)
        } else {
            if arg.contains(char::is_whitespace) || arg.is_empty() {
                state.add_status("usage: /checkpoint [name]  (no spaces in name)".into());
                return;
            }
            arg.to_string()
        };
        if checkpoint_exists(&entries, &name) {
            state.add_status(format!("checkpoint '{name}' already exists"));
            return;
        }
        if let Err(e) = session.supervisor.emit(Event::CheckpointCreated {
            run_id: state.session_id.clone(),
            turn_id,
            name: name.clone(),
        }) {
            state.add_status(format!("/checkpoint: ledger write failed: {e}"));
            return;
        }
        let turn_no = turns.len();
        state.add_status(format!("checkpoint '{name}' saved at turn {turn_no}"));
    }

    /// `/checkpoints` - list checkpoints for this session
    pub fn cmd_checkpoints(state: &mut TuiState, session: &Arc<Session>) {
        let entries = match replay_entries(state, session) {
            Some(e) => e,
            None => return,
        };
        let cps = list_checkpoints(&entries);
        if cps.is_empty() {
            state.add_status("no checkpoints - /checkpoint [name] to save one".into());
            return;
        }
        state.add_status(format!("checkpoints ({}):", cps.len()));
        for cp in cps {
            if cp.turn_no == 0 {
                state.add_status(format!(
                    "  {} - turn rewound over (cannot restore)",
                    cp.name
                ));
            } else {
                state.add_status(format!("  {} - turn {}", cp.name, cp.turn_no));
            }
        }
    }

    /// `/restore <name>` - rewind the session to a checkpoint
    pub fn cmd_restore(state: &mut TuiState, session: &Arc<Session>, cmd: &str) {
        if !state.ready || state.active_run.is_some() || state.pending_approval.is_some() {
            state.add_status("/restore: wait for the turn to finish".into());
            return;
        }
        let name = cmd.strip_prefix("/restore").unwrap_or("").trim();
        if name.is_empty() {
            state.add_status("usage: /restore <name>".into());
            return;
        }
        let entries = match replay_entries(state, session) {
            Some(e) => e,
            None => return,
        };
        let plan = match plan_restore(&entries, name) {
            Ok(p) => p,
            Err(e) => {
                state.add_status(format!("/restore: {e}"));
                return;
            }
        };
        // resolve the view truncation BEFORE emitting the marker: the marker
        // write gates the truncation, and a view that can't be mapped must not
        // leave the ledger ahead of what the operator sees
        let Some(drop_block) = user_message_block(&state.blocks, plan.drop_from_turn_no) else {
            state.add_status(format!(
                "/restore: turn {} not found in view; ledger untouched",
                plan.drop_from_turn_no
            ));
            return;
        };
        crate::session::rewind_to_turn(
            state,
            session,
            &plan.rewind_target,
            drop_block,
            plan.dropped as u32,
            &format!("checkpoint '{}' (turn {})", plan.name, plan.keep_turn_no),
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn entry(seq: i64, event: Event) -> LedgerEntry {
            LedgerEntry {
                id: seq,
                run_id: "r".to_string(),
                seq,
                run_seq: seq,
                version: 1,
                ts_ms: seq * 1000,
                event,
            }
        }

        fn turn(turn_id: &str) -> Event {
            Event::TurnStarted {
                run_id: "r".to_string(),
                turn_id: turn_id.to_string(),
            }
        }

        fn checkpoint(name: &str, turn_id: &str) -> Event {
            Event::CheckpointCreated {
                run_id: "r".to_string(),
                turn_id: turn_id.to_string(),
                name: name.to_string(),
            }
        }

        fn history() -> Vec<LedgerEntry> {
            vec![
                entry(1, turn("t1")),
                entry(2, checkpoint("cp-a", "t1")),
                entry(3, turn("t2")),
                entry(4, checkpoint("cp-b", "t2")),
                entry(5, turn("t3")),
            ]
        }

        #[test]
        fn list_checkpoints_numbers_in_effective_order() {
            let cps = list_checkpoints(&history());
            assert_eq!(cps.len(), 2);
            assert_eq!(cps[0].turn_no, 1);
            assert_eq!(cps[1].turn_no, 2);
            assert!(checkpoint_exists(&history(), "cp-a"));
            assert!(!checkpoint_exists(&history(), "cp-z"));
        }

        #[test]
        fn list_checkpoints_zero_for_turn_missing_from_raw_entries() {
            // raw entries (no replay truncation): checkpoint whose turn is absent
            // reports turn_no == 0 instead of being dropped
            let entries = vec![entry(1, checkpoint("cp-orphan", "t9"))];
            let cps = list_checkpoints(&entries);
            assert_eq!(cps.len(), 1);
            assert_eq!(cps[0].turn_no, 0);
        }

        #[test]
        fn plan_restore_keeps_checkpoint_turn_and_drops_later() {
            let plan = plan_restore(&history(), "cp-a").unwrap();
            assert_eq!(plan.keep_turn_no, 1);
            assert_eq!(plan.drop_from_turn_no, 2);
            assert_eq!(plan.rewind_target, "t2");
            assert_eq!(plan.dropped, 2);
        }

        #[test]
        fn plan_restore_rejects_rewound_over_and_at_tip() {
            let orphan = vec![entry(1, checkpoint("cp-orphan", "t9"))];
            assert!(plan_restore(&orphan, "cp-orphan").is_err());
            assert!(plan_restore(&history(), "nope").is_err());
            // cp-b sits on t2 with t3 after it, so restoring it is valid and
            // drops exactly t3 (an earlier draft wrongly claimed it was at the tip)
            let plan = plan_restore(&history(), "cp-b").unwrap();
            assert_eq!(plan.keep_turn_no, 2);
            assert_eq!(plan.drop_from_turn_no, 3);
            assert_eq!(plan.rewind_target, "t3");
            assert_eq!(plan.dropped, 1);
            // a checkpoint on the last turn has nothing later to drop
            let mut at_tip = history();
            at_tip.push(entry(6, checkpoint("cp-c", "t3")));
            assert!(plan_restore(&at_tip, "cp-c").is_err());
        }
    }
}
