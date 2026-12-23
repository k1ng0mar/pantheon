# CI

Six workflows live in `.github/workflows/`:

| Workflow | Trigger | Jobs |
| --- | --- | --- |
| `ci.yml` | push to `main`/`master`, every PR | `check`, `audit`, `sandbox-root`, `build`, `cross-platform`, `eval`, `desktop`, `desktop-rust`, `desktop-ui`, `install-smoke`, `website`, `mobile`, `relay` |
| `release.yml` | `v*`, `desktop-v*` tag push, manual dispatch (desktop installers only; the `publish` input creates the desktop release) | `route`, `cli-build`, `cli-publish`, `desktop-build`, `desktop-sbom`, `desktop-publish`, `desktop-npm` |
| `pages.yml` | push to `master`/`main` touching `docs/**` or `web/**`, manual dispatch | `deploy` |
| `weekly.yml` | Mondays 06:00 UTC, manual dispatch | `drift`: fmt, clippy, test, cargo audit (root + desktop), npm advisories |
| `format.yml` | every push to `master`, manual dispatch | `fmt`: formats both workspaces, resolves the desktop lockfile, regenerates the docs pages, publishes `ci/fmt` |
| `design-render.yml` | push or PR touching `crates/pantheon-web`, `crates/pantheon-design`, or the workflow file; manual dispatch | `chrome` |

## The jobs

**`check`** — `cargo fmt --all --check`, then the defaults lint
(`python3 scripts/check-defaults.py`, which compares the registered defaults in
`pantheon-api`'s `defaults.rs` against hardcoded literals), then
`cargo clippy --locked --workspace --all-targets --all-features` under
`RUSTFLAGS=-D warnings`, then `cargo test --workspace --locked --no-fail-fast`
(one run reports every failing binary, not just the first). The pinned
toolchain is 1.99.1, declared in `rust-toolchain.toml`; the workflows also pass
the same explicit version to `dtolnay/rust-toolchain` so a toolchain change is
one reviewable edit.

**`audit`** — dependency advisories on every PR, not only the weekly run:
`cargo audit` against the root lockfile, `cargo audit --file
desktop/src-tauri/Cargo.lock` for the desktop's separate lockfile,
`python3 scripts/check-audit-expiry.py`, `python3 scripts/check-npm-audit.py`,
and a no-CDN-tarball check. The `.cargo/audit.toml` exceptions (five RUSTSEC
ids, reviewed 2026-12-22) expire 2027-03-31: `check-audit-expiry.py` parses the
`ignore` array and fails from that date while any exception remains, so a
comment is not a deadline. `check-npm-audit.py` runs `npm audit` in every
lockfile directory (`desktop`, `desktop/mobile`, `desktop/relay`,
`desktop/website`, and the two bundled skills) and fails on high/critical
advisories except named GHSA exceptions with their own review dates
(2027-02-28). The no-CDN check requires every `resolved` URL in every
`package-lock.json` to be `https://registry.npmjs.org/` and rejects `.tgz` URLs
in `package.json`, because npm audit and OSV cannot see a dependency pinned to
a CDN tarball.

**`sandbox-root`** — push only (`if: github.event_name == 'push'`); fork pull
requests get the unprivileged `check` job instead. It installs bubblewrap,
builds the `pantheon-eval` `sandbox_runner` and `sandbox_secrets` test binaries
as the runner user, then runs those binaries as root. Root reaches paths the
unprivileged runner cannot: NPROC enforcement, capability dropping, the
VeryHigh seccomp/Landlock tier, and the credential masks.

**`format.yml`** — the formatter for contributors without a local Rust
toolchain or shell. It runs `cargo fmt --all` over the workspace,
`cargo fmt --all --manifest-path desktop/src-tauri/Cargo.toml` over the desktop
crate, resolves the desktop's separate lockfile (`cargo metadata
--manifest-path desktop/src-tauri/Cargo.toml --format-version 1 > /dev/null`,
because every desktop job runs `--locked` and a new path dependency there would
otherwise leave the lock stale), and `python3 web/build.py` over the site, then
publishes the result as the `ci/fmt` branch, force-with-lease, and never to
`master`. When nothing changed it exits without a commit. Pull `ci/fmt` into
`master` as a fast-forward:

```sh
git fetch origin ci/fmt && git merge --ff-only origin/ci/fmt
```

It is not a replacement for `check` or for the `deploy` job's committed-pages
check: those are what keep the tree honest, and this job is how a tree that
drifted gets back.

**`build`** — `cargo build --locked --release --workspace` plus a smoke run of
the artifact (`./target/release/pantheon --version`, `--help`). A green test
suite must not be able to ship a binary that does not start.

**`cross-platform`** — `cargo test --locked -p pantheon-helper -p pantheon-exec
-p pantheon-api` on `windows-latest` and `macos-latest`, then two type-check
steps: `cargo check --locked --bin pantheon --bin pantheon-helper` and
`cargo check --locked -p pantheon-eval --tests`. The test and type-check steps
set `RUSTFLAGS: ""` so the workflow-level `-D warnings` does not fail platform
builds on warnings the release build tolerates. Those crates carry the bulk of
the platform branching (`tasklist`/`sc` service enumeration in the helper,
sandbox path confinement, dotenv permissions, oauth flows, self-update), and
the type-checks catch platform-only compile errors in the rest of the release
binary and the eval crate. The job was advisory (`continue-on-error: true`) for
its first week; that window closed on 2026-12-22, the job is a merge blocker
again, and the date-gated `cross-platform-expiry` job is gone.

**`eval`** — builds the CLI (debug) with `cargo build --locked -p pantheon-tui
--bin pantheon` and runs `python3 eval/run.py` with
`PANTHEON_BIN=target/debug/pantheon`. The harness is a stdlib-only regression
suite over the real binary: 31 cases covering the run lifecycle, audit export,
memory round-trip, plugin discovery, setup/config, swarm spawn refusal, and the
send/gateway path. Twenty-three of those cases carry `skip: "needs binary"`
(they run against the built CLI), seven carry `skip: "cargo"` (they run a Rust
integration test when cargo is available), and one has no skip.

**`desktop`** — typecheck, `npm run build`, `npm test`, and
`npm run test:release`. `desktop/` is excluded from the Cargo workspace. GitHub
only reads workflow files at the repository root, so this job is the only thing
that typechecks the desktop TypeScript.

**`desktop-rust`** — on `ubuntu-22.04` with a 45-minute timeout and job-level
`RUSTFLAGS: ""`: installs the Linux native dependencies, runs `npm ci` and
`npm run build` in `desktop/` (Tauri embeds the built frontend, so `dist/` must
exist before cargo runs), then `cargo fmt --manifest-path
desktop/src-tauri/Cargo.toml --check`, `cargo test --locked --manifest-path
desktop/src-tauri/Cargo.toml` (the full crate test suite, not only `--lib`),
and `cargo clippy --locked --manifest-path desktop/src-tauri/Cargo.toml
--all-targets -- -D warnings`. `RUSTFLAGS: ""` is set because the workflow-level
`-D warnings` would reach Tauri's own dependencies and fail the job for
warnings this crate does not own; clippy passes `-D warnings` itself.

**`desktop-ui`** — the reliable subset of the desktop Playwright suite
(`npx playwright test --config playwright.ci.config.ts`) on `ubuntu-22.04`
with a 120-minute timeout. The job installs Playwright's own Chromium with
`--with-deps`, because the suite's macOS Chrome path is host-bound and a runner
has neither Chrome nor its OS libraries. The Playwright `webServer` starts
`npm run dev` itself, so no frontend build step is needed. It pins
`PW_WORKERS: 1`: one worker is the only setting the suite is green at, because
at two workers the heavy specs (`concurrency`, `turn-changes`, `jev-live`) lose
races to scheduler latency. The CI config raises the expect timeout from the
base config's 12s to 15s, sets `retries: 1` for timing-sensitive specs, and
keeps the base 45s per-test timeout; a real regression still fails all
attempts.

**`website`** — builds `desktop/website` with Astro and runs its Playwright
suite. The website package depends on Astro alone, and its config imports
`@playwright/test`, which lives in `desktop/node_modules`; the suite therefore
runs from `desktop`, against `website/playwright.config.ts`, so no dependency
and no lockfile change is needed. CI installs Chromium and WebKit with
`--with-deps` and runs the Chromium projects only (`--project=chrome-desktop
--project=chrome-mobile --project=chrome-reduced-motion`): the four WebKit
projects assert animation and reduced-motion timing that the runner's WebKit
build does not reproduce, so they stay in the config for a real browser host
rather than reporting the runner.

**`install-smoke`** — installs minisign, runs `bash install.sh` against the
latest release with `PANTHEON_NO_INIT=1`, `PANTHEON_NO_PYTHON_DEPS=1`, and
`PANTHEON_INSTALL_DIR=${{ runner.temp }}/pantheon-bin`, then checks the
installed binary answers `--version` and `--help`. The latest release is
signed, so the installer verifies the minisign signature against the pinned
key; the job does not set `PANTHEON_ALLOW_UNVERIFIED`. Release notes call the
asset names a three-way contract with the installers and `pantheon update`, so
a green build must not ship an installer that cannot install.

**`mobile`** — `npm ci`, `npm run lint`, `npm run typecheck`, and `npm test` in
`desktop/mobile`.

**`relay`** — `npm ci`, `npm run typecheck`, and `npm test` in `desktop/relay`.

## Playwright UI coverage

`desktop/playwright.config.ts` is the full local suite: 71 spec files on disk,
all 71 listed in `testMatch` (`design-studio.spec.ts` included).
`desktop/playwright.ci.config.ts` imports it and subtracts the specs in its
`testIgnore`. CI runs 48 files.

The 23 excluded specs are not deleted. They stay in the local suite so the work
to repair them stays visible, and each one is listed in `testIgnore` with the
cause on its own line. `desktop/tests/ci-config.test.mjs` enforces that every
ignored spec is a real file in the local `testMatch` with a `// reason` beside
it, and that every spec file on disk is in `testMatch`. Three causes:

- **drift** — the spec asserts a selector, label, text or shape the app no
  longer has, so it fails for behaviour that is correct. The number in the
  config comment is how many of its tests failed when the file was run alone
  against master on 2026-12-22. `architect`, `simulator`, `ui`, `bots`,
  `attachments`, `steering`, `settings`, `team-profiles`, `compact-menus`,
  `generative-ui`, `message-actions`, `slash-commands`, `colors` (2 of 4 tests:
  the preview holds imported themes in memory only, so they vanish on reload),
  `wallpaper-settings`.
- **slow** — the spec polls a panel or a 3D view that needs more than the 45s
  per-test timeout once the runner is shared. It passes on an idle box and
  fails on a loaded one, which is not a signal CI can use. `agent-teams`,
  `browser`, `cloud-agents`, `external-links`, `layout-preferences`, `sketch`,
  `streaming`, `vm`.
- **flaky** — the spec depends on wall-clock timing or a module URL that moves
  between runs. Two runs of the same file gave different failures. `overlay`.

Four specs left the list on 2026-12-22 by passing clean when run alone
(`provider-settings`, `remote`, `design-canvas`, `skills-library`), and
`design-studio` joined the suite at the same time.

A spec is repaired by updating its expectations to the app as it is now, then
removing it from `testIgnore`. Deleting a spec to make CI green is not a
repair, and neither is raising the per-test timeout to hide a hang.

## Design Studio coverage

Two checks, and neither is evidence for the other.

**`design-render.yml`** — the rendered half of the design gate against a real
Chrome. `crates/pantheon-web/tests/chrome_render.rs` is all `#[ignore]`, so the
ordinary suite never needs a browser and never claims to have had one; the job
runs those tests with `--locked --ignored --test-threads=1 --nocapture` on the
ubuntu image, whose Chrome it proves first with `google-chrome --version`. Each
test owns a headless browser, and the recovery test kills the browser its own
process started, so they cannot share a process. The last step greps the
ordinary suite for `0 passed; 0 failed; N ignored` and fails the job if the
tests stop being ignored, which is what keeps "no browser needed" from drifting
into "verified without one". It is outside `ci.yml` on purpose: a browser test
that flakes must not block every unrelated change.

**`desktop/tests/design-studio.spec.ts`** — drives the actual workspace, not
the mounting: a studio and an artboard, an edit saved as a version, a gate run
over measured widths, the critic's P0, a restore as a new version, and a PDF
export, then the same studio with no grants, where the writes and the html and
zip exports work while `render-unverified`, `DESIGN_NO_CRITIC` and
`DESIGN_EXPORT_UNAVAILABLE` are reported as the gaps they are. Both halves
stay: the granted one is what proves the renderer and the critic are wired, and
the ungranted one is what proves the permission boundary. The spec is in
`playwright.config.ts`'s `testMatch` and is not in the CI config's
`testIgnore`, so both the local suite and CI run it.

## Not covered yet

- **No coverage gate.** `cargo llvm-cov` appears nowhere in CI.
- **No `cargo deny` gate.** `cargo deny check` appears nowhere; dependabot
  opens version bumps for the root and desktop Cargo workspaces, GitHub
  Actions, and npm in `desktop`, `desktop/website`, `desktop/mobile`,
  `desktop/relay`, and the two bundled skills. `ci.yml`'s `audit` job gates
  vulnerabilities (root and desktop `cargo audit`, npm advisories, the
  no-CDN-tarball check, and audit exception expiry), and `weekly.yml` reruns the
  Cargo and npm audits on the same schedule; licenses and source policy are not
  gated.
- **`install.ps1` is never executed.** `install-smoke` covers `install.sh`
  against the latest release (with signature verification and no unverified
  override); the PowerShell installer has no equivalent. It runs the
  checked-out `install.sh` against the latest published release, so it does not
  verify a tag's own assets before publishing. `eval/tests/release_asset_contract.rs`
  pins the asset-naming agreement statically, but running the Windows installer
  remains a manual step.
