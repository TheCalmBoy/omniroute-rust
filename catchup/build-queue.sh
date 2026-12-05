#!/usr/bin/env bash
# catchup/build-queue.sh - generate Phase-1 code-map shards into catchup/queue/<id>/TASK.md
# Groups backend source files from the extracted EDGE snapshot into shards by
# directory family, prioritising the delta-hot families. Deterministic.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SNAP="$REPO_ROOT/catchup/snapshots/edge"
UP_SHA="e5853e435d2c3f613ef20f7d983e14bf0c318ac8"
OUT_ROOT="$REPO_ROOT/catchup/queue"
SHARD_SIZE="${SHARD_SIZE:-8}"
MAX_SHARDS="${MAX_SHARDS:-80}"

mkdir -p "$OUT_ROOT"

# Priority families (delta-hot first). Each entry: label<TAB>find-path-prefix
FAMILIES=(
  "translator	open-sse/translator"
  "transformer	open-sse/transformer"
  "shared	open-sse/shared"
  "mcp-server	open-sse/mcp-server"
  "handlers	open-sse/handlers"
  "executors	open-sse/executors"
)

emit_shard() {
  local label="$1" id="$2"; shift 2
  local taskdir="$OUT_ROOT/$id"
  mkdir -p "$taskdir/out"
  {
    echo "You are producing a structured code-map shard. Read ONLY the files listed under FILES below. Do not read anything else. Do not write outside /work/out."
    echo
    echo "FILES (read-only):"
    for f in "$@"; do echo "- /upstream/$f"; done
    echo
    cat <<'TEMPLATE'
OUTPUT: Write exactly one file to /work/out/shard.json with this shape:

{
  "shard": "<SHARD_ID>",
  "upstream_sha": "<UP_SHA>",
  "files": [
    {
      "path": "<path relative to repo root>",
      "purpose": "one line",
      "public_exports": ["exported symbol names"],
      "key_functions": [
        {"name": "...", "inputs": "...", "outputs": "...", "side_effects": "fs|network|db|timers|none"}
      ],
      "statefulness": "stateless|module-state|per-request",
      "depends_on": ["modules this file imports"],
      "notable_behaviors": ["error paths, retries, fallbacks, edge cases you see in code"]
    }
  ]
}

RULES:
- JSON only in out/shard.json. No markdown fences. No trailing commas.
- Set "shard" to <SHARD_ID> and "upstream_sha" to <UP_SHA> verbatim.
- Be specific and cite actual symbol names, not descriptions.
- If a file has no exports, list the functions/classes it defines that other files use.
- If a file is huge, still include it but keep key_functions to the top 12 by importance.
- After writing the file, reply with exactly: SHARD_DONE <path> <json_bytes>
TEMPLATE
  } | sed -e "s|<UP_SHA>|$UP_SHA|g" -e "s|<SHARD_ID>|$id|g" > "$taskdir/TASK.md"
  echo "queued $id ($# files, family=$label)"
}

total=0
for entry in "${FAMILIES[@]}"; do
  label="${entry%%	*}"; prefix="${entry#*	}"
  mapfile -t files < <(cd "$SNAP" && find "$prefix" -type f \( -name '*.ts' -o -name '*.js' -o -name '*.json' \) \
      ! -name '*.test.ts' ! -name '*.spec.ts' ! -path '*/node_modules/*' ! -path '*/vendor/*' 2>/dev/null | sort)
  n=${#files[@]}
  [[ $n -eq 0 ]] && continue
  echo "family $label: $n files -> $(( (n + SHARD_SIZE - 1) / SHARD_SIZE )) shards"
  i=0
  while (( i < n )); do
    (( total >= MAX_SHARDS )) && break 2
    chunk=("${files[@]:i:SHARD_SIZE}")
    id="cm-${label}-$(printf '%03d' $(( i / SHARD_SIZE + 1 )))"
    emit_shard "$label" "$id" "${chunk[@]}"
    total=$(( total + 1 ))
    i=$(( i + SHARD_SIZE ))
  done
done
echo "TOTAL shards queued: $total"
