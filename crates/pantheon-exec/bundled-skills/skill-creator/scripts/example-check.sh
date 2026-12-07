#!/usr/bin/env bash
# example-check.sh: the smallest working skill script. Prints the args
# it was given and exits 0. Declared by references/example-skill.md and
# by this skill as `example-check`.
set -euo pipefail

need() { command -v "$1" >/dev/null 2>&1 || { echo "example-check.sh: missing required tool: $1" >&2; exit 1; }; }
need printf

if [ "$#" -eq 0 ]; then
  printf 'example-check: (no args)\n'
else
  printf 'example-check: %s\n' "$*"
fi
