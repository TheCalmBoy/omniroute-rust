# Pi sandbox (Podman) + Codex host — VERIFIED

Date: 2026-12-05

## Result summary

| Goal | Status |
|---|---|
| Pi coding agent v1.8.0 runs inside `localhost/pi-sandbox:1` via **mounted host node_modules** (no npm install) | ✅ |
| Pi `--version` in-container → `1.8.0` | ✅ |
| Pi serves **DPSK-B** round-trip through the bridge (`/run/or.sock` → host 127.0.0.1:20128 OmniRoute) | ✅ |
| Codex CLI on host | ✅ `0.171.0-alpha.13.2` |
| Codex active account | `itmightbepedi@gmail.com` (usage ~1%) |

## Pi sandbox round-trip (worked)

The container image already ships Pi + a `models.json` (omniroute → `http://127.0.0.1:20128/v1`, key `${DPSK_KEY}`)
and an `entry.sh` that starts `socat TCP-LISTEN:20128 … UNIX-CONNECT:/run/or.sock` (needed because `--network none`).

Key fix: Pi runs as `node` with `HOME=/home/node` (read-only in image). Point `HOME` at the writable
`/home/agent` tmpfs and seed its `models.json` from the image config so Pi can create `.pi/agent/auth.json`.
The API key never touches disk — it comes from the `DPSK_KEY` env var.

```sh
export $(grep -x 'DPSK_KEY=.*' ~/.config/omniroute-agents/env)   # loads DPSK_KEY, never echoed

podman run --rm --network none --read-only --cap-drop all \
  --security-opt no-new-privileges --userns keep-id \
  --pids-limit 256 --memory 512m --cpus 1 \
  --tmpfs /tmp:rw,size=128m --tmpfs /home/agent:rw,size=128m \
  -v $XDG_RUNTIME_DIR/or-agent.sock:/run/or.sock \
  -v /home/pedi/.local/lib/node_modules:/opt/pi_modules:ro \
  -e HOME=/home/agent -e DPSK_KEY \
  --entrypoint sh localhost/pi-sandbox:1 -c '
    set -eu
    [ -S /run/or.sock ] && socat TCP-LISTEN:20128,bind=127.0.0.1,fork,reuseaddr UNIX-CONNECT:/run/or.sock &
    i=0; while [ $i -lt 50 ]; do socat -u /dev/null TCP:127.0.0.1:20128 2>/dev/null && break; i=$((i+1)); sleep 0.1; done
    mkdir -p /home/agent/.pi/agent
    cp /home/node/.pi/agent/models.json /home/agent/.pi/agent/models.json
    exec node /opt/pi_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js \
      --print --no-session --approve --provider omniroute --model DPSK-B "<PROMPT>"
  '
```

### Proofs

- Version (mount host node_modules, container node v22.23.5):
  `node /opt/pi_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js --version` → **`1.8.0`**
- Model id round-trip, prompt "Reply with ONLY your model id" → **`DPSK-B`**
- Real inference, prompt "What is 17*23? Reply with only the number." → **`391`** (correct; proves genuine
  completion through the bridge, not config echo)

### Bridge endpoint check (host, key redacted)

`curl --unix-socket $XDG_RUNTIME_DIR/or-agent.sock http://127.0.0.1:20128/v1/models` →
`{"data":[{"id":"DPSK-B", ... "context_length":198000, "capabilities":{"tool_calling":true,"reasoning":true}}]}`

## Codex host path (worked)

- Binary: `/usr/lib/chatgpt/resources/codex` (aliased on PATH as `codex`).
- Version: `codex-cli 0.171.0-alpha.13.2`.
- Active account (`codex-auth list --active`): **`itmightbepedi@gmail.com`**.
- Probe: `proxychains4 -q codex exec --skip-git-repo-check 'reply with only: READY'` → **`READY`**
  (model `gpt-6-luna`, provider openai, 18,581 tokens).
- No usage-limit switch was needed; several duck.com accounts remain at 0–6% as fallback.

## Notes

- Container image `localhost/pi-sandbox:1` (node:22-slim + socat/git/ripgrep/jq/curl, non-root `node`/`agent`,
  `entry.sh`). Host node is v26.7.0; the container's own node v22.23.5 runs the mounted host bundle fine
  (no host-node mount needed).
- The `${DPSK_KEY}` key material lives only in the env file (`~/.config/omniroute-agents/env`) and process
  env — never written to a mounted/read-only config dir.
