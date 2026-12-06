#!/usr/bin/env bash
# Gate the five gap workers' output dirs. Read-only; prints a verdict table.
# usage: bash catchup/collect-gaps.sh
set -u
cd "$(dirname "$0")/.." || exit 1
TASKS="post-tx-compress schema-coerce deepseek-web xlate-media audio-routing"
BANNED='Cargo\.toml|Cargo\.lock|\.github/|build\.rs'
printf '%-18s %-8s %-7s %-7s %-7s %s\n' TASK REPORT DIFF SZ KMINE VERDICT
for t in $TASKS; do
  d="catchup/queue/$t/out"
  r="$d/REPORT.md"; p="$d/patch.diff"
  hasr=no; hasp=no; sz=-; kmine=true; verdict="pending"
  [ -s "$r" ] && { hasr=yes; sz=$(wc -c <"$r"); }
  [ -s "$p" ] && { hasp=yes; }
  if [ -f "$p" ]; then
    # banned-path check on the diff's target lines
    if grep -qE "^(\+\+\+|---) [ab]/($BANNED)" "$p"; then kmine=false; fi
    grep -qE "^(\+\+\+|---) [ab]/(Cargo\.toml|Cargo\.lock)" "$p" && kmine=false
  fi
  if [ "$hasr" = yes ] && [ "$hasp" = no ]; then verdict="reject:no-diff"; fi
  if [ "$hasp" = yes ] && [ "$kmine" = false ]; then verdict="reject:banned"; fi
  if [ "$hasr" = yes ] && [ "$hasp" = yes ] && [ "$kmine" = true ]; then verdict="ACCEPT"; fi
  if [ "$hasr" = no ] && grep -qE '^## BLOCKED' "$r" 2>/dev/null; then verdict="blocked"; fi
  printf '%-18s %-8s %-7s %-7s %-7s %s\n' "$t" "$hasr" "$hasp" "$sz" "$kmine" "$verdict"
done
