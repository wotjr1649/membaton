"""Writes a one-model Codex catalog ({"models": [entry]}) from a models_cache.json, with apply_patch_tool_type null.
Usage: python -I make_catalog.py <models_cache.json> <slug> <out models.json>"""
import json, sys
src, slug, out = sys.argv[1:4]
cache = json.load(open(src, encoding="utf-8"))
models = cache.get("models") if isinstance(cache, dict) else None
entry = next((m for m in models or [] if m.get("slug") == slug), None)
if entry is None:
    sys.exit("model %s not in %s (%d models)" % (slug, src, len(models or [])))
was = entry.get("apply_patch_tool_type")
entry = dict(entry, apply_patch_tool_type=None)
json.dump({"models": [entry]}, open(out, "w", encoding="utf-8"), ensure_ascii=False)
print(json.dumps({"slug": slug, "apply_patch_tool_type_was": was, "keys": len(entry), "cache_top_keys": sorted(cache)[:10]}))
