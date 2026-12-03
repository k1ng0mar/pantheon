# The design renderer: what it can reach

The rendered half of the design gate runs a real browser over a document an
agent wrote. That is the one place in Design Studio where a file the model
produced is *executed* by a program that can open sockets and files, so it gets
its own review. This page is the result: the threat model, the boundary, what
enforces it, what each test proves, and what is accepted on purpose.

## The boundary in one paragraph

The renderer opens exactly one document at a time, and only from one folder:
`<temp>/pantheon-design-render`, which `pantheon-design` creates, writes and
removes from. The gate and the export stage their own copy of the artboard
there, each under a name of its own. That copy carries a content policy that
allows inline styles and `data:` images and nothing else. The browser driving
it is a headless Chrome of this process's own, serialised behind a mutex, one
session, closed when the renderer is dropped or the app quits.

## The threat model

Who is involved, what is at stake, and which line is drawn where.

**Assets**, in the order a wrong answer would hurt:

| Asset | What a mistake costs |
| --- | --- |
| the operator's files | "render this artboard" becomes "screenshot anything the account can read" |
| the operator's network position | an artboard that fetches is an SSRF and an exfiltration channel at once |
| the account's privileges | Chrome runs as the account, so a browser exploit is that account's shell |
| provider credentials | a key in the document, in Chrome's arguments or in a model call is a key somebody else can spend |
| the design itself | it is the operator's work, and it leaves the machine only when a critique is asked |
| the operator's right to use an image | an embed nobody licensed is a claim their client may hold them to |
| the gate's verdict | a pass nothing measured is a claim the operator will act on |

**Actors**:

- *the model.* It writes the document, and everything it writes is untrusted
  input, including markup it copied from a page it was asked to imitate.
- *the document.* It is the model's output, executed by Chrome. It is content,
  not capability - but content can still lie, so a convincing phishing page in
  an artboard renders convincingly.
- *Chrome.* A large program with a large attack surface, running with the
  account's privileges. It is the weakest component inside this boundary.
- *the critic's provider.* A third party that receives the document when a
  critique runs, and everything the document contains.
- *another local account.* Where the temp dir is shared, it is a neighbour of
  the staging folder, and the folder's mode is what keeps it out.

**Boundaries**, and what each one actually enforces:

| Boundary | Enforced by | It holds | It does not hold |
| --- | --- | --- | --- |
| the agent to the checkout | a name with no separators, in `document_group` and `store_group` | a write cannot leave `.pantheon/design`, and one write is one version | the content of the document, which is whatever the model was asked to write |
| the checkout to the browser | `ChromeRenderer::open`: canonicalise, regular file, inside a root | no file outside the staging folder is opened, and a symlink resolves before the check | a hard link the account itself created, which is that account's access |
| the document to the machine | the staged copy's `STAGE_CSP` | no script, no fetch, no remote subresource, no `file:` resolution | what a Chrome exploit could do: the policy bounds the document, not the browser |
| the source to the checkout | `Sourcing::fetch` with its size and type caps | only a png, jpeg, gif or webp, capped, in `.pantheon/design/assets/` | whether the operator may use it: the licence is recorded as stated, never checked |
| the browser to the account | the capability gate, one browser per process | the browser exists only when `[tools] browser` allows it, and closes with the app | anything after a browser escape, which is why D1 and D4 below are decisions and not gaps |
| the document to the provider | `critic_group::messages`, one call per critique | nothing is sent unless `[verify]` is pinned | the document, which is what that call is for |

## What changed in this review

| Risk | Before | Now | Where |
| --- | --- | --- | --- |
| A design could screenshot any local file | roots were the whole temp dir, the checkout and the data dir | one root: the staging folder, mode `0700` on unix | `render_group::stage_dir`, `ChromeRenderer::new` |
| A design could run code | the staged copy was the document as written, so `<script>` ran in Chrome | the staged copy declares `default-src 'none'`, `style-src 'unsafe-inline'`, `img-src data: blob:`, `font-src data:`, `media-src data:` | `render_group::stage_html` |
| A design could phone home | `<img src="https://…">` loaded, which is an exfiltration and SSRF channel | the same policy blocks every fetch the document initiates | `render_group::STAGE_CSP` |
| Two gate runs on one artboard could delete each other's copy | staged names were `<kind>-<digest>.html` | `<kind>-<pid>-<seq>-<digest>.html`, and the same for captures | `render_group::stage`, `render::shot_path` |
| A capture file could outlive its render | removed only on the success path | read, removed, then checked, on every path | `ChromeRenderer::capture` |
| A failed command left its page behind | retried on the same page | the session is closed on failure, so the next render gets a new page | `ChromeRenderer::execute` |
| A dead browser stayed dead | every later command failed | the browser is replaced once when its handler future has ended, and the retry's error is reported | `CdpDriver::execute` |

## The invariants, and the test that holds each

| Invariant | Enforced in | Proved by |
| --- | --- | --- |
| only a staged document is opened; symlinks resolve before the check | `ChromeRenderer::open` (canonicalise, `is_file`, `starts_with(root)`) | `pantheon-web/src/render.rs::only_a_document_inside_a_root_is_opened` |
| scripts never run | the staged policy | `chrome_render.rs::a_script_in_an_artboard_does_not_run` |
| measurements describe the page | `browser/measure.rs` | `chrome_render.rs::a_tall_page_is_measured_and_captured_whole`, `two_widths_are_measured_and_reach_the_gate` |
| each screen's own picture is in the export | `export_group::export_with_pages` | `chrome_render.rs::each_artboard_takes_its_own_picture_into_the_export`, `export_group::each_screen_embeds_its_own_capture_in_order` |
| concurrent renders do not mix | `ChromeRenderer::gate` mutex, one session, unique names | `chrome_render.rs::concurrent_requests_do_not_mix_pages` |
| a failed render leaves a fresh page | `ChromeRenderer::execute` | `chrome_render.rs::a_failed_render_leaves_a_fresh_page_for_the_next` |
| a killed browser is replaced | `CdpDriver::execute` + `replace_dead_browser` | `chrome_render.rs::killing_the_browser_is_recovered_on_the_next_render` |
| shutdown closes the browser and its files | `Drop for ChromeRenderer`, `design_host::shutdown` | `chrome_render.rs::dropping_the_renderer_closes_the_browser_and_its_files` |
| nothing stays in the staging folder | every caller removes its copy | the same test, and `concurrent_requests_do_not_mix_pages` |

`chrome_render.rs` is `#[ignore]`d and `.github/workflows/design-render.yml`
runs it on a runner with Chrome, one test at a time. The ordinary suite reports
those tests as ignored, so a green `cargo test` never claims the renderer was
verified.

## Traversal, links and the staging folder

`open` canonicalises the path it was asked for, requires a regular file, and
requires the result to sit inside a canonicalised root. A symlink inside the
staging folder that points at `/etc/passwd` therefore resolves outside the root
and is refused; `..` never reaches the check because canonicalisation happens
first. Hard links are not distinguishable from the file they name - but
creating one requires write access to the folder, which on unix is `0700` and
owned by the account running Pantheon.

The staging folder is deliberately *not* `temp_dir()` itself. That was the
earlier arrangement, and it made "render this artboard" mean "screenshot any
file under /tmp, and hand the picture back through the tool result". Nothing in
the crate needs a file outside the folder it staged, so the folder is the whole
of what the renderer can open.

## Concurrency

One `ChromeRenderer` holds one driver, one session and one mutex. `render` and
`capture` take the mutex for their whole command, so two threads share a page
only by waiting. Names are unique per call (pid + a monotonic counter), so a
staged copy or a capture cannot be read or deleted by another request, in this
process or another one. The four-way test asserts each answer describes its own
document and that nothing is left behind.

## Recovery

A CDP command that fails checks one signal: whether the browser's event-handler
task has finished. That happens when Chrome's end of the pipe closes and under
no other condition, so a failed command on a live browser is reported as the
command's own failure, and a dead browser is dropped - pages, session map and
handler task - before the command is retried once on a fresh browser. The
session that a dead browser owned is gone, so no stale page handle survives.

## Credentials

The critic's key is resolved in the host process and handed to the provider
client; it never reaches the renderer, the document or Chrome's arguments. A
page cannot read its parent's environment - browsers expose no such API - and
with scripts blocked and every fetch denied, a document has no way to send
anything anywhere. Chrome does inherit Pantheon's environment, so the rule to
keep is in `cdp.rs`: never add a launch flag that logs or forwards it.

The renderer's error text carries the argv it built (file path, width) and
Chrome's own message. Neither contains a secret.

What that is worth, spelled out:

- **The key is not in the document.** A write stages the artboard's own bytes
  plus `STAGE_CSP`; no function in `document_group`, `render_group` or
  `export_group` takes a key, and the critic's key is resolved in
  `design_host::critic` and held there as a `SecretValue`.
- **The key is not in Chrome's arguments.** The launch argv is the binary,
  `--headless` and Chromium's own defaults; the error text a render carries is
  the file and the width, which is all `cdp.rs` was given.
- **The key can be in Chrome's environment, and need not be.** Chrome inherits
  the environment of the process that starts it, so a key exported as
  `PANTHEON_API_KEY` or a provider's own variable is visible to the browser
  process - not to a page, which cannot read it - and to anything a browser
  escape could reach. The broker resolves its durable vaults before the
  environment, so a key kept in the OS keychain (the first vault it consults
  where the host has one) is found with no environment variable existing at
  all, and there is nothing for Chrome to inherit. That is the arrangement to
  recommend; its absence is D4 below.

## Assets: on disk, and in the document

An asset is the second thing the studio brings in from outside, and it is
held to the same rule as the document:

- **one folder of copies.** `design_asset fetch` writes to
  `.pantheon/design/assets/` (`0700`, each copy `0600`, temp + rename),
  and the record keeps the address, the credit and the licence the source
  states. A search hit is never written: it is a candidate, and it is not
  even recorded.
- **the inline copy is a `data:` URI.** `design_asset embed` replaces the
  address in the artboard with `data:<type>;base64,...`, which `STAGE_CSP`
  already allows (`img-src data: blob:`). Inlining an asset therefore never
  widens the policy the renderer runs under: nothing here adds `file:` or
  `http:`, and an SVG fetched from a source is refused by name. A
  `design_asset` placeholder is the one generated SVG: it is the crate's
  own frame and caption, carried inline, with no script and no import.
- **attribution is recorded as stated.** A licence and a credit are what
  the operator copied from the source, and nothing verifies them: an asset
  with no recorded licence cannot be embedded at all, and the record keeps
  the address for the attribution an export needs.

## Accepted decisions, and what each one costs

These are decisions, not oversights. Each names what it accepts, why, and what
would reopen it.

**D1 - Chrome runs with the account's privileges.** A headless Chrome started
by Pantheon is a process like any other the operator starts; there is no user
namespace or second account in front of it. Accepted because a stronger
boundary is a host feature Pantheon would have to own and operate, while the
control that matters for a *document* is the staged policy. Cost: a Chrome
exploit is the account. Reopen it when the renderer gets a sandbox of its own;
until then, render on a machine trusted with what that account can reach.

**D2 - the gate trusts `stage_html`.** The policy lives on the copy, so a
document rendered without staging carries the document's own policy again,
which is the document as written, scripts and all. Accepted because both call
sites (`design_gate`, `design_export`) go through `render_group::stage`, and
one invariant in one function is easier to keep than a check in every caller.
Cost: a new render path that skips `stage` silently loses the policy. Reopen
it if a second entry point appears: adding one without staging is a defect in
review, not a documented exception.

**D3 - the critic is a third-party model call.** The `[verify]` slot points at
a provider the operator chose, and the review is only as private as that
provider. Accepted because a local critic would need a vision model on the
device, which Pantheon does not ship; an operator who wants none leaves
`[verify]` unset, and the critique then reports `DESIGN_NO_CRITIC`. Cost: the
document, the brief and the gate's findings leave the machine (see "What a
critique discloses"). Reopen it if a local critic lands, or if a redaction
pass is put in front of the call.

**D4 - Chrome inherits the environment.** Accepted because chromiumoxide
launches with the account's own environment and a browser needs some of it (a
proxy, a display); no page can read it and no argument carries a key. Cost: a
key exported into the environment is visible to the browser process, though
not to any document it renders. Reopen it if a launch flag would forward or
log the environment, and close it for an operator by keeping the key out of
the environment (see "Credentials").

Not a decision, but worth saying plainly: Chrome renders what the document
draws, and the person reading the canvas is the check on it. No capability
boundary tells a well-designed page from a convincing fake.

## What a critique discloses

A critique is the one operation that sends the design off the machine. The call
carries the brief, the gate's findings and the whole document, as
`critic_group::messages` builds it, to the model pinned in `[verify]`. No
screenshot is attached in this version: `design_critique` passes
`screenshot: None`, so the provider sees the markup and never the rendered
page. The result names the model that answered, so a stored review says who
saw the document.

An operator who needs the document kept local reviews it with the gate alone
and does not run `design_critique`. That is a choice to make before the call,
not after it.

## Coverage that stays

Two suites, and neither stands in for the other:

- `crates/pantheon-web/tests/chrome_render.rs` is `#[ignore]`d, and
  `.github/workflows/design-render.yml` runs it on a runner with Chrome, one
  test at a time and outside `ci.yml` so a browser flake cannot block an
  unrelated change. Its last step fails if the ordinary suite stops reporting
  those tests as ignored, which is what keeps "no browser needed" and "not
  verified" two separate facts.
- `desktop/tests/design-studio.spec.ts` drives the workspace twice, with the
  grants and without them, so the boundaries above are also checked from the
  operator's side: a write is a version, the gate reports what it measured,
  the critic's finding is shown, and a host with no browser still lists,
  writes, exports html and names the gap.

Neither suite is deleted to turn another green. A green `cargo test` says
nothing about rendering, and a green desktop suite says nothing about Chrome.
