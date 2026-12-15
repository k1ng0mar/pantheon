---
name: cloudflare
description: "Operate Cloudflare infrastructure through the cf CLI: inspect zones, DNS, Workers, KV, R2, WAF, and access policy; plan changes and apply them through the approval flow. Trigger when the user mentions Cloudflare, a zone, DNS records, Workers, wrangler, or asks what Cloudflare resources they have."
origin: bundled
prerequisites: ["the cf CLI on PATH", "CLOUDFLARE_API_TOKEN resolved through the secrets broker", "the cf-ops plugin enabled"]
---

# Cloudflare

Pantheon drives Cloudflare through Cloudflare's own `cf` CLI. It covers the
whole Cloudflare API (over 3,000 operations), outputs JSON by default, and
ships a command-discovery search so exact syntax is never guessed.

## What each interface is for

| Interface | Use it for | Do not use it for |
|---|---|---|
| `cf` | Everything: zones, DNS, Workers, KV, R2, WAF, access, certs, billing | Nothing; if a command is missing use `cf cli search` |
| `cf cli search "<words>"` | Finding the right operation when unsure of the command | Running anything; it only returns matches |
| `wrangler` | Only inside a Worker project whose build still needs esbuild or Rust/Python Workers; `cf` delegates to it internally | General Cloudflare operations; `cf` supersedes it |
| remote MCP servers | `cloudflare-docs` (public, no auth) for live documentation lookups | Account operations; the OAuth servers need a browser flow Pantheon does not perform |

## Command discovery, never guessing

Before running a `cf` command you have not seen verified, search for it:

```sh
cf cli search "point a subdomain at a server"
cf cli search "list dns records"
```

The result names exact operations (`cf dns records create`,
`cf dns records list`). Read one command's flags with `cf <command> --help`
before running it. If search returns nothing, say so; do not invent a
command shape.

## The workflow: observe, plan, approve, apply, verify

1. **Observe.** Read the current state before changing anything.
   `cf dns records list` for the zone, `cf workers list`, `cf zones list`.
   Never write a record you have not seen the current value of.
2. **Plan.** State the exact change: which record, which type, which
   content, which zone. The user reads this in the approval prompt.
3. **Approval.** Pantheon's policy classifies every `cf` call:
   - reads (list, get, describe, search, whoami) run without approval
   - create/update operations park the run for a human (`cloudflare.write`)
   - deletes and anything touching DNS on a proxied zone, nameservers,
     WAF/firewall, Access policy, tokens or certificates parks for a human
     (`cloudflare.destroy`)
   The approval prompt shows the exact command. Grant or deny it there.
4. **Apply.** Run the command. It goes through the same shell sandbox as
   every other tool call.
5. **Verify.** Re-read the state you changed
   (`cf dns records list` again) and compare against what you planned.
   Report the observed result, not the expected one.

## Worked examples

"Point api.example.com at my new server 1.2.3.4":

```sh
cf dns records list --zone example.com        # observe: does api exist?
cf dns records create --zone example.com ...  # approval parks here
cf dns records list --zone example.com        # verify the record content
```

Use `cf cli search "create dns record"` first if the flags are unknown.
The record type for a bare IPv4 target is A; for a CNAME target check the
existing records first.

"Deploy this Worker":

```sh
cf deploy          # in the Worker's project directory
```

"What Cloudflare resources do I have?":

```sh
cf auth whoami     # account, token validity
cf zones list      # zones
cf workers list
cf r2 buckets list
cf kv namespaces list
```

## Safety notes

- Zone-level DNS, WAF, Access, and token operations always need explicit
  approval regardless of the verb. A wrong record on a proxied zone takes
  the domain's traffic down.
- Never put `CLOUDFLARE_API_TOKEN` in a command line. Wrong: `CLOUDFLARE_API_TOKEN=x cf zones list`. Right: run `cf zones list` with no token in argv and let Pantheon resolve the token from the secrets broker. A token in the command text would be copied into the ledger transcript. If an authenticated call fails with an auth error, say the token needs attention; do not try to read or print it.
- Global API keys are legacy. If `cf auth whoami` reports the token is
  invalid, the fix is a new API token in the Cloudflare dashboard, not a
  different credential type.

## Setup and status

There is no `pantheon cloudflare` verb and no `[cloudflare]` config
section. Setup is manual: install the `cf` CLI, store
`CLOUDFLARE_API_TOKEN` through the secrets broker, list it in
`[secrets].plugin_env_allowlist`, and enable the bundled plugin
(`pantheon tools plugins enable cf-ops`). Check state with
`cf auth whoami` and `pantheon tools plugins list`.

## Ideal State

- Every change starts from observed current state, states the exact record, type, content, and zone in the plan, and is verified by re-reading the changed state and comparing it against the plan.
- Reads run without approval while creates, updates, deletes, and zone-level DNS, WAF, Access, token, or certificate operations park for a human with the exact command shown.
- Any cf command not already verified is found with `cf cli search` and its flags checked with `--help` before it runs.

## Anti-criteria

- Never set CLOUDFLARE_API_TOKEN in a command line, read or print the token, or guess a cf command shape instead of searching first.
- Never write a DNS record without first seeing its current value, and never use wrangler for general Cloudflare operations outside a Worker project build.
