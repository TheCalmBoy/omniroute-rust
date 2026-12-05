#!/usr/bin/env bash
# Fan out Pi shards in Podman. 3 CRITICAL + 2 SPONGE (killable first).
# Usage: fanout.sh <snapshot_root> <out_root>
set -a; . ~/.config/omniroute-agents/env; set +a   # export DPSK_KEY
SNAP="${1:-$HOME/.hermes/cache/scratch/snapshots/edge}"
OUT="${2:-/home/pedi/Documents/Codex/2026-12-04/https-github-com-liudasheng-omniroute-rust/work/omniroute-rust/catchup/shards}"
SOCK="${XDG_RUNTIME_DIR}/or-agent.sock"
mkdir -p "$OUT"
mkdir -p "$SNAP"

# write a generic shard TASK.md into each task dir
write_task() { # $1=taskdir $2=description
  mkdir -p "$1/out"
  cat > "$1/TASK.md" <<EOF
You are producing a structured code-map shard. Read the TypeScript files under the directory named in your prompt context. Do not read anything else. Do not write outside /work/out/.
AREA: $2
OUTPUT: write /work/out/shard.json with per-file: {path, purpose(one line), public_exports[], key_functions[], side_effects[], statefulness}. Then write /work/out/REPORT.md summarizing the area in <=10 lines. Reply DONE when finished.
EOF
}

launch() { # $1=id $2=subdirpath $3=priority
  local id="$1" sub="$2" prio="$3"
  local tdir="$OUT/$id"
  write_task "$tdir" "$sub ($prio)"
  local cmd="shard.sh /upstream/$sub /work"
  podman run --rm --network none --read-only --cap-drop all \
    --security-opt no-new-privileges --userns keep-id \
    --pids-limit 256 --memory 512m --cpus 1 --timeout 1500 \
    --tmpfs /tmp:rw,size=256m --tmpfs /home/agent:rw,size=256m \
    -v "$tdir":/work:rw -v "$SNAP":/upstream:ro \
    -v "$SOCK":/run/or.sock -e DPSK_KEY \
    --name "or-shard-$id" \
    localhost/pi-sandbox:1 "$cmd" > "$OUT/$id/stdout.log" 2>&1
  echo "$id exit=$?" >> "$OUT/.status"
}

# 3 CRITICAL shards (translator families, services, executors)
launch shard-translator open-sse/translator CRITICAL &
launch shard-services  open-sse/services  CRITICAL &
launch shard-executors open-sse/executors CRITICAL &
# 2 SPONGE shards (dashboard + tests - killable first under pressure)
launch sponge-dashboard src/app SPONGE &
launch sponge-tests     tests     SPONGE &

wait
echo "ALL_DONE" >> "$OUT/.status"