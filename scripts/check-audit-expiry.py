#!/usr/bin/env python3
"""Fail once the .cargo/audit.toml exception window has passed.

The ignore list is read with tomllib so comments mentioning RUSTSEC ids do not
count as live exceptions. The review date lives here and in .cargo/audit.toml's
header; renew both together.
"""
import datetime
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REVIEW_BY = datetime.date(2027, 3, 31)


def main() -> int:
    today = datetime.datetime.now(datetime.timezone.utc).date()
    cfg = tomllib.loads((ROOT / ".cargo" / "audit.toml").read_text())
    ignore = cfg.get("advisories", {}).get("ignore", [])
    if today >= REVIEW_BY and ignore:
        print(
            f"::error::.cargo/audit.toml exceptions expired {REVIEW_BY.isoformat()} "
            f"({len(ignore)} still ignored); land the parent upgrades named in that file "
            "(and review the rest) or renew each exception with a new date"
        )
        return 1
    if ignore:
        print(
            f"cargo-audit exceptions within their window until {REVIEW_BY.isoformat()} "
            f"(today: {today.isoformat()}, {len(ignore)} ignored)"
        )
    else:
        print("cargo-audit exceptions: none")
    return 0


if __name__ == "__main__":
    sys.exit(main())
