# Copy stage contract

Copy is a discipline inside the run, with the same register
discipline as engineering. The craft lives in the copywriter
skill. This file is the contract between the conductor and that
discipline: inputs, artifacts, gates, and what blocks the verdict.

## Inputs

- The detection summary and surface inventory from discovery:
  marketing pages, pricing, onboarding, product UI strings, error
  and empty states, transactional email, metadata, store listing.
- The brief and acceptance criteria.
- Access to the built product, so positioning derives from what
  the code actually does. Intake questions cover only what the
  repo cannot answer: audience, pricing intent, voice constraints,
  claims the owner wants to make.

## Stage order

1. Positioning artifact. `positioning.md` in the run directory,
   from the template in assets, drafted from the codebase first
   and corrected by the owner. Audience, problem, differentiation,
   objections, anti-persona, customer language, voice, proof
   points, unknowns marked as unknowns. Every later copy decision
   reads this file.
2. Claims register. Every factual claim on shipped surfaces gets a
   row in `claims-register.json` before any rewriting starts.
   Untraced claims are findings at the severity their surface
   deserves. A fabricated statistic on the homepage is P0. The
   same claim in a draft nobody ships is a note.
3. Surface audit. Critique before rewrite, per surface group:
   marketing pages, pricing, onboarding, UI strings, errors and
   empty states, email, metadata. Findings enter the shared
   register under the copy discipline with locations a fixer can
   open.
4. Fix waves. Bounded by surface group, strings edited in place,
   localization keys and placeholders preserved. Positioning and
   pricing changes are Tier 2 and need owner approval. Mechanical
   corrections (typos, stale product names, broken plurals) are
   Tier 0.
5. Edit passes and verification. The copywriter skill's sweeps run
   as bounded passes. Verification re-audits surfaces against the
   claims register and reruns the predict-what-happens test on
   dialogs and confirmations. New claims introduced during fixes
   get register rows before the wave closes.

## Gates

- No copy fix wave starts before positioning exists. Rewriting
  headlines against an unexamined audience guess wastes the wave.
- The discipline reports done only when the claims register holds
  no untraced rows and copy findings are verified or waived.
- An untraced claim blocks the release verdict through the script,
  whatever the other disciplines report. Words are part of the
  product. A true product with false copy is a false product.

## Handoff shape

The copy child returns structured findings like every other
discipline, plus the updated claims register and positioning
artifact. Prose rewrites travel as diffs in the worktree, never as
suggestions in a summary the conductor must retype.
