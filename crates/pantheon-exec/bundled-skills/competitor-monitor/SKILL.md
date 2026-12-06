---
name: competitor-monitor
description: "Use when asked to track companies, products, or topics over time and report what changed. Watchlist plus web_search plus a schedule produces digests."
origin: bundled
---

# Competitor monitor

Watching is a loop, not a search: name the watchlist once, run the same
queries on a schedule, and report only what is new since the last digest.
It runs on `web_search` and a scheduled job. It does not scrape sites or
get around paywalls.

## How to use it

1. Set the watchlist. Per entry: name, why it matters, and 2 to 4 search
   queries that find real news about it. Use site names, product names,
   and exec names, not just the company name.
2. Pick a cadence with a scheduled job. Weekly is the sane default; daily
   only if the topic moves that fast. The job runs the queries and writes
   the digest.
3. Dedupe against the last digest. Keep a seen file, for example
   `~/.pantheon/monitor/<topic>/seen.md`, listing reported items by URL.
   If it is already in the file, it is not news.
4. Write the digest: date range, entries checked, and per item the
   headline, source, publication date, URL, and one line on why it
   matters. Undated items get flagged as undated, not trusted silently.
5. Label anything unclear, a rumor or a single anonymous source, as such.

## What comes back

- Digest header: period covered, watchlist entries checked.
- Per item: headline, source plus date, URL, one line on significance.
- "Nothing new" is a valid digest. Do not pad it.

## Rules

1. One digest per scheduled run. Do not save them up and dump monthly.
2. Never report an item twice. The seen file is the memory; check it.
3. Dates come from the source, not from when you ran the search.
4. If an entry goes quiet for a month, say so instead of stretching thin
   items to fill the digest.
5. This skill watches. It does not contact companies, post, or take a
   position.

## Ideal State

- Each scheduled digest covers its stated date range, lists the watchlist entries checked, and gives per item headline, source, publication date, URL, and one line on why it matters, or states nothing new.
- No item is reported twice, because every reported item is checked against the seen file first.
- An entry quiet for a month is reported as quiet instead of being padded with thin items.

## Anti-criteria

- Never report an item twice, never date an item by when the search ran instead of its source publication date, and never present a rumor or single anonymous source as confirmed.
- Never scrape a site, get around a paywall, contact a company, post, or take a position as part of watching.
