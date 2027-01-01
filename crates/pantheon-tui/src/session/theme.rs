//! TUI themes: named semantic color palettes.
//!
//! every color the conversation view (transcript, composer, sidebar, tab bar)
//! uses flows through here: [`Theme`] fields for the per-theme palette, and
//! the fixed chrome constants below for values that are the same in every
//! theme (divider tint, meter track, todo-card palette). nothing outside this
//! module names a raw [`Color`] for the conversation view. two deliberate
//! exceptions: modal widget chrome in `render.rs` (pickers/overlays, not the
//! conversation view) and the splash wordmark gradient, which is computed by
//! interpolation, not picked from a palette.
//! five built-ins ship; `/theme [name]` switches live and persists the choice
//! in `[tui]` config.

use ratatui::style::Color;

/// subtle column divider tint (sidebar divider column background)
pub const DIVIDER_BG: Color = Color::Rgb(38, 38, 38);

/// unfilled meter track color for the sidebar context meter
pub const METER_TRACK: Color = Color::Rgb(52, 52, 62);

/// todo-card palette
pub const TODO_PURPLE: Color = Color::Rgb(0xA7, 0x8B, 0xFA);
pub const TODO_GREEN: Color = Color::Rgb(0x7E, 0xE7, 0x87);
pub const TODO_ORANGE: Color = Color::Rgb(0xF0, 0xA3, 0x5E);
pub const TODO_DIM_GRAY: Color = Color::Rgb(0x6B, 0x72, 0x80);
pub const TODO_BLUE: Color = Color::Rgb(0x5B, 0x8C, 0xFF);
pub const TODO_NEAR_BLACK: Color = Color::Rgb(0x0B, 0x0B, 0x0F);

/// semantic colors for the session view. field names are roles, not hues: a
/// theme redefines what "primary" means, renderers never branch on theme names
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Registry name (`pantheon`, `dark`, `light`).
    pub name: &'static str,
    /// Headers, message labels, accents, links.
    pub primary: Color,
    pub success: Color,
    /// approval states only: pending approvals, decision cards, rewind prompts
    pub warning: Color,
    pub failure: Color,
    /// reasoning text, hints, placeholders, secondary text
    pub dim: Color,
    pub tab_active: Color,
    pub tab_idle: Color,
    pub tab_active_bg: Color,
    pub heading: Color,
    pub code: Color,
    pub emphasis: Color,
    pub body: Color,
    pub input_accent: Color,
    pub bg: Color,
    pub panel: Color,
}

/// the theme a fresh install renders: today's look, unchanged
pub const DEFAULT_THEME: &str = "pantheon";

impl Theme {
    /// the default theme: flat transcript on near-black
    pub fn pantheon() -> Self {
        Self {
            name: "pantheon",
            primary: Color::Rgb(147, 95, 255),
            success: Color::Rgb(74, 222, 128),
            warning: Color::Rgb(251, 191, 36),
            failure: Color::Rgb(248, 113, 113),
            dim: Color::Rgb(139, 147, 161),
            // brand purple #7223FF for the active tab accent. inactive tabs
            // stay dim; nothing else changes for this
            tab_active: Color::White,
            tab_idle: Color::Rgb(125, 133, 148),
            // The active tab reads by surface and weight, not hue: a brand
            // purple label on near-black was the only selection signal and it
            // looked like a hyperlink. This is a raised neutral, distinct
            // from bg and from panel.
            tab_active_bg: Color::Rgb(30, 30, 30),
            heading: Color::White,
            code: Color::Rgb(237, 237, 237),
            emphasis: Color::Rgb(240, 163, 94),
            body: Color::Rgb(237, 237, 237),
            input_accent: Color::Rgb(147, 95, 255),
            bg: Color::Rgb(0, 0, 0),
            // must differ from bg: with panel == bg the sidebar wash was
            // invisible and only the divider tint separated the columns.
            // #121212 keeps it subtle but real
            panel: Color::Rgb(18, 18, 18),
        }
    }

    /// high-contrast on dark backgrounds: brighter primaries and text
    pub fn dark() -> Self {
        Self {
            name: "dark",
            primary: Color::White,
            success: Color::LightGreen,
            warning: Color::LightYellow,
            failure: Color::LightRed,
            dim: Color::Rgb(139, 147, 161),
            // same brand accent as the pantheon theme; light keeps its own
            // blue (its palette is blue-based)
            tab_active: Color::White,
            tab_idle: Color::Rgb(139, 147, 161),
            tab_active_bg: Color::Rgb(35, 35, 41),
            heading: Color::Rgb(167, 139, 250),
            code: Color::Rgb(126, 231, 135),
            emphasis: Color::Rgb(240, 163, 94),
            body: Color::Rgb(237, 237, 237),
            input_accent: Color::Rgb(91, 140, 255),
            bg: Color::Rgb(10, 10, 14),
            panel: Color::Rgb(24, 24, 30),
        }
    }

    /// for light terminal backgrounds: dark-on-light hues only
    pub fn light() -> Self {
        Self {
            name: "light",
            primary: Color::Blue,
            success: Color::Green,
            warning: Color::Rgb(154, 66, 14),
            failure: Color::Red,
            dim: Color::Rgb(100, 116, 139),
            tab_active: Color::Blue,
            tab_idle: Color::Rgb(75, 85, 99),
            tab_active_bg: Color::Rgb(229, 231, 235),
            heading: Color::Rgb(109, 40, 217),
            code: Color::Rgb(22, 101, 52),
            emphasis: Color::Rgb(154, 66, 14),
            body: Color::Rgb(17, 24, 39),
            input_accent: Color::Blue,
            bg: Color::Rgb(250, 250, 250),
            panel: Color::Rgb(235, 235, 238),
        }
    }

    /// warm neutral: sand on sepia, moss for success
    pub fn sepia() -> Self {
        Self {
            name: "sepia",
            primary: Color::Rgb(0xD8, 0xB3, 0x6A),
            success: Color::Rgb(0x9D, 0xBA, 0x7A),
            warning: Color::Rgb(0xE0, 0xB4, 0x5C),
            failure: Color::Rgb(0xE0, 0x88, 0x70),
            dim: Color::Rgb(0x9A, 0x8F, 0x7D),
            tab_active: Color::White,
            tab_idle: Color::Rgb(0x8A, 0x7F, 0x6E),
            tab_active_bg: Color::Rgb(0x2A, 0x23, 0x1A),
            heading: Color::Rgb(0xF4, 0xEC, 0xDC),
            code: Color::Rgb(0xD9, 0xCE, 0xB4),
            emphasis: Color::Rgb(0xC9, 0x9A, 0x5B),
            body: Color::Rgb(0xEA, 0xE2, 0xD2),
            input_accent: Color::Rgb(0xD8, 0xB3, 0x6A),
            bg: Color::Rgb(0x14, 0x11, 0x0D),
            panel: Color::Rgb(0x1E, 0x19, 0x13),
        }
    }

    /// cool neutral: ice blue on slate
    pub fn slate() -> Self {
        Self {
            name: "slate",
            primary: Color::Rgb(0x8F, 0xB6, 0xD9),
            success: Color::Rgb(0xA8, 0xC5, 0xB2),
            warning: Color::Rgb(0xD9, 0xB3, 0x6C),
            failure: Color::Rgb(0xE0, 0x8E, 0x8E),
            dim: Color::Rgb(0x8E, 0x9A, 0xA8),
            tab_active: Color::White,
            tab_idle: Color::Rgb(0x7E, 0x8A, 0x98),
            tab_active_bg: Color::Rgb(0x1E, 0x26, 0x30),
            heading: Color::Rgb(0xEF, 0xF4, 0xFA),
            code: Color::Rgb(0xC7, 0xD5, 0xE3),
            emphasis: Color::Rgb(0x7F, 0xA8, 0xC9),
            body: Color::Rgb(0xE2, 0xE8, 0xEF),
            input_accent: Color::Rgb(0x8F, 0xB6, 0xD9),
            bg: Color::Rgb(0x0E, 0x12, 0x18),
            panel: Color::Rgb(0x15, 0x1B, 0x23),
        }
    }

    /// monochrome palette for `NO_COLOR`: semantic roles remain distinct by
    /// weight/style at the renderer, but no ANSI colour is emitted.
    pub fn no_color() -> Self {
        Self {
            name: "no-color",
            primary: Color::Reset,
            success: Color::Reset,
            warning: Color::Reset,
            failure: Color::Reset,
            dim: Color::Reset,
            tab_active: Color::Reset,
            tab_idle: Color::Reset,
            tab_active_bg: Color::Reset,
            heading: Color::Reset,
            code: Color::Reset,
            emphasis: Color::Reset,
            body: Color::Reset,
            input_accent: Color::Reset,
            bg: Color::Reset,
            panel: Color::Reset,
        }
    }

    /// look up a built-in by name (case-insensitive); `None` = unknown
    pub fn from_name(name: &str) -> Option<Self> {
        // NO_COLOR is a user-agent preference, not a theme choice: honour it
        // for every named theme and for the default without persisting it.
        if std::env::var_os("NO_COLOR").is_some() {
            return Some(Self::no_color());
        }
        match name.trim().to_lowercase().as_str() {
            "pantheon" => Some(Self::pantheon()),
            "dark" => Some(Self::dark()),
            "light" => Some(Self::light()),
            "sepia" => Some(Self::sepia()),
            "slate" => Some(Self::slate()),
            _ => None,
        }
    }

    /// registry names, in display order
    pub fn all_names() -> [&'static str; 5] {
        ["pantheon", "dark", "light", "sepia", "slate"]
    }
}

/// read the configured theme name from `[tui] theme`. missing config or key =
/// default; unknown name falls back to default rather than failing startup
/// over cosmetics
pub fn load_theme_name(data_dir: &std::path::Path) -> String {
    let name = crate::config::Config::load(data_dir)
        .ok()
        .and_then(|c| c.tui)
        .and_then(|t| t.theme)
        .unwrap_or_else(|| DEFAULT_THEME.to_string());
    if Theme::from_name(&name).is_some() {
        name
    } else {
        DEFAULT_THEME.to_string()
    }
}

/// persist the theme choice to `[tui] theme` in config.toml
pub fn save_theme(
    data_dir: &std::path::Path,
    name: &str,
) -> Result<(), pantheon_api::error::PantheonError> {
    let mut cfg = crate::config::Config::load_for_save(data_dir)?;
    let mut tui = cfg.tui.unwrap_or_default();
    tui.theme = Some(name.to_string());
    cfg.tui = Some(tui);
    cfg.save(data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance of an sRGB colour. Only the roles that sit on
    /// `bg` are tested; a `Reset` role inherits the terminal and cannot be
    /// measured here.
    fn luminance(c: Color) -> Option<f64> {
        let Color::Rgb(r, g, b) = c else {
            return None;
        };
        let channel = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.039_28 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
    }

    fn contrast(fg: Color, bg: Color) -> Option<f64> {
        let (a, b) = (luminance(fg)?, luminance(bg)?);
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        Some((hi + 0.05) / (lo + 0.05))
    }

    #[test]
    fn the_active_tab_is_white_on_a_raised_surface() {
        for theme in [
            Theme::pantheon(),
            Theme::dark(),
            Theme::sepia(),
            Theme::slate(),
        ] {
            assert_eq!(
                theme.tab_active,
                Color::White,
                "{}: the active tab is a label, not a link",
                theme.name
            );
            assert_ne!(
                theme.tab_active_bg, theme.bg,
                "{}: the active tab needs a surface, not just a colour",
                theme.name
            );
            assert_ne!(
                theme.tab_active_bg, theme.panel,
                "{}: the tab wash must differ from the sidebar wash",
                theme.name
            );
        }
    }

    #[test]
    fn body_and_dim_stay_readable_on_the_background() {
        for theme in [
            Theme::pantheon(),
            Theme::dark(),
            Theme::light(),
            Theme::sepia(),
            Theme::slate(),
        ] {
            let body = contrast(theme.body, theme.bg).expect("rgb body");
            let dim = contrast(theme.dim, theme.bg).expect("rgb dim");
            // Idle tabs are labels the user reads to navigate, not
            // decoration: the light theme's old Gray was 1.7:1.
            let idle = contrast(theme.tab_idle, theme.bg).expect("rgb tab_idle");
            assert!(
                idle >= 4.5,
                "{}: tab_idle contrast {idle:.2} below AA",
                theme.name
            );
            assert!(
                body >= 4.5,
                "{}: body contrast {body:.2} below AA",
                theme.name
            );
            assert!(
                dim >= 3.0,
                "{}: dim contrast {dim:.2} below 3:1 for secondary text",
                theme.name
            );
        }
    }

    #[test]
    fn wizard_hint_text_meets_aa_on_dark_builtin_surfaces() {
        for theme in [
            Theme::pantheon(),
            Theme::dark(),
            Theme::sepia(),
            Theme::slate(),
        ] {
            for (surface_name, surface) in [
                ("bg", theme.bg),
                ("panel", theme.panel),
                ("raised", theme.tab_active_bg),
            ] {
                let ratio = contrast(theme.dim, surface).expect("rgb hint and surface");
                assert!(
                    ratio >= 4.5,
                    "{}: dim on {surface_name} contrast {ratio:.2} below AA",
                    theme.name
                );
            }
        }
    }

    #[test]
    fn light_hint_text_keeps_aa_on_the_background() {
        let theme = Theme::light();
        let ratio = contrast(theme.dim, theme.bg).expect("rgb hint and background");
        assert!(ratio >= 4.5, "light dim on bg contrast {ratio:.2} below AA");
        // The existing #64748B token measures about 4.00:1 on panel and
        // 3.84:1 on the raised surface. Changing those light-theme tokens is
        // deliberately separate from this renderer/role fix.
    }

    #[test]
    fn wizard_accent_roles_meet_their_contrast_floors() {
        let mut primary_checks = 0;
        let mut input_checks = 0;
        for theme in [
            Theme::pantheon(),
            Theme::dark(),
            Theme::light(),
            Theme::sepia(),
            Theme::slate(),
        ] {
            for (surface_name, surface) in [("bg", theme.bg), ("panel", theme.panel)] {
                // Named ANSI colors inherit the terminal palette and cannot
                // be measured here; skip them rather than unwrapping None.
                if let Some(ratio) = contrast(theme.primary, surface) {
                    primary_checks += 1;
                    assert!(
                        ratio >= 4.5,
                        "{}: primary on {surface_name} contrast {ratio:.2} below AA",
                        theme.name
                    );
                }
                if let Some(ratio) = contrast(theme.input_accent, surface) {
                    input_checks += 1;
                    assert!(
                        ratio >= 3.0,
                        "{}: input border on {surface_name} contrast {ratio:.2} below 3:1",
                        theme.name
                    );
                }
            }
        }
        assert!(primary_checks > 0, "no RGB primary pairs were checked");
        assert!(input_checks > 0, "no RGB input-accent pairs were checked");
    }

    #[test]
    fn every_registered_name_parses_back_to_its_theme() {
        for name in Theme::all_names() {
            let theme = Theme::from_name(name).expect("registered theme");
            assert_eq!(theme.name, name);
            assert_eq!(
                Theme::from_name(&name.to_uppercase()).unwrap().primary,
                theme.primary
            );
        }
    }
}
