You are producing an OpenRouter conformance report.

GOAL: Determine which OpenRouter behaviors exist in the upstream TypeScript repo but are MISSING or PARTIAL in the Rust fork.

Upstream TS is READ-ONLY at /upstream. Read these files:
- /upstream/open-sse/config/openRouterRouting.ts
- /upstream/open-sse/services/openRouterRouting.ts
- /upstream/open-sse/services/openrouterFreeWindow.ts
- /upstream/open-sse/handlers/chatCore/openrouterToolSchemas.ts
- /upstream/open-sse/config/providers/registry/openrouter/index.ts
- /upstream/changelog.d/features/21696-openrouter-precision-zdr.md
- /upstream/changelog.d/fixes/19686-openrouter-capability-404-no-lockout.md
- /upstream/changelog.d/fixes/19755-openrouter-anthropic-cache-control.md
- /upstream/changelog.d/fixes/21271-openrouter-reference-image-edits.md

The Rust fork is READ-ONLY at /fork. Equivalent files:
- /fork/src/registry.rs  (grep "openrouter")
- /fork/src/model_catalog.rs (grep "openrouter")
- /fork/src/core/chat_core.rs (grep "openrouter", "capability", "cache_control")
- /fork/src/router/combo.rs (grep "openrouter")

OUTPUT — write /work/out/shard.json:
{
  "area": "openrouter",
  "upstream_sha": "e5853e435d2c3f613ef20f7d983e14bf0c318ac8",
  "behaviors": [
    {
      "id": "openrouter-capability-404-no-lockout",
      "upstream_ref": "path:line",
      "contract": "one-line observable behavior",
      "fork_status": "parity | partial | missing",
      "fork_ref": "path:line or null",
      "notes": "what exactly differs"
    }
  ]
}
Aim for 8-20 entries.

Then /work/out/REPORT.md (max 15 lines): biggest gaps first.

RULES: cite real upstream line numbers; do NOT invent symbols. fork_status "missing" = no equivalent Rust code, "partial" = exists but different. Reply DONE when both files are written.