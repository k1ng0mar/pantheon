//! design systems: the tokens and rules a design is built inside.
//!
//! four ways in, all of them landing in the same shape: built in, from CSS,
//! from a live site or a repository (the host measures or reads those and
//! hands the values here), or written from a brand description. whatever
//! the source, a system is tokens with roles plus rules, and it carries the
//! contrast of every pair it can be judged on - including the pairs that
//! had to be moved to pass, because an adjustment the reader cannot see is
//! an adjustment they cannot trust.

use crate::colour_group::{self as colour, Rgb};
use crate::{DesignError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where a system came from, so the library can say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemKind {
    Builtin,
    Css,
    Site,
    Repo,
    Brand,
}

impl SystemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Css => "css",
            Self::Site => "site",
            Self::Repo => "repo",
            Self::Brand => "brand",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DesignSystem {
    pub name: String,
    pub kind: SystemKind,
    /// role -> value, e.g. `ground` -> `#f7f6f3`. roles are the vocabulary
    /// the gate and the studio both speak: ground, text, muted, accent,
    /// surface, border.
    pub roles: BTreeMap<String, String>,
    pub tokens_css: String,
    pub rules: Vec<String>,
    /// what it was imported from: a URL, a folder, or the words used.
    pub source: String,
    /// pairs that were moved to pass WCAG AA, with the before and after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adjustments: Vec<String>,
}

/// The roles a system is expected to answer for. A system missing one is
/// incomplete, not wrong: `role()` returns `None` and the checks that need
/// it are skipped rather than guessed.
pub const ROLES: &[&str] = &["ground", "text", "muted", "accent", "surface", "border"];

fn role_of(token: &str) -> Option<&'static str> {
    let name = token.trim().trim_start_matches("--");
    match name {
        "ground" | "bg" | "background" | "page" | "paper" | "canvas" => Some("ground"),
        "text" | "ink" | "foreground" | "fg" | "body" => Some("text"),
        "muted" | "muted-text" | "secondary" | "subtle" => Some("muted"),
        "accent" | "primary" | "brand" | "action" => Some("accent"),
        "surface" | "card" | "panel" | "raised" => Some("surface"),
        "border" | "line" | "rule" | "hairline" => Some("border"),
        _ => None,
    }
}

/// How much stylesheet text one import will read. A site's CSS can be
/// minified and megabyte-sized; what an import maps is a handful of custom
/// properties, so text past this is refused rather than truncated.
pub const MAX_IMPORT_BYTES: usize = 512 * 1024;

/// What one import kept, and what it left behind.
///
/// An import reads untrusted text, so it says what it did with it: the
/// declarations that became roles, the ones whose value was not a colour,
/// and a few of those by name. Nothing is dropped silently.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ImportReport {
    pub bytes: usize,
    /// distinct colour tokens the system now holds
    pub tokens: usize,
    /// custom properties whose value was not a hex colour
    pub ignored: usize,
    /// up to five of those, as `--name: value`
    pub examples: Vec<String>,
    pub notes: Vec<String>,
}

impl DesignSystem {
    /// Every hex token, named by its custom property with the `--` removed.
    pub fn tokens(&self) -> Vec<(String, Rgb)> {
        self.roles
            .iter()
            .filter_map(|(role, value)| colour::parse_hex(value).map(|c| (role.clone(), c)))
            .collect()
    }

    pub fn role(&self, role: &str) -> Option<Rgb> {
        self.roles
            .get(role)
            .and_then(|value| colour::parse_hex(value))
    }

    /// Pairs that must pass, and how far they must pass. Text needs 4.5:1;
    /// an accent used as a mark or a large label needs 3:1.
    pub fn pairs(&self) -> Vec<(&'static str, &'static str, f64)> {
        vec![
            ("text", "ground", colour::AA),
            ("text", "surface", colour::AA),
            ("muted", "ground", colour::AA),
            ("muted", "surface", colour::AA),
            ("accent", "ground", colour::AA_LARGE),
            ("accent", "surface", colour::AA_LARGE),
        ]
    }

    /// Every pair that misses its target, as a sentence the gate can carry.
    pub fn contrast_findings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (foreground, background, target) in self.pairs() {
            let (Some(fg), Some(bg)) = (self.role(foreground), self.role(background)) else {
                continue;
            };
            let ratio = colour::contrast(fg, bg);
            if ratio < target {
                out.push(format!(
                    "{foreground} {} on {background} {} measures {ratio:.1}:1, under the {target:.1} this pair needs",
                    colour::hex(fg),
                    colour::hex(bg)
                ));
            }
        }
        out
    }

    /// Move failing text (and accent) colours until they pass, recording
    /// each move. Ground and surface are never moved: they are the page.
    pub fn adjusted(mut self) -> Self {
        let mut adjustments = self.adjustments.clone();
        for (foreground, background, target) in self.pairs() {
            if foreground == "accent" && background == "surface" {
                continue;
            }
            let (Some(fg), Some(bg)) = (self.role(foreground), self.role(background)) else {
                continue;
            };
            if colour::contrast(fg, bg) >= target {
                continue;
            }
            let Some(fixed) = colour::adjust_for_contrast(fg, bg, target) else {
                continue;
            };
            self.roles
                .insert(foreground.to_string(), colour::hex(fixed));
            adjustments.push(format!(
                "{foreground} moved from {} to {} to pass {target:.1}:1 on {background}",
                colour::hex(fg),
                colour::hex(fixed)
            ));
        }
        if !adjustments.is_empty() {
            self.tokens_css = tokens_css(&self.roles);
        }
        self.adjustments = adjustments;
        self
    }

    /// `DESIGN.md`: tokens as YAML, rules as prose. The format is the one
    /// Google Labs published for Stitch, and this crate reads it back.
    pub fn to_design_md(&self) -> String {
        let mut out = format!("# {}\n\n", self.name);
        out.push_str(&format!("Source: {}\n\n", self.source));
        out.push_str("## Tokens\n\n```yaml\n");
        for (role, value) in &self.roles {
            out.push_str(&format!("{role}: \"{value}\"\n"));
        }
        out.push_str("```\n");
        if !self.tokens_css.is_empty() {
            out.push_str("\n## CSS\n\n```css\n");
            out.push_str(&self.tokens_css);
            out.push_str("\n```\n");
        }
        if !self.rules.is_empty() {
            out.push_str("\n## Rules\n\n");
            for rule in &self.rules {
                out.push_str(&format!("- {rule}\n"));
            }
        }
        if !self.adjustments.is_empty() {
            out.push_str("\n## Adjustments\n\n");
            for note in &self.adjustments {
                out.push_str(&format!("- {note}\n"));
            }
        }
        out
    }

    pub fn from_design_md(text: &str) -> Option<Self> {
        let name = text
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("# ")
                    .map(str::trim)
                    .map(str::to_string)
            })
            .filter(|n| !n.is_empty())?;
        let mut roles = BTreeMap::new();
        let mut rules = Vec::new();
        let mut tokens_css = String::new();
        let mut section = "";
        let mut in_yaml = false;
        let mut in_css = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed == "```yaml" {
                in_yaml = true;
                continue;
            }
            if trimmed == "```css" {
                in_css = true;
                continue;
            }
            if trimmed == "```" {
                in_yaml = false;
                in_css = false;
                continue;
            }
            if in_yaml {
                if let Some((role, value)) = trimmed.split_once(':') {
                    let value = value.trim().trim_matches('"').trim_matches('\'');
                    if let Some(c) = colour::parse_hex(value) {
                        roles.insert(role.trim().to_string(), colour::hex(c));
                    }
                }
                continue;
            }
            if in_css {
                tokens_css.push_str(line);
                tokens_css.push('\n');
                continue;
            }
            if trimmed.starts_with("## ") {
                section = trimmed.trim_start_matches("## ").trim();
                continue;
            }
            if section.eq_ignore_ascii_case("rules") {
                if let Some(rule) = trimmed.strip_prefix("- ") {
                    rules.push(rule.trim().to_string());
                }
            }
        }
        if roles.is_empty() {
            return None;
        }
        Some(DesignSystem {
            name,
            kind: SystemKind::Css,
            roles,
            tokens_css,
            rules,
            source: String::new(),
            adjustments: Vec::new(),
        })
    }

    /// A system from pasted CSS: every hex custom property, with the roles
    /// its names imply. Unknown properties stay as tokens so drift is still
    /// measured against them.
    pub fn from_css(name: &str, css: &str) -> Self {
        let mut roles = BTreeMap::new();
        for (token, value) in custom_properties(css) {
            let Some(found) = colour::parse_hex(&value) else {
                continue;
            };
            let key = match role_of(&token) {
                Some(role) => role.to_string(),
                None => token.trim_start_matches("--").to_string(),
            };
            roles.insert(key, colour::hex(found));
        }
        let mut system = DesignSystem {
            name: name.trim().to_string(),
            kind: SystemKind::Css,
            roles,
            tokens_css: String::new(),
            rules: Vec::new(),
            source: "pasted CSS".to_string(),
            adjustments: Vec::new(),
        };
        if system.name.is_empty() {
            system.name = "Imported system".to_string();
        }
        system.tokens_css = tokens_css(&system.roles);
        system.adjusted()
    }

    /// A system from stylesheet text this crate did not write.
    ///
    /// The text is untrusted. It is read for `--name: #rrggbb` declarations
    /// and nothing else: selectors, at-rules, `url()`, `expression()` and
    /// script are never copied anywhere, because the only thing taken from a
    /// declaration is a value that parses as a hex colour. What was not a
    /// colour is counted and named in the report instead of being dropped in
    /// silence.
    ///
    /// `kind` says where it came from (`css` pasted, `site` fetched, `repo`
    /// read from the project) and `source` is the address or file, kept short.
    pub fn import(
        name: &str,
        css: &str,
        kind: SystemKind,
        source: &str,
    ) -> Result<(Self, ImportReport)> {
        if css.len() > MAX_IMPORT_BYTES {
            return Err(DesignError::new(
                "DESIGN_IMPORT_TOO_LARGE",
                format!(
                    "{} bytes of stylesheet, over the {MAX_IMPORT_BYTES} an import reads",
                    css.len()
                ),
            )
            .with_remediation("import the stylesheet's :root block, or bind a built-in"));
        }
        if css.trim().is_empty() {
            return Err(DesignError::new(
                "DESIGN_IMPORT_EMPTY",
                "there is no stylesheet text to import",
            )
            .with_remediation(
                "pass the CSS itself, a .css file inside the project, or its address",
            ));
        }
        let mut roles = BTreeMap::new();
        let mut report = ImportReport {
            bytes: css.len(),
            ..ImportReport::default()
        };
        for (token, value) in custom_properties(css) {
            let value = value.trim();
            let Some(found) = colour::parse_hex(value) else {
                report.ignored += 1;
                if report.examples.len() < 5 {
                    report.examples.push(format!(
                        "{token}: {}",
                        value.chars().take(40).collect::<String>()
                    ));
                }
                continue;
            };
            let key = match role_of(&token) {
                Some(role) => role.to_string(),
                // An unknown token keeps its own name so token drift is still
                // measured against what the source declared.
                None => token
                    .trim_start_matches("--")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect(),
            };
            // The first declaration wins: a token redefined later, inside a
            // media query or a theme block, must not quietly move the ground.
            roles.entry(key).or_insert_with(|| colour::hex(found));
        }
        if roles.is_empty() {
            return Err(DesignError::new(
                "DESIGN_IMPORT_EMPTY",
                "the stylesheet declares no custom property holding a hex colour",
            )
            .with_remediation("a design system is --name: #rrggbb pairs; paste the :root block"));
        }
        report.tokens = roles.len();
        if report.ignored > 0 {
            report.notes.push(format!(
                "{} custom propert{} did not hold a colour and were not mapped",
                report.ignored,
                if report.ignored == 1 { "y" } else { "ies" }
            ));
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        let name = name.trim();
        let mut system = DesignSystem {
            name: if name.is_empty() {
                "Imported system".to_string()
            } else {
                name.to_string()
            },
            kind,
            roles,
            tokens_css: String::new(),
            rules: Vec::new(),
            source: source.chars().take(300).collect(),
            adjustments: Vec::new(),
        };
        system.tokens_css = tokens_css(&system.roles);
        Ok((system.adjusted(), report))
    }

    /// The folder a bound system lives in, inside the checkout, so the
    /// document and the system that governs it travel together.
    pub fn bound(root: &Path) -> Option<Self> {
        let dir = crate::document_group::design_dir(root, false)
            .ok()??
            .join("system");
        let text = std::fs::read_to_string(dir.join("DESIGN.md")).ok()?;
        let mut system = DesignSystem::from_design_md(&text)?;
        system.kind = SystemKind::Css;
        Some(system)
    }

    /// Write the system into the checkout and report where it landed.
    pub fn bind(&self, root: &Path) -> Result<PathBuf> {
        let dir = crate::document_group::design_dir(root, true)?
            .ok_or_else(|| DesignError::new("DESIGN_NO_DIR", "the design folder is unavailable"))?
            .join("system");
        std::fs::create_dir_all(&dir)
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        std::fs::write(dir.join("DESIGN.md"), self.to_design_md())
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        std::fs::write(dir.join("tokens.css"), self.tokens_css_or_built())
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }

    fn tokens_css_or_built(&self) -> String {
        if self.tokens_css.trim().is_empty() {
            tokens_css(&self.roles)
        } else {
            self.tokens_css.clone()
        }
    }

    /// `<data_dir>/design-systems`: the library every project can pick from.
    pub fn library_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("design-systems")
    }

    pub fn save_to_library(&self, data_dir: &Path) -> Result<PathBuf> {
        let name = crate::document_group::artboard_name(&self.name)
            .map(|file| file.trim_end_matches(".html").to_string())
            .unwrap_or_else(|_| "system".to_string());
        let dir = Self::library_dir(data_dir).join(name);
        std::fs::create_dir_all(&dir)
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        std::fs::write(dir.join("DESIGN.md"), self.to_design_md())
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        std::fs::write(dir.join("tokens.css"), self.tokens_css_or_built())
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }

    pub fn library(data_dir: &Path) -> Vec<Self> {
        let dir = Self::library_dir(data_dir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let meta = match std::fs::symlink_metadata(entry.path()) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => meta,
                _ => continue,
            };
            let _ = meta;
            if let Ok(text) = std::fs::read_to_string(entry.path().join("DESIGN.md")) {
                if let Some(system) = DesignSystem::from_design_md(&text) {
                    out.push(system);
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Three systems that cover the three grounds a page can have. They are
    /// the picker's starting point, not a house style.
    pub fn builtins() -> Vec<Self> {
        let mut out = Vec::new();
        for (name, roles, rules) in [
            (
                "Ink",
                [
                    ("ground", "#faf9f6"),
                    ("text", "#16150f"),
                    ("muted", "#57534a"),
                    ("accent", "#b3341f"),
                    ("surface", "#ffffff"),
                    ("border", "#e4e0d6"),
                ],
                "Warm paper ground, one vermilion accent",
            ),
            (
                "Obsidian",
                [
                    ("ground", "#0e0f11"),
                    ("text", "#f2f3f5"),
                    ("muted", "#a4a9b3"),
                    ("accent", "#c8f36a"),
                    ("surface", "#17191d"),
                    ("border", "#2a2e35"),
                ],
                "Graphite ground, one acid accent",
            ),
            (
                "Midnight",
                [
                    ("ground", "#0b1020"),
                    ("text", "#eef1f8"),
                    ("muted", "#9aa4bd"),
                    ("accent", "#4f7cff"),
                    ("surface", "#131a2e"),
                    ("border", "#253052"),
                ],
                "Cobalt ground, one terminal accent",
            ),
        ] {
            let roles: BTreeMap<String, String> = roles
                .into_iter()
                .map(|(role, value)| (role.to_string(), value.to_string()))
                .collect();
            out.push(DesignSystem {
                name: name.to_string(),
                kind: SystemKind::Builtin,
                tokens_css: tokens_css(&roles),
                roles,
                rules: vec![rules.to_string()],
                source: "built in".to_string(),
                adjustments: Vec::new(),
            });
        }
        out
    }
}

/// `:root { --name: value; }` pairs from any CSS, in document order.
pub fn custom_properties(css: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(pos) = css[search..].find("--") {
        let at = search + pos;
        let name_end = css[at..]
            .find(|c: char| c == ':' || !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(0);
        if name_end < 3 {
            search = at + 2;
            continue;
        }
        let name = &css[at..at + name_end];
        let after = &css[at + name_end..];
        let Some(colon) = after.find(':') else {
            search = at + name_end;
            continue;
        };
        // A name is followed by ':' as its declaration, nothing else.
        if !after[..colon].trim().is_empty() {
            search = at + name_end;
            continue;
        }
        let value = after[colon + 1..]
            .split([';', '}'])
            .next()
            .unwrap_or("")
            .trim();
        if !value.is_empty() {
            out.push((name.to_string(), value.to_string()));
        }
        search = at + name_end;
    }
    out
}

fn tokens_css(roles: &BTreeMap<String, String>) -> String {
    let mut out = String::from(":root {\n");
    for (role, value) in roles {
        out.push_str(&format!("  --{role}: {value};\n"));
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtins_all_pass_their_own_contrast() {
        for system in DesignSystem::builtins() {
            assert!(
                system.contrast_findings().is_empty(),
                "{}: {:?}",
                system.name,
                system.contrast_findings()
            );
            assert!(system.role("text").is_some());
            assert!(system.role("ground").is_some());
        }
    }

    #[test]
    fn css_import_reads_roles_out_of_custom_property_names() {
        let css = ":root { --bg: #faf9f6; --ink: #16150f; --accent: #b3341f; --radius: 6px; }";
        let system = DesignSystem::from_css("Brand", css);
        assert_eq!(system.role("ground"), colour::parse_hex("#faf9f6"));
        assert_eq!(system.role("text"), colour::parse_hex("#16150f"));
        assert_eq!(system.role("accent"), colour::parse_hex("#b3341f"));
        assert!(system.role("radius").is_none());
        assert!(
            system.contrast_findings().is_empty(),
            "{:?}",
            system.contrast_findings()
        );
        assert!(system.tokens_css.contains("--ground: #faf9f6;"));
    }

    #[test]
    fn a_failing_pair_is_moved_and_the_move_is_recorded() {
        let css = ":root { --bg: #ffffff; --text: #eeeeee; --accent: #ffee00; }";
        let system = DesignSystem::from_css("Weak", css);
        assert!(
            system.contrast_findings().is_empty(),
            "{:?}",
            system.contrast_findings()
        );
        assert!(!system.adjustments.is_empty());
        assert!(system.adjustments[0].contains("text moved from #eeeeee"));
    }

    #[test]
    fn design_md_round_trips_name_tokens_and_rules() {
        let system = DesignSystem::builtins().remove(0);
        let text = system.to_design_md();
        assert!(text.starts_with("# Ink"));
        assert!(text.contains("```yaml"));
        let back = DesignSystem::from_design_md(&text).expect("DESIGN.md must read back");
        assert_eq!(back.name, "Ink");
        assert_eq!(back.roles, system.roles);
        assert_eq!(back.rules, system.rules);
        assert!(DesignSystem::from_design_md("no tokens here").is_none());
    }

    #[test]
    fn binding_writes_design_md_and_tokens_css_into_the_checkout() {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-system-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let system = DesignSystem::builtins().remove(1);
        let bound = system.bind(&root).unwrap();
        assert!(bound.ends_with("system"));
        let read_back = DesignSystem::bound(&root).expect("a bound system must be readable");
        assert_eq!(read_back.name, "Obsidian");
        assert_eq!(read_back.role("accent"), system.role("accent"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_properties_ignore_non_declarations() {
        let css = "a { color: var(--accent); } :root { --accent: #123456; }";
        let found = custom_properties(css);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "--accent");
        assert_eq!(found[0].1, "#123456");
    }

    #[test]
    fn an_import_keeps_the_colours_and_names_what_it_could_not_map() {
        // A site's stylesheet: selectors and media queries around the tokens,
        // which are the only thing an import takes.
        let css = "/* brand tokens */\n:root { --bg: #f7f6f3; --ink: #141414; --radius: 8px; --font: 'Inter'; }\n\
a { color: var(--ink); }\n\
@media (min-width: 600px) { :root { --accent: #b3341f; } }";
        let (system, report) =
            DesignSystem::import("Brand", css, SystemKind::Site, "https://example.com")
                .expect("a stylesheet with colours imports");
        assert_eq!(system.role("ground"), colour::parse_hex("#f7f6f3"));
        assert_eq!(system.role("text"), colour::parse_hex("#141414"));
        assert_eq!(system.role("accent"), colour::parse_hex("#b3341f"));
        assert_eq!(system.kind, SystemKind::Site);
        assert_eq!(system.source, "https://example.com");
        assert_eq!(report.tokens, 3);
        assert_eq!(report.ignored, 2);
        assert!(
            report
                .examples
                .iter()
                .any(|example| example.contains("--radius")),
            "{:?}",
            report.examples
        );
        assert!(
            report.notes.join(" ").contains("did not hold a colour"),
            "{:?}",
            report.notes
        );
    }

    #[test]
    fn an_import_refuses_what_it_cannot_map_and_says_why() {
        let err = DesignSystem::import("x", "a { color: red; }", SystemKind::Css, "pasted CSS")
            .unwrap_err();
        assert_eq!(err.code, "DESIGN_IMPORT_EMPTY");
        assert!(err.remediation.contains("--name"), "{}", err.remediation);
        let err = DesignSystem::import("x", "   ", SystemKind::Css, "pasted CSS").unwrap_err();
        assert_eq!(err.code, "DESIGN_IMPORT_EMPTY");
        let big = format!(
            ":root {{ --ground: #ffffff; }}\n/*{}*/",
            "x".repeat(MAX_IMPORT_BYTES)
        );
        let err = DesignSystem::import("x", &big, SystemKind::Css, "pasted CSS").unwrap_err();
        assert_eq!(err.code, "DESIGN_IMPORT_TOO_LARGE");
    }

    #[test]
    fn an_imported_value_is_never_anything_but_a_colour() {
        // Nothing in a declaration but a hex colour can reach the system, so
        // the policy an imported stylesheet is rendered under cannot be
        // widened by importing it.
        let css = ":root { --text: url(javascript:alert(1)); --accent: expression(alert(1)); \
--ground: #ffffff; }";
        let (system, report) =
            DesignSystem::import("x", css, SystemKind::Css, "https://example.test/a.css").unwrap();
        assert_eq!(system.roles.len(), 1, "{:?}", system.roles);
        assert_eq!(system.role("ground"), colour::parse_hex("#ffffff"));
        assert!(report.ignored >= 2, "{report:?}");
        assert!(
            !system.tokens_css.contains("javascript"),
            "{}",
            system.tokens_css
        );
        assert!(!system.tokens_css.contains("expression"));
    }

    #[test]
    fn the_first_declaration_of_a_token_wins() {
        // A token redefined in a print or theme block must not move the
        // system the reader bound.
        let css = ":root { --ground: #ffffff; }\n@media print { :root { --ground: #000000; } }";
        let (system, _) = DesignSystem::import("x", css, SystemKind::Css, "pasted CSS").unwrap();
        assert_eq!(system.role("ground"), colour::parse_hex("#ffffff"));
    }
}
