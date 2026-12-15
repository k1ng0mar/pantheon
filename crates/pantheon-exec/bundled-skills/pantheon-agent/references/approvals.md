# Approvals

- Permission modes: Ask (default), Smart, AllowAll. In the TUI they
  show as ask first, smart, full access. Deny still denies in every
  mode.
- Approval choices in the TUI are a list, not key letters: Allow
  once, Allow for session, Always allow, Trust this tool, Deny.
  Up and down move, Enter confirms, Esc denies.
- Approvals are exact call scopes with expiry. A stale approval is
  checked before the call runs. File writes have a stale-state
  check, shell and MCP calls do not have an equivalent effect-level
  revalidation.
- Trust this tool asks how far: one time (this call only, no rule
  kept), session (capability-wide until exit, not saved), project
  (capability-wide in this workspace only, 90 days), or global
  (capability-wide everywhere, 90 days). Always allow is narrower:
  one exact invocation in this workspace.
- /approvals lists pending approvals, /approve and /deny settle
  them. /permissions shows each rule's scope and expiry and revokes
  one scope at a time (G global, P project, X session).
- Plugin approvals are tied to the plugin content hash. Change the
  code and the old approval no longer applies.
- ACP maps gated calls to a permission request in the editor.
