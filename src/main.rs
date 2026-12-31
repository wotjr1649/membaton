use clap::{Parser, Subcommand, ValueEnum};
use membaton::daemon::{self, LockState};
use membaton::scope::Host;
use membaton::summarizer::{codex, detect, setup as sumsetup, states};
use membaton::setup;
use membaton::{auth, client, ensure, hookcli, memcli, relay, upgrade};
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
    /// Start the daemon when it does not answer (waits up to 3 seconds); exit 0 when it answers
    Ensure,
    /// Internal: the stdio MCP relay that each plugin's .mcp.json starts
    #[command(hide = true)]
    McpRelay {
        #[arg(long)]
        host: HostArg,
        /// Test home instead of ~/.membaton (debug builds only)
        #[cfg(debug_assertions)]
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Internal: 0.1.x's header helper, now always `Bearer invalid` so a running 0.1.x session never falls back to OAuth
    #[command(hide = true)]
    McpHeaders {
        #[arg(num_args = 0.., allow_hyphen_values = true, trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Hook entry point of a host (always exits 0)
    Hook { host: HostArg, event: EventArg },
    /// Internal: download, swap and hand over to the release a plugin's release.json names (started by session-start)
    #[command(hide = true)]
    Upgrade {
        release: PathBuf,
        /// Test home instead of ~/.membaton (debug builds only)
        #[cfg(debug_assertions)]
        #[arg(long)]
        home: Option<PathBuf>,
        /// Test only: this file instead of the download (debug builds only)
        #[cfg(debug_assertions)]
        #[arg(long)]
        source: Option<PathBuf>,
    },
    /// Install MemBaton for this user: prints the plan (port, exe, PATH, the host plugins, autostart), then asks once
    Setup {
        /// Consent to the printed plan without a question (also MEMBATON_YES=1)
        #[arg(long)]
        yes: bool,
        /// Leave the user Path unchanged
        #[arg(long)]
        no_path: bool,
        /// Leave autostart unchanged
        #[arg(long)]
        no_autostart: bool,
    },
    /// Update the host plugins and MemBaton itself: prints the plan, then asks once
    Update {
        /// Consent to the printed plan without a question (also MEMBATON_YES=1)
        #[arg(long)]
        yes: bool,
    },
    /// Remove MemBaton's exe, plugins, PATH entry and autostart; keeps ~/.membaton (your memory) unless --purge
    Uninstall {
        /// Consent to the printed plan without a question (also MEMBATON_YES=1)
        #[arg(long)]
        yes: bool,
        /// Also delete ~/.membaton after its own question, which --yes does not answer
        #[arg(long)]
        purge: bool,
    },
    /// Check the install, daemon, port, hosts and summarizer (read only); exit 1 on an error
    Doctor,
    /// Start the daemon when you sign in to Windows (HKCU Run)
    Autostart {
        #[command(subcommand)]
        action: AutostartCmd,
    },
    /// Summarizer commands
    Summarizer {
        #[command(subcommand)]
        action: SummarizerCmd,
    },
    /// Decisions you enter yourself (agents cannot change them)
    Decision {
        #[command(subcommand)]
        action: DecisionCmd,
    },
    /// Add an item of this project's knowledge (kind decision, fact, lesson or reference); `-` as body reads it from standard input
    Add {
        kind: String,
        title: String,
        body: String,
        /// The item's topic
        #[arg(long)]
        topic: Option<String>,
        /// The id of the item this one replaces
        #[arg(long)]
        replace: Option<i64>,
        /// Search words: indexed, never shown
        #[arg(long)]
        words: Option<String>,
    },
    /// List this project's memory, newest first
    List {
        /// Also forgotten, superseded and expired rows not yet pruned
        #[arg(long)]
        all: bool,
    },
    /// Show one memory item of this project in full, whatever its state
    Show { id: i64 },
    /// Forget a memory by id or topic (restorable during retention.grace); --purge deletes it for good after its own question
    Forget {
        #[arg(required_unless_present = "topic")]
        id: Option<i64>,
        /// The decision topic instead of an id (it stays in shell history)
        #[arg(long, conflicts_with = "id")]
        topic: Option<String>,
        // no longer taken (0089 spec 3); kept out of the help so that giving it is told why
        #[arg(long, hide = true)]
        confirm: Option<String>,
        /// Delete the rows permanently after a question that --yes and MEMBATON_YES do not answer
        #[arg(long)]
        purge: bool,
    },
    /// Restore the rows one forget hid, by its root id
    Restore { id: i64 },
    /// Delete memory past retention.grace now, accept a pending clock jump and finish an incomplete file cleanup
    Prune,
    /// Retention commands
    Retention {
        #[command(subcommand)]
        action: RetentionCmd,
    },
    /// The living handoff document of this worktree
    Handoff {
        #[command(subcommand)]
        action: HandoffCmd,
    },
    /// Memory for new sessions of a host in this worktree: exclude, normal, or status (a running or excluded session is not changed)
    Memory {
        #[arg(value_enum)]
        host: SessionHost,
        #[arg(value_enum)]
        action: SessionAction,
    },
    /// Whether sessions of other projects can read this project's memory once their user typed its name: close, open, or status
    Project {
        #[arg(value_enum)]
        action: ProjectAction,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ProjectAction {
    Close,
    Open,
    Status,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SessionHost {
    Claude,
    Codex,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SessionAction {
    Exclude,
    Normal,
    Status,
}

#[derive(Subcommand)]
enum DecisionCmd {
    /// Add a decision, or replace the one on this topic; `-` as body reads it from standard input
    Add { topic: String, title: String, body: String },
}

#[derive(Subcommand)]
enum HandoffCmd {
    /// List this worktree's works: live ones, then ended ones with their last day
    List,
    /// Print the document of this worktree's one live work, or the list of several
    Show {
        /// Print this work
        #[arg(long, value_name = "ID")]
        work: Option<i64>,
    },
    /// End a work
    End { id: i64 },
    /// Bring an ended work back
    Restore { id: i64 },
    /// Delete goal and items and consume the closed turns that no summary has taken: of this worktree, or of one work
    Clear {
        /// Do it (without it the command only says what it would do)
        #[arg(long)]
        yes: bool,
        /// Only this work
        #[arg(long, value_name = "ID")]
        work: Option<i64>,
    },
}

#[derive(Subcommand)]
enum RetentionCmd {
    /// Recompute the expiry of live memory with the current retention.* (prints the plan, then asks)
    Apply {
        /// Print the plan only
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum AutostartCmd {
    Enable,
    Disable,
}

#[derive(Subcommand)]
enum SummarizerCmd {
    /// Send one fixed sample through each listed backend, or only --backend (for codex, first link MemBaton's Codex home to your login)
    Test {
        /// Test only this backend, listed or not
        #[arg(long, value_parser = ["codex", "claude", "anthropic", "openai"])]
        backend: Option<String>,
    },
    /// Report what each backend needs and suggest a `summarizer.backends`; changes nothing
    Detect,
    /// Show which backend takes the next summary, what holds the others back and until when, and what waits; changes nothing
    Status,
}

#[derive(Clone, Copy, ValueEnum)]
enum HostArg {
    Claude,
    Codex,
}

#[derive(Clone, Copy, ValueEnum)]
enum EventArg {
    SessionStart,
    Prompt,
    Stop,
    Answer,
}

impl HostArg {
    fn host(self) -> Host {
        match self {
            HostArg::Claude => Host::Claude,
            HostArg::Codex => Host::Codex,
        }
    }
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run the daemon in this process until `daemon stop`
    Run {
        /// How long a refused bind is retried (the upgrader's handoff passes 10000)
        #[arg(long, hide = true, default_value_t = 1000)]
        bind_retry_ms: u64,
    },
    /// Stop the running daemon (authenticated /admin/shutdown)
    Stop,
    /// Report whether the daemon runs, with its pid, port, version and api
    Status,
}

fn main() -> ExitCode {
    let (action, arg) = match Cli::parse().cmd {
        Cmd::Daemon {
            action,
            #[cfg(debug_assertions)]
            home,
        } => (
            action,
            #[cfg(debug_assertions)]
            home,
            #[cfg(not(debug_assertions))]
            None::<PathBuf>, // release builds have no --home
        ),
        Cmd::Ensure => {
            let result = daemon::resolve_home(None).and_then(|home| ensure::ensure_cli(&home, &upgrade::start_exe(&home)?));
            return match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("membaton: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Cmd::McpRelay {
            host,
            #[cfg(debug_assertions)]
            home,
        } => {
            #[cfg(not(debug_assertions))]
            let home = None::<PathBuf>;
            relay::run(host.host(), daemon::resolve_home(home));
            return ExitCode::SUCCESS;
        }
        Cmd::McpHeaders { .. } => {
            print!(r#"{{"Authorization": "Bearer invalid"}}"#);
            return ExitCode::SUCCESS;
        }
        Cmd::Hook { host, event } => {
            hookcli::run(host.host(), ["session-start", "prompt", "stop", "answer"][event as usize]);
            return ExitCode::SUCCESS;
        }
        Cmd::Upgrade {
            release,
            #[cfg(debug_assertions)]
            home,
            #[cfg(debug_assertions)]
            source,
        } => {
            #[cfg(not(debug_assertions))]
            let (home, source) = (None::<PathBuf>, None::<PathBuf>);
            // the outcome goes to state/upgrade.json and hook.log; nothing is printed
            if let Ok(home) = daemon::resolve_home(home) {
                upgrade::run(&home, &release, source.as_deref(), &upgrade::Limits::default());
                upgrade::delete_own_image_after_exit(&home, "upgrade");
            }
            return ExitCode::SUCCESS;
        }
        Cmd::Setup { yes, no_path, no_autostart } => return with_ctx(Flags { yes, no_path, no_autostart, ..Flags::default() }, |c| setup::setup(c, &mut setup::Console)),
        Cmd::Doctor => {
            return with_ctx(Flags::default(), |c| {
                let r = membaton::doctor::doctor(c, &|k| std::env::var(k).ok());
                println!("{}", r.text());
                r.errors == 0
            });
        }
        Cmd::Update { yes } => return with_ctx(Flags { yes, ..Flags::default() }, |c| setup::update(c, &mut setup::Console)),
        Cmd::Uninstall { yes, purge } => return with_ctx(Flags { yes, purge, ..Flags::default() }, |c| setup::uninstall(c, &mut setup::Console)),
        Cmd::Autostart { action } => {
            return with_ctx(Flags::default(), |c| match setup::autostart(c, matches!(action, AutostartCmd::Enable)) {
                Ok(t) => {
                    println!("{t}");
                    true
                }
                Err(e) => {
                    eprintln!("membaton: {e}");
                    false
                }
            });
        }
        Cmd::Summarizer { action: SummarizerCmd::Test { backend } } => return summarizer_test(backend.as_deref()),
        Cmd::Summarizer { action: SummarizerCmd::Detect } => return summarizer_detect(),
        Cmd::Summarizer { action: SummarizerCmd::Status } => return summarizer_status(),
        Cmd::Decision { action: DecisionCmd::Add { topic, title, body } } => {
            return memory(|call, ui, cwd, _| memcli::decision_add(call, ui, cwd, &topic, &title, &stdin_or(body)?));
        }
        Cmd::Add { kind, title, body, topic, replace, words } => {
            return memory(|call, ui, cwd, _| memcli::add(call, ui, cwd, &kind, &title, &stdin_or(body)?, topic.as_deref(), replace, words.as_deref()));
        }
        Cmd::List { all } => return memory(|call, ui, cwd, _| memcli::list(call, ui, cwd, all)),
        Cmd::Show { id } => return memory(|call, ui, cwd, _| memcli::show(call, ui, cwd, id)),
        Cmd::Forget { confirm: Some(_), purge: false, .. } => {
            let why = "--confirm does not apply to a forget: it takes one step and prints no token";
            <Cli as clap::CommandFactory>::command().error(clap::error::ErrorKind::ArgumentConflict, why).exit()
        }
        Cmd::Forget { id, topic, confirm, purge } => {
            return memory(|call, ui, cwd, home| {
                let mut body = memcli::target(cwd, id, topic.as_deref());
                if let Some(c) = confirm {
                    body["confirm"] = c.into();
                }
                if purge { memcli::purge(call, ui, body, &memcli::backups(&home.dir)) } else { memcli::forget(call, ui, body) }
            });
        }
        Cmd::Restore { id } => return memory(|call, ui, cwd, _| memcli::restore(call, ui, cwd, id)),
        Cmd::Prune => return memory(|call, ui, _, _| memcli::prune(call, ui)),
        Cmd::Handoff { action } => {
            return memory(|call, ui, cwd, _| match action {
                HandoffCmd::List => memcli::handoff_work(call, ui, cwd, "list", None),
                HandoffCmd::Show { work: None } => memcli::handoff_show(call, ui, cwd),
                HandoffCmd::Show { work } => memcli::handoff_work(call, ui, cwd, "show", work),
                HandoffCmd::End { id } => memcli::handoff_work(call, ui, cwd, "end", Some(id)),
                HandoffCmd::Restore { id } => memcli::handoff_work(call, ui, cwd, "restore", Some(id)),
                HandoffCmd::Clear { yes, work } => memcli::handoff_clear(call, ui, cwd, work, yes),
            });
        }
        Cmd::Memory { host, action } => {
            let (host, action) = (if let SessionHost::Claude = host { "claude" } else { "codex" }, match action {
                SessionAction::Exclude => "exclude",
                SessionAction::Normal => "normal",
                SessionAction::Status => "status",
            });
            return memory(|call, ui, cwd, _| memcli::session_default(call, ui, cwd, host, action));
        }
        Cmd::Project { action } => {
            let action = match action {
                ProjectAction::Close => "close",
                ProjectAction::Open => "open",
                ProjectAction::Status => "status",
            };
            return memory(|call, ui, cwd, _| memcli::project_reads(call, ui, cwd, action));
        }
        Cmd::Retention { action: RetentionCmd::Apply { dry_run } } => return memory(|call, ui, _, _| memcli::retention_apply(call, ui, dry_run)),
    };
    let result = daemon::resolve_home(arg).and_then(|home| match action {
        DaemonCmd::Run { bind_retry_ms } => daemon::run(&home, Duration::from_millis(bind_retry_ms)).map(|()| String::new()),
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

#[derive(Default)]
struct Flags {
    yes: bool,
    no_path: bool,
    no_autostart: bool,
    purge: bool,
}

/// setup, update, uninstall and autostart run with this terminal's PATH and Codex home; exit 1 on a failed step.
/// `MEMBATON_YES=1` is the user's `--yes`: only the user sets it (U52).
fn with_ctx(flags: Flags, f: impl FnOnce(&setup::Ctx) -> bool) -> ExitCode {
    let ctx = daemon::resolve_home(None).and_then(|home| {
        Ok(setup::Ctx {
            home,
            exe: std::env::current_exe().map_err(|e| e.to_string())?,
            path_var: std::env::var_os("PATH"),
            other_account: membaton::account::other_account(),
            codex_home: user_codex_home()?,
            limits: upgrade::Limits::default(),
            yes: flags.yes || std::env::var("MEMBATON_YES").is_ok_and(|v| v == "1"),
            no_path: flags.no_path,
            no_autostart: flags.no_autostart,
            purge: flags.purge,
            download: None,
            catalog: None,
            command_timeout: Duration::from_secs(300),
        })
    });
    match ctx {
        Ok(c) if f(&c) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("membaton: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The user's Codex home, from this terminal's `CODEX_HOME`.
fn user_codex_home() -> Result<PathBuf, String> {
    Ok(codex::user_home(std::env::var_os("CODEX_HOME").as_deref(), &daemon::profile_dir()?))
}

/// `summarizer test`: the user's Codex home and `PATH` come from this terminal's environment.
fn summarizer_test(backend: Option<&str>) -> ExitCode {
    let result = daemon::resolve_home(None).and_then(|home| {
        if let Some(m) = membaton::account::other_account() {
            return Err(format!("summarizer test {m}"));
        }
        let exe = upgrade::start_exe(&home)?;
        sumsetup::cli_test(&home, &exe, backend, &user_codex_home()?, std::env::var_os("PATH").as_deref())
    });
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("membaton: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `summarizer status`: reads only; exit 1 when the database cannot be read.
fn summarizer_status() -> ExitCode {
    match daemon::resolve_home(None).and_then(|home| states::report(&home.dir, &membaton::localtime::Zone::detect(), membaton::policy::wall_ms())) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("membaton: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `summarizer detect`: reports only; exit 0.
fn summarizer_detect() -> ExitCode {
    let result = daemon::resolve_home(None).and_then(|home| {
        let can_link = sumsetup::is_elevated() || detect::developer_mode();
        Ok(detect::report(&home.dir, &user_codex_home()?, std::env::var_os("PATH").as_deref(), can_link))
    });
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("membaton: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A memory command (0005 spec section 2): `ensure`, the `/health` proof, then the master token to the admin routes;
/// exit 1 on any refusal or failure, with the cause on one line.
/// A body argument of `-` is read from standard input.
fn stdin_or(body: String) -> Result<String, String> {
    if body != "-" {
        return Ok(body);
    }
    Ok(std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?.trim_end().to_string())
}

fn memory(f: impl FnOnce(memcli::Call, &mut dyn setup::Ui, &str, &daemon::Home) -> Result<bool, String>) -> ExitCode {
    let run = || -> Result<bool, String> {
        let home = daemon::resolve_home(None)?;
        ensure::ensure_cli(&home, &upgrade::start_exe(&home)?)?;
        let (_, port, token, h) = running(&home)?.ok_or("the daemon is not running")?;
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        let mut call = |op: &str, body: serde_json::Value| memcli::admin(port, &token, &h.version, op, &body);
        f(&mut call, &mut setup::Console, &cwd, &home)
    };
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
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
