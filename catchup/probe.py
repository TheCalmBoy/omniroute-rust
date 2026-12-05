import json, glob
from collections import Counter

total_paths = 0
area_counts = Counter()
dupes = Counter()

for p in sorted(glob.glob("catchup/queue/*/out/shard.json")) + sorted(glob.glob("catchup/shards2/*/out/shard.json")):
    shard_name = p.split("/")[2]
    d = json.load(open(p))
    if isinstance(d, dict):
        entries = d.get("files") or [d]
        prefix = d.get("area", "")
    else:
        entries = d
        prefix = ""
    n = 0
    for f in entries:
        fp = f.get("path") or f.get("file") or ""
        if not fp: continue
        total_paths += 1
        n += 1
        full = (prefix.rstrip("/") + "/" + fp) if (prefix and not fp.startswith("open-sse/")) else fp
        area_counts[prefix or shard_name] += 1
        dupes[full] += 1
    print(f"{shard_name:25s} entries={n:4d} prefix={prefix!r}")

print("---")
print("total raw entries:", total_paths)
print("unique files:", len(dupes))
print("dupes (>1):", {k:v for k,v in dupes.items() if v>1})
print("by area:", dict(area_counts))