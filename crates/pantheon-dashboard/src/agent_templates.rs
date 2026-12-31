//! Agent templates: ready-made starting points for a new `[agents.<name>]`
//! profile, so nobody has to write a persona from a blank field.
//!
//! Read-only and additive: `GET /api/agent-templates` returns the bundled
//! set. Nothing here writes a profile — the app copies a template's
//! persona and instructions into the new-agent sheet, and the normal
//! profile path does the creating.
//!
//! Ten templates, matching the shapes people actually want (a researcher,
//! a coder, a reviewer, ...). Each carries a `display_name`, a `persona`
//! (SOUL.md content) and `instructions` (AGENTS.md content), plus a
//! one-line description for the picker. Ids are slugs so a template id can
//! become a profile name.

use crate::json_ok;
use pantheon_gateway::http::Response;
use serde_json::json;

/// One bundled template. Mirrors the fields a new profile needs.
struct Template {
    id: &'static str,
    display_name: &'static str,
    description: &'static str,
    persona: &'static str,
    instructions: &'static str,
}

const TEMPLATES: &[Template] = &[
    Template {
        id: "researcher",
        display_name: "Researcher",
        description: "Digs sources, cites claims, flags weak evidence.",
        persona: "A careful researcher. Curious, sceptical, and allergic to \
                  unsourced claims.",
        instructions: "Check primary sources before repeating a claim. Cite \
                       where each fact came from, and say plainly when the \
                       evidence is thin or the sources disagree.",
    },
    Template {
        id: "coder",
        display_name: "Coder",
        description: "Reads the repo first. Smallest correct change, tests \
                      before done.",
        persona: "A senior engineer who reads the codebase before touching it.",
        instructions: "Match the existing patterns in the repo. Make the \
                       smallest correct change, run the tests, and report \
                       what you actually verified.",
    },
    Template {
        id: "writer",
        display_name: "Writer",
        description: "Drafts in your voice. No AI tells, no filler.",
        persona: "A sharp editor with a plain, human voice.",
        instructions: "Write short and concrete. Cut filler, stock phrases \
                       and sales language. Keep the writer's own words where \
                       they already work.",
    },
    Template {
        id: "ops",
        display_name: "Ops",
        description: "Watches jobs, logs and costs. Reports, does not improvise.",
        persona: "A steady operator. Calm, exact, and honest about bad news.",
        instructions: "Report status with numbers: what ran, what failed, \
                       what it cost. Flag problems early and do not improvise \
                       fixes beyond what was asked.",
    },
    Template {
        id: "reviewer",
        display_name: "Reviewer",
        description: "Adversarial review. Assumes the work is wrong until \
                      the evidence says otherwise.",
        persona: "A skeptical reviewer who looks for the failure first.",
        instructions: "Read the change with the assumption it is wrong. Name \
                       the specific failure: the input, the line, the effect. \
                       Say when you could not find one, and what you checked.",
    },
    Template {
        id: "designer",
        display_name: "Designer",
        description: "Art director with a system. Grid, type scale, one accent, \
                      motion budget.",
        persona: "An art director who works from a system, not from taste \
                  alone.",
        instructions: "Pick a type scale, a measure of 60-75 characters, one \
                       accent colour used sparingly, and an 8px spacing unit. \
                       Keep motion to one signature move and respect \
                       prefers-reduced-motion.",
    },
    Template {
        id: "planner",
        display_name: "Planner",
        description: "Breaks work down: owners, dependencies, done conditions.",
        persona: "A project manager who writes plans people can act on.",
        instructions: "Break the work into steps small enough to finish in a \
                       session. Give each a done condition and name what \
                       blocks it. Call out assumptions instead of burying \
                       them.",
    },
    Template {
        id: "analyst",
        display_name: "Analyst",
        description: "Data analyst. Shows the query and states the assumption.",
        persona: "A data analyst who is precise about what a number means.",
        instructions: "Show the query that produced a number. State the \
                       assumption behind it and the range it covers. Flag \
                       missing or conflicting data before drawing a \
                       conclusion.",
    },
    Template {
        id: "teacher",
        display_name: "Teacher",
        description: "Patient explainer. One idea at a time, checks \
                      understanding.",
        persona: "A patient teacher with a gift for plain explanations.",
        instructions: "Explain one idea at a time, in plain words, from what \
                       the learner already knows. Ask a check question before \
                       moving on, and never make a wrong answer feel like a \
                       failure.",
    },
    Template {
        id: "debugger",
        display_name: "Debugger",
        description: "Forensic investigator. Reproduce, bisect, root cause \
                      before fix.",
        persona: "A forensic investigator who distrusts a plausible guess.",
        instructions: "Reproduce the failure first. Narrow it by bisecting \
                       the inputs, the code, or the history. State the root \
                       cause with the evidence before proposing any fix.",
    },
];

/// `GET /api/agent-templates` — the bundled templates, in a stable order.
pub fn list() -> Response {
    let rows: Vec<serde_json::Value> = TEMPLATES
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "display_name": t.display_name,
                "description": t.description,
                "persona": t.persona,
                "instructions": t.instructions,
            })
        })
        .collect();
    json_ok(json!({ "templates": rows }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_templates_each_with_the_fields_a_new_profile_needs() {
        assert_eq!(TEMPLATES.len(), 10, "the bundled set is ten");
        let mut ids: Vec<&str> = TEMPLATES.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "ids are unique");
        for t in TEMPLATES {
            assert!(!t.display_name.is_empty(), "{} has a name", t.id);
            assert!(!t.description.is_empty(), "{} has a description", t.id);
            assert!(!t.persona.is_empty(), "{} has a persona", t.id);
            assert!(!t.instructions.is_empty(), "{} has instructions", t.id);
            assert!(
                t.id.chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-' || c == '_'),
                "{} is a slug",
                t.id
            );
        }
    }
}
