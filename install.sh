#!/usr/bin/env bash
# Pantheon installer - GitHub Releases, no toolchain required.
#   curl -fsSL https://raw.githubusercontent.com/k1ng0mar/pantheon/v1.1.3/install.sh | bash
#
# Downloads a prebuilt Pantheon binary from GitHub Releases, installs it
# into ~/.local/bin, and verifies the minisign signature against the release
# key pinned below. Needs curl, tar and a SHA-256 tool (sha256sum or shasum).
# When minisign is not installed, a portable build pinned by version and
# SHA-256 in this script is fetched and used instead, so verification stays
# fail-closed with nothing extra to install (PANTHEON_ALLOW_UNVERIFIED=1
# opts out). No Node, npm, Git, Python, Rust, or Cargo required; the optional
# doc-pack Python dependencies are installed only when pip is available
# (skip with PANTHEON_NO_PYTHON_DEPS=1).
#
# Env overrides:
#   PANTHEON_VERSION    version to install (default: latest). e.g. v1.0.0
#   PANTHEON_REPO       owner/repo (default: k1ng0mar/pantheon)
#   PANTHEON_INSTALL_DIR  binary dir (default: $HOME/.local/bin)
#   PANTHEON_DATA_DIR     data dir (default: $HOME/.pantheon)
#   PANTHEON_NO_INIT      =1 to skip the init stage
#   PANTHEON_NO_VERIFY    =1 to skip the verify stage
#   PANTHEON_NO_PATH      =1 to skip PATH setup
#   PANTHEON_NO_PYTHON_DEPS=1 to skip optional Python plugin dependencies
#   PANTHEON_PROBE_TIMEOUT_SECS  seconds for the runtime probe (default: 10)
#   PANTHEON_ALLOW_UNVERIFIED =1 to install without checksum/signature
#                              verification (fail-closed otherwise)
#   PANTHEON_MINISIGN_PUBKEY   base64 minisign public key (`RW...`) to
#                              authenticate the archive instead of the
#                              embedded release key
#   PANTHEON_MINISIGN_PUBKEY_FILE  file containing that key (alternative)
#   PANTHEON_MINISIGN_PORTABLE_URL  override the portable minisign archive
#                              URL (rotation drills and tests)
#   PANTHEON_MINISIGN_PORTABLE_SHA256  expected SHA-256 of that archive
set -euo pipefail

REPO="${PANTHEON_REPO:-k1ng0mar/pantheon}"
REQUESTED_VERSION="${PANTHEON_VERSION:-latest}"
BIN_DIR="${PANTHEON_INSTALL_DIR:-$HOME/.local/bin}"
DATA_DIR="${PANTHEON_DATA_DIR:-$HOME/.pantheon}"
PROBE_TIMEOUT_SECS="${PANTHEON_PROBE_TIMEOUT_SECS:-10}"

TICK="[OK]"
DOT="->"
WARN="[!]"
FAIL="[X]"

step() { printf '\n[%s] %s\n\n' "$1" "$2"; }
ok()   { printf '%s %s\n' "$TICK" "$*"; }
run()  { printf '%s %s\n' "$DOT" "$*"; }
warn() { printf '%s %s\n' "$WARN" "$*" >&2; }
fail() { printf '%s %s\n' "$FAIL" "$*" >&2; exit 1; }

# Fetch the pinned portable minisign into $TMPDIR and set MINISIGN to its
# path. The archive's SHA-256 is pinned below, so the verification tool
# itself cannot be swapped by a malicious mirror: a bad archive fails the
# hash check before anything is executed. Bump the version, URLs and hashes
# together (the same rotation drill as the release public key). Returns 1
# with PORTABLE_ERROR set when the build cannot be fetched and verified.
fetch_portable_minisign() {
  PORTABLE_ERROR=""
  local version="2.0.1"
  local url="" member="" expected="" archive="" dest="" actual=""

  case "$OS_ID/$ARCH_ID" in
    linux/x86_64)
      url="https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-linux.tar.gz"
      member="minisign-linux/x86_64/minisign"
      expected="a6e6f0eb5affcd13b730fcd04acc0537c9260ef03eee0b510af2c35255c4273d" ;;
    linux/aarch64)
      url="https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-linux.tar.gz"
      member="minisign-linux/aarch64/minisign"
      expected="a6e6f0eb5affcd13b730fcd04acc0537c9260ef03eee0b510af2c35255c4273d" ;;
    darwin/*)
      # Upstream ships one universal macOS binary.
      url="https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-macos.zip"
      member="minisign"
      expected="ee31659a00637be255009ebfe056a3cd99d7fce08bc4e48dfdabf7e89c95aea6" ;;
    *)
      PORTABLE_ERROR="no portable minisign build is pinned for $OS_ID/$ARCH_ID"
      return 1 ;;
  esac
  if [ -n "${PANTHEON_MINISIGN_PORTABLE_URL:-}" ]; then url="$PANTHEON_MINISIGN_PORTABLE_URL"; fi
  if [ -n "${PANTHEON_MINISIGN_PORTABLE_SHA256:-}" ]; then expected="$PANTHEON_MINISIGN_PORTABLE_SHA256"; fi

  archive="$TMPDIR/minisign-portable.archive"
  dest="$TMPDIR/minisign-portable"
  mkdir -p "$dest" 2>/dev/null || { PORTABLE_ERROR="could not create $dest"; return 1; }
  if ! curl -fsSL "$url" -o "$archive" 2>/dev/null; then
    PORTABLE_ERROR="could not download $url"
    return 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
  else
    PORTABLE_ERROR="no SHA-256 tool to verify the portable minisign archive"
    return 1
  fi
  if [ "$actual" != "$expected" ]; then
    PORTABLE_ERROR="portable minisign checksum mismatch (expected $expected, got $actual); refusing to run an unverified verification tool"
    return 1
  fi
  case "$OS_ID" in
    linux)
      if ! tar -xzf "$archive" -C "$dest" "$member" 2>/dev/null; then
        PORTABLE_ERROR="could not extract $member from the portable archive"
        return 1
      fi ;;
    darwin)
      if ! command -v unzip >/dev/null 2>&1; then
        PORTABLE_ERROR="unzip is required to extract the portable macOS build"
        return 1
      fi
      if ! unzip -o "$archive" "$member" -d "$dest" >/dev/null 2>&1; then
        PORTABLE_ERROR="could not extract $member from the portable archive"
        return 1
      fi ;;
  esac
  if [ ! -f "$dest/$member" ]; then
    PORTABLE_ERROR="portable archive did not contain $member"
    return 1
  fi
  chmod +x "$dest/$member"
  MINISIGN="$dest/$member"
  return 0
}

printf 'Preparing Pantheon installer...\n\n'
printf '  PANTHEON\n'
printf '  Agent runtime for autonomous work.\n\n'

OS="$(uname -s 2>/dev/null || echo unknown)"
ARCH="$(uname -m 2>/dev/null || echo unknown)"

case "$OS" in
  Linux)  OS_ID="linux" ;;
  Darwin) OS_ID="darwin" ;;
  *) fail "unsupported OS: $OS (Pantheon ships linux and darwin binaries)" ;;
esac

case "$ARCH" in
  x86_64|amd64) ARCH_ID="x86_64" ;;
  arm64|aarch64) ARCH_ID="aarch64" ;;
  *) fail "unsupported architecture: $ARCH (Pantheon ships x86_64 and aarch64 binaries)" ;;
esac

ok "Detected: $OS_ID"
ok "Architecture: $ARCH_ID"
printf '\nInstall plan\n'
printf 'OS: %s\n' "$OS_ID"
printf 'Architecture: %s\n' "$ARCH_ID"
printf 'Install method: GitHub release\n'
printf 'Requested version: %s\n' "$REQUESTED_VERSION"
printf 'Install directory: %s\n' "$BIN_DIR"
printf 'Data directory: %s\n' "$DATA_DIR"
printf 'Binary: %s/pantheon\n' "$BIN_DIR"

step "1/4" "Checking environment"

for cmd in curl tar; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    fail "missing required tool: $cmd (install it and re-run)"
  fi
done

ok "$OS_ID detected"
ok "$ARCH_ID detected"
ok "curl found"
ok "tar found"
# The header promises a SHA-256 tool as well, so check it here instead of
# declaring every dependency present after checking only two. The opt-out
# covers verification only; curl and tar are required either way.
if command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1; then
  ok "SHA-256 tool found"
elif [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" = "1" ]; then
  warn "no SHA-256 tool found; continuing unverified (PANTHEON_ALLOW_UNVERIFIED=1)"
else
  fail "no SHA-256 tool found (install coreutils on Linux; macOS ships shasum; PANTHEON_ALLOW_UNVERIFIED=1 to override)"
fi

step "2/4" "Installing Pantheon"

run "Resolving $REQUESTED_VERSION release"
if [ "$REQUESTED_VERSION" = "latest" ]; then
  # GitHub redirect gives the latest tag without needing the API or jq.
  if ! VERSION="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest" | sed 's#.*/tag/##')"; then
    fail "could not resolve the latest release for $REPO"
  fi
  [ -n "$VERSION" ] || fail "could not resolve the latest release for $REPO"
else
  VERSION="$REQUESTED_VERSION"
fi

ASSET="pantheon-${VERSION}-${OS_ID}-${ARCH_ID}.tar.gz"
URL="https://github.com/$REPO/releases/download/${VERSION}/${ASSET}"

# I-13: re-running the installer for the version already on disk skips the
# download instead of fetching it again; PATH setup, init and verify still
# run so a re-run repairs a missing PATH entry or data dir. A missing helper
# (pre-helper releases) does not force a reinstall: the update path
# bootstraps it on first use.
ALREADY_CURRENT=0
if [ -x "$BIN_DIR/pantheon" ]; then
  INSTALLED_BEFORE="$("$BIN_DIR/pantheon" --version 2>/dev/null | awk '{print $NF}' || true)"
  norm_ver() { printf '%s' "$1" | sed 's/^v//'; }
  if [ -n "${INSTALLED_BEFORE:-}" ] \
     && [ "$(norm_ver "$INSTALLED_BEFORE")" = "$(norm_ver "$VERSION")" ]; then
    ok "Pantheon $(norm_ver "$VERSION") is already installed at $BIN_DIR/pantheon; skipping download"
    ALREADY_CURRENT=1
  else
    [ -n "${INSTALLED_BEFORE:-}" ] && run "Installed $INSTALLED_BEFORE differs from $VERSION; upgrading"
  fi
fi

if [ "$ALREADY_CURRENT" = "0" ]; then
  run "Downloading Pantheon $VERSION"
  TMPDIR="$(mktemp -d)"
  trap 'rm -rf "$TMPDIR"' EXIT
  if ! curl -fsSL "$URL" -o "$TMPDIR/$ASSET"; then
    fail "download failed: $URL (check the version and your network)"
  fi

  run "Verifying release"
  # Pick the checksum verifier per platform: Linux ships GNU sha256sum,
  # macOS ships BSD shasum (I-7: sha256sum does not exist on macOS, and a
  # missing tool used to misreport as "checksum mismatch").
  # Returns: 0 = verified, 1 = mismatch, 2 = no usable tool.
  verify_checksum() {
    if command -v sha256sum >/dev/null 2>&1; then
      (cd "$TMPDIR" && sha256sum -c "$ASSET.sha256" >/dev/null 2>&1)
      return $?
    elif command -v shasum >/dev/null 2>&1; then
      (cd "$TMPDIR" && shasum -a 256 -c "$ASSET.sha256" >/dev/null 2>&1)
      return $?
    else
      return 2
    fi
  }
  # Fail-closed, like `pantheon update` (I-11): a missing checksum file or a
  # mismatch aborts the install. Warn-and-continue needs the explicit
  # PANTHEON_ALLOW_UNVERIFIED=1 opt-out.
  if curl -fsSL "${URL}.sha256" -o "$TMPDIR/$ASSET.sha256" 2>/dev/null; then
    if verify_checksum; then
      ok "Checksum verified"
      # Say what the check actually proves. The .sha256 file comes from the
      # same origin as the archive, so it detects corruption, never
      # authorship. Authorship comes from the minisign signature below,
      # checked against the release key embedded in this script (the same
      # key `pantheon update` pins; see docs/release-signing.md). The
      # checksum alone never authenticates a release.
      run "Integrity only: the checksum is published alongside the archive; it is not a signature."
      EMBEDDED_PUBKEY="RWQfdih4Dd0BpT+16PEvcBm9h0F1LOmTY/mHksosHvt/sl0JUbIlXlpO"
      PUBKEY="${PANTHEON_MINISIGN_PUBKEY:-$EMBEDDED_PUBKEY}"
      if [ -z "${PANTHEON_MINISIGN_PUBKEY:-}" ] && [ -n "${PANTHEON_MINISIGN_PUBKEY_FILE:-}" ]; then
        if [ -r "${PANTHEON_MINISIGN_PUBKEY_FILE}" ]; then
          # The key file is `untrusted comment: ...` then the base64 key line.
          PUBKEY="$(grep -E '^RW' "${PANTHEON_MINISIGN_PUBKEY_FILE}" | tail -n 1 || true)"
        else
          fail "PANTHEON_MINISIGN_PUBKEY_FILE is not readable: ${PANTHEON_MINISIGN_PUBKEY_FILE}"
        fi
      fi
      if [ -n "$PUBKEY" ]; then
        # Prefer a system minisign; otherwise fetch the pinned portable
        # build, so a machine with nothing installed still gets signature
        # verification instead of a demand to install tooling first.
        MINISIGN=""
        if command -v minisign >/dev/null 2>&1; then
          MINISIGN="minisign"
        else
          run "minisign not found; fetching the pinned portable build"
          if fetch_portable_minisign; then
            ok "Portable minisign ready (pinned SHA-256 verified)"
          elif [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" = "1" ]; then
            warn "portable minisign unavailable: $PORTABLE_ERROR; continuing unauthenticated (PANTHEON_ALLOW_UNVERIFIED=1)"
            PUBKEY=""
          else
            fail "minisign is not installed and the pinned portable build failed: $PORTABLE_ERROR (PANTHEON_ALLOW_UNVERIFIED=1 to override)"
          fi
        fi
      fi
      if [ -n "$PUBKEY" ]; then
        if ! curl -fsSL "${URL}.minisig" -o "$TMPDIR/$ASSET.minisig" 2>/dev/null; then
          if [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" = "1" ]; then
            warn "no .minisig published for $ASSET; continuing unauthenticated (PANTHEON_ALLOW_UNVERIFIED=1)"
          else
            fail "no signature published for $ASSET - refusing to install unauthenticated (PANTHEON_ALLOW_UNVERIFIED=1 to override)"
          fi
        else
          # minisign's `-p` file is a two-line file: an `untrusted comment:` line
          # then the base64 key. Accept either the whole file or just the `RW...`
          # line in the env var, and always write the two-line form.
          PUBKEY_LINE="$(printf '%s\n' "$PUBKEY" | grep -E '^RW' | tail -n 1 || true)"
          [ -n "$PUBKEY_LINE" ] \
            || fail "PANTHEON_MINISIGN_PUBKEY holds no 'RW...' key line"
          printf 'untrusted comment: pantheon release key\n%s\n' "$PUBKEY_LINE" > "$TMPDIR/minisign.pub"
          if (cd "$TMPDIR" && "$MINISIGN" -V -p minisign.pub -m "$ASSET" >/dev/null 2>&1); then
            ok "Signature verified against the pinned key"
          else
            fail "signature verification FAILED for $ASSET - the archive is not the one signed by the pinned key (do not install)"
          fi
        fi
      elif [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" != "1" ]; then
        fail "no usable release public key - refusing to install unauthenticated (PANTHEON_ALLOW_UNVERIFIED=1 to override)"
      fi
    else
      code=$?
      if [ "$code" -eq 2 ]; then
        if [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" = "1" ]; then
          warn "no sha256 tool found (sha256sum/shasum); skipping verification (PANTHEON_ALLOW_UNVERIFIED=1)"
        else
          fail "no sha256 tool found (install coreutils on Linux; macOS ships shasum) - refusing to install unverified (PANTHEON_ALLOW_UNVERIFIED=1 to override)"
        fi
      else
        fail "checksum mismatch for $ASSET (download may be corrupt)"
      fi
    fi
  else
    if [ "${PANTHEON_ALLOW_UNVERIFIED:-0}" = "1" ]; then
      warn "no checksum published for $ASSET; installing unverified (PANTHEON_ALLOW_UNVERIFIED=1)"
    else
      fail "no checksum published for $ASSET - refusing to install unverified (PANTHEON_ALLOW_UNVERIFIED=1 to override)"
    fi
  fi

  run "Installing binaries"
  if ! tar --no-same-owner -xzf "$TMPDIR/$ASSET" -C "$TMPDIR" 2>/dev/null; then
    tar -xzf "$TMPDIR/$ASSET" -C "$TMPDIR" || fail "could not extract $ASSET"
  fi
  # Current release archives contain pantheon and pantheon-helper. Older
  # releases contain only pantheon; keep those installs working, but do not
  # claim the helper is installed when it is absent.
  BIN_SRC="$(find "$TMPDIR" -maxdepth 2 -name pantheon -type f | head -n 1)"
  [ -n "${BIN_SRC:-}" ] || fail "archive did not contain a pantheon binary"
  HELPER_SRC="$(find "$TMPDIR" -maxdepth 2 -name pantheon-helper -type f | head -n 1)"
  mkdir -p "$BIN_DIR"
  install_bin() {
    local src="$1" dest="$2" staged="$2.new.$$"
    cp "$src" "$staged"
    chmod +x "$staged"
    mv -f "$staged" "$dest"
  }
  install_bin "$BIN_SRC" "$BIN_DIR/pantheon"
  if [ -n "${HELPER_SRC:-}" ]; then
    install_bin "$HELPER_SRC" "$BIN_DIR/pantheon-helper"
  fi

  ok "Pantheon installed"
  ok "Binary installed at $BIN_DIR/pantheon"
  if [ -n "${HELPER_SRC:-}" ]; then
    ok "Update helper installed at $BIN_DIR/pantheon-helper"
  else
    warn "archive did not contain pantheon-helper; self-update will bootstrap it on first use"
  fi

fi

# Adds BIN_DIR to PATH by default (PANTHEON_NO_PATH=1 to skip). Detects the
# user's login shell and appends to the right rc file: bash -> ~/.bashrc,
# zsh -> ~/.zshrc, fish -> ~/.config/fish/config.fish. Works on Linux and
# macOS; the installer only ships binaries for those two anyway.
add_to_path() {
  case ":$PATH:" in
    *":$BIN_DIR:"*)
      ok "$BIN_DIR is already on PATH"
      return 0 ;;
  esac

  if [ "${PANTHEON_NO_PATH:-0}" = "1" ]; then
    warn "PANTHEON_NO_PATH=1; skipping PATH setup"
    printf 'add to your shell config manually:\n  export PATH="%s:$PATH"\n' "$BIN_DIR"
    return 0
  fi

  local shell_name rc_file marker path_line
  if [ -z "${SHELL:-}" ]; then
    warn "SHELL is not set; assuming bash for PATH setup - check the rc file below is the one your shell reads"
  fi
  shell_name="$(basename "${SHELL:-/bin/bash}")"
  case "$shell_name" in
    bash) rc_file="$HOME/.bashrc" ;;
    zsh)  rc_file="$HOME/.zshrc" ;;
    fish) rc_file="$HOME/.config/fish/config.fish" ;;
    *)
      warn "unrecognized shell ($shell_name); could not update PATH automatically"
      printf 'add to your shell config manually:\n  export PATH="%s:$PATH"\n' "$BIN_DIR"
      return 0 ;;
  esac

  marker="# added by the pantheon installer"
  if [ "$shell_name" = "fish" ]; then
    path_line="fish_add_path \"$BIN_DIR\""
  else
    path_line="export PATH=\"$BIN_DIR:\$PATH\""
  fi

  # Already handled only if the actual export line is there - a stale
  # marker with the line deleted must not read as "already present" (I-14).
  if [ -f "$rc_file" ] && grep -qF "$path_line" "$rc_file" 2>/dev/null; then
    ok "PATH entry already present in $rc_file"
    return 0
  fi
  if [ -f "$rc_file" ] && grep -qF "$BIN_DIR" "$rc_file" 2>/dev/null; then
    ok "$BIN_DIR already referenced in $rc_file"
    return 0
  fi

  mkdir -p "$(dirname "$rc_file")"
  printf '\n%s\n%s\n' "$marker" "$path_line" >> "$rc_file"
  ok "added $BIN_DIR to PATH in $rc_file"
  printf 'restart your shell, or run: source %s\n' "$rc_file"
}

add_to_path

step "3/4" "Initializing"

if [ "${PANTHEON_NO_INIT:-0}" = "1" ]; then
  run "Init skipped (PANTHEON_NO_INIT=1)"
else
  run "Creating $DATA_DIR"
  mkdir -p "$DATA_DIR"

  run "Deferring model setup to the user"
  # Pantheon does not pick a provider or model on the user's behalf. No
  # config.toml is written here: the first launch opens the setup wizard,
  # where the user chooses from the built-in providers or a custom endpoint.
  # Documentation and automation can still write a config themselves.
  ok "Run \`pantheon\` to start; the first launch opens setup"

  run "Initializing local storage"
  # ledger.db / memory.db are created lazily on first open; touch the
  # directories the runtime writes into so a read-only parent fails here,
  # not on first run.
  mkdir -p "$DATA_DIR/skills" "$DATA_DIR/gateway" "$DATA_DIR/extensions"
  ok "Local storage ready"

  run "Checking first-run setup"
  if [ -f "$DATA_DIR/config.toml" ]; then
    ok "Config exists; your provider choice is preserved"
  else
    ok "No config yet; \`pantheon\` will open setup on first launch"
  fi

  ok "Pantheon initialized"
fi

step "4/4" "Verifying installation"

if [ "${PANTHEON_NO_VERIFY:-0}" = "1" ]; then
  run "Verify skipped (PANTHEON_NO_VERIFY=1)"
else
  if "$BIN_DIR/pantheon" --version >/dev/null 2>&1; then
    ok "pantheon --version"
  else
    fail "pantheon --version failed; the binary at $BIN_DIR/pantheon does not run"
  fi

  # Runtime probe: bounded, and a timeout is reported as exactly that
  # never as a failed install.
  if command -v timeout >/dev/null 2>&1; then
    if timeout "$PROBE_TIMEOUT_SECS" "$BIN_DIR/pantheon" doctor >/dev/null 2>&1; then
      ok "Runtime check"
    else
      code=$?
      if [ $code -eq 124 ]; then
        warn "Runtime probe timed out after ${PROBE_TIMEOUT_SECS}s"
        ok "Installation completed successfully"
        printf '\nPantheon is installed, but the runtime check could not complete.\n'
        printf 'Run `pantheon doctor` to diagnose.\n'
      else
        # doctor exits non-zero when a provider key is missing, which is
        # the normal fresh-install state - a warning, not a failure.
        warn "Runtime check reported issues; run \`pantheon doctor\` for details"
      fi
    fi
  else
    if "$BIN_DIR/pantheon" doctor >/dev/null 2>&1; then
      ok "Runtime check"
    else
      warn "Runtime check reported issues; run \`pantheon doctor\` for details"
    fi
  fi

  if [ -f "$DATA_DIR/config.toml" ]; then
    ok "Configuration check"
  else
    warn "no config.toml yet; \`pantheon\` opens setup on first launch"
  fi

  # Storage check: the databases open (created lazily, so absence is fine
  # as long as the directory is writable).
  if [ -w "$DATA_DIR" ]; then
    ok "Storage check"
  else
    warn "Storage check: $DATA_DIR is not writable"
  fi
fi

# The doc-pack plugin (Word/Excel/PowerPoint) needs python-docx, openpyxl
# and python-pptx. Versions are pinned; best-effort only: this never fails the
# install.
PY_DEPS=(python-docx==1.2.0 openpyxl==3.1.5 python-pptx==1.0.2)
if [ "${PANTHEON_NO_PYTHON_DEPS:-0}" = "1" ]; then
  run "Python plugin dependencies skipped (PANTHEON_NO_PYTHON_DEPS=1)"
elif ! command -v python3 >/dev/null 2>&1; then
  warn "python3 not found; skipping Python plugin dependencies"
  warn "The doc-pack plugin needs: pip install --user ${PY_DEPS[*]}"
else
  if python3 -c "import docx, openpyxl, pptx" >/dev/null 2>&1; then
    ok "Python plugin dependencies already installed"
  else
    PIP=(python3 -m pip)
    if ! python3 -m pip --version >/dev/null 2>&1; then
      if command -v pip3 >/dev/null 2>&1; then
        PIP=(pip3)
      else
        PIP=()
      fi
    fi
    if [ "${#PIP[@]}" -eq 0 ]; then
      warn "pip not found; skipping Python plugin dependencies"
      warn "Install pip, then run: python3 -m pip install --user ${PY_DEPS[*]}"
    else
      run "Installing Python plugin dependencies (${PY_DEPS[*]})"
      PIP_OUT="$("${PIP[@]}" install --user "${PY_DEPS[@]}" 2>&1)" || true
      if echo "$PIP_OUT" | grep -q "externally-managed-environment"; then
        # Debian/Ubuntu-style PEP 668: --user alone is refused. Retrying with
        # --break-system-packages is safe here because --user still confines
        # everything to the user's own site-packages.
        warn "system Python is externally managed; retrying user-local install"
        PIP_OUT="$("${PIP[@]}" install --user --break-system-packages --quiet "${PY_DEPS[@]}" 2>&1)" || true
      fi
      if python3 -c "import docx, openpyxl, pptx" >/dev/null 2>&1; then
        ok "Python plugin dependencies installed"
      else
        warn "Could not install Python packages automatically"
        [ -n "${PIP_OUT:-}" ] && printf '%s\n' "$PIP_OUT" | tail -3 >&2
        warn "Run: python3 -m pip install --user ${PY_DEPS[*]}"
      fi
    fi
  fi
fi

# Respect PANTHEON_NO_VERIFY=1 here too: the verify stage already ran the
# binary when it wasn't skipped, and re-running it after an explicit skip
# defeats the flag (I-14).
if [ "${PANTHEON_NO_VERIFY:-0}" = "1" ]; then
  INSTALLED_VERSION="$VERSION"
else
  INSTALLED_VERSION="$("$BIN_DIR/pantheon" --version 2>/dev/null | awk '{print $NF}' || true)"
  [ -n "${INSTALLED_VERSION:-}" ] || INSTALLED_VERSION="$VERSION"
fi

printf '\nPantheon is ready.\n\n'
printf '  pantheon          Start Pantheon\n'
printf '  pantheon doctor   Diagnose your installation\n'
printf '  pantheon update   Update Pantheon\n'
printf '  pantheon --help   Show available commands\n\n'
printf '  Config:\n    %s/config.toml\n\n' "$DATA_DIR"
printf '  Docs:\n    https://github.com/%s\n\n' "$REPO"
printf '  Version:\n    %s\n' "$INSTALLED_VERSION"

# Handoff: a fresh install opens the setup wizard on first launch, so
# starting Pantheon here goes straight into setup without a second command.
# Read from /dev/tty so this still works when the installer itself arrives
# over a pipe (curl ... | bash); with no terminal at all, the banner above
# is the whole handoff.
if [ -t 1 ] && [ -r /dev/tty ]; then
  printf '\nPress Enter to start Pantheon now (first launch opens setup), or type n to finish: '
  if IFS= read -r ANSWER < /dev/tty; then
    case "$ANSWER" in
      n|N|no|No|NO) ;;
      *) "$BIN_DIR/pantheon" ;;
    esac
  fi
fi
