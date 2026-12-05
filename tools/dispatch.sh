#!/usr/bin/env bash
# tools/dispatch.sh - fan out Pi sandbox tasks from queue/*/TASK.md (plan section 3).
#
# Reads each queue/<id>/TASK.md, launches up to N rootless podman containers in
# parallel (bounded both by OR_AGENTS and a free-RAM-derived safe limit), enforces
# a per-task timeout, and writes queue/<id>/out/{REPORT.md,result.patch,status.json}.
#
# The agent's model key is sourced from ~/.config/omniroute-agents/env (0600) and
# passed only as -e DPSK_KEY. It is never echoed or logged.
#
# Stalls (no container output for 5 min) are killed and relaunched at most once.
# A task is retried at most 2 times, then marked blocked.
#
# Safety: this script launches containers. Use --dry-run to print what it WOULD
# run without touching podman.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
QUEUE_DIR="${QUEUE_DIR:-$REPO_ROOT/catchup/queue}"
QUEUE_DIR="$(cd "$QUEUE_DIR" 2>/dev/null && pwd || printf '%s' "$QUEUE_DIR")"
SNAPSHOT_DIR="${SNAPSHOT_DIR:-$REPO_ROOT/catchup/snapshots/edge}"
SNAPSHOT_DIR="$(cd "$SNAPSHOT_DIR" 2>/dev/null && pwd || printf '%s' "$SNAPSHOT_DIR")"
SNAPSHOT_REF="${SNAPSHOT_REF:-edge}"
IMAGE="${OR_IMAGE:-localhost/pi-sandbox:4}"

# Concurrency caps.
OR_AGENTS="${OR_AGENTS:-4}"          # upper bound from env (plan allows up to 25)
OR_AGENT_PEAK_MB="${OR_AGENT_PEAK_MB:-512}"  # measured per-agent peak RSS
OR_MEM="${OR_MEM:-512m}"             # per-container --memory

# Timeouts / retry policy.
TASK_TIMEOUT="${TASK_TIMEOUT:-1200}"          # hard per-container timeout (s)
STALL_SECONDS="${OR_STALL_SECONDS:-1700}"     # pi --print buffers stdout until it finishes; do NOT kill at 5min
MAX_RETRIES="${OR_MAX_RETRIES:-2}"            # total attempts per task before blocked

DRY_RUN=0
[[ "${1:-}" == "--dry-run" ]] && DRY_RUN=1

log() { printf '[dispatch %s] %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
die() { log "ERROR: $*"; exit 1; }

# ---------------------------------------------------------------------------
# Credential: load DPSK_KEY without ever printing it.
# ---------------------------------------------------------------------------
load_key() {
  local envfile="${OR_AGENT_ENV:-$HOME/.config/omniroute-agents/env}"
  if [[ ! -r "$envfile" ]]; then
    die "missing agent env file $envfile (need DPSK_KEY=...); refusing to launch"
  fi
  # shellcheck disable=SC1090
  DPSK_KEY="$(set -a; . "$envfile" >/dev/null 2>&1; echo "${DPSK_KEY:-}")"
  [[ -n "$DPSK_KEY" ]] || die "DPSK_KEY not set in $envfile"
  export DPSK_KEY
}

# ---------------------------------------------------------------------------
# Adaptive concurrency: never exceed floor(0.6 * free_MB / agent_peak_MB).
# ---------------------------------------------------------------------------
free_mem_mb() {
  # Columns of `free -m`: total used free shared buff/cache available.
  free -m 2>/dev/null | awk '/^Mem:/{print $7; exit}'
}

compute_safe() {
  local want="$1" free_mb safe
  free_mb="$(free_mem_mb)"
  if [[ -z "$free_mb" ]]; then
    log "WARNING: could not read free memory; falling back to OR_AGENTS=$want"
    echo "$want"; return
  fi
  # floor(0.6 * free_mb / peak), at least 1
  safe=$(( (60 * free_mb) / (100 * OR_AGENT_PEAK_MB) ))
  (( safe < 1 )) && safe=1
  if (( safe < want )); then
    log "memory gate: ${free_mb}MB free, peak ${OR_AGENT_PEAK_MB}MB/agent -> safe=$safe (< requested $want)"
  else
    log "memory gate: ${free_mb}MB free, peak ${OR_AGENT_PEAK_MB}MB/agent -> safe=$safe (>= requested $want)"
  fi
  echo "$safe"
}

# ---------------------------------------------------------------------------
# Stall watchdog: kills $1 (pid) if its log file $2 stops growing.
# Returns via global STALL_LAST_OUTPUT.
# ---------------------------------------------------------------------------
STALL_LAST_OUTPUT=""
watch_and_kill_on_stall() {
  local pid="$1" logfile="$2" deadline="$3"
  local last_size=0 stable=0
  while kill -0 "$pid" 2>/dev/null; do
    if [[ -f "$logfile" ]]; then
      local size
      size=$(stat -c%s "$logfile" 2>/dev/null || echo 0)
      if (( size == last_size )); then
        stable=$((stable + 5))
      else
        stable=0
        last_size="$size"
      fi
      if (( stable >= STALL_SECONDS )); then
        STALL_LAST_OUTPUT="$(tail -c 2000 "$logfile" 2>/dev/null || true)"
        log "STALL: task silent ${STALL_SECONDS}s; killing pid $pid"
        kill -TERM "$pid" 2>/dev/null
        sleep 5
        kill -KILL "$pid" 2>/dev/null
        echo "stalled"
        return
      fi
    fi
    (( $(date +%s) >= deadline )) && { echo "timeout"; return; }
    sleep 5
  done
  echo "exited"
}

# ---------------------------------------------------------------------------
# Run one task. Sets globals LAST_STATUS, LAST_EXIT, ATTEMPT for the caller.
# ---------------------------------------------------------------------------
run_one_task() {
  local task_id="$1" taskdir="$2" attempt="$3"
  local outdir="$taskdir/out"
  local logfile="$outdir/attempt-${attempt}.log"
  mkdir -p "$outdir"
  : > "$logfile"

  local container_name="pi-${task_id}-a${attempt}-$$"
  # pi needs a writable HOME to create auth.json/settings.json.lock (the image's
  # /home/node is read-only). Point HOME at the /home/agent tmpfs and seed its
  # .pi/agent config from the baked-in image config. The key stays in env only.
  # bash -c <script> <name> <arg1>... : <name> becomes $0 and <arg1> the first
  # real positional ($1). Using sh with only a name would leave "$@" empty and
  # /entry.sh would exec pi with no prompt. (Root cause of the wave-1 rc=1s.)
  local inner='set -eu
    mkdir -p /home/agent/.pi/agent
    cp /home/node/.pi/agent/models.json /home/agent/.pi/agent/models.json
    cp /home/node/.pi/agent/settings.json /home/agent/.pi/agent/settings.json 2>/dev/null || true
    unset HTTPS_PROXY HTTP_PROXY ALL_PROXY https_proxy http_proxy all_proxy
    exec /entry.sh "$1"'
  local prompt
  prompt="$(cat "$taskdir/TASK.md")"
  local cmd=(
    podman run --rm --name "$container_name"
      --network none --read-only --cap-drop all
      --security-opt no-new-privileges --userns keep-id
      --pids-limit 256 --memory "$OR_MEM" --cpus 1
      --timeout "$TASK_TIMEOUT"
      --tmpfs /tmp:rw,size=256m --tmpfs /home/agent:rw,size=256m
      -v "$taskdir":/work:rw
      -v "$SNAPSHOT_DIR":/upstream:ro
      -v "${HOME}/.local/lib/node_modules":/opt/pi_modules:ro
      -v "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/or-agent.sock":/run/or.sock
      -e HOME=/home/agent
      -e DPSK_KEY
      "$IMAGE"
      sh -c "$inner" sh "$prompt"
  )

  if (( DRY_RUN )); then
    LAST_STATUS="dry-run"; LAST_EXIT=0
    printf 'DRY-RUN task=%s attempt=%s snapshot=%s image=%s mem=%s timeout=%ss\n' \
      "$task_id" "$attempt" "$SNAPSHOT_REF" "$IMAGE" "$OR_MEM" "$TASK_TIMEOUT" >&2
    printf '  CMD: %s\n' "$(printf '%q ' "${cmd[@]}")" >&2
    return
  fi

  log "launch task=$task_id attempt=$attempt container=$container_name"
  "${cmd[@]}" > "$logfile" 2>&1 &
  local pid=$!
  local deadline=$(( $(date +%s) + TASK_TIMEOUT ))

  STALL_LAST_OUTPUT=""
  local outcome
  outcome="$(watch_and_kill_on_stall "$pid" "$logfile" "$deadline")"

  local rc=0
  if kill -0 "$pid" 2>/dev/null; then
    wait "$pid"; rc=$?
  else
    wait "$pid" 2>/dev/null; rc=$?
  fi

  # Surface outputs the agent was asked to produce.
  local have_report=0 have_patch=0
  [[ -s "$outdir/REPORT.md" ]] && have_report=1
  [[ -s "$outdir/result.patch" ]] && have_patch=1

  case "$outcome" in
    stalled)
      LAST_STATUS="stalled"; LAST_EXIT=137
      LAST_STALL_NOTE="last output: ${STALL_LAST_OUTPUT:0:500}"
      ;;
    timeout)
      LAST_STATUS="timeout"; LAST_EXIT=124
      ;;
    exited)
      if (( rc == 0 && have_patch )); then
        LAST_STATUS="ok"; LAST_EXIT=0
      elif (( rc == 0 )); then
        LAST_STATUS="no_patch"; LAST_EXIT=1
      else
        LAST_STATUS="failed"; LAST_EXIT=$rc
      fi
      ;;
  esac
  export LAST_STALL_NOTE="${LAST_STALL_NOTE:-}"
}

# ---------------------------------------------------------------------------
# Process a single task dir with retry + blocked bookkeeping.
# ---------------------------------------------------------------------------
process_task() {
  local taskdir="$1"
  local task_id
  task_id="$(basename "$taskdir")"
  local outdir="$taskdir/out"
  mkdir -p "$outdir"

  if [[ ! -s "$taskdir/TASK.md" ]]; then
    log "skip $task_id: empty/missing TASK.md"
    return
  fi
  if [[ -f "$outdir/status.json" ]] && grep -q '"state": *"done"' "$outdir/status.json"; then
    log "skip $task_id: already done"
    return
  fi

  local attempt=1 status rc stall_note
  while (( attempt <= MAX_RETRIES + 1 )); do
    LAST_STATUS=""; LAST_EXIT=0; LAST_STALL_NOTE=""
    run_one_task "$task_id" "$taskdir" "$attempt"
    status="$LAST_STATUS"; rc="$LAST_EXIT"; stall_note="$LAST_STALL_NOTE"

    if [[ "$status" == "dry-run" ]]; then
      log "task=$task_id attempt=$attempt -> dry-run (would launch)"
      return
    fi
    if [[ "$status" == "ok" ]]; then
      write_status "$task_id" "$attempt" "$status" "$rc"
      log "task=$task_id attempt=$attempt -> $status"
      return
    fi

    log "task=$task_id attempt=$attempt -> $status (rc=$rc)${stall_note:+; $stall_note}"
    attempt=$((attempt + 1))
  done

  write_status_blocked "$task_id" "$MAX_RETRIES" "$status" "$rc" "$stall_note"
  log "task=$task_id marked BLOCKED after $MAX_RETRIES retries"
}

write_status() {
  local id="$1" attempt="$2" state="$3" rc="$4"
  cat > "$(task_out "$id")/status.json" <<EOF
{
  "task": "$id",
  "state": "$state",
  "attempts": $attempt,
  "exit_code": $rc,
  "finished_at": "$(date -Iseconds)"
}
EOF
}
write_status_blocked() {
  local id="$1" attempts="$2" state="$3" rc="$4" note="$5"
  {
    printf '{\n  "task": "%s",\n  "state": "blocked",\n  "attempts": %d,\n  "last_status": "%s",\n  "exit_code": %d,\n' \
      "$id" "$((attempts + 1))" "$state" "$rc"
    # escape the stall note crudely for JSON safety
    if [[ -n "$note" ]]; then
      printf '  "note": "%s",\n' "$(printf '%s' "$note" | tr -d '\000' | sed 's/\\/\\\\/g; s/"/\\"/g' | tr '\n' ' ')"
    fi
    printf '  "finished_at": "%s"\n}\n' "$(date -Iseconds)"
  } > "$(task_out "$id")/status.json"
}
task_out() { echo "$QUEUE_DIR/$1/out"; }

# ---------------------------------------------------------------------------
# Discover pending tasks.
# ---------------------------------------------------------------------------
mapfile -t TASKS < <(find "$QUEUE_DIR" -mindepth 1 -maxdepth 1 -type d -printf '%p\n' 2>/dev/null | sort)
if (( ${#TASKS[@]} == 0 )); then
  die "no task dirs under $QUEUE_DIR"
fi

log "queue: ${#TASKS[@]} task(s); image=$IMAGE snapshot=$SNAPSHOT_REF"
load_key

WANT="$OR_AGENTS"
SAFE="$(compute_safe "$WANT")"
N=$(( WANT < SAFE ? WANT : SAFE ))
log "concurrency: OR_AGENTS=$WANT -> launching N=$N"

# Snapshot existence check (mount source).
if (( ! DRY_RUN )) && [[ ! -d "$SNAPSHOT_DIR" ]]; then
  die "snapshot dir $SNAPSHOT_DIR missing (expected an exported snapshot at a pinned SHA)"
fi

if (( DRY_RUN )); then
  log "--- DRY RUN: no containers will be launched ---"
  for t in "${TASKS[@]}"; do
    [[ -s "$t/TASK.md" ]] || continue
    process_task "$t"
  done
  log "--- DRY RUN complete ---"
  exit 0
fi

export -f run_one_task process_task write_status write_status_blocked task_out \
         watch_and_kill_on_stall free_mem_mb compute_safe load_key log
export QUEUE_DIR SNAPSHOT_DIR SNAPSHOT_REF IMAGE OR_AGENTS OR_AGENT_PEAK_MB OR_MEM \
       TASK_TIMEOUT STALL_SECONDS MAX_RETRIES DRY_RUN DPSK_KEY XDG_RUNTIME_DIR

printf '%s\n' "${TASKS[@]}" | xargs -n1 -P "$N" -I{} bash -c '
  export -f run_one_task process_task write_status write_status_blocked task_out \
           watch_and_kill_on_stall free_mem_mb compute_safe load_key log
  process_task "$1"
' _ {}

log "all tasks processed"
