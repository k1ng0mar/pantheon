//! the critic: a design director's review, run through an auxiliary model.
//!
//! the gate checks mechanics. this checks taste: does anything stand out
//! that should not, is there one focal point, does it read as this product.
//! the host owns the model call (pantheon's aux slots); this crate owns the
//! question, the answer's shape, and the rule that an unreadable answer is
//! no review at all - never a pass.

use crate::{DesignError, Result};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CritiqueVerdict {
    Ship,
    Fix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IssueSeverity {
    P0,
    P1,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CritiqueIssue {
    pub severity: IssueSeverity,
    pub issue: String,
    pub fix: String,
}

impl CritiqueIssue {
    /// A must-fix issue: the repair loop only spends another rewrite on a
    /// P0, so the boundary has to be one function.
    pub fn is_must_fix(&self) -> bool {
        self.severity == IssueSeverity::P0
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Critique {
    pub verdict: CritiqueVerdict,
    pub summary: String,
    pub issues: Vec<CritiqueIssue>,
    /// which model answered, so a stored review can be read years later.
    pub model: String,
}

impl Critique {
    pub fn has_must_fix(&self) -> bool {
        self.issues.iter().any(CritiqueIssue::is_must_fix)
    }

    /// The issues as the lines a rewrite prompt carries.
    pub fn fix_lines(&self) -> Vec<String> {
        self.issues
            .iter()
            .map(|issue| {
                format!(
                    "[{}] {} -> {}",
                    if issue.is_must_fix() { "P0" } else { "P1" },
                    issue.issue,
                    issue.fix
                )
            })
            .collect()
    }
}

pub struct CritiqueRequest {
    pub brief: String,
    pub html: String,
    /// the gate's findings, so the critic does not repeat mechanics.
    pub gate_summary: String,
    /// a screenshot of the rendered page, when a vision slot exists.
    pub screenshot: Option<PathBuf>,
}

/// The rubric. Written from this project's own tell catalogue
/// (`ai-slop-tells`, `web-designer/references/slop.md`), not copied from a
/// studio that is only a functional reference.
pub const RUBRIC: &str = "\
You are a senior design director reviewing a finished HTML design before it ships. You did not make it, and your job is to find what is wrong with it.

Judge taste and fit, not mechanics: a separate checker already measured contrast, overflow and placeholder content.

1. First impression. Would a design director point at anything and ask what it is? Name the single element that stands out without earning it.
2. The generated look. Flag any of: a gradient wash behind the hero, gradient text, emoji used as icons, a coloured side stripe on a card, an icon beside every heading, a pill label above every heading, cards inside cards, a decorative grid or dot background, a blurred glow, sparks or sparkles, invented numbers, three or more buttons competing in one viewport, a pale cream ground used as a reflex, a stock web font chosen by default.
3. Hierarchy. Is there one focal point per screen? Can you tell in three seconds what this page is and what to do? Does the type form a ladder?
4. Restraint. One accent used sparingly, space doing real work, no decoration that is not communication.
5. Domain fit. Does it read as this product for this audience, or could the same page sell anything?
6. Typography. Display and body faces distinct, sizes from a scale, nothing clipped or set so tight it suffocates.

When a screenshot is attached, also judge the rendered page: composition and balance, rhythm and spacing, whether the display face actually carries the headline, and whether the accent lands where it matters.

Reply with one JSON object and nothing else:
{\"verdict\":\"ship\"|\"fix\",\"summary\":\"one or two sentences a director would actually say\",\"issues\":[{\"severity\":\"P0\"|\"P1\",\"issue\":\"what is wrong\",\"fix\":\"the specific change\"}]}

P0 is a real problem a client would notice. P1 is worth fixing, not embarrassing. At most five issues. If the design is genuinely fine, say ship with no issues: do not invent problems to look thorough.";

/// The system and user messages for the critic call. The host sends these
/// through whichever aux model the operator configured.
pub fn messages(req: &CritiqueRequest) -> (String, String) {
    let gate = if req.gate_summary.trim().is_empty() {
        "The mechanical checker reported no findings.".to_string()
    } else {
        format!(
            "The mechanical checker already reported (being fixed separately): {}",
            req.gate_summary.trim()
        )
    };
    let screenshot = if req.screenshot.is_some() {
        "A screenshot of the rendered design is attached. Judge the rendered look with it; use the HTML for structure and copy."
    } else {
        "No screenshot is attached, so judge the document and say which parts you could not see rendered."
    };
    let user = format!(
        "BRIEF:\n{}\n\n{}\n\n{}\n\nDESIGN HTML:\n{}",
        if req.brief.trim().is_empty() {
            "(no brief text)"
        } else {
            req.brief.trim()
        },
        gate,
        screenshot,
        req.html
    );
    (RUBRIC.to_string(), user)
}

/// The verdict words a reply can carry, for the parser's own refusal.
const VERDICTS: &[&str] = &["ship", "fix"];

/// Parse the critic's reply. Tolerates fences and prose around the object,
/// takes the first balanced object, and returns `None` rather than a
/// verdict the model did not give.
pub fn parse(text: &str) -> Option<Critique> {
    let start = text.find('{')?;
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;
    for (index, byte) in bytes.iter().enumerate().skip(start) {
        let c = *byte as char;
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let slice = &text[start..=end];
    #[derive(serde::Deserialize)]
    struct Raw {
        verdict: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        issues: Vec<RawIssue>,
    }
    #[derive(serde::Deserialize)]
    struct RawIssue {
        #[serde(default)]
        severity: String,
        #[serde(default)]
        issue: String,
        #[serde(default)]
        fix: String,
    }
    let raw: Raw = serde_json::from_str(slice).ok()?;
    let verdict = raw.verdict.trim().to_ascii_lowercase();
    let verdict = VERDICTS.iter().find(|v| **v == verdict)?;
    let verdict = if *verdict == "fix" {
        CritiqueVerdict::Fix
    } else {
        CritiqueVerdict::Ship
    };
    let mut issues = Vec::new();
    for issue in raw.issues.into_iter().take(5) {
        if issue.issue.trim().is_empty() {
            continue;
        }
        issues.push(CritiqueIssue {
            severity: if issue.severity.trim().eq_ignore_ascii_case("p0") {
                IssueSeverity::P0
            } else {
                IssueSeverity::P1
            },
            issue: issue.issue.trim().chars().take(300).collect(),
            fix: issue.fix.trim().chars().take(300).collect(),
        });
    }
    Some(Critique {
        verdict,
        summary: raw.summary.trim().chars().take(400).collect(),
        issues,
        model: String::new(),
    })
}

/// The host's model call. `&self` so a session can share one critic across
/// tool calls.
pub trait Critic: Send + Sync {
    fn critique(&self, req: &CritiqueRequest) -> Result<Critique>;
}

/// The host's model call: the prompt in, the reply text out. Named here so a
/// host reads as a `CallbackCritic` rather than a nest of `Arc`/`Fn` bounds.
pub type CompletionFn =
    std::sync::Arc<dyn Fn(&str) -> std::result::Result<String, DesignError> + Send + Sync>;

/// A critic whose model call is the host's, so no surface has to write the
/// rubric, the request shape or the parse a second time. The host supplies one
/// single-shot completion; everything above it is this crate's.
pub struct CallbackCritic {
    /// The prompt in, the reply text out.
    pub complete: CompletionFn,
    /// Which model answers, so a stored review can be read years later.
    pub model: String,
}

impl Critic for CallbackCritic {
    fn critique(&self, req: &CritiqueRequest) -> Result<Critique> {
        let (system, user) = messages(req);
        let reply = (self.complete)(&format!("{system}\n\n{user}"))?;
        // An answer that is not the rubric's object is no review at all: it
        // must never become a silent pass.
        let mut critique = parse(&reply).ok_or_else(|| {
            DesignError::new(
                "DESIGN_CRITIC_UNREADABLE",
                "the critic's reply was not the JSON object the rubric asks for",
            )
            .with_remediation("run the review again, or read the design yourself")
        })?;
        critique.model = self.model.clone();
        Ok(critique)
    }
}

/// A host with no critic model configured. Failing here is honest: the
/// studio says no review ran, instead of reporting a silent pass.
#[derive(Clone, Debug, Default)]
pub struct NoCritic {
    pub reason: String,
}

impl Critic for NoCritic {
    fn critique(&self, _req: &CritiqueRequest) -> Result<Critique> {
        Err(DesignError::new(
            "DESIGN_NO_CRITIC",
            if self.reason.is_empty() {
                "no critic model is configured".to_string()
            } else {
                self.reason.clone()
            },
        )
        .with_remediation("pin a critic model in the [verify] aux slot, or skip the review"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shipping_review_parses_with_no_must_fix() {
        let reply = r#"Here is my review.
{"verdict":"ship","summary":"Holds together; the headline carries it.","issues":[{"severity":"P1","issue":"The footer is tight","fix":"Add 24px above it"}]}"#;
        let critique = parse(reply).expect("parse");
        assert_eq!(critique.verdict, CritiqueVerdict::Ship);
        assert!(!critique.has_must_fix());
        assert_eq!(critique.issues.len(), 1);
        assert_eq!(
            critique.fix_lines()[0],
            "[P1] The footer is tight -> Add 24px above it"
        );
    }

    #[test]
    fn a_fix_verdict_keeps_its_p0s_and_caps_the_list() {
        let mut issues = String::new();
        for n in 0..9 {
            if n > 0 {
                issues.push(',');
            }
            issues.push_str(
                r#"{"severity":"P0","issue":"An eyebrow pill above a gradient","fix":"Remove both"}"#,
            );
        }
        let reply = format!(r#"{{"verdict":"fix","summary":"x","issues":[{issues}]}}"#);
        let critique = parse(&reply).expect("parse");
        assert_eq!(critique.verdict, CritiqueVerdict::Fix);
        assert_eq!(critique.issues.len(), 5, "at most five issues");
        assert!(critique.has_must_fix());
    }

    #[test]
    fn an_unreadable_or_unknown_reply_is_no_review() {
        assert!(parse("I think it looks quite nice").is_none());
        assert!(parse(r#"{"verdict":"maybe","summary":"x","issues":[]}"#).is_none());
        assert!(parse(r#"{"verdict":"fix""#).is_none());
        let fenced = "```json\n{\"verdict\":\"ship\",\"summary\":\"ok\",\"issues\":[]}\n```";
        assert_eq!(parse(fenced).unwrap().verdict, CritiqueVerdict::Ship);
    }

    #[test]
    fn the_messages_carry_the_brief_the_gate_and_the_html() {
        let req = CritiqueRequest {
            brief: "a one-pager for a solar installer".into(),
            html: "<h1>Solar</h1>".into(),
            gate_summary: "contrast-pairs: 1".into(),
            screenshot: None,
        };
        let (system, user) = messages(&req);
        assert!(system.contains("design director"));
        assert!(user.contains("a one-pager for a solar installer"));
        assert!(user.contains("contrast-pairs: 1"));
        assert!(user.contains("<h1>Solar</h1>"));
        assert!(user.contains("No screenshot is attached"));
    }

    #[test]
    fn a_host_without_a_critic_says_so() {
        let req = CritiqueRequest {
            brief: String::new(),
            html: String::new(),
            gate_summary: String::new(),
            screenshot: None,
        };
        let err = NoCritic::default().critique(&req).unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_CRITIC");
    }

    fn request() -> CritiqueRequest {
        CritiqueRequest {
            brief: "a one-pager for a solar installer".into(),
            html: "<h1>Solar</h1>".into(),
            gate_summary: String::new(),
            screenshot: None,
        }
    }

    #[test]
    fn a_host_supplied_call_is_parsed_and_stamped_with_its_model() {
        // The desktop's critic: the host owns the transport, the crate owns
        // the rubric and the parse, so this is the same review a run gets.
        let critic = CallbackCritic {
            model: "cheap-mini".into(),
            complete: std::sync::Arc::new(|_prompt: &str| -> crate::Result<String> {
                Ok(r#"{"verdict":"fix","summary":"Two headlines fight.","issues":[{"severity":"P0","issue":"Two focal points","fix":"Keep the hero"}]}"#.to_string())
            }),
        };
        let critique = critic.critique(&request()).expect("a parseable review");
        assert_eq!(critique.verdict, CritiqueVerdict::Fix);
        assert_eq!(critique.model, "cheap-mini");
        assert!(critique.has_must_fix());
        assert_eq!(
            critique.fix_lines()[0],
            "[P0] Two focal points -> Keep the hero"
        );
    }

    #[test]
    fn an_unreadable_answer_or_a_failed_call_is_no_review() {
        let chatter = CallbackCritic {
            model: "cheap-mini".into(),
            complete: std::sync::Arc::new(|_prompt: &str| -> crate::Result<String> {
                Ok("It feels quite nice to me.".to_string())
            }),
        };
        let err = chatter.critique(&request()).unwrap_err();
        assert_eq!(err.code, "DESIGN_CRITIC_UNREADABLE");

        let broken = CallbackCritic {
            model: "cheap-mini".into(),
            complete: std::sync::Arc::new(|_prompt: &str| -> crate::Result<String> {
                Err(DesignError::new(
                    "DESIGN_CRITIC_FAILED",
                    "the provider answered 401",
                ))
            }),
        };
        let err = broken.critique(&request()).unwrap_err();
        assert_eq!(err.code, "DESIGN_CRITIC_FAILED");
    }
}
