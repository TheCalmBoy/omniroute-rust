# Executors / providers feature-parity ledger seed

Compares upstream provider/executor files (154 non-test executor-related files under
`open-sse/executors/`, `open-sse/handlers/chatCore/`, `open-sse/services/`) and the upstream
provider id universe (`src/shared/constants/providers.ts`, 160 ids) against the fork's
executor module (`src/upstream/executor.rs`, `src/upstream/bun.rs`) and provider catalog
(`src/registry.rs`).

- **Fork architecture:** no `trait Executor`/`trait Provider`. Dispatch is a concrete
  `UpstreamClient` + `Format`-driven match; providers are *data* (`RegistryEntry`), not types.
  `src/upstream/executor.rs` (499 LOC, `execute()` via reqwest/rustls) + `src/upstream/bun.rs`
  (2569 LOC, BoringSSL/Bun-fingerprint transport for the OpenCode free lane + proxy egress pool).
  Provider catalog: **147 built-in `entry()` providers** + 91 aliases + dynamic
  `openai-compatible-*` / `anthropic-compatible-*` / `anthropic-compatible-cc-*` registration.
- **Upstream architecture:** per-provider executor + capability modules. Distinct transports for
  web-session/cookie providers, OAuth device flows, local runtimes, and hyperscalers.
- Detailed per-provider table: see `providers.seed.md` (LLM-derived, 160 rows).

## Executor capability modules present upstream (not in fork)

| upstream capability | evidence file(s) | fork_status | note | conf |
|---|---|---|---|---|
| base executor (header build, retry, cycle guard, SSRF guard, WAF retry, camelCase sanitize, effort mapping) | `open-sse/handlers/chatCore/executorHelpers.ts`, `executorClientHeaders.ts`, `executorProxy.ts` | partial | fork `build_upstream_request` covers url+headers+retry, but no SSRF/WAF-retry guards | high |
| chatgpt-web executor adapter | `open-sse/utils/chatgptWebExecutorAdapter.ts` | missing | web-session transport | med |
| session-pool web executor wrapper | `open-sse/services/sessionPool/webExecutorWrapper.ts` | missing | fork has account round-robin, no web-session pool | med |
| chaos executor (fault injection) | `src/lib/chaos/chaosExecutor.ts` | missing | no chaos testing surface | med |
| skills executor | `src/lib/skills/executor.ts` | missing | no skills subsystem | med |
| m365 executor output | `open-sse/executors/m365ExecutorOutput.ts` | missing | copilot-m365 web | med |
| compression eval model client | `open-sse/services/compression/eval/executorModelClient.ts` | missing | fork compresses but has no eval-client | med |

## Provider gap counts (from providers.seed.md)

- **parity:** 31 upstream provider ids have a real fork endpoint (built-in entry or alias).
- **partial:** 2 (`dahl` free-token tier; 1 other).
- **missing:** 127 upstream provider ids have no fork id/alias.
  - ~24 are **cloud-agent / web-session providers** needing OAuth or cookie-session transport
    (the fork's biggest structural gap): `chatgpt-web`, `grok-web`, `deepseek-web`,
    `copilot-web`, `copilot-m365-web`, `blackbox-web`, `perplexity-web`, `muse-spark-web`,
    `cline`, `clinepass`, `kilocode`, `auggie`, `cursor`, `qoder`, `codebuddy-cn/intl`,
    `kimi-coding`, `xkiro`, `zcode`, `cloudcode-one`, `poixe-ai`, `veoaifree-web`.
  - ~11 are **cloud hyperscalers**: `azure-openai`, `azure-ai`, `bedrock`, `vertex`,
    `vertex-partner`, `watsonx`, `oci`, `sap`, `datarobot`, `databricks`(partial), `clarifai`.
  - ~13 are **local runtimes**: `ollama-local`, `llama-cpp`, `llamafile`, `vllm`, `triton`,
    `xinference`, `lm-studio`, `mlx-gemma`, `mlx-qwen`, `mnn-ai`, `oobabooga`, `docker-model-runner`,
    `opencode-server`.
  - remainder are aggregator / hosted API-key gateways (95).

## What's missing structurally

The fork's single `execute()`/`execute_free_lane()` path handles API-key + Bun free-lane
transports only. To reach parity it needs: (1) an OAuth/device-flow transport, (2) a
web-session/cookie transport, (3) per-provider probes (quota/usage/health) beyond
`usage_probe::UsageProbe`.
