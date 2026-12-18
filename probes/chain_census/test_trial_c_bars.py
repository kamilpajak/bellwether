"""`trial_c.py bars` on synthetic results, pair labels, F-5 outputs and stores."""

from __future__ import annotations

import io
import json
import os
import pathlib
import shutil
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

import trial_b
import trial_c
import trial_c_bars as bars
import trial_c_store as store_mod


def category(top: list[str], source: str | None = None, also: list[str] | None = None) -> dict:
    return {"text": "makers", "keywords": [], "category": top, "near_negative": [], "random_control": [], "cache": {"source": source, "also_matches": also or []}}


def ask(cik: str, verdict: str, arm: str = "category", rank: int = 0, draw: int = 0) -> dict:
    return {"draw": draw, "category": 0, "cik": cik, "arm": arm, "rank": rank, "outcome": "ok", "verdict": verdict}


def record(group_id: str, label: str = "category", top: list[str] | None = None, stage4: list[dict] | None = None, story: list[str] | None = None,
           oracle: list[str] | None = None, outcomes: tuple[str, ...] = ("ok", "ok"), categories: list[dict] | None = None) -> dict:
    top = [] if top is None else top
    draws = [{"outcome": o, "categories": (categories if categories is not None else [category(top)]) if o == "ok" else []} for o in outcomes]
    return {"group_id": group_id, "label": label, "story_text": story or [], "oracle": oracle or [], "draws": draws, "stage4": stage4 or []}


def labels_of(folder: str, pairs: dict[tuple[str, str], str], **meta) -> str:
    head = {"type": "meta", "schema": bars.PAIR_LABELS_SCHEMA, "rules": bars.PAIR_RULES, "rules_sha256": bars.PAIR_RULES_SHA256, **meta}
    lines = [head, *({"group_id": g, "cik": c, "label": label} for (g, c), label in pairs.items())]
    path = pathlib.Path(folder, "pair-labels.ndjson")
    path.write_text("".join(json.dumps(line) + "\n" for line in lines), encoding="utf-8")
    return str(path)


def f5_of(folder: str, ids: list[str], marks: dict[int, list[int]]) -> tuple[str, str]:
    """F-5's batch.ids and output: line n marks the earlier lines `marks[n]` as its event."""
    lines = [bars.F5_HEADER]
    lines += [f"{n}\t{g}\t{','.join(map(str, marks[n])) if n in marks else '-'}\t-" for n, g in enumerate(ids, 1)]
    lines.append(f"# end: {len(ids)} lines")
    ids_path, out_path = pathlib.Path(folder, "batch.ids"), pathlib.Path(folder, "output.txt")
    ids_path.write_text("\n".join(ids) + "\n", encoding="utf-8")
    out_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return str(ids_path), str(out_path)


class Bars(unittest.TestCase):

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(self.folder, ignore_errors=True))

    def result(self, records: list[dict], **more) -> str:
        path = pathlib.Path(self.folder, "result.json")
        path.write_text(json.dumps({"schema": trial_c.SCHEMA, "mode": "send", "caveats": [], "stopped": None, "groups": records, **more}), encoding="utf-8")
        return str(path)

    def read(self, records: list[dict], pairs: dict | None = None, marks: dict | None = None, store: str | None = None, **more) -> dict:
        argv = ["bars", "--result", self.result(records, **more)]
        if pairs is not None:
            argv += ["--pair-labels", labels_of(self.folder, pairs)]
        if marks is not None:
            ids, out = f5_of(self.folder, [r["group_id"] for r in records], marks)
            argv += ["--f5-ids", ids, "--f5-output", out]
        argv += ["--store", store] if store else []
        status, out, err = self.main(argv)
        self.assertEqual((status, err), (0, ""))
        return json.loads(out)["bars"]

    def main(self, argv: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(argv)
        return status, out.getvalue(), err.getvalue()

    def test_every_bar_l1_to_l11_is_printed_and_one_whose_input_is_absent_is_not_readable_with_its_reason(self):
        found = self.read([record("g1", top=["c1"], stage4=[ask("c1", "linked")])])
        reasons = {bar: (one["status"], one.get("reason")) for bar, one in found.items() if one["status"] == bars.NOT_READABLE}
        self.assertEqual(set(found), {"L1", "L2", "L3", "L4", "L4o", "L5a", "L5b", "L5c", "L5e", "L6", "L7", "L8", "L9", "L10", "L11"})
        self.assertEqual(reasons["L6"][1], "not read (answer 90.3)")
        self.assertEqual({bar: reason for bar, (_s, reason) in reasons.items() if bar in ("L4", "L5b", "L5c", "L7", "L9", "L11")},
                         {"L4": "needs the pair labels and F-5's event map", "L5b": "needs the pair labels", "L5c": "needs the pair labels and F-5's event map",
                          "L7": "needs the pair labels and F-5's event map", "L9": "needs the store", "L11": "needs F-5's event map"})
        self.assertEqual(sorted(reasons), ["L10", "L11", "L2", "L3", "L4", "L4o", "L5a", "L5b", "L5c", "L5e", "L6", "L7", "L8", "L9"])
        self.assertEqual((found["L1"]["pass_line"], found["L7"]["if_missed"]), ("≥ 95%; ≤ 5%", "under 20% point: kill"))

    def test_l1_reads_answered_drafts_only_and_counts_a_removed_name_as_naming_a_company(self):
        def l1(outcomes: tuple[str, ...], removed: bool = False) -> dict:
            one = record("g1", outcomes=outcomes)
            one["draws"][0]["removed_keywords"] = ["acme"] if removed else []
            return self.read([one])["L1"]

        drafts = ("ok",) * 18 + ("names_a_company", "unparseable", "not_sent", "failed", "per_call_ceiling")
        passed, one_more, named = l1(drafts), l1(drafts + ("schema_violation",)), l1(drafts, removed=True)
        self.assertEqual((passed["status"], passed["drafts"], passed["parsed"], passed["names_a_company"]), ("pass", 20, 0.95, 0.05))
        self.assertEqual((one_more["status"], named["status"], named["names_a_company"]), ("missed", "missed", 0.1))
        self.assertEqual(l1(("not_sent", "failed"))["status"], bars.NOT_READABLE)

    def test_l2_reads_no_category_on_not_category_a_category_on_category_and_links_per_control(self):
        positives = [record(f"p{n}", outcomes=("ok",) * 5) for n in range(2)]
        negatives = [record(f"n{n}", "not_category", categories=[], outcomes=("ok",) * 4) for n in range(2)]
        negatives[0]["draws"][0]["categories"] = [category(["c1"])]
        passed = self.read(positives + negatives)["L2"]
        negatives[1]["stage4"] = [ask("c1", "linked"), ask("c2", "linked"), ask("c3", "linked"), ask("c4", "linked", arm="near_negative")]
        links = self.read(positives + negatives)["L2"]
        negatives[1]["stage4"] = []
        negatives[1]["draws"][1]["categories"] = [category(["c1"])]
        fewer = self.read(positives + negatives)["L2"]
        self.assertEqual((passed["status"], passed["no_category_on_not_category"], passed["category_on_category"]), ("pass", 0.875, 1.0))
        self.assertEqual((links["status"], links["links_per_not_category_group"]), ("missed", 1.5))
        self.assertEqual((fewer["status"], fewer["no_category_on_not_category"]), ("pass", 0.75))

    def test_l4_is_one_vote_per_f5_event_and_needs_the_10_pp_margin_over_story_text(self):
        # g1 and g2 are one event (F-5 marks line 2 with line 1): 5 + 5 yes pairs are one vote of 1.0.
        records = [record(g, top=[f"{g}c{n}" for n in range(5)], story=[f"{g}s"]) for g in ("g1", "g2", "g3", "g4")]
        pairs = {(r["group_id"], cik): "no" for r in records for cik in r["draws"][0]["categories"][0]["category"] + r["story_text"]}
        pairs |= {("g1", f"g1c{n}"): "yes" for n in range(5)} | {("g2", f"g2c{n}"): "yes" for n in range(5)} | {("g3", "g3c0"): "yes"}
        found = self.read(records, pairs, marks={2: [1]})
        expected = trial_b.wilson(1.0 + 0.2 + 0.0, 3)
        self.assertEqual((found["L4"]["status"], found["L4"]["precision_at_5"]), ("between", expected))
        self.assertEqual(found["L4"]["sign_test"], {"wins": 2, "losses": 0, "ties": 1, "p_one_sided": 0.25})
        pooled = self.read(records, pairs, marks={})["L4"]["precision_at_5"]
        self.assertEqual(pooled["n"], 4)
        story = dict(pairs) | {(r["group_id"], r["story_text"][0]): "yes" for r in records}
        self.assertEqual(self.read(records, story, marks={2: [1]})["L4"]["status"], "missed")

    def test_l4_passes_on_the_wilson_lower_bound_and_is_not_readable_when_a_top_5_pair_is_unlabelled(self):
        records = [record(f"g{n}", top=[f"g{n}c{k}" for k in range(5)], story=[f"g{n}s"], oracle=[f"g{n}o"]) for n in range(20)]
        pairs = {(r["group_id"], cik): "yes" for r in records for cik in r["draws"][0]["categories"][0]["category"]}
        pairs |= {(r["group_id"], r["story_text"][0]): "no" for r in records} | {(r["group_id"], r["oracle"][0]): "unsure" for r in records}
        found = self.read(records, pairs, marks={})
        del pairs[("g3", "g3c4")]
        unlabelled = self.read(records, pairs, marks={})
        self.assertEqual((found["L4"]["status"], found["L4o"]["status"], found["L4o"]["oracle_l4"], found["L4o"]["fault"]), ("pass", "report", "missed", None))
        self.assertEqual((unlabelled["L4"]["status"], unlabelled["L4"]["reason"]), (bars.NOT_READABLE, "1 of 140 top-5 pairs of the three arms have no pair label"))

    def test_l4o_names_stage_2_when_the_oracle_passes_and_stage_2_misses_else_stage_3(self):
        records = [record(f"g{n}", top=[f"g{n}c"], story=[f"g{n}s"], oracle=[f"g{n}o"]) for n in range(20)]
        pairs = {(r["group_id"], cik): "no" for r in records for cik in (f"{r['group_id']}c", f"{r['group_id']}s")}
        oracle_yes = pairs | {(r["group_id"], f"{r['group_id']}o"): "yes" for r in records}
        oracle_no = pairs | {(r["group_id"], f"{r['group_id']}o"): "no" for r in records}
        faults = [self.read(records, p, marks={})["L4o"]["fault"] for p in (oracle_yes, oracle_no)]
        self.assertEqual(faults, ["stage 2", "stage 3"])

    def test_l5a_reads_linked_on_answered_random_controls_and_l5b_on_near_negatives_labelled_no(self):
        controls = [ask(f"r{n}", "linked" if n == 0 else "not_linked", arm="random_control") for n in range(20)]
        near = [ask("n1", "linked", arm="near_negative"), ask("n2", "not_linked", arm="near_negative"), ask("n3", "linked", arm="near_negative")]
        pairs = {("g1", "n1"): "no", ("g1", "n2"): "no", ("g1", "n3"): "yes"}
        found = self.read([record("g1", stage4=controls + near)], pairs)
        more = self.read([record("g1", stage4=controls + [ask("r20", "linked", arm="random_control")])], {})
        self.assertEqual((found["L5a"]["status"], found["L5a"]["linked"]["rate"]), ("pass", 0.05))
        self.assertEqual((found["L5b"]["status"], found["L5b"]["linked"]["k"], found["L5b"]["linked"]["n"]), ("missed", 1, 2))
        self.assertEqual((more["L5a"]["status"], more["L5b"]["status"]), ("missed", bars.NOT_READABLE))

    def test_l5c_precision_is_per_event_and_recall_pools_the_yes_pairs_of_every_arm(self):
        records = []
        for n in range(30):
            g = f"g{n}"
            records.append(record(g, top=[f"{g}a", f"{g}b"], story=[f"{g}s"], stage4=[ask(f"{g}a", "linked", draw=0), ask(f"{g}a", "not_linked", draw=1), ask(f"{g}b", "not_linked")]))
        pairs = {(f"g{n}", f"g{n}a"): "yes" for n in range(30)} | {(f"g{n}", f"g{n}b"): "unsure" for n in range(30)}
        found = self.read(records, pairs, marks={})["L5c"]
        pairs |= {(f"g{n}", f"g{n}{arm}"): "yes" for n in range(30) for arm in "bs"}
        pooled = self.read(records, pairs, marks={})["L5c"]
        self.assertEqual((found["status"], found["precision"]["rate"], found["pooled_recall"]["rate"]), ("pass", 1.0, 1.0))
        self.assertEqual((pooled["status"], pooled["pooled_recall"]["k"], pooled["pooled_recall"]["n"]), ("missed", 30, 90))
        del pairs[("g0", "g0a")]
        self.assertEqual(self.read(records, pairs, marks={})["L5c"]["status"], bars.NOT_READABLE)

    def test_l5e_compares_stage_4_with_the_best_ranked_pairs_at_its_own_link_count(self):
        stage4 = [ask("c0", "not_linked", rank=0), ask("c1", "not_linked", rank=1), ask("c2", "linked", rank=2), ask("c3", "linked", rank=3)]
        pairs = {("g1", "c0"): "no", ("g1", "c1"): "no", ("g1", "c2"): "yes", ("g1", "c3"): "yes"}
        found = self.read([record("g1", stage4=stage4)], pairs)["L5e"]
        flipped = self.read([record("g1", stage4=stage4)], pairs | {("g1", "c0"): "yes", ("g1", "c1"): "yes"})["L5e"]
        self.assertEqual((found["status"], found["stage4_precision"], found["rank_rule_precision"], found["links"]), ("pass", 1.0, 0.0, 2))
        self.assertEqual((flipped["status"], flipped["rank_rule_precision"]), ("missed", 1.0))

    def test_l7_passes_on_the_wilson_lower_bound_over_20_and_kills_under_20_point(self):
        def l7(hits: int, events: int = 20) -> dict:
            records = [record(f"g{n}", stage4=[ask("c", "linked")]) for n in range(events)]
            pairs = {(f"g{n}", "c"): "yes" if n < hits else "no" for n in range(events)}
            return self.read(records, pairs, marks={})["L7"]

        self.assertEqual([l7(k)["status"] for k in (8, 7, 4, 3)], ["pass", "between", "between", "missed"])
        self.assertEqual(l7(8)["events_with_a_correct_new_link"]["low"] > 0.20, True)

    def test_under_the_rank_rule_l5c_and_l7_read_its_top_k_and_l5e_is_not_readable(self):
        records = [record(f"g{n}", top=[f"g{n}a", f"g{n}b"]) | {"rank_rule": {"k": 1, "links": [f"g{n}a"], "reported": [f"g{n}a", f"g{n}b"]}} for n in range(20)]
        pairs = {(f"g{n}", f"g{n}a"): "yes" if n < 8 else "no" for n in range(20)} | {(f"g{n}", f"g{n}b"): "yes" for n in range(20)}
        found = self.read(records, pairs, marks={}, link="rank")
        hits = found["L7"]["events_with_a_correct_new_link"]
        self.assertEqual((found["L7"]["status"], hits["k"], hits["n"], found["L5c"]["precision"]["rate"]), ("pass", 8, 20, 0.4))
        self.assertEqual(found["L5e"]["status"], bars.NOT_READABLE)

    def test_under_the_rank_rule_l5c_reads_precision_against_40_percent_and_only_reports_the_pooled_recall(self):
        records = [record(f"g{n}", top=[f"g{n}a"]) | {"rank_rule": {"k": 1, "links": [f"g{n}a"], "reported": [f"g{n}a"]}} for n in range(20)]
        asked = [record(f"g{n}", top=[f"g{n}a"], stage4=[ask(f"g{n}a", "linked")]) for n in range(20)]
        pairs = {(f"g{n}", f"g{n}a"): "yes" if n < 18 else "no" for n in range(20)}
        rank = self.read(records, pairs, marks={}, link="rank")["L5c"]
        stage4 = self.read(asked, pairs, marks={})["L5c"]
        self.assertEqual((rank["status"], rank["pass_line"], stage4["status"], stage4["pass_line"]), ("pass", "≥ 40%; pooled recall reported", "between", "≥ 70%; ≥ 60%"))
        self.assertTrue(0.40 <= rank["precision"]["low"] < 0.70)
        more_yes = pairs | {(f"g{n}", other): "yes" for n in range(20) for other in "xy"}
        low_recall = self.read(records, more_yes, marks={}, link="rank")["L5c"]
        asked_low = self.read(asked, more_yes, marks={})["L5c"]
        self.assertEqual((low_recall["status"], low_recall["pooled_recall"]["n"], asked_low["status"]), ("pass", 58, "missed"))
        self.assertLess(low_recall["pooled_recall"]["high"], bars.L5C_RECALL)

    def test_under_the_rank_rule_l5c_is_missed_not_unreadable_when_no_pair_is_labelled_yes(self):
        records = [record(f"g{n}", top=[f"g{n}a"]) | {"rank_rule": {"k": 1, "links": [f"g{n}a"], "reported": [f"g{n}a"]}} for n in range(20)]
        asked = [record(f"g{n}", top=[f"g{n}a"], stage4=[ask(f"g{n}a", "linked")]) for n in range(20)]
        pairs = {(f"g{n}", f"g{n}a"): "no" for n in range(20)}
        rank = self.read(records, pairs, marks={}, link="rank")["L5c"]
        stage4 = self.read(asked, pairs, marks={})["L5c"]
        self.assertEqual((rank["status"], rank["precision"]["k"], rank["pooled_recall"], stage4["status"]), ("missed", 0, None, bars.NOT_READABLE))

    def test_under_the_rank_rule_l7_kills_only_when_the_wilson_upper_bound_is_under_20_and_reports_the_point(self):
        def l7(hits: int, link: str) -> dict:
            if link == "rank":
                records = [record(f"g{n}", top=["c"]) | {"rank_rule": {"k": 1, "links": ["c"], "reported": ["c"]}} for n in range(20)]
            else:
                records = [record(f"g{n}", stage4=[ask("c", "linked")]) for n in range(20)]
            pairs = {(f"g{n}", "c"): "yes" if n < hits else "no" for n in range(20)}
            return self.read(records, pairs, marks={}, link=link)["L7"]

        rank = {k: l7(k, "rank") for k in (8, 3, 1, 0)}
        self.assertEqual([one["status"] for one in rank.values()], ["pass", "between", "between", "missed"])
        self.assertEqual([l7(k, "stage4")["status"] for k in (8, 3, 1, 0)], ["pass", "missed", "missed", "missed"])
        self.assertEqual((rank[1]["events_with_a_correct_new_link"]["rate"], rank[1]["pass_line"], rank[1]["if_missed"]),
                         (0.05, "Wilson lower > 20%", "Wilson upper < 20%: kill"))

    def test_under_the_rank_rule_l5a_and_l5b_report_the_yes_share_of_the_controls_and_near_negatives_top_1_pairs(self):
        def rank(n: int) -> dict:
            return {"k": 1, "links": [], "reported": [], "random_control": [f"r{n}"], "near_negative": [f"n{n}"]}

        records = [record(f"g{n}") | {"rank_rule": rank(n)} for n in range(20)] + [record("x0", label="not_category") | {"rank_rule": rank(0)}]

        def read(controls_yes: int, near_yes: int, drop: tuple[str, str] | None = None) -> dict:
            pairs = {(f"g{n}", f"r{n}"): "yes" if n < controls_yes else "no" for n in range(20)}
            pairs |= {(f"g{n}", f"n{n}"): "yes" if n < near_yes else "unsure" for n in range(20)}
            pairs.pop(drop, None)
            return self.read(records, pairs, link="rank")

        found, more = read(1, 4), read(20, 20)
        shares = [(one[bar]["status"], one[bar]["top_1_labelled_yes"]["k"], one[bar]["top_1_labelled_yes"]["n"]) for one in (found, more) for bar in ("L5a", "L5b")]
        self.assertEqual(shares, [("report", 1, 20), ("report", 4, 20), ("report", 20, 20), ("report", 20, 20)])
        lines = {bar: (found[bar]["pass_line"], found[bar]["if_missed"]) for bar in ("L5a", "L5b")}
        self.assertEqual(lines, {"L5a": ("report: random controls' top-1 pairs labelled `yes`", "—"), "L5b": ("report: near negatives' top-1 pairs labelled `yes`", "—")})
        unlabelled = read(1, 4, drop=("g3", "r3"))
        self.assertEqual((unlabelled["L5a"]["status"], unlabelled["L5b"]["status"]), (bars.NOT_READABLE, "report"))
        self.assertEqual(self.read(records, None, link="rank")["L5b"]["status"], bars.NOT_READABLE)

    def test_under_the_rank_rule_a_result_with_no_top_1_of_the_controls_leaves_l5a_and_l5b_not_readable(self):
        records = [record(f"g{n}") | {"rank_rule": {"k": 1, "links": [], "reported": []}} for n in range(3)]
        found = self.read(records, {}, link="rank")
        self.assertEqual({bar: found[bar]["status"] for bar in ("L5a", "L5b")}, {"L5a": bars.NOT_READABLE, "L5b": bars.NOT_READABLE})

    def test_under_the_rank_rule_empty_control_and_near_negative_lists_leave_l5a_and_l5b_not_readable(self):
        records = [record(f"g{n}") | {"rank_rule": {"k": 1, "links": [], "reported": [], "random_control": [], "near_negative": []}} for n in range(3)]
        found = self.read(records, {}, link="rank")
        self.assertEqual({bar: (found[bar]["status"], found[bar]["reason"]) for bar in ("L5a", "L5b")},
                         {"L5a": (bars.NOT_READABLE, "no `random_control` pair"), "L5b": (bars.NOT_READABLE, "no `near_negative` pair")})

    def test_l7_reports_its_share_over_the_events_with_any_yes_pair_and_reads_its_status_as_before(self):
        records = [record(f"g{n}", top=["c"], story=["s"], stage4=[ask("c", "linked")]) for n in range(10)]
        pairs = {(f"g{n}", "c"): "yes" if n < 2 else "no" for n in range(10)} | {(f"g{n}", "s"): "yes" if 2 <= n < 5 else "no" for n in range(10)}
        found = self.read(records, pairs, marks={})["L7"]
        ceiling = found["l7_over_events_with_any_yes"]
        self.assertEqual((found["events_with_a_correct_new_link"]["n"], ceiling["k"], ceiling["n"], found["status"]), (10, 2, 5, "between"))
        none = self.read(records, {pair: "no" for pair in pairs}, marks={})["L7"]
        self.assertEqual((none["l7_over_events_with_any_yes"], none["status"]), (None, "missed"))

    def test_under_the_rank_rule_l9_is_not_readable_for_want_of_stage_4(self):
        root = os.path.join(self.folder, "store")
        store_mod.Store(root).close()
        found = self.read([record("g1")], store=root, link="rank")["L9"]
        self.assertEqual((found["status"], found["reason"]), (bars.NOT_READABLE, "no stage 4"))

    def test_l9_reads_the_first_50_stage_4_costs_from_the_store_read_only(self):
        root = os.path.join(self.folder, "store")
        store = store_mod.Store(root)
        at = trial_c.dt.datetime(2026, 12, 18, tzinfo=trial_c.dt.timezone.utc)
        for n in range(60):
            key = f"k{n}"
            store.db.execute("INSERT INTO requests VALUES (?, 'stage4', 'g1', 'x', 1, 300)", (key,))
            for event in ("opened", "finalised"):
                cost = (190 if n < 50 else 900) if event == "finalised" else None
                store.db.execute("INSERT INTO attempt_events (attempt_id, event, idempotency_key, at, worst_case, outcome, cost) VALUES (?, ?, ?, ?, 300, 'ok', ?)",
                                 (f"a{n:03}", event, key, store_mod.now_text(at + trial_c.dt.timedelta(seconds=n)), cost))
        store.close()
        before = pathlib.Path(root, store_mod.DATABASE).read_bytes()
        found = self.read([record("g1")], store=root)["L9"]
        self.assertEqual((found["status"], found["first_50_micro_usd"], found["requests"]), ("pass", 190, 60))
        self.assertEqual(pathlib.Path(root, store_mod.DATABASE).read_bytes(), before)
        self.assertEqual(bars.l9([300] * 49)["status"], bars.NOT_READABLE)
        self.assertEqual(bars.l9([201] * 50)["status"], "missed")

    def test_l11_counts_joins_across_f5_events_as_wrong_and_reports_same_event_pairs_the_cache_missed(self):
        records = [record("g1"), record("g2", categories=[category([], source="g1:0:0")]), record("g3", categories=[category([], source="g1:1:0")]), record("g4")]
        found = self.read(records, marks={2: [1], 4: [3]})["L11"]
        self.assertEqual((found["status"], found["joins"], found["wrong"], found["same_event_pairs"], found["missed"]), ("missed", 4, 2, 2, 1))
        same = self.read(records, marks={2: [1], 3: [1]})["L11"]
        self.assertEqual((same["status"], same["wrong"], same["missed"]), ("pass", 0, 1))

    def test_the_f5_event_map_follows_count_f5_events_and_refuses_an_output_of_other_ids(self):
        ids, out = f5_of(self.folder, ["a", "b", "c", "d"], {3: [1], 4: [3]})
        self.assertEqual(bars.read_events(ids, out, ["a", "b", "c", "d", "z"]), {"a": "a", "b": "b", "c": "a", "d": "a", "z": "z"})
        self.assertEqual(bars.read_events(ids, out, ["b", "d"]), {"b": "b", "d": "d"})
        pathlib.Path(ids).write_text("a\nb\nx\nd\n", encoding="utf-8")
        status, _out, err = self.main(["bars", "--result", self.result([record("a")]), "--f5-ids", ids, "--f5-output", out])
        self.assertEqual((status, json.loads(err)["error"]["code"]), (2, "input_unparseable"))

    def test_a_pair_label_file_of_other_rules_a_pair_twice_or_another_label_is_refused(self):
        result = self.result([record("g1")])
        codes = []
        for meta, pairs in (({"rules_sha256": "0" * 64}, {}), ({"rules": "PAIR-LABELS-v4"}, {}), ({}, {("g1", "c"): "maybe"})):
            codes.append(self.main(["bars", "--result", result, "--pair-labels", labels_of(self.folder, pairs, **meta)]))
        twice = labels_of(self.folder, {("g1", "c"): "yes"})
        pathlib.Path(twice).write_text(pathlib.Path(twice).read_text() + json.dumps({"group_id": "g1", "cik": "c", "label": "no"}) + "\n", encoding="utf-8")
        codes.append(self.main(["bars", "--result", result, "--pair-labels", twice]))
        found = [(status, json.loads(err)["error"]["code"], out) for status, out, err in codes]
        self.assertEqual(found, [(2, "input_schema_mismatch", "")] * 2 + [(2, "input_unparseable", "")] * 2)

    def test_the_command_needs_both_f5_files_a_trial_c_result_and_prints_its_inputs_sha256(self):
        result = self.result([record("g1")])
        lone = self.main(["bars", "--result", result, "--f5-ids", result])
        other = pathlib.Path(self.folder, "other.json")
        other.write_text(json.dumps({"schema": "chain_census.trial_b/1", "groups": []}), encoding="utf-8")
        foreign = self.main(["bars", "--result", str(other)])
        absent = self.main(["bars", "--result", str(other) + ".none"])
        self.assertEqual([(s, json.loads(e)["error"]["code"]) for s, _o, e in (lone, foreign, absent)],
                         [(2, "invalid_argument"), (2, "input_schema_mismatch"), (4, "input_absent")])
        status, out, _err = self.main(["bars", "--result", result])
        printed = json.loads(out)
        self.assertEqual((status, printed["schema"], printed["inputs_sha256"]["result"], printed["groups"]), (0, bars.SCHEMA, trial_c.digest(pathlib.Path(result).read_bytes()), 1))

    def test_a_stopped_runs_result_is_refused_and_no_bar_is_printed(self):
        stop = {"code": "cost_cap_reached", "message": "cap", "group": None}
        path = pathlib.Path(self.folder, "stopped.json")
        path.write_text(json.dumps({"schema": trial_c.SCHEMA, "mode": "send", "caveats": [], "stopped": stop, "groups": [record("g1", top=["c1"])]}), encoding="utf-8")
        status, out, err = self.main(["bars", "--result", str(path)])
        self.assertEqual((status, out, json.loads(err)["error"]["code"]), (2, "", "result_stopped"))


if __name__ == "__main__":
    unittest.main()
