import json, os

UP = os.path.expanduser("~/work/upstream")
d = json.load(open("catchup/codemap/modules.json"))
mapped = set(d["files"].keys())

areas = ["open-sse/translator","open-sse/executors","open-sse/services",
         "open-sse/handlers","open-sse/config","open-sse/utils",
         "open-sse/lib","open-sse/mcp-server"]
total_disk = total_mapped = 0
for area in areas:
    adir = os.path.join(UP, area)
    disk = []
    for root, _, fs in os.walk(adir):
        for f in fs:
            if f.endswith(".ts"):
                disk.append(os.path.relpath(os.path.join(root, f), UP))
    m = [f for f in mapped if f.startswith(area + "/")]
    total_disk += len(disk)
    total_mapped += len(m)
    pct = (100 * len(m) / len(disk)) if disk else 0
    print(f"{area:25s} {len(m):4d}/{len(disk):4d} ({pct:.0f}%)")
print(f"TOTAL {total_mapped}/{total_disk}")