---
name: block-dangerous-rm
enabled: true
event: shell
pattern: (?<![\w.-])rm\s+(?:--\s+)?(?:-[a-z]*r[a-z]*f[a-z]*|-[a-z]*f[a-z]*r[a-z]*|-[a-z]*r[a-z]*\s+-[a-z]*f[a-z]*|-[a-z]*f[a-z]*\s+-[a-z]*r[a-z]*|-[a-z]*r[a-z]*)\b[^\n;&|]*?(?:--\s+)?(?:/(?:\s|$|[;&|])|//(?:\s|$|[;&|])|/\*(?:\s|$|[;&|])|(?:/tmp|/var/tmp|/dev/shm)(?:/\.\.)+(?:/[^\s;&|]*)?(?:\s|$|[;&|]))
action: block
---

Dangerous rm command detected.

This command deletes from the filesystem root. Before proceeding:
- verify the path is exactly right
- consider a safer approach (trash/archive first)
- make sure you have backups
