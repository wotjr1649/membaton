//! The daemon's state and the hook logic (spec sections 3, 4 and 8): one database connection behind
//! a mutex, scope identification, and session binding for MCP calls.
// reading: one connection behind a mutex, used from spawn_blocking. git runs without it held: MCP writes read
// git state first, one read per worktree at a time (M3: git under the lock queued 20 writers for up to 138 s,
// and 20 concurrent git runs passed the 2-second git limit and stored no HEAD), and hooks likewise (U25).

use crate::delivery::{self, Record};
use crate::exclusion;
use crate::handoff;
use crate::hook::{HookRequest, HookResponse};
use crate::inject::{self, StartCtx};
use crate::daemon::{self, Home};
use crate::anchor;
use crate::policy::{ForgetOutcome, Intent, ItemInput, Origin, Outcome, PruneOutcome, PurgeOutcome, RestoreOutcome, RetentionOutcome, RetentionPlan, Row, Target, Trust};
use crate::scope::{self, BindError, GitState, Git, Host, HookCall, RegisterError, Scoper, Session};
use crate::settings::{self, Loaded, Settings};
use crate::{db, hooklog, policy, proc, summarizer, upgrade};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

/// One worktree's last known git state and when its read started.
type GitSlot = Arc<Mutex<Option<(Instant, GitState)>>>;

pub struct Core {
    conn: Mutex<Connection>,
    pub scoper: Scoper,
    /// Loaded once at start (reading: a changed settings file needs a daemon restart); the summarizer
    /// re-reads its own keys (`summarizer.settings()`).
    pub settings: Settings,
    /// The daemon's own token, passed to the write-path redaction.
    pub token: String,
    /// Per worktree path; see `git_state`.
    git_states: Mutex<HashMap<String, GitSlot>>,
    pub summarizer: summarizer::State,
    /// The user's language, read at open (0014 spec 7): agent writes in another one are rejected.
    pub language: crate::language::Language,
    /// The errors of the daemon's start load of settings.json (`daemon::run` sets them): prune stops while any is there.
    pub start_errors: Vec<String>,
    /// The hold or stop the tick logged last, so each is logged once when it begins and once when it ends.
    tick_state: Mutex<Option<String>>,
    /// What this daemon's first tick found of the database (0041 spec 1.3): false keeps every backup while the daemon lives.
    sound: OnceLock<bool>,
    /// Per host, the MCP version and time this daemon last wrote to `mcp_era_<host>` (daemon-wide: stateless HTTP
    /// builds a new `Mcp` for every request).
    mcp_eras: Mutex<HashMap<&'static str, (String, i64)>>,
    /// Per live worktree the HEAD and the standing rows whose paths the tick last checked completely (0017 spec 6); a new daemon checks them again.
    pub(crate) drift_seen: Mutex<HashMap<String, crate::review::Seen>>,
    /// The sessions that had the line on another project, each with that project (0064 spec 7.2); a new daemon can bring it once more.
    lines: Mutex<HashSet<(&'static str, String, String)>>,
    /// This core as the daemon shares it ([Core::shared]): for the work that runs beside a hook. Empty while it is not shared.
    me: Weak<Core>,
}

impl Core {
    /// Opens the database in `dir` (`membaton.db`), reindexing if the tokenizer version changed.
    pub fn open(dir: &Path, token: String, settings: Settings, git: Git, user_home: PathBuf) -> Result<Core, String> {
        let mut conn = db::open_with(&dir.join("membaton.db"), Some(&token)).map_err(|e| format!("cannot open the database: {e}"))?;
        db::reindex_if_stale(&mut conn).map_err(|e| format!("cannot reindex the database: {e}"))?;
        summarizer::path_forms(&mut conn).map_err(|e| format!("cannot update the stored transcript paths: {e}"))?;
        crate::handoff::bind_older(&mut conn, dir).map_err(|e| format!("cannot bind the sessions from before to their works: {e}"))?;
        // the deletions that run without settings in hand (an exclusion adopted in a hook) use the retention this daemon loaded
        conn.execute("INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", rusqlite::params![crate::handoff::RETENTION_KEY, policy::ms(settings.retention_checkpoint).to_string()])
            .map_err(|e| format!("cannot record the handoff retention: {e}"))?;
        crate::handoff::watch_removed(&conn).map_err(|e| format!("cannot watch the removed entries: {e}"))?;
        let summarizer = summarizer::State::new(dir, &settings.summarizer);
        Ok(Core { conn: Mutex::new(conn), scoper: Scoper::new(git, user_home), settings, token, git_states: Mutex::default(), summarizer, language: crate::language::user(), start_errors: Vec::new(), tick_state: Mutex::default(), sound: OnceLock::new(), mcp_eras: Mutex::default(), drift_seen: Mutex::default(), lines: Mutex::default(), me: Weak::new() })
    }

    /// The core as the daemon runs it: shared, and able to do work beside a hook (the catch-up of a start).
    pub fn shared(mut self) -> Arc<Core> {
        Arc::new_cyclic(|me| {
            self.me = me.clone();
            self
        })
    }

    pub(crate) fn shared_ref(&self) -> Option<Arc<Core>> {
        self.me.upgrade()
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Current branch and HEAD of a bound session's worktree, read without the connection held. One git
    /// read per worktree runs at a time; a caller reuses a read that started after it asked.
    pub fn git_state(&self, ses: &Session) -> rusqlite::Result<GitState> {
        self.worktree_git(&ses.worktree_id)
    }

    /// `git_state` of a worktree scope id.
    pub fn worktree_git(&self, worktree_id: &str) -> rusqlite::Result<GitState> {
        let asked = Instant::now();
        let Some(p) = scope::worktree_path(&self.conn(), worktree_id)? else {
            return Ok(GitState::unknown());
        };
        let slot = self.git_states.lock().unwrap_or_else(|e| e.into_inner()).entry(p.clone()).or_default().clone();
        let mut last = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, s)) = last.as_ref().filter(|(t, _)| *t >= asked) {
            return Ok(s.clone());
        }
        let t = Instant::now();
        let s = self.scoper.state(&p);
        // a failed read is shared only with callers already waiting; later callers read again
        *last = Some((t, s.clone()));
        Ok(s)
    }

    /// Where the session's worktree stands at this start (0044 spec 3): the branch the start read and HEAD, read without the connection held
    /// and only when the document's last writer has a position to compare it with. None when there is none, or git gave no HEAD.
    fn head_here(&self, ses: &Session, start: &GitState, began: Instant) -> rusqlite::Result<Option<GitState>> {
        if [scope::UNKNOWN_BRANCH, scope::NO_GIT_BRANCH].contains(&start.branch.as_str()) {
            return Ok(None);
        }
        let path = {
            let conn = self.conn();
            if handoff::writer_stop(&conn, &self.summarizer.home, &ses.worktree_id, (ses.host.as_str(), &ses.session_id))?.is_none() {
                return Ok(None);
            }
            scope::worktree_path(&conn, &ses.worktree_id)?
        };
        let read = |p: String| {
            let timeout = head_time(began.elapsed(), self.scoper.git.timeout)?;
            Git { timeout, ..self.scoper.git.clone() }.head(Path::new(&p))
        };
        let head = start.head_sha.clone().or_else(|| path.and_then(read));
        Ok(head.map(|h| GitState { branch: start.branch.clone(), head_sha: Some(h) }))
    }

    /// The worktree paths with a git read slot (tests: the tick keeps live sessions' worktrees only).
    #[doc(hidden)]
    pub fn git_state_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self.git_states.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
        v.sort();
        v
    }

    // ---- hooks ----

    /// One `/hook/<event>` call whose host, event and `seq` have been validated.
    pub fn hook(&self, host: Host, r: &HookRequest) -> HookResponse {
        self.hook_at(host, r, policy::wall_ms())
    }

    /// `hook` at the wall clock `w` (tests inject it).
    pub fn hook_at(&self, host: Host, r: &HookRequest, w: i64) -> HookResponse {
        let none = |log: String| HookResponse { log: Some(log), ..Default::default() };
        if !scope::valid_session_id(&r.session_id) {
            return none("bad session_id (1 to 256 bytes without control characters); nothing done".into());
        }
        match self.hook_inner(host, r, w) {
            Ok(resp) => resp,
            Err(HookFail::Log(m)) => none(m),
            Err(HookFail::Db(e)) => none(format!("database error: {e}")),
        }
    }

    fn hook_inner(&self, host: Host, r: &HookRequest, w: i64) -> Result<HookResponse, HookFail> {
        let began = Instant::now();
        if r.event == "ack" {
            // U120: an ack of a session switched off changes nothing
            match exclusion::state(&self.conn(), &self.summarizer.home, host.as_str(), &r.session_id)? {
                exclusion::State::Normal => {}
                exclusion::State::Off => return Ok(HookResponse { excluded: true, ..Default::default() }),
                exclusion::State::Unsure => return Ok(HookResponse::default()),
            }
            // ack changes nothing but the cursor, the document the session has seen and the lost rows' `shown`
            if r.seq.is_none() && r.doc.is_none() && r.shown.is_empty() {
                return Err(HookFail::Log("ack without seq".into()));
            }
            // the wait receipts (spec 7) are split out first; the ledger sees only its own nonces
            let shown = summarizer::wait::acknowledge(&self.conn(), host, &r.session_id, &r.shown)?;
            let shown = crate::notice::acknowledge(&self.conn(), host, &r.session_id, &shown)?;
            delivery::mark_shown(&self.conn(), host, &r.session_id, &shown)?;
            return match (r.seq.is_some() || r.doc.is_some()).then(|| inject::ack(&self.conn(), host, &r.session_id, r.seq, r.doc)).transpose()? {
                Some(None) => Err(HookFail::Log("ack for an unknown session".into())),
                _ => Ok(HookResponse::default()),
            };
        }
        // 0039: an answer of the question tool is no prompt: like an ack it registers nothing and serves nothing
        if r.event == "answer" {
            // its generation for the order guard is taken as it arrives, before anything that can wait
            let arrived = policy::next_seq(&self.conn())?;
            self.summarizer.probe("capture");
            match summarizer::turn::on_answer(self, host, r, arrived, w) {
                Ok(false) => return Err(HookFail::Log("answer for an unknown session; nothing captured".into())),
                done => self.capture(host, "answer", done.map(drop)),
            }
            return Ok(HookResponse::default());
        }
        let known = scope::load_session(&self.conn(), host, &r.session_id)?.is_some();
        // the host process: Claude's parent, Codex's nearest `codex` ancestor (section 4)
        let parent = r.host_pid.zip(r.host_ctime);
        // 0046 spec 6: the switch needs the host and the session id only, so it is recorded also where the session cannot be
        // registered, and a Claude hook that carries it takes its process from the other sessions
        let switch_off = || exclusion::turn_off_by_hook(self, host.as_str(), &r.session_id, parent.filter(|_| host == Host::Claude));
        if r.off && !known {
            // recorded before the lookup, which a git that does not answer can hold past the hook's wait; once it is recorded the
            // session is answered without one
            let recorded = exclusion::is_marked(&self.conn(), host.as_str(), &r.session_id)?;
            switch_off()?;
            if recorded {
                return Ok(HookResponse { excluded: true, ..Default::default() });
            }
        }
        let unregistered = |why: &str| -> Result<HookResponse, HookFail> {
            if !r.off {
                return Err(HookFail::Log(why.into()));
            }
            switch_off()?;
            Ok(HookResponse { log: Some(why.into()), excluded: true, ..Default::default() })
        };
        if r.event == "stop" && !known {
            return unregistered("stop for an unknown session; not registered");
        }
        let call = HookCall { host, session_id: &r.session_id, cwd: &r.cwd, claude_project_dir: r.claude_project_dir.as_deref(), parent, clear_host: r.shared_host };
        // reading (U25): every hook git runs without the connection held, as for MCP writes
        self.summarizer.probe("lookup");
        let mut pre = scope::prepare(&self.scoper, &call, !known);
        let reg = loop {
            // the guard ends with this statement: a session gone since the check is prepared again without it
            let r = scope::register_prepared(&mut self.conn(), &call, pre, w);
            match r {
                Err(RegisterError::Unprepared) => pre = scope::prepare(&self.scoper, &call, true),
                r => break r,
            }
        };
        let reg = match reg {
            Ok(reg) => reg,
            Err(RegisterError::NoProjectDir) => return unregistered("CLAUDE_PROJECT_DIR is not set; session not registered"),
            Err(RegisterError::NoScope) => return unregistered("no scope for the project path (no Git repository, no .membaton marker, or the home folder); session not registered"),
            Err(RegisterError::NoAnswer) => return unregistered("scope unknown: git did not answer"),
            Err(RegisterError::BadSessionId) => return Err(HookFail::Log("bad session_id".into())),
            // a session prepared as new never gives it
            Err(RegisterError::Unprepared) => return unregistered("session not registered: it disappeared during registration"),
            Err(RegisterError::Db(e)) => return Err(HookFail::Db(e)),
        };
        let log = reg.ignored_cwd.as_ref().map(|c| format!("cwd ignored (another project or no scope): {c}"));
        let ses = &reg.session;
        // U120: an explicit request switches the session off durably before anything of it is served or summarized
        if r.off {
            switch_off()?;
        }
        // before the mark that hands the waiting work of the worktree over ([`summarizer::hand_over`]), which then takes the replaced session along
        if reg.new && r.event == "session-start" && r.source.as_deref() == Some("clear") {
            summarizer::turn::on_clear(self, ses, w)?;
        }
        summarizer::on_hook(self, ses, reg.new, r, w)?;
        // U120: a Codex copy of a session that is switched off is excluded by its own first header before anything is served
        if let Some(held) = self.held_back(host, &r.session_id, &log)? {
            return Ok(held);
        }
        self.summarizer.probe("choose");
        // which work the session belongs to (0051 spec 1.1), before anything reads it; a prompt binds in its own answer. The first answer since the
        // session came to the worktree asks for the work that counts (0061 spec 1.6)
        let to_choose = handoff::is_to_choose(&self.conn(), host.as_str(), &ses.session_id)?;
        let gone = if to_choose { summarizer::gone_in_turn(self, &ses.worktree_id, w)? } else { Vec::new() };
        let visit = handoff::Visit { seq: ses.hook_seq, gone };
        self.summarizer.probe("gone");
        if r.event == "session-start" || (r.event != "prompt" && (reg.new || reg.moved)) {
            let after_clear = r.event == "session-start" && r.source.as_deref() == Some("clear");
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            handoff::bind_session(&tx, &self.summarizer.home, ses, after_clear, Some(&visit), w)?;
            // reading: compaction is not a trigger (U29), so a compaction session-start marks no handoff
            if r.event == "session-start" && r.source.as_deref() != Some("compact") {
                summarizer::hand_over(self, &tx, ses)?;
            }
            tx.commit()?;
        }
        let mut notice = None;
        // section 3: scope and branch only; a new session reuses the branch read at registration
        let branch = || -> rusqlite::Result<GitState> {
            Ok(match reg.start_git.clone() {
                Some(g) => g,
                None => {
                    let wt = scope::worktree_path(&self.conn(), &ses.worktree_id)?;
                    wt.map_or_else(GitState::unknown, |p| self.scoper.branch(&p))
                }
            })
        };
        // the serving hook's record, read without the connection held (0004 section 2)
        let rec = Record { recent: Some(&self.summarizer.judged), visit: Some(&visit), ..Record::of(r.transcript_path.as_deref()) };
        let (output, seq, doc, lost) = match r.event.as_str() {
            "session-start" => {
                let git = branch()?;
                self.summarizer.probe("serve");
                // the last look before notices are issued and memory is read: the marker may have come while git was read
                if let Some(held) = self.held_back(host, &r.session_id, &log)? {
                    return Ok(held);
                }
                let cx = StartCtx { session: ses, git: &git, settings: &self.settings };
                let mut lost = delivery::lost_unshown(&self.conn(), ses)?;
                let lost_notice = (!lost.is_empty()).then(|| delivery::LOST_NOTICE.to_string());
                // the wait notice is reserved before the data block is fitted: the output counts it. A session whose own notice
                // covers a machine-wide wait leaves the host's global notice of it out, so the start shows it once.
                let join = |parts: &[Option<&str>]| parts.iter().flatten().copied().collect::<Vec<_>>().join(" ");
                // one zone snapshot for the whole start: every notice day and time shown below is judged in it
                let zone = crate::localtime::Zone::detect();
                let covers = summarizer::wait::covers(self, ses, &zone, w)?;
                let global = summarizer::notices(self, host, &zone, w, covers)?;
                let wait = summarizer::wait::issue(self, ses, &zone, w, &|t| {
                    inject::host_fits(host, &crate::hookcli::session_start_output(Some(&join(&[global.as_deref(), lost_notice.as_deref(), Some(t)])), ""))
                })?;
                // the eligibility notices come last and only take the room the others leave (0017 spec 8)
                let wait_text = wait.as_ref().map(|x| x.text.as_str());
                let eligible = crate::notice::issue(self, ses, &zone, w, &|t| {
                    inject::host_fits(host, &crate::hookcli::session_start_output(Some(&join(&[global.as_deref(), lost_notice.as_deref(), wait_text, Some(t)])), ""))
                })?;
                let text = join(&[global.as_deref(), lost_notice.as_deref(), wait_text, eligible.as_ref().map(|x| x.text.as_str())]);
                notice = (!text.is_empty()).then_some(text);
                lost.extend(wait.map(|x| x.token));
                lost.extend(eligible.into_iter().flat_map(|x| x.tokens));
                // 0048: a normal or late start continues the judgments of the sources that only grew, beside it and before its transaction
                if r.source.as_deref() != Some("compact") {
                    summarizer::catch_up(self, host, &ses.session_id, &ses.project_id);
                }
                // the cited files are read before the last exclusion look, as on the prompt path
                let drifted = self.drifted(ses, true, w)?;
                let here = if r.source.as_deref() == Some("compact") { None } else { self.head_here(ses, &git, began)? };
                if let Some(held) = self.held_back(host, &r.session_id, &log)? {
                    return Ok(held);
                }
                let rec = Record { drifted: Some(&drifted), here: here.as_ref(), ..rec };
                (inject::session_start(&mut self.conn(), &cx, rec, r.source.as_deref(), notice.as_deref(), inject::resume_switch(host, &self.summarizer.home), w)?, None, None, lost)
            }
            "prompt" => {
                // from before its work is read to the end of this arm, where its turn is captured or none
                let _under_way = self.summarizer.prompt_begins(host, &r.session_id);
                self.summarizer.probe("serve");
                if let Some(held) = self.held_back(host, &r.session_id, &log)? {
                    return Ok(held);
                }
                // no git in the prompt's 1.5 s: a new session's registration read, else injection.md's unknown-branch rule
                let git = delivery::needs_start(&self.conn(), ses)?.then(|| reg.start_git.clone().unwrap_or_else(GitState::unknown));
                // a late start too; a block sent again is none
                if git.is_some() && !delivery::start_served(&self.conn(), ses)? {
                    summarizer::catch_up(self, host, &ses.session_id, &ses.project_id);
                }
                let drifted = self.drifted(ses, git.is_some(), w)?;
                let line = self.project_line(ses, r, w);
                let cx = inject::PromptCtx { session: ses, settings: &self.settings, git: git.as_ref(), record: Record { drifted: Some(&drifted), line: line.as_ref().map(|l| l.text.as_str()), ..rec } };
                // room for the lost-row notice too, which the answer may carry besides
                let wait = summarizer::wait::issue(self, ses, &crate::localtime::Zone::detect(), w, &|t| inject::host_fits(host, &inject::prompt_output(Some(&format!("{} {t}", delivery::LOST_NOTICE)), "")))?;
                if let Some(held) = self.held_back(host, &r.session_id, &log)? {
                    return Ok(held);
                }
                let a = inject::prompt_answer_with(&mut self.conn(), &cx, w, wait.as_ref().map(|x| x.text.as_str()));
                if let (Some(l), Ok(inject::Answer { lined: true, .. })) = (&line, &a) {
                    self.lines.lock().unwrap_or_else(|e| e.into_inner()).insert((host.as_str(), r.session_id.clone(), l.project.clone()));
                }
                // an answer that was made has chosen the session's work
                if a.is_ok() && let Err(e) = summarizer::hand_over(self, &self.conn(), ses) {
                    hooklog::append(&self.summarizer.home, host.as_str(), "prompt", &format!("the work that waits here not handed off: database error: {e}"));
                }
                // the turn digest (0022), judged again for the exclusion gate: a failure never costs the answer
                self.summarizer.probe("capture");
                if let Ok(inject::Answer { served: true, .. }) = &a
                    && self.held_back(host, &r.session_id, &log)?.is_none()
                {
                    self.capture(host, "prompt", summarizer::turn::on_prompt(self, ses, r, w));
                }
                let mut a = a?;
                a.lost.extend(wait.map(|x| x.token));
                (a.output, a.seq, a.doc, a.lost)
            }
            // Stop prints nothing and runs no git (sections 3 and 16); the daemon reads the branch afterwards
            _ => {
                self.capture(host, "stop", summarizer::turn::on_stop(self, ses, r, w));
                (String::new(), None, None, Vec::new())
            }
        };
        Ok(HookResponse { output, seq, doc, log, notice, lost, excluded: false })
    }

    /// The line on another project that the user's words in this prompt name (0064 spec 7). A lookup that fails costs the line alone.
    fn project_line(&self, ses: &Session, r: &HookRequest, w: i64) -> Option<crate::elsewhere::Line> {
        let prompt = r.prompt.as_ref().filter(|_| !r.sub)?;
        let pieces = crate::evidence::prompt_pieces(ses.host, &prompt.0, self.settings.standing_quote_text_max as usize, Some(&self.token));
        if pieces.is_empty() {
            return None;
        }
        let host = ses.host.as_str();
        let had = |project: &str| self.lines.lock().unwrap_or_else(|e| e.into_inner()).contains(&(host, ses.session_id.clone(), project.to_string()));
        let conn = self.conn();
        policy::clock(&conn, w).and_then(|c| crate::elsewhere::line(&conn, &ses.project_id, &pieces, &had, c.now)).unwrap_or_else(|e| {
            hooklog::append(&self.summarizer.home, host, "prompt", &format!("no line on another project: database error: {e}"));
            None
        })
    }

    /// The anchored items an answer to this session could carry that drifted in its worktree (0034 spec 4); their files are read with the
    /// connection released.
    fn drifted(&self, ses: &Session, start: bool, w: i64) -> rusqlite::Result<HashSet<i64>> {
        let (cited, root) = {
            let conn = self.conn();
            let cited = inject::cited(&conn, ses, &self.settings, w, start)?;
            if cited.is_empty() {
                return Ok(HashSet::new());
            }
            (cited, scope::worktree_path(&conn, &ses.worktree_id)?)
        };
        Ok(anchor::drifted(root.as_deref().map(Path::new), &cited))
    }

    /// A failed capture of a turn (0022) is logged, with no text, and changes nothing else about the hook.
    fn capture(&self, host: Host, event: &str, done: rusqlite::Result<()>) {
        if let Err(e) = done {
            hooklog::append(&self.summarizer.home, host.as_str(), event, &format!("turn not captured: database error: {e}"));
        }
    }

    /// U120: the answer of a hook whose session is switched off or not sure (judged now, marker first), else none. Off: the switch is
    /// durable (adopted from a marker only the disk has) and nothing is served, issued or recorded; the acknowledgement is the hook's.
    fn held_back(&self, host: Host, session_id: &str, log: &Option<String>) -> rusqlite::Result<Option<HookResponse>> {
        Ok(match exclusion::attribute(self, host, session_id)? {
            exclusion::State::Normal => None,
            // the marker cannot be looked at: nothing is served or summarized, and nothing is confirmed or recorded
            exclusion::State::Unsure => Some(HookResponse { log: Some("memory off: the session's marker cannot be read; nothing is served".into()), ..Default::default() }),
            exclusion::State::Off => {
                self.summarizer.forget(host.as_str(), session_id);
                Some(HookResponse { log: log.clone(), excluded: true, ..Default::default() })
            }
        })
    }

    /// One `metrics` row per MCP `tools/call` (0009 spec section 8): the session is None when the call was refused
    /// before binding; items 1 for a result, 0 for a tool error. A failed insert never changes the call's answer.
    pub fn record_mcp_call(&self, tool: &str, ses: Option<&Session>, out: &Result<String, String>, t0: Instant) {
        if !self.settings.metrics_enabled {
            return;
        }
        let text = out.as_ref().unwrap_or_else(|e| e);
        let _ = self.conn().execute(
            "INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                policy::wall_ms(),
                ses.map(|s| s.host.as_str()),
                ses.map(|s| s.session_id.as_str()),
                format!("mcp:{tool}"),
                i64::from(out.is_ok()),
                text.chars().count() as i64,
                inject::est_tokens(text) as i64,
                t0.elapsed().as_millis() as i64
            ],
        );
    }

    /// Records the MCP version a bound tool call's host used (0013 spec section 5): `mcp_era_<host>` = `<version> <w>`,
    /// written when the version differs from the one this daemon last wrote for the host or 24 hours have passed since.
    /// The last write moves only on success, so a failed write is retried by the next call; it never changes an answer.
    pub fn record_mcp_era(&self, host: Host, version: &str, w: i64) {
        let mut last = self.mcp_eras.lock().unwrap_or_else(|e| e.into_inner());
        if last.get(host.as_str()).is_some_and(|(v, t)| v == version && w - t < policy::DAY) {
            return;
        }
        let written = self.conn().execute(
            "INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            rusqlite::params![format!("mcp_era_{}", host.as_str()), format!("{version} {w}")],
        );
        if written.is_ok() {
            last.insert(host.as_str(), (version.to_string(), w));
        }
    }

    // ---- MCP binding ----

    /// Binds an MCP call to one session (section 4). The error text begins `session_not_registered`.
    pub fn bind(&self, host_process: Option<&str>, meta_session_id: Option<&str>) -> Result<Session, String> {
        let bound = scope::bind(&self.conn(), host_process, meta_session_id, &proc::is_alive);
        match bound {
            // U120: the latest session of the process (or the named one) is the one judged, its marker first and a Codex copy's first
            // header after it (outside the lock); an earlier binding is never used instead
            Ok(s) => {
                if exclusion::gate(self, s.host, &s.session_id).map_err(|e| format!("database error: {e}"))? {
                    return Err(exclusion::DENIED.into());
                }
                Ok(s)
            }
            Err(BindError::NoIdentity) => Err(
                "session_not_registered: the call carries neither X-MemBaton-Host-Process nor _meta.sessionId, so it cannot be bound to a session".into(),
            ),
            Err(BindError::SessionNotRegistered) if host_process.is_some() => Err(
                "session_not_registered: no registered, running Claude session matches this process; start a new session so that the SessionStart hook registers it".into(),
            ),
            Err(BindError::SessionNotRegistered) => {
                // a session switched off can have no row (pruned, or never made): it is told that memory is off, not to approve its hooks
                if let Some(sid) = meta_session_id
                    && exclusion::gate(self, Host::Codex, sid).map_err(|e| format!("database error: {e}"))?
                {
                    return Err(exclusion::DENIED.into());
                }
                Err("session_not_registered: this Codex session is not registered; the Codex hooks must be approved in /hooks so that the SessionStart hook registers it".into())
            }
            Err(BindError::Db(e)) => Err(format!("database error: {e}")),
        }
    }
}

pub const NO_PROJECT: &str = "no MemBaton project here (no Git repository or .membaton marker)";
pub const GIT_NO_ANSWER: &str = "git did not answer for this folder; try again";
pub const NOT_FOUND: &str = "not found: no such id or topic in this project";
pub const NOT_FOUND_ID: &str = "not found: no such id in this project";
/// The `meta` key of a failed database check; set without content.
pub const BACKUP_CHECK_KEY: &str = "backup_check_failed";

pub const CHANGED: &str = "the rows changed since the plan; run the command again";

/// What one tick did.
#[derive(Debug)]
pub struct Tick {
    /// None: skipped because the wall clock is more than a day from the high-water mark, or a database error.
    pub prune: Option<PruneOutcome>,
    /// The sweep ran (`upgrade.lock` was free).
    pub swept: bool,
}

impl Core {
    /// Prune's settings condition (0005 spec section 3): None when the start load had no error and the file, reloaded
    /// only to check it, loads without error and with the same `retention.*`; else why prune stops.
    // reading: the stop names no error text; doctor's settings lines show them.
    pub fn settings_stop(&self) -> Option<String> {
        if !self.start_errors.is_empty() {
            return Some("settings error; fix it, then run `membaton daemon stop`".into());
        }
        let file = settings::load_from_env(&self.summarizer.home);
        if !file.errors.is_empty() {
            return Some("settings error".into());
        }
        let r = |s: &Settings| (s.retention_checkpoint, s.retention_decision, s.retention_grace, s.retention_standing_grace, s.retention_backup);
        (r(&file.settings) != r(&self.settings)).then(|| "settings.json changed since the daemon started; run `membaton daemon stop`".into())
    }

    /// `PRAGMA quick_check` on a read-only connection of its own, so no hook waits for it. `ok` clears the `meta` key doctor reads;
    /// anything else, an error included, sets it (without content) and writes one `hook.log` line.
    fn check_database(&self, home: &Home) -> bool {
        let ok = rusqlite::Connection::open_with_flags(home.dir.join("membaton.db"), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .and_then(|c| {
                c.busy_timeout(std::time::Duration::from_secs(5))?;
                c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
            })
            .is_ok_and(|v| v == "ok");
        if !ok {
            hooklog::append(&home.dir, "daemon", "tick", "backup: quick_check failed; no backup is deleted");
        }
        let sql = if ok { "DELETE FROM meta WHERE k=?1" } else { "INSERT INTO meta(k, v) VALUES (?1, '1') ON CONFLICT(k) DO UPDATE SET v=excluded.v" };
        if let Err(e) = self.conn().execute(sql, [BACKUP_CHECK_KEY]) {
            hooklog::append(&home.dir, "daemon", "tick", &format!("backup: the check's result was not recorded: database error: {e}"));
        }
        ok
    }

    /// The tick (0005 spec section 3): prune without accepting a jump, then the sweep under `upgrade.lock`. The
    /// daemon calls it right after it starts serving and then every hour.
    pub fn tick(&self, home: &Home, w: i64) -> Tick {
        #[cfg(debug_assertions)]
        daemon::test_tick_hold(home);
        // reading: lines read "<time> daemon tick prune: <what>"; the clock-day skip is a hold, logged once
        let log = |cause: &str| hooklog::append(&home.dir, "daemon", "tick", cause);
        let sound = *self.sound.get_or_init(|| self.check_database(home));
        let prune = match self.tick_prune(w) {
            Ok((o, cond)) => {
                let mut last = self.tick_state.lock().unwrap_or_else(|e| e.into_inner());
                if *last != cond {
                    match (&cond, last.as_deref()) {
                        (Some(c), _) => log(&format!("prune: {c}")),
                        (None, Some(p)) => log(&format!("prune: ended: {p}")),
                        (None, None) => {}
                    }
                    *last = cond;
                }
                if let Some(PruneOutcome::Done { deleted, complete }) = &o {
                    if *deleted > 0 {
                        log(&format!("prune: deleted {deleted} rows"));
                    }
                    if !complete {
                        log("prune: file cleanup incomplete: another program has the database open");
                    }
                }
                o
            }
            Err(e) => {
                log(&format!("prune: failed: database error: {e}"));
                None
            }
        };
        // the standing review (age and drift flags) runs only after a prune that ran, so its settings, hold and clock rules apply to it
        if matches!(prune, Some(PruneOutcome::Done { .. }))
            && let Err(e) = crate::review::run(self, w)
        {
            log(&format!("review: failed: database error: {e}"));
        }
        // old migration backups (0017 spec 9) go only after a prune that ran, so its settings, hold and clock rules apply, and only while
        // settings.json still holds the values this daemon started with; no database connection is held for the file work
        if sound && matches!(prune, Some(PruneOutcome::Done { .. })) && self.settings_stop().is_none() {
            match crate::backups::clean(&home.dir, "membaton.db", w, self.settings.retention_backup, |name| log(&format!("backup: deleted {name}"))) {
                Err(crate::backups::Problem::Link) => log("backup: cleanup skipped: a folder on the way is a link or not a folder"),
                Err(crate::backups::Problem::Unavailable) => log("backup: cleanup skipped: a folder on the way cannot be opened"),
                Ok(c) if c.unreadable > 0 => log(&format!("backup: cleanup incomplete: {} entries could not be read", c.unreadable)),
                Ok(_) => {}
            }
        }
        // turns older than the retention the daemon started with go whatever else this tick did or skipped, a call in flight included (0022
        // spec section 5): the drop judges the clock itself and holds no lock of the scheduler
        if let Err(e) = summarizer::turn::drop_old(self, w) {
            log(&format!("turns: retention drop failed: database error: {e}"));
        }
        let swept = match daemon::hold(&upgrade::lock_path(home)) {
            Ok(Some(_held)) => {
                upgrade::sweep(home);
                true
            }
            _ => false,
        };
        // bounded maintenance of the planner statistics, outside any hook request (0018 spec 6)
        if let Err(e) = db::refresh_stats(&self.conn()) {
            log(&format!("statistics: failed: database error: {e}"));
        }
        self.keep_live(w);
        self.scoper.clear_found();
        Tick { prune, swept }
    }

    /// 0016 P0 row 7: the label, head and lineage-scan entries and the git read slots keep live sessions' entries only (their
    /// worktrees' for the slots); a database error leaves both as they are, for the next tick.
    fn keep_live(&self, w: i64) {
        // the registration counter first: a hook that registers after the snapshot below has a higher `hook_seq`, so its candidate offer stays
        let Ok(cutoff) = policy::max_seq(&self.conn()) else { return };
        let Ok(live) = summarizer::live_sessions(self, w) else { return };
        let sessions: HashSet<(&str, &str)> = live.iter().map(|(h, s, _)| (h.as_str(), s.as_str())).collect();
        self.summarizer.keep_sessions(|h, s| sessions.contains(&(h, s)));
        self.summarizer.keep_candidates(cutoff, |h, s| sessions.contains(&(h, s)));
        let worktrees: HashSet<&str> = live.iter().map(|l| l.2.as_str()).collect();
        self.drift_seen.lock().unwrap_or_else(|e| e.into_inner()).retain(|wt, _| worktrees.contains(wt.as_str()));
        let mut paths = HashSet::new();
        for wt in live.iter().map(|l| l.2.as_str()).collect::<HashSet<_>>() {
            match scope::worktree_path(&self.conn(), wt) {
                Ok(p) => paths.extend(p),
                Err(_) => return,
            }
        }
        // a read in flight keeps its own slot; a later caller of a dropped worktree makes a new one
        self.git_states.lock().unwrap_or_else(|e| e.into_inner()).retain(|p, _| paths.contains(p));
    }

    /// The tick's prune and the hold or stop it is in, if any.
    fn tick_prune(&self, w: i64) -> rusqlite::Result<(Option<PruneOutcome>, Option<String>)> {
        if let Some(stop) = self.settings_stop() {
            return Ok((Some(PruneOutcome::Stopped { complete: true }), Some(format!("stopped: {stop}"))));
        }
        let hw = db::meta_get(&self.conn(), "high_water_ms")?.and_then(|v| v.parse::<i64>().ok());
        if hw.is_some_and(|h| (w - h).abs() > policy::DAY) {
            // the clock rule is not called, so no jump is recorded and acceptance still needs an hour of use
            return Ok((None, Some("skipped: the clock is more than a day from the high-water mark".into())));
        }
        let loaded = Loaded { settings: self.settings.clone(), errors: vec![], warnings: vec![] };
        // the sessions no summary work needs, read without the write lock (0018 spec 4)
        let idle = summarizer::idle_sessions(self, w)?;
        let o = policy::prune_sessions(&mut self.conn(), &loaded, w, false, Some(&idle))?;
        let cond = match &o {
            PruneOutcome::Held { until: Some(u), .. } => Some(format!("held until {} UTC after a clock jump", summarizer::utc(*u))),
            PruneOutcome::Held { .. } => Some("held: a clock jump is pending".into()),
            _ => None,
        };
        Ok((Some(o), cond))
    }

    /// The document of the worktree, or of one work, as `membaton handoff show` prints it (none: nothing to show). The author-state gate:
    /// a document whose author's state cannot be read is withheld whole.
    fn handoff_text(&self, sc: &scope::Scope, work: Option<i64>, w: i64) -> Result<Option<String>, String> {
        let db = |e: rusqlite::Error| format!("database error: {e}");
        let (read, cited) = {
            let conn = self.conn();
            let read = match work {
                Some(id) => handoff::read_work(&conn, &self.summarizer.home, id, w),
                None => handoff::read(&conn, &self.summarizer.home, &sc.project_id, &sc.worktree_id, w),
            }
            .map_err(db)?;
            let cited = match &read {
                handoff::Read::Doc(Some(d)) => policy::cited(&conn, &handoff::sources(d).collect::<Vec<_>>()).map_err(db)?,
                _ => Vec::new(),
            };
            (read, cited)
        };
        let handoff::Read::Doc(mut d) = read else { return Err(handoff::WITHHELD.into()) };
        if let Some(d) = &mut d {
            let drifted = anchor::drifted(Some(Path::new(&sc.worktree_path)), &cited);
            let conn = self.conn();
            if !handoff::reread(&conn, &self.summarizer.home, d, w).map_err(db)? {
                return Err(handoff::WITHHELD.into());
            }
            handoff::label(&conn, d, policy::clock(&conn, w).map_err(db)?.now, &drifted).map_err(db)?;
        }
        Ok(d.filter(|d| !d.is_empty()).map(|d| d.render()))
    }

    /// `membaton handoff list` (0051 spec 10.1).
    fn handoff_list(&self, sc: &scope::Scope, w: i64) -> Result<String, String> {
        let db = |e: rusqlite::Error| format!("database error: {e}");
        let cited = {
            let conn = self.conn();
            policy::cited(&conn, &handoff::work_sources(&conn, &sc.worktree_id).map_err(db)?).map_err(db)?
        };
        let drifted = anchor::drifted(Some(Path::new(&sc.worktree_path)), &cited);
        let zone = crate::localtime::Zone::detect();
        let grace = policy::ms(self.settings.retention_grace);
        let now_on = self.scoper.branch(&sc.worktree_path).branch;
        let branch = Some(now_on.as_str()).filter(|b| ![scope::UNKNOWN_BRANCH, scope::NO_GIT_BRANCH].contains(b));
        let after = || self.summarizer.probe("handoff-command");
        handoff::command_list(&self.conn(), &self.summarizer.home, (&sc.project_id, &sc.worktree_id), branch, &drifted, grace, &|ms| zone.date(ms), &after, w).map_err(db)
    }

    /// The command line's forms on one work and its list (0051 spec 10), over a route an older daemon refuses. A work is one of this
    /// project, of whatever worktree.
    fn handoff_work(&self, sc: &scope::Scope, action: &str, work: Option<i64>, w: i64) -> Result<Value, String> {
        let db = |e: rusqlite::Error| format!("database error: {e}");
        if action == "list" {
            return Ok(json!({"text": self.handoff_list(sc, w)?}));
        }
        if !matches!(action, "show" | "end" | "restore" | "clear") {
            return Err("action must be list, show, end, restore or clear".into());
        }
        let id = work.ok_or("give the id of a work")?;
        let none = || format!("no work {id} in this project; `membaton handoff list` names them");
        let of_project = |conn: &Connection| Ok::<_, String>(handoff::head(conn, id).map_err(db)?.filter(|h| h.project == sc.project_id));
        match action {
            "show" => {
                let h = of_project(&self.conn())?.ok_or_else(none)?;
                let text = self.handoff_text(sc, Some(id), w)?;
                let ended = if h.ended_ms.is_some() { format!(", {}", handoff::ended_by(&h)) } else { String::new() };
                Ok(json!({"text": text.map_or_else(|| format!("Work {id}{ended} holds nothing unexpired."), |t| format!("Work {id}{ended}\n{t}"))}))
            }
            "clear" => {
                of_project(&self.conn())?.ok_or_else(none)?;
                let r = handoff::clear_work(&mut self.conn(), id, policy::ms(self.settings.retention_checkpoint), w).map_err(db)?;
                Ok(json!({"cleared": r.cleared, "turns": r.turns, "complete": r.complete}))
            }
            _ => {
                let (mut text, worktree) = {
                    let mut conn = self.conn();
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
                    let now = policy::clock(&tx, w).map_err(db)?.now;
                    let h = of_project(&tx)?.ok_or_else(none)?;
                    let text = if action == "end" {
                        // the summarizer's end of a work may be made final whatever it still holds
                        if h.ended_by_user() {
                            return Err(format!("work {id} was already ended by the user"));
                        }
                        if h.ended_ms.is_none() && !handoff::unexpired(&tx, &h, now).map_err(db)? {
                            return Err(format!("work {id} is not live: it holds nothing unexpired"));
                        }
                        handoff::end(&tx, id, now).map_err(db)?;
                        let h = of_project(&tx)?.ok_or_else(none)?;
                        // a restore needs something unexpired (6.5): none is promised beyond that, and none where there is nothing
                        let back = if handoff::unexpired(&tx, &h, now).map_err(db)? {
                            let last = handoff::last_day(&h, policy::ms(self.settings.retention_grace)).min(h.expires_ms);
                            format!(" Until {} `membaton handoff restore {id}` brings it back.", crate::localtime::Zone::detect().date(last))
                        } else {
                            String::new()
                        };
                        format!("Work {id} is ended.{back}")
                    } else {
                        if h.ended_ms.is_none() {
                            return Err(format!("work {id} is not ended"));
                        }
                        if !handoff::unexpired(&tx, &h, now).map_err(db)? {
                            return Err(format!("work {id} cannot be restored: nothing in it has stayed unexpired"));
                        }
                        handoff::revive(&tx, id, &handoff::Who::USER, now).map_err(db)?;
                        handoff::goes_on(&tx, id).map_err(db)?;
                        handoff::note_opened(&tx, id, now).map_err(db)?;
                        let live = handoff::live_works(&tx, &h.project, &h.worktree, now, -1).map_err(db)?;
                        let twin = live.iter().find(|o| o.id != id && !h.live_goal(now).is_empty() && o.live_goal(now) == h.live_goal(now));
                        twin.map_or_else(|| format!("Work {id} is live again."), |o| format!("Work {id} is live again; work {} is live here with the same goal.", o.id))
                    };
                    let worktree = if h.worktree == sc.worktree_id { None } else { Some(scope::worktree_path(&tx, &h.worktree).map_err(db)?.unwrap_or(h.worktree)) };
                    tx.commit().map_err(db)?;
                    (text, worktree)
                };
                if let Some(path) = worktree {
                    let gone = if Path::new(&path).exists() { "" } else { ", which is not there" };
                    text.push_str(&format!(" It belongs to the worktree at {path}{gone}."));
                }
                Ok(json!({"text": text}))
            }
        }
    }

    /// `/admin/memory/<op>` (0005 spec section 2): the memory CLI's operations, with `trust='user'`, host `cli` and
    /// no session. `cwd` in the body is the CLI's folder, whose scope is identified and recorded as registration does.
    pub fn admin_memory(&self, op: &str, b: &Value, w: i64) -> Result<Value, String> {
        let db = |e: rusqlite::Error| format!("database error: {e}");
        let s = &self.settings;
        match op {
            "prune" => {
                let stop = self.settings_stop();
                let loaded = Loaded { settings: s.clone(), errors: stop.iter().cloned().collect(), warnings: vec![] };
                let idle = summarizer::idle_sessions(self, w).map_err(db)?;
                let o = policy::prune_sessions(&mut self.conn(), &loaded, w, true, Some(&idle)).map_err(db)?;
                return Ok(match o {
                    PruneOutcome::Stopped { complete } => json!({"stopped": stop, "complete": complete}),
                    PruneOutcome::Held { until, accepted, complete, .. } => json!({"held_until": until, "accepted_ms": accepted, "complete": complete}),
                    PruneOutcome::Done { deleted, complete } => json!({"deleted": deleted, "complete": complete}),
                });
            }
            "retention-plan" | "retention-apply" => {
                // reading: retention apply refuses on the same settings condition as prune, start-load errors included
                if let Some(stop) = self.settings_stop() {
                    return Err(if stop.ends_with('`') { format!("{stop}, then try again") } else { stop });
                }
                let expected: Option<RetentionPlan> = match op {
                    "retention-apply" => Some(serde_json::from_value(b["plan"].clone()).map_err(|e| format!("bad plan: {e}"))?),
                    _ => None,
                };
                let o = policy::retention_apply(&mut self.conn(), s, w, expected.as_ref()).map_err(db)?;
                return match o {
                    RetentionOutcome::ClockJump { until } => {
                        Err(format!("the clock jumped; run `membaton prune` and try again after {}", crate::localtime::Zone::detect().at(until)))
                    }
                    RetentionOutcome::Changed => Err(CHANGED.into()),
                    RetentionOutcome::Plan(p) | RetentionOutcome::Applied(p) => Ok(json!(p)),
                };
            }
            "decision-add" | "item-add" | "list" | "show" | "forget" | "restore" | "purge-plan" | "purge" | "session-default" | "project-reads" | "handoff-show" | "handoff-clear" | "handoff-work" => {}
            _ => return Err(format!("unknown memory operation {op}")),
        }
        // a fresh lookup (spec 2.2)
        let sc = self.scoper.fresh(b["cwd"].as_str().unwrap_or("")).map_err(|_| GIT_NO_ANSWER)?.ok_or(NO_PROJECT)?;
        scope::record_scope(&mut self.conn(), &sc, w).map_err(db)?;
        let p = sc.project_id.as_str();
        let target = || match (b["id"].as_i64(), b["topic"].as_str()) {
            (Some(id), None) => Ok(Target::Id(id)),
            (None, Some(t)) => Ok(Target::Topic(t)),
            _ => Err("give an id or a topic".to_string()),
        };
        // reading: injection cuts decision titles only; checkpoint goals print whole
        let title = |r: &Row| if r.kind != "checkpoint" { crate::inject::cut(&r.title, crate::inject::DECISION_TITLE_CHARS) } else { r.title.clone() };
        let item = |r: &Row| json!({"id": r.id, "kind": r.kind, "state": r.state, "title": title(r)});
        match op {
            "handoff-show" => {
                // several live works: the list (0051 spec 10.2)
                let several = {
                    let conn = self.conn();
                    let now = policy::clock(&conn, w).map_err(db)?.now;
                    crate::handoff::live_works(&conn, p, &sc.worktree_id, now, 2).map_err(db)?.len() > 1
                };
                if several {
                    let list = self.handoff_list(&sc, w)?;
                    return Ok(json!({"text": format!("{list}\nRun `membaton handoff show --work ID` for one.")}));
                }
                Ok(json!({"text": self.handoff_text(&sc, None, w)?}))
            }
            "handoff-work" => self.handoff_work(&sc, b["action"].as_str().unwrap_or(""), b["work"].as_i64(), w),
            "handoff-clear" => {
                // no author state is read: clearing never waits for one
                let r = crate::handoff::clear(&mut self.conn(), p, &sc.worktree_id, policy::ms(s.retention_checkpoint), w).map_err(db)?;
                Ok(json!({"cleared": r.cleared, "turns": r.turns, "complete": r.complete}))
            }
            "session-default" => {
                // U120: only the host's default for new sessions of this worktree; no session id or path is taken from the caller
                let host = Host::parse(b["host"].as_str().unwrap_or("")).ok_or("host must be claude or codex")?;
                let key = exclusion::default_key(host.as_str(), &sc.worktree_id);
                let conn = self.conn();
                match b["action"].as_str().unwrap_or("") {
                    "exclude" => drop(conn.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", [&key]).map_err(db)?),
                    "normal" => drop(conn.execute("DELETE FROM meta WHERE k=?1", [&key]).map_err(db)?),
                    "status" => {}
                    _ => return Err("action must be exclude, normal or status".into()),
                }
                let on = exclusion::default_on(&conn, host.as_str(), &sc.worktree_id).map_err(db)?;
                Ok(json!({"host": host.as_str(), "default": if on { "exclude" } else { "normal" }}))
            }
            "project-reads" => {
                // 0064 spec 8: whether sessions of other projects may read this one's memory when their user typed its name
                let key = crate::elsewhere::closed_key(p);
                let conn = self.conn();
                match b["action"].as_str().unwrap_or("") {
                    "close" => drop(conn.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", [&key]).map_err(db)?),
                    "open" => drop(conn.execute("DELETE FROM meta WHERE k=?1", [&key]).map_err(db)?),
                    "status" => {}
                    _ => return Err("action must be close, open or status".into()),
                }
                let closed = crate::elsewhere::is_closed(&conn, p).map_err(db)?;
                Ok(json!({"project": crate::elsewhere::name_of(&sc.project_path), "reads": if closed { "closed" } else { "open" }}))
            }
            "decision-add" | "item-add" => {
                // the identified scope's worktree path, read without the connection held
                let git = self.scoper.state(&sc.worktree_path);
                let o = Origin { project_id: p, worktree_id: &sc.worktree_id, host: "cli", session_id: None, trust: Trust::User, git: &git, daemon_token: Some(&self.token), language: None };
                let str = |k: &str| b[k].as_str().unwrap_or("");
                let kind = if op == "item-add" { str("kind") } else { "decision" };
                match kind {
                    "decision" | "fact" | "lesson" | "reference" => {}
                    "preference" => return Err("the CLI adds no preference: it is standing, and an agent makes it with the user's words".into()),
                    _ => return Err("kind must be decision, fact, lesson or reference".into()),
                }
                let topic = if op == "item-add" { b["topic"].as_str() } else { Some(str("topic")) };
                let d = ItemInput { kind: Some(kind), id: b["replace"].as_i64(), topic_key: topic, title: str("title"), body: str("body"), words: b["words"].as_str(), ..ItemInput::default() };
                let mut conn = self.conn();
                match policy::write_item(&mut conn, &o, &d, &Intent::default(), s, w).map_err(db)? {
                    Outcome::Written { id, revision, .. } | Outcome::Unchanged { id, revision, .. } => {
                        let topic = policy::row_any(&conn, p, id).map_err(db)?.and_then(|r| r.topic_key);
                        Ok(json!({"id": id, "topic": topic, "revision": revision}))
                    }
                    Outcome::Stale { current_revision, current_state } => {
                        // only `replace` can be wrong here: the CLI gives no revision
                        let head = policy::observed_item(&conn, p, d.id, None, w, s).map_err(db)?.and_then(|(_, _, head)| head);
                        Err(policy::stale_refusal(current_revision, current_state, head))
                    }
                    Outcome::TooLong(ex) => Err(format!("too long: {}", ex.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))),
                    Outcome::Rejected(m) | Outcome::LimitInvalid(m) => Err(m),
                    other => Err(format!("not written: {other:?}")),
                }
            }
            "list" => self.list_answer(p, b, s, w),
            "show" => {
                let id = b["id"].as_i64().ok_or("give an id")?;
                let (r, sources) = policy::show(&self.conn(), p, id).map_err(db)?.ok_or(NOT_FOUND_ID)?;
                let meta = if r.kind == "checkpoint" {
                    None
                } else {
                    let conn = self.conn();
                    let now = policy::clock(&conn, w).map_err(db)?.now;
                    // an item's source time (0041 spec 2): the close of its source turn, else when it was recorded
                    let since: i64 = conn.query_row("SELECT coalesce(source_ms, created_ms) FROM memory WHERE id=?1", [r.id], |x| x.get(0)).map_err(db)?;
                    Some((policy::item_meta(&conn, r.id, now).map_err(db)?, since, policy::replaced_by(&conn, r.id).map_err(db)?))
                };
                let text = if r.kind == "checkpoint" {
                    let conn = self.conn();
                    let now = policy::clock(&conn, w).map_err(db)?.now;
                    crate::inject::checkpoint_block(&conn, &r, now).map_err(db)?
                } else {
                    format!("{}\n{}", r.title, r.body)
                };
                let evidence = r.evidence.as_deref().and_then(|e| serde_json::from_str::<Value>(e).ok()).map(|e| e.to_string());
                let mut v = item(&r);
                v["trust"] = json!(r.trust);
                v["revision"] = json!(r.revision);
                v["expires_ms"] = json!(r.expires_ms);
                if r.standing {
                    v["standing"] = json!(true);
                    // One entry per flag kind (at most three): the kind, the earliest time and the number of flags. Only a drift names paths
                    // (the stored, redacted paths, at most `FLAG_PATHS` with the exact number left out); a conflict's detail is a digest of the
                    // user's words (0017 spec 5.3) and no detail of any other kind is ever selected.
                    let conn = self.conn();
                    let mut st = conn.prepare("SELECT kind, min(at_ms), count(*) FROM decision_flag WHERE memory_id = ?1 GROUP BY kind ORDER BY kind").map_err(db)?;
                    let kinds: Vec<(String, i64, i64)> = st.query_map([r.id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).map_err(db)?.collect::<Result<_, _>>().map_err(db)?;
                    let mut flags = Vec::new();
                    for (kind, at, count) in kinds {
                        let mut flag = json!({"kind": kind, "at_ms": at, "count": count});
                        if kind == "drift" {
                            let mut st = conn
                                .prepare("SELECT detail FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift' AND detail IS NOT NULL ORDER BY at_ms, worktree_id LIMIT ?2")
                                .map_err(db)?;
                            let paths: Vec<String> = st.query_map(rusqlite::params![r.id, FLAG_PATHS], |x| x.get(0)).map_err(db)?.collect::<Result<_, _>>().map_err(db)?;
                            flag["paths_omitted"] = json!(count - paths.len() as i64);
                            flag["paths"] = json!(paths);
                        }
                        flags.push(flag);
                    }
                    v["flags"] = json!(flags);
                }
                v["topic"] = json!(r.topic_key);
                v["text"] = json!(text);
                v["evidence"] = json!(evidence);
                v["sources"] = json!(sources.titles);
                v["sources_more"] = json!(sources.more);
                if let Some((m, since, replaced)) = meta {
                    v["since_ms"] = json!(since);
                    if let Some((by, until)) = replaced {
                        v["replaced_by"] = json!(by);
                        v["until_ms"] = json!(until);
                    }
                    // judged for the worktree the command runs in, without the connection
                    let holds = anchor::check(Some(Path::new(&sc.worktree_path)), &m.anchors);
                    v["verification"] = json!(m.label(&holds));
                    v["origin"] = json!({"host": r.host, "session": r.session_id, "recorded_ms": r.created_ms});
                    if let Some(o) = m.conflicts_with {
                        v["conflicts_with"] = json!(o);
                    }
                    if !m.anchors.is_empty() {
                        v["anchors"] = m.anchors.iter().zip(holds).map(|(a, h)| json!({"path": a.path, "lines": a.lines, "holds": h})).collect();
                    }
                }
                Ok(v)
            }
            "forget" => {
                let (o, reach) = policy::forget_reaching(&mut self.conn(), p, target()?, Trust::User, b["confirm"].as_str(), &Default::default(), s, w).map_err(db)?;
                match o {
                    ForgetOutcome::Plan { others, token, changed } => Ok(policy::plan_fields(&others, &token, changed)),
                    ForgetOutcome::Done { root_id, forgotten, cascade, superseded } => {
                        let since: Option<i64> = self
                            .conn()
                            .query_row("SELECT min(state_changed_ms) FROM memory WHERE forget_root_id=?1 AND state='forgotten'", [root_id], |r| r.get(0))
                            .map_err(db)?;
                        let cascade: Vec<Value> = cascade.iter().map(|(id, t)| json!({"id": id, "title": t})).collect();
                        // a document may hold a copy of what was forgotten (0028 spec 8): the answer says so whenever the project has one; documents are not searched
                        let documents = crate::handoff::has_documents(&self.conn(), p, w).map_err(db)?;
                        Ok(json!({"root_id": root_id, "forgotten": forgotten, "cascade": cascade, "superseded": superseded, "restore_until": since.map(|x| x + policy::ms(s.retention_grace)), "documents_may_hold_copies": documents, "entries_removed": reach.entries_removed, "turns_consumed": reach.turns_consumed}))
                    }
                    ForgetOutcome::NotFound => Err(NOT_FOUND.into()),
                    ForgetOutcome::NotAllowed(m) => Err(m),
                    ForgetOutcome::Stale { .. } => Err("not allowed".into()),
                }
            }
            "restore" => {
                let root = b["root_id"].as_i64().ok_or("give the forget root id")?;
                let o = policy::restore(&mut self.conn(), p, root, s, w).map_err(db)?;
                match o {
                    RestoreOutcome::Restored(ids) => Ok(json!({"restored": ids})),
                    RestoreOutcome::NotFound => Err(format!("not found: no forgotten rows with root {root} in this project")),
                    RestoreOutcome::GraceOver => Err("the grace period is over; not restored".into()),
                    RestoreOutcome::ActiveExists(m) => Err(m),
                    RestoreOutcome::Standing => Err(policy::STANDING_CLI.into()),
                }
            }
            "purge-plan" => {
                let o = policy::purge_plan(&mut self.conn(), p, target()?, s, w).map_err(db)?;
                let plan = o.ok_or(NOT_FOUND)?;
                let conn = self.conn();
                let documents: Vec<Value> = plan
                    .documents
                    .iter()
                    .map(|(worktree, revision)| {
                        let path: Option<String> = conn.query_row("SELECT display_path FROM scope WHERE id=?1", [worktree], |r| r.get(0)).ok();
                        json!({"worktree": worktree, "path": path, "revision": revision})
                    })
                    .collect();
                Ok(json!({"rows": plan.rows.iter().map(item).collect::<Vec<_>>(), "tombstone_until": plan.tombstone_until, "documents": documents}))
            }
            _ => {
                let planned: Vec<i64> = serde_json::from_value(b["planned"].clone()).map_err(|_| "give the planned ids")?;
                // the documents of the plan, each with the revision it had; an older client that sends none matches a project with none
                let documents: Vec<(String, i64)> = b["planned_documents"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|d| Some((d["worktree"].as_str()?.to_string(), d["revision"].as_i64()?))).collect())
                    .unwrap_or_default();
                let o = policy::purge_planned(&mut self.conn(), p, target()?, &planned, &documents, s, w).map_err(db)?;
                match o {
                    PurgeOutcome::NotFound => Err(NOT_FOUND.into()),
                    PurgeOutcome::Changed => Err(CHANGED.into()),
                    PurgeOutcome::Done(x) => Ok(json!({"deleted": x.deleted, "documents": x.documents, "turns": x.turns, "complete": x.complete})),
                }
            }
        }
    }
}

/// Rows of one `list` page at most (the database fetch is this plus one), and the bytes one page's JSON may take (a page's
/// cursor and framing stay far below the client's 4 MiB cap, `client::MAX_BODY`).
/// The drift paths `show` names for a standing row; the rest is a count.
const FLAG_PATHS: i64 = 5;
const LIST_PAGE_ROWS: usize = 500;
const LIST_PAGE_BYTES: usize = 2 * 1024 * 1024;
/// What a client that does not page may be sent whole: its 4 MiB body cap less the framing.
const LIST_WHOLE_BYTES: usize = 4 * 1024 * 1024 - 1024;

impl Core {
    /// `list` (0018 spec 6). With `paged` the answer is one page: `rows` in strictly descending `seq` and `next` (null on the last
    /// page, else the project, the filter and the exclusive last `seq`, which the client sends back as `cursor`). Without it
    /// (an older client) the answer is the whole list when it fits the client's body cap, else an error advising an update.
    /// Each page is a fresh read of the project's rows with `seq` below the cursor, so newer inserts never appear mid-walk.
    fn list_answer(&self, project: &str, b: &Value, s: &Settings, w: i64) -> Result<Value, String> {
        let db = |e: rusqlite::Error| format!("database error: {e}");
        let (all, paged) = (b["all"].as_bool().unwrap_or(false), b["paged"].as_bool().unwrap_or(false));
        let before = match b.get("cursor").filter(|c| !c.is_null()) {
            None => None,
            Some(_) if !paged => return Err("invalid list cursor: the request is not paged".into()),
            Some(c) => {
                let bad = |why: &str| format!("invalid list cursor: {why}");
                if c["project"].as_str() != Some(project) {
                    return Err(bad("another project"));
                }
                if c["all"].as_bool() != Some(all) {
                    return Err(bad("another filter"));
                }
                Some(c["before"].as_i64().filter(|&x| x > 0).ok_or_else(|| bad("bad position"))?)
            }
        };
        let (budget, mut bytes, mut cursor, mut rows) = (if paged { LIST_PAGE_BYTES } else { LIST_WHOLE_BYTES }, 0, before, Vec::<Value>::new());
        let next = loop {
            let (now, page, more) = policy::list_page(&self.conn(), project, all, w, cursor, LIST_PAGE_ROWS, s).map_err(db)?;
            // the byte budget ended the page before its last row
            let mut stopped = false;
            for r in &page {
                let title = if r.kind != "checkpoint" { crate::inject::cut(&r.title, crate::inject::DECISION_TITLE_CHARS) } else { r.title.clone() };
                let mut v = json!({"id": r.id, "kind": r.kind, "state": r.state, "title": title, "trust": r.trust, "revision": r.revision, "expires_ms": r.expires_ms});
                if r.state == "forgotten" {
                    v["forget_root_id"] = json!(r.forget_root_id);
                }
                if r.retired {
                    v["retired"] = json!(true);
                }
                if r.conflicted {
                    v["conflicted"] = json!(true);
                }
                // a standing row's stored expiry is a sentinel: the client shows "standing", never that date
                if r.standing {
                    v["standing"] = json!(true);
                    v["flagged"] = json!(r.flagged);
                }
                if r.retired || r.state == "forgotten" {
                    // the date is table C's deletion deadline. The CLI restore refuses a forget root that holds a standing row (table B) and nothing
                    // restores a forgotten standing chain; only an explicitly retired standing head returns, by a verified agent rewrite
                    v["restorable_until"] = json!(r.restorable_until.filter(|&u| u > now));
                    // the restore command undoes a forget only (0028 P2): a retired row that is no standing decision is never restorable
                    if r.retired && !r.standing {
                        v["restorable_until"] = Value::Null;
                    }
                    if r.root_standing || (r.retired && r.standing) {
                        v["cli_restore"] = json!(false);
                    }
                    if r.retired && r.standing {
                        v["agent_restore"] = json!(true);
                    }
                }
                if paged {
                    v["seq"] = json!(r.seq);
                }
                let size = v.to_string().len() + 1;
                if bytes + size > budget {
                    if rows.is_empty() {
                        return Err(format!("row {} is too large to list", r.id));
                    }
                    stopped = true;
                    break;
                }
                bytes += size;
                rows.push(v);
                cursor = Some(r.seq);
            }
            match (stopped || more, paged) {
                (false, _) => break None,
                (true, true) => break cursor,
                (true, false) if stopped => break cursor,
                // a whole answer goes on with the next page while the bytes allow
                (true, false) => {}
            }
        };
        if paged {
            return Ok(json!({"rows": rows, "next": next.map(|before| json!({"project": project, "all": all, "before": before}))}));
        }
        match next {
            None => Ok(json!({"rows": rows})),
            Some(_) => Err("the list is too long for this version of membaton to read whole; update membaton, then list again".into()),
        }
    }
}

/// The time a start's read of HEAD may take (0044 spec 3), `spent` after the start began: what is left of its first 4 seconds, since the hook
/// stops waiting at 5, and never more than git's own limit. None when nothing is left.
fn head_time(spent: Duration, limit: Duration) -> Option<Duration> {
    Some(Duration::from_secs(4).saturating_sub(spent).min(limit)).filter(|d| !d.is_zero())
}

enum HookFail {
    Log(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for HookFail {
    fn from(e: rusqlite::Error) -> Self {
        HookFail::Db(e)
    }
}

#[cfg(test)]
mod tests {
    use super::head_time;
    use std::time::Duration;

    #[test]
    fn a_start_reads_head_within_what_is_left_of_its_first_four_seconds() {
        let ms = Duration::from_millis;
        for (spent, want) in [(0, Some(2000)), (1999, Some(2000)), (2500, Some(1500)), (3999, Some(1)), (4000, None), (9000, None)] {
            assert_eq!(head_time(ms(spent), ms(2000)), want.map(ms), "{spent}");
        }
    }
}
