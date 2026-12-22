#!/usr/bin/env python3
"""Flag new magic literals in critical paths.

A registered default (crates/pantheon-api/src/defaults.rs) has a value,
a config path, and provenance. A literal copy of that value at a call
site is a hardcoded value: invisible to `pantheon doctor`, immune to
config/env/CLI. This lint catches the copies:

1. the serve-port literal outside the registry/config constant;
2. `limit_or_env(..., <numeric literal>)` - the fallback must be a
   named constant tied to the registry, never a bare number;
3. new numeric `const DEFAULT_*` definitions in critical crates -
   register the tunable in defaults.rs instead, or allowlist it here
   with a reason.

Existing pre-registry constants are allowlisted by name; the list is
the migration backlog, not a permanent exemption.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# const name -> why it is not (yet) in the registry
ALLOWLIST = {
    "DEFAULT_MAX_CONCURRENT_TURNS": "compile-time spelling of runtime.max_concurrent_turns",
    "DEFAULT_THRESHOLD": "internal compaction threshold, not operator-tunable",
    "DEFAULT_REQUEST_TIMEOUT": "voice request timeout, not yet registered",
    "DEFAULT_HTTP_TIMEOUT": "provider HTTP request timeout, not yet registered",
    "DEFAULT_FPS": "desktop capture frame rate, not yet registered",
    "DEFAULT_AGENTS": "dashboard swarm seed size, not yet registered",
    "DEFAULT_UPLOAD_TTL_DAYS": "dashboard upload TTL, not yet registered",
    # Registered in defaults.rs; these are the compile-time spellings,
    # tied to the registry by test (registry_keys_are_unique...).
    "DEFAULT_SERVE_PORT": "registered: server.port",
    "DEFAULT_RETENTION_DAYS": "registered: retention.keep_days",
    "DEFAULT_MAX_DELEGATIONS": "registered: budget.max_delegations",
    "DEFAULT_LOOPS_MAX_TICKS": "registered: loops.max_ticks",
    "DEFAULT_REFLECT_AUTO_TURNS": "nightly auto-turn threshold, not yet registered",
    "DEFAULT_REFLECT_MAX_PROPOSALS": "nightly proposal cap, not yet registered",
    "DEFAULT_MAX_OUTPUT_TOKENS": "model output cap fallback, not yet registered",
    "DEFAULT_MAX_TOKENS": "provider adapter token fallback, not yet registered",
    "DEFAULT_COMMAND_TIMEOUT_SECS": "voice command timeout, not yet registered",
    "DEFAULT_LOCAL_TIMEOUT_SECS": "local voice timeout, not yet registered",
}

CRITICAL = [
    "crates/pantheon-api/src",
    "crates/pantheon-runtime/src",
    "crates/pantheon-gateway/src",
    "crates/pantheon-dashboard/src",
    "crates/pantheon-providers/src",
]
PORT_OK = {"crates/pantheon-api/src/defaults.rs", "crates/pantheon-api/src/config.rs"}


def scan_rust(text: str) -> tuple[str, str]:
    """Return (no_comments, code_only) copies of `text`, same length.

    `no_comments` blanks comments but keeps string and char literals, for the
    literal checks. `code_only` also blanks literal contents, so braces and
    `#[cfg(test)]` inside strings or comments cannot skew nesting. Lifetimes
    and labels (`'a`, `'static`) are not char literals and stay intact.
    """
    n = len(text)
    no_comments = list(text)
    code_only = list(text)

    def blank(start: int, end: int, both: bool) -> None:
        for k in range(start, end):
            if text[k] != "\n":
                code_only[k] = " "
                if both:
                    no_comments[k] = " "

    i = 0
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            if j == -1:
                j = n
            blank(i, j, True)
            i = j
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j, True)
            i = j
            continue
        rpos = None
        if ch == "r":
            rpos = i
        elif ch in "bc" and i + 1 < n and text[i + 1] == "r":
            rpos = i + 1
        if rpos is not None:
            k = rpos + 1
            while k < n and text[k] == "#":
                k += 1
            if k < n and text[k] == '"':
                close = '"' + "#" * (k - (rpos + 1))
                end = text.find(close, k + 1)
                end = n if end == -1 else end + len(close)
                blank(i, end, False)
                i = end
                continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            blank(i, j, False)
            i = j
            continue
        if ch == "'":
            if i + 1 < n and text[i + 1] == "\\":
                j = i + 1
                while j < n and text[j] != "\n":
                    if text[j] == "\\":
                        j += 2
                        continue
                    if text[j] == "'":
                        j += 1
                        break
                    j += 1
                blank(i, j, False)
                i = j
                continue
            if i + 2 < n and text[i + 2] == "'" and text[i + 1] != "\n":
                blank(i, i + 3, False)
                i += 3
                continue
        i += 1
    return "".join(no_comments), "".join(code_only)


def test_block_spans(lines: list[str]) -> list[bool]:
    """True for each line inside a `#[cfg(test)]` item, False elsewhere.

    `lines` must already have comments and literal contents blanked (see
    scan_rust). Tracks brace depth from the opening brace of the annotated
    item, so production code after a test module is still scanned. A
    `#[cfg(test)]` on a semicolon item (`mod tests;`) ends immediately.
    """
    inside = []
    depth = 0
    test_depth = None
    pending_test = False
    for line in lines:
        in_test = test_depth is not None or pending_test
        if "#[cfg(test)]" in line:
            pending_test = True
            in_test = True
        for ch in line:
            if ch == "{":
                depth += 1
                if pending_test:
                    test_depth = depth
                    pending_test = False
            elif ch == "}":
                depth -= 1
                if test_depth is not None and depth < test_depth:
                    test_depth = None
        if pending_test and ";" in line:
            pending_test = False
        inside.append(in_test)
    return inside


CONST_NUMERIC = (
    r"const (DEFAULT_[A-Z0-9_]+)\s*:\s*"
    r"(?:u8|u16|u32|u64|u128|usize|i8|i16|i32|i64|i128|isize|f32|f64)\s*=\s*[0-9]"
)
CONST_DURATION = (
    r"const (DEFAULT_[A-Z0-9_]+)\s*:\s*Duration\s*=\s*"
    r"Duration::from_[a-z0-9_]+\s*\(\s*[0-9]"
)


def main() -> int:
    hits = []
    for base in CRITICAL:
        for path in sorted((ROOT / base).rglob("*.rs")):
            rel = path.relative_to(ROOT).as_posix()
            text = path.read_text(errors="replace")
            no_comments, code_only = scan_rust(text)
            lines = no_comments.splitlines()
            in_test = test_block_spans(code_only.splitlines())
            for n, code in enumerate(lines, 1):
                if in_test[n - 1]:
                    continue
                if rel not in PORT_OK and re.search(r"\b18789\b", code):
                    hits.append(f"{rel}:{n}: serve-port literal; use defaults registry (server.port)")
                if re.search(r'limit_or_env\("[^"]+",\s*[^,]+,\s*[0-9]', code):
                    hits.append(f"{rel}:{n}: limit_or_env numeric fallback; pass a named constant tied to the registry")
                m = re.search(CONST_NUMERIC, code) or re.search(CONST_DURATION, code)
                if m and m.group(1) not in ALLOWLIST and "defaults.rs" not in rel:
                    hits.append(
                        f"{rel}:{n}: new numeric {m.group(1)}; register it in "
                        "crates/pantheon-api/src/defaults.rs or allowlist with a reason"
                    )
    if hits:
        print("check-defaults: magic literals in critical paths:")
        print("\n".join(hits))
        return 1
    print("check-defaults: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
