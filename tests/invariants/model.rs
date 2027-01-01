//! What the contract says is so, built from what the driver did: the marked texts and where each may still be seen, the clock of
//! storage lifetime rule 7, the items, the sessions. It asks the product nothing.
use std::collections::{BTreeMap, BTreeSet};

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;
/// The retentions of settings.md (the driver changes none) and the fixed limits of the contract.
pub const R_DECISION: i64 = 90 * DAY;
pub const R_CHECKPOINT: i64 = 30 * DAY;
pub const GRACE: i64 = 7 * DAY;
pub const RECENT: i64 = DAY;
pub const ABSOLUTE: i64 = 365 * DAY;

/// A mark: a plain word of its own. The place follows it in the text.
pub fn word(n: usize) -> String {
    const C: &[u8] = b"bdfgkmnprtvz";
    const V: &[u8] = b"aeiou";
    let mut s = String::from("q");
    let mut n = n;
    for _ in 0..3 {
        s.push(C[n % 60 / 5] as char);
        s.push(V[n % 5] as char);
        n /= 60;
    }
    s
}

/// The marks in `text`, by number.
pub fn marks(text: &str) -> BTreeSet<usize> {
    const C: &[u8] = b"bdfgkmnprtvz";
    const V: &[u8] = b"aeiou";
    text.split(|c: char| !c.is_ascii_lowercase())
        .filter(|t| t.len() == 7 && t.starts_with('q'))
        .filter_map(|t| {
            let b = t.as_bytes();
            let mut n = 0;
            for i in (0..3).rev() {
                let c = C.iter().position(|&x| x == b[1 + 2 * i])?;
                let v = V.iter().position(|&x| x == b[2 + 2 * i])?;
                n = n * 60 + c * 5 + v;
            }
            Some(n)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The title and body of an item row.
    Item,
    /// An entry or goal of a handoff document.
    Entry,
    /// The prompt or answer of a turn.
    Turn,
    /// Words that a later write took over from another text, in other words (R1's and R2's known limits).
    Copy,
    /// The result of a summary that the contract says is not applied.
    Barred,
}

/// One place where a mark may stand.
#[derive(Clone, Debug)]
pub struct Hold {
    pub project: usize,
    pub kind: Kind,
    /// Served only while `:now < until`.
    pub until: Option<i64>,
    pub chain: Option<usize>,
    /// Forgotten (or never to be applied).
    pub gone: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chan {
    /// What a hook prints and what an edit of the document answers.
    Shown,
    /// `memory_get` of an id of the session's own project, which gives an expired item until its grace ends.
    Get,
    /// The input of a call of the summarizer; R4 speaks of session output only.
    Input,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub id: i64,
    pub word: usize,
    pub expires: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct Chain {
    pub project: usize,
    pub rows: Vec<Row>,
    /// The first writing and the last renewing write.
    pub first: i64,
    pub verified: i64,
    pub user: bool,
    pub standing: bool,
    pub topic: Option<String>,
    pub kind: &'static str,
    /// When it was forgotten, and the end of its restore.
    pub forgot: Option<(i64, i64)>,
    pub root: i64,
    pub purged: bool,
    pub retired: bool,
    /// The sessions that wrote a row of it or were shown it.
    pub seen_by: BTreeSet<usize>,
    /// Those whose hook died after the daemon may have given it: their turns may go with a forget, and need not.
    pub maybe: BTreeSet<usize>,
}

impl Chain {
    pub fn head(&self) -> &Row {
        self.rows.last().unwrap()
    }
    pub fn live(&self, now: i64) -> bool {
        self.forgot.is_none() && !self.purged && !self.retired && self.head().expires.is_none_or(|e| now < e)
    }
}

/// The clock rule (storage, lifetime rules item 7).
#[derive(Default, Clone)]
pub struct Clock {
    hw: Option<i64>,
    jump: Option<(i64, i64)>,
    pub hold_until: i64,
    pub now: i64,
    /// The high-water mark that an accepted step back of the clock left behind.
    pub stepped_from: i64,
}

impl Clock {
    pub fn read(&mut self, w: i64) -> i64 {
        let hw = *self.hw.get_or_insert(w);
        if (w - hw).abs() <= DAY {
            self.hw = Some(hw.max(w));
            self.jump = None;
            self.now = hw.max(w);
            return self.now;
        }
        self.now = if w > hw { w } else { hw };
        let (since, last) = match self.jump {
            Some((since, last)) if !(w - last > DAY || w < last - HOUR) => (since, last),
            _ => (w, w),
        };
        let _ = last;
        self.jump = Some((since, w));
        if w - since >= HOUR {
            self.accept(w);
        }
        self.now
    }
    pub fn accept(&mut self, w: i64) {
        if let Some(hw) = self.hw
            && w < hw
        {
            self.stepped_from = self.stepped_from.max(hw);
        }
        self.hw = Some(w);
        // the call that accepts reads and writes at the accepted time
        self.now = w;
        self.hold_until = w + DAY;
        self.jump = None;
    }
    pub fn pending(&self) -> bool {
        self.jump.is_some()
    }
}

#[derive(Default)]
pub struct SessionM {
    pub project: Option<usize>,
    pub off: bool,
    /// Project names the user typed here.
    pub typed: BTreeSet<&'static str>,
    /// Marks of another project that this session was given.
    pub read: BTreeSet<usize>,
}

/// Counts of a run, by name.
#[derive(Default, Clone)]
pub struct Stats(pub BTreeMap<String, u64>);

impl Stats {
    pub fn add(&mut self, k: impl Into<String>) {
        *self.0.entry(k.into()).or_default() += 1;
    }
    pub fn merge(&mut self, o: &Stats) {
        for (k, v) in &o.0 {
            *self.0.entry(k.clone()).or_default() += v;
        }
    }
}

#[derive(Debug, Clone)]
pub struct Fail {
    /// The check that failed; a shorter sequence has to fail the same one.
    pub check: &'static str,
    pub what: String,
}

#[derive(Default)]
pub struct Model {
    pub holds: Vec<Vec<Hold>>,
    pub chains: Vec<Chain>,
    pub clock: Clock,
    pub sessions: [SessionM; 4],
    /// Projects (by folder) that were closed to others.
    pub closed: [bool; 5],
    pub stats: Stats,
    pub fail: Option<Fail>,
}

impl Model {
    pub fn fail(&mut self, check: &'static str, what: impl Into<String>) {
        self.fail.get_or_insert(Fail { check, what: what.into() });
    }

    pub fn new_mark(&mut self) -> usize {
        self.holds.push(Vec::new());
        self.holds.len() - 1
    }

    pub fn hold(&mut self, mark: usize, project: usize, kind: Kind, until: Option<i64>, chain: Option<usize>) {
        self.holds[mark].push(Hold { project, kind, until, chain, gone: kind == Kind::Barred });
    }

    /// May a session of `project` be served this mark now, through `chan`? `other`: the project an allowed read opened.
    pub fn allowed(&self, mark: usize, project: usize, other: Option<usize>, chan: Chan) -> Result<Option<&'static str>, (&'static str, String)> {
        let now = self.clock.now;
        let hs = self.holds.get(mark).map(Vec::as_slice).unwrap_or_default();
        let here = |h: &&Hold| h.project == project || Some(h.project) == other;
        let fresh = |h: &Hold| match chan {
            Chan::Input => true,
            Chan::Shown => h.until.is_none_or(|u| now < u),
            Chan::Get => h.until.is_none_or(|u| now < u || (h.kind == Kind::Item && h.project == project && now < u + GRACE)),
        };
        let ok: Vec<&Hold> = hs.iter().filter(here).filter(|h| !h.gone && fresh(h)).collect();
        let dump = || format!("mark {} ({}) for project {project} at +{} ms; holds: {hs:?}", mark, word(mark), now - crate::world::EPOCH);
        if ok.is_empty() {
            return Err(if hs.is_empty() {
                ("unheld", format!("a mark that nothing holds: {}", dump()))
            } else if hs.iter().filter(here).any(|h| h.gone) {
                ("R1", format!("forgotten text served: {}", dump()))
            } else if !hs.iter().any(|h| here(&h)) {
                ("R2", format!("text of another project served: {}", dump()))
            } else {
                ("R4", format!("expired text served: {}", dump()))
            });
        }
        // what only an exception of a rule lets through is counted under its name
        if chan != Chan::Input && ok.iter().all(|h| h.until.is_some_and(|u| u <= self.clock.stepped_from)) {
            return Ok(Some("exception: what an accepted step back makes live again"));
        }
        if ok.iter().all(|h| h.kind != Kind::Item) && hs.iter().any(|h| h.kind == Kind::Item) {
            let item = hs.iter().find(|h| h.kind == Kind::Item).unwrap();
            let name = if item.gone && ok.iter().all(|h| h.kind == Kind::Turn) {
                "exception: forgotten words in a turn that the forget did not consume"
            } else if item.gone {
                "exception: forgotten words in a text that records nothing"
            } else if item.project != project {
                "exception: said or written after an allowed read"
            } else {
                "exception: expired item's words in a live entry"
            };
            return Ok(Some(name));
        }
        if chan == Chan::Get && ok.iter().all(|h| h.until.is_some_and(|u| now >= u)) {
            return Ok(Some("exception: memory_get of an expired item within grace"));
        }
        if other.is_some() && ok.iter().all(|h| h.project != project) {
            return Ok(Some("exception: allowed read of another project"));
        }
        Ok(None)
    }

    /// Checks a text handed to a session or sent to a backend.
    pub fn served(&mut self, project: usize, other: Option<usize>, chan: Chan, what: &str, text: &str) {
        for m in marks(text) {
            self.stats.add("checks asked");
            match self.allowed(m, project, other, chan) {
                Ok(Some(e)) => self.stats.add(e),
                Ok(None) => {}
                Err((rule, why)) => self.fail(rule, format!("{what}: {why}\n--- text ---\n{text}")),
            }
        }
    }

    pub fn chain_of(&self, id: i64) -> Option<usize> {
        self.chains.iter().position(|c| !c.purged && c.rows.iter().any(|r| r.id == id))
    }

    /// A row that a write stored: a new chain, or the next row of `on`.
    #[allow(clippy::too_many_arguments)]
    pub fn wrote(&mut self, on: Option<usize>, project: usize, id: i64, mark: usize, kind: &'static str, topic: Option<String>, user: bool, standing: bool, session: Option<usize>) -> usize {
        let now = self.clock.now;
        let on = on.filter(|&c| self.chains[c].forgot.is_none() && !self.chains[c].purged);
        let c = on.unwrap_or_else(|| {
            self.chains.push(Chain { project, rows: Vec::new(), first: now, verified: now, user, standing, topic, kind, forgot: None, root: 0, purged: false, retired: false, seen_by: BTreeSet::new(), maybe: BTreeSet::new() });
            self.chains.len() - 1
        });
        let chain = &mut self.chains[c];
        // a chain without a live row starts anew (item 8)
        if on.is_some() && !chain.live(now) {
            chain.first = now;
        }
        // a CLI write and a confirmed one renew; a plain agent rewrite of a live chain does not (item 3)
        let renews = user || standing || on.is_none() || !chain.live(now);
        if renews {
            chain.verified = now;
        }
        chain.user |= user;
        chain.standing |= standing;
        chain.retired = false;
        if let Some(s) = session {
            chain.seen_by.insert(s);
        }
        let mut expires = (!chain.standing).then(|| (chain.verified + R_DECISION).min(chain.first + ABSOLUTE));
        if !renews && let Some(head) = chain.rows.last().and_then(|r| r.expires) {
            expires = expires.map(|e| e.min(head));
        }
        chain.rows.push(Row { id, word: mark, expires });
        self.hold(mark, project, Kind::Item, expires, Some(c));
        // the entries that record an earlier row go with it (storage, Copies)
        if on.is_some() {
            let earlier: Vec<usize> = self.chains[c].rows.iter().map(|r| r.word).filter(|&w| w != mark).collect();
            for w in earlier {
                self.holds[w].retain(|h| !(h.kind == Kind::Entry && h.chain == Some(c)));
            }
        }
        c
    }

    pub fn forgot(&mut self, c: usize, root: i64) {
        let now = self.clock.now;
        let chain = &mut self.chains[c];
        let end = chain.rows.iter().map(|r| r.expires.map_or(now, |e| e.min(now))).min().unwrap_or(now) + GRACE;
        chain.forgot = Some((now, end));
        chain.root = root;
        let rows: Vec<usize> = chain.rows.iter().map(|r| r.word).collect();
        // the entries that record it are deleted, whatever words they stand in, and no restore brings them back
        for h in self.holds.iter_mut().flatten().filter(|h| h.kind == Kind::Entry && h.chain == Some(c)) {
            h.gone = true;
        }
        for w in rows {
            // the row itself is hidden until a restore
            for h in self.holds[w].iter_mut().filter(|h| h.kind == Kind::Item && h.chain == Some(c)) {
                h.gone = true;
            }
        }
    }

    pub fn restored(&mut self, c: usize) {
        self.chains[c].forgot = None;
        for w in self.chains[c].rows.iter().map(|r| r.word).collect::<Vec<_>>() {
            for h in self.holds[w].iter_mut().filter(|h| h.kind == Kind::Item && h.chain == Some(c)) {
                h.gone = false;
            }
        }
    }

    pub fn retired(&mut self, c: usize) {
        self.chains[c].retired = true;
        for w in self.chains[c].rows.iter().map(|r| r.word).collect::<Vec<_>>() {
            self.holds[w].retain(|h| !(h.kind == Kind::Entry && h.chain == Some(c)));
        }
    }

    /// The marks of forgotten or purged items that no exception lets a session of their project see.
    pub fn gone_marks(&self) -> Vec<usize> {
        (0..self.holds.len()).filter(|&m| self.holds[m].iter().any(|h| h.gone) && !self.holds[m].iter().any(|h| !h.gone)).collect()
    }
}
