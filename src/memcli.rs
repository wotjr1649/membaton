//! The memory commands (0005 spec sections 2, 4 and 5): `decision add`, `list`, `forget [--confirm|--purge]`, `restore`,
//! `prune` and `retention apply`, each a request to the running daemon's `/admin/memory/<op>`.

use crate::setup::{self, Ui};
use crate::localtime::Zone;
use crate::{client, policy};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// One admin memory request (op, JSON body): the answer, or the cause on one line.
pub type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value, String>;

/// `POST /admin/memory/<op>` with the master token; a 404 means the running daemon (`version`) lacks the routes.
pub fn admin(port: u16, token: &str, version: &str, op: &str, body: &Value) -> Result<Value, String> {
    let auth = format!("Bearer {token}");
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let r = client::request(port, "POST", &format!("/admin/memory/{op}"), &headers, body.to_string().as_bytes(), Duration::from_secs(60))
        .map_err(|e| format!("request to the daemon failed: {e}"))?;
    match r.status {
        200 => Ok(r.json()),
        404 => Err(format!("the running daemon {version} has no memory commands; run `membaton daemon stop`, then try again")),
        s => Err(r.json()["error"].as_str().map_or_else(|| format!("the daemon answered HTTP {s}"), String::from)),
    }
}

/// `memory <host> exclude|normal|status` (U120): the default of new sessions of the host in this worktree. It never changes a session
/// that exists, and an excluded session is never switched back on.
pub fn session_default(call: Call, ui: &mut dyn Ui, cwd: &str, host: &str, action: &str) -> Result<bool, String> {
    let v = call("session-default", json!({"cwd": cwd, "host": host, "action": action}))?;
    let state = if v["default"] == "exclude" { "memory off" } else { "memory on" };
    ui.say(&format!("New {host} sessions in this worktree start with {state}. Sessions that already exist are not changed; a session with memory off stays off."));
    Ok(true)
}

/// `project close|open|status` (0064 spec 8): whether a session of another project can read this project's memory.
pub fn project_reads(call: Call, ui: &mut dyn Ui, cwd: &str, action: &str) -> Result<bool, String> {
    let v = call("project-reads", json!({"cwd": cwd, "action": action}))?;
    let name = s(&v, "project");
    ui.say(&if v["reads"] == "closed" {
        format!("Project \"{name}\" is closed: no session of another project can read its memory. Its own sessions are not changed.")
    } else {
        format!("Project \"{name}\" is open: a session of another project can read its memory, and only read it, once its user has typed the name \"{name}\" there.")
    });
    Ok(true)
}

/// The body naming a target by id or topic in the CLI's folder.
pub fn target(cwd: &str, id: Option<i64>, topic: Option<&str>) -> Value {
    json!({"cwd": cwd, "id": id, "topic": topic})
}

/// The migration backups `membaton.db.v<n>-<ms>.bak` beside the database.
pub fn backups(home: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("membaton.db.v") && n.ends_with(".bak"))
        .collect();
    v.sort();
    v
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn ids(v: &Value) -> String {
    v.as_array().map_or_else(String::new, |a| a.iter().map(Value::to_string).collect::<Vec<_>>().join(", "))
}

pub fn decision_add(call: Call, ui: &mut dyn Ui, cwd: &str, topic: &str, title: &str, body: &str) -> Result<bool, String> {
    let v = call("decision-add", json!({"cwd": cwd, "topic": topic, "title": title, "body": body}))?;
    ui.say(&format!("decision {} topic {} revision {}", v["id"], s(&v, "topic"), v["revision"]));
    Ok(true)
}

/// `membaton add <kind>`: an item of this project, or with `replace` the next revision of one.
#[allow(clippy::too_many_arguments)]
pub fn add(call: Call, ui: &mut dyn Ui, cwd: &str, kind: &str, title: &str, body: &str, topic: Option<&str>, replace: Option<i64>, words: Option<&str>) -> Result<bool, String> {
    let v = call("item-add", json!({"cwd": cwd, "kind": kind, "title": title, "body": body, "topic": topic, "replace": replace, "words": words}))?;
    let topic = v["topic"].as_str().unwrap_or("-");
    ui.say(&format!("{kind} {} topic {topic} revision {}", v["id"], v["revision"]));
    Ok(true)
}

/// `membaton list` (0018 spec 6): pages of the project's rows, printed as received. Each request repeats the same `cwd`, `all`
/// and the cursor the last page gave. A page is checked whole before any of it is printed: an object with a `rows` array,
/// rows in strictly descending `seq` below the last cursor, and a `next` that names the same project and filter and
/// stops exactly at the page's last row, so the walk always moves down. An answer without `next` is an older daemon's whole
/// list and is accepted only as the first answer; a later one without it, a bad shape, a cursor that does not move, or any
/// error ends the walk with how much was printed. "(none)" is only for a valid empty first page.
pub fn list(call: Call, ui: &mut dyn Ui, cwd: &str, all: bool) -> Result<bool, String> {
    let (mut cursor, mut printed, mut project): (Option<Value>, usize, Option<String>) = (None, 0, None);
    // the exclusive bound of the next rows
    let mut bound = i64::MAX;
    loop {
        let mut body = json!({"cwd": cwd, "all": all, "paged": true});
        if let Some(c) = &cursor {
            body["cursor"] = c.clone();
        }
        let first = cursor.is_none();
        let fail = |printed: usize, why: &str| if first { why.to_string() } else { format!("the list is incomplete after {printed} rows: {why}") };
        let v = call("list", body).map_err(|e| fail(printed, &e))?;
        let Some(rows) = v["rows"].as_array() else { return Err(fail(printed, "the daemon's answer has no list of rows")) };
        let paged = v.get("next").is_some();
        if !paged && !first {
            return Err(fail(printed, "the daemon stopped sending a cursor"));
        }
        if paged {
            let mut prev = bound;
            for r in rows {
                match r["seq"].as_i64() {
                    Some(seq) if seq < prev && r.is_object() => prev = seq,
                    _ => return Err(fail(printed, "a row is out of order")),
                }
            }
        } else if !rows.iter().all(Value::is_object) {
            return Err(fail(printed, "a row is not an object"));
        }
        let next = &v["next"];
        let mut moved = None;
        if paged && !next.is_null() {
            let before = next["before"].as_i64();
            let named = next["project"].as_str().filter(|p| !p.is_empty());
            let same_project = named.is_some() && project.get_or_insert_with(|| named.unwrap_or_default().to_string()).as_str() == named.unwrap_or_default();
            match (before, rows.last().and_then(|r| r["seq"].as_i64())) {
                (Some(b), Some(last)) if b == last && b < bound && same_project && next["all"].as_bool() == Some(all) => moved = Some(b),
                _ => return Err(fail(printed, "the daemon sent a cursor that does not move down the list or names another project or filter")),
            }
        }
        if rows.is_empty() && first {
            ui.say("(none)");
        }
        print_rows(ui, rows);
        printed += rows.len();
        match moved {
            Some(b) => (bound, cursor) = (b, Some(next.clone())),
            None => return Ok(true),
        }
    }
}

fn print_rows(ui: &mut dyn Ui, rows: &[Value]) {
    let zone = Zone::detect();
    for r in rows {
        // a standing row never expires: its stored end-of-year-9999 expiry is a sentinel, not a date
        let ends = if r["standing"] == true { "standing".to_string() } else { format!("expires {}", zone.date(r["expires_ms"].as_i64().unwrap_or(0))) };
        let mut line = format!("{} {} {} {} r{} {ends}", r["id"], s(r, "kind"), s(r, "state"), s(r, "trust"), r["revision"]);
        if r["flagged"] == true {
            line += " flagged to re-verify";
        }
        if r["conflicted"] == true {
            line += " conflicted";
        }
        // "cli_restore": false means the restore command refuses it (a forget root with a standing decision, table B); its date is then only when
        // it is deleted. Nothing restores a forgotten standing chain; an explicitly retired standing head returns by a verified agent rewrite.
        let refused = r["cli_restore"] == false;
        let by_agent = r["agent_restore"] == true;
        let until = r["restorable_until"].as_i64();
        if s(r, "state") == "forgotten" {
            line += &r["forget_root_id"].as_i64().map_or(" evicted".into(), |x| format!(" root {x}"));
            line += &match (until, refused) {
                (None, _) => " not restorable".into(),
                (Some(u), false) => format!(" restorable until {}", zone.at(u)),
                (Some(u), true) => format!(" deleted from {}; the restore command refuses a root with a standing decision", zone.at(u)),
            };
        }
        if r["retired"] == true {
            line += &match (until, refused, by_agent) {
                (None, _, _) => " retired, not restorable".into(),
                (Some(u), false, _) => format!(" retired, restorable until {}", zone.at(u)),
                (Some(u), true, true) => format!(" retired, deleted from {}; the restore command refuses it, an agent restores it only with a verified rewrite", zone.at(u)),
                (Some(u), true, false) => format!(" retired, deleted from {}; the restore command refuses it", zone.at(u)),
            };
        }
        ui.say(&format!("{line} {}", s(r, "title")));
    }
}

/// `membaton show <id>` (0009 spec section 8): the state line, the whole body, then evidence and source titles.
pub fn show(call: Call, ui: &mut dyn Ui, cwd: &str, id: i64) -> Result<bool, String> {
    let v = call("show", json!({"cwd": cwd, "id": id}))?;
    let zone = Zone::detect();
    let topic = s(&v, "topic");
    let topic = if topic.is_empty() { "-" } else { topic };
    let ends = if v["standing"] == true { "standing".to_string() } else { format!("expires {}", zone.date(v["expires_ms"].as_i64().unwrap_or(0))) };
    ui.say(&format!("{} {} {} {} r{} {ends} topic {topic}", v["id"], s(&v, "kind"), s(&v, "state"), s(&v, "trust"), v["revision"]));
    ui.say(s(&v, "text"));
    if let Some(verification) = v["verification"].as_str() {
        let other = v["conflicts_with"].as_i64().map_or(String::new(), |x| format!(" with {x}"));
        let at = zone.at(v["origin"]["recorded_ms"].as_i64().unwrap_or(0));
        let session = v["origin"]["session"].as_str().map_or(String::new(), |x| format!(" session {x}"));
        ui.say(&format!("Verification: {verification}{other}; recorded by {}{session} at {at}", s(&v["origin"], "host")));
        if let Some(since) = v["since_ms"].as_i64() {
            let until = v["until_ms"].as_i64().map_or(String::new(), |t| format!(" until {}, replaced by {}", zone.at(t), v["replaced_by"]));
            ui.say(&format!("since {}{until}", zone.at(since)));
        }
        for a in v["anchors"].as_array().into_iter().flatten() {
            let holds = match a["holds"].as_bool() {
                Some(true) => "holds",
                Some(false) => "gone or changed",
                None => "not checked",
            };
            ui.say(&format!("Anchor: {} ({} lines) {holds}", s(a, "path"), a["lines"]));
        }
    }
    // Only the kind, the time, the count and (of a drift) the paths are read: any other field of a flag, such as a detail, is never printed
    let flags: Vec<String> = v["flags"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            let mut out = s(f, "kind").to_string();
            let count = f["count"].as_i64().unwrap_or(1);
            if count > 1 {
                out += &format!(" x{count}");
            }
            out += &format!(" since {}", zone.date(f["at_ms"].as_i64().unwrap_or(0)));
            if s(f, "kind") == "drift" {
                let paths: Vec<&str> = f["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let more = f["paths_omitted"].as_i64().unwrap_or(0);
                if !paths.is_empty() || more > 0 {
                    let tail = if more > 0 { format!("; +{more} more paths") } else { String::new() };
                    out += &format!(" ({}{tail})", paths.join(", "));
                }
            }
            out
        })
        .collect();
    if !flags.is_empty() {
        ui.say(&format!("Flags: {}", flags.join(", ")));
    }
    if let Some(e) = v["evidence"].as_str() {
        ui.say(&format!("Evidence: {e}"));
    }
    let sources = v["sources"].as_array().cloned().unwrap_or_default();
    if !sources.is_empty() {
        ui.say("Sources:");
        sources.iter().for_each(|t| ui.say(&format!("- {}", t.as_str().unwrap_or(""))));
        if let Some(n) = v["sources_more"].as_u64().filter(|&n| n > 0) {
            ui.say(&format!("+{n} more"));
        }
    }
    Ok(true)
}

/// `forget`: a forget that marks prints what it hid; a plan (0012 spec 5) prints the others and the token, exit 1.
pub fn forget(call: Call, ui: &mut dyn Ui, body: Value) -> Result<bool, String> {
    let v = call("forget", body)?;
    if let Some(token) = v["confirm"].as_str() {
        if v["changed"] == true {
            ui.say("The checkpoints changed since the plan; nothing was forgotten.");
        }
        match v["would_hide"].as_u64().unwrap_or(0) {
            0 => ui.say("This forget now hides no other checkpoint."),
            n => {
                let more = v["more"].as_u64().filter(|&m| m > 0).map_or(String::new(), |m| format!(" +{m} more"));
                ui.say(&format!("This forget would also hide {n} other checkpoint(s): {}{more}", ids(&v["ids"])));
            }
        }
        ui.say(&format!("To forget, run the same command with --confirm {token}"));
        return Ok(false);
    }
    let root = &v["root_id"];
    ui.say(&format!("forgot: {} (root {root})", ids(&v["forgotten"])));
    for c in v["cascade"].as_array().into_iter().flatten() {
        ui.say(&format!("cascade: {} {}", c["id"], s(c, "title")));
    }
    let superseded = v["superseded"].as_array().filter(|a| !a.is_empty());
    if let Some(a) = superseded {
        ui.say(&format!("cascade (superseded): {}", ids(&json!(a))));
    }
    if let Some(u) = v["restore_until"].as_i64() {
        ui.say(&format!("restore with `membaton restore {root}` until {}", Zone::detect().at(u)));
    }
    if let (Some(e), Some(t)) = (v["entries_removed"].as_u64(), v["turns_consumed"].as_u64()) {
        ui.say(&format!("handoff entries removed: {e}; waiting turns left without a summary: {t}"));
    }
    if v["documents_may_hold_copies"] == true {
        ui.say("A handoff document may still hold a copy of the forgotten text: run `membaton handoff show`, and `membaton handoff clear --yes` to delete its goal and items.");
    }
    if superseded.is_some() || !v["cascade"].as_array().is_none_or(Vec::is_empty) {
        ui.say(&format!("These later checkpoints may also hold later work. `membaton restore {root}` undoes the whole forget, the forgotten text included; to keep only the later work, ask an agent in that session for a new handoff; for a secret, use `forget --purge`."));
    }
    Ok(true)
}

pub fn restore(call: Call, ui: &mut dyn Ui, cwd: &str, root: i64) -> Result<bool, String> {
    let v = call("restore", json!({"cwd": cwd, "root_id": root}))?;
    ui.say(&format!("restored: {}", ids(&v["restored"])));
    Ok(true)
}

/// `forget --purge`: the plan, then its own question (U56: `--yes` and `MEMBATON_YES` do not answer it, and without
/// a console nothing is deleted), then the delete bound to the planned ids.
// reading: a "no" or the end of input deletes nothing and exits 1, as the command's deletion did not happen.
pub fn purge(call: Call, ui: &mut dyn Ui, body: Value, backups: &[String]) -> Result<bool, String> {
    if !body["confirm"].is_null() {
        return Err("--confirm does not apply to --purge".into());
    }
    let plan = call("purge-plan", body.clone())?;
    let rows = plan["rows"].as_array().cloned().unwrap_or_default();
    let console = ui.console();
    ui.say("Rows to delete:");
    for r in &rows {
        // without a console no titles, so an agent's shell does not copy them into its transcript
        let title = if console { format!(" {}", s(r, "title")) } else { String::new() };
        ui.say(&format!("{} {} {}{title}", r["id"], s(r, "kind"), s(r, "state")));
    }
    let documents = plan["documents"].as_array().cloned().unwrap_or_default();
    if !documents.is_empty() {
        ui.say("Handoff documents to clear (a document may hold a copy of the purged text):");
        for d in &documents {
            ui.say(&if console { format!("{} r{}", s(d, "path"), d["revision"]) } else { format!("r{}", d["revision"]) });
        }
    }
    ui.say("Closed turns of this project that no summary has taken yet are consumed without a summary, so no run writes the text back; open and later turns go on as usual.");
    let named = if backups.is_empty() { String::new() } else { format!(": {}", backups.join(", ")) };
    ui.say(&format!("Values in host conversation records and in backups cannot be erased{named}"));
    if let Some(u) = plan["tombstone_until"].as_i64() {
        ui.say(&format!("The topic key, event ids and text digests stay in tombstones until {} to block re-writes", Zone::detect().at(u)));
    }
    if !console {
        ui.say("No console to answer the question; nothing deleted.");
        return Ok(false);
    }
    if !setup::confirmed(ui.read("Delete these rows permanently? [y/N] ")) {
        ui.say("Nothing deleted.");
        return Ok(false);
    }
    let mut del = body;
    del["planned"] = json!(rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>());
    del["planned_documents"] = json!(documents.iter().map(|d| json!({"worktree": d["worktree"], "revision": d["revision"]})).collect::<Vec<_>>());
    let v = call("purge", del)?;
    ui.say(&format!("deleted: {}", ids(&v["deleted"])));
    ui.say(&format!("cleared {} handoff documents; consumed {} closed turns without a summary", v["documents"], v["turns"]));
    if v["complete"] != true {
        return Err(policy::PURGE_INCOMPLETE.into());
    }
    Ok(true)
}

/// `membaton handoff show`: the current worktree's document as the injection carries it, or why there is none.
pub fn handoff_show(call: Call, ui: &mut dyn Ui, cwd: &str) -> Result<bool, String> {
    let v = call("handoff-show", json!({"cwd": cwd}))?;
    ui.say(v["text"].as_str().unwrap_or("No handoff document for this worktree."));
    Ok(true)
}

/// `membaton handoff list`, `show --work`, `end` and `restore` (0051 spec 10): what the daemon says.
pub fn handoff_work(call: Call, ui: &mut dyn Ui, cwd: &str, action: &str, work: Option<i64>) -> Result<bool, String> {
    let v = call("handoff-work", json!({"cwd": cwd, "action": action, "work": work}))?;
    ui.say(s(&v, "text"));
    Ok(true)
}

/// `membaton handoff clear --yes [--work ID]`: deletes the goal and items of one work, or of every work of the worktree, and consumes the
/// closed turns of it that no summary has taken. Without `--yes` it says what it would do and changes nothing (exit 1).
pub fn handoff_clear(call: Call, ui: &mut dyn Ui, cwd: &str, work: Option<i64>, yes: bool) -> Result<bool, String> {
    if !yes {
        ui.say(&match work {
            Some(id) => format!("This deletes the goal and items of work {id} and consumes its closed turns that no summary has taken yet, so no run writes it back; open and later turns go on as usual. Run `membaton handoff clear --yes --work {id}` to do it."),
            None => "This deletes the goal and items of every work of this worktree, ended ones included, and consumes this worktree's closed turns that no summary has taken yet, so no run writes them back; open and later turns go on as usual. Run `membaton handoff clear --yes` to do it.".into(),
        });
        return Ok(false);
    }
    let v = match work {
        Some(id) => call("handoff-work", json!({"cwd": cwd, "action": "clear", "work": id}))?,
        None => call("handoff-clear", json!({"cwd": cwd}))?,
    };
    let first = if v["cleared"] == true { "handoff document cleared" } else { "no handoff document with content to clear" };
    ui.say(&format!("{first}; consumed {} closed turns without a summary; open and later turns go on as usual", v["turns"]));
    if v["complete"] != true {
        return Err(policy::PURGE_INCOMPLETE.into());
    }
    Ok(true)
}

/// `membaton prune` (0005 spec section 4).
pub fn prune(call: Call, ui: &mut dyn Ui) -> Result<bool, String> {
    let v = call("prune", json!({}))?;
    if let Some(j) = v["accepted_ms"].as_i64() {
        ui.say(&format!("accepted a clock jump of {:+} days", (j as f64 / policy::DAY as f64).round() as i64));
    }
    let ok = if let Some(stop) = v["stopped"].as_str() {
        ui.say(stop);
        false
    } else if let Some(u) = v["held_until"].as_i64() {
        ui.say(&format!("held until {} after a clock jump; nothing deleted", Zone::detect().at(u)));
        true
    } else {
        ui.say(&format!("deleted {} rows", v["deleted"]));
        true
    };
    if v["complete"] != true {
        ui.say("file cleanup incomplete: close other programs that have the DB open and run `membaton prune` again");
        return Ok(false);
    }
    ui.say("file cleanup complete");
    Ok(ok)
}

fn say_plan(ui: &mut dyn Ui, p: &Value) {
    for k in ["decision", "handoff"] {
        let c = &p[k];
        ui.say(&format!("{k}: {} earlier, {} later, {} hidden at once", c["earlier"], c["later"], c["hidden"]));
    }
}

/// `membaton retention apply [--dry-run]` (0005 spec section 5): the plan, then its own question, answered as purge's.
pub fn retention_apply(call: Call, ui: &mut dyn Ui, dry_run: bool) -> Result<bool, String> {
    let plan = call("retention-plan", json!({}))?;
    say_plan(ui, &plan);
    if dry_run {
        return Ok(true);
    }
    if plan == json!(policy::RetentionPlan::default()) {
        ui.say("Nothing to change.");
        return Ok(true);
    }
    if !ui.console() {
        ui.say("No console to answer the question; nothing changed.");
        return Ok(false);
    }
    if !setup::confirmed(ui.read("Apply? Rows hidden by it cannot be brought back. [y/N] ")) {
        ui.say("Nothing changed.");
        return Ok(false);
    }
    let v = call("retention-apply", json!({"plan": plan}))?;
    ui.say("Applied:");
    say_plan(ui, &v);
    Ok(true)
}
