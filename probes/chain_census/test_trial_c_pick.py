"""Tests of search-loop idea R1 (`search-loop/r1/RULE.md`): the pick pool of the dry chain, the pick call and the
dry run's `--pick`.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import hashlib
import io
import json
import math
import os
import pathlib
import sqlite3
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import probe
import test_trial_a as base
import test_trial_c as tc
import trial_c
import trial_c_pick as pick
import trial_c_store as store_mod

PICK_SYSTEM = "You pick one candidate.\n"
PICK_USER = "Story:\n<<<STORY\n{story}\nSTORY>>>\nCategory: {category}\nCandidates:\n{candidates}\n"
CHEAP = 0.00005
ARGON = {"text": "Users of argon.", "keywords": ["argon", "argon gas", "inert gas", "welding gas", "noble gas"]}
TWO = {"answer": "category", "categories": [ARGON]}
ENTRY = {"story": "A plant stopped.", "text": "Users of argon.",
         "candidates": [{"nn": "01", "cik": "2000", "text": "We sell argon."}, {"nn": "02", "cik": "2001", "text": "We weld."}]}


def sealed_pick(folder: str, user: str = PICK_USER) -> tuple[str, dict]:
    seal = tc.write_sealed(pathlib.Path(folder, "pick"), "r1-pick/test", {"system.txt": PICK_SYSTEM.encode(), "user.txt": user.encode()}, True)
    return seal, {"r1-pick/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def keys(rows: list) -> dict:
    return pick.mask_keys(probe.Roster({"valid_at": base.EARLY, "observed_at": base.EARLY, "rows": rows}), {"2000", "2001"})


class PickTransport(tc.FakeTransport):
    """Stage-2 answers chosen per request by the category text the body carries."""

    def __init__(self, store_root: str, by_text: dict[str, dict]):
        super().__init__(store_root)
        self.by_text = by_text

    def send(self, endpoint: str, body: bytes) -> store_mod.Answer:
        if endpoint == store_mod.STAGE2_ENDPOINT:
            user = json.loads(body)["messages"][1]["content"]
            self.stage2 = next(tc.chat(answer, cost=CHEAP) for text, answer in self.by_text.items() if f"Category: {text}\n" in user)
        return super().send(endpoint, body)


LONG_STORY = tc.STORY + " " + " ".join(f"tail{n}" for n in range(500))


class Case:
    """One `category` group g1: draw 0 replays helium (CIK 2000 + i has rank i + 1), draw 1 replays helium or argon;
    with `outside`, a `not_category` group g9 replaying helium on both draws."""

    def __init__(self, case: unittest.TestCase, second: dict = tc.CATEGORY, filings: list[dict] | None = None, rows: list | None = None,
                 outside: bool = False):
        argon = [base.filing(f"a{i}", 3100 + i, " ".join(["argon"] * (20 - i) + ["other"] * 40)) for i in range(3)]
        stories = [base.story("g1", 1, LONG_STORY, major=0.5)] + ([base.story("g9", 2, "A helium note. " + base.FILLER, at=base.LATER, major=0.5)] if outside else [])
        groups = {"g1": "category"} | ({"g9": "not_category"} if outside else {})
        self.scenario = tc.Scenario(case, stories=stories, filings=filings or [*tc.helium_filings(40), *argon], groups=groups)
        if rows is not None:
            self.scenario.census = tc.census(self.scenario.folder, filings or [*tc.helium_filings(40), *argon], rows)
        self.seal, registry = sealed_pick(self.scenario.folder)
        patch = mock.patch.object(pick, "REGISTERED_PICK_PROMPTS", registry)
        patch.start()
        case.addCleanup(patch.stop)
        self.replay = self.scenario.replay({("g1", 0): tc.CATEGORY, ("g1", 1): second, **({("g9", d): tc.CATEGORY for d in range(2)} if outside else {})})
        self.pool = os.path.join(self.scenario.folder, "pool.json")
        self.store = os.path.join(self.scenario.folder, "loop-store")
        self.out = os.path.join(self.scenario.folder, "pick.json")
        self.made: list = []

    def dry(self, *more: str) -> tuple[int, dict | None, str]:
        s = self.scenario
        return s.main(s.argv("--stage2-replay", self.replay, "--link", "rank", *more))

    def pooled(self) -> dict:
        status, _result, err = self.dry("--pick-pool", self.pool)
        assert status == 0, err
        return json.loads(pathlib.Path(self.pool).read_text())

    def argv(self, *more: str) -> list[str]:
        return ["pick", "--pool", self.pool, "--groups", self.scenario.groups, "--prompt-seal", self.seal, "--out", self.out, *more]

    def send_argv(self, cap: str = "100000") -> tuple[list[str], str]:
        marker = self.scenario.marker()
        return self.argv("--send", "--r1-marker", marker, "--panel-result", self.scenario.panel_result, "--store", self.store, "--cap-micro-usd", cap), marker

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, str, str]:
        def factory(authority, env):
            self.made.append(authority)
            return transport or tc.FakeTransport(self.store, stage2=tc.chat({"pick": "03"}, cost=CHEAP))

        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(argv, env=lambda name: None, clock=lambda: tc.CLOCK, sleep=lambda s: None, transport_factory=factory)
        result = json.loads(pathlib.Path(self.out).read_text()) if os.path.isfile(self.out) else None
        return status, result, out.getvalue(), err.getvalue()

    def sent(self, transport=None, cap: str = "100000") -> tuple[int, dict | None, str, str]:
        argv, marker = self.send_argv(cap)
        with tc.registered_marker(marker):
            return self.main(argv, transport)

    def g1(self, result: dict) -> dict:
        return next(r for r in result["groups"] if r["group_id"] == "g1")


class PickPrompt(unittest.TestCase):

    def test_a_user_file_without_the_candidates_placeholder_is_refused(self):
        case = Case(self)
        seal, registry = sealed_pick(os.path.join(case.scenario.folder, "other"), "Story: {story}\nCategory: {category}\n")
        with mock.patch.object(pick, "REGISTERED_PICK_PROMPTS", registry):
            with self.assertRaises(probe.Refused) as caught:
                pick.load_prompt(seal)
        self.assertEqual(caught.exception.code, "prompt_mismatch")

    def test_a_placeholder_written_inside_the_story_is_not_filled(self):
        entry = ENTRY | {"story": "Quote {category} as written."}
        self.assertIn("Quote {category} as written.", pick.user_of(PICK_USER, entry))

    def test_each_candidate_is_its_number_line_then_its_text(self):
        self.assertEqual(pick.candidates_text(ENTRY), "Candidate 01\nWe sell argon.\n\nCandidate 02\nWe weld.")

    def test_the_body_is_stage_2s_pinned_endpoint_at_temperature_0_with_the_lists_numbers_and_none_as_the_enum(self):
        body = json.loads(pick.body_of({"system": PICK_SYSTEM, "user": PICK_USER}, ENTRY))
        fixed = (body["model"], body["provider"]["order"], body["provider"]["allow_fallbacks"], body["temperature"], body["max_tokens"])
        schema = body["response_format"]["json_schema"]
        self.assertEqual(fixed, (trial_c.STAGE2_MODEL, [trial_c.STAGE2_TAG], False, 0.0, 16))
        self.assertEqual((schema["strict"], schema["schema"]["properties"]["pick"]["enum"]), (True, ["01", "02", "none"]))

    def test_the_worst_case_is_every_byte_an_input_token_plus_16_output_tokens(self):
        body = pick.body_of({"system": PICK_SYSTEM, "user": PICK_USER}, ENTRY)
        self.assertEqual(pick.worst_of(body), math.ceil(len(body) * 0.05) + 8)


class PickRead(unittest.TestCase):

    def read(self, content) -> dict:
        return pick.read_pick("ok", tc.chat(content), ENTRY)

    def test_a_number_on_the_list_gives_its_cik(self):
        self.assertEqual(self.read({"pick": "02"}), {"outcome": "ok", "pick": "02", "cik": "2001"})

    def test_none_gives_no_cik(self):
        self.assertEqual(self.read({"pick": "none"}), {"outcome": "ok", "pick": "none", "cik": None})

    def test_a_number_off_the_list_another_key_or_another_shape_drops_the_answer(self):
        contents = ({"pick": "03"}, {"pick": "1"}, {"pick": "01", "why": "x"}, {"pick": 1}, ["01"], "not json")
        self.assertEqual([self.read(content)["outcome"] for content in contents], ["schema_violation"] * 5 + ["unparseable"])

    def test_a_failed_call_has_no_pick(self):
        self.assertEqual(pick.read_pick("failed", b"", ENTRY), {"outcome": "failed", "pick": None, "cik": None})


class Mask(unittest.TestCase):

    ROWS = [[2000, "Argonaut Gas Holdings Inc", "ARGO", "NYSE"], [2001, "AT&T Inc", "T", "NYSE"], [3000, "Weldco Corp", "WLD", "NYSE"]]

    def test_the_name_its_possessive_and_its_ticker_are_masked_and_legal_words_are_not(self):
        text = "Argonaut Gas Holdings Inc. (NYSE: ARGO) is a gas company; Argonaut's plants sell argon."
        self.assertEqual(pick.head_of(text, keys(self.ROWS)), "[COMPANY] [COMPANY] Holdings Inc. (NYSE: [COMPANY]) is a [COMPANY] company; [COMPANY] plants sell argon.")

    def test_another_companys_name_and_ticker_stay(self):
        self.assertEqual(pick.head_of("Weldco Corp (WLD) buys from us.", keys(self.ROWS)), "Weldco Corp (WLD) buys from us.")

    def test_a_short_run_is_masked_only_as_the_whole_name_and_a_one_letter_ticker_never(self):
        self.assertEqual(pick.head_of("AT&T is at T street.", keys(self.ROWS)), "[COMPANY] is at T street.")

    def test_only_the_first_80_words_are_kept(self):
        self.assertEqual(pick.head_of(" ".join(f"w{n}" for n in range(100)), keys(self.ROWS)).split(), [f"w{n}" for n in range(80)])

    def test_a_co_filers_name_is_masked_too(self):
        self.assertEqual(pick.head_of("AT&T and Argonaut", keys(self.ROWS)), "[COMPANY] and [COMPANY]")


class PoolInTheChain(unittest.TestCase):

    def test_one_list_per_distinct_category_with_the_top_30_after_the_exclusions_in_rank_order(self):
        case = Case(self)
        lists = case.pooled()["lists"]
        ciks = [one["cik"] for one in lists[0]["candidates"]]
        self.assertEqual((len(lists), lists[0]["text"], ciks), (1, "Users of liquid helium.", [str(2000 + i) for i in range(30)]))
        self.assertEqual([one["nn"] for one in lists[0]["candidates"]][::29], ["01", "30"])

    def test_two_categories_give_two_lists(self):
        case = Case(self, second=TWO)
        self.assertEqual([one["text"] for one in case.pooled()["lists"]], ["Users of liquid helium.", "Users of argon."])

    def test_the_story_is_cut_at_3000_characters(self):
        case = Case(self)
        story = trial_c.chosen_firsts(case.scenario.window, {"g1": "category"})[0]["text"]
        self.assertEqual((len(story) > 3000, case.pooled()["lists"][0]["story"]), (True, story[:3000]))

    def test_a_not_category_group_has_no_list_and_keeps_its_top_1(self):
        case = Case(self, outside=True)
        _status, plain, _err = case.dry()
        groups = [one["group_id"] for one in case.pooled()["lists"]]
        _status, picked, _err = PickInTheChain.picked(None, case, {"Users of liquid helium.": {"pick": "05"}})
        g9 = lambda result: next(r for r in result["groups"] if r["group_id"] == "g9")["rank_rule"]
        self.assertEqual((groups, g9(picked)), (["g1"], g9(plain)))

    def test_a_co_filers_name_in_the_section_is_masked(self):
        co = base.filing("h0", 2000, "Gasco1 Holdings and Gasco7 Holdings sell helium " + tc.helium_text(50), ciks=["2000", "2001"])
        case = Case(self, filings=[co, *tc.helium_filings(40)[2:]])
        own = next(one for one in case.pooled()["lists"][0]["candidates"] if one["cik"] == "2000")
        self.assertEqual(own["text"].split()[:5], ["[COMPANY]", "Holdings", "and", "Gasco7", "Holdings"])

    def test_a_story_named_filer_is_never_a_candidate(self):
        named = base.filing("borealis", 1002, tc.helium_text(60), held_at=base.EARLY)
        case = Case(self, filings=[named, *tc.helium_filings(40)])
        ciks = [one["cik"] for one in case.pooled()["lists"][0]["candidates"]]
        self.assertEqual(("1002" in ciks, ciks[0]), (False, "2000"))

    def test_each_candidate_text_is_its_section_head_with_its_own_name_masked(self):
        filings = [base.filing("h0", 2000, "Gasco0 Holdings sells helium " + tc.helium_text(50), held_at=base.EARLY), *tc.helium_filings(40)[1:]]
        case = Case(self, filings=filings)
        own = next(one for one in case.pooled()["lists"][0]["candidates"] if one["cik"] == "2000")
        self.assertEqual(own["text"].split()[:4], ["[COMPANY]", "Holdings", "sells", "helium"])

    def test_the_pool_run_keeps_the_rank_rule_of_the_plain_run(self):
        case = Case(self, second=TWO)
        _status, plain, _err = case.dry()
        _status, pooled, _err = case.dry("--pick-pool", case.pool)
        self.assertEqual((case.g1(pooled)["rank_rule"], "search" in pooled), (case.g1(plain)["rank_rule"], False))

    def test_a_group_with_no_category_has_no_list(self):
        case = Case(self)
        case.replay = case.scenario.replay({("g1", 0): tc.NO_CATEGORY, ("g1", 1): tc.NO_CATEGORY})
        self.assertEqual(case.pooled()["lists"], [])

    def test_the_pool_records_its_header(self):
        case = Case(self)
        header = case.pooled()["header"]
        self.assertEqual((header["pool"], header["story_chars"], header["words"], header["fold_ies"], header["fill_sha256"]), (30, 3000, 80, False, None))


class PickCommand(unittest.TestCase):

    def test_a_dry_run_plans_one_call_per_list_and_opens_no_socket(self):
        case = Case(self, second=TWO)
        case.pooled()
        status, result, stdout, _err = case.main(case.argv())
        self.assertEqual((status, result["mode"], case.made, [one["outcome"] for one in result["picks"]]), (0, "dry_run", [], ["not_sent", "not_sent"]))
        self.assertEqual(json.loads(stdout)["worst_case_micro_usd"], sum(one["worst_case"] for one in result["picks"]))

    def test_a_send_stores_the_call_as_a_stage_2_row_after_a_route_read_and_reads_the_pick(self):
        case = Case(self)
        case.pooled()
        transport = tc.FakeTransport(case.store, stage2=tc.chat({"pick": "03"}, cost=CHEAP))
        status, result, _stdout, _err = case.sent(transport)
        db = sqlite3.connect(pathlib.Path(case.store, store_mod.DATABASE))
        stages = sorted(row[0] for row in db.execute("SELECT stage FROM requests"))
        db.close()
        one = result["picks"][0]
        self.assertEqual((status, stages, transport.route_reads, one["pick"], one["cik"], result["spent_micro_usd"]), (0, ["route", "stage2"], 1, "03", "2002", 50))

    def test_a_rerun_reads_every_answer_back_and_sends_nothing(self):
        case = Case(self)
        case.pooled()
        case.sent()
        again = tc.FakeTransport(case.store, stage2=tc.chat({"pick": "03"}, cost=CHEAP))
        status, result, _stdout, _err = case.sent(again)
        self.assertEqual((status, again.sent, result["spent_micro_usd"], result["picks"][0]["cik"]), (0, [], 50, "2002"))

    def test_a_call_whose_worst_case_passes_the_cap_stops_before_it_is_sent(self):
        case = Case(self)
        case.pooled()
        transport = tc.FakeTransport(case.store, stage2=tc.chat({"pick": "03"}, cost=CHEAP))
        status, result, _stdout, _err = case.sent(transport, cap="100")
        self.assertEqual((status, result["stopped"]["code"], transport.sent, result["picks"][0]["outcome"]), (8, "cost_cap_reached", [], "not_reached"))

    def test_a_send_needs_the_cap_on_the_command_line(self):
        case = Case(self)
        case.pooled()
        argv, marker = case.send_argv()
        argv = argv[: argv.index("--cap-micro-usd")]
        with tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv)
        self.assertEqual((status, tc.error_code(err), result, case.made), (2, "invalid_argument", None, []))

    def test_a_pool_of_another_group_list_is_refused(self):
        case = Case(self)
        case.pooled()
        case.scenario.groups = tc.groups_file(case.scenario.folder, {"g1": "category"}, verdict="kill")
        status, _result, _stdout, err = case.main(case.argv())
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))

    def test_a_pool_whose_list_was_edited_is_refused(self):
        case = Case(self)
        pool = case.pooled()
        pool["lists"][0]["candidates"][0]["cik"] = "9999"
        pathlib.Path(case.pool).write_text(json.dumps(pool))
        status, _result, _stdout, err = case.main(case.argv())
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))

    def primed(self, **changed) -> tuple[int, dict | None, str]:
        """The loop store's first run is another purpose's on the pick's shared pins, `changed` aside."""
        case = Case(self)
        case.pooled()
        argv, marker = case.send_argv()
        shared = {"model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_TAG,
                  "price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE], "groups_sha256": tc.digest_of(case.scenario.folder, "groups.ndjson"),
                  "r1_marker": hashlib.sha256(pathlib.Path(marker).read_bytes()).hexdigest()}
        store = store_mod.Store(case.store)
        store_mod.Sender(store, None, "run-0", None, lambda: tc.CLOCK, lambda s: None).start({"purpose": "c3-class-phrase/1", "prompt_pair_sha256": "x", **shared, **changed})
        store.close()
        with tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv)
        return status, result, err

    def test_a_pick_after_another_purpose_on_the_same_shared_pins_starts(self):
        status, result, _err = self.primed()
        self.assertEqual((status, result["stopped"], result["picks"][0]["cik"]), (0, None, "2002"))

    def test_a_pick_after_another_purpose_on_another_shared_pin_stops_before_any_call(self):
        status, result, err = self.primed(model="another/model")
        self.assertEqual((status, tc.error_code(err), result), (8, "pins_changed", None))

    def test_a_second_pool_on_the_same_store_is_its_own_purpose(self):
        case = Case(self)
        case.pooled()
        case.sent()
        case.replay = case.scenario.replay({("g1", 0): tc.CATEGORY, ("g1", 1): TWO})
        case.pooled()
        status, result, _stdout, _err = case.sent()
        self.assertEqual((status, len(result["picks"])), (0, 2))

    def test_the_registry_holds_r1_pick_1s_and_r3_pick_1s_seals_alone(self):
        want = {"r1-pick/1": "e2b058e34108a2799180220494c33ba602bb25f8a458bc6267c6986650bdebcf",
                "r3-pick/1": "28fc2537af4a7a0ad756f789840e0e03e696cd0983502de8be824a76f9306f91"}
        self.assertEqual(pick.REGISTERED_PICK_PROMPTS, want)

    def test_r3_pick_1_names_its_own_purpose_and_response_and_r1s_stay(self):
        roles = (pick.role_of("r3-pick/1"), pick.role_of("r1-pick/1"), pick.role_of("r1-pick/test"))
        self.assertEqual(roles, (("r3-pick/1", "r3_pick_1"), ("r1-pick/1", "r1_pick_1"), ("r1-pick/1", "r1_pick_1")))

    def test_r1_pick_1s_seal_is_recorded(self):
        self.assertRegex(pick.REGISTERED_PICK_PROMPTS["r1-pick/1"] or "", "^[0-9a-f]{64}$")


class PickInTheChain(unittest.TestCase):

    def picked(self, case: Case, by_text: dict[str, dict]) -> tuple[int, dict | None, str]:
        case.pooled()
        status, _result, _stdout, err = case.sent(PickTransport(case.store, by_text))
        assert status == 0, err
        return case.dry("--pick", case.out)

    def test_the_picked_filer_is_the_link_in_place_of_the_top_1(self):
        case = Case(self)
        status, result, _err = self.picked(case, {"Users of liquid helium.": {"pick": "05"}})
        rule = case.g1(result)["rank_rule"]
        self.assertEqual((status, rule["links"], [(row["pick"], row["cik"]) for row in rule["pick"]]), (0, ["2004"], [("05", "2004")]))

    def test_none_is_no_link(self):
        case = Case(self)
        _status, result, _err = self.picked(case, {"Users of liquid helium.": {"pick": "none"}})
        self.assertEqual(case.g1(result)["rank_rule"]["links"], [])

    def test_a_dropped_answer_is_no_link(self):
        case = Case(self)
        _status, result, _err = self.picked(case, {"Users of liquid helium.": {"pick": "31"}})
        rule = case.g1(result)["rank_rule"]
        self.assertEqual((rule["links"], rule["pick"][0]["outcome"]), ([], "schema_violation"))

    def test_two_lists_link_the_union_of_their_picks(self):
        case = Case(self, second=TWO)
        _status, result, _err = self.picked(case, {"Users of liquid helium.": {"pick": "02"}, "Users of argon.": {"pick": "01"}})
        self.assertEqual(case.g1(result)["rank_rule"]["links"], ["2001", "3100"])

    def test_the_run_records_the_pick_file(self):
        case = Case(self)
        _status, result, _err = self.picked(case, {"Users of liquid helium.": {"pick": "02"}})
        sha = hashlib.sha256(pathlib.Path(case.out).read_bytes()).hexdigest()
        self.assertEqual(result["search"], {"lead_tokens": None, "lead_weight": None, "expansion_sha256": None, "expansion_prompt": None,
                                            "fold_ies": False, "fill": None, "pick": {"sha256": sha, "prompt": "r1-pick/test"}})

    def test_a_pick_file_of_another_replay_is_refused_even_when_the_lists_are_the_same(self):
        case = Case(self)
        case.pooled()
        case.sent()
        case.replay = case.scenario.replay({("g1", 0): tc.CATEGORY, ("g1", 1): tc.CATEGORY, ("g8", 0): tc.NO_CATEGORY})
        os.remove(case.scenario.out)
        status, result, err = case.dry("--pick", case.out)
        self.assertEqual((status, tc.error_code(err), result), (2, "pick_mismatch", None))

    def test_a_pick_file_without_a_lists_answer_is_refused(self):
        case = Case(self)
        case.pooled()
        case.sent()
        result = json.loads(pathlib.Path(case.out).read_text())
        result["picks"] = []
        pathlib.Path(case.out).write_text(json.dumps(result))
        status, _result, err = case.dry("--pick", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "pick_mismatch"))

    def test_a_pick_file_answering_a_list_the_run_does_not_rank_is_refused(self):
        case = Case(self)
        case.pooled()
        case.sent()
        result = json.loads(pathlib.Path(case.out).read_text())
        result["picks"].append(result["picks"][0] | {"list_sha256": "0" * 64})
        pathlib.Path(case.out).write_text(json.dumps(result))
        status, _result, err = case.dry("--pick", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "pick_mismatch"))

    def test_a_dry_run_pick_file_is_refused(self):
        case = Case(self)
        case.pooled()
        case.main(case.argv())
        status, _result, err = case.dry("--pick", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "pick_mismatch"))

    def test_a_stopped_pick_file_is_refused(self):
        case = Case(self)
        case.pooled()
        case.sent(cap="100")
        status, _result, err = case.dry("--pick", case.out)
        self.assertEqual((status, tc.error_code(err)), (2, "pick_incomplete"))

    def test_pick_without_the_rank_rule_is_refused(self):
        case = Case(self)
        s = case.scenario
        status, result, err = s.main(s.argv("--stage2-replay", case.replay, "--pick-pool", case.pool))
        self.assertEqual((status, tc.error_code(err), result), (2, "invalid_argument", None))

    def test_a_send_with_the_pick_pool_is_refused_before_any_socket(self):
        case = Case(self)
        scenario = case.scenario
        status, result, err = tc.send_run(scenario, tc.FakeTransport(scenario.store), "--link", "rank", "--pick-pool", case.pool)
        self.assertEqual((status, tc.error_code(err), result, scenario.factory_calls), (2, "invalid_argument", None, []))


if __name__ == "__main__":
    unittest.main()
