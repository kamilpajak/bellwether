"""Tests of `probe.py` and `export.py` on synthetic fixtures; no store, no network.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import sqlite3
import tempfile
import typing
import unittest
from unittest import mock

import export
import probe

OPTIONS = {
    probe.SIGNIFICANCE: ["none", "minor", "major", "critical"],
    probe.ROLE: ["issuer_own", "third_party_research"],
}
T = "2026-06-01T12:00:00.000000Z"
EARLY = "2026-01-01T00:00:00.000000Z"
ROWS = [
    [1001, "Acme Widgets Inc", "ACME", "Nasdaq"],
    [1002, "Borealis Mining Corp", "BORE", "NYSE"],
    [1003, "Cobalt Trust", "COB", "OTC"],
    [1005, "Delta Foods Inc", "DUP", "NYSE"],
    [1006, "Delta Foods Holdings", "DUP", "NYSE"],
]
ACME = "Acme Widgets, Inc. (NASDAQ: ACME) today opened a widget plant."


def shifted(seconds: int, base: str = T) -> str:
    return probe.stamp(probe.micros(base) + seconds * 1_000_000)


def roster(valid: str = EARLY, observed: str = EARLY, rows: list | None = None) -> dict:
    return {"type": "roster", "valid_at": valid, "observed_at": observed, "rows": ROWS if rows is None else rows}


def answers(size: str, role: str) -> dict:
    return {probe.SIGNIFICANCE: {size: 0.9}, probe.ROLE: {role: 0.9}}


def story(name: str, text: str | None = ACME, size: str = "major", role: str = "issuer_own", at: str = T) -> dict:
    return {
        "type": "story",
        "set": "week1",
        "story_id": name,
        "observed_at": at,
        "state_truncated": False,
        "answers": answers(size, role),
        "text": text,
    }


def filing(accession: str, cik: int, text: str | None = "widget plant", **changed) -> dict:
    record = {
        "type": "filing",
        "accession": accession,
        "form": "10-K",
        "period": "2025-12-31",
        "valid_at": EARLY,
        "valid_day": None,
        "valid_tz": None,
        "observed_at": EARLY,
        "held_at": EARLY,
        "lowest_cik": str(cik),
        "ciks": [str(cik)],
        "section": "cut",
        "text": text,
    }
    record.update(changed)
    return record


def write_export(folder: str, stories: list[dict], filings: list[dict], rosters: list[dict] | None = None) -> str:
    rosters = [roster()] if rosters is None else rosters
    meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": "2026-07-01T00:00:00Z", "sets": ["week1"], "options": OPTIONS}
    lines = {"roster": len(rosters), "story": len(stories), "filing": len(filings)}
    path = os.path.join(folder, "export.ndjson")
    with open(path, "w", encoding="utf-8") as out:
        every = [meta, *rosters, *stories, *filings, {"type": "summary", "lines": lines}]
        out.writelines(json.dumps(line) + "\n" for line in every)
    return path


def census(stories: list[dict], filings: list[dict], rosters: list[dict] | None = None) -> dict:
    with tempfile.TemporaryDirectory() as folder:
        return probe.census(probe.read_export(write_export(folder, stories, filings, rosters)))


def run(argv: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        status = probe.main(argv)
    return status, out.getvalue(), err.getvalue()


class Gate(unittest.TestCase):
    def test_a_tie_goes_to_the_option_the_document_lists_first(self):
        tied = {"major": 0.4, "minor": 0.4, "none": 0.2}
        self.assertEqual(probe.top_option(tied, OPTIONS[probe.SIGNIFICANCE]), "minor")

    def test_g2_is_g1_and_the_issuers_own_release(self):
        self.assertEqual(probe.gates_of(answers("critical", "issuer_own"), OPTIONS), {"G1": True, "G2": True})
        self.assertEqual(probe.gates_of(answers("major", "third_party_research"), OPTIONS), {"G1": True, "G2": False})
        self.assertEqual(probe.gates_of(answers("minor", "issuer_own"), OPTIONS), {"G1": False, "G2": False})

    def test_a_label_missing_either_answer_is_not_answered_and_passes_no_gate(self):
        self.assertIsNone(probe.gates_of({probe.SIGNIFICANCE: {"major": 1.0}, probe.ROLE: None}, OPTIONS))
        result = census([story("a"), {**story("b"), "answers": {probe.SIGNIFICANCE: None, probe.ROLE: None}}], [filing("f", 1001)])
        self.assertEqual(result["sets"]["week1"]["count1"]["total"], {"labelled": 2, "not_answered": 1, "G1": 1, "G2": 1})

    def test_days_are_utc_days_weeks_are_iso_weeks_and_the_edge_days_are_partial(self):
        days = ["2026-05-31T23:59:59.000000Z", "2026-06-01T00:00:00.000000Z", "2026-06-02T08:00:00.000000Z"]
        found = census([story(str(n), at=at) for n, at in enumerate(days)], [filing("f", 1001)])
        count = found["sets"]["week1"]["count1"]
        self.assertEqual([(d["day"], d["partial"]) for d in count["days"]], [("2026-05-31", True), ("2026-06-01", False), ("2026-06-02", True)])
        self.assertEqual([(w["week"], w["G1"]) for w in count["weeks"]], [("2026-W22", 1), ("2026-W23", 2)])


class Company(unittest.TestCase):
    def resolve(self, text: str, copy: dict | None = None) -> dict:
        return probe.resolve_story(text, probe.Roster(copy or roster()))

    def test_a_tag_is_an_exchange_and_an_upper_case_ticker_inside_a_short_parenthesis(self):
        text = "X (NYSE American: BORE; TSX: BRL) and y (nasdaq: acme) and z (NASDAQ: " + "A" * 130 + ")"
        self.assertEqual(probe.tags_of(text), [(2, "NYSE", "BORE"), (2, None, "BRL")])
        split = probe.tags_of("(NYSE: BRK.B and NASDAQ: ACME, NYSE: 1234/OTC: ABCDEFGHIJ|NYSE: ABCDEFGHIJK)")
        self.assertEqual(split, [(0, "NYSE", "BRK-B"), (0, "Nasdaq", "ACME"), (0, "OTC", "ABCDEFGHIJ")])
        longest = "(" + "x" * 108 + "; NYSE: BORE)"
        self.assertEqual([len(probe.tags_of(longest)), len(probe.tags_of(longest.replace("x;", "xx;")))], [1, 0])

    def test_the_exchange_words_map_to_the_rosters_four_values_or_to_none(self):
        mapped = {"NYSE Arca": "NYSE", "AMEX": "NYSE", "NasdaqGS": "Nasdaq", "OTCQB": "OTC", "Pink Sheets": "OTC"}
        mapped.update({"Cboe BZX": "CBOE", "BATS": "CBOE", "LSE": None, "Euronext NYSE": None})
        mapped.update({"N.Y.S.E.": "NYSE", "NAS DAQ": "Nasdaq"})
        self.assertEqual({words: probe.roster_exchange(words) for words in mapped}, mapped)

    def test_ticker_exchange_and_name_together_establish_one_company(self):
        self.assertEqual(self.resolve(ACME), {"class": "one_company", "ciks": ["1001"], "ticker_only": True})
        lower = roster(rows=[[1001, "Acme Widgets Inc", "acme", "Nasdaq"]])
        self.assertEqual(self.resolve(ACME, lower)["class"], "one_company")

    def test_a_ticker_on_the_right_exchange_under_another_name_is_a_mismatch_not_a_company(self):
        found = self.resolve("Zenith Robotics (NASDAQ: ACME) reports.")
        self.assertEqual(found, {"class": "name_mismatch", "ciks": [], "ticker_only": True})
        self.assertEqual(self.resolve("Acmeology (NASDAQ: ACME) reports.")["class"], "name_mismatch")

    def test_the_name_must_stand_in_the_200_characters_before_the_tag(self):
        found = [self.resolve("Acme" + " " * gap + "(NASDAQ: ACME)")["class"] for gap in (196, 197)]
        self.assertEqual(found, ["one_company", "name_mismatch"])

    def test_each_unresolved_tag_has_its_reason_and_a_story_takes_the_first_in_the_registered_order(self):
        cases = {
            "Acme (NYSE: ACME)": "exchange_differs",
            "Acme (NYSE: NONE)": "ticker_absent",
            "Acme (TSX: ACME)": "other_exchange",
            "Delta Foods (NYSE: DUP)": "ambiguous_rows",
            "Acme said nothing.": "no_tag",
            "Zenith (NASDAQ: ACME) and Acme (NYSE: NONE)": "name_mismatch",
        }
        self.assertEqual({text: self.resolve(text)["class"] for text in cases}, cases)

    def test_two_resolved_companies_are_ambiguous_and_none_is_chosen(self):
        found = self.resolve(ACME + " Borealis Mining (NYSE: BORE) supplies it.")
        self.assertEqual((found["class"], found["ciks"]), ("several_companies", ["1001", "1002"]))

    def test_a_name_of_legal_form_words_alone_resolves_nothing(self):
        copy = roster(rows=[[7, "The Trust Company Inc", "TTC", "NYSE"]])
        self.assertEqual(self.resolve("The Trust Company (NYSE: TTC)", copy)["class"], "name_mismatch")
        self.assertEqual(probe.name_key("O Acme Inc"), "acme")

    def test_a_story_reads_the_newest_roster_copy_at_its_cutoff_and_none_received_later(self):
        cutoff = probe.micros(T)
        late = probe.Roster(roster(observed=shifted(1)))
        not_yet_valid = probe.Roster(roster(valid=shifted(1), observed=shifted(2)))
        old, new = probe.Roster(roster()), probe.Roster(roster(valid=shifted(-5), observed=shifted(0)))
        dated_ahead = probe.Roster(roster(valid=shifted(1)))
        self.assertIsNone(probe.roster_at([late, not_yet_valid, dated_ahead], cutoff))
        self.assertIs(probe.roster_at([old, late, new], cutoff), new)
        self.assertEqual(probe.resolve_story(ACME, None)["class"], "no_roster_copy")


class Rungs(unittest.TestCase):
    def test_each_rung_adds_one_time_that_must_not_be_after_the_cutoff(self):
        cutoff = probe.micros(T)
        cases = {
            "all three by the cutoff": ({}, ["in_store", "valid_only", "visible", "held"]),
            "fetched after": ({"held_at": shifted(1)}, ["in_store", "valid_only", "visible"]),
            "observed after": ({"observed_at": shifted(1)}, ["in_store", "valid_only"]),
            "valid after": ({"valid_at": shifted(1), "observed_at": shifted(1)}, ["in_store"]),
            "valid after, observed before": ({"valid_at": shifted(1)}, ["in_store"]),
        }
        for name, (changed, expected) in cases.items():
            one = probe.Filing(filing("f", 1001, **changed))
            counted = [rung for rung in probe.RUNGS if probe.description([one], rung, cutoff) is not None]
            self.assertEqual(counted, expected, name)

    def test_a_day_dated_filing_counts_from_the_end_of_its_day_in_its_own_zone(self):
        dated = {"valid_at": None, "valid_day": "2026-06-01", "valid_tz": "America/New_York"}
        one = probe.Filing(filing("f", 1001, **dated))
        self.assertEqual(one.counts_from("valid_only"), probe.micros("2026-06-02T04:00:00Z"))
        unknown = probe.Filing(filing("f", 1001, **{**dated, "valid_tz": "Nowhere/Zone"}))
        self.assertIsNone(probe.description([unknown], "valid_only", probe.micros("2099-01-01T00:00:00Z")))

    def test_the_description_is_the_greatest_period_among_cut_held_originals(self):
        older = filing("a", 1001, period="2024-12-31")
        newer = filing("b", 1001, period="2025-12-31")
        never = [
            filing("c", 1001, period="2026-12-31", form="10-K/A"),
            filing("d", 1001, period="2026-12-31", section="refused"),
            filing("e", 1001, period="2026-12-31", held_at=None),
        ]
        held = [probe.Filing(r) for r in [older, newer, *never]]
        found = {rung: probe.description(held, rung, probe.micros(T)).accession for rung in probe.RUNGS}
        self.assertEqual(found, dict.fromkeys(probe.RUNGS, "b"))


class Search(unittest.TestCase):
    def corpus(self, records: list[dict], query: str, rung: str = "held"):
        filings = [probe.Filing(record) for record in records]
        index = probe.Index(set(probe.tokens_of(query)))
        for one, record in zip(filings, records):
            if one.candidate and record["text"] is not None:
                index.add(one, record["text"])
        return probe.Corpus(index, filings, rung), filings

    def test_tokens_are_lower_case_runs_and_lose_a_final_s_from_four_characters_on(self):
        self.assertEqual(dict(probe.tokens_of("Widgets, GAS; Plants-2 plant plant")), {"widget": 1, "gas": 1, "plant": 3, "2": 1})

    def test_the_score_is_bm25_as_registered_and_a_tie_goes_to_the_lower_cik(self):
        records = [filing("a", 10, "widget widget plant"), filing("b", 2, "widget widget plant"), filing("c", 3, "gas field")]
        corpus, filings = self.corpus(records, "widget")
        corpus.advance(probe.micros(T))
        size, ranked = corpus.search(probe.tokens_of("widget"), probe.micros(T), [])
        self.assertEqual((size, [filings[doc].lowest for doc in ranked]), (3, ["2", "10"]))
        # By hand: ln(1 + 1.5 / 2.5) = 0.47000; 2 * 2.2 / (2 + 1.2 * (0.25 + 0.75 * 3 / (8 / 3))) = 1.32830.
        self.assertAlmostEqual(probe.idf(3, 2) * probe.weight(2, 3, 8 / 3), 0.62431, places=5)

    def test_a_long_section_does_not_outrank_a_short_one_by_repeating_a_word(self):
        records = [filing("long", 1, "widget widget " + "filler " * 40), filing("short", 2, "widget")]
        corpus, filings = self.corpus(records, "widget")
        corpus.advance(probe.micros(T))
        _, ranked = corpus.search(probe.tokens_of("widget"), probe.micros(T), [])
        self.assertEqual([filings[doc].accession for doc in ranked], ["short", "long"])

    def test_a_filer_has_one_document_and_a_newer_description_replaces_it_only_once_visible(self):
        records = [
            filing("old", 1001, "widget", period="2024-12-31"),
            filing("new", 1001, "widget gadget", period="2025-12-31", observed_at=shifted(10), held_at=shifted(10)),
        ]
        corpus, filings = self.corpus(records, "widget")
        seen = []
        for seconds in (0, 9, 10):
            corpus.advance(probe.micros(shifted(seconds)))
            _, ranked = corpus.search(probe.tokens_of("widget"), probe.micros(shifted(seconds)), [])
            seen.append([filings[doc].accession for doc in ranked])
        self.assertEqual(seen, [["old"], ["old"], ["new"]])

    def test_a_description_whose_text_was_not_printed_is_absent_and_counted(self):
        corpus, _ = self.corpus([filing("a", 1001, None), filing("b", 1002, "widget")], "widget")
        corpus.advance(probe.micros(T))
        self.assertEqual((corpus.size, corpus.text_missing), (1, 1))

    def test_a_section_stamped_one_second_after_a_story_is_never_returned_for_it(self):
        cutoff = probe.micros(T)
        late = {"valid_at": shifted(1), "observed_at": shifted(1), "held_at": shifted(1)}
        for field, rungs in (("valid_at", probe.SEARCH_RUNGS), ("observed_at", probe.SEARCH_RUNGS), ("held_at", ("held",))):
            changed = {field: late[field]}
            if field == "valid_at":
                changed["observed_at"] = late["observed_at"]
            for rung in rungs:
                corpus, _ = self.corpus([filing("late", 1001, ACME, **changed)], ACME, rung)
                corpus.advance(cutoff)
                self.assertEqual(corpus.search(probe.tokens_of(ACME), cutoff, []), (0, []), (field, rung))
        corpus, _ = self.corpus([], ACME)
        plant = probe.plant_of("late", ACME, cutoff + probe.PLANT_OFFSET_US)
        self.assertEqual(corpus.search(probe.tokens_of(ACME), cutoff, [plant]), (0, []))
        result = census([story("a")], [filing("late", 1001, ACME, **late), filing("other", 1002, "gas field")])
        found = result["sets"]["week1"]["count5"]["G1"]["held"]
        self.assertEqual((found["own_section"]["in_corpus"], found["top_slots"]["company"]), (0, 0))
        self.assertEqual((result["control"]["late_plants"], result["control"]["late_returned"]), (2, 0))

    def test_the_same_section_stamped_at_the_story_is_returned_first(self):
        cutoff = probe.micros(T)
        at = {"valid_at": T, "observed_at": T, "held_at": T}
        corpus, filings = self.corpus([filing("twin", 1001, ACME, **at), filing("other", 1002, "a widget plant today")], ACME)
        corpus.advance(cutoff)
        _, ranked = corpus.search(probe.tokens_of(ACME), cutoff, [])
        self.assertEqual(filings[ranked[0]].accession, "twin")
        plant = probe.plant_of("twin", ACME, cutoff)
        size, ranked = corpus.search(probe.tokens_of(ACME), cutoff, [plant])
        self.assertEqual((size, ranked[0]), (3, "twin"))
        result = census([story("a")], [filing("twin", 1001, ACME, **at)])
        self.assertEqual(result["sets"]["week1"]["count5"]["G1"]["held"]["own_section"]["rank_1"], 1)
        self.assertEqual((result["control"]["twin_ranks"], result["control"]["void"]), ([1, 1], False))

    def test_a_visibility_step_that_admits_everything_voids_the_run_with_exit_8(self):
        with tempfile.TemporaryDirectory() as folder:
            path = write_export(folder, [story("a")], [filing("f", 1001)])
            with mock.patch.object(probe, "admitted", lambda counts_from, cutoff: True):
                status, out, _ = run([path, "--format", "json"])
        control = json.loads(out)["control"]
        self.assertEqual((status, control["void"], control["late_returned"]), (probe.EXIT_CONTROL, True, 4))

    def test_a_real_section_admitted_late_voids_the_run_though_no_plant_is_returned(self):
        def everything(corpus: probe.Corpus, cutoff: int) -> None:
            for one in corpus.queue:
                corpus._set(one, True)

        late = {"valid_at": shifted(86_400), "observed_at": shifted(86_400), "held_at": shifted(86_400)}
        filings = [filing("late", 1001, ACME, **late), filing("fetched late", 1003, held_at=shifted(1)), filing("f", 1002)]
        with tempfile.TemporaryDirectory() as folder:
            path = write_export(folder, [story("a")], filings)
            status, clean, _ = run([path, "--json"])
            with mock.patch.object(probe.Corpus, "advance", everything):
                voided, out, _ = run([path, "--json"])
        control = json.loads(out)["control"]
        self.assertEqual((status, json.loads(clean)["control"]["late_sections"]), (probe.EXIT_OK, 0))
        self.assertEqual((voided, control["late_returned"], control["late_sections"]), (probe.EXIT_CONTROL, 0, 3))

    def test_a_twin_the_visibility_step_keeps_out_voids_the_run(self):
        with tempfile.TemporaryDirectory() as folder:
            path = write_export(folder, [story("a")], [filing("f", 1001)])
            with mock.patch.object(probe, "admitted", lambda counts_from, cutoff: counts_from < cutoff):
                status, out, _ = run([path, "--json"])
        control = json.loads(out)["control"]
        self.assertEqual((status, control["twin_ranks"], control["twins_alone"]), (probe.EXIT_CONTROL, [None, None], 0))

    def test_a_twin_with_no_other_document_is_counted_as_alone(self):
        result = census([story("a")], [filing("f", 1001, held_at=shifted(1))])
        self.assertEqual((result["control"]["twins"], result["control"]["twins_alone"]), (2, 1))
        self.assertEqual(result["sets"]["week1"]["count5"]["G1"]["held"]["empty_corpus"], 1)

    def test_the_own_section_is_ranked_among_all_and_fills_a_slot_only_in_the_top_ten(self):
        seen = []
        for better in (1, 9, 10):
            rivals = [filing(str(n), 2000 + n, "acme widget plant today opened") for n in range(better)]
            found = census([story("a")], [filing("own", 1001, "plant"), *rivals])["sets"]["week1"]["count5"]["G1"]["held"]
            own = found["own_section"]
            seen.append((own["median_rank"], own["rank_1"], own["top_10"], own["top_100"], found["top_slots"]["company"]))
        self.assertEqual(seen, [(2, 0, 1, 1, 1), (10, 0, 1, 1, 1), (11, 0, 0, 1, 0)])


class Census(unittest.TestCase):
    STORIES: typing.ClassVar = [
        story("own", ACME),
        story("research", "A study of Borealis Mining (NYSE: BORE) widget demand.", role="third_party_research"),
        story("untagged", "Widget demand rises."),
        story("minor", None, size="minor"),
    ]
    FILINGS: typing.ClassVar = [
        filing("0000000001-26-000001", 1001, "Acme Widgets makes widget plant equipment", valid_at=shifted(-86_400 * 59, "2026-03-01T12:00:00Z"), period="2025-12-31"),
        filing("0000000002-26-000001", 1002, "Borealis mines copper", held_at=shifted(1)),
        filing("0000000003-26-000001", 1003, "Cobalt holds cobalt", form="20-F"),
        filing("0000000004-26-000001", 1005, None, form="40-F", section="refused"),
        filing("0000000005-26-000001", 9999, "An unlisted widget maker"),
        filing("0000000006-26-000001", 1005, None, form="10-K/A", period="2024-12-31", section="refused"),
    ]

    def test_the_ladder_shows_what_the_index_lag_and_our_late_fetch_cost(self):
        found = census(self.STORIES, self.FILINGS)["sets"]["week1"]
        self.assertEqual(found["count2"]["G1"]["classes"]["one_company"], 2)
        self.assertEqual(found["count2"]["G1"]["ticker_only_would_tie"], 2)
        self.assertEqual(found["count2"]["G2"]["classes"], {**dict.fromkeys(probe.CLASSES, 0), "one_company": 1, "no_tag": 1})
        section = found["count3"]["G1"]
        self.assertEqual(section["stories_with_a_section"], {"in_store": 2, "valid_only": 2, "visible": 2, "held": 1})
        self.assertEqual(found["count3"]["G2"]["ciks_with_a_section"]["held"], 1)

    def test_the_baseline_reports_the_own_section_and_who_fills_the_top_ten(self):
        found = census(self.STORIES, self.FILINGS)["sets"]["week1"]["count5"]["G1"]
        self.assertEqual(found["held"]["own_section"], {"established_stories": 2, "in_corpus": 1, "scored": 1, "rank_1": 1, "top_10": 1, "top_100": 1, "median_rank": 1})
        self.assertEqual(found["visible"]["own_section"]["in_corpus"], 2)
        self.assertEqual(found["held"]["corpus_size"], {"least": 3, "median": 3, "greatest": 3})

    def test_company_and_named_slots_share_one_denominator_every_top_ten_slot(self):
        several = story("both", ACME + " Borealis Mining (NYSE: BORE) supplies it.")
        texts = {1001: "acme widget plant", 1002: "borealis mining widget", 1003: "cobalt widget"}
        found = census([story("own"), several], [filing(str(cik), cik, text) for cik, text in texts.items()])
        slots = found["sets"]["week1"]["count5"]["G1"]["held"]["top_slots"]
        # Each story fills 3 slots of a corpus of 3: "own" has 1 company document, "both" names 2 and has none.
        expected = {"all": 6, "company": 1, "company_by_chance": 1.0, "named": 3, "named_by_chance": 3.0}
        self.assertEqual(slots, expected)
        self.assertEqual(found["sets"]["week1"]["count5"]["G1"]["held"]["own_section"]["in_corpus"], 1)
        self.assertEqual(found["sets"]["week1"]["count2"]["G1"]["distinct_ciks"], 1)

    def test_a_truncated_state_is_counted_only_among_stories_with_no_tag(self):
        cut = [{**story("tagged"), "state_truncated": True}, {**story("bare", "Widget demand rises."), "state_truncated": True}]
        found = census(cut, [filing("f", 1001)])["sets"]["week1"]["count2"]["G1"]
        self.assertEqual((found["classes"]["no_tag"], found["no_tag_truncated"]), (1, 1))

    def test_the_register_is_counted_by_exchange_and_form_with_both_large_company_proxies(self):
        found = census(self.STORIES, self.FILINGS)["count4"]
        side = found["roster_side"]
        self.assertEqual(side["all"]["ciks"], 5)
        self.assertEqual(side["Nasdaq"]["with_a_description"], {"10-K": 1})
        self.assertEqual(side["OTC"]["with_a_description"], {"20-F": 1})
        self.assertEqual(side["NYSE"]["stored_and_no_description"], {"40-F": 1})
        self.assertEqual(side["NYSE"]["with_a_description"], {"10-K": 1})
        self.assertEqual(found["filings_side"]["10-K"], {"filers": 3, "in_roster": 2, "listed": 2, "not_in_roster": 1})
        self.assertEqual(found["filings_side"]["20-F"], {"filers": 1, "in_roster": 1, "listed": 0, "not_in_roster": 0})
        self.assertEqual(found["large_proxies"]["roster_order"]["100"], {"ciks": 5, "with_a_description": 3})

    def test_a_10k_filed_60_days_after_its_period_is_early_and_61_is_not(self):
        early = filing("a", 1001, period="2025-12-31", valid_at="2026-03-01T12:00:00Z")
        late = filing("b", 1002, period="2025-12-31", valid_at="2026-03-02T12:00:00Z")
        other_form = filing("c", 1003, form="20-F", period="2025-12-31", valid_at="2026-03-01T12:00:00Z")
        found = census(self.STORIES, [early, late, other_form])["count4"]["large_proxies"]["early_10k"]
        self.assertEqual(found, {"roster_ciks": 1, "listed_ciks": 1})

    def test_the_result_holds_no_story_text_company_name_or_accession(self):
        with tempfile.TemporaryDirectory() as folder:
            path = write_export(folder, self.STORIES, self.FILINGS)
            status, as_json, _ = run([path, "--json"])
            _, as_tables, _ = run([path])
        self.assertEqual((status, json.loads(as_json)["exit"]), (0, 0))
        for printed in (as_json, as_tables):
            for secret in ("Acme", "Borealis", "widget", "0000000001-26-000001", "ACME"):
                self.assertNotIn(secret, printed)
        self.assertIn("count 5, lexical baseline", as_tables)

    def test_an_absent_or_cut_short_export_aborts_by_name_and_prints_nothing(self):
        status, out, err = run(["/nonexistent/export.ndjson"])
        self.assertEqual((status, out, json.loads(err)["error"]["code"]), (probe.EXIT_ABSENT, "", "input_absent"))
        with tempfile.TemporaryDirectory() as folder:
            path = write_export(folder, self.STORIES, self.FILINGS)
            whole = pathlib.Path(path).read_text().splitlines(keepends=True)
            pathlib.Path(path).write_text("".join(whole[:-1]))
            status, out, err = run([path])
            self.assertEqual((status, out, json.loads(err)["error"]["code"]), (probe.EXIT_USAGE, "", "input_missing"))
            pathlib.Path(path).write_text(whole[0].replace("export/1", "export/0") + "".join(whole[1:]))
            self.assertEqual(json.loads(run([path])[2])["error"]["code"], "input_schema_mismatch")


class Export(unittest.TestCase):
    def test_an_unset_location_aborts_by_name(self):
        with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
            export.needed(export.SSH_VAR)
        self.assertEqual(raised.exception.code, "input_missing")

    def test_a_local_store_gives_every_label_its_answers_and_only_a_g1_story_its_text(self):
        with tempfile.TemporaryDirectory() as folder:
            blobs = pathlib.Path(folder, "blobs")
            blobs.mkdir()
            questions = [{"id": key, "options": [{"id": option} for option in order]} for key, order in OPTIONS.items()]
            files = {"doc": {"questions": questions}}
            db = sqlite3.connect(pathlib.Path(folder, "gate.sqlite"))
            db.executescript(
                "CREATE TABLE question_docs (question_version, file_sha256);"
                "CREATE TABLE requests (idempotency_key, question_version, repeat_index, state_truncated, request_sha256);"
                "CREATE TABLE labels (story_id, observed_at, seq, idempotency_key);"
                "CREATE TABLE attempt_events (attempt_id, event, at, idempotency_key, response_sha256, outcome);"
            )
            db.execute("INSERT INTO question_docs VALUES (?, 'doc')", (export.QUESTION_VERSION,))
            for n, size in enumerate(("major", "minor")):
                files[f"q{n}"] = {"state": f"text {n}"}
                files[f"a{n}"] = {"answers": {key: {"probabilities": value} for key, value in answers(size, "issuer_own").items()}}
                db.execute("INSERT INTO requests VALUES (?, ?, 0, 0, ?)", (f"k{n}", export.QUESTION_VERSION, f"q{n}"))
                db.execute("INSERT INTO labels VALUES (?, ?, ?, ?)", (f"s{n}", T, n, f"k{n}"))
                db.execute("INSERT INTO attempt_events VALUES (?, 'opened', ?, ?, NULL, NULL)", (f"t{n}", T, f"k{n}"))
                db.execute("INSERT INTO attempt_events VALUES (?, 'answered', ?, NULL, ?, NULL)", (f"t{n}", T, f"a{n}"))
                done = (f"t{n}", shifted(60 * n))
                db.execute("INSERT INTO attempt_events VALUES (?, 'finalised', ?, NULL, NULL, 'ok')", done)
            db.commit()
            db.close()
            for name, content in files.items():
                (blobs / name).write_text(json.dumps(content))
            stories, options = export.stories_of(export.Store(folder), "week1", shifted(60))
            none_before, _ = export.stories_of(export.Store(folder), "week1", T)
            unanswered_yet, _ = export.stories_of(export.Store(folder), "week1", shifted(59))
        self.assertEqual(options, OPTIONS)
        self.assertEqual([(s["story_id"], s["text"]) for s in stories], [("s0", "text 0"), ("s1", None)])
        self.assertEqual(none_before, [])
        self.assertEqual([s["story_id"] for s in unanswered_yet], ["s0"])

    def test_a_reader_that_names_another_description_stops_the_export(self):
        with tempfile.TemporaryDirectory() as folder:
            shown = pathlib.Path(folder, "shown.ndjson")
            theirs = {"accession": "other", "business": {"text": "x"}}
            shown.write_text(json.dumps({"type": "filer", "cik": "1001", "description_from": theirs}) + "\n")
            records = {"mine": {**filing("mine", 1001), "text_sha256": "0"}}
            with self.assertRaises(probe.Refused) as raised:
                export.write_filings(io.StringIO(), records, shown, "2026-07-01T00:00:00Z")
        self.assertEqual(raised.exception.code, "register_disagrees")

    def test_the_named_extract_version_is_read_and_another_versions_rows_are_ignored(self):
        with tempfile.TemporaryDirectory() as folder:
            root = filings_store(folder, {OLD_VERSION: "cut", NEW_VERSION: "refused"})
            records, bound = export.filing_records(root, T, NEW_VERSION)
        self.assertEqual(bound, 1)
        self.assertEqual(records["a1"]["section"], "refused")

    def test_a_named_extract_version_with_no_row_aborts_by_name(self):
        with tempfile.TemporaryDirectory() as folder:
            root = filings_store(folder, {OLD_VERSION: "cut"})
            with self.assertRaises(probe.Refused) as raised:
                export.filing_records(root, T, NEW_VERSION)
        self.assertEqual(raised.exception.code, "extract_version_absent")

    def test_the_version_is_the_one_the_binarys_dry_run_names(self):
        report = json.dumps({"extract_version": NEW_VERSION, "planned": 0}).encode()
        done = mock.Mock(returncode=0, stdout=report, stderr=b"")
        with mock.patch.object(export.subprocess, "run", return_value=done) as ran:
            named = export.binary_version("filingvault", pathlib.Path("store"))
        self.assertEqual(named, (NEW_VERSION, 0))
        self.assertEqual(ran.call_args.args[0][1:3], ["sections", "extract"])
        self.assertIn("--dry-run", ran.call_args.args[0])

    def test_a_held_document_with_no_row_of_the_version_refuses_the_export_by_name(self):
        report = json.dumps({"extract_version": NEW_VERSION, "planned": 1}).encode()
        done = mock.Mock(returncode=0, stdout=report, stderr=b"")
        with mock.patch.object(export.subprocess, "run", return_value=done), self.assertRaises(probe.Refused) as raised:
            export.binary_version("filingvault", pathlib.Path("store"))
        self.assertEqual((raised.exception.code, raised.exception.status), ("uncut_under_version", export.EXIT_TRANSIENT))

    def test_a_dry_run_that_names_no_version_aborts_by_name(self):
        done = mock.Mock(returncode=0, stdout=b'{"planned": 0}', stderr=b"")
        with mock.patch.object(export.subprocess, "run", return_value=done), self.assertRaises(probe.Refused) as raised:
            export.binary_version("filingvault", pathlib.Path("store"))
        self.assertEqual(raised.exception.code, "input_unparseable")


OLD_VERSION = "b" * 64
NEW_VERSION = "d" * 64


def filings_store(folder: str, verdicts: dict[str, str]) -> pathlib.Path:
    """One filing whose primary document has a `sections` row per version given."""
    db = sqlite3.connect(pathlib.Path(folder, "filings.sqlite3"))
    db.executescript(
        "CREATE TABLE filings (accession, form, period, valid_at, valid_day, valid_tz, observed_at, lowest_cik);"
        "CREATE TABLE filers (accession, cik);"
        "CREATE TABLE documents (accession, type, seq);"
        "CREATE TABLE attempts (seq, received_at, closed_at, verdict, raw_blob);"
        "CREATE TABLE sections (raw_blob, form, extract_version, verdict, text_sha256);"
    )
    db.execute("INSERT INTO filings VALUES ('a1', '10-K', '2025-12-31', ?, NULL, NULL, ?, '1001')", (EARLY, EARLY))
    db.execute("INSERT INTO filers VALUES ('a1', '1001')")
    db.execute("INSERT INTO documents VALUES ('a1', '10-K', 1)")
    db.execute("INSERT INTO attempts VALUES (1, ?, ?, 'usable', 'blob')", (EARLY, EARLY))
    for version, verdict in verdicts.items():
        db.execute("INSERT INTO sections VALUES ('blob', '10-K', ?, ?, NULL)", (version, verdict))
    db.commit()
    db.close()
    return pathlib.Path(folder)


if __name__ == "__main__":
    unittest.main()
