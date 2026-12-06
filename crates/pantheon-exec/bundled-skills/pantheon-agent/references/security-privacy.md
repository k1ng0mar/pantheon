# Security and privacy

- Secrets live in the broker or `.env`, never in `config.toml`.
  The broker uses the OS keychain when usable, else an encrypted
  `secrets.json` sealed under `.secrets.key` (0600). Gateway tokens
  live in `gateway.env`, login passwords in `logins.env`.
- Secret redaction runs on tool output before it reaches the model.
  Sensitive paths such as `.ssh`, `.gnupg`, and `.aws` are masked
  in the sandbox.
- Sandbox on Linux is bubblewrap plus seccomp plus Landlock, fail
  closed. If bubblewrap cannot start, the call is refused with
  `SANDBOX_UNAVAILABLE`, never run unsandboxed, unless the operator
  opts in explicitly with the direct fallback. On macOS and Windows
  there is no equivalent shell isolation, keep approvals on.
- Approvals have three modes: Ask (default), Smart, AllowAll. Deny
  still denies in every mode. Approvals are exact call scopes, they
  expire, and stale approvals are checked.
- Plugin approvals are tied to the plugin content hash. Change the
  code and the old approval no longer applies.
- `pantheon doctor` reports the sandbox state, including whether the
  kernel refuses unprivileged user namespaces.
