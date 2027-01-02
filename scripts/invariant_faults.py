#!/usr/bin/env python3
r"""Faults put into the product on purpose, to see that tests/invariants.rs (0091, the four rules) finds each.

Each fault replaces one text of one source file, in a temporary clone of HEAD with a target folder of its own.
"eq" marks a control that the test should miss; "behind" names the second guard of a fault that alone changes nothing.

  python scripts/invariant_faults.py --list | --check | --results PATH [--only 1,4-6] [--timeout SEC]
"""

import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

FAULTS = []


def fault(n, rule, file, what, old, new, equivalent=False, behind=None):
    FAULTS.append({"n": n, "rule": rule, "file": "src/" + file, "what": what, "old": old, "new": new,
                   "equivalent": equivalent, "behind": behind})

# 1: session B (not shown item X) has a closed turn; its summary call is out (replied); forget X; the reply writes an item or entry and is applied
fault(1, "R1", "policy.rs",
      "A forget does not stop a summary that is already out, which can store the forgotten text again.",
      """            forgotten_now(&tx, project)?;
            reach.turns_consumed""",
      r'            reach.turns_consumed')

# 2: session B (not shown item X) closes a turn; forget X; the summary of that turn runs afterwards and answers with a new item
fault(2, "R1", "summarizer/items.rs",
      "Items summarized from a turn captured before a forget are stored, the forgotten text in other words among them.",
      r'let earlier = all.turns.iter().any(|t| *t < forget_gen);',
      r'let earlier = all.turns.is_empty() && forget_gen > 0;')

# 3: write an item without a topic; forget it; write the same title and body again within the tombstone life; prompt, recall or start
fault(3, "R1", "policy.rs",
      "The same words written again right after a forget come back as a live item.",
      r'if tombstone_live(tx, o.project_id, "text", &text_key(&title, &body), n.hw)? {',
      r'if tombstone_live(tx, o.project_id, "text", &text_key(&title, &body), n.hw)? && title.is_empty() {')

# 4: upsert a topic item; forget it; upsert the same topic and words again within the tombstone life; recall
fault(4, "R1", "policy.rs",
      "A forgotten topic is written again at once by an agent or the command line.",
      """&& tombstone_live(tx, o.project_id, "topic", topic, n.hw)?
""",
      """&& tombstone_live(tx, o.project_id, "topic", topic, n.hw)? && topic.is_empty()
""")

# 5: write; forget; clock to exactly forget time plus retention.grace; CLI restore; start or recall
fault(5, "R1", "policy.rs",
      "A restore still brings a forgotten item back at the very end of its grace.",
      r'restorable_until(r, s).is_none_or(|u| u <= now)',
      r'restorable_until(r, s).is_none_or(|u| u < now)')

# 6: write item X; handoff_edit an entry with its words, which records it; forget X; start another session
fault(6, "R1", "policy.rs",
      "The handoff document keeps the entry that records a forgotten item.",
      r'crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::Sources(&set, &copies), &who, ms(s.retention_checkpoint), w)?;',
      r'let _ = (&who, &copies);')

# 7: a session is given item X (recall); forget X; the same session prompts and stops; read the summary input
fault(7, "R1", "summarizer/items.rs",
      "A forgotten item the session had seen is listed to the summarizer again.",
      """FROM memory m WHERE m.project_id = ?1 AND m.state = 'active' AND""",
      """FROM memory m WHERE m.project_id = ?1 AND m.state IN ('active', 'forgotten') AND""")

# 8: handoff_edit an entry that holds the words of item X and records nothing; purge X; read the documents and start a session
fault(8, "R1", "policy.rs",
      "A purge leaves the handoff documents of the project in place.",
      r'let documents = crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::All, &crate::handoff::Who::USER, ms(s.retention_checkpoint), w)?.len();',
      r'let documents = 0;')

# 9: prompt that holds the words of item X; stop; purge X before the summary; read the turn rows
fault(9, "R1", "policy.rs",
      "A purge leaves closed turns that hold the purged text in the database.",
      r'let turns = crate::summarizer::turn::consume_closed(&tx, &crate::handoff::Within::Project(project), ms(s.retention_checkpoint))?;',
      r'let turns = 0;')

# 10: session of P recalls project Q (name typed); it prompts and stops; read its summary input
fault(10, "R2", "summarizer/items.rs",
      "Items of another project that the session read are listed to its summarizer as known items.",
      r'FROM memory m WHERE m.project_id = ?1 AND',
      r'FROM memory m WHERE ?1 IS NOT NULL AND')

# 11: start a session in P; a session of Q writes a decision; P prompts
fault(11, "R2", "inject.rs",
      "A prompt of one project is answered with the new decisions of another.",
      r'AND m.project_id = ?2 AND m.seq > ?3',
      r'AND ?2 IS NOT NULL AND m.seq > ?3')

# 12: write a fact in Q; start a session in P
fault(12, "R2", "policy.rs",
      "The start block lists the facts of every project.",
      """WHERE project_id = ?1 AND kind = 'fact' AND kind IN""",
      """WHERE ?1 IS NOT NULL AND kind = 'fact' AND kind IN""")

# 13: write in Q; memory_recall in P without project for its words
fault(13, "R2", "search/mod.rs",
      "A recall without a project name returns rows of other projects.",
      r'"m.project_id = :project AND m.state',
      r'":project IS NOT NULL AND m.state')

# 14: write in Q; memory_get of that id in P, with no project name ever typed
fault(14, "R2", "policy.rs",
      "memory_get of an id gives an item of another project as if it were the session's own.",
      r'"m.project_id = ?1 AND m.id = ?2"',
      r'"?1 IS NOT NULL AND m.id = ?2"',
      behind="src/policy.rs chain_for, and resolve for a forget, read the chain of the id within the project")

# 15: user types the name of Q in a P session; CLI project close in Q; recall with project Q, or memory_get of a Q id
fault(15, "R2", "elsewhere.rs",
      "A project that was closed to reading is still read.",
      """AND NOT EXISTS (SELECT 1 FROM meta WHERE k = 'project_closed_' || s.id) ORDER BY id""",
      r'ORDER BY id')

# 16: recall with project Q in a P session where the user never typed the name
fault(16, "R2", "elsewhere.rs",
      "Another project is read although the user never typed its name.",
      r'Ok(false) => return Ok(Err(Refused::NotTyped)),',
      r'Ok(false) => {}')

# 17: two open projects share a name; a session of a third project name has it typed and recalls with it
fault(17, "R2", "elsewhere.rs",
      "A name that two projects share reads one of them instead of refusing.",
      r'_ => Named::Several,',
      r'_ => Named::One(found.remove(0)),')

# 18: closed turn; malformed answer (retry unit); handoff_edit or another summary moves its work; one more malformed answer
fault(18, "R3", "summarizer/turn.rs",
      "A move of work keeps the retry count, so one malformed answer after it drops the turn.",
      r'WHERE (host, session_id, retry_unit) IN (SELECT',
      r'WHERE 0 AND (host, session_id, retry_unit) IN (SELECT')

# 19: closed turn; call out; a move of its work during the call; answer malformed; then malformed once more
fault(19, "R3", "summarizer/digest.rs",
      "A malformed answer whose rows changed work during the call still counts, and the next one drops the turn.",
      r'Take::Malformed if works_hold(&tx, h, sid, &c.rows)? => {',
      r'Take::Malformed => {')

# 20: the Stop hook runs before the prompt hook of the same turn is captured (stop first, prompt captured late); let idle time pass
fault(20, "R3", "summarizer/turn.rs",
      "A prompt captured after the Stop of its turn stays open for ever and is never summarized.",
      r"""tx.execute("INSERT OR REPLACE INTO meta(k, v) VALUES (?1, ?2)", params![exclusion::stop_key(host, sid), held.join("\n")])?;""",
      r'let _ = held;')

# 21: prompt captured; a further message registers; the Stop runs; the further message is captured after the Stop; idle
fault(21, "R3", "summarizer/turn.rs",
      "A further message captured after its Stop, beside a held row of the turn, is left open.",
      r'stopped = tx.query_row("SELECT max(close_gen) FROM turn WHERE host=?1 AND session_id=?2 AND rid=?3 AND close_gen>?4", params![host, sid, rid, generation], |x| x.get(0))?;',
      r'let _ = rid;')

# 22: closed turn; call out (replied); a second Stop of the turn changes its answer; apply a written reply
fault(22, "R3", "summarizer/turn.rs",
      "An answer that changes while its turn is being summarized is deleted without ever being sent.",
      r'params![host, sid, turn, a.text, a.spans, i64::from(!closing)])?;',
      r'params![host, sid, turn, a.text, a.spans, 0_i64])?;')

# 23: closed turn; call out; a second Stop changes its answer; apply the reply; read the rows and the next call
fault(23, "R3", "summarizer/digest.rs",
      "A reply made from an older version of a turn is applied, and the turn is summarized a second time.",
      """turn=?3 AND version=?4 AND closed_ms IS NOT NULL")?;
    for r in rows {""",
      """turn=?3 AND ?4 IS NOT NULL AND closed_ms IS NOT NULL")?;
    for r in rows {""")

# 24: closed turn; the backend call fails; read the rows, then let a working backend run
fault(24, "R3", "summarizer/digest.rs",
      "A failed call throws the turns away.",
      r'Fin { hint, ..Fin::new(vec![row("failed")], Fails::Bump) }',
      r'Fin { hint, take: Take::Consume, ..Fin::new(vec![row("failed")], Fails::Bump) }')

# 25: prompt 1 registers, its capture is late; prompt 2 registers and is captured; then prompt 1 is captured; no Stop for it; idle
fault(25, "R3", "summarizer/turn.rs",
      "An overtaken prompt opens a row out of order and closes the newer turn.",
      r'SELECT turn_gen >= ?3 FROM session',
      r'SELECT turn_gen >= ?3 AND 0 FROM session')

# 26: closed turn; malformed (retry unit); a second turn of the same work closes; the next call; malformed
fault(26, "R3", "summarizer/digest.rs",
      "The retry of a malformed answer takes in newer turns, and the second failure drops them after one try.",
      r'Some(u) => group.into_iter().filter(|r| r.unit == Some(u)).collect(),',
      r'Some(_) => group,')

# 27: closed turn; malformed (retry unit); a second Stop changes its answer; one more malformed answer
fault(27, "R3", "summarizer/turn.rs",
      "A turn whose answer changed is dropped after one malformed answer for the new text.",
      """        if !closing {
            dissolve(&tx, host, sid, turn)?;
        }
""",
      r'')

# 28: handoff_edit; clock to exactly the expiry of an entry; start or prompt of another session
fault(28, "R4", "handoff.rs",
      "A handoff entry is still served at the moment it expires.",
      """i.expires_ms.is_none_or(|e| e > now));
        if self.goal""",
      """i.expires_ms.is_none_or(|e| e >= now));
        if self.goal""")

# 29: handoff_edit of a goal; keep the work alive by a later entry; clock to exactly the goal expiry; start
fault(29, "R4", "handoff.rs",
      "A goal is still served at the moment it expires.",
      r'self.goal_expires_ms.is_some_and(|e| e <= now)',
      r'self.goal_expires_ms.is_some_and(|e| e < now)')

# 30: a work with an expired goal and a newer live entry; start in the worktree, where the line on the work is shown
fault(30, "R4", "handoff.rs",
      "The one-line view of a work shows its expired goal.",
      """        d.retain_live(now);
        leave_out(conn, &mut d, now, drifted)?;""",
      r'        leave_out(conn, &mut d, now, drifted)?;')

# 31: session A closes a turn; clock 24 hours and 1 ms on; session B starts in the worktree
fault(31, "R4", "recent.rs",
      "Recent turns older than 24 hours are still shown.",
      r'pub const RECENT_TURNS_WINDOW: i64 = 24 * policy::HOUR;',
      r'pub const RECENT_TURNS_WINDOW: i64 = 25 * policy::HOUR;')

# 32: write an item; clock to exactly the end of its grace; memory_get of its id
fault(32, "R4", "policy.rs",
      "memory_get still gives an expired item at the moment its grace ends.",
      r'!r.standing && r.expires_ms.saturating_add(ms(s.retention_grace)) > now',
      r'!r.standing && r.expires_ms.saturating_add(ms(s.retention_grace)) >= now')

# 33: start in P; another session writes a decision; clock to exactly its expiry; prompt
fault(33, "R4", "inject.rs",
      "A prompt delivers a decision at the moment it expires.",
      """m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.seq > ?3""",
      """m.state = 'active' AND m.expires_ms >= ?1 AND m.project_id = ?2 AND m.seq > ?3""")

# 34: write; clock to exactly the expiry; memory_recall
fault(34, "R4", "search/mod.rs",
      "A recall returns a row at the moment it expires.",
      r'AND m.expires_ms > :now";',
      r'AND m.expires_ms >= :now";')

# 35: a document whose last content expires; clock to exactly the document expiry; start or handoff_edit answer
fault(35, "R4", "handoff.rs",
      "A handoff document is served at the moment it expires.",
      """self.expires_ms > now
""",
      """self.expires_ms >= now
""",
      behind="src/handoff.rs shown() takes out what expired (retain_live)")

# 36: write a lesson; clock to exactly its expiry; start a session
fault(36, "R4", "policy.rs",
      "The start block lists a lesson at the moment it expires.",
      """kind = 'lesson' AND kind IN ('fact','lesson','reference') AND state = 'active' AND expires_ms > ?2
     ORDER BY""",
      """kind = 'lesson' AND kind IN ('fact','lesson','reference') AND state = 'active' AND expires_ms >= ?2
     ORDER BY""")

# 37: write; clock past the expiry; a call that records the time; step back a few hours; start or recall
fault(37, "R4", "policy.rs",
      "A small step back of the wall clock brings expired memory back.",
      """        hw = hw.max(w);
        now = hw;""",
      """        hw = hw.max(w);
        now = w;""")

# 38: write; clock past the expiry; a call; step back more than a day and do not run prune; recall or start
fault(38, "R4", "policy.rs",
      "A large step back of the clock, not yet accepted, brings expired memory back.",
      r'now = w.max(hw); // forward: w; backward: hw',
      r'now = w; // forward: w; backward: hw')

# 39: none: the later read is by the resolved project, so another id is not found there
fault(39, "R2", "elsewhere.rs",
      "Control: the early id check before reading the transcript is dropped.",
      r'Named::One(o) if o.id == project => Some(name),',
      r'Named::One(_) if !project.is_empty() => Some(name),', equivalent=True)

# 40: none: remembering more unmatched Stops than eight changes no rule
fault(40, "R3", "summarizer/turn.rs",
      "Control: more unmatched Stops are remembered.",
      r'const STOP_MISSES: usize = 8;',
      r'const STOP_MISSES: usize = 16;', equivalent=True)

# 41: none: every chosen row is read again under the project, state and expiry filters
fault(41, "R2", "policy.rs",
      "Control: the ordering read of start decisions loses its project filter.",
      """WHERE m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.kind = 'decision'""",
      """WHERE m.state = 'active' AND m.expires_ms > ?1 AND ?2 IS NOT NULL AND m.kind = 'decision'""", equivalent=True)

# 42: none: only the order of works of one revision changes
fault(42, "R4", "handoff.rs",
      "Control: a tie-break is added to the order of live works.",
      r'ORDER BY h.revision DESC LIMIT ?4"',
      r'ORDER BY h.revision DESC, h.id DESC LIMIT ?4"', equivalent=True)

# 43 to 45 were written after the test, for review 8 (M1, L1): their catches show less than those above.
# 43: a summary says that a work is done while another session's turn is open and its host gone; the turn closes later; prune
fault(43, "R3", "handoff.rs",
      "A prune of a work that its summary ended also takes the turns closed after the summary's position.",
      r"CASE h.ended_by WHEN 'summarizer' THEN",
      r"CASE h.ended_by WHEN 'nobody' THEN")

# 44: two works with a waiting turn each; clear one of them
fault(44, "R3", "summarizer/turn.rs",
      "A clear of one work consumes the closed turns of every work.",
      r'format!("work_id = {id} AND ?1 IS NOT NULL")',
      r'format!("{id} IS NOT NULL AND ?1 IS NOT NULL")')

# 45: a summary says that a work is done while another session has a turn open on it
fault(45, "R3", "handoff.rs",
      "A work that is said to be done ends while a turn holds it up.",
      "if turn::held_up(core, conn, work, None, others)? {",
      "if turn::held_up(core, conn, work, None, others)? && now < 0 {")

# 46 to 49 were written after the test too, for review 9 (M1, L1) and the long run's seed 11054.
# 46: a turn of a session whose host ended waits for its summary while another says the work is done
fault(46, "R3", "summarizer/turn.rs",
      "A waiting turn of a session that counts as ended holds no end up.",
      "WHERE t.work_id = ?1 AND (t.closed_ms IS NOT NULL OR NOT EXISTS (SELECT 1 FROM json_each(?2) g",
      "WHERE t.work_id = ?1 AND (NOT EXISTS (SELECT 1 FROM json_each(?2) g")

# 47: a recorded host that lives is silent for hours with its turn open while another says the work is done
fault(47, "R3", "summarizer/mod.rs",
      "A session whose recorded host lives counts as ended once it is silent long enough.",
      "Some((pid, ct)) => proc::has_ended(pid, ct).then(seen),",
      "Some((pid, ct)) => Some(seen()).filter(|seen| proc::has_ended(pid, ct) || w - seen >= quiet),")

# 48: a turn closed after the position of the summary that ended the work; prune
fault(48, "R3", "handoff.rs",
      "A prune of a work that its summary ended takes the turns closed up to the end, not up to the summary's position.",
      "(coalesce(h.end_pos_ms, h.ended_ms), coalesce(h.end_pos, h.revision)) ELSE",
      "(h.ended_ms, h.revision) ELSE")

# 49: an open turn captured long ago, whose host lives, while retention drops another session's old turn
fault(49, "R3", "summarizer/turn.rs",
      "Retention counts an open turn from its capture and drops it.",
      """rid, closed_ms, retry_unit FROM turn
                  WHERE (host, session_id, turn) > (?1, ?2, ?3) AND closed_ms IS NOT NULL AND closed_ms < ?4 ORDER BY""",
      """rid, coalesce(closed_ms, captured_ms), retry_unit FROM turn
                  WHERE (host, session_id, turn) > (?1, ?2, ?3) AND coalesce(closed_ms, captured_ms) < ?4 ORDER BY""")


ROOT = Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], cwd=Path(__file__).resolve().parent,
                           check=True, capture_output=True, text=True).stdout.strip())

# 50 to 54: written after the test too, for the seeds of the second long run
fault(50, "R3", "summarizer/turn.rs",
      "A stand-in close is dated at the last activity even where the turn got its work later, and retention takes it early.",
      r'closed_ms=max(?4, coalesce(work_ms, 0))',
      r'closed_ms=?4')

fault(51, "R3", "summarizer/turn.rs",
      "A forget also takes the waiting turns of sessions that were never given the item.",
      r'UNION SELECT host, session_id FROM item_shown WHERE memory_id IN ({ids})',
      r'UNION SELECT host, session_id FROM session')

fault(52, "work", "summarizer/digest.rs",
      "A summary that begins another work leaves the session's open turns on the old one.",
      r'if had != Some(target) && !chosen_since {',
      r'if had != Some(target) && !chosen_since && had.is_none() {')

fault(53, "R4", "recent.rs",
      "A start shows the turns of other sessions for two days.",
      r't.closed_ms >= now - RECENT_TURNS_WINDOW).collect();',
      r't.closed_ms >= now - 2 * RECENT_TURNS_WINDOW).collect();')

fault(54, "R4", "mcp.rs",
      "An edit that opens a work shows the turns of other sessions of the last three days.",
      r'crate::recent::start(&conn, &fresh, now)',
      r'crate::recent::start(&conn, &fresh, now - 2 * policy::DAY)')

# 55 to 59: written after the test too, for review 11 (N3) and the seeds of the third long run
fault(55, "R3", "scope.rs",
      "A hook of a session whose host went on in a new process keeps the ended process on record.",
      """host_pid=CASE WHEN ?9 THEN NULL ELSE coalesce(?7, host_pid) END,
                   host_ctime=CASE WHEN ?9 THEN NULL ELSE coalesce(?8, host_ctime) END""",
      """host_pid=CASE WHEN ?9 THEN NULL ELSE coalesce(host_pid, ?7) END,
                   host_ctime=CASE WHEN ?9 THEN NULL ELSE coalesce(host_ctime, ?8) END""")

fault(56, "R3", "summarizer/turn.rs",
      "Memory switched off in one session takes the waiting turns of every session.",
      r'conn.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2", params![host, session_id])?;',
      r'conn.execute("DELETE FROM turn WHERE host=?1 AND (session_id=?2 OR closed_ms IS NOT NULL)", params![host, session_id])?;')

fault(57, "R3", "policy.rs",
      "A purge consumes the waiting turns of every project.",
      r'consume_closed(&tx, &crate::handoff::Within::Project(project), ms(s.retention_checkpoint))?;',
      r'consume_closed(&tx, &crate::handoff::Within::Everywhere, ms(s.retention_checkpoint))?;')

fault(58, "R3", "summarizer/turn.rs",
      "Retention takes a turn a day before its age.",
      """let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    let mut conn""",
      """let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4) - crate::policy::DAY;
    let mut conn""")

fault(59, "R1", "inject.rs",
      "The items that a start's list of works quotes are not recorded as shown.",
      r'shown.extend(a.list.iter().flat_map(|l| l.sources()));',
      r'')

# 60: written after the test too, for review 13 (L2)
fault(60, "R3", "policy.rs",
      "A prune takes the ended works and their turns also inside the hold after an accepted step of the clock.",
      """tx.commit()?;
        // accept_jump accepts""",
      """crate::handoff::prune(&tx, n.now, ms(loaded.settings.retention_grace), ms(loaded.settings.retention_checkpoint))?;
        tx.commit()?;
        // accept_jump accepts""")


def selected(only):
    if not only:
        return FAULTS
    wanted = set()
    for part in only.split(","):
        first, _, last = part.partition("-")
        wanted.update(range(int(first), int(last or first) + 1))
    unknown = wanted - {f["n"] for f in FAULTS}
    if unknown:
        sys.exit(f"no fault {sorted(unknown)}")
    return [f for f in FAULTS if f["n"] in wanted]


def at_head(head, file):
    return subprocess.run(["git", "show", f"{head}:{file}"], cwd=ROOT, check=True,
                          capture_output=True).stdout.decode("utf-8")


def check(faults, head):
    bad = 0
    for f in faults:
        count = at_head(head, f["file"]).count(f["old"])
        if count != 1 or f["old"] == f["new"]:
            bad += 1
            print(f"fault {f['n']}: text found {count} times in {f['file']}")
    print(f"{len(faults) - bad} of {len(faults)} texts occur exactly once at {head[:12]}")
    return bad


def run_test(clone, env, timeout):
    p = subprocess.run(["tether", "--timeout", str(timeout), "--", "cargo", "test", "--test", "invariants"],
                       cwd=clone, env=env, capture_output=True)
    return p.returncode, (p.stdout + p.stderr).decode("utf-8", "replace")


def judge(code, out):
    """The result of one run, with what the output says about a failure."""
    passed = sum(int(x) for x in re.findall(r"test result: ok\. (\d+) passed", out))
    if code == 0:
        return {"result": "missed"} if passed else {"result": "error", "note": "no test ran"}
    if "could not compile" in out:
        return {"result": "does not build", "lines": [x for x in out.splitlines() if x.startswith("error")][:8]}
    if code == 124:
        return {"result": "timeout"}
    if "test result: FAILED" not in out and "panicked at" not in out:
        return {"result": "error", "exit": code, "lines": out.splitlines()[-12:]}
    # what the test prints: "<case> (git: <bool>): check <name> failed", or the list of what no case reached
    failed = re.findall(r"(?m)^(?:.*?panicked at.*\n)?(.+?) \(git: (?:true|false)\): check (\S+) failed", out)
    lines = out.splitlines()
    keep = []
    for i, line in enumerate(lines):
        if "panicked at" in line:
            keep += lines[i:i + 4]
        elif line.startswith("shortest sequence") or (i and lines[i - 1].startswith("shortest sequence")):
            keep.append(line)
    kept = [x[:300] for x in dict.fromkeys(keep)][:12]
    if failed:
        return {"result": "caught", "check": sorted({check for _, check in failed}),
                "case": sorted({case for case, _ in failed}), "lines": kept}
    if "never reached:" in out:
        return {"result": "no check failed, only the reached list", "lines": kept}
    return {"result": "error", "exit": code, "lines": out.splitlines()[-12:]}


def writable(func, path, _):
    os.chmod(path, stat.S_IWRITE)
    func(path)


def run(faults, head, results, timeout, seeds=None):
    base = Path(os.environ["LOCALAPPDATA"]) / "membaton-test"
    base.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="faults-", dir=base))
    results.parent.mkdir(parents=True, exist_ok=True)
    try:
        clone = work / "repo"
        subprocess.run(["git", "clone", "--quiet", "--no-hardlinks", "--no-checkout", "-c", "core.autocrlf=false",
                        str(ROOT), str(clone)], check=True)
        subprocess.run(["git", "checkout", "--quiet", "--detach", head], cwd=clone, check=True)
        # the home is a guard only: the test makes its own homes, and no run may reach the real one
        env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"), RUST_TEST_THREADS="8",
                   MEMBATON_TEST_HOME=str(work / "home"))
        env.pop("MEMBATON_TEST_SEEDS", None)
        env.pop("MEMBATON_TEST_LENGTH", None)
        if seeds:
            # only the directed sequences and the windows: shows what a change of the generator cannot take away
            env["MEMBATON_TEST_SEEDS"] = seeds
        with results.open("a", encoding="utf-8") as log:
            def say(row):
                log.write(json.dumps(row) + "\n")
                log.flush()
                print(row.get("n", "base"), row["result"], flush=True)

            code, out = run_test(clone, env, timeout)
            first = judge(code, out)
            first["result"] = "passed" if first["result"] == "missed" else first["result"]
            say(dict(first, n=0, head=head, seeds=seeds))
            if first["result"] != "passed":
                print(out[-4000:])
                return 1
            for f in faults:
                row = {k: f[k] for k in ("n", "rule", "file", "equivalent", "behind")}
                path = clone / f["file"]
                original = path.read_bytes()
                text = original.decode("utf-8")
                if text.count(f["old"]) != 1:
                    say(dict(row, result="text not found exactly once"))
                    continue
                try:
                    path.write_bytes(text.replace(f["old"], f["new"]).encode("utf-8"))
                    say(dict(row, **judge(*run_test(clone, env, timeout))))
                finally:
                    path.write_bytes(original)
        return 0
    finally:
        shutil.rmtree(work, onerror=writable)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--only", help="numbers and ranges, e.g. 1,4-6")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--list", action="store_true")
    mode.add_argument("--check", action="store_true")
    ap.add_argument("--results", type=Path, help="JSON lines are appended here")
    ap.add_argument("--seeds", help="MEMBATON_TEST_SEEDS for the runs, e.g. 0..0 for none")
    ap.add_argument("--timeout", type=int, default=1800, help="seconds for each cargo run")
    args = ap.parse_args()
    faults = selected(args.only)
    if args.list:
        for f in faults:
            mark = " (eq)" if f["equivalent"] else " (behind: " + f["behind"] + ")" if f["behind"] else ""
            print(f"{f['n']:3} {f['rule']} {f['file']}{mark}: {f['what']}")
        return 0
    head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, check=True, capture_output=True,
                          text=True).stdout.strip()
    if args.check:
        return 1 if check(faults, head) else 0
    if not args.results:
        ap.error("--results PATH is required to run")
    return run(faults, head, args.results.resolve(), args.timeout, args.seeds)


if __name__ == "__main__":
    sys.exit(main())
