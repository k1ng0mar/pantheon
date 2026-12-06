---
name: himalaya-imap
description: "Read, search, and send email over IMAP/SMTP using the Himalaya CLI. Trigger when the user needs mail access, mail search, or wants to send an email from their account."
origin: bundled
prerequisites: ["himalaya installed by the setup wizard's Skill dependencies step (`pantheon setup`)", "IMAP/SMTP credentials"]
---

# Himalaya IMAP

> Needs setup first: the `himalaya` binary, installed by the setup
> wizard's Skill dependencies step, and an account configured with
> IMAP/SMTP credentials. Until `himalaya` is on PATH and an account
> authenticates, this skill does nothing. Never claim mail access exists
> before testing it.

Himalaya (github.com/soywod/himalaya) is a command-line mail client.
Pantheon drives it through the shell, one command per mail operation,
which keeps mail work auditable and out of long-lived sessions.

## Commands

Assume the account is set up with `himalaya account configure`. Prefix
every command with `himalaya`:

- `folders` - list folders.
- `list -f INBOX -p 10` - newest 10 messages in INBOX.
- `read <uid> -f INBOX` - read one message body.
- `search -f INBOX "from:example.com"` - server-side search.
- `write -s "subject" -t to@example.com -b "body"` - compose. Add
  `--send` only when the user has explicitly approved the exact content.
- `flag add seen <uid> -f INBOX`, `move <uid> archive -f INBOX` -
  changes to mailbox state; approval-gated, always.

If `himalaya` is missing or the account fails to authenticate, stop.
Say which one failed and what fixes it ("install himalaya", "check the
app password"). Do not fall back to imagining mail.

## Auth

Credentials live in Himalaya's own config, not in Pantheon transcripts
or skill files. Prefer OAuth2 or app passwords per provider. If a
provider blocks password auth, Gmail does without an app password, say
so and stop rather than trying workarounds.

## Rules

- Reading is free. Anything that changes mailbox state, send, flag,
  move, delete, needs the user's explicit approval first, naming the
  exact message and the exact action.
- Drafts are shown to the user as text before any `--send`.
- Never paste full message bodies into other tools or logs. Quote only
  the minimum needed for a decision.
- Batch reads: prefer `list` plus one `read` per interesting message
  over dumping whole folders.

## Ideal State
- Before any mail operation, `himalaya` is on PATH and the account authenticates; if either fails, the skill stops and names which one failed and what fixes it.
- Reads use `list` plus one `read` per interesting message, and any send, flag, move, or delete happens only after the user approved the exact message and exact action.
- Every sent message was first shown to the user as a draft as text.

## Anti-criteria
- Never send, flag, move, or delete mail without the user's explicit approval for that exact message and action, and never paste full message bodies into other tools or logs.
