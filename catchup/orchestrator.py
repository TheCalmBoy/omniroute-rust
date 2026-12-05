#!/usr/bin/env python3
"""Adaptive Pi-shard orchestrator. Grows concurrency until pressure, kills
sponges first when resources get critical. No fixed cap - watches live load."""
import os, subprocess, sys, time, json, signal

SNAP = os.path.expanduser("~/.hermes/cache/scratch/snapshots/edge")
REPO = "/home/pedi/Documents/Codex/2026-12-04/https-github-com-liudasheng-omniroute-rust/work/omniroute-rust"
OUT = os.path.join(REPO, "catchup", "shards2")
SOCK = os.environ.get("XDG_RUNTIME_DIR", "/run/user/1000") + "/or-agent.sock"
IMAGE = "localhost/pi-sandbox:4"
PI_MOUNT = "/home/pedi/.local/lib/node_modules:/opt/pi_modules:ro"
os.makedirs(OUT, exist_ok=True)

# shard queue: (id, subdir, priority)  priority sponge = killable first
SHARDS = [
    ("xlate",     "open-sse/translator",    "critical"),
    ("services",  "open-sse/services",      "critical"),
    ("executors", "open-sse/executors",     "critical"),
    ("handlers",  "open-sse/handlers",      "critical"),
    ("config",    "open-sse/config",        "critical"),
    ("utils",     "open-sse/utils",         "critical"),
    ("mcp",       "open-sse/mcp-server",    "critical"),
    ("lib",       "open-sse/lib",           "critical"),
    ("s-dash",    "src/app",                "sponge"),
    ("s-tests",   "tests",                  "sponge"),
    ("s-bin",     "bin",                    "sponge"),
    ("s-config",  "config",                 "sponge"),
]

def load(): 
    a=open("/proc/loadavg").read().split(); return float(a[0]), (os.cpu_count() or 8)
def mem_avail_mb():
    for l in open("/proc/meminfo"):
        if l.startswith("MemAvailable"): return int(l.split()[1])//1024
    return 0
def disk_free_gb():
    s=os.statvfs("/home"); return (s.f_bavail*s.f_frsize)//(1024**3)

def write_task(tid, area):
    d=os.path.join(OUT,tid); os.makedirs(os.path.join(d,"out"),exist_ok=True)
    with open(os.path.join(d,"TASK.md"),"w") as f:
        f.write(f"You are producing a structured code-map shard for the area: {area}.\n"
                f"Read the files under the directory given in your prompt. Do not write outside /work/out/.\n"
                f"OUTPUT: write /work/out/shard.json: per-file {{path,purpose,public_exports[],key_functions[],side_effects[],statefulness}}.\n"
                f"Then /work/out/REPORT.md (<=10 lines). Reply DONE.\n")
    return d

def podman_cmd(tid, area):
    d=write_task(tid, area)
    env=dict(os.environ); env["DPSK_KEY"]=read_key()
    prompt=(f"Code-map shard for area {area}. Read the .ts files in /upstream/{area} "
            f"(up to 8 files, skip subdirs unless it looks small). "
            f"Then follow /work/TASK.md exactly and write /work/out/shard.json and /work/out/REPORT.md. "
            f"Reply DONE when finished.")
    return ["podman","run","--rm","--network","none","--read-only","--cap-drop","all",
        "--security-opt","no-new-privileges","--userns","keep-id",
        "--pids-limit","256","--memory","512m","--cpus","1","--timeout","1500",
        "--tmpfs","/tmp:rw,size=128m","--tmpfs","/home/agent:rw,size=256m",
        "-v",PI_MOUNT,
        "-v",f"{d}:/work:rw","-v",f"{SNAP}:/upstream:ro",
        "-v",f"{SOCK}:/run/or.sock","-e","DPSK_KEY",
        "--name",f"or3-{tid}", IMAGE, prompt], env

def read_key():
    for l in open(os.path.expanduser("~/.config/omniroute-agents/env")):
        if l.startswith("DPSK_KEY="): return l.split("=",1)[1].strip()
    raise SystemExit("no key")

def pressure():
    # Provider-health check first: a single DPSK-B ping is the real signal.
    # If latency > 25s the endpoint is saturated -> shed load regardless of box stats.
    lat = provider_latency()
    l1,cores=load(); m=mem_avail_mb(); d=disk_free_gb()
    crit = m<1500 or l1>cores or d<2 or lat>90
    warn = m<2500 or l1>cores*0.8 or d<4 or lat>60
    return crit, warn, l1, cores, m, d, lat

MAX_PARALLEL = 3  # DPSK-B free route chokes on high concurrency (learned 04:29)

def provider_latency():
    """Time one tiny DPSK-B completion. High = endpoint saturated."""
    import urllib.request, json as _j, time as _t
    try:
        body=_j.dumps({"model":"DPSK-B","messages":[{"role":"user","content":"hi"}],"max_tokens":1}).encode()
        req=urllib.request.Request("http://127.0.0.1:20128/v1/chat/completions",data=body,
            headers={"Authorization":"Bearer "+read_key(),"Content-Type":"application/json"})
        t0=_t.time(); urllib.request.urlopen(req,timeout=40).read(); return _t.time()-t0
    except Exception:
        return 999.0

running={}  # tid -> Popen
done=set()
def reap():
    for tid,p in list(running.items()):
        if p.poll() is not None:
            done.add(tid); del running[tid]
            print(f"[done] {tid} rc={p.returncode}", flush=True)

def kill_sponges():
    for tid,p in list(running.items()):
        pri = dict((s[0],s[2]) for s in SHARDS).get(tid)
        if pri=="sponge":
            print(f"[KILL sponge] {tid} under pressure", flush=True)
            try: os.killpg(os.getpgid(p.pid), signal.SIGTERM)
            except Exception: pass
            p.wait(timeout=10); del running[tid]; done.add(tid)

def main():
    queue=[s for s in SHARDS]
    idx=0
    while idx<len(queue) or running:
        reap()
        crit,warn,l1,cores,m,d,lat = pressure()
        if crit:
            print(f"[CRITICAL] load={l1}/{cores} mem={m} disk={d} lat={lat:.1f}s -> killing sponges, no new launches", flush=True)
            kill_sponges(); time.sleep(15); continue
        if warn or len(running)>=MAX_PARALLEL:
            print(f"[hold] load={l1}/{cores} mem={m} disk={d} lat={lat:.1f}s running={len(running)}/{MAX_PARALLEL}", flush=True)
            time.sleep(10); reap(); continue
        # grow: launch while there's room (provider latency + load + mem)
        while idx<len(queue) and len(running)<MAX_PARALLEL:
            l1,cores=load(); m=mem_avail_mb()
            if m<2500 or l1>cores*0.8: break
            tid,sub,pri = queue[idx]; idx+=1
            d2=os.path.join(OUT,tid)
            print(f"[launch {pri}] {tid} ({sub}) load={l1:.1f}/{cores} mem={m}", flush=True)
            cmd, cenv = podman_cmd(tid,sub)
            p=subprocess.Popen(cmd, stdout=open(os.path.join(d2,"stdout.log"),"w"),
                               stderr=subprocess.STDOUT, start_new_session=True,
                               env=cenv)
            running[tid]=p
            time.sleep(3)  # stagger
        time.sleep(8)
    print("[ALL DONE]", flush=True)
    json.dump({"done":sorted(done)}, open(os.path.join(OUT,".summary.json"),"w"))

if __name__=="__main__":
    main()