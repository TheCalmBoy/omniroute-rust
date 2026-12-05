You are producing a structured code-map shard. Read ONLY the files listed under FILES below. Do not read anything else. Do not write outside /work/out.

FILES (read-only):
- /upstream/open-sse/handlers/audioSpeech.ts
- /upstream/open-sse/handlers/audioTranscription.ts
- /upstream/open-sse/handlers/audioTranslation.ts
- /upstream/open-sse/handlers/autoComboCandidates.ts
- /upstream/open-sse/handlers/bedrockEmbeddings.ts
- /upstream/open-sse/handlers/chatCore/adaptiveEffortWiring.ts
- /upstream/open-sse/handlers/chatCore/agentContext.ts
- /upstream/open-sse/handlers/chatCore/agentRouterProtocol.ts

OUTPUT: Write exactly one file to /work/out/shard.json with this shape:

{
  "shard": "cm-handlers-001",
  "upstream_sha": "e5853e435d2c3f613ef20f7d983e14bf0c318ac8",
  "files": [
    {
      "path": "<path relative to repo root>",
      "purpose": "one line",
      "public_exports": ["exported symbol names"],
      "key_functions": [
        {"name": "...", "inputs": "...", "outputs": "...", "side_effects": "fs|network|db|timers|none"}
      ],
      "statefulness": "stateless|module-state|per-request",
      "depends_on": ["modules this file imports"],
      "notable_behaviors": ["error paths, retries, fallbacks, edge cases you see in code"]
    }
  ]
}

RULES:
- JSON only in out/shard.json. No markdown fences. No trailing commas.
- Set "shard" to cm-handlers-001 and "upstream_sha" to e5853e435d2c3f613ef20f7d983e14bf0c318ac8 verbatim.
- Be specific and cite actual symbol names, not descriptions.
- If a file has no exports, list the functions/classes it defines that other files use.
- If a file is huge, still include it but keep key_functions to the top 12 by importance.
- After writing the file, reply with exactly: SHARD_DONE <path> <json_bytes>
