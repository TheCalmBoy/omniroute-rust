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
import json
import re
import sys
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


def parse_ts(path):
    """Parse FREE_MODEL_BUDGETS rows + curated date + evidence comments."""
    text = open(path, encoding="utf-8").read()
    m = re.search(r'FREE_CATALOG_CURATED_AT\s*=\s*"([^"]+)"', text)
    curated_at = m.group(1) if m else None

    rows = []
    evidence_urls = []  # URLs from the comment block above the next row(s)
    previous_was_row = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("//"):
            if previous_was_row:
                # A fresh comment block after rows introduces the next
                # provider block; the previous block's evidence ends here.
                evidence_urls = []
                previous_was_row = False
            for url in re.findall(r"https?://[^\s\"'\)\]]+", stripped):
                evidence_urls.append(url.rstrip(".,;"))
            continue
        if stripped.startswith("{ provider:"):
            row = parse_ts_row(stripped)
            row["evidenceUrls"] = list(OrderedDict.fromkeys(evidence_urls))[:6]
            rows.append(row)
            previous_was_row = True
            continue
        if stripped:
            # A non-comment, non-row line (imports, the array header, …)
            # ends any evidence block: file-header URLs are methodology,
            # not evidence for the first provider.
            evidence_urls = []
            previous_was_row = False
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
        "authType": "unknown",
        "description": None,
        "tos": None,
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
        if row["monthlyTokens"]:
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
    if args.manual:
        manual = json.load(open(args.manual, encoding="utf-8"))
        for entry in manual.get("providers", []):
            pid = entry["id"]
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
    print(f"wrote {args.out}")


if __name__ == "__main__":
    main()
