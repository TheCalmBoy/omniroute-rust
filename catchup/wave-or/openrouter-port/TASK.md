You are producing an OpenRouter PORT SPEC — the implementation plan, not the conformance report.

GOAL: Read the upstream OpenRouter files, then write a concrete port plan the Rust fork needs to reach parity.

Upstream TS READ-ONLY at /upstream. Read ALL of these fully:
- /upstream/open-sse/config/openRouterRouting.ts
- /upstream/open-sse/services/openRouterRouting.ts
- /upstream/open-sse/services/openrouterFreeWindow.ts
- /upstream/open-sse/handlers/chatCore/openrouterToolSchemas.ts
- /upstream/open-sse/config/providers/registry/openrouter/index.ts
- /upstream/changelog.d/features/21696-openrouter-precision-zdr.md
- /upstream/changelog.d/fixes/19686-openrouter-capability-404-no-lockout.md
- /upstream/changelog.d/fixes/19755-openrouter-anthropic-cache-control.md
- /upstream/changelog.d/fixes/21271-openrouter-reference-image-edits.md

Rust fork READ-ONLY at /fork: /fork/src/registry.rs, /fork/src/model_catalog.rs, /fork/src/core/chat_core.rs, /fork/src/router/combo.rs

OUTPUT — write /work/out/shard.json:
{
  "area": "openrouter-port-spec",
  "upstream_sha": "e5853e435d2c3f613ef20f7d983e14bf0c318ac8",
  "port_items": [
    {
      "id": "<kebab>",
      "title": "what to add/fix",
      "upstream_ref": "path:line",
      "rust_files_to_touch": ["src/registry.rs", ...],
      "spec": "concrete steps, data structures, edge cases (100-300 words)",
      "priority": "high | med | low",
      "test_plan": "what test proves it works"
    }
  ]
}
10-25 port items, highest priority first. Then /work/out/REPORT.md (max 20 lines).

RULES: cite real upstream line numbers, name real Rust files/structs that exist. No invented symbols. Reply DONE.