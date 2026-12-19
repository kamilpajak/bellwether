"""Tests of S1 (owner answer 94.1): the lead field, the query expansion and their dry-run reader.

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
import trial_c_expand as expand
import trial_c_store as store_mod

EXPAND_SYSTEM = "You write search vocabulary.\n"
EXPAND_USER = "Kind of company: {state}\n"
TERMS = {"terms": ["Argon", "cryogenic storage", "argon", "industrial gases"]}
CHEAP = 0.00005


def sealed_expansion(folder: str) -> tuple[str, dict]:
    seal = tc.write_sealed(pathlib.Path(folder, "expand"), "s1-expand/test", {"system.txt": EXPAND_SYSTEM.encode(), "user.txt": EXPAND_USER.encode()}, True)
    return seal, {"s1-expand/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def words(*parts: tuple[str, int]) -> str:
    return " ".join(word for word, n in parts for _ in range(n))


class Expansion:
    """A tc.Scenario plus a sealed expansion prompt and a replay of the stage-2 CATEGORY for every draw."""

    def __init__(self, case: unittest.TestCase, filings: list[dict] | None = None, rows: list | None = None):
        self.scenario = tc.Scenario(case, filings=filings)
        if rows is not None:
            self.scenario.census = tc.census(self.scenario.folder, filings or tc.helium_filings(), rows)
        self.seal, registry = sealed_expansion(self.scenario.folder)
        patch = mock.patch.object(expand, "REGISTERED_EXPANSIONS", registry)
        patch.start()
        case.addCleanup(patch.stop)
        self.replay = self.scenario.replay({("g1", d): tc.CATEGORY for d in range(trial_c.STAGE2_DRAWS)})
        self.store = os.path.join(self.scenario.folder, "expand-store")
        self.out = os.path.join(self.scenario.folder, "expansion.json")
        self.made: list = []

    def argv(self, *more: str) -> list[str]:
        return ["expand", "--groups", self.scenario.groups, "--replay", self.replay, "--prompt-seal", self.seal, "--out", self.out, *more]

    def send_argv(self, cap: str = "10000", *more: str) -> tuple[list[str], str]:
        marker = self.scenario.marker()
        return self.argv("--send", "--r1-marker", marker, "--panel-result", self.scenario.panel_result, "--store", self.store, "--cap-micro-usd", cap, *more), marker

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, str, str]:
        def factory(authority, env):
            self.made.append(authority)
            return transport or tc.FakeTransport(self.store, stage2=tc.chat(TERMS, cost=CHEAP))

        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(argv, env=lambda name: None, clock=lambda: tc.CLOCK, sleep=lambda s: None, transport_factory=factory)
        result = json.loads(pathlib.Path(self.out).read_text()) if os.path.isfile(self.out) else None
        return status, result, out.getvalue(), err.getvalue()

    def sent(self, transport=None) -> tuple[int, dict | None, str, str]:
        argv, marker = self.send_argv()
        with tc.registered_marker(marker):
            return self.main(argv, transport)


class LeadField(unittest.TestCase):

    def test_the_lead_is_the_first_500_runs_folded_as_a_whole_section_is(self):
        text = words(("Hospitals", 499), ("clinic", 1), ("surgery", 100))
        self.assertEqual(trial_c.lead_of(text), {"hospital": 499, "clinic": 1})

    def test_a_section_shorter_than_the_lead_is_its_own_lead(self):
        text = "Acute care hospitals and outpatient surgery."
        self.assertEqual(trial_c.lead_of(text), probe.tokens_of(text))

    def test_the_lead_index_is_built_only_when_asked(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        path = tc.census(folder, tc.helium_filings(3))
        plain, lead = trial_c.read_register(path), trial_c.read_register(path, lead=True)
        self.assertEqual((plain["index"].lead, len(lead["index"].lead.length)), (None, 3))

    def test_the_whole_section_field_scores_order_the_filers_as_the_registered_search(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        filings = [*tc.helium_filings(12), base.filing("tie", 1990, tc.helium_text(45))]
        register = trial_c.read_register(tc.census(folder, filings), lead=True)
        corpus = probe.Corpus(register["index"], register["filings"], "held")
        corpus.advance(probe.micros(tc.T))
        query = trial_c.collections.Counter(dict.fromkeys(probe.tokens_of(" ".join(tc.KEYWORDS)), 1))
        with mock.patch.object(trial_c, "LEAD_WEIGHT", 0.0):
            self.assertEqual(trial_c.lead_ranked(corpus, query), trial_c.ranked(corpus, query, probe.micros(tc.T)))

    def test_with_the_lead_a_section_that_opens_on_the_term_outranks_an_equal_one_that_ends_on_it(self):
        late = words(("other", 520), ("helium", 5), ("cryogenics", 1))
        early = words(("helium", 5), ("cryogenics", 1), ("other", 520))
        filings = [base.filing("late", 2000, late), base.filing("early", 2001, early)]
        plain = self.top(filings)
        lead = self.top(filings, "--lead")
        self.assertEqual((plain[:2], lead[:2]), (["2000", "2001"], ["2001", "2000"]))

    def top(self, filings: list[dict], *more: str) -> list[str]:
        scenario = tc.Scenario(self, filings=filings)
        replay = scenario.replay({("g1", d): tc.CATEGORY for d in range(trial_c.STAGE2_DRAWS)})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay, "--link", "rank", *more))
        self.assertEqual(status, 0)
        return result["groups"][0]["draws"][0]["categories"][0]["category"]

    def test_a_run_without_the_options_records_no_search_block(self):
        scenario = tc.Scenario(self)
        replay = scenario.replay({("g1", d): tc.CATEGORY for d in range(trial_c.STAGE2_DRAWS)})
        _status, plain, _err = scenario.main(scenario.argv("--stage2-replay", replay, "--link", "rank"))
        _status, lead, _err = scenario.main(scenario.argv("--stage2-replay", replay, "--link", "rank", "--lead"))
        self.assertEqual(("search" in plain, lead["search"]["lead_tokens"], lead["search"]["expansion_sha256"]), (False, 500, None))

    def test_a_send_with_the_lead_is_refused_before_any_socket(self):
        scenario = tc.Scenario(self)
        status, result, err = tc.send_run(scenario, tc.FakeTransport(scenario.store), "--lead")
        self.assertEqual((status, tc.error_code(err), result, scenario.factory_calls), (2, "invalid_argument", None, []))


class ExpansionRequest(unittest.TestCase):

    def test_the_body_is_stage_2s_pinned_endpoint_with_the_phrase_alone_in_the_user_message(self):
        body = json.loads(expand.body_of({"system": EXPAND_SYSTEM, "user": EXPAND_USER}, "hospital operators"))
        fixed = (body["model"], body["provider"]["order"], body["provider"]["allow_fallbacks"], body["temperature"], body["max_tokens"])
        self.assertEqual(fixed, (trial_c.STAGE2_MODEL, [trial_c.STAGE2_TAG], False, 0.0, 300))
        self.assertEqual([m["content"] for m in body["messages"]], [EXPAND_SYSTEM, "Kind of company: hospital operators\n"])
        self.assertEqual(body["response_format"]["json_schema"]["schema"]["required"], ["terms"])

    def test_the_worst_case_is_every_byte_an_input_token_plus_300_output_tokens(self):
        body = expand.body_of({"system": EXPAND_SYSTEM, "user": EXPAND_USER}, "hospital operators")
        self.assertEqual(expand.worst_of(body), math.ceil(len(body) * 0.05) + 144)


class ExpansionRead(unittest.TestCase):

    def read(self, content) -> dict:
        return expand.read_terms("ok", tc.chat(content))

    def test_terms_are_folded_lowercased_and_kept_once(self):
        self.assertEqual(self.read({"terms": ["Café supply", "cafe supply", " Argon "]}), {"outcome": "ok", "terms": ["cafe supply", "argon"]})

    def test_more_than_15_terms_drop_the_answer(self):
        self.assertEqual(self.read({"terms": [f"term{n}" for n in range(16)]})["outcome"], "schema_violation")

    def test_a_term_of_5_runs_drops_the_answer(self):
        self.assertEqual(self.read({"terms": ["one two three four five"]})["outcome"], "schema_violation")

    def test_another_key_or_shape_drops_the_answer(self):
        outcomes = [self.read(content)["outcome"] for content in ({"terms": ["a"], "names": []}, {"terms": "argon"}, ["argon"], "not json")]
        self.assertEqual(outcomes, ["schema_violation", "schema_violation", "schema_violation", "unparseable"])

    def test_a_failed_call_has_no_terms(self):
        self.assertEqual(expand.read_terms("failed", b""), {"outcome": "failed", "terms": []})

    def test_runs_spelling_a_roster_name_are_dropped_and_the_rest_of_the_term_kept(self):
        keys = trial_c.keys_by_first(["Acme Widgets Inc", "Helios Inc"])
        kept, dropped = expand.drop_names(["helios gas supply", "acme widgets", "industrial gases", "acme tools"], keys)
        self.assertEqual((kept, dropped), (["gas supply", "industrial gases", "acme tools"], ["helios", "acme", "widgets"]))


class ExpandCommand(unittest.TestCase):

    def test_a_dry_run_plans_one_call_per_phrase_and_builds_no_transport(self):
        case = Expansion(self)
        status, result, stdout, _err = case.main(case.argv())
        one = result["phrases"]
        self.assertEqual((status, result["mode"], case.made, len(one), one[0]["phrase"], one[0]["outcome"]), (0, "dry_run", [], 1, "Users of liquid helium.", "not_sent"))
        self.assertEqual(json.loads(stdout)["worst_case_micro_usd"], one[0]["worst_case"])

    def test_a_send_stores_each_call_as_a_stage_2_row_after_a_route_read_and_reads_the_terms(self):
        case = Expansion(self)
        transport = tc.FakeTransport(case.store, stage2=tc.chat(TERMS, cost=CHEAP))
        status, result, _stdout, _err = case.sent(transport)
        db = sqlite3.connect(pathlib.Path(case.store, store_mod.DATABASE))
        stages = sorted(row[0] for row in db.execute("SELECT stage FROM requests"))
        db.close()
        terms = result["phrases"][0]["terms"]
        self.assertEqual((status, stages, transport.route_reads, terms, result["spent_micro_usd"]), (0, ["route", "stage2"], 1, ["argon", "cryogenic storage", "industrial gases"], 50))

    def test_a_rerun_reads_every_answer_back_and_sends_nothing(self):
        case = Expansion(self)
        case.sent()
        again = tc.FakeTransport(case.store, stage2=tc.chat(TERMS, cost=CHEAP))
        status, result, _stdout, _err = case.sent(again)
        self.assertEqual((status, again.sent, result["spent_micro_usd"], result["phrases"][0]["outcome"]), (0, [], 50, "ok"))

    def test_a_call_whose_worst_case_passes_the_cap_stops_before_it_is_sent(self):
        case = Expansion(self)
        transport = tc.FakeTransport(case.store, stage2=tc.chat(TERMS, cost=CHEAP))
        argv, marker = case.send_argv("100")
        with tc.registered_marker(marker):
            status, result, _stdout, _err = case.main(argv, transport)
        self.assertEqual((status, result["stopped"]["code"], transport.sent, result["phrases"][0]["outcome"]), (8, "cost_cap_reached", [], "not_reached"))

    def test_a_send_needs_the_cap_on_the_command_line(self):
        case = Expansion(self)
        argv, marker = case.send_argv()
        argv = argv[: argv.index("--cap-micro-usd")]
        with tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err), result, case.made), (2, "invalid_argument", None, []))

    def test_a_send_without_a_registered_marker_opens_no_socket(self):
        case = Expansion(self)
        argv, _marker = case.send_argv()
        status, _result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err), case.made), (2, "r1_marker_mismatch", []))

    def test_stage_2s_own_prompt_is_not_an_expansion_prompt(self):
        case = Expansion(self)
        argv = case.argv()
        argv[argv.index(case.seal)] = case.scenario.prompt
        status, _result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err)), (2, "prompt_unregistered"))

    def test_a_trial_c_send_on_an_expansion_store_stops_on_its_pins(self):
        case = Expansion(self)
        case.sent()
        scenario, transport = case.scenario, tc.FakeTransport(case.store)
        scenario.store = case.store
        status, _result, err = tc.send_run(scenario, transport)
        self.assertEqual((status, tc.error_code(err), transport.sent), (8, "pins_changed", []))


class ExpansionInTheChain(unittest.TestCase):

    def dry(self, case: Expansion, *more: str) -> tuple[int, dict | None, str]:
        scenario = case.scenario
        return scenario.main(scenario.argv("--stage2-replay", case.replay, "--link", "rank", *more))

    def test_the_terms_join_the_query_and_reach_a_filer_the_keywords_miss(self):
        filings = [*tc.helium_filings(12), base.filing("argon", 3100, words(("argon", 30), ("other", 30)))]
        case = Expansion(self, filings=filings)
        case.sent()
        _status, plain, _err = self.dry(case)
        status, result, _err = self.dry(case, "--expansion", case.out)
        before, after = (r["groups"][0]["draws"][0]["categories"][0] for r in (plain, result))
        self.assertEqual((status, "3100" in before["top10"], "3100" in after["top10"], "argon" in after["tokens"]), (0, False, True, True))
        self.assertEqual(after["expansion"], {"outcome": "ok", "terms": ["argon", "cryogenic storage", "industrial gases"], "dropped_name_runs": []})

    def test_a_term_spelling_a_roster_name_at_t_loses_those_runs(self):
        rows = [tc.ISSUER, tc.NAMED, tc.HELIOS, *[[2000 + i, f"Gasco{i} Holdings", f"GAS{i}", "NYSE"] for i in range(60)]]
        case = Expansion(self, rows=rows)
        named = tc.FakeTransport(case.store, stage2=tc.chat({"terms": ["helios argon", "industrial gases"]}, cost=CHEAP))
        case.sent(named)
        _status, result, _err = self.dry(case, "--expansion", case.out)
        category = result["groups"][0]["draws"][0]["categories"][0]
        self.assertEqual((category["expansion"]["terms"], category["expansion"]["dropped_name_runs"], "helio" in category["tokens"]), (["argon", "industrial gases"], ["helios"], False))

    def test_a_dry_run_expansion_is_refused_as_input(self):
        case = Expansion(self)
        case.main(case.argv())
        status, result, err = self.dry(case, "--expansion", case.out)
        self.assertEqual((status, tc.error_code(err), result), (2, "expansion_mismatch", None))

    def test_a_stopped_expansion_is_refused_as_input(self):
        case = Expansion(self)
        argv, marker = case.send_argv("100")
        with tc.registered_marker(marker):
            case.main(argv)
        status, _result, err = self.dry(case, "--expansion", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "expansion_incomplete"))

    def test_an_expansion_of_another_group_list_is_refused(self):
        case = Expansion(self)
        case.sent()
        scenario = case.scenario
        scenario.groups = tc.groups_file(scenario.folder, {"g1": "category"}, verdict="kill")
        status, _result, err = self.dry(case, "--expansion", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "expansion_mismatch"))

    def test_a_category_the_expansion_never_saw_is_refused(self):
        case = Expansion(self)
        case.sent()
        other = {"answer": "category", "categories": [{"text": "Buyers of argon.", "keywords": tc.KEYWORDS}]}
        case.replay = case.scenario.replay({("g1", d): other for d in range(trial_c.STAGE2_DRAWS)})
        status, _result, err = self.dry(case, "--expansion", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "expansion_missing"))

    def test_a_send_with_an_expansion_is_refused_before_any_socket(self):
        case = Expansion(self)
        case.sent()
        scenario = case.scenario
        made_before = len(case.made)
        status, result, err = tc.send_run(scenario, tc.FakeTransport(scenario.store), "--expansion", case.out)
        self.assertEqual((status, tc.error_code(err), result, scenario.factory_calls, len(case.made)), (2, "invalid_argument", None, [], made_before))


if __name__ == "__main__":
    unittest.main()
