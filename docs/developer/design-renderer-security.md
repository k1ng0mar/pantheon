# The design renderer: what it can reach

The rendered half of the design gate runs a real browser over a document an
agent wrote. That is the one place in Design Studio where a file the model
produced is *executed* by a program that can open sockets and files, so it gets
its own review. This page is the result: the boundary, what enforces it, what
each test proves, and what is still assumed.

## The boundary in one paragraph

The renderer opens exactly one document at a time, and only from one folder:
`<temp>/pantheon-design-render`, which `pantheon-design` creates, writes and
removes from. The gate and the export stage their own copy of the artboard
there, each under a name of its own. That copy carries a content policy that
allows inline styles and `data:` images and nothing else. The browser driving
it is a headless Chrome of this process's own, serialised behind a mutex, one
session, closed when the renderer is dropped or the app quits.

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
| only a staged document is opened; symlinks resolve before the check | `ChromeRenderer::open` (canonicalise, `is_file`, `starts_with(root)`) | `pantheon-web/src/render.rs` unit tests; `chrome_render.rs` refuses a document outside the folder |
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

## Residual risk, stated plainly

- **Chrome is not sandboxed from the account it runs under.** The policy bounds
  what the *document* may do, not what a Chrome exploit could do. Treat a
  rendering machine as trusted with what the account can reach.
- **The gate trusts the staged copy's policy.** If a future change renders a
  document without `stage_html`, the browser gets the document's own policy
  again. Both call sites (`design_gate`, `design_export`) go through
  `render_group::stage`, and that is the invariant to keep.
- **Chrome renders what the document draws.** A convincing phishing page in an
  artboard renders convincingly. That is content, not a capability; the human
  reading the canvas is the check.
- **The critic is a model call.** It sees the document, so it sees whatever the
  document contains, and the provider it is pinned to sees that too. The
  `[verify]` slot is the operator's choice, and the review is only as private as
  that provider.
