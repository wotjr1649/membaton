"""Plan check S1c: record shapes of Claude and Codex transcripts, without their content.
Prints record types, key sets, content block types, tool names, error and exit-code fields, compaction,
interruption and side-chain markers as counts only. Usage: python -I transcript_shapes.py <claude|codex> <root> [max_files]"""
import collections, glob, json, os, sys

def shape(v, depth=0):
    if isinstance(v, dict):
        return {k: shape(x, depth + 1) for k, x in sorted(v.items())} if depth < 2 else "obj"
    if isinstance(v, list):
        return ["list", shape(v[0], depth + 1)] if v and depth < 2 else "list"
    return type(v).__name__

def claude(files):
    c = collections.Counter(); keys = {}; blocks = collections.Counter(); tools = collections.Counter(); misc = collections.Counter()
    for f in files:
        sid = os.path.splitext(os.path.basename(f))[0]
        for line in open(f, encoding="utf-8", errors="replace"):
            try: r = json.loads(line)
            except Exception: misc["bad_line"] += 1; continue
            t = r.get("type"); st = r.get("subtype"); c[(t, st)] += 1
            keys.setdefault(str((t, st)), set()).update(r.keys())
            if r.get("isSidechain"): misc["isSidechain"] += 1
            if r.get("isApiErrorMessage"): misc["isApiErrorMessage"] += 1
            if r.get("isCompactSummary"): misc["isCompactSummary"] += 1
            if r.get("isMeta"): misc["isMeta"] += 1
            if r.get("sessionId") and r.get("sessionId") != sid: misc["sessionId_differs_from_file"] += 1
            if t == "attachment": misc["attachment:" + str((r.get("attachment") or {}).get("type"))] += 1
            m = r.get("message")
            if isinstance(m, dict):
                cont = m.get("content")
                if isinstance(cont, str):
                    blocks[(t, "str")] += 1
                    if cont.startswith("[Request interrupted by user"): misc["interrupt_marker"] += 1
                    if cont.startswith("<command-name>"): misc["slash_command_text"] += 1
                    if "<system-reminder>" in cont[:200]: misc["system_reminder_text"] += 1
                elif isinstance(cont, list):
                    for b in cont:
                        if not isinstance(b, dict): continue
                        bt = b.get("type"); blocks[(t, bt)] += 1
                        if bt == "tool_use": tools[b.get("name")] += 1
                        if bt == "tool_result":
                            if b.get("is_error"): misc["tool_result_is_error"] += 1
                            if isinstance(b.get("content"), list): misc["tool_result_content_list"] += 1
                        if bt == "text" and str(b.get("text", "")).startswith("[Request interrupted by user"): misc["interrupt_marker"] += 1
            tur = r.get("toolUseResult")
            if isinstance(tur, dict):
                for k in ("exitCode", "returnCodeInterpretation", "interrupted", "is_error", "filePath", "structuredPatch", "stderr"):
                    if k in tur: misc["toolUseResult." + k] += 1
    return {"files": len(files), "types": {str(k): v for k, v in c.most_common()},
            "keys": {k: sorted(v) for k, v in keys.items()}, "blocks": {str(k): v for k, v in blocks.most_common()},
            "tools": dict(tools.most_common(40)), "misc": dict(misc)}

def codex(files):
    c = collections.Counter(); keys = {}; tools = collections.Counter(); misc = collections.Counter()
    for f in files:
        first = True
        for line in open(f, encoding="utf-8", errors="replace"):
            try: r = json.loads(line)
            except Exception: misc["bad_line"] += 1; continue
            t = r.get("type"); p = r.get("payload") if isinstance(r.get("payload"), dict) else {}
            pt = p.get("type"); role = p.get("role")
            k = (t, pt, role); c[k] += 1
            keys.setdefault(str(k), set()).update(p.keys())
            if t == "session_meta":
                for kk in ("forked_from_id", "forked_from", "source", "originator", "cli_version", "instructions", "base_instructions"):
                    if kk in p: misc["session_meta." + kk] += 1
                if not first: misc["session_meta_not_first"] += 1
            if pt in ("function_call", "custom_tool_call", "local_shell_call"): tools[p.get("name") or pt] += 1
            if t == "event_msg" and pt == "item_completed" and isinstance(p.get("item"), dict):
                misc["item_completed:" + str(p["item"].get("type"))] += 1
            if t == "event_msg" and pt in ("turn_aborted", "context_compacted", "error", "stream_error"): misc["event:" + pt] += 1
            if t == "compacted": misc["compacted_record"] += 1
            if pt == "custom_tool_call_output" and isinstance(p.get("output"), str):
                if p["output"].lstrip().startswith("{"): misc["custom_output_json"] += 1
                else: misc["custom_output_text"] += 1
                if "Exit code:" in p["output"][:300] or "exit_code" in p["output"][:300]: misc["custom_output_mentions_exit"] += 1
            if pt == "custom_tool_call" and isinstance(p.get("input"), str) and p["input"].startswith("*** Begin Patch"): misc["patch_input"] += 1
            if pt in ("function_call_output", "custom_tool_call_output"):
                o = p.get("output")
                if isinstance(o, str) and o[:1] == "{":
                    try:
                        oj = json.loads(o)
                        if isinstance(oj, dict):
                            for kk in ("metadata", "output"): 
                                if kk in oj: misc["output_json." + kk] += 1
                            md = oj.get("metadata")
                            if isinstance(md, dict) and "exit_code" in md: misc["output_json.metadata.exit_code"] += 1
                    except Exception: misc["output_not_json"] += 1
                elif isinstance(o, str):
                    if "Exit code:" in o[:200] or "exit code" in o[:200].lower(): misc["output_text_exit_code"] += 1
            if role == "user" and isinstance(p.get("content"), list):
                for b in p["content"]:
                    tx = str(b.get("text", ""))[:200]
                    if tx.startswith("<environment_context>"): misc["user_env_context"] += 1
                    if tx.startswith("# AGENTS.md") or "<INSTRUCTIONS>" in tx: misc["user_instructions_preamble"] += 1
            first = False
    return {"files": len(files), "types": {str(k): v for k, v in c.most_common()},
            "keys": {k: sorted(v) for k, v in keys.items()}, "tools": dict(tools.most_common(40)), "misc": dict(misc)}

host, root = sys.argv[1], sys.argv[2]; n = int(sys.argv[3]) if len(sys.argv) > 3 else 40
pat = os.path.join(root, "**", "*.jsonl") if host == "claude" else os.path.join(root, "**", "rollout-*.jsonl")
allf = sorted(glob.glob(pat, recursive=True), key=os.path.getmtime, reverse=True)
files = allf[:n]
res = (claude if host == "claude" else codex)(files)
res["all_files"] = len(allf)
if host == "claude":
    res["subagent_files"] = sum(1 for f in allf if os.sep + "subagents" + os.sep in f)
    res["layout_examples"] = sorted({os.path.relpath(f, root).count(os.sep) for f in allf})
print(json.dumps(res, ensure_ascii=False, indent=1))
