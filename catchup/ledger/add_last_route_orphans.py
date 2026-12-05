"""Add the 2 remaining route orphans (dashboard embed catch-all + a2a root)
to FEATURES.seed as missing entries."""
import json
SEED='catchup/FEATURES.seed.json'
feat=json.load(open(SEED))
have={x['item'] for x in feat}
add=[
 {'area':'routes','item':'a2a','upstream_evidence':'upstream src/app/a2a/route.ts (edge e5853e4)','fork_status':'missing','notes':'Root-level agent-to-agent route. Already captured as family api/a2a; root /a2a path is additional.','priority':'low'},
 {'area':'routes','item':'(dashboard)/dashboard/providers/services/[name]/embed','upstream_evidence':'upstream src/app/(dashboard)/dashboard/providers/services/[name]/embed/[[...path]]/route.ts','fork_status':'missing','notes':'Per-provider service embed catch-all inside the dashboard SPA. Fork embeds a static SPA without this proxy route.','priority':'low'},
]
added=[]
for e in add:
    if e['item'] not in have:
        feat.append(e); added.append(e['item'])
json.dump(feat, open(SEED,'w'), indent=2)
print("added:",added,"total now:",len(feat))
