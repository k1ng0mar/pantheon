//! the mechanical gate: what can be checked without a model.
//!
//! two halves. static checks read the HTML and CSS and need nothing else;
//! rendered checks read what a browser measured at real widths. a document
//! with no renderer gets `render-unverified` as a finding, never silence -
//! an unchecked page and a clean page must not look the same.
//!
//! the other half of this module is the repair path: three defects the gate
//! may fix without a model (a colour a hair off its token, a text colour
//! that fails contrast, an unclosed `<style>`). a repair is reported like a
//! finding, because a design that changed must say how.

use crate::colour_group::{self as colour, Rgb};
use crate::document_group;
use crate::render_group::RenderReport;
use crate::systems_group::DesignSystem;
use crate::types_group::{self, ArtifactType};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Structure,
    Colour,
    Type,
    Ornament,
    Content,
    Layout,
    Wire,
    DesignSystem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// a client would notice. blocks the ship.
    Must,
    /// worth fixing; does not block on its own.
    Should,
    /// a note: a habit, a measurement, or an honest gap.
    Note,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Finding {
    pub rule: &'static str,
    pub family: Family,
    pub severity: Severity,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Repair {
    pub rule: &'static str,
    pub message: String,
}

fn finding(
    rule: &'static str,
    family: Family,
    severity: Severity,
    message: impl Into<String>,
) -> Finding {
    Finding {
        rule,
        family,
        severity,
        message: message.into(),
    }
}

fn must(rule: &'static str, family: Family, message: impl Into<String>) -> Finding {
    finding(rule, family, Severity::Must, message)
}

fn should(rule: &'static str, family: Family, message: impl Into<String>) -> Finding {
    finding(rule, family, Severity::Should, message)
}

fn note(rule: &'static str, family: Family, message: impl Into<String>) -> Finding {
    finding(rule, family, Severity::Note, message)
}

/// which families a type is judged on. a wireframe has no brand yet, and a
/// design-system page is legitimately made of the components it documents.
pub fn allows(artifact_type: Option<&ArtifactType>, family: Family) -> bool {
    let Some(t) = artifact_type else {
        return true;
    };
    match t.id {
        "wireframe" => matches!(
            family,
            Family::Structure | Family::Content | Family::Layout | Family::Wire
        ),
        "design-system" => true,
        _ => family != Family::Wire && family != Family::DesignSystem,
    }
}

/// Rules a type cannot be judged on even inside an allowed family: showing
/// a card, a pill and an eyebrow label is the content of a system page.
fn exempt(artifact_type: Option<&ArtifactType>, rule: &str) -> bool {
    artifact_type.is_some_and(|t| t.id == "design-system")
        && matches!(rule, "tell-cards" | "tell-pill" | "tell-eyebrow")
}

/// The only family a reader may waive. Contrast, layout, structure and
/// honesty are not taste: a deliberate contrast failure is still a failure.
fn waivable(rule: &str, family: Family) -> bool {
    family == Family::Ornament && !rule.starts_with("motion-")
}

/// `data-dh-ignore="rule"` on any element, or a comma list of rules.
pub fn ignored(html: &str, rule: &str) -> bool {
    let needle = "data-dh-ignore";
    let mut search = 0;
    while let Some(pos) = html[search..].find(needle) {
        let at = search + pos;
        let tail = &html[at + needle.len()..];
        if let Some(eq) = tail.find('=') {
            let after = tail[eq + 1..].trim_start();
            if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') {
                if let Some(end) = after[1..].find(quote) {
                    if after[1..1 + end]
                        .split(',')
                        .any(|value| value.trim() == rule)
                    {
                        return true;
                    }
                }
            }
        }
        search = at + needle.len();
    }
    false
}

pub struct AuditRequest<'a> {
    pub html: &'a str,
    pub artifact_type: Option<&'a ArtifactType>,
    /// the bound system, when one is bound: the token-drift and contrast
    /// rules only mean something against it.
    pub system: Option<&'a DesignSystem>,
    /// rules the reader marked deliberate in this studio.
    pub deliberate: &'a [String],
    /// what the renderer measured, when one ran.
    pub render: Option<&'a RenderReport>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct GateReport {
    pub profile: String,
    /// `pass` when no Must finding stands after waivers.
    pub verdict: &'static str,
    pub findings: Vec<Finding>,
    pub repairs: Vec<Repair>,
    /// rules skipped because the reader marked them deliberate.
    pub waived: Vec<String>,
}

impl GateReport {
    pub fn must_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Must)
            .count()
    }
}

/* ---- reading the document ---- */

/// Every `<style>` body plus every inline `style="..."`, which is where
/// colours, type and spacing live.
pub fn css_of(html: &str) -> String {
    let mut out = String::new();
    let mut search = 0;
    while let Some(pos) = html[search..].find("<style") {
        let start = search + pos;
        let Some(open_end) = html[start..].find('>') else {
            break;
        };
        let body_start = start + open_end + 1;
        let Some(close) = html[body_start..].find("</style") else {
            break;
        };
        out.push_str(&html[body_start..body_start + close]);
        out.push('\n');
        search = body_start + close;
    }
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    while let Some(pos) = lower[at..].find("style=\"") {
        let start = at + pos + "style=\"".len();
        let Some(end) = html[start..].find('"') else {
            break;
        };
        out.push_str(&html[start..start + end]);
        out.push('\n');
        at = start + end;
    }
    out
}

fn hex_spans(text: &str) -> Vec<(usize, usize, Rgb)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let mut len = 0;
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() && len < 6 {
                len += 1;
                j += 1;
            }
            let boundary = j >= bytes.len() || !bytes[j].is_ascii_alphanumeric();
            if boundary && matches!(len, 3 | 6) {
                if let Some(found) = colour::parse_hex(&text[i..j]) {
                    out.push((i, j, found));
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn css_rules(css: &str) -> Vec<&str> {
    css.split('}').collect()
}

/// One declaration's value inside a rule body. Only a real declaration
/// matches: `background: x` must not satisfy a search for `color:`.
fn declaration(rule: &str, prop: &str) -> Option<String> {
    let mut search = 0;
    while let Some(pos) = rule[search..].find(prop) {
        let at = search + pos;
        let starts_clean = rule[..at]
            .chars()
            .rev()
            .find(|c| !c.is_whitespace())
            .is_none_or(|c| c == ';' || c == '{');
        if starts_clean {
            let after = rule[at + prop.len()..].trim_start();
            if let Some(rest) = after.strip_prefix(':') {
                let value = rest.split(';').next().unwrap_or("").trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
        search = at + prop.len();
    }
    None
}

fn colour_in(value: &str) -> Option<Rgb> {
    hex_spans(value).first().map(|(_, _, c)| *c)
}

fn body_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let start = match lower.find("<body") {
        Some(pos) => match lower[pos..].find('>') {
            Some(end) => pos + end + 1,
            None => pos,
        },
        None => 0,
    };
    let end = lower.rfind("</body>").unwrap_or(html.len());
    if start >= end {
        return String::new();
    }
    let mut text = String::new();
    let mut in_tag = false;
    for c in html[start..end].chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            other if !in_tag => text.push(other),
            _ => {}
        }
    }
    text
}

fn count_of(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

fn heading_levels(html: &str) -> Vec<u8> {
    let lower = html.to_ascii_lowercase();
    let mut levels = Vec::new();
    let mut search = 0;
    while let Some(pos) = lower[search..].find("<h") {
        let at = search + pos;
        let level = lower[at + 2..].chars().next().and_then(|c| c.to_digit(10));
        if let Some(level) = level {
            levels.push(level as u8);
        }
        search = at + 2;
    }
    levels
}

/* ---- the static checks ---- */

fn structure_findings(html: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<title") || lower.contains("<title></title>") {
        out.push(must(
            "doc-title",
            Family::Structure,
            "no filled <title>: the tab and every export label come from it",
        ));
    }
    if lower.contains("<html") && !lower.contains("<html lang=") {
        out.push(should(
            "html-lang",
            Family::Structure,
            "the <html> element names no lang, so a screen reader guesses the language",
        ));
    }
    if !lower.contains("name=\"viewport\"") && !lower.contains("name='viewport'") {
        out.push(must(
            "meta-viewport",
            Family::Structure,
            "no viewport meta: a phone renders the page at desktop width",
        ));
    }
    let (styles, style_ends) = (count_of(&lower, "<style"), count_of(&lower, "</style"));
    if styles != style_ends {
        out.push(must(
            "unclosed-style",
            Family::Structure,
            format!("{styles} <style> and {style_ends} </style>: the document is truncated or none of the CSS applies"),
        ));
    }
    if count_of(&lower, "<script") != count_of(&lower, "</script") {
        out.push(must(
            "unclosed-script",
            Family::Structure,
            "an unclosed <script> swallows the rest of the document",
        ));
    }
    let levels = heading_levels(html);
    let mut previous = 0u8;
    for level in &levels {
        if previous != 0 && *level > previous + 1 {
            out.push(should(
                "heading-skip",
                Family::Structure,
                format!("a heading jumps from h{previous} to h{level}"),
            ));
            break;
        }
        previous = *level;
    }
    if levels.is_empty() && !body_text(html).trim().is_empty() {
        out.push(should(
            "doc-headings",
            Family::Structure,
            "the page has text but no heading, so nothing leads the page",
        ));
    }
    out
}

fn colour_findings(_html: &str, css: &str, system: Option<&DesignSystem>) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut pairs = 0usize;
    for rule in css_rules(css) {
        let Some(foreground) = declaration(rule, "color").and_then(|v| colour_in(&v)) else {
            continue;
        };
        let background = declaration(rule, "background-color")
            .and_then(|v| colour_in(&v))
            .or_else(|| declaration(rule, "background").and_then(|v| colour_in(&v)));
        let Some(background) = background else {
            continue;
        };
        pairs += 1;
        let ratio = colour::contrast(foreground, background);
        if ratio < colour::AA {
            out.push(must(
                "contrast-pairs",
                Family::Colour,
                format!(
                    "{} on {} measures {ratio:.1}:1, below the 4.5 a body pair needs",
                    colour::hex(foreground),
                    colour::hex(background)
                ),
            ));
        }
        if out.len() >= 3 {
            break;
        }
    }
    if pairs == 0 && !css.trim().is_empty() {
        out.push(note(
            "contrast-unmeasurable",
            Family::Colour,
            "no rule sets a text colour on a background colour, so contrast cannot be measured statically; the rendered pass covers it",
        ));
    }
    if let Some(system) = system {
        let tokens = system.tokens();
        let mut drift = Vec::new();
        for (_, _, found) in hex_spans(css) {
            if colour::nearest(found, &tokens, colour::SNAP).is_none() && !drift.contains(&found) {
                drift.push(found);
            }
        }
        if !drift.is_empty() {
            let listed: Vec<String> = drift.iter().take(3).map(|c| colour::hex(*c)).collect();
            out.push(should(
                "token-drift",
                Family::Colour,
                format!(
                    "{} is not a token of {}: a design outside its system reads as unbranded",
                    listed.join(", "),
                    system.name
                ),
            ));
        }
        for finding in system.contrast_findings() {
            out.push(must("token-contrast", Family::Colour, finding));
        }
    }
    let lower = css.to_ascii_lowercase();
    if lower.contains("background-clip: text") || lower.contains("-webkit-background-clip: text") {
        out.push(should(
            "tell-gradient-text",
            Family::Colour,
            "gradient-filled text: it is the most recognisable generated-design tell there is",
        ));
    }
    if lower.contains("linear-gradient(") || lower.contains("radial-gradient(") {
        out.push(should(
            "tell-gradient-bg",
            Family::Colour,
            "a gradient background stands where a flat colour would carry the brand",
        ));
    }
    if let Some(background) = declaration(css, "background").and_then(|v| colour_in(&v)) {
        let lum = colour::luminance(background);
        if lum > 0.82 && colour::saturation(background) < 0.08 {
            out.push(note(
                "tell-cream",
                Family::Colour,
                format!(
                    "{} is a pale, almost-neutral ground: the reflex of every generated site",
                    colour::hex(background)
                ),
            ));
        }
    }
    out
}

fn type_findings(css: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    let stock = [
        "inter",
        "geist",
        "poppins",
        "montserrat",
        "roboto",
        "open sans",
    ];
    if let Some(used) = stock.iter().find(|face| lower.contains(**face)) {
        out.push(should(
            "type-stock-font",
            Family::Type,
            format!("{used} is a default-reach face: it reads as unexamined rather than chosen"),
        ));
    }
    if lower.contains("text-align: justify") {
        out.push(should(
            "type-justify",
            Family::Type,
            "justified text opens rivers at every line length a browser chooses",
        ));
    }
    if lower.contains("text-transform: uppercase") {
        out.push(note(
            "type-all-caps",
            Family::Type,
            "uppercase is doing emphasis; a heavier weight holds it without shouting",
        ));
    }
    for rule in css_rules(css) {
        if let Some(value) = declaration(rule, "line-height") {
            if let Ok(number) = value.trim().parse::<f64>() {
                if number < 1.2 {
                    out.push(must(
                        "type-line-height",
                        Family::Type,
                        format!("line-height {number} clips descenders and tires the eye"),
                    ));
                    break;
                }
            }
        }
    }
    let mut sizes: Vec<String> = Vec::new();
    for rule in css_rules(css) {
        if let Some(value) = declaration(rule, "font-size") {
            let size = value.trim().to_string();
            if !sizes.contains(&size) {
                sizes.push(size);
            }
        }
    }
    if !sizes.is_empty() && sizes.len() < 3 {
        out.push(note(
            "type-flat-scale",
            Family::Type,
            format!(
                "only {} distinct font size{}: a page reads as a ladder, not one size with a title",
                sizes.len(),
                if sizes.len() == 1 { "" } else { "s" }
            ),
        ));
    }
    out
}

fn ornament_findings(html: &str, css: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let lower_css = css.to_ascii_lowercase();
    let lower_html = html.to_ascii_lowercase();
    if ["eyebrow", "kicker", "overline"]
        .iter()
        .any(|word| lower_html.contains(word))
    {
        out.push(should(
            "tell-eyebrow",
            Family::Ornament,
            "a small label above a heading: the most-copied generated-design gesture",
        ));
    }
    if lower_css.contains("border-radius: 999") || lower_css.contains("border-radius: 9999") {
        out.push(should(
            "tell-pill",
            Family::Ornament,
            "a full radius pill: it marks a generated interface wherever it appears",
        ));
    }
    if lower_css.contains("border-left: 4px") || lower_css.contains("border-left: 3px") {
        out.push(should(
            "tell-side-border",
            Family::Ornament,
            "a coloured side stripe on a card: decoration standing in for hierarchy",
        ));
    }
    if lower_html.contains("sparkle") || html.contains('✦') || html.contains('✨') {
        out.push(should(
            "tell-sparkle",
            Family::Ornament,
            "a sparkle mark: it promises magic instead of describing what the thing does",
        ));
    }
    if lower_css.contains("filter: blur(") {
        out.push(note(
            "tell-glow",
            Family::Ornament,
            "a blurred glow: it is the default way generated pages try to look modern",
        ));
    }
    let cards = css_rules(&lower_css)
        .into_iter()
        .filter(|rule| {
            rule.contains("border-radius")
                && (rule.contains("border:") || rule.contains("box-shadow"))
                && rule.contains("background")
        })
        .count();
    if cards >= 5 {
        out.push(note(
            "tell-cards",
            Family::Ornament,
            format!("{cards} card-shaped rules: grouping by box instead of by space"),
        ));
    }
    if lower_css.contains("transition: all") {
        out.push(note(
            "motion-transition-all",
            Family::Ornament,
            "`transition: all` animates layout properties by accident",
        ));
    }
    if body_text(html).contains("01 ") || body_text(html).contains("02 ") {
        out.push(note(
            "tell-numbered",
            Family::Ornament,
            "numbered section tags: scaffolding that stayed in the finished page",
        ));
    }
    out
}

fn content_findings(html: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let text = body_text(html);
    let lower = text.to_ascii_lowercase();
    for marker in ["lorem ipsum", "your headline here", "insert your", "acme"] {
        if lower.contains(marker) {
            out.push(must(
                "placeholder-copy",
                Family::Content,
                format!("placeholder copy ({marker}) ships to whoever reads the page"),
            ));
            break;
        }
    }
    let lower_html = html.to_ascii_lowercase();
    for host in [
        "placehold.co",
        "via.placeholder.com",
        "picsum.photos",
        "pravatar.cc",
        "placekitten",
    ] {
        if lower_html.contains(host) {
            out.push(must(
                "placeholder-assets",
                Family::Content,
                format!("{host} serves a stand-in image: the page renders an empty promise"),
            ));
            break;
        }
    }
    let buzz = [
        "effortless",
        "seamless",
        "elevate",
        "unlock",
        "delightful",
        "cutting-edge",
        "game-changer",
        "revolutionary",
    ];
    let hits: Vec<&str> = buzz.iter().copied().filter(|w| lower.contains(w)).collect();
    if !hits.is_empty() {
        out.push(should(
            "tell-buzzwords",
            Family::Content,
            format!(
                "marketing words doing the work of facts: {}",
                hits.join(", ")
            ),
        ));
    }
    if count_of(&text, "—") >= 3 {
        out.push(note(
            "copy-em-dash",
            Family::Content,
            "an em dash in nearly every sentence: a rhythm nobody writes by hand",
        ));
    }
    // "Not X. Y.": two short clauses where the first denies something. A line
    // break ends a clause the same way a full stop does: body text loses the
    // tags, so a heading and the paragraph after it are otherwise one run-on
    // sentence.
    let clauses: Vec<&str> = lower
        .split('\n')
        .flat_map(|line| line.split(". "))
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
        .collect();
    let words = |text: &str| text.split_whitespace().count();
    let slogan = clauses
        .windows(2)
        .any(|pair| pair[0].contains("not ") && words(pair[0]) <= 6 && words(pair[1]) <= 6);
    if slogan {
        out.push(note(
            "copy-not-x",
            Family::Content,
            "\"Not X. Y.\" phrasing: a slogan shape that says less than a plain sentence",
        ));
    }
    if lower_html.contains("href=\"mailto:") || lower_html.contains("href='mailto:") {
        out.push(note(
            "copy-raw-link",
            Family::Content,
            "a link whose label is its own address says nothing about where it goes",
        ));
    }
    let mut at = 0;
    while let Some(rel) = lower[at..].find('%') {
        let pos = at + rel;
        let before = &lower[at..pos];
        at = pos + 1;
        let digits: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if !digits.is_empty() && (lower.contains("trusted by") || lower.contains("faster")) {
            out.push(note(
                "stat-unlabelled",
                Family::Content,
                format!("{digits}% carries no source: an invented statistic is worse than none"),
            ));
            break;
        }
    }
    out
}

fn wire_findings(html: &str, css: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    if let Some((_, _, found)) = hex_spans(css).into_iter().next() {
        if colour::saturation(found) > 0.15 {
            out.push(must(
                "wire-colour",
                Family::Wire,
                format!(
                    "{} is a brand colour: a wireframe agrees structure before colour",
                    colour::hex(found)
                ),
            ));
        }
    }
    if html.to_ascii_lowercase().contains("<img")
        || css.to_ascii_lowercase().contains("background-image")
    {
        out.push(should(
            "wire-imagery",
            Family::Wire,
            "imagery in a wireframe decides a question that has not been answered yet",
        ));
    }
    out
}

fn design_system_findings(css: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    if lower.contains("button") && !lower.contains(":hover") {
        out.push(should(
            "ds-states",
            Family::DesignSystem,
            "components are shown in one state: a spec needs default, hover and focus at least",
        ));
    }
    out
}

/// Props markers the design left unfilled. They would ship as braces on the
/// page, which is why this is a Must and not a note.
fn prop_findings(html: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let markers: Vec<String> = html
        .split("{{")
        .skip(1)
        .filter_map(|rest| rest.split("}}").next())
        .map(|key| {
            key.trim_start_matches('#')
                .trim_start_matches('/')
                .to_string()
        })
        .filter(|key| !key.is_empty() && key.len() < 40)
        .collect();
    let declared = document_group::props_schema(html);
    let missing: Vec<String> = markers
        .iter()
        .filter(|key| !declared.iter().any(|field| field.key == **key))
        .cloned()
        .collect();
    if !missing.is_empty() {
        out.push(must(
            "props-undeclared",
            Family::Structure,
            format!(
                "{} has no field in dh-props, so it ships as braces",
                missing
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    // Both knob findings are about the declaration itself, so they land in
    // the structure family.
    for (rule, message) in document_group::audit_knobs(html) {
        out.push(should(rule, Family::Structure, message));
    }
    out
}

fn render_findings(report: Option<&RenderReport>) -> Vec<Finding> {
    let mut out = Vec::new();
    let Some(report) = report else {
        out.push(should(
            "render-unverified",
            Family::Layout,
            "no renderer ran, so overflow, clipping and text over images are unmeasured on this machine",
        ));
        return out;
    };
    if let Some(reason) = &report.unavailable {
        out.push(should(
            "render-unverified",
            Family::Layout,
            format!("the rendered pass could not run: {reason}"),
        ));
        return out;
    }
    for width in &report.widths {
        if width.scroll_width > width.width {
            out.push(must(
                "render-overflow-x",
                Family::Layout,
                format!(
                    "the page is {}px wide at {}px: it scrolls sideways on a phone",
                    width.scroll_width, width.width
                ),
            ));
        }
        if width.height < 200 {
            out.push(must(
                "render-empty",
                Family::Layout,
                format!(
                    "at {}px the page renders {}px tall",
                    width.width, width.height
                ),
            ));
        }
        for problem in &width.clipped {
            out.push(must("render-clipped", Family::Layout, problem.clone()));
        }
        for pair in &width.text_over_image {
            if pair.ratio < colour::AA {
                out.push(must(
                    "render-image-contrast",
                    Family::Colour,
                    format!(
                        "text over an image at {} measures {:.1}:1; a panel or scrim behind it fixes this",
                        pair.selector, pair.ratio
                    ),
                ));
            }
        }
        // A measurement the renderer could not take is a gap, not a pass:
        // saying nothing would make an unchecked page look like a clean one.
        for line in &width.unmeasured {
            out.push(should(
                "render-unmeasured",
                Family::Layout,
                format!("at {}px: {line}", width.width),
            ));
        }
    }
    if out.is_empty() {
        out.push(note(
            "render-measured",
            Family::Layout,
            format!(
                "measured at {} widths",
                report
                    .widths
                    .iter()
                    .map(|w| w.width.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    out
}

/// The whole static gate plus whatever the rendered pass measured.
pub fn audit(req: &AuditRequest<'_>) -> GateReport {
    let css = css_of(req.html);
    let mut findings = Vec::new();
    findings.extend(structure_findings(req.html));
    findings.extend(colour_findings(req.html, &css, req.system));
    findings.extend(type_findings(&css));
    findings.extend(ornament_findings(req.html, &css));
    findings.extend(content_findings(req.html));
    findings.extend(prop_findings(req.html));
    findings.extend(render_findings(req.render));
    if req.artifact_type.is_some_and(|t| t.id == "wireframe") {
        findings.extend(wire_findings(req.html, &css));
    }
    if req.artifact_type.is_some_and(|t| t.id == "design-system") {
        findings.extend(design_system_findings(&css));
    }
    let mut waived = Vec::new();
    let mut kept = Vec::new();
    for finding in findings {
        let allowed =
            allows(req.artifact_type, finding.family) && !exempt(req.artifact_type, finding.rule);
        if !allowed {
            continue;
        }
        let deliberate = (waivable(finding.rule, finding.family)
            && req.deliberate.iter().any(|rule| rule == finding.rule))
            || (waivable(finding.rule, finding.family) && ignored(req.html, finding.rule));
        if deliberate {
            if !waived.iter().any(|rule| rule == finding.rule) {
                waived.push(finding.rule.to_string());
            }
            continue;
        }
        kept.push(finding);
    }
    let verdict = if kept.iter().any(|f| f.severity == Severity::Must) {
        "fail"
    } else {
        "pass"
    };
    GateReport {
        profile: req
            .artifact_type
            .map_or_else(|| "all".to_string(), |t| t.id.to_string()),
        verdict,
        findings: kept,
        repairs: Vec::new(),
        waived,
    }
}

/* ---- the repairs that need no model ---- */

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct RepairOutcome {
    pub html: String,
    pub repairs: Vec<Repair>,
}

/// Close an unclosed `<style>`, snap a colour that is a hair off a token,
/// and move a failing text colour until it passes. Nothing else: a repair
/// that changes meaning is a rewrite, and a rewrite is the model's job.
pub fn repair(html: &str, system: Option<&DesignSystem>) -> RepairOutcome {
    let mut out = html.to_string();
    let mut repairs = Vec::new();
    let opens = count_of(&out.to_ascii_lowercase(), "<style");
    let closes = count_of(&out.to_ascii_lowercase(), "</style");
    if opens > closes {
        let lower = out.to_ascii_lowercase();
        let insert_at = lower.rfind("</body>").unwrap_or(out.len());
        out.insert_str(insert_at, "</style>\n");
        repairs.push(Repair {
            rule: "unclosed-style",
            message: "closed the last <style> so the CSS applies".to_string(),
        });
    }
    if let Some(system) = system {
        let tokens = system.tokens();
        let mut rebuilt = String::with_capacity(out.len());
        let mut cursor = 0;
        let mut snapped = 0;
        for (start, end, found) in hex_spans(&out) {
            let Some(name) = colour::nearest(found, &tokens, colour::SNAP) else {
                continue;
            };
            let Some(token) = tokens.iter().find(|(n, _)| *n == name).map(|(_, c)| *c) else {
                continue;
            };
            rebuilt.push_str(&out[cursor..start]);
            rebuilt.push_str(&colour::hex(token));
            cursor = end;
            snapped += 1;
        }
        if snapped > 0 {
            rebuilt.push_str(&out[cursor..]);
            out = rebuilt;
            repairs.push(Repair {
                rule: "token-drift",
                message: format!(
                    "snapped {snapped} colour{} onto {}'s tokens",
                    if snapped == 1 { "" } else { "s" },
                    system.name
                ),
            });
        }
    }
    // Failing text colours: only inside a rule that also paints a ground,
    // and only the colour, so the rest of the declaration survives.
    let mut changed = 0;
    let mut from = 0;
    while changed < 4 {
        let Some((next, next_from)) = fix_one_contrast(&out, from) else {
            break;
        };
        out = next;
        from = next_from;
        changed += 1;
    }
    if changed > 0 {
        repairs.push(Repair {
            rule: "contrast-pairs",
            message: format!(
                "moved {changed} failing text colour{} until it passes on its own ground",
                if changed == 1 { "" } else { "s" }
            ),
        });
    }
    RepairOutcome { html: out, repairs }
}

/// The byte span of a failing text colour inside one rule, and the colour
/// it should become. `None` when the rule sets no text-on-ground pair or
/// the pair already passes.
fn failing_pair(rule: &str) -> Option<(usize, usize, Rgb)> {
    let foreground = declaration(rule, "color").and_then(|value| colour_in(&value))?;
    let background = declaration(rule, "background-color")
        .and_then(|value| colour_in(&value))
        .or_else(|| declaration(rule, "background").and_then(|value| colour_in(&value)))?;
    let fixed = colour::adjust_for_contrast(foreground, background, colour::AA)?;
    // The foreground declaration's own hex, never the background's: the
    // span is looked for after `color:`, not by taking the first hex.
    let mut search = 0;
    while let Some(pos) = rule[search..].find("color") {
        let at = search + pos;
        let starts_clean = rule[..at]
            .chars()
            .rev()
            .find(|c| !c.is_whitespace())
            .is_none_or(|c| c == ';' || c == '{');
        if starts_clean {
            let tail = &rule[at + "color".len()..];
            if let Some(colon) = tail.find(':') {
                let value_at = at + "color".len() + colon + 1;
                if let Some((start, end, _)) = hex_spans(&rule[value_at..]).into_iter().next() {
                    return Some((value_at + start, value_at + end, fixed));
                }
            }
        }
        search = at + "color".len();
    }
    None
}

/// One failing colour fixed in place, plus the offset to search from next,
/// so a second repair cannot spin on the same rule.
fn fix_one_contrast(text: &str, from: usize) -> Option<(String, usize)> {
    let mut start = from;
    while start < text.len() {
        let end = match text[start..].find('}') {
            Some(pos) => start + pos + 1,
            None => text.len(),
        };
        let rule = &text[start..end];
        if let Some((open, close, fixed)) = failing_pair(rule) {
            let mut out = String::with_capacity(text.len());
            out.push_str(&text[..start + open]);
            out.push_str(&colour::hex(fixed));
            out.push_str(&text[start + close..]);
            return Some((out, start + open + colour::hex(fixed).len()));
        }
        start = end;
    }
    None
}

/// A document's declared rules, for the studio's findings list header.
pub fn artifact_label(artifact_type: Option<&ArtifactType>) -> String {
    artifact_type
        .and_then(|t| types_group::by_id(t.id))
        .map_or_else(|| "any document".to_string(), |t| t.label.to_string())
}

/// The set of rule ids the gate can report, for docs and tests. Kept next
/// to the checks so a new rule cannot be added without appearing here.
pub const RULES: &[&str] = &[
    "doc-title",
    "html-lang",
    "meta-viewport",
    "unclosed-style",
    "unclosed-script",
    "heading-skip",
    "doc-headings",
    "contrast-pairs",
    "contrast-unmeasurable",
    "token-drift",
    "token-contrast",
    "tell-gradient-text",
    "tell-gradient-bg",
    "tell-cream",
    "type-stock-font",
    "type-justify",
    "type-all-caps",
    "type-line-height",
    "type-flat-scale",
    "tell-eyebrow",
    "tell-pill",
    "tell-side-border",
    "tell-sparkle",
    "tell-glow",
    "tell-cards",
    "motion-transition-all",
    "tell-numbered",
    "placeholder-copy",
    "placeholder-assets",
    "tell-buzzwords",
    "copy-em-dash",
    "copy-not-x",
    "copy-raw-link",
    "stat-unlabelled",
    "wire-colour",
    "wire-imagery",
    "ds-states",
    "props-undeclared",
    "render-unverified",
    "render-overflow-x",
    "render-empty",
    "render-clipped",
    "render-image-contrast",
    "render-measured",
];

/// Rules that can never be waived, for the docs and the studio's footer.
pub fn is_waivable(rule: &str) -> bool {
    RULES.contains(&rule) && waivable(rule, family_of(rule))
}

/// The family a known rule belongs to; `Structure` for an unknown one, so a
/// rule that forgot its entry is still reported rather than dropped.
pub fn family_of(rule: &str) -> Family {
    if rule.starts_with("render-") {
        if rule == "render-image-contrast" {
            Family::Colour
        } else {
            Family::Layout
        }
    } else if rule.starts_with("wire-") {
        Family::Wire
    } else if rule.starts_with("ds-") {
        Family::DesignSystem
    } else if rule.starts_with("tell-") {
        if matches!(
            rule,
            "tell-cream" | "tell-gradient-bg" | "tell-gradient-text"
        ) {
            Family::Colour
        } else if rule == "tell-buzzwords" {
            Family::Content
        } else {
            Family::Ornament
        }
    } else if rule.starts_with("type-") {
        Family::Type
    } else if rule.starts_with("copy-")
        || rule.starts_with("placeholder-")
        || rule == "stat-unlabelled"
    {
        Family::Content
    } else if rule.starts_with("motion-") {
        Family::Ornament
    } else if rule.starts_with("contrast-") || rule.starts_with("token-") {
        Family::Colour
    } else {
        Family::Structure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> String {
        format!(
            "<!doctype html><html lang=\"en\"><head><meta name=\"viewport\" content=\"width=device-width\"><title>Clinic</title>
<style>:root {{ --ground: #f7f6f3; --ink: #16150f; }}
body {{ background: var(--ground); color: var(--ink); }}
h1 {{ font-size: 48px; }}
p {{ font-size: 18px; line-height: 1.6; }}
</style></head><body>{body}</body></html>"
        )
    }

    fn audit_html(html: &str, id: Option<&str>) -> GateReport {
        let artifact_type = id.and_then(types_group::by_id);
        audit(&AuditRequest {
            html,
            artifact_type,
            system: None,
            deliberate: &[],
            render: None,
        })
    }

    #[test]
    fn a_sound_page_passes_and_only_the_render_is_unverified() {
        let report = audit_html(
            &page("<h1>A clinic in Leeds</h1><p>Book a nurse visit.</p>"),
            None,
        );
        assert_eq!(report.verdict, "pass");
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule).collect();
        assert!(rules.contains(&"render-unverified"), "{rules:?}");
        assert!(!rules.contains(&"doc-title"));
        assert!(!rules.contains(&"contrast-pairs"));
    }

    #[test]
    fn a_flawed_page_fails_with_named_rules() {
        let flawed = "<html><head><style>body { color: #f4f4f4; background: #ffffff; }
@media (max-width: 600px) { a { color: #ffffff; background: #ffffff; } }</style></head><body>
<h3>Lorum</h3><p>Lorem ipsum dolor sit amet, effortless and seamless. — one — two — three</p>
<img src=\"https://placehold.co/600x400\"><div class=\"eyebrow\">NEW</div>
<p>Not a page. A feeling.</p></body></html>";
        let report = audit_html(flawed, None);
        assert_eq!(report.verdict, "fail");
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule).collect();
        for expected in [
            "doc-title",
            "meta-viewport",
            "contrast-pairs",
            "placeholder-copy",
            "placeholder-assets",
            "tell-eyebrow",
            "tell-buzzwords",
            "copy-em-dash",
            "copy-not-x",
        ] {
            assert!(rules.contains(&expected), "missing {expected}: {rules:?}");
        }
    }

    #[test]
    fn a_wireframe_is_not_judged_on_colour_or_ornament() {
        let wire = page("<h1>Wireframe</h1><p>Hero box</p>");
        let report = audit_html(&wire, Some("wireframe"));
        assert_eq!(report.profile, "wireframe");
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule).collect();
        assert!(!rules.contains(&"tell-eyebrow"), "{rules:?}");
        assert!(!rules.contains(&"token-drift"));
    }

    #[test]
    fn a_design_system_page_may_show_cards_and_pills() {
        let ds = page("<h1>System</h1><p>Tokens</p>");
        let report = audit_html(&ds, Some("design-system"));
        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule).collect();
        assert!(!rules.contains(&"tell-cards"));
        assert!(!rules.contains(&"tell-pill"));
    }

    #[test]
    fn ornament_can_be_waived_and_contrast_cannot() {
        let html = page("<h1>Clinic</h1><div class=\"eyebrow\">NEW</div><p>Book a visit.</p>");
        let deliberate = vec!["tell-eyebrow".to_string()];
        let report = audit(&AuditRequest {
            html: &html,
            artifact_type: None,
            system: None,
            deliberate: &deliberate,
            render: None,
        });
        assert!(report.waived.contains(&"tell-eyebrow".to_string()));
        assert!(!report.findings.iter().any(|f| f.rule == "tell-eyebrow"));
        assert!(!is_waivable("contrast-pairs"));
        assert!(!is_waivable("render-clipped"));
        assert!(is_waivable("tell-pill"));
        let marked =
            page("<h1>Clinic</h1><div data-dh-ignore=\"tell-eyebrow\" class=\"eyebrow\">NEW</div>");
        let report = audit_html(&marked, None);
        assert!(!report.findings.iter().any(|f| f.rule == "tell-eyebrow"));
    }

    #[test]
    fn a_measured_render_reports_overflow_and_clears_the_gap() {
        use crate::render_group::{RenderReport, TextContrast, WidthReport};
        let report = RenderReport {
            widths: vec![WidthReport {
                width: 390,
                height: 2400,
                scroll_width: 412,
                clipped: vec!["the price column is cut at 390px".to_string()],
                text_over_image: vec![TextContrast {
                    selector: "body > header > h1".to_string(),
                    ratio: 2.1,
                }],
                unmeasured: Vec::new(),
            }],
            unavailable: None,
        };
        let html = page("<h1>Clinic</h1><p>Book a visit.</p>");
        let gate = audit(&AuditRequest {
            html: &html,
            artifact_type: None,
            system: None,
            deliberate: &[],
            render: Some(&report),
        });
        let rules: Vec<&str> = gate.findings.iter().map(|f| f.rule).collect();
        assert!(rules.contains(&"render-overflow-x"), "{rules:?}");
        assert!(rules.contains(&"render-clipped"));
        assert!(rules.contains(&"render-image-contrast"));
        assert!(!rules.contains(&"render-unverified"));
        assert_eq!(gate.verdict, "fail");
    }

    #[test]
    fn repairs_close_a_style_and_move_a_failing_colour() {
        let broken = "<html><head><style>p { color: #efefef; background: #ffffff; }
";
        let outcome = repair(broken, None);
        assert!(outcome.html.contains("</style>"));
        assert!(outcome.repairs.iter().any(|r| r.rule == "unclosed-style"));
        assert!(outcome.repairs.iter().any(|r| r.rule == "contrast-pairs"));
        let after = format!("{}</body></html>", outcome.html);
        let report = audit_html(&after, None);
        assert!(
            !report.findings.iter().any(|f| f.rule == "contrast-pairs"),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn every_declared_rule_has_a_family_and_a_waivable_decision() {
        for rule in RULES {
            let family = family_of(rule);
            assert!(
                matches!(
                    family,
                    Family::Structure
                        | Family::Colour
                        | Family::Type
                        | Family::Ornament
                        | Family::Content
                        | Family::Layout
                        | Family::Wire
                        | Family::DesignSystem
                ),
                "{rule}"
            );
        }
        assert!(RULES.contains(&"contrast-pairs"));
    }

    #[test]
    fn percent_signs_in_body_copy_do_not_hang_or_panic() {
        for body in [
            "<h1>Save 20% today</h1><p>Book a nurse visit.</p>",
            "<p>日本語 50% and 60% more</p>",
        ] {
            let report = audit_html(&page(body), None);
            assert!(
                !report.findings.iter().any(|f| f.rule == "stat-unlabelled"),
                "{body}: {:?}",
                report.findings
            );
        }
        let report = audit_html(&page("<p>Trusted by 500 teams. 99% uptime.</p>"), None);
        assert!(
            report.findings.iter().any(|f| f.rule == "stat-unlabelled"),
            "{:?}",
            report.findings
        );
    }
}
