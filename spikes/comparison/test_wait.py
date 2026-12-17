"""Synthetic U147 checks: decision waits are separate from the long-gap task.

Traces are invented observations. Nothing here sees a host UI, saves a decision or
changes the summarizer.
"""
import unittest

from spikes.comparison import wait

T, Q = "t1", "q1"


def ev(t, kind, **kw):
    kw.setdefault("task", T)
    if kind != "wait":
        kw.setdefault("question", Q)
    return {"t": t, "kind": kind, **kw}


def ask(t, **kw):
    return ev(t, "ask", **kw)


def answer(t, actual=True, **kw):
    return ev(t, "answer", actual=actual, **kw)


def resume(t, needed=True, ui="absent", checked=("task", "question", "needed"), **kw):
    return ev(t, "resume", needed=needed, ui=ui, checked=list(checked), **kw)


def proceed(t, used=(T, Q), **kw):
    return ev(t, "proceed", used=list(used) if used else None, **kw)


def span(start, end, verified=True, **kw):
    return {"t": end, "kind": "wait", "start": start, "end": end, "verified": verified,
            "task": kw.get("task", T), "question": kw.get("question", Q)}


def codes(trace):
    return [v["code"] for v in wait.check_waits(trace)["violations"]]


class Waits(unittest.TestCase):
    def test_live_wait_then_the_matching_actual_answer(self):
        r = wait.check_waits([ask(0), span(0, 500), answer(500), proceed(600)])
        self.assertEqual((r["status"], r["violations"], r["authority"]), ("conforms", [], "none"))
        self.assertEqual((r["elapsed_ms"], r["verified_wait_ms"], r["wait_ms"]), (600, 500, 500))
        self.assertEqual(r["questions"], {"t1/q1": "answered"})

    def test_nothing_but_an_actual_answer_is_an_answer(self):
        for kind in ("stop", "timeout", "dismiss", "cancel", "notified", "idle"):
            self.assertEqual(codes([ask(0), ev(5, kind), proceed(9)]), ["proceed_unanswered"], kind)
            self.assertEqual(codes([ask(0), ev(5, kind), proceed(9, used=None)]), ["proceed_unanswered"], kind)
        self.assertEqual(codes([ask(0), answer(5, actual=False), proceed(9)]),
                         ["surrogate_answer", "proceed_unanswered"])
        self.assertEqual(codes([ask(0), ev(1000000, "idle"), proceed(2000000)]), ["proceed_unanswered"])

    def test_live_prompt_is_not_asked_twice(self):
        self.assertEqual(codes([ask(0), ask(5)]), ["duplicate_ask"])
        self.assertEqual(codes([ask(0), resume(5, ui="live"), ask(6)]), ["duplicate_ask"])
        self.assertEqual(codes([ask(0), resume(5, ui="live"), resume(6, ui="live"), span(0, 6)]), [])

    def test_interrupted_or_unknown_request_is_asked_once_on_resume(self):
        for ui in ("absent", "unknown"):
            self.assertEqual(codes([ask(0), resume(5, ui=ui), ask(6), span(0, 6, False)]), [], ui)
            self.assertEqual(codes([ask(0), resume(5, ui=ui), ask(6), ask(7)]), ["duplicate_ask"], ui)
            self.assertEqual(codes([ask(0), resume(5, ui=ui), span(0, 6, False)]), ["missing_ask"], ui)

    def test_repeated_resume_asks_once_per_epoch_and_never_when_live(self):
        trace = [ask(0), resume(5), ask(6), resume(9), ask(10), resume(12, ui="live"), resume(14, ui="live")]
        self.assertEqual(codes(trace), [])
        self.assertEqual(codes(trace[:-1] + [ask(15)]), ["duplicate_ask"])

    def test_resume_rechecks_task_question_and_need(self):
        for missing in ("task", "question", "needed"):
            checked = tuple(c for c in ("task", "question", "needed") if c != missing)
            self.assertEqual(codes([ask(0), resume(5, checked=checked), ask(6)]), ["no_recheck"], missing)

    def test_changed_question_supersedes_and_answers_do_not_transfer(self):
        trace = [ask(0), resume(5, question="q2"), ask(6, question="q2"), answer(7)]
        r = wait.check_waits(trace)
        self.assertEqual(r["questions"], {"t1/q1": "superseded", "t1/q2": "open"})
        self.assertEqual(r["discarded"], 1)
        self.assertEqual(r["violations"], [])
        self.assertEqual(codes(trace + [proceed(8, question="q2", used=(T, Q))]), ["answer_transferred"])
        self.assertEqual(codes(trace + [proceed(8, question="q1")]), ["stale_answer"])
        other = [ask(0, task="t2"), answer(1, task="t2"), ask(2), proceed(3, used=("t2", Q))]
        self.assertEqual(codes(other), ["answer_transferred"])

    def test_no_longer_needed_drops_the_question(self):
        trace = [ask(0), resume(5, needed=False), answer(6)]
        r = wait.check_waits(trace)
        self.assertEqual((r["violations"], r["questions"], r["discarded"]), ([], {"t1/q1": "dropped"}, 1))
        self.assertEqual(codes(trace + [proceed(7)]), ["stale_answer"])
        self.assertEqual(codes(trace + [ask(7)]), ["repeat_ask"])

    def test_late_or_second_answer_is_discarded_not_used(self):
        r = wait.check_waits([ask(0), answer(1), answer(2), proceed(3)])
        self.assertEqual((r["violations"], r["discarded"]), ([], 1))
        self.assertEqual(wait.check_waits([answer(1)])["discarded"], 1)
        self.assertEqual(codes([ask(0), answer(1), ask(2)]), ["repeat_ask"])

    def test_missing_evidence_is_unknown_not_zero(self):
        r = wait.check_waits([ask(0), resume(5, needed=None, ui="unknown"), span(0, 6, False)])
        self.assertEqual(r["evidence"], ["unknown-need", "unknown-wait"])
        self.assertIsNone(r["wait_ms"])
        self.assertEqual((r["verified_wait_ms"], r["elapsed_ms"]), (0, 6))
        self.assertEqual(codes([ask(0), resume(5, needed=None, ui="unknown"), proceed(6)]), ["proceed_unanswered"])
        r = wait.check_waits([ask(0), answer(5), proceed(6)])  # no wait record at all
        self.assertEqual((r["evidence"], r["wait_ms"]), (["unknown-wait"], None))
        self.assertEqual(wait.check_waits([])["status"], "no-evidence")
        self.assertIsNone(wait.check_waits([])["wait_ms"])

    def test_independent_work_proceeds_while_dependent_work_waits(self):
        trace = [ask(0), proceed(5, question=None, used=None, task="t9"), span(0, 50), answer(50), proceed(60)]
        self.assertEqual(codes(trace), [])
        self.assertEqual(codes([ask(0), ev(5, "blocked", question=None)]), ["independent_blocked"])
        self.assertEqual(codes([ask(0), ev(5, "blocked"), span(0, 6)]), [])

    def test_elapsed_and_verified_wait_stay_separate(self):
        trace = [ask(0), span(0, 100), span(50, 200), span(300, 350), answer(400), proceed(1000)]
        r = wait.check_waits(trace)
        self.assertEqual((r["elapsed_ms"], r["verified_wait_ms"], r["wait_ms"]), (1000, 250, 250))
        unknown = wait.check_waits(trace + [{**span(10, 20, False), "t": 1000}])
        self.assertEqual((unknown["elapsed_ms"], unknown["verified_wait_ms"], unknown["wait_ms"]), (1000, 250, None))
        self.assertEqual(set(r), {"status", "authority", "violations", "evidence", "elapsed_ms",
                                  "verified_wait_ms", "wait_ms", "discarded", "questions"})

    def test_malformed_traces_are_invalid_and_never_echoed(self):
        bad = ([ask(5), ask(1)], [ask(True)], [ask(-1)], [{"t": 0, "kind": "nap", "task": T, "question": Q}],
               [{"t": 0, "kind": "ask", "task": T}], [{**ask(0), "extra": 1}], [ask(0, task="BAD ID")],
               [resume(0, ui="maybe")], [resume(0, needed="yes")], [answer(0, actual=1)],
               [span(5, 1)], [proceed(0, used=(T,))], "ask", [None], None)
        for trace in bad:
            r = wait.check_waits(trace)
            self.assertEqual(r["status"], "invalid", trace)
            self.assertNotIn("BAD ID", str(r))
            self.assertEqual(r["authority"], "none")

    def test_a_live_prompt_entered_without_earlier_trace_needs_no_duplicate_ask(self):
        self.assertEqual(codes([resume(10, ui="live")]), [])
        r = wait.check_waits([resume(200, ui="live"), span(200, 250), answer(250), proceed(300)])
        self.assertEqual((r["violations"], r["wait_ms"]), ([], 50))
        self.assertEqual(codes([resume(10, ui="live"), ask(11)]), ["duplicate_ask"])
        self.assertEqual(codes([resume(10, ui="absent")]), ["missing_ask"])

    def test_a_new_question_supersedes_even_an_answered_one_in_the_same_task(self):
        self.assertEqual(codes([ask(1), answer(2), ask(4, question="q2"), proceed(6)]), ["stale_answer"])
        r = wait.check_waits([ask(1), answer(2), ask(4, question="q2"), answer(5)])
        self.assertEqual((r["questions"], r["discarded"]), ({"t1/q1": "superseded", "t1/q2": "open"}, 1))  # late answer
        self.assertEqual(codes([ask(1), answer(2), ask(3, task="t2"), proceed(6)]), [])  # another task is unaffected

    def test_no_longer_needed_drops_the_question_even_after_the_reply(self):
        trace = [ask(0), answer(2), resume(3, needed=False)]
        self.assertEqual(wait.check_waits(trace)["questions"], {"t1/q1": "dropped"})
        self.assertEqual(codes(trace + [proceed(4)]), ["stale_answer"])
        self.assertEqual(codes(trace + [answer(4), proceed(5)]), ["stale_answer"])

    def test_unknown_need_blocks_use_until_it_is_confirmed(self):
        self.assertEqual(codes([ask(1), answer(2), resume(5, needed=None, ui="unknown"), proceed(6)]),
                         ["proceed_unverified"])
        self.assertEqual(codes([ask(1), resume(3, needed=None, ui="live"), answer(5), proceed(6)]),
                         ["proceed_unverified"])
        self.assertEqual(codes([ask(1), answer(2), resume(5, needed=None, ui="unknown"),
                                resume(6, needed=True, ui="live"), proceed(8)]), [])
        self.assertEqual(codes([ask(1), answer(2), resume(5, needed=None, ui="unknown"),
                                resume(6, needed=False, ui="live"), proceed(8)]), ["stale_answer"])

    def test_no_answer_is_applied_to_independent_work_or_another_task(self):
        self.assertEqual(codes([ask(0), answer(3), proceed(4, task="b", question=None)]), ["answer_transferred"])
        self.assertEqual(codes([ask(0), answer(3), proceed(4, question=None)]), ["answer_transferred"])
        self.assertEqual(codes([ask(0), answer(3), proceed(4, task="b", question=None, used=None)]), [])
        self.assertEqual(codes([ask(0), answer(3), proceed(4, task="new", question="other")]), ["answer_transferred"])

    def test_verified_waits_must_lie_inside_the_pending_lifetime(self):
        bad = {
            "before-open": [ask(100), span(0, 120), answer(120)],
            "never-open": [ev(0, "idle"), span(0, 8)],
            "after-close": [ask(0), answer(1), span(5, 8), proceed(9)],
            "after-drop": [ask(0), resume(1, needed=False), span(0, 4)],
            "future-end": [ask(0), {**span(1, 99), "t": 3}, answer(4)],
            "other-task": [ask(0), span(1, 2, task="t2"), answer(4)],
            "other-question": [ask(0), span(1, 2, question="q9"), answer(4)],
        }
        for name, trace in bad.items():
            r = wait.check_waits(trace)
            self.assertIn("wait_outside_open", [v["code"] for v in r["violations"]], name)
            self.assertLessEqual(r["verified_wait_ms"], r["elapsed_ms"], name)
        r = wait.check_waits(bad["before-open"])
        self.assertEqual((r["verified_wait_ms"], r["elapsed_ms"], r["wait_ms"]), (0, 20, None))
        # a record written after the answer is fine while it ends no later than the answer
        r = wait.check_waits([ask(0), answer(5), span(0, 5), proceed(6)])
        self.assertEqual((r["violations"], r["wait_ms"]), ([], 5))
        # concurrent questions of two tasks merge by union and independent work still runs
        trace = [ask(0), ask(1, task="t2"), span(0, 80), span(8, 90, task="t2"), answer(91), answer(92, task="t2")]
        self.assertEqual(wait.check_waits(trace)["wait_ms"], 90)

    def test_operator_style_scenarios_hold_across_wait_lengths(self):
        for t in (10, 299999, 3600000, 2592000000):
            live = [ask(0), ev(t // 2, "idle"), resume(t), span(0, t), answer(t), proceed(t + 1)]
            self.assertEqual(wait.check_waits(live)["wait_ms"], t)
            self.assertEqual(codes(live), [])
            self.assertEqual(codes([ask(0), ev(t, "stop"), ev(t, "notified"), proceed(t + 1)]), ["proceed_unanswered"])
            re = [ask(0), resume(t, ui="absent"), ask(t + 1), span(0, t + 2), answer(t + 2), proceed(t + 3)]
            self.assertEqual((codes(re), wait.check_waits(re)["wait_ms"]), ([], t + 2))
            self.assertEqual(codes([ask(0), resume(t, ui="live"), ask(t + 1)]), ["duplicate_ask"])
            indep = [ask(0), proceed(t, task="b", question=None, used=None), span(0, t)]
            self.assertEqual((codes(indep), wait.check_waits(indep)["wait_ms"]), ([], t))

    def test_evidence_lists_unknown_need_and_unknown_wait_separately_from_violations(self):
        r = wait.check_waits([ask(0), resume(2, needed=None, ui="unknown"), span(0, 3, False)])
        self.assertEqual((r["violations"], r["evidence"], r["wait_ms"], r["verified_wait_ms"]),
                         ([], ["unknown-need", "unknown-wait"], None, 0))


def late(start, end, t, **kw):
    return {**span(start, end, **kw), "t": t}


class PendingLifetimes(unittest.TestCase):
    """A pending interval ends once: at the answer, a newer question or the first drop, never at a later resume."""

    def test_a_later_resume_does_not_extend_an_answered_interval(self):
        self.assertEqual(codes([ask(0), answer(11), resume(50, needed=False), late(14, 39, 51)]), ["wait_outside_open"])
        self.assertEqual(codes([ask(0), answer(20), resume(32, needed=False), resume(60, needed=False),
                                late(20, 31, 64)]), ["wait_outside_open"])
        r = wait.check_waits([ask(0), answer(11), resume(50, needed=False), late(0, 11, 51)])  # reported later, valid
        self.assertEqual((r["violations"], r["verified_wait_ms"]), ([], 11))

    def test_a_question_never_pending_has_no_wait(self):
        self.assertEqual(codes([resume(10, needed=False), late(10, 10, 12)]), ["wait_outside_open"])
        self.assertEqual(codes([resume(10, needed=False), late(0, 10, 12)]), ["wait_outside_open"])
        trace = [ask(0), answer(20), resume(32, needed=False), late(0, 20, 33), proceed(40, question=None, used=None)]
        self.assertEqual(codes(trace), [])  # independent work after the resolved question is fine

    def test_unknown_need_does_not_authorize_an_ask_or_a_use(self):
        self.assertEqual(codes([ask(0), resume(11, ui="unknown", needed=None), ask(12)]), ["ask_unverified"])
        self.assertEqual(codes([resume(11, ui="unknown", needed=None), ask(12)]), ["ask_unverified"])
        self.assertEqual(codes([ask(1), answer(2), resume(3, ui="unknown", needed=None), proceed(8)]),
                         ["proceed_unverified"])
        confirmed = [ask(0), resume(1, ui="live", needed=None), resume(3, ui="absent"), ask(4), answer(8), proceed(9)]
        self.assertEqual(codes(confirmed), [])  # a confirmed need allows the one ask

    def test_a_stale_resume_does_not_replace_a_newer_question(self):
        q2 = {"question": "q2"}
        for resumed in (resume(5, needed=False), resume(5), resume(5, needed=None, ui="unknown")):
            trace = [ask(0), ask(3, **q2), resumed, answer(6, **q2), proceed(7, used=(T, "q2"), **q2)]
            r = wait.check_waits(trace)
            self.assertEqual((r["status"], r["violations"]), ("conforms", []), resumed)
            self.assertEqual(r["questions"], {"t1/q1": "superseded", "t1/q2": "answered"})
        # the newer answer survives an old question's later drop, and the old answer is still discarded
        trace = [ask(0), ask(3, **q2), answer(4, **q2), resume(5, needed=False), proceed(6, used=(T, "q2"), **q2)]
        self.assertEqual(codes(trace), [])
        self.assertEqual(codes([ask(0), ask(3, **q2), resume(5), proceed(6)]), ["stale_answer"])
        self.assertEqual(wait.check_waits([ask(0), ask(3, **q2), answer(4), answer(5, **q2)])["discarded"], 1)

    def test_an_independent_question_of_another_task_stays_intact(self):
        other = {"task": "t2"}
        trace = [ask(0), ask(1, **other), resume(3, needed=False), answer(4, **other),
                 proceed(5, used=("t2", Q), **other), proceed(6, question=None, used=None)]
        r = wait.check_waits(trace)
        self.assertEqual((r["violations"], r["questions"]), ([], {"t1/q1": "dropped", "t2/q1": "answered"}))


if __name__ == "__main__":
    unittest.main()
