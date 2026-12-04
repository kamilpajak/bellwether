"""The replay's loops on hand-computed runs. Offline: `python3 -m unittest discover -s probes/per_host_replay`.

No gate runs this file: `cargo test` compiles no Python (probes/README.md).
"""

from __future__ import annotations

import datetime as dt
import json
import unittest

import export
import probe

A = "a.example.test"
B = "b.example.test"
T0 = dt.datetime(2026, 12, 2, 15, 30, tzinfo=dt.timezone.utc)
PERIOD_S = 1800
DEADLINE_S = 30
SERVICE_UNAVAILABLE = 503
OK = 200


def at(seconds: float) -> str:
    return (T0 + dt.timedelta(seconds=seconds)).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def req(host: str, name: str, dur: float = 0.0, **how) -> probe.Req:
    return probe.Req(url=f"https://{host}/{name}", lane=host, host=host, pre=0.0, dur=dur, post=0.0, **how)


def run_of(lanes: dict[str, list[probe.Req]], deadline: float, timeout_doubles: bool = False) -> probe.Run:
    return probe.Run("run", 0.0, 0.0, deadline, list(lanes.items()), timeout_doubles, {})


def asked(out: probe.Outcome) -> list[tuple[str, float]]:
    return [(a.req.url.rsplit("/", 1)[1], a.requested) for a in out.asked]


def deferred(out: probe.Outcome) -> list[tuple[str, str]]:
    return [(r.url.rsplit("/", 1)[1], reason) for r, reason in out.deferred]


def slowed_and_free() -> probe.Run:
    """A answers three slow-downs, so its interval is 14, 28 then 56 s; B has eight requests."""
    lanes = {
        A: [
            req(A, "a1", slow_down=True),
            req(A, "a2", slow_down=True),
            req(A, "a3", slow_down=True),
            req(A, "a4"),
        ],
        B: [req(B, f"b{n}") for n in range(1, 9)],
    }
    return run_of(lanes, deadline=60.0)


class Loops(unittest.TestCase):
    def test_the_blocking_loop_sleeps_the_slowed_host_s_wait_and_the_free_host_runs_out_of_time(
        self,
    ):
        run = slowed_and_free()

        out = probe.simulate("blocking", run, run.lanes, "run", {})

        self.assertEqual(
            asked(out),
            [
                ("a1", 0),
                ("b1", 0),
                ("a2", 14),
                ("b2", 14),
                ("a3", 42),
                ("b3", 42),
                ("b4", 49),
                ("b5", 56),
            ],
        )
        self.assertEqual(
            deferred(out),
            [
                ("a4", "host_held"),
                ("b6", "run_deadline"),
                ("b7", "run_deadline"),
                ("b8", "run_deadline"),
            ],
        )

    def test_the_nonblocking_loop_asks_the_free_host_while_the_slowed_one_waits(self):
        run = slowed_and_free()

        out = probe.simulate("nonblocking", run, run.lanes, "run", {})

        self.assertEqual(
            asked(out),
            [
                ("a1", 0),
                ("b1", 0),
                ("b2", 7),
                ("a2", 14),
                ("b3", 14),
                ("b4", 21),
                ("b5", 28),
                ("b6", 35),
                ("a3", 42),
                ("b7", 42),
                ("b8", 49),
            ],
        )
        self.assertEqual(deferred(out), [("a4", "host_held")])
        self.assertEqual(out.slept, 49.0)

    def test_a_lane_s_wait_runs_from_the_first_closed_look_to_its_reservation(self):
        run = slowed_and_free()

        out = probe.simulate("nonblocking", run, run.lanes, "run", {})

        # a2 from 0 to 14, a3 from 14 to 42, a4 from 42 to its stop at 42.
        self.assertEqual(out.waited[A], 42.0)
        self.assertEqual(out.waited[B], 49.0)

    def test_a_timeout_in_flight_holds_the_one_thread_and_not_a_sender_per_host(self):
        lanes = {
            A: [req(A, f"a{n}", dur=30.0, timeout=True) for n in range(1, 4)],
            B: [req(B, f"b{n}") for n in range(1, 9)],
        }
        run = run_of(lanes, deadline=60.0)

        one_thread = probe.simulate("nonblocking", run, run.lanes, "run", {})
        senders = probe.simulate("sender_per_host", run, run.lanes, "run", {})

        self.assertEqual(asked(one_thread), [("a1", 0), ("b1", 30), ("a2", 30), ("b2", 60), ("a3", 60)])
        self.assertEqual(deferred(one_thread), [(f"b{n}", "run_deadline") for n in range(3, 9)])
        self.assertEqual(deferred(senders), [])
        self.assertEqual(
            [when for name, when in asked(senders) if name.startswith("b")],
            [0, 7, 14, 21, 28, 35, 42, 49],
        )

    def test_a_timeout_doubles_its_host_only_under_the_rule_that_says_so(self):
        for rule, second in (("never", 7.0), ("always", 14.0)):
            with self.subTest(rule=rule):
                run = run_of({A: [req(A, "a1", dur=1.0, timeout=True), req(A, "a2")]}, deadline=60.0)

                out = probe.simulate("blocking", run, run.lanes, rule, {})

                self.assertEqual(asked(out), [("a1", 0), ("a2", second)])

    def test_a_retry_after_past_the_deadline_stops_its_lane_as_host_held(self):
        run = run_of(
            {A: [req(A, "a1", slow_down=True, hold=100.0), req(A, "a2")], B: [req(B, "b1")]},
            deadline=60.0,
        )

        out = probe.simulate("nonblocking", run, run.lanes, "run", {})

        self.assertEqual(deferred(out), [("a2", "host_held")])
        self.assertEqual(asked(out), [("a1", 0), ("b1", 0)])

    def test_a_request_the_replay_defers_where_the_real_run_asked_it_is_carried_once(self):
        late = [req(A, "a1", dur=40.0), req(A, "a2")]
        runs = [
            probe.Run(f"run-{n}", start, start, start + DEADLINE_S, [(A, lane)], False, {})
            for n, (start, lane) in enumerate(((0.0, late), (1800.0, [req(A, "a3")]), (3600.0, [req(A, "a4")])))
        ]

        first, second, third = probe.chained("nonblocking", runs, "run")

        self.assertEqual(deferred(first), [("a2", "run_deadline")])
        self.assertEqual(asked(second), [("a3", 1800), ("a2", 1807)])
        self.assertEqual(asked(third), [("a4", 3600)])

    def test_a_lane_stopped_before_a_request_and_its_deferred_retry_writes_one_row(self):
        retry = req(A, "a2", real="host_held")
        run = run_of({A: [req(A, "a1", dur=40.0), req(A, "a2", slow_down=True), retry]}, deadline=30.0)

        out = probe.simulate("nonblocking", run, run.lanes, "run", {})

        self.assertEqual(deferred(out), [("a2", "run_deadline")])

    def test_a_retry_after_is_read_in_seconds_or_as_a_date_and_capped_at_a_day(self):
        received = T0.timestamp()
        cases = (
            ('[["retry-after","120"]]', 120.0),
            ('[["Retry-After","Wed, 02 Dec 2026 15:31:00 GMT"]]', 60.0),
            ('[["retry-after","315360000"]]', probe.HOLD_CEILING_S),
            ('[["retry-after","soon"]]', None),
            ('[["date","Wed, 02 Dec 2026 15:31:00 GMT"]]', None),
        )
        for headers, expected in cases:
            with self.subTest(headers=headers):
                self.assertEqual(probe.hold_seconds(headers, received), expected)


def attempt(run: int, name: str, host: str, requested: float, dur: float, status: int | None) -> dict:
    start = run * PERIOD_S + requested
    return {
        "attempt_id": f"{run}-{name}",
        "run_id": f"run-{run}",
        "url": f"https://{host}/{name}",
        "opened_at": at(start),
        "requested_at": at(start),
        "received_at": at(start + dur),
        "closed_at": at(start + dur),
        "transport_status": status,
        "headers": "[]",
    }


def deferred_row(run: int, name: str, host: str, reason: str, closer: dict) -> dict:
    return {
        "run_id": f"run-{run}",
        "host": host,
        "url": f"https://{host}/{name}",
        "reason": reason,
        "closer_opened_at": closer["opened_at"],
        "closer_requested_at": closer["requested_at"],
        "closer_received_at": closer["received_at"],
        "closer_closed_at": closer["closed_at"],
        "closer_status": closer["transport_status"],
    }


def envelope(run: int, attempts: list[dict], deferred: list[dict], doublings: dict[str, int]) -> dict:
    return {
        "run_id": f"run-{run}",
        "at": at(run * PERIOD_S),
        "deadline": at(run * PERIOD_S + DEADLINE_S),
        "busy": {"hosts": [{"host": host, "doublings": n} for host, n in doublings.items()]},
        "attempts": [{"attempt_id": row["attempt_id"], "url": row["url"], "followed_from": None} for row in attempts],
        "deferred": [{"host": row["host"], "url": row["url"], "reason": row["reason"]} for row in deferred],
    }


def two_runs(second_answer: int | None = None, retried: bool = False) -> dict:
    """Run 0 as the blocking loop sends it with a 30 s deadline: A's 503 and its timeout double
    it twice, so a3 is `host_held` and B, slept past, defers b5 and b6. Run 1 asks all three.
    `second_answer` makes A's timeout a status; `retried` defers the timed-out a2's retry too."""
    first = [
        attempt(0, "a1", A, 0, 1, SERVICE_UNAVAILABLE),
        attempt(0, "b1", B, 1, 0, OK),
        attempt(0, "a2", A, 14, 1, second_answer),
        attempt(0, "b2", B, 15, 0, OK),
        attempt(0, "b3", B, 22, 0, OK),
        attempt(0, "b4", B, 29, 0, OK),
    ]
    second = [
        attempt(1, "a3", A, 0, 2, OK),
        attempt(1, "b7", B, 2, 0, OK),
        attempt(1, "b5", B, 9, 0, OK),
        attempt(1, "b6", B, 16, 0, OK),
    ]
    held = [
        deferred_row(0, "a3", A, "host_held", second[0]),
        deferred_row(0, "b5", B, "run_deadline", second[2]),
        deferred_row(0, "b6", B, "run_deadline", second[3]),
    ]
    if retried:
        again = attempt(1, "a2", A, 7, 0, OK)
        second.insert(2, again)
        held.insert(1, deferred_row(0, "a2", A, "host_held", again))
    return {
        "schema": probe.EXPORT_SCHEMA,
        "from": at(0),
        "to": at(2 * PERIOD_S),
        "envelopes": [
            envelope(1, second, [], {A: 0, B: 0}),
            envelope(0, first, held, {A: 2, B: 0}),
        ],
        "attempts": first + second,
        "deferred": held,
    }


def host_row(result: dict, run: int, host: str) -> dict:
    return next(entry for entry in result["runs"][run]["hosts"] if entry["host"] == host)


class Report(unittest.TestCase):
    def test_the_blocking_replay_gives_back_both_real_runs(self):
        result = probe.report(two_runs(), "digest", "run")

        self.assertEqual(result["validation"]["runs_exact"], 2)
        self.assertEqual(result["validation"]["off"], [])
        self.assertEqual(result["validation"]["end_error_s"]["max"], 0.0)

    def test_a_real_run_the_blocking_replay_does_not_give_back_is_named(self):
        export_ = two_runs()
        # Without b4 the real run asked three and still deferred b5: the replay has time for b5.
        export_["envelopes"][1]["attempts"] = [
            row for row in export_["envelopes"][1]["attempts"] if row["attempt_id"] != "0-b4"
        ]

        result = probe.report(export_, "digest", "run")

        self.assertEqual(result["validation"]["runs_exact"], 1)
        self.assertEqual(result["validation"]["requests_off"], 1)
        self.assertEqual(
            result["validation"]["off"],
            [
                {
                    "run_id": "run-0",
                    "host": B,
                    "requests": {"real": 3, "blocking": 4},
                    "deferred": {"real": {"run_deadline": 2}, "blocking": {"run_deadline": 1}},
                }
            ],
        )

    def test_the_nonblocking_replay_answers_one_of_the_two_deferred_documents_in_their_run(self):
        result = probe.report(two_runs(), "digest", "run")

        free = host_row(result, 0, B)
        self.assertEqual(free["requests"], {"real": 4, "blocking": 4, "nonblocking": 5, "sender_per_host": 5})
        self.assertEqual(free["deferred"]["nonblocking"], {"run_deadline": 1})
        self.assertEqual(free["answered_in_run"], {"nonblocking": 1, "sender_per_host": 1})
        # b5: answered at 1809 s in the real store, at 29 s in the replay.
        self.assertEqual(free["minutes_removed"]["nonblocking"], 29.7)

    def test_a_document_answered_early_leaves_the_next_run_s_lane(self):
        result = probe.report(two_runs(), "digest", "run")

        self.assertEqual(
            host_row(result, 1, B)["requests"],
            {"real": 3, "blocking": 3, "nonblocking": 2, "sender_per_host": 2},
        )

    def test_the_totals_count_only_the_host_that_was_not_slowed(self):
        totals = probe.report(two_runs(), "digest", "run")["totals"]

        scope = totals["unslowed_hosts_in_slowed_runs"]
        self.assertEqual((scope["rows"], scope["documents"], scope["rows_by_host"]), (2, 2, {B: 2}))
        self.assertEqual(totals["runs_with_a_slowed_host"], ["run-0"])
        self.assertEqual(totals["nonblocking"]["documents_answered_in_their_first_run"], 1)
        self.assertEqual(totals["nonblocking"]["documents_answered_a_run_or_more_late"], 1)
        self.assertEqual(totals["nonblocking"]["rows_deferred"], 1)
        # b5 by 1780 s and b6, asked 7 s sooner in run 1 once b5 is out of its lane.
        self.assertEqual(totals["nonblocking"]["minutes_removed"], 29.8)

    def test_a_timeout_doubles_when_the_envelope_counts_more_doublings_than_slow_down_answers(self):
        runs = probe.runs_of(two_runs())

        self.assertEqual([run.timeout_doubles for run in runs], [True, False])

    def test_the_trigger_names_the_free_host_deferred_while_another_host_timed_out(self):
        result = probe.report(two_runs(), "digest", "run")

        self.assertEqual(result["runs"][0]["trigger_hosts"], {"real": [B], "nonblocking": [B]})
        self.assertEqual(result["runs"][1]["trigger_hosts"], {"real": [], "nonblocking": []})
        self.assertEqual(result["totals"]["timeouts"]["real"], {"count": 1, "seconds": 1.0, "runs": 1})

    def test_no_trigger_when_no_other_host_had_a_timeout_in_flight(self):
        result = probe.report(two_runs(second_answer=SERVICE_UNAVAILABLE), "digest", "run")

        self.assertEqual(host_row(result, 0, B)["deferred"]["real"], {"run_deadline": 2})
        self.assertEqual(result["totals"]["trigger_runs"], {"real": [], "nonblocking": []})

    def test_an_attempt_whose_retry_was_deferred_is_not_that_document_s_answer(self):
        result = probe.report(two_runs(retried=True), "digest", "run")

        slowed = host_row(result, 0, A)
        self.assertEqual(result["validation"]["runs_exact"], 2)
        self.assertEqual(slowed["deferred"]["real"], {"host_held": 2})
        self.assertEqual(slowed["answered_in_run"], {"nonblocking": 0, "sender_per_host": 0})

    def test_the_human_table_carries_the_json_s_totals(self):
        text = probe.human(probe.report(two_runs(), "digest", "run"))

        self.assertIn("validation       2 of 2 runs exact, 1 of 1 with a deferred row", text)
        self.assertIn("unslowed hosts   2 deferred rows, 2 documents, in 1 slowed runs", text)
        self.assertIn("29.8 min removed", text)


class Export(unittest.TestCase):
    def test_the_content_digest_leaves_out_the_export_instant_and_nothing_else(self):
        first = {**two_runs(), "exported_at": at(0)}
        second = {**two_runs(), "exported_at": at(60)}
        other = {**two_runs(second_answer=SERVICE_UNAVAILABLE), "exported_at": at(0)}

        self.assertEqual(probe.content_digest(first), probe.content_digest(second))
        self.assertNotEqual(probe.content_digest(first), probe.content_digest(other))
        self.assertEqual(probe.report(first, "digest", "run")["export"]["content_sha256"], probe.content_digest(second))

    def test_an_envelope_is_read_through_a_systemd_line_that_landed_inside_it(self):
        one = json.dumps({"run_id": "run-0", "attempts": [{"url": "u"}]}, indent=2).splitlines()
        journal = "\n".join(["Starting unit...", *one[:2], "Finished unit.", *one[2:], "Starting unit...", "{", "}"])

        self.assertEqual(export.envelopes_of(journal), [{"run_id": "run-0", "attempts": [{"url": "u"}]}, {}])

    def test_an_envelope_keeps_only_what_the_probe_reads(self):
        kept = export.trimmed(
            {
                "run_id": "r",
                "cross_check": {"title": "t"},
                "attempts": [{"url": "u", "vendor_rows": 3}],
            }
        )

        self.assertNotIn("cross_check", kept)
        self.assertEqual(
            kept["attempts"],
            [{key: ("u" if key == "url" else None) for key in export.ATTEMPT_KEYS}],
        )


if __name__ == "__main__":
    unittest.main()
