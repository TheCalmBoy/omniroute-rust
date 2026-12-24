# Embedded weight provenance (S1b)

Pair picked by otter9-combine screen (pair_s2), Pedro approved
integration prep 2026-12-24. Recipe: dim96 + numx3 diverse pair,
prob-avg, pw50 dose, extractor-v3 candidates, F2 shell; seeds
32343/424242, deployable pair = s2. numx3 numeric x3 was folded
into the MLP numeric rows before int8 packing
(`otter9-combine/rust_prep.py`), so inference needs no num_scale.

| file | dims (cand/ctx/dim/hid) | bytes | sha256 |
|---|---|---|---|
| dim96_full_s2-int8.bin | 12288/6144/96/256 | 1867112 | 8980885f13785b135ec8a3910763eb44b714d1c102e87db9219fdce769f3da72 |
| numx3_full_s2-int8.bin | 20480/8192/64/192 | 1925672 | 0534b0f924af62a38674bb934d4b53b83a8128ba54efa5fd64e31fa0baab34c4 |

Pair total 3,792,784 bytes. Source: `secret-nn-swarm/otter9-combine/weights/`
(hashes match its `pack.json`); packed per-row int8 embeddings +
int8 MLP by otter-rust2 `pack`. Each blob also carries an internal
payload sha256 validated at load, and `model.rs` pins each slot's
dims, modes, threshold, byte length, and whole-file sha256 (header
included) from this table; any mismatch disables the pair
(fail open). Do not edit blobs in place: retrain/repack upstream
and replace both files + this table + the `model.rs` pins together.
