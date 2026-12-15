# Privacy and license

Pantheon runs on your computer, and most of what it knows stays there. Some
things do leave, always to a service you connected yourself: the model
provider you picked, GitHub if you use the desktop integration, Discord or
Telegram if you run the gateway, and GitHub again when the app checks for
updates. This page says exactly what goes where. If it ever disagrees with
the code, the code is right and this page is a bug worth reporting.

## What stays on your computer

Your conversations, memory, settings, and API keys live in a data folder on
your own machine. The terminal app uses `~/.pantheon` unless you point
`PANTHEON_DATA_DIR` somewhere else. The desktop app keeps its own app data
folder. There is no Pantheon cloud copy of any of it, and you do not need an
account to use Pantheon locally.

Deleting that folder deletes what Pantheon remembers. Nothing elsewhere
needs deleting, because nothing was uploaded to us. There is no "us" server
holding your data in the first place.

## The model provider you connect

Pantheon has no model of its own. When you send a message, Pantheon sends
your prompt to the provider you configured, along with the conversation
context the model needs: earlier messages, memory it recalled for the
request, and any file contents or tool results included in the turn. Your
API key goes with the request so the provider knows whose account it is.

That means the provider sees what you ask and what the agent reads on your
behalf. What they keep, and for how long, is governed by their terms, not
ours. If you set up fallback or helper models, a request can also go to
those providers when they are used. Point Pantheon at a model running on
your own machine, such as a local Ollama endpoint, and the request never
leaves the computer at all.

## Tools that reach the network

Some tools talk to the outside world when the agent uses them. A web search
sends the query to the search provider handling it. The browser tools visit
the sites the agent opens. An MCP server you approved receives the arguments
of the calls made to it, and a shell command with network access can reach
whatever it reaches. These go where the tool points, under your approval
settings. Pantheon does not add a copy for itself.

## GitHub in the desktop app

The desktop app can show your repositories, issues, pull requests, and
Actions runs, import open issues as tasks, and push a branch and open a pull
request when you ask it to. It does all of this through the GitHub CLI
(`gh`) already signed in on your computer. Pantheon stores no GitHub token
of its own.

The integration switch in Settings is on by default. It still does nothing
until `gh` is installed and signed in, and it only reads repositories your
GitHub account can already see. Imported issues become tasks stored on your
computer. If you mention an issue or pull request as `#123` in a message,
its title and body are fetched and included in that message, which means
they also go to your model provider. Turn the switch off in Settings and no
`gh` commands run at all.

## Pantheon Connect and the relay

Remote access is optional and off until you turn it on. If you sign in with
GitHub to reach your other computers, that creates an account on a relay we
run as a Cloudflare Worker. Sign-in asks GitHub for your identity only. The
relay stores your device list: each device's id, name, platform, public
key, whether it accepts remote control, and when it was last seen.

Task content moving between your computers is end-to-end encrypted between
those computers. The relay forwards ciphertext and cannot read your
prompts, messages, or approvals. It can see which of your devices are
online and that they are talking to each other. If you would rather skip
the relay entirely, a direct connection between two computers needs no
account and no sign-in.

## Discord and Telegram

If you start the gateway, your messages to the bot pass through Discord or
Telegram, and replies and approval prompts go back through the same
platform. That is how those platforms work, and their policies apply to
what passes through them. The gateway only answers people on your
allowlist, and approval prompts are never posted in group chats. If you
never start the gateway, none of this happens.

## Cloud machines

The desktop app can run a task on a cloud machine from a provider you
connected in Settings, such as Daytona, Cloudflare, or AWS. Picking one is
a deliberate choice per task. Your checkout is uploaded to that machine as
a git bundle so the agent can work on it, with secret-like paths such as
`.env` files and private keys left behind on your computer. Your GitHub
login is never copied there. The provider running the machine can see what
is on it, under their terms. Tasks you run locally upload nothing.

## Update checks

Pantheon checks GitHub Releases for a newer version. The terminal app
probes once in the background at startup. The desktop app checks shortly
after launch and every six hours, and automatic updates are on unless you
turn them off in Settings. The check asks GitHub for the latest release, so
GitHub sees your IP address and the request, the same as any download. It
does not send your conversations, files, or settings.

## Telemetry

There is none. Pantheon ships no analytics, no usage statistics, and no
crash reporting. Token counts you see in the app are counted locally for
your benefit. Your model provider also counts them, because that is how
they bill you.

## This website

This site is a set of static pages. It loads its display typefaces from
Fontshare and a styling script from the Tailwind CDN, so those providers
see your IP address when you browse here. The docs pages remember your
light or dark choice in your browser's local storage. The site runs no
analytics and receives none of your Pantheon data.

## License

Pantheon is MIT licensed. The copyright line reads "Copyright (c) 2026
Pantheon contributors", and the full text is in the
[LICENSE](https://github.com/k1ng0mar/pantheon/blob/master/LICENSE) file.

A few parts carry their own licenses instead. The desktop app under
`desktop/` is MIT with an attribution requirement, in its own
[license file](https://github.com/k1ng0mar/pantheon/blob/master/desktop/LICENSE).
Some bundled plugins, skills, and fonts keep the licenses they arrived
with. [NOTICE](https://github.com/k1ng0mar/pantheon/blob/master/NOTICE)
lists every exception and where its license text lives.

## Questions

If something on this page looks wrong, or a claim here does not match what
the code does, open an issue on
[GitHub](https://github.com/k1ng0mar/pantheon/issues). That is the fastest
way to get it fixed.
