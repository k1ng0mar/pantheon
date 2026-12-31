#!/usr/bin/env node
// cf-ops runner: run `cf` CLI operations for Pantheon.
//
// Speaks Pantheon's tool-plugin JSON protocol over stdio:
//   stdin  -> {"call_id": "...", "tool": "...", "args": {...}}
//   stdout -> {"call_id": "...", "result": ...}
//          or {"call_id": "...", "error": {"code": "...", "cause": "..."}}
//
// Tools: cf_read, cf_write, cf_destroy. All three run the same binary.
// The HOST enforces the tier (dynamic capability classification parks
// mutating calls for approval); this runner is the second wall: each
// tool name is a ceiling, so cf_read rejects anything that does not
// classify Read and cf_write rejects Destroy, whatever the caller
// claimed. Classification mirrors the host classifier (strictest verb
// wins, unknown fails closed to Destroy).
//
// The token never appears here: cf resolves CLOUDFLARE_API_TOKEN from its
// own environment, which the host passes to this runner only when the
// manifest declares it in env_vars AND the operator lists it in
// [secrets].plugin_env_allowlist. Without both, the runner starts with no
// token and authenticated calls fail with cf's own auth error. This runner
// neither reads nor forwards secrets.

import { spawn } from "node:child_process";

const MAX_OUTPUT = 512 * 1024; // cap like the builtin shell tool
const TIMEOUT_MS = 120_000;

function respond(line) {
  process.stdout.write(JSON.stringify(line) + "\n");
}

function fail(callId, code, cause) {
  respond({ call_id: callId, error: { code, cause } });
}

// Reject anything that is not a plain argv token. cf takes real argv, so
// there is never a reason for a token to carry shell syntax.
function badToken(tok) {
  return typeof tok !== "string" || tok === "" || /[\0\r\n]/.test(tok);
}


// Verb tables mirroring the host classifier. Keep in sync: a verb the
// host calls Write/Destroy must not read as Read here.
const READ_VERBS = new Set("list get show describe search status whoami view scan scan-list scan-review preview check info events logs tail metrics analytics validate verify test help complete version".split(" "));
const WRITE_VERBS = new Set("create update put patch add set import enable disable attach detach rename copy migrate init deploy upload download purge rotate activate deactivate pause resume trigger run start stop restart register bind link invite complete-upload push rollback login new edit dev scan-trigger generate fork clone sync unlock lock restore recover".split(" "));
const DESTROY_VERBS = new Set("delete destroy remove drop purge-all reset logout revoke deprovision cancel wipe".split(" "));
const DESTROY_PRODUCTS = new Set("dns registrar zones zone firewall waf rulesets rate-limits ruleset access gateway warp identity zero-trust teams tokens token secrets certificates ssl mtls billing subscriptions members".split(" "));
const FLAG_VALUE = new Set(["--profile", "-z", "--zone", "-m", "--mode", "--persist-to", "--env"]);

// 0 = Read, 1 = Write, 2 = Destroy. Unknown shapes are Destroy.
function classify(args) {
  const path = [];
  let skip = false;
  for (const tok of args) {
    if (skip) { skip = false; continue; }
    if (FLAG_VALUE.has(tok)) { skip = true; continue; }
    if (tok.startsWith("-")) continue;
    path.push(tok);
  }
  if (path.length === 0) return 0;
  const lower = path.map((w) => w.toLowerCase());
  // Meta commands are checked on the RAW tokens directly after `cf`: an
  // unknown value-taking global flag (e.g. `--config help`) consumes the meta
  // word, so `cf --config help dns records delete` must not read as Read.
  const raw = args.map((w) => w.toLowerCase());
  if (raw[0] === "help" || raw[0] === "complete" ||
      (raw[0] === "cli" && raw[1] === "search")) return 0;
  let op = null;
  for (const w of lower) {
    if (/[/.=:]/ .test(w)) continue;
    const c = READ_VERBS.has(w) ? 0 : WRITE_VERBS.has(w) ? 1 : DESTROY_VERBS.has(w) ? 2 : null;
    if (c !== null) op = op === null ? c : Math.max(op, c);
  }
  let cls = op === null ? 2 : op;
  if (lower.some((w) => DESTROY_PRODUCTS.has(w))) {
    if (cls !== 0) cls = 2;
  } else if (cls === 0 && lower.some((w) => ["init", "deploy", "migrate"].includes(w))) {
    cls = 1;
  }
  return cls;
}

const TIER_CEILING = { cf_read: 0, cf_write: 1, cf_destroy: 2 };
const TIER_NAME = ["read", "write", "destroy"];

async function runCf(callId, tool, args) {
  if (!Array.isArray(args) || args.length === 0 || args.some(badToken)) {
    fail(callId, "CF_OPS_BAD_ARGS", "args must be a non-empty array of plain strings");
    return;
  }
  const cls = classify(args);
  if (cls > TIER_CEILING[tool]) {
    fail(callId, "CF_OPS_TIER",
      `${tool} refuses ${TIER_NAME[cls]}-class argv; use cf_${TIER_NAME[cls]} so the call parks for the matching approval`);
    return;
  }
  const child = spawn("cf", args, {
    stdio: ["ignore", "pipe", "pipe"],
    env: process.env,
  });
  let out = "";
  let err = "";
  let capped = false;
  child.stdout.on("data", (d) => {
    if (out.length < MAX_OUTPUT) out += d;
    else capped = true;
  });
  child.stderr.on("data", (d) => {
    if (err.length < MAX_OUTPUT) err += d;
  });
  const timer = setTimeout(() => child.kill("SIGTERM"), TIMEOUT_MS);
  const code = await new Promise((resolve) => {
    child.on("close", resolve);
    child.on("error", (e) => {
      fail(callId, "CF_OPS_SPAWN", `cf spawn failed: ${e.message}`);
      resolve(null);
    });
  });
  clearTimeout(timer);
  if (code === null) return; // spawn error already answered
  const suffix = capped ? "\n[cf-ops: output capped]" : "";
  if (code !== 0) {
    const cause = (err.trim() || out.trim() || `cf exited ${code}`).slice(0, 2000);
    // cf's own structured error text is the useful part; pass it through.
    fail(callId, "CF_OPS_EXIT", cause + suffix);
    return;
  }
  let result = out + suffix;
  // cf prints JSON by default; parse-validate so malformed output surfaces
  // as an error instead of a mystery downstream.
  try {
    result = JSON.parse(out);
  } catch {
    // Non-JSON output (help text, prompts) passes through as text.
  }
  respond({ call_id: callId, result });
}

let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buf += chunk;
  let idx;
  while ((idx = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, idx).trim();
    buf = buf.slice(idx + 1);
    if (!line) continue;
    let req;
    try {
      req = JSON.parse(line);
    } catch (e) {
      fail("unknown", "CF_OPS_BAD_FRAME", `unparsable request line: ${e.message}`);
      continue;
    }
    const callId = typeof req.call_id === "string" ? req.call_id : "unknown";
    const tool = req.tool;
    const args = req.args && req.args.args;
    if (tool !== "cf_read" && tool !== "cf_write" && tool !== "cf_destroy") {
      fail(callId, "CF_OPS_UNKNOWN_TOOL", `unknown tool ${tool}`);
      continue;
    }
    runCf(callId, tool, args);
  }
});
process.stdin.on("end", () => {});
