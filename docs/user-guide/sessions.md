# Sessions

The terminal app is how you talk to Pantheon directly. Everything is written down as it happens, so conversations survive exits, crashes, and switching to your phone. Temporary chats are the exception: they live only in the running process.

## Open a session

```sh
pantheon
```

That opens the app. It needs a real terminal; without one it tells you to use `pantheon run` instead. Your last conversation picks up where you left off. Type `/help` for the basics, `/help all` for every command, `/help keys` for the key table.

## The interface

- **Status bar**: shows how much of the conversation fits in the model's memory, what the last reply cost, and which model is active.
- **Tabs** (`Ctrl+Tab`, `Alt+1..9`): keep several conversations open. The bar is remembered across restarts, so closing the terminal does not lose them; a reply finishing in another tab shows a badge instead of yanking you over. `Ctrl+T` opens a new tab, and `/new` starts a fresh conversation in the current one.
- **Import** (`/import`): lists the tools that have sessions recorded for this folder (Claude Code, Codex, OpenCode, OpenClaw, Hermes, OMP, Codebuff, Aider). Pick one, then pick a session; Enter imports it and the first reply is a handoff note that says where the work left off. `/import <tool>` opens that tool's list directly; Claude Code's format is read exactly, the others best-effort.
- **Turn timeline** (`Ctrl+O`): scroll back through the turns of a long conversation.
- **Rewind** (double-`Esc`, then confirm): undo the last turn in the view. History is never rewritten; the rewind is recorded as its own entry.
- **Pasted files** (a drag-and-drop or a copied path): a path that exists becomes a chip above the input, naming the file, its dimensions and its size. Images are uploaded and reach the model as pictures; any other file stays a path the model opens with its file tools. Delete the path to remove the chip. A path is never mistaken for a slash command.
- **A conversation exists once something is written to it.** Opening the list, `/sessions` or the task board lists what is there; it never creates a session to have something to show. The permanent Home mailbox appears in that list after the first message is delivered to it.
- **Commands that change something say so.** `/theme light`, `/queue collect`, `/reasoning high` and `/model <id>` answer with one line under the command, naming the new value and whether it was saved for new sessions or applies to this one only. Commands that only report, like `/status` or `/settings`, print the report alone.
- **Editor** (`Ctrl+E`): a fullscreen editor for writing long messages.

Useful commands: `/model [provider]` (browse AI models, Enter switches), `/reasoning [off|minimal|low|medium|high|xhigh|max]` (how hard the model thinks), `/runs` (browse conversations), `/resume <id>` (open one), `/temp` (switch to an in-memory chat), `/status`, `/name <title>`, `/agent [name]`, `/agents`, `/remember [TEXT]` (remember a fact), `/learn [TEXT]` (learn a reusable skill), `/skills [filter]`, `/settings`, `/gateway`, `/doctor`, `/sessions` (live sessions), `/new`, `/compress`, `/export [markdown|json]`, `/clear`, `/exit`, `/goal [text]` (set a goal for this session), `/tokens [n|off]` (cap output tokens per response), `/set [key value]` (change limits on the fly).

Open a specific conversation from the shell: `pantheon --resume [id]`.

## Temporary chats

`pantheon --temporary [prompt]` starts a chat whose ledger, search index and memory exist only in that process. `/temp` switches an open session the same way. When the process ends, the conversation is gone: there is no transcript to resume and no summary claiming one was saved. Temporary chats still read your config, skills and provider setup; they just never write a session to disk. Tools whose output is durable install state, such as image generation, are left out of a temporary chat.

## Saying yes or no

When Pantheon wants to do something that matters, like deleting files or pushing code, the conversation pauses and shows a permission card: `y` allows it, `n` refuses. How far the answer reaches is the card's second question: `s` allows that exact call for the rest of the session, `a` from now on. Every option is bound to the one call the card showed - the tool and its exact arguments - so no other call rides it.

Away from the terminal? Answer from anywhere:

```sh
pantheon run --taskID <id> --grant <scope>                        # allow it, and the work continues
pantheon run --taskID <id> --grant <scope> --grant-choice always   # and that exact call from now on
pantheon run --taskID <id> --deny  <scope>                        # refuse it; the refusal is written into the conversation
```

`session` is the app's alone: it needs a live session to belong to, so the flag refuses it. The dashboard's approval queue answers all three.

Saying no does not kill the conversation. The model sees "denied by operator" and works around it.

## Tasks without the app

```sh
pantheon run --taskID <id> --say "text" --deliver session|telegram|discord
```

One real reply from the model, printed here or sent to your phone. The request is saved first, so it survives even if the messaging service is down.

## Looking back

```sh
pantheon runs                 # all conversations, with status and title
pantheon runs <id>            # the full record of one, in plain words
pantheon runs <id> --metrics  # counts: turns, tool uses, permissions
pantheon audit <id> [out]     # machine-readable record for scripts
pantheon logs [errors] [-f]   # what the program has been doing
```

`runs` answers "why did that conversation end that way". `logs` answers "what has the program been doing". A run is `running`, `awaiting_approval`, `completed`, `failed`, or `canceled`.

## See also

- [Runs](runs.md): how work happens, recovers, and gets scheduled
- [Channels](channels.md): messaging apps and the web page
- [Terminal reference](../reference/terminal.md): every flag and exit code
