# Always-on coding rules for Pi agents working on the OmniRoute Rust fork.
# Injected via --append-system-prompt /skills/coding-rules.md.
#
# Keep tight: this is prepended to every task's context.

## Source-grounded only
- Every Rust change cites the upstream path:line it mirrors. Never implement behavior from memory.
- If the upstream snippet is not in your context, say so; do not invent it.

## Resource discipline
- No unbounded caches, queues, or per-request thread spawning.
- Bounded buffers everywhere; timers cleaned up. Streaming must not buffer full bodies.
- The binary must stay under 150MB idle RSS. Prefer cheap over clever.

## Rust style
- No panics on the request path: no unwrap()/expect()/index-panic on untrusted input.
- No `unsafe`. No new crates without explicit approval. No build.rs.
- Preserve existing code style; match nearby code before introducing new patterns.

## Git / task hygiene
- Commit only what the task allows. Never touch files outside your allowlist.
- Never run `cargo fmt --all`. Never push. Never touch the live service on 20128.
- Before finishing, run `cargo check` and the targeted tests; report actual output.

## If you conflict with a sibling agent
- A read-only claims-board is at /board/claims.jsonl. Read it first to see who holds which file.
- Never write to /board (it is read-only). Report your file claims in your final output instead.