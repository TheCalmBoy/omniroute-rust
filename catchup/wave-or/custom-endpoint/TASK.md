You are producing a custom-endpoint conformance report.

GOAL: The Rust fork supports dynamic `openai-compatible-*` and `anthropic-compatible-*` providers (user adds a custom base_url + key). Determine what upstream added since the fork's baseline that is MISSING or PARTIAL in the fork.

Upstream TS READ-ONLY at /upstream:
- /upstream/open-sse/config/providerRegistry.ts  (search "openai-compatible" / "anthropic-compatible")
- /upstream/open-sse/services/provider.ts  (search "openai-compatible")
- /upstream/open-sse/services/credentialHealth/  (if present — auth/health handling)

Rust fork READ-ONLY at /fork:
- /fork/src/registry.rs  (grep "openai-compatible" and "anthropic-compatible" and "base_url")
- /fork/src/config.rs (grep "is_usable_base_url")
- /fork/src/server/admin.rs (grep "base_url")
- /fork/tests/integration.rs (grep "openai-compatible")

OUTPUT — write /work/out/shard.json:
{
  "area": "custom-openai-endpoints",
  "upstream_sha": "e5853e435d2c3f613ef20f7d983e14bf0c318ac8",
  "behaviors": [
    {
      "id": "<kebab-id>",
      "upstream_ref": "path:line",
      "contract": "observable behavior",
      "fork_status": "parity | partial | missing",
      "fork_ref": "path:line or null",
      "notes": "differs how"
    }
  ]
}
8-20 entries. Then /work/out/REPORT.md (max 15 lines), biggest gaps first.

RULES: cite real line numbers, no invented symbols. Reply DONE when done.