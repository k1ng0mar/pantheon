# Security Policy

## Supported versions

Only the [latest release](https://github.com/k1ng0mar/pantheon/releases/latest)
is supported. Please update before reporting an issue that may already be fixed.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: open the
[Security tab](https://github.com/k1ng0mar/pantheon/security) and choose
**Report a vulnerability**. Do not open a public issue for an unpatched security
bug.

Include:

- the Pantheon version, operating system, and architecture;
- the affected component and, if known, the file or command involved;
- steps to reproduce, with any credentials or personal data removed;
- expected versus actual behavior;
- any workaround or mitigation you found.

You will receive an acknowledgement within 48 hours. We will coordinate a fix
and disclosure timeline with you rather than publishing details immediately.

## Scope

This policy covers the Pantheon runtime and CLI, capability and approval gates,
sandbox and secret handling, session ledger, dashboard and AG-UI HTTP surfaces,
Discord/Telegram gateways, release installers and self-update mechanism, and the
first-party Pantheon Desktop application and relay.

Third-party providers, models, MCP servers, plugins, and agent CLIs are outside
this repository's policy; report vulnerabilities in those projects to their
maintainers. Actions an agent performs with your approval run with your system
privileges, so review commands and file access before granting them.

## Release verification

Release archives are published with SHA-256 checksums and minisign signatures.
The installers and `pantheon update` fail closed when authenticated verification
is unavailable. A checksum detects corruption; the minisign signature is the
authentication check. See `docs/release-signing.md` for verification and key
rotation procedures.
