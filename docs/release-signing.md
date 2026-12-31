# Release signing (minisign)

`pantheon update` authenticates release archives with a minisign
signature checked offline against a public key pinned in
`crates/pantheon-release-verify/src/lib.rs` (`PINNED_PUBLIC_KEY`).
The same-origin `.sha256` file is a corruption check only: it proves
the bytes match the publisher's checksum file, and that file comes
from the same origin as the binary, so it can never prove who
published the binary. `pantheon update` refuses an archive without a
valid signature from the pinned key; it has no bypass flag. The
installers have their own, explicit opt-outs described below.

## Current status: provisioned

A single release keypair exists. The public half is pinned in
`PINNED_PUBLIC_KEY`; the private half was generated with `minisign -G`,
uploaded to the repo secret `MINISIGN_SECRET_KEY`, and destroyed on the
generating machine. No copy of the secret key lives in this repo, on
the build host, or in the pinned source.

Releases built before provisioning are unsigned and are still refused by
`pantheon update`. Those must be installed by hand. Every release built
after provisioning carries a `.minisig` and verifies against the pinned
key. Signing is guarded in CI: if the secret is ever missing, the release
ships unsigned with a loud warning rather than failing the build.

## Manual pre-release smoke checklist

Run these against a staged or newly published tag before announcing it. Use a
scratch `HOME` and a scratch install directory so the test cannot replace the
operator's working installation.

1. Confirm the release route accepted the tag, the CLI tag matches
   `Cargo.toml`, the desktop tag matches `tauri.conf.json`, and the required
   `releases/<version>.md` / `desktop/releases/<version>.md` exists.
2. Confirm the release page contains the expected main and helper-only assets
   for every matrix target, each with its own single-line `.sha256` and
   `.minisig`, plus the SBOM files. Check that no asset has a duplicated
   `pantheon-pantheon-` prefix.
3. Download the main and helper-only archives for your OS/architecture. Run
   `sha256sum -c <asset>.sha256` from the download directory and verify each
   `.minisig` with the pinned public key. Test a corrupted copy and confirm
   verification fails.
4. Run `install.sh` (or `install.ps1` on Windows) against the published tag.
   Confirm both `pantheon` and `pantheon-helper` are installed and
   `pantheon --version` reports the tag's version.
5. Run `pantheon update --check`, then `pantheon update` from the previous
   release. Confirm the main binary and helper update, the signature is
   verified without an override, and `--rollback` restores the prior version.
6. Start the installed binary and run `pantheon doctor`. Confirm the dashboard,
   gateway, session recovery, and one approval-gated tool call still work.
7. For desktop releases, confirm the updater artifacts and signatures exist
   and `desktop-latest/latest.json` points at the new signed assets before
   announcing auto-update.

Record the tag, OS/architecture, asset names, command output, and any failure
in the release notes or pull request. Do not paste private keys, tokens, or
other credentials into that record.

## Provisioning (one-time, operator action)

1. Generate a keypair on a trusted machine (never in CI):
   `minisign -G` (accept the default paths, or `-p release.pub -s release.key`).
2. Pin the public key: copy the base64 key line (the second line of
   `release.pub`, starting `RW...`) into `PINNED_PUBLIC_KEY` in
   `crates/pantheon-release-verify/src/lib.rs` and ship it in a
   release. Note the chicken-and-egg: the key ships inside a binary
   the user already trusts (a release installed by hand, or built
   from source); it authenticates every release after that one.
3. Store the private key: copy the ENTIRE secret-key file content
   (both lines: the `untrusted comment` line and the base64 line)
   into a GitHub repository secret named `MINISIGN_SECRET_KEY`.
   Never commit the secret key, never print it in logs.

## What CI does

The `release` workflow signs each asset with `minisign -S` when
`MINISIGN_SECRET_KEY` exists, publishing `<asset>.minisig`
alongside `<asset>.sha256`. When the secret is absent the signing
step skips (it does not fail the release) and the release ships
unsigned - which `pantheon update` then refuses to install. The
release page says so explicitly ("UNSIGNED" prepended to the release
body, plus a workflow warning), and `install.sh` prints the same
limitation, so an unsigned release is visible rather than silent.
The `.minisig` file is a minisign signature over the archive bytes,
fetched by the updater from `{asset_url}.minisig`.

## Verifying an install by hand (installer)

Both installers embed the pinned public key and verify the minisign
signature by default, on top of the same-origin `.sha256` corruption check.
The checksum alone never authenticates a release. They use a system
`minisign` when one is on PATH and otherwise download a portable build
whose version and SHA-256 are pinned in the installer itself, so the
verification tool cannot be swapped by a malicious mirror and nothing
extra needs installing. They refuse to install without a usable `minisign`
or without a published `.minisig`, unless the explicit opt-out is used
(`PANTHEON_ALLOW_UNVERIFIED=1` for `install.sh`, `-AllowUnverified` for
`install.ps1`), so skipping authentication is visible in the command that
did it. The portable archive URL and hash can be overridden for rotation
drills with `PANTHEON_MINISIGN_PORTABLE_URL` and
`PANTHEON_MINISIGN_PORTABLE_SHA256`.

`PANTHEON_MINISIGN_PUBKEY='RW...'` (or `PANTHEON_MINISIGN_PUBKEY_FILE` for
`install.sh`) overrides the embedded key, for key rotation or testing
against a key you trust.

## Supply-chain inventory

Every CLI release attaches an SPDX JSON SBOM per asset
(`<asset>.sbom.spdx.json`, generated with a pinned syft), matching what the
desktop build already publishes.

## Verifying a release by hand

```
minisign -V -p release.pub -m pantheon-vX.Y.Z-linux-x86_64.tar.gz
```

## Rotating the key

Generate a new keypair, pin the new public key, and provision the
new secret. Releases signed with the old key stop verifying once
the new key ships - plan rotation around a release boundary, and
expect users on the pre-rotation binary to install one release by
hand (the same path as the initial provisioning).
