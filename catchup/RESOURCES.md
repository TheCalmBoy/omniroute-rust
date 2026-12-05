# RESOURCES — per-wave measurements

Target: idle RSS ≤ 150 MB (process-tree VmRSS sum), low idle CPU.

Format: | wave | sha | harness | idle RSS | loaded RSS | peak RSS | idle CPU | run URL | verdict |

NOTE: Rows below are LOCAL pilot probes of the pi-sandbox agents, NOT GitHub Actions measurements of the omniroute binary. The Actions resource-gate workflow has not run yet. The 150 MB target applies to the Rust binary, not to the Pi sandbox.

| wave | sha | harness | idle RSS | loaded RSS | peak RSS | idle CPU | run URL | verdict |
|------|-----|---------|----------|------------|----------|----------|---------|---------|
| pilot (pi-sandbox agent, 3-file shard) | n/a (sandbox probe) | catchup/sandbox@03:35 +03:30 | not measured | 112 MB VmRSS | 126 MB VmHWM | n/a | local podman, session proc_dfc663673640 | pilot only — informs fan-out concurrency, not a binary measurement |

## Concurrency sizing from the pilot
- Per-agent peak RSS ≈ 126 MB. Cores = 8. Load avg during pilot = 3.4–5.1.
- Safe fan-out = min(RAM cap 21, plan cap 25, cores cap ~4) = **4**.

## Next rows needed
- Actions resource-gate workflow row for the current catchup/main SHA (cb848d9): idle RSS, loaded RSS, idle CPU. Build this harness when Phase 1 finishes.
