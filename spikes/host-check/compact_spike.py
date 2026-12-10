"""Claude compact session-start spike (rca 0014-pre section 3): test-only files, a debug membaton, captured hook I/O.

  python -I compact_spike.py setup <out> <membaton.exe> <port>   test home, plugin copy with a logging hook wrapper, git work dir
  python -I compact_spike.py notice <out> on|off                  invalid summarizer list (a session-start notice, JSON output) or none
  python -I compact_spike.py analyze <out>                         per SessionStart hook: what it printed (nonce only) and what the
                                                                   test transcript recorded (record types, offsets, context chain;
                                                                   a subagent's own file when the input has agent_id)
Never points at the real ~/.membaton; reads only transcripts named by this spike's own hook inputs.
"""
import json, os, re, shutil, sqlite3, subprocess, sys, time

NONCE = re.compile(r'<membaton-data nonce=([0-9a-f]{16})>')


def setup(out, exe, port):
    for d in ('home', 'bin', 'hooks', 'work'):
        os.makedirs(os.path.join(out, d), exist_ok=True)
    shutil.copy2(exe, os.path.join(out, 'bin', 'membaton.exe'))
    notice(out, 'off', port)
    repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    plug = os.path.join(out, 'plugin-claude')
    shutil.copytree(os.path.join(repo, '..', 'plugin', 'claude'), plug)
    os.remove(os.path.join(plug, '.mcp.json'))  # the real relay line would reach the installed exe
    fwd = lambda p: p.replace('\\', '/')
    wrap = os.path.join(out, 'wrap.sh')
    with open(wrap, 'w', newline='\n') as f:
        f.write('#!/bin/bash\n'
                f'ev="$1"; d="{fwd(out)}/hooks"; ts=$(date +%s%3N)-$$\n'
                'cat > "$d/$ts-$ev.in.json"\n'
                f'"{fwd(out)}/bin/membaton.exe" hook claude "$ev" < "$d/$ts-$ev.in.json" > "$d/$ts-$ev.out.txt"\n'
                'echo $? > "$d/$ts-$ev.exit"; date +%s%3N > "$d/$ts-$ev.end"\n'
                'cat "$d/$ts-$ev.out.txt"\nexit 0\n')
    line = lambda ev, t: [{'type': 'command', 'command': f'bash "{fwd(wrap)}" {ev}', 'timeout': t}]
    hooks = {'hooks': {
        'SessionStart': [{'matcher': 'startup|resume|clear|compact|fork', 'hooks': line('session-start', 10)}],
        'UserPromptSubmit': [{'hooks': line('prompt', 5)}],
        'Stop': [{'hooks': line('stop', 5)}], 'StopFailure': [{'hooks': line('stop', 5)}]}}
    json.dump(hooks, open(os.path.join(plug, 'hooks', 'hooks.json'), 'w'), indent=2)
    json.dump({'mcpServers': {}}, open(os.path.join(out, 'mcp.json'), 'w'))
    work = os.path.join(out, 'work')
    g = lambda *a: subprocess.run(['git', '-C', work, '-c', 'user.name=spike', '-c', 'user.email=spike@invalid', *a], check=True)
    g('init', '-q'); g('commit', '-q', '--allow-empty', '-m', 'spike')
    # context for the automatic compaction cases: plain text files of about 12k tokens each
    for i in range(1, 7):
        with open(os.path.join(work, f'notes{i}.txt'), 'w') as f:
            for n in range(1200):
                f.write(f'notes{i} line {n}: the spike measures whether a compaction keeps the session-start hook output.\n')


def notice(out, mode, port=None):
    p = os.path.join(out, 'home', 'settings.json')
    s = json.load(open(p)) if os.path.exists(p) else {}
    if port:
        s['daemon'] = {'port': int(port)}
    s['summarizer'] = {'backends': ['bogus']} if mode == 'on' else {'backends': []}
    json.dump(s, open(p, 'w'))


def chain(recs, uuid):
    by = {r.get('uuid'): r for _, _, r in recs if r.get('uuid')}
    seen = []
    while uuid and uuid in by and len(seen) < 100000:
        seen.append(uuid)
        r = by[uuid]
        uuid = r.get('parentUuid') or r.get('logicalParentUuid')
    return set(seen)


def analyze(out):
    hd = os.path.join(out, 'hooks')
    db = sqlite3.connect('file:' + os.path.join(out, 'home', 'membaton.db').replace('\\', '/') + '?mode=ro', uri=True)
    ledger = {n: (s, src, att, off, due, served) for n, s, src, att, off, due, served in db.execute(
        "SELECT nonce, state, source, attempt, from_offset, due_ms, served_ms FROM delivery WHERE host='claude'")}
    events = []
    for f in sorted(os.listdir(hd)):
        if not f.endswith('.in.json'):
            continue
        base = f[:-8]
        ev = base.split('-', 2)[2]
        inp = json.load(open(os.path.join(hd, f), encoding='utf-8'))
        outp = open(os.path.join(hd, base + '.out.txt'), encoding='utf-8', errors='replace').read()
        code = open(os.path.join(hd, base + '.exit')).read().strip() if os.path.exists(os.path.join(hd, base + '.exit')) else None
        events.append((int(base.split('-')[0]), ev, inp, outp, code))
    root = os.path.normcase(os.path.join(os.path.expanduser('~'), '.claude', 'projects'))
    for t, ev, inp, outp, code in events:
        line = {'t': t, 'event': ev, 'source': inp.get('source'), 'exit': code, 'session': inp.get('session_id', '')[:8]}
        if ev != 'session-start':
            print(json.dumps(line)); continue
        n = NONCE.search(outp)
        line['form'] = 'json' if outp.lstrip().startswith('{') else ('plain' if outp else 'empty')
        line['nonce'] = n.group(1) if n else None
        if n:
            st = ledger.get(n.group(1))
            line['ledger'] = dict(zip(['state', 'source', 'attempt', 'from_offset', 'due_ms', 'served_ms'], st)) if st else None
        tp = inp.get('transcript_path') or ''
        if inp.get('agent_id'):
            # a subagent's compaction: the hook names the main transcript, the host writes the subagent's own file
            line['agent'] = inp.get('agent_type')
            tp = os.path.join(tp[:-len('.jsonl')], 'subagents', 'agent-' + inp['agent_id'] + '.jsonl')
        # only this spike's own test session transcripts
        if n and os.path.normcase(os.path.abspath(tp)).startswith(root) and os.path.isfile(tp):
            data = open(tp, 'rb').read()
            recs, off = [], 0
            for raw in data.split(b'\n'):
                try:
                    recs.append((off, len(recs), json.loads(raw)))
                except ValueError:
                    pass
                off += len(raw) + 1
            hits = [(o, i, r) for o, i, r in recs if n.group(1).encode() in json.dumps(r).encode()]
            line['hits'] = [{'offset': o, 'type': r.get('type'), 'attachment': (r.get('attachment') or {}).get('type'),
                             'hookEvent': (r.get('attachment') or {}).get('hookEvent'), 'isMeta': r.get('isMeta')} for o, i, r in hits]
            bounds = [(o, r.get('timestamp'), (r.get('compactMetadata') or {}).get('trigger')) for o, i, r in recs
                      if r.get('type') == 'system' and r.get('subtype') == 'compact_boundary']
            line['boundaries'] = bounds
            # in the next request: the hit lies on the parent chain of the first assistant record after it
            if hits:
                o0, i0, h = hits[0]
                nxt = next((r for o, i, r in recs if i > i0 and r.get('type') == 'assistant'), None)
                line['in_next_request_chain'] = bool(nxt and h.get('uuid') in chain(recs, nxt.get('uuid')))
            line['transcript_len'] = len(data)
        print(json.dumps(line))


if __name__ == '__main__':
    cmd = sys.argv[1]
    if cmd == 'setup':
        setup(sys.argv[2], sys.argv[3], sys.argv[4])
    elif cmd == 'notice':
        notice(sys.argv[2], sys.argv[3])
    elif cmd == 'analyze':
        analyze(sys.argv[2])
