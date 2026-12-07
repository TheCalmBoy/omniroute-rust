# PARKED: `deepseek_bind_v1.rs` — call-site gate is wrong, do not wire as-is

Worker output from `catchup/queue/deepseek-web/` (tick 40, Codex, `6a4f…`). The
module itself parses and is `rustfmt` clean; the **call site** it proposed is what
makes it unsafe, so it is parked here instead of applied.

## Why it was rejected this tick

The proposed wiring was
`bind_deepseek_web_tools(&mut upstream_body, &cand.model, true)` immediately after
`translate_request_body` in `try_candidate`. Three problems:

1. **It gates on the model *name*, not on the DeepSeek Web lane.** Upstream binds
   these tools only inside the `deepseek-web` executor
   (`open-sse/executors/deepseek-web.ts:10`, provider id `deepseek-web` in
   `open-sse/config/providers/registry/deepseek/web/index.ts`). This fork has **no**
   `deepseek-web` registry entry (`grep -n 'deepseek-web' src/registry.rs` → 0 hits),
   so `contains("deepseek")` would fire on *any* routed DeepSeek model and rewrite
   its tool schemas + prepend a `<tool>` protocol system prompt. That changes the
   request shape of working lanes.
2. **The instruction text is fabricated prose, not a port.** Upstream
   `deepseekWebTools.ts` builds its contract from the live tool catalogue; the
   worker wrote "You can call tools. To call a tool, output ONLY this exact
block…" by hand. When the binding is ported it must come from `deepseekWebTools.ts`
   with its own fixtures, not from this string.
3. **No response side.** Upstream's `deepseekWebToolBinding.ts` is the parser +
   Ajv validator; the fork has neither, so injecting a `<tool>` protocol with no
   parser leaves tool calls undecodable.

## What to do when the lane gets ported

- Add the `deepseek-web` provider/executor entry first; bind only there.
- Port the prompt builder from `deepseekWebTools.ts:50-118` verbatim with fixtures.
- Port `deepseekWebToolBinding.ts` (parse + validate) in the same change.

`NOTES.md` beside this file is the worker's own report.
