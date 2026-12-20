#!/usr/bin/env python3
"""Generate the in-repo free-provider catalog baseline.

The baseline is a phone book, not proof: it records who *claims* to be free,
with provenance per entry. Probing with the operator's own key (phase 2) is
what verifies an entry. Nothing here runs at gateway runtime; this script is
run by a maintainer when refreshing the seed, and its output
(src/free_catalog_baseline.json) is committed.

Sources (all fetched by hand, never scraped at runtime):

  --ts FILE            cheaper-inference/OmniRoute
                       open-sse/config/freeModelCatalog.data.ts (MIT).
                       465-entry-class hand-curated baseline; rows carry
                       freeType, poolKey, monthly/credit token budgets, tos
                       and gates, with `// evidence:` comments we harvest
                       as evidence URLs.
  --mnfst FILE         mnfst/awesome-free-llm-apis data.json (CC0-1.0).
                       19 permanent-free providers with signup/base URLs,
                       context windows and human rate-limit strings.
  --mnfst-sources FILE mnfst sources.json (CC0-1.0): per-fact evidence
                       URL + quote. We keep the URLs, not the quotes.
  --providers FILE     this repo's dashboard providers.json, used only to
                       enrich display name / website / auth type / free
                       note for provider ids we already know.
  --manual FILE        tools/free-catalog/manual.json: hand-curated entries
                       neither seed carries (100milionseek, TokenRouter).
  --ts-tos FILE        cheaper-inference/OmniRoute
                       open-sse/config/freeTierCatalog.ts (MIT): FREE_TIER_TOS
                       verdicts with cited reasons, harvested as
                       tosReason/tosEvidenceUrl for avoid providers.
  --ts-registry-dir D  directory of TS provider registry files
                       (<id>/index.ts, nested ids under alibaba/cn etc.),
                       the endpoint half of the TS catalog (MIT).
  --own-registry FILE  this repo's src/registry.rs (entry() base URLs).
  --models-dev FILE    models.dev api.json (MIT data), provider.api.
  --probe              verify each filled api-root with one
                       unauthenticated GET {root}/models (no key, no
                       chat request; skipped for ToS-avoid/executor).

Base-URL discovery (mirrors src/free_catalog_discovery.rs; keep the
tables in sync): candidates in trust order own-registry > ts-registry
> mnfst > catalog-evidence (/models evidence URL implies its root) >
models.dev. Only known chat suffixes are stripped; nonstandard
endpoints classify as executor, never a fake OpenAI root. Manual
baseUrls win outright. Every filled URL carries baseUrlProvenance
{source, confidence, verifiedAt, kind, evidenceUrl, probe,
alternates}; conflicts keep the losing candidate as an alternate.

Merge rules at generation time (the runtime merge in src/free_catalog.rs is
a separate, later layer: baseline <- sync overlay <- local overrides):

  * The TS baseline is newer than mnfst data.json, so where both name the
    same provider+model, TS decides status/category/budget and mnfst only
    enriches (context, modalities, rate-limit string, URLs). An older
    source must never resurrect a model a newer source retired.
  * mnfst-only providers/models are added as permanent (or keyless where
    mnfst documents no-key access), with mnfst provenance and dates.
  * Manual entries win over both seeds for the providers they name.

Future sync sources (phase 3, opt-in, GET-only; documented in
docs/free-provider-catalog.md): mnfst data.json + sources.json first, then
candidates mvalentsev/awesome-free-ai-coding (registry.yaml, MIT,
probe-verified twice weekly) and naipi11/Free-LLM-API-Navigation
(data/providers.json, MIT, daily). This script is also the shape a sync
adapter should emit: a CatalogFile JSON document.

Usage:
  generate.py --ts freeModelCatalog.data.ts --mnfst data.json \
      --mnfst-sources sources.json \
      --providers src/server/dashboard_assets/providers.json \
      --manual tools/free-catalog/manual.json \
      --out src/free_catalog_baseline.json
"""

import argparse
import concurrent.futures
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
from collections import Counter, OrderedDict

# mnfst display name -> catalog provider id. Most match the TS baseline ids;
# the rest are new providers mnfst knows and the TS baseline does not.
MNFST_IDS = {
    "Aion Labs": "aion",
    "Cohere": "cohere",
    "Google Gemini": "gemini",
    "Z AI (Zhipu AI)": "zai",
    "AxForge": "axforge",
    "CLōD": "clod",
    "Cloudflare Workers AI": "cloudflare-ai",
    "Gonka Broker": "gonka-broker",
    "Groq": "groq",
    "Inpherio": "inpherio",
    # mnfst's Kilo model list matches the TS `kilocode` rows, not
    # `kilo-gateway`; same gateway, the kilocode connection type.
    "Kilo Code": "kilocode",
    "LLM7.io": "llm7",
    "ModelScope": "modelscope",
    "NVIDIA NIM": "nvidia",
    "OpenRouter": "openrouter",
    "OVHcloud AI Endpoints": "ovhcloud",
    "Runcrate": "runcrate",
    "SiliconFlow": "siliconflow-cn",
    "Vaaya": "vaaya",
}

# mnfst providers whose free models answer without any key (documented in
# mnfst descriptions/footnotes). Category keyless, authType none.
MNFST_KEYLESS = {"kilocode", "llm7", "ovhcloud"}

# Signup gates mnfst states in prose; kept to the TS gates vocabulary.
MNFST_GATES = {
    "aion": ["card"],
    "axforge": ["card"],
    "gonka-broker": ["phone"],
    "modelscope": ["kyc", "region"],
    "siliconflow-cn": ["kyc", "region"],
    "vaaya": ["github-account"],
    "inpherio": ["email-2fa"],
}

# TS freeType -> catalog category. Trial/credit offers are included and
# badged, never folded into permanent (operator decision 2026-12-18).
def ts_category(free_type, credit_tokens):
    if free_type in ("recurring-daily", "recurring-monthly", "recurring-uncapped"):
        return "permanent"
    if free_type == "keyless":
        return "keyless"
    if free_type == "recurring-credit":
        return "credits"
    if free_type == "one-time-initial":
        # A one-time token grant is credits; a time-boxed offer with no
        # token number ($10 for 7 days) is a trial.
        return "credits" if credit_tokens > 0 else "trial"
    return None  # discontinued: category is gone with the offer


CATEGORY_RANK = {"keyless": 0, "permanent": 1, "credits": 2, "trial": 3, "unknown": 4}
TOS_RANK = {"avoid": 0, "caution": 1, "ambiguous": 2, "unknown": 3, "ok": 4}

# --- base-URL discovery tables (mirror src/free_catalog_discovery.rs) ---
TS_NESTED_PATHS = {"alibaba-cn": "alibaba/cn", "agnes-cn": "agnes/cn",
                   "glm-cn": "glm/cn", "siliconflow-cn": "siliconflow"}
EXECUTOR_HINTS = ("duckchat", "generateAssistantResponse",
                  "aiplatform.googleapis.com/v1/projects")
CHAT_SUFFIXES = ("/chat/completions", "/messages", "/responses")
EXECUTOR_ONLY_IDS = {"agy", "duckduckgo-web", "huggingchat", "kiro",
                     "muse-spark-web", "t3-web", "vertex"}
TS_TOS_EVIDENCE_URL = ("https://github.com/cheaper-inference/OmniRoute/blob/main/"
                       "open-sse/config/freeTierCatalog.ts")
# Bare avoid verdicts in TS FREE_TIER_TOS (no provider terms URL cited
# there): the reason says so instead of inventing terms text.
# DuckDuckGo cites its own terms. Mirrored in free_catalog_discovery.rs.
TOS_AVOID_REASONS = {
    "duckduckgo-web": (
        "Duck.ai terms prohibit automated querying, developing or offering AI "
        "services, and circumventing rate limits/safeguards, and there is no "
        "public API; routing duckchat through this gateway is exactly the "
        "prohibited use.",
        "https://duckduckgo.com/duckai/privacy-terms"),
    "muse-spark-web": (
        "Web-session integration (meta.ai), not a public API. TS OmniRoute "
        "FREE_TIER_TOS classifies it avoid: providers whose terms prohibit "
        "routing through a self-hosted proxy or forbid non-personal use.",
        TS_TOS_EVIDENCE_URL),
    "t3-web": (
        "Web-session integration (t3.chat), not a public API. TS OmniRoute "
        "FREE_TIER_TOS classifies it avoid: providers whose terms prohibit "
        "routing through a self-hosted proxy or forbid non-personal use.",
        TS_TOS_EVIDENCE_URL),
    "agy": (
        "Antigravity CLI OAuth session integration, not a public API. TS "
        "OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms "
        "prohibit routing through a self-hosted proxy or forbid non-personal use.",
        TS_TOS_EVIDENCE_URL),
    "kiro": (
        "Kiro/CodeWhisperer IDE session endpoint, not a public API. TS "
        "OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms "
        "prohibit routing through a self-hosted proxy or forbid non-personal use.",
        TS_TOS_EVIDENCE_URL),
}
for _pid in ("iflytek", "nlpcloud", "ai21"):
    TOS_AVOID_REASONS[_pid] = (
        "TS OmniRoute FREE_TIER_TOS classifies it avoid (terms prohibit "
        "routing through a self-hosted proxy or forbid non-personal use); "
        "the source cites no provider terms URL, so this verdict is "
        "catalog-sourced, not independently verified.",
        TS_TOS_EVIDENCE_URL)


def normalise_url(url):
    """(root, kind) or None. Only known chat suffixes are stripped;
    executor hints / templated URLs classify as executor untouched."""
    if not url:
        return None
    url = url.strip().rstrip("/")
    if not url.startswith(("https://", "http://")):
        return None
    if "{" in url or any(h in url for h in EXECUTOR_HINTS):
        return url, "executor"
    for suf in CHAT_SUFFIXES:
        if url.endswith(suf):
            return url[: -len(suf)], "api-root"
    return url, "api-root"


def make_candidate(source, raw, evidence_url, models_url=None):
    norm = normalise_url(raw)
    if not norm:
        return None
    root, kind = norm
    return {"source": source, "raw": raw.strip().rstrip("/"), "root": root,
            "kind": kind, "evidenceUrl": evidence_url, "modelsUrl": models_url}


def parse_ts_tos(path):
    """FREE_TIER_TOS entries -> {id: (verdict, reason, evidence_url)}.

    The comment block above an entry carries the cited reason/terms
    URL (e.g. '// https://cheapllm.shop/terms (2026-11-27): free
    inference cannot be shared through a router.'). Bare entries get
    (verdict, None, None) and fall back to TOS_AVOID_REASONS.
    """
    text = open(path, encoding="utf-8").read()
    m = re.search(r"FREE_TIER_TOS[^=]*=\s*\{(.*?)\n\};", text, re.S)
    if not m:
        return {}
    out = {}
    comments = []
    for line in m.group(1).splitlines():
        stripped = line.strip()
        if stripped.startswith("//"):
            comments.append(stripped[2:].strip())
            continue
        entry = re.match(r'^(?:"([^"]+)"|(\w[\w-]*))\s*:\s*"(\w+)"', stripped)
        if entry:
            pid = entry.group(1) or entry.group(2)
            verdict = entry.group(3)
            reason = None
            evidence = None
            for comment in comments:
                url = re.search(r'https?://[^\s\)\]]+', comment)
                if url and evidence is None:
                    evidence = url.group(0).rstrip(".,;")
                text_part = re.sub(r'https?://[^\s\)\]]+', "", comment)
                text_part = re.sub(r"\(\d{4}-\d{2}-\d{2}\)\s*:?", "", text_part)
                text_part = text_part.strip(" :")
                if text_part:
                    reason = text_part if reason is None else reason + " " + text_part
            out[pid] = (verdict, reason, evidence)
            comments = []
        elif stripped:
            comments = []
    return out


def parse_own_registry(path):
    text = open(path, encoding="utf-8").read()
    return dict(re.findall(r'entry\(\s*"([^"]+)",\s*Format::\w+,\s*"([^"]+)"', text))


def parse_ts_registry_file(path, evidence_url):
    """One TS registry index.ts -> candidate/executor/anonymous key."""
    text = open(path, encoding="utf-8").read()

    def field(name):
        m = re.search(name + r':\s*"([^"]+)"', text)
        return m.group(1) if m else None

    consts = dict(re.findall(r'const\s+(\w+)\s*=\s*"([^"]+)"', text))

    def expand(u):
        return re.sub(r"\$\{(\w+)\}", lambda m: consts.get(m.group(1), m.group(0)), u)

    urls = []
    for arr, single, tmpl in re.findall(
            r'baseUrls?:\s*(?:\[([^\]]*)\]|"([^"]+)"|`([^`]+)`)', text):
        urls += re.findall(r'"([^"]+)"', arr) if arr else [expand(single or tmpl)]
    urls = [u for u in urls if u.startswith("http")]
    executor = field("executor")
    candidate = None
    if urls:
        candidate = make_candidate("ts-registry", urls[0], evidence_url,
                                   models_url=field("modelsUrl"))
        if candidate and candidate["kind"] == "api-root":
            plain_chat = urls[0].rstrip("/").endswith(("/chat/completions", "/messages"))
            if not plain_chat and executor not in (None, "default", "openai"):
                candidate["kind"] = "executor"
    return {"candidate": candidate, "executor": executor,
            "authType": field("authType"),
            "anonymousApiKey": field("anonymousApiKey")}


def probe_root(root, models_url=None):
    """One unauthenticated GET. Returns (outcome, status)."""
    url = models_url or (root.rstrip("/") + "/models")
    req = urllib.request.Request(
        url, headers={"User-Agent": "omniroute-catalog-discovery/0.1",
                      "Accept": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=12) as resp:
            body = resp.read(65536)
            try:
                doc = json.loads(body)
                n = len(doc.get("data", [])) if isinstance(doc, dict) else 0
            except Exception:
                n = 0
            return ("verified-models" if n else "responds-200"), resp.status
    except urllib.error.HTTPError as e:
        return ("auth-required" if e.code in (401, 403) else f"http-{e.code}"), e.code
    except Exception:
        return "unreachable", None


def parse_ts(path):
    """Parse FREE_MODEL_BUDGETS rows + curated date + evidence comments."""
    text = open(path, encoding="utf-8").read()
    m = re.search(r'FREE_CATALOG_CURATED_AT\s*=\s*"([^"]+)"', text)
    curated_at = m.group(1) if m else None

    rows = []
    evidence_urls = []  # URLs from the comment block above the next row(s)
    previous_was_row = False
    previous_provider = None
    fresh_comment_block = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("//"):
            if previous_was_row:
                # A fresh comment block after rows introduces the next
                # provider block; the previous block's evidence ends here.
                evidence_urls = []
                previous_was_row = False
                fresh_comment_block = True
            for url in re.findall(r"https?://[^\s\"'\)\]]+", stripped):
                evidence_urls.append(url.rstrip(".,;"))
            continue
        if stripped.startswith("{ provider:"):
            row = parse_ts_row(stripped)
            if row["provider"] != previous_provider and not fresh_comment_block:
                # Evidence resets when the provider id changes: a block
                # with no comment of its own must not inherit the
                # previous provider's evidence (the DuckDuckGo bug:
                # doubao's volcengine URL attached to duckduckgo-web).
                evidence_urls = []
            row["evidenceUrls"] = list(OrderedDict.fromkeys(evidence_urls))[:6]
            rows.append(row)
            previous_was_row = True
            previous_provider = row["provider"]
            fresh_comment_block = False
            continue
        if stripped:
            # A non-comment, non-row line (imports, the array header, …)
            # ends any evidence block: file-header URLs are methodology,
            # not evidence for the first provider.
            evidence_urls = []
            previous_was_row = False
            previous_provider = None
            fresh_comment_block = False
    return curated_at, rows


def parse_ts_row(line):
    def s(key):
        m = re.search(key + r':\s*"((?:[^"\\]|\\.)*)"', line)
        return json.loads('"' + m.group(1) + '"') if m else None

    def n(key):
        m = re.search(key + r":\s*([\d_]+)", line)
        return int(m.group(1).replace("_", "")) if m else 0

    def b(key):
        m = re.search(key + r":\s*(true|false)", line)
        return (m.group(1) == "true") if m else None

    pool = re.search(r'poolKey:\s*(?:"([^"]*)"|null)', line)
    gates_m = re.search(r"gates:\s*\[([^\]]*)\]", line)
    gates = re.findall(r'"([^"]+)"', gates_m.group(1)) if gates_m else []
    eligibility = s("eligibilityGate")
    if eligibility and eligibility not in gates:
        gates.append(eligibility)
    return {
        "provider": s("provider"),
        "modelId": s("modelId"),
        "displayName": s("displayName"),
        "monthlyTokens": n("monthlyTokens"),
        "creditTokens": n("creditTokens"),
        "freeType": s("freeType"),
        "poolKey": pool.group(1) if pool and pool.group(1) else None,
        "tos": s("tos"),
        "gates": gates,
        "hardStopGuaranteed": b("hardStopGuaranteed"),
        "trainsOnPrompts": b("trainsOnPrompts"),
    }


def parse_size(value):
    """'128K' -> 128000, '1M' -> 1000000, 'Varies'/'—' -> None."""
    if not value:
        return None
    m = re.match(r"^([\d.,]+)\s*([KM])?$", str(value).strip())
    if not m:
        return None
    num = float(m.group(1).replace(",", ""))
    mult = {"K": 1_000, "M": 1_000_000}.get(m.group(2), 1)
    return int(num * mult)


def parse_rate_limit(raw):
    """Best-effort numeric hints from a human rate-limit string.

    The raw string is always kept alongside; a hint we cannot parse stays
    absent rather than guessed. Learned limits from real 429s refine these
    at runtime.
    """
    hint = {}
    if not raw or raw.strip() in ("—", "-", "Not published"):
        if raw and raw.strip() == "Not published":
            hint["uncertain"] = True
        return hint
    text = raw.replace(",", "")
    patterns = [
        ("rpm", r"([\d.]+)\s*K?\s*RPM"),
        ("rpd", r"([\d.]+)\s*K?\s*RPD"),
        ("tpm", r"([\d.]+)\s*K?\s*TPM"),
        ("tpd", r"([\d.]+)\s*K?\s*TPD"),
    ]
    for key, pat in patterns:
        m = re.search(pat, text, re.I)
        if m:
            value = float(m.group(1))
            if re.search(re.escape(m.group(0))[:0] + r"K\s*" + key.upper(), text, re.I) or \
               re.search(r"[\d.]+\s*K\s*" + key.upper(), text, re.I):
                value *= 1_000
            hint[key] = int(value)
    m = re.search(r"([\d.]+)\s*K?\s*neurons/day", text, re.I)
    if m:
        value = float(m.group(1))
        if re.search(r"[\d.]+\s*K\s*neurons", text, re.I):
            value *= 1_000
        hint["neuronsPerDay"] = int(value)
    m = re.search(r"([\d.]+)\s*(M|K)?\s*tokens/30 days", text, re.I)
    if m:
        hint["monthlyTokens"] = int(float(m.group(1)) * {"M": 1_000_000, "K": 1_000}.get(m.group(2), 1))
    m = re.search(r"~?([\d.]+)\s*(M|K)?\s*tokens/month", text, re.I)
    if m:
        hint["monthlyTokens"] = int(float(m.group(1)) * {"M": 1_000_000, "K": 1_000}.get(m.group(2), 1))
        hint["uncertain"] = True
    m = re.search(r"([\d.]+)\s*req/hr", text, re.I)
    if m:
        hint["rph"] = int(float(m.group(1)))
    m = re.search(r"([\d.]+)\s*requests/hour", text, re.I)
    if m:
        hint["rph"] = int(float(m.group(1)))
    if "shared" in text.lower():
        hint["sharedPool"] = True
    return hint


def modalities_of(modality):
    text = (modality or "").lower()
    out = []
    if "text" in text or "llm" in text or "code" in text or "reasoning" in text:
        out.append("text")
    if "image" in text or "vision" in text or "multimodal" in text or "mllm" in text:
        out.append("image")
    if "audio" in text:
        out.append("audio")
    if "video" in text:
        out.append("video")
    if "embedding" in text:
        out.append("embeddings")
    return out


def empty_provider(pid):
    return {
        "id": pid,
        "name": pid,
        "category": None,
        "categories": [],
        "signupUrl": None,
        "websiteUrl": None,
        "baseUrl": None,
        "baseUrlProvenance": None,
        "anonymousApiKey": None,
        "authType": "unknown",
        "description": None,
        "tos": None,
        "tosReason": None,
        "tosEvidenceUrl": None,
        "gates": [],
        "poolKeys": [],
        "evidenceUrls": [],
        "source": None,
        "sources": [],
        "firstSeen": None,
        "lastSeen": None,
        "status": "unknown",
        "disabledBy": None,
        "provenance": "baseline",
        "models": [],
    }


def add_source(provider, source):
    if source not in provider["sources"]:
        provider["sources"].append(source)
    if provider["source"] is None:
        provider["source"] = source


def add_evidence(holder, urls):
    for url in urls or []:
        if url and url not in holder["evidenceUrls"]:
            holder["evidenceUrls"].append(url)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--ts", required=True)
    ap.add_argument("--mnfst", required=True)
    ap.add_argument("--mnfst-sources")
    ap.add_argument("--providers")
    ap.add_argument("--manual")
    ap.add_argument("--ts-tos", help="TS freeTierCatalog.ts (FREE_TIER_TOS reasons)")
    ap.add_argument("--ts-registry-dir", help="dir of TS registry <id>/index.ts files")
    ap.add_argument("--own-registry", help="this repo's src/registry.rs")
    ap.add_argument("--models-dev", help="models.dev api.json")
    ap.add_argument("--probe", action="store_true",
                    help="unauthenticated GET {root}/models per filled api-root")
    ap.add_argument("--generated-at", required=True,
                    help="ISO date this baseline was generated (kept explicit for reproducibility)")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    providers = {}

    def get_provider(pid):
        if pid not in providers:
            providers[pid] = empty_provider(pid)
        return providers[pid]

    # ---- TS baseline seed -------------------------------------------------
    curated_at, ts_rows = parse_ts(args.ts)
    for row in ts_rows:
        p = get_provider(row["provider"])
        add_source(p, "ts-omniroute")
        add_evidence(p, row["evidenceUrls"])
        p["firstSeen"] = p["firstSeen"] or curated_at
        p["lastSeen"] = curated_at
        discontinued = row["freeType"] == "discontinued"
        quota = {}
        # OpenRouter free models are request-limited (20 RPM, 50 RPD,
        # 1,000 RPD after $10 lifetime credits), not token-limited; the
        # TS seed's monthlyTokens there is an invented conversion.
        if row["provider"] == "openrouter":
            quota.update({"rpm": 20, "rpd": 50,
                          "raw": "20 RPM, 50 RPD (1,000 RPD after $10 lifetime credits)"})
        elif row["provider"] == "cloudflare-ai":
            # Workers AI free allocation is 10,000 neurons/day shared
            # across models, resetting 00:00 UTC. The TS seed's
            # monthlyTokens (e.g. GLM 22.7M) is a blended neuron->token
            # conversion, not a published monthly cap; keeping it made
            # the provider read "resets daily / monthly".
            quota.update({"neuronsPerDay": 10000,
                          "raw": "10K neurons/day (shared)"})
        elif row["monthlyTokens"]:
            quota["monthlyTokens"] = row["monthlyTokens"]
        if row["creditTokens"]:
            quota["creditTokens"] = row["creditTokens"]
        if row["poolKey"]:
            quota["sharedPool"] = True
        model = {
            "id": row["modelId"],
            "displayName": row["displayName"] or row["modelId"],
            "category": ts_category(row["freeType"], row["creditTokens"]),
            "freeType": row["freeType"],
            "status": "discontinued" if discontinued else "active",
            "context": None,
            "maxOutput": None,
            "modalities": [],
            "tools": None,
            "vision": None,
            "thinking": None,
            "quotaHint": quota,
            "poolKey": row["poolKey"],
            "gates": row["gates"],
            "tos": row["tos"],
            "hardStopGuaranteed": row["hardStopGuaranteed"],
            "trainsOnPrompts": row["trainsOnPrompts"],
            "evidenceUrls": row["evidenceUrls"],
            "source": "ts-omniroute",
            "sources": ["ts-omniroute"],
            "firstSeen": curated_at,
            "lastSeen": curated_at,
            "disabledBy": (
                {"source": "ts-omniroute", "reason": "free tier retired in the TS baseline catalog",
                 "at": curated_at}
                if discontinued else None
            ),
        }
        p["models"].append(model)

    # ---- mnfst enrichment + additions ------------------------------------
    mnfst = json.load(open(args.mnfst, encoding="utf-8"))
    mnfst_updated = mnfst.get("lastUpdated")
    evidence_by_provider = {}
    evidence_by_model = {}
    if args.mnfst_sources:
        sources_doc = json.load(open(args.mnfst_sources, encoding="utf-8"))
        for fact in sources_doc.get("sources", []):
            pid = MNFST_IDS.get(fact.get("provider"))
            if not pid or not fact.get("url"):
                continue
            if fact.get("model"):
                evidence_by_model.setdefault((pid, fact["model"]), [])
                if fact["url"] not in evidence_by_model[(pid, fact["model"])]:
                    evidence_by_model[(pid, fact["model"])].append(fact["url"])
            else:
                evidence_by_provider.setdefault(pid, [])
                if fact["url"] not in evidence_by_provider[pid]:
                    evidence_by_provider[pid].append(fact["url"])

    for entry in mnfst.get("providers", []):
        pid = MNFST_IDS.get(entry["name"])
        if not pid:
            print(f"warning: no id mapping for mnfst provider {entry['name']!r}", file=sys.stderr)
            continue
        p = get_provider(pid)
        is_new = "ts-omniroute" not in p["sources"]
        add_source(p, "mnfst")
        p["name"] = entry["name"] if is_new else p["name"]
        p["signupUrl"] = p["signupUrl"] or entry.get("url")
        p["baseUrl"] = p["baseUrl"] or entry.get("baseUrl")
        p["description"] = entry.get("description") or p["description"]
        if pid in MNFST_KEYLESS:
            p["authType"] = "none"
        elif p["authType"] == "unknown":
            p["authType"] = "api-key"
        for gate in MNFST_GATES.get(pid, []):
            if gate not in p["gates"]:
                p["gates"].append(gate)
        add_evidence(p, evidence_by_provider.get(pid, []))
        if p["firstSeen"] is None or (mnfst_updated and mnfst_updated < p["firstSeen"]):
            p["firstSeen"] = mnfst_updated
        if p["lastSeen"] is None or (mnfst_updated and mnfst_updated > p["lastSeen"]):
            p["lastSeen"] = mnfst_updated

        by_id = {m["id"]: m for m in p["models"]}
        for m_entry in entry.get("models", []):
            model_id = m_entry.get("id")
            if not model_id:
                # "+ 55 more models" style rows: a count, not a model. The
                # provider description already carries that fact.
                continue
            rate_raw = m_entry.get("rateLimit")
            parsed = parse_rate_limit(rate_raw)
            if rate_raw and rate_raw.strip() not in ("—", "-"):
                parsed.setdefault("raw", rate_raw)
            modality = m_entry.get("modality") or ""
            existing = by_id.get(model_id)
            if existing is not None:
                # Enrich only. TS is newer: status/category/budget stay.
                if "mnfst" not in existing["sources"]:
                    existing["sources"].append("mnfst")
                existing["context"] = existing["context"] or parse_size(m_entry.get("context"))
                existing["maxOutput"] = existing["maxOutput"] or parse_size(m_entry.get("maxOutput"))
                if not existing["modalities"]:
                    existing["modalities"] = modalities_of(modality)
                if "vision" in modality.lower() or "image" in modality.lower():
                    existing["vision"] = True
                if "reasoning" in modality.lower():
                    existing["thinking"] = True
                # Fill quota fields the TS budget does not carry (rpm/rpd…)
                # without overwriting its token budget.
                for key, value in parsed.items():
                    if pid == "cloudflare-ai" and key == "monthlyTokens":
                        continue
                    existing["quotaHint"].setdefault(key, value)
                add_evidence(existing, evidence_by_model.get((pid, model_id), []))
            else:
                category = "keyless" if pid in MNFST_KEYLESS else "permanent"
                model = {
                    "id": model_id,
                    "displayName": m_entry.get("name") or model_id,
                    "category": category,
                    "freeType": "keyless" if category == "keyless" else "permanent-free",
                    "status": "active",
                    "context": parse_size(m_entry.get("context")),
                    "maxOutput": parse_size(m_entry.get("maxOutput")),
                    "modalities": modalities_of(modality),
                    "tools": None,
                    "vision": True if ("vision" in modality.lower() or "image" in modality.lower()) else None,
                    "thinking": True if "reasoning" in modality.lower() else None,
                    "quotaHint": parsed,
                    "poolKey": pid if parsed.get("sharedPool") else None,
                    "gates": list(MNFST_GATES.get(pid, [])),
                    "tos": None,
                    "hardStopGuaranteed": None,
                    "trainsOnPrompts": None,
                    "evidenceUrls": evidence_by_model.get((pid, model_id), []),
                    "source": "mnfst",
                    "sources": ["mnfst"],
                    "firstSeen": mnfst_updated,
                    "lastSeen": mnfst_updated,
                    "disabledBy": None,
                }
                p["models"].append(model)
                by_id[model_id] = model

    # ---- dashboard providers.json enrichment ------------------------------
    if args.providers:
        catalog = json.load(open(args.providers, encoding="utf-8"))
        by_id = {entry["id"]: entry for entry in catalog}
        auth_map = {"apikey": "api-key", "oauth": "oauth", "none": "none", "cookie": "cookie"}
        for pid, p in providers.items():
            entry = by_id.get(pid)
            if not entry:
                continue
            if p["name"] == pid:
                p["name"] = entry.get("name") or pid
            p["websiteUrl"] = p["websiteUrl"] or entry.get("website")
            if p["authType"] == "unknown" and entry.get("auth") in auth_map:
                p["authType"] = auth_map[entry["auth"]]
            if not p["description"] and entry.get("freeNote"):
                p["description"] = entry["freeNote"]

    # ---- manual entries ----------------------------------------------------
    manual_count = 0
    manual_ids = set()
    if args.manual:
        manual = json.load(open(args.manual, encoding="utf-8"))
        for entry in manual.get("providers", []):
            pid = entry["id"]
            manual_ids.add(pid)
            p = get_provider(pid)
            # Manual curation is the freshest word on these providers.
            p["name"] = entry.get("name") or p["name"]
            for field in ("signupUrl", "websiteUrl", "baseUrl", "authType",
                          "description", "tos"):
                if entry.get(field):
                    p[field] = entry[field]
            for gate in entry.get("gates", []):
                if gate not in p["gates"]:
                    p["gates"].append(gate)
            add_evidence(p, entry.get("evidenceUrls", []))
            add_source(p, "manual")
            p["source"] = "manual"
            p["firstSeen"] = p["firstSeen"] or entry.get("firstSeen")
            p["lastSeen"] = entry.get("lastSeen") or p["lastSeen"]
            by_id = {m["id"]: m for m in p["models"]}
            for m_entry in entry.get("models", []):
                model = {
                    "id": m_entry["id"],
                    "displayName": m_entry.get("displayName") or m_entry["id"],
                    "category": m_entry.get("category"),
                    "freeType": m_entry.get("freeType"),
                    "status": m_entry.get("status", "active"),
                    "context": m_entry.get("context"),
                    "maxOutput": m_entry.get("maxOutput"),
                    "modalities": m_entry.get("modalities", []),
                    "tools": m_entry.get("tools"),
                    "vision": m_entry.get("vision"),
                    "thinking": m_entry.get("thinking"),
                    "quotaHint": m_entry.get("quotaHint", {}),
                    "poolKey": m_entry.get("poolKey"),
                    "gates": m_entry.get("gates", []),
                    "tos": entry.get("tos"),
                    "hardStopGuaranteed": None,
                    "trainsOnPrompts": None,
                    "evidenceUrls": m_entry.get("evidenceUrls", []),
                    "source": "manual",
                    "sources": ["manual"],
                    "firstSeen": entry.get("firstSeen"),
                    "lastSeen": entry.get("lastSeen"),
                    "disabledBy": None,
                }
                if model["id"] in by_id:
                    p["models"][p["models"].index(by_id[model["id"]])] = model
                else:
                    p["models"].append(model)
                manual_count += 1


    # ---- base-URL discovery + ToS-avoid reasons ---------------------------
    # Mirrors src/free_catalog_discovery.rs. Manual baseUrls win outright;
    # otherwise trust order own > ts-registry > mnfst > evidence >
    # models.dev, conflicts keep the loser as an alternate.
    own_registry = parse_own_registry(args.own_registry) if args.own_registry else {}
    models_dev = {}
    if args.models_dev:
        doc = json.load(open(args.models_dev, encoding="utf-8"))
        models_dev = {pid: entry.get("api") for pid, entry in doc.items()
                      if isinstance(entry, dict)}
    ts_tos = parse_ts_tos(args.ts_tos) if args.ts_tos else {}
    mnfst_base = {}
    for entry in mnfst.get("providers", []):
        pid = MNFST_IDS.get(entry["name"])
        if pid and entry.get("baseUrl"):
            mnfst_base[pid] = entry["baseUrl"]

    def provider_tos(p):
        if p["tos"]:
            return p["tos"]
        values = [m["tos"] for m in p["models"]
                  if m["status"] == "active" and m.get("tos")]
        return min(values, key=lambda t: TOS_RANK.get(t, 99)) if values else None

    pending_probe = []  # (provider, chosen, candidates)
    for p in providers.values():
        pid = p["id"]
        if provider_tos(p) == "avoid":
            harvested = ts_tos.get(pid)
            if harvested and harvested[1]:
                p["tosReason"] = harvested[1]
                p["tosEvidenceUrl"] = harvested[2] or TS_TOS_EVIDENCE_URL
            elif pid in TOS_AVOID_REASONS:
                p["tosReason"], p["tosEvidenceUrl"] = TOS_AVOID_REASONS[pid]

        candidates = []
        if pid in own_registry:
            cand = make_candidate("own-registry", own_registry[pid], "src/registry.rs")
            if cand:
                candidates.append(cand)
        executor_hint = None
        if args.ts_registry_dir:
            rel = TS_NESTED_PATHS.get(pid, pid)
            ts_path = os.path.join(args.ts_registry_dir, rel, "index.ts")
            if os.path.exists(ts_path):
                evidence = ("https://github.com/cheaper-inference/OmniRoute/blob/main/"
                            f"open-sse/config/providers/registry/{rel}/index.ts")
                ts_entry = parse_ts_registry_file(ts_path, evidence)
                executor_hint = ts_entry["executor"]
                if ts_entry["candidate"]:
                    candidates.append(ts_entry["candidate"])
                if ts_entry["anonymousApiKey"]:
                    # Documented anonymous credential (AI Horde): no
                    # operator key required, whatever the seed auth says.
                    p["anonymousApiKey"] = ts_entry["anonymousApiKey"]
                    p["authType"] = "none"
        if pid in mnfst_base:
            cand = make_candidate(
                "mnfst", mnfst_base[pid],
                "https://github.com/mnfst/awesome-free-llm-apis")
            if cand:
                candidates.append(cand)
        for url in p["evidenceUrls"]:
            trimmed = url.rstrip("/")
            if trimmed.endswith("/models") and trimmed.startswith("http"):
                candidates.append({
                    "source": "catalog-evidence", "raw": trimmed,
                    "root": trimmed[: -len("/models")], "kind": "api-root",
                    "evidenceUrl": trimmed, "modelsUrl": trimmed})
                break
        if models_dev.get(pid):
            cand = make_candidate("models.dev", models_dev[pid],
                                  "https://models.dev/api.json")
            if cand:
                candidates.append(cand)

        if pid in manual_ids and p["baseUrl"]:
            norm = normalise_url(p["baseUrl"])
            p["baseUrlProvenance"] = {
                "source": "manual", "confidence": "high", "verifiedAt": None,
                "kind": norm[1] if norm else "api-root",
                "evidenceUrl": "tools/free-catalog/manual.json",
                "probe": None, "alternates": []}
            chosen = {"root": p["baseUrl"], "kind": p["baseUrlProvenance"]["kind"],
                      "modelsUrl": None}
            pending_probe.append((p, chosen, candidates))
            continue

        chosen = next((c for c in candidates if c["kind"] == "api-root"),
                      candidates[0] if candidates else None)
        if chosen and "{" not in chosen["raw"]:
            # Templated candidate extending the chosen root (Cloudflare
            # {account_id}) is the honest endpoint; the dynamic prefix
            # alone would onboard a broken root.
            templated = next(
                (c for c in candidates
                 if c["kind"] == "executor" and "{" in c["raw"]
                 and c["raw"].startswith(chosen["root"] + "/")), None)
            if templated:
                chosen = templated
        if chosen is None:
            if executor_hint or pid in EXECUTOR_ONLY_IDS:
                rel = TS_NESTED_PATHS.get(pid, pid)
                p["baseUrlProvenance"] = {
                    "source": "ts-registry", "confidence": "medium",
                    "verifiedAt": None, "kind": "executor",
                    "evidenceUrl": ("https://github.com/cheaper-inference/OmniRoute/"
                                    f"blob/main/open-sse/config/providers/registry/{rel}/index.ts"),
                    "probe": {"outcome": "skipped", "status": None},
                    "alternates": []}
            continue
        p["baseUrl"] = chosen["root"]
        alternates = []
        for cand in candidates:
            if cand["root"] != chosen["root"] and not any(
                    a["source"] == cand["source"] and a["root"] == cand["root"]
                    for a in alternates):
                alternates.append({"source": cand["source"], "root": cand["root"],
                                   "kind": cand["kind"]})
        p["baseUrlProvenance"] = {
            "source": chosen["source"], "confidence": None, "verifiedAt": None,
            "kind": chosen["kind"], "evidenceUrl": chosen["evidenceUrl"],
            "probe": None, "alternates": alternates}
        pending_probe.append((p, chosen, candidates))

    if args.probe:
        def do_probe(item):
            p, chosen, _ = item
            if chosen["kind"] != "api-root" or provider_tos(p) == "avoid":
                return item, ("skipped", None)
            return item, probe_root(chosen["root"], chosen.get("modelsUrl"))

        with concurrent.futures.ThreadPoolExecutor(max_workers=16) as ex:
            for (p, chosen, candidates), (outcome, status) in ex.map(do_probe, pending_probe):
                prov = p["baseUrlProvenance"]
                prov["probe"] = {"outcome": outcome, "status": status}
                if outcome != "skipped":
                    prov["verifiedAt"] = int(time.time())
    for p, chosen, candidates in pending_probe:
        prov = p["baseUrlProvenance"]
        if prov["source"] == "manual":
            continue
        agree = len({c["source"] for c in candidates
                     if c["root"] == chosen["root"] and c["kind"] == chosen["kind"]}) >= 2
        outcome = (prov.get("probe") or {}).get("outcome")
        if agree or outcome in ("verified-models", "auth-required"):
            prov["confidence"] = "high"
        elif prov["source"] in ("own-registry", "ts-registry"):
            prov["confidence"] = "medium"
        else:
            prov["confidence"] = "low"
        if not prov["alternates"]:
            del prov["alternates"]

    # ---- derive provider-level fields --------------------------------------
    for p in providers.values():
        if p["name"] == p["id"]:
            p["name"] = p["id"].replace("-", " ").title()
        active = [m for m in p["models"] if m["status"] == "active"]
        categories = sorted(
            {m["category"] for m in active if m["category"]},
            key=lambda c: CATEGORY_RANK.get(c, 99),
        )
        p["categories"] = categories
        p["category"] = categories[0] if categories else None
        p["status"] = "active" if active else (
            "discontinued" if p["models"] else "unknown")
        if p["status"] == "discontinued" and p["disabledBy"] is None:
            p["disabledBy"] = {
                "source": p["source"],
                "reason": "every catalogued free model is discontinued",
                "at": p["lastSeen"],
            }
        gates = list(p["gates"])
        for m in active:
            for gate in m["gates"]:
                if gate not in gates:
                    gates.append(gate)
        p["gates"] = gates
        p["poolKeys"] = sorted({m["poolKey"] for m in p["models"] if m["poolKey"]})
        tos_values = [m["tos"] for m in active if m.get("tos")]
        if tos_values and p["tos"] is None:
            p["tos"] = min(tos_values, key=lambda t: TOS_RANK.get(t, 99))
        if any(m["category"] == "keyless" for m in active) and p["authType"] == "unknown":
            p["authType"] = "none"
        p["evidenceUrls"] = p["evidenceUrls"][:12]
        if p["authType"] == "none" and active and "keyless" not in p["categories"]:
            # No-key access is a provider-level fact (mnfst documents it for
            # kilocode) even when every model row says recurring/permanent.
            p["categories"].insert(0, "keyless")
            p["category"] = "keyless"
        p["models"].sort(key=lambda m: (m["status"] != "active", m["id"].lower()))

    ordered = sorted(
        providers.values(),
        key=lambda p: (p["status"] != "active",
                       CATEGORY_RANK.get(p["category"], 99),
                       p["name"].lower()),
    )

    def count_models(source=None, status=None, category=None):
        n = 0
        for p in ordered:
            for m in p["models"]:
                if source and source not in m["sources"]:
                    continue
                if status and m["status"] != status:
                    continue
                if category and m["category"] != category:
                    continue
                n += 1
        return n

    document = {
        "schemaVersion": 1,
        "generatedAt": args.generated_at,
        "sources": [
            {
                "id": "ts-omniroute",
                "name": "OmniRoute (TypeScript) free-model catalog baseline",
                "url": "https://github.com/cheaper-inference/OmniRoute/blob/main/open-sse/config/freeModelCatalog.data.ts",
                "license": "MIT",
                "curatedAt": curated_at,
                "models": count_models(source="ts-omniroute"),
            },
            {
                "id": "mnfst",
                "name": "mnfst/awesome-free-llm-apis",
                "url": "https://github.com/mnfst/awesome-free-llm-apis",
                "license": "CC0-1.0",
                "curatedAt": mnfst_updated,
                "models": count_models(source="mnfst"),
            },
            {
                "id": "ts-registry",
                "name": "OmniRoute (TypeScript) provider registry (base URLs)",
                "url": "https://github.com/cheaper-inference/OmniRoute/tree/main/open-sse/config/providers/registry",
                "license": "MIT",
                "curatedAt": curated_at,
                "models": 0,
            },
            {
                "id": "models.dev",
                "name": "models.dev provider directory (base URLs)",
                "url": "https://models.dev/api.json",
                "license": "MIT",
                "curatedAt": args.generated_at,
                "models": 0,
            },
            {
                "id": "manual",
                "name": "Hand-curated entries (tools/free-catalog/manual.json)",
                "url": None,
                "license": "MIT (this repository)",
                "curatedAt": args.generated_at,
                "models": count_models(source="manual"),
            },
        ],
        "providers": ordered,
    }

    def prune(value):
        if isinstance(value, dict):
            return {k: prune(v) for k, v in value.items()
                    if v is not None and v != [] and v != {}}
        if isinstance(value, list):
            return [prune(v) for v in value]
        return value

    with open(args.out, "w", encoding="utf-8") as fh:
        json.dump(prune(document), fh, ensure_ascii=False, indent=1)
        fh.write("\n")

    by_category = Counter(m["category"] for p in ordered for m in p["models"]
                          if m["status"] == "active")
    by_status = Counter(m["status"] for p in ordered for m in p["models"])
    print(f"providers: {len(ordered)} "
          f"({sum(1 for p in ordered if p['status'] == 'active')} active, "
          f"{sum(1 for p in ordered if p['status'] == 'discontinued')} discontinued)")
    print(f"models: {sum(by_status.values())} {dict(by_status)}")
    print(f"active models by category: {dict(by_category)}")
    print(f"active providers by category: "
          f"{dict(Counter(p['category'] for p in ordered if p['status'] == 'active'))}")
    print(f"manual models: {manual_count}")
    with_url = [p for p in ordered if p.get("baseUrl")]
    kinds = Counter((p.get("baseUrlProvenance") or {}).get("kind") for p in ordered)
    confidences = Counter((p.get("baseUrlProvenance") or {}).get("confidence")
                          for p in with_url)
    probes = Counter(((p.get("baseUrlProvenance") or {}).get("probe") or {}).get("outcome")
                     for p in ordered)
    print(f"baseUrl coverage: {len(with_url)}/{len(ordered)} kinds={dict(kinds)} "
          f"confidence={dict(confidences)} probes={dict(probes)}")
    print("executor-kind:", sorted(
        p["id"] for p in ordered
        if (p.get("baseUrlProvenance") or {}).get("kind") == "executor"))
    print("no endpoint:", sorted(p["id"] for p in ordered if not p.get("baseUrl")))
    print(f"wrote {args.out}")


if __name__ == "__main__":
    main()
