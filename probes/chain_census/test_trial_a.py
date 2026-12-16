"""Tests of `trial_a.py` and `window.py` on synthetic fixtures; no store, no network.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import io
import json
import os
import pathlib
import sqlite3
import tempfile
import unittest
import zlib
from unittest import mock

import export
import probe
import trial_a
import window

OPTIONS = {
    probe.SIGNIFICANCE: ["none", "minor", "major", "critical"],
    probe.ROLE: ["issuer_own", "third_party_research"],
}
FORBIDDEN = ("category_stance", "effect_on_others", "issuer_effect", "spillover_channel")
T = "2026-06-01T12:00:00.000000Z"
EARLY = "2026-01-01T00:00:00.000000Z"
START, END = "2026-06-01T00:00:00.000000Z", "2026-06-08T00:00:00.000000Z"
ROWS = [
    [1001, "Acme Widgets Inc", "ACME", "Nasdaq"],
    [1002, "Borealis Mining Corp", "BORE", "NYSE"],
    [1003, "Cob Trust", "COB", "OTC"],
]
FILLER = " ".join(f"word{n}" for n in range(60))
LATER = "2026-06-03T00:00:00.000000Z"
DYNAMO = [1004, "Dynamo Turbines Inc", "DYNA", "NYSE"]


def shifted(seconds: int, base: str = T) -> str:
    return probe.stamp(probe.micros(base) + seconds * 1_000_000)


def answers(major: float = 0.0, critical: float = 0.0, role: str = "issuer_own") -> dict:
    rest = max(0.0, 1.0 - major - critical)
    significance = {"none": rest, "minor": 0.0, "major": major, "critical": critical}
    return {probe.SIGNIFICANCE: significance, probe.ROLE: {role: 0.9}}


def story(name: str, seq: int, text: str, at: str = T, request: str | None = None, **given) -> dict:
    return {
        "type": "story",
        "story_id": name,
        "seq": seq,
        "observed_at": at,
        "request": request or f"r-{name}",
        "state_truncated": False,
        "answers": given.get("read", answers(**{k: v for k, v in given.items() if k != "read"})),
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


def write_lines(folder: str, name: str, lines: list[dict]) -> str:
    path = os.path.join(folder, name)
    with open(path, "w", encoding="utf-8") as out:
        out.writelines(json.dumps(line) + "\n" for line in lines)
    return path


def window_file(folder: str, stories: list[dict]) -> str:
    meta = {"type": "meta", "schema": trial_a.WINDOW_SCHEMA, "from": START, "to": END, "options": OPTIONS}
    meta["question_version"] = export.QUESTION_VERSION
    return write_lines(folder, "window.ndjson", [meta, *stories, {"type": "summary", "lines": {"story": len(stories)}}])


def roster(at: str = EARLY, rows: list | None = None) -> dict:
    return {"type": "roster", "valid_at": at, "observed_at": at, "rows": ROWS if rows is None else rows}


def census_file(folder: str, filings: list[dict], at: str = END, rosters: list[dict] | None = None) -> str:
    meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": at, "sets": ["production"], "options": OPTIONS}
    rosters = rosters or [roster()]
    lines = {"roster": len(rosters), "story": 0, "filing": len(filings)}
    return write_lines(folder, "census.ndjson", [meta, *rosters, *filings, {"type": "summary", "lines": lines}])


def run_trial(stories: list[dict], filings: list[dict], labels: dict | None = None, at: str = END, rosters: list[dict] | None = None) -> tuple[dict, list]:
    with tempfile.TemporaryDirectory() as folder:
        read = trial_a.read_window(window_file(folder, stories))
        return trial_a.trial_a(read, census_file(folder, filings, at, rosters), labels)


def void_by(**raised):
    def search_all(index, filings, by_cik, stories, control):
        for key, value in raised.items():
            control[key] += value
        control["twins"] += 1
        control["twin_ranks"].append(1)

    return mock.patch.object(probe, "search_all", side_effect=search_all)


class Recorder(dict):
    """A mapping that remembers every key read from it."""

    def __init__(self, *args):
        super().__init__(*args)
        self.read: set[str] = set()

    def __getitem__(self, key):
        self.read.add(key)
        return super().__getitem__(key)

    def get(self, key, default=None):
        self.read.add(key)
        return super().get(key, default)


class EntryFilter(unittest.TestCase):
    def test_e1_and_g2_read_significance_and_role_and_no_other_answer(self):
        full = Recorder({**answers(major=0.3), **{name: {"x": 1.0} for name in FORBIDDEN}})
        trial_a.passes_e1(full)
        trial_a.passes_e1(full, trial_a.E1_CUT_READ_BESIDE)
        trial_a.passes_g2(full, OPTIONS)
        trial_a.top_role(full, OPTIONS)
        self.assertLessEqual(full.read, set(trial_a.E1_READS))
        self.assertFalse(full.read & set(FORBIDDEN))

    def test_p_is_major_plus_critical_and_the_cut_0_20_is_inclusive(self):
        self.assertTrue(trial_a.passes_e1(answers(major=0.15, critical=0.05)))
        self.assertFalse(trial_a.passes_e1(answers(major=0.15, critical=0.0499)))
        self.assertFalse(trial_a.passes_e1({**answers(), probe.SIGNIFICANCE: {"minor": 0.95, "none": 0.05}}))

    def test_p_is_summed_as_written_so_0_18_plus_0_02_reaches_the_cut(self):
        self.assertTrue(trial_a.passes_e1(answers(major=0.18, critical=0.02)))
        self.assertTrue(trial_a.passes_e1(answers(major=0.24, critical=0.01), trial_a.E1_CUT_READ_BESIDE))

    def test_the_cut_read_beside_is_0_25_inclusive(self):
        self.assertTrue(trial_a.passes_e1(answers(major=0.27), trial_a.E1_CUT_READ_BESIDE))
        self.assertFalse(trial_a.passes_e1(answers(major=0.2499), trial_a.E1_CUT_READ_BESIDE))

    def test_a_group_outside_e1_is_stratified_by_its_first_sightings_role(self):
        stories = [story("a", 1, "one text"), story("b", 2, "two text"), story("c", 3, "other words", role="third_party_research")]
        cells = trial_a.strata(trial_a.prepare({"meta": {"options": OPTIONS}, "stories": stories})["firsts"])
        self.assertEqual((cells["outside E1, issuer_own"], cells["outside E1, not issuer_own"]), (2, 1))

    def test_an_unanswered_story_has_no_p_and_is_not_e1(self):
        self.assertIsNone(trial_a.p_major_critical({probe.ROLE: {"issuer_own": 1.0}}))
        self.assertFalse(trial_a.passes_e1({probe.SIGNIFICANCE: None, probe.ROLE: None}))

    def test_the_first_sighting_by_vault_seq_alone_decides_e1(self):
        later_but_first = story("a", 1, "same text", at=shifted(60), request="r", major=0.1)
        earlier_but_second = story("b", 2, "same text", at=T, request="r", major=0.9)
        firsts = trial_a.prepare({"meta": {"options": OPTIONS}, "stories": [earlier_but_second, later_but_first]})["firsts"]
        self.assertEqual([(f["group_id"], f["size"], f["e1"]) for f in firsts], [("a", 2, False)])

    def test_g2_holds_when_any_story_of_the_group_passes_it(self):
        first = story("a", 1, "same text", request="r", major=0.1)
        second = story("b", 2, "same text", request="r", major=0.9)
        firsts = trial_a.prepare({"meta": {"options": OPTIONS}, "stories": [first, second]})["firsts"]
        self.assertTrue(firsts[0]["g2"])
        self.assertEqual(trial_a.strata(firsts)["G2 not E1"], 1)


class Grouping(unittest.TestCase):
    def test_one_request_and_a_near_copy_join_and_a_distant_text_does_not(self):
        base = FILLER + " plant opened today in ohio"
        stories = [
            story("s1", 1, base),
            story("s2", 2, base, request="r-s1"),
            story("s3", 3, base + " again"),
            story("s4", 4, "an unrelated story about bond yields " + FILLER[:80]),
        ]
        groups = trial_a.copy_groups(stories)
        self.assertEqual([[s["story_id"] for s in g] for g in groups], [["s1", "s2", "s3"], ["s4"]])

    def test_a_copy_below_jaccard_0_9_stays_apart(self):
        words = FILLER.split()
        changed = " ".join(w if n % 6 else "x" for n, w in enumerate(words))
        groups = trial_a.copy_groups([story("s1", 1, FILLER), story("s2", 2, changed)])
        self.assertEqual(len(groups), 2)

    def test_a_shingle_is_five_words(self):
        self.assertEqual(trial_a.shingles("A b c d e f"), frozenset({zlib.crc32(b"a b c d e"), zlib.crc32(b"b c d e f")}))

    def test_near_copies_join_at_jaccard_0_9_and_not_below(self):
        words = [f"w{n}" for n in range(200)]

        def changed(*at: int) -> str:
            return " ".join("x" if n in at else w for n, w in enumerate(words))

        base = " ".join(words)
        for text, joined in ((changed(50, 150), True), (changed(40, 100, 160), False)):
            first, second = trial_a.shingles(base), trial_a.shingles(text)
            jaccard = len(first & second) / len(first | second)
            self.assertTrue(0.9 <= jaccard < 0.95 if joined else 0.8 <= jaccard < 0.9)
            groups = trial_a.copy_groups([story("s1", 1, base), story("s2", 2, text)])
            self.assertEqual(len(groups), 1 if joined else 2)

    def test_the_minhash_coefficients_are_ws_seeded_draw(self):
        try:
            import numpy
        except ImportError:
            self.skipTest("numpy is not installed")
        rng = numpy.random.default_rng(20261130)
        drawn_a = rng.integers(1, (1 << 31) - 1, size=64, dtype=numpy.uint64)
        drawn_b = rng.integers(0, (1 << 31) - 1, size=64, dtype=numpy.uint64)
        self.assertEqual(tuple(int(v) for v in drawn_a), trial_a.MINHASH_A)
        self.assertEqual(tuple(int(v) for v in drawn_b), trial_a.MINHASH_B)

    def test_redundant_share_is_stories_in_groups_less_groups_over_stories(self):
        stories = [story("s1", 1, "a b c"), story("s2", 2, "a b c", request="r-s1"), story("s3", 3, "d e f")]
        prepared = trial_a.prepare({"meta": {"options": OPTIONS}, "stories": stories})
        found = trial_a.check_a4(stories, prepared["groups"], prepared["firsts"])
        self.assertEqual((found["groups"], found["stories_in_groups"], found["redundant_share"]), (2, 2, round(1 / 3, 4)))


class HeldAgainstVisible(unittest.TestCase):
    ACME = "Acme Widgets, Inc. (NASDAQ: ACME) opened a widget plant."

    def test_a_section_fetched_after_t_is_in_the_visible_corpus_and_not_the_held_one(self):
        filings = [filing("f1", 1001), filing("f2", 1002, held_at=shifted(1))]
        result, _ = run_trial([story("s", 1, self.ACME, major=0.9)], filings)
        self.assertEqual((result["a1"]["groups"], result["a1"]["median_ratio"]), (1, 0.5))
        self.assertFalse(result["a1"]["pass"])

    def test_a_section_observed_after_t_is_in_neither_corpus(self):
        filings = [filing("f1", 1001), filing("f2", 1002, observed_at=shifted(1), held_at=EARLY)]
        result, _ = run_trial([story("s", 1, self.ACME, major=0.9)], filings)
        self.assertEqual(result["a1"]["median_ratio"], 1.0)
        self.assertTrue(result["a1"]["pass"])

    def test_only_e1_groups_are_counted(self):
        filings = [filing("f1", 1001), filing("f2", 1002, held_at=shifted(1))]
        result, _ = run_trial([story("s", 1, self.ACME, major=0.1)], filings)
        self.assertEqual(result["a1"]["groups"], 0)
        self.assertFalse(result["a1"]["pass"])

    def test_the_bar_needs_the_median_and_90_percent_both_at_0_95(self):
        self.assertTrue(trial_a.a1_summary([1.0] * 9 + [0.5])["pass"])
        self.assertFalse(trial_a.a1_summary([1.0] * 8 + [0.5] * 2)["pass"])
        self.assertTrue(trial_a.a1_summary([0.95] * 10)["pass"])
        self.assertFalse(trial_a.a1_summary([0.9499] * 10)["pass"])
        self.assertFalse(trial_a.a1_summary([1.0] * 87 + [0.5] * 13)["pass"])

    def test_a_group_with_an_empty_visible_corpus_enters_as_ratio_0(self):
        result, _ = run_trial([story("s", 1, self.ACME, major=0.9)], [filing("f1", 1001, observed_at=shifted(1))])
        a1 = result["a1"]
        self.assertEqual((a1["groups"], a1["visible_empty"], a1["median_ratio"]), (1, 1, 0.0))

    def test_an_export_taken_before_the_windows_last_story_is_refused(self):
        with self.assertRaises(probe.Refused) as raised:
            run_trial([story("s", 1, self.ACME, major=0.9)], [filing("f1", 1001)], at=shifted(-1))
        self.assertEqual(raised.exception.code, "census_before_window")

    def test_an_export_at_the_instant_of_the_last_story_is_read(self):
        result, _ = run_trial([story("s", 1, self.ACME, major=0.9)], [filing("f1", 1001)], at=T)
        self.assertEqual(result["census"]["at"], T)
        with self.assertRaises(probe.Refused):
            run_trial([story("s", 1, self.ACME, major=0.9)], [filing("f1", 1001)], at=probe.stamp(probe.micros(T) - 1))


class KnownItem(unittest.TestCase):
    RELEASE = (
        "Acme Widgets, Inc. (NASDAQ: ACME) opened a plant.\n"
        "About Acme Widgets\n"
        "Acme makes industrial widgets and gaskets for pumps.\n"
        "Forward-looking statements\n"
    )

    def test_the_about_paragraph_is_the_line_after_the_heading_naming_the_company(self):
        text = "About Other Corp\nOther sells bonds.\nAbout Acme\nAcme makes widgets.\n"
        self.assertEqual(trial_a.about_paragraph(text, "acme"), "Acme makes widgets.")
        self.assertEqual(trial_a.about_paragraph("About the Company\nIt makes widgets.\n", "acme"), "It makes widgets.")
        self.assertIsNone(trial_a.about_paragraph("About X\nx.\nAbout Y\ny.\n", "acme"))

    def test_passages_are_joined_blocks_within_3500_bytes_and_a_long_block_is_cut_at_a_space(self):
        block = "a" * 2000
        self.assertEqual(trial_a.passages_of(f"{block}\n{block}\n\n"), [block, block])
        self.assertEqual(trial_a.passages_of("x\ny\n"), ["x\ny"])
        self.assertEqual(len(trial_a.passages_of("a" * 1800 + "\n" + "b" * 1800)), 2)
        long = ("word " * 1000).strip()
        cut = trial_a.passages_of(long)
        self.assertTrue(all(len(p.encode()) <= trial_a.PASSAGE_BYTES for p in cut))
        self.assertEqual(" ".join(cut), long)

    def test_the_issuers_names_are_masked_in_the_query_and_in_its_own_section(self):
        mask = trial_a.name_runs([("Acme Widgets Inc", "ACME")])
        self.assertEqual(mask, frozenset({"acme", "widgets"}))
        self.assertEqual(trial_a.masked_tokens("Acme Widgets Inc makes gaskets", mask), {"inc": 1, "make": 1, "gasket": 1})

    def test_recall_at_10_is_read_for_whole_sections_and_best_passages(self):
        sections = [filing("f1", 1001, "Acme Widgets sells gaskets for industrial pumps."), filing("f2", 1002, "Borealis mines gold.")]
        result, _ = run_trial([story("s", 1, self.RELEASE)], sections)
        a2 = result["a2"]
        self.assertEqual((a2["issuer_own"], a2["one_company"], a2["queries"], a2["scored"]), (1, 1, 1, 1))
        self.assertEqual(a2["whole_section"]["rank_1"], 1)
        self.assertEqual(a2["best_passage"]["recall_at_10"], 1.0)

    def test_a2_reads_the_visible_rung_so_a_section_fetched_after_t_is_a_target(self):
        sections = [filing("f1", 1001, "gaskets for industrial pumps", held_at=shifted(1))]
        result, _ = run_trial([story("s", 1, self.RELEASE)], sections)
        self.assertEqual((result["a2"]["no_target"], result["a2"]["scored"]), (0, 1))

    def test_a2_takes_issuer_own_one_company_stories_only(self):
        two = self.RELEASE.replace("opened a plant.", "and Borealis Mining Corp (NYSE: BORE) opened a plant.")
        cases = ((story("s", 1, self.RELEASE, role="third_party_research"), (0, 0)), (story("s", 1, two), (1, 0)))
        for given, expected in cases:
            result, _ = run_trial([given], [filing("f1", 1001)])
            self.assertEqual((result["a2"]["issuer_own"], result["a2"]["one_company"]), expected)

    def test_the_query_masks_the_issuers_names(self):
        firsts = trial_a.prepare({"meta": {"options": OPTIONS}, "stories": [{**story("s", 1, self.RELEASE), "t": probe.micros(T)}]})["firsts"]
        queries, _, _ = trial_a.a2_queries(firsts, [probe.Roster(roster())])
        self.assertEqual(queries[0]["query"], probe.tokens_of("makes industrial and gaskets for pumps."))

    def test_a_section_is_masked_by_the_roster_copy_at_the_exports_instant(self):
        renamed = [[1001, "Acme Gaskets Inc", "ACME", "Nasdaq"]]
        rosters = [roster(EARLY, [[1001, "Acme Inc", "ACME", "Nasdaq"]]), roster(LATER, renamed)]
        with tempfile.TemporaryDirectory() as folder:
            path = census_file(folder, [filing("f1", 1001, "Acme Gaskets makes pumps")], rosters=rosters)
            data = trial_a.read_census(path, set(), set(probe.tokens_of("gaskets pumps")))
        self.assertEqual(set(data["passages"].posting), set(probe.tokens_of("pumps")))

    def test_a_section_is_masked_by_its_names_and_not_left_whole(self):
        with tempfile.TemporaryDirectory() as folder:
            path = census_file(folder, [filing("f1", 1001, "Acme Widgets makes pumps")])
            data = trial_a.read_census(path, set(), set(probe.tokens_of("widgets pumps")))
        self.assertEqual(set(data["index_a2"].posting), set(probe.tokens_of("pumps")))

    def test_a_section_the_visible_rung_keeps_out_is_no_target(self):
        sections = [filing("f1", 1001, "gaskets for industrial pumps", observed_at=shifted(1))]
        result, _ = run_trial([story("s", 1, self.RELEASE)], sections)
        self.assertEqual((result["a2"]["no_target"], result["a2"]["scored"]), (1, 0))


class NamedFlag(unittest.TestCase):
    def test_a_flag_is_the_name_less_legal_words_standing_as_consecutive_runs(self):
        text = "Acme Widgets and Cob and Borealis announced a deal with Acme."
        result, drawn = run_trial([story("s", 1, text, major=0.9)], [filing("f1", 1001)])
        self.assertEqual([(d["group_id"], d["cik"]) for d in drawn], [("s", "1001")])
        self.assertEqual(result["a3"]["flags"], 1)

    def test_a_name_key_under_four_characters_flags_nothing(self):
        self.assertIsNone(trial_a.flag_key("Cob Trust"))
        self.assertEqual(trial_a.flag_key("Acme Widgets Inc"), ("acme", "widgets"))

    def test_flags_are_drawn_by_the_seeded_digest_and_only_on_e1_groups(self):
        stories = [story(f"s{n}", n, f"Acme Widgets and Borealis Mining report {n}", major=0.9) for n in range(3)] + [story("x", 9, "Acme Widgets Borealis Mining x", major=0.0)]
        _, drawn = run_trial(stories, [filing("f1", 1001)])
        expected = sorted((trial_a.a3_digest(f"s{n}", cik), f"s{n}", cik) for n in range(3) for cik in ("1001", "1002"))
        self.assertEqual([(d["group_id"], d["cik"]) for d in drawn], [(g, c) for _, g, c in expected])

    def test_the_a3_digest_is_the_registered_seed_over_group_and_unpadded_cik(self):
        self.assertEqual(trial_a.a3_digest("s0", "1001"), "9a1a2607b9fe1a18fa2b40f77a2868cd96f40b9b2d2d6190a17df9ceecaccf9d")

    def test_100_flags_are_drawn_by_lowest_digest_and_a_precision_under_0_90_does_not_exclude(self):
        stories = [story(f"s{n}", n, f"Acme Widgets and Borealis Mining report {n}", major=0.9) for n in range(51)]
        flags = [(f"s{n}", cik) for n in range(51) for cik in ("1001", "1002")]
        expected = sorted(flags, key=lambda f: hashlib.sha256(f"link-a3/1:{f[0]}:{f[1]}".encode()).hexdigest())[:100]
        result, drawn = run_trial(stories, [filing("f1", 1001)])
        self.assertEqual((result["a3"]["flags"], [(d["group_id"], d["cik"]) for d in drawn]), (102, expected))
        for named, excludes in ((89, False), (90, True)):
            labels = {flag: ("named" if n < named else "not_named") for n, flag in enumerate(expected)}
            result, _ = run_trial(stories, [filing("f1", 1001)], labels)
            self.assertEqual(result["a3"]["may_exclude"], excludes)

    def test_a_flag_reads_the_roster_copy_at_t_and_not_a_later_one(self):
        rosters = [roster(), roster(LATER, [*ROWS, DYNAMO])]
        result, _ = run_trial([story("s", 1, "Dynamo Turbines won an order", major=0.9)], [filing("f1", 1001)], rosters=rosters)
        self.assertEqual(result["a3"]["flags"], 0)
        result, _ = run_trial([story("s", 1, "Dynamo Turbines won an order", at=LATER, major=0.9)], [filing("f1", 1001)], rosters=rosters)
        self.assertEqual(result["a3"]["flags"], 1)

    def test_precision_of_0_90_lets_the_flag_exclude_and_a_label_set_must_match_the_draw(self):
        stories = [story(f"s{n}", n, f"Acme Widgets said item {n}", major=0.9) for n in range(10)]
        labels = {(f"s{n}", "1001"): ("named" if n else "not_named") for n in range(10)}
        result, _ = run_trial(stories, [filing("f1", 1001)], labels)
        self.assertEqual((result["a3"]["precision"], result["a3"]["may_exclude"]), (0.9, True))
        labels[("s1", "1001")] = "not_named"
        result, _ = run_trial(stories, [filing("f1", 1001)], labels)
        self.assertFalse(result["a3"]["may_exclude"])
        del labels[("s1", "1001")]
        with self.assertRaises(probe.Refused) as raised:
            run_trial(stories, [filing("f1", 1001)], labels)
        self.assertEqual(raised.exception.code, "a3_labels_mismatch")


class Language(unittest.TestCase):
    def test_a_first_sighting_in_french_is_counted_as_fr(self):
        text = "le marché de la société est pour les clients et du travail dans la ville au moment " * 3
        stories = [story("s", 1, text)]
        prepared = trial_a.prepare({"meta": {"options": OPTIONS}, "stories": stories})
        self.assertEqual(trial_a.check_a4(stories, prepared["groups"], prepared["firsts"])["first_sighting_language"], {"fr": 1})


class Controls(unittest.TestCase):
    def test_controls_hold_on_a_clean_run(self):
        stories = [story(f"s{n}", n, f"widget plant {n}", major=0.9) for n in range(3)]
        result, _ = run_trial(stories, [filing("f1", 1001), filing("f2", 1002, text="gold mine")])
        a5 = result["a5"]
        self.assertEqual((a5["late_plants"], a5["late_returned"], a5["late_sections"], a5["twins"]), (6, 0, 0, 6))
        self.assertEqual(set(a5["twin_ranks"]), {1})
        self.assertFalse(a5["void"])

    def test_the_controls_search_every_e1_group_and_not_only_those_at_0_25(self):
        result, _ = run_trial([story("s", 1, "widget plant", major=0.22)], [filing("f1", 1001)])
        self.assertEqual(result["a5"]["late_plants"], 2)

    def test_a_twin_ranked_second_voids_the_run_though_trial_0_would_pass_it(self):
        def second(index, filings, by_cik, stories, control):
            control["twins"] += 1
            control["twin_ranks"].append(2)

        with mock.patch.object(probe, "search_all", side_effect=second):
            result, _ = run_trial([story("s", 1, "widget plant", major=0.9)], [filing("f1", 1001)])
        self.assertTrue(result["a5"]["void"])

    def test_a_returned_late_plant_or_a_late_real_section_voids_the_run(self):
        for key in ("late_returned", "late_sections"):
            with void_by(**{key: 1}):
                result, _ = run_trial([story("s", 1, "widget plant", major=0.9)], [filing("f1", 1001)])
            self.assertTrue(result["a5"]["void"], key)

    def test_a_void_run_exits_8(self):
        with tempfile.TemporaryDirectory() as folder:
            paths = [window_file(folder, [story("s", 1, "widget plant", major=0.9)]), census_file(folder, [filing("f1", 1001)])]
            with void_by(late_sections=1), mock.patch("sys.stdout", new_callable=io.StringIO):
                self.assertEqual(trial_a.main([*paths, "--json"]), probe.EXIT_CONTROL)

    def test_the_twins_are_the_20_groups_of_lowest_sha256_of_group_id(self):
        stories = [story(f"s{n}", n, f"widget plant number{n}", major=0.9) for n in range(25)]
        lowest = sorted(stories, key=lambda s: hashlib.sha256(s["story_id"].encode()).hexdigest())[:20]
        with mock.patch.object(probe, "plant_of", wraps=probe.plant_of) as planted:
            run_trial(stories, [filing("f1", 1001)])
        twins = {call.args[1] for call in planted.call_args_list if call.args[0] == "twin"}
        self.assertEqual(twins, {s["text"] for s in lowest})


class TrialBDraw(unittest.TestCase):
    def test_r1_labels_80_120_300_and_600_issuer_own_outside_as_amended_2026_12_09(self):
        self.assertEqual(trial_a.TRIAL_B_DRAW, {"E1 and G2": 80, "E1 not G2": 120, "outside E1, not issuer_own": 300, "outside E1, issuer_own": 600})

    def test_the_inside_top_up_is_80_and_120_more_e1_groups_in_the_same_pass(self):
        self.assertEqual(trial_a.TRIAL_B_TOP_UP, {"E1 and G2": 80, "E1 not G2": 120})

    def test_agents_label_1300_groups_in_the_window_besides_g2_not_e1(self):
        self.assertEqual(sum(trial_a.TRIAL_B_DRAW.values()) + sum(trial_a.TRIAL_B_TOP_UP.values()), 1300)

    def test_the_extension_still_draws_300_more_issuer_own_outside_groups(self):
        self.assertEqual(trial_a.TRIAL_B_EXTENSION, {"outside E1, issuer_own": 300})

    def test_the_draw_seed_is_link_entry_2(self):
        self.assertEqual(trial_a.TRIAL_B_SEED, "link-entry/2:")

    def test_every_drawn_stratum_is_one_strata_counts(self):
        firsts = [{"e1": e1, "g2": g2, "role": role, "p": None, "e1_025": False} for e1, g2, role in ((True, True, "x"), (True, False, "x"), (False, False, probe.ISSUER_OWN), (False, False, "x"))]
        drawn = set(trial_a.TRIAL_B_DRAW) | set(trial_a.TRIAL_B_TOP_UP) | set(trial_a.TRIAL_B_EXTENSION)
        self.assertLessEqual(drawn, set(trial_a.strata(firsts)))


class Window(unittest.TestCase):
    def store(self, folder: str, observed: list[str]) -> None:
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
        every = {**answers(major=0.3), **{name: {"probabilities": {"x": 1.0}} for name in FORBIDDEN}}
        for n, at in enumerate(observed):
            files[f"q{n}"] = {"state": f"text {n}"}
            files[f"a{n}"] = {"answers": {key: {"probabilities": value} for key, value in every.items()}}
            db.execute("INSERT INTO requests VALUES (?, ?, 0, 0, ?)", (f"k{n}", export.QUESTION_VERSION, f"q{n}"))
            db.execute("INSERT INTO labels VALUES (?, ?, ?, ?)", (f"s{n}", at, n, f"k{n}"))
            db.execute("INSERT INTO attempt_events VALUES (?, 'opened', ?, ?, NULL, NULL)", (f"t{n}", at, f"k{n}"))
            db.execute("INSERT INTO attempt_events VALUES (?, 'answered', ?, NULL, ?, NULL)", (f"t{n}", at, f"a{n}"))
            db.execute("INSERT INTO attempt_events VALUES (?, 'finalised', ?, NULL, NULL, 'ok')", (f"t{n}", at))
        db.commit()
        db.close()
        for name, content in files.items():
            (blobs / name).write_text(json.dumps(content))

    def test_a_window_holds_the_stories_in_from_to_with_the_two_answers_e1_reads_and_no_other(self):
        observed = [shifted(-1, START), START, shifted(-1, END), END]
        with tempfile.TemporaryDirectory() as folder:
            self.store(folder, observed)
            stories, options = window.stories_in(export.Store(folder), probe.micros(START), probe.micros(END))
        self.assertEqual([s["story_id"] for s in stories], ["s1", "s2"])
        self.assertEqual({key for s in stories for key in s["answers"]}, set(trial_a.E1_READS))
        self.assertEqual(options, OPTIONS)
        self.assertEqual(stories[0]["text"], "text 1")

    def test_the_day_bounds_reach_no_day_after_a_midnight_end(self):
        self.assertEqual(window.day_bounds(probe.micros(START), probe.micros(END)), ("2026-06-01", "2026-06-08"))
        self.assertEqual(window.day_bounds(probe.micros(START), probe.micros(END) + 1), ("2026-06-01", "2026-06-09"))

    def test_a_window_not_yet_closed_is_refused_before_any_store_is_read(self):
        now = dt.datetime(2026, 6, 7, tzinfo=dt.timezone.utc)
        with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
            window.write_window(START, END, pathlib.Path("unused"), now)
        self.assertEqual(raised.exception.code, "window_open")

    def test_a_window_reaching_the_test_window_before_it_closes_is_refused_before_any_store_is_read(self):
        cases = ((dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc), "window_blind"), (dt.datetime(2026, 12, 15, tzinfo=dt.timezone.utc), "input_missing"))
        for now, code in cases:
            with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
                window.write_window("2026-12-07T00:00:00Z", "2026-12-08T06:00:00Z", pathlib.Path("unused"), now)
            self.assertEqual(raised.exception.code, code)

    def test_an_export_reaching_the_test_window_before_it_closes_is_refused_before_any_store_is_read(self):
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        for at, code in (("2026-12-08T00:00:00.000001Z", "window_blind"), ("2026-12-08T00:00:00Z", "input_missing")):
            with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
                export.export(at, pathlib.Path("unused"), now)
            self.assertEqual(raised.exception.code, code)

    def test_a_window_file_with_an_answer_e1_does_not_read_is_refused(self):
        extra = story("s", 1, "text", read={**answers(), "category_stance": {"x": 1.0}})
        with tempfile.TemporaryDirectory() as folder, self.assertRaises(probe.Refused) as raised:
            trial_a.read_window(window_file(folder, [extra]))
        self.assertEqual(raised.exception.code, "input_schema_mismatch")


if __name__ == "__main__":
    unittest.main()
