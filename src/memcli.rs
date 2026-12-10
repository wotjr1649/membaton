//! The memory commands (0005 spec sections 2, 4 and 5): `decision add`, `list`, `retire`, `forget [--confirm|--purge]`, `restore`,
//! `prune` and `retention apply`, each a request to the running daemon's `/admin/memory/<op>`.

use crate::setup::{self, Ui};
use crate::summarizer::utc;
use crate::{client, inject, policy};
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

pub fn list(call: Call, ui: &mut dyn Ui, cwd: &str, all: bool) -> Result<bool, String> {
    let v = call("list", json!({"cwd": cwd, "all": all}))?;
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        ui.say("(none)");
    }
    for r in &rows {
        let mut line = format!("{} {} {} {} r{} expires {}", r["id"], s(r, "kind"), s(r, "state"), s(r, "trust"), r["revision"], inject::ymd(r["expires_ms"].as_i64().unwrap_or(0)));
        if s(r, "state") == "forgotten" {
            line += &r["forget_root_id"].as_i64().map_or(" evicted".into(), |x| format!(" root {x}"));
            line += &r["restorable_until"].as_i64().map_or(" not restorable".into(), |u| format!(" restorable until {} UTC", utc(u)));
        }
        if r["retired"] == true {
            line += &r["restorable_until"].as_i64().map_or(" retired, not restorable".into(), |u| format!(" retired, restorable until {} UTC", utc(u)));
        }
        ui.say(&format!("{line} {}", s(r, "title")));
    }
    Ok(true)
}

/// `membaton show <id>` (0009 spec section 8): the state line, the whole body, then evidence and source titles.
pub fn show(call: Call, ui: &mut dyn Ui, cwd: &str, id: i64) -> Result<bool, String> {
    let v = call("show", json!({"cwd": cwd, "id": id}))?;
    let topic = s(&v, "topic");
    let topic = if topic.is_empty() { "-" } else { topic };
    ui.say(&format!(
        "{} {} {} {} r{} expires {} topic {topic}",
        v["id"], s(&v, "kind"), s(&v, "state"), s(&v, "trust"), v["revision"], inject::ymd(v["expires_ms"].as_i64().unwrap_or(0))
    ));
    ui.say(s(&v, "text"));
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

/// `membaton retire <id>` (0012 spec 4).
pub fn retire(call: Call, ui: &mut dyn Ui, cwd: &str, id: i64) -> Result<bool, String> {
    let v = call("retire", json!({"cwd": cwd, "id": id}))?;
    let until = utc(v["restore_until"].as_i64().unwrap_or(0));
    ui.say(&format!("retired {id}; no other checkpoint changed; undo with `membaton restore {id}` until {until} UTC"));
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
        ui.say("For an outdated checkpoint use `membaton retire <id>`; it hides nothing else.");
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
        ui.say(&format!("restore with `membaton restore {root}` until {} UTC", utc(u)));
    }
    if superseded.is_some() || !v["cascade"].as_array().is_none_or(Vec::is_empty) {
        ui.say(&format!("These later checkpoints may also hold later work. `membaton restore {root}` undoes the whole forget, the forgotten text included; to keep only the later work, ask an agent in that session for a new handoff; for a secret, use `forget --purge`."));
    }
    Ok(true)
}

pub fn restore(call: Call, ui: &mut dyn Ui, cwd: &str, root: i64) -> Result<bool, String> {
    let v = call("restore", json!({"cwd": cwd, "root_id": root}))?;
    match v["unretired"].as_i64() {
        Some(id) => ui.say(&format!("restored {id}")),
        None => ui.say(&format!("restored: {}", ids(&v["restored"]))),
    }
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
    let named = if backups.is_empty() { String::new() } else { format!(": {}", backups.join(", ")) };
    ui.say(&format!("Values in host conversation records and in backups cannot be erased{named}"));
    if let Some(u) = plan["tombstone_until"].as_i64() {
        ui.say(&format!("The topic key and event ids stay in tombstones until {} UTC to block re-writes", utc(u)));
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
    let v = call("purge", del)?;
    ui.say(&format!("deleted: {}", ids(&v["deleted"])));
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
        ui.say(&format!("held until {} UTC after a clock jump; nothing deleted", utc(u)));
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
    for k in ["decision", "checkpoint"] {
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
