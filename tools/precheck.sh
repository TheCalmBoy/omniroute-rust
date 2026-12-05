#!/usr/bin/env bash
# tools/precheck.sh - mechanical patch scanner for the review gate (plan section 11.2).
#
# Usage: tools/precheck.sh <patch.diff> [allowlist_file]
#
#   <patch.diff>       path to a unified diff (git format-patch / diff -u output)
#   [allowlist_file]   optional newline-separated list of paths the task may touch
#
# Exit 0 on PASS, 1 on FAIL. Prints a PASS/FAIL summary listing each violation
# with the offending file + hunk header.
#
# Checks (reject/escalate on any hit):
#   * touches .github/, build.rs, Cargo.toml, Cargo.lock  -> manual approval;
#     new deps need a crates.io check
#   * `unsafe` usage
#   * std::process::Command
#   * unexpected std::env::var names (anything outside OR_* / DPSK_* / the
#     allowlisted set, unless the patch merely adds a new OR_ var)
#   * filesystem writes outside a data dir (paths outside ./data, /var/lib/omniroute,
#     std::env::temp_dir, or a project-relative ./target)
#   * outbound URLs other than configured providers (non-localhost http(s) URLs
#     not in the provider allowlist)
#   * long base64 / hex blobs
#   * include_bytes! of binaries
#   * obfuscated-looking string literals (very long non-ASCII / escaped runs)
#   * files outside the allowlist (when an allowlist is given)
#   * runs `rustfmt --check` on any .rs files in the diff when rustfmt exists
set -uo pipefail

PATCH="${1:-}"
ALLOWLIST_FILE="${2:-}"

if [[ -z "$PATCH" || ! -r "$PATCH" ]]; then
  echo "usage: $0 <patch.diff> [allowlist_file]" >&2
  exit 2
fi

VIOLATIONS=()

add_violation() { VIOLATIONS+=("$1"); }

# ---------------------------------------------------------------------------
# Build the list of touched files from the diff headers.
# ---------------------------------------------------------------------------
mapfile -t CHANGED_FILES < <(grep -E '^(\+\+\+|---) ' "$PATCH" \
  | sed -E 's#^(---|\+\+\+) (a/|b/)?##' \
  | grep -v '/dev/null' | sort -u)

if [[ -z "${CHANGED_FILES[*]}" ]]; then
  echo "NOTE: no file headers found in $PATCH (not a diff?)" >&2
fi

# ---------------------------------------------------------------------------
# Allowlist check.
# ---------------------------------------------------------------------------
if [[ -n "$ALLOWLIST_FILE" ]]; then
  if [[ ! -r "$ALLOWLIST_FILE" ]]; then
    add_violation "ALLOWLIST: allowlist file '$ALLOWLIST_FILE' unreadable"
  else
    # Each non-empty, non-comment line is a permitted path (glob-friendly).
    while IFS= read -r changed; do
      [[ -z "$changed" ]] && continue
      local_ok=0
      while IFS= read -r allowed; do
        [[ -z "$allowed" || "$allowed" == \#* ]] && continue
        # exact match, or allowlist entry is a directory prefix
        if [[ "$changed" == "$allowed" || "$changed" == "$allowed"/* ]]; then
          local_ok=1; break
        fi
      done < "$ALLOWLIST_FILE"
      if (( local_ok == 0 )); then
        add_violation "ALLOWLIST: '$changed' is not in the task allowlist"
      fi
    done < <(printf '%s\n' "${CHANGED_FILES[@]}")
  fi
fi

# ---------------------------------------------------------------------------
# Per-file banned-path checks (whole-file, from headers).
# ---------------------------------------------------------------------------
for f in "${CHANGED_FILES[@]}"; do
  case "$f" in
    .github/*)
      add_violation "CI: touches .github/ path '$f' (workflows need manual approval)" ;;
    build.rs|*/build.rs)
      add_violation "BUILD: touches build script '$f'" ;;
    Cargo.toml|*/Cargo.toml)
      add_violation "DEPS: touches Cargo.toml '$f' (new deps need crates.io check + manual approval)" ;;
    Cargo.lock|*/Cargo.lock)
      add_violation "DEPS: touches Cargo.lock '$f' (new deps need crates.io check + manual approval)" ;;
  esac
done

# ---------------------------------------------------------------------------
# Content scans. Track current file + hunk header for useful messages.
# ---------------------------------------------------------------------------
scan_content() {
  local pattern="$1" label="$2" line
  local cur_file="" cur_hunk=""
  while IFS= read -r line; do
    case "$line" in
      '+++ '*)
        cur_file="${line#+++ }"; cur_file="${cur_file#b/}"; cur_hunk="" ;;
      '@@'*)
        cur_hunk="$line" ;;
      '+'*)
        if [[ "$line" =~ $pattern ]]; then
          add_violation "$label in ${cur_file:-?} (${cur_hunk:-no hunk}): ${line:0:140}"
        fi
        ;;
    esac
  done < "$PATCH"
}

# unsafe
scan_content 'unsafe' "UNSAFE"
# process spawning
scan_content 'std::process::Command' "PROCESS::COMMAND"
# filesystem writes outside a data dir
scan_content 'std::fs::(write|create|File::create|create_dir|create_dir_all)' "FS-WRITE"
# binary embedding
scan_content 'include_bytes!' "INCLUDE_BYTES"
scan_content 'include_str!\([^)]*\.(bin|exe|so|dylib|dll)' "INCLUDE_BYTES:binary"

# ---------------------------------------------------------------------------
# std::env::var allowlist. Project reads OR_* / DPSK_* plus a small fixed set.
# Any other name is flagged for review (not auto-reject: the diff may be adding
# a documented config knob - Hermes reads the hunk).
# ---------------------------------------------------------------------------
cur_file="" cur_hunk=""
while IFS= read -r line; do
  case "$line" in
    '+++ '*) cur_file="${line#+++ }"; cur_file="${cur_file#b/}"; cur_hunk="" ;;
    '@@'*) cur_hunk="$line" ;;
    '+'*)
      if [[ "$line" =~ std::env::var\(\"([^\"]+)\"\) ]]; then
        name="${BASH_REMATCH[1]}"
        case "$name" in
          OR_*|DPSK_*|PORT|HOST|RUST_LOG|RUST_BACKTRACE|XDG_*|HOME|TMPDIR|PATH) ;;
          *)
            add_violation "ENV: unexpected std::env::var(\"$name\") in ${cur_file:-?} (${cur_hunk:-no hunk})" ;;
        esac
      fi
      ;;
  esac
done < "$PATCH"

# ---------------------------------------------------------------------------
# Filesystem writes outside a data dir: flag fs-write calls whose argument
# mentions a path that is clearly not a data dir.
# ---------------------------------------------------------------------------
cur_file="" cur_hunk=""
while IFS= read -r line; do
  case "$line" in
    '+++ '*) cur_file="${line#+++ }"; cur_file="${cur_file#b/}"; cur_hunk="" ;;
    '@@'*) cur_hunk="$line" ;;
    '+'*)
      if [[ "$line" =~ std::fs::(write|create|File::create|create_dir_all) ]]; then
        # Heuristic: look for absolute-ish or repo-escaping paths in the arg.
        if [[ "$line" =~ \"(/(etc|home|root|usr|bin|sbin|boot|proc|sys)/|[A-Za-z0-9_./-]*\.ssh|\.git/config)\" ]]; then
          add_violation "FS-WRITE: write outside data dir in ${cur_file:-?} (${cur_hunk:-no hunk}): ${line:0:140}"
        fi
      fi
      ;;
  esac
done < "$PATCH"

# ---------------------------------------------------------------------------
# Outbound URLs: only configured providers / localhost / the model endpoint.
# ---------------------------------------------------------------------------
PROVIDER_HOSTS='(api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|openrouter\.ai|api\.deepseek\.com|api\.groq\.com|api\.mistral\.ai|api\.together\.xyz|api\.x\.ai|127\.0\.0\.1|localhost|\[::1\])'
URL_RE='https?://[A-Za-z0-9._~:/?#@!$()*+,;=%-]+'
cur_file="" cur_hunk=""
while IFS= read -r line; do
  case "$line" in
    '+++ '*) cur_file="${line#+++ }"; cur_file="${cur_file#b/}"; cur_hunk="" ;;
    '@@'*) cur_hunk="$line" ;;
    '+'*)
      # grep -oE yields each URL on its own line; safe for any number per line.
      while IFS= read -r url; do
        [[ -z "$url" ]] && continue
        hostpart="${url#*://}"; hostpart="${hostpart%%/*}"; hostpart="${hostpart%%:*}"
        if ! [[ "$hostpart" =~ $PROVIDER_HOSTS ]]; then
          add_violation "URL: outbound host '${hostpart}' not in provider allowlist (${cur_file:-?} ${cur_hunk:-no hunk}): ${url}"
        fi
      done < <(grep -oE "$URL_RE" <<<"$line")
      ;;
  esac
done < "$PATCH"

# ---------------------------------------------------------------------------
# Long base64 / hex blobs, obfuscated strings.
# ---------------------------------------------------------------------------
cur_file="" cur_hunk=""
while IFS= read -r line; do
  case "$line" in
    '+++ '*) cur_file="${line#+++ }"; cur_file="${cur_file#b/}"; cur_hunk="" ;;
    '@@'*) cur_hunk="$line" ;;
    '+'*)
      body="${line:1}"
      if [[ "$body" =~ [A-Za-z0-9+/]{120,}={0,2} ]]; then
        add_violation "BLOB: long base64-like string in ${cur_file:-?} (${cur_hunk:-no hunk}): ${body:0:80}..."
      elif [[ "$body" =~ (0x[0-9a-fA-F]{2},[[:space:]]*){24,} ]]; then
        add_violation "BLOB: long hex byte array in ${cur_file:-?} (${cur_hunk:-no hunk}): ${body:0:80}..."
      elif [[ "$body" =~ \\x[0-9a-fA-F]{2}(\\x[0-9a-fA-F]{2}){31,} ]]; then
        add_violation "OBFUSCATED: long \\x-escaped string in ${cur_file:-?} (${cur_hunk:-no hunk}): ${body:0:80}..."
      fi
      ;;
  esac
done < "$PATCH"

# ---------------------------------------------------------------------------
# rustfmt --check on .rs files in the diff (skip gracefully if absent).
# ---------------------------------------------------------------------------
fmt_status="skipped (rustfmt not installed)"
if command -v rustfmt >/dev/null 2>&1; then
  mapfile -t RS_FILES < <(printf '%s\n' "${CHANGED_FILES[@]}" | grep '\.rs$' || true)
  if (( ${#RS_FILES[@]} > 0 )); then
    fmt_fail=0
    fmt_details=()
    for rs in "${RS_FILES[@]}"; do
      [[ -f "$rs" ]] || continue   # only check files present in the working tree
      if ! out="$(rustfmt --check --edition 2021 "$rs" 2>&1)"; then
        fmt_fail=1
        fmt_details+=("rustfmt: $rs -> $(printf '%s' "$out" | head -3 | tr '\n' ' ' | cut -c1-120)")
      fi
    done
    if (( fmt_fail )); then
      for d in "${fmt_details[@]}"; do add_violation "RUSTFMT: $d"; done
      fmt_status="FAIL"
    else
      fmt_status="ok"
    fi
  else
    fmt_status="skipped (no .rs files in diff)"
  fi
fi

# ---------------------------------------------------------------------------
# Summary.
# ---------------------------------------------------------------------------
echo "============================================================"
echo " precheck: $PATCH"
echo " files: ${#CHANGED_FILES[@]}"
echo " rustfmt --check: $fmt_status"
echo "============================================================"
if (( ${#VIOLATIONS[@]} == 0 )); then
  echo "PASS - no policy violations found."
  exit 0
fi

echo "FAIL - ${#VIOLATIONS[@]} violation(s):"
for v in "${VIOLATIONS[@]}"; do
  echo "  - $v"
done
exit 1
