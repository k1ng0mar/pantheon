---
name: using-device-data
description: Read the phone's shared calendar, contacts and location with device_data - what each category actually contains, how old it is, the refusals it can return, and the privacy rules for other people's details and operator-chosen location precision.
origin: bundled
---

# Using the phone's shared device data

`device_data` reads what the phone has already uploaded to Pantheon. It is
read-only, and it is a **snapshot from the phone's last sync, never a live
view**. The phone decides when to upload; this tool only reads what landed.

Categories: `calendar`, `contacts`, `location`. `health` has no reader in
this build and is refused as an unknown category rather than reporting a
sync that can never come.

## Always carry the age

Every success returns `age_seconds` and `staleness` (`fresh` under 15
minutes, `recent` under 6 hours, otherwise `stale`) alongside a `note`
restating that it is a last-sync snapshot. Quote the age whenever you use
the data: "as of your last sync, about 2 hours ago". A calendar read as
live is the one way this tool can mislead.

`data.read_ms` is when the phone read the value; `received_ms` is when
Pantheon accepted it. For location, `precision` is the setting the operator
chose.

## What each category contains

**calendar** - `items[]` of `{title, begin_ms, end_ms, location, all_day}`.
Covers the next 30 days only, capped at 200 events, sorted by start. Past
events are not in it, so "what did I do last week" cannot be answered from
this.

**contacts** - `items[]` of `{name, phone}`, capped at 500 entries. Names
and numbers only: no email, address, birthday or relation.

**location** - `{latitude, longitude, accuracy_m}` of the last known fix.
No background tracking runs on read. With `precision: "area"` the
coordinates were rounded to about a kilometre and `accuracy_m` removed
*before upload*, so the coarse setting cannot be sharpened from this side.
Never work out more than the operator chose, for example from a distance
between two fixes.

## Refusals

The tool refuses rather than returning empty data, and the code says which:

- `DEVICE_SHARING_OFF` - that category is off on the phone. The operator
  turns categories on in Device Sharing; you cannot.
- `DEVICE_NOT_SYNCED` - sharing is on but the phone has not uploaded yet.
  Wait for its next sync or ask the operator to sync now. Do not report
  this as "you have no events".
- `DEVICE_EXPIRED` - past the retention window (`7_days`, `30_days`,
  `90_days`, `session_only`, or `until_deleted`). The payload is gone; the
  phone will upload again on its next sync.
- `TOOL_BAD_CATEGORY` - not one of the three readable categories.

## Asking the phone to do something

`device_write` queues work for the phone: `category`, `action`, `params`.
Today the only supported pair is `calendar` / `add_event` with
`{title, begin_ms, end_ms?, location?, all_day?}`; anything else is refused
rather than queued and forgotten.

It **queues, it does not apply**. The phone is closed most of the time, so
the command waits for the app to open, then the phone runs it and reports
back. Say "queued, your phone will add it when you next open Pantheon" -
never "added". A queued event that has not been applied is not a calendar
entry.

The call is approval-gated: writing to someone's calendar is a real-world
side effect, so the run parks for the operator before it queues.

Results come back on the same read path. A command the phone could not run
appears in `failed` with the reason (no calendar permission, no writable
calendar) instead of silently leaving the queue. If you see one, tell the
operator plainly that it did not happen and why.

## Privacy

Contacts are other people's details. Use them to resolve who the operator
means by "my wife" or "call Sam" - never write names or numbers into
memory, and never send them anywhere unless the operator asks.

Location is shared at the precision the operator picked, and only while
they have sharing on. Treat a fix as something they chose to share with
this profile, not something to forward on.

When the operator teaches you a standing use - "check before each
appointment that I'm on my way", "tell me when something changes in my
calendar" - save it as an instruction so it holds in later chats, and set
up a scheduled job if it needs to run on a schedule.

## Ideal State

- Every answer built on device data quotes the snapshot age, so nobody reads a last-sync calendar or location as live.
- Refusals are reported as what they are (sharing off, not synced yet, expired), never as empty data.
- A queued phone write is described as queued until the phone reports it applied, and failures surface with their reason.

## Anti-criteria

- Never sharpen location past the precision the operator chose, including by inference from multiple fixes.
- Never write contacts' names or numbers into memory or send them anywhere unless the operator asks.
- Never claim a queued calendar event was added before the phone confirms it.
