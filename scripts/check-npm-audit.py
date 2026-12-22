#!/usr/bin/env python3
"""npm advisory gate for every lockfile in the tree.

Fails on any high/critical advisory except the named exceptions below.
Each exception names one GHSA id, why the fix cannot land yet, and a
review date; after that date the exception stops applying and the gate
fails until the bump lands or the exception is renewed with a new date.
New advisories are never covered by an old exception.
"""

import datetime
import json
import subprocess
import sys

LOCKFILE_DIRS = [
    "desktop",
    "desktop/mobile",
    "desktop/relay",
    "desktop/website",
    "crates/pantheon-exec/bundled-skills/app-designer",
    "crates/pantheon-exec/bundled-skills/web-designer",
]

# (dir, GHSA id) -> (review-by date, why)
# Mobile entries are Expo-toolchain transitives (@expo/cli, metro,
# @expo/fingerprint). The Expo app is not the intended mobile app
# (Flutter is), so these majors ride the Expo upgrade / Expo-to-Flutter
# merge instead of forced overrides that break the Expo CLI. They only
# matter while the Expo tree is kept and built.
EXCEPTIONS = {
    ("desktop/mobile", "GHSA-rwwr-mcmf-whxp"): (
        "2027-02-28",
        "plist 3.1.1 via simple-plist 1.3.1 (xcode, an Expo config plugin); "
        "fix is plist 5.0.1, simple-plist pins ^3",
    ),
    ("desktop/mobile", "GHSA-c6wh-w8c3-cv3g"): (
        "2027-02-28",
        "glob 13.0.7; fix is glob 14.0.6, Expo pins ^13",
    ),
    ("desktop/mobile", "GHSA-qxr8-q827-836c"): (
        "2027-02-28",
        "glob 13.0.7; fix is glob 14.0.6, Expo pins ^13",
    ),
    ("desktop/mobile", "GHSA-c859-jr93-m5j4"): (
        "2027-02-28",
        "minimatch 10.2.6; fix is minimatch 11, Expo pins ^10",
    ),
    ("desktop/mobile", "GHSA-g3hv-75wg-m249"): (
        "2027-02-28",
        "minimatch 10.2.6; fix is minimatch 11, Expo pins ^10",
    ),
    ("desktop/mobile", "GHSA-mrhx-c7xc-m3w5"): (
        "2027-02-28",
        "zod 3.25.76; fix is zod 4.6.6, @expo/cli pins ^3.25.76",
    ),
    ("desktop/website", "GHSA-2xp8-p559-r942"): (
        "2027-02-28",
        "css-what 7.0.0; fix is 8.1.0, svgo/css-select pin ^7",
    ),
    ("desktop/website", "GHSA-4x64-245j-54h4"): (
        "2027-02-28",
        "css-what 7.0.0; fix is 8.1.0, svgo/css-select pin ^7",
    ),
    ("desktop/website", "GHSA-9j36-46c5-8qff"): (
        "2027-02-28",
        "css-what 7.0.0; fix is 8.1.0, svgo/css-select pin ^7",
    ),
    ("desktop/website", "GHSA-42h4-gpjh-8xhf"): (
        "2027-02-28",
        "domutils 3.2.2 via astro 7.5.0 -> svgo 4.1.0 -> css-select 6.0.0 "
        "(pins ^3.2.2); no fix for domutils 3.x; fix is css-select 7 "
        "(domutils ^4.0.2 -> 4.1.0), svgo pins ^6; website build-time SVG "
        "optimization only, not runtime untrusted input",
    ),
    ("desktop/website", "GHSA-67qx-9g9r-35qr"): (
        "2027-02-28",
        "domutils 3.2.2 via astro 7.5.0 -> svgo 4.1.0 -> css-select 6.0.0 "
        "(pins ^3.2.2); no fix for domutils 3.x; fix is css-select 7 "
        "(domutils ^4.0.2 -> 4.1.0), svgo pins ^6; website build-time SVG "
        "optimization only, no feed parsing",
    ),
}


def advisories(directory):
    proc = subprocess.run(
        ["npm", "audit", "--json", "--prefix", directory],
        capture_output=True,
        text=True,
    )
    try:
        report = json.loads(proc.stdout)
    except json.JSONDecodeError:
        print(f"::error::npm audit produced no JSON for {directory}")
        print(proc.stdout[-2000:])
        print(proc.stderr[-2000:], file=sys.stderr)
        return None
    if not isinstance(report, dict) or report.get("error") or proc.returncode not in (0, 1):
        print(f"::error::npm audit failed for {directory} (exit {proc.returncode})")
        print(json.dumps(report.get("error", report) if isinstance(report, dict) else report)[:2000])
        print(proc.stderr[-2000:], file=sys.stderr)
        return None
    found = []
    for name, vuln in report.get("vulnerabilities", {}).items():
        for via in vuln.get("via", []):
            if not isinstance(via, dict):
                continue
            if via.get("severity") not in ("high", "critical"):
                continue
            ghsa = via.get("url", "").rstrip("/").rsplit("/", 1)[-1]
            found.append((name, via["severity"], ghsa, via.get("title", "")))
    return found


def main():
    today = datetime.date.today().isoformat()
    failed = False
    for directory in LOCKFILE_DIRS:
        found = advisories(directory)
        if found is None:
            failed = True
            continue
        for name, severity, ghsa, title in sorted(found):
            exception = EXCEPTIONS.get((directory, ghsa))
            if exception and today <= exception[0]:
                print(
                    f"excepted {directory} {name} {severity} {ghsa} "
                    f"(review by {exception[0]}: {exception[1]})"
                )
            elif exception:
                failed = True
                print(
                    f"::error::{directory} {name} {severity} {ghsa} "
                    f"exception expired {exception[0]} ({exception[1]}); "
                    "land the bump or renew with a new date"
                )
            else:
                failed = True
                print(
                    f"::error::{directory} {name} {severity} {ghsa} {title}"
                )
        if not found:
            print(f"clean {directory}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
