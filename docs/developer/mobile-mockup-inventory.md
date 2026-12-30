# Mobile mockup inventory

Every feature in the 92-screen mobile mockups, checked against the
Pantheon backend. "Exists" names the real surface; "built" is new
backend from this pass; "not closed" is honest about what still has no
backend, so no client should fake it.

Consistency rulings where screens disagreed:

- The night-shift card appears in Activity and the home needs-you queue
  when nightly ran or needs a decision. It is not a theme or appearance
  card, and it does not appear on quiet days.
- Approvals always show approve, deny, and open-context, in the banner
  and in the feed. One shape everywhere.
- Purple stays the accent in every theme; dark lifts it slightly.
- Badge count means approvals waiting, nothing else.
- A model row shows context and, when the ledger has usage for it, a
  usage badge. Never-used models show no badge rather than a fake zero.

| Mockup feature | Backend |
| --- | --- |
| Connect by server URL + access token, QR | Built: `pantheon token create/list/revoke`, hashed store, listener verifies and revoke bites without restart. QR encoding is client-side over the same token text. |
| Server unreachable, health, latency, version | Exists: `/agui/health`, `/api/health`, doctor verdict route. |
| Add provider, endpoint, key verify, fetch models, default model | Exists: provider catalog, custom providers, auth pools, models route, setup wizard. |
| Sign in with ChatGPT / API key / device code | Exists: OAuth status route and provider auth flows. |
| Home: pinned, today, yesterday, search, approval card | Exists: runs list with pin/archive/project, approvals route. |
| Chat: tool cards, approval inline, stop, steer/queue/stop-and-send | Exists: run detail timeline, queue routes, cancel, approvals. |
| Message actions: copy, branch, save to memory, retry other model | Exists: fork, memory add, model switch, retry. |
| Slash commands in composer | Exists: TUI command set; clients send the same text as a message. |
| Agents list, agent detail, persona, memory scope, approvals, terminal, tools | Exists: profiles routes, config, approvals, tool groups. |
| Expert teams, lanes, shared notes, steer/stop team | Exists: teams and swarm routes with transcripts. |
| Activity feed, catch up, needs you, finished, upcoming | Built: `GET /api/activity`. |
| Failure detail with fix, timeline, cost | Exists: run detail, stats, ideas with accept/dismiss. |
| Library: memory, skills, plugins, experts | Exists: memory, skills, plugins, experts routes. |
| Memory graph | Built: `GET /api/memory/graph`, edges only for shared kind. |
| Auto-learned skill review | Exists: skills learn/import, nightly ideas. |
| Plugin import from another harness, permission review | Exists: plugins import and approve routes, migrate CLI. |
| Gateways: Discord, Telegram, webhook health | Exists: gateway status, channel health route. |
| Scheduled list, new task in words, next runs, run history, delete | Exists: schedule jobs/templates routes, scheduler store. |
| Global search, command palette | Exists: runs search filter, memory search, in-session search built below. |
| Push approval banner, morning brief banner | Relay built (`/api/push/status`, `POST /api/push/send`, FCM + APNs from `[push]` credentials); delivery unproven until real credentials and a real push token exist, and records say `registered_only` until then. |
| Empty, offline, queued sends | Exists: queue routes hold messages; client renders the states. |
| Payment hold style decision cards | Exists as approvals and input answers; no payment backend is claimed. |
| Context window breakdown, compact now, keep in focus | Exists: compress route, context accounting in run detail. |
| Answered questions card | Exists: input answer route. |
| Plan mode, plan steps, implement | Exists: run mode route, todos route, pipeline gates. |
| Suspicious output, trust source | Exists: provenance tiers clamp outside material to untrusted; trust is a policy decision, not a client flag. |
| Commit review per file, commit message, never push unasked | Built: checkpoint review routes and `/review-files` keep/revert per file. Git commit itself stays a tool call under approval. |
| File preview, file not found | Exists: uploads download, workspace file tools. |
| Session media, files, links | Built: `GET /api/runs/:id/media`, derived from the ledger. |
| Background work: processes, delegates, waiting | Built: `GET /api/background` over live runs, turn children, jobs. |
| Checkpoints, undo last turn, restore asks first | Exists: session checkpoints and rewind; file checkpoints built above. |
| Usage and cost, by model/day/session, context fill | Exists: `/api/stats` with by-model totals; picker badges built in the TUI. |
| Settings, doctor verdict, connection check stages | Exists: config schema/get/put, health route, doctor. |
| Switch agent, switch server, sign out | Exists: profiles, token revoke, session cookie revoke. |
| Voice call, voice note, transcript in chat | Exists: AG-UI voice endpoints. Live voice remains unproven without a real provider and microphone. |
| Plan progress, steer, stop plan | Exists: todos, queue, cancel. |
| Model for this chat, thinking level, fallbacks | Exists: model switch, reasoning levels, fallback chain. |
| Session menu: pin, rename, fork, export, compact, archive, delete | Exists: pin, title, fork, export, compress, archive, prune routes. |
| Search inside a session | Built: `GET /api/runs/:id/search?q=`. |
| Share sheet: send file or note to a session | Exists: uploads plus message route. |
| Add gateway, prove destination before credentials | Exists: gateway config and health; token create is server-side. |
| Scheduled task detail, edit in chat, run history | Exists: schedule routes; editing is a normal message to the agent. |
| Image results, image viewer, ask about image | Exists: image generation services, uploads, vision parts. |
| Browser take-over, live page preview, reference table | Exists: browser status/stream/input routes. |
| Notifications preferences, quiet hours, live progress | Built: stored per device in `/api/devices`. Delivery not closed, see push row. |
| Appearance: theme, text size/style, live preview | Exists in TUI themes with live preview and Esc restore; text size/style are client rendering. |
| Privacy and this device: app lock, sharing categories, retention | Built: `/api/device-sharing` and `/api/device-data/:category`; turning a category off deletes its data, retention is enforced by the daily pass. App lock is client-side. |
| Commitments: goals, habits, streaks | Built: `/api/commitments` CRUD plus check-in streaks. |
| Group room: purpose, who answers, mentions | Built: `/api/rooms` with mention and lead routing. Agent replies are normal runs, never invented by the room store. |
| Approval mode: ask first, smart, full access | Exists: approval policy and trust scopes (once, session, project, global). |
| MCP servers, health, test, approve | Exists: MCP routes. |
| Capabilities search: skills, toolsets, servers | Exists: skills, tools, MCP list routes. |
| Tool card template, checked-before-done card | Exists: timeline tool cards; verification is agent behaviour recorded in the ledger. |
| Morning brief setup, connect calendar | Exists as scheduled jobs and connectors; no brief-specific backend is faked. |
| Suggested replies, next prompt plugin | Exists: ideas route; suggestions appear only when a plugin provides them. |
| Family thread poll | Not closed: no poll backend. Rooms store messages and routing only. |
| Calendar and health insights | Built as device-data ingest; insight generation is an agent run over that data, not a canned endpoint. |
| Project budget, stages, owner, next check-in | Built: `/api/projects/:name/meta`. |
| Suggestion with savings, do it logs confirmation | Exists: ideas accept/dismiss/feedback. |
| Needs-you signature card, later, receipt | Exists: activity feed plus approvals and ideas decisions. |
| Onboarding permissions, first moves, app icon | Client-side; server side is token, sharing, and devices above. |
| Session deep links | Built: `pantheon link`, `pantheon open pantheon://session/<id>`, `GET /api/runs/:id/link`. |
| Headless one-prompt runs | Built: `pantheon exec "prompt"`, JSON out, exit codes. |
| Theme live preview | Built: TUI theme picker previews on move, Esc restores, Enter saves. |
| One-command plugin install approval card | Built: clone pinned, card shows manifest, hooks, tools, network, capabilities and hash; approve+enable, install disabled, or cancel. Updates show the diff and land disabled. |
| Progressive tool loading | Exists: core tools plus `load_tools` on demand. |
| Embeddings keyword default | Exists: absent `[embeddings]` means keyword FTS recall, never the chat model. |
