"""Tests of `trial_b.py` on synthetic fixtures; no store, no network.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import contextlib
import datetime as dt
import hashlib
import io
import json
import pathlib
import tempfile
import unittest

import export
import probe
import trial_a
import trial_b
from test_trial_a import story, window_file, write_lines

TEST_FROM, TEST_TO, WEEK2_TO = "2026-12-08T00:00:00Z", "2026-12-15T00:00:00Z", "2026-12-22T00:00:00Z"
AFTER_ALL = dt.datetime(2026, 12, 23, tzinfo=dt.timezone.utc)
SIZES = {"E1 and G2": 200, "E1 not G2": 300, "outside E1, not issuer_own": 400, "outside E1, issuer_own": 700}


def entry(group_id: str) -> str:
    return hashlib.sha256(f"link-entry/2:{group_id}".encode()).hexdigest()


def first(group_id: str, stratum: str, at: str = "2026-12-10T00:00:00Z", g2: bool | None = None) -> dict:
    e1 = stratum in trial_b.INSIDE
    return {
        "group_id": group_id,
        "t": probe.micros(at),
        "observed_at": at,
        "seq": 1,
        "size": 1,
        "e1": e1,
        "g2": stratum == "E1 and G2" if g2 is None else g2,
        "role": probe.ISSUER_OWN if stratum == "outside E1, issuer_own" else "third_party_research",
        "p": None,
        "e1_025": False,
        "text": f"text of {group_id}",
    }


def population(sizes: dict = SIZES, at: str = "2026-12-10T00:00:00Z", tag: str = "") -> list[dict]:
    return [first(f"{tag}{n}-{i}", stratum, at) for n, (stratum, size) in enumerate(sizes.items()) for i in range(size)]


def roles_by_stratum(made: dict, role: str) -> dict[str, list[str]]:
    found: dict[str, list[str]] = {}
    for group_id, e in made["drawn"].items():
        if role in e["roles"]:
            found.setdefault(trial_a.stratum_of(e["first"]), []).append(group_id)
    return found


def week1() -> tuple[int, int]:
    return probe.micros(TEST_FROM), probe.micros(TEST_TO)


class Draw(unittest.TestCase):
    def test_the_registered_draw_takes_80_120_300_and_600_and_the_top_up_80_and_120(self):
        made = trial_b.draw(population(), "test", week1())
        self.assertEqual(made["counts"][trial_b.REGISTERED], trial_a.TRIAL_B_DRAW)
        self.assertEqual(made["counts"][trial_b.TOP_UP], trial_a.TRIAL_B_TOP_UP)
        self.assertEqual({k: len(v) for k, v in roles_by_stratum(made, trial_b.REGISTERED).items()}, {"E1 and G2": 80, "E1 not G2": 120, "outside E1, not issuer_own": 300, "outside E1, issuer_own": 600})
        self.assertEqual(made["shortfall"], {})

    def test_the_registered_draw_is_the_lowest_link_entry_2_digests_of_each_stratum(self):
        firsts = population()
        made = trial_b.draw(firsts, "test", week1())
        for stratum, drawn in roles_by_stratum(made, trial_b.REGISTERED).items():
            members = sorted((f["group_id"] for f in firsts if trial_a.stratum_of(f) == stratum), key=entry)
            self.assertEqual(sorted(drawn, key=entry), members[: len(drawn)], stratum)

    def test_the_top_up_is_the_next_groups_in_digest_order_and_never_a_registered_one(self):
        firsts = population()
        made = trial_b.draw(firsts, "test", week1())
        top_up = roles_by_stratum(made, trial_b.TOP_UP)
        for stratum, n in trial_a.TRIAL_B_DRAW.items():
            members = sorted((f["group_id"] for f in firsts if trial_a.stratum_of(f) == stratum), key=entry)
            if stratum in top_up:
                self.assertEqual(sorted(top_up[stratum], key=entry), members[n : n + trial_a.TRIAL_B_TOP_UP[stratum]])
        self.assertFalse([g for g, e in made["drawn"].items() if len(e["roles"]) > 1])

    def test_a_stratum_short_of_its_count_is_drawn_whole_and_reported(self):
        made = trial_b.draw(population({**SIZES, "E1 and G2": 100}), "test", week1())
        self.assertEqual(made["counts"][trial_b.TOP_UP]["E1 and G2"], 20)
        self.assertEqual(made["shortfall"], {"top_up: E1 and G2": 60})

    def test_every_g2_not_e1_group_is_drawn_beside_its_outside_stratum(self):
        extra = [first(f"g2-{i}", "outside E1, issuer_own", g2=True) for i in range(3)]
        made = trial_b.draw(population() + extra, "test", week1())
        self.assertEqual(made["counts"][trial_b.G2_NOT_E1], {"G2 not E1": 3})
        self.assertTrue(all(trial_b.G2_NOT_E1 in made["drawn"][f"g2-{i}"]["roles"] for i in range(3)))

    def test_the_extension_draws_300_issuer_own_outside_groups_first_sighted_2026_12_15_to_21(self):
        week1 = population(tag="w1-")
        week2 = population(at="2026-12-16T00:00:00Z", tag="w2-")
        made = trial_b.draw(week1 + week2, "extension", (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)))
        self.assertEqual(made["counts"], {trial_b.EXTENSION: {"outside E1, issuer_own": 300}})
        self.assertTrue(all(g.startswith("w2-") for g in made["drawn"]))
        members = sorted((f["group_id"] for f in week2 if trial_a.stratum_of(f) == "outside E1, issuer_own"), key=entry)
        self.assertEqual(sorted(made["drawn"], key=entry), members[:300])

    def test_the_trial_c_forward_draw_is_80_and_120_inside_groups_of_the_next_block(self):
        self.assertEqual(trial_b.TRIAL_C_FORWARD, {"E1 and G2": 80, "E1 not G2": 120})
        week2 = population(at="2026-12-16T00:00:00Z")
        made = trial_b.draw(population(tag="w1-") + week2, "trial-c-forward", (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)))
        self.assertEqual(made["counts"], {trial_b.FORWARD: {"E1 and G2": 80, "E1 not G2": 120}})
        for stratum, drawn in roles_by_stratum(made, trial_b.FORWARD).items():
            members = sorted((f["group_id"] for f in week2 if trial_a.stratum_of(f) == stratum), key=entry)
            self.assertEqual(sorted(drawn, key=entry), members[: len(drawn)])


    def test_a_week_2_block_takes_a_first_sighting_at_2026_12_15t00z_and_none_at_2026_12_22t00z(self):
        span = (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO))
        edge = [first("at-start", "outside E1, issuer_own", trial_b.FORWARD_FROM), first("at-end", "outside E1, issuer_own", trial_b.FORWARD_TO)]
        before = first("before", "outside E1, issuer_own")
        before["t"] = span[0] - 1
        made = trial_b.draw(edge + [before], "extension", span)
        self.assertEqual(set(made["drawn"]), {"at-start"})


class Batches(unittest.TestCase):
    def test_a_batch_line_holds_the_group_id_and_the_text_and_nothing_else(self):
        made = trial_b.draw(population(), "test", week1())
        for labeller in trial_b.LABELLERS:
            lines = trial_b.batch_lines(made["drawn"], labeller)
            self.assertEqual({tuple(sorted(line)) for line in lines}, {("group_id", "text")})
            self.assertEqual(len(lines), 1300)

    def test_a_batch_is_ordered_by_the_labellers_own_seed_and_not_by_stratum_or_entry_digest(self):
        made = trial_b.draw(population(), "test", week1())
        orders = {}
        for labeller in trial_b.LABELLERS:
            ids = [line["group_id"] for line in trial_b.batch_lines(made["drawn"], labeller)]
            seed = f"link-batch/1:{labeller}:"
            self.assertEqual(ids, sorted(ids, key=lambda g: hashlib.sha256(f"{seed}{g}".encode()).hexdigest()))
            self.assertNotEqual(ids, sorted(ids, key=entry))
            orders[labeller] = ids
        self.assertNotEqual(orders["agent-1"], orders["agent-2"])

    def test_the_written_batches_carry_no_answer_p_stratum_or_role_and_the_key_does(self):
        stories = [story(f"s{n}", n, f"distinct text number {n} " * 8, major=0.3 if n % 2 else 0.0) for n in range(6)]
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            result = trial_b.run_draw(window_file(folder, stories), "test", pathlib.Path(folder, "out"), True, now)
            batch = pathlib.Path(folder, "out", "batch-agent-1.ndjson").read_text()
            key = pathlib.Path(folder, "out", "key.ndjson").read_text()
        for word in ("stratum", "registered", "category_significance", "publisher_role", "answers", "E1", "issuer_own", '"p"'):
            self.assertNotIn(word, batch)
        self.assertIn("stratum", key)
        self.assertEqual(result["groups"], 6)
        self.assertEqual(result["exit"], probe.EXIT_CONTROL)


class Refusals(unittest.TestCase):
    def meta(self, start: str, end: str) -> dict:
        return {"from": start, "to": end}

    def test_a_window_not_yet_closed_is_refused(self):
        with self.assertRaises(probe.Refused) as raised:
            trial_b.block_range(self.meta(TEST_FROM, TEST_TO), "test", False, dt.datetime(2026, 12, 14, 23, 59, tzinfo=dt.timezone.utc))
        self.assertEqual(raised.exception.code, "window_open")

    def test_a_calibration_window_reaching_the_test_window_before_it_closes_is_refused(self):
        with self.assertRaises(probe.Refused) as raised:
            trial_b.block_range(self.meta("2026-12-01T00:00:00Z", "2026-12-08T00:00:01Z"), "test", True, dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc))
        self.assertEqual(raised.exception.code, "window_blind")

    def test_the_test_window_is_read_from_2026_12_15(self):
        span = trial_b.block_range(self.meta(TEST_FROM, TEST_TO), "test", False, dt.datetime(2026, 12, 15, tzinfo=dt.timezone.utc))
        self.assertEqual(span, week1())

    def test_each_block_reads_only_its_registered_window_unless_calibration(self):
        cases = (("test", "2026-12-08T00:00:00Z", WEEK2_TO), ("extension", "2026-12-15T00:00:00Z", WEEK2_TO), ("trial-c-forward", TEST_FROM, TEST_TO))
        for block, start, end in cases:
            with self.assertRaises(probe.Refused) as raised:
                trial_b.block_range(self.meta(start, end), block, False, AFTER_ALL)
            self.assertEqual(raised.exception.code, "window_not_registered", block)
        span = trial_b.block_range(self.meta(TEST_FROM, WEEK2_TO), "extension", False, AFTER_ALL)
        self.assertEqual(span, (probe.micros("2026-12-15T00:00:00Z"), probe.micros(WEEK2_TO)))

    def test_both_week_2_blocks_read_the_two_week_window_and_first_sightings_from_2026_12_15(self):
        for block in ("extension", "trial-c-forward"):
            span = trial_b.block_range(self.meta(TEST_FROM, WEEK2_TO), block, False, AFTER_ALL)
            self.assertEqual(span, (probe.micros("2026-12-15T00:00:00Z"), probe.micros(WEEK2_TO)), block)

    def test_a_window_file_whose_first_line_is_not_json_is_refused_with_exit_2(self):
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "w.ndjson")
            path.write_text("not json\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.read_meta(str(path))
            self.assertEqual((raised.exception.code, raised.exception.status), ("input_unparseable", probe.EXIT_USAGE))
            with contextlib.redirect_stderr(io.StringIO()) as said:
                status = trial_b.main(["draw", str(path), "--block", "test", "--out", str(pathlib.Path(folder, "out"))])
        self.assertEqual((status, json.loads(said.getvalue())["error"]["code"]), (probe.EXIT_USAGE, "input_unparseable"))

    def test_a_story_line_that_is_not_json_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, [story("s1", 1, "one text " * 8)])
            lines = pathlib.Path(path).read_text().splitlines()
            pathlib.Path(path).write_text("\n".join([lines[0], "{not json", *lines[1:]]) + "\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_a.read_window(path)
        self.assertEqual(raised.exception.code, "input_unparseable")

    def test_the_test_window_is_the_blind_window_export_py_guards(self):
        self.assertEqual(trial_b.BLOCKS["test"][0], (export.BLIND_FROM, export.BLIND_UNTIL))

    def test_a_refused_window_has_no_story_line_read(self):
        meta = {"type": "meta", "schema": trial_a.WINDOW_SCHEMA, "from": TEST_FROM, "to": TEST_TO}
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "w.ndjson")
            path.write_text(json.dumps(meta) + "\nnot json\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_draw(str(path), "test", pathlib.Path(folder, "out"), False, dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc))
        self.assertEqual(raised.exception.code, "window_open")

    def test_a_folder_already_holding_a_draw_is_refused(self):
        stories = [story("s1", 1, "one text " * 8)]
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, stories)
            trial_b.run_draw(path, "test", pathlib.Path(folder, "out"), True, now)
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_draw(path, "test", pathlib.Path(folder, "out"), True, now)
        self.assertEqual(raised.exception.code, "output_exists")


def owner_key(made: dict) -> dict[str, dict]:
    return {g: trial_b.key_line(g, e) for g, e in made["drawn"].items()}


def by_seed(seed: str, ids) -> list[str]:
    return sorted(ids, key=lambda g: hashlib.sha256(f"{seed}{g}".encode()).hexdigest())


class OwnerCheck(unittest.TestCase):
    def setUp(self):
        self.groups = owner_key(trial_b.draw(population(), "test", week1()))
        self.inside = by_seed("link-owner/2:", [g for g, r in self.groups.items() if trial_b.REGISTERED in r["roles"] and r["stratum"] in trial_b.INSIDE])

    def test_inside_is_the_15_registered_e1_groups_of_lowest_link_owner_2_digest_when_5_are_positive(self):
        positive = set(self.inside[:5])
        self.assertEqual(len(self.inside), 200)
        self.assertEqual(trial_b.owner_sets(self.groups, positive)["inside"], self.inside[:15])

    def test_with_fewer_than_5_positives_the_last_non_positives_give_way_to_the_next_positives(self):
        positive = {self.inside[0], self.inside[20], self.inside[30], self.inside[40]}
        chosen = trial_b.owner_sets(self.groups, positive)["inside"]
        self.assertEqual(chosen, self.inside[:12] + [self.inside[20], self.inside[30], self.inside[40]])

    def test_4_positives_among_the_15_take_one_more_and_5_take_none(self):
        four = set(self.inside[:4]) | {self.inside[20]}
        self.assertEqual(trial_b.owner_sets(self.groups, four)["inside"], self.inside[:14] + [self.inside[20]])
        five = set(self.inside[:5]) | {self.inside[20]}
        self.assertEqual(trial_b.owner_sets(self.groups, five)["inside"], self.inside[:15])

    def test_too_few_positives_anywhere_keeps_15_with_those_there_are(self):
        chosen = trial_b.owner_sets(self.groups, {self.inside[50]})["inside"]
        self.assertEqual(chosen, self.inside[:14] + [self.inside[50]])

    def test_the_top_up_is_in_no_owner_set_even_when_positive(self):
        top_up = {g for g, r in self.groups.items() if trial_b.TOP_UP in r["roles"]}
        sets = trial_b.owner_sets(self.groups, top_up)
        self.assertFalse(top_up & {g for chosen in sets.values() for g in chosen})
        self.assertEqual(sets["flagged"], [])

    def test_flagged_is_every_positive_of_r1s_draw_in_any_stratum(self):
        positive = {g for g, r in self.groups.items() if trial_b.REGISTERED in r["roles"] and r["entry_digest"] < "08"}
        self.assertEqual(set(trial_b.owner_sets(self.groups, positive)["flagged"]), positive)

    def test_audit_is_30_outside_groups_no_agent_flagged_by_lowest_link_owner_out_2_digest(self):
        outside = [g for g, r in self.groups.items() if r["stratum"] in trial_b.OUTSIDE]
        positive = set(by_seed("link-owner-out/2:", outside)[:3])
        audit = trial_b.owner_sets(self.groups, positive)["audit"]
        self.assertEqual(audit, by_seed("link-owner-out/2:", [g for g in outside if g not in positive])[:30])

    def test_labels_must_cover_exactly_the_drawn_groups(self):
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "labels.tsv")
            path.write_text("a\tcategory\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.read_labels(str(path), {"a", "b"})
            self.assertEqual(raised.exception.code, "labels_mismatch")
            path.write_text("a\tmaybe\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.read_labels(str(path), {"a"})
            self.assertEqual(raised.exception.code, "input_unparseable")

    def test_the_owner_list_is_one_list_with_text_only_in_link_owner_list_1_order(self):
        stories = [story(f"s{n}", n, f"distinct text number {n} " * 8, major=0.3) for n in range(4)]
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            out = pathlib.Path(folder, "out")
            trial_b.run_draw(window_file(folder, stories), "test", out, True, now)
            ids = [json.loads(line)["group_id"] for line in (out / "batch-agent-1.ndjson").read_text().splitlines()]
            labels = [write_lines(folder, f"l{n}.tsv", []) for n in range(2)]
            for path in labels:
                pathlib.Path(path).write_text("".join(f"{g}\tnot_category\n" for g in ids))
            result = trial_b.run_owner([(str(out / "key.ndjson"), str(out / "batch-agent-1.ndjson"), labels)], out)
            lines = [json.loads(line) for line in (out / "owner-batch.ndjson").read_text().splitlines()]
        self.assertEqual(result["sets"], {"inside": 4, "flagged": 0, "audit": 0})
        self.assertEqual([line["group_id"] for line in lines], by_seed("link-owner-list/1:", ids))
        self.assertEqual({tuple(sorted(line)) for line in lines}, {("group_id", "text")})


def write_draw(folder: str, name: str, made: dict, block: str, labels: tuple[dict, dict], default: str = "not_category") -> tuple[str, str, list[str]]:
    """A draw's key, batch and two label files as `run_owner` reads them; unnamed groups get `default`."""
    base = pathlib.Path(folder, name)
    base.mkdir()
    meta = {"type": "meta", "schema": trial_b.KEY_SCHEMA, "block": block, "calibration": False}
    key = write_lines(str(base), "key.ndjson", [meta] + [trial_b.key_line(g, e) for g, e in made["drawn"].items()])
    batch = write_lines(str(base), "batch.ndjson", trial_b.batch_lines(made["drawn"], "agent-1"))
    paths = []
    for n, given in enumerate(labels):
        path = base / f"labels-{n}.tsv"
        path.write_text("".join(f"{g}\t{given.get(g, default)}\n" for g in made["drawn"]))
        paths.append(str(path))
    return key, batch, paths


def week2_draw() -> dict:
    return trial_b.draw(population(at="2026-12-16T00:00:00Z", tag="w2-"), "extension", (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)))


def owner_key_lines(folder: str) -> list[dict]:
    return [json.loads(line) for line in pathlib.Path(folder, "owner", "owner-key.ndjson").read_text().splitlines()]


class OwnerRun(unittest.TestCase):
    def setUp(self):
        self.made = trial_b.draw(population(), "test", week1())
        groups = owner_key(self.made)
        self.outside = sorted(g for g, r in groups.items() if r["stratum"] in trial_b.OUTSIDE)

    def flagged(self, labels: tuple[dict, dict]) -> set[str]:
        with tempfile.TemporaryDirectory() as folder:
            trial_b.run_owner([write_draw(folder, "test", self.made, "test", labels)], pathlib.Path(folder, "owner"))
            return {line["group_id"] for line in owner_key_lines(folder) if "flagged" in line["sets"]}

    def test_a_group_either_agent_labels_category_is_flagged(self):
        one, two = self.outside[0], self.outside[1]
        self.assertEqual(self.flagged(({one: "category"}, {two: "category"})), {one, two})

    def test_unsure_from_both_agents_is_not_a_positive(self):
        self.assertEqual(self.flagged(({self.outside[0]: "unsure"}, {self.outside[0]: "unsure"})), set())

    def test_the_owner_list_does_not_put_the_inside_set_at_its_head(self):
        with tempfile.TemporaryDirectory() as folder:
            trial_b.run_owner([write_draw(folder, "test", self.made, "test", ({}, {}))], pathlib.Path(folder, "owner"))
            lines = owner_key_lines(folder)
        head = [line for line in lines[: trial_b.OWNER_INSIDE] if "inside" in line["sets"]]
        self.assertEqual(len(lines), trial_b.OWNER_INSIDE + trial_b.OWNER_AUDIT)
        self.assertLess(len(head), trial_b.OWNER_INSIDE)

    def test_the_extension_joins_flagged_and_adds_no_audit_or_inside_group(self):
        week2 = week2_draw()
        positive = sorted(week2["drawn"])[:3]
        with tempfile.TemporaryDirectory() as folder:
            test = write_draw(folder, "test", self.made, "test", ({}, {}))
            extension = write_draw(folder, "extension", week2, "extension", ({g: "category" for g in positive}, {}))
            trial_b.run_owner([test], pathlib.Path(folder, "alone"))
            alone = {line["group_id"]: line["sets"] for line in map(json.loads, pathlib.Path(folder, "alone", "owner-key.ndjson").read_text().splitlines())}
            both = trial_b.run_owner([test, extension], pathlib.Path(folder, "owner"))
            joined = {line["group_id"]: line["sets"] for line in owner_key_lines(folder)}
            only = trial_b.run_owner([extension], pathlib.Path(folder, "only"))
        self.assertEqual(both["sets"], {"inside": 15, "flagged": 3, "audit": 30})
        self.assertEqual(joined, {**alone, **{g: ["flagged"] for g in positive}})
        self.assertEqual(only["sets"], {"inside": 0, "flagged": 3, "audit": 0})

    def test_a_trial_c_forward_draw_has_no_owner_list(self):
        made = trial_b.draw(population(at="2026-12-16T00:00:00Z"), "trial-c-forward", (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)))
        with tempfile.TemporaryDirectory() as folder:
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_owner([write_draw(folder, "fwd", made, "trial-c-forward", ({}, {}))], pathlib.Path(folder, "owner"))
        self.assertEqual(raised.exception.code, "block_not_owned")

    def test_the_owner_pool_roles_are_registered_g2_not_e1_and_extension_only(self):
        lone = {"group_id": "x", "stratum": "outside E1, issuer_own"}
        for role, flagged in ((trial_b.G2_NOT_E1, ["x"]), (trial_b.EXTENSION, ["x"]), (trial_b.FORWARD, []), (trial_b.TOP_UP, [])):
            self.assertEqual(trial_b.owner_sets({"x": {**lone, "roles": [role]}}, {"x"})["flagged"], flagged, role)
        audit = trial_b.owner_sets({"x": {**lone, "roles": [trial_b.G2_NOT_E1]}}, set())["audit"]
        self.assertEqual(audit, ["x"])

    def test_two_test_draws_two_extension_draws_or_one_group_in_both_are_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            test = write_draw(folder, "test", self.made, "test", ({}, {}))
            twice = write_draw(folder, "again", self.made, "extension", ({}, {}))
            extension = write_draw(folder, "extension", week2_draw(), "extension", ({}, {}))
            for draws, code in (([test, test], "blocks_mismatch"), ([extension, test], "blocks_mismatch"), ([test, twice], "groups_overlap")):
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.run_owner(draws, pathlib.Path(folder, "owner"))
                self.assertEqual(raised.exception.code, code)

    def test_a_batch_of_other_groups_than_the_key_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            key, batch, labels = write_draw(folder, "test", self.made, "test", ({}, {}))
            lines = pathlib.Path(batch).read_text().splitlines()
            pathlib.Path(batch).write_text("\n".join(lines[1:]) + "\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_owner([(key, batch, labels)], pathlib.Path(folder, "owner"))
        self.assertEqual(raised.exception.code, "labels_mismatch")

    def test_a_label_file_naming_one_group_twice_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "labels.tsv")
            path.write_text("a\tcategory\na\tnot_category\n")
            with self.assertRaises(probe.Refused) as raised:
                trial_b.read_labels(str(path), {"a"})
        self.assertEqual(raised.exception.code, "input_unparseable")

    def test_a_key_or_batch_line_that_is_not_json_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            key, batch, labels = write_draw(folder, "test", self.made, "test", ({}, {}))
            for path in (key, batch):
                kept = pathlib.Path(path).read_text()
                pathlib.Path(path).write_text(kept + "not json\n")
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.run_owner([(key, batch, labels)], pathlib.Path(folder, "owner"))
                self.assertEqual(raised.exception.code, "input_unparseable", path)
                pathlib.Path(path).write_text(kept)

    def test_a_folder_already_holding_an_owner_list_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            draw = write_draw(folder, "test", self.made, "test", ({}, {}))
            trial_b.run_owner([draw], pathlib.Path(folder, "owner"))
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_owner([draw], pathlib.Path(folder, "owner"))
        self.assertEqual(raised.exception.code, "output_exists")


if __name__ == "__main__":
    unittest.main()
