#!/usr/bin/env bash
# Run one translator-gap TASK.md through Codex CLI (pi path is hung, unbounded request).
# usage: bash catchup/run-codex-gap.sh <task-name>
set -u
TASK="${1:?task name}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
UP="$HOME/work/upstream"
STAGE="$ROOT/catchup/queue/$TASK"
OUT="$STAGE/out"
mkdir -p "$OUT"

# The TASK files reference absolute /upstream and /fork; point them at the real trees.
rm -f "$OUT/prompt.md"
{
  echo "Working tree: $ROOT (this is /fork)."
  echo "Read-only TS upstream: $UP (this is /upstream)."
  echo "Write ONLY under $OUT/ (this is /work/out/). Nothing else on disk is yours."
  echo "Do not run cargo. Do not touch Cargo.toml, Cargo.lock, .github/, build.rs."
  echo
  echo "--- TASK ---"
  cat "$STAGE/TASK.md"
} > "$OUT/prompt.md"

cd "$ROOT" || exit 1
exec proxychains4 -q codex exec --skip-git-repo-check --sandbox danger-full-access \
  -C "$ROOT" "$(cat "$OUT/prompt.md")" > "$OUT/codex.log" 2>&1
