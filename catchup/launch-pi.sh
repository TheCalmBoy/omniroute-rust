#!/bin/bash
# Launch Pi (DPSK-B) sandbox agents on pi-sandbox:6.
# :6 adds: baked curated markdown skills at /skills, always-on coding rules,
# --thinking high, --offline, and a READ-ONLY shared claims-board at /board.
# No PRIMARY tokens are used — Pi runs on DPSK-B through the socket bridge.
set -u
BASE="$(cd "$(dirname "$0")" && pwd)"   # catchup/
SOCK="${XDG_RUNTIME_DIR:-/run/user/1000}/or-agent.sock"
export DPSK_KEY
DPSK_KEY="$(grep -E '^DPSK_KEY=' "$HOME/.config/omniroute-agents/env" | cut -d= -f2-)"
IMAGE="localhost/pi-sandbox:6"
BOARD="$HOME/.hermes/cache/scratch/pi-board"
mkdir -p "$BOARD"

# Upstream snapshot (read-only) for /upstream
SNAP="$HOME/.hermes/cache/scratch/snapshots/edge"
UP_DIR="$SNAP"
if [ ! -d "$UP_DIR" ]; then
  echo "no snapshot at $UP_DIR; using live clone"
  UP_DIR="$HOME/work/upstream"
fi

# Optional: record this agent's file claims on the board before launch.
# Usage: launch-pi.sh <task-id>   (expects queue/<task-id>/TASK.md)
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
    -e DPSK_KEY \
    "$IMAGE" "$(cat "$taskdir/TASK.md")" > "$taskdir/cid" 2>&1
  echo "launched or3-$tid -> $(head -c 12 $taskdir/cid)"
done