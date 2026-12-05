# OpenRouter conformance gaps

1. Missing OpenRouter ZDR policy enforcement and fail-closed policy reads.
2. Missing quantization filtering/intersection and undisclosed-precision exemptions.
3. Missing image/video ZDR enforcement and media exception switches.
4. Missing `:free` daily/RPM accounting, per-account grouping, purchase tiers, and upstream header correction.
5. OpenRouter key validation lacks the authenticated `/auth/key` probe.
6. Generic model-scoped errors exist, but capability/provider-preference 404 semantics are not OpenRouter-specific.
7. Missing Claude Code cache breakpoint handling for OpenRouter `anthropic/*` (up to four breakpoints).
8. Missing OpenRouter tool schema repair for invalid regex `pattern` constraints.
9. Generic vision filtering exists, but Krea K3 Edit / Nano Banana 2.1 combo rules are absent.
10. Rust has generic free-model recognition; it does not implement OpenRouter free-window status or accounting.
