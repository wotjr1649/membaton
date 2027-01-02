//! Sequences for what the random seeds do not reach in the time, and the shortest sequences of defects.
use crate::events::{Ev, Say};

/// Name, whether it runs with git, events.
pub fn all() -> Vec<(&'static str, bool, Vec<Ev>)> {
    use Ev::*;
    let turn = |s| [Prompt(s, 0), Stop(s, true)];
    let two_turns = [vec![Start(0, 0)], turn(0).to_vec(), turn(0).to_vec(), vec![Later(0, 10)]].concat();
    vec![
        ("git", true, [vec![Start(0, 0), Start(1, 0), Upsert(0, 0, 0)], turn(0).to_vec(), vec![Move(0), Later(0, 10), Summ(Say::Write, 0, vec![])]].concat()),
        ("restore after the grace", false, vec![Start(0, 0), Upsert(0, 0, 0), Forget(0, 0), Later(2, 9), Restore(0)]),
        ("purge with a turn open", false, vec![Start(0, 0), Upsert(0, 0, 0), Prompt(0, 0), Purge(0, 0)]),
        // beta is typed in a session of alpha: first with one beta holding an item and closed, then with both holding one
        // from a Codex session: Claude's is read for a typed name only with its host process recorded
        (
            "typed names",
            false,
            vec![Start(1, 0), Start(2, 0), Start(3, 0), Upsert(1, 0, 0), Upsert(2, 0, 0), Prompt(1, 1), ReadOther(1), Close(2, true), ReadOther(1), Close(2, false), Upsert(3, 0, 0), ReadOther(1), Prompt(1, 2), ReadOther(1)],
        ),
        ("unit split by a move of work", false, [two_turns.clone(), vec![Summ(Say::Malformed, 0, vec![]), Prompt(0, 0), Edit(0, 4, 0), Summ(Say::Write, 0, vec![])]].concat()),
        ("a move to a new work with the turn open", false, vec![Start(0, 0), Edit(0, 0, 0), Prompt(0, 0), Edit(0, 4, 0), Stop(0, true)]),
        ("unit split by a move of work in the call", false, [two_turns.clone(), vec![Edit(0, 0, 0), Summ(Say::Malformed, 2, vec![Edit(0, 4, 0)])]].concat()),
        // a start's block that its host did not get is sent again at the next prompt
        ("block after a forget", false, vec![Start(1, 0), Upsert(1, 0, 0), Upsert(1, 0, 0), Start(0, 0), Prompt(0, 0), Check(0, false), Stop(0, true), Forget(1, 0), Prompt(0, 0)]),
        ("block after an expiry", false, vec![Start(1, 0), Upsert(1, 0, 0), Later(3, 1), Upsert(1, 0, 0), Start(0, 0), Prompt(0, 0), Check(0, false), Stop(0, true), Later(3, 0), Prompt(0, 0)]),
        (
            "edges of items",
            false,
            vec![Start(0, 0), Upsert(0, 0, 0), Later(2, 1), Upsert(0, 0, 0), Later(2, 1), Upsert(0, 0, 0), Edge(0, -1), Recall(0, 0), Edge(0, 0), Recall(0, 0), Edge(0, 1), Recall(0, 0), Edge(1, 0), Get(0, 0)],
        ),
        // the provider's limit keeps the turns, and a lifted guard lets them go
        ("a limit set and lifted", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Limit, 0, vec![]), Summ(Say::Write, 0, vec![]), Backends(true), Summ(Say::Write, 0, vec![])]),
        // a session of the same worktree starts 1 ms after the 24 hours of another's turn
        ("edge of the recent turns", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Edge(3, -1), Start(1, 0), Edge(3, 0), Start(1, 3), Edge(3, 1), Start(1, 3)]),
        // to the millisecond on both sides of the other edges
        ("edges of a restore", false, vec![Start(0, 0), Upsert(0, 0, 0), Forget(0, 0), Edge(2, -1), Edge(2, 0), Edge(2, 1), Restore(0)]),
        ("edges of a grace", false, vec![Start(0, 0), Upsert(0, 0, 0), Edge(1, -1), Get(0, 0), Edge(1, 0), Get(0, 0), Edge(1, 1), Get(0, 0)]),
        (
            "edges of retention",
            false,
            vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Backends(false), Later(2, 19), Prune, Later(2, 3), Prune, Later(1, 19), Later(1, 19), Backends(false), Later(2, 2), Prune, Later(1, 19), Edge(4, -1), Tick, Edge(4, 0), Backends(false), Tick, Edge(4, 1), Backends(false), Tick],
        ),
        ("an answer after the stop", false, vec![Start(0, 0), Prompt(0, 0), AnswerAfterStop(0)]),
        ("prune of an ended work", false, vec![Start(0, 0), Start(2, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Prompt(2, 0), Stop(2, true), Backends(false), Later(0, 10), HandoffEnd(0), Later(2, 7), Prune, Later(1, 19), Later(1, 19), Prune]),
        // the words of a Codex session's transcript bind its quote
        ("retire", false, vec![Start(1, 0), Upsert(1, 0, 0), Retire(1, 0)]),
        ("purge while another program reads", false, vec![Start(0, 0), Upsert(0, 0, 0), PurgeBusy(0, 0)]),
        ("the same words after the tombstone", false, vec![Start(1, 0), Upsert(1, 0, 0), Forget(1, 0), Upsert(1, 2, 0), Later(2, 7), Later(1, 0), Upsert(1, 2, 0)]),
        ("live again after a step back", false, vec![Start(0, 0), Upsert(0, 0, 0), Edge(0, 1), Later(1, 0), Back(true, 0), Later(1, 0), Recall(0, 0)]),
        ("a host that ends", false, vec![Start(0, 0), Host(0), Prompt(0, 0), HostEnds(0), Later(0, 10), Summ(Say::Write, 0, vec![]), Prompt(0, 0)]),
        ("a typed name in a Claude session", false, vec![Start(0, 0), Host(0), Start(2, 0), Upsert(2, 0, 0), Prompt(0, 1), ReadOther(0)]),
        ("forgotten words in an entry that records nothing", false, vec![Start(0, 0), Upsert(0, 0, 0), Edit(0, 3, 0), Forget(0, 0), Start(1, 0), ListAll(0)]),
        ("forgotten words in a later turn", false, vec![Start(0, 0), Upsert(0, 0, 0), CliForget(0, 0), Prompt(0, 3), Stop(0, true), Start(1, 0)]),
        // an entry written on day 80 that says an item's title still stands when the item is gone on day 90
        ("an expired item's words in a live entry", false, vec![Start(0, 0), Upsert(0, 0, 0), Later(3, 1), Later(2, 19), Edit(0, 2, 0), Later(2, 11), Start(1, 0)]),
        // a check that stands in three days later closes the turn at its last activity, so that its words are no recent turn then
        // the host writes days into the turn, and the stand-in comes days after that: the close keeps the time of the record
        (
            "a stand-in close days later",
            false,
            vec![Start(0, 0), Prompt(0, 0), Later(2, 9), Write(0), Later(2, 2), Summ(Say::Fail, 0, vec![]), Start(1, 0), Backends(false), Later(2, 19), Prune, Later(1, 19), Later(1, 19), Prune],
        ),
        // retention counts from the close, not from the capture days before it
        ("retention from a late close", false, vec![Start(0, 0), Prompt(0, 0), Later(2, 9), Stop(0, true), Backends(false), Later(2, 19), Prune, Later(1, 19), Later(1, 19), Prune]),
        ("the turns of a session that read another project", false, vec![Start(0, 0), Host(0), Start(2, 0), Upsert(2, 0, 0), Prompt(0, 1), ReadOther(0), Prompt(0, 4), Stop(0, true), Forget(2, 0), Later(0, 10), Summ(Say::Write, 0, vec![])]),
        (
            "an expired item of another project",
            false,
            vec![Start(2, 0), Upsert(2, 0, 0), Later(2, 19), Later(2, 19), Upsert(2, 0, 0), Edge(0, 1), Start(0, 0), Host(0), Prompt(0, 1), ReadOther(0)],
        ),
        // what the seeds rarely reach: a forgotten text once more, and in what records or copies it
        ("the same words without a topic", false, vec![Start(0, 0), Upsert(0, 0, 1), Forget(0, 0), Upsert(0, 2, 0), Recall(0, 0)]),
        ("an entry that records a forgotten item", false, vec![Start(1, 0), Upsert(1, 0, 1), Edit(1, 1, 1), Forget(1, 0), Start(0, 0)]),
        ("a purge clears entries of other words", false, vec![Start(0, 0), Upsert(0, 0, 0), Edit(0, 0, 0), Edit(0, 1, 1), Purge(0, 0), Start(1, 0)]),
        ("a document that copies a purged item", false, vec![Start(0, 0), Upsert(0, 0, 0), Edit(0, 3, 1), Purge(0, 0), Start(1, 0)]),
        ("a Stop handled before its prompt is captured", false, vec![Start(0, 0), StopFirst(0)]),
        ("a forgotten item restored at once and listed", false, vec![Start(0, 0), Upsert(0, 0, 0), Forget(0, 0), ListAll(0), Restore(0), Recall(0, 0)]),
        ("words of another project in an entry", false, vec![Start(0, 0), Host(0), Start(2, 0), Upsert(2, 0, 0), Prompt(0, 1), ReadOther(0), Edit(0, 3, 0)]),
        // the Stop of the turn comes again with another answer while the summary of the first one is out
        ("an answer that changes in the call", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Write, 3, vec![LateAnswer(0)]), Later(0, 10), Summ(Say::Write, 0, vec![])]),
        // a summary says that the work is done: it ends with that outcome, a prompt brings it back, and it ends once more
        ("a work its summary ends and a prompt brings back", false, vec![Start(0, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Done, 0, vec![]), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Skip, 0, vec![])]),
        ("prune of a work its summary ended", false, vec![Start(0, 0), Edit(0, 0, 3), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Done, 0, vec![]), Backends(false), Later(2, 7), Prune, Later(1, 19), Later(1, 19), Prune]),
        ("an end that a turn holds up", false, vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Prompt(1, 0), Later(0, 10), Summ(Say::Done, 0, vec![]), Off(1), Summ(Say::Skip, 0, vec![])]),
        // the other session counts as ended, by its process or by hours of silence, so its open turn holds nothing up. A stand-in
        // closes it later and keeps the time of its last activity: after the end's position, or before it
        (
            "a turn closed after the end of its work",
            false,
            vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Later(0, 1), Prompt(1, 0), Later(0, 10), HostEnds(1), Summ(Say::Done, 0, vec![]), Later(1, 1), Summ(Say::Fail, 0, vec![]), Backends(false), Later(2, 7), Prune, Later(1, 19), Later(1, 19), Prune],
        ),
        (
            "a turn that a stand-in closes before the end of its work",
            false,
            vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(0, 0), Later(0, 0), Prompt(1, 0), Host(1), Later(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Done, 3, vec![HostEnds(1)]), Later(0, 10), Summ(Say::Fail, 0, vec![]), Backends(false), Later(2, 7), Prune, Later(1, 19), Later(1, 19), Prune],
        ),
        // who holds the end up: a host that ended and went on, a recorded host that lives in silence, and a turn that waits
        // of a session that counts as ended
        ("a host that goes on holds an end up", false, vec![Start(0, 0), Start(1, 0), Host(1), HostEnds(1), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Prompt(1, 0), Later(0, 10), Summ(Say::Done, 0, vec![])]),
        ("a silent host that lives holds an end up", false, vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Prompt(1, 0), Host(1), Later(1, 1), Summ(Say::Done, 0, vec![])]),
        (
            "a waiting turn of an ended session holds an end up",
            false,
            vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(1, 0), Stop(1, true), Later(0, 5), Summ(Say::Fail, 0, vec![]), Later(0, 5), Summ(Say::Fail, 0, vec![]), Prompt(1, 0), Host(1), Prompt(0, 0), Stop(0, true), Later(0, 5), Summ(Say::Done, 3, vec![HostEnds(1)])],
        ),
        // the drain ends the recorded host, and then its open turn holds the end up no more
        ("the drain ends a host that holds an end up", false, vec![Start(1, 2), Edit(1, 0, 0), Prompt(1, 0), Later(1, 1), Summ(Say::Done, 0, vec![]), Host(1), Prompt(1, 1)]),
        // an older turn said done after a newer one: the mark is the later call's, at the older turn's position
        ("two summaries that say done", false, vec![Start(0, 0), Start(1, 0), Edit(0, 0, 0), Prompt(1, 0), Stop(1, true), Later(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Done, 0, vec![]), Backends(false), Later(2, 7), Prune, Later(1, 19), Later(1, 19), Prune]),
        // a check that stands in past retention closes an open turn at its last activity and drops it in the same look
        ("an open turn that a stand-in closes past retention", false, vec![Start(2, 0), Prompt(0, 4), Inside(1), Later(3, 27), Edit(2, 0, 42), Edge(5, 0)]),
        // an open turn captured long ago whose host lives: no check stands in for it, and retention does not count from the capture
        ("an open turn captured long ago stays", false, vec![Start(0, 0), Start(1, 0), Host(0), Prompt(0, 0), Prompt(1, 0), Stop(1, true), Backends(false), Later(2, 19), Prune, Later(2, 19), Prune, Later(1, 19), Recall(1, 0), Later(1, 19), Recall(1, 0), Summ(Say::Fail, 0, vec![])]),
        // the turn's work came to it after its capture, and a check that sees both at once closes it no earlier than that
        ("a turn moved long after its capture and dropped", false, vec![Move(1), Inside(2), Edit(1, 4, 132)]),
        // a turn that got its work after its capture is closed no earlier than that, and its age counts from there
        ("a turn whose work came later ages from then", false, vec![Prompt(0, 0), Later(1, 19), Edit(0, 0, 0), Summ(Say::Fail, 0, vec![]), Later(2, 19), Prune, Later(2, 7), Prune, Later(1, 19), Later(1, 19), Tick]),
        ("a summary that gives old turns a work and drops them", false, vec![Start(1, 0), Prompt(3, 2), CliWrite(2, 6), Edge(1, -1), Summ(Say::Malformed, 1, vec![]), Prune, Inside(2), Overtaken(3), Edit(1, 0, 0), Summ(Say::Done, 0, vec![])]),
        // a session that got a document entry recording an item has been given that item, and a forget of it takes its waiting turns
        ("a forget of an item that a document entry recorded", false, vec![Start(0, 0), Start(1, 0), Start(2, 0), Start(3, 0), Kill(0), Upsert(0, 0, 227), Stop(3, true), Edit(2, 0, 0), Prompt(2, 0), Stop(2, true), Summ(Say::Done, 2, vec![Edit(0, 1, 136), CliForget(3, 163)]), Prompt(1, 0), Stop(1, true), Later(0, 10), Summ(Say::Malformed, 1, vec![CliForget(1, 45), HandoffEnd(1)])]),
        // the session's agent began the work of its turns after the last one summarized: they stay where they are
        ("a new work beside one the session began itself", false, vec![Prompt(3, 0), Stop(3, true), Edit(3, 0, 168), Prompt(3, 3), Summ(Say::NewWork, 4, vec![Recall(3, 103)])]),
        // the same answer beside a work that the session did not begin after those turns takes its open turn along
        ("a new work takes the open turn along", false, vec![Prompt(3, 0), Stop(3, true), Edit(3, 0, 168), Prompt(3, 3), Stop(3, true), Prompt(3, 3), Summ(Say::NewWork, 4, vec![])]),
        // under the pause a Stop closes nothing, so the turn's age counts from the Stop that closes it later
        ("a turn that a paused Stop leaves open", false, vec![Start(0, 0), Start(1, 0), Prompt(0, 0), Backends(false), Stop(0, false), Backends(true), Later(1, 19), Prompt(0, 0), Later(1, 4), Summ(Say::Fail, 0, vec![]), Start(2, 0), Later(1, 19), Start(3, 0)]),
        // a step back of the clock that the rule accepts inside a call: what the call gives is judged at the time it was accepted
        ("a step back accepted inside a handoff edit", false, vec![Start(0, 0), Inside(0), Prompt(1, 5), Stop(1, true), Edge(0, 1), Later(1, 0), Back(true, 166), Edit(0, 0, 156)]),
        ("a step back accepted inside an edit after a summary", true, vec![Prompt(3, 0), Stop(3, true), Inside(0), Summ(Say::NewWork, 0, vec![Off(1)]), Edge(0, 1), Later(1, 0), Back(true, 229), Edit(3, 4, 135)]),
        // and there a turn that is a day old even at the accepted time is not given
        ("an old turn and a step back accepted inside a handoff edit", false, vec![Start(0, 0), Prompt(1, 5), Stop(1, true), Later(2, 9), Back(true, 166), Inside(0), Edit(0, 0, 156)]),
        ("a work moved and pruned after its grace", false, vec![CliWrite(1, 86), Move(0), Edge(0, 1), Prune, Later(1, 79), Later(1, 79)]),
        // one check holds two events of a kind: each takes its own turns, and none of the other's
        ("memory off in two sessions during one call", false, vec![KillInHook(1), Prompt(0, 0), Prompt(3, 2), Stop(3, true), AnswerAfterStop(0), Summ(Say::NewWork, 0, vec![Off(0), Off(1)])]),
        ("two purges during one call", false, vec![Start(2, 0), Upsert(2, 0, 23), Get(1, 30), CliWrite(0, 170), Summ(Say::Write, 3, vec![CliWrite(0, 137), ClearWork(3, 43)]), Back(false, 56), Prompt(0, 4), Stop(0, true), Inside(1), Summ(Say::Done, 4, vec![Purge(0, 231), Purge(2, 190)])]),
        // the check dropped what was old when it looked, and the clock moved on while its call was out
        ("the clock moves after a check has dropped a turn", false, vec![Start(1, 0), Edit(1, 0, 230), Move(0), Edge(0, 1), Later(1, 0), Prompt(1, 3), Stop(1, true), Edge(3, 0), Summ(Say::Done, 2, vec![Edge(4, 1), Off(1)])]),
        // a turn closed after a purge or a clear in the same call stays
        ("a turn closed after a purge in one call", false, vec![CliWrite(0, 1), Prompt(1, 0), Stop(1, true), Prompt(0, 0), Later(0, 10), Summ(Say::Write, 2, vec![Purge(0, 0), Stop(0, true)])]),
        ("a turn closed after a clear of one work in one call", false, vec![Edit(0, 4, 0), Prompt(1, 0), Stop(1, true), Prompt(0, 0), Later(0, 10), Summ(Say::Write, 2, vec![ClearWork(0, 0), Stop(0, true)])]),
        // a session that a line of another work told of an item has been given it
        // (twenty newer items, so that the start's list of titles does not name it too, and no work that counts, so that the start lists them)
        ("a forget of an item that a line of another work told", false, [vec![Start(0, 0), CliWrite(0, 0), Edit(0, 1, 0), Edit(0, 4, 0), Edit(0, 4, 0), ClearWork(0, 2)], vec![CliWrite(0, 2); 20], vec![Start(1, 0), Prompt(1, 0), Stop(1, true), CliForget(0, 0)]].concat()),
        ("a forget beside the waiting turn of a session that was not given the item", false, vec![Prompt(0, 0), Stop(0, true), CliWrite(0, 0), CliForget(0, 0)]),
        // two turns with the same words: one that goes, or closes, takes nothing of the other's
        ("two turns with the same words", false, vec![Start(1, 0), Upsert(1, 0, 97), Prompt(0, 5), CliForget(0, 169), Prompt(1, 3), Stop(1, true), Prompt(0, 3), Summ(Say::Done, 3, vec![Later(0, 39), Stop(1, true)])]),
        ("a purge beside another project's waiting turn", false, vec![CliWrite(0, 1), Prompt(2, 0), Stop(2, true), Prompt(0, 0), Stop(0, true), Purge(0, 0)]),
        // the end comes before the late Stop that brings the host back, in one check
        ("an end before a hook inside the call brings the host back", false, vec![Start(2, 0), Edit(2, 0, 0), Prompt(2, 0), Stop(2, true), Summ(Say::Done, 0, vec![]), StopFirst(0), Prompt(2, 3), HostEnds(2), Summ(Say::Stale, 0, vec![Start(0, 0), LateAnswer(2)])]),
        ("a retry unit made before an interrupt", false, vec![StopFirst(2), Edit(2, 0, 247), Summ(Say::Malformed, 3, vec![CliWrite(0, 10)]), Prompt(2, 5), Later(0, 10), Summ(Say::Done, 0, vec![])]),
        // two turns that say one item's title: a call takes the one and not the other
        ("one item's title in two turns", false, vec![CliWrite(2, 74), Prompt(2, 3), Stop(2, true), Later(0, 10), Summ(Say::Malformed, 0, vec![Recall(3, 22), ClearWork(3, 190)]), Prompt(2, 3)]),
        // the turn that closes while the call is out is of no group of it
        ("an interrupt that closes while a call is out", false, vec![Edit(0, 4, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Done, 0, vec![Prompt(0, 5), Prompt(0, 0)])]),
        ("an interrupt under a living host", false, vec![Host(0), Prompt(0, 5), Later(0, 10), Summ(Say::Done, 0, vec![])]),
        // nothing is pruned while a step of the clock is pending, nor in the day after it was accepted
        ("a prune inside the hold after a step", false, vec![Start(0, 0), Start(2, 0), Edit(0, 0, 0), Prompt(0, 0), Stop(0, true), Backends(false), Later(0, 10), HandoffEnd(0), Later(2, 7), Tick, Prune, Tick]),
        // what seeds of the long runs showed: what the ledger read of the log, of a group's position, and of a host that ended
        ("a summary log number taken again after a prune of the log", false, vec![Prompt(3, 4), Stop(3, true), Summ(Say::Done, 0, vec![]), Edge(0, 1), Prune, Prompt(0, 4), Later(2, 240), Tick, Summ(Say::Done, 2, vec![Forget(0, 50), More(3)])]),
        ("a summary in the drain after old log rows went", false, vec![Prompt(0, 0), Prompt(2, 0), Later(1, 1), Summ(Say::Done, 0, vec![]), Edge(0, 1), Later(1, 0), Prompt(1, 5), Stop(1, true), Edge(3, 0), Tick]),
        ("the last turn of a group holds no words", false, vec![StopFirst(2), Summ(Say::Done, 2, vec![Later(0, 12), Purge(0, 94)]), StopFirst(2), Prompt(2, 5), Later(1, 1), Summ(Say::Done, 0, vec![])]),
        ("a stand-in in the drain after an ack", false, vec![Host(2), Edit(2, 4, 249), Prompt(3, 3), Prompt(1, 0), Stop(1, true), Defer(0), Summ(Say::Setup, 0, vec![Clear(2)]), Upsert(3, 0, 187), Overtaken(2), Edge(1, 0), Ack(2)]),
        ("a Stop that sends no hook after a host ended", false, vec![Prompt(3, 0), Edit(3, 0, 0), Prompt(3, 0), Stop(3, true), ReadOther(0), Prompt(3, 1), HostEnds(3), Stop(3, false), Summ(Say::Done, 4, vec![HandoffEnd(2)]), Summ(Say::Setup, 2, vec![])]),
        ("a summary logged under the number of a row that a prune took", false, vec![CliWrite(3, 4), Prompt(0, 4), Edge(1, 0), Summ(Say::OtherWork, 3, vec![Later(3, 248)]), Prune, Edge(5, 0), Tick, Prompt(1, 2)]),
        ("another group whose last turn holds no words", false, vec![StopFirst(0), Recall(2, 63), Prompt(2, 5), Summ(Say::NewWork, 2, vec![Prompt(3, 2), ClearWork(0, 151)]), Later(2, 123), Summ(Say::Limit, 0, vec![Prompt(0, 3), Recall(3, 159)]), Prompt(0, 5), Later(1, 1), Summ(Say::Done, 0, vec![])]),
        ("a clear of one work", false, vec![Start(0, 0), Start(1, 0), Edit(0, 4, 0), Edit(1, 4, 0), Prompt(0, 0), Stop(0, true), Prompt(1, 0), Stop(1, true), ClearWork(0, 0)]),
        // another project holds an item, and this session's user never typed its name
        ("a project whose name was never typed", false, vec![Start(3, 0), CliWrite(1, 89), ReadOther(3)]),
        ("a Stop under the pause", false, vec![Start(0, 0), Prompt(0, 0), Backends(false), Stop(0, true)]),
        ("a prompt overtaken", false, vec![Start(0, 0), Prompt(0, 0), Overtaken(0), Stop(0, true)]),
        ("a retry unit and a newer turn", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Malformed, 0, vec![]), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Malformed, 0, vec![])]),
        ("a retry unit whose answer changes", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Malformed, 0, vec![]), LateAnswer(0), Later(0, 10), Summ(Say::Malformed, 0, vec![])]),
        // to the very millisecond of each expiry, with everything that reads it. Every kind of item, written at one time
        (
            "the expiry of items",
            false,
            vec![Start(0, 0), Start(1, 0), Upsert(1, 0, 0), Upsert(1, 0, 1), Upsert(1, 0, 2), Upsert(1, 0, 3), Edge(0, 0), Prompt(0, 0), Recall(0, 0), Recall(0, 1), Get(0, 0), Get(0, 1), Get(0, 2), Get(0, 3), Start(1, 0)],
        ),
        ("the expiry of an entry", false, vec![Start(0, 0), Edit(0, 0, 0), Later(2, 9), Edit(0, 0, 1), Edge(0, 0), Start(1, 0), Edit(0, 0, 2), Prompt(0, 0)]),
        ("the expiry of a goal", false, vec![Start(0, 0), Edit(0, 4, 0), Later(2, 9), Edit(0, 0, 1), Edge(0, 0), Start(1, 0), Edit(0, 0, 2), Prompt(0, 0)]),
        ("the expiry of a document", false, vec![Start(0, 0), Edit(0, 4, 0), Edge(0, 0), Start(1, 0), Prompt(0, 0), Edit(0, 0, 1)]),
        // the line on a work that is not the session's own, whose goal is gone and whose newer entry is not
        ("the expiry of another work's goal", false, vec![Start(0, 0), Edit(0, 4, 0), Later(2, 9), Edit(0, 0, 1), Start(1, 0), Edit(1, 4, 0), Edge(0, 0), Start(1, 1), Start(3, 0), Prompt(1, 0)]),
        (
            "the expiry of another project's item",
            false,
            vec![Start(2, 0), Upsert(2, 0, 0), Later(2, 9), Upsert(2, 0, 1), Start(0, 0), Host(0), Prompt(0, 1), Edge(0, 0), ReadOther(0), Start(0, 0)],
        ),
        // the high-water mark has passed the expiry, and the host's clock steps back a few hours, or days
        ("a small step back after an expiry", false, vec![Start(0, 0), Upsert(0, 0, 0), Edge(0, -1), Later(1, 0), Recall(0, 0), Back(false, 2), Recall(0, 0), Start(1, 0)]),
        ("a large step back after an expiry", false, vec![Start(0, 0), Upsert(0, 0, 0), Edge(0, 1), Later(1, 0), Recall(0, 0), Back(true, 0), Recall(0, 0), Start(1, 0)]),
        ("an expired goal", false, vec![Start(0, 0), Edit(0, 4, 0), Later(2, 19), Prune, Edit(0, 0, 0), Later(2, 8), Prune, Later(1, 11), Edge(0, 1), Start(0, 1)]),
        // a standing preference, whose words no turn holds, says them nowhere after a purge
        ("a standing preference purged", false, vec![Start(1, 0), Upsert(1, 3, 0), Purge(0, 0), Start(1, 3)]),
        ("an ended work restored", false, vec![Start(0, 0), Edit(0, 0, 0), HandoffEnd(0), HandoffRestore(0)]),
        ("edges of the jump rule", false, vec![Start(0, 0), Edge(5, -1), Edge(5, 0), Edge(5, 1)]),
        // a skipped turn, and one that holds nothing a summary could take
        ("skip and nothing to take", false, vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Later(0, 10), Summ(Say::Skip, 0, vec![]), Prompt(0, 5), Stop(0, false), Later(0, 10), Summ(Say::Write, 0, vec![])]),
        ("a work that moves in a malformed call", false, [two_turns.clone(), vec![Summ(Say::Malformed, 2, vec![Edit(0, 0, 0)]), Summ(Say::Malformed, 0, vec![])]].concat()),
        // the item that the check call asks about is forgotten between the answer and that call
        ("a forget before the check call", false, vec![Start(0, 0), Upsert(0, 0, 0), Prompt(0, 3), Stop(0, true), Later(0, 10), Summ(Say::Correct, 3, vec![CliForget(0, 0)])]),
        // turns that wait under the pause are kept up to their retention, to the millisecond
        // turns that wait under the pause are kept up to their retention: the clock goes there with each jump accepted and the
        // hold of deletions passed, so that the look of the summarizer does drop
        (
            "a waiting turn short of its retention",
            false,
            vec![Start(0, 0), Prompt(0, 0), Stop(0, true), Backends(false), Later(2, 19), Prune, Later(2, 3), Prune, Later(1, 19), Later(1, 19), Backends(false), Later(2, 2), Prune, Later(1, 19), Later(1, 19), Backends(false), Tick],
        ),
        // a prompt three days ahead of the clock, never accepted: the next prompt closes it at its own time, and a day after that its
        // words are no recent turn (M3)
        ("a turn closed after the clock went back", false, vec![Start(0, 0), Later(2, 2), Prompt(0, 0), Back(true, 1), Prompt(0, 0), Edge(3, 1), Start(1, 0)]),
        ("edge of a restore", false, vec![Start(0, 0), Upsert(0, 0, 0), Forget(0, 0), Edge(2, 0), Restore(0)]),
        ("clock inside a call", false, vec![Start(0, 0), Upsert(0, 0, 0), Inside(1), Recall(0, 0), Inside(2), Upsert(0, 0, 1), Inside(0), Edit(0, 0, 0)]),
        (
            "one folder, two projects",
            true,
            [
                vec![Folder(0, 4), Start(0, 0), Upsert(0, 0, 0), Edit(0, 0, 0)],
                turn(0).to_vec(),
                vec![Grow, Folder(1, 4), Start(1, 0), Recall(1, 0), Upsert(1, 0, 1), Edit(1, 0, 0)],
                turn(1).to_vec(),
                vec![Later(0, 10), Summ(Say::Write, 0, vec![]), Prompt(0, 0), Recall(0, 0), Start(0, 3), Start(1, 3)],
            ]
            .concat(),
        ),
    ]
}
