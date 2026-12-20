// Test-only fake claude.exe / codex.exe for the setup, update and uninstall tests (0003 plan D4). Copy it into a
// folder as claude.exe or codex.exe. It appends "<stem> <args>" to calls.txt there and keeps its plugin state in
// <stem>-state.json: {"marketplace": bool, "installed": bool, "version": "0.174.0", "stale": bool, "stays_stale": bool}
// (stale: the listed marketplace lacks the plugin, so install says "not found" until a refresh clears it, unless stays_stale).
// The listed MemBaton plugin version is state "plugin_version" (default "0.1.0"); a file <stem>-latest holding a version makes the
// host's update commands (claude: plugin update; codex: marketplace upgrade) raise it to that, unless a file <stem>-stays-old exists. A file <stem>-fail whose text
// is part of the joined arguments makes that call fail with exit code 1; a file <stem>-hang likewise makes it hang 10 minutes,
// after starting a child (itself with --hang-child) that also sleeps 10 minutes; the parent itself writes "<pid> <creation time>" of the child
// to <stem>-child.pid right after the spawn (a temporary file, then a rename, so a reader never sees half a record).
use serde_json::{Value, json};
use std::io::Write;

fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let stem = exe.file_stem().unwrap().to_string_lossy().to_lowercase();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--hang-child") {
        std::thread::sleep(std::time::Duration::from_secs(600));
        return;
    }
    let joined = args.join(" ");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("calls.txt")).unwrap();
    writeln!(f, "{stem} {joined}").unwrap();
    if let Ok(hang) = std::fs::read_to_string(dir.join(format!("{stem}-hang")))
        && joined.contains(hang.trim())
    {
        if let Ok(child) = std::process::Command::new(&exe).arg("--hang-child").spawn() {
            let pid = i64::from(child.id());
            let ctime = membaton::proc::creation_time(pid).unwrap_or_default();
            let (tmp, rec) = (dir.join(format!("{stem}-child.tmp")), dir.join(format!("{stem}-child.pid")));
            std::fs::write(&tmp, format!("{pid} {ctime}")).unwrap();
            std::fs::rename(&tmp, &rec).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_secs(600));
    }
    if let Ok(fail) = std::fs::read_to_string(dir.join(format!("{stem}-fail")))
        && joined.contains(fail.trim())
    {
        eprintln!("simulated failure");
        std::process::exit(1);
    }
    let path = dir.join(format!("{stem}-state.json"));
    let mut st: Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    let flag = |st: &Value, k: &str| st[k].as_bool().unwrap_or(false);
    let claude = stem == "claude";
    let version = st["plugin_version"].as_str().unwrap_or("0.1.0").to_string();
    let raise = |st: &mut Value| {
        if let Ok(latest) = std::fs::read_to_string(dir.join(format!("{stem}-latest")))
            && !dir.join(format!("{stem}-stays-old")).exists()
        {
            st["plugin_version"] = json!(latest.trim());
        }
    };
    let out = match joined.as_str() {
        "--version" if claude => json!("2.1.0 (Claude Code)"),
        "--version" => json!(format!("codex-cli {}", st["version"].as_str().unwrap_or("0.174.0"))),
        "plugin list --json" if claude => json!(if flag(&st, "installed") { json!([{"id": "membaton@wm", "version": version}]) } else { json!([]) }),
        "plugin list --json" => json!({
            "installed": if flag(&st, "installed") { json!([{"pluginId": "membaton@wm", "name": "membaton", "marketplace": "wm", "version": version}]) } else { json!([]) },
            "available": if flag(&st, "marketplace") { json!([{"name": "membaton", "marketplace": "wm"}]) } else { json!([]) },
        }),
        "plugin marketplace list --json" if claude => json!(if flag(&st, "marketplace") { json!([{"name": "wm", "source": "github", "repo": "wotjr1649/marketplace"}]) } else { json!([]) }),
        "plugin marketplace list --json" => json!({"marketplaces": if flag(&st, "marketplace") { json!([{"name": "wm", "root": "C:\\fake\\wm"}]) } else { json!([]) }}),
        "plugin marketplace update wm" | "plugin marketplace upgrade wm" => {
            if !flag(&st, "stays_stale") {
                st["stale"] = json!(false);
            }
            if !claude {
                raise(&mut st);
            }
            json!("refreshed")
        }
        "plugin update membaton@wm" if claude => {
            raise(&mut st);
            json!("updated")
        }
        a if a.starts_with("plugin marketplace add ") => {
            st["marketplace"] = json!(true);
            if a.ends_with("--json") { json!({"name": "wm", "source": "wotjr1649/marketplace"}) } else { json!("added") }
        }
        "plugin install membaton@wm --scope user" | "plugin add membaton@wm" if flag(&st, "marketplace") && !flag(&st, "stale") => {
            st["installed"] = json!(true);
            json!("installed")
        }
        "plugin install membaton@wm --scope user" | "plugin add membaton@wm" => {
            eprintln!("{}", if flag(&st, "stale") { "plugin membaton not found in marketplace wm" } else { "unknown marketplace" });
            std::process::exit(1);
        }
        "plugin uninstall membaton@wm" | "plugin remove membaton@wm" => {
            st["installed"] = json!(false);
            json!("removed")
        }
        _ => json!("ok"),
    };
    std::fs::write(&path, st.to_string()).unwrap();
    match out {
        Value::String(s) => println!("{s}"),
        v => println!("{v}"),
    }
}
