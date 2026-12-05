import json
SEED='catchup/FEATURES.seed.json'
feat=json.load(open(SEED))
have={(x['area'],x['item']) for x in feat}
e={'area':'executors','item':'chatCore executor handlers (client headers, proxy, helpers, finalize)',
   'upstream_evidence':'upstream open-sse/handlers/chatCore/{executorClientHeaders,executorHelpers,executorProxy,translatedRequestFinalize}.ts + open-sse/handlers/responseTranslator.ts',
   'fork_status':'partial',
   'notes':'Fork src/upstream/executor.rs synthesizes URL+headers per provider; no generic chatCore executor-handler layer. Proxy-injection and retry-after handling live in src/router/ and src/upstream/executor.rs.',
   'priority':'med'}
if (e['area'],e['item']) not in have:
    feat.append(e)
json.dump(feat, open(SEED,'w'), indent=2)
print("FEATURES items:",len(feat))
print("exec rows:",len([x for x in feat if x['area']=='executors']))
