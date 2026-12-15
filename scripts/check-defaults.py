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


def main() -> int:
    hits = []
    for base in CRITICAL:
        for path in sorted((ROOT / base).rglob("*.rs")):
            rel = path.relative_to(ROOT).as_posix()
            text = path.read_text(errors="replace")
            in_test = False
            for n, line in enumerate(text.splitlines(), 1):
                if "#[cfg(test)]" in line:
                    in_test = True
                code = line.split("//")[0]
                if not in_test and rel not in PORT_OK and re.search(r"\b18789\b", code):
                    hits.append(f"{rel}:{n}: serve-port literal; use defaults registry (server.port)")
                if not in_test and re.search(r'limit_or_env\("[^"]+",\s*[^,]+,\s*[0-9]', code):
                    hits.append(f"{rel}:{n}: limit_or_env numeric fallback; pass a named constant tied to the registry")
                m = re.search(r"const (DEFAULT_[A-Z0-9_]+)\s*:\s*(?:u8|u16|u32|u64|usize|i32|i64)\s*=\s*[0-9]", code)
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
