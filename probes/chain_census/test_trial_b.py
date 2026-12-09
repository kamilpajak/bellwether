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
import tempfile
import unittest

import export
import probe
import trial_a
import trial_b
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


class Truth(unittest.TestCase):
    def setUp(self):
        self.made = small_draw({"E1 and G2": 20, "E1 not G2": 20, "outside E1, not issuer_own": 20, "outside E1, issuer_own": 20})
        self.pool = sorted(self.made["drawn"])
        self.folder = temporary(self)
        both = {g: "category" for g in self.pool[:3]}
        one = {**both, self.pool[3]: "category"}
        agents = {g: (one.get(g, "not_category"), both.get(g, "not_category")) for g in self.pool}
        self.flag = trial_b.audit3_sample(self.pool, agents)[0]
        self.lines = labelled_plan(self.folder, self.made, (one, both), {self.flag: "unsure"})
        self.served = {g: line for g, line in self.lines.items() if line["sitting"]}
        self.spot = sorted(g for g, line in self.served.items() if "spot" in line["sets"])

    def truth(self, labels: dict, *more: dict) -> dict:
        paths = [owner_file(self.folder, f"owner-{n}.tsv", one) for n, one in enumerate((labels, *more))]
        return trial_b.run_truth([str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))], paths, pathlib.Path(self.folder, f"truth-{len(list(pathlib.Path(self.folder).glob('truth-*')))}"))

    def agreeing(self, overrides: dict | None = None) -> dict:
        """The owner labels every served group as the agents' binary reading, then `overrides`."""
        base = {g: "category" if "category" in line["agents"] else "not_category" for g, line in self.served.items()}
        return {**base, **(overrides or {})}

    def test_the_owners_label_replaces_the_agents_agreed_one(self):
        merged = trial_b.merge_truth(self.lines, {self.pool[0]: "not_category", self.spot[0]: "category"}, True)
        self.assertEqual(merged[self.pool[0]], {"truth": "not_category", "source": "owner"})
        self.assertEqual(merged[self.spot[0]], {"truth": "category", "source": "owner"})

    def test_without_an_owner_label_the_agents_agreed_label_is_the_truth_and_a_split_has_none(self):
        merged = trial_b.merge_truth(self.lines, {}, True)
        self.assertEqual(merged[self.pool[0]], {"truth": "category", "source": "agents"})
        self.assertEqual(merged[self.pool[10]], {"truth": "not_category", "source": "agents"})
        self.assertNotIn(self.pool[3], merged)

    def test_an_owner_unsure_is_not_category(self):
        self.assertEqual(trial_b.merge_truth(self.lines, {self.pool[3]: "unsure"}, True)[self.pool[3]], {"truth": "not_category", "source": "owner"})

    def test_a_complete_reading_writes_the_truth_of_every_pool_group(self):
        done = self.truth(self.agreeing({self.pool[3]: "category"}))
        written = [json.loads(x) for x in pathlib.Path(self.folder, "truth-0", "truth.ndjson").read_text().splitlines()[1:]]
        self.assertEqual((done["verdict"], done["exit"], done["agents_count"]), ("truth", probe.EXIT_OK, True))
        self.assertEqual(len(written), 80)
        self.assertEqual(done["truth"], {"category": 4, "not_category": 76})

    def test_a_later_owner_label_replaces_an_earlier_one_and_is_counted(self):
        done = self.truth(self.agreeing(), {self.pool[3]: "not_category"})
        written = {x["group_id"]: x for x in (json.loads(y) for y in pathlib.Path(self.folder, "truth-0", "truth.ndjson").read_text().splitlines()[1:])}
        self.assertEqual(written[self.pool[3]], {"group_id": self.pool[3], "stratum": self.lines[self.pool[3]]["stratum"], "roles": ["registered"], "truth": "not_category", "source": "owner"})
        self.assertEqual(done["owner_replaced"], 1)

    def test_an_owner_label_for_a_group_in_no_sitting_is_refused(self):
        unserved = next(g for g, line in self.lines.items() if not line["sitting"])
        with self.assertRaises(probe.Refused) as raised:
            self.truth({**self.agreeing(), unserved: "category"})
        self.assertEqual(raised.exception.code, "owner_label_unplanned")

    def test_a_served_group_without_an_owner_label_gives_incomplete_and_no_truth_file(self):
        labels = self.agreeing()
        del labels[self.spot[0]]
        done = self.truth(labels)
        self.assertEqual((done["verdict"], done["exit"], done["unlabelled"], done["files"]), ("incomplete", probe.EXIT_CONTROL, 1, {}))
        self.assertFalse(pathlib.Path(self.folder, "truth-0", "truth.ndjson").exists())

    def test_spot_overturns_are_reported_and_gate_nothing(self):
        done = self.truth(self.agreeing({self.spot[0]: "category", self.spot[1]: "category"}))
        self.assertEqual((done["verdict"], done["exit"], list(done["files"])), ("truth", probe.EXIT_OK, ["truth.ndjson"]))
        self.assertEqual((done["rates"]["spot_overturn"]["k"], done["rates"]["spot_overturn"]["n"]), (2, 5))

    def test_each_agent_is_read_against_the_owner_on_every_owner_labelled_group(self):
        done = self.truth(self.agreeing())
        one, two = done["agents"]["agent-1"], done["agents"]["agent-2"]
        self.assertEqual((one["n"], one["kappa"], one["hit"], one["pass"]), (10, 1.0, 1.0, True))
        self.assertEqual((two["n"], two["owner_category"], two["hit"], two["pass"]), (10, 4, 0.75, True))
        self.assertAlmostEqual(two["kappa"], 18 / 23)

    def test_an_agent_failing_the_rule_leaves_only_the_owners_labels_as_truth(self):
        done = self.truth(self.agreeing({g: "not_category" for g in self.pool[:3]}))
        written = [json.loads(x) for x in pathlib.Path(self.folder, "truth-0", "truth.ndjson").read_text().splitlines()]
        self.assertEqual((done["verdict"], done["exit"], done["agents_count"]), ("truth", probe.EXIT_OK, False))
        self.assertEqual((done["agents"]["agent-1"]["pass"], done["agents"]["agent-2"]["pass"]), (False, False))
        self.assertEqual(written[0]["agents_count"], False)
        self.assertEqual({x["group_id"] for x in written[1:]}, set(self.served))
        self.assertEqual({x["source"] for x in written[1:]}, {"owner"})

    def test_one_agent_failing_the_rule_is_enough_to_leave_only_the_owners_labels(self):
        done = self.truth(self.agreeing({self.flag: "category"}))
        self.assertEqual((done["agents"]["agent-1"]["pass"], done["agents"]["agent-2"]["pass"], done["agents_count"]), (True, False, False))
        self.assertEqual(done["agents"]["agent-2"]["kappa"], 0.6)

    def test_an_owner_unsure_on_a_spot_or_split_group_is_not_category_in_every_rate(self):
        done = self.truth(self.agreeing({self.spot[0]: "unsure", self.spot[1]: "unsure", self.pool[3]: "unsure"}))
        spot, split = done["rates"]["spot_overturn"], done["rates"]["owner_category_on_split"]
        self.assertEqual(((spot["k"], spot["n"]), (split["k"], split["n"])), ((0, 5), (0, 1)))

    def test_an_owner_file_naming_one_group_twice_is_refused(self):
        twice = owner_file(self.folder, "twice.tsv", self.agreeing())
        pathlib.Path(twice).write_text(pathlib.Path(twice).read_text() + f"{self.spot[0]}\tnot_category\n")
        with self.assertRaises(probe.Refused) as raised:
            trial_b.run_truth([str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))], [twice], pathlib.Path(self.folder, "t"))
        self.assertEqual(raised.exception.code, "input_unparseable")

    def test_wilson_gives_the_score_interval_at_95_percent(self):
        for (k, n), (low, high) in (((2, 5), (0.117621, 0.769276)), ((3, 10), (0.107791, 0.603222)), ((0, 5), (0.0, 0.434482))):
            got = trial_b.wilson(k, n)
            self.assertAlmostEqual(got["low"], low, places=5)
            self.assertAlmostEqual(got["high"], high, places=5)
        self.assertIsNone(trial_b.wilson(0, 0))

    def test_the_rates_count_owner_overturns_third_agent_flags_and_spot_checks(self):
        done = self.truth(self.agreeing({self.pool[0]: "not_category", self.pool[3]: "category", self.spot[0]: "category", self.flag: "category"}))
        counted = {name: (one["k"], one["n"]) for name, one in done["rates"].items() if one is not None}
        self.assertEqual(counted["owner_overturn"], (3, 9))
        self.assertEqual(counted["owner_overturn_agreed_positive"], (1, 3))
        self.assertEqual(counted["owner_overturn_audit3_flag"], (1, 1))
        self.assertIsNone(done["rates"]["owner_overturn_agent_disagree"])
        self.assertEqual(counted["spot_overturn"], (1, 5))
        self.assertEqual(counted["owner_category_on_split"], (1, 1))
        self.assertEqual(counted["audit3_flag_rate"], (1, 76))

    def test_a_plan_with_no_spot_group_still_gives_a_truth_with_no_spot_rate(self):
        made = small_draw({"E1 and G2": 6, "E1 not G2": 0, "outside E1, not issuer_own": 0, "outside E1, issuer_own": 0})
        folder = temporary(self)
        labelled_plan(folder, made, ({g: "category" for g in made["drawn"]}, {}))
        done = trial_b.run_truth([str(pathlib.Path(folder, "plan-key", "owner-key.ndjson"))], [owner_file(folder, "o.tsv", {g: "category" for g in made["drawn"]})], pathlib.Path(folder, "t"))
        self.assertEqual((done["verdict"], done["exit"], done["rates"]["spot_overturn"]), ("truth", probe.EXIT_OK, None))


    def test_two_plans_holding_one_group_are_refused(self):
        key = str(pathlib.Path(self.folder, "plan-key", "owner-key.ndjson"))
        with self.assertRaises(probe.Refused) as raised:
            trial_b.run_truth([key, key], [], pathlib.Path(self.folder, "t"))
        self.assertEqual(raised.exception.code, "groups_overlap")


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
            result = run_draw(two_week_window(folder, stories), "extension", folder, False, AFTER_ALL)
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
            result = run_draw(two_week_window(folder, stories), "extension", folder, False, AFTER_ALL)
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

    def test_a_merged_draw_runs_on_the_two_week_window_and_names_both_blocks_in_its_key(self):
        stories = [story("w2", 1, "a story only week two holds " * 6, "2026-12-17T00:00:00.000000Z")]
        with tempfile.TemporaryDirectory() as folder:
            result = run_draw(two_week_window(folder, stories), trial_b.WEEK_2, folder, False, AFTER_ALL)
            meta = json.loads(pathlib.Path(folder, "key", "key.ndjson").read_text().splitlines()[0])
        self.assertEqual((result["block"], meta["block"]), (trial_b.WEEK_2, trial_b.WEEK_2))
        self.assertEqual(set(result["drawn"]), {trial_b.EXTENSION, trial_b.FORWARD})


if __name__ == "__main__":
    unittest.main()
