# v3.8.55 routing & combo delta — port ledger

Pins (fetched 2026‑12‑10, `~/work/upstream`):

| Pin | Ref | SHA |
|---|---|---|
| PREVIOUS STABLE | `v3.8.54-hotfix.1` | `68013fa76eb4cc610b635fbc5cbc8d13b4c50b4a` |
| STABLE | `v3.8.55` (**now a real tag**) | `07315b10ac3293c54187b125a8041b097937bd19` |
| EDGE | `release/v3.8.56` | `d881e0fca4` |

`v3.8.54-hotfix.1..v3.8.55` = **142 commits**; the combos/routing area alone is
**48 files, +2764 / −673**.

## Ledger

| # | Behaviour | Upstream ref @v3.8.55 | Fork status | This wave |
|---|---|---|---|---|
| 1 | Per-target `weight`, `label`, `fallbackOnlyOnQuotaExhaustion` | `src/lib/combos/steps.ts`, `comboStepMetaSchema` in `src/shared/validation/schemas/combo.ts` | partial — weight only via `provider/model=2` spec syntax | **port** |
| 2 | Hidden combo members (member not advertised, still routable) | `src/lib/combos/hiddenComboMembers.ts`, `hiddenComboMemberMark.ts` | partial — provider-level `hidden_models` exists; no per-combo member flag | **port** |
| 3 | Reserved combo names (`auto`, `auto/*`) | `comboNameBaseSchema` + `isReservedComboName`, `src/shared/constants/autoComboNames` | missing | **port** |
| 4 | Client presets (`cursor`, `claude`) | `src/app/api/combos/presets/route.ts` | missing | defer — fork registry has no `cu`/`cc` provider ids to seed from |
| 5 | Time-window target schedule (`timezone`, `windows[].days/start/end`, ≤32) | `open-sse/services/combo/targetSchedule.ts` | missing | defer — needs IANA zones; `chrono-tz` is not in the offline registry cache |
| 6 | `decision` auto-router + builder preview | `src/lib/combos/decisionPreview.ts`, `open-sse/services/decision/*` | missing | defer — depends on the unported LLM decision router |
| 7 | `jevInstructions` routing instructions | `open-sse/services/combo/jevInstructions.ts` | missing | defer — depends on the decision/critic loop |
| 8 | Reasoning holdback / stream checkpoint (`retainReasoningBeforeAnswer`, `reasoningCheckpointProviders`, `resumeStreamFromCheckpoint`) | `comboRuntimeConfigSchema` | missing | defer — needs per-attempt reasoning capture |
| 9 | Combo bulk actions (enable/disable/clone many) | `src/app/(dashboard)/dashboard/combos/useComboBulkActions.ts` | missing | later (UI) |
| 10 | `nestedComboMode` (flatten/execute), `trackMetrics`, `outputLimitAdvisory`, `reasoningTransportFallback` | `comboRuntimeConfigSchema` | partial — flatten is the only mode | evaluate after 1–3 |

## Shape adopted by the fork

`ManagedCombo` grows a `targets: Vec<ComboTarget>` (mirrors `ComboModelStep`),
while `providers` / `models` stay populated for `omniroute.toml` and older
clients. `ComboTarget` carries `target`, `weight` (0 = unset), `label`,
`hidden`, `fallback_only_on_quota_exhaustion`, `enabled`.

`member_specs()` returns structured members when present, else the legacy
strings, so every existing read path keeps working.
