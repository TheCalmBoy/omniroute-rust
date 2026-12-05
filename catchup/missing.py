import json, os

UP = os.path.expanduser("~/work/upstream")

# replicate merge.py's SHARD_AREA mapping
SHARD_AREA = {
    "executors-codex": "open-sse/executors",
    "handlers-codex": "open-sse/handlers",
    "utils-codex": "open-sse/utils",
    "services-codex": "open-sse/services",
    "xlate-codex": "open-sse/translator",
    "config-codex": "open-sse/config",
}

mapped_all = {}
for shard, area in SHARD_AREA.items():
    p = f"catchup/shards2/{shard}/out/shard.json"
    d = json.load(open(p))
    if isinstance(d, dict):
        e = d.get("files", []); prefix = d.get("area", "")
    else:
        e = d; prefix = SHARD_AREA[shard]
    for x in e:
        fp = x.get("path", "")
        if prefix and not fp.startswith("open-sse/"):
            fp = prefix.rstrip("/") + "/" + fp
        mapped_all[fp] = shard

# compare against upstream disk
for area in ["open-sse/executors","open-sse/translator","open-sse/mcp-server",
             "open-sse/services","open-sse/handlers","open-sse/config","open-sse/utils"]:
    adir = os.path.join(UP, area)
    disk = []
    for root, _, fs in os.walk(adir):
        for f in fs:
            if f.endswith(".ts"):
                disk.append(os.path.relpath(os.path.join(root, f), UP))
    m = [f for f in mapped_all if f.startswith(area + "/")]
    miss = sorted(set(disk) - set(m))
    print(f"{area:25s} mapped={len(m):4d} disk={len(disk):4d} missing={len(miss):4d}")
    if miss:
        out = f"catchup/missing_{area.split('/')[-1]}.txt"
        open(out, "w").write("\n".join(miss))
        print(f"  -> {out}")