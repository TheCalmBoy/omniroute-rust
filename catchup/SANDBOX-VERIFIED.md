# Sandbox Verified: localhost/pi-sandbox:1

Build dir: `/tmp/pi-sandbox` (Containerfile + entry.sh). Base: `docker.io/library/node:22-slim`.

## Image

- ID: `sha256:2d4a9acbbf3e432f3b0876ea56a7cc034eb25d65571e8908e36831c606fb9983`
- Tag: `localhost/pi-sandbox:1`
- Packages: socat, git, ripgrep, ca-certificates, jq, curl
- Non-root user `agent`, WORKDIR `/work`, readonly rootfs + tmpfs `/tmp` and `/home/agent`

## Pi CLI

Not installed. No offline package available (registry is not reachable from the build host network), so the image validates isolation only. Pi wiring deferred per plan note.

## Bridge

- Socket path: `/run/user/1000/or-agent.sock` (mode 600, owner pedi)
- Command: `socat UNIX-LISTEN:$XDG_RUNTIME_DIR/or-agent.sock,fork,mode=600 TCP:127.0.0.1:20128`
- Background PID: 46550 (Hermes session `proc_c748d7c29adf`)
- OmniRoute service on 127.0.0.1:20128 was NOT touched.

## Smoke test (exact output)

Command flags: `--rm --network none --read-only --cap-drop all --security-opt no-new-privileges --userns keep-id --pids-limit 256 --memory 512m --cpus 1 --timeout 120 --tmpfs /tmp:rw,size=64m --tmpfs /home/agent:rw,size=64m -v $XDG_RUNTIME_DIR/or-agent.sock:/run/or.sock --env-file=/dev/stdin` (DPSK_KEY piped via stdin).

```
OUTBOUND-BLOCKED
agent
node
1
{"object":"list","data":[{"id":"DPSK-B","object":"model","created":1796428285,"owned_by":"combo","permission":[],"root":"DPSK-B","parent":null,"context_length":198000,"max_input_tokens":198000,"capabi
```

## Checks

| Check | Result |
| --- | --- |
| Outbound blocked (`curl https://example.com` fails, network none) | PASS |
| No host home dirs under `/home` (only `agent`, plus `node` from base image) | PASS |
| Bridge reachable, model list returns DPSK-B | PASS |
| Key delivered without leaking (env grep count = 1, value not printed) | PASS |

No key value recorded in this file or in `/tmp/pi-sandbox/smoke.log` beyond the literal string `DPSK_KEY`.
