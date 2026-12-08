"""Tests of `trial_a.py` and `window.py` on synthetic fixtures; no store, no network.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import datetime as dt
import json
import os
import pathlib
import sqlite3
import tempfile
import unittest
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


def census_file(folder: str, filings: list[dict], at: str = END) -> str:
    meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": at, "sets": ["production"], "options": OPTIONS}
    roster = {"type": "roster", "valid_at": EARLY, "observed_at": EARLY, "rows": ROWS}
    lines = {"roster": 1, "story": 0, "filing": len(filings)}
    return write_lines(folder, "census.ndjson", [meta, roster, *filings, {"type": "summary", "lines": lines}])


def run_trial(stories: list[dict], filings: list[dict], labels: dict | None = None, at: str = END) -> tuple[dict, list]:
    with tempfile.TemporaryDirectory() as folder:
        read = trial_a.read_window(window_file(folder, stories))
        return trial_a.trial_a(read, census_file(folder, filings, at), labels)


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

    def test_an_export_taken_before_the_windows_last_story_is_refused(self):
        with self.assertRaises(probe.Refused) as raised:
            run_trial([story("s", 1, self.ACME, major=0.9)], [filing("f1", 1001)], at=shifted(-1))
        self.assertEqual(raised.exception.code, "census_before_window")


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


class Controls(unittest.TestCase):
    def test_controls_hold_on_a_clean_run(self):
        stories = [story(f"s{n}", n, f"widget plant {n}", major=0.9) for n in range(3)]
        result, _ = run_trial(stories, [filing("f1", 1001), filing("f2", 1002, text="gold mine")])
        a5 = result["a5"]
        self.assertEqual((a5["late_plants"], a5["late_returned"], a5["late_sections"], a5["twins"]), (6, 0, 0, 6))
        self.assertEqual(set(a5["twin_ranks"]), {1})
        self.assertFalse(a5["void"])

    def test_a_twin_ranked_second_voids_the_run_though_trial_0_would_pass_it(self):
        def second(index, filings, by_cik, stories, control):
            control["twins"] += 1
            control["twin_ranks"].append(2)

        with mock.patch.object(probe, "search_all", side_effect=second):
            result, _ = run_trial([story("s", 1, "widget plant", major=0.9)], [filing("f1", 1001)])
        self.assertTrue(result["a5"]["void"])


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

    def test_a_window_file_with_an_answer_e1_does_not_read_is_refused(self):
        extra = story("s", 1, "text", read={**answers(), "category_stance": {"x": 1.0}})
        with tempfile.TemporaryDirectory() as folder, self.assertRaises(probe.Refused) as raised:
            trial_a.read_window(window_file(folder, [extra]))
        self.assertEqual(raised.exception.code, "input_schema_mismatch")


if __name__ == "__main__":
    unittest.main()
