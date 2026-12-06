---
name: arxiv
description: "Use when you need to find or retrieve academic papers from arXiv. Searches by keyword, subject, or author; fetches metadata, abstracts, and PDF links."
origin: bundled
exec:
  - name: arxiv-search
    description: "Search arXiv and print id, title, authors, date, abstract, PDF link"
    command: scripts/arxiv.sh
    args: "search \"<query>\" [max_results]"
    runtime: shell
    side_effects: read
    timeout_secs: 60
  - name: arxiv-fetch
    description: "Fetch one paper's full metadata and abstract by arXiv id"
    command: scripts/arxiv.sh
    args: "fetch <arxiv-id>"
    runtime: shell
    side_effects: read
    timeout_secs: 60
---

# arXiv

The arXiv API is public and needs no key. The helper handles the query
syntax; your job is to judge the results and never claim more than you read.

## How to use it

1. Search with `arxiv-search`, run through the `skill_exec` tool.
   Narrow with prefixes: `all:`, `ti:` for
   title, `au:` for author, `abs:` for abstract, `cat:` for subject
   (for example `cat:cs.AI`).
2. Read the ids, titles, dates, and abstracts that come back. Shortlist
   the ones that actually match the question, not the catchiest titles.
3. Fetch full metadata for the shortlist with `arxiv-fetch`, also
   through `skill_exec`.
4. For full text, download the PDF link the helper prints. Pantheon has
   no PDF reader, so reading it needs an external extractor run through
   the shell. The helper does not do that part.
5. Cite a paper as `arXiv:YYMM.NNNNN` with title and authors, and only
   say what the abstract or the PDF you read actually says.

## What comes back

- Search: arXiv id, title, authors, publication date, short abstract,
  PDF link.
- Fetch: full metadata plus the complete abstract.
- Anything you claim about a paper's contents has to come from the
  abstract or the PDF you opened.

## Rules

1. Use the helper for every query. Do not hand-build API URLs.
2. The helper waits about 3 seconds between requests, arXiv's politeness
   rule. Do not loop it fast or wrap it in retries.
3. Default `max_results` is 5. Raise it on purpose, not out of habit.
4. An arXiv id is not a DOI and a preprint is not peer review. Say
   "arXiv preprint" when that is what it is.
5. No results does not mean the paper does not exist. Broaden the terms
   first.

## Ideal State

- Every paper cited is given as arXiv:YYMM.NNNNN with title and authors, and every claim about its contents comes from the abstract or a PDF actually read.
- Searches run through the arxiv-search helper and shortlisted papers are fetched with arxiv-fetch, with max_results raised only on purpose.
- A search with no results is broadened with new terms instead of being reported as proof that the paper does not exist.

## Anti-criteria

- Never hand-build API URLs, loop the helper fast, or present a preprint as peer-reviewed work or an arXiv id as a DOI.
- Never claim more about a paper than the abstract or the PDF you opened actually says.
