#!/bin/bash
# Launch Pi sandbox agents on SUB (deepseek-v4.1-flash-free, 11s/call) instead of DPSK-B.
# usage: launch-pi-sub.sh <task-id> [more-task-ids...]
set -u
BASE="$(cd "$(dirname "$0")" && pwd)"
SOCK="${XDG_RUNTIME_DIR:-/run/user/1000}/or-agent.sock"
export DPSK_KEY
DPSK_KEY="$(grep -E '^DPSK_KEY=' "$HOME/.config/omniroute-agents/env" | cut -d= -f2-)"
IMAGE="localhost/pi-sandbox:6"
BOARD="$HOME/.hermes/cache/scratch/pi-board"
mkdir -p "$BOARD"
SNAP="$HOME/.hermes/cache/scratch/snapshots/edge"
UP_DIR="$SNAP"; [ -d "$UP_DIR" ] || UP_DIR="$HOME/work/upstream"
MODELS="$BASE/models.json"
[ -f "$MODELS" ] || MODELS="$BASE/sandbox/models.json"

for tid in "$@"; do
  taskdir="$BASE/queue/$tid"
  [ -f "$taskdir/TASK.md" ] || { echo "no TASK.md for $tid; skip"; continue; }
  mkdir -p "$taskdir/out"
  printf '{"ts":"%s","agent":"%s","task":"%s","status":"in_progress"}\n' \
    "$(date -u +%FT%TZ)" "$tid" "$(head -c 120 "$taskdir/TASK.md" | tr -d '\n')" \
    >> "$BOARD/claims.jsonl"
  podman run -d --name "or3-$tid" \
    --network none --read-only \
    --cap-drop all --security-opt no-new-privileges --userns keep-id \
    --pids-limit 256 --memory 1g --cpus 1 \
    --tmpfs /tmp:rw,size=256m --tmpfs /home/agent:rw,size=256m \
    -v "$taskdir":/work:rw \
    -v "$UP_DIR":/upstream:ro \
    -v "$BASE/..":/fork:ro \
    -v "$BOARD":/board:ro \
    -v "$SOCK":/run/or.sock \
    -v "$HOME/.local/lib/node_modules":/opt/pi_modules:ro \
    -v "$MODELS":/opt/pi_seed/models.json:ro \
    -e DPSK_KEY \
    "$IMAGE" \
    pi --print --no-session --approve --provider omniroute --model SUB "$(cat "$taskdir/TASK.md")" \
    > "$taskdir/cid" 2>&1
  echo "launched or3-$tid -> $(head -c 12 "$taskdir/cid")"
done
