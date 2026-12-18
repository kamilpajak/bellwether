"""Tests of `category_question.py` on made-up fixtures; no network, no model.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import decimal
import hashlib
import io
import json
import os
import pathlib
import shutil
import sqlite3
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import category_question as cq
import probe
import test_trial_a as base
import test_trial_c as tc
import trial_b
import trial_c
import trial_c_store as store_mod

NAME = "category-test/1"
SYSTEM = "You read one news story.\nReturn one JSON object.\n"
USER = "Story:\n<<<STORY\n{state}\nSTORY>>>\n"
G1, G2, G3 = ("a" * 64, "b" * 64, "c" * 64)
YES = {"category_event": True, "confidence": 0.8, "kind": "makers of helium-cooled magnets"}
NO = {"category_event": False, "confidence": 0.9, "kind": ""}
CHEAP = 0.00005
KEPT = "{\"kept\": true}\n"


def chat(content, cost: float = CHEAP, **choice) -> bytes:
    return tc.chat(content, cost=cost, **choice)


class Transport:
    """Scripted stage-2 answers in order (the last one repeats); the route list answered apart."""

    def __init__(self, store_root: str, answers: list[store_mod.Answer] | None = None):
        self.store_root, self.sent, self.rows_at_send, self.route_reads = store_root, [], [], 0
        self.answers = list(answers or [store_mod.Answer(200, chat(YES), None)])

    def send(self, endpoint: str, body: bytes) -> store_mod.Answer:
        if endpoint == store_mod.ROUTE_LIST_ENDPOINT:
            self.route_reads += 1
            return store_mod.Answer(200, tc.listing(), None)
        self.sent.append((endpoint, body))
        db = sqlite3.connect(pathlib.Path(self.store_root, store_mod.DATABASE))
        self.rows_at_send.append(db.execute("SELECT event FROM attempt_events ORDER BY rowid DESC LIMIT 1").fetchone()[0])
        db.close()
        return self.answers.pop(0) if len(self.answers) > 1 else self.answers[0]


class Silent:
    """A transport that must never be reached."""

    def send(self, endpoint: str, body: bytes) -> store_mod.Answer:
        raise AssertionError(f"sent to {endpoint}")


class Scenario:
    def __init__(self, case: unittest.TestCase, texts: dict[str, str] | None = None, shape: str = cq.SINGLE):
        self.folder = tempfile.mkdtemp()
        case.addCleanup(lambda: shutil.rmtree(self.folder, ignore_errors=True))
        texts = texts or {G1: tc.STORY, G2: "A bank names a new chief financial officer. " + base.FILLER}
        stories = [base.story(g, n + 1, text, at=base.shifted(60 * n)) for n, (g, text) in enumerate(texts.items())]
        self.window = base.window_file(self.folder, stories)
        self.seal = tc.write_sealed(pathlib.Path(self.folder, "question"), NAME, {"system.txt": SYSTEM.encode(), "user.txt": USER.encode()}, True)
        registered = {NAME: hashlib.sha256(pathlib.Path(self.seal).read_bytes()).hexdigest()}
        for target, value in (("REGISTERED_PROMPTS", registered), ("SHAPES", {NAME: shape}), ("TRACK_STORE", None)):
            patch = mock.patch.object(cq, target, value)
            patch.start()
            case.addCleanup(patch.stop)
        self.store = os.path.join(self.folder, "store")
        self.runs = 0
        self.made: list = []

    def argv(self, *more: str) -> list[str]:
        self.runs += 1
        self.out = os.path.join(self.folder, f"answers-{self.runs}.ndjson")
        return ["--window", self.window, "--prompt-seal", self.seal, "--out", self.out, *more]

    def send_argv(self, *more: str, cap: int = 10_000) -> list[str]:
        return self.argv("--send", "--store", self.store, "--cap-micro-usd", str(cap), *more)

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, list[dict], str]:
        def factory(authority, env):
            self.made.append(authority)
            return transport if transport is not None else Transport(self.store)

        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = cq.main(argv, env=lambda name: None, clock=lambda: tc.CLOCK, sleep=lambda s: None, transport_factory=factory)
        printed = json.loads(out.getvalue()) if out.getvalue() else None
        lines = [json.loads(line) for line in pathlib.Path(self.out).read_text(encoding="utf-8").splitlines()] if os.path.isfile(self.out) else []
        return status, printed, lines, err.getvalue()

    def run_events(self) -> list[tuple[str, dict]]:
        db = sqlite3.connect(pathlib.Path(self.store, store_mod.DATABASE))
        rows = db.execute("SELECT event, detail FROM run_events ORDER BY at, rowid").fetchall()
        db.close()
        return [(event, json.loads(detail)) for event, detail in rows]

    def events(self) -> list[tuple]:
        db = sqlite3.connect(pathlib.Path(self.store, store_mod.DATABASE))
        rows = db.execute("SELECT r.stage, e.event, e.outcome, e.failure FROM attempt_events e JOIN requests r USING (idempotency_key) ORDER BY e.rowid").fetchall()
        db.close()
        return rows


def error_code(err: str) -> str:
    return json.loads(err)["error"]["code"]


class Registry(unittest.TestCase):
    def test_every_registered_question_has_a_recorded_seal_and_an_answer_shape(self):
        self.assertEqual(set(cq.REGISTERED_PROMPTS), set(cq.SHAPES))
        self.assertTrue(all(isinstance(sha, str) and len(sha) == 64 for sha in cq.REGISTERED_PROMPTS.values()))
        self.assertEqual(set(cq.SHAPES.values()), set(cq.ANSWER_KEYS))

    def test_the_drafts_a_b_and_c_are_the_seals_of_2026_12_18(self):
        self.assertEqual(cq.REGISTERED_PROMPTS, {
            "category-a/1": "cdb2eb6aa691f53173193651409aa04fab0e2e968bb11a280cc548d405a79e29",
            "category-b/1": "43d916918bb30613ccd29a65c25af92ca1f69ae7116333629fae294d0bd081c2",
            "category-c/1": "eb3178790d4ae092c7adf2d96ef1bbb00c699d1f7391514c1301725fa916ca09",
        })

    def test_a_seal_not_registered_here_is_refused_before_any_input_is_read(self):
        s = Scenario(self)
        with mock.patch.object(cq, "REGISTERED_PROMPTS", {}):
            status, printed, lines, err = s.main(s.argv("--dry-run"))
        self.assertEqual((status, error_code(err), printed, lines), (2, "prompt_unregistered", None, []))


class Filters(unittest.TestCase):
    ONE = {"prompt": NAME, "cut": "0.20", "seal_sha256": "f" * 64}

    def test_the_sealed_filter_is_category_b_at_0_20_under_its_seal_of_2026_12_18(self):
        self.assertEqual(cq.REGISTERED_FILTERS, {
            "category-b/1 p(category) >= 0.20": {
                "prompt": "category-b/1",
                "cut": "0.20",
                "seal_sha256": "56b3b592e7861e18a75955b2ee1e3e3fa3aa32854a51a8aa05d711e26ae9ba5e",
            },
        })
        self.assertTrue(all(one["prompt"] in cq.REGISTERED_PROMPTS for one in cq.REGISTERED_FILTERS.values()))

    def test_p_category_is_exact_so_false_at_0_80_sits_on_the_0_20_cut(self):
        self.assertLess(1 - 0.8, 0.2)
        self.assertEqual(cq.p_category({"category_event": False, "confidence": 0.8}), decimal.Decimal("0.2"))
        cases = [(False, 0.8, True), (False, 0.85, False), (True, 0.2, True), (True, 0.15, False), (True, 1, True), (False, 0, True)]
        for flag, confidence, expected in cases:
            self.assertEqual(cq.inside({"outcome": "ok", "category_event": flag, "confidence": confidence}, self.ONE), expected, (flag, confidence))

    def test_a_group_without_an_ok_answer_is_outside(self):
        for outcome in ("unparseable", "empty", "schema_violation", "refused", "failed", "marker_in_state", "state_over_limit", "not_sent"):
            self.assertFalse(cq.inside({"outcome": outcome}, self.ONE), outcome)

    def test_a_send_writes_its_questions_filters_on_the_meta_and_on_every_group_line(self):
        s = Scenario(self)
        registered = {"test filter": self.ONE, "other question's filter": {**self.ONE, "prompt": "category-a/1"}}
        answers = [store_mod.Answer(200, chat({"category_event": False, "confidence": 0.8, "kind": ""}), None), store_mod.Answer(200, chat("not json"), None)]
        with mock.patch.object(cq, "REGISTERED_FILTERS", registered):
            status, _, lines, _ = s.main(s.send_argv(), transport=Transport(s.store, answers))
        self.assertEqual((status, [g["outcome"] for g in lines[1:]]), (0, ["ok", "unparseable"]))
        self.assertEqual(lines[0]["filters"], {"test filter": {"cut": "0.20", "seal_sha256": "f" * 64}})
        self.assertEqual([g["filters"] for g in lines[1:]], [{"test filter": True}, {"test filter": False}])

    def test_a_question_with_no_registered_filter_writes_no_filter_field(self):
        s = Scenario(self)
        status, _, lines, _ = s.main(s.send_argv())
        self.assertEqual((status, [line for line in lines if "filters" in line]), (0, []))


class RequestBytes(unittest.TestCase):
    def prompt(self) -> dict:
        return {"name": NAME, "system": SYSTEM, "user": USER}

    def test_the_body_is_these_bytes(self):
        body = cq.request_body(self.prompt(), cq.SINGLE, "Héllo")
        expected = (
            '{"model":"deepseek/deepseek-v4.1-flash-20260910","messages":[{"role":"system","content":"You read one news story.\\nReturn one JSON object.\\n"},'
            '{"role":"user","content":"Story:\\n<<<STORY\\nHéllo\\nSTORY>>>\\n"}],"temperature":0,"max_tokens":120,'
            '"response_format":{"type":"json_schema","json_schema":{"name":"category_test_1","strict":true,"schema":{"type":"object",'
            '"additionalProperties":false,"required":["category_event","confidence","kind"],"properties":{"category_event":{"type":"boolean"},'
            '"confidence":{"type":"number"},"kind":{"type":"string"}}}}},"reasoning":{"enabled":false},'
            '"provider":{"order":["wafer/us"],"allow_fallbacks":false,"require_parameters":true,"max_price":{"prompt":0.05,"completion":0.48}},'
            '"usage":{"include":true}}'
        ).encode()
        self.assertEqual(body, expected)

    def test_the_two_step_shape_asks_fresh_event_first(self):
        schema = json.loads(cq.request_body(self.prompt(), cq.TWO_STEP, "x"))["response_format"]["json_schema"]["schema"]
        self.assertEqual(list(schema["properties"]), ["fresh_event", "category_event", "confidence", "kind"])
        self.assertEqual(schema["required"], list(schema["properties"]))

    def test_the_worst_case_is_every_byte_an_input_token_plus_120_output_tokens_rounded_up(self):
        self.assertEqual(cq.worst_case(b"x" * 1000), 50 + 58)
        self.assertEqual(cq.worst_case(b"x" * 1001), 51 + 58)

    def test_the_key_follows_the_bytes_and_is_not_trial_cs(self):
        body = cq.request_body(self.prompt(), cq.SINGLE, "x")
        self.assertEqual(cq.request_key(body), cq.request_key(bytes(body)))
        self.assertNotEqual(cq.request_key(body), cq.request_key(cq.request_body(self.prompt(), cq.SINGLE, "y")))
        self.assertNotEqual(cq.request_key(body), trial_c.request_key("stage2", body, 0))

    def test_the_key_of_a_fixed_body_is_this_committed_vector(self):
        body = cq.request_body(self.prompt(), cq.SINGLE, "x")
        self.assertEqual(cq.request_key(body), "a7911fad6de1bfc72c002589182c4940d4a82498556bed19f3fbe144e382c715")

    def test_a_state_holding_the_closing_marker_or_over_13000_bytes_is_not_planned(self):
        self.assertEqual(cq.plan(self.prompt(), cq.SINGLE, {"text": "a STORY>>> b"})[:2], ("marker_in_state", None))
        self.assertEqual(cq.plan(self.prompt(), cq.SINGLE, {"text": "é" * 6_501})[:2], ("state_over_limit", None))
        self.assertIsNone(cq.plan(self.prompt(), cq.SINGLE, {"text": "é" * 6_500})[0])


class DryRun(unittest.TestCase):
    def test_a_dry_run_plans_every_group_sums_its_worst_case_and_opens_no_store(self):
        s = Scenario(self)
        status, printed, lines, _ = s.main(s.argv("--dry-run"), transport=Silent())
        groups = lines[1:]
        self.assertEqual(status, 0)
        self.assertEqual(s.made, [])
        self.assertFalse(os.path.exists(s.store))
        self.assertEqual([g["group_id"] for g in groups], [G1, G2])
        self.assertEqual({g["outcome"] for g in groups}, {"not_sent"})
        self.assertEqual(printed["worst_case_micro_usd"], sum(g["request"]["worst_case"] for g in groups))
        self.assertEqual(printed["worst_case_micro_usd"], sum(cq.worst_case(b"x" * g["request"]["bytes"]) for g in groups))
        self.assertEqual((printed["requests"], printed["mode"], lines[0]["mode"]), (2, "dry_run", "dry_run"))

    def test_a_key_file_lists_its_groups_and_a_sample_takes_the_lowest_seeded_digests(self):
        s = Scenario(self, texts={G1: tc.STORY, G2: "A bank names a new chief financial officer. " + base.FILLER, G3: "A miner closes its only cobalt mine for good. " + base.FILLER})
        key = base.write_lines(s.folder, "key.ndjson", [{"type": "meta", "schema": trial_b.KEY_SCHEMA}, {"type": "group", "group_id": G3}, {"type": "group", "group_id": G1}])
        _, printed, lines, _ = s.main(s.argv("--dry-run", "--key", key))
        self.assertEqual([g["group_id"] for g in lines[1:]], [G1, G3])
        _, _, lines, _ = s.main(s.argv("--dry-run", "--sample", "1"))
        self.assertEqual([g["group_id"] for g in lines[1:]], trial_c.seeded(cq.SAMPLE_SEED, [G1, G2, G3])[:1])

    def test_a_listed_group_that_is_no_first_sighting_of_the_window_is_refused(self):
        s = Scenario(self)
        ids = pathlib.Path(s.folder, "ids.txt")
        ids.write_text(f"{G1}\n{G3}\n", encoding="utf-8")
        status, _, lines, err = s.main(s.argv("--dry-run", "--ids", str(ids)))
        self.assertEqual((status, error_code(err), lines), (2, "group_not_in_window", []))

    def test_a_key_file_and_an_id_list_together_are_refused(self):
        s = Scenario(self)
        ids = pathlib.Path(s.folder, "ids.txt")
        ids.write_text(f"{G1}\n", encoding="utf-8")
        key = base.write_lines(s.folder, "key.ndjson", [{"type": "meta", "schema": trial_b.KEY_SCHEMA}, {"type": "group", "group_id": G2}])
        status, _, lines, err = s.main(s.argv("--dry-run", "--key", key, "--ids", str(ids)))
        self.assertEqual((status, error_code(err), lines), (2, "invalid_argument", []))

    def test_an_existing_out_file_is_never_replaced(self):
        s = Scenario(self)
        argv = s.argv("--dry-run")
        pathlib.Path(s.out).write_text(KEPT, encoding="utf-8")
        status, _, _, err = s.main(argv)
        self.assertEqual((status, error_code(err), pathlib.Path(s.out).read_text(encoding="utf-8")), (2, "output_exists", KEPT))


class Cap(unittest.TestCase):
    def test_a_cap_above_1000000_micro_usd_or_none_or_zero_is_refused_before_any_transport_or_store(self):
        for cap, code in ((1_000_001, "cap_refused"), (0, "cap_refused"), (None, "invalid_argument")):
            s = Scenario(self)
            more = ["--cap-micro-usd", str(cap)] if cap is not None else []
            status, printed, lines, err = s.main(s.argv("--send", "--store", s.store, *more), transport=Silent())
            self.assertEqual((status, error_code(err), printed, lines, s.made, os.path.exists(s.store)), (2, code, None, [], [], False))

    def test_a_cap_of_exactly_1000000_is_accepted(self):
        s = Scenario(self)
        status, printed, _, _ = s.main(s.send_argv(cap=1_000_000))
        self.assertEqual((status, printed["cap_micro_usd"]), (0, 1_000_000))

    def test_a_call_whose_worst_case_does_not_fit_under_the_store_cap_is_never_opened(self):
        s = Scenario(self)
        transport = Transport(s.store)
        status, printed, lines, _ = s.main(s.send_argv(cap=100), transport=transport)
        self.assertEqual((status, printed["stopped"]["code"]), (8, "cost_cap_reached"))
        self.assertEqual((transport.sent, s.events(), lines[1:]), ([], [], []))
        self.assertEqual(s.run_events()[-1], ("ended", {"reason": "cost_cap_reached", "spent": 0}))

    def test_the_cap_counts_what_earlier_runs_in_the_store_spent(self):
        s = Scenario(self, texts={G1: tc.STORY})
        status, first, lines, _ = s.main(s.send_argv(cap=10_000))
        worst = lines[1]["request"]["worst_case"]
        self.assertEqual((status, first["store_spent_after_micro_usd"]), (0, 50))
        with mock.patch.object(cq, "request_key", lambda body: "fresh-" + trial_c.digest(body)):
            status, printed, _, _ = s.main(s.send_argv(cap=50 + worst - 1), transport=Silent())
        self.assertEqual((status, printed["stopped"]["code"], printed["store_spent_before_micro_usd"]), (8, "cost_cap_reached", 50))
        self.assertLess(worst, 50 + worst - 1)


class TrackStore(unittest.TestCase):
    def test_the_track_store_is_the_one_the_dev_week_spent_221774_micro_usd_in(self):
        self.assertEqual(cq.TRACK_STORE, {"first_run_id": "20261218T131443080620Z-1", "spent_at_seal_micro_usd": 221_774})

    def test_a_folder_holding_no_store_is_refused_before_any_transport_or_store(self):
        s = Scenario(self)
        with mock.patch.object(cq, "TRACK_STORE", {"first_run_id": "x", "spent_at_seal_micro_usd": 0}):
            status, printed, lines, err = s.main(s.send_argv(cap=1_000_000), transport=Silent())
        self.assertEqual((status, error_code(err), printed, lines, s.made, os.path.exists(s.store)), (2, "track_store_mismatch", None, [], [], False))

    def test_only_the_store_with_the_tracks_first_run_and_spend_is_taken(self):
        s = Scenario(self)
        s.main(s.send_argv())
        (first_run, _), = [row for row in sqlite3.connect(pathlib.Path(s.store, store_mod.DATABASE)).execute("SELECT run_id, event FROM run_events WHERE event = 'started'")]
        for track, expected in (({"first_run_id": "another", "spent_at_seal_micro_usd": 100}, "track_store_mismatch"),
                                ({"first_run_id": first_run, "spent_at_seal_micro_usd": 101}, "track_store_mismatch"),
                                ({"first_run_id": first_run, "spent_at_seal_micro_usd": 100}, None)):
            made = len(s.made)
            with mock.patch.object(cq, "TRACK_STORE", track):
                status, _, _, err = s.main(s.send_argv(), transport=Silent())
            if expected is None:
                self.assertEqual((status, len(s.made)), (0, made + 1))
            else:
                self.assertEqual((status, error_code(err), len(s.made)), (2, expected, made))


class Pins(unittest.TestCase):
    def test_a_store_pins_the_tool_the_route_its_price_and_max_tokens(self):
        self.assertEqual(cq.pins(), {
            "tool": "chain_census.category_question/1", "model": "deepseek/deepseek-v4.1-flash-20260910", "route": "deepseek/deepseek-v4.1-flash",
            "provider": "Wafer", "tag": "wafer/us", "price": [50000, 480000], "max_tokens": 120,
        })

    def test_a_store_whose_first_run_pinned_another_tool_price_or_max_tokens_is_refused_before_any_send(self):
        for owner, name, value in ((cq, "SCHEMA", "chain_census.trial_c/1"), (trial_c, "STAGE2_INPUT_PRICE", 60_000), (cq, "MAX_TOKENS", 200)):
            s = Scenario(self, texts={G1: tc.STORY})
            with mock.patch.object(owner, name, value):
                s.main(s.send_argv())
            status, printed, _, err = s.main(s.send_argv(), transport=Silent())
            self.assertEqual((status, error_code(err), printed), (8, "pins_changed", None), name)


class Attempts(unittest.TestCase):
    def test_every_send_is_opened_before_the_socket_and_closed_after_it(self):
        s = Scenario(self)
        transport = Transport(s.store)
        status, printed, lines, _ = s.main(s.send_argv(), transport=transport)
        self.assertEqual(status, 0)
        self.assertEqual(transport.rows_at_send, ["opened", "opened"])
        self.assertEqual([row for row in s.events() if row[0] == "stage2"], [("stage2", e, o, None) for _ in range(2) for e, o in (("opened", None), ("answered", None), ("finalised", "ok"))])
        self.assertEqual(transport.route_reads, 2)
        self.assertEqual(printed["store_spent_after_micro_usd"], 100)
        self.assertEqual([g["kind"] for g in lines[1:]], [YES["kind"]] * 2)
        question = {"prompt": NAME, "seal_sha256": hashlib.sha256(pathlib.Path(s.seal).read_bytes()).hexdigest(), "groups": 2, "cap": 10_000}
        self.assertEqual(s.run_events(), [("started", cq.pins()), ("question", question), ("ended", {"reason": "completed", "spent": 100})])

    def test_a_run_that_crashes_ends_with_the_crash_named_and_its_spend(self):
        s = Scenario(self, texts={G1: tc.STORY})

        class Crashing(Transport):
            def send(self, endpoint: str, body: bytes) -> store_mod.Answer:
                if endpoint == store_mod.ROUTE_LIST_ENDPOINT:
                    return super().send(endpoint, body)
                raise RuntimeError("socket gone")

        with self.assertRaises(RuntimeError):
            s.main(s.send_argv(), transport=Crashing(s.store))
        self.assertEqual([event for event, _ in s.run_events()], ["started", "question", "ended"])
        self.assertEqual(s.run_events()[-1][1]["reason"], "crashed: RuntimeError")

    def test_an_attempt_that_got_nothing_back_is_recorded_failed_retried_once_and_reported(self):
        s = Scenario(self, texts={G1: tc.STORY})
        transport = Transport(s.store, [store_mod.Answer(None, b"", "timeout")])
        status, printed, lines, _ = s.main(s.send_argv(), transport=transport)
        self.assertEqual((status, lines[1]["outcome"], len(transport.sent)), (0, "failed", 2))
        stage2 = [row for row in s.events() if row[0] == "stage2"]
        self.assertEqual(stage2, [("stage2", e, o, f) for _ in range(2) for e, o, f in (("opened", None, None), ("answered", None, "timeout"), ("finalised", "failed", None))])
        self.assertEqual(printed["store_spent_after_micro_usd"], 2 * lines[1]["request"]["worst_case"])

    def test_a_rerun_reads_every_answered_request_back_at_0_usd_and_sends_nothing(self):
        s = Scenario(self)
        _, first, first_lines, _ = s.main(s.send_argv())
        status, again, lines, _ = s.main(s.send_argv(), transport=Silent())
        self.assertEqual(status, 0)
        self.assertEqual(again["store_spent_before_micro_usd"], again["store_spent_after_micro_usd"])
        self.assertEqual(again["store_spent_after_micro_usd"], first["store_spent_after_micro_usd"])
        self.assertEqual([g["score"] for g in lines[1:]], [g["score"] for g in first_lines[1:]])

    def test_a_dry_run_after_a_send_still_opens_nothing(self):
        s = Scenario(self)
        s.main(s.send_argv())
        before = s.events()
        status, _, _, _ = s.main(s.argv("--dry-run"), transport=Silent())
        self.assertEqual((status, s.events()), (0, before))


class Answers(unittest.TestCase):
    def read(self, content, shape: str = cq.SINGLE, **choice) -> dict:
        return cq.read_answer("ok", chat(content, **choice), shape)

    def test_yes_and_no_are_read_with_the_score_as_p_category(self):
        self.assertEqual(self.read(YES), {"outcome": "ok", **YES, "score": 0.8})
        self.assertAlmostEqual(self.read(NO)["score"], 0.1)

    def test_every_malformed_answer_is_named_and_carries_no_field(self):
        cases = {
            "not json": "unparseable",
            json.dumps([YES]): "schema_violation",
            json.dumps({**YES, "extra": 1}): "schema_violation",
            json.dumps({k: v for k, v in YES.items() if k != "kind"}): "schema_violation",
            json.dumps({**YES, "confidence": 1.5}): "schema_violation",
            json.dumps({**YES, "confidence": -0.1}): "schema_violation",
            json.dumps({**YES, "confidence": True}): "schema_violation",
            json.dumps({**YES, "confidence": "0.8"}): "schema_violation",
            json.dumps({**YES, "category_event": 1}): "schema_violation",
            json.dumps({**YES, "category_event": "yes"}): "schema_violation",
            json.dumps({**YES, "kind": "x" * (cq.KIND_MAX + 1)}): "schema_violation",
            json.dumps({**YES, "kind": None}): "schema_violation",
        }
        for content, outcome in cases.items():
            self.assertEqual(self.read(content), {"outcome": outcome}, content[:60])
        self.assertEqual(self.read('{"confidence": NaN, "category_event": true, "kind": ""}'), {"outcome": "schema_violation"})
        for digits in ("1" + "0" * 400, "-1" + "0" * 400):
            self.assertEqual(self.read(f'{{"category_event": true, "confidence": {digits}, "kind": ""}}'), {"outcome": "schema_violation"}, digits[:4])

    def test_the_two_step_shape_needs_fresh_event_and_refuses_a_category_without_one(self):
        self.assertEqual(self.read(YES, cq.TWO_STEP), {"outcome": "schema_violation"})
        self.assertEqual(self.read({"fresh_event": False, **YES}, cq.TWO_STEP), {"outcome": "schema_violation"})
        self.assertEqual(self.read({"fresh_event": True, **YES}, cq.TWO_STEP)["outcome"], "ok")
        self.assertEqual(self.read({"fresh_event": False, **NO}, cq.TWO_STEP)["outcome"], "ok")

    def test_a_refusal_a_cut_answer_and_a_failed_call_are_named(self):
        self.assertEqual(self.read(YES, finish_reason="length"), {"outcome": "unparseable"})
        self.assertEqual(self.read(YES, finish_reason="content_filter"), {"outcome": "refused"})
        self.assertEqual(cq.read_answer("failed", b"", cq.SINGLE), {"outcome": "failed"})
        self.assertEqual(cq.read_answer("empty", b"{}", cq.SINGLE), {"outcome": "empty"})
        self.assertEqual(cq.read_answer("unparseable", b"x", cq.SINGLE), {"outcome": "unparseable"})

    def test_a_malformed_answer_in_a_send_is_a_line_and_the_run_goes_on(self):
        s = Scenario(self)
        transport = Transport(s.store, [store_mod.Answer(200, chat("not json"), None), store_mod.Answer(200, chat(NO), None)])
        status, printed, lines, _ = s.main(s.send_argv(), transport=transport)
        self.assertEqual((status, [g["outcome"] for g in lines[1:]]), (0, ["unparseable", "ok"]))
        self.assertEqual((printed["outcomes"], printed["category_event"]), ({"ok": 1, "unparseable": 1}, {"false": 1}))


class Gate(unittest.TestCase):
    def test_no_one_but_authorise_makes_an_authority_and_the_socket_takes_no_other(self):
        with self.assertRaises(probe.Refused):
            cq.CategoryAuthority(object(), NAME, 1)
        with self.assertRaises(probe.Refused) as refused:
            cq.CategoryTransport(object(), lambda name: None)
        self.assertEqual(refused.exception.code, "send_unauthorised")

    def test_the_socket_reads_the_key_file_trial_c_reads(self):
        authority = cq.authorise(True, {"name": NAME}, 1)
        with self.assertRaises(probe.Refused) as refused:
            cq.CategoryTransport(authority, lambda name: None)
        self.assertEqual(refused.exception.code, "credential_key_missing")
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        key = pathlib.Path(folder, "key")
        key.write_text("k-test\n", encoding="utf-8")
        key.chmod(0o600)
        transport = cq.CategoryTransport(authority, {store_mod.KEY_FILE_VARIABLE: str(key)}.get)
        self.assertIsInstance(transport, store_mod.UrllibTransport)

    def test_a_dry_run_has_no_authority(self):
        self.assertIsNone(cq.authorise(False, {"name": NAME}, None))


if __name__ == "__main__":
    unittest.main()
