"""Tests of Trial B2's search arms R2, R3 and R5 to R8 (`trial_c_arms.py`, the pick pool's shape options, the loop store's
per-marker pins and budget).

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import copy
import hashlib
import io
import json
import os
import pathlib
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import test_trial_c as tc
import test_trial_c_bars as tb
import test_trial_c_class as tk
import test_trial_c_pick as tp
import trial_c
import trial_c_arms as arms
import trial_c_pick as pick
import trial_c_store as store_mod

TEMPLATE = "You read one file: {batch_path}\nIt holds {list_count} lists.\nAnswer PICKS.\n"
SEAL_SHA = "5" * 64
G = [f"g{n}" for n in range(1, 9)]
TAGS = {"R2": "read:r2", "R5": "r5pick", "R6": "r6pick", "R7": "r7pick", "R8": "r8pick"}
MODEL_B, MODEL_C = "reader-model-b", "reader-model-c"
TEXT = "TEXT"


def run(argv: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        status = trial_c.main(argv)
    return status, out.getvalue(), err.getvalue()


def sha(path: str | pathlib.Path) -> str:
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def read_seal(case: unittest.TestCase, folder: str, template: str = TEMPLATE, top: int = 10) -> str:
    """A seal file with template.txt beside it, both registered by sha256 for the test: `r2-pick/1`'s, or with `top` 30
    `r7-pick/1`'s."""
    prompt, names = ("r2-pick/1", ("READ_SEAL_SHA256", "READ_TEMPLATE_SHA256")) if top == 10 else ("r7-pick/1", ("TOP30_SEAL_SHA256", "TOP30_TEMPLATE_SHA256"))
    root = pathlib.Path(folder, prompt.replace("/", "-"))
    root.mkdir(parents=True, exist_ok=True)
    (root / "template.txt").write_text(template, encoding="utf-8")
    seal = root / "SEAL.txt"
    seal.write_text(f"{prompt} seal\n" + sha(root / "template.txt") + "  template.txt\n", encoding="utf-8")
    for name, value in zip(names, (sha(seal), sha(root / "template.txt"))):
        patch = mock.patch.object(arms, name, value)
        patch.start()
        case.addCleanup(patch.stop)
    return str(seal)


def pool10(case: tp.Case, top: int = 10) -> dict:
    status, _result, err = case.dry("--pick-pool", case.pool, "--pick-top", str(top), "--pick-words", "400")
    assert status == 0, err
    return json.loads(pathlib.Path(case.pool).read_text())


def read_result(data: dict) -> str:
    """The Read tool's result as R2's dev transcripts hold it: each shown line as `<n><TAB><line>`."""
    path = pathlib.Path(data.get("file_path", ""))
    if not path.is_file():
        return "File does not exist."
    lines = path.read_text(encoding="utf-8").split("\n")
    start = data.get("offset", 1)
    shown = lines[start - 1:start - 1 + data.get("limit", len(lines))]
    return "\n".join(f"{n}\t{line}" for n, line in enumerate(shown, start))


def transcript(folder: str, n: int, description: str, prompt: str, tools: list[tuple[str, dict]], result_of=read_result, indent: str = "  ",
               model: str | list[str] | None = None) -> None:
    """One agent's meta and transcript as the harness writes them: the task, then each tool call and a Read's result; with
    a model, each assistant message carries it (a list: one per message, in turn). A tool named `TEXT` is an assistant text."""
    root = pathlib.Path(folder)
    root.mkdir(parents=True, exist_ok=True)
    (root / f"agent-{n}.meta.json").write_text(json.dumps({"description": description}), encoding="utf-8")
    task = arms.HARNESS_HEAD + " " + arms.HARNESS_TAIL + "\n" + "\n".join(indent + line for line in prompt.split("\n"))
    lines = [{"type": "user", "message": {"content": task}}]
    for k, (name, data) in enumerate(tools):
        message = {"content": [{"type": "text", "text": data["text"]} if name == TEXT else {"type": "tool_use", "id": f"tu{k}", "name": name, "input": data}]}
        if model is not None:
            message["model"] = model if isinstance(model, str) else model[k % len(model)]
        lines.append({"type": "assistant", "message": message})
        if name == "Read":
            lines.append({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": f"tu{k}", "content": result_of(data)}]}})
    (root / f"agent-{n}.jsonl").write_text("".join(json.dumps(line) + "\n" for line in lines), encoding="utf-8")


class Reads:
    """A 10-filer (or with `top` 30, a 30-filer), 400-word pool of `tp.Case`, its rendered batch and a reader's answer."""

    def __init__(self, case: unittest.TestCase, second: dict = tc.CATEGORY, top: int = 10):
        self.case = tp.Case(case, second=second)
        self.folder = self.case.scenario.folder
        self.top = top
        self.pool = pool10(self.case, top)
        self.seal = read_seal(case, self.folder, top=top)
        self.reads = os.path.join(self.folder, "reads")
        status, _out, err = run(["read-batches", "--pool", self.case.pool, "--seal", self.seal, "--out", self.reads])
        assert status == 0, err
        self.manifest = json.loads(pathlib.Path(self.reads, "ids/manifest.json").read_text())
        self.transcripts = os.path.join(self.folder, "transcripts")

    def batch(self, n: int = 1) -> pathlib.Path:
        return pathlib.Path(self.reads, f"batches/batch-{n:02d}.txt").resolve()

    def prompt(self, n: int = 1) -> str:
        return pathlib.Path(self.reads, f"prompts/batch-{n:02d}.prompt.txt").read_text(encoding="utf-8")

    def answer(self, *lines: str) -> str:
        return "\n".join(["PICKS batch-01.txt", *lines, "END PICKS"])

    def check(self, text: str, suffix: str = "", tools: list | None = None, prompt: str | None = None, batch=1, items: list | None = None,
              arm: str = "R2", model: str | None = None, tag: str | None = None, **shape) -> tuple[int, str, str]:
        """Arm R2's check by default; `model` is the check's --model and, unless `shape` names another, the transcript's."""
        transcripts = os.path.join(self.transcripts, arm + (suffix or "first"))
        used = tools if tools is not None else [("Read", {"file_path": str(self.batch())}), ("SubagentHandback", {"message": text})]
        shape.setdefault("model", model)
        transcript(transcripts, 1, tag or f"{TAGS[arm]}:01", prompt if prompt is not None else self.prompt(), used, **shape)
        output = pathlib.Path(self.folder, f"workflow-{arm}-{suffix or 'first'}.json")
        output.write_text(json.dumps({"result": items or [{"kind": "picks", "batch": batch, "text": text}]}), encoding="utf-8")
        flags = (["--arm", arm] if arm != "R2" else []) + (["--model", model] if model else [])
        return run(["read-check", self.reads, str(output), transcripts, suffix, *flags])

    def problems(self, suffix: str = "", arm: str = "R2") -> list[str]:
        home = pathlib.Path(self.reads, arm.lower() if arm != "R2" else "")
        return json.loads(pathlib.Path(home, f"private/check-reads{'-' + suffix if suffix else ''}.json").read_text())[0]["problems"]

    def rewrite(self, relative: str, change) -> None:
        """Edits a written, read-only file of the reads folder, as a hand or a later run could."""
        path = pathlib.Path(self.reads, relative)
        path.parent.chmod(0o755)
        path.chmod(0o644)
        path.write_text(change(path.read_text(encoding="utf-8")), encoding="utf-8")

    def reids(self, change) -> None:
        """Edits batches.ids and records its new sha256 in the manifest: the ids alone disagree with the pool."""
        self.rewrite("ids/batches.ids", change)
        self.rewrite("ids/manifest.json", lambda text: json.dumps(json.loads(text) | {"ids_sha256": sha(pathlib.Path(self.reads, "ids/batches.ids"))}))

    def picks(self, out: str = "r2-pick.json", arm: str = "R2", model: str = "trial-reader") -> tuple[int, str, str, str]:
        path = os.path.join(self.folder, out)
        flags = ["--arm", arm] if arm != "R2" else []
        status, stdout, err = run(["read-picks", "--folder", self.reads, "--pool", self.case.pool, "--model", model, "--run-id", "wf_1", "--out", path, *flags])
        return status, stdout, err, path

    def dry(self, path: str) -> tuple[int, dict | None, str]:
        return self.case.dry("--pick", path, "--pick-top", str(self.top), "--pick-words", "400")


class KindReplay(unittest.TestCase):

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(self.folder, ignore_errors=True))
        self.groups = tc.groups_file(self.folder, {"g1": "category", "g2": "category", "g3": "not_category", "g4": "category"})
        self.out = os.path.join(self.folder, "kind.ndjson")

    def answers(self, lines: list[dict], **meta) -> str:
        head = {"type": "meta", "schema": arms.ANSWERS_SCHEMA, "prompt": arms.KIND_PROMPT, "seal_sha256": arms.KIND_SEAL_SHA256, "mode": "send", **meta}
        path = pathlib.Path(self.folder, "answers.ndjson")
        path.write_text("".join(json.dumps(x) + "\n" for x in [head, *lines]), encoding="utf-8")
        return str(path)

    def test_an_ok_category_event_with_a_kind_is_its_query_and_any_other_answer_or_an_unasked_group_has_no_category(self):
        kind = "makers of helium cryogenic storage vessels"
        path = self.answers([{"type": "group", "group_id": "g1", "outcome": "ok", "category_event": True, "kind": kind},
                             {"type": "group", "group_id": "g2", "outcome": "ok", "category_event": False, "kind": kind},
                             {"type": "group", "group_id": "g3", "outcome": "failed", "category_event": True, "kind": kind}])
        status, stdout, err = run(["kind-replay", "--answers", path, "--groups", self.groups, "--out", self.out])
        lines = [json.loads(x) for x in pathlib.Path(self.out).read_text().splitlines()]
        contents = {(x["group_id"], x["draw"]): json.loads(x["content"]) for x in lines}
        counts = json.loads(stdout)
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(contents[("g1", 1)], {"answer": "category", "categories": [{"text": kind, "keywords": ["makers", "of", "helium", "cryogenic", "storage", "vessels"]}]})
        self.assertEqual([contents[(g, 0)]["answer"] for g in ("g2", "g3", "g4")], ["no_category"] * 3)
        self.assertEqual((counts["category"], counts["not_category_event"], counts["not_ok"], counts["not_asked"], counts["lines"]), (1, 1, 1, 1, 8))

    def test_answers_of_another_prompt_or_seal_or_a_dry_run_are_refused(self):
        for meta in ({"prompt": "category-c/1"}, {"seal_sha256": "0" * 64}, {"mode": "dry_run"}):
            status, _out, err = run(["kind-replay", "--answers", self.answers([], **meta), "--groups", self.groups, "--out", self.out])
            self.assertEqual((status, tc.error_code(err), os.path.exists(self.out)), (2, "input_schema_mismatch", False))

    def test_a_kind_outside_stage_2s_limits_is_refused_and_never_padded(self):
        path = self.answers([{"type": "group", "group_id": "g1", "outcome": "ok", "category_event": True, "kind": "helium users"}])
        status, _out, err = run(["kind-replay", "--answers", path, "--groups", self.groups, "--out", self.out])
        self.assertEqual((status, tc.error_code(err)), (2, "kind_out_of_limits"))

    def test_the_replay_is_never_replaced(self):
        path = self.answers([])
        first = run(["kind-replay", "--answers", path, "--groups", self.groups, "--out", self.out])
        second = run(["kind-replay", "--answers", path, "--groups", self.groups, "--out", self.out])
        self.assertEqual((first[0], second[0], tc.error_code(second[2])), (0, 2, "output_exists"))


    def test_a_group_answered_twice_is_refused_and_nothing_written(self):
        twice = {"type": "group", "group_id": "g1", "outcome": "ok", "category_event": False, "kind": ""}
        status, _out, err = run(["kind-replay", "--answers", self.answers([twice, twice]), "--groups", self.groups, "--out", self.out])
        self.assertEqual((status, tc.error_code(err), os.path.exists(self.out)), (2, "input_unparseable", False))


class PoolShape(unittest.TestCase):

    def test_the_arms_pool_holds_the_top_10_at_400_words_and_its_header_says_so(self):
        case = tp.Case(self)
        pool = pool10(case)
        default = case.pooled()
        self.assertEqual((pool["header"]["pool"], pool["header"]["words"]), (10, 400))
        self.assertEqual([len(e["candidates"]) for e in pool["lists"]], [10])
        self.assertEqual([c["cik"] for c in pool["lists"][0]["candidates"]], [c["cik"] for c in default["lists"][0]["candidates"]][:10])

    def test_the_word_count_cuts_each_text(self):
        case = tp.Case(self)
        status, _result, err = case.dry("--pick-pool", case.pool, "--pick-top", "10", "--pick-words", "7")
        texts = [c["text"] for c in json.loads(pathlib.Path(case.pool).read_text())["lists"][0]["candidates"]]
        self.assertEqual((status, err, {len(t.split()) for t in texts}), (0, "", {7}))

    def test_a_shape_out_of_range_or_without_a_pool_is_refused(self):
        case = tp.Case(self)
        for more in (("--pick-pool", case.pool, "--pick-top", "9"), ("--pick-pool", case.pool, "--pick-top", "31"),
                     ("--pick-pool", case.pool, "--pick-words", "401"), ("--pick-pool", case.pool, "--pick-words", "0"), ("--pick-top", "10")):
            status, _result, err = case.dry(*more)
            self.assertEqual((status, tc.error_code(err)), (2, "invalid_argument"), more)

    def test_picks_over_a_pool_of_another_shape_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        _status, _out, _err, path = reads.picks()
        status, _result, err = reads.case.dry("--pick", path)
        self.assertEqual((status, tc.error_code(err)), (2, "pick_mismatch"))


class ReadBatches(unittest.TestCase):

    def test_batches_hold_5_groups_at_most_the_larger_first(self):
        self.assertEqual([arms.batch_sizes(n) for n in (1, 5, 6, 43)], [[1], [5], [3, 3], [5, 5, 5, 5, 5, 5, 5, 4, 4]])

    def test_a_batch_shows_each_list_once_with_candidates_01_to_10_and_the_prompt_fills_the_path_and_count_alone(self):
        reads = Reads(self, second=tp.TWO)
        text = reads.batch().read_text(encoding="utf-8")
        ids = pathlib.Path(reads.reads, "ids/batches.ids").read_text().splitlines()
        want = TEMPLATE.replace("{batch_path}", str(reads.batch())).replace("{list_count}", "2")
        shown = sum(len(e["candidates"]) for e in reads.pool["lists"])
        self.assertEqual((text.count("=== LIST L1 ==="), text.count("=== LIST L2 ==="), text.count("--- Candidate 10 ---"), text.count("--- Candidate 11 ---")), (1, 1, 1, 0))
        self.assertEqual((reads.prompt(), len(ids), shown > 10, reads.manifest["lists"], reads.manifest["pool_sha256"]), (want, shown, True, 2, sha(reads.case.pool)))
        self.assertTrue(text.endswith("=== END OF BATCH 01 ===\n"))

    def test_an_unregistered_seal_or_an_edited_template_is_refused(self):
        reads = Reads(self)
        out = os.path.join(reads.folder, "again")
        with mock.patch.object(arms, "READ_SEAL_SHA256", "0" * 64):
            status, _out, err = run(["read-batches", "--pool", reads.case.pool, "--seal", reads.seal, "--out", out])
            self.assertEqual((status, tc.error_code(err)), (2, "prompt_unregistered"))
        pathlib.Path(reads.seal).with_name("template.txt").write_text(TEMPLATE + "more\n", encoding="utf-8")
        status, _out, err = run(["read-batches", "--pool", reads.case.pool, "--seal", reads.seal, "--out", out])
        self.assertEqual((status, tc.error_code(err), os.path.exists(out)), (2, "prompt_mismatch", False))

    def test_the_default_80_word_pool_is_refused(self):
        case = tp.Case(self)
        case.pooled()
        seal = read_seal(self, case.scenario.folder)
        status, _out, err = run(["read-batches", "--pool", case.pool, "--seal", seal, "--out", os.path.join(case.scenario.folder, "r")])
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))

    def test_a_prompt_or_batch_naming_the_mechanism_or_a_cik_is_caught(self):
        entry = {"candidates": [{"cik": "2001", "text": "We sell argon."}]}
        cases = [("Read it.", "a BM25 list", None), ("Read the ranked list.", "text", None), ("Read it.", "filer 2001 sells", None), ("Read it.", "we rank first", None)]
        found = [arms.blind_failure(prompt, text, [entry]) is not None for prompt, text, _ in cases]
        self.assertEqual(found, [True, True, True, False])

    def test_a_second_render_into_a_written_folder_is_refused(self):
        reads = Reads(self)
        status, _out, err = run(["read-batches", "--pool", reads.case.pool, "--seal", reads.seal, "--out", reads.reads])
        self.assertEqual((status, tc.error_code(err)), (2, "output_exists"))


    def test_a_pool_whose_candidates_are_not_numbered_01_upwards_is_refused(self):
        case = tp.Case(self)
        pool = pool10(case)
        entry = pool["lists"][0]
        entry["candidates"][0]["nn"], entry["candidates"][1]["nn"] = "02", "01"
        entry["list_sha256"] = pick.list_sha256(entry)
        pathlib.Path(case.pool).write_text(json.dumps(pool))
        seal = read_seal(self, case.scenario.folder)
        status, _out, err = run(["read-batches", "--pool", case.pool, "--seal", seal, "--out", os.path.join(case.scenario.folder, "r")])
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))

    def test_a_line_whose_only_space_is_its_first_character_is_cut_at_the_limit(self):
        line = " " + "a" * (arms.WRAP + 5)
        self.assertEqual(arms.wrap(line).split("\n"), [line[:arms.WRAP], line[arms.WRAP:]])

    def test_top_30_batches_hold_3_groups_the_last_the_rest(self):
        self.assertEqual([arms.top30_sizes(n) for n in (1, 3, 4, 43)], [[1], [3], [3, 1], [3] * 14 + [1]])

    def test_the_top_30_seal_shows_candidates_01_to_30_and_records_its_prompt_in_the_manifest(self):
        reads = Reads(self, top=30)
        text = reads.batch().read_text(encoding="utf-8")
        head = text.split("\n")[0]
        self.assertEqual((text.count("--- Candidate 30 ---"), text.count("--- Candidate 31 ---"), "'Candidate 01' to 'Candidate 30'" in head), (1, 0, True))
        self.assertEqual((reads.manifest["prompt"], reads.manifest["seal_sha256"], reads.manifest["template_sha256"]),
                         ("r7-pick/1", arms.TOP30_SEAL_SHA256, arms.TOP30_TEMPLATE_SHA256))

    def test_a_seal_on_a_pool_of_the_other_prompts_size_is_refused(self):
        tries = []
        for pool_top, seal_top in ((10, 30), (30, 10)):
            case = tp.Case(self)
            pool10(case, pool_top)
            seal = read_seal(self, case.scenario.folder, top=seal_top)
            status, _out, err = run(["read-batches", "--pool", case.pool, "--seal", seal, "--out", os.path.join(case.scenario.folder, "r")])
            tries.append((status, tc.error_code(err), os.path.exists(os.path.join(case.scenario.folder, "r"))))
        self.assertEqual(tries, [(2, "pool_mismatch", False)] * 2)

    def test_the_top_30_template_edited_beside_its_seal_is_refused(self):
        reads = Reads(self, top=30)
        pathlib.Path(reads.seal).with_name("template.txt").write_text(TEMPLATE + "more\n", encoding="utf-8")
        status, _out, err = run(["read-batches", "--pool", reads.case.pool, "--seal", reads.seal, "--out", os.path.join(reads.folder, "again")])
        self.assertEqual((status, tc.error_code(err)), (2, "prompt_mismatch"))

    def test_a_seal_beside_the_other_prompts_registered_template_is_refused(self):
        top30_template = TEMPLATE.replace("Answer PICKS.", "Answer PICKS, 01 to 30.")
        tries = []
        for seal_top, swapped in ((30, TEMPLATE), (10, top30_template)):
            case = tp.Case(self)
            pool10(case, seal_top)
            seals = {10: read_seal(self, case.scenario.folder), 30: read_seal(self, case.scenario.folder, top30_template, top=30)}
            pathlib.Path(seals[seal_top]).with_name("template.txt").write_text(swapped, encoding="utf-8")
            out = os.path.join(case.scenario.folder, "r")
            status, _out, err = run(["read-batches", "--pool", case.pool, "--seal", seals[seal_top], "--out", out])
            tries.append((status, tc.error_code(err), os.path.exists(out)))
        self.assertEqual(tries, [(2, "prompt_mismatch", False)] * 2)

    def test_the_default_80_word_top_30_pool_is_refused_under_the_top_30_seal(self):
        case = tp.Case(self)
        header = case.pooled()["header"]
        seal = read_seal(self, case.scenario.folder, top=30)
        out = os.path.join(case.scenario.folder, "r")
        status, _out, err = run(["read-batches", "--pool", case.pool, "--seal", seal, "--out", out])
        self.assertEqual((header["pool"], header["words"], status, tc.error_code(err), os.path.exists(out)), (30, 80, 2, "pool_mismatch", False))

    def test_a_prompt_or_batch_naming_the_top_30_prompts_or_folder_is_caught(self):
        entry = {"candidates": [{"cik": "2001", "text": "We sell argon."}]}
        found = [arms.blind_failure(prompt, text, [entry]) for prompt, text in
                 (("Read /x/top30/batch-01.txt", "text"), ("Read it.", "an r7-pick answer"), ("Read it.", "r8-pick"))]
        self.assertEqual([why is not None for why in found], [True, True, True])


class ReadCheck(unittest.TestCase):

    def test_a_reader_that_read_its_file_alone_and_answered_in_format_passes_and_its_answer_is_saved(self):
        reads = Reads(self)
        text = reads.answer("L1\t03")
        status, stdout, err = reads.check(text)
        report = json.loads(pathlib.Path(reads.reads, "private/check-reads.json").read_text())
        self.assertEqual((status, err, stdout.splitlines()[0]), (0, "", "read:r2:01 PASS"))
        self.assertEqual((pathlib.Path(reads.reads, "answers/batch-01.txt").read_text(), report[0]["ok"]), (text, True))

    def test_another_tool_a_changed_prompt_another_handback_or_a_malformed_block_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        tries = [("retry1", good, [("Read", {"file_path": str(reads.batch())}), ("Bash", {}), ("SubagentHandback", {"message": good})], None),
                 ("limit1", good, None, reads.prompt() + "extra\n"),
                 ("limit2", reads.answer("L1\t11"), None, None)]
        problems = []
        for suffix, text, tools, prompt in tries:
            status, _stdout, err = reads.check(text, suffix, tools, prompt)
            self.assertEqual((status, err), (0, ""))
            problems.append(json.loads(pathlib.Path(reads.reads, f"private/check-reads-{suffix}.json").read_text())[0]["problems"])
        self.assertEqual(problems, [["tools ['Bash']"], ["prompt_not_exact"], ["format:L1: 11 is not a shown number"]])
        self.assertTrue(pathlib.Path(reads.reads, "answers/batch-01.limit2.txt").is_file())

    def test_a_suffix_is_used_once_and_a_string_batch_is_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        status, _stdout, err = reads.check(reads.answer("L1\t03"), "retry1")
        again = reads.check(reads.answer("L1\t03"), "retry1")
        string = reads.check(reads.answer("L1\t03"), "limit1", batch="01")
        self.assertEqual((status, again[0], tc.error_code(again[2]), string[0], tc.error_code(string[2])), (0, 2, "output_exists", 2, "input_unparseable"))
        self.assertEqual(err, "")


    def test_a_reader_that_read_part_of_its_batch_fails_and_two_reads_that_cover_it_pass(self):
        reads = Reads(self)
        good, batch = reads.answer("L1\t03"), str(reads.batch())
        part = [("Read", {"file_path": batch, "offset": 1, "limit": 5}), ("SubagentHandback", {"message": good})]
        both = [("Read", {"file_path": batch, "limit": 5}), ("Read", {"file_path": batch, "offset": 6}), ("SubagentHandback", {"message": good})]
        status, stdout, _err = reads.check(good, "", part)
        again, again_out, _err = reads.check(good, "retry1", both)
        lines = len(reads.batch().read_text(encoding="utf-8").split("\n")) - 1
        self.assertEqual((status, stdout.splitlines()[0].split()[1], reads.problems()), (0, "FAIL", [f"read_incomplete {lines - 5} of {lines} lines"]))
        self.assertEqual((again, again_out.splitlines()[0]), (0, "read:r2:01 PASS"))

    def test_a_read_result_unlike_the_batch_file_fails(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), result_of=lambda data: read_result(data).replace("Candidate 03", "Candidate 3"))
        self.assertEqual(reads.problems(), ["read_differs 1 lines"])

    def test_a_read_of_another_file_fails_even_beside_a_read_of_its_own(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        tools = [("Read", {"file_path": str(reads.batch())}), ("Read", {"file_path": str(pathlib.Path(reads.reads, "ids/batches.ids").resolve())}),
                 ("SubagentHandback", {"message": good})]
        reads.check(good, "", tools)
        self.assertEqual(reads.problems(), ["tools ['Read']"])

    def test_a_reader_with_no_read_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        reads.check(good, "", [("SubagentHandback", {"message": good})])
        self.assertEqual(reads.problems(), ["no_read"])

    def test_a_task_line_the_harness_did_not_indent_fails(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), indent="xx")
        self.assertEqual(reads.problems(), ["prompt_not_exact"])

    def test_a_batch_file_changed_after_its_render_fails(self):
        reads = Reads(self)
        reads.rewrite("batches/batch-01.txt", lambda text: text.replace("Candidate 03", "Candidate 3"))
        reads.check(reads.answer("L1\t03"))
        self.assertEqual(reads.problems(), ["batch_file_changed"])

    def test_a_prompt_file_changed_after_its_render_fails(self):
        reads = Reads(self)
        reads.rewrite("prompts/batch-01.prompt.txt", lambda text: text + "Pick the first.\n")
        reads.check(reads.answer("L1\t03"))
        self.assertEqual(reads.problems(), ["prompt_file_changed"])

    def test_a_batch_listed_twice_in_the_workflow_output_is_refused(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        item = {"kind": "picks", "batch": 1, "text": good}
        status, _out, err = reads.check(good, items=[item, item])
        self.assertEqual((status, tc.error_code(err)), (2, "input_unparseable"))


    def test_an_r5_reader_on_its_model_passes_and_its_answer_and_report_sit_in_r5_beside_r2s(self):
        reads = Reads(self)
        r2, r5 = reads.answer("L1\t03"), reads.answer("L1\t04")
        reads.check(r2)
        status, stdout, err = reads.check(r5, arm="R5", model=MODEL_B)
        report = json.loads(pathlib.Path(reads.reads, "r5/private/check-reads.json").read_text())
        self.assertEqual((status, err, stdout.splitlines()[0]), (0, "", "r5pick:01 PASS"))
        self.assertEqual((report[0]["model"], report[0]["file"], pathlib.Path(reads.reads, "r5/answers/batch-01.txt").read_text()), (MODEL_B, "r5/answers/batch-01.txt", r5))
        self.assertEqual(pathlib.Path(reads.reads, "answers/batch-01.txt").read_text(), r2)

    def test_a_reader_on_another_model_or_on_two_or_with_none_recorded_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        for suffix, seen in (("", MODEL_C), ("retry1", [MODEL_B, MODEL_C]), ("limit1", None)):
            transcripts = os.path.join(reads.transcripts, "R6" + (suffix or "first"))
            transcript(transcripts, 1, "r6pick:01", reads.prompt(), [("Read", {"file_path": str(reads.batch())}), ("SubagentHandback", {"message": good})], model=seen)
            output = pathlib.Path(reads.folder, f"workflow-R6-{suffix or 'first'}.json")
            output.write_text(json.dumps({"result": [{"kind": "picks", "batch": 1, "text": good}]}), encoding="utf-8")
            status, _stdout, err = run(["read-check", reads.reads, str(output), transcripts, suffix, "--arm", "R6", "--model", MODEL_B])
            self.assertEqual((status, err), (0, ""))
        found = [reads.problems(suffix, "R6") for suffix in ("", "retry1", "limit1")]
        self.assertEqual(found, [[f"model ['{MODEL_C}']"], [f"model ['{MODEL_B}', '{MODEL_C}']"], ["model ['None']"]])

    def test_an_r5_answer_given_as_the_last_text_with_no_handback_passes_and_an_r2_answer_so_given_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        tools = [(TEXT, {"text": "Reading."}), ("Read", {"file_path": str(reads.batch())}), (TEXT, {"text": good})]
        r5 = reads.check(good, arm="R5", model=MODEL_B, tools=tools)
        r2 = reads.check(good, tools=tools)
        self.assertEqual((r5[1].splitlines()[0], r2[1].splitlines()[0]), ("r5pick:01 PASS", "read:r2:01 FAIL ['handback']"))

    def test_an_r5_last_text_unlike_the_answer_or_beside_a_handback_unlike_it_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        read = ("Read", {"file_path": str(reads.batch())})
        reads.check(good, arm="R5", model=MODEL_B, tools=[read, (TEXT, {"text": good}), (TEXT, {"text": "Done."})])
        reads.check(good, "retry1", arm="R5", model=MODEL_B, tools=[read, ("SubagentHandback", {"message": "Done."}), (TEXT, {"text": good})])
        self.assertEqual([reads.problems(suffix, "R5") for suffix in ("", "retry1")], [["handback"], ["handback"]])

    def test_a_last_text_answer_on_another_model_than_the_read_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        transcripts = os.path.join(reads.transcripts, "R5first")
        transcript(transcripts, 1, "r5pick:01", reads.prompt(), [("Read", {"file_path": str(reads.batch())}), (TEXT, {"text": good})], model=[MODEL_B, MODEL_C])
        output = pathlib.Path(reads.folder, "workflow-R5-first.json")
        output.write_text(json.dumps({"result": [{"kind": "picks", "batch": 1, "text": good}]}), encoding="utf-8")
        status, _stdout, err = run(["read-check", reads.reads, str(output), transcripts, "", "--arm", "R5", "--model", MODEL_B])
        self.assertEqual((status, err, reads.problems(arm="R5")), (0, "", [f"model ['{MODEL_B}', '{MODEL_C}']"]))

    def test_a_last_text_unlike_the_answer_by_trailing_whitespace_alone_fails(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        reads.check(good, arm="R5", model=MODEL_B, tools=[("Read", {"file_path": str(reads.batch())}), (TEXT, {"text": good + "\n"})])
        self.assertEqual(reads.problems(arm="R5"), ["handback"])

    def test_an_r6_check_reads_r6pick_transcripts_alone(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), arm="R6", model=MODEL_C, tag="r5pick:01")
        self.assertEqual(reads.problems(arm="R6"), ["no_transcript"])

    def test_an_r7_reader_on_its_model_passes_and_its_answer_sits_in_r7_and_r8s_in_r8(self):
        reads = Reads(self, top=30)
        r7, r8 = reads.answer("L1\t25"), reads.answer("L1\tnone")
        status, stdout, err = reads.check(r7, arm="R7", model=MODEL_B)
        again, again_out, again_err = reads.check(r8, arm="R8", model=MODEL_C)
        self.assertEqual((status, err, stdout.splitlines()[0], again, again_err, again_out.splitlines()[0]), (0, "", "r7pick:01 PASS", 0, "", "r8pick:01 PASS"))
        self.assertEqual([pathlib.Path(reads.reads, f"{a}/answers/batch-01.txt").read_text() for a in ("r7", "r8")], [r7, r8])

    def test_r7_on_r2s_batches_or_r2_r5_on_the_top_30_batches_are_refused_and_nothing_saved(self):
        top10, top30 = Reads(self), Reads(self, top=30)
        good = top10.answer("L1\t03")
        tries = [top10.check(good, arm="R7", model=MODEL_B), top10.check(good, "retry1", arm="R8", model=MODEL_B),
                 top30.check(good), top30.check(good, arm="R5", model=MODEL_B)]
        self.assertEqual([(status, tc.error_code(err)) for status, _out, err in tries], [(2, "prompt_mismatch")] * 4)
        self.assertEqual([sorted(p.name for p in pathlib.Path(r.reads).iterdir()) for r in (top10, top30)], [["batches", "ids", "prompts"]] * 2)

    def test_a_top_30_batch_read_in_many_parts_passes_and_one_part_missing_fails(self):
        reads = Reads(self, top=30)
        good, batch = reads.answer("L1\t25"), str(reads.batch())
        lines = len(reads.batch().read_text(encoding="utf-8").split("\n")) - 1
        parts = [("Read", {"file_path": batch, "offset": start, "limit": 9}) for start in range(1, lines + 1, 7)]
        status, stdout, _err = reads.check(good, arm="R7", model=MODEL_B, tools=[*parts, ("SubagentHandback", {"message": good})])
        reads.check(good, "retry1", arm="R7", model=MODEL_B, tools=[*parts[:3], *parts[4:], ("SubagentHandback", {"message": good})])
        self.assertEqual((len(parts) > 10, status, stdout.splitlines()[0]), (True, 0, "r7pick:01 PASS"))
        self.assertEqual(reads.problems("retry1", "R7"), ["read_incomplete 5 of %d lines" % lines])

    def test_r5_or_r6_without_a_model_r2_with_one_or_another_arm_is_refused(self):
        reads = Reads(self)
        good = reads.answer("L1\t03")
        tries = [reads.check(good, arm="R5"), reads.check(good, "retry1", arm="R6"), reads.check(good, "limit1", model=MODEL_B),
                 reads.check(good, "limit2", arm="R4", model=MODEL_B, tag="read:r2:01"), reads.check(good, "limit2", arm="R4", tag="read:r2:01")]
        self.assertEqual([(status, tc.error_code(err)) for status, _out, err in tries], [(2, "invalid_argument")] * 5)
        self.assertFalse(pathlib.Path(reads.reads, "answers").exists() or pathlib.Path(reads.reads, "r5").exists())


class ReadPicks(unittest.TestCase):

    def test_the_checked_answers_become_the_pick_file_the_dry_run_turns_into_links(self):
        reads = Reads(self, second=tp.TWO)
        reads.check(reads.answer("L1\t03", "L2\tnone"))
        status, stdout, err, path = reads.picks()
        result = json.loads(pathlib.Path(path).read_text())
        dry, run_result, dry_err = reads.case.dry("--pick", path, "--pick-top", "10", "--pick-words", "400")
        g1 = reads.case.g1(run_result)
        self.assertEqual((status, err, json.loads(stdout)["picks"], json.loads(stdout)["none"]), (0, "", 1, 1))
        self.assertEqual((result["prompt"], result["pool_header"], result["mode"]), ("r2-pick/1", reads.pool["header"], "send"))
        self.assertEqual((dry, dry_err, g1["rank_rule"]["links"], [r["pick"] for r in g1["rank_rule"]["pick"]]), (0, "", ["2002"], ["03", "none"]))

    def test_a_batch_without_a_passing_answer_writes_nothing(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t11"))
        status, _stdout, err, path = reads.picks()
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "reads_incomplete", False))

    def test_batches_of_another_pool_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        pool = json.loads(pathlib.Path(reads.case.pool).read_text())
        pool["header"]["window_sha256"] = "0" * 64
        pathlib.Path(reads.case.pool).write_text(json.dumps(pool))
        status, _stdout, err, _path = reads.picks()
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))


    def test_a_batch_with_two_passing_answers_writes_nothing(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.check(reads.answer("L1\t04"), "retry1")
        status, _stdout, err, path = reads.picks()
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "reads_incomplete", False))

    def test_ids_that_differ_from_the_manifest_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.rewrite("ids/batches.ids", lambda text: text.replace("\t03\t", "\t13\t", 1))
        status, _stdout, err, _path = reads.picks()
        self.assertEqual((status, tc.error_code(err)), (2, "input_schema_mismatch"))

    def test_ids_naming_another_filer_than_the_pool_for_a_number_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.reids(lambda text: "".join(line.rsplit("\t", 3)[0] + "\t9999\t" + "\t".join(line.rsplit("\t", 2)[1:]) if line.split("\t")[2] == "03" else line
                                         for line in text.splitlines(keepends=True)))
        status, _stdout, err, _path = reads.picks()
        self.assertEqual((status, tc.error_code(err), "another filer" in err), (2, "pool_mismatch", True))

    def test_ids_mixing_two_lists_in_one_list_id_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.reids(lambda text: "".join(line[:-65] + "0" * 64 + "\n" if line.split("\t")[2] == "05" else line for line in text.splitlines(keepends=True)))
        status, _stdout, err, _path = reads.picks()
        self.assertEqual((status, tc.error_code(err), "mix lists" in err), (2, "input_schema_mismatch", True))

    def test_answers_that_leave_a_list_of_the_pool_out_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        pool = json.loads(pathlib.Path(reads.case.pool).read_text())
        extra = copy.deepcopy(pool["lists"][0]) | {"group_id": "g2"}
        extra["list_sha256"] = pick.list_sha256(extra)
        pool["lists"].append(extra)
        pathlib.Path(reads.case.pool).write_text(json.dumps(pool))
        reads.rewrite("ids/manifest.json", lambda text: json.dumps(json.loads(text) | {"pool_sha256": sha(reads.case.pool)}))
        status, _stdout, err, path = reads.picks()
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "input_schema_mismatch", False))


    def test_r5s_own_checked_answers_become_its_pick_file_which_names_its_arm(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.check(reads.answer("L1\t04"), arm="R5", model=MODEL_B)
        r2 = reads.picks()
        r5 = reads.picks("r5-pick.json", "R5", MODEL_B)
        got = {name: json.loads(pathlib.Path(path).read_text()) for name, (_s, _o, _e, path) in (("R2", r2), ("R5", r5))}
        self.assertEqual((r2[0], r5[0], r5[2]), (0, 0, ""))
        self.assertEqual([got[a]["picks"][0]["pick"] for a in ("R2", "R5")], ["03", "04"])
        self.assertEqual((got["R2"].get("reader_arm"), got["R5"]["reader_arm"], got["R5"]["model"], list(got["R5"]["check_reports_sha256"])),
                         (None, "R5", MODEL_B, ["check-reads.json"]))

    def test_r5_picks_under_another_model_than_its_check_confirmed_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), arm="R5", model=MODEL_B)
        status, _stdout, err, path = reads.picks("r5-pick.json", "R5", MODEL_C)
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "model_mismatch", False))

    def test_r5_picks_over_a_check_report_row_with_no_model_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), arm="R5", model=MODEL_B)
        reads.rewrite("r5/private/check-reads.json", lambda text: json.dumps([{k: v for k, v in row.items() if k != "model"} for row in json.loads(text)]))
        status, _stdout, err, path = reads.picks("r5-pick.json", "R5", MODEL_B)
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "model_mismatch", False))

    def test_r6_without_its_own_passing_answer_is_incomplete_though_r2_and_r5_passed(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"))
        reads.check(reads.answer("L1\t03"), arm="R5", model=MODEL_B)
        reads.check(reads.answer("L1\t11"), arm="R6", model=MODEL_C)
        status, _stdout, err, path = reads.picks("r6-pick.json", "R6", MODEL_C)
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "reads_incomplete", False))

    def test_an_r7_pick_past_the_top_10_becomes_its_pick_file_and_the_top_30_dry_run_links_it(self):
        reads = Reads(self, top=30)
        reads.check(reads.answer("L1\t25"), arm="R7", model=MODEL_B)
        status, stdout, err, path = reads.picks("r7-pick.json", "R7", MODEL_B)
        result = json.loads(pathlib.Path(path).read_text())
        dry, run_result, dry_err = reads.dry(path)
        g1 = reads.case.g1(run_result)
        self.assertEqual((status, err, json.loads(stdout)["by_number"]), (0, "", {"25": 1}))
        self.assertEqual((result["prompt"], result["reader_arm"], result["prompt_pair_sha256"], result["seal_sha256"], result["pool_header"]["pool"]),
                         ("r7-pick/1", "R7", arms.TOP30_TEMPLATE_SHA256, arms.TOP30_SEAL_SHA256, 30))
        self.assertEqual((dry, dry_err, g1["rank_rule"]["links"]), (0, "", ["2024"]))

    def test_r7_picks_over_a_pool_of_the_top_10_are_refused(self):
        reads = Reads(self, top=30)
        reads.check(reads.answer("L1\t25"), arm="R7", model=MODEL_B)
        pool10(reads.case, 10)
        status, _stdout, err, path = reads.picks("r7-pick.json", "R7", MODEL_B)
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "pool_mismatch", False))

    def test_r8_without_its_own_passing_answer_is_incomplete_though_r7_passed(self):
        reads = Reads(self, top=30)
        reads.check(reads.answer("L1\t25"), arm="R7", model=MODEL_B)
        status, _stdout, err, path = reads.picks("r8-pick.json", "R8", MODEL_C)
        self.assertEqual((status, tc.error_code(err), os.path.exists(path)), (2, "reads_incomplete", False))

    def test_r5_picks_without_a_model_are_refused(self):
        reads = Reads(self)
        reads.check(reads.answer("L1\t03"), arm="R5", model=MODEL_B)
        status, _stdout, err, _path = reads.picks("r5-pick.json", "R5", "")
        self.assertEqual((status, tc.error_code(err)), (2, "invalid_argument"))


class LoopStore(unittest.TestCase):
    """The loop store holds the dev week and Trial B2: shared pins store-wide, the group list per R-1 marker."""

    SHARED = {"model": "m", "route": "r", "provider": "p", "price": [1, 2]}

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(self.folder, ignore_errors=True))

    def sender(self, run_id: str, budget: int | None = None) -> store_mod.Sender:
        return store_mod.Sender(store_mod.Store(self.folder), None, run_id, None, lambda: tc.CLOCK, lambda s: None, 1_000_000, budget)

    def start(self, run_id: str, budget: int | None = None, **detail) -> store_mod.Sender:
        sender = self.sender(run_id, budget)
        pins = {"purpose": "c3-class-phrase/1", **self.SHARED, "groups_sha256": "dev", "r1_marker": "a", **detail}
        try:
            sender.start(pins, store_mod.LOOP_SHARED_PINS, store_mod.LOOP_MARKER_PINS)
        except store_mod.Stopped:
            sender.store.close()
            raise
        return sender

    def spend(self, sender: store_mod.Sender, worst: int) -> None:
        """An attempt left open: the next start abandons it and the store counts its worst case."""
        sender.store.open_attempt("k" + sender.run_id, "stage2", "g", b"{}", worst, f"{sender.run_id}-000001", tc.CLOCK)
        sender.store.close()

    def test_another_marker_is_another_week_on_its_own_group_list_and_the_same_purpose_starts_again(self):
        self.start("1-dev").store.close()
        sender = self.start("2-b2", groups_sha256="b2", r1_marker="b", window_sha256="w2")
        started = [run for run, _ in sender.store.run_events("started")]
        sender.store.close()
        self.assertEqual(started, ["1-dev", "2-b2"])

    def test_the_same_marker_with_another_group_list_stops_before_any_row_whatever_the_purpose(self):
        self.start("1-dev").store.close()
        codes = []
        for run_id, purpose in (("2-dev", "c3-class-phrase/1"), ("3-dev", "r3-pick/1:x")):
            with self.assertRaises(store_mod.Stopped) as stop:
                self.start(run_id, groups_sha256="b2", purpose=purpose)
            codes.append(stop.exception.code)
        self.assertEqual(codes, ["pins_changed", "pins_changed"])

    def test_a_shared_pin_still_holds_across_markers(self):
        self.start("1-dev").store.close()
        with self.assertRaises(store_mod.Stopped) as stop:
            self.start("2-b2", groups_sha256="b2", r1_marker="b", price=[1, 3])
        self.assertEqual(stop.exception.code, "pins_changed")

    def test_a_budget_counts_its_markers_runs_alone_and_stops_the_call_that_would_pass_it(self):
        self.spend(self.start("1-dev"), 500)
        b2 = self.start("2-b2", budget=600, groups_sha256="b2", r1_marker="b")
        self.spend(b2, 450)
        again = self.start("3-b2", budget=600, groups_sha256="b2", r1_marker="b", purpose="r3-pick/1:x")
        spent = (again.marker_spent(), again.store.spent())
        with self.assertRaises(store_mod.Stopped) as stop:
            again.call("stage2", "g", "key", b"{}", 151)
        again.store.close()
        self.assertEqual((spent, stop.exception.code), ((450, 950), "budget_reached"))

    def test_a_pick_or_class_phrase_budget_needs_a_send_and_sits_under_the_cap(self):
        case = tp.Case(self)
        case.pooled()
        refused = []
        argv, marker = case.send_argv("100")
        for line in (case.argv("--budget-micro-usd", "100"), argv + ["--budget-micro-usd", "101"]):
            with tc.registered_marker(marker):
                status, _result, _stdout, err = case.main(line)
            refused.append((status, tc.error_code(err)))
        self.assertEqual(refused, [(2, "invalid_argument")] * 2)

    def test_a_pick_send_stops_at_its_budget_with_nothing_sent_past_it(self):
        case = tp.Case(self)
        case.pooled()
        argv, marker = case.send_argv()
        transport = tc.FakeTransport(case.store, stage2=tc.chat({"pick": "03"}, cost=tp.CHEAP))
        with tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv + ["--budget-micro-usd", "1"], transport)
        self.assertEqual((status, result["stopped"]["code"], err), (8, "budget_reached", ""))
        self.assertEqual(transport.sent, [])

    def prime(self, store: str, marker: str, groups: str) -> None:
        """The dev week's class-phrase run on the loop store: the same shared pins, its own marker and group list."""
        shared = {"model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_TAG,
                  "price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE]}
        sender = store_mod.Sender(store_mod.Store(store), None, "0-dev", None, lambda: tc.CLOCK, lambda s: None)
        sender.start({"purpose": "c3-class-phrase/1", "prompt_pair_sha256": "x", "groups_sha256": groups, "r1_marker": marker, **shared})
        sender.store.close()

    def test_a_class_phrase_send_after_another_markers_run_on_the_loop_store_starts(self):
        case = tk.Case(self)
        self.prime(case.store, "d" * 64, "dev")
        status, result, _stdout, err = case.sent()
        self.assertEqual((status, err, result["stopped"]), (0, "", None))

    def test_a_class_phrase_send_under_the_same_marker_on_another_group_list_stops_before_any_call(self):
        case = tk.Case(self)
        argv, marker = case.send_argv()
        self.prime(case.store, sha(marker), "dev")
        transport = tc.FakeTransport(case.store, stage2=tc.chat(tk.PHRASE, cost=tk.CHEAP))
        with tc.registered_marker(marker):
            status, _result, _stdout, err = case.main(argv, transport)
        self.assertEqual((status, tc.error_code(err), transport.sent), (8, "pins_changed", []))

    def test_a_class_phrase_send_stops_at_its_budget(self):
        case = tk.Case(self)
        argv, marker = case.send_argv("10000", "--budget-micro-usd", "1")
        transport = tc.FakeTransport(case.store, stage2=tc.chat(tk.PHRASE, cost=tk.CHEAP))
        with tc.registered_marker(marker):
            status, result, _stdout, _err = case.main(argv, transport)
        self.assertEqual((status, result["stopped"]["code"], transport.sent), (8, "budget_reached", []))

    def test_an_r3_pick_pins_its_own_purpose_and_names_its_response(self):
        case = tp.Case(self)
        seal = tc.write_sealed(pathlib.Path(case.scenario.folder, "r3"), "r3-pick/1", {"system.txt": tp.PICK_SYSTEM.encode(), "user.txt": tp.PICK_USER.encode()}, True)
        case.pooled()
        argv, marker = case.send_argv()
        argv[argv.index(case.seal)] = seal
        transport = tc.FakeTransport(case.store, stage2=tc.chat({"pick": "03"}, cost=tp.CHEAP))
        with mock.patch.object(pick, "REGISTERED_PICK_PROMPTS", {"r3-pick/1": sha(seal)}), tc.registered_marker(marker):
            status, result, _stdout, err = case.main(argv, transport)
        store = store_mod.Store(case.store)
        purpose = store.run_events("started")[0][1]["purpose"]
        store.close()
        sent = json.loads(transport.sent[0][1]) if transport.sent else {}
        self.assertEqual((status, err, result["prompt"]), (0, "", "r3-pick/1"))
        self.assertEqual((purpose.split(":")[0], sent.get("response_format", {}).get("json_schema", {}).get("name")), ("r3-pick/1", "r3_pick_1"))


    def test_a_call_that_reaches_the_budget_exactly_is_not_stopped(self):
        self.spend(self.start("1-b2", groups_sha256="b2", r1_marker="b"), 450)
        again = self.start("2-b2", budget=600, groups_sha256="b2", r1_marker="b")
        with mock.patch.object(again, "clear_to_send", side_effect=RuntimeError("past the budget check")), self.assertRaises(RuntimeError) as past:
            again.call("stage2", "g", "key", b"{}", 150)
        again.store.close()
        self.assertEqual(str(past.exception), "past the budget check")


def record(group_id: str, links: list[str], label: str = "category", picks: list[tuple[str, str | None]] | None = None) -> dict:
    rank = {"links": links, "reported": links, "near_negative": [], "random_control": []}
    if picks is not None:
        rank["pick"] = [{"list": 0, "pick": nn, "cik": cik, "outcome": "ok"} for nn, cik in picks]
    return {"group_id": group_id, "label": label, "stage4": [], "excluded": {"issuer": [], "story_names": []}, "excluded_co_filers": [], "rank_rule": rank}


class ArmRule(unittest.TestCase):
    """8 `category` groups, each its own F-5 event: the line is ceil(8 × 10 / 40) = 2."""

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: __import__("shutil").rmtree(self.folder, ignore_errors=True))
        self.ids, self.output = tb.f5_of(self.folder, G, {})
        self.n = 8

    def write(self, name: str, data: dict) -> str:
        path = pathlib.Path(self.folder, name)
        path.write_text(json.dumps(data), encoding="utf-8")
        return str(path)

    def base(self, records: list[dict], **more) -> dict:
        others = [record(g, []) for g in G if g not in {r["group_id"] for r in records}]
        return {"schema": trial_c.SCHEMA, "stopped": None, "link": "rank", "census_at": "A", "extract_version": "v", "oracle_sha256": "o",
                "labels": {"groups_sha256": "gs"}, "f5_events": self.n, "groups": records + others, **more}

    def arm(self, name: str, links: dict[str, str], reader_arm: str | None = None, prompt: str | None = None, **pool) -> tuple[str, str]:
        """The pick file's prompt is R3's for the name R3 and R2's for any other, unless `prompt` names one."""
        header = {"pool": 10, "words": 400, "fold_ies": True, "fill_sha256": "f" * 64, **pool}
        tag = {"reader_arm": reader_arm} if reader_arm else {}
        prompt = prompt or ("r3-pick/1" if name == "R3" else "r2-pick/1")
        picks = self.write(f"{name}-pick.json", {"pool_header": header, "prompt": prompt, "model": "trial-reader", "spent_micro_usd": None, **tag})
        search = {"lead_tokens": None, "lead_weight": None, "expansion_sha256": None, "expansion_prompt": None, "fold_ies": True,
                  "fill": {"sha256": "f" * 64, "prompt": "c3-class-phrase/1"}, "pick": {"sha256": sha(picks), "prompt": prompt}}
        records = [record(g, [c], picks=[("01" if c == "2000" else "03", c)]) for g, c in links.items()]
        records += [record(g, [], picks=[("none", None)]) for g in G if g not in links]
        return self.write(f"{name}.json", self.base(records, mode="dry_run", search=search)), picks

    def rule(self, arm_links: dict[str, str], labels: dict, reference: dict[str, str] | None = None, **pool) -> tuple[int, dict | None, str]:
        send = self.write("send.json", self.base([record(g, [c]) for g, c in (reference or {"g1": "2000", "g2": "2001"}).items()], mode="send"))
        arm, picks = self.arm("R2", arm_links, **pool)
        path = tb.labels_of(self.folder, labels)
        status, stdout, err = run(["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={picks}", "--pair-labels", path,
                                   "--f5-ids", self.ids, "--f5-output", self.output])
        return status, json.loads(stdout) if stdout else None, err

    LABELS = {("g1", "2000"): "yes", ("g2", "2001"): "no", ("g3", "2003"): "yes", ("g4", "2004"): "no", ("g5", "2005"): "unsure"}

    def test_the_dev_rules_10_of_40_is_carried_to_n_by_ceiling(self):
        self.assertEqual([arms.events_line(n) for n in (40, 41, 20, 8, 1, 45, 60)], [10, 11, 5, 2, 1, 12, 15])

    def test_an_arm_with_events_at_the_scaled_line_precision_over_047_and_not_below_the_reference_passes(self):
        status, out, err = self.rule({"g1": "2000", "g3": "2003", "g4": "2004"}, self.LABELS)
        arm = out["arms"]["R2"]
        self.assertEqual((status, err, out["events_line"], out["reference"]["events"]), (0, "", 2, 1))
        self.assertEqual((arm["events"], arm["yes"], arm["pairs"], arm["verdict"], arm["report_only"]["pick_is_bm25_top_1"]), (2, 2, 3, "pass", 1))

    def test_one_event_short_of_the_line_fails(self):
        _status, out, _err = self.rule({"g1": "2000", "g2": "2001"}, self.LABELS)
        self.assertEqual((out["arms"]["R2"]["events"], out["arms"]["R2"]["verdict"]), (1, "fail"))

    def test_a_precision_under_047_fails(self):
        _status, out, _err = self.rule({"g1": "2000", "g3": "2003", "g4": "2004", "g5": "2005", "g2": "2001"}, self.LABELS)
        self.assertEqual((round(out["arms"]["R2"]["precision"], 2), out["arms"]["R2"]["verdict"]), (0.4, "fail"))

    def test_fewer_events_than_the_reference_fail(self):
        _status, out, _err = self.rule({"g1": "2000", "g3": "2003"}, self.LABELS | {("g2", "2001"): "yes", ("g6", "2006"): "yes"},
                                       reference={"g1": "2000", "g2": "2001", "g6": "2006"})
        self.assertEqual((out["reference"]["events"], out["arms"]["R2"]["events"], out["arms"]["R2"]["verdict"]), (3, 2, "fail"))

    def test_an_unlabelled_pick_or_reference_pair_fails_nothing_guessed(self):
        _status, arm_gap, _err = self.rule({"g1": "2000", "g3": "2003", "g7": "2007"}, self.LABELS)
        _status, ref_gap, _err = self.rule({"g1": "2000", "g3": "2003"}, self.LABELS, reference={"g1": "2000", "g8": "2008"})
        self.assertEqual((arm_gap["arms"]["R2"]["unlabelled"], arm_gap["arms"]["R2"]["verdict"]), (1, "fail"))
        self.assertEqual((ref_gap["reference"]["unlabelled"], ref_gap["arms"]["R2"]["verdict"]), (1, "fail"))

    def test_n_is_f5s_count_over_the_sends_category_groups_and_the_sends_own_count_is_reported_beside_it(self):
        self.n = 9
        self.ids, self.output = tb.f5_of(self.folder, G, {3: [1], 4: [2]})
        _status, out, _err = self.rule({"g1": "2000", "g3": "2003", "g4": "2004"}, self.LABELS)
        self.assertEqual((out["n_events"], out["f5_events_of_the_send"], out["events_line"], out["arms"]["R2"]["events"]), (6, 9, 2, 1))

    def test_an_arm_without_the_c3_search_or_its_pick_file_is_refused(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        refused = []
        for key in ("pick", "fill", "fold_ies"):
            arm, picks = self.arm("R2", {"g1": "2000"})
            data = json.loads(pathlib.Path(arm).read_text())
            data["search"][key] = None if key != "fold_ies" else False
            pathlib.Path(arm).write_text(json.dumps(data))
            status, _out, err = run(["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={picks}", "--pair-labels",
                                     tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
            refused.append((status, tc.error_code(err)))
        self.assertEqual(refused, [(2, "input_schema_mismatch")] * 3)

    def test_a_pick_file_other_than_the_one_the_arms_run_read_is_refused(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        arm, picks = self.arm("R2", {"g1": "2000"})
        _other_arm, other = self.arm("R3", {"g1": "2000"}, words=401)
        status, _out, err = run(["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={other}", "--pair-labels",
                                 tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
        self.assertEqual((status, tc.error_code(err), picks != other), (2, "input_schema_mismatch", True))

    def test_the_spend_under_the_marker_counts_its_runs_alone_read_only(self):
        store = os.path.join(self.folder, "loop-store")
        for run_id, marker, worst in (("1-dev", "a", 500), ("2-b2", "b", 450), ("3-b2", "b", 30)):
            sender = store_mod.Sender(store_mod.Store(store), None, run_id, None, lambda: tc.CLOCK, lambda s: None)
            sender.start({"purpose": run_id, "r1_marker": marker}, store_mod.LOOP_SHARED_PINS, store_mod.LOOP_MARKER_PINS)
            sender.store.open_attempt("k" + run_id, "stage2", "g", b"{}", worst, f"{run_id}-000001", tc.CLOCK)
            if run_id == "3-b2":
                sender.store.close_attempt(f"{run_id}-000001", "k" + run_id, store_mod.Answer(200, b"{}", None), {"outcome": "ok", "cost": 7, "model": "m", "provider": "p"}, tc.CLOCK)
            sender.store.close()
        spend = arms.marker_spend(store, "b")
        self.assertEqual((spend["spent_micro_usd"], spend["store_spent_micro_usd"], [r["run_id"] for r in spend["runs"]]), (457, 957, ["2-b2", "3-b2"]))

    def test_a_pick_file_of_another_shape_is_refused(self):
        status, _out, err = self.rule({"g1": "2000"}, self.LABELS, words=80)
        self.assertEqual((status, tc.error_code(err)), (2, "pool_mismatch"))

    def test_an_arm_excluding_other_filers_than_the_send_is_refused(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        arm, picks = self.arm("R2", {"g1": "2000"})
        data = json.loads(pathlib.Path(arm).read_text())
        data["groups"][0]["excluded_co_filers"] = ["2009"]
        pathlib.Path(arm).write_text(json.dumps(data))
        status, _out, err = run(["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={picks}", "--pair-labels",
                                 tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
        self.assertEqual((status, tc.error_code(err)), (2, "exclusions_differ"))


    def refused(self, change, send_change=None, argv_change=None) -> tuple[int, str]:
        """arm-rule on an arm, its send or its arguments changed by hand."""
        send_data = self.base([record("g1", ["2000"])], mode="send")
        if send_change:
            send_change(send_data)
        send = self.write("send.json", send_data)
        arm, picks = self.arm("R2", {"g1": "2000"})
        data = json.loads(pathlib.Path(arm).read_text())
        if change:
            change(data)
        pathlib.Path(arm).write_text(json.dumps(data))
        argv = ["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={picks}", "--pair-labels", tb.labels_of(self.folder, self.LABELS),
                "--f5-ids", self.ids, "--f5-output", self.output]
        status, _out, err = run(argv_change(argv) if argv_change else argv)
        return status, tc.error_code(err)

    def test_an_arm_on_another_census_extract_or_oracle_than_the_send_is_refused(self):
        got = [self.refused(lambda d, k=key: d.update({k: "other"})) for key in ("census_at", "extract_version", "oracle_sha256")]
        self.assertEqual(got, [(2, "input_schema_mismatch")] * 3)

    def test_an_arm_on_another_group_list_than_the_send_is_refused(self):
        self.assertEqual(self.refused(lambda d: d["labels"].update({"groups_sha256": "other"})), (2, "input_schema_mismatch"))

    def test_an_arm_whose_group_carries_another_label_than_the_sends_is_refused(self):
        self.assertEqual(self.refused(lambda d: d["groups"][-1].update({"label": "not_category"})), (2, "input_schema_mismatch"))

    def test_a_send_with_a_stage_4_request_or_a_group_without_its_rank_rule_record_is_refused(self):
        got = [self.refused(None, lambda s: s["groups"][0].update({"stage4": [{"cik": "2000"}]})), self.refused(None, lambda s: s["groups"][1].pop("rank_rule"))]
        self.assertEqual(got, [(2, "input_schema_mismatch")] * 2)

    def test_an_arm_with_a_lead_or_an_expansion_in_its_search_is_refused(self):
        got = [self.refused(lambda d, k=key: d["search"].update({k: "x"})) for key in ("lead_tokens", "expansion_sha256")]
        self.assertEqual(got, [(2, "input_schema_mismatch")] * 2)

    def test_an_arm_whose_category_group_carries_no_pick_rows_is_refused(self):
        self.assertEqual(self.refused(lambda d: d["groups"][0]["rank_rule"].pop("pick")), (2, "input_schema_mismatch"))

    def test_a_pick_file_over_a_pool_without_the_fold_or_the_fill_is_refused(self):
        got = [self.rule({"g1": "2000"}, self.LABELS, fold_ies=False)[::2], self.rule({"g1": "2000"}, self.LABELS, fill_sha256=None)[::2]]
        self.assertEqual([(status, tc.error_code(err)) for status, err in got], [(2, "pool_mismatch")] * 2)

    def test_picks_naming_another_arm_or_an_arm_named_twice_are_refused(self):
        other = self.refused(None, argv_change=lambda argv: [a.replace("R2=", "R3=") if a.endswith("-pick.json") else a for a in argv])
        twice = self.refused(None, argv_change=lambda argv: argv + ["--arm", argv[argv.index("--arm") + 1]])
        self.assertEqual([other, twice], [(2, "invalid_argument")] * 2)

    def test_the_reference_counts_the_sends_category_groups_alone(self):
        def outside(data):
            data["groups"].append(record("g9", ["2009"], label="not_category"))
        send_data = self.base([record("g1", ["2000"]), record("g9", ["2009"], label="not_category")], mode="send")
        send = self.write("send.json", send_data)
        arm, picks = self.arm("R2", {"g1": "2000"})
        data = json.loads(pathlib.Path(arm).read_text())
        outside(data)
        pathlib.Path(arm).write_text(json.dumps(data))
        status, stdout, err = run(["arm-rule", "--result", send, "--arm", f"R2={arm}", "--picks", f"R2={picks}", "--pair-labels",
                                   tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
        self.assertEqual((status, err, json.loads(stdout)["reference"]["pairs"]), (0, "", 1))

    def test_precision_counts_an_unlabelled_pick_as_a_picked_pair(self):
        _status, out, _err = self.rule({"g1": "2000", "g3": "2003", "g7": "2007"}, self.LABELS)
        self.assertEqual((out["arms"]["R2"]["yes"], out["arms"]["R2"]["pairs"], out["arms"]["R2"]["precision"]), (2, 3, 2 / 3))

    def test_a_pick_file_of_another_reader_arm_or_an_r5_file_without_its_arm_is_refused(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        got = []
        for name, reader_arm in (("R5", "R5"), ("R2", "R5"), ("R5", None), ("R6", "R5"), ("R3", None)):
            arm, picks = self.arm(name, {"g1": "2000"}, reader_arm)
            status, _out, err = run(["arm-rule", "--result", send, "--arm", f"{name}={arm}", "--picks", f"{name}={picks}", "--pair-labels",
                                     tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
            got.append((status, tc.error_code(err) if status else None))
        self.assertEqual(got, [(0, None), (2, "pick_mismatch"), (2, "pick_mismatch"), (2, "pick_mismatch"), (0, None)])

    def test_an_r2_pick_file_passed_as_r3_or_the_reverse_or_under_an_unknown_name_is_refused(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        got = []
        for name, prompt in (("R2", "r2-pick/1"), ("R3", "r2-pick/1"), ("R2", "r3-pick/1"), ("R4", "r2-pick/1")):
            arm, picks = self.arm(name, {"g1": "2000"}, prompt=prompt)
            status, _out, err = run(["arm-rule", "--result", send, "--arm", f"{name}={arm}", "--picks", f"{name}={picks}", "--pair-labels",
                                     tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
            got.append((status, tc.error_code(err) if status else None))
        self.assertEqual(got, [(0, None), (2, "pick_mismatch"), (2, "pick_mismatch"), (2, "pick_mismatch")])

    def test_r7_and_r8_pick_files_of_the_top_30_prompt_pass_under_their_names_alone(self):
        send = self.write("send.json", self.base([record("g1", ["2000"])], mode="send"))
        got = []
        for name, reader_arm, prompt, top in (("R7", "R7", "r7-pick/1", 30), ("R8", "R8", "r7-pick/1", 30), ("R7", "R8", "r7-pick/1", 30),
                                              ("R7", "R7", "r2-pick/1", 30), ("R7", "R5", "r2-pick/1", 30), ("R5", "R7", "r7-pick/1", 30),
                                              ("R7", "R7", "r7-pick/1", 10), ("R2", None, "r7-pick/1", 10)):
            arm, picks = self.arm(name, {"g1": "2000"}, reader_arm, prompt, pool=top)
            status, _out, err = run(["arm-rule", "--result", send, "--arm", f"{name}={arm}", "--picks", f"{name}={picks}", "--pair-labels",
                                     tb.labels_of(self.folder, self.LABELS), "--f5-ids", self.ids, "--f5-output", self.output])
            got.append((status, tc.error_code(err) if status else None))
        self.assertEqual(got, [(0, None), (0, None), (2, "pick_mismatch"), (2, "pick_mismatch"), (2, "pick_mismatch"), (2, "pool_mismatch"),
                               (2, "pool_mismatch"), (2, "pick_mismatch")])

    def test_the_report_counts_the_14_rules_the_dev_week_tried(self):
        _status, out, _err = self.rule({"g1": "2000"}, self.LABELS)
        self.assertEqual(out["rules_tried_on_the_dev_week"], 14)

    def test_each_arm_reports_its_pick_files_prompt_and_model(self):
        _status, out, _err = self.rule({"g1": "2000"}, self.LABELS)
        self.assertEqual((out["arms"]["R2"]["prompt"], out["arms"]["R2"]["model"]), ("r2-pick/1", "trial-reader"))


class ArmPairs(unittest.TestCase):
    """g1 of `tp.Case`: the reference links 2000; arm R2 links 2003, arm R3 links 2000 and 2005."""

    def setUp(self):
        self.case = tp.Case(self)
        status, result, err = self.case.dry()
        assert status == 0, err
        self.folder = self.case.scenario.folder
        self.send = copy.deepcopy(result) | {"mode": "send"}
        self.labels = tb.labels_of(self.folder, {(g["group_id"], c): "yes" for g in result["groups"] for c in g["rank_rule"]["links"]})

    def write(self, name: str, data: dict) -> str:
        path = pathlib.Path(self.folder, name)
        path.write_text(json.dumps(data), encoding="utf-8")
        return str(path)

    def arm(self, name: str, links: list[str], co_filers: list[str] | None = None) -> str:
        data = copy.deepcopy(self.send) | {"mode": "dry_run"}
        data["search"] = {"lead_tokens": None, "lead_weight": None, "expansion_sha256": None, "expansion_prompt": None, "fold_ies": True,
                          "fill": {"sha256": "f" * 64, "prompt": "c3-class-phrase/1"}, "pick": {"sha256": "p" * 64, "prompt": "r2-pick/1"}}
        for r in data["groups"]:
            if r["label"] == "category":
                r["rank_rule"]["links"] = links
                r["rank_rule"]["pick"] = [{"list": 0, "pick": "01", "cik": links[0] if links else None, "outcome": "ok"}]
                if co_filers is not None:
                    r["excluded_co_filers"] = co_filers
        return self.write(f"{name}.json", data)

    def render(self, *more: str, arms_: dict | None = None, send: dict | None = None) -> tuple[int, dict | None, str]:
        s = self.case.scenario
        arms_ = arms_ or {"R2": self.arm("R2", ["2003"]), "R3": self.arm("R3", ["2000", "2005"])}
        argv = ["arm-pairs", "--result", self.write("send.json", send or self.send), "--labels", self.labels, "--groups", s.groups,
                "--oracle", os.path.join(self.folder, "oracle.ndjson"), "--window", s.window, "--census", s.census,
                "--rules", self.rules(), "--template", self.template(), "--out", os.path.join(self.folder, "extra"), *more]
        for name, path in arms_.items():
            argv += ["--arm", f"{name}={path}"]
        status, stdout, err = run(argv)
        return status, json.loads(stdout) if stdout else None, err

    def rules(self) -> str:
        path = self.write("PAIR-LABELS-v5.md", {"rules": 1})
        patch = mock.patch.object(arms, "PAIR_RULES_SHA256", sha(path))
        patch.start()
        self.addCleanup(patch.stop)
        return path

    def template(self) -> str:
        path = pathlib.Path(self.folder, "template.txt")
        path.write_text("\n---\nLabel <N> pairs in <BATCH>.\n", encoding="utf-8")
        patch = mock.patch.object(arms, "PAIR_TEMPLATE_SHA256", sha(path))
        patch.start()
        self.addCleanup(patch.stop)
        return str(path)

    def test_the_arms_new_pairs_alone_are_rendered_and_each_ids_line_names_its_arms(self):
        status, out, err = self.render()
        ids = pathlib.Path(self.folder, "extra/pairs/batches/batch-01.ids").read_text().splitlines()
        rows = sorted((line.split("\t")[3], line.split("\t")[4]) for line in ids)
        prompt = pathlib.Path(self.folder, "extra/pairs/prompts/series-1/batch-01.prompt.txt").read_text()
        self.assertEqual((status, err, out["already_labelled"], out["new"], out["arms"]), (0, "", 1, 2, {"R2": {"pairs": 1, "new": 1}, "R3": {"pairs": 2, "new": 1}}))
        self.assertEqual(rows, [("2003", "R2"), ("2005", "R3")])
        self.assertIn("Label 2 pairs in " + str(pathlib.Path(self.folder, "extra/pairs/batches/batch-01.txt").resolve()), prompt)

    def test_a_pick_the_groups_record_excludes_stops_before_anything_is_written(self):
        self.send["groups"][0]["excluded_co_filers"] = ["2003"]
        status, _out, err = self.render(arms_={"R2": self.arm("R2", ["2003"], co_filers=["2003"])})
        self.assertEqual((status, tc.error_code(err), os.path.exists(os.path.join(self.folder, "extra"))), (2, "excluded_pair", False))

    def test_an_arm_on_other_exclusions_than_the_send_is_refused(self):
        status, _out, err = self.render(arms_={"R2": self.arm("R2", ["2003"], co_filers=["2009"])})
        self.assertEqual((status, tc.error_code(err)), (2, "exclusions_differ"))

    def test_a_dry_run_writes_nothing_and_a_second_render_is_refused(self):
        dry = self.render("--dry-run")
        first = self.render()
        second = self.render()
        self.assertEqual((dry[0], dry[1]["written"], first[0], second[0], tc.error_code(second[2])), (0, False, 0, 2, "output_exists"))

    def test_a_reference_that_is_not_a_completed_rank_send_is_refused(self):
        for changed in ({"mode": "dry_run"}, {"link": "stage4"}, {"stopped": {"code": "x"}}):
            status, _out, err = self.render(send=self.send | changed)
            self.assertEqual((status, tc.error_code(err)), (2, "input_schema_mismatch"), changed)

    def test_an_export_of_another_census_than_the_sends_is_refused(self):
        self.send["census_at"] = "1999-01-01T00:00:00Z"
        status, _out, err = self.render()
        self.assertEqual((status, tc.error_code(err), "census" in err), (2, "input_schema_mismatch", True))

    def test_edited_pair_rules_or_template_are_refused(self):
        got = []
        for name in ("rules", "template"):
            path = getattr(self, name)()
            pathlib.Path(path).write_text("edited\n", encoding="utf-8")
            with mock.patch.object(self, name, return_value=path):
                status, _out, err = self.render()
            got.append((status, tc.error_code(err), "registered text" in err))
        self.assertEqual(got, [(2, "input_schema_mismatch", True)] * 2)

    def test_a_send_on_another_group_list_or_oracle_than_the_files_is_refused(self):
        got = []
        for change in ({"labels": self.send["labels"] | {"groups_sha256": "0" * 64}}, {"oracle_sha256": "0" * 64}):
            self.send = self.send | change
            status, _out, err = self.render()
            got.append((status, tc.error_code(err), "not the send's" in err))
            self.setUp()
        self.assertEqual(got, [(2, "input_schema_mismatch", True)] * 2)

    def test_each_story_is_cut_to_stage_4s_byte_limit(self):
        with mock.patch.object(trial_c, "STAGE4_STORY_BYTES", 40):
            status, _out, err = self.render()
        text = pathlib.Path(self.folder, "extra/pairs/batches/batch-01.txt").read_text(encoding="utf-8")
        story = text.split("=== STORY 1 ===\n", 1)[1].split("\n=== END STORY 1 ===", 1)[0]
        self.assertEqual((status, err, len(story.encode()) <= 40, len(story) > 0), (0, "", True, True))



if __name__ == "__main__":
    unittest.main()
