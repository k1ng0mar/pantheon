# Design QA discipline

Design QA judges whether the interface works for the people using
it. Taste questions belong to the design skills. This discipline
produces findings with evidence: screenshots, traces, and measured
values, each tied to a screen, a viewport, and a state.

## Protocol

1. Inventory routes and screens from detection. Prioritize landing,
   auth, and the critical journeys. When the surface is large,
   time-box the crawl and name the skipped screens in the report.
   Named skips are honest. Silent skips are how broken pages ship.
2. Capture at two viewports minimum: desktop around 1440x900 and
   mobile around 375x812. Add a narrow 320px pass for overflow.
3. Capture console errors and failed network requests during the
   crawl. A clean screenshot over a console full of errors is a
   failed check wearing makeup.
4. Walk authenticated flows with stored auth state where the
   product has accounts. Public pages alone prove little.
5. Exercise states per async surface: loading, empty, error,
   partial, disabled while submitting, success. Missing submitting
   state means double-submit. Empty and error states carry copy;
   hand those surfaces to the copy discipline with the screenshots.
6. Store captures under the run's evidence directory with hashes,
   so fix waves produce before and after pairs a reviewer can diff.

Placeholder content is a finding wherever it appears: lorem ipsum,
sample names presented as real, stock imagery implying customers
who do not exist, prices that differ between pages.

## Verified versus read

Every design finding states how it was established. Verified means
observed in a running build: screenshot, axe output, measured
contrast, keyboard walk recorded. Read means inferred from code or
styles. Read findings cap at LIKELY confidence until someone runs
the thing. The report keeps the two apart, because they deserve
different trust.

## Accessibility evidence

Run an automated checker (axe or equivalent) against rendered
pages and record violations with node evidence. A checker present
in devDependencies proves nothing. Automation catches a minority
of issues, so the manual passes still run:

- Keyboard path: tab order follows the visual order, focus visible
  everywhere, dialogs trap focus, Escape closes, focus returns to
  the opener. A clickable div is a keyboard dead end.
- Names and semantics: labels on inputs (placeholder text is an
  example, never a label), alt text that says something, heading
  order sane, ARIA that matches the element it sits on.
- Forms: errors tied to fields with describedby and invalid state,
  input survives a failed submit, real submit behaviour,
  autocomplete and input types set for the data asked.
- Contrast measured with resolved colours: 4.5 to 1 for body text,
  3 to 1 for large text and essential graphics.
- WCAG 2.2 specifics checklists often miss: target size at least
  24 by 24 CSS pixels, focus not hidden under sticky overlays,
  dragging interactions with a non-drag alternative, accessible
  authentication that allows paste into password and code fields,
  consistent help placement across pages.
- Motion: reduced-motion preference honoured, nothing essential
  conveyed by animation alone.
- Language and direction declared, captions or transcripts where
  media carries information.

Rank findings by who is blocked. A keyboard user who cannot submit
the form outranks a contrast miss on a footer link.

## Responsive and visual consistency

- Overflow, clipped text, and overlapping controls at each
  viewport, including long real values: long names, large numbers,
  empty fields, translated strings where the product ships them.
- Touch targets sized for fingers on mobile, hover-only actions
  given a touch path.
- Consistency against the product's own tokens: type scale, colour,
  spacing, radius, icon set. Hardcoded values drifting from tokens
  are leads; visible inconsistency between sibling screens is a
  finding.
- Layout shift from images without dimensions, fonts swapping late,
  content jumping as data loads.
- Dark and light themes both walked when the product ships both.

## Motion audit

Motion gets audited like code, against rules with exact values.
Taste enters only where evidence cannot. Every motion finding
records its frequency tier and surface type, because the same
300ms defect is decoration on a rare modal and a tax on a command
palette.

### Admission gate: frequency and purpose

Before judging how an animation moves, judge whether it should
exist.

- Frequency: keyboard-initiated actions and anything used a
  hundred times a day get no animation. Tens of times a day means
  near-imperceptible or nothing. Occasional surfaces (modals,
  drawers, toasts) get standard motion. Rare and first-time
  moments hold the delight budget.
- Purpose, named in one word: feedback, spatial consistency, state
  indication, softening a jarring change, explanation, delight.
  Delight only at the rare tier. An animation whose purpose nobody
  can name is a removal candidate.
- Data being read or acted on does not move for style.

Kept animations record the purpose that saved them. Rejected
opportunities record the gate question that killed them. Restraint
leaves evidence too.

### Rules catalog

Audit against these categories. Each rule names its exceptions, so
documented exceptions never get reported as defects.

- Easing and duration: enter and exit ease-out, on-screen movement
  ease-in-out, hover and colour ease, constant motion linear.
  Ease-in on interface motion delays the moment the user watches;
  it is a defect. Strong custom curves live as tokens, for example
  an ease-out near cubic-bezier(0.23, 1, 0.32, 1). A referenced
  token must be defined in the same change. Durations: press
  feedback 100 to 160ms, tooltips and small popovers 125 to 200ms,
  dropdowns 150 to 250ms, modals and drawers 200 to 500ms.
  Interface motion stays under 300ms outside those exceptions.
- Properties: transform and opacity by default. Exceptions are
  clip-path reveals, measured height on accordions, and filter
  blur under 20px masking a crossfade. `transition: all` and an
  omitted property are defects. Nothing scales from zero; entrances
  start around scale(0.9 to 0.97) with opacity. Trigger-anchored
  popovers, menus, and tooltips grow from the trigger via
  transform-origin. Modals stay centred; that exception is named.
- Interruptibility: rapidly triggered elements use transitions,
  which retarget from the current value. Keyframes restart from
  zero and jump. Gestures use springs seeded with release
  velocity. Exit follows the entry path, slightly faster.
- Closed state: a closed-but-mounted element needs visibility
  hidden, or it keeps taking clicks and tab stops while invisible.
  Pointer-events none alone leaves it in the tab order.
- Reduced motion and hover gating ship with the animation.
  Reduced motion means fewer and gentler: transform movement
  drops, opacity and colour that aid comprehension stay. The
  reduced-motion rule must win on specificity against the states
  it overrides. Hover motion gates behind hover-capable, fine
  pointers, because touch fires false hovers on tap.
- Cohesion: motion matches the product's personality and extends
  its tokens. A parallel timing system beside the existing one is
  a finding. Sub-animations of one component share one timing
  family or the component reads as two objects.
- Choreography: one entrance per container, stagger 30 to 80ms
  between items with the total under roughly 300ms in product UI,
  non-uniform, decorative only, never blocking interaction.
  Uniform stagger and parent-plus-child double entrances are
  defects. Exiting elements leave layout immediately so siblings
  close the gap while the exit fades.
- Component polish: press feedback on pointer-down, around
  scale(0.97). Tooltips delay before the first, then neighbours
  open instantly while one is showing. Toasts enter and exit on
  the same edge, timers pause while the tab is hidden. Hold-to-
  confirm fills linearly, because time passes linearly, and fires
  from a timer, never from a transition-end event.

### Interrupt test

Interrupt every significant animation around 30% and 70% through,
and record computed transform and opacity per frame. A jump is a
value changing far more in the frame after the click than motion
explains. Matrix: close while opening, toggle five times a second
ending in the last click's state, switch tabs before the previous
settles, Escape halfway with focus return, click through while
closing, grab a drawer mid-motion. State changes on click, never
on animation end. The user never waits for an animation.

### Frame budget and jank diagnosis

Budget is 16.7ms per frame at 60fps and 8ms at 120Hz. Design
against the smaller. Diagnose in cause order, and name the cause
before changing code:

1. Properties: layout properties cost most, paint properties
   (shadow, radius, colour) redraw every frame, transform and
   opacity composite cheapest. Animated box-shadow is the commonly
   missed repaint.
2. Busy main thread: motion running during navigation, fetching,
   or hydration. JavaScript-driven animation always pays this.
   CSS and WAAPI transform and opacity can run off the main
   thread.
3. Per-frame re-render: state set every frame, or an inherited CSS
   variable driving child transforms so every descendant recalculates.
4. Growth with content: fine with five items, jank with fifty.
5. Blur over 20px, and will-change sprayed without measured need.
   Will-change belongs on the animating element after dropped
   frames are observed, never on containers or everything.

Confirm with a recording: dropped frames and long tasks on a
named device or throttle profile, profiled on a mid-range phone.
The developer's machine is the least representative device in the
building. "Added will-change, seems smoother" is not a diagnosis.

Layout shift gets the same evidence treatment: throttled cold
recording at phone and desktop widths, shift sources named,
interaction shifts included (a validation message pushing the
submit button is a shift with consequences). Fixes reserve space
and size skeletons to content. Hiding, fading, or delaying content
to dodge the metric is a finding, and before/after comparisons run
under an unchanged harness.

## Worst-case data

Interfaces break on real data long before they break on demo data.
Map every rendered value: source, type, limit from the validation
schema, database column, or API contract, and whether it can be
absent. No limit found is itself a finding. Frontend and backend
limits disagreeing is another.

Build one plausible worst-case dataset: the longest values the
backend accepts, names with diacritics and suffixes, unbreakable
emails and URLs, large and negative money, one item, zero items,
a thousand unpaginated rows. Adversarial and plausible. Nonsense
data makes designers stop listening. Data enters through the same
boundary as demo data, never hand-edited markup, behind a dev-only
toggle.

Check at real container width, 320px, widest layout, 200% zoom,
dark mode and right-to-left where supported. Per field, decide
wrap, clamp, or truncate: wrap what identifies, end-truncate
secondary metadata with the full value reachable, middle-truncate
where items differ at the end, never truncate numbers, amounts, or
dates. Raw NaN, undefined, orphaned placeholder dashes, and "1
members" are findings with screenshots. Keep the fixture afterward
as a regression test.

Severity here: Broken means unreadable, unreachable action, or
wrong data. Ugly means readable and visibly wrong. Fragile means
fine today, one step from breaking.

## Mobile-native checks

When the product is a web app used on phones, detection gates this
pack. Emulation reproduces almost none of it; hardware checks get
labelled as needing a phone.

- Zoom never disabled. `user-scalable=no` is an accessibility
  failure. Inputs at 16px minimum stop iOS focus zoom honestly,
  with inputmode, type, and enterkeyhint set per field.
- Sticky hover gated behind hover-capable fine pointers. Tap
  highlight removed only where the element has its own active
  state. Feedback on pointer-down.
- Viewport units chosen deliberately: dynamic height for app
  shells, small height for heroes, plain vh overflowing under the
  URL bar is a defect. Safe-area insets padded where the layout
  reaches the notch or home indicator, with viewport-fit cover
  set or the inset values read zero.
- Overscroll contained on inner scrollers; pull-to-refresh killed
  only when it is actually the problem. Text selection and touch
  callout off on controls, never on body text.
- Theme colour matched to the header per colour scheme. Hit
  targets 44px on touch surfaces, invisible hitbox expansion
  allowed.

## Motion severity: blocking, fix-wave, taste

Design findings split three ways, and the split decides what can
block a release.

Blocking class, P0 or P1, mandatory checks where a check applies:
reduced-motion violations on large or vestibular movement,
invisible elements that still take focus or clicks, interaction
blocked or clicks lost during animation, animation taxing
keyboard or high-frequency flows, measured jank on primary flows
on mid-range hardware, layout shift moving targets under the
pointer, worst-case data at Broken severity, zoom disabled,
content unreachable under the notch or home indicator. These are
correctness and accessibility defects wearing motion clothes.
Unverified checks in this class block the verdict as unverified,
same as any mandatory check.

Fix-wave class, P2 or P3, never blocking alone: easing, duration,
and origin violations, keyframes where transitions belong without
an observed jump, `transition: all`, duplicated timing tokens,
missing press feedback, tooltip delay that never skips, stagger
defects, cosmetic hover gating, tap flash, theme-colour mismatch,
worst-case Ugly.

Taste class, advisory only: bounce amount, crossfade balance,
stagger feel, personality match, missed delight. Taste items are
reported as feel-checks naming the check that would settle them:
slow motion at two to five times duration, frame stepping, a real
device, fresh eyes tomorrow. They never fail a verdict on code
reading, and unverified taste never blocks. Saying what could not
be judged is part of the report.

## Fix waves

Design fixes follow the same tiers as engineering. Token-level and
spacing corrections are usually Tier 1. Layout restructuring,
navigation changes, and brand decisions are Tier 2 and need the
owner's eye before the edit. Every fix wave ends with fresh
captures of the same screens and states, filed beside the before
shots, and the axe run repeated where accessibility findings
closed.
