# Provider feature-parity ledger seed

Source snapshot: upstream edge e5853e4; provider IDs from /tmp/up_provider_ids.txt; fork IDs and aliases from /tmp/fork_provider_ids.txt.
Auth modes follow upstream provider category registries. auggie and zcode are marked local because their no-credential catalog entries execute through local apps/CLI. Dynamic compatible-family IDs are treated as supported by the fork dynamic registry.

## Cloud agent / web-session providers

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| aihorde | no-auth | missing | No fork ID/alias; missing the anonymous endpoint/transport and provider-specific probe. | medium |
| blackbox-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| chatgpt-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| cline | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| clinepass | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| codebuddy-cn | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| codebuddy-intl | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| copilot-m365-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| copilot-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| cursor | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| deepseek-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| freebuff | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| grok-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| huggingchat | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| inner-ai | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| kilocode | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| kimi-coding | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| megabrain | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| muse-code | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| muse-spark-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| perplexity-web | web-cookie | missing | No fork ID/alias; missing web-session credential handling, cookie transport, and provider-specific probe. | medium |
| qoder | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| renderhour | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| trae | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| veoaifree-web | no-auth | missing | No fork ID/alias; missing the anonymous endpoint/transport and provider-specific probe. | medium |
| xai-oauth | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| xao | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |
| zed | oauth | missing | No fork ID/alias; missing the provider OAuth sign-in/token flow and its provider-specific execution/probe behavior. | medium |

## Aggregator / hosted API-key providers

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| anyapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| atlascloud | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| auriko | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| beatapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| chat-oripe | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| chatanywhere | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| cherryin | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| cloudcode-one | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| demonroute | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| dxnt | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| electronhub | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| empower | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| eurouter | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| fastrouter | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| fenayai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| freeinference | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| getgoapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| gizmo | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| helixmind | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| helyxai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| jembatanai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| kiosapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| laozhang | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| literouter | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| llm-kiwi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| llmgateway | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| logfare | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| lucidity | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| lyceum | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| meldport | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| mixlayer | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| mnn-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| naga-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| neosantara | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| onomeo | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| opper | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| piapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| plugsky | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| poe | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| poixe-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| septor | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| shengsuanyun | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| speka | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| thebai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| tokenharbor | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| tokenmarket | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| tokenreply | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| unifically | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| xkiro | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| y-api | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| zerolimitai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| zylo-api | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |

## Local runtimes

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| auggie | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| docker-model-runner | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| lemonade | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| llama-cpp | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| llamafile | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| lm-studio | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| mlx-gemma | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| mlx-qwen | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| ollama-local | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| oobabooga | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| opencode-server | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| triton | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| vllm | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| xinference | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |
| zcode | local | missing | No fork ID/alias; missing the local runtime or CLI endpoint/transport integration. | medium |

## Cloud hyperscalers

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| azure-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| azure-openai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| bedrock | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| clarifai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| datarobot | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| oci | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| sap | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| vertex | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| vertex-partner | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| watsonx | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |

## Other API-key providers with gaps

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| azure | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| black-forest-labs | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| deapi | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| deepai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| fal-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| firecrawl | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| freepik | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| google-pse-search | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| haiper | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| jina-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| kimi-coding-apikey | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| magnific | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| nanobanana | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| pollinations | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| recraft | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| replicate | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| runwayml | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| searxng-search | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| segmind | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| stability-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| topaz | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| voyage-ai | apikey | missing | No fork ID/alias; missing the provider endpoint, auth/header mapping, model metadata, and validation probe. | medium |
| xai | apikey | partial | Fork has only the API-key xai entry; upstream also exposes a distinct OAuth account/refresh flow. Evidence: src/registry.rs (fork); upstream src/shared/constants/providers/oauth.ts and src/shared/constants/providers/apikey/frontier-labs.ts. | high |

## Providers at parity

| upstream provider_id | auth mode | fork_status | what's missing in fork | confidence |
|---|---|---|---|---|
| agentrouter | apikey | parity | — | high |
| agnes | apikey | parity | — | high |
| aimlapi | apikey | parity | — | high |
| alibaba-cn | apikey | parity | — | high |
| anthropic-compatible- | apikey | parity | — | high |
| anthropic-compatible-cc- | apikey | parity | — | high |
| chutes | apikey | parity | — | high |
| command-code | apikey | parity | — | high |
| dahl | apikey | partial | Fork exposes only its required Bearer-key endpoint; upstream also supports a free generated-token tier without signup. Evidence: src/registry.rs (fork); upstream src/shared/constants/providers.ts (FREE_APIKEY_PROVIDER_IDS) and src/shared/constants/providers/apikey/gateways.ts. | high |
| databricks | apikey | parity | — | high |
| freetheai | apikey | parity | — | high |
| g4f-gemini | apikey | parity | — | high |
| g4f-groq | apikey | parity | — | high |
| g4f-nvidia | apikey | parity | — | high |
| g4f-ollama | apikey | parity | — | high |
| g4f-pollinations | apikey | parity | — | high |
| gitlawb | apikey | parity | — | high |
| gitlawb-gmi | apikey | parity | — | high |
| heroku | apikey | parity | — | high |
| kilo-gateway | apikey | parity | — | high |
| leonardo | apikey | parity | — | high |
| minimax | apikey | parity | — | high |
| modal | apikey | parity | — | high |
| naga-ac | apikey | parity | — | high |
| novita | apikey | parity | — | high |
| openai-compatible- | apikey | parity | — | high |
| openrouter | apikey | parity | — | high |
| snowflake | apikey | parity | — | high |
| synthetic | apikey | parity | — | high |
| tabitoken | apikey | parity | — | high |
| together | apikey | parity | — | high |
| vercel-ai-gateway | apikey | parity | — | high |

## Summary

- parity: 31
- partial: 2
- missing: 127
- total upstream provider IDs: 160
