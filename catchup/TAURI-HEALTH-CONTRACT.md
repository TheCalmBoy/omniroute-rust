# Tauri shell ↔ gateway health + shutdown contract

Backend side implemented by eris (branch `catchup/swarm-health-identity`).
Shell side (`src-tauri/`, Eli's) implements the "shell must" items; until
then the shell still works — it just trusts any 200, as before.

## Health identity

A bare 200 on `/healthz` proves only that *something* listens on the port
(another dev server, a stale process, …). The gateway now identifies
itself on every health response:

- Headers (always, incl. `HEAD /healthz`, `/readyz`, `/livez`,
  `/api/health`):
  - `x-omniroute-service: omniroute-rust`
  - `x-omniroute-version: <Cargo.toml version, e.g. 1.2.3>`
  - `x-omniroute-instance-id: <uuid>` — minted once per process, stable
    until exit; a changed value means restart or a different process now
    owns the port.
- Body: unchanged `ok\n` for plain probes (backward compatible). With
  `Accept: application/json`, `GET /healthz` (and `/readyz`) returns:

  ```json
  {"ok":true,"status":"ok","service":"omniroute-rust",
   "version":"1.2.3","instance_id":"<uuid>"}
  ```

  `/api/health` carries the same fields (`"status":"healthy"`).

### Shell must

1. Probe with `Accept: application/json` (or read the identity headers
   from the plain response) and treat the gateway as healthy **only** if
   `service == "omniroute-rust"`. A 200 from anything else = port taken
   by a foreign process: surface that in the tray status, do not load
   the dashboard from it, do not kill it.
2. Record `instance_id` (+ `version`) of the instance the shell spawned
   or adopted. If a later probe shows a different `instance_id`, the
   gateway restarted or was replaced — re-adopt deliberately instead of
   assuming continuity. Version mismatch vs the shell's expected gateway
   version is worth a tray warning, not a hard failure.
3. Keep the probe timeout short (current 800 ms is fine); identity
   fields are in the first response, no extra round trip.

## SIGTERM shutdown

Gateway behaviour on SIGTERM/SIGINT (`omniroute serve`):

1. Stops accepting new connections immediately.
2. Drains in-flight requests for up to the grace period: **10 s**
   default, override `OMNIROUTE_SHUTDOWN_GRACE_SECONDS` (0–60).
3. After grace, force-closes remaining connections (long-lived SSE
   streams included), flushes persisted state, removes the pidfile,
   exits 0. Shutdown therefore always terminates — it can no longer
   hang forever on a streaming response.
4. A **second** SIGTERM/SIGINT during drain forces immediate exit
   (still flushing state first).

### Shell must

- After SIGTERM to a shell-spawned gateway, wait **at least 12 s**
  (grace 10 s + flush margin) before SIGKILL. The current 1.5 s grace
  in `stop_owned` SIGKILLs mid-drain and loses the final state flush —
  please raise it. If the shell ever sets
  `OMNIROUTE_SHUTDOWN_GRACE_SECONDS` when spawning, its wait must be
  that value + ~2 s.
- Exit code 0 after SIGTERM is the clean path (including forced-after-
  grace); don't count it as a crash for restart backoff when the shell
  initiated the stop.
