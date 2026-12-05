"""Materialize the 27 parity route families (fork? YES in routes.seed.md)
as explicit FEATURES entries so every one of the 117 upstream route families
maps to a ledger row. Appends to catchup/FEATURES.seed.json (idempotent)."""
import json, re

SEED='catchup/FEATURES.seed.json'
feat=json.load(open(SEED))
have={x['item'] for x in feat if x['area']=='routes'}

# Parse "fork? YES" rows out of catchup/ledger/routes.seed.md
txt=open('catchup/ledger/routes.seed.md',encoding='utf-8').read()
parity=[]
for line in txt.splitlines():
    m=re.match(r'^\|\s*(\S+)\s*\|\s*(\d+)\s*\|\s*YES\s*\|\s*(.+?)\s*\|\s*$', line)
    if m:
        fam,n,note=m.group(1),int(m.group(2)),m.group(3)
        parity.append((fam,n,note))

added=[]; skipped=[]
for fam,n,note in parity:
    if fam in have:
        skipped.append(fam); continue
    status='parity'
    prio='low'
    entry={
      'area':'routes',
      'item':fam,
      'upstream_evidence':f'upstream src/app/{fam}/ (route.ts files; edge e5853e4)',
      'fork_status':status,
      'notes':f'Fork-equivalent present: {note}',
      'priority':prio,
    }
    feat.append(entry); added.append(fam)

json.dump(feat, open(SEED,'w'), indent=2)
print(f"parity route families found={len(parity)} added={len(added)} already_present={len(skipped)}")
print("added:", added)
print("FEATURES.seed items now:", len(feat))
