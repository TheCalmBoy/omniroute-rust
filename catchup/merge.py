import json, glob, os

# flat-array shards carry paths relative to their area root; map shard name -> area
SHARD_AREA = {
    "executors-codex": "open-sse/executors",
    "handlers-codex": "open-sse/handlers",
    "utils-codex": "open-sse/utils",
    "services-codex": "open-sse/services",
    "xlate-codex": "open-sse/translator",
    "config-codex": "open-sse/config",
    "mcp-codex": "open-sse/mcp-server",
}

# Exclude stale Pi-produced shards: they probed wrong paths and mapped translator
# files under lib/mcp/utils/handlers/config areas. Only Codex shards + the validated
# cm-translator-001 smoke are merged.
all_shards = sorted(glob.glob("catchup/queue/*/out/shard.json")) + sorted(
    glob.glob("catchup/shards2/*-codex/out/shard.json"))
merged_files = {}
merged_areas = []

for p in all_shards:
    try:
        d = json.load(open(p))
    except Exception as e:
        print("BAD", p, e); continue
    shard_name = p.split("/")[2]
    # normalize to a list of file-entries
    if isinstance(d, dict):
        entries = d.get("files") or [d]
        prefix = d.get("area", "")
    else:
        entries = d
        prefix = SHARD_AREA.get(shard_name, "")
    n = 0
    for f in entries:
        if not isinstance(f, dict): continue
        fp = f.get("path") or f.get("file") or ""
        if not fp: continue
        # flat-array shards carry area-relative paths; always prefix with the area
        if prefix and not fp.startswith("open-sse/"):
            fp = prefix.rstrip("/") + "/" + fp
        merged_files[fp] = {
            "area": prefix or shard_name,
            "shard": shard_name,
            "purpose": f.get("purpose") or f.get("summary", ""),
            "public_exports": f.get("public_exports", []),
            "statefulness": f.get("statefulness", ""),
        }
        n += 1
    merged_areas.append({"shard": shard_name, "n_files": n, "src": p})

os.makedirs("catchup/codemap", exist_ok=True)
json.dump({"shards": merged_areas, "files": merged_files},
          open("catchup/codemap/modules.json","w"), indent=1)

# write CODEMAP.md
lines = ["# Catch-up code map (upstream EDGE e5853e43)", "",
         f"Shards merged: {len(all_shards)} · files mapped: {len(merged_files)}", ""]
by_area = {}
for fp, meta in merged_files.items():
    by_area.setdefault(meta["area"], []).append((fp, meta))
for area in sorted(by_area):
    lines.append(f"## {area} ({len(by_area[area])} files)")
    for fp, meta in sorted(by_area[area]):
        exp = ", ".join(meta["public_exports"][:5])
        lines.append(f"- `{fp}` — {meta['purpose']}" + (f" · exports: {exp}" if exp else ""))
    lines.append("")
open("catchup/codemap/CODEMAP.md","w").write("\n".join(lines))
print("shards:", len(all_shards), "files:", len(merged_files))