use clap::{Parser, Subcommand};
use membaton::daemon::{self, LockState};
use membaton::{auth, client};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "membaton", version, about = "Shared project work memory for Claude Code and Codex")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run, stop or query the daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
        /// Test home instead of ~/.membaton (debug builds only)
        #[cfg(debug_assertions)]
        #[arg(long, global = true)]
        home: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run the daemon in this process until `daemon stop`
    Run,
    /// Stop the running daemon (authenticated /admin/shutdown)
    Stop,
    /// Report whether the daemon runs, with its pid, port, version and api
    Status,
}

fn main() -> ExitCode {
    let Cmd::Daemon {
        action,
        #[cfg(debug_assertions)]
        home: arg,
    } = Cli::parse().cmd;
    #[cfg(not(debug_assertions))]
    let arg: Option<PathBuf> = None; // release builds have no --home
    let result = daemon::resolve_home(arg).and_then(|home| match action {
        DaemonCmd::Run => daemon::run(&home).map(|()| String::new()),
        DaemonCmd::Stop => stop(&home),
        DaemonCmd::Status => status(&home),
    });
    match result {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("membaton: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The running daemon's pid and port, after its `/health` proof checks out with our token.
fn running(home: &daemon::Home) -> Result<Option<(u32, u16, String, client::Health)>, String> {
    match daemon::wait_lock(&home.dir, Duration::from_secs(3))? {
        LockState::Free => Ok(None),
        LockState::Starting => Err("the daemon is still starting; try again".into()),
        LockState::Running { pid, port } => {
            let token = auth::read_token(&home.dir)?;
            let h = client::health(port, &token).map_err(|e| format!("daemon pid {pid} holds daemon.lock, but {e}"))?;
            Ok(Some((pid, port, token, h)))
        }
    }
}

// reading: `status` and `stop` with no daemon print "not running" and exit 0.
fn status(home: &daemon::Home) -> Result<String, String> {
    Ok(match running(home)? {
        None => "not running".into(),
        Some((pid, port, _, h)) => format!("running pid={pid} port={port} version={} api={}", h.version, h.api),
    })
}

fn stop(home: &daemon::Home) -> Result<String, String> {
    let Some((pid, port, token, _)) = running(home)? else {
        return Ok("not running".into());
    };
    let auth = format!("Bearer {token}");
    let r = client::request(port, "POST", "/admin/shutdown", &[("Authorization", &auth)], b"", Duration::from_secs(5))
        .map_err(|e| format!("shutdown request failed: {e}"))?;
    if r.status != 200 {
        return Err(format!("shutdown refused (HTTP {})", r.status));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if daemon::read_lock(&home.dir).map_err(|e| e.to_string())? == LockState::Free {
            return Ok(format!("stopped pid={pid}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("daemon pid {pid} accepted shutdown but still holds daemon.lock"))
}
