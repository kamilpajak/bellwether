"""Tests of `trial_b.py` on synthetic fixtures; no store, no network.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import contextlib
import datetime as dt
import hashlib
import io
import json
import os
import pathlib
import random
import tempfile
import unittest
from unittest import mock

import export
import probe
import trial_a
import trial_b
import window
from test_trial_a import OPTIONS, story, window_file, write_lines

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


def run_draw(window: str, block: str, folder: str, calibration: bool, now: dt.datetime) -> dict:
    """Batches into `out`, the key into its own folder `key`, beside it."""
    return trial_b.run_draw(window, block, pathlib.Path(folder, "out"), pathlib.Path(folder, "key"), calibration, now)


def temporary(case: unittest.TestCase) -> str:
    """A folder removed after the test; `enterContext` needs Python 3.11, the suite runs on 3.9."""
    holder = tempfile.TemporaryDirectory()
    case.addCleanup(holder.cleanup)
    return holder.name


def run_audit3(draws: list, folder: str, name: str = "plan") -> dict:
    return trial_b.run_audit3(draws, pathlib.Path(folder, f"{name}-a3"), pathlib.Path(folder, f"{name}-a3key"))


def audit_sample(folder: str, name: str = "plan") -> list[str]:
    return [json.loads(line)["group_id"] for line in pathlib.Path(folder, f"{name}-a3key", "audit3-key.ndjson").read_text().splitlines()[1:]]


def write_labels3(folder: str, ids: list[str], given: dict, name: str = "plan") -> str:
    base = pathlib.Path(folder, f"{name}-l3")
    base.mkdir()
    path = base / "labels-3.tsv"
    path.write_text("".join(f"{g}\t{given.get(g, 'not_category')}\n" for g in ids))
    return str(path)


def plan(draws: list, folder: str, agent3: dict | None = None, name: str = "plan") -> dict:
    """`audit3`, the third agent's labels (`not_category` unless given), then `queue`."""
    run_audit3(draws, folder, name)
    labels3 = write_labels3(folder, audit_sample(folder, name), agent3 or {}, name)
    key3 = str(pathlib.Path(folder, f"{name}-a3key", "audit3-key.ndjson"))
    return trial_b.run_queue(draws, (key3, labels3), pathlib.Path(folder, f"{name}-sit"), pathlib.Path(folder, f"{name}-key"))


def plan_lines(folder: str, name: str = "plan") -> dict[str, dict]:
    return {line["group_id"]: line for line in (json.loads(x) for x in pathlib.Path(folder, f"{name}-key", "owner-key.ndjson").read_text().splitlines()[1:])}


def sitting_files(folder: str, name: str = "plan") -> list[list[dict]]:
    return [[json.loads(x) for x in path.read_text().splitlines()] for path in sorted(pathlib.Path(folder, f"{name}-sit").glob("sitting-*.ndjson"))]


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
            result = run_draw(window_file(folder, stories), "test", folder, True, now)
            batch = pathlib.Path(folder, "out", "batch-agent-1.ndjson").read_text()
            key = pathlib.Path(folder, "key", "key.ndjson").read_text()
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
                status = trial_b.main(["draw", str(path), "--block", "test", "--out", str(pathlib.Path(folder, "out")), "--key-out", str(pathlib.Path(folder, "key"))])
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
                run_draw(str(path), "test", folder, False, dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc))
        self.assertEqual(raised.exception.code, "window_open")

    def test_a_folder_already_holding_a_draw_is_refused(self):
        stories = [story("s1", 1, "one text " * 8)]
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, stories)
            run_draw(path, "test", folder, True, now)
            with self.assertRaises(probe.Refused) as raised:
                run_draw(path, "test", folder, True, now)
        self.assertEqual(raised.exception.code, "output_exists")


def by_seed(seed: str, ids) -> list[str]:
    return sorted(ids, key=lambda g: hashlib.sha256(f"{seed}{g}".encode()).hexdigest())


def write_draw(folder: str, name: str, made: dict, block: str, labels: tuple[dict, dict], default: str = "not_category") -> tuple[str, str, list[str]]:
    """A draw's key, batch and two label files as `run_owner` reads them; unnamed groups get `default`."""
    base = pathlib.Path(folder, name)
    base.mkdir()
    meta = {"type": "meta", "schema": trial_b.KEY_SCHEMA, "block": block, "calibration": False, "strata": {"r1_main": made["strata"], "r1_sensitivity": made["strata"]}}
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


def small_draw(sizes: dict, tag: str = "") -> dict:
    return trial_b.draw(population(sizes, tag=tag), "test", week1())


class Audit3(unittest.TestCase):
    def setUp(self):
        self.made = trial_b.draw(population(), "test", week1())
        self.pool = sorted(g for g, e in self.made["drawn"].items() if set(e["roles"]) & set(trial_b.OWNER_POOL_ROLES))

    def test_the_sample_is_the_100_agreed_negatives_of_the_pool_with_lowest_link_audit3_1_digest(self):
        one = {g: "category" for g in self.pool[:7]}
        two = {g: "unsure" for g in self.pool[7:20]}
        with tempfile.TemporaryDirectory() as folder:
            done = run_audit3([write_draw(folder, "test", self.made, "test", (one, two))], folder)
            sample = audit_sample(folder)
        negatives = [g for g in self.pool if g not in one and g not in two]
        self.assertEqual(sorted(sample), sorted(by_seed("link-audit3/1:", negatives)[:100]))
        self.assertEqual((done["sample"], done["agreed_negatives"], done["pool"]), (100, 1080, 1100))

    def test_unsure_from_both_is_an_agreed_negative_and_unsure_against_not_category_is_not(self):
        given = {"a": ("unsure", "unsure"), "b": ("unsure", "not_category"), "c": ("not_category", "not_category"), "d": ("category", "category")}
        self.assertEqual(trial_b.agreed_negatives(sorted(given), given), ["a", "c"])

    def test_the_top_up_is_never_in_the_sample(self):
        with tempfile.TemporaryDirectory() as folder:
            run_audit3([write_draw(folder, "test", self.made, "test", ({}, {}))], folder)
            sample = set(audit_sample(folder))
        top_up = {g for g, e in self.made["drawn"].items() if trial_b.TOP_UP in e["roles"]}
        self.assertFalse(sample & top_up)
        self.assertEqual(len(sample), 100)

    def test_the_third_agents_batch_is_group_id_and_text_in_link_batch_1_agent_3_order(self):
        with tempfile.TemporaryDirectory() as folder:
            run_audit3([write_draw(folder, "test", self.made, "test", ({}, {}))], folder)
            lines = [json.loads(x) for x in pathlib.Path(folder, "plan-a3", "batch-agent-3.ndjson").read_text().splitlines()]
            sample = audit_sample(folder)
        self.assertEqual([line["group_id"] for line in lines], by_seed("link-batch/1:agent-3:", sample))
        self.assertEqual({tuple(sorted(line)) for line in lines}, {("group_id", "text")})

    def test_a_short_pool_is_sampled_whole(self):
        made = small_draw({"E1 and G2": 3, "E1 not G2": 0, "outside E1, not issuer_own": 4, "outside E1, issuer_own": 0})
        with tempfile.TemporaryDirectory() as folder:
            done = run_audit3([write_draw(folder, "test", made, "test", ({}, {}))], folder)
        self.assertEqual(done["sample"], 7)


class Queue(unittest.TestCase):
    def setUp(self):
        self.made = trial_b.draw(population(), "test", week1())
        self.pool = sorted(g for g, e in self.made["drawn"].items() if set(e["roles"]) & set(trial_b.OWNER_POOL_ROLES))
        self.top_up = sorted(g for g, e in self.made["drawn"].items() if trial_b.TOP_UP in e["roles"])

    def run_plan(self, labels: tuple[dict, dict], agent3: dict | None = None, made: dict | None = None):
        folder = temporary(self)
        done = plan([write_draw(folder, "test", made or self.made, "test", labels)], folder, agent3)
        return done, plan_lines(folder), sitting_files(folder), folder

    def queued(self, lines: dict) -> set[str]:
        return {g for g, line in lines.items() if set(trial_b.QUEUE_SETS) & set(line["sets"])}

    def test_the_queue_is_every_group_either_agent_labels_category(self):
        one, two = {self.pool[0]: "category", self.pool[1]: "category"}, {self.pool[1]: "category", self.pool[2]: "category"}
        done, lines, _, _ = self.run_plan((one, two))
        self.assertEqual(self.queued(lines), set(self.pool[:3]))
        self.assertEqual(done["queue"], {"agent_positive": 3, "agent_disagree": 0, "audit3_flag": 0, "total": 3})

    def test_unsure_against_not_category_is_queued_and_unsure_from_both_is_not(self):
        one, two = {self.pool[0]: "unsure", self.pool[1]: "not_category"}, {self.pool[0]: "unsure", self.pool[1]: "unsure"}
        done, lines, _, _ = self.run_plan((one, two))
        self.assertEqual(self.queued(lines), {self.pool[1]})
        self.assertEqual(lines[self.pool[1]]["sets"], ["agent_disagree"])
        self.assertEqual(done["queue"], {"agent_positive": 0, "agent_disagree": 1, "audit3_flag": 0, "total": 1})

    def test_the_third_agents_category_and_unsure_are_queued_and_its_not_category_is_not(self):
        with tempfile.TemporaryDirectory() as folder:
            run_audit3([write_draw(folder, "probe", self.made, "test", ({}, {}))], folder, "probe")
            sample = audit_sample(folder, "probe")
        done, lines, _, _ = self.run_plan(({}, {}), {sample[0]: "category", sample[1]: "unsure", sample[2]: "not_category"})
        self.assertEqual(self.queued(lines), {sample[0], sample[1]})
        self.assertEqual(done["queue"], {"agent_positive": 0, "agent_disagree": 0, "audit3_flag": 2, "total": 2})

    def test_top_up_positives_are_in_no_queue_and_no_plan(self):
        _, lines, _, _ = self.run_plan(({g: "category" for g in self.top_up}, {}))
        self.assertEqual(self.queued(lines), set())
        self.assertFalse(set(self.top_up) & set(lines))
        self.assertEqual(set(lines), set(self.pool))

    def test_a_sitting_holds_at_most_10_groups_numbered_from_1(self):
        done, lines, sittings, _ = self.run_plan(({g: "category" for g in self.pool[:23]}, {}))
        self.assertEqual([len(s) for s in sittings], [10, 10, 8])
        for number, sitting in enumerate(sittings, start=1):
            self.assertEqual([line["position"] for line in sitting], list(range(1, len(sitting) + 1)))
            self.assertEqual({tuple(sorted(line)) for line in sitting}, {("group_id", "position", "text")})
            for line in sitting:
                self.assertEqual((lines[line["group_id"]]["sitting"], lines[line["group_id"]]["position"]), (number, line["position"]))
        self.assertEqual((done["sittings"], done["spot"], done["weeks"]), (3, 5, 1))

    def test_a_week_mixes_its_queue_and_its_spot_groups_in_link_owner_queue_1_order(self):
        _, lines, sittings, _ = self.run_plan(({g: "category" for g in self.pool[:23]}, {}))
        served = [line["group_id"] for sitting in sittings for line in sitting]
        spot = [g for g in served if "spot" in lines[g]["sets"]]
        self.assertEqual(served, by_seed("link-owner-queue/1:", served))
        self.assertEqual(len(spot), 5)
        self.assertNotEqual([served.index(g) for g in spot], list(range(len(served) - 5, len(served))))

    def test_spot_groups_are_the_lowest_link_owner_spot_1_digests_of_agreed_negatives_not_queued(self):
        made = small_draw({"E1 and G2": 10, "E1 not G2": 10, "outside E1, not issuer_own": 10, "outside E1, issuer_own": 10})
        ranked = by_seed("link-owner-spot/1:", made["drawn"])
        positive, flag = {g: "category" for g in ranked[:3]}, ranked[3]
        _, lines, _, _ = self.run_plan((positive, {}), {flag: "unsure"}, made)
        spot = {g for g, line in lines.items() if "spot" in line["sets"]}
        unqueued = [g for g in made["drawn"] if g not in positive and g != flag]
        self.assertEqual(spot, set(by_seed("link-owner-spot/1:", unqueued)[:5]))

    def test_a_queue_over_65_takes_a_second_week_with_the_next_5_spot_groups(self):
        positive = {g: "category" for g in self.pool[:66]}
        done, lines, sittings, _ = self.run_plan((positive, {}))
        unqueued = by_seed("link-owner-spot/1:", [g for g in self.pool if g not in positive])
        weeks = {w: {g for g, line in lines.items() if line["week"] == w and "spot" in line["sets"]} for w in (1, 2)}
        self.assertEqual((weeks[1], weeks[2]), (set(unqueued[:5]), set(unqueued[5:10])))
        self.assertEqual([len(s) for s in sittings], [10] * 7 + [6])
        self.assertEqual((done["weeks"], done["sittings"]), (2, 8))
        self.assertEqual(sum(1 for line in lines.values() if line["week"] == 1 and "agent_positive" in line["sets"]), 65)

    def test_an_empty_queue_still_gets_one_week_of_5_spot_groups(self):
        done, lines, sittings, _ = self.run_plan(({}, {}))
        self.assertEqual([len(s) for s in sittings], [5])
        self.assertEqual({tuple(line["sets"]) for line in lines.values() if line["sitting"]}, {("spot",)})
        self.assertEqual((done["exit"], done["spot_missing"]), (probe.EXIT_OK, 0))

    def test_too_few_agreed_negatives_for_the_spot_check_exits_8(self):
        made = small_draw({"E1 and G2": 3, "E1 not G2": 0, "outside E1, not issuer_own": 0, "outside E1, issuer_own": 0})
        done, _, sittings, _ = self.run_plan(({}, {}), made=made)
        self.assertEqual((done["spot_missing"], done["exit"], [len(s) for s in sittings]), (2, probe.EXIT_CONTROL, [3]))

    def test_an_audit_key_other_than_the_draws_sample_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            draw = write_draw(folder, "test", self.made, "test", ({}, {}))
            run_audit3([draw], folder)
            sample = audit_sample(folder)
            key3 = pathlib.Path(folder, "plan-a3key", "audit3-key.ndjson")
            labels3 = write_labels3(folder, sample, {})
            changed = write_draw(folder, "changed", self.made, "test", ({sample[0]: "category"}, {}))
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_queue([changed], (str(key3), labels3), pathlib.Path(folder, "sit"), pathlib.Path(folder, "sit-key"))
            self.assertEqual(raised.exception.code, "audit3_mismatch")
            pathlib.Path(labels3).write_text("".join(f"{g}\tnot_category\n" for g in sample[1:]))
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_queue([draw], (str(key3), labels3), pathlib.Path(folder, "sit"), pathlib.Path(folder, "sit-key"))
            self.assertEqual(raised.exception.code, "labels_mismatch")

    def test_the_plan_key_holds_every_pool_group_with_both_agents_labels(self):
        one = {self.pool[0]: "category", self.pool[1]: "unsure"}
        _, lines, _, _ = self.run_plan((one, {}))
        self.assertEqual(lines[self.pool[0]]["agents"], ["category", "not_category"])
        self.assertEqual(lines[self.pool[1]]["agents"], ["unsure", "not_category"])
        self.assertEqual(len(lines), 1100)


def labelled_plan(folder: str, made: dict, labels: tuple[dict, dict], agent3: dict | None = None) -> dict[str, dict]:
    plan([write_draw(folder, "test", made, "test", labels)], folder, agent3)
    return plan_lines(folder)


def owner_file(folder: str, name: str, labels: dict) -> str:
    path = pathlib.Path(folder, name)
    path.write_text("".join(f"{g}\t{label}\n" for g, label in labels.items()))
    return str(path)


TEMPLATE = f"You are a reviewer. Review each of the <N> news groups.\n\nYour input\n{trial_b.REVIEWER_INPUT_LINE}/elsewhere/v6/audit3/batch-agent-3.txt\n- Read all <N> groups.\n- Last line, exactly: `# end: <N> labels`\n"


def template_file(folder: str, text: str = TEMPLATE) -> str:
    path = pathlib.Path(folder, "template", "instruction-agent-3.template.txt")
    path.parent.mkdir(exist_ok=True)
    path.write_text(text)
    return str(path)


def registered(path: str):
    """The test's own template stands in for the registered reviewer text."""
    return mock.patch.object(trial_b, "REVIEWER_TEMPLATE_SHA256", hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest())


def census(draw: tuple, folder: str, audit3_key: str | None, name: str = "census") -> dict:
    template = template_file(folder)
    with registered(template):
        return trial_b.run_census(draw, audit3_key, template, pathlib.Path(folder, f"{name}-chunks"), pathlib.Path(folder, f"{name}-prompts"), pathlib.Path(folder, f"{name}-key"))


def census_key(folder: str, name: str = "census") -> str:
    return str(pathlib.Path(folder, f"{name}-key", "census-key.ndjson"))


def census_lines(folder: str, name: str = "census") -> list[dict]:
    return [json.loads(x) for x in pathlib.Path(census_key(folder, name)).read_text().splitlines()[1:]]


def census_labels(folder: str, given: dict, failed: tuple[int, ...] = (), name: str = "census") -> str:
    """The joined labels of the passing chunks: `not_category` unless given; a failed chunk has none."""
    base = pathlib.Path(folder, f"{name}-labels")
    base.mkdir()
    path = base / "labels.tsv"
    path.write_text("".join(f"{line['group_id']}\t{given.get(line['group_id'], 'not_category')}\n" for line in census_lines(folder, name) if line["chunk"] not in failed))
    return str(path)


def audit3_key(folder: str) -> str:
    return str(pathlib.Path(folder, "plan-a3key", "audit3-key.ndjson"))


def labels3(folder: str) -> str:
    return str(pathlib.Path(folder, "plan-l3", "labels-3.tsv"))


class Census(unittest.TestCase):
    def setUp(self):
        sizes = dict(SIZES)
        self.made = trial_b.draw(population(sizes) + [first(f"g2out-{i}", "outside E1, not issuer_own", g2=True) for i in range(3)], "test", week1())
        self.pool = sorted(g for g, e in self.made["drawn"].items() if set(e["roles"]) & set(trial_b.OWNER_POOL_ROLES))
        self.stratum = {g: trial_a.stratum_of(e["first"]) for g, e in self.made["drawn"].items()}
        self.outside = [g for g in self.pool if self.stratum[g] in trial_b.OUTSIDE]
        self.inside = [g for g in self.pool if self.stratum[g] in trial_b.INSIDE]
        self.folder = temporary(self)
        # outside 0, 3, 5: a `category`; 1, 4: `unsure` against `not_category`; 2: `unsure` twice
        self.one = {self.outside[0]: "category", self.outside[1]: "unsure", self.outside[2]: "unsure", self.outside[5]: "category", self.inside[0]: "unsure"}
        self.two = {self.outside[2]: "unsure", self.outside[3]: "category", self.outside[4]: "unsure", self.outside[5]: "unsure"}
        self.draw = write_draw(self.folder, "test", self.made, "test", (self.one, self.two))
        run_audit3([self.draw], self.folder)
        self.first = audit_sample(self.folder)

    def census_ids(self) -> set[str]:
        census(self.draw, self.folder, audit3_key(self.folder))
        return {line["group_id"] for line in census_lines(self.folder)}

    def test_the_census_is_every_outside_group_no_series_calls_category_not_in_the_reviewers_first_sample(self):
        done = census(self.draw, self.folder, audit3_key(self.folder))
        expected = [g for g in self.outside if g not in self.first and g not in (self.outside[0], self.outside[3], self.outside[5])]
        self.assertEqual(sorted(line["group_id"] for line in census_lines(self.folder)), sorted(expected))
        self.assertEqual((done["census"], done["first_reviewed"], done["outside_agreed_negatives"], done["outside_differ_no_category"]), (len(expected), 100, len(self.outside) - 5, 2))

    def test_an_outside_group_unsure_twice_is_in_the_census(self):
        self.assertIn(self.outside[2], self.census_ids())

    def test_an_outside_group_unsure_against_not_category_either_way_is_in_the_census(self):
        self.assertTrue({self.outside[1], self.outside[4]} <= self.census_ids())

    def test_an_outside_group_either_series_calls_category_is_not_in_the_census_whatever_the_other_label(self):
        self.assertFalse({self.outside[0], self.outside[3], self.outside[5]} & self.census_ids())

    def test_an_inside_group_unsure_against_not_category_is_not_in_the_census(self):
        self.assertNotIn(self.inside[0], self.census_ids())

    def test_g2_not_e1_groups_are_in_the_census_and_no_inside_group_is(self):
        census(self.draw, self.folder, audit3_key(self.folder))
        held = {line["group_id"] for line in census_lines(self.folder)}
        g2_not_e1 = {g for g, e in self.made["drawn"].items() if trial_b.G2_NOT_E1 in e["roles"]}
        self.assertEqual(len(g2_not_e1), 3)
        self.assertTrue(g2_not_e1 - set(self.first) <= held)
        self.assertFalse({g for g in held if self.stratum[g] in trial_b.INSIDE})

    def test_chunks_hold_at_most_60_groups_in_link_batch_1_agent_3_order(self):
        census(self.draw, self.folder, audit3_key(self.folder))
        lines = census_lines(self.folder)
        ids = [g for path in sorted(pathlib.Path(self.folder, "census-chunks").glob("chunk-*.ids")) for g in path.read_text().split()]
        self.assertEqual(ids, by_seed("link-batch/1:agent-3:", ids))
        self.assertEqual(ids, [line["group_id"] for line in lines])
        sizes = [len(path.read_text().split()) for path in sorted(pathlib.Path(self.folder, "census-chunks").glob("chunk-*.ids"))]
        self.assertEqual(sizes, [60] * (len(ids) // 60) + ([len(ids) % 60] if len(ids) % 60 else []))
        self.assertEqual([(line["chunk"], line["position"]) for line in lines[58:62]], [(1, 59), (1, 60), (2, 1), (2, 2)])

    def test_a_chunk_file_is_rendered_as_the_reviewers_first_chunks_with_lines_wrapped_at_1000(self):
        long = "word " * 300
        self.assertEqual(trial_b.wrap_text(long.strip()).split("\n")[0], ("word " * 200).strip())
        self.assertEqual(trial_b.wrap_text("x" * 1001).split("\n"), ["x" * 1000, "x"])
        text = trial_b.chunk_text(3, ["a", "b"], {"a": "first", "b": "second"})
        self.assertEqual(text, "BATCH agent-3 chunk 03: 2 groups. Each group starts with a line '=== GROUP <n> of 2: <group_id> ===' and ends with '=== END <group_id> ==='.\n\n=== GROUP 1 of 2: a ===\nfirst\n=== END a ===\n\n=== GROUP 2 of 2: b ===\nsecond\n=== END b ===\n")

    def test_a_prompt_is_the_registered_text_with_only_the_chunk_path_and_n_changed(self):
        census(self.draw, self.folder, audit3_key(self.folder))
        prompt = pathlib.Path(self.folder, "census-prompts", "chunk-02.prompt.txt").read_text()
        chunk = pathlib.Path(self.folder, "census-chunks", "chunk-02.txt").resolve()
        n = len(pathlib.Path(self.folder, "census-chunks", "chunk-02.ids").read_text().split())
        self.assertEqual(prompt, TEMPLATE.replace("/elsewhere/v6/audit3/batch-agent-3.txt", str(chunk)).replace("<N>", str(n)))

    def test_a_reviewer_text_other_than_the_registered_one_is_refused(self):
        self.assertEqual(trial_b.REVIEWER_TEMPLATE_SHA256, "91125cfdfb7c0ef6ae386bd71abefb228803e999fce57087ccd75bbdf91229ba")
        template = template_file(self.folder)
        with self.assertRaises(probe.Refused) as raised:
            trial_b.run_census(self.draw, audit3_key(self.folder), template, pathlib.Path(self.folder, "c"), pathlib.Path(self.folder, "p"), pathlib.Path(self.folder, "k"))
        self.assertEqual(raised.exception.code, "template_unregistered")
        self.assertFalse(pathlib.Path(self.folder, "c").exists())

    def test_a_reviewer_text_without_exactly_one_input_line_is_refused(self):
        for text in (TEMPLATE.replace(trial_b.REVIEWER_INPUT_LINE, "- Input: "), TEMPLATE + TEMPLATE):
            with self.assertRaises(probe.Refused) as raised:
                trial_b.reviewer_prompt(text, pathlib.Path("/x"), 3)
            self.assertEqual(raised.exception.code, "template_unexpected")

    def test_the_test_draw_needs_its_reviewer_sample_key_and_refuses_another(self):
        with self.assertRaises(probe.Refused) as raised:
            census(self.draw, self.folder, None)
        self.assertEqual(raised.exception.code, "audit3_missing")
        wrong = write_lines(str(pathlib.Path(self.folder, "plan-a3key")), "other.ndjson", [{"type": "meta", "schema": trial_b.PLAN_SCHEMA}] + [{"group_id": g} for g in self.first[1:]])
        with self.assertRaises(probe.Refused) as raised:
            census(self.draw, self.folder, wrong, "again")
        self.assertEqual(raised.exception.code, "audit3_mismatch")

    def test_an_extension_census_reads_every_outside_agreed_negative_and_takes_no_sample_key(self):
        week2 = week2_draw()
        draw = write_draw(self.folder, "extension", week2, "extension", ({}, {}))
        with self.assertRaises(probe.Refused) as raised:
            census(draw, self.folder, audit3_key(self.folder), "ext")
        self.assertEqual(raised.exception.code, "audit3_unexpected")
        done = census(draw, self.folder, None, "ext2")
        self.assertEqual((done["census"], done["first_reviewed"], done["chunks"]), (300, 0, 5))

    def test_the_census_key_is_written_apart_and_a_second_census_into_it_is_refused(self):
        census(self.draw, self.folder, audit3_key(self.folder))
        self.assertEqual(sorted(p.name for p in pathlib.Path(self.folder, "census-key").iterdir()), ["census-key.ndjson"])
        self.assertFalse(any(p.suffix == ".ndjson" for p in pathlib.Path(self.folder, "census-chunks").iterdir()))
        with self.assertRaises(probe.Refused) as raised:
            census(self.draw, self.folder, audit3_key(self.folder))
        self.assertEqual(raised.exception.code, "output_exists")
        template = template_file(self.folder)
        with registered(template), self.assertRaises(probe.Refused) as raised:
            trial_b.run_census(self.draw, audit3_key(self.folder), template, pathlib.Path(self.folder, "same"), pathlib.Path(self.folder, "p2"), pathlib.Path(self.folder, "same"))
        self.assertEqual(raised.exception.code, "key_beside_batches")


def cells(both: tuple[int, int], not_g2: tuple[int, int], other: tuple[int, int], own: tuple[int, int], g2_out: tuple[int, int] = (0, 0)) -> dict:
    return dict(zip(trial_b.R1_STRATA, (both, not_g2, other, own, g2_out)))


TEST_SIZES = {"E1 and G2": 344, "E1 not G2": 993, "outside E1, not issuer_own": 2144, "outside E1, issuer_own": 6851, "G2 not E1": 0}


class Estimator(unittest.TestCase):
    def test_the_estimator_is_jeffreys_per_stratum_with_20000_draws_seed_20261208(self):
        given = cells((13, 80), (11, 120), (9, 300), (1, 600), (1, 2))
        sizes = {**TEST_SIZES, "G2 not E1": 5}
        rng, r1, r1g, f1 = random.Random(20261208), [], [], []
        for _ in range(400):
            w = {s: sizes[s] * rng.betavariate(k + 0.5, n - k + 0.5) for s, (k, n) in given.items()}
            total = sum(w[s] for s in trial_b.R1_STRATA[:4])
            r1.append((w["E1 and G2"] + w["E1 not G2"]) / total)
            r1g.append((w["E1 and G2"] + w["G2 not E1"]) / total)
            f1.append((w["E1 and G2"] + w["E1 not G2"]) / (344 + 993))
        got = trial_b.estimate(given, sizes, 400)
        self.assertEqual((got["r1"]["low"], got["r1"]["high"]), (sorted(r1)[9], sorted(r1)[389]))
        self.assertEqual((got["r1g"]["low"], got["f1"]["high"]), (sorted(r1g)[9], sorted(f1)[389]))
        self.assertEqual((trial_b.R1_DRAWS, trial_b.R1_SEED, trial_b.estimate(given, sizes)["draws"]), (20000, 20261208, 20000))

    def test_the_interval_is_the_nearest_rank_2_5_and_97_5_percentiles(self):
        got = trial_b.interval([float(x) for x in reversed(range(2000))])
        self.assertEqual((got["low"], got["median"], got["high"]), (49.0, 999.5, 1949.0))

    def test_a_stratum_with_groups_and_no_label_or_no_e1_group_is_refused(self):
        for given, sizes, code in ((cells((1, 0), (1, 10), (0, 10), (0, 10)), TEST_SIZES, "stratum_unlabelled"), (cells((1, 10), (1, 10), (0, 10), (0, 10), (0, 0)), {**TEST_SIZES, "G2 not E1": 3}, "stratum_unlabelled"), (cells((1, 10), (1, 10), (0, 10), (0, 10)), {**TEST_SIZES, "E1 and G2": 0, "E1 not G2": 0}, "strata_empty")):
            with self.assertRaises(probe.Refused) as raised:
                trial_b.estimate(given, sizes, 10)
            self.assertEqual(raised.exception.code, code)


def bounds(low: float, high: float) -> dict:
    return {"low": low, "median": (low + high) / 2, "high": high}


def by_reading(r1: dict, r1g: tuple[float, float] = (0.1, 0.3), f1: tuple[float, float] = (0.1, 0.2)) -> dict:
    return {r: {"r1": bounds(*r1[r]), "r1g": bounds(*r1g), "f1": bounds(*f1)} for r in trial_b.READINGS}


class Decision(unittest.TestCase):
    def test_a_pass_needs_a_lower_bound_of_at_least_0_50_in_all_three_readings(self):
        self.assertEqual(trial_b.decide(by_reading({"both": (0.5, 0.9), "either": (0.6, 0.9), "flagged": (0.5, 0.8)}), False)["verdict"], "pass")
        for low in ("both", "either", "flagged"):
            got = trial_b.decide(by_reading({r: (0.4999 if r == low else 0.6, 0.9) for r in trial_b.READINGS}), False)
            self.assertEqual(got["verdict"], "in_between", low)

    def test_a_kill_needs_an_upper_bound_below_0_50_in_reading_i_or_ii_and_iii_never_kills(self):
        for low in ("both", "either"):
            got = trial_b.decide(by_reading({r: (0.3, 0.4999) if r == low else (0.3, 0.8) for r in trial_b.READINGS}), False)
            self.assertEqual(got["verdict"], "kill", low)
        got = trial_b.decide(by_reading({"both": (0.6, 0.9), "either": (0.6, 0.9), "flagged": (0.1, 0.2)}), False)
        self.assertEqual((got["r1"], got["verdict"]), ("in_between", "in_between"))
        self.assertEqual(trial_b.decide(by_reading({r: (0.3, 0.5) for r in trial_b.READINGS}), False)["verdict"], "in_between")

    def test_in_between_goes_to_b2_then_to_the_owners_choice_and_a_pass_to_the_marker(self):
        between = by_reading({r: (0.4, 0.7) for r in trial_b.READINGS})
        self.assertEqual((trial_b.decide(between, False)["next"], trial_b.decide(between, True)["next"]), ("b2", "owner_chooses"))
        named = {trial_b.decide(by_reading({r: one for r in trial_b.READINGS}), last)["next"] for one in ((0.4, 0.7), (0.6, 0.9), (0.1, 0.2)) for last in (False, True)}
        self.assertFalse(named & set(trial_b.CLOSED_BLOCKS), named)
        self.assertTrue(named - {None, "r1_marker", "owner_chooses"} <= set(trial_b.DRAWABLE) - set(trial_b.CLOSED_BLOCKS), named)
        self.assertEqual(trial_b.decide(by_reading({r: (0.6, 0.9) for r in trial_b.READINGS}), True)["next"], "r1_marker")
        self.assertIsNone(trial_b.decide(by_reading({r: (0.1, 0.2) for r in trial_b.READINGS}), False)["next"])

    def test_g2_is_killed_only_below_0_50_in_both_i_and_ii_else_r1_cannot_discriminate(self):
        passing = by_reading({r: (0.6, 0.9) for r in trial_b.READINGS})
        passing["either"]["r1g"] = bounds(0.2, 0.5)
        got = trial_b.decide(passing, False)
        self.assertEqual((got["r1"], got["g2_killed"], got["verdict"], got["next"]), ("pass", False, "cannot_discriminate", None))
        passing["either"]["r1g"], passing["flagged"]["r1g"] = bounds(0.2, 0.49), bounds(0.2, 0.9)
        self.assertEqual(trial_b.decide(passing, False)["verdict"], "pass")

    def test_b2_cannot_discriminate_goes_to_the_owners_choice_and_the_test_blocks_goes_nowhere(self):
        for one in ((0.6, 0.9), (0.4, 0.7)):
            undecided = by_reading({r: one for r in trial_b.READINGS})
            undecided["both"]["r1g"] = bounds(0.2, 0.5)
            got = {(last, b2): trial_b.decide(undecided, last, b2=b2) for last, b2 in ((False, False), (True, False), (True, True))}
            self.assertEqual({k: v["verdict"] for k, v in got.items()}, dict.fromkeys(got, "cannot_discriminate"), one)
            self.assertEqual({k: v["next"] for k, v in got.items()}, {(False, False): None, (True, False): None, (True, True): "owner_chooses"}, one)

    def test_f1_is_killed_by_an_upper_bound_below_0_06_in_reading_i_or_ii_only(self):
        got = by_reading({r: (0.6, 0.9) for r in trial_b.READINGS})
        got["flagged"]["f1"] = bounds(0.01, 0.05)
        self.assertEqual(trial_b.decide(got, False)["f1"], "report")
        got["either"]["f1"] = bounds(0.01, 0.06)
        self.assertEqual(trial_b.decide(got, False)["f1"], "report")
        got["either"]["f1"] = bounds(0.01, 0.0599)
        self.assertEqual(trial_b.decide(got, False)["f1"], "kill")


READ_GROUPS = {"in": {"stratum": "E1 not G2", "roles": ["registered"]}, "out": {"stratum": "outside E1, issuer_own", "roles": ["registered"]}, "g2": {"stratum": "outside E1, not issuer_own", "roles": ["g2_not_e1"]}}


class Readings(unittest.TestCase):
    def read(self, given: tuple[str, str], reviewer: str | None, where: str) -> dict:
        return trial_b.readings_of([where], READ_GROUPS, {where: given}, {} if reviewer is None else {where: (reviewer, "census")})[where]

    def test_reading_i_is_both_series_category_and_ii_either(self):
        self.assertEqual(self.read(("category", "unsure"), None, "out"), {"both": False, "either": True, "flagged": True})
        self.assertEqual(self.read(("category", "category"), None, "in"), {"both": True, "either": True, "flagged": True})
        self.assertEqual(self.read(("unsure", "unsure"), None, "out"), {"both": False, "either": False, "flagged": False})

    def test_reading_iii_adds_a_reviewer_category_unsure_or_failed_chunk_on_an_outside_group(self):
        for where in ("out", "g2"):
            for label, flagged in (("category", True), ("unsure", True), ("failed", True), ("not_category", False)):
                self.assertEqual(self.read(("not_category", "not_category"), label, where)["flagged"], flagged, (where, label))

    def test_a_reviewer_flag_inside_e1_is_not_counted(self):
        self.assertEqual(self.read(("not_category", "not_category"), "category", "in"), {"both": False, "either": False, "flagged": False})

    def test_reading_iii_counts_a_reviewer_flag_on_an_outside_group_whose_series_differ_with_no_category(self):
        for given in (("unsure", "not_category"), ("not_category", "unsure")):
            for where in ("out", "g2"):
                for label, flagged in (("category", True), ("unsure", True), ("failed", True), ("not_category", False)):
                    self.assertEqual(self.read(given, label, where), {"both": False, "either": False, "flagged": flagged}, (given, where, label))

    def test_the_rates_read_the_seeded_draws_and_g2_not_e1_as_its_own_stratum(self):
        groups = {"r": {"stratum": "outside E1, issuer_own", "roles": ["registered"]}, "x": {"stratum": "outside E1, issuer_own", "roles": ["extension"]}, "g": {"stratum": "outside E1, not issuer_own", "roles": ["g2_not_e1"]}, "t": {"stratum": "E1 and G2", "roles": ["top_up"]}}
        got = trial_b.cells_of(sorted(groups), groups, {"r": True, "x": False, "g": True, "t": True})
        self.assertEqual(got, {"E1 and G2": (0, 0), "E1 not G2": (0, 0), "outside E1, not issuer_own": (0, 0), "outside E1, issuer_own": (1, 2), "G2 not E1": (1, 1)})

    def test_the_sizes_are_r1_main_summed_over_the_draws_and_a_key_without_them_is_refused(self):
        metas = [{"strata": {"r1_main": {"E1 and G2": 3, "G2 not E1": 1}, "r1_sensitivity": {"E1 and G2": 9}}}, {"strata": {"r1_main": {"E1 and G2": 4}, "r1_sensitivity": {}}}]
        self.assertEqual(trial_b.sizes_of(metas, "r1_main"), {"E1 and G2": 7, "E1 not G2": 0, "outside E1, not issuer_own": 0, "outside E1, issuer_own": 0, "G2 not E1": 1})
        self.assertEqual(trial_b.sizes_of(metas, "r1_sensitivity")["E1 and G2"], 9)
        with self.assertRaises(probe.Refused) as raised:
            trial_b.sizes_of([{"block": "test"}], "r1_main")
        self.assertEqual(raised.exception.code, "input_schema_mismatch")


class Panel(unittest.TestCase):
    """The test draw of SIZES: registered 80 / 120 / 300 / 600. E1 ∩ G2 8 both `category`, E1 ∖ G2
    60 both, nothing outside: R-1 near 1, G2's share near 0.12."""

    def setUp(self):
        self.made = trial_b.draw(population(), "test", week1())
        self.folder = temporary(self)
        self.stratum = {g: trial_a.stratum_of(e["first"]) for g, e in self.made["drawn"].items()}
        self.pool = sorted(g for g, e in self.made["drawn"].items() if set(e["roles"]) & set(trial_b.OWNER_POOL_ROLES))
        by_stratum = roles_by_stratum(self.made, trial_b.REGISTERED)
        self.positive = sorted(by_stratum["E1 and G2"])[:8] + sorted(by_stratum["E1 not G2"])[:60]
        both = {g: "category" for g in self.positive}
        self.top_up = sorted(g for g, e in self.made["drawn"].items() if trial_b.TOP_UP in e["roles"])
        self.labels = ({**both, self.top_up[0]: "category", self.top_up[1]: "category"}, {**both, self.top_up[0]: "category"})
        self.draw = write_draw(self.folder, "test", self.made, "test", self.labels)

    def inputs(self, first: dict | None = None):
        plan([self.draw], self.folder, first)
        census(self.draw, self.folder, audit3_key(self.folder))
        return census_lines(self.folder)

    def panel(self, given: dict | None = None, failed: tuple[int, ...] = (), owner: list | None = None, out: str = "panel") -> dict:
        labels = census_labels(self.folder, given or {}, failed, name="census") if not pathlib.Path(self.folder, "census-labels").exists() else str(pathlib.Path(self.folder, "census-labels", "labels.tsv"))
        plans = [str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))] if owner is not None else []
        return trial_b.run_panel([self.draw], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), labels)], [f"test:{n}" for n in failed], plans, owner or [], pathlib.Path(self.folder, out))

    def test_a_clear_e1_with_a_weak_g2_passes_and_names_its_truth(self):
        self.inputs()
        done = self.panel()
        self.assertEqual((done["decision"]["verdict"], done["decision"]["next"], done["exit"]), ("pass", "r1_marker", probe.EXIT_OK))
        self.assertEqual(done["readings"]["both"]["cells"]["E1 not G2"], [60, 120])
        self.assertEqual(done["name"], "R-1 (panel truth: link-pre/6 applied by two LLM labeller series and an LLM reviewer; no human validation)")
        self.assertEqual(done["sizes"]["r1_main"]["outside E1, issuer_own"], 700)

    def test_outside_reviewer_flags_can_block_a_pass_in_reading_iii_and_never_kill(self):
        lines = self.inputs()
        flags = {line["group_id"]: "unsure" for line in lines if self.stratum[line["group_id"]] == "outside E1, issuer_own"}
        done = self.panel(flags)
        self.assertLess(done["readings"]["flagged"]["r1"]["high"], 0.5)
        self.assertGreaterEqual(done["readings"]["either"]["r1"]["low"], 0.5)
        self.assertEqual((done["decision"]["r1"], done["decision"]["verdict"]), ("in_between", "in_between"))
        self.assertEqual(done["reviewer"]["flags_outside"], len(flags))

    def test_a_flag_in_the_reviewers_first_sample_counts_outside_and_is_reported_only_inside(self):
        sample = trial_b.audit3_sample(self.pool, {g: (self.labels[0].get(g, "not_category"), self.labels[1].get(g, "not_category")) for g in self.pool})
        inside = [g for g in sample if self.stratum[g] in trial_b.INSIDE][:2]
        outside = [g for g in sample if self.stratum[g] == "outside E1, issuer_own"][:3]
        self.inputs({g: "category" for g in inside + outside})
        done = self.panel()
        self.assertEqual((done["reviewer"]["flags_outside"], done["reviewer"]["flags_inside_reported_only"]), (3, 2))
        self.assertEqual(done["readings"]["flagged"]["cells"]["outside E1, issuer_own"], [3, 600])
        self.assertEqual(done["readings"]["flagged"]["cells"]["E1 not G2"], done["readings"]["either"]["cells"]["E1 not G2"])

    def test_a_census_flag_on_an_outside_group_whose_series_differ_with_no_category_counts_in_reading_iii(self):
        differ = sorted(roles_by_stratum(self.made, trial_b.REGISTERED)["outside E1, issuer_own"])[:5]
        self.folder = temporary(self)
        self.draw = write_draw(self.folder, "test", self.made, "test", (self.labels[0], {**self.labels[1], **{g: "unsure" for g in differ}}))
        self.inputs()
        done = self.panel({g: "unsure" for g in differ})
        self.assertEqual((done["readings"]["flagged"]["cells"]["outside E1, issuer_own"], done["readings"]["either"]["cells"]["outside E1, issuer_own"], done["reviewer"]["flags_outside"]), ([5, 600], [0, 600], 5))

    def test_a_census_chunk_failing_twice_counts_every_one_of_its_groups_as_flagged(self):
        lines = self.inputs()
        done = self.panel(failed=(2,))
        written = {x["group_id"]: x for x in (json.loads(y) for y in pathlib.Path(self.folder, "panel", "panel.ndjson").read_text().splitlines()[1:])}
        lost = [line["group_id"] for line in lines if line["chunk"] == 2]
        self.assertEqual(len(lost), 60)
        self.assertEqual({(written[g]["reviewer"], written[g]["reviewer_source"], written[g]["flagged"]) for g in lost}, {("failed", "census_failed", True)})
        self.assertEqual((done["reviewer"]["census_failed"], done["reviewer"]["flags_outside"]), (60, 60))

    def test_the_census_labels_must_cover_its_groups_less_the_failed_chunks(self):
        self.inputs()
        census_labels(self.folder, {}, ())
        with self.assertRaises(probe.Refused) as raised:
            self.panel(failed=(2,))
        self.assertEqual(raised.exception.code, "labels_mismatch")

    def test_a_census_key_other_than_the_draws_census_a_missing_one_or_an_unknown_chunk_is_refused(self):
        lines = self.inputs()
        labels = census_labels(self.folder, {})
        meta = json.loads(pathlib.Path(census_key(self.folder)).read_text().splitlines()[0])
        short = write_lines(str(pathlib.Path(self.folder, "census-key")), "short.ndjson", [meta] + lines[1:])
        audit = (audit3_key(self.folder), labels3(self.folder))
        for given, failed, code in (([(short, labels)], [], "census_mismatch"), ([], [], "census_missing"), ([(census_key(self.folder), labels)], ["test:99"], "census_mismatch"), ([(census_key(self.folder), labels)] * 2, [], "census_mismatch")):
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_panel([self.draw], audit, given, failed, [], [], pathlib.Path(self.folder, "p"))
            self.assertEqual(raised.exception.code, code, given)

    def test_the_panel_file_holds_every_drawn_group_and_trial_c_takes_both_series_category(self):
        self.inputs()
        self.panel()
        lines = [json.loads(x) for x in pathlib.Path(self.folder, "panel", "panel.ndjson").read_text().splitlines()]
        written = {x["group_id"]: x for x in lines[1:]}
        self.assertEqual((lines[0]["schema"], lines[0]["verdict"], len(written)), (trial_b.PANEL_SCHEMA, "pass", 1300))
        self.assertEqual((written[self.top_up[0]]["both"], written[self.top_up[1]]["both"], written[self.top_up[0]]["pool"], written[self.top_up[0]]["flagged"]), (True, False, False, None))
        self.assertEqual(sorted(g for g, x in written.items() if x["pool"] and x["both"]), sorted(self.positive))

    def test_the_extension_joins_for_the_14_day_read_with_its_own_census_and_r1_main_sizes(self):
        self.inputs()
        week2 = week2_draw()
        extension = write_draw(self.folder, "extension", week2, "extension", ({}, {}))
        census(extension, self.folder, None, "ext")
        labels = census_labels(self.folder, {}, name="census")
        done = trial_b.run_panel([self.draw, extension], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), labels), (census_key(self.folder, "ext"), census_labels(self.folder, {}, name="ext"))], [], [], [], pathlib.Path(self.folder, "p14"))
        self.assertEqual(done["readings"]["both"]["cells"]["outside E1, issuer_own"], [0, 900])
        self.assertEqual(done["sizes"]["r1_main"]["outside E1, issuer_own"], 1400)
        self.assertEqual((done["decision"]["verdict"], done["decision"]["next"]), ("pass", "r1_marker"))
        ext_flags = pathlib.Path(self.folder, "ext-unsure.tsv")
        ext_flags.write_text("".join(f"{line['group_id']}\tunsure\n" for line in census_lines(self.folder, "ext")))
        between = trial_b.run_panel([self.draw, extension], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), labels), (census_key(self.folder, "ext"), str(ext_flags))], [], [], [], pathlib.Path(self.folder, "p16"))
        self.assertEqual((between["decision"]["verdict"], between["decision"]["next"]), ("in_between", "owner_chooses"))
        with self.assertRaises(probe.Refused) as raised:
            trial_b.run_panel([self.draw, extension], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), labels)], [], [], [], pathlib.Path(self.folder, "p15"))
        self.assertEqual(raised.exception.code, "census_missing")

    def test_the_test_blocks_cannot_discriminate_goes_nowhere_alone_or_joined_with_the_extension(self):
        g2 = {g: "category" for g in roles_by_stratum(self.made, trial_b.REGISTERED)["E1 and G2"]}
        self.folder = temporary(self)
        self.draw = write_draw(self.folder, "test", self.made, "test", (g2, g2))
        self.inputs()
        alone = self.panel()
        extension = write_draw(self.folder, "extension", week2_draw(), "extension", ({}, {}))
        census(extension, self.folder, None, "ext")
        joined = trial_b.run_panel([self.draw, extension], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), str(pathlib.Path(self.folder, "census-labels", "labels.tsv"))), (census_key(self.folder, "ext"), census_labels(self.folder, {}, name="ext"))], [], [], [], pathlib.Path(self.folder, "joined"))
        for done in (alone, joined):
            self.assertEqual((done["decision"]["g2_killed"], done["decision"]["verdict"], done["decision"]["next"]), (False, "cannot_discriminate", None), done["block"])

    def test_the_decision_reads_r1_main_sizes_and_reports_the_sensitivity_sizes(self):
        self.inputs()
        key = pathlib.Path(self.draw[0])
        lines = key.read_text().splitlines()
        meta = json.loads(lines[0])
        meta["strata"]["r1_sensitivity"] = {**meta["strata"]["r1_main"], "outside E1, issuer_own": 70000}
        key.write_text("\n".join([json.dumps(meta), *lines[1:]]) + "\n")
        done = self.panel()
        main, sensitivity = meta["strata"]["r1_main"], meta["strata"]["r1_sensitivity"]
        cells = {s: tuple(c) for s, c in done["readings"]["both"]["cells"].items()}
        self.assertEqual(done["readings"]["both"]["r1"], trial_b.estimate(cells, {s: main.get(s, 0) for s in trial_b.R1_STRATA})["r1"])
        self.assertEqual(done["r1_sensitivity"]["both"], trial_b.estimate(cells, {s: sensitivity.get(s, 0) for s in trial_b.R1_STRATA})["r1"])
        self.assertLess(done["r1_sensitivity"]["both"]["median"], done["readings"]["both"]["r1"]["median"])

    def test_a_panel_file_already_written_is_refused(self):
        self.inputs()
        self.panel()
        with self.assertRaises(probe.Refused) as raised:
            self.panel()
        self.assertEqual(raised.exception.code, "output_exists")


class PanelOwner(unittest.TestCase):
    """The owner's labels of the closed queue: report only."""

    def setUp(self):
        self.made = small_draw({"E1 and G2": 20, "E1 not G2": 20, "outside E1, not issuer_own": 20, "outside E1, issuer_own": 20})
        self.pool = sorted(self.made["drawn"])
        self.folder = temporary(self)
        both = {g: "category" for g in self.pool[:3]}
        one = {**both, self.pool[3]: "category"}
        agents = {g: (one.get(g, "not_category"), both.get(g, "not_category")) for g in self.pool}
        self.flag = trial_b.audit3_sample(self.pool, agents)[0]
        self.draw = write_draw(self.folder, "test", self.made, "test", (one, both))
        plan([self.draw], self.folder, {self.flag: "unsure"})
        census(self.draw, self.folder, audit3_key(self.folder))
        self.census = census_labels(self.folder, {})
        self.lines = plan_lines(self.folder)
        self.served = {g: line for g, line in self.lines.items() if line["sitting"]}
        self.spot = sorted(g for g, line in self.served.items() if "spot" in line["sets"])

    def panel(self, labels: dict | None, *more: dict, plans: list | None = None) -> dict:
        paths = [owner_file(self.folder, f"owner-{n}.tsv", one) for n, one in enumerate((labels, *more))] if labels is not None else []
        plans = [str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))] if plans is None else plans
        out = pathlib.Path(self.folder, f"panel-{len(list(pathlib.Path(self.folder).glob('panel-*')))}")
        return trial_b.run_panel([self.draw], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder), self.census)], [], plans, paths, out)

    def agreeing(self, overrides: dict | None = None) -> dict:
        """The owner labels every served group as the agents' binary reading, then `overrides`."""
        base = {g: "category" if "category" in line["agents"] else "not_category" for g, line in self.served.items()}
        return {**base, **(overrides or {})}

    def test_the_owners_labels_change_no_reading_and_no_verdict(self):
        without = self.panel(None, plans=[])
        disagreeing = self.panel({g: "category" for g in self.served})
        self.assertIsNone(without["owner"])
        self.assertEqual((without["readings"], without["decision"]), (disagreeing["readings"], disagreeing["decision"]))
        self.assertEqual(disagreeing["owner"]["selection"], "queue-selected, not random")

    def test_the_report_reads_the_owners_label_in_place_of_the_panels_on_the_groups_labelled(self):
        done = self.panel({self.pool[0]: "not_category", self.pool[1]: "unsure"})
        replaced = done["owner"]["owner_replaces"]
        self.assertEqual([done["readings"][r]["cells"]["E1 and G2"][0] for r in trial_b.READINGS], [3, 4, 4])
        self.assertEqual([replaced[r]["cells"]["E1 and G2"] for r in trial_b.READINGS], [(1, 20), (2, 20), (2, 20)])
        self.assertEqual(sorted(done["owner"]["owner_replaces_decision"]), ["f1", "g2_killed", "r1", "verdict"])

    def test_each_series_agreement_and_kappa_against_the_owner_are_reported_with_wilson(self):
        done = self.panel(self.agreeing())
        one, two = done["owner"]["series"]["agent-1"], done["owner"]["series"]["agent-2"]
        self.assertEqual((one["agreement"]["k"], one["agreement"]["n"], one["kappa"], one["hit"]), (10, 10, 1.0, 1.0))
        self.assertEqual((two["agreement"]["k"], two["agreement"]["n"], two["owner_category"], two["hit"]), (9, 10, 4, 0.75))
        self.assertAlmostEqual(two["kappa"], 18 / 23)
        self.assertAlmostEqual(two["agreement"]["low"], trial_b.wilson(9, 10)["low"])

    def test_an_owner_unsure_is_not_category(self):
        done = self.panel(self.agreeing({self.pool[3]: "unsure"}))
        self.assertEqual(done["owner"]["series"]["agent-2"]["agreement"]["k"], 10)

    def test_a_later_owner_label_replaces_an_earlier_one_and_is_counted(self):
        done = self.panel(self.agreeing(), {self.pool[3]: "not_category"})
        self.assertEqual((done["owner"]["replaced"], done["owner"]["series"]["agent-1"]["agreement"]["k"]), (1, 9))

    def test_an_owner_label_for_a_group_in_no_sitting_or_named_twice_is_refused(self):
        unserved = next(g for g, line in self.lines.items() if not line["sitting"])
        with self.assertRaises(probe.Refused) as raised:
            self.panel({**self.agreeing(), unserved: "category"})
        self.assertEqual(raised.exception.code, "owner_label_unplanned")
        twice = owner_file(self.folder, "twice.tsv", self.agreeing())
        pathlib.Path(twice).write_text(pathlib.Path(twice).read_text() + f"{self.spot[0]}\tnot_category\n")
        with self.assertRaises(probe.Refused) as raised:
            trial_b.read_owner([str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))], [twice], self.pool)
        self.assertEqual(raised.exception.code, "input_unparseable")

    def test_owner_labels_need_their_plan_and_a_plan_of_other_groups_or_two_plans_of_one_group_are_refused(self):
        key = str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))
        with self.assertRaises(probe.Refused) as raised:
            self.panel(self.agreeing(), plans=[])
        self.assertEqual(raised.exception.code, "owner_plan_missing")
        with self.assertRaises(probe.Refused) as raised:
            trial_b.read_owner([key], [], self.pool[1:])
        self.assertEqual(raised.exception.code, "owner_plan_mismatch")
        with self.assertRaises(probe.Refused) as raised:
            trial_b.read_owner([key, key], [], self.pool)
        self.assertEqual(raised.exception.code, "groups_overlap")

    def test_the_rates_count_owner_overturns_third_agent_flags_and_spot_checks(self):
        done = self.panel(self.agreeing({self.pool[0]: "not_category", self.pool[3]: "category", self.spot[0]: "category", self.flag: "category"}))
        rates = done["owner"]["rates"]
        counted = {name: (one["k"], one["n"]) for name, one in rates.items() if one is not None}
        self.assertEqual(counted["owner_overturn"], (3, 9))
        self.assertEqual(counted["owner_overturn_agreed_positive"], (1, 3))
        self.assertEqual(counted["owner_overturn_audit3_flag"], (1, 1))
        self.assertIsNone(rates["owner_overturn_agent_disagree"])
        self.assertEqual(counted["spot_overturn"], (1, 5))
        self.assertEqual(counted["owner_category_on_split"], (1, 1))
        self.assertEqual(counted["audit3_flag_rate"], (1, 76))

    def test_wilson_gives_the_score_interval_at_95_percent(self):
        for (k, n), (low, high) in (((2, 5), (0.117621, 0.769276)), ((3, 10), (0.107791, 0.603222)), ((0, 5), (0.0, 0.434482))):
            got = trial_b.wilson(k, n)
            self.assertAlmostEqual(got["low"], low, places=5)
            self.assertAlmostEqual(got["high"], high, places=5)
        self.assertIsNone(trial_b.wilson(0, 0))


class CommandLine(unittest.TestCase):
    def test_census_then_panel_run_from_the_command_line_with_one_json_value_each(self):
        folder = temporary(self)
        made = small_draw({"E1 and G2": 20, "E1 not G2": 20, "outside E1, not issuer_own": 80, "outside E1, issuer_own": 80})
        draw = write_draw(folder, "test", made, "test", ({g: "category" for g in sorted(made["drawn"])[:12]}, {g: "category" for g in sorted(made["drawn"])[:12]}))
        plan([draw], folder)
        template = template_file(folder)
        key, batch, labels = draw
        outputs = []
        with registered(template):
            for argv in (
                ["census", key, batch, *labels, "--audit3", audit3_key(folder), "--template", template, "--out", f"{folder}/c", "--prompts-out", f"{folder}/p", "--key-out", f"{folder}/k", "--json"],
                ["panel", key, batch, *labels, "--audit3", audit3_key(folder), labels3(folder), "--census", f"{folder}/k/census-key.ndjson", "LABELS", "--out", f"{folder}/panel", "--json"],
            ):
                if argv[0] == "panel":
                    argv[argv.index("LABELS")] = owner_file(folder, "census.tsv", {line["group_id"]: "not_category" for line in (json.loads(x) for x in pathlib.Path(folder, "k", "census-key.ndjson").read_text().splitlines()[1:])})
                stdout = io.StringIO()
                with contextlib.redirect_stdout(stdout):
                    status = trial_b.main(argv)
                outputs.append((status, json.loads(stdout.getvalue())))
        self.assertEqual([(status, out["command"]) for status, out in outputs], [(0, "census"), (0, "panel")])
        self.assertEqual((outputs[0][1]["census"], outputs[0][1]["chunks"]), (76, 2))
        self.assertEqual(outputs[1][1]["estimator"], {"draws": 20000, "seed": 20261208})
        self.assertTrue(trial_b.render_human(outputs[1][1]).startswith("chain_census.trial_b/1 panel"))


class AgentCheck(unittest.TestCase):
    @staticmethod
    def pairs(both: int, agent_only: int, owner_only: int, neither: int, owner_no: str = "not_category") -> list[tuple[str, str]]:
        return [("category", "category")] * both + [("category", owner_no)] * agent_only + [("not_category", "category")] * owner_only + [("not_category", owner_no)] * neither

    def test_kappa_is_cohens_binary_kappa_and_hit_the_share_of_owner_category(self):
        got = trial_b.agent_check(self.pairs(20, 5, 10, 15))
        self.assertAlmostEqual(got["kappa"], 0.4)
        self.assertAlmostEqual(got["hit"], 20 / 30)
        self.assertEqual((got["n"], got["owner_category"], got["pass"]), (50, 30, False))

    def test_kappa_exactly_0_6_and_hit_exactly_0_70_pass(self):
        self.assertEqual([trial_b.agent_check(self.pairs(*one))["pass"] for one in ((4, 1, 1, 4), (7, 0, 3, 30))], [True, True])
        self.assertEqual(trial_b.agent_check(self.pairs(4, 1, 1, 4))["kappa"], 0.6)
        self.assertEqual(trial_b.agent_check(self.pairs(7, 0, 3, 30))["hit"], 0.7)

    def test_kappa_below_0_6_or_hit_below_0_70_fails(self):
        low_kappa, low_hit = trial_b.agent_check(self.pairs(4, 1, 1, 3)), trial_b.agent_check(self.pairs(9, 0, 4, 40))
        self.assertAlmostEqual(low_kappa["kappa"], 0.55)
        self.assertGreaterEqual(low_hit["kappa"], 0.6)
        self.assertEqual((low_kappa["pass"], low_hit["pass"]), (False, False))

    def test_an_undefined_kappa_or_no_owner_category_group_is_not_a_pass(self):
        for pairs in ([], self.pairs(5, 0, 0, 0), self.pairs(0, 0, 0, 5)):
            self.assertFalse(trial_b.agent_check(pairs)["pass"], pairs)
        self.assertIsNone(trial_b.agent_check(self.pairs(5, 0, 0, 0))["kappa"])
        self.assertIsNone(trial_b.agent_check(self.pairs(0, 1, 0, 5))["hit"])

    def test_an_owner_unsure_counts_as_not_category(self):
        self.assertEqual(trial_b.agent_check(self.pairs(20, 5, 10, 15, "unsure")), trial_b.agent_check(self.pairs(20, 5, 10, 15)))


class OwnerInputs(unittest.TestCase):
    def setUp(self):
        self.made = trial_b.draw(population(), "test", week1())

    def test_a_trial_c_forward_draw_has_no_owner_reading(self):
        made = trial_b.draw(population(at="2026-12-16T00:00:00Z"), "trial-c-forward", (probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)))
        with tempfile.TemporaryDirectory() as folder, self.assertRaises(probe.Refused) as raised:
            run_audit3([write_draw(folder, "fwd", made, "trial-c-forward", ({}, {}))], folder)
        self.assertEqual(raised.exception.code, "block_not_owned")

    def test_the_owner_pool_roles_are_registered_g2_not_e1_and_extension_only(self):
        self.assertEqual(trial_b.OWNER_POOL_ROLES, (trial_b.REGISTERED, trial_b.G2_NOT_E1, trial_b.EXTENSION))

    def test_two_test_draws_two_extension_draws_or_one_group_in_both_are_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            test = write_draw(folder, "test", self.made, "test", ({}, {}))
            twice = write_draw(folder, "again", self.made, "extension", ({}, {}))
            extension = write_draw(folder, "extension", week2_draw(), "extension", ({}, {}))
            for draws, code in (([test, test], "blocks_mismatch"), ([extension, test], "blocks_mismatch"), ([test, twice], "groups_overlap")):
                with self.assertRaises(probe.Refused) as raised:
                    run_audit3(draws, folder)
                self.assertEqual(raised.exception.code, code)

    def test_a_joined_reading_pools_the_test_draw_and_the_extension(self):
        with tempfile.TemporaryDirectory() as folder:
            done = run_audit3([write_draw(folder, "test", self.made, "test", ({}, {})), write_draw(folder, "extension", week2_draw(), "extension", ({}, {}))], folder)
        self.assertEqual((done["pool"], done["block"]), (1400, "test+extension"))

    def test_a_batch_of_other_groups_than_the_key_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            key, batch, labels = write_draw(folder, "test", self.made, "test", ({}, {}))
            lines = pathlib.Path(batch).read_text().splitlines()
            pathlib.Path(batch).write_text("\n".join(lines[1:]) + "\n")
            with self.assertRaises(probe.Refused) as raised:
                run_audit3([(key, batch, labels)], folder)
        self.assertEqual(raised.exception.code, "labels_mismatch")

    def test_a_label_file_naming_one_group_twice_or_another_label_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "labels.tsv")
            for text, code in (("a\tcategory\na\tnot_category\n", "input_unparseable"), ("a\tmaybe\n", "input_unparseable"), ("a\tcategory\n", "labels_mismatch")):
                path.write_text(text)
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.read_labels(str(path), {"a", "b"} if code == "labels_mismatch" else {"a"})
                self.assertEqual(raised.exception.code, code, text)

    def test_a_key_or_batch_line_that_is_not_json_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            key, batch, labels = write_draw(folder, "test", self.made, "test", ({}, {}))
            for path in (key, batch):
                kept = pathlib.Path(path).read_text()
                pathlib.Path(path).write_text(kept + "not json\n")
                with self.assertRaises(probe.Refused) as raised:
                    run_audit3([(key, batch, labels)], folder)
                self.assertEqual(raised.exception.code, "input_unparseable", path)
                pathlib.Path(path).write_text(kept)

    def test_a_folder_already_holding_an_audit_batch_or_a_plan_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            draw = write_draw(folder, "test", self.made, "test", ({}, {}))
            plan([draw], folder)
            with self.assertRaises(probe.Refused) as raised:
                run_audit3([draw], folder)
            self.assertEqual(raised.exception.code, "output_exists")
            inputs = (str(pathlib.Path(folder, "plan-a3key", "audit3-key.ndjson")), str(pathlib.Path(folder, "plan-l3", "labels-3.tsv")))
            for out, key in (("plan-sit", "fresh-key"), ("fresh-sit", "plan-key")):
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.run_queue([draw], inputs, pathlib.Path(folder, out), pathlib.Path(folder, key))
                self.assertEqual(raised.exception.code, "output_exists", out)


def two_week_window(folder: str, stories: list[dict]) -> str:
    meta = {"type": "meta", "schema": trial_a.WINDOW_SCHEMA, "from": TEST_FROM, "to": WEEK2_TO, "options": OPTIONS, "question_version": export.QUESTION_VERSION}
    return write_lines(folder, "window.ndjson", [meta, *stories, {"type": "summary", "lines": {"story": len(stories)}}])


class KeyFolder(unittest.TestCase):
    def test_the_key_is_written_to_its_own_folder_and_the_batch_folder_holds_the_batches_only(self):
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            run_draw(window_file(folder, [story("s1", 1, "one text " * 8)]), "test", folder, True, now)
            batches = sorted(p.name for p in pathlib.Path(folder, "out").iterdir())
            keys = sorted(p.name for p in pathlib.Path(folder, "key").iterdir())
        self.assertEqual(batches, ["batch-agent-1.ndjson", "batch-agent-2.ndjson"])
        self.assertEqual(keys, ["key.ndjson"])

    def test_a_key_folder_equal_to_inside_or_holding_the_batch_folder_is_refused_before_anything_is_written(self):
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, [story("s1", 1, "one text " * 8)])
            base = pathlib.Path(folder, "draw")
            for out, key in ((base, base), (base, base / "key"), (base / "out", base)):
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.run_draw(path, "test", out, key, True, now)
                self.assertEqual(raised.exception.code, "key_beside_batches", (out, key))
            self.assertFalse(base.exists())

    def test_a_key_folder_already_holding_a_key_is_refused_though_the_batch_folder_is_empty(self):
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, [story("s1", 1, "one text " * 8)])
            run_draw(path, "test", folder, True, now)
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_draw(path, "test", pathlib.Path(folder, "fresh"), pathlib.Path(folder, "key"), True, now)
        self.assertEqual(raised.exception.code, "output_exists")

    def test_the_plan_key_is_written_to_its_own_folder_and_refused_inside_the_sitting_folder(self):
        made = small_draw({"E1 and G2": 20, "E1 not G2": 0, "outside E1, not issuer_own": 0, "outside E1, issuer_own": 0})
        with tempfile.TemporaryDirectory() as folder:
            draw = write_draw(folder, "test", made, "test", ({}, {}))
            plan([draw], folder)
            listed = sorted(p.name for p in pathlib.Path(folder, "plan-sit").iterdir())
            keyed = sorted(p.name for p in pathlib.Path(folder, "plan-key").iterdir())
            inputs = (str(pathlib.Path(folder, "plan-a3key", "audit3-key.ndjson")), str(pathlib.Path(folder, "plan-l3", "labels-3.tsv")))
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_queue([draw], inputs, pathlib.Path(folder, "other"), pathlib.Path(folder, "other", "key"))
            audit = sorted(p.name for p in pathlib.Path(folder, "plan-a3").iterdir())
        self.assertEqual((listed, keyed, audit), (["sitting-001.ndjson"], ["owner-key.ndjson"], ["batch-agent-3.ndjson"]))
        self.assertEqual(raised.exception.code, "key_beside_batches")

    def test_a_key_folder_named_by_another_path_to_the_batch_folder_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            real = pathlib.Path(folder, "real")
            real.mkdir()
            pathlib.Path(folder, "link").symlink_to(real)
            relative = pathlib.Path(os.path.relpath(real))
            for out, key in ((real, real / ".." / "real"), (real, pathlib.Path(folder, "link")), (relative, real)):
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.refuse_key_beside(out, key)
                self.assertEqual(raised.exception.code, "key_beside_batches", (out, key))

    def test_the_audit_and_sitting_folders_are_refused_at_or_around_any_input_folder(self):
        made = trial_b.draw(population(), "test", week1())
        with tempfile.TemporaryDirectory() as folder, tempfile.TemporaryDirectory() as elsewhere:
            key, batch, labels = apart_draw(folder, made)
            for given in (key, batch, labels[0], labels[1]):
                for out in (pathlib.Path(given).parent, pathlib.Path(given).parent / "list", pathlib.Path(folder)):
                    with self.assertRaises(probe.Refused) as raised:
                        trial_b.run_audit3([(key, batch, labels)], out, pathlib.Path(elsewhere, "a3-key"))
                    self.assertEqual(raised.exception.code, "list_beside_inputs", (given, out))
            trial_b.run_audit3([(key, batch, labels)], pathlib.Path(elsewhere, "a3"), pathlib.Path(elsewhere, "a3-key"))
            key3 = str(pathlib.Path(elsewhere, "a3-key", "audit3-key.ndjson"))
            labels3 = str(pathlib.Path(elsewhere, "l3", "labels-3.tsv"))
            pathlib.Path(labels3).parent.mkdir()
            pathlib.Path(labels3).write_text("".join(f"{json.loads(x)['group_id']}\tnot_category\n" for x in pathlib.Path(key3).read_text().splitlines()[1:]))
            for given in (key, batch, key3, labels3):
                with self.assertRaises(probe.Refused) as raised:
                    trial_b.run_queue([(key, batch, labels)], (key3, labels3), pathlib.Path(given).parent, pathlib.Path(elsewhere, "plan-key"))
                self.assertEqual(raised.exception.code, "list_beside_inputs", given)
            written = sorted(p.name for p in [*pathlib.Path(folder).rglob("sitting-*"), *pathlib.Path(folder).rglob("*audit3*"), *pathlib.Path(elsewhere).rglob("sitting-*")])
        self.assertEqual(written, [])

    def test_a_key_folder_at_the_batch_folder_is_refused_and_one_beside_the_draw_key_is_allowed(self):
        made = trial_b.draw(population(), "test", week1())
        with tempfile.TemporaryDirectory() as folder:
            key, batch, labels = apart_draw(folder, made)
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_audit3([(key, batch, labels)], pathlib.Path(folder, "a3"), pathlib.Path(batch).parent)
            done = trial_b.run_audit3([(key, batch, labels)], pathlib.Path(folder, "a3"), pathlib.Path(key).parent)
        self.assertEqual(raised.exception.code, "key_beside_batches")
        self.assertEqual(done["exit"], probe.EXIT_OK)

def apart_draw(folder: str, made: dict) -> tuple[str, str, list[str]]:
    """`write_draw`'s four files, each in a folder of its own."""
    key, batch, labels = write_draw(folder, "made", made, "test", ({}, {}))
    moved = []
    for n, path in enumerate((key, batch, *labels)):
        target = pathlib.Path(folder, f"in-{n}")
        target.mkdir()
        moved.append(str(pathlib.Path(path).rename(target / pathlib.Path(path).name)))
    return moved[0], moved[1], moved[2:]


class R1Sizes(unittest.TestCase):
    def test_week_2_sizes_group_week_2_alone_and_the_two_week_grouping_is_the_sensitivity(self):
        copied = "a week one story copied again in week two " * 6
        stories = [
            story("w1", 1, copied, "2026-12-10T00:00:00.000000Z"),
            story("w1-alone", 4, "a story only week one holds " * 6, "2026-12-11T00:00:00.000000Z"),
            story("w2-copy", 2, copied, "2026-12-16T00:00:00.000000Z"),
            story("w2-new", 3, "a story only week two holds " * 6, "2026-12-17T00:00:00.000000Z"),
        ]
        with tempfile.TemporaryDirectory() as folder:
            result = run_draw(two_week_window(folder, stories), trial_b.B2, folder, False, AFTER_ALL)
            meta = json.loads(pathlib.Path(folder, "key", "key.ndjson").read_text().splitlines()[0])
        self.assertEqual(result["strata"]["r1_main"]["outside E1, issuer_own"], 2)
        self.assertEqual(result["strata"]["r1_sensitivity"]["outside E1, issuer_own"], 1)
        self.assertEqual(result["groups"], 1)
        self.assertEqual(meta["strata"], result["strata"])

    def test_a_week_2_story_observed_at_2026_12_15t00z_is_in_both_size_readings(self):
        stories = [
            story("w1", 1, "a story only week one holds " * 6, "2026-12-14T23:59:59.999999Z"),
            story("w2-first", 2, "a story observed as week two opens " * 6, "2026-12-15T00:00:00.000000Z"),
        ]
        with tempfile.TemporaryDirectory() as folder:
            result = run_draw(two_week_window(folder, stories), trial_b.B2, folder, False, AFTER_ALL)
        self.assertEqual(result["strata"]["r1_main"]["outside E1, issuer_own"], 1)
        self.assertEqual(result["strata"]["r1_sensitivity"]["outside E1, issuer_own"], 1)

    def test_the_test_block_reads_one_grouping_for_both(self):
        stories = [story(f"s{n}", n, f"distinct text number {n} " * 8, "2026-12-10T00:00:00.000000Z") for n in range(3)]
        meta = {"type": "meta", "schema": trial_a.WINDOW_SCHEMA, "from": TEST_FROM, "to": TEST_TO, "options": OPTIONS, "question_version": export.QUESTION_VERSION}
        with tempfile.TemporaryDirectory() as folder:
            path = write_lines(folder, "window.ndjson", [meta, *stories, {"type": "summary", "lines": {"story": 3}}])
            result = run_draw(path, "test", folder, False, AFTER_ALL)
        self.assertEqual(result["strata"]["r1_main"], result["strata"]["r1_sensitivity"])
        self.assertEqual(result["strata"]["r1_main"]["outside E1, issuer_own"], 3)


def week2_span() -> tuple[int, int]:
    return probe.micros(trial_b.FORWARD_FROM), probe.micros(trial_b.FORWARD_TO)


class MergedWeek2(unittest.TestCase):
    def setUp(self):
        self.firsts = population(tag="w1-") + population(at="2026-12-16T00:00:00Z", tag="w2-")

    def test_the_two_week_2_blocks_share_one_window_and_one_first_sighting_range(self):
        self.assertEqual(trial_b.BLOCKS["extension"][:2], trial_b.BLOCKS["trial-c-forward"][:2])
        self.assertEqual(trial_b.parts(trial_b.WEEK_2), ("extension", "trial-c-forward"))

    def test_the_merged_draw_is_the_union_of_both_draws_with_their_roles(self):
        merged = trial_b.draw(self.firsts, trial_b.WEEK_2, week2_span())
        apart = {**trial_b.draw(self.firsts, "extension", week2_span())["drawn"], **trial_b.draw(self.firsts, "trial-c-forward", week2_span())["drawn"]}
        self.assertEqual({g: e["roles"] for g, e in merged["drawn"].items()}, {g: e["roles"] for g, e in apart.items()})
        self.assertEqual(merged["counts"], {trial_b.EXTENSION: {"outside E1, issuer_own": 300}, trial_b.FORWARD: {"E1 and G2": 80, "E1 not G2": 120}})

    def test_one_merged_batch_mixes_both_blocks_in_the_labellers_order(self):
        merged = trial_b.draw(self.firsts, trial_b.WEEK_2, week2_span())
        lines = trial_b.batch_lines(merged["drawn"], "agent-1")
        strata = [trial_a.stratum_of(merged["drawn"][line["group_id"]]["first"]) for line in lines]
        self.assertEqual(len(lines), 500)
        for part in (strata[:50], strata[-50:]):
            self.assertIn("outside E1, issuer_own", part)
            self.assertTrue(set(part) & set(trial_b.INSIDE))

    def test_no_other_pair_of_blocks_is_drawn_as_one(self):
        now = dt.datetime(2026, 12, 9, tzinfo=dt.timezone.utc)
        with tempfile.TemporaryDirectory() as folder:
            path = window_file(folder, [story("s1", 1, "one text " * 8)])
            for block in ("test+extension", "trial-c-forward+extension"):
                with self.assertRaises(probe.Refused) as raised:
                    run_draw(path, block, folder, True, now)
                self.assertEqual(raised.exception.code, "block_unknown", block)

    def test_the_owner_reads_a_merged_draw_and_skips_its_forward_groups(self):
        merged = trial_b.draw(self.firsts, trial_b.WEEK_2, week2_span())
        forward = {g: "category" for g, e in merged["drawn"].items() if trial_b.FORWARD in e["roles"]}
        with tempfile.TemporaryDirectory() as folder:
            done = plan([write_draw(folder, "week2", merged, trial_b.WEEK_2, (forward, {}))], folder)
            lines = plan_lines(folder)
        extension = {g for g, e in merged["drawn"].items() if trial_b.EXTENSION in e["roles"]}
        self.assertEqual(set(lines), extension)
        self.assertEqual((done["pool"], done["queue"]["total"]), (300, 0))

    def test_a_merged_draw_joins_the_test_draw_with_its_extension_groups_only(self):
        merged = trial_b.draw(self.firsts, trial_b.WEEK_2, week2_span())
        test = trial_b.draw(population(tag="w1-"), "test", week1())
        everyone = {g: "category" for g in merged["drawn"]}
        with tempfile.TemporaryDirectory() as folder:
            done = plan([write_draw(folder, "test", test, "test", ({}, {})), write_draw(folder, "week2", merged, trial_b.WEEK_2, (everyone, {}))], folder)
        self.assertEqual((done["pool"], done["queue"]["agent_positive"]), (1400, 300))

    def test_the_extension_trial_c_forward_and_the_merged_week_2_draw_are_refused_with_block_closed_and_nothing_written(self):
        stories = [story("w2", 1, "a story only week two holds " * 6, "2026-12-17T00:00:00.000000Z")]
        with tempfile.TemporaryDirectory() as folder:
            path = two_week_window(folder, stories)
            for block in ("extension", "trial-c-forward", trial_b.WEEK_2):
                with self.assertRaises(probe.Refused) as raised:
                    run_draw(path, block, folder, False, AFTER_ALL)
                self.assertEqual((raised.exception.code, raised.exception.status), ("block_closed", probe.EXIT_USAGE), block)
            self.assertFalse(pathlib.Path(folder, "out").exists() or pathlib.Path(folder, "key").exists())
            self.assertEqual(run_draw(path, trial_b.B2, folder, False, AFTER_ALL)["block"], trial_b.B2)


WEEK2_AT = "2026-12-16T00:00:00Z"


def b2_entry(group_id: str) -> str:
    return hashlib.sha256(f"link-b2/1:{group_id}".encode()).hexdigest()


def b2_draw(firsts: list[dict] | None = None) -> dict:
    return trial_b.draw(population(at=WEEK2_AT, tag="w2-") if firsts is None else firsts, trial_b.B2, week2_span())


def registered_b2(path: str):
    """The test's own template stands in for the registered link-pre/7 reviewer text."""
    return mock.patch.object(trial_b, "REVIEWER_TEMPLATE_SHA256_B2", hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest())


def b2_census(draw: tuple, folder: str, audit3_key: str | None, name: str = "b2census") -> dict:
    template = template_file(folder)
    with registered_b2(template):
        return trial_b.run_census(draw, audit3_key, template, pathlib.Path(folder, f"{name}-chunks"), pathlib.Path(folder, f"{name}-prompts"), pathlib.Path(folder, f"{name}-key"))


class B2Draw(unittest.TestCase):
    """Amendment 2026-12-17: Trial B2 draws the test block's strata, sizes and roles from the groups
    first sighted 2026-12-15..21, in `link-b2/1` digest order."""

    def test_b2_draws_the_test_blocks_strata_sizes_and_roles_from_groups_first_sighted_2026_12_15_to_21(self):
        made = b2_draw(population(tag="w1-") + population(at=WEEK2_AT, tag="w2-"))
        self.assertEqual(made["counts"], {trial_b.REGISTERED: trial_a.TRIAL_B_DRAW, trial_b.TOP_UP: trial_a.TRIAL_B_TOP_UP, trial_b.G2_NOT_E1: {"G2 not E1": 0}})
        self.assertEqual((len(made["drawn"]), made["shortfall"]), (1300, {}))
        self.assertTrue(all(g.startswith("w2-") for g in made["drawn"]))

    def test_b2_orders_each_stratum_by_link_b2_1_digests_and_not_by_link_entry_2(self):
        firsts = population(at=WEEK2_AT)
        made = b2_draw(firsts)
        registered, top_up = roles_by_stratum(made, trial_b.REGISTERED), roles_by_stratum(made, trial_b.TOP_UP)
        for stratum, n in trial_a.TRIAL_B_DRAW.items():
            members = sorted((f["group_id"] for f in firsts if trial_a.stratum_of(f) == stratum), key=b2_entry)
            self.assertEqual(sorted(registered[stratum], key=b2_entry), members[:n], stratum)
            if stratum in top_up:
                self.assertEqual(sorted(top_up[stratum], key=b2_entry), members[n : n + trial_a.TRIAL_B_TOP_UP[stratum]], stratum)
        by_entry = sorted((f["group_id"] for f in firsts if trial_a.stratum_of(f) == "E1 and G2"), key=entry)[:80]
        self.assertNotEqual(set(registered["E1 and G2"]), set(by_entry))
        self.assertEqual((trial_b.B2_SEED, trial_a.TRIAL_B_SEED), ("link-b2/1:", "link-entry/2:"))

    def test_b2_draws_every_g2_not_e1_group_of_its_block_and_none_of_the_test_window(self):
        extra = [first(f"g2-{i}", "outside E1, issuer_own", WEEK2_AT, g2=True) for i in range(3)] + [first("g2-week1", "outside E1, issuer_own", g2=True)]
        made = b2_draw(population(at=WEEK2_AT) + extra)
        self.assertEqual(made["counts"][trial_b.G2_NOT_E1], {"G2 not E1": 3})
        self.assertEqual({g for g, e in made["drawn"].items() if trial_b.G2_NOT_E1 in e["roles"]}, {"g2-0", "g2-1", "g2-2"})

    def test_b2_leaves_out_a_group_holding_a_story_observed_before_2026_12_15(self):
        late, edge = first("late", "outside E1, issuer_own", WEEK2_AT), first("edge", "outside E1, issuer_own", WEEK2_AT)
        late["earliest"], edge["earliest"] = probe.micros("2026-12-14T23:59:59Z"), probe.micros(trial_b.FORWARD_FROM)
        made = b2_draw([late, edge])
        self.assertEqual((set(made["drawn"]), made["excluded_earlier_story"], made["strata"].get("outside E1, issuer_own")), ({"edge"}, 1, 1))

    def test_the_earlier_story_rule_is_b2s_alone_and_trial_c_forward_still_draws_such_a_group(self):
        late = first("late", "E1 and G2", WEEK2_AT)
        late["earliest"] = probe.micros("2026-12-14T23:59:59Z")
        forward = trial_b.draw([late], "trial-c-forward", week2_span())
        self.assertEqual((set(forward["drawn"]), "excluded_earlier_story" in forward), ({"late"}, False))
        self.assertEqual((set(b2_draw([late])["drawn"]), b2_draw([late])["excluded_earlier_story"]), (set(), 1))

    def test_b2_run_leaves_out_a_week_2_first_sighting_whose_copy_was_observed_in_week_1(self):
        copied = "a story copied with a later seq but an earlier time " * 6
        stories = [
            story("w2-first", 1, copied, "2026-12-16T00:00:00.000000Z"),
            story("w1-copy", 5, copied, "2026-12-14T00:00:00.000000Z"),
            story("w2-new", 2, "a story only week two holds " * 6, "2026-12-17T00:00:00.000000Z"),
        ]
        with tempfile.TemporaryDirectory() as folder:
            result = run_draw(two_week_window(folder, stories), trial_b.B2, folder, False, AFTER_ALL)
            key = [json.loads(x) for x in pathlib.Path(folder, "key", "key.ndjson").read_text().splitlines()]
        self.assertEqual((result["groups"], result["excluded_earlier_story"], [line["group_id"] for line in key[1:]]), (1, 1, ["w2-new"]))
        self.assertEqual((key[0]["block"], key[1]["entry_digest"]), ("b2", b2_entry("w2-new")))

    def test_b2_reads_only_the_two_week_window_and_first_sightings_from_2026_12_15(self):
        meta = {"from": TEST_FROM, "to": WEEK2_TO}
        self.assertEqual(trial_b.block_range(meta, trial_b.B2, False, AFTER_ALL), week2_span())
        with self.assertRaises(probe.Refused) as raised:
            trial_b.block_range({"from": trial_b.FORWARD_FROM, "to": WEEK2_TO}, trial_b.B2, False, AFTER_ALL)
        self.assertEqual(raised.exception.code, "window_not_registered")
        with self.assertRaises(probe.Refused) as raised:
            trial_b.block_range(meta, trial_b.B2, False, dt.datetime(2026, 12, 21, 23, 59, tzinfo=dt.timezone.utc))
        self.assertEqual(raised.exception.code, "window_open")

    def test_a_read_reaching_2026_12_15_to_21_before_2026_12_22_is_refused_before_any_store_is_read(self):
        before, after = dt.datetime(2026, 12, 21, 23, 59, 59, 999999, tzinfo=dt.timezone.utc), dt.datetime(2026, 12, 22, tzinfo=dt.timezone.utc)
        for now, code in ((before, "window_blind"), (after, "input_missing")):
            with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
                window.write_window("2026-12-14T00:00:00Z", "2026-12-15T00:00:00.000001Z", pathlib.Path("unused"), now)
            self.assertEqual(raised.exception.code, code, now)
        for at, code in (("2026-12-15T00:00:00.000001Z", "window_blind"), ("2026-12-15T00:00:00Z", "input_missing")):
            with mock.patch.dict(os.environ, {}, clear=True), self.assertRaises(probe.Refused) as raised:
                export.export(at, pathlib.Path("unused"), before)
            self.assertEqual(raised.exception.code, code, at)
        self.assertEqual((export.B2_BLIND_FROM, export.B2_BLIND_UNTIL), (trial_b.FORWARD_FROM, trial_b.FORWARD_TO))


class B2Panel(unittest.TestCase):
    """B2 read alone: E1 inside groups `category` from both series, nothing outside."""

    def setUp(self):
        self.made = b2_draw()
        self.folder = temporary(self)
        self.stratum = {g: trial_a.stratum_of(e["first"]) for g, e in self.made["drawn"].items()}
        self.pool = sorted(g for g, e in self.made["drawn"].items() if set(e["roles"]) & set(trial_b.OWNER_POOL_ROLES))
        by_stratum = roles_by_stratum(self.made, trial_b.REGISTERED)
        both = {g: "category" for g in sorted(by_stratum["E1 and G2"])[:8] + sorted(by_stratum["E1 not G2"])[:60]}
        self.draw = write_draw(self.folder, "b2", self.made, trial_b.B2, (both, both))

    def inputs(self) -> list[dict]:
        run_audit3([self.draw], self.folder)
        write_labels3(self.folder, audit_sample(self.folder), {})
        b2_census(self.draw, self.folder, audit3_key(self.folder))
        return census_lines(self.folder, "b2census")

    def panel(self, given: dict, failed: tuple[int, ...] = (), out: str = "panel") -> dict:
        labels = census_labels(self.folder, given, failed, name="b2census")
        return trial_b.run_panel([self.draw], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder, "b2census"), labels)], [f"b2:{n}" for n in failed], [], [], pathlib.Path(self.folder, out))

    def test_a_b2_census_takes_its_first_sample_and_only_the_link_pre_7_reviewer_text(self):
        self.assertEqual(trial_b.REVIEWER_TEMPLATE_SHA256_B2, "3e70e231e0235c1e405b750df03aa552bdccda43000346e257b9d868b859e3e4")
        run_audit3([self.draw], self.folder)
        template = template_file(self.folder)
        with registered(template), self.assertRaises(probe.Refused) as raised:
            trial_b.run_census(self.draw, audit3_key(self.folder), template, pathlib.Path(self.folder, "c"), pathlib.Path(self.folder, "p"), pathlib.Path(self.folder, "k"))
        self.assertEqual(raised.exception.code, "template_unregistered")
        self.assertFalse(pathlib.Path(self.folder, "c").exists())
        with self.assertRaises(probe.Refused) as raised:
            b2_census(self.draw, self.folder, None)
        self.assertEqual(raised.exception.code, "audit3_missing")
        test = write_draw(self.folder, "test", small_draw({"E1 and G2": 5, "E1 not G2": 5, "outside E1, not issuer_own": 5, "outside E1, issuer_own": 5}), "test", ({}, {}))
        with registered_b2(template), self.assertRaises(probe.Refused) as raised:
            trial_b.run_census(test, None, template, pathlib.Path(self.folder, "c2"), pathlib.Path(self.folder, "p2"), pathlib.Path(self.folder, "k2"))
        self.assertEqual(raised.exception.code, "template_unregistered")

    def test_a_b2_census_is_every_outside_group_no_series_calls_category_less_its_first_sample(self):
        lines = self.inputs()
        first = set(audit_sample(self.folder))
        expected = [g for g in self.pool if self.stratum[g] in trial_b.OUTSIDE and g not in first]
        self.assertEqual(sorted(line["group_id"] for line in lines), sorted(expected))
        self.assertEqual(len(first), 100)

    def test_b2_names_link_pre_7_and_in_between_goes_to_the_owners_choice_not_an_extension(self):
        lines = self.inputs()
        done = self.panel({})
        self.assertEqual((done["decision"]["verdict"], done["decision"]["next"], done["name"]), ("pass", "r1_marker", trial_b.PANEL_NAME_B2))
        self.assertIn("link-pre/7", done["name"])
        flags = {line["group_id"]: "unsure" for line in lines if self.stratum[line["group_id"]] == "outside E1, issuer_own"}
        pathlib.Path(self.folder, "b2census-labels", "labels.tsv").unlink()
        pathlib.Path(self.folder, "b2census-labels").rmdir()
        between = self.panel(flags, out="between")
        self.assertEqual((between["decision"]["verdict"], between["decision"]["next"]), ("in_between", "owner_chooses"))
        meta = json.loads(pathlib.Path(self.folder, "between", "panel.ndjson").read_text().splitlines()[0])
        self.assertEqual((meta["name"], meta["blocks"]), (trial_b.PANEL_NAME_B2, ["b2"]))

    def test_b2_cannot_discriminate_goes_to_the_owners_choice_as_in_between_does(self):
        g2 = {g: "category" for g in roles_by_stratum(self.made, trial_b.REGISTERED)["E1 and G2"]}
        self.folder = temporary(self)
        self.draw = write_draw(self.folder, "b2", self.made, trial_b.B2, (g2, g2))
        self.inputs()
        done = self.panel({})
        self.assertEqual((done["decision"]["r1"], done["decision"]["g2_killed"], done["decision"]["verdict"], done["decision"]["next"]), ("pass", False, "cannot_discriminate", "owner_chooses"))

    def test_b2s_panel_file_holds_trial_cs_groups_reading_i_and_top_up_both_series_category(self):
        top_up = sorted(g for g, e in self.made["drawn"].items() if trial_b.TOP_UP in e["roles"])
        inside = sorted(roles_by_stratum(self.made, trial_b.REGISTERED)["E1 not G2"])
        one, two = {inside[0]: "category", top_up[0]: "category", top_up[1]: "category"}, {inside[0]: "category", top_up[0]: "category"}
        self.folder = temporary(self)
        self.draw = write_draw(self.folder, "b2", self.made, trial_b.B2, (one, two))
        self.inputs()
        self.panel({})
        written = {line["group_id"]: line for line in map(json.loads, pathlib.Path(self.folder, "panel", "panel.ndjson").read_text().splitlines()[1:])}
        self.assertEqual([(written[g]["pool"], written[g]["both"]) for g in (inside[0], inside[1], top_up[0], top_up[1])], [(True, True), (True, False), (False, True), (False, False)])

    def test_a_b2_census_chunk_failing_twice_counts_its_groups_as_flagged(self):
        lines = self.inputs()
        done = self.panel({}, failed=(1,))
        self.assertEqual((done["reviewer"]["census_failed"], done["reviewer"]["flags_outside"]), (sum(1 for line in lines if line["chunk"] == 1), 60))

    def test_b2_is_read_alone_never_joined_with_the_test_draw(self):
        test = write_draw(self.folder, "test", small_draw({"E1 and G2": 5, "E1 not G2": 5, "outside E1, not issuer_own": 5, "outside E1, issuer_own": 5}, tag="t-"), "test", ({}, {}))
        for draws in ([test, self.draw], [self.draw, test]):
            with self.assertRaises(probe.Refused) as raised:
                run_audit3(draws, self.folder, "joined")
            self.assertEqual(raised.exception.code, "blocks_mismatch")

    def test_b2_has_no_owner_sittings(self):
        with self.assertRaises(probe.Refused) as raised:
            plan([self.draw], self.folder)
        self.assertEqual(raised.exception.code, "block_not_owned")
        self.assertFalse(pathlib.Path(self.folder, "plan-sit").exists() or pathlib.Path(self.folder, "plan-key").exists())


MORE_SIZES = {"E1 and G2": 300, "E1 not G2": 400, "outside E1, not issuer_own": 20, "outside E1, issuer_own": 20}


def more_entry(group_id: str) -> str:
    return hashlib.sha256(f"link-b2-more/1:{group_id}".encode()).hexdigest()


def more_draw(firsts: list[dict], b2: dict) -> dict:
    return trial_b.draw(firsts, trial_b.B2_MORE, week2_span(), set(b2["drawn"]))


def b2_key_file(folder: str, group_ids, block: str = trial_b.B2, calibration: bool = False) -> str:
    """A draw key holding only a meta line and group ids, as `draw --block b2-more` reads B2's."""
    base = pathlib.Path(folder, "b2key")
    base.mkdir()
    meta = {"type": "meta", "schema": trial_b.KEY_SCHEMA, "block": block, "calibration": calibration}
    return write_lines(str(base), "key.ndjson", [meta] + [{"type": "group", "group_id": g, "roles": [trial_b.REGISTERED]} for g in sorted(group_ids)])


class B2More(unittest.TestCase):
    """Answer 86: 200 more inside-E1 groups first sighted in B2's week, in `link-b2-more/1` digest
    order, none drawn for B2, rule 4(b) kept."""

    def setUp(self):
        self.firsts = population(MORE_SIZES, at=WEEK2_AT, tag="w2-")
        self.b2 = b2_draw(self.firsts)

    def test_b2_more_draws_80_e1_and_g2_and_120_e1_not_g2_groups_200_in_all(self):
        made = more_draw(self.firsts, self.b2)
        self.assertEqual((made["counts"], made["shortfall"], len(made["drawn"])), ({trial_b.MORE: {"E1 and G2": 80, "E1 not G2": 120}}, {}, 200))
        self.assertEqual(sum(trial_b.B2_MORE_DRAW.values()), 200)
        self.assertTrue(all(e["roles"] == [trial_b.MORE] for e in made["drawn"].values()))

    def test_b2_more_orders_each_stratum_by_link_b2_more_1_digests_after_leaving_out_b2s_groups(self):
        made = more_draw(self.firsts, self.b2)
        drawn = roles_by_stratum(made, trial_b.MORE)
        for stratum, n in trial_b.B2_MORE_DRAW.items():
            rest = [f["group_id"] for f in self.firsts if trial_a.stratum_of(f) == stratum and f["group_id"] not in self.b2["drawn"]]
            self.assertEqual(sorted(drawn[stratum], key=more_entry), sorted(rest, key=more_entry)[:n], stratum)
            self.assertNotEqual(set(drawn[stratum]), set(sorted(rest, key=b2_entry)[:n]), stratum)
        self.assertEqual(trial_b.B2_MORE_SEED, "link-b2-more/1:")
        self.assertEqual({line["entry_digest"] for line in (trial_b.key_line(g, e, trial_b.DRAW_SEEDS[trial_b.B2_MORE]) for g, e in made["drawn"].items())}, {more_entry(g) for g in made["drawn"]})

    def test_b2_more_draws_inside_e1_only_and_no_g2_not_e1_group(self):
        extra = [first(f"g2out-{i}", "outside E1, issuer_own", WEEK2_AT, g2=True) for i in range(3)]
        made = more_draw(self.firsts + extra, b2_draw(self.firsts + extra))
        self.assertEqual(set(made["counts"]), {trial_b.MORE})
        self.assertEqual({trial_a.stratum_of(e["first"]) for e in made["drawn"].values()}, set(trial_b.INSIDE))

    def test_b2_more_leaves_out_every_group_drawn_for_b2_and_counts_them(self):
        made = more_draw(self.firsts, self.b2)
        self.assertEqual(set(made["drawn"]) & set(self.b2["drawn"]), set())
        self.assertEqual(made["excluded_b2"], len(self.b2["drawn"]))
        short = population({"E1 and G2": 170, "E1 not G2": 250}, at=WEEK2_AT)
        made = more_draw(short, b2_draw(short))
        self.assertEqual((made["shortfall"], len(made["drawn"])), ({"b2_more: E1 and G2": 70, "b2_more: E1 not G2": 110}, 20))

    def test_b2_more_leaves_out_a_group_holding_a_story_observed_before_2026_12_15(self):
        late, edge = first("late", "E1 and G2", WEEK2_AT), first("edge", "E1 and G2", WEEK2_AT)
        late["earliest"], edge["earliest"] = probe.micros("2026-12-14T23:59:59Z"), probe.micros(trial_b.FORWARD_FROM)
        made = trial_b.draw([late, edge], trial_b.B2_MORE, week2_span(), set())
        self.assertEqual(set(made["drawn"]), {"edge"})
        self.assertEqual(made.get("excluded_earlier_story"), 1)

    def test_b2_more_is_refused_without_b2s_draw_and_no_other_block_takes_b2s_groups(self):
        for block, given, code in ((trial_b.B2_MORE, None, "b2_draw_missing"), (trial_b.B2, set(), "b2_key_unexpected"), ("test", set(), "b2_key_unexpected")):
            with self.assertRaises(probe.Refused) as raised:
                trial_b.draw(self.firsts, block, week2_span(), given)
            self.assertEqual(raised.exception.code, code, block)

    def test_a_b2_key_of_another_block_calibration_or_window_is_refused(self):
        folder = temporary(self)
        for name, (ids, block, calibration) in {"test": (["w2-0-0"], "test", False), "calibration": (["w2-0-0"], trial_b.B2, True)}.items():
            sub = pathlib.Path(folder, name)
            sub.mkdir()
            with self.assertRaises(probe.Refused) as raised:
                trial_b.read_b2_key(b2_key_file(str(sub), ids, block, calibration), trial_b.B2_MORE, pathlib.Path(folder, "out"), False)
            self.assertEqual(raised.exception.code, "b2_key_mismatch", name)
        with self.assertRaises(probe.Refused) as raised:
            trial_b.draw(self.firsts, trial_b.B2_MORE, week2_span(), {"w2-0-0", "not-in-this-window"})
        self.assertEqual(raised.exception.code, "b2_key_mismatch")

    def test_b2_more_run_reads_b2s_key_writes_its_sha256_and_refuses_without_it_writing_nothing(self):
        stories = [
            story("w2-a", 1, "the first inside story of week two " * 6, "2026-12-16T00:00:00.000000Z", major=0.5),
            story("w2-b", 2, "the second inside story of week two " * 6, "2026-12-17T00:00:00.000000Z", major=0.5),
            story("w2-c", 3, "a story copied from week one " * 6, "2026-12-18T00:00:00.000000Z", major=0.5),
            story("w1-c", 9, "a story copied from week one " * 6, "2026-12-14T00:00:00.000000Z", major=0.5),
        ]
        folder = temporary(self)
        window_path = two_week_window(folder, stories)
        out, key_out = pathlib.Path(folder, "out"), pathlib.Path(folder, "key")
        for given, code, status in ((None, "b2_draw_missing", probe.EXIT_USAGE), (str(pathlib.Path(folder, "absent.ndjson")), "b2_draw_missing", probe.EXIT_ABSENT)):
            with self.assertRaises(probe.Refused) as raised:
                trial_b.run_draw(window_path, trial_b.B2_MORE, out, key_out, False, AFTER_ALL, given)
            self.assertEqual((raised.exception.code, raised.exception.status), (code, status))
        self.assertFalse(out.exists() or key_out.exists())
        b2_key = b2_key_file(folder, ["w2-a"])
        with self.assertRaises(probe.Refused) as raised:
            trial_b.run_draw(window_path, trial_b.B2, out, key_out, False, AFTER_ALL, b2_key)
        self.assertEqual(raised.exception.code, "b2_key_unexpected")
        result = trial_b.run_draw(window_path, trial_b.B2_MORE, out, key_out, False, AFTER_ALL, b2_key)
        key = [json.loads(x) for x in pathlib.Path(key_out, "key.ndjson").read_text().splitlines()]
        self.assertEqual((result["groups"], result["excluded_b2"], result["excluded_earlier_story"], [line["group_id"] for line in key[1:]]), (1, 1, 1, ["w2-b"]))
        self.assertEqual((key[0]["block"], key[0]["b2_key"], key[1]["entry_digest"]), (trial_b.B2_MORE, {"sha256": hashlib.sha256(pathlib.Path(b2_key).read_bytes()).hexdigest(), "groups": 1}, more_entry("w2-b")))

    def test_the_command_line_refuses_b2_more_without_b2s_key_with_exit_2(self):
        folder = temporary(self)
        window_path = two_week_window(folder, [])
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = trial_b.main(["draw", window_path, "--block", trial_b.B2_MORE, "--out", f"{folder}/out", "--key-out", f"{folder}/key"])
        self.assertEqual((status, json.loads(stderr.getvalue())["error"]["code"]), (probe.EXIT_USAGE, "b2_draw_missing"))

    def test_the_command_line_hands_b2s_key_to_a_b2_more_draw(self):
        stories = [
            story("w2-a", 1, "the first inside story of week two " * 6, "2026-12-16T00:00:00.000000Z", major=0.5),
            story("w2-b", 2, "the second inside story of week two " * 6, "2026-12-17T00:00:00.000000Z", major=0.5),
        ]
        folder = temporary(self)
        window_path, b2_key = two_week_window(folder, stories), b2_key_file(folder, ["w2-a"])
        real, stdout = trial_b.run_draw, io.StringIO()
        later = lambda window, block, out, key_out, calibration, _now, given=None: real(window, block, out, key_out, calibration, AFTER_ALL, given)
        with contextlib.redirect_stdout(stdout), mock.patch.object(trial_b, "run_draw", side_effect=later):
            status = trial_b.main(["draw", window_path, "--block", trial_b.B2_MORE, "--b2-key", b2_key, "--out", f"{folder}/out", "--key-out", f"{folder}/key", "--json"])
        key = [json.loads(x) for x in pathlib.Path(folder, "key", "key.ndjson").read_text().splitlines()]
        self.assertEqual((status, json.loads(stdout.getvalue())["excluded_b2"], key[0]["b2_key"]["sha256"], [line["group_id"] for line in key[1:]]), (probe.EXIT_CONTROL, 1, hashlib.sha256(pathlib.Path(b2_key).read_bytes()).hexdigest(), ["w2-b"]))


def write_more(folder: str, made: dict, b2_key: str, labels: tuple[dict, dict], calibration: bool = False) -> tuple[str, str, list[str]]:
    """A b2-more draw's key (naming B2's key by sha256), batch and two label files."""
    key, batch, paths = write_draw(folder, "more", made, trial_b.B2_MORE, labels)
    lines = pathlib.Path(key).read_text().splitlines()
    meta = json.loads(lines[0]) | {"calibration": calibration, "b2_key": {"sha256": hashlib.sha256(pathlib.Path(b2_key).read_bytes()).hexdigest(), "groups": 0}}
    pathlib.Path(key).write_text("\n".join([json.dumps(meta), *lines[1:]]) + "\n")
    return key, batch, paths


class B2MorePanel(unittest.TestCase):
    """The further groups enter Trial C only when both series say `category` and never R-1; B2's
    draw and inputs as `B2Panel`'s."""

    inputs = B2Panel.inputs

    def setUp(self):
        B2Panel.setUp(self)
        firsts = population(at=WEEK2_AT, tag="w2-")
        self.more = more_draw(firsts, self.made)
        self.ids = sorted(self.more["drawn"])
        one = {self.ids[0]: "category", self.ids[1]: "category", self.ids[2]: "category", self.ids[3]: "unsure"}
        two = {self.ids[0]: "category", self.ids[1]: "unsure", self.ids[3]: "category"}
        self.more_labels = (one, two)
        self.more_files = write_more(self.folder, self.more, self.draw[0], self.more_labels)

    def panel_with(self, more, out: str) -> dict:
        labels = census_labels(self.folder, {}, name="b2census") if not pathlib.Path(self.folder, "b2census-labels").exists() else str(pathlib.Path(self.folder, "b2census-labels", "labels.tsv"))
        return trial_b.run_panel([self.draw], (audit3_key(self.folder), labels3(self.folder)), [(census_key(self.folder, "b2census"), labels)], [], [], [], pathlib.Path(self.folder, out), more)

    def test_a_further_group_counts_for_trial_c_only_when_both_series_say_category(self):
        self.inputs()
        done = self.panel_with(self.more_files, "panel")
        written = {line["group_id"]: line for line in map(json.loads, pathlib.Path(self.folder, "panel", "panel.ndjson").read_text().splitlines()[1:])}
        self.assertEqual([(written[g]["pool"], written[g]["both"], written[g]["roles"]) for g in self.ids[:5]], [(False, True, [trial_b.MORE])] + [(False, False, [trial_b.MORE])] * 4)
        self.assertEqual(done["trial_c"], {"reading_i": 68, "top_up_both": 0, "b2_more_drawn": 100, "b2_more_both": 1, "groups": 69})
        self.assertEqual(len(self.more["drawn"]), 100)

    def test_trial_cs_groups_are_reading_i_and_the_top_up_both_series_category_without_further_groups(self):
        self.inputs()
        done = self.panel_with(None, "panel")
        self.assertEqual(done["trial_c"], {"reading_i": 68, "top_up_both": 0, "b2_more_drawn": None, "b2_more_both": None, "groups": 68})

    def test_trial_c_counts_a_top_up_or_pool_group_only_when_both_series_say_category(self):
        top_up = sorted(g for g, e in self.made["drawn"].items() if trial_b.TOP_UP in e["roles"])
        by_stratum = roles_by_stratum(self.made, trial_b.REGISTERED)
        both = {g: "category" for g in sorted(by_stratum["E1 and G2"])[:8] + sorted(by_stratum["E1 not G2"])[:60]}
        split = sorted(by_stratum["E1 not G2"])[60]
        one, two = {**both, split: "category", top_up[0]: "category", top_up[1]: "category"}, {**both, top_up[0]: "category"}
        self.folder = temporary(self)
        self.draw = write_draw(self.folder, "b2", self.made, trial_b.B2, (one, two))
        self.inputs()
        done = self.panel_with(write_more(self.folder, self.more, self.draw[0], self.more_labels), "panel")
        self.assertEqual(done["trial_c"], {"reading_i": 68, "top_up_both": 1, "b2_more_drawn": 100, "b2_more_both": 1, "groups": 70})

    def test_the_command_line_reads_the_further_groups_given_by_more(self):
        self.inputs()
        census = census_labels(self.folder, {}, name="b2census")
        key, batch, labels = self.draw
        more_key, more_batch, more_labels = self.more_files
        argv = ["panel", key, batch, *labels, "--more", more_key, more_batch, *more_labels, "--audit3", audit3_key(self.folder), labels3(self.folder), "--census", census_key(self.folder, "b2census"), census, "--out", str(pathlib.Path(self.folder, "cli")), "--json"]
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            status = trial_b.main(argv)
        self.assertEqual((status, json.loads(stdout.getvalue())["trial_c"]), (probe.EXIT_OK, {"reading_i": 68, "top_up_both": 0, "b2_more_drawn": 100, "b2_more_both": 1, "groups": 69}))

    def test_further_groups_change_no_r1_reading_cell_verdict_or_pool(self):
        self.inputs()
        alone, beside = self.panel_with(None, "alone"), self.panel_with(self.more_files, "beside")
        for item in ("pool", "readings", "r1_sensitivity", "decision", "sizes", "reviewer"):
            self.assertEqual(alone[item], beside[item], item)

    def test_further_groups_are_read_only_beside_the_b2_draw_their_key_names(self):
        self.inputs()
        other = b2_key_file(self.folder, [])
        wrong = write_more(temporary(self), self.more, other, ({}, {}))
        with self.assertRaises(probe.Refused) as raised:
            self.panel_with(wrong, "wrong")
        self.assertEqual(raised.exception.code, "more_mismatch")
        test = write_draw(self.folder, "test", small_draw({"E1 and G2": 5, "E1 not G2": 5, "outside E1, not issuer_own": 5, "outside E1, issuer_own": 5}, tag="t-"), "test", ({}, {}))
        with self.assertRaises(probe.Refused) as raised:
            trial_b.read_more(self.more_files, trial_b.read_draws([test]), test[0])
        self.assertEqual(raised.exception.code, "more_without_b2")
        self.assertFalse(pathlib.Path(self.folder, "wrong").exists())

    def test_a_b2_more_draw_is_never_read_as_a_panel_reviewer_or_owner_draw(self):
        with self.assertRaises(probe.Refused) as raised:
            run_audit3([self.more_files], self.folder, "more")
        self.assertEqual(raised.exception.code, "block_not_owned")


if __name__ == "__main__":
    unittest.main()
