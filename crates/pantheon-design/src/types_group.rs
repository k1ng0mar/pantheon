//! artifact types: what a design is, and the build contract each type
//! carries. the type is data, not prompt text: it decides the gate profile,
//! the canvas framing (a deck is 1920x1080 frames, a phone screen is 390
//! wide) and what the studio offers in the type picker.

/// one artifact type and the rules its build must follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ArtifactType {
    pub id: &'static str,
    pub label: &'static str,
    pub blurb: &'static str,
    /// lines handed to the model as the build contract. each names a
    /// failure it prevents, never decoration.
    pub contract: &'static [&'static str],
}

pub const ARTIFACT_TYPES: &[ArtifactType] = &[
    ArtifactType {
        id: "website",
        label: "Website or landing page",
        blurb: "A marketing or content page with one job: convert.",
        contract: &[
            "Marketing page: the first viewport carries what this is, the evidence for it and one primary action.",
            "Sections answer a visitor's questions in order; no section exists only to fill space.",
            "One primary call to action, repeated at most once near the end.",
        ],
    },
    ArtifactType {
        id: "web-app",
        label: "Web app screen",
        blurb: "A clickable product screen with real states.",
        contract: &[
            "App screen: the work owns the screen; navigation is a rail or bar, never the subject.",
            "Show the real states the screen has: empty, loaded, error, and a busy state where it applies.",
            "Controls look and behave like controls; the primary action is visually first.",
        ],
    },
    ArtifactType {
        id: "mobile-app",
        label: "Mobile app screens",
        blurb: "Phone-frame screens with native patterns.",
        contract: &[
            "Render inside a phone frame about 390 pixels wide, with the platform's own chrome.",
            "Touch targets are at least 44 pixels; no hover-only affordance.",
            "Show two to four key screens side by side, each labelled.",
        ],
    },
    ArtifactType {
        id: "dashboard",
        label: "Dashboard or tool",
        blurb: "Dense data: metrics, tables, one workflow.",
        contract: &[
            "Information architecture first: what an operator needs at a glance, then what they need on demand.",
            "Charts use filled encodings with labelled sample values; no outline-only chart.",
            "Consistent spacing scale, tabular figures, one accent reserved for what needs attention.",
        ],
    },
    ArtifactType {
        id: "wireframe",
        label: "Wireframe",
        blurb: "Greyscale structure before any visual design.",
        contract: &[
            "Greyscale only: no brand colour, no web fonts, no imagery.",
            "Every region is a labelled box naming what it will hold and how big it is.",
            "Hierarchy comes from size and weight alone; numbered section tags are allowed here.",
        ],
    },
    ArtifactType {
        id: "design-system",
        label: "Design system",
        blurb: "Tokens, type scale, components with states, rules.",
        contract: &[
            "A reference someone else builds from: tokens first, then type, then components, then rules.",
            "Every colour token shows its role, its value and its measured contrast on the surfaces it is used on.",
            "Every component shows its real states: default, hover, focus, disabled, error.",
            "This is a document, not a marketing page: density beats spectacle.",
        ],
    },
    ArtifactType {
        id: "slides",
        label: "Slide deck",
        blurb: "One idea per 16:9 frame.",
        contract: &[
            "Each slide is a self-contained frame, marked `<section data-slide>` so it exports one page per slide.",
            "Frame CSS: `section[data-slide] { width: 100%; aspect-ratio: 16 / 9; container-type: inline-size; overflow: hidden; box-sizing: border-box; }`.",
            "Size everything inside a slide in `cqw`, so the frame scales as one picture: 96px at 1920 wide is 5cqw.",
            "Keep slide text as real text, never baked into an image, so it stays editable after export.",
            "One idea per slide, titles at least 36px and body at least 24px at 1920 wide.",
        ],
    },
    ArtifactType {
        id: "one-pager",
        label: "One-pager",
        blurb: "One polished page, readable or printable.",
        contract: &[
            "A single page read top to bottom: proposal, summary or flyer.",
            "Typographic hierarchy carries it: a strong headline, scannable sections, a clear summary block.",
            "Print-friendly: no hover-only information, body text at a readable print size.",
        ],
    },
    ArtifactType {
        id: "social",
        label: "Marketing asset",
        blurb: "One fixed-size graphic, minimal copy.",
        contract: &[
            "A fixed-canvas composition: name the intended dimensions in a caption.",
            "Bold and self-contained; the accent and the display face do the work.",
            "Minimal copy: one line that could be read at thumbnail size.",
        ],
    },
];

pub fn by_id(id: &str) -> Option<&'static ArtifactType> {
    let want = id.trim().to_ascii_lowercase();
    ARTIFACT_TYPES.iter().find(|t| t.id == want)
}

/// Resolve what the user typed back to a type: an id, a label, or the
/// words of a label. `None` means "ask", never a silent default.
pub fn resolve(value: &str) -> Option<&'static ArtifactType> {
    let v = value.trim().to_ascii_lowercase();
    if v.is_empty() {
        return None;
    }
    if let Some(found) = by_id(&v) {
        return Some(found);
    }
    if let Some(found) = ARTIFACT_TYPES
        .iter()
        .find(|t| t.label.to_ascii_lowercase() == v)
    {
        return Some(found);
    }
    ARTIFACT_TYPES.iter().find(|t| {
        t.label
            .to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word.len() > 3 && v.contains(word))
    })
}

/// Type from the brief when the user named none. Scores word hits; ties go
/// to the earlier type, so the answer is stable.
pub fn infer_from_brief(brief: &str) -> Option<&'static ArtifactType> {
    let text = brief.to_ascii_lowercase();
    if text.trim().is_empty() {
        return None;
    }
    let signals: &[(&str, &[&str])] = &[
        (
            "website",
            &[
                "landing",
                "website",
                "site",
                "marketing",
                "homepage",
                "startup",
                "pricing",
            ],
        ),
        (
            "web-app",
            &["prototype", "workflow", "portal", "platform", "product ui"],
        ),
        (
            "mobile-app",
            &["mobile", "phone", "ios", "android", "app screen"],
        ),
        (
            "dashboard",
            &[
                "dashboard",
                "admin",
                "metrics",
                "analytics",
                "monitor",
                "tracker",
            ],
        ),
        (
            "design-system",
            &[
                "design system",
                "design tokens",
                "token sheet",
                "style guide",
                "ui kit",
            ],
        ),
        (
            "wireframe",
            &["wireframe", "lo-fi", "low fidelity", "sketch", "skeleton"],
        ),
        ("slides", &["deck", "slide", "presentation", "pitch"]),
        (
            "one-pager",
            &["one-pager", "one pager", "flyer", "proposal", "fact sheet"],
        ),
        (
            "social",
            &[
                "social",
                "banner",
                "ad creative",
                "instagram",
                "email header",
            ],
        ),
    ];
    let mut best: Option<(&'static str, usize)> = None;
    for (id, words) in signals {
        let score = words.iter().filter(|w| text.contains(**w)).count();
        if score > 0 && best.is_none_or(|(_, top)| score > top) {
            best = Some((id, score));
        }
    }
    best.and_then(|(id, _)| by_id(id))
}

/// The build contract block handed to the model, or an empty string.
pub fn to_prompt_text(artifact_type: Option<&ArtifactType>) -> String {
    let Some(t) = artifact_type else {
        return String::new();
    };
    let mut out = format!("ARTIFACT TYPE: {}\n", t.label);
    for line in t.contract {
        out.push_str("- ");
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// Picker labels, in order.
pub fn labels() -> Vec<&'static str> {
    ARTIFACT_TYPES.iter().map(|t| t.label).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_resolve_and_unknown_words_do_not() {
        assert_eq!(by_id("slides").unwrap().id, "slides");
        assert_eq!(resolve("Slide deck").unwrap().id, "slides");
        assert_eq!(resolve("design system").unwrap().id, "design-system");
        assert!(resolve("").is_none());
        assert!(resolve("interpretive dance").is_none());
        assert_eq!(ARTIFACT_TYPES.len(), labels().len());
    }

    #[test]
    fn briefs_are_read_only_when_they_name_a_type() {
        assert_eq!(
            infer_from_brief("a pricing page for a coffee subscription")
                .unwrap()
                .id,
            "website"
        );
        assert_eq!(
            infer_from_brief("a dashboard for the clinic's intake")
                .unwrap()
                .id,
            "dashboard"
        );
        assert!(infer_from_brief("").is_none());
        assert!(infer_from_brief("something nice").is_none());
    }

    #[test]
    fn the_contract_block_names_the_type_and_every_rule() {
        let text = to_prompt_text(by_id("slides"));
        assert!(text.starts_with("ARTIFACT TYPE: Slide deck"));
        assert!(text.contains("data-slide"));
        assert_eq!(to_prompt_text(None), "");
    }
}
