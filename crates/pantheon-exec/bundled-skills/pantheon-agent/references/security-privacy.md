# Security and privacy

- Secrets live in the broker or `.env`, never in `config.toml`.
  The broker uses the OS keychain when usable, else an encrypted
  `secrets.json` sealed under `.secrets.key` (0600). Gateway tokens
  live in `gateway.env`, login passwords in `logins.env`.
- Secret redaction runs on tool output before it reaches the model.
  Sensitive paths such as `.ssh`, `.gnupg`, and `.aws` are masked
  in the sandbox.
- Shell and terminal commands run through the configured Direct or SSH
  backend and inherit your normal operating-system permissions. There is
  no per-command sandbox; approvals remain the human gate.
- Approvals have three modes: Ask (default), Smart, AllowAll. Deny
  still denies in every mode. Approvals are exact call scopes, they
  expire, and stale approvals are checked.
- Plugin approvals are tied to the plugin content hash. Change the
  code and the old approval no longer applies.
- `pantheon doctor` reports the configured terminal backend and the
  SSH host reachability when SSH is selected.
