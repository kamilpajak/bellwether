"""Tests of search-loop candidate c3 (`search-loop/RULE.md`): the "ies" fold, the class-phrase call and the dry
run's `--fill`.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import hashlib
import io
import json
import math
import os
import pathlib
import shutil
import sqlite3
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import probe
import test_trial_a as base
import test_trial_c as tc
import trial_c
import trial_c_class as klass
import trial_c_store as store_mod

CLASS_SYSTEM = "You write one search phrase.\n"
CLASS_USER = "Story:\n<<<STORY\n{state}\nSTORY>>>\n"
PHRASE = {"phrase": "Industrial ARGON gas distributors"}
CHEAP = 0.00005
EMPTY, KEPT, OUTSIDE = "g1", "g2", "g3"


def sealed_class(folder: str) -> tuple[str, dict]:
    seal = tc.write_sealed(pathlib.Path(folder, "class"), "c3-class-phrase/test", {"system.txt": CLASS_SYSTEM.encode(), "user.txt": CLASS_USER.encode()}, True)
    return seal, {"c3-class-phrase/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def words(*parts: tuple[str, int]) -> str:
    return " ".join(word for word, n in parts for _ in range(n))


def argon_filings() -> list[dict]:
    """The helium filers, then CIK 3100 and 3101, whose sections hold the class phrase's words."""
    argon = [base.filing("argon", 3100, words(("argon", 20), ("distributor", 10), ("other", 30))),
             base.filing("argon2", 3101, words(("argon", 5), ("other", 55)))]
    return [*tc.helium_filings(12), *argon]


def stories() -> list[dict]:
    later = base.shifted(3600, base.LATER)
    return [base.story(EMPTY, 1, tc.STORY, major=0.5), base.story(KEPT, 2, "Another helium plant note. " + base.FILLER[::-1], at=base.LATER, major=0.5),
            base.story(OUTSIDE, 3, "A third helium note. " + base.FILLER, at=later, major=0.5)]


class Case:
    """Three groups: g1 `category` with no replayed category, g2 `category` with one, g3 `not_category` with none."""

    def __init__(self, case: unittest.TestCase, filings: list[dict] | None = None, rows: list | None = None):
        groups = {EMPTY: "category", KEPT: "category", OUTSIDE: "not_category"}
        self.scenario = tc.Scenario(case, stories=stories(), filings=filings or argon_filings(), groups=groups)
        if rows is not None:
            self.scenario.census = tc.census(self.scenario.folder, filings or argon_filings(), rows)
        self.seal, registry = sealed_class(self.scenario.folder)
        patch = mock.patch.object(klass, "REGISTERED_CLASS_PROMPTS", registry)
        patch.start()
        case.addCleanup(patch.stop)
        answers = {(g, d): (tc.CATEGORY if g == KEPT else tc.NO_CATEGORY) for g in (EMPTY, KEPT, OUTSIDE) for d in range(trial_c.STAGE2_DRAWS)}
        self.replay = self.scenario.replay(answers)
        self.store = os.path.join(self.scenario.folder, "loop-store")
        self.out = os.path.join(self.scenario.folder, "class-phrase.json")
        self.made: list = []

    def argv(self, *more: str) -> list[str]:
        s = self.scenario
        return ["class-phrase", "--groups", s.groups, "--window", s.window, "--replay", self.replay, "--prompt-seal", self.seal, "--out", self.out, *more]

    def send_argv(self, cap: str = "10000", *more: str) -> tuple[list[str], str]:
        marker = self.scenario.marker()
        return self.argv("--send", "--r1-marker", marker, "--panel-result", self.scenario.panel_result, "--store", self.store, "--cap-micro-usd", cap, *more), marker

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, str, str]:
        def factory(authority, env):
            self.made.append(authority)
            return transport or tc.FakeTransport(self.store, stage2=tc.chat(PHRASE, cost=CHEAP))

        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(argv, env=lambda name: None, clock=lambda: tc.CLOCK, sleep=lambda s: None, transport_factory=factory)
        result = json.loads(pathlib.Path(self.out).read_text()) if os.path.isfile(self.out) else None
        return status, result, out.getvalue(), err.getvalue()

    def sent(self, transport=None) -> tuple[int, dict | None, str, str]:
        argv, marker = self.send_argv()
        with tc.registered_marker(marker):
            return self.main(argv, transport)

    def dry(self, *more: str) -> tuple[int, dict | None, str]:
        s = self.scenario
        return s.main(s.argv("--stage2-replay", self.replay, "--link", "rank", *more))

    def record(self, result: dict, group_id: str) -> dict:
        return next(r for r in result["groups"] if r["group_id"] == group_id)


class FoldIes(unittest.TestCase):

    def test_a_token_of_4_or_more_runes_ending_in_ie_folds_to_y_and_a_shorter_one_stays(self):
        folded = trial_c.fold_ies(probe.tokens_of("therapies companies pie ties"))
        self.assertEqual(dict(folded), {"therapy": 1, "company": 1, "pie": 1, "tie": 1})

    def test_a_4_rune_token_folds(self):
        self.assertEqual(dict(trial_c.fold_ies(trial_c.collections.Counter({"abie": 2}))), {"aby": 2})

    def test_the_folded_index_meets_a_singular_query_on_a_plural_section_its_unfolded_twin_misses(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        path = tc.census(folder, [*tc.helium_filings(3), base.filing("ther", 3300, words(("therapies", 10), ("other", 10)))])
        plain, folded = trial_c.read_register(path), trial_c.read_register(path, fold=True)
        hits = []
        for register in (plain, folded):
            corpus = probe.Corpus(register["index"], register["filings"], "held")
            corpus.advance(probe.micros(tc.T))
            hits.append(trial_c.ranked(corpus, trial_c.tokens(register["index"], "therapy"), probe.micros(tc.T))[:1])
        self.assertEqual(hits, [[], ["3300"]])


class ClassRequest(unittest.TestCase):

    def test_the_body_is_stage_2s_pinned_endpoint_with_the_story_in_the_user_message(self):
        body = json.loads(klass.body_of({"system": CLASS_SYSTEM, "user": CLASS_USER}, "A helium plant stopped."))
        fixed = (body["model"], body["provider"]["order"], body["provider"]["allow_fallbacks"], body["temperature"], body["max_tokens"])
        self.assertEqual(fixed, (trial_c.STAGE2_MODEL, [trial_c.STAGE2_TAG], False, 0.0, 120))
        self.assertEqual([m["content"] for m in body["messages"]], [CLASS_SYSTEM, "Story:\n<<<STORY\nA helium plant stopped.\nSTORY>>>\n"])
        self.assertEqual(body["response_format"]["json_schema"]["schema"]["required"], ["phrase"])

    def test_the_worst_case_is_every_byte_an_input_token_plus_120_output_tokens(self):
        body = klass.body_of({"system": CLASS_SYSTEM, "user": CLASS_USER}, "A helium plant stopped.")
        self.assertEqual(klass.worst_of(body), math.ceil(len(body) * 0.05) + 58)


class ClassRead(unittest.TestCase):

    def read(self, content) -> dict:
        return klass.read_phrase("ok", tc.chat(content))

    def test_the_phrase_is_folded_lowercased_and_its_spaces_collapsed(self):
        self.assertEqual(self.read({"phrase": "  Café  ARGON gas\tusers "}), {"outcome": "ok", "phrase": "cafe argon gas users"})

    def test_3_and_12_runs_are_kept(self):
        outcomes = [self.read({"phrase": " ".join(["gas"] * n)})["outcome"] for n in (3, 12)]
        self.assertEqual(outcomes, ["ok", "ok"])

    def test_2_or_13_runs_drop_the_answer(self):
        outcomes = [self.read({"phrase": " ".join(["gas"] * n)})["outcome"] for n in (2, 13)]
        self.assertEqual(outcomes, ["schema_violation", "schema_violation"])

    def test_a_phrase_over_300_characters_drops_the_answer(self):
        self.assertEqual(self.read({"phrase": " ".join(["a" * 60] * 6)})["outcome"], "schema_violation")

    def test_a_letter_outside_ascii_that_folding_keeps_drops_the_answer(self):
        self.assertEqual(self.read({"phrase": "users of ßeta gas"})["outcome"], "schema_violation")

    def test_another_key_or_shape_drops_the_answer(self):
        contents = ({"phrase": "argon gas users", "names": []}, {"phrase": ["argon gas users"]}, ["argon gas users"], "not json")
        self.assertEqual([self.read(content)["outcome"] for content in contents], ["schema_violation", "schema_violation", "schema_violation", "unparseable"])

    def test_a_failed_call_has_no_phrase(self):
        self.assertEqual(klass.read_phrase("failed", b""), {"outcome": "failed", "phrase": None})


class ClassCommand(unittest.TestCase):

    def test_a_dry_run_plans_one_call_for_the_category_group_with_no_replayed_category_alone(self):
        case = Case(self)
        status, result, stdout, _err = case.main(case.argv())
        planned = [(one["group_id"], one["outcome"]) for one in result["phrases"]]
        self.assertEqual((status, result["mode"], case.made, planned), (0, "dry_run", [], [(EMPTY, "not_sent")]))
        self.assertEqual(json.loads(stdout)["worst_case_micro_usd"], result["phrases"][0]["worst_case"])

    def test_the_planned_call_carries_the_groups_story(self):
        case = Case(self)
        _status, result, _stdout, _err = case.main(case.argv())
        story = trial_c.chosen_firsts(case.scenario.window, {EMPTY: "category"})[0]["text"]
        body = klass.body_of({"system": CLASS_SYSTEM, "user": CLASS_USER}, story)
        self.assertEqual(result["phrases"][0]["bytes"], len(body))

    def test_a_send_stores_the_call_as_a_stage_2_row_after_a_route_read_and_reads_the_phrase(self):
        case = Case(self)
        transport = tc.FakeTransport(case.store, stage2=tc.chat(PHRASE, cost=CHEAP))
        status, result, _stdout, _err = case.sent(transport)
        db = sqlite3.connect(pathlib.Path(case.store, store_mod.DATABASE))
        stages = sorted(row[0] for row in db.execute("SELECT stage FROM requests"))
        db.close()
        one = result["phrases"][0]
        self.assertEqual((status, stages, transport.route_reads, one["phrase"], result["spent_micro_usd"]),
                         (0, ["route", "stage2"], 1, "industrial argon gas distributors", 50))

    def test_a_rerun_reads_every_answer_back_and_sends_nothing(self):
        case = Case(self)
        case.sent()
        again = tc.FakeTransport(case.store, stage2=tc.chat(PHRASE, cost=CHEAP))
        status, result, _stdout, _err = case.sent(again)
        self.assertEqual((status, again.sent, result["spent_micro_usd"], result["phrases"][0]["outcome"]), (0, [], 50, "ok"))

    def test_a_call_whose_worst_case_passes_the_cap_stops_before_it_is_sent(self):
        case = Case(self)
        transport = tc.FakeTransport(case.store, stage2=tc.chat(PHRASE, cost=CHEAP))
        argv, marker = case.send_argv("100")
        with tc.registered_marker(marker):
            status, result, _stdout, _err = case.main(argv, transport)
        self.assertEqual((status, result["stopped"]["code"], transport.sent, result["phrases"][0]["outcome"]), (8, "cost_cap_reached", [], "not_reached"))

    def test_a_send_needs_the_cap_on_the_command_line(self):
        case = Case(self)
        argv, marker = case.send_argv()
        argv = argv[: argv.index("--cap-micro-usd")]
        with tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err), result, case.made), (2, "invalid_argument", None, []))

    def test_a_send_without_a_registered_marker_opens_no_socket(self):
        case = Case(self)
        argv, _marker = case.send_argv()
        status, _result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err), case.made), (2, "r1_marker_mismatch", []))

    def test_stage_2s_own_prompt_is_not_a_class_prompt(self):
        case = Case(self)
        argv = case.argv()
        argv[argv.index(case.seal)] = case.scenario.prompt
        status, _result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err)), (2, "prompt_unregistered"))

    def test_the_registry_holds_c3_class_phrase_1s_seal_alone(self):
        self.assertEqual(set(klass.REGISTERED_CLASS_PROMPTS), {"c3-class-phrase/1"})

    def test_a_trial_c_send_on_the_loop_store_stops_on_its_pins(self):
        case = Case(self)
        case.sent()
        scenario, transport = case.scenario, tc.FakeTransport(case.store)
        scenario.store = case.store
        status, _result, err = tc.send_run(scenario, transport)
        self.assertEqual((status, tc.error_code(err), transport.sent), (8, "pins_changed", []))


class FillInTheChain(unittest.TestCase):

    def test_the_phrase_is_the_empty_groups_category_and_its_top_1_the_link(self):
        case = Case(self)
        case.sent()
        _status, plain, _err = case.dry("--fold-ies")
        status, result, _err = case.dry("--fold-ies", "--fill", case.out)
        before, after = case.record(plain, EMPTY), case.record(result, EMPTY)
        self.assertEqual((status, before["rank_rule"]["links"], after["rank_rule"]["links"]), (0, [], ["3100"]))
        self.assertEqual((after["fill"]["outcome"], after["fill"]["category"]["text"]), ("ok", "industrial argon gas distributors"))

    def test_a_group_with_a_replayed_category_keeps_it_and_gets_no_fill(self):
        case = Case(self)
        case.sent()
        _status, plain, _err = case.dry("--fold-ies")
        _status, result, _err = case.dry("--fold-ies", "--fill", case.out)
        before, after = case.record(plain, KEPT), case.record(result, KEPT)
        self.assertEqual(("fill" in after, after["rank_rule"]), (False, before["rank_rule"]))

    def test_a_group_the_file_never_asked_records_the_fill_absent_and_no_link(self):
        case = Case(self)
        case.sent()
        _status, result, _err = case.dry("--fold-ies", "--fill", case.out)
        outside = case.record(result, OUTSIDE)
        self.assertEqual((outside["fill"], outside["rank_rule"]["links"]), ({"outcome": "absent", "category": None}, []))

    def test_a_phrase_holding_a_roster_name_at_t_is_dropped_and_the_group_keeps_no_link(self):
        rows = [tc.ISSUER, tc.NAMED, tc.HELIOS, *[[2000 + i, f"Gasco{i} Holdings", f"GAS{i}", "NYSE"] for i in range(60)]]
        case = Case(self, rows=rows)
        case.sent(tc.FakeTransport(case.store, stage2=tc.chat({"phrase": "helios argon gas distributors"}, cost=CHEAP)))
        _status, result, _err = case.dry("--fold-ies", "--fill", case.out)
        empty = case.record(result, EMPTY)
        self.assertEqual((empty["fill"], empty["rank_rule"]["links"]), ({"outcome": "names_a_company", "category": None}, []))

    def test_a_dropped_answer_leaves_the_group_with_no_link(self):
        case = Case(self)
        case.sent(tc.FakeTransport(case.store, stage2=tc.chat({"phrase": "argon"}, cost=CHEAP)))
        _status, result, _err = case.dry("--fold-ies", "--fill", case.out)
        empty = case.record(result, EMPTY)
        self.assertEqual((empty["fill"], empty["rank_rule"]["links"]), ({"outcome": "schema_violation", "category": None}, []))

    def test_the_run_records_the_fold_and_the_fill_file(self):
        case = Case(self)
        case.sent()
        _status, plain, _err = case.dry()
        _status, folded, _err = case.dry("--fold-ies")
        _status, filled, _err = case.dry("--fold-ies", "--fill", case.out)
        sha = hashlib.sha256(pathlib.Path(case.out).read_bytes()).hexdigest()
        self.assertEqual(("search" in plain, folded["search"]["fold_ies"], folded["search"]["fill"]), (False, True, None))
        self.assertEqual(filled["search"]["fill"], {"sha256": sha, "prompt": "c3-class-phrase/test"})

    def test_a_dry_run_class_file_is_refused_as_input(self):
        case = Case(self)
        case.main(case.argv())
        status, result, err = case.dry("--fill", case.out)
        self.assertEqual((status, tc.error_code(err), result), (2, "fill_mismatch", None))

    def test_a_stopped_class_file_is_refused_as_input(self):
        case = Case(self)
        argv, marker = case.send_argv("100")
        with tc.registered_marker(marker):
            case.main(argv)
        status, _result, err = case.dry("--fill", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "fill_incomplete"))

    def test_a_class_file_of_another_group_list_is_refused(self):
        case = Case(self)
        case.sent()
        case.scenario.groups = tc.groups_file(case.scenario.folder, {EMPTY: "category", KEPT: "category", OUTSIDE: "not_category"}, verdict="kill")
        status, _result, err = case.dry("--fill", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "fill_mismatch"))

    def test_a_class_file_of_another_replay_is_refused(self):
        case = Case(self)
        case.sent()
        case.replay = case.scenario.replay({(g, d): tc.NO_CATEGORY for g in (EMPTY, KEPT, OUTSIDE) for d in range(trial_c.STAGE2_DRAWS)})
        status, _result, err = case.dry("--fill", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "fill_mismatch"))

    def test_fill_without_the_rank_rule_is_refused(self):
        case = Case(self)
        case.sent()
        s = case.scenario
        status, result, err = s.main(s.argv("--stage2-replay", case.replay, "--fill", case.out))
        self.assertEqual((status, tc.error_code(err), result), (2, "invalid_argument", None))

    def test_fill_beside_the_lead_is_refused(self):
        case = Case(self)
        case.sent()
        status, result, err = case.dry("--fill", case.out, "--lead")
        self.assertEqual((status, tc.error_code(err), result), (2, "invalid_argument", None))

    def test_a_send_with_the_fill_is_refused_before_any_socket(self):
        case = Case(self)
        case.sent()
        scenario = case.scenario
        made_before = len(case.made)
        status, result, err = tc.send_run(scenario, tc.FakeTransport(scenario.store), "--link", "rank", "--fill", case.out)
        self.assertEqual((status, tc.error_code(err), result, scenario.factory_calls, len(case.made)), (2, "invalid_argument", None, [], made_before))

    def test_a_send_with_the_fold_is_refused_before_any_socket(self):
        scenario = tc.Scenario(self)
        status, result, err = tc.send_run(scenario, tc.FakeTransport(scenario.store), "--link", "rank", "--fold-ies")
        self.assertEqual((status, tc.error_code(err), result, scenario.factory_calls), (2, "invalid_argument", None, []))


if __name__ == "__main__":
    unittest.main()
