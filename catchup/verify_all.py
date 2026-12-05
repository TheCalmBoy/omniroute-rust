import json, glob, os

UP = os.path.expanduser("~/work/upstream")
d = json.load(open("catchup/codemap/modules.json"))
files = d["files"]

by_area = {}
for fp, meta in files.items():
    area = meta["area"]
    by_area.setdefault(area, []).append(fp)

total = 0
exist = 0
missing = []
for area in sorted(by_area):
    fs = by_area[area]
    n_exist = sum(1 for f in fs if os.path.exists(os.path.join(UP, f)))
    total += len(fs)
    exist += n_exist
    if n_exist < len(fs):
        missing.append((area, len(fs) - n_exist))
    print(f"{area:25s} {len(fs):5d} files, {n_exist:5d} exist on disk")
print("---")
print(f"total: {total}  exist: {exist}  missing: {total - exist}")
for area, n in missing:
    print(f"  MISSING {n} in {area}")