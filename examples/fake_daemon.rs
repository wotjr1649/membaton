// Test-only fake daemon for the 0003 D3 handoff tests. Its behaviour is a JSON object appended to the exe
// after the marker #FAKECFG: {"version": "0.2.0", "mode": "ok", "migrate_ms": 0}. Modes: ok (answers /health
// and stops on /admin/shutdown), stubborn (answers but never stops), silent (publishes the lock, never
// answers), exit (ends at once with 1), schema (sets schema_version to 99, ends with 1), freed (takes the lock,
// frees it without a port and ends with 4). Optional keys: "linger_ms" (after a shutdown, daemon.lock is freed that long
// before the process ends, its port still bound) "health_version" (the version /health reports instead) and "free_on_file" (frees daemon.lock once <home>/fake-free exists,
// its process still serving) and "lock_on_file" (waits for <home>/fake-go before it takes daemon.lock) and "publish_on_file" (holds daemon.lock empty until <home>/fake-publish exists). `setup` and `update` append its own file name to setup-runs or
// update-runs beside it and end with "setup_exit" (default 0). Each start appends
// "<pid> <version> <mode> <creation time>" to <home>/fake-starts so the tests can end what is left, by that identity only.
// "free_on_file" works in mode silent too. "version_hang" (see main) makes --version never answer.
use membaton::{auth, daemon, hooklog, port, proc, settings};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn cfg() -> serde_json::Value {
    let bytes = std::env::current_exe().ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    let marker = b"#FAKECFG";
    let at = bytes.windows(marker.len()).rposition(|w| w == marker);
    at.and_then(|i| serde_json::from_slice(&bytes[i + marker.len()..]).ok()).unwrap_or_else(|| serde_json::json!({}))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let c = cfg();
    let version = c["version"].as_str().unwrap_or("0.0.0").to_string();
    let mode = c["mode"].as_str().unwrap_or("ok").to_string();
    if args.first().map(String::as_str) == Some("--version") {
        // "version_hang": this run, and a child it starts, record "<pid> <creation time>" in version-pids beside the exe
        // and never answer (the upgrader's 10-s --version limit)
        if c["version_hang"].as_bool() == Some(true) {
            let exe = std::env::current_exe().unwrap();
            let child = std::env::var_os("FAKE_VERSION_CHILD").is_none().then(|| std::process::Command::new(&exe).arg("--version").env("FAKE_VERSION_CHILD", "1").spawn().unwrap());
            let me = std::process::id();
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(exe.with_file_name("version-pids")).unwrap();
            writeln!(f, "{me} {}", proc::creation_time(i64::from(me)).unwrap_or(0)).unwrap();
            drop(f);
            std::thread::sleep(Duration::from_secs(120));
            if let Some(mut c) = child {
                let _ = c.wait();
            }
        }
        println!("membaton {version}");
        return;
    }
    if let Some(verb @ ("setup" | "update")) = args.first().map(String::as_str) {
        let exe = std::env::current_exe().unwrap();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(exe.with_file_name(format!("{verb}-runs"))).unwrap();
        writeln!(f, "{}", exe.file_name().unwrap().to_string_lossy()).unwrap();
        std::process::exit(c["setup_exit"].as_i64().unwrap_or(0) as i32);
    }
    let arg = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    let home = PathBuf::from(arg("--home").expect("--home"));
    let retry = Duration::from_millis(arg("--bind-retry-ms").and_then(|v| v.parse().ok()).unwrap_or(1000));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("fake-starts")) {
        let me = std::process::id();
        let _ = writeln!(f, "{me} {version} {mode} {}", proc::creation_time(i64::from(me)).unwrap_or(0));
    }
    match mode.as_str() {
        "exit" => std::process::exit(1),
        "schema" => {
            let conn = rusqlite::Connection::open(home.join("membaton.db")).unwrap();
            conn.execute("UPDATE meta SET v='99' WHERE k='schema_version'", []).unwrap();
            std::process::exit(1);
        }
        _ => {}
    }
    if c["lock_on_file"].as_bool() == Some(true) {
        while !home.join("fake-go").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let Some(held) = daemon::acquire(&home).unwrap() else { std::process::exit(1) };
    if c["publish_on_file"].as_bool() == Some(true) {
        while !home.join("fake-publish").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if mode == "freed" {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        std::process::exit(4);
    }
    std::thread::sleep(Duration::from_millis(c["migrate_ms"].as_u64().unwrap_or(0)));
    let h = daemon::Home { dir: home.clone(), test: true };
    let p = daemon::effective_port(&h, &settings::load_from_env(&home).settings).unwrap();
    let token = auth::read_token(&home).unwrap();
    if mode == "silent" {
        held.publish(std::process::id(), p).unwrap();
        let (free, flag) = (c["free_on_file"].as_bool() == Some(true), home.join("fake-free"));
        let mut held = Some(held);
        loop {
            if free && flag.exists() {
                held.take();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let until = Instant::now() + retry;
    let listener = loop {
        match port::bind_exclusive(p) {
            Ok(l) => break l,
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                let code = e.raw_os_error().unwrap_or(0);
                if matches!(code, 10013 | 10048) {
                    hooklog::append(&home, "daemon", "start", &format!("bind refused: {code}"));
                    std::process::exit(daemon::EXIT_BIND_REFUSED);
                }
                std::process::exit(1);
            }
        }
    };
    held.publish(std::process::id(), p).unwrap();
    let lock = std::sync::Arc::new(std::sync::Mutex::new(Some(held)));
    if c["free_on_file"].as_bool() == Some(true) {
        let (lock, flag) = (lock.clone(), home.join("fake-free"));
        std::thread::spawn(move || {
            while !flag.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            lock.lock().unwrap().take();
        });
    }
    for stream in listener.incoming() {
        let Ok(mut s) = stream else { continue };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let head = String::from_utf8_lossy(&buf).into_owned();
        let first = head.lines().next().unwrap_or("").to_string();
        let (status, body, stop) = if let Some(rest) = first.strip_prefix("GET /health?c=") {
            let ch = rest.split(' ').next().unwrap_or("");
            (200, serde_json::json!({"ok": true, "version": c["health_version"].as_str().unwrap_or(&version), "api": daemon::API, "proof": auth::health_proof(&token, ch)}).to_string(), false)
        } else if first.starts_with("POST /admin/shutdown") && head.contains(&format!("Bearer {token}")) {
            (200, r#"{"ok":true}"#.to_string(), mode != "stubborn")
        } else {
            (404, "{}".to_string(), false)
        };
        let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let _ = s.flush();
        drop(s);
        if stop {
            lock.lock().unwrap().take();
            std::thread::sleep(Duration::from_millis(c["linger_ms"].as_u64().unwrap_or(0)));
            std::process::exit(0);
        }
    }
}
