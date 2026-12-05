# Phase 2 feature-parity ledger seed

Fork (product): `omniroute-rust` @ `catchup/main` (Rust, ~44k LOC, 93 axum routes, JSON-only storage).
Upstream: `cheaper-inference/omniroute` @ edge `e5853e4` (`release/v3.8.55`, TypeScript, Next.js).

Method:
- **Mechanical diff** (grep / codemap reconciliation, no cargo): routes, executors (capability),
  translators, env vars, DB migrations, background jobs. Source of truth:
  `catchup/codemap/raw-upstream.json`, `catchup/codemap/FORK-CODEMAP.md`, `catchup/codemap/raw-fork.json`.
- **LLM (Codex, 1 call):** per-provider parity table -> `catchup/ledger/providers.seed.md` (160 rows).

fork_status: `parity` = fork has equivalent | `partial` = fork has some | `missing` = fork lacks it.
priority: high / med / low (Phase-2/4 ordering hint).

Counts: **295 items** - providers 160 | routes 90 | config-env 12 | db 12 | executors 7 |
translators 7 | background-jobs 7. By status: 258 missing | 31 parity | 6 partial.

Area files: `catchup/ledger/{providers,routes,executors,translators,config-db}.seed.md`


---

## Providers / executors (per-provider)

160 upstream provider ids -> fork status. Biggest structural gap: web-session/OAuth transports (chatgpt-web, grok-web, copilot-web, cline, cursor, ...) and cloud hyperscalers (bedrock, vertex, azure-openai, watsonx, ...). Full detail: catchup/ledger/providers.seed.md.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| aihorde | missing | high | upstream src/shared/constants/providers.ts (auth=no-auth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the anonymous endpoint/transport and provider-specific probe. [auth mode: no-auth] |
| blackbox-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| chatgpt-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| cline | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| clinepass | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| codebuddy-cn | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| codebuddy-intl | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| copilot-m365-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| copilot-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| cursor | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| dahl | partial | high | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | Fork exposes only its required Bearer-key endpoint; upstream also supports a free generated-token tier without signup. Evidence: src/registry.rs (fork); upstream src/shared/constan |
| deepseek-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| freebuff | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| grok-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| huggingchat | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| inner-ai | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| kilocode | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| kimi-coding | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| megabrain | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| muse-code | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| muse-spark-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| perplexity-web | missing | high | upstream src/shared/constants/providers.ts (auth=web-cookie, category=Cloud agent / web-session providers) | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. [auth mode: web-cookie] |
| qoder | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| renderhour | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| trae | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| veoaifree-web | missing | high | upstream src/shared/constants/providers.ts (auth=no-auth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the anonymous endpoint/transport and provider-specific probe. [auth mode: no-auth] |
| xai | partial | high | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | Fork has only the API-key xai entry; upstream also exposes a distinct OAuth account/refresh flow. Evidence: src/registry.rs (fork); upstream src/shared/constants/providers/oauth.ts |
| xai-oauth | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| xao | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| zed | missing | high | upstream src/shared/constants/providers.ts (auth=oauth, category=Cloud agent / web-session providers) | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. [auth mode: oauth] |
| auggie | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| azure-ai | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| azure-openai | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| bedrock | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| clarifai | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| datarobot | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| docker-model-runner | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| lemonade | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| llama-cpp | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| llamafile | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| lm-studio | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| mlx-gemma | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| mlx-qwen | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| oci | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| ollama-local | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| oobabooga | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| opencode-server | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| sap | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| triton | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| vertex | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| vertex-partner | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| vllm | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| watsonx | missing | med | upstream src/shared/constants/providers.ts (auth=apikey, category=Cloud hyperscalers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| xinference | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| zcode | missing | med | upstream src/shared/constants/providers.ts (auth=local, category=Local runtimes) | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. [auth mode: local] |
| agentrouter | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| agnes | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| aimlapi | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| alibaba-cn | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| anthropic-compatible- | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| anthropic-compatible-cc- | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| anyapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| atlascloud | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| auriko | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| azure | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| beatapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| black-forest-labs | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| chat-oripe | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| chatanywhere | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| cherryin | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| chutes | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| cloudcode-one | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| command-code | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| databricks | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| deapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| deepai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| demonroute | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| dxnt | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| electronhub | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| empower | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| eurouter | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| fal-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| fastrouter | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| fenayai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| firecrawl | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| freeinference | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| freepik | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| freetheai | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| g4f-gemini | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| g4f-groq | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| g4f-nvidia | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| g4f-ollama | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| g4f-pollinations | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| getgoapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| gitlawb | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| gitlawb-gmi | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| gizmo | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| google-pse-search | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| haiper | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| helixmind | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| helyxai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| heroku | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| jembatanai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| jina-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| kilo-gateway | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| kimi-coding-apikey | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| kiosapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| laozhang | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| leonardo | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| literouter | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| llm-kiwi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| llmgateway | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| logfare | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| lucidity | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| lyceum | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| magnific | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| meldport | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| minimax | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| mixlayer | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| mnn-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| modal | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| naga-ac | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| naga-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| nanobanana | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| neosantara | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| novita | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| onomeo | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| openai-compatible- | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| openrouter | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| opper | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| piapi | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| plugsky | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| poe | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| poixe-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| pollinations | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| recraft | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| replicate | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| runwayml | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| searxng-search | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| segmind | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| septor | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| shengsuanyun | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| snowflake | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| speka | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| stability-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| synthetic | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| tabitoken | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| thebai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| together | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| tokenharbor | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| tokenmarket | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| tokenreply | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| topaz | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| unifically | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| vercel-ai-gateway | parity | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Providers at parity) | — |
| voyage-ai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Other API-key providers with gaps) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| xkiro | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| y-api | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| zerolimitai | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |
| zylo-api | missing | low | upstream src/shared/constants/providers.ts (auth=apikey, category=Aggregator / hosted API-key providers) | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. [auth mode: apikey] |

---

## Executor capabilities

Upstream per-provider/capability executor modules vs the fork's single execute() + execute_free_lane() path.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| base-executor guards (SSRF/WAF-retry/cycle) | partial | high | open-sse/handlers/chatCore/executorHelpers.ts, executorClientHeaders.ts, executorProxy.ts | fork build_upstream_request covers url+headers+retry; lacks SSRF/WAF-retry guards |
| chaos executor | missing | med | src/lib/chaos/chaosExecutor.ts | fault-injection testing surface |
| chatgpt-web executor adapter | missing | med | open-sse/utils/chatgptWebExecutorAdapter.ts | web-session transport adapter |
| compression eval model client | missing | med | open-sse/services/compression/eval/executorModelClient.ts | fork compresses but has no eval-client |
| m365 executor output | missing | med | open-sse/executors/m365ExecutorOutput.ts | copilot-m365 web transport |
| session-pool web executor wrapper | missing | med | open-sse/services/sessionPool/webExecutorWrapper.ts | fork has account round-robin, no web-session pool |
| skills executor | missing | med | src/lib/skills/executor.ts | no skills subsystem |

---

## Translators

Upstream translator families (~213 non-CLI) vs fork src/translate/ (5 files, openai hub). Core wire formats are covered; helper layer and web-translators are not.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| audio translation | partial | high | open-sse/handlers/audioTranslation.ts | fork /v1/audio/translations is passthrough |
| openai<->claude helpers (deferred tools, web-search, output formats) | partial | high | open-sse/translator/helpers/claude*.ts (35 files) | fork openai_claude.rs covers core; lacks deferred tools, server web-search, output-format variants |
| openai<->gemini helpers (fn-param coercion, tool-id, sanitizer) | partial | high | open-sse/translator/helpers/gemini*.ts (29 files) | fork gemini.rs covers core; lacks coercion/sanitizer/trailing-model-turn |
| deepseek web tool binding | missing | med | open-sse/translator/deepseekWebTools.ts, deepseekWebToolBinding.ts | fork has deepseek provider, no web tool-binding translator |
| image/video part translation | missing | med | tests translator-ai-sdk-image-parts, translator-poe-image-only-user-turn | fork passes image/video through |
| maxTokens / schema coercion helpers | missing | med | open-sse/translator/helpers/maxTokensHelper.ts, schemaCoercion | no reusable helper layer; inlined in chat_core.rs |
| post-translation compression | missing | med | open-sse/handlers/chatCore/postTranslationCompression.ts | fork compresses inbound pre-dispatch only |

---

## HTTP route families

117 upstream api/<area> families vs the fork's 93 routes. The fork covers the model-inference core; the long tail of dashboard sub-systems is missing. Full table: catchup/ledger/routes.seed.md.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| api/cli-tools | missing | high | upstream src/app/api/cli-tools/**/route.ts (33 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 33 route file(s); no fork equivalent path |
| api/context | missing | high | upstream src/app/api/context/**/route.ts (14 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 14 route file(s); no fork equivalent path |
| api/gamification | missing | high | upstream src/app/api/gamification/**/route.ts (14 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 14 route file(s); no fork equivalent path |
| api/mcp | missing | high | upstream src/app/api/mcp/**/route.ts (7 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 7 route file(s); no fork equivalent path |
| api/memory | missing | high | upstream src/app/api/memory/**/route.ts (9 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 9 route file(s); no fork equivalent path |
| api/oauth | missing | high | upstream src/app/api/oauth/**/route.ts (19 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 19 route file(s); no fork equivalent path |
| api/plugins | missing | high | upstream src/app/api/plugins/**/route.ts (8 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 8 route file(s); no fork equivalent path |
| api/radar | missing | high | upstream src/app/api/radar/**/route.ts (18 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 18 route file(s); no fork equivalent path |
| api/skills | missing | high | upstream src/app/api/skills/**/route.ts (11 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 11 route file(s); no fork equivalent path |
| api/tools | missing | high | upstream src/app/api/tools/**/route.ts (35 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 35 route file(s); no fork equivalent path |
| api/tunnels | missing | high | upstream src/app/api/tunnels/**/route.ts (9 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 9 route file(s); no fork equivalent path |
| api/a2a | missing | med | upstream src/app/api/a2a/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/agent-skills | missing | med | upstream src/app/api/agent-skills/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/cli | missing | med | upstream src/app/api/cli/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/cloud | missing | med | upstream src/app/api/cloud/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/conductor | missing | med | upstream src/app/api/conductor/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/conversations | missing | med | upstream src/app/api/conversations/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/db-backups | missing | med | upstream src/app/api/db-backups/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/discovery | missing | med | upstream src/app/api/discovery/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/evals | missing | med | upstream src/app/api/evals/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/headroom | missing | med | upstream src/app/api/headroom/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/jobs | missing | med | upstream src/app/api/jobs/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/launch | missing | med | upstream src/app/api/launch/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/local | missing | med | upstream src/app/api/local/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/log-export | missing | med | upstream src/app/api/log-export/**/route.ts (6 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 6 route file(s); no fork equivalent path |
| api/modality-bridge | missing | med | upstream src/app/api/modality-bridge/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/monitoring | missing | med | upstream src/app/api/monitoring/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/playground | missing | med | upstream src/app/api/playground/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/pricing | missing | med | upstream src/app/api/pricing/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/provider-nodes | missing | med | upstream src/app/api/provider-nodes/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/resilience | missing | med | upstream src/app/api/resilience/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/teams | missing | med | upstream src/app/api/teams/**/route.ts (4 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 4 route file(s); no fork equivalent path |
| api/translator | missing | med | upstream src/app/api/translator/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| api/v0 | missing | med | upstream src/app/api/v0/**/route.ts (3 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 3 route file(s); no fork equivalent path |
| api/version-manager | missing | med | upstream src/app/api/version-manager/**/route.ts (6 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 6 route file(s); no fork equivalent path |
| api/webhooks | missing | med | upstream src/app/api/webhooks/**/route.ts (5 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 5 route file(s); no fork equivalent path |
| (dashboard) | missing | low | upstream src/app/(dashboard)/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| .well-known | missing | low | upstream src/app/.well-known/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| a2a | missing | low | upstream src/app/a2a/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/[...omnirouteApiCatchAll] | missing | low | upstream src/app/api/[...omnirouteApiCatchAll]/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching rou | upstream family with 1 route file(s); no fork equivalent path |
| api/acp | missing | low | upstream src/app/api/acp/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/assess | missing | low | upstream src/app/api/assess/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/chaos | missing | low | upstream src/app/api/chaos/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/codex | missing | low | upstream src/app/api/codex/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/compliance | missing | low | upstream src/app/api/compliance/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/copilot | missing | low | upstream src/app/api/copilot/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/cursor-cli | missing | low | upstream src/app/api/cursor-cli/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/dahl | missing | low | upstream src/app/api/dahl/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/db | missing | low | upstream src/app/api/db/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/docs | missing | low | upstream src/app/api/docs/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/fallback | missing | low | upstream src/app/api/fallback/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/free-models | missing | low | upstream src/app/api/free-models/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/free-provider-rankings | missing | low | upstream src/app/api/free-provider-rankings/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/github-skills | missing | low | upstream src/app/api/github-skills/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/guardrails | missing | low | upstream src/app/api/guardrails/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/init | missing | low | upstream src/app/api/init/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/intelligence | missing | low | upstream src/app/api/intelligence/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/internal | missing | low | upstream src/app/api/internal/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/issue-agent | missing | low | upstream src/app/api/issue-agent/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/key-templates | missing | low | upstream src/app/api/key-templates/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/middleware | missing | low | upstream src/app/api/middleware/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/model-capability-overrides | missing | low | upstream src/app/api/model-capability-overrides/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching ro | upstream family with 1 route file(s); no fork equivalent path |
| api/model-combo-mappings | missing | low | upstream src/app/api/model-combo-mappings/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/network | missing | low | upstream src/app/api/network/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/omniroute | missing | low | upstream src/app/api/omniroute/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/openapi | missing | low | upstream src/app/api/openapi/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/policies | missing | low | upstream src/app/api/policies/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/provider-metrics | missing | low | upstream src/app/api/provider-metrics/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/provider-models | missing | low | upstream src/app/api/provider-models/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/provider-stats | missing | low | upstream src/app/api/provider-stats/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/proxy-fallback | missing | low | upstream src/app/api/proxy-fallback/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/rate-limit | missing | low | upstream src/app/api/rate-limit/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/rate-limits | missing | low | upstream src/app/api/rate-limits/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/relay | missing | low | upstream src/app/api/relay/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/search | missing | low | upstream src/app/api/search/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/session-pools | missing | low | upstream src/app/api/session-pools/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/sessions | missing | low | upstream src/app/api/sessions/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/shutdown | missing | low | upstream src/app/api/shutdown/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/storage | missing | low | upstream src/app/api/storage/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/synced-available-models | missing | low | upstream src/app/api/synced-available-models/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/tags | missing | low | upstream src/app/api/tags/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/telegram | missing | low | upstream src/app/api/telegram/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/telemetry | missing | low | upstream src/app/api/telemetry/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/token-health | missing | low | upstream src/app/api/token-health/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/upstream-proxy | missing | low | upstream src/app/api/upstream-proxy/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| api/v1beta | missing | low | upstream src/app/api/v1beta/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| api/vnc-session | missing | low | upstream src/app/api/vnc-session/**/route.ts (2 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 2 route file(s); no fork equivalent path |
| authorize | missing | low | upstream src/app/authorize/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| docs | missing | low | upstream src/app/docs/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |
| metrics | missing | low | upstream src/app/metrics/**/route.ts (1 route file(s)); fork src/server/mod.rs has no matching route | upstream family with 1 route file(s); no fork equivalent path |

---

## Config (env vars)

Upstream 442 env vars (12 categories) vs fork's 44. 435 are not textually present in fork src/. Full breakdown: catchup/ledger/config-db.seed.md.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| env category: auth/credentials (52 upstream vars) | missing | high | upstream src/lib + src/shared env usage; e.g. AGY_TOKEN_FILE, ALLOW_API_KEY_REVEAL, API_KEY_SECRET, BIFROST_API_KEY, CLI | 52 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: database (13 upstream vars) | missing | high | upstream src/lib + src/shared env usage; e.g. DISABLE_SQLITE_AUTO_BACKUP, OMNIROUTE_DB_HEALTHCHECK_INTERVAL_MS, OMNIROUT | 13 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: session/web-auth (4 upstream vars) | missing | high | upstream src/lib + src/shared env usage; e.g. AUTH_COOKIE_SECURE, OMNIROUTE_SESSION_AFFINITY_STORE, OMNIROUTE_VNC_MAX_SE | 4 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: agentic/mcp (13 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. OMNIROUTE_A2A_HISTORY_RETENTION_DAYS, OMNIROUTE_A2A_MEMORY_HITS, OMNIROUTE | 13 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: background-jobs (12 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. ARENA_ELO_SYNC_INTERVAL, CONTEXT_WINDOW_RECONCILE_INTERVAL, MODELS_DEV_SYN | 12 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: feature-flags (30 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. ARENA_ELO_SYNC_ENABLED, BIFROST_ENABLED, BIFROST_STREAMING_ENABLED, DEEP_H | 30 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: observability (32 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. APP_LOG_FILE_PATH, APP_LOG_FORMAT, APP_LOG_LEVEL, APP_LOG_MAX_FILES, APP_L | 32 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: proxy/egress (40 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. AGENTBRIDGE_UPSTREAM_CA_CERT, CLIPROXYAPI_CONFIG_DIR, CLIPROXYAPI_HOST, CL | 40 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: rate-limit/quota (14 upstream vars) | missing | med | upstream src/lib + src/shared env usage; e.g. DEFAULT_RATE_LIMIT_PER_DAY, DISABLE_IOREG_STRATEGY, HEALTHCHECK_PER_PROVID | 14 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: network/host (52 upstream vars) | missing | low | upstream src/lib + src/shared env usage; e.g. ANTHROPIC_API_URL, API_HOST, API_PORT, BASE_URL, BIFROST_BASE_URL, BIFROST | 52 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: other/config (169 upstream vars) | missing | low | upstream src/lib + src/shared env usage; e.g. APPDATA, BIFROST_TIMEOUT_MS, CHATGPT_WEB_CODEX_CONNECTOR_NAME, CHATGPT_WEB | 169 upstream env vars in this category not present in fork (fork has 44 env vars total) |
| env category: provider-specific (4 upstream vars) | missing | low | upstream src/lib + src/shared env usage; e.g. AWS_DEFAULT_REGION, AWS_REGION, BG_REFRESH_GOOGLE_DELAY_MS, OPENROUTER_PRO | 4 upstream env vars in this category not present in fork (fork has 44 env vars total) |

---

## Database schema

Upstream 268 SQL migrations. The fork has NO database (JSON stores + TOML only) and lacks the entire relational schema.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| api-keys persistence | missing | high | upstream src/lib/db/migrations/008_registered_keys.sql (+24 key/auth migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| model combo mappings | missing | high | upstream src/lib/db/migrations/010_model_combo_mappings.sql (+12 combo migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| provider nodes/catalog in DB | missing | high | upstream src/lib/db/migrations/003_provider_node_custom_paths.sql (+22 provider migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| quota snapshots/history | missing | high | upstream src/lib/db/migrations/013_quota_snapshots.sql (+13 quota migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| request/usage durable logging | missing | high | upstream src/lib/db/migrations/006_detailed_request_logs.sql, 014_unified_log_artifacts.sql (+36 log migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| semantic/response cache | missing | high | upstream src/lib/db/migrations/(15 cache migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| initial relational core | missing | med | upstream src/lib/db/migrations/001_initial_schema.sql | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| mcp/a2a tables | missing | med | upstream src/lib/db/migrations/002_mcp_a2a_tables.sql | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| memories | missing | med | upstream src/lib/db/migrations/015_create_memories.sql (+6 memory migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| proxy registry | missing | med | upstream src/lib/db/migrations/004_proxy_registry.sql | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| teams/orgs | missing | med | upstream src/lib/db/migrations/(2 team migrations) | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |
| webhooks | missing | med | upstream src/lib/db/migrations/011_webhooks.sql | fork is JSON-only (no rusqlite/sqlx/sled); lacks entire relational schema (~268 migrations) |

---

## Background jobs

Upstream has a jobRegistry + cron/bull queues with HTTP management routes. The fork has 6 in-process spawn_background loops and no cron parser / job API.

| item | status | priority | upstream evidence | notes |
|---|---|---|---|---|
| arena-ELO sync | missing | med | ARENA_ELO_SYNC_INTERVAL env | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| backup schedule job | missing | med | src/lib/jobs/backupScheduleJob.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| budget reset job | missing | med | src/lib/jobs/budgetResetJob.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| credential health scheduler | missing | med | src/lib/credentialHealth/scheduler.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| free-proxy-provider scheduler | missing | med | src/lib/freeProxyProviders/scheduler.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| log export job | missing | med | src/lib/jobs/logExportJob.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
| semantic cache prune | missing | med | src/lib/jobs/semanticCachePruneConfig.ts | fork has 6 in-process background loops (model_catalog, opencode_free, budget, quota, provider_sync, chat pump) but no cron/job-registry |
