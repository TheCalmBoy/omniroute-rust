#!/usr/bin/env bash
# Launch Pi agents on OpenRouter conformance.
# Uses pi-sandbox:4 (entry.sh handles HOME=/home/agent, key bake from $DPSK_KEY).
set -a; . ~/.config/omniroute-agents/env; set +a
UPSTREAM=/home/pedi/work/upstream
REPO=/home/pedi/Documents/Codex/2026-12-04/https-github-com-liudasheng-omniroute-rust/work/omniroute-rust
OUTROOT=$REPO/catchup/shards-or
SOCK="${XDG_RUNTIME_DIR}/or-agent.sock"
mkdir -p "$OUTROOT"

# Task dirs: one per shard
TASKS=(
  "$REPO/catchup/wave-or/or-conformance/TASK.md"
  "$REPO/catchup/wave-or/custom-endpoint/TASK.md"
  "$REPO/catchup/wave-or/openrouter-port/TASK.md"
)

launch() {
  local taskfile="$1"
  local name
  name=$(basename "$(dirname "$taskfile")")
  local outdir="$OUTROOT/$name/out"
  mkdir -p "$outdir"
  echo "[launch $(date +%H:%M:%S)] $name -> $outdir/shard.json"
  podman run --rm \
    --name "or3-$name" \
    --network none --read-only --cap-drop all \
    --security-opt no-new-privileges --userns keep-id \
    --pids-limit 256 --memory 512m --cpus 1 \
    --tmpfs /tmp:rw,size=128m \
    --tmpfs /home/agent:rw,size=256m \
    -v /home/pedi/.local/lib/node_modules:/opt/pi_modules:ro \
    -v "$UPSTREAM":/upstream:ro \
    -v "$REPO":/fork:ro \
    -v "$outdir":/work/out:Z \
    -v "$SOCK":/run/or.sock:ro \
    -e DPSK_KEY \
    localhost/pi-sandbox:4 \
    "$(cat "$taskfile")" \
    > "$outdir/stdout.log" 2>&1
  local rc=$?
  echo "[done $(date +%H:%M:%S)] $name rc=$rc"
  echo "$name rc=$rc" >> "$OUTROOT/.status"
}

pids=()
for tf in "${TASKS[@]}"; do
  launch "$tf" &
  pids+=($!)
done
for pid in "${pids[@]}"; do wait "$pid" || true; done
echo "ALL_DONE" >> "$OUTROOT/.status"
echo "=== status ==="; cat "$OUTROOT/.status"