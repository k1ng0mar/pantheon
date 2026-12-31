#!/usr/bin/env python3
"""Shipwright run state: init, validate, verdict, selftest.

The model does the auditing and fixing. This script owns the part
that must not be vibes: whether the recorded evidence supports a
release. Stdlib only.

Exit codes: verdict GO 0, NO-GO 1, BLOCKED 2. validate 0 or 1.
Usage errors exit 3.
"""

import argparse
import datetime
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

SCHEMA = "shipwright/1"
DISCIPLINES = ("engineering", "design-qa", "copy")
PHASES = ("intake", "discover", "audit", "plan", "implement", "verify", "release", "closed")
SEVERITIES = ("P0", "P1", "P2", "P3")
PRIORITIES = ("now", "next", "later")
CONFIDENCE = ("CONFIRMED", "LIKELY", "LEAD")
FINDING_STATES = ("open", "candidate_fixed", "verified", "waived", "unverified", "superseded")
CHECK_PURPOSES = ("acceptance", "regression", "reproduction", "characterization", "investigation")
READINESS_PURPOSES = ("acceptance", "regression")
CHECK_STATUSES = ("not_run", "pass", "fail", "unverified", "waived")
DISCIPLINE_STATUSES = ("pending", "active", "done", "skipped", "waived", "not_applicable")
CRITERION_STATUSES = ("unmet", "met", "waived")
CLAIM_TYPES = ("feature", "integration", "statistic", "testimonial", "certification", "pricing", "guarantee", "other")
CLAIM_STATUSES = ("traced", "softened", "cut", "untraced")
ATTRIBUTION = ("high", "medium", "low")
CAUSAL = ("causal", "contributed", "correlated", "n/a")
EVIDENCE_KINDS = ("command", "screenshot", "trace", "document", "measurement")

SECRET_PATTERNS = [
    re.compile(r"\b(sk|pk)_(live|test)_[A-Za-z0-9]{8,}"),
    re.compile(r"\bsk-[A-Za-z0-9_-]{12,}"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{12,}"),
    re.compile(r"\bAKIA[0-9A-Z]{12,}"),
    re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}"),
    re.compile(r"(?i)\bBearer\s+[A-Za-z0-9._-]{12,}"),
    re.compile(r"(?i)\b(password|passwd|secret|token|api[_-]?key)\s*[:=]\s*\S+"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
]


def mask(text):
    out = str(text)
    for pat in SECRET_PATTERNS:
        out = pat.sub(lambda m: m.group(0)[:8] + "...[masked]", out)
    return out


def load_json(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def git_head(cwd):
    try:
        r = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=cwd, capture_output=True, text=True, timeout=10
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return r.stdout.strip() or None if r.returncode == 0 else None


def git_dirty(cwd):
    try:
        r = subprocess.run(
            ["git", "status", "--porcelain"], cwd=cwd, capture_output=True, text=True, timeout=10
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    return bool(r.stdout.strip()) if r.returncode == 0 else None


# ---------------------------------------------------------------- init

def cmd_init(args):
    run_dir = Path(args.run_dir)
    brief = Path(args.brief)
    if not brief.is_file():
        print(f"init: brief not found: {brief}", file=sys.stderr)
        return 3
    state_path = run_dir / "state.json"
    if state_path.exists() and not args.force:
        print(f"init: {state_path} already exists (use --force to replace)", file=sys.stderr)
        return 3
    brief_text = brief.read_text(encoding="utf-8", errors="replace")
    criteria = []
    for line in brief_text.splitlines():
        m = re.match(r"\s*[-*]\s*\[[ xX]\]\s+(.+)", line)
        if m:
            criteria.append({
                "id": f"AC-{len(criteria) + 1}",
                "text": m.group(1).strip(),
                "critical": True,
                "status": "unmet",
                "evidence": [],
            })
    if not criteria:
        criteria.append({
            "id": "AC-1",
            "text": "Replace with a falsifiable acceptance criterion from the brief",
            "critical": True,
            "status": "unmet",
            "evidence": [],
        })
    title = next(
        (ln.lstrip("# ").strip() for ln in brief_text.splitlines() if ln.startswith("#")),
        brief.stem,
    )
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "evidence").mkdir(exist_ok=True)
    state = {
        "schema": SCHEMA,
        "run_id": uuid.uuid4().hex[:12],
        "created_at": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "phase": "intake",
        "project": {
            "name": title,
            "head": git_head(Path.cwd()),
            "dirty": git_dirty(Path.cwd()),
        },
        "brief": {
            "path": str(brief),
            "sha256": hashlib.sha256(brief_text.encode()).hexdigest(),
        },
        "acceptance_criteria": criteria,
        "disciplines": [
            {"name": name, "status": "pending"} for name in DISCIPLINES
        ],
        "checks": [],
        "evidence": [],
    }
    state_path.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    for name, payload in (
        ("findings.json", {"schema": SCHEMA, "findings": []}),
        ("claims-register.json", {"schema": SCHEMA, "claims": []}),
    ):
        p = run_dir / name
        if not p.exists() or args.force:
            p.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    print(f"run {state['run_id']} created at {run_dir}")
    print(f"head: {state['project']['head'] or 'unknown (not a git checkout?)'}")
    print(f"acceptance criteria: {len(criteria)} (all critical until triaged)")
    print("next: discover, then register the check program before investigating")
    return 0


# ---------------------------------------------------------------- validate

def _check_enum(errors, where, value, allowed):
    if value not in allowed:
        errors.append(f"{where}: {value!r} is not one of {', '.join(allowed)}")


def _check_waiver(errors, where, entry):
    waiver = entry.get("waiver") or {}
    if not str(waiver.get("approver", "")).strip():
        errors.append(f"{where}: waived without a named approver")
    if not str(waiver.get("reason", "")).strip():
        errors.append(f"{where}: waived without a reason")


def _ids(errors, where, entries, prefix):
    seen = set()
    for entry in entries:
        eid = entry.get("id", "")
        if not re.fullmatch(rf"{prefix}-\d+", str(eid)):
            errors.append(f"{where}: id {eid!r} must look like {prefix}-<number>")
        if eid in seen:
            errors.append(f"{where}: duplicate id {eid}")
        seen.add(eid)
    return seen


def validate_registers(state, findings_doc, claims_doc):
    errors = []
    if state.get("schema") != SCHEMA:
        errors.append(f"state.json: schema must be {SCHEMA!r}")
    _check_enum(errors, "state.phase", state.get("phase"), PHASES)

    evidence = state.get("evidence", [])
    evidence_ids = _ids(errors, "evidence", evidence, "EV")
    for ev in evidence:
        _check_enum(errors, f"{ev.get('id')}.kind", ev.get("kind"), EVIDENCE_KINDS)
        if ev.get("kind") == "command" and not isinstance(ev.get("exit_code"), int):
            errors.append(f"{ev.get('id')}: command evidence needs an integer exit_code")
        if not str(ev.get("summary", "")).strip():
            errors.append(f"{ev.get('id')}: evidence needs a summary")

    criteria = state.get("acceptance_criteria", [])
    criterion_ids = _ids(errors, "acceptance_criteria", criteria, "AC")
    if not criteria:
        errors.append("acceptance_criteria: at least one criterion is required")
    for ac in criteria:
        _check_enum(errors, f"{ac.get('id')}.status", ac.get("status"), CRITERION_STATUSES)
        for ref in ac.get("evidence", []):
            if ref not in evidence_ids:
                errors.append(f"{ac.get('id')}: evidence ref {ref} does not exist")
        if ac.get("status") == "waived":
            _check_waiver(errors, ac.get("id"), ac)

    disciplines = state.get("disciplines", [])
    names = [d.get("name") for d in disciplines]
    for name in DISCIPLINES:
        if name not in names:
            errors.append(f"disciplines: {name} is missing from the register")
    for d in disciplines:
        _check_enum(errors, f"discipline {d.get('name')}.status", d.get("status"), DISCIPLINE_STATUSES)
        if d.get("status") == "waived":
            _check_waiver(errors, f"discipline {d.get('name')}", d)
        if d.get("status") == "not_applicable" and not str(d.get("skip_reason", "")).strip():
            errors.append(f"discipline {d.get('name')}: not_applicable needs a skip_reason")

    checks = state.get("checks", [])
    _ids(errors, "checks", checks, "CHK")
    for chk in checks:
        cid = chk.get("id")
        _check_enum(errors, f"{cid}.discipline", chk.get("discipline"), DISCIPLINES)
        _check_enum(errors, f"{cid}.purpose", chk.get("purpose"), CHECK_PURPOSES)
        _check_enum(errors, f"{cid}.status", chk.get("status"), CHECK_STATUSES)
        if chk.get("mandatory") and chk.get("purpose") not in READINESS_PURPOSES:
            errors.append(
                f"{cid}: mandatory checks must be acceptance or regression, "
                f"got {chk.get('purpose')!r}"
            )
        for ref in chk.get("evidence", []):
            if ref not in evidence_ids:
                errors.append(f"{cid}: evidence ref {ref} does not exist")
        if chk.get("status") in ("pass", "fail") and not chk.get("evidence"):
            errors.append(f"{cid}: status {chk.get('status')} with no evidence recorded")
        if chk.get("status") == "waived":
            _check_waiver(errors, cid, chk)

    if findings_doc.get("schema") != SCHEMA:
        errors.append(f"findings.json: schema must be {SCHEMA!r}")
    findings = findings_doc.get("findings", [])
    _ids(errors, "findings", findings, "F")
    for f in findings:
        fid = f.get("id")
        _check_enum(errors, f"{fid}.discipline", f.get("discipline"), DISCIPLINES)
        _check_enum(errors, f"{fid}.severity", f.get("severity"), SEVERITIES)
        _check_enum(errors, f"{fid}.priority", f.get("priority"), PRIORITIES)
        _check_enum(errors, f"{fid}.confidence", f.get("confidence"), CONFIDENCE)
        _check_enum(errors, f"{fid}.state", f.get("state"), FINDING_STATES)
        if not str(f.get("title", "")).strip():
            errors.append(f"{fid}: finding needs a title")
        if not str(f.get("location", "")).strip():
            errors.append(f"{fid}: finding needs a location")
        for ref in f.get("evidence", []):
            if ref not in evidence_ids:
                errors.append(f"{fid}: evidence ref {ref} does not exist")
        if f.get("confidence") == "CONFIRMED" and not f.get("evidence"):
            errors.append(f"{fid}: CONFIRMED finding with no evidence")
        if f.get("confidence") == "LEAD" and f.get("severity") in ("P0", "P1"):
            errors.append(f"{fid}: a LEAD cannot carry {f.get('severity')}; confirm it or lower it")
        admission = f.get("admission") or {}
        target = admission.get("target")
        necessity = admission.get("necessity") or {}
        if target:
            if target not in criterion_ids:
                errors.append(f"{fid}: admission target {target} is not an acceptance criterion")
        elif necessity:
            for field in ("actor", "reachable_path", "harm"):
                if not str(necessity.get(field, "")).strip():
                    errors.append(f"{fid}: necessity record missing {field}")
        elif f.get("confidence") != "LEAD":
            errors.append(f"{fid}: admitted finding needs an admission target or necessity record")
        if f.get("state") == "waived":
            _check_waiver(errors, fid, f)

    if claims_doc.get("schema") != SCHEMA:
        errors.append(f"claims-register.json: schema must be {SCHEMA!r}")
    claims = claims_doc.get("claims", [])
    _ids(errors, "claims", claims, "CLM")
    for c in claims:
        cid = c.get("id")
        _check_enum(errors, f"{cid}.type", c.get("type"), CLAIM_TYPES)
        _check_enum(errors, f"{cid}.status", c.get("status"), CLAIM_STATUSES)
        if c.get("attribution_confidence") is not None:
            _check_enum(errors, f"{cid}.attribution_confidence",
                        c.get("attribution_confidence"), ATTRIBUTION)
        if c.get("causal") is not None:
            _check_enum(errors, f"{cid}.causal", c.get("causal"), CAUSAL)
        if not str(c.get("claim", "")).strip():
            errors.append(f"{cid}: claim text is empty")
        if not str(c.get("surface", "")).strip():
            errors.append(f"{cid}: claim needs a surface")
        if c.get("status") == "traced":
            if not str(c.get("evidence_ref", "")).strip():
                errors.append(f"{cid}: traced claim with no evidence_ref")
            if not str(c.get("source", "")).strip():
                errors.append(f"{cid}: traced claim with no source")
    return errors


def load_run(run_dir):
    run_dir = Path(run_dir)
    docs = {}
    errors = []
    for key, name in (("state", "state.json"), ("findings", "findings.json"),
                      ("claims", "claims-register.json")):
        path = run_dir / name
        if not path.is_file():
            errors.append(f"{name}: missing from {run_dir}")
            docs[key] = {}
            continue
        try:
            docs[key] = load_json(path)
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"{name}: unreadable ({exc})")
            docs[key] = {}
    return docs, errors


def cmd_validate(args):
    docs, errors = load_run(args.run_dir)
    if not errors:
        errors = validate_registers(docs["state"], docs["findings"], docs["claims"])
    if errors:
        print(f"invalid: {len(errors)} problem(s)")
        for e in errors:
            print(f"  - {mask(e)}")
        return 1
    state = docs["state"]
    print(
        "valid: "
        f"{len(state.get('acceptance_criteria', []))} criteria, "
        f"{len(state.get('checks', []))} checks, "
        f"{len(docs['findings'].get('findings', []))} findings, "
        f"{len(docs['claims'].get('claims', []))} claims, "
        f"{len(state.get('evidence', []))} evidence records"
    )
    return 0


# ---------------------------------------------------------------- verdict

def compute_verdict(state, findings_doc, claims_doc, head):
    blocked, no_go, notes = [], [], []
    evidence_by_id = {ev.get("id"): ev for ev in state.get("evidence", [])}

    def stale(entry, label):
        """True when recorded evidence names a different commit than head."""
        if not head:
            return False
        recorded = entry.get("head")
        if recorded and recorded != head:
            blocked.append(f"{label}: evidence recorded against {recorded[:12]}, judging {head[:12]}")
            return True
        for ref in entry.get("evidence", []):
            ev_head = (evidence_by_id.get(ref) or {}).get("head")
            if not ev_head:
                blocked.append(f"{label}: evidence {ref} records no commit; cannot prove it is current")
                return True
            if ev_head != head:
                blocked.append(f"{label}: evidence {ref} recorded against {ev_head[:12]}, judging {head[:12]}")
                return True
        return False

    for d in state.get("disciplines", []):
        status = d.get("status")
        if status in ("pending", "active"):
            blocked.append(f"discipline {d.get('name')}: still {status}")
        elif status == "skipped":
            blocked.append(f"discipline {d.get('name')}: skipped with no waiver")

    for chk in state.get("checks", []):
        if not chk.get("mandatory"):
            continue
        cid, status = chk.get("id"), chk.get("status")
        if status in ("not_run", "unverified"):
            blocked.append(f"{cid} ({mask(chk.get('title', ''))}): mandatory check is {status}")
        elif status == "fail":
            no_go.append(f"{cid} ({mask(chk.get('title', ''))}): mandatory check failed")
        elif status == "pass":
            stale(chk, cid)

    for ac in state.get("acceptance_criteria", []):
        if not ac.get("critical"):
            continue
        if ac.get("status") == "unmet":
            no_go.append(f"{ac.get('id')} ({mask(ac.get('text', ''))}): critical criterion unmet")
        elif ac.get("status") == "met":
            if not ac.get("evidence"):
                blocked.append(f"{ac.get('id')}: critical criterion marked met with no evidence")
            else:
                stale(ac, ac.get("id"))

    for f in findings_doc.get("findings", []):
        if f.get("state") in ("open", "candidate_fixed", "unverified") \
                and f.get("severity") in ("P0", "P1") \
                and f.get("confidence") in ("CONFIRMED", "LIKELY"):
            no_go.append(
                f"{f.get('id')} [{f.get('severity')}/{f.get('confidence')}] "
                f"{mask(f.get('title', ''))} ({mask(f.get('location', ''))}) is {f.get('state')}"
            )

    for c in claims_doc.get("claims", []):
        if c.get("status") == "untraced":
            blocked.append(
                f"{c.get('id')}: untraced claim on {mask(c.get('surface', ''))}: "
                f"\"{mask(c.get('claim', ''))}\""
            )

    if not head:
        notes.append("no HEAD available; evidence currency was not checked")
    if blocked:
        return "BLOCKED", blocked, no_go, notes
    if no_go:
        return "NO-GO", blocked, no_go, notes
    return "GO", blocked, no_go, notes


def cmd_verdict(args):
    docs, errors = load_run(args.run_dir)
    if not errors:
        errors = validate_registers(docs["state"], docs["findings"], docs["claims"])
    if errors:
        print("BLOCKED")
        print("registers fail validation:")
        for e in errors:
            print(f"  - {mask(e)}")
        return 2
    state = docs["state"]
    head = args.head or git_head(Path.cwd()) or (state.get("project") or {}).get("head")
    verdict, blocked, no_go, notes = compute_verdict(
        state, docs["findings"], docs["claims"], head)
    print(verdict)
    if head:
        print(f"judging HEAD {head[:12]}")
    for label, items in (("blocked by", blocked), ("no-go because", no_go)):
        if items:
            print(f"{label}:")
            for item in items:
                print(f"  - {item}")
    for note in notes:
        print(f"note: {note}")
    if verdict == "GO":
        print("evidence supports a release candidate. Deployment still needs its own approval.")
    return {"GO": 0, "NO-GO": 1, "BLOCKED": 2}[verdict]


# ---------------------------------------------------------------- selftest

def _fixture(head="a" * 40):
    state = {
        "schema": SCHEMA,
        "run_id": "selftest",
        "phase": "verify",
        "project": {"name": "fixture", "head": head, "dirty": False},
        "acceptance_criteria": [{
            "id": "AC-1", "text": "checkout completes", "critical": True,
            "status": "met", "evidence": ["EV-1"],
        }],
        "disciplines": [{"name": n, "status": "done"} for n in DISCIPLINES],
        "checks": [{
            "id": "CHK-1", "discipline": "engineering", "title": "checkout journey",
            "purpose": "acceptance", "mandatory": True, "status": "pass",
            "evidence": ["EV-1"], "head": head,
        }],
        "evidence": [{
            "id": "EV-1", "kind": "command", "summary": "e2e checkout passed",
            "command": "make e2e", "exit_code": 0, "head": head,
        }],
    }
    findings = {"schema": SCHEMA, "findings": []}
    claims = {"schema": SCHEMA, "claims": [{
        "id": "CLM-1", "claim": "Exports to CSV", "surface": "homepage",
        "type": "feature", "status": "traced",
        "evidence_ref": "src/export.rs", "source": "codebase",
    }]}
    return state, findings, claims


def cmd_selftest(_args):
    head = "a" * 40
    cases = []

    def case(name, mutate, want):
        state, findings, claims = _fixture(head)
        mutate(state, findings, claims)
        errors = validate_registers(state, findings, claims)
        if errors:
            cases.append((name, f"INVALID ({errors[0]})", want))
            return
        got, blocked, no_go, _ = compute_verdict(state, findings, claims, head)
        cases.append((name, got, want, blocked + no_go))

    case("clean run is GO", lambda s, f, c: None, "GO")
    case("open P1 is NO-GO", lambda s, f, c: f["findings"].append({
        "id": "F-1", "discipline": "engineering", "severity": "P1",
        "priority": "now", "confidence": "CONFIRMED", "title": "IDOR on orders",
        "location": "api/orders.rs:41", "evidence": ["EV-1"],
        "admission": {"necessity": {"actor": "any account", "reachable_path": "GET /orders/:id",
                                     "harm": "reads other customers' orders"}},
        "state": "open",
    }), "NO-GO")
    case("unverified mandatory check is BLOCKED",
         lambda s, f, c: s["checks"][0].update(status="unverified", evidence=[]), "BLOCKED")
    case("untraced claim is BLOCKED",
         lambda s, f, c: c["claims"][0].update(status="untraced", evidence_ref="", source=""),
         "BLOCKED")
    case("stale evidence is BLOCKED",
         lambda s, f, c: s["evidence"][0].update(head="b" * 40), "BLOCKED")
    case("evidence with no recorded commit is BLOCKED",
         lambda s, f, c: s["evidence"][0].pop("head"), "BLOCKED")
    case("skipped discipline without waiver is BLOCKED",
         lambda s, f, c: s["disciplines"][2].update(status="skipped"), "BLOCKED")
    case("waived discipline with approver can still GO",
         lambda s, f, c: s["disciplines"][2].update(
             status="waived",
             waiver={"approver": "Umar", "reason": "internal tool, no public copy"}), "GO")
    case("failed mandatory check is NO-GO",
         lambda s, f, c: s["checks"][0].update(status="fail"), "NO-GO")
    case("unmet critical criterion is NO-GO",
         lambda s, f, c: s["acceptance_criteria"][0].update(status="unmet", evidence=[]), "NO-GO")

    failures = 0
    for entry in cases:
        name, got, want = entry[0], entry[1], entry[2]
        ok = got == want
        failures += 0 if ok else 1
        print(f"{'pass' if ok else 'FAIL'}  {name}: got {got}, want {want}")
        if not ok and len(entry) > 3:
            for reason in entry[3]:
                print(f"        {reason}")

    # Round-trip through disk: init, validate, verdict on a fresh run.
    with tempfile.TemporaryDirectory() as tmp:
        brief = Path(tmp) / "brief.md"
        brief.write_text("# Fixture\n\n- [ ] checkout completes\n", encoding="utf-8")
        run_dir = Path(tmp) / "run"
        rc_init = cmd_init(argparse.Namespace(run_dir=str(run_dir), brief=str(brief), force=False))
        rc_validate = cmd_validate(argparse.Namespace(run_dir=str(run_dir)))
        rc_verdict = cmd_verdict(argparse.Namespace(run_dir=str(run_dir), head=head))
        ok = (rc_init, rc_validate, rc_verdict) == (0, 0, 2)
        failures += 0 if ok else 1
        print(f"{'pass' if ok else 'FAIL'}  fresh run validates and verdicts BLOCKED "
              f"(init {rc_init}, validate {rc_validate}, verdict {rc_verdict})")

    print(f"selftest: {len(cases) + 1 - failures}/{len(cases) + 1} passed")
    return 1 if failures else 0


def main(argv=None):
    class Parser(argparse.ArgumentParser):
        def error(self, message):
            self.print_usage(sys.stderr)
            print(f"shipwright: error: {message}", file=sys.stderr)
            sys.exit(3)

    parser = Parser(prog="shipwright", description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("init", help="create a run directory from a brief")
    p.add_argument("run_dir")
    p.add_argument("--brief", required=True)
    p.add_argument("--force", action="store_true")
    p.set_defaults(fn=cmd_init)
    p = sub.add_parser("validate", help="schema-check the registers")
    p.add_argument("run_dir")
    p.set_defaults(fn=cmd_validate)
    p = sub.add_parser("verdict", help="compute GO / NO-GO / BLOCKED from the registers")
    p.add_argument("run_dir")
    p.add_argument("--head", help="commit being judged (default: git HEAD, else recorded head)")
    p.set_defaults(fn=cmd_verdict)
    p = sub.add_parser("selftest", help="run fixture cases for every verdict")
    p.set_defaults(fn=cmd_selftest)
    args = parser.parse_args(argv)
    return args.fn(args)


if __name__ == "__main__":
    sys.exit(main())
