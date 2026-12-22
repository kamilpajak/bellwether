"""Tests of `trial_c.py` and `trial_c_store.py` on made-up fixtures; no network, no model.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import collections
import datetime as dt
import hashlib
import http.client
import io
import json
import os
import pathlib
import shutil
import sqlite3
import tempfile
import unittest
import urllib.request
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import probe
import test_trial_a as base
import test_trial_b as tb
import trial_a
import trial_b
import trial_c
import trial_c_store as store_mod

SYSTEM = "You read one news story.\nReturn one JSON object.\n"
USER = "Story:\n<<<STORY\n{state}\nSTORY>>>\n"
QUESTIONS = {
    "schema": trial_c.QUESTIONS_SCHEMA,
    "name": "ripple-link/test",
    "questions": [
        {"id": "passage_kind", "type": "choice", "instructions": "What is the passage?", "options": [
            {"id": "business_description", "description": "A business description."},
            {"id": "other_section_text", "description": "Other text."},
            {"id": "not_readable", "description": "Not readable."}]},
        {"id": "company_in_category", "type": "choice", "instructions": "Is the company in the category?", "options": [
            {"id": "sells_it_today", "description": "Sells it."},
            {"id": "develops_not_yet_sold", "description": "Develops it."},
            {"id": "buys_or_uses_it", "description": "Buys it."},
            {"id": "mentions_only", "description": "Mentions it."},
            {"id": "not_in_category", "description": "No."}]},
        {"id": "event_concerns_business", "type": "choice", "instructions": "Does the event concern it?", "options": [
            {"id": "directly", "description": "Directly."},
            {"id": "through_its_category", "description": "Through its category."},
            {"id": "no", "description": "No."},
            {"id": "cannot_tell", "description": "Cannot tell."}]},
    ],
}
ISSUER = [1001, "Acme Widgets Inc", "ACME", "Nasdaq"]
NAMED = [1002, "Borealis Mining Corp", "BORE", "NYSE"]
HELIOS = [3200, "Helios Inc", "HLS", "NYSE"]
KEYWORDS = ["helium", "liquid helium", "cryogenics", "superconducting magnet", "industrial gases"]
CATEGORY = {"answer": "category", "categories": [{"text": "Users of liquid helium.", "keywords": KEYWORDS}]}
NO_CATEGORY = {"answer": "no_category", "categories": []}
STORY = "Acme Widgets Inc (Nasdaq: ACME) says a helium plant stopped. Borealis Mining Corp agreed. " + base.FILLER
T = base.T
# Cut v2 (architecture §12.4): Trial C reads cut v3 since the cut v3 amendment.
CUT_V2 = "d6daabfc59033d7f29f389c76d27b9b1ec57f732383fc8509d4001a6ce1f9db8"
# Printed by `filingvault sections extract` on an empty store at cut v3 (feat/cut-v3, 2026-12-12).
CUT_V3 = "9e03a3d0c4a3da6340b895b844044c2ebef10eb8cd90779753df9ba8f35fd51e"
CLOCK = dt.datetime(2026, 6, 9, 12, 10, tzinfo=dt.timezone.utc)
GROUP_BOUND_FITS = 10_000_000
HEADING = {trial_c.HEADING_FILE: trial_c.STATE_HEADINGS[1].encode()}
PANEL_SHA = hashlib.sha256(b"b2 panel").hexdigest()


def write_sealed(folder: pathlib.Path, name: str, files: dict[str, bytes], pair: bool) -> str:
    folder.mkdir(parents=True, exist_ok=True)
    lines = [f"{name} seal", "sealed_at_utc 2026-06-01T00:00:00Z"]
    for file, data in files.items():
        (folder / file).write_bytes(data)
        (folder / file).chmod(0o444)
        lines.append(f"{hashlib.sha256(data).hexdigest()}  {file}")
    if pair:
        lines.append(f"{hashlib.sha256(files['system.txt'] + files['user.txt']).hexdigest()}  system.txt+user.txt (the pair)")
    seal = folder / f"SEAL-{name.replace('/', '-')}.txt"
    seal.write_text("\n".join(lines) + "\n", encoding="utf-8")
    seal.chmod(0o444)
    return str(seal)


def sealed_prompt(folder: str, system: str = SYSTEM) -> tuple[str, dict]:
    seal = write_sealed(pathlib.Path(folder, "prompt"), "ripple-category/test", {"system.txt": system.encode(), "user.txt": USER.encode()}, True)
    return seal, {"ripple-category/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def sealed_questions(folder: str) -> tuple[str, dict]:
    seal = write_sealed(pathlib.Path(folder, "questions"), "ripple-link/test", {"ripple-link-test.json": json.dumps(QUESTIONS).encode(), **HEADING}, False)
    return seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def helium_text(n: int) -> str:
    """`helium` n times in a section of 61 words, so the BM25 rank follows n alone."""
    return " ".join(["helium"] * n + ["cryogenics"] + ["other"] * (60 - n))


def helium_filings(count: int = 50, held: str = base.EARLY) -> list[dict]:
    """CIK 2000 + i holds `helium` (50 - i) times: rank i on a helium query."""
    return [base.filing(f"h{i}", 2000 + i, helium_text(50 - i), held_at=held) for i in range(count)]


def census(folder: str, filings: list[dict], rows: list | None = None, at: str = base.END, version: str = trial_c.EXTRACT_VERSION,
           rosters: list[dict] | None = None) -> str:
    meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": at, "sets": ["production"], "options": base.OPTIONS, "extract_version": version}
    rosters = rosters or [base.roster(rows=rows or [ISSUER, NAMED, *[[2000 + i, f"Gasco{i} Holdings", f"GAS{i}", "NYSE"] for i in range(60)]])]
    lines = {"roster": len(rosters), "story": 0, "filing": len(filings)}
    return base.write_lines(folder, "census.ndjson", [meta, *rosters, *filings, {"type": "summary", "lines": lines}])


B2_LABELS = {"block": "b2", "rubric": "link-pre/7", "calibration": False}


def groups_file(folder: str, groups: dict[str, str], **meta) -> str:
    head = {"schema": trial_c.GROUPS_SCHEMA, **B2_LABELS, "panel_sha256": PANEL_SHA, "verdict": "pass", **meta}
    lines = [head, *({"group_id": g, "label": label} for g, label in groups.items())]
    return base.write_lines(folder, "groups.ndjson", lines)


def chat(content: dict | str, provider: str = trial_c.STAGE2_PROVIDER, cost: float = 0.0002, **choice) -> bytes:
    text = content if isinstance(content, str) else json.dumps(content)
    first = {"message": {"content": text}, "finish_reason": "stop", **choice}
    return json.dumps({"choices": [first], "provider": provider, "usage": {"cost": cost}}).encode()


def jev(company: str = "sells_it_today", passage: str = "business_description", concerns: str = "directly", cost: float = 0.00001) -> bytes:
    answers = {
        "passage_kind": {"probabilities": {passage: 0.9}},
        "company_in_category": {"probabilities": {company: 0.8}},
        "event_concerns_business": {"probabilities": {concerns: 0.7}},
    }
    return json.dumps({"answers": answers, "usage": {"cost": cost}}).encode()


def endpoint_row(provider: str = trial_c.STAGE2_PROVIDER, prompt="0.00000005", completion="0.00000048", tag: str = trial_c.STAGE2_TAG,
                 build: str = trial_c.STAGE2_MODEL, **pricing) -> dict:
    """One endpoint as the route list spelled it on 2026-12-17: the build after " | " in `name`."""
    return {"provider_name": provider, "tag": tag, "name": f"{provider} | {build}", "pricing": {"prompt": prompt, "completion": completion, **pricing}}


def listing(provider: str = trial_c.STAGE2_PROVIDER, prompt="0.00000005", completion="0.00000048", **data) -> bytes:
    """A route list whose one endpoint is the registered one unless changed."""
    body = {"id": store_mod.STAGE2_ROUTE, "canonical_slug": trial_c.STAGE2_MODEL, "endpoints": [endpoint_row(provider, prompt, completion)], **data}
    return json.dumps({"data": body}).encode()


# The endpoint tagged `wafer/us` of the route list read 2026-12-17T15:17:32Z (body sha256 `cd973924…07ef`,
# 34,527 B, 31 endpoints), extracted byte for byte with `data.id` and `data.name`; the other 30 endpoints dropped.
LISTED_2026_12_17 = '{"data":{"id":"deepseek/deepseek-v4.1-flash","name":"DeepSeek: DeepSeek V4.1 Flash","endpoints":[{"name":"Wafer | deepseek/deepseek-v4.1-flash-20260910","model_id":"deepseek/deepseek-v4.1-flash","model_name":"DeepSeek: DeepSeek V4.1 Flash","context_length":1048576,"pricing":{"prompt":"0.00000005","completion":"0.00000048","input_cache_read":"0.000000018","discount":0},"provider_name":"Wafer","tag":"wafer/us","service_tier":null,"quantization":"mxfp4","max_completion_tokens":943718,"max_prompt_tokens":null,"supported_parameters":["reasoning","include_reasoning","temperature","top_p","top_k","min_p","frequency_penalty","presence_penalty","repetition_penalty","stop","seed","max_tokens","logit_bias","response_format","structured_outputs","tools","tool_choice","reasoning_effort"],"supports_tool_choice":{"none":true,"auto":true,"required":true,"function":true},"status":0,"uptime_last_30m":100,"uptime_last_5m":100,"uptime_last_1d":100,"supports_implicit_caching":true,"native_tools":{},"supports_voice_cloning":false,"supports_multiple_audio_references":false,"supports_image_reference":false,"supports_diarization":false,"latency_last_30m":null,"throughput_last_30m":null}]}}'.encode()


def route() -> store_mod.Route:
    return trial_c.registered_route()


class FakeTransport:
    """Scripted answers; records each body and the store's attempt rows at the moment of sending. The
    route list is answered apart and kept out of `sent` and `statuses`."""

    def __init__(self, store_root: str | None, stage2: bytes | None = None, stage4: bytes | None = None, statuses: list[int] | None = None,
                 routes: bytes | None = None):
        self.store_root, self.sent, self.rows_at_send, self.route_reads = store_root, [], [], 0
        self.stage2, self.stage4, self.statuses = stage2 or chat(CATEGORY), stage4 or jev(), list(statuses or [])
        self.routes = routes or listing()

    def send(self, endpoint: str, body: bytes) -> store_mod.Answer:
        if endpoint == store_mod.ROUTE_LIST_ENDPOINT:
            self.route_reads += 1
            return store_mod.Answer(200, self.routes, None)
        self.sent.append((endpoint, body))
        if self.store_root:
            db = sqlite3.connect(pathlib.Path(self.store_root, store_mod.DATABASE))
            self.rows_at_send.append(db.execute("SELECT event FROM attempt_events ORDER BY rowid DESC LIMIT 1").fetchone())
            db.close()
        status = self.statuses.pop(0) if self.statuses else 200
        if endpoint == store_mod.STAGE2_ENDPOINT:
            return store_mod.Answer(status, self.stage2, None)
        return store_mod.Answer(status, self.stage4(body) if callable(self.stage4) else self.stage4, None)


class Scenario:
    """One window, one census and sealed files in a temporary folder."""

    def __init__(self, case: unittest.TestCase, stories: list[dict] | None = None, filings: list[dict] | None = None, groups: dict | None = None):
        self.folder = tempfile.mkdtemp()
        case.addCleanup(lambda: shutil.rmtree(self.folder, ignore_errors=True))
        stories = stories or [base.story("g1", 1, STORY, major=0.5)]
        self.window = base.window_file(self.folder, stories)
        self.census = census(self.folder, filings or helium_filings())
        self.groups = groups_file(self.folder, groups or {stories[0]["story_id"]: "category"})
        self.prompt, prompts = sealed_prompt(self.folder)
        self.questions, questions = sealed_questions(self.folder)
        for target, value in (("REGISTERED_PROMPTS", prompts), ("REGISTERED_QUESTIONS", questions)):
            patch = mock.patch.object(trial_c, target, value)
            patch.start()
            case.addCleanup(patch.stop)
        self.store = os.path.join(self.folder, "store")
        self.out = os.path.join(self.folder, "result.json")
        self.f5_events: str | None = "25"
        self.panel_result: str | None = None

    def argv(self, *more: str) -> list[str]:
        events = ["--f5-events", self.f5_events] if self.f5_events is not None else []
        result = ["--panel-result", self.panel_result] if self.panel_result and "--panel-result" not in more else []
        oracle = ["--oracle", self.write_oracle()] if "--oracle" not in more else []
        return ["--window", self.window, "--census", self.census, "--groups", self.groups, "--prompt-seal", self.prompt,
                "--question-seal", self.questions, "--out", self.out, *events, *result, *oracle, *more]

    def write_oracle(self) -> str:
        """An oracle file naming the current group list's `category` groups, as `groups` writes one."""
        lines = [json.loads(line) for line in pathlib.Path(self.groups).read_text(encoding="utf-8").splitlines()[1:]]
        return base.write_lines(self.folder, "oracle.ndjson", [{"group_id": line["group_id"], "phrase": "helium"} for line in lines if line.get("label") == "category"])

    def replay(self, answers: dict[tuple[str, int], dict]) -> str:
        lines = [{"group_id": g, "draw": d, "content": json.dumps(a)} for (g, d), a in answers.items()]
        return base.write_lines(self.folder, "replay.ndjson", lines)

    def marker(self, decision: dict | None = None, result: dict | None = None, **changed) -> str:
        """The pass marker naming its panel result (`self.panel_result`): R-1 pass, F-1 report."""
        marker = {"schema": store_mod.R1_MARKER_SCHEMA, **store_mod.R1_MARKER_NEEDS, "panel_sha256": PANEL_SHA, **changed}
        passed = {"verdict": "pass", "r1": "pass", "g2_killed": True, "next": "r1_marker", **(decision or {})}
        self.panel_result = panel_result(self, marker, passed, **(result or {}))
        marker = {"panel_result_sha256": digest_of(self.folder, "panel-result.json"), **marker}
        path = pathlib.Path(self.folder, "r1-pass.json")
        path.write_text(json.dumps(marker, sort_keys=True), encoding="utf-8")
        return str(path)

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, str]:
        made = []

        def factory(authority, env):
            made.append(authority)
            return transport or FakeTransport(self.store)

        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(argv, env=lambda name: None, clock=lambda: CLOCK, sleep=lambda s: None, transport_factory=factory)
        result = json.loads(pathlib.Path(self.out).read_text()) if os.path.isfile(self.out) else None
        self.factory_calls, self.stdout = made, out.getvalue()
        return status, result, err.getvalue()


def registered_marker(path: str):
    return mock.patch.object(store_mod, "R1_MARKER_SHA256", hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest())


class PromptSeal(unittest.TestCase):

    def test_the_registry_holds_ripple_category_3s_seal_alone_as_the_registration_records_it(self):
        self.assertEqual(trial_c.REGISTERED_PROMPTS, {"ripple-category/3": "537333ee5e804c8d3a64eb0eb31e3d37c6ac0dcb75b5c2f6249b04776d92bd73"})

    def test_the_registry_holds_ripple_link_5s_seal_of_2026_12_17_alone_owner_answer_88_2(self):
        self.assertEqual(trial_c.REGISTERED_QUESTIONS, {"ripple-link/5": "8936860d023505bf7ca4f97e77a7dacaa360260dc36bd32e7a346827c3ea37e8"})

    def test_another_seal_named_ripple_link_5_is_refused_and_ripple_link_4_is_unregistered(self):
        with tempfile.TemporaryDirectory() as folder:
            seals = {}
            for name in ("ripple-link/5", "ripple-link/4"):
                seals[name] = write_sealed(pathlib.Path(folder, name.replace("/", "-")), name, {"q.json": json.dumps({**QUESTIONS, "name": name}).encode(), **HEADING}, False)
            refusals = []
            for name, seal in seals.items():
                with self.assertRaises(probe.Refused) as refused:
                    trial_c.load_questions(seal)
                refusals.append((refused.exception.code, "the seal of ripple-link/5" in str(refused.exception)))
        self.assertEqual(refusals, [("questions_mismatch", True), ("questions_unregistered", False)])

    def test_a_question_seal_naming_another_heading_or_none_is_refused(self):
        codes = []
        with tempfile.TemporaryDirectory() as folder:
            for sub, heading in (("other", {trial_c.HEADING_FILE: b"\n\nPassage:\n"}), ("none", {})):
                seal = write_sealed(pathlib.Path(folder, sub), "ripple-link/test", {"q.json": json.dumps(QUESTIONS).encode(), **heading}, False)
                with self.assertRaises(probe.Refused) as refused:
                    trial_c.load_questions(seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()})
                codes.append(refused.exception.code)
        self.assertEqual(codes, ["questions_mismatch", "questions_mismatch"])

    def test_a_question_document_named_other_than_its_seal_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal = write_sealed(pathlib.Path(folder), "ripple-link/test", {"q.json": json.dumps({**QUESTIONS, "name": "ripple-link/other"}).encode(), **HEADING}, False)
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_questions(seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()})
        self.assertEqual(refused.exception.code, "questions_mismatch")

    def test_a_registered_name_with_no_recorded_seal_is_unsealed(self):
        with tempfile.TemporaryDirectory() as folder:
            seal = write_sealed(pathlib.Path(folder), "ripple-link/test", {"q.json": json.dumps(QUESTIONS).encode()}, False)
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_questions(seal, {"ripple-link/test": None})
        self.assertEqual(refused.exception.code, "questions_unsealed")

    def test_a_registered_seal_over_unchanged_read_only_files_loads(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_prompt(folder)
            prompt = trial_c.load_prompt(seal, registry)
        self.assertEqual((prompt["system"], prompt["user"]), (SYSTEM, USER))

    def test_a_prompt_file_changed_after_sealing_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_prompt(folder)
            system = pathlib.Path(folder, "prompt", "system.txt")
            system.chmod(0o644)
            system.write_text(SYSTEM + "Answer category.\n", encoding="utf-8")
            system.chmod(0o444)
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_prompt(seal, registry)
        self.assertEqual(refused.exception.code, "prompt_mismatch")

    def test_a_byte_moved_between_the_two_files_keeps_the_pair_hash_and_is_still_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_prompt(folder)
            system, user = pathlib.Path(folder, "prompt", "system.txt"), pathlib.Path(folder, "prompt", "user.txt")
            for path, data in ((system, SYSTEM[:-1].encode()), (user, ("\n" + USER).encode())):
                path.chmod(0o644)
                path.write_bytes(data)
                path.chmod(0o444)
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_prompt(seal, registry)
        self.assertEqual(refused.exception.code, "prompt_mismatch")

    def test_a_registered_seal_whose_pair_line_is_not_its_files_concatenated_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, _registry = sealed_prompt(folder)
            path = pathlib.Path(seal)
            lines = path.read_text(encoding="utf-8").splitlines()
            lines = [line if not line.endswith("(the pair)") else "0" * 64 + "  system.txt+user.txt (the pair)" for line in lines]
            path.chmod(0o644)
            path.write_text("\n".join(lines) + "\n", encoding="utf-8")
            registry = {"ripple-category/test": hashlib.sha256(path.read_bytes()).hexdigest()}
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_prompt(seal, registry)
        self.assertEqual(refused.exception.code, "prompt_mismatch")

    def test_a_seal_whose_own_sha256_is_not_the_registered_one_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_prompt(folder)
            other = {name: "0" * 64 for name in registry}
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_prompt(seal, other)
        self.assertEqual(refused.exception.code, "prompt_mismatch")

    def test_an_unregistered_prompt_name_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, _registry = sealed_prompt(folder)
            with self.assertRaises(probe.Refused) as refused:
                trial_c.load_prompt(seal, {"ripple-category/2": "0" * 64})
        self.assertEqual(refused.exception.code, "prompt_unregistered")

    def test_a_writable_prompt_file_or_a_missing_seal_is_unsealed(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_prompt(folder)
            pathlib.Path(folder, "prompt", "user.txt").chmod(0o644)
            with self.assertRaises(probe.Refused) as writable:
                trial_c.load_prompt(seal, registry)
            with self.assertRaises(probe.Refused) as missing:
                trial_c.load_prompt(os.path.join(folder, "absent.txt"), registry)
        self.assertEqual((writable.exception.code, missing.exception.code), ("prompt_unsealed", "prompt_unsealed"))

    def test_a_question_seal_naming_its_document_in_a_folder_below_it_loads(self):
        with tempfile.TemporaryDirectory() as folder:
            write_sealed(pathlib.Path(folder, "stage4"), "ripple-link/test", {"q.json": json.dumps(QUESTIONS).encode()}, False)
            write_sealed(pathlib.Path(folder), "heading", HEADING, False)
            data = pathlib.Path(folder, "stage4", "q.json").read_bytes()
            seal = pathlib.Path(folder, "SEAL-loader.txt")
            lines = [f"{hashlib.sha256(data).hexdigest()}  stage4/q.json", f"{hashlib.sha256(HEADING[trial_c.HEADING_FILE]).hexdigest()}  {trial_c.HEADING_FILE}"]
            seal.write_text("ripple-link/test seal\nsealed_at_utc 2026-06-01T00:00:00Z\n" + "\n".join(lines) + "\n", encoding="utf-8")
            doc = trial_c.load_questions(str(seal), {"ripple-link/test": hashlib.sha256(seal.read_bytes()).hexdigest()})
        self.assertEqual(doc["name"], "ripple-link/test")

    def test_a_seal_over_a_whole_folder_reads_the_one_json_beside_it_and_not_the_desk_files_below(self):
        desk = json.dumps({"pairs": []}).encode()
        files = {"q.json": json.dumps(QUESTIONS).encode(), "notes.md": b"labels", "desk/pairs.json": desk, "desk-a29/pairs.json": desk, **HEADING}
        codes = []
        with tempfile.TemporaryDirectory() as folder:
            for sub, more in (("one", {}), ("two", {"other.json": json.dumps(QUESTIONS).encode()})):
                for below in ("desk", "desk-a29"):
                    pathlib.Path(folder, sub, below).mkdir(parents=True)
                seal = write_sealed(pathlib.Path(folder, sub), "ripple-link/test", {**files, **more}, False)
                try:
                    codes.append(trial_c.load_questions(seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()})["name"])
                except probe.Refused as refused:
                    codes.append(refused.code)
        self.assertEqual(codes, ["ripple-link/test", "questions_mismatch"])

    def test_the_question_document_is_sealed_and_encoded_as_modelgate_encodes_it(self):
        with tempfile.TemporaryDirectory() as folder:
            seal, registry = sealed_questions(folder)
            doc = trial_c.load_questions(seal, registry)
            with self.assertRaises(probe.Refused) as unregistered:
                trial_c.load_questions(seal, {})
        self.assertEqual(json.loads(doc["wire"])["passage_kind"]["criteria"]["not_readable"], "Not readable.")
        short = json.loads(json.dumps(QUESTIONS))
        short["questions"][1]["options"] = short["questions"][1]["options"][1:]
        with tempfile.TemporaryDirectory() as folder:
            seal = write_sealed(pathlib.Path(folder), "ripple-link/test", {"q.json": json.dumps(short).encode(), **HEADING}, False)
            with self.assertRaises(probe.Refused) as lacking:
                trial_c.load_questions(seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()})
        self.assertEqual(lacking.exception.code, "questions_mismatch")
        self.assertEqual(unregistered.exception.code, "questions_unregistered")
        committed = pathlib.Path(__file__).resolve().parents[2] / "services/modelgate/questions/ripple-shadow-3.json"
        wire = trial_c.encode_questions(json.loads(committed.read_text(encoding="utf-8"))["questions"])
        self.assertEqual(len(wire.encode()), 22_573)

    def test_the_question_wire_bytes_equal_modelgates_committed_vectors(self):
        modelgate = pathlib.Path(__file__).resolve().parents[2] / "services/modelgate"
        # Asserted by `the_wire_bytes_of_two_committed_documents_are_the_committed_vectors` in question.rs.
        vectors = {"tests/fixtures/wire-vector.questions.json": "8c9e2b37aa1cbf8db2d19769febc962148724b4ad35ffc8dbd03bb1f7be5e554",
                   "questions/ripple-shadow-3.json": "45d500b6b21f0386311c36b4026fb0511510a59b8b6ffdcc5c1ce35988739608"}
        found = {}
        for name in vectors:
            questions = json.loads((modelgate / name).read_text(encoding="utf-8"))["questions"]
            found[name] = hashlib.sha256(trial_c.encode_questions(questions).encode()).hexdigest()
        self.assertEqual(found, vectors)


class Stage2Request(unittest.TestCase):
    def prompt(self) -> dict:
        return {"name": "ripple-category/3", "system": SYSTEM, "user": USER}

    def test_the_body_pins_one_provider_and_disables_reasoning_with_no_tool(self):
        body = json.loads(trial_c.stage2_body(self.prompt(), "A story.", "one-host"))
        self.assertEqual((body["model"], body["temperature"], body["max_tokens"]), (trial_c.STAGE2_MODEL, 0.7, 1000))
        self.assertEqual(body["reasoning"], {"enabled": False})
        self.assertEqual(body["provider"], {"order": ["one-host"], "allow_fallbacks": False, "require_parameters": True,
                                            "max_price": {"prompt": 0.05, "completion": 0.48}})
        self.assertFalse({"tools", "plugins", "web_search_options"} & set(body))
        self.assertEqual(body["messages"][1]["content"], USER.replace("{state}", "A story."))
        self.assertEqual(body["usage"], {"include": True})

    def test_the_sealed_system_text_and_the_state_reach_the_messages_unchanged_as_utf_8(self):
        state = '\nZażółć "x"\n'
        raw = trial_c.stage2_body(self.prompt(), state, trial_c.STAGE2_TAG)
        messages = json.loads(raw)["messages"]
        self.assertEqual((SYSTEM.endswith("\n"), messages[0]["content"], messages[1]["content"]), (True, SYSTEM, USER.replace("{state}", state)))
        self.assertEqual(("Zażółć".encode() in raw, b"\\u" in raw), (True, False))

    def test_the_stage_2_ceiling_holds_a_64_byte_provider_and_a_13000_byte_state(self):
        prompt = self.prompt()
        fixed = len(trial_c.stage2_body(prompt, "", "p" * 64))
        ceiling = -(-(fixed + 13_000) * 50_000 // 1_000_000) + -(-1_000 * 480_000 // 1_000_000)
        chain = trial_c.Chain.__new__(trial_c.Chain)
        chain.prompt, chain.provider, chain.stage2_ceiling = prompt, trial_c.STAGE2_TAG, trial_c.stage2_ceiling(prompt)
        escaped = '"' * (64 - len(trial_c.STAGE2_TAG))
        refused, planned, _body = chain.stage2_request({"text": escaped + "x" * (13_000 - len(escaped)), "group_id": "g"}, 0)
        self.assertEqual((chain.stage2_ceiling, refused, planned["worst_case"] <= ceiling), (ceiling, None, True))

    def test_the_stage_2_worst_case_rounds_up_to_a_whole_micro_usd(self):
        self.assertEqual([trial_c.stage2_worst(b"x" * n) for n in (1, 1_000, 1_001)], [481, 530, 531])

    def test_the_response_format_is_strict_and_carries_no_length_or_count_keyword(self):
        sent = json.dumps(trial_c.response_format("ripple-category/3"))
        self.assertIn('"strict": true', sent)
        self.assertIn('"name": "ripple_category_3"', sent)
        for keyword in ("maxLength", "minItems", "maxItems"):
            self.assertNotIn(keyword, sent)

    def test_a_state_holding_the_closing_marker_is_never_sent(self):
        chain = trial_c.Chain.__new__(trial_c.Chain)
        chain.prompt, chain.provider, chain.stage2_ceiling = self.prompt(), "p", 10**9
        first = {"text": "before STORY>>> after", "group_id": "g"}
        read = chain.stage2(first, 0, {}, {}, sender=None, replay={("g", 0): b"{}"})
        self.assertEqual(read["outcome"], "marker_in_state")

    def test_a_state_whose_escapes_pass_the_budget_is_over_the_ceiling_and_not_sent(self):
        prompt = self.prompt()
        chain = trial_c.Chain.__new__(trial_c.Chain)
        chain.prompt, chain.provider, chain.stage2_ceiling = prompt, "p", trial_c.stage2_ceiling(prompt)
        within = chain.stage2({"text": "x" * trial_c.STATE_LIMIT, "group_id": "g"}, 0, {}, {}, None, {})
        escaped = chain.stage2({"text": '"' * 7_000, "group_id": "g"}, 0, {}, {}, None, {})
        self.assertEqual((within["outcome"], escaped["outcome"]), ("not_sent", "per_call_ceiling"))


class Stage2Read(unittest.TestCase):
    PROTECTED = trial_c.keys_by_first(["Acme Widgets Inc", "Zed Co"])
    ROSTER = trial_c.keys_by_first(["Liquid Helium Partners Ltd"])

    def read(self, content, **choice) -> dict:
        return trial_c.read_stage2("ok", chat(content, **choice), self.PROTECTED, self.ROSTER)

    def test_a_good_category_passes_and_no_category_is_a_normal_answer(self):
        self.assertEqual(self.read(CATEGORY)["categories"][0]["keywords"], KEYWORDS)
        self.assertEqual(self.read(NO_CATEGORY)["outcome"], "ok")

    def test_refusal_length_and_unparseable_content_are_named_and_not_retried(self):
        self.assertEqual(self.read(CATEGORY, finish_reason="content_filter")["outcome"], "refused")
        self.assertEqual(trial_c.read_stage2("ok", json.dumps({"choices": [{"message": {"refusal": "no", "content": ""}}]}).encode(), {}, {})["outcome"], "refused")
        self.assertEqual(self.read(CATEGORY, finish_reason="length")["outcome"], "unparseable")
        self.assertEqual(self.read("not json")["outcome"], "unparseable")
        self.assertEqual(trial_c.read_stage2("failed", b"", {}, {})["outcome"], "failed")

    def test_each_schema_rule_is_a_violation(self):
        three = {"answer": "category", "categories": CATEGORY["categories"] * 3}
        cases = [
            {"answer": "category", "categories": []},
            {"answer": "no_category", "categories": CATEGORY["categories"]},
            three,
            {**NO_CATEGORY, "event": "x"},
            {"answer": "category", "categories": [{"text": "x" * 301, "keywords": KEYWORDS}]},
            {"answer": "category", "categories": [{"text": "Users.", "keywords": KEYWORDS[:4] + ["HELIUM"]}]},
            {"answer": "category", "categories": [{"text": "Users.", "keywords": [*KEYWORDS, "one two three four five"]}]},
            {"answer": "category", "categories": [{"text": "Users in 東京.", "keywords": KEYWORDS}]},
        ]
        self.assertEqual([self.read(case)["outcome"] for case in cases], ["schema_violation"] * len(cases))

    def test_a_place_with_diacritics_is_folded_to_ascii_and_kept(self):
        answer = {"answer": "category", "categories": [{"text": "Users of helium in Québec.", "keywords": [*KEYWORDS, "Québec"]}]}
        category = self.read(answer)["categories"][0]
        self.assertEqual((category["text"], category["keywords"][-1]), ("Users of helium in Quebec.", "Quebec"))

    def test_a_named_company_removes_its_keyword_then_a_thin_category_then_the_draw(self):
        named_keyword = {"answer": "category", "categories": [{"text": "Users.", "keywords": [*KEYWORDS, "Acme Widgets"]}]}
        named_text = {"answer": "category", "categories": [{"text": "Users of Acme Widgets kit.", "keywords": KEYWORDS}]}
        thin = {"answer": "category", "categories": [{"text": "Users.", "keywords": [*KEYWORDS[:4], "acme widgets service"]}]}
        kept = self.read(named_keyword)
        self.assertEqual((kept["outcome"], kept["removed_keywords"]), ("ok", ["Acme Widgets"]))
        self.assertEqual(self.read(named_text)["outcome"], "names_a_company")
        self.assertEqual(self.read(thin)["outcome"], "names_a_company")

    def test_a_one_word_name_under_4_characters_protects_nothing(self):
        answer = {"answer": "category", "categories": [{"text": "Users of zed gauges.", "keywords": KEYWORDS}]}
        self.assertEqual(self.read(answer)["outcome"], "ok")

    def test_a_roster_name_is_flagged_and_sign_words_counted_and_the_draw_kept(self):
        answer = {"answer": "category", "categories": [{"text": "Users of liquid helium partners kit; costs rise.", "keywords": [*KEYWORDS, "losses"]}]}
        category = self.read(answer)["categories"][0]
        self.assertEqual((category["roster_name_hits"], category["sign_words"]), (["liquid helium partners"], 2))


class Stage3(unittest.TestCase):
    def chain_for(self, filings: list[dict], named: bool = False, rows: list | None = None) -> trial_c.Chain:
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        register = trial_c.read_register(census(folder, filings, rows))
        prompt = {"name": "ripple-category/3", "system": SYSTEM, "user": USER}
        return trial_c.Chain(register, prompt, None, "p", named)

    def group(self, chain: trial_c.Chain, text: str = STORY, answer: dict = CATEGORY) -> dict:
        first = {"group_id": "g1", "t": probe.micros(T), "observed_at": T, "text": text}
        replay = {("g1", draw): chat(answer) for draw in range(trial_c.STAGE2_DRAWS)}
        return chain.group(first, "category", None, replay, {})

    def test_a_section_held_after_t_is_not_searched_though_visible(self):
        late = probe.stamp(probe.micros(T) + 1)
        filings = [*helium_filings(12), base.filing("late", 3000, helium_text(60), held_at=late)]
        record = self.group(self.chain_for(filings))
        arm = record["draws"][0]["categories"][0]
        self.assertNotIn("3000", arm["top10"])
        self.assertEqual(record["corpus_held"], 12)

    def test_the_query_is_the_keywords_only_and_never_the_category_text(self):
        filings = [*helium_filings(3), base.filing("text-only", 3001, "users of the kit " * 20 + base.FILLER)]
        answer = {"answer": "category", "categories": [{"text": "Users of the kit.", "keywords": KEYWORDS}]}
        category = self.group(self.chain_for(filings), answer=answer)["draws"][0]["categories"][0]
        self.assertNotIn("3001", category["top10"])
        self.assertEqual(category["tokens"], sorted(probe.tokens_of(" ".join(KEYWORDS))))

    def test_the_tagged_issuer_never_enters_a_new_link_arm_and_a_bare_one_run_name_only_when_a3_passes(self):
        rows = [ISSUER, NAMED, HELIOS]
        text = "Acme Widgets Inc (Nasdaq: ACME) says a helium plant stopped. Helios agreed. " + base.FILLER
        filings = [base.filing("issuer", 1001, helium_text(60)), base.filing("named", 3200, helium_text(59)), *helium_filings(12)]
        open_ = self.group(self.chain_for(filings, rows=rows), text=text)["draws"][0]["categories"][0]
        closed = self.group(self.chain_for(filings, named=True, rows=rows), text=text)["draws"][0]["categories"][0]
        self.assertEqual(open_["top10"][:2], ["1001", "3200"])
        self.assertEqual((open_["category"][0], closed["category"][0]), ("3200", "2000"))
        self.assertNotIn("1001", open_["category"] + open_["near_negative"] + open_["random_control"])

    def test_a_company_the_story_names_in_full_is_in_no_arm_without_the_a3_flag_and_is_recorded(self):
        chain = self.chain_for([base.filing("named", 1002, helium_text(59)), *helium_filings(50)])
        first = {"group_id": "g1", "t": probe.micros(T), "observed_at": T, "text": STORY}
        replay = {("g1", draw): chat(CATEGORY) for draw in range(trial_c.STAGE2_DRAWS)}
        record = chain.group(first, "category", None, replay, {"g1": "helium"})
        category = record["draws"][0]["categories"][0]
        arms = category["category"] + category["near_negative"] + category["random_control"] + record["story_text"] + record["oracle"]
        found = (record["excluded"]["story_names"], record["excluded"]["named_in_story"], "1002" in arms, category["top10"][0])
        self.assertEqual(found, (["1002"], [], False, "1002"))

    def test_a_name_of_two_runs_counts_bare_and_one_run_only_with_a_corporate_form_after_it(self):
        filings = [base.filing("helios", 3200, helium_text(59)), *helium_filings(12)]
        texts = {"bare": "A helium plant stopped; helios rose. ", "formal": "A helium plant stopped, said Helios, Inc. today. ", "other_form": "Helios Group said so. ",
                 "two_runs_bare": "BOREALIS MINING agreed. "}
        found = {name: self.group(self.chain_for(filings, rows=[ISSUER, NAMED, HELIOS]), text=text + base.FILLER)["excluded"]["story_names"] for name, text in texts.items()}
        self.assertEqual(found, {"bare": [], "formal": ["3200"], "other_form": [], "two_runs_bare": ["1002"]})

    def test_a_one_run_name_counts_with_legal_words_before_its_form_and_a_name_counts_as_written_with_of(self):
        rows = [ISSUER, [3300, "Booking Holdings Inc.", "BKNG", "Nasdaq"], [3400, "Bank of America Corp", "BAC", "NYSE"],
                [3500, "Alibaba Group Holding Limited", "BABA", "NYSE"], [3600, "Boeing Co", "BA", "NYSE"]]
        filings = [base.filing("helios", 3200, helium_text(59)), *helium_filings(12)]
        texts = {"holdings_inc": "Booking Holdings Inc. reported. ", "group_holding_limited": "Alibaba Group Holding Limited said. ",
                 "of_with_form": "Bank of America Corp. raised. ", "of_bare": "Bank of America said. ", "holdings_bare": "Booking Holdings said. ",
                 "co_alone": "Boeing Co. said. "}
        found = {name: self.group(self.chain_for(filings, rows=rows), text=text + base.FILLER)["excluded"]["story_names"] for name, text in texts.items()}
        expected = {"holdings_inc": ["3300"], "group_holding_limited": ["3500"], "of_with_form": ["3400"], "of_bare": ["3400"], "holdings_bare": [], "co_alone": []}
        self.assertEqual(found, expected)

    def test_a_name_with_no_corporate_form_after_it_excludes_only_when_its_words_are_written_with_capital_initials(self):
        rows = [ISSUER, [3700, "Critical Metals Corp", "CRML", "Nasdaq"], [3400, "Bank of America Corp", "BAC", "NYSE"]]
        filings = [base.filing("helios", 3200, helium_text(59)), *helium_filings(12)]
        texts = {"phrase": "Prices of critical metals rose. ", "capitals": "Critical Metals said so. ", "upper": "CRITICAL METALS said so. ",
                 "phrase_then_form": "Shares of critical metals corp. rose. ", "one_word_lower": "Critical metals rose. ",
                 "legal_word_lower": "Bank of America said. ", "lower_with_of": "The bank of america branch closed. "}
        found = {name: self.group(self.chain_for(filings, rows=rows), text=text + base.FILLER)["excluded"]["story_names"] for name, text in texts.items()}
        expected = {"phrase": [], "capitals": ["3700"], "upper": ["3700"], "phrase_then_form": ["3700"], "one_word_lower": [],
                    "legal_word_lower": ["3400"], "lower_with_of": []}
        self.assertEqual(found, expected)

    def test_a_word_written_with_a_capital_initial_counts_for_every_run_inside_it_and_a_lower_case_brand_stays_out(self):
        rows = [ISSUER, [3700, "Critical Metals Corp", "CRML", "Nasdaq"], [3710, "Macy's, Inc.", "M", "NYSE"],
                [3720, "Dave & Buster's Entertainment, Inc.", "PLAY", "Nasdaq"], [3730, "Amazon.com, Inc.", "AMZN", "Nasdaq"],
                [3740, "monday.com Ltd.", "MNDY", "Nasdaq"], [3750, "3D Systems Corp", "DDD", "NYSE"], [3760, "Glencore plc/ADR", "GLNCY", "OTC"], [3770, "1stdibs.com, Inc.", "DIBS", "Nasdaq"]]
        filings = [base.filing("helios", 3200, helium_text(59)), *helium_filings(12)]
        texts = {"possessive": "Analysts said Macy's reported results. ", "possessive_lower": "Analysts said macy's reported results. ",
                 "ampersand": "Dave & Buster's Entertainment reported. ", "dot_com": "Amazon.com reported. ", "lower_case_brand": "monday.com reported. ",
                 "digit_first": "3D Systems reported. ", "digit_first_dot_com": "1stdibs.com reported. ", "longer_lower_case_before": "İstanbul: Critical Metals said so. ",
                 "parenthesised_phrase": "Prices (critical metals) rose. ", "quoted_name": "\"Critical Metals\" said so. ", "capital_after_a_lower_case_start": "Glencore plc/ADR rose. "}
        found = {name: self.group(self.chain_for(filings, rows=rows), text=text + base.FILLER)["excluded"]["story_names"] for name, text in texts.items()}
        expected = {"possessive": ["3710"], "possessive_lower": [], "ampersand": ["3720"], "dot_com": ["3730"], "lower_case_brand": [],
                    "digit_first": ["3750"], "digit_first_dot_com": ["3770"], "longer_lower_case_before": ["3700"], "parenthesised_phrase": [], "quoted_name": ["3700"],
                    "capital_after_a_lower_case_start": ["3760"]}
        self.assertEqual(found, expected)

    def test_a_category_naming_a_company_the_story_names_is_read_as_before_and_only_the_ranking_drops_it(self):
        answer = {"answer": "category", "categories": [{"text": "Users of liquid helium.", "keywords": [*KEYWORDS, "borealis mining"]}]}
        read = self.group(self.chain_for([base.filing("named", 1002, helium_text(59)), *helium_filings(12)]), answer=answer)["draws"][0]
        found = (read["outcome"], read["removed_keywords"], read["categories"][0]["roster_name_hits"], "1002" in read["categories"][0]["category"])
        self.assertEqual(found, ("ok", [], ["borealis mining"], False))

    def test_the_run_path_reads_the_roster_held_at_t_not_one_observed_after_it(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        gas = [[2000 + i, f"Gasco{i} Holdings", f"GAS{i}", "NYSE"] for i in range(60)]
        at_t = base.roster(at=base.EARLY, rows=[ISSUER, NAMED, *gas])
        after_t = base.roster(at=base.LATER, rows=[[2005, *ISSUER[1:]], NAMED, *[row for row in gas if row[0] != 2005]])
        register = trial_c.read_register(census(folder, helium_filings(20), rosters=[at_t, after_t]))
        record = self.group(trial_c.Chain(register, {"name": "ripple-category/3", "system": SYSTEM, "user": USER}, None, "p", False))
        self.assertEqual((record["excluded"]["is_issuer"], "2005" in record["draws"][0]["categories"][0]["category"]), (["1001"], True))

    def test_a_tag_of_an_exchange_outside_the_roster_leaves_a_listing_of_its_ticker_eligible(self):
        text = "A helium plant stopped, says the operator (LSE: GAS3). " + base.FILLER
        record = self.group(self.chain_for(helium_filings(12)), text=text)
        self.assertEqual((record["excluded"]["possible_issuer"], "2003" in record["draws"][0]["categories"][0]["category"]), ([], True))

    def test_near_negatives_are_ranks_41_to_45_and_the_control_lies_outside_the_top_45(self):
        category = self.group(self.chain_for(helium_filings(50) + [base.filing("cold", 4000, "steel " * 10)]))["draws"][0]["categories"][0]
        self.assertEqual(category["near_negative"], [str(2000 + i) for i in range(40, 45)])
        self.assertNotIn(category["random_control"][0], [str(2000 + i) for i in range(45)])

    def test_the_random_control_is_the_lowest_link_control_1_digest_per_draw_and_category(self):
        cold = [base.filing(f"cold{n}", 4000 + n, "steel beams " * 10) for n in range(10)]
        two = {"answer": "category", "categories": [CATEGORY["categories"][0], {"text": "Makers of cryostats.", "keywords": KEYWORDS}]}
        record = self.group(self.chain_for([*helium_filings(50), *cold]), answer=two)
        pool = [str(c) for c in range(2045, 2050)] + [str(c) for c in range(4000, 4010)]
        found, expected = {}, {}
        for draw in range(trial_c.STAGE2_DRAWS):
            for n, category in enumerate(record["draws"][draw]["categories"]):
                found[(draw, n)] = category["random_control"]
                expected[(draw, n)] = [min(pool, key=lambda cik: hashlib.sha256(("link-control/1:" + f"g1:{draw}:{n}:" + cik).encode()).hexdigest())]
        self.assertEqual(len(found), 4)
        self.assertEqual(found, expected)

    def test_register_has_term_needs_every_token_of_one_keyword_in_one_section(self):
        chain = self.chain_for([base.filing("a", 5000, "liquid nitrogen"), base.filing("b", 5001, "helium gas")])
        chain.corpus.advance(probe.micros(T))
        self.assertFalse(trial_c.has_term(chain.corpus, ["liquid helium"]))
        self.assertTrue(trial_c.has_term(chain.corpus, ["liquid nitrogen", "argon"]))


class Stage4(unittest.TestCase):

    def test_the_body_is_model_state_and_questions_and_the_heading_is_the_one_mask_worth_2_measured(self):
        scenario = Scenario(self, filings=[base.filing("gas", 2000, "Gasco0 Holdings sells liquid helium. " * 3)])
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        planned = [one for one in result["groups"][0]["stage4"] if one["cik"] == "2000"]
        self.assertEqual((status, planned[0]["outcome"]), (0, "not_sent"))
        state = trial_c.stage4_state("Users of liquid helium.", "Borealis Mining Corp sells helium.", "s" * 7_000)
        self.assertIn('\n\nPassage of one company\'s annual report (its names written as "[COMPANY]" and every web or mail address as "https://example.com"):\nBorealis Mining Corp sells helium.', state)
        body = trial_c.stage4_body({"wire": '{"q":1}'}, state)
        self.assertTrue(body.startswith(b'{"model":"typesafe/jev-1.13-20260917","state":"Category of companies:\\n'))
        self.assertTrue(body.endswith(b',"questions":{"q":1}}'))
        self.assertEqual(state.count("s" * 6_000), 1)
        self.assertNotIn("s" * 6_001, state)

    def test_the_passage_pick_counts_a_word_of_the_filers_name(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "We build homes in 13 states. " * 5
        rows = [[6000, "Larkspur Homes Inc", "LKH", "NYSE"]]
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=rows)
        chain.corpus.advance(probe.micros(T))
        self.assertIn("homes", trial_c.best_passage(chain.register, chain.corpus, "6000", ["home"]))

    def test_the_passage_pick_scores_the_text_as_written_so_a_name_holding_the_token_counts(self):
        text = "Helium Quarrow Inc ships crates. " * 100 + "\n" + "We sell liquid helium to labs. " + "Steel beams for bridges. " * 60
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Helium Quarrow Inc", "HQW", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        self.assertTrue(trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium"]).startswith("Helium Quarrow Inc ships"))

    def test_of_two_passages_that_score_alike_the_earlier_is_picked(self):
        text = "We sell helium kits. " * 100 + "\n" + "We sell helium vats. " * 100
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)])
        chain.corpus.advance(probe.micros(T))
        self.assertTrue(trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium"]).startswith("We sell helium kits."))

    def test_the_passage_keeps_its_names_tickers_and_addresses_as_written(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "Larkspur Homes Inc (NYSE: LKH, www.larkspur.com) builds homes in 13 states. " * 5
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Larkspur Homes Inc", "LKH", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        passage = trial_c.best_passage(chain.register, chain.corpus, "6000", ["home"])
        self.assertEqual(passage, "Larkspur Homes Inc (NYSE: LKH, www.larkspur.com) builds homes in 13 states. " * 5)

    def test_the_passage_is_one_of_the_pieces_passages_of_cuts_at_3500_bytes(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "We sell kits at a.co now. " * 200
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)])
        chain.corpus.advance(probe.micros(T))
        passage = trial_c.best_passage(chain.register, chain.corpus, "6000", ["kit"])
        self.assertEqual((passage, len(passage.encode()) <= trial_a.PASSAGE_BYTES), (trial_a.passages_of(text)[2], True))

    def test_a_rare_category_token_outweighs_more_hits_of_a_common_one_counted_over_admitted_sections(self):
        common = "helium " * 6 + ("steelwork " * 200).strip()
        rare = "kit " + ("steelwork " * 205).strip()
        late = probe.stamp(probe.micros(T) + 1)
        filings = [base.filing("h", 6000, common + "\n" + rare), base.filing("o", 6001, "helium gas"), base.filing("p", 6002, "steel")]
        filings += [base.filing(f"late{n}", 6003 + n, "kit", held_at=late) for n in range(3)]
        chain = Stage3.chain_for(self, filings)
        chain.corpus.advance(probe.micros(T))
        self.assertEqual(trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium", "kit"]), rare)

    def test_the_passage_length_is_counted_in_tokens_against_the_filers_mean(self):
        dense = "kit " * 10 + ("steelwork " * 330).strip()
        short = "kit " + ("steelwork " * 19).strip()
        many = "kit " + ("ab " * 1_000).strip()
        few = "kit " + (("x" * 29 + " ") * 110).strip()
        chain = Stage3.chain_for(self, [base.filing("d", 6000, short + "\n" + dense), base.filing("w", 6001, many + "\n" + few)])
        chain.corpus.advance(probe.micros(T))
        picks = [trial_c.best_passage(chain.register, chain.corpus, cik, ["kit"]) for cik in ("6000", "6001")]
        self.assertEqual(picks, [dense, few])

    def test_a_filer_with_no_held_filing_or_an_empty_section_has_no_passage(self):
        chain = Stage3.chain_for(self, [base.filing("h", 6000, "We sell helium."), base.filing("e", 6001, " \n ")])
        chain.corpus.advance(probe.micros(T))
        self.assertIn("6001", chain.corpus.best)
        picks = [trial_c.best_passage(chain.register, chain.corpus, cik, ["helium"]) for cik in ("6001", "7000")]
        self.assertEqual(picks, [None, None])

    def test_a_pair_with_no_passage_is_named_no_passage_and_gets_no_key(self):
        chain = Stage3.chain_for(self, helium_filings(3))
        chain.questions = {"wire": "{}", "orders": QUESTIONS_ORDERS}
        chain.corpus.advance(probe.micros(T))
        one = {"cik": "7000"}
        body = chain.prepare(one, {"text": "Users of liquid helium.", "tokens": ["helium"]}, {"text": STORY})
        self.assertEqual((body, one), (None, {"cik": "7000", "outcome": "no_passage"}))

    def test_a_dry_run_without_a_question_seal_builds_no_stage_4_body(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        argv = [arg for arg in scenario.argv("--stage2-replay", replay) if arg not in ("--question-seal", scenario.questions)]
        status, result, _err = scenario.main(argv)
        stage4 = result["groups"][0]["stage4"]
        self.assertEqual((status, {one["outcome"] for one in stage4}, any("key" in one for one in stage4)), (0, {"no_question_document"}, False))

    def test_the_stage_4_body_carries_non_ascii_as_utf_8_and_cuts_the_story_at_6000_bytes(self):
        story = "Café ’quoted’ " * 800
        state = trial_c.stage4_state("Users of ’liquid’ helium — Zażółć.", "Opis działalności: “helium” in Québec.", story)
        body = trial_c.stage4_body({"wire": trial_c.encode_questions(QUESTIONS["questions"])}, state)
        sent = json.loads(body)["state"].split(trial_c.STATE_HEADINGS[2])[1].encode()
        self.assertNotIn(b"\\u", body)
        for text in ("’liquid’ helium — Zażółć", "Opis działalności: “helium” in Québec", "Café ’quoted’"):
            self.assertIn(text.encode(), body)
        self.assertEqual((len(story.encode()) > 6_000, len(sent), story.encode().startswith(sent)), (True, 6_000, True))

    def test_the_three_headings_are_the_bytes_mask_worth_2s_unmasked_arm_sent(self):
        middle = "\n\nPassage of one company's annual report (its names written as \"[COMPANY]\" and every web or mail address as \"https://example.com\"):\n"
        self.assertEqual(trial_c.STATE_HEADINGS, ("Category of companies:\n", middle, "\n\nNews story (its first 6,000 bytes):\n"))

    def test_each_stage_4_body_sent_holds_the_category_text_the_keyword_pick_and_the_story(self):
        users = "Our user base: user, user. " + ("steelwork " * 200).strip()
        makers = "We make cryogenics and superconducting magnet kits. " + ("steelwork " * 200).strip()
        scenario = Scenario(self, filings=[*helium_filings(3), base.filing("pick", 6000, users + "\n" + makers)])
        transport = FakeTransport(scenario.store)
        status, result, _err = send_run(scenario, transport)
        sent = {trial_c.request_key("stage4", body, 0): body for endpoint, body in transport.sent if endpoint == store_mod.STAGE4_ENDPOINT}
        one = next(one for one in result["groups"][0]["stage4"] if one["cik"] == "6000")
        state = trial_c.stage4_state(CATEGORY["categories"][0]["text"], makers, STORY)
        self.assertEqual((status, json.loads(sent[one["key"]])["state"], one["bytes"]), (0, state, len(sent[one["key"]])))

    def test_an_answered_request_records_the_verdict_and_its_narrow_reading(self):
        scenario = Scenario(self)
        status, result, _err = send_run(scenario, FakeTransport(scenario.store, stage4=jev(company="buys_or_uses_it")))
        answered = [one for one in result["groups"][0]["stage4"] if one["outcome"] == "ok"]
        readings = {(one["verdict"], one["verdict_narrow"]) for one in answered}
        self.assertEqual((status, bool(answered), readings), (0, True, {("linked", "not_linked")}))

    def test_a_stage_4_body_at_its_ceiling_exactly_is_planned_and_one_micro_usd_over_is_not(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        top = max(one["worst_case"] for one in scenario.main(scenario.argv("--stage2-replay", replay))[1]["groups"][0]["stage4"])
        outcomes = []
        for ceiling in (top, top - 1):
            with mock.patch.object(trial_c, "STAGE4_CEILING", ceiling):
                stage4 = scenario.main(scenario.argv("--stage2-replay", replay))[1]["groups"][0]["stage4"]
            outcomes.append({one["outcome"] for one in stage4 if one["worst_case"] == top})
        self.assertEqual(outcomes, [{"not_sent"}, {"per_call_ceiling"}])

    def test_the_stage_4_worst_case_rounds_up_to_a_whole_micro_usd(self):
        self.assertEqual([trial_c.stage4_worst(b"x" * n) for n in (1, 1_000, 1_001)], [1, 42, 43])

    def test_a_company_that_develops_the_product_is_linked_owner_answer_24(self):
        self.assertEqual(trial_c.verdict(jev(company="develops_not_yet_sold"), QUESTIONS_ORDERS), "linked")

    def test_the_verdict_rule_and_its_narrow_reading(self):
        orders = QUESTIONS_ORDERS
        self.assertEqual(trial_c.verdict(jev(), orders), "linked")
        self.assertEqual(trial_c.verdict(jev(company="buys_or_uses_it"), orders), "linked")
        self.assertEqual(trial_c.verdict(jev(company="buys_or_uses_it"), orders, trial_c.NARROW), "not_linked")
        self.assertEqual(trial_c.verdict(jev(passage="other_section_text"), orders), "bad_passage")
        self.assertEqual(trial_c.verdict(jev(concerns="cannot_tell"), orders), "not_linked")
        self.assertEqual(trial_c.verdict(b'{"answers": {}}', orders), "unanswered")

    def test_a_company_two_categories_rank_gets_one_request_per_draw(self):
        two = {"answer": "category", "categories": [CATEGORY["categories"][0], {"text": "Cryogenics makers.", "keywords": ["cryogenics", "helium", "cold storage", "dewar", "cryostat"]}]}
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): two for d in range(2)})
        _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        record = result["groups"][0]
        pairs = [(one["draw"], one["cik"]) for one in record["stage4"]]
        self.assertEqual(len(pairs), len(set(pairs)))
        for one in record["stage4"]:
            places = [
                (trial_c.ARMS.index(arm), category[arm].index(one["cik"]), n)
                for n, category in enumerate(record["draws"][one["draw"]]["categories"])
                for arm in trial_c.ARMS
                if one["cik"] in category[arm]
            ]
            self.assertEqual((trial_c.ARMS.index(one["arm"]), one["rank"], one["category"]), min(places))
        self.assertTrue(any(one["category"] == 1 for one in record["stage4"]))


QUESTIONS_ORDERS = {q["id"]: [o["id"] for o in q["options"]] for q in QUESTIONS["questions"]}


class Memory(unittest.TestCase):
    TOKENS = frozenset({"helium", "cryogenic", "magnet"})
    TOP10 = [str(c) for c in range(10)]
    DAY = 86_400 * 1_000_000

    def earlier(self, memory: trial_c.VerdictMemory, t: int = 0, group: str = "a") -> dict:
        entry = memory.add(f"{group}:0:0", group, t, self.TOKENS, self.TOP10, None)
        entry["verdicts"]["1"] = "linked"
        return entry

    def test_all_three_conditions_join_and_each_alone_failing_keeps_apart(self):
        memory = trial_c.VerdictMemory()
        self.earlier(memory)
        far = frozenset({"helium", "steel", "pipe", "valve"})
        shared5 = self.TOP10[:5] + ["x1", "x2", "x3", "x4", "x5"]
        self.assertEqual(memory.match("b", 7 * self.DAY, self.TOKENS, self.TOP10)[0]["key"], "a:0:0")
        self.assertIsNone(memory.match("b", 7 * self.DAY + 1, self.TOKENS, self.TOP10)[0])
        self.assertIsNone(memory.match("b", self.DAY, far, self.TOP10)[0])
        self.assertIsNone(memory.match("b", self.DAY, self.TOKENS, shared5)[0])
        self.assertIsNone(memory.match("a", self.DAY, self.TOKENS, self.TOP10)[0])
        self.assertIsNone(memory.match("b", -1, self.TOKENS, self.TOP10)[0])

    def test_jaccard_0_3_and_6_of_10_are_inclusive(self):
        memory = trial_c.VerdictMemory()
        six = frozenset({"a", "b", "c", "d", "e", "f"})
        memory.add("a:0:0", "a", 0, six, self.TOP10, None)
        at_03 = frozenset({"a", "b", "c", "g", "h", "i", "j"})
        under_03 = frozenset({"a", "b", "c", "g", "h", "i", "j", "k"})
        shared6 = self.TOP10[:6] + ["x1", "x2", "x3", "x4"]
        shared5 = self.TOP10[:5] + ["x1", "x2", "x3", "x4", "x5"]
        self.assertIsNotNone(memory.match("b", self.DAY, at_03, shared6)[0])
        self.assertIsNone(memory.match("b", self.DAY, under_03, shared6)[0])
        self.assertIsNone(memory.match("b", self.DAY, at_03, shared5)[0])

    def test_a_later_match_keeps_the_earliest_t_so_the_window_never_slides(self):
        memory = trial_c.VerdictMemory()
        first = self.earlier(memory)
        source, _also = memory.match("b", 6 * self.DAY, self.TOKENS, self.TOP10)
        second = memory.add("b:0:0", "b", 6 * self.DAY, self.TOKENS, self.TOP10, source)
        self.assertEqual(second["t"], first["t"])
        self.assertIsNone(memory.match("c", 8 * self.DAY, self.TOKENS, self.TOP10)[0])

    def test_two_matches_take_the_earliest_source_and_list_both_as_also_matches(self):
        memory = trial_c.VerdictMemory()
        self.earlier(memory, 2 * self.DAY, "late")
        self.earlier(memory, self.DAY, "early")
        source, also = memory.match("c", 3 * self.DAY, self.TOKENS, self.TOP10)
        self.assertEqual((source["key"], also), ("early:0:0", ["late:0:0", "early:0:0"]))


def same_event_groups() -> list[dict]:
    return [base.story("g1", 1, STORY, major=0.5), base.story("g2", 2, "Another helium plant note. " + base.FILLER[::-1], at=base.LATER, major=0.5)]


class SendGate(unittest.TestCase):

    def test_a_dry_run_opens_no_store_and_builds_no_transport(self):
        scenario = Scenario(self)
        status, result, _err = scenario.main(scenario.argv())
        self.assertEqual((status, result["mode"], scenario.factory_calls), (0, "dry_run", []))
        self.assertFalse(os.path.exists(scenario.store))

    def test_send_without_a_marker_is_refused_before_any_input_or_socket(self):
        scenario = Scenario(self)
        status, result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG))
        self.assertEqual((status, json.loads(err)["error"]["code"], result), (2, "send_needs_r1_marker", None))
        self.assertEqual(scenario.factory_calls, [])
        self.assertFalse(os.path.exists(scenario.store))

    def test_a_marker_is_refused_while_none_is_registered_or_when_its_sha256_differs(self):
        scenario = Scenario(self)
        argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", scenario.marker())
        with mock.patch.object(store_mod, "R1_MARKER_SHA256", None):
            unregistered = scenario.main(argv)
        with mock.patch.object(store_mod, "R1_MARKER_SHA256", "0" * 64):
            mismatch = scenario.main(argv)
        codes = [json.loads(err)["error"]["code"] for _s, _r, err in (unregistered, mismatch)]
        self.assertEqual(codes, ["r1_marker_unregistered", "r1_marker_mismatch"])
        self.assertEqual(scenario.factory_calls, [])

    def test_a_registered_marker_that_records_no_pass_is_refused(self):
        scenario = Scenario(self)
        path = scenario.marker(r1g="g2_not_killed")
        with registered_marker(path):
            status, _result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "p", "--r1-marker", path))
        self.assertEqual((status, json.loads(err)["error"]["code"]), (2, "r1_not_passed"))

    def test_the_registered_pass_marker_and_the_flag_together_send_each_call_inside_an_open_attempt(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        path = scenario.marker()
        with registered_marker(path):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path), transport)
        self.assertEqual((status, result["mode"], len(scenario.factory_calls)), (0, "send", 1))
        self.assertTrue(transport.sent)
        self.assertEqual(set(transport.rows_at_send), {("opened",)})
        db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
        events = db.execute("SELECT event, count(*) FROM attempt_events GROUP BY event ORDER BY event").fetchall()
        started = json.loads(db.execute("SELECT detail FROM run_events WHERE event = 'started'").fetchone()[0])
        calls = len(transport.sent) + transport.route_reads
        self.assertEqual(events, [("answered", calls), ("finalised", calls), ("opened", calls)])
        self.assertEqual((started["provider"], started["stage2_price"], started["stage4_price"]), ("wafer/us", [50_000, 480_000], 42_000))
        self.assertEqual(started["stage2_provider"], "Wafer")
        verdicts = {one.get("verdict") for one in result["groups"][0]["stage4"]}
        self.assertEqual(verdicts, {"linked"})

    def test_a_rerun_reads_every_answered_request_back_and_sends_nothing(self):
        scenario = Scenario(self)
        path = scenario.marker()
        argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path)
        first, second = FakeTransport(scenario.store), FakeTransport(scenario.store)
        with registered_marker(path):
            scenario.main(argv, first)
            status, _result, _err = scenario.main(argv, second)
        self.assertEqual((status, bool(first.sent), second.sent), (0, True, []))

    def test_send_under_a_registered_marker_still_needs_one_pinned_provider(self):
        scenario = Scenario(self)
        path = scenario.marker()
        with registered_marker(path):
            status, _result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--r1-marker", path))
        self.assertEqual((status, json.loads(err)["error"]["code"], scenario.factory_calls), (2, "provider_missing", []))

    def test_the_transport_refuses_to_exist_without_an_authority(self):
        with self.assertRaises(probe.Refused) as refused:
            store_mod.UrllibTransport(None, lambda name: None)
        self.assertEqual(refused.exception.code, "send_unauthorised")

    def test_a_key_file_readable_by_others_is_refused_and_its_value_never_shown(self):
        with tempfile.TemporaryDirectory() as folder:
            key = pathlib.Path(folder, "key")
            key.write_text("sk-sentinel-7f3a\n", encoding="utf-8")
            key.chmod(0o644)
            with self.assertRaises(probe.Refused) as refused:
                store_mod.read_key(lambda name: str(key))
            key.chmod(0o600)
            value = store_mod.read_key(lambda name: str(key))
        self.assertEqual((refused.exception.code, value), ("credential_key_exposed", "sk-sentinel-7f3a"))
        self.assertNotIn("sentinel", str(refused.exception))

    def test_a_key_file_open_to_its_group_alone_is_refused(self):
        with tempfile.TemporaryDirectory() as folder:
            key = pathlib.Path(folder, "key")
            key.write_text("sk-sentinel-7f3a\n", encoding="utf-8")
            codes = []
            for mode in (0o640, 0o620, 0o610):
                key.chmod(mode)
                with self.assertRaises(probe.Refused) as refused:
                    store_mod.read_key(lambda name: str(key))
                codes.append(refused.exception.code)
        self.assertEqual(codes, ["credential_key_exposed"] * 3)


class Caps(unittest.TestCase):
    def sender(self, transport: FakeTransport | None = None, cap: int = store_mod.CAP_MICROS, at: dt.datetime = CLOCK) -> store_mod.Sender:
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        store = store_mod.Store(folder)
        self.addCleanup(store.close)
        transport = transport or FakeTransport(folder)
        transport.store_root = folder
        self.slept: list[float] = []
        sender = store_mod.Sender(store, transport, "run", route(), lambda: at, self.slept.append, cap)
        sender.start({})
        return sender

    def test_the_trial_c_cap_is_1_50_usd(self):
        self.assertEqual(store_mod.CAP_MICROS, 1_500_000)

    def test_a_stated_cost_is_rounded_up_to_the_next_micro_usd(self):
        self.assertEqual([store_mod.micros_of(c) for c in (0.0000015, 0.0000012, 0.000001)], [2, 2, 1])

    def test_a_stated_cost_past_floats_range_or_at_modelgates_micro_bound_is_no_cost_not_raised(self):
        costs = (10**400, 1e308, 10**13, 9 * 10**12, 9 * 10**12 - 1, float("inf"), float("nan"))
        self.assertEqual([store_mod.micros_of(c) for c in costs], [None, None, None, None, 8_999_999_999_999_000_000, None, None])

    def test_an_answer_stating_a_cost_past_floats_range_is_read_with_no_cost_not_raised(self):
        body = b'{"answers": {"x": 1}, "usage": {"cost": ' + str(10**400).encode() + b"}}"
        self.assertEqual(store_mod.reading_of(200, body, "answers"), {"outcome": "ok", "cost": None, "model": None, "provider": None})

    def test_a_call_that_would_pass_the_cap_opens_no_attempt_and_sends_nothing(self):
        sender = self.sender(cap=100)
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.call("stage4", "g", "k1", b"{}", 101)
        rows = sender.store.db.execute("SELECT count(*) FROM attempt_events").fetchone()[0]
        self.assertEqual((stopped.exception.code, rows, sender.transport.sent), ("cost_cap_reached", 0, []))

    def test_a_call_reaching_the_cap_exactly_is_sent(self):
        sender = self.sender(cap=100)
        self.assertEqual(sender.call("stage4", "g", "k1", b"{}", 100)[0], "ok")

    def test_spend_counts_an_abandoned_and_a_costless_attempt_at_their_worst_case(self):
        sender = self.sender(FakeTransport(None, stage4=jev(cost=0)))
        sender.call("stage4", "g", "k1", b"{}", 70)
        sender.store.open_attempt("k2", "stage4", "g", b"{}", 30, "killed", CLOCK)
        self.assertEqual(sender.store.sweep(CLOCK), 1)
        self.assertEqual(sender.store.spent(), 100)

    def test_a_group_starts_only_when_its_whole_worst_case_fits(self):
        sender = self.sender(cap=1_000)
        sender.reserve(1_000)
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.reserve(1_001)
        self.assertEqual(stopped.exception.code, "cost_cap_reached")
        self.assertEqual(trial_c.group_bound(1_632), 199_040)

    def test_a_cost_over_the_worst_case_stops_this_run_and_every_later_one(self):
        sender = self.sender(FakeTransport(None, stage4=jev(cost=0.001)))
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.call("stage4", "g", "k1", b"{}", 999)
        later = store_mod.Sender(sender.store, sender.transport, "run2", route(), lambda: CLOCK, lambda s: None)
        with self.assertRaises(store_mod.Stopped) as refused:
            later.start({})
        self.assertEqual((stopped.exception.code, refused.exception.code), ("cost_estimate_broken", "cost_estimate_broken"))

    def test_a_5xx_is_retried_once_and_three_failures_in_a_row_stop_the_run(self):
        sender = self.sender(FakeTransport(None, statuses=[503, 200]))
        self.assertEqual(sender.call("stage4", "g", "k1", b"{}", 10)[0], "ok")
        failing = self.sender(FakeTransport(None, statuses=[503, 503, 503]))
        self.assertEqual(failing.call("stage4", "g", "k1", b"{}", 10)[0], "failed")
        with self.assertRaises(store_mod.Stopped) as stopped:
            failing.call("stage4", "g", "k2", b"{}", 10)
        self.assertEqual(stopped.exception.code, "three_failed")

    def test_another_provider_answering_stage_2_stops_the_run(self):
        sender = self.sender(FakeTransport(None, stage2=chat(CATEGORY, provider="Other Host")))
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.call("stage2", "g", "k1", b"{}", 1_000)
        self.assertEqual(stopped.exception.code, "route_changed")
        self.assertTrue(store_mod.same_provider("Pinned-Host", "pinned host"))

    def test_no_send_falls_within_2_minutes_of_00_or_30(self):
        def at(minute: int, second: int) -> dt.datetime:
            return dt.datetime(2026, 6, 9, 12, minute, second, tzinfo=dt.timezone.utc)

        waits = [store_mod.quiet_wait(at(m, s)) for m, s in ((59, 0), (0, 0), (1, 59), (2, 0), (28, 0), (28, 1), (31, 0))]
        self.assertEqual(waits, [180.0, 120.0, 1.0, 0.0, 0.0, 239.0, 60.0])
        sender = self.sender(at=at(30, 30))
        sender.call("stage4", "g", "k1", b"{}", 10)
        self.assertEqual(self.slept, [90.0])

    def test_l9_stops_when_the_first_50_stage_4_requests_average_over_200_micro_usd(self):
        cheap = self.sender(FakeTransport(None, stage4=jev(cost=0.0002)))
        for n in range(51):
            cheap.call("stage4", "g", f"k{n}", b"{}", 300)
        dear = self.sender(FakeTransport(None, stage4=jev(cost=0.000201)))
        for n in range(49):
            dear.call("stage4", "g", f"k{n}", b"{}", 300)
        with self.assertRaises(store_mod.Stopped) as stopped:
            dear.call("stage4", "g", "k49", b"{}", 300)
        self.assertEqual(stopped.exception.code, "l9_cost_over")

    def test_l9_reads_the_first_50_stage_4_requests_and_not_later_ones(self):
        sender = self.sender(FakeTransport(None, stage4=jev(cost=0.0002)))
        for n in range(store_mod.L9_AFTER):
            sender.call("stage4", "g", f"k{n}", b"{}", 300)
        sender.transport.stage4 = jev(cost=0.001)
        outcomes = [sender.call("stage4", "g", f"late{n}", b"{}", 2_000)[0] for n in range(store_mod.L9_AFTER)]
        self.assertEqual(outcomes, ["ok"] * store_mod.L9_AFTER)

    def test_a_vendor_answer_nested_past_the_parsers_depth_is_closed_unparseable_and_never_sent_again(self):
        deep = b"[" * 200_000
        sender = self.sender(FakeTransport(None, stage4=deep, stage2=b'{"choices":' + deep))
        calls = [sender.call(stage, "g", f"k-{stage}", b"{}", 1_000) for stage in ("stage2", "stage4", "stage2", "stage4")]
        stored = sender.store.db.execute("SELECT response_sha256 FROM attempt_events WHERE event = 'answered'").fetchall()
        reads = (trial_c.model_content(b'{"choices":' + deep)[0], trial_c.read_stage2("ok", chat("[" * 200_000), {}, {})["outcome"],
                 trial_c.verdict(deep, QUESTIONS_ORDERS))
        self.assertEqual([outcome for outcome, _body in calls], ["unparseable"] * 4)
        self.assertEqual((len(sender.transport.sent), [sender.store.blob(row[0]) for row in stored][1:]), (2, [b'{"choices":' + deep, deep]))
        self.assertEqual(reads, ("unparseable", "unparseable", "unanswered"))

    def test_rows_refuse_update_and_delete(self):
        sender = self.sender()
        sender.call("stage4", "g", "k1", b"{}", 10)
        for statement in ("UPDATE attempt_events SET cost = 0", "DELETE FROM requests"):
            with self.assertRaises(sqlite3.DatabaseError):
                sender.store.db.execute(statement)


def tagged_story(name: str, seq: int, ticker: str, at: str) -> dict:
    return base.story(name, seq, f"Gasco{ticker[-1]} Holdings (NYSE: {ticker}) notes a helium plant stop. " + base.FILLER, at=at, major=0.5)


class Reuse(unittest.TestCase):
    def send(self, scenario: Scenario, transport: FakeTransport) -> dict:
        path = scenario.marker()
        with registered_marker(path):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path), transport)
        self.assertEqual(status, 0)
        return result

    def test_a_company_outside_the_earlier_top_10_gets_a_fresh_request(self):
        stories = [tagged_story("g1", 1, "GAS0", base.T), tagged_story("g2", 2, "GAS1", base.LATER)]
        scenario = Scenario(self, stories=stories, groups={"g1": "category", "g2": "category"})
        first, second = self.send(scenario, FakeTransport(scenario.store))["groups"]
        self.assertEqual((first["excluded"]["is_issuer"], second["excluded"]["is_issuer"]), (["2000"], ["2001"]))
        reused = {one["cik"] for one in second["stage4"] if "reused_from" in one}
        fresh = {one["cik"] for one in second["stage4"] if one["arm"] == "category" and "reused_from" not in one}
        self.assertEqual(reused, {str(c) for c in range(2002, 2010)})
        self.assertEqual(fresh, {"2000", "2010"})

    def test_a_verdict_that_never_came_back_is_not_reused(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
        result = self.send(scenario, FakeTransport(scenario.store, stage4=b"{}"))
        second = result["groups"][1]
        self.assertEqual({one["outcome"] for one in second["stage4"]}, {"empty"})
        self.assertFalse(any("reused_from" in one for one in second["stage4"]))


class Run(unittest.TestCase):

    def test_a_group_list_over_60_or_a_group_that_is_no_first_sighting_is_refused(self):
        scenario = Scenario(self)
        many = groups_file(scenario.folder, {f"g{n}": "category" for n in range(61)})
        status, _result, err = scenario.main([*scenario.argv()[:4], "--groups", many, *scenario.argv()[6:]])
        absent = groups_file(scenario.folder, {"nope": "category"})
        status2, _r, err2 = scenario.main([*scenario.argv()[:4], "--groups", absent, *scenario.argv()[6:]])
        self.assertEqual([json.loads(e)["error"]["code"] for e in (err, err2)], ["invalid_argument", "group_not_in_window"])
        self.assertEqual((status, status2), (2, 2))

    def test_an_export_of_another_cut_version_is_refused(self):
        scenario = Scenario(self)
        census(scenario.folder, helium_filings(), version="0" * 64)
        status, _result, err = scenario.main(scenario.argv())
        self.assertEqual((status, json.loads(err)["error"]["code"]), (2, "extract_version_mismatch"))

    def test_an_export_of_cut_v2_is_refused(self):
        scenario = Scenario(self)
        census(scenario.folder, helium_filings(), version=CUT_V2)
        status, _result, err = scenario.main(scenario.argv())
        self.assertEqual((status, json.loads(err)["error"]["code"]), (2, "extract_version_mismatch"))

    def test_an_export_of_cut_v3_is_read(self):
        scenario = Scenario(self)
        census(scenario.folder, helium_filings(), version=CUT_V3)
        status, result, _err = scenario.main(scenario.argv())
        self.assertEqual((status, (result or {}).get("mode")), (0, "dry_run"))

    def test_a_later_group_of_the_same_category_reuses_the_earlier_verdicts_and_sends_fewer_requests(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
        transport = FakeTransport(scenario.store)
        path = scenario.marker()
        with registered_marker(path):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path), transport)
        first, second = result["groups"]
        reused = [one for one in second["stage4"] if "reused_from" in one]
        self.assertEqual(status, 0)
        self.assertEqual(len(reused), 2 * trial_c.TOP)
        self.assertEqual({one["reused_from"] for one in reused}, {"g1:0:0"})
        self.assertEqual(second["draws"][0]["categories"][0]["cache"]["also_matches"], ["g1:0:0", "g1:1:0"])
        sent4 = sum(1 for endpoint, _b in transport.sent if endpoint == store_mod.STAGE4_ENDPOINT)
        asked = {one["key"] for record in (first, second) for one in record["stage4"] if "key" in one}
        self.assertEqual(sent4, len(asked))
        self.assertFalse(any("key" in one for one in reused))
        self.assertEqual(result["summary"]["stage4_reused"], len(reused))

    def test_a_dry_run_remembers_its_unsent_pairs_so_a_later_group_plans_none_of_them_again(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
        replay = scenario.replay({(g, d): CATEGORY for g in ("g1", "g2") for d in range(2)})
        _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        reused = [one for one in result["groups"][1]["stage4"] if "reused_from" in one]
        self.assertEqual((len(reused), {one["verdict"] for one in reused}), (2 * trial_c.TOP, {None}))

    def test_a_replayed_answer_lands_on_its_own_draw(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", 0): CATEGORY, ("g1", 1): NO_CATEGORY})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        draws = result["groups"][0]["draws"]
        self.assertEqual((status, len(draws[0]["categories"]), len(draws[1]["categories"])), (0, 1, 0))

    def test_every_request_of_a_group_of_two_copies_carries_the_first_sightings_text(self):
        later = "Zebracopy text of the same request, helium plant. " + base.FILLER
        stories = [base.story("g1", 1, STORY, major=0.5, request="r-g1"), base.story("g1-copy", 2, later, at=base.LATER, major=0.5, request="r-g1")]
        scenario = Scenario(self, stories=stories, groups={"g1": "category"})
        transport = FakeTransport(scenario.store)
        status, result, _err = send_run(scenario, transport)
        stage2 = [json.loads(body)["messages"][1]["content"] for endpoint, body in transport.sent if endpoint == store_mod.STAGE2_ENDPOINT]
        stage4 = [json.loads(body)["state"] for endpoint, body in transport.sent if endpoint == store_mod.STAGE4_ENDPOINT]
        self.assertEqual((status, len(result["groups"]), len(stage2), bool(stage4)), (0, 1, trial_c.STAGE2_DRAWS, True))
        self.assertEqual({USER.replace("{state}", STORY) == text for text in stage2}, {True})
        self.assertEqual({(STORY[:200] in state, "Zebracopy" in state) for state in stage4}, {(True, False)})

    def test_a_list_with_a_category_group_needs_an_oracle_naming_exactly_its_category_groups(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "not_category"})
        path = scenario.write_oracle()
        without = [arg for arg in scenario.argv() if arg not in ("--oracle", path)]
        cases = {"foreign": [{"group_id": "g1", "phrase": "helium"}, {"group_id": "g2", "phrase": "helium"}], "short": [],
                 "no_group_id": [{"phrase": "helium"}], "no_phrase": [{"group_id": "g1"}], "twice": [{"group_id": "g1", "phrase": "a"}, {"group_id": "g1", "phrase": "b"}]}
        found = {"absent": scenario.main(without)}
        for name, lines in cases.items():
            found[name] = scenario.main(scenario.argv("--oracle", base.write_lines(scenario.folder, f"oracle-{name}.ndjson", lines)))
        status, result, _err = scenario.main(scenario.argv())
        codes = {name: (s, error_code(err)) for name, (s, _r, err) in found.items()}
        self.assertEqual(codes, {"absent": (2, "oracle_missing"), "foreign": (2, "oracle_mismatch"), "short": (2, "oracle_mismatch"),
                                 "no_group_id": (2, "input_unparseable"), "no_phrase": (2, "input_unparseable"), "twice": (2, "input_unparseable")})
        self.assertEqual((status, result["oracle_sha256"], ["oracle" in record for record in result["groups"]]), (0, digest_of(scenario.folder, "oracle.ndjson"), [True, False]))

    def test_the_runs_worst_case_is_every_draw_and_every_stage_4_request_at_its_worst_case(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        record = result["groups"][0]
        draws = sum(read["request"]["worst_case"] for read in record["draws"])
        pairs = sum(one["worst_case"] for one in record["stage4"])
        self.assertEqual((result["summary"]["worst_case_micro_usd"], draws > 0, pairs > 0), (draws + pairs, True, True))

    def test_the_result_states_each_ceiling_and_the_group_bound(self):
        scenario = Scenario(self)
        _status, result, _err = scenario.main(scenario.argv())
        ceiling = trial_c.stage2_ceiling(trial_c.load_prompt(scenario.prompt))
        self.assertEqual(result["ceilings_micro_usd"], {"stage2": ceiling, "stage4": 1_504, "group": trial_c.group_bound(ceiling)})


class RankRule(unittest.TestCase):

    def test_the_rank_rule_links_the_top_1_reports_the_top_2_and_builds_no_stage_4_request(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay, "--link", "rank"))
        record = result["groups"][0]
        top = record["draws"][0]["categories"][0]["category"]
        self.assertEqual((status, result["link"], record["stage4"], result["summary"]["stage4_outcomes"]), (0, "rank", [], {}))
        self.assertEqual({key: record["rank_rule"][key] for key in ("k", "links", "reported")}, {"k": 1, "links": top[:1], "reported": top[:2]})

    def test_the_rank_rule_records_the_top_1_of_the_near_negatives_and_the_random_control_and_asks_nothing_of_them(self):
        record = self.rank_group(helium_filings(50))
        first = {arm: sorted({cik for read in record["draws"] for cik in read["categories"][0][arm][:1]}, key=int) for arm in ("near_negative", "random_control")}
        rule = record["rank_rule"]
        self.assertEqual((rule["near_negative"], rule["random_control"], record["stage4"]), (first["near_negative"], first["random_control"], []))
        self.assertEqual((len(rule["near_negative"]), len(rule["random_control"])), (1, 2))

    def test_the_rank_rule_takes_the_union_of_each_arms_top_k_over_draws_and_categories(self):
        draws = [{"categories": [{"near_negative": ["30", "10"], "random_control": ["7"]}]}, {"categories": [{"near_negative": ["20"], "random_control": ["7"]}]}]
        self.assertEqual((trial_c.rank_top(draws, 1, "near_negative"), trial_c.rank_top(draws, 1, "random_control")), (["20", "30"], ["7"]))

    def test_the_rank_rule_takes_the_union_over_draws_and_categories(self):
        draws = [{"categories": [{"category": ["30", "10"]}, {"category": ["20"]}]}, {"categories": []}, {"categories": [{"category": ["30", "4"]}]}]
        self.assertEqual((trial_c.rank_top(draws, 1), trial_c.rank_top(draws, 2)), (["20", "30"], ["4", "10", "20", "30"]))

    def test_without_the_flag_stage_4_links_as_before(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        record = result["groups"][0]
        self.assertEqual((result["link"], "rank_rule" in record, bool(record["stage4"])), ("stage4", False, True))

    def test_a_send_under_the_rank_rule_pays_stage_2_alone_and_pins_the_link(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        status, result, _err = send_run(scenario, transport, "--link", "rank")
        record = result["groups"][0]
        db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
        stages = {row[0] for row in db.execute("SELECT stage FROM requests")}
        db.close()
        sent = (status, {endpoint for endpoint, _body in transport.sent}, len(transport.sent), stages, record["stage4"])
        self.assertEqual(sent, (0, {store_mod.STAGE2_ENDPOINT}, trial_c.STAGE2_DRAWS, {"route", "stage2"}, []))
        self.assertEqual((record["rank_rule"]["links"], started_row(scenario)["link"]), (record["draws"][0]["categories"][0]["category"][:1], "rank"))

    def test_under_the_rank_rule_a_group_reserves_stage_2_alone_so_a_cap_at_its_bound_sends(self):
        ceiling = trial_c.stage2_ceiling({"name": "ripple-category/test", "system": SYSTEM, "user": USER})
        bound = trial_c.group_bound(ceiling, "rank")
        found = {}
        for link in ("rank", "stage4"):
            scenario = Scenario(self)
            with mock.patch.object(store_mod, "CAP_MICROS", bound):
                status, result, _err = send_run(scenario, FakeTransport(scenario.store), "--link", link)
            found[link] = (status, (result["stopped"] or {}).get("code"))
        self.assertEqual((bound, found), (2 * trial_c.STAGE2_DRAWS * ceiling, {"rank": (0, None), "stage4": (8, "cost_cap_reached")}))

    def test_the_result_states_the_rank_rules_ceilings_with_no_stage_4(self):
        scenario = Scenario(self)
        _status, result, _err = scenario.main(scenario.argv("--link", "rank"))
        ceiling = trial_c.stage2_ceiling(trial_c.load_prompt(scenario.prompt))
        self.assertEqual(result["ceilings_micro_usd"], {"stage2": ceiling, "stage4": None, "group": 2 * trial_c.STAGE2_DRAWS * ceiling})

    def test_a_store_sent_under_stage_4_refuses_a_rerun_under_the_rank_rule(self):
        scenario = Scenario(self)
        send_run(scenario, FakeTransport(scenario.store))
        again = FakeTransport(scenario.store)
        status, _result, err = send_run(scenario, again, "--link", "rank")
        self.assertEqual((status, error_code(err), again.sent), (8, "pins_changed", []))

    def test_a_stage_4_store_started_with_no_link_pin_resumes_under_stage_4(self):
        scenario = Scenario(self)
        send_run(scenario, FakeTransport(scenario.store))
        detail = {key: value for key, value in started_row(scenario).items() if key != "link"}
        os.rename(scenario.store, scenario.store + "-first")
        old = store_mod.Store(scenario.store)
        old.run_event("before-c6d90e9", "started", CLOCK, detail)
        old.close()
        status, result, err = send_run(scenario, FakeTransport(scenario.store))
        self.assertEqual((status, err, result["link"], "link" in started_row(scenario)), (0, "", "stage4", False))

    def rank_group(self, filings: list[dict], text: str = STORY, rows: list | None = None) -> dict:
        chain = Stage3.chain_for(self, filings, rows=rows)
        chain.link = "rank"
        return Stage3.group(self, chain, text=text)

    def test_the_rank_link_is_read_after_the_exclusions_never_from_the_raw_top_10(self):
        rows = [ISSUER, NAMED, HELIOS]
        text = "Acme Widgets Inc (Nasdaq: ACME) says a helium plant stopped. Borealis Mining agreed. " + base.FILLER
        filings = [base.filing("issuer", 1001, helium_text(60)), base.filing("named", 1002, helium_text(59)), *helium_filings(12)]
        record = self.rank_group(filings, text, rows)
        category = record["draws"][0]["categories"][0]
        excluded = (record["excluded"]["is_issuer"], record["excluded"]["story_names"], category["top10"][:2])
        self.assertEqual(excluded, (["1001"], ["1002"], ["1001", "1002"]))
        rule = record["rank_rule"]
        self.assertEqual((rule["links"], rule["reported"]), (category["category"][:1], category["category"][:2]))
        self.assertFalse({"1001", "1002"} & set(rule["links"] + rule["reported"]))

    def test_a_section_a_story_named_company_co_files_under_a_lower_cik_is_in_no_arm_and_no_rank_link(self):
        joint = base.filing("joint", 999, helium_text(60), ciks=["999", "1002"])
        record = self.rank_group([joint, *helium_filings(12)])
        category = record["draws"][0]["categories"][0]
        arms = category["category"] + category["near_negative"] + category["random_control"] + record["story_text"]
        found = (record["excluded"]["story_names"], record["excluded_co_filers"], category["top10"][0])
        self.assertEqual(found, (["1002"], ["999"], "999"))
        self.assertNotIn("999", arms + record["rank_rule"]["links"] + record["rank_rule"]["reported"])

    def test_under_the_rank_rule_a_cap_one_below_a_groups_bound_stops_before_any_send(self):
        ceiling = trial_c.stage2_ceiling({"name": "ripple-category/test", "system": SYSTEM, "user": USER})
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        with mock.patch.object(store_mod, "CAP_MICROS", trial_c.group_bound(ceiling, "rank") - 1):
            status, result, _err = send_run(scenario, transport, "--link", "rank")
        db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
        stages = {row[0] for row in db.execute("SELECT stage FROM requests")}
        db.close()
        self.assertEqual((status, (result["stopped"] or {}).get("code"), transport.sent, stages - {"route"}), (8, "cost_cap_reached", [], set()))


def send_run(scenario: Scenario, transport: FakeTransport, *more: str, marker: dict | None = None) -> tuple[int, dict | None, str]:
    path = scenario.marker(**(marker or {}))
    with registered_marker(path):
        return scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path, *more), transport)


def error_code(err: str) -> str:
    return json.loads(err)["error"]["code"]


def digest_of(folder: str, name: str) -> str:
    return hashlib.sha256(pathlib.Path(folder, name).read_bytes()).hexdigest()


class Robustness(unittest.TestCase):

    def test_an_off_route_stage_2_answer_read_back_by_a_rerun_stops_it_again(self):
        scenario = Scenario(self)
        send_run(scenario, FakeTransport(scenario.store, stage2=chat(CATEGORY, provider="Other Host")))
        again = FakeTransport(scenario.store)
        status, result, _err = send_run(scenario, again)
        self.assertEqual((status, result["stopped"]["code"], again.sent), (8, "route_changed", []))

    def test_a_crashed_run_is_not_recorded_as_completed(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        transport.send = mock.Mock(side_effect=KeyError("boom"))
        with self.assertRaises(KeyError):
            send_run(scenario, transport)
        db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
        ended = json.loads(db.execute("SELECT detail FROM run_events WHERE event = 'ended'").fetchone()[0])
        db.close()
        self.assertEqual(ended["reason"], "crashed: KeyError")

    def test_stdout_is_one_envelope_of_schema_mode_stop_caveats_spend_and_the_summary(self):
        scenario = Scenario(self)
        status, result, _err = send_run(scenario, FakeTransport(scenario.store))
        summary = {"groups", "stage2_outcomes", "categories", "stage4_outcomes", "stage4_reused", "worst_case_micro_usd", "cap_micro_usd"}
        envelope = {"schema": "chain_census.trial_c/1", "mode": "send", "stopped": None, "caveats": [], "spent_micro_usd": spent_in(scenario.store)}
        self.assertEqual((status, set(result["summary"]), result["summary"]["categories"], result["f5_events"]), (0, summary, 2, 25))
        self.assertEqual(json.loads(scenario.stdout), envelope | result["summary"])

    def test_an_error_is_retryable_only_with_exit_7_and_send_without_store_is_a_json_error(self):
        locked, usage, no_store = Scenario(self), Scenario(self), Scenario(self)
        held = store_mod.Store(locked.store)
        self.addCleanup(held.close)
        found = [send_run(locked, FakeTransport(locked.store)), usage.main(usage.argv("--send", "--store", usage.store))]
        found.append(no_store.main(no_store.argv("--send", "--provider", trial_c.STAGE2_TAG)))
        errors = [(status, json.loads(err)["error"]["code"], json.loads(err)["error"]["retryable"]) for status, _r, err in found]
        self.assertEqual(errors, [(7, "store_locked", True), (2, "send_needs_r1_marker", False), (2, "invalid_argument", False)])
        self.assertEqual((no_store.stdout, no_store.factory_calls), ("", []))

    def test_an_out_whose_folder_is_absent_or_not_writable_is_refused_before_any_read_or_store(self):
        found = []
        for name in ("absent", "read-only"):
            scenario = Scenario(self)
            folder = pathlib.Path(scenario.folder, name)
            if name == "read-only":
                folder.mkdir(mode=0o500)
                self.addCleanup(folder.chmod, 0o700)
            scenario.out = str(folder / "result.json")
            status, _result, err = send_run(scenario, FakeTransport(scenario.store))
            found.append((status, error_code(err), scenario.stdout, scenario.factory_calls, os.path.exists(scenario.store)))
        self.assertEqual(found, [(2, "invalid_argument", "", [], False)] * 2)

    def test_a_result_that_cannot_be_written_exits_8_named_and_a_rerun_reads_the_answers_back(self):
        scenario = Scenario(self)
        scenario.out = os.path.join(scenario.folder, "a-folder")
        os.mkdir(scenario.out)
        first = FakeTransport(scenario.store)
        status, _result, err = send_run(scenario, first)
        error, printed = json.loads(err)["error"], scenario.stdout
        scenario.out = os.path.join(scenario.folder, "result.json")
        again = FakeTransport(scenario.store)
        rerun = send_run(scenario, again)
        self.assertEqual((status, error["code"], error["retryable"], printed, bool(first.sent)), (8, "output_unwritten", False, "", True))
        self.assertIn("reads every answered request back at 0 USD", error["message"])
        self.assertEqual((rerun[0], again.sent, rerun[1]["mode"]), (0, [], "send"))

    def test_an_answer_whose_message_or_probabilities_have_another_shape_is_read_not_raised(self):
        message = [trial_c.model_content(body)[0] for body in (b'{"choices":[{"message":null}]}', b'{"choices":[{"message":"x"}]}')]
        shapes = (b'{"answers":[1]}', b'{"answers":{"passage_kind":{"probabilities":[1]}}}',
                  b'{"answers":{"passage_kind":{"probabilities":{"business_description":"0.9"}}}}')
        self.assertEqual(message, ["unparseable", "unparseable"])
        self.assertEqual({trial_c.verdict(body, QUESTIONS_ORDERS) for body in shapes}, {"unanswered"})

    def test_a_probability_past_floats_range_or_not_finite_is_unanswered_not_raised(self):
        spellings = (str(10**400).encode(), b"-" + str(10**400).encode(), b"1e999", b"NaN", b"Infinity")
        bodies = [jev().replace(b"0.9", spelled) for spelled in spellings]
        self.assertEqual([trial_c.verdict(body, QUESTIONS_ORDERS) for body in bodies], ["unanswered"] * len(spellings))

    def test_an_unanswered_verdict_is_not_reused(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
        unanswered = json.dumps({"answers": {"other": {}}, "usage": {"cost": 0.00001}}).encode()
        _status, result, _err = send_run(scenario, FakeTransport(scenario.store, stage4=unanswered))
        self.assertFalse(any("reused_from" in one for one in result["groups"][1]["stage4"]))

    def test_a_filing_the_issuer_files_with_a_lower_cik_never_enters_an_arm(self):
        joint = base.filing("joint", 999, helium_text(60), ciks=["999", "1001"])
        record = Stage3.group(self, Stage3.chain_for(self, [joint, *helium_filings(12)]))
        category = record["draws"][0]["categories"][0]
        self.assertEqual(record["excluded_co_filers"], ["999"])
        self.assertNotIn("999", category["category"] + category["near_negative"] + category["random_control"] + record["story_text"])


class Guards(unittest.TestCase):

    def test_the_cap_is_checked_again_before_the_retry(self):
        sender = Caps.sender(self, FakeTransport(None, statuses=[503, 200]), cap=15)
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.call("stage4", "g", "k1", b"{}", 10)
        self.assertEqual((stopped.exception.code, len(sender.transport.sent)), ("cost_cap_reached", 1))

    def test_a_failed_request_is_sent_again_by_a_later_call(self):
        sender = Caps.sender(self, FakeTransport(None, statuses=[400, 200]))
        outcomes = [sender.call("stage4", "g", "k1", b"{}", 10)[0] for _ in range(2)]
        self.assertEqual(outcomes, ["failed", "ok"])

    def test_a_success_resets_the_failure_streak(self):
        sender = Caps.sender(self, FakeTransport(None, statuses=[400, 200, 400, 400]))
        outcomes = [sender.call("stage4", "g", f"k{n}", b"{}", 10)[0] for n in range(4)]
        self.assertEqual(outcomes, ["failed", "ok", "failed", "failed"])

    def test_a_429_and_a_transport_failure_are_each_retried_once(self):
        class Dropping(FakeTransport):
            def send(self, endpoint, body):
                answer = super().send(endpoint, body)
                return store_mod.Answer(None, b"", "timeout") if len(self.sent) == 1 else answer

        limited = Caps.sender(self, FakeTransport(None, statuses=[429, 200]))
        dropped = Caps.sender(self, Dropping(None))
        outcomes = [sender.call("stage4", "g", "k1", b"{}", 10)[0] for sender in (limited, dropped)]
        self.assertEqual((outcomes, len(limited.transport.sent), len(dropped.transport.sent)), (["ok", "ok"], 2, 2))

    def test_the_sweep_writes_an_abandoned_row(self):
        sender = Caps.sender(self)
        sender.store.open_attempt("k1", "stage4", "g", b"{}", 30, "killed", CLOCK)
        sender.store.sweep(CLOCK)
        rows = sender.store.db.execute("SELECT event FROM attempt_events WHERE attempt_id = 'killed' ORDER BY event").fetchall()
        self.assertEqual(rows, [("abandoned",), ("opened",)])

    def test_a_transport_failure_closes_each_attempt_with_answered_and_finalised(self):
        class Dead(FakeTransport):
            def send(self, endpoint, body):
                super().send(endpoint, body)
                return store_mod.Answer(None, b"", "timeout")

        sender = Caps.sender(self, Dead(None))
        outcome = sender.call("stage4", "g", "k1", b"{}", 10)[0]
        rows = sender.store.db.execute("SELECT event, failure FROM attempt_events ORDER BY rowid").fetchall()
        failures = [failure for event, failure in rows if event == "answered"]
        self.assertEqual((outcome, [event for event, _f in rows], failures), ("failed", ["opened", "answered", "finalised"] * 2, ["timeout"] * 2))

    def test_a_run_starting_on_a_store_with_an_open_attempt_writes_it_abandoned(self):
        sender = Caps.sender(self)
        sender.store.open_attempt("k1", "stage4", "g", b"{}", 30, "killed", CLOCK)
        store_mod.Sender(sender.store, sender.transport, "run2", route(), lambda: CLOCK, lambda s: None).start({})
        rows = sender.store.db.execute("SELECT event FROM attempt_events WHERE attempt_id = 'killed' ORDER BY event").fetchall()
        self.assertEqual(rows, [("abandoned",), ("opened",)])

    def test_l9_already_over_refuses_a_later_run_at_its_start(self):
        sender = Caps.sender(self, FakeTransport(None, stage4=jev(cost=0.000201)))
        for n in range(store_mod.L9_AFTER - 1):
            sender.call("stage4", "g", f"k{n}", b"{}", 300)
        sender.store.open_attempt("k49", "stage4", "g", b"{}", 300, "last", CLOCK)
        sender.store.close_attempt("last", "k49", store_mod.Answer(200, jev(), None), {"outcome": "ok", "cost": 201, "model": None, "provider": None}, CLOCK)
        later = store_mod.Sender(sender.store, sender.transport, "run2", route(), lambda: CLOCK, lambda s: None)
        with self.assertRaises(store_mod.Stopped) as stopped:
            later.start({})
        self.assertEqual(stopped.exception.code, "l9_cost_over")

    def test_l9_reads_no_failed_attempt(self):
        sender = Caps.sender(self, FakeTransport(None, statuses=[400, 200]))
        sender.call("stage4", "g", "k1", b"{}", 300)
        sender.call("stage4", "g", "k2", b"{}", 300)
        self.assertEqual(sender.store.stage4_costs(), [10])

    def test_each_stage_2_body_sent_is_the_sealed_prompt_ordered_to_the_endpoint_tag(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        status, _result, _err = send_run(scenario, transport)
        bodies = [body for endpoint, body in transport.sent if endpoint == store_mod.STAGE2_ENDPOINT]
        expected = trial_c.stage2_body(trial_c.load_prompt(scenario.prompt), STORY, trial_c.STAGE2_TAG)
        orders = [json.loads(body)["provider"]["order"] for body in bodies]
        self.assertEqual((status, bodies, orders), (0, [expected] * trial_c.STAGE2_DRAWS, [["wafer/us"]] * trial_c.STAGE2_DRAWS))

    def test_each_draw_is_its_own_stage_2_request(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        send_run(scenario, transport)
        stage2 = [body for endpoint, body in transport.sent if endpoint == store_mod.STAGE2_ENDPOINT]
        self.assertEqual(len(stage2), trial_c.STAGE2_DRAWS)

    def test_a_near_negative_in_the_earlier_top_10_is_asked_not_reused(self):
        chain = Stage3.chain_for(self, helium_filings(12))
        top10 = [str(2100 + n) for n in range(trial_c.TOP)]
        source = chain.memory.add("g0:0:0", "g0", 0, frozenset({"helium"}), top10, None)
        source["verdicts"]["2100"] = "linked"
        category = {"text": "x", "tokens": ["helium"], "top10": top10, "category": [], "near_negative": ["2100"], "random_control": []}
        first = {"group_id": "g1", "t": 1, "text": STORY}
        requests = chain.stage4(first, [{"categories": [category]}], None)
        self.assertEqual([("reused_from" in one, one["arm"]) for one in requests], [(False, "near_negative")])

    def test_a_company_in_two_arms_is_carried_by_the_arm_first_then_its_rank_then_the_category(self):
        chain = Stage3.chain_for(self, helium_filings(12))

        def category(arm: list[str], near: list[str]) -> dict:
            return {"text": "x", "tokens": ["helium"], "top10": [], "category": arm, "near_negative": near, "random_control": []}

        draws = [{"categories": [category(["5", "6", "7", "9"], ["4"]), category(["8", "6", "4"], ["9"])]}]
        requests = chain.stage4({"group_id": "g1", "t": 1, "text": STORY}, draws, None)
        carried = {one["cik"]: (one["arm"], one["category"], one["rank"]) for one in requests}
        self.assertEqual((carried["9"], carried["4"], carried["6"], len(requests)), (("category", 0, 3), ("category", 1, 2), ("category", 0, 1), 6))

    def test_an_export_cut_before_a_listed_group_is_refused(self):
        scenario = Scenario(self)
        census(scenario.folder, helium_filings(), at=base.EARLY)
        status, _result, err = scenario.main(scenario.argv())
        self.assertEqual((status, error_code(err)), (2, "census_before_groups"))

    def test_a_stage_4_body_over_its_ceiling_is_not_sent(self):
        scenario = Scenario(self)
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        with mock.patch.object(trial_c, "STAGE4_CEILING", 1):
            _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        self.assertEqual({one["outcome"] for one in result["groups"][0]["stage4"]}, {"per_call_ceiling"})

    def test_send_refuses_a_missing_question_seal_an_unpinned_or_long_provider_and_a_replay(self):
        scenario = Scenario(self)
        path = scenario.marker()
        base_argv = ["--send", "--store", scenario.store, "--r1-marker", path]
        no_questions = [a for a in scenario.argv(*base_argv, "--provider", "p") if a not in ("--question-seal", scenario.questions)]
        cases = [no_questions, scenario.argv(*base_argv, "--provider", trial_c.UNPINNED),
                 scenario.argv(*base_argv, "--provider", "p" * 65), scenario.argv(*base_argv, "--provider", "p", "--stage2-replay", scenario.prompt)]
        with registered_marker(path):
            codes = [error_code(scenario.main(argv)[2]) for argv in cases]
        self.assertEqual(codes, ["invalid_argument", "provider_missing", "invalid_argument", "invalid_argument"])
        self.assertEqual(scenario.factory_calls, [])

    def test_the_story_text_and_oracle_arms_leave_out_the_excluded_companies(self):
        chain = Stage3.chain_for(self, [base.filing("issuer", 1001, helium_text(60)), *helium_filings(12)])
        first = {"group_id": "g1", "t": probe.micros(T), "observed_at": T, "text": STORY}
        record = chain.group(first, "category", None, {}, {"g1": "helium"})
        self.assertNotIn("1001", record["story_text"] + record["oracle"])

    def test_a_group_whose_worst_case_does_not_fit_sends_nothing(self):
        scenario = Scenario(self)
        transport = FakeTransport(scenario.store)
        with mock.patch.object(trial_c, "STAGE4_GROUP_CALLS", store_mod.CAP_MICROS):
            status, result, _err = send_run(scenario, transport)
        self.assertEqual((status, result["stopped"]["code"], transport.sent), (8, "cost_cap_reached", []))

    def test_a_state_over_13000_bytes_is_never_sent(self):
        chain = Stage3.chain_for(self, helium_filings(3))
        first = {"group_id": "g1", "text": "s" * (trial_c.STATE_LIMIT + 1)}
        self.assertEqual(chain.stage2(first, 0, {}, {}, None, {})["outcome"], "state_over_limit")

    def test_register_has_term_reads_only_sections_held_at_t(self):
        late = base.filing("late", 3000, "liquid helium", held_at=probe.stamp(probe.micros(T) + 1))
        chain = Stage3.chain_for(self, [late, base.filing("a", 5000, "argon")])
        chain.corpus.advance(probe.micros(T))
        self.assertFalse(trial_c.has_term(chain.corpus, ["liquid helium"]))

    def test_the_passage_sent_is_the_one_scoring_highest_for_the_tokens(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "We sell liquid helium to labs. " * 5
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)])
        chain.corpus.advance(probe.micros(T))
        self.assertIn("helium", trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium"]))

    def test_a_roster_name_in_a_keyword_is_flagged_in_a_group_run(self):
        answer = {"answer": "category", "categories": [{"text": "Users of liquid helium.", "keywords": [*KEYWORDS, "gasco7 holdings"]}]}
        record = Stage3.group(self, Stage3.chain_for(self, helium_filings(12)), answer=answer)
        self.assertEqual(record["draws"][0]["categories"][0]["roster_name_hits"], ["gasco7"])

    def test_every_cik_of_a_tagged_ticker_is_a_possible_issuer_outside_every_arm(self):
        text = "A helium plant stopped, says the operator (NYSE: GAS3). " + base.FILLER
        record = Stage3.group(self, Stage3.chain_for(self, helium_filings(12)), text=text)
        self.assertEqual(record["excluded"]["possible_issuer"], ["2003"])
        self.assertNotIn("2003", record["draws"][0]["categories"][0]["category"])

    def test_a_second_writer_of_one_store_is_refused(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        first = store_mod.Store(folder)
        self.addCleanup(first.close)
        with self.assertRaises(probe.Refused) as refused:
            store_mod.Store(folder)
        self.assertEqual(refused.exception.code, "store_locked")


def spent_in(store: str) -> int:
    opened = store_mod.Store(store)
    spent = opened.spent()
    opened.close()
    return spent


class RoutePins(unittest.TestCase):
    """F7: the stage-2 route, provider and price are read before every stage-2 send and pinned per store."""

    def test_each_stage_2_attempt_reads_the_route_list_first_and_records_provider_and_price(self):
        sender = Caps.sender(self, FakeTransport(None, statuses=[503, 200]))
        sender.call("stage2", "g", "k1", b"{}", 1_000)
        sender.call("stage4", "g", "k2", b"{}", 10)
        rows = sender.store.db.execute(
            "SELECT o.attempt_id, r.stage, o.pinned_provider, o.price_input, o.price_output, o.route_read FROM attempt_events o "
            "JOIN requests r ON r.idempotency_key = o.idempotency_key WHERE o.event = 'opened' ORDER BY o.rowid").fetchall()
        reads = {a: (f, p) for a, f, p in sender.store.db.execute("SELECT attempt_id, outcome, provider FROM attempt_events WHERE event = 'finalised'")}
        self.assertEqual([(stage, provider, pin_in, pin_out) for _a, stage, provider, pin_in, pin_out, _r in rows], [
            ("route", None, None, None), ("stage2", trial_c.STAGE2_TAG, 50_000, 480_000),
            ("route", None, None, None), ("stage2", trial_c.STAGE2_TAG, 50_000, 480_000), ("stage4", None, 42_000, None)])
        self.assertEqual([r for _a, stage, _p, _i, _o, r in rows if stage == "stage2"], [rows[0][0], rows[2][0]])
        self.assertEqual({reads[rows[0][0]], reads[rows[2][0]]}, {("ok", trial_c.STAGE2_PROVIDER)})

    def test_a_route_list_that_drops_the_provider_or_changes_the_slug_or_price_refuses_the_send(self):
        newer = "deepseek/deepseek-v4.1-flash-20261201"
        cases = {
            "route_changed": [listing(provider="Other Host"), listing(id="deepseek/deepseek-v5"), listing(canonical_slug=newer),
                              listing(endpoints=[endpoint_row(tag="wafer/eu")]), listing(endpoints=[endpoint_row(build=newer)]),
                              listing(endpoints=[{**endpoint_row(), "name": trial_c.STAGE2_MODEL}]), listing(endpoints=[endpoint_row(), endpoint_row()])],
            "price_changed": [listing(prompt="0.00000006"), listing(completion="0.00000049"), listing(prompt=None),
                              listing(prompt="1e999999"), listing(endpoints=[{**endpoint_row(), "pricing": "0.00000005"}])],
            "route_unread": [b"{}", b"not json", json.dumps({"data": {"id": store_mod.STAGE2_ROUTE}}).encode(), b"[" * store_mod.RESPONSE_LIMIT_BYTES],
        }
        seen = {}
        for code, bodies in cases.items():
            for body in bodies:
                sender = Caps.sender(self, FakeTransport(None, routes=body))
                with self.assertRaises(store_mod.Stopped) as stopped:
                    sender.call("stage2", "g", "k1", b"{}", 1_000)
                stages = sender.store.db.execute(
                    "SELECT r.stage, f.outcome FROM attempt_events o JOIN requests r ON r.idempotency_key = o.idempotency_key "
                    "LEFT JOIN attempt_events f ON f.attempt_id = o.attempt_id AND f.event = 'finalised' WHERE o.event = 'opened'").fetchall()
                seen.setdefault(code, []).append((stopped.exception.code, sender.transport.sent, stages))
        self.assertEqual(seen, {code: [(code, [], [("route", "failed")])] * len(bodies) for code, bodies in cases.items()})

    def test_a_route_list_without_a_canonical_slug_or_with_other_endpoints_at_other_prices_and_builds_is_sent(self):
        dearer = {"utc_start": 0, "utc_end": 1400, "prompt": "0.00000018", "completion": "0.00000072"}
        other = [endpoint_row("Other Host", "0.00000006", tag="other-host"), endpoint_row(prompt="0.00000019", completion="0.00000065", tag="wafer/mxfp4"),
                 endpoint_row("Third", tag="third", build="deepseek/deepseek-v4.1-flash-20261201", overrides=[dearer]), {"tag": "no-provider"}, "not an endpoint"]
        body = json.dumps({"data": {"id": store_mod.STAGE2_ROUTE, "endpoints": [*other, endpoint_row()]}}).encode()
        sender = Caps.sender(self, FakeTransport(None, routes=body))
        self.assertEqual((sender.call("stage2", "g", "k1", b"{}", 1_000)[0], len(sender.transport.sent)), ("ok", 1))

    def test_a_time_of_day_price_of_the_pinned_endpoint_other_than_the_registered_one_refuses_the_send(self):
        same = {"utc_start": 1400, "utc_end": 0, "prompt": "0.00000005", "completion": "0.00000048"}
        cases = {"dearer_input": [{**same, "prompt": "0.00000018"}], "cheaper_output": [same, {**same, "completion": "0.00000036"}],
                 "output_left_out": [{"utc_start": 0, "utc_end": 1400, "prompt": "0.00000005"}], "not_an_object": ["0.00000005"],
                 "not_a_list": same, "empty_object": {}, "empty_text": "", "number": 5, "equal": [same], "none_listed": [], "null": None}
        codes = {}
        for name, overrides in cases.items():
            sender = Caps.sender(self, FakeTransport(None, routes=listing(endpoints=[endpoint_row(overrides=overrides)])))
            try:
                codes[name] = sender.call("stage2", "g", "k1", b"{}", 1_000)[0]
            except store_mod.Stopped as stopped:
                codes[name] = stopped.code
        self.assertEqual(codes, {"dearer_input": "price_changed", "cheaper_output": "price_changed", "output_left_out": "price_changed",
                                 "not_an_object": "price_changed", "not_a_list": "price_changed", "empty_object": "price_changed", "empty_text": "price_changed",
                                 "number": "price_changed", "equal": "ok", "none_listed": "ok", "null": "price_changed"})

    def sent_or_stopped(self, body: bytes) -> str:
        sender = Caps.sender(self, FakeTransport(None, routes=body))
        try:
            return sender.call("stage2", "g", "k1", b"{}", 1_000)[0]
        except store_mod.Stopped as stopped:
            return stopped.code

    def test_the_wafer_us_endpoint_as_listed_2026_12_17_with_its_cache_read_price_and_zero_discount_is_sent(self):
        verdict = store_mod.route_verdict(LISTED_2026_12_17, route())
        self.assertEqual((verdict[0], verdict[2], self.sent_or_stopped(LISTED_2026_12_17)), (None, "Wafer", "ok"))

    def test_a_discount_of_the_pinned_endpoint_other_than_zero_refuses_the_send(self):
        cases = {"absent": None, "zero": 0, "zero_text": "0", "zero_float": 0.0, "listed": 0.3, "small_text": "0.0001",
                 "negative": -0.1, "null": "null", "word": "half", "boolean": True}
        codes = {}
        for name, value in cases.items():
            terms = {} if value is None else {"discount": None if value == "null" else value}
            codes[name] = self.sent_or_stopped(listing(endpoints=[endpoint_row(**terms)]))
        self.assertEqual(codes, {"absent": "ok", "zero": "ok", "zero_text": "ok", "zero_float": "ok", "listed": "price_discounted",
                                 "small_text": "price_discounted", "negative": "price_unparseable", "null": "price_unparseable",
                                 "word": "price_unparseable", "boolean": "price_unparseable"})

    def test_a_cache_read_price_above_the_prompt_price_refuses_the_send(self):
        cases = {"listed": "0.000000018", "zero": 0, "equal": "0.00000005", "equal_float": 5e-08, "above": "0.0000000501",
                 "dearer": "1e-7", "negative": "-0.000000001", "not_a_number": "NaN", "infinite": "Infinity", "list": ["0"]}
        codes = {name: self.sent_or_stopped(listing(endpoints=[endpoint_row(input_cache_read=value)])) for name, value in cases.items()}
        self.assertEqual(codes, {"listed": "ok", "zero": "ok", "equal": "ok", "equal_float": "ok", "above": "price_cache_above_prompt",
                                 "dearer": "price_cache_above_prompt", "negative": "price_unparseable", "not_a_number": "price_unparseable",
                                 "infinite": "price_unparseable", "list": "price_unparseable"})

    def test_any_other_pricing_term_of_the_pinned_endpoint_refuses_the_send_unless_it_is_zero(self):
        keys = ("request", "image", "web_search", "internal_reasoning", "input_cache_write", "audio", "a_term_not_yet_listed")
        expected = {0: "ok", "0": "ok", "0.000": "ok", "0.0000001": "price_extra_charged", 1: "price_extra_charged",
                    "1e999999": "price_extra_charged", "-1": "price_unparseable"}
        codes = {(key, value): self.sent_or_stopped(listing(endpoints=[endpoint_row(**{key: value})])) for key in keys for value in expected}
        self.assertEqual(codes, {(key, value): code for key in keys for value, code in expected.items()})

    def test_a_time_of_day_price_with_other_pricing_terms_is_held_to_the_same_rule(self):
        same = {"utc_start": 1400, "utc_end": 0, "prompt": "0.00000005", "completion": "0.00000048"}
        cases = {"cache_read_listed": {"input_cache_read": "0.000000018", "discount": 0}, "cache_read_above": {"input_cache_read": "0.00000006"},
                 "discounted": {"discount": 0.2}, "charged": {"request": "0.001"}, "unparseable": {"image": "free"}}
        codes = {name: self.sent_or_stopped(listing(endpoints=[endpoint_row(overrides=[{**same, **terms}])])) for name, terms in cases.items()}
        self.assertEqual(codes, {"cache_read_listed": "ok", "cache_read_above": "price_cache_above_prompt", "discounted": "price_discounted",
                                 "charged": "price_extra_charged", "unparseable": "price_unparseable"})

    def test_pricing_terms_of_endpoints_other_than_the_pinned_one_are_not_read(self):
        others = [endpoint_row(tag="deepinfra/fp8", discount=0.3, image="0.01", input_cache_read="1"), endpoint_row(tag="odd", request="free")]
        body = json.dumps({"data": {"id": store_mod.STAGE2_ROUTE, "endpoints": [*others, endpoint_row(input_cache_read="0.000000018", discount=0)]}}).encode()
        self.assertEqual(self.sent_or_stopped(body), "ok")

    def test_a_pricing_term_is_read_as_a_finite_decimal_of_at_least_zero(self):
        values = ["0.000000018", 0, 0.3, "-0", "1e999999", "-0.1", "NaN", "Infinity", "", "x", None, True, [], {}]
        read = [store_mod.term_of(v) for v in values]
        self.assertEqual([None if r is None else str(r) for r in read], ["1.8E-8", "0", "0.3", "-0", "1E+999999", None, None, None, None, None, None, None, None, None])

    def test_a_route_read_that_ends_inside_the_quiet_window_is_waited_out_and_read_again(self):
        now = [dt.datetime(2026, 6, 9, 12, 27, 59, tzinfo=dt.timezone.utc)]
        transport, sent_at = FakeTransport(None), []
        original = transport.send

        def slow(endpoint, body):
            if endpoint == store_mod.ROUTE_LIST_ENDPOINT:
                now[0] += dt.timedelta(seconds=45)
            else:
                sent_at.append(now[0])
            return original(endpoint, body)

        transport.send = slow
        store = store_mod.Store(tempfile.mkdtemp())
        self.addCleanup(lambda: shutil.rmtree(store.root, ignore_errors=True))
        self.addCleanup(store.close)
        def sleep(seconds: float) -> None:
            now[0] += dt.timedelta(seconds=seconds)

        sender = store_mod.Sender(store, transport, "run", route(), lambda: now[0], sleep)
        sender.start({})
        sender.call("stage2", "g", "k1", b"{}", 1_000)
        read = store.db.execute("SELECT route_read FROM attempt_events WHERE event = 'opened' AND route_read IS NOT NULL").fetchone()[0]
        self.assertEqual(([store_mod.quiet_wait(at) for at in sent_at], transport.route_reads, read), ([0.0], 2, "run-000002"))

    def test_a_route_list_read_that_fails_refuses_the_send(self):
        transport = FakeTransport(None)
        original = transport.send
        transport.send = lambda endpoint, body: (store_mod.Answer(503, listing(), None) if endpoint == store_mod.ROUTE_LIST_ENDPOINT
                                                 else original(endpoint, body))
        sender = Caps.sender(self, transport)
        with self.assertRaises(store_mod.Stopped) as stopped:
            sender.call("stage2", "g", "k1", b"{}", 1_000)
        self.assertEqual((stopped.exception.code, transport.sent), ("route_unread", []))

    def test_a_listed_price_is_read_as_whole_micro_usd_per_million_tokens(self):
        values = ["0.0000000505", "5.05e-08", 0.00000048, "0.00000000000005", "x", True, None, "1e999999"]
        self.assertEqual([store_mod.price_of(v) for v in values], [50_500, 50_500, 480_000, None, None, None, None, None])

    def test_a_rerun_with_another_provider_or_price_is_refused_before_any_send(self):
        scenario = Scenario(self)
        self.assertEqual(send_run(scenario, FakeTransport(scenario.store))[0], 0)
        other = FakeTransport(scenario.store, routes=listing(endpoints=[endpoint_row(tag="wafer/eu")]))
        path = scenario.marker()
        with registered_marker(path), mock.patch.object(trial_c, "STAGE2_TAG", "wafer/eu"):
            provider = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "wafer/eu", "--r1-marker", path), other)
        dearer = FakeTransport(scenario.store)
        with mock.patch.object(trial_c, "STAGE2_OUTPUT_PRICE", 490_000):
            price = send_run(scenario, dearer)
        renamed = FakeTransport(scenario.store, routes=listing(provider="Other Host"), stage2=chat(CATEGORY, provider="Other Host"))
        with mock.patch.object(trial_c, "STAGE2_PROVIDER", "Other Host"):
            name = send_run(scenario, renamed)
        codes = [(status, error_code(err)) for status, _result, err in (provider, price, name)]
        self.assertEqual((codes, other.sent, dearer.sent, renamed.sent, other.route_reads), ([(8, "pins_changed")] * 3, [], [], [], 0))

    def test_a_rerun_with_another_question_document_of_the_same_name_is_refused_before_any_send(self):
        scenario = Scenario(self)
        status, result, _err = send_run(scenario, FakeTransport(scenario.store))
        wire = trial_c.load_questions(scenario.questions)["wire"]
        resealed = json.loads(json.dumps(QUESTIONS))
        resealed["questions"][0]["instructions"] = "What kind of text is the passage?"
        scenario.questions = write_sealed(pathlib.Path(scenario.folder, "questions-2"), "ripple-link/test", {"ripple-link-test.json": json.dumps(resealed).encode(), **HEADING}, False)
        again = FakeTransport(scenario.store)
        with mock.patch.object(trial_c, "REGISTERED_QUESTIONS", {"ripple-link/test": digest_of(scenario.folder, "questions-2/SEAL-ripple-link-test.txt")}):
            rerun = send_run(scenario, again)
        self.assertEqual((rerun[0], rerun[2] and error_code(rerun[2]), again.sent, again.route_reads), (8, "pins_changed", [], 0))
        found = (status, result["questions_wire_sha256"], started_row(scenario)["questions_wire_sha256"])
        self.assertEqual(found, (0, hashlib.sha256(wire.encode()).hexdigest(), hashlib.sha256(wire.encode()).hexdigest()))

    def test_a_send_pinned_to_another_endpoint_than_the_registered_one_is_refused_before_any_socket(self):
        scenario = Scenario(self)
        path = scenario.marker()
        with registered_marker(path):
            status, result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "wafer/mxfp4", "--r1-marker", path))
        self.assertEqual((status, error_code(err), result, scenario.factory_calls), (2, "provider_unregistered", None, []))
        self.assertFalse(os.path.exists(scenario.store))

    def test_the_route_list_is_a_get_that_carries_no_body(self):
        response = mock.MagicMock(status=200)
        response.__enter__.return_value = response
        response.read.return_value = listing()
        transport = Transport.transport(self, None)
        transport._opener.open.side_effect = None
        transport._opener.open.return_value = response
        answer = transport.send(store_mod.ROUTE_LIST_ENDPOINT, b"ignored")
        request = transport._opener.open.call_args[0][0]
        self.assertEqual((request.get_method(), request.data, request.full_url), ("GET", None, store_mod.ROUTE_LIST_ENDPOINT))
        self.assertEqual((answer.status, request.get_header("Content-type")), (200, None))


class Resume(unittest.TestCase):
    """F8: a rerun reserves only what its group has left to send, so it finishes what fits."""

    def copy(self, store: str) -> str:
        target = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(target, ignore_errors=True))
        shutil.copytree(store, target, dirs_exist_ok=True)
        return target

    def rerun(self, scenario: Scenario, store: str, cap: int, transport: FakeTransport | None = None) -> tuple[int, dict, FakeTransport]:
        transport = transport or FakeTransport(store)
        path = scenario.marker()
        with registered_marker(path), mock.patch.object(store_mod, "CAP_MICROS", cap):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path), transport)
        return status, result, transport

    def test_a_fresh_group_reserves_every_call_at_its_ceiling_retried_once(self):
        scenario = Scenario(self)
        bound = trial_c.group_bound(trial_c.stage2_ceiling(trial_c.load_prompt(scenario.prompt)))
        short = self.rerun(scenario, os.path.join(scenario.folder, "short"), bound - 1)
        exact = self.rerun(scenario, os.path.join(scenario.folder, "exact"), bound)
        self.assertEqual([(s, (r["stopped"] or {}).get("code"), bool(t.sent)) for s, r, t in (short, exact)],
                         [(8, "cost_cap_reached", False), (0, None, True)])

    def test_a_rerun_near_the_cap_reads_its_finished_groups_back_and_completes(self):
        scenario = Scenario(self)
        self.assertEqual(send_run(scenario, FakeTransport(scenario.store))[0], 0)
        status, result, again = self.rerun(scenario, scenario.store, spent_in(scenario.store))
        self.assertEqual((status, result["stopped"], again.sent, len(result["groups"])), (0, None, [], 1))

    def test_a_rerun_of_a_group_stopped_in_stage_4_reserves_its_unanswered_requests_exactly(self):
        scenario = Scenario(self)
        stopped = send_run(scenario, FakeTransport(scenario.store, statuses=[200, 200, 200, 200, 200, 503, 503, 503]))
        self.assertEqual((stopped[0], stopped[1]["stopped"]["code"]), (8, "three_failed"))
        spent, before = spent_in(scenario.store), store_mod.Store(self.copy(scenario.store))
        _s, result, whole = self.rerun(scenario, self.copy(scenario.store), store_mod.CAP_MICROS)
        slots = [one for one in result["groups"][0]["stage4"] if one.get("outcome") in store_mod.OUTCOMES and not before.is_final(one["key"])]
        before.close()
        need = 2 * trial_c.STAGE4_CEILING * len(slots)
        self.assertGreater(len(slots), len({one["key"] for one in slots}))
        short = self.rerun(scenario, self.copy(scenario.store), spent + need - 1)
        exact = self.rerun(scenario, self.copy(scenario.store), spent + need)
        self.assertEqual([s for s, _r, _t in (short, exact)], [8, 0])
        self.assertEqual((short[1]["stopped"]["code"], short[2].sent, short[2].route_reads), ("cost_cap_reached", [], 0))
        self.assertEqual(exact[2].sent, whole.sent)

    def test_a_stop_inside_a_group_keeps_its_draws_and_answered_requests_and_reports_the_spend(self):
        scenario = Scenario(self)
        status, result, _err = send_run(scenario, FakeTransport(scenario.store, statuses=[200, 200, 200, 200, 200, 503, 503, 503]))
        stopped, printed = result["stopped"], json.loads(scenario.stdout)
        outcomes = collections.Counter(one.get("outcome") for one in stopped["group"]["stage4"])
        self.assertEqual((status, stopped["code"], result["groups"], printed["groups"], stopped["group"]["group_id"]), (8, "three_failed", [], 0, "g1"))
        self.assertEqual(([read["outcome"] for read in stopped["group"]["draws"]], outcomes["ok"], outcomes["failed"]), (["ok", "ok"], 3, 1))
        self.assertEqual((result["spent_micro_usd"], printed["spent_micro_usd"]), (spent_in(scenario.store), spent_in(scenario.store)))
        self.assertEqual(stopped["group"]["worst_case_micro_usd"], trial_c.summary([stopped["group"]])["worst_case_micro_usd"])
        self.assertEqual((printed["stopped"], stopped["message"]), ({"code": "three_failed", "message": stopped["message"], "group_id": "g1"}, "3 calls failed in a row"))

    def test_a_rerun_with_one_stage_2_draw_unanswered_reserves_that_draw_and_all_of_stage_4(self):
        scenario = Scenario(self)
        self.assertEqual(send_run(scenario, FakeTransport(scenario.store, statuses=[200, 503, 503]))[0], 0)
        spent = spent_in(scenario.store)
        ceiling = trial_c.stage2_ceiling(trial_c.load_prompt(scenario.prompt))
        need = 2 * ceiling + 2 * trial_c.STAGE4_GROUP_CALLS * trial_c.STAGE4_CEILING
        short = self.rerun(scenario, self.copy(scenario.store), spent + need - 1)
        exact = self.rerun(scenario, self.copy(scenario.store), spent + need)
        self.assertEqual([(s, (r["stopped"] or {}).get("code"), len(t.sent)) for s, r, t in (short, exact)][0], (8, "cost_cap_reached", 0))
        self.assertEqual((exact[0], [e for e, _b in exact[2].sent][:1]), (0, [store_mod.STAGE2_ENDPOINT]))


class Transport(unittest.TestCase):
    def keyed(self) -> store_mod.UrllibTransport:
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        key = pathlib.Path(folder, "key")
        key.write_text("sk-test\n", encoding="utf-8")
        key.chmod(0o600)
        return store_mod.UrllibTransport(store_mod.SendAuthority(store_mod.SendAuthority._seal, "0" * 64, PANEL_SHA, "pass"), lambda name: str(key))

    def transport(self, opened) -> store_mod.UrllibTransport:
        transport = Transport.keyed(self)
        transport._opener = mock.Mock()
        transport._opener.open.side_effect = opened
        return transport

    def test_the_transport_carrying_the_key_follows_no_redirect(self):
        handlers = [h for h in self.keyed()._opener.handlers if isinstance(h, urllib.request.HTTPRedirectHandler)]
        request = urllib.request.Request(store_mod.ROUTE_LIST_ENDPOINT, headers={"Authorization": "Bearer sk-test"})
        followed = [handlers[0].redirect_request(request, None, code, "", {}, "https://example.invalid/") for code in (301, 302, 303, 307, 308)]
        self.assertEqual(([type(h) for h in handlers], followed), ([store_mod._NoRedirect], [None] * 5))

    def test_a_broken_http_answer_is_a_failure_not_a_crash(self):
        answer = self.transport(http.client.IncompleteRead(b"")).send(store_mod.STAGE4_ENDPOINT, b"{}")
        self.assertEqual((answer.status, answer.failure), (None, "protocol"))

    def test_an_endpoint_this_file_does_not_name_is_refused(self):
        with self.assertRaises(probe.Refused) as refused:
            self.transport(AssertionError("no socket")).send("https://example.invalid/v1", b"{}")
        self.assertEqual(refused.exception.code, "invalid_argument")

    def test_an_answer_is_read_up_to_its_byte_limit(self):
        whole = b"x" * (store_mod.RESPONSE_LIMIT_BYTES + 1)
        response = mock.MagicMock(status=200)
        response.__enter__.return_value = response
        response.read.side_effect = lambda limit=-1: whole if limit < 0 else whole[:limit]
        transport = self.transport(None)
        transport._opener.open.side_effect = None
        transport._opener.open.return_value = response
        self.assertEqual(len(transport.send(store_mod.STAGE2_ENDPOINT, b"{}").body), store_mod.RESPONSE_LIMIT_BYTES)


# ---- the group list from B2's panel (amendment 2026-12-17 rows 18 and 20; answers 85.6, 86, 88.5) ----

E1_G2, E1_NOT_G2 = trial_b.INSIDE
OUTSIDE_ONE = trial_b.OUTSIDE[0]
CAT, NOT, UNSURE = "category", "not_category", "unsure"


def panel_row(group_id: str, stratum: str, roles: list[str], agents: tuple[str, str], pool: bool) -> dict:
    both = all(a == CAT for a in agents)
    return {"group_id": group_id, "stratum": stratum, "roles": roles, "agents": list(agents), "pool": pool, "reviewer": None, "reviewer_source": None, "both": both, "either": None, "flagged": None}


def rows_of(*spec: tuple[str, int, str, str, tuple[str, str]]) -> list[dict]:
    """(prefix, count, stratum, role, agents): pool groups are `registered` or `g2_not_e1`."""
    return [panel_row(f"{prefix}{n:03d}", stratum, [role], agents, role in trial_b.OWNER_POOL_ROLES) for prefix, count, stratum, role, agents in spec for n in range(count)]


def counted(rows: list[dict]) -> dict:
    more = [r for r in rows if trial_b.MORE in r["roles"]]
    counts = {"reading_i": sum(1 for r in rows if r["pool"] and r["both"]), "top_up_both": sum(1 for r in rows if trial_b.TOP_UP in r["roles"] and r["both"]),
              "b2_more_drawn": len(more) if more else None, "b2_more_both": sum(1 for r in more if r["both"]) if more else None}
    return counts | {"groups": counts["reading_i"] + counts["top_up_both"] + (counts["b2_more_both"] or 0)}


def write_panel(folder: str, rows: list[dict], block: str = "b2", result: dict | None = None, calibration: bool = False) -> tuple[str, str]:
    out = pathlib.Path(folder, "panel")
    out.mkdir(exist_ok=True)
    name = trial_b.PANEL_NAME_B2 if block == "b2" else trial_b.PANEL_NAME
    meta = {"type": "meta", "schema": trial_b.PANEL_SCHEMA, "name": name, "blocks": [block], "calibration": calibration, "verdict": "in_between"}
    path = out / "panel.ndjson"
    path.write_text("".join(json.dumps(line) + "\n" for line in [meta, *rows]), encoding="utf-8")
    done = {"schema": trial_b.SCHEMA, "command": "panel", "name": name, "block": block, "calibration": calibration, "decision": {"verdict": "in_between"},
            "trial_c": counted(rows), "files": {"panel.ndjson": hashlib.sha256(path.read_bytes()).hexdigest()}, **(result or {})}
    result_path = pathlib.Path(folder, "panel-result.json")
    result_path.write_text(json.dumps(done), encoding="utf-8")
    return str(path), str(result_path)


def write_phrases(folder: str, rows: list[dict], name: str = "lines", phrase=lambda g, n: f"makers of {g}") -> tuple[str, str]:
    paths = []
    for n in range(2):
        lines = ["# rubric link-pre/7"]
        lines += [f"{r['group_id']}\t{r['agents'][n]}\t{phrase(r['group_id'], n) if r['agents'][n] == CAT else 'T1'}\t{'an event' if r['agents'][n] == CAT else ''}\ta reason." for r in rows]
        path = pathlib.Path(folder, f"{name}-{n + 1}.tsv")
        path.write_text("\n".join(lines + ["# end"]) + "\n", encoding="utf-8")
        paths.append(str(path))
    return paths[0], paths[1]


def draw_phrases(folder: str, rows: list[dict]) -> list[tuple[str, str]]:
    """One pair for B2's draw, then one for the further draw when the panel holds it."""
    more = [r for r in rows if trial_b.MORE in r["roles"]]
    pairs = [write_phrases(folder, [r for r in rows if trial_b.MORE not in r["roles"]], name="b2-lines")]
    return pairs + ([write_phrases(folder, more, name="more-lines")] if more else [])


def groups_run(folder: str, rows: list[dict], pairs: list[tuple[str, str]] | None = None, out: str = "groups", **panel) -> tuple[int, dict | None, str]:
    panel_path, result_path = write_panel(folder, rows, **panel)
    argv = ["groups", "--panel", panel_path, "--panel-result", result_path, "--out", os.path.join(folder, out)]
    for pair in pairs or draw_phrases(folder, rows):
        argv += ["--phrases", *pair]
    stdout, stderr = io.StringIO(), io.StringIO()
    with redirect_stdout(stdout), redirect_stderr(stderr):
        status = trial_c.main(argv)
    return status, json.loads(stdout.getvalue()) if stdout.getvalue() else None, stderr.getvalue()


def group_lines(folder: str, out: str = "groups") -> tuple[dict, list[dict]]:
    lines = [json.loads(line) for line in pathlib.Path(folder, out, "groups.ndjson").read_text().splitlines()]
    return lines[0], lines[1:]


def by_digest(seed: str, ids) -> list[str]:
    return sorted(ids, key=lambda g: hashlib.sha256(f"{seed}{g}".encode()).hexdigest())


class GroupsFromB2(unittest.TestCase):

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(self.folder, ignore_errors=True))

    def test_trial_cs_groups_are_b2s_reading_i_top_up_and_further_groups_both_series_call_category(self):
        rows = rows_of(("in-cat-", 3, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("out-cat-", 2, OUTSIDE_ONE, trial_b.REGISTERED, (CAT, CAT)),
                       ("in-one-", 2, E1_NOT_G2, trial_b.REGISTERED, (CAT, NOT)), ("top-cat-", 2, E1_NOT_G2, trial_b.TOP_UP, (CAT, CAT)),
                       ("top-one-", 2, E1_NOT_G2, trial_b.TOP_UP, (NOT, CAT)), ("more-cat-", 1, E1_G2, trial_b.MORE, (CAT, CAT)),
                       ("more-one-", 3, E1_G2, trial_b.MORE, (CAT, UNSURE)), ("in-neg-", 70, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        category = {line["group_id"]: line["source"] for line in lines if line["label"] == "category"}
        expected = {**{f"in-cat-{n:03d}": "reading_i" for n in range(3)}, **{f"out-cat-{n:03d}": "reading_i" for n in range(2)},
                    **{f"top-cat-{n:03d}": "top_up_both" for n in range(2)}, "more-cat-000": "b2_more_both"}
        self.assertEqual((status, category), (0, expected))
        self.assertEqual((done["category"], done["negatives"], len(lines)), (8, 52, 60))

    def test_over_45_category_groups_take_45_by_link_c_1_digests_and_fill_15_negatives(self):
        rows = rows_of(("cat-", 50, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 30, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        taken = [line["group_id"] for line in lines if line["label"] == "category"]
        self.assertEqual((status, taken), (0, by_digest("link-c/1:", [f"cat-{n:03d}" for n in range(50)])[:45]))
        self.assertEqual((done["category_available"], done["category"], done["negatives"]), (50, 45, 15))

    def test_negatives_are_b2s_inside_pool_agreed_negatives_in_link_c_neg_1_digest_order(self):
        rows = rows_of(("cat-", 10, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 30, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)),
                       ("uu-", 30, E1_G2, trial_b.REGISTERED, (UNSURE, UNSURE)), ("differ-", 5, E1_G2, trial_b.REGISTERED, (UNSURE, NOT)),
                       ("out-neg-", 5, OUTSIDE_ONE, trial_b.REGISTERED, (NOT, NOT)), ("g2-neg-", 5, OUTSIDE_ONE, trial_b.G2_NOT_E1, (NOT, NOT)),
                       ("top-neg-", 5, E1_G2, trial_b.TOP_UP, (NOT, NOT)), ("more-neg-", 5, E1_G2, trial_b.MORE, (NOT, NOT)))
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        negatives = [line["group_id"] for line in lines if line["label"] == "not_category"]
        pool = [f"neg-{n:03d}" for n in range(30)] + [f"uu-{n:03d}" for n in range(30)]
        self.assertEqual((status, negatives), (0, by_digest("link-c-neg/1:", pool)[:50]))
        self.assertEqual(done["negatives_available"], 60)

    def test_an_inside_agreed_negative_the_reviewer_flags_category_or_unsure_is_no_control(self):
        rows = rows_of(("cat-", 10, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 30, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)),
                       ("uu-", 30, E1_G2, trial_b.REGISTERED, (UNSURE, UNSURE)))
        reviewed = {"neg-000": CAT, "neg-001": UNSURE, "uu-000": CAT, "uu-001": UNSURE, "neg-002": NOT, "uu-002": NOT}
        rows = [{**row, "reviewer": reviewed.get(row["group_id"]), "reviewer_source": "audit3" if row["group_id"] in reviewed else None} for row in rows]
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        negatives = [line["group_id"] for line in lines if line["label"] == "not_category"]
        pool = [g for g in [f"neg-{n:03d}" for n in range(30)] + [f"uu-{n:03d}" for n in range(30)] if g not in ("neg-000", "neg-001", "uu-000", "uu-001")]
        self.assertEqual((status, negatives), (0, by_digest("link-c-neg/1:", pool)[:50]))
        self.assertEqual((done["negatives_available"], done["negatives_reviewer_flagged"]), (56, 4))

    def test_reviewer_flags_that_leave_fewer_than_15_inside_negatives_exit_8(self):
        rows = rows_of(("cat-", 10, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 16, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        rows = [{**row, "reviewer": UNSURE if row["group_id"] in ("neg-003", "neg-007") else None} for row in rows]
        status, done, _err = groups_run(self.folder, rows)
        self.assertEqual((status, done["negatives"], done["negatives_reviewer_flagged"]), (8, 14, 2))

    def test_a_shortfall_of_negatives_is_written_whole_and_exits_8(self):
        rows = rows_of(("cat-", 10, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 12, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        self.assertEqual((status, done["shortfall"], len(lines)), (8, 38, 22))

    def test_below_15_inside_negatives_exits_8_and_fewer_than_60_groups_with_15_or_more_exits_0(self):
        outcomes = {}
        for negatives in (14, 15, 20):
            rows = rows_of(("cat-", 10, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", negatives, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
            status, done, _err = groups_run(self.folder, rows, out=f"n{negatives}")
            _meta, lines = group_lines(self.folder, f"n{negatives}")
            outcomes[negatives] = (status, len(lines), done["shortfall"])
        self.assertEqual(outcomes, {14: (8, 24, 36), 15: (0, 25, 35), 20: (0, 30, 30)})

    def test_every_b2_group_stays_and_further_groups_fill_to_45_in_their_link_c_1_order(self):
        rows = rows_of(("cat-", 40, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("more-", 10, E1_G2, trial_b.MORE, (CAT, CAT)),
                       ("neg-", 20, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        status, done, _err = groups_run(self.folder, rows)
        _meta, lines = group_lines(self.folder)
        taken = [line["group_id"] for line in lines if line["label"] == "category"]
        own = by_digest("link-c/1:", [f"cat-{n:03d}" for n in range(40)])
        further = by_digest("link-c/1:", [f"more-{n:03d}" for n in range(10)])[:5]
        union = set(by_digest("link-c/1:", own + [f"more-{n:03d}" for n in range(10)])[:45])
        self.assertEqual((status, taken, done["category_available"], done["negatives"]), (0, own + further, 50, 15))
        self.assertNotEqual(set(taken), union)

    def test_the_test_blocks_panel_or_its_result_is_refused_with_panel_not_b2(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        test_panel = groups_run(self.folder, rows, block="test", result={"block": "b2"})
        test_result = groups_run(self.folder, rows, out="other", result={"block": "test"})
        self.assertEqual([(s, error_code(e)) for s, _d, e in (test_panel, test_result)], [(2, "panel_not_b2"), (2, "panel_not_b2")])
        self.assertFalse(pathlib.Path(self.folder, "groups").exists() or pathlib.Path(self.folder, "other").exists())

    def test_a_panel_result_of_another_panel_file_or_other_counts_is_refused(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("top-", 1, E1_G2, trial_b.TOP_UP, (CAT, CAT)))
        other_file = groups_run(self.folder, rows, out="a", result={"files": {"panel.ndjson": "0" * 64}})
        other_counts = groups_run(self.folder, rows, out="b", result={"trial_c": {**counted(rows), "top_up_both": 0, "groups": 2}})
        other_kind = groups_run(self.folder, rows, out="c", result={"calibration": True})
        self.assertEqual([error_code(e) for _s, _d, e in (other_file, other_counts, other_kind)], ["panel_mismatch"] * 3)

    def test_a_panel_result_whose_files_is_no_object_is_refused_not_raised(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        found = [groups_run(self.folder, rows, out=f"o{n}", result={"files": files}) for n, files in enumerate((["panel.ndjson"], "panel.ndjson", 5))]
        self.assertEqual([(status, error_code(err)) for status, _d, err in found], [(2, "panel_mismatch")] * 3)

    def test_further_groups_beside_b2s_over_45_category_groups_are_refused(self):
        rows = rows_of(("cat-", 40, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("top-", 6, E1_G2, trial_b.TOP_UP, (CAT, CAT)),
                       ("more-", 1, E1_G2, trial_b.MORE, (NOT, NOT)), ("neg-", 20, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        refused = groups_run(self.folder, rows, out="a")
        at_cap = groups_run(self.folder, rows[:39] + rows[40:], out="b")
        self.assertEqual((refused[0], error_code(refused[2]), at_cap[0]), (2, "more_after_cap", 0))

    def test_the_oracle_file_holds_each_category_groups_two_phrases_and_the_run_reads_it(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 60, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        phrases = {("cat-000", 0): "makers of helium", ("cat-000", 1): "Makers of Helium", ("cat-001", 0): "buyers of ammonia", ("cat-001", 1): "fertiliser makers"}
        status, _done, _err = groups_run(self.folder, rows, [write_phrases(self.folder, rows, phrase=lambda g, n: phrases[(g, n)])])
        oracle = trial_c.read_oracle(os.path.join(self.folder, "groups", "oracle.ndjson"))
        self.assertEqual((status, oracle), (0, {"cat-000": "makers of helium", "cat-001": "buyers of ammonia; fertiliser makers"}))

    def test_a_category_group_a_series_gives_no_category_phrase_is_refused(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 5, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        one, two = write_phrases(self.folder, rows)
        lines = pathlib.Path(two).read_text().splitlines()
        pathlib.Path(two).write_text("\n".join(line.replace("cat-001\tcategory", "cat-001\tunsure") for line in lines) + "\n")
        missing = write_phrases(self.folder, rows[1:], name="short")
        codes = [error_code(groups_run(self.folder, rows, [pair], out=out)[2]) for pair, out in (((one, two), "a"), (missing, "b"))]
        self.assertEqual(codes, ["phrases_mismatch", "phrases_mismatch"])

    def test_the_further_draws_phrases_are_read_from_a_second_pair(self):
        b2 = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 60, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        more = rows_of(("more-", 1, E1_G2, trial_b.MORE, (CAT, CAT)))
        pairs = [write_phrases(self.folder, b2, name="b2"), write_phrases(self.folder, more, name="more")]
        alone = groups_run(self.folder, b2 + more, pairs[:1], out="a")
        both = groups_run(self.folder, b2 + more, pairs, out="b")
        self.assertEqual((error_code(alone[2]), both[0], both[1]["category"]), ("phrases_mismatch", 0, 3))

    def test_the_group_file_names_b2_and_link_pre_7_and_the_run_reads_it(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 59, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        groups_run(self.folder, rows)
        meta, groups = trial_c.read_groups(os.path.join(self.folder, "groups", "groups.ndjson"))
        self.assertEqual({k: meta[k] for k in ("block", "rubric", "calibration")}, B2_LABELS)
        self.assertEqual(collections.Counter(groups.values()), {"category": 1, "not_category": 59})

    def test_an_existing_output_is_refused_and_nothing_is_written_again(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 59, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        groups_run(self.folder, rows)
        before = pathlib.Path(self.folder, "groups", "groups.ndjson").read_bytes()
        status, _done, err = groups_run(self.folder, rows)
        self.assertEqual((status, error_code(err), pathlib.Path(self.folder, "groups", "groups.ndjson").read_bytes()), (2, "output_exists", before))

    def test_an_oracle_file_alone_in_the_output_is_refused_and_no_group_list_is_written(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 59, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        pathlib.Path(self.folder, "groups").mkdir()
        pathlib.Path(self.folder, "groups", "oracle.ndjson").write_text("", encoding="utf-8")
        status, _done, err = groups_run(self.folder, rows)
        self.assertEqual((status, error_code(err), pathlib.Path(self.folder, "groups", "groups.ndjson").exists()), (2, "output_exists", False))

    def test_the_group_lists_meta_names_the_panels_sha256_and_verdict(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 59, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        groups_run(self.folder, rows)
        meta, _lines = group_lines(self.folder)
        self.assertEqual((meta["panel_sha256"], meta["verdict"]), (digest_of(self.folder, "panel/panel.ndjson"), "in_between"))

    def edited_panel(self, rows: list[dict], edit, out: str, **panel) -> tuple[int, str]:
        """`groups` on a panel file whose lines `edit` changed after the result was written."""
        panel_path, result_path = write_panel(self.folder, rows, **panel)
        lines = [json.loads(line) for line in pathlib.Path(panel_path).read_text().splitlines()]
        pathlib.Path(panel_path).write_text("".join(json.dumps(line) + "\n" for line in edit(lines)), encoding="utf-8")
        argv = ["groups", "--panel", panel_path, "--panel-result", result_path, "--out", os.path.join(self.folder, out)]
        for pair in draw_phrases(self.folder, rows):
            argv += ["--phrases", *pair]
        err = io.StringIO()
        with redirect_stdout(io.StringIO()), redirect_stderr(err):
            status = trial_c.main(argv)
        return status, error_code(err.getvalue())

    def test_a_panel_file_of_another_schema_a_malformed_line_or_a_group_twice_is_refused(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 3, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        line = lambda lines, **changed: [lines[0], {**lines[1], **changed}, *lines[2:]]
        edits = {
            "schema": lambda lines: [{**lines[0], "schema": "chain_census.trial_b.panel/0"}, *lines[1:]],
            "type": lambda lines: [{**lines[0], "type": "row"}, *lines[1:]],
            "roles": lambda lines: line(lines, roles=None),
            "pool": lambda lines: line(lines, pool="yes"),
            "both": lambda lines: line(lines, both=None),
            "group_id": lambda lines: line(lines, group_id=7),
            "one_agent": lambda lines: line(lines, agents=[CAT]),
            "agent_label": lambda lines: line(lines, agents=[CAT, "maybe"]),
            "twice": lambda lines: [*lines, lines[1]],
        }
        codes = {name: self.edited_panel(rows, edit, name) for name, edit in edits.items()}
        expected = {"schema": "input_schema_mismatch", "type": "input_schema_mismatch"} | {name: "input_unparseable" for name in list(edits)[2:]}
        self.assertEqual(codes, {name: (2, code) for name, code in expected.items()})

    def test_a_panel_line_without_the_reviewers_field_or_with_another_value_is_refused(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 3, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        dropped = lambda lines: [lines[0], lines[1], {k: v for k, v in lines[2].items() if k != "reviewer"}, *lines[3:]]
        other = lambda lines: [lines[0], lines[1], {**lines[2], "reviewer": "maybe"}, *lines[3:]]
        failed = lambda lines: [lines[0], lines[1], {**lines[2], "reviewer": "failed"}, *lines[3:]]
        codes = [self.edited_panel(rows, edit, out) for edit, out in ((dropped, "a"), (other, "b"))]
        self.assertEqual(codes, [(2, "input_unparseable")] * 2)
        self.assertEqual(self.edited_panel(rows, failed, "c")[1], "panel_mismatch")

    def test_a_b2_panel_named_for_link_pre_6_or_of_two_blocks_is_refused_with_panel_not_b2(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        named_6 = self.edited_panel(rows, lambda lines: [{**lines[0], "name": trial_b.PANEL_NAME}, *lines[1:]], "a")
        two_blocks = self.edited_panel(rows, lambda lines: [{**lines[0], "blocks": ["test", "b2"]}, *lines[1:]], "b")
        self.assertEqual([named_6, two_blocks], [(2, "panel_not_b2")] * 2)

    def test_a_panel_result_of_another_command_is_refused(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        status, _done, err = groups_run(self.folder, rows, result={"command": "draw"})
        self.assertEqual((status, error_code(err)), (2, "input_schema_mismatch"))

    def test_a_phrase_file_absent_malformed_labelling_a_group_twice_or_with_a_blank_phrase_is_refused(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 2, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        one, two = write_phrases(self.folder, rows)
        text = pathlib.Path(two).read_text()
        cases = {
            "absent": None,
            "four_fields": text.replace("\ta reason.\n", "\n", 1),
            "no_label": text.replace("\tnot_category\t", "\tmaybe\t", 1),
            "twice": text + text.splitlines()[1] + "\n",
            "blank": text.replace("\tmakers of cat-000\t", "\t  \t"),
        }
        codes = {}
        for name, changed in cases.items():
            path = pathlib.Path(self.folder, f"{name}.tsv")
            if changed is not None:
                path.write_text(changed, encoding="utf-8")
            status, _done, err = groups_run(self.folder, rows, [(one, str(path))], out=name)
            codes[name] = (status, error_code(err))
        expected = {"absent": (4, "input_absent"), "four_fields": (2, "input_unparseable"), "no_label": (2, "input_unparseable"),
                    "twice": (2, "input_unparseable"), "blank": (2, "phrases_mismatch")}
        self.assertEqual(codes, expected)

    def test_phrase_files_hold_the_panels_groups_of_their_draw_with_the_panels_labels(self):
        rows = rows_of(("cat-", 2, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("one-", 1, E1_G2, trial_b.REGISTERED, (CAT, NOT)),
                       ("neg-", 58, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        one, two = write_phrases(self.folder, rows)
        relabelled = pathlib.Path(self.folder, "relabelled.tsv")
        relabelled.write_text(pathlib.Path(one).read_text().replace("neg-000\tnot_category\tT1\t\t", "neg-000\tcategory\tmakers\tan event\t"), encoding="utf-8")
        short = write_phrases(self.folder, rows[:2], name="short")
        cases = {"relabelled": [(str(relabelled), two)], "two_of_61": [short], "series_swapped": [(two, one)], "extra_pair": [(one, two), (one, two)]}
        codes = {name: error_code(groups_run(self.folder, rows, pairs, out=name)[2]) for name, pairs in cases.items()}
        self.assertEqual(codes, dict.fromkeys(cases, "phrases_mismatch"))

    def test_a_phrase_is_read_without_its_surrounding_spaces(self):
        rows = rows_of(("cat-", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)), ("neg-", 59, E1_NOT_G2, trial_b.REGISTERED, (NOT, NOT)))
        groups_run(self.folder, rows, [write_phrases(self.folder, rows, phrase=lambda g, n: "  makers of helium " if n else "makers of helium")])
        self.assertEqual(trial_c.read_oracle(os.path.join(self.folder, "groups", "oracle.ndjson")), {"cat-000": "makers of helium"})


class GroupsFromTrialBsPanel(unittest.TestCase):
    """`trial_b.py panel`'s own output on `test_trial_b`'s synthetic B2 draw: 68 groups both series
    call `category` inside E1, the rest `not_category`."""

    inputs = tb.B2Panel.inputs
    panel_with = tb.B2MorePanel.panel_with

    def setUp(self):
        tb.B2MorePanel.setUp(self)

    def read(self, more, out: str) -> tuple[int, dict | None, str]:
        self.inputs()
        done = self.panel_with(more, out)
        result = pathlib.Path(self.folder, f"{out}.json")
        result.write_text(json.dumps(done), encoding="utf-8")
        rows = [json.loads(line) for line in pathlib.Path(self.folder, out, "panel.ndjson").read_text().splitlines()[1:]]
        argv = ["groups", "--panel", str(pathlib.Path(self.folder, out, "panel.ndjson")), "--panel-result", str(result), "--out", str(pathlib.Path(self.folder, f"{out}-groups"))]
        argv += ["--phrases", *write_phrases(self.folder, rows, name=out)]
        stdout, stderr = io.StringIO(), io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            status = trial_c.main(argv)
        return status, json.loads(stdout.getvalue()) if stdout.getvalue() else None, stderr.getvalue()

    def test_b2s_panel_gives_45_of_its_68_category_groups_and_15_inside_agreed_negatives(self):
        status, done, _err = self.read(None, "panel")
        self.assertEqual((status, done["trial_c"]["groups"], done["category"], done["negatives"], done["negatives_available"]), (0, 68, 45, 15, 132))

    def test_further_groups_read_beside_b2s_68_category_groups_are_refused(self):
        status, _done, err = self.read(self.more_files, "panel-more")
        self.assertEqual((status, error_code(err)), (2, "more_after_cap"))


def started_row(scenario: Scenario) -> dict:
    db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
    started = json.loads(db.execute("SELECT detail FROM run_events WHERE event = 'started'").fetchone()[0])
    db.close()
    return started


def panel_result(scenario: Scenario, marker: dict, decided: dict | None = None, **changed) -> str:
    """The `trial_b.py panel` result a fallback marker names: B2's, of its panel and verdict, R-1 in between, F-1 report."""
    verdict = {"verdict": marker.get("b2_verdict"), "r1": "in_between", "g2_killed": False, "next": "owner_chooses", "f1": "report", **(decided or {})}
    result = {"schema": trial_b.SCHEMA, "command": "panel", "block": "b2", "files": {"panel.ndjson": marker.get("panel_sha256")}, "decision": verdict, **changed}
    path = pathlib.Path(scenario.folder, "panel-result.json")
    path.write_text(json.dumps(result, sort_keys=True), encoding="utf-8")
    return str(path)


def fallback_marker(scenario: Scenario, rewrite: bool = True, decision: dict | None = None, result: dict | None = None, **changed) -> str:
    """The owner's E1 marker naming its panel result (`scenario.panel_result`); the scenario's group
    list is rewritten with B2's verdict unless told not to."""
    marker = {"schema": store_mod.R1_MARKER_SCHEMA, "r1": "fallback_E1", "block": "b2", "b2_verdict": "in_between", "owner_choice": "E1", "panel_sha256": PANEL_SHA}
    marker |= {key: value for key, value in changed.items() if key in marker}
    scenario.panel_result = panel_result(scenario, marker, decision, **(result or {}))
    marker |= {"panel_result_sha256": digest_of(scenario.folder, "panel-result.json"), **changed}
    if rewrite:
        _meta, groups = trial_c.read_groups(scenario.groups)
        groups_file(scenario.folder, groups, verdict=marker["b2_verdict"])
    path = pathlib.Path(scenario.folder, "r1-fallback.json")
    path.write_text(json.dumps(marker, sort_keys=True), encoding="utf-8")
    return str(path)


class FallbackE1(unittest.TestCase):
    """Answers 80.2, 85.5 and 88.6: the owner's E1 after B2's in between or `cannot_discriminate`."""

    def fallback(self, scenario: Scenario, **changed) -> str:
        return fallback_marker(scenario, **changed)

    def send(self, scenario: Scenario, path: str, transport: FakeTransport | None = None, *more: str) -> tuple[int, dict | None, str]:
        with registered_marker(path):
            return scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path, *more), transport or FakeTransport(scenario.store))

    def test_e1_after_b2s_in_between_or_cannot_discriminate_sends_with_no_r1g_and_every_record_says_e1_recall_not_established(self):
        outcomes = []
        for verdict in ("in_between", "cannot_discriminate"):
            scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
            status, result, _err = self.send(scenario, self.fallback(scenario, b2_verdict=verdict))
            records = [r.get("caveats") for r in result["groups"]]
            outcomes.append((status, result["caveats"], records, started_row(scenario)["caveats"], json.loads(scenario.stdout)["caveats"]))
        caveat = ["E1 recall not established"]
        self.assertEqual(outcomes, [(0, caveat, [caveat, caveat], caveat, caveat)] * 2)

    def test_a_fallback_on_not_readable_a_kill_a_pass_the_test_block_or_another_choice_is_refused(self):
        codes = []
        for changed in ({"b2_verdict": "not_readable"}, {"b2_verdict": "kill"}, {"b2_verdict": "pass"}, {"b2_verdict": None},
                        {"block": "test"}, {"owner_choice": "E1+"}, {"owner_choice": "c"}):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, self.fallback(scenario, **changed))
            codes.append((status, error_code(err), scenario.factory_calls))
        self.assertEqual(codes, [(2, "r1_fallback_refused", [])] * 7)

    def test_a_fallback_marker_with_any_key_beyond_its_seven_is_refused_and_the_seven_send(self):
        found = []
        for extra in ({"r1g": "g2_killed"}, {"r1g": "g2_not_killed", "rubric": "link-pre/6"}, {"r1_both_agents": "pass"}, {"extra": "anything"}):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, self.fallback(scenario, **extra))
            found.append((status, error_code(err), scenario.factory_calls))
        scenario = Scenario(self)
        path = self.fallback(scenario)
        keys = set(json.loads(pathlib.Path(path).read_text()))
        status, _result, _err = self.send(scenario, path)
        self.assertEqual(found, [(2, "r1_fallback_refused", [])] * 4)
        self.assertEqual((keys, status), ({"schema", "r1", "block", "owner_choice", "b2_verdict", "panel_sha256", "panel_result_sha256"}, 0))

    def test_a_fallback_marker_unregistered_of_another_sha256_or_another_schema_is_refused(self):
        scenario = Scenario(self)
        path = self.fallback(scenario)
        argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path)
        with mock.patch.object(store_mod, "R1_MARKER_SHA256", None):
            unregistered = scenario.main(argv)
        with mock.patch.object(store_mod, "R1_MARKER_SHA256", "0" * 64):
            mismatch = scenario.main(argv)
        other_schema = self.send(scenario, self.fallback(scenario, schema="chain_census.trial_c.r1_marker/0"))
        codes = [error_code(err) for _s, _r, err in (unregistered, mismatch, other_schema)]
        self.assertEqual((codes, scenario.factory_calls), (["r1_marker_unregistered", "r1_marker_mismatch", "r1_marker_unparseable"], []))

    def test_a_marker_of_either_kind_naming_no_b2_panel_sha256_is_refused(self):
        fallback, passed = Scenario(self), Scenario(self)
        codes = []
        for scenario, path in ((fallback, self.fallback(fallback, panel_sha256=None)), (passed, passed.marker(panel_sha256="b2"))):
            status, _result, err = self.send(scenario, path)
            codes.append((status, error_code(err), scenario.factory_calls))
        self.assertEqual(codes, [(2, "r1_marker_no_panel", [])] * 2)

    def test_a_fallback_whose_b2_decision_kills_r1_or_f1_is_refused_even_under_cannot_discriminate(self):
        outcomes = {}
        for verdict, r1, f1 in (("cannot_discriminate", "kill", "report"), ("cannot_discriminate", "in_between", "kill"), ("cannot_discriminate", "kill", "kill"),
                                ("in_between", "in_between", "kill"), ("cannot_discriminate", "pass", "report"), ("cannot_discriminate", "in_between", "report")):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, self.fallback(scenario, b2_verdict=verdict, decision={"r1": r1, "f1": f1}))
            outcomes[(verdict, r1, f1)] = (status, error_code(err) if err else None, len(scenario.factory_calls))
        refused = (2, "r1_fallback_refused", 0)
        self.assertEqual(list(outcomes.values()), [refused] * 4 + [(0, None, 1)] * 2)

    def test_a_fallback_marker_naming_no_panel_result_or_a_send_without_it_is_refused(self):
        codes = []
        unnamed = Scenario(self)
        codes.append(self.send(unnamed, self.fallback(unnamed, panel_result_sha256=None)))
        without = Scenario(self)
        path = self.fallback(without)
        without.panel_result = None
        codes.append(self.send(without, path))
        absent = Scenario(self)
        path = self.fallback(absent)
        pathlib.Path(absent.panel_result).unlink()
        codes.append(self.send(absent, path))
        other = Scenario(self)
        path = self.fallback(other)
        edited = {**json.loads(pathlib.Path(other.panel_result).read_text()), "pool": 1}
        pathlib.Path(other.panel_result).write_text(json.dumps(edited), encoding="utf-8")
        codes.append(self.send(other, path))
        found = [(status, error_code(err)) for status, _r, err in codes]
        self.assertEqual(found, [(2, "r1_marker_no_panel_result"), (2, "send_needs_panel_result"), (4, "input_absent"), (2, "panel_result_mismatch")])

    def test_a_panel_result_of_another_panel_verdict_command_block_or_schema_or_without_a_decision_is_refused(self):
        codes = []
        for result, decision in (({"files": {"panel.ndjson": "0" * 64}}, None), ({}, {"verdict": "cannot_discriminate"}), ({"command": "draw"}, None),
                                 ({"block": "test"}, None), ({"schema": "chain_census.trial_b/0"}, None), ({}, {"r1": None}), ({}, {"f1": "other"}), ({"decision": None}, None)):
            scenario = Scenario(self)
            status, _r, err = self.send(scenario, self.fallback(scenario, decision=decision, result=result))
            codes.append((status, error_code(err), scenario.factory_calls))
        unparseable = Scenario(self)
        path = self.fallback(unparseable)
        pathlib.Path(unparseable.panel_result).write_text("not json", encoding="utf-8")
        marker = json.loads(pathlib.Path(path).read_text())
        pathlib.Path(path).write_text(json.dumps({**marker, "panel_result_sha256": digest_of(unparseable.folder, "panel-result.json")}), encoding="utf-8")
        status, _r, err = self.send(unparseable, path)
        self.assertEqual(codes + [(status, error_code(err), unparseable.factory_calls)], [(2, "panel_result_mismatch", [])] * 8 + [(2, "input_unparseable", [])])

    def test_a_pass_marker_still_sends_and_carries_no_caveat(self):
        scenario = Scenario(self)
        status, result, _err = send_run(scenario, FakeTransport(scenario.store))
        self.assertEqual((status, result["caveats"], ["caveats" in r for r in result["groups"]]), (0, [], [False]))


class PassMarker(unittest.TestCase):
    """Answer 85.9 (d): the pass marker records "pass (Trial B2, link-pre/7)"."""

    def test_a_pass_marker_lacking_any_one_pass_field_or_of_another_block_or_rubric_is_refused(self):
        codes = {}
        for key in store_mod.R1_MARKER_NEEDS:
            scenario = Scenario(self)
            status, _result, err = send_run(scenario, FakeTransport(scenario.store), marker={key: "other"})
            codes[key] = (status, error_code(err), scenario.factory_calls)
        self.assertEqual(codes, {key: (2, "r1_not_passed", []) for key in ("r1", "r1_both_agents", "r1_either_agent", "r1g", "block", "rubric")})

    def test_a_pass_marker_with_any_key_beyond_its_nine_is_refused(self):
        found = []
        for extra in ({"owner_choice": "E1"}, {"b2_verdict": "pass"}, {"extra": "anything"}):
            scenario = Scenario(self)
            found.append(self.send(scenario, scenario.marker(**extra)))
        self.assertEqual(found, [(2, "r1_not_passed", [])] * 3)

    def send(self, scenario: Scenario, path: str) -> tuple[int, str | None, list]:
        with registered_marker(path):
            status, _result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path))
        return status, error_code(err) if err else None, scenario.factory_calls

    def test_a_pass_whose_b2_decision_kills_f1_is_refused_r1_pass_refused_and_one_reporting_f1_sends(self):
        outcomes = {}
        for f1 in ("kill", "report"):
            scenario = Scenario(self)
            status, code, calls = self.send(scenario, scenario.marker(decision={"f1": f1}))
            outcomes[f1] = (status, code, len(calls))
        self.assertEqual(outcomes, {"kill": (2, "r1_pass_refused", 0), "report": (0, None, 1)})

    def test_a_pass_marker_naming_no_panel_result_or_a_send_without_it_is_refused(self):
        found = []
        unnamed = Scenario(self)
        found.append(self.send(unnamed, unnamed.marker(panel_result_sha256=None)))
        without = Scenario(self)
        path = without.marker()
        without.panel_result = None
        found.append(self.send(without, path))
        absent = Scenario(self)
        path = absent.marker()
        pathlib.Path(absent.panel_result).unlink()
        found.append(self.send(absent, path))
        other = Scenario(self)
        path = other.marker()
        edited = {**json.loads(pathlib.Path(other.panel_result).read_text()), "pool": 1}
        pathlib.Path(other.panel_result).write_text(json.dumps(edited), encoding="utf-8")
        found.append(self.send(other, path))
        self.assertEqual(found, [(2, "r1_marker_no_panel_result", []), (2, "send_needs_panel_result", []), (4, "input_absent", []), (2, "panel_result_mismatch", [])])

    def test_a_pass_panel_result_of_another_panel_command_block_or_schema_or_without_r1s_pass_is_refused(self):
        codes = []
        for result, decision in (({"files": {"panel.ndjson": "0" * 64}}, None), ({"command": "draw"}, None), ({"block": "test"}, None),
                                 ({"schema": "chain_census.trial_b/0"}, None), ({}, {"r1": "in_between"}), ({}, {"verdict": "cannot_discriminate"}),
                                 ({}, {"f1": None}), ({"decision": None}, None)):
            scenario = Scenario(self)
            codes.append(self.send(scenario, scenario.marker(decision=decision, result=result)))
        self.assertEqual(codes, [(2, "panel_result_mismatch", [])] * 8)

    def test_a_panel_result_whose_files_is_no_object_is_refused_not_raised(self):
        codes = []
        for files in (["panel.ndjson"], "panel.ndjson", 5):
            scenario = Scenario(self)
            codes.append(self.send(scenario, scenario.marker(result={"files": files})))
        self.assertEqual(codes, [(2, "panel_result_mismatch", [])] * 3)


def override_marker(scenario: Scenario, decision: dict | None = None, result: dict | None = None, **changed) -> str:
    """The owner's override marker (answer 92.1) naming its panel result, R-1 and F-1 killed; the group
    list is rewritten with the panel's verdict."""
    marker = {"schema": store_mod.R1_MARKER_SCHEMA, **store_mod.R1_OVERRIDE_NEEDS, "panel_verdict": "kill", "panel_sha256": PANEL_SHA}
    marker |= {key: value for key, value in changed.items() if key in marker}
    decided = {"verdict": marker["panel_verdict"], "r1": "kill", "g2_killed": True, "next": None, "f1": "kill", **(decision or {})}
    scenario.panel_result = panel_result(scenario, marker, decided, **(result or {}))
    marker |= {"panel_result_sha256": digest_of(scenario.folder, "panel-result.json"), **changed}
    _meta, groups = trial_c.read_groups(scenario.groups)
    groups_file(scenario.folder, groups, verdict=marker["panel_verdict"])
    path = pathlib.Path(scenario.folder, "r1-override.json")
    path.write_text(json.dumps(marker, sort_keys=True), encoding="utf-8")
    return str(path)


class OwnerOverride(unittest.TestCase):
    """Answer 92.1: Trial C on the rehearsal week whatever its panel decided, 88.11 reversed for that run."""

    def send(self, scenario: Scenario, path: str, panel: str = PANEL_SHA) -> tuple[int, dict | None, str]:
        with registered_marker(path), mock.patch.object(store_mod, "R1_OVERRIDE_PANEL_SHA256", panel):
            argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path)
            return scenario.main(argv, FakeTransport(scenario.store))

    def test_an_override_sends_after_a_kill_of_r1_and_f1_and_every_record_carries_the_verdicts_words(self):
        outcomes = {}
        for verdict, r1 in (("kill", "kill"), ("cannot_discriminate", "kill"), ("in_between", "in_between"), ("pass", "pass")):
            scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
            status, result, _err = self.send(scenario, override_marker(scenario, panel_verdict=verdict, decision={"r1": r1}))
            outcomes[verdict] = (status, result["caveats"], [r.get("caveats") for r in result["groups"]], started_row(scenario)["caveats"])
        words = {verdict: [f"E1 R-1 {said} on this week; Trial C run under owner answer 92.1"] for verdict, said in
                 (("kill", "killed"), ("cannot_discriminate", "could not discriminate"), ("in_between", "in between"), ("pass", "passed"))}
        self.assertEqual(outcomes, {verdict: (0, said, [said, said], said) for verdict, said in words.items()})

    def test_an_override_on_not_readable_or_of_another_answer_block_or_schema_is_refused_before_any_socket(self):
        found = []
        for changed in ({"panel_verdict": "not_readable"}, {"panel_verdict": None}, {"owner_answer": "92.2"}, {"owner_answer": None},
                        {"block": "test"}, {"r1": "override"}, {"schema": "chain_census.trial_c.r1_marker/0"}):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, override_marker(scenario, **changed))
            found.append((status, error_code(err), scenario.factory_calls))
        refused = (2, "r1_override_refused", [])
        self.assertEqual(found, [refused] * 5 + [(2, "r1_not_passed", []), (2, "r1_marker_unparseable", [])])

    def test_an_override_marker_with_any_key_beyond_its_seven_is_refused_and_the_seven_send(self):
        found = []
        for extra in ({"owner_choice": "E1"}, {"b2_verdict": "kill"}, {"rubric": "link-pre/7"}, {"extra": "anything"}):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, override_marker(scenario, **extra))
            found.append((status, error_code(err), scenario.factory_calls))
        scenario = Scenario(self)
        path = override_marker(scenario)
        status, _result, _err = self.send(scenario, path)
        keys = {"schema", "r1", "block", "owner_answer", "panel_verdict", "panel_sha256", "panel_result_sha256"}
        self.assertEqual((found, set(json.loads(pathlib.Path(path).read_text())), status), ([(2, "r1_override_refused", [])] * 4, keys, 0))

    def test_an_override_opens_the_rehearsal_panel_alone_not_b2s_or_any_other(self):
        scenario = Scenario(self)
        status, _result, err = self.send(scenario, override_marker(scenario), panel="0" * 64)
        self.assertEqual((status, error_code(err), scenario.factory_calls), (2, "r1_override_refused", []))
        self.assertEqual(store_mod.R1_OVERRIDE_PANEL_SHA256, "182dbfc4ce36e5439890c4a244584ead93c5bae6772b03d90b4ba8a0c169b0ea")

    def test_an_override_whose_panel_result_holds_another_verdict_or_panel_or_none_is_refused(self):
        found = []
        for decision, result in (({"verdict": "in_between"}, None), ({"r1": None}, None), (None, {"files": {"panel.ndjson": "0" * 64}}), (None, {"block": "test"})):
            scenario = Scenario(self)
            status, _result, err = self.send(scenario, override_marker(scenario, decision=decision, result=result))
            found.append((status, error_code(err), scenario.factory_calls))
        unnamed = Scenario(self)
        status, _result, err = self.send(unnamed, override_marker(unnamed, panel_result_sha256=None))
        self.assertEqual(found + [(status, error_code(err), unnamed.factory_calls)], [(2, "panel_result_mismatch", [])] * 4 + [(2, "r1_marker_no_panel_result", [])])

    def test_an_override_under_answer_93_2_is_refused_while_b2s_panel_is_unregistered(self):
        with mock.patch.object(store_mod, "R1_OVERRIDE_B2_PANEL_SHA256", None):
            scenario = Scenario(self)
            path = override_marker(scenario, owner_answer="93.2")
            with registered_marker(path):
                status, _result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path))
            self.assertEqual((status, error_code(err), scenario.factory_calls, store_mod.R1_OVERRIDE_B2_PANEL_SHA256), (2, "r1_override_unregistered", [], None))
            self.assertFalse(os.path.exists(scenario.store))

    def test_each_override_answer_opens_its_own_panel_alone_and_93_2_says_so_on_every_record(self):
        found = {}
        for answer, rehearsal, b2 in (("93.2", "f" * 64, PANEL_SHA), ("93.2", PANEL_SHA, "1" * 64), ("92.1", "f" * 64, PANEL_SHA)):
            scenario = Scenario(self)
            path = override_marker(scenario, owner_answer=answer)
            argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path)
            with registered_marker(path), mock.patch.object(store_mod, "R1_OVERRIDE_PANEL_SHA256", rehearsal), mock.patch.object(store_mod, "R1_OVERRIDE_B2_PANEL_SHA256", b2):
                status, result, err = scenario.main(argv, FakeTransport(scenario.store))
            found[(answer, b2 == PANEL_SHA)] = (status, [r["caveats"] for r in result["groups"]] if result else error_code(err))
        said = ["B2's decision kills R-1 and F-1 on this week; Trial C run under owner answer 93.2"]
        self.assertEqual(found, {("93.2", True): (0, [said]), ("93.2", False): (2, "r1_override_refused"), ("92.1", True): (2, "r1_override_refused")})

    def test_a_93_2_override_names_the_kills_of_b2s_decision_on_every_record_and_opens_on_a_kill_only(self):
        found = {}
        for case, verdict, decision in (("f1_only", "pass", {"r1": "pass", "f1": "kill"}), ("r1_g2_alive", "cannot_discriminate", {"r1": "kill", "f1": "report", "g2_killed": False}),
                                        ("both", "kill", {"r1": "kill", "f1": "kill"}), ("none", "in_between", {"r1": "in_between", "f1": "report"})):
            scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
            path = override_marker(scenario, owner_answer="93.2", panel_verdict=verdict, decision=decision)
            argv = scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", path)
            with registered_marker(path), mock.patch.object(store_mod, "R1_OVERRIDE_B2_PANEL_SHA256", PANEL_SHA):
                status, result, err = scenario.main(argv, FakeTransport(scenario.store))
            found[case] = (status, result["caveats"], [r["caveats"] for r in result["groups"]], started_row(scenario)["caveats"]) if result else (status, error_code(err), scenario.factory_calls)
        said = {case: [f"B2's decision kills {kills} on this week; Trial C run under owner answer 93.2"] for case, kills in (("f1_only", "F-1"), ("r1_g2_alive", "R-1"), ("both", "R-1 and F-1"))}
        expected = {case: (0, words, [words, words], words) for case, words in said.items()} | {"none": (2, "r1_override_refused", [])}
        self.assertEqual(found, expected)

    def test_an_override_sends_only_a_group_list_of_its_panel_and_verdict(self):
        scenario = Scenario(self)
        path = override_marker(scenario)
        groups_file(scenario.folder, {"g1": "category"}, verdict="pass")
        status, _result, err = self.send(scenario, path)
        self.assertEqual((status, error_code(err), scenario.factory_calls), (2, "groups_marker_mismatch", []))


class SentLabels(unittest.TestCase):
    """Answer 85.6: L2 compares stage 2 with B2's labels under `link-pre/7`, from the panel the R-1 marker names."""

    def test_send_refuses_a_group_list_not_written_from_b2s_panel_under_link_pre_7(self):
        codes = []
        for meta in ({"block": "test"}, {"rubric": "link-pre/6"}, {"calibration": True}, {"calibration": None}, {"block": None, "rubric": None, "calibration": None}):
            scenario = Scenario(self)
            groups_file(scenario.folder, {"g1": "category"}, **meta)
            status, _result, err = send_run(scenario, FakeTransport(scenario.store))
            codes.append((status, error_code(err), scenario.factory_calls))
        self.assertEqual(codes, [(2, "groups_not_b2", [])] * 5)

    def test_send_refuses_a_group_list_of_another_panel_or_verdict_than_the_r1_marker_names(self):
        codes = []
        for meta in ({"panel_sha256": None}, {"panel_sha256": "0" * 64}, {"verdict": None}, {"verdict": "in_between"}):
            scenario = Scenario(self)
            groups_file(scenario.folder, {"g1": "category"}, **meta)
            status, _result, err = send_run(scenario, FakeTransport(scenario.store))
            codes.append((status, error_code(err), scenario.factory_calls))
        self.assertEqual(codes, [(2, "groups_marker_mismatch", [])] * 4)

    def test_a_list_groups_wrote_from_a_calibration_panel_is_refused_at_send(self):
        scenario = Scenario(self)
        rows = rows_of(("g", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        status, _done, _err = groups_run(scenario.folder, [{**rows[0], "group_id": "g1"}], calibration=True)
        scenario.groups = os.path.join(scenario.folder, "groups", "groups.ndjson")
        sent, _result, err = send_run(scenario, FakeTransport(scenario.store), marker={"panel_sha256": digest_of(scenario.folder, "panel/panel.ndjson")})
        self.assertEqual((status, trial_c.read_groups(scenario.groups)[0]["calibration"], sent, error_code(err)), (8, True, 2, "groups_not_b2"))

    def test_a_list_groups_wrote_from_b2s_panel_sends_under_the_marker_naming_that_panel_and_records_its_sha256(self):
        scenario = Scenario(self)
        rows = rows_of(("g", 1, E1_G2, trial_b.REGISTERED, (CAT, CAT)))
        groups_run(scenario.folder, [{**rows[0], "group_id": "g1"}])
        scenario.groups = os.path.join(scenario.folder, "groups", "groups.ndjson")
        panel = digest_of(scenario.folder, "panel/panel.ndjson")
        marker = fallback_marker(scenario, rewrite=False, panel_sha256=panel)
        with registered_marker(marker):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", trial_c.STAGE2_TAG, "--r1-marker", marker, "--panel-result", scenario.panel_result), FakeTransport(scenario.store))
        labels = {**B2_LABELS, "panel_sha256": panel, "verdict": "in_between", "groups_sha256": digest_of(scenario.folder, "groups/groups.ndjson")}
        self.assertEqual((status, result["labels"], started_row(scenario)["groups_sha256"]), (0, labels, labels["groups_sha256"]))

    def test_a_rerun_on_one_store_with_another_group_list_stops_pins_changed_before_any_send(self):
        scenario = Scenario(self)
        self.assertEqual(send_run(scenario, FakeTransport(scenario.store))[0], 0)
        groups_file(scenario.folder, {"g1": "category"}, note="the same meta line and group, other bytes")
        again = FakeTransport(scenario.store)
        status, _result, err = send_run(scenario, again)
        self.assertEqual((status, error_code(err), again.sent, again.route_reads), (8, "pins_changed", [], 0))

    def test_a_send_records_b2s_link_pre_7_labels_and_a_dry_run_reads_any_list(self):
        scenario = Scenario(self)
        _status, sent, _err = send_run(scenario, FakeTransport(scenario.store))
        groups_file(scenario.folder, {"g1": "category"}, block="test", rubric="link-pre/6", calibration=True)
        status, dry, _err = scenario.main(scenario.argv())
        self.assertEqual({k: sent["labels"][k] for k in ("block", "rubric", "calibration")}, B2_LABELS)
        self.assertEqual((status, dry["labels"]["rubric"]), (0, "link-pre/6"))


class SmallSample(unittest.TestCase):
    """Amendment 2026-12-17 row 21 (4), answer 86: below 20 F-5 events every result is marked."""

    def test_send_needs_f5_events_and_refuses_a_negative_count(self):
        codes = []
        for events in (None, "-1"):
            scenario = Scenario(self)
            scenario.f5_events = events
            status, _result, err = send_run(scenario, FakeTransport(scenario.store))
            codes.append((status, error_code(err), scenario.factory_calls))
        self.assertEqual(codes, [(2, "invalid_argument", [])] * 2)

    def test_19_f5_events_mark_the_result_every_record_and_the_store_too_small_a_sample_and_20_do_not(self):
        outcomes = {}
        for events in ("19", "20"):
            scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
            scenario.f5_events = events
            status, result, _err = send_run(scenario, FakeTransport(scenario.store))
            started = started_row(scenario)
            outcomes[events] = (status, result["caveats"], [r.get("caveats", []) for r in result["groups"]], started["caveats"], started["f5_events"])
        small = ["too small a sample"]
        self.assertEqual(outcomes, {"19": (0, small, [small, small], small, 19), "20": (0, [], [[], []], [], 20)})


HASH = "a" * 64
OLDER = {"period": "2024-12-31", "text": None, "text_sha256": HASH}


def lost_story(name: str, seq: int, at: str = T) -> dict:
    return base.story(name, seq, f"{name} notes a plant. " + " ".join(f"{name}w{n}" for n in range(60)), at=at, major=0.5)


class LostFilers(unittest.TestCase):
    """`trial_c.py lost-filers`: per group, the filers whose newer description was held in (T, A]."""

    def lost(self, filings: list[dict], stories: list[dict] | None = None, at: str = base.END, rosters: list[dict] | None = None) -> tuple[int, dict | None, str]:
        stories = stories or [lost_story("g1", 1)]
        scenario = Scenario(self, stories=stories, filings=filings, groups={s["story_id"]: "category" for s in stories})
        census(scenario.folder, filings, at=at, rosters=rosters)
        self.inputs = {"window": scenario.window, "census": scenario.census, "groups": scenario.groups}
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(["lost-filers", "--window", scenario.window, "--census", scenario.census, "--groups", scenario.groups])
        return status, json.loads(out.getvalue()) if out.getvalue() else None, err.getvalue()

    def test_a_filer_whose_newer_description_was_held_between_t_and_a_is_lost(self):
        filings = [base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, held_at=base.LATER), base.filing("x-3002", 3002)]
        status, done, _err = self.lost(filings)
        row = done["groups"][0]
        self.assertEqual((status, row["lost"], row["lost_ciks"], row["lost_accessions"], row["other_textless"]), (0, 1, ["3001"], ["old-3001"], 0))
        self.assertEqual((row["corpus_size"], done["printed_is_description_at_a"], done["rung"]), (1, True, "held"))
        self.assertEqual(done["inputs_sha256"], {name: hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest() for name, path in self.inputs.items()})

    def test_a_newer_description_held_at_a_itself_is_lost_and_one_held_at_t_itself_is_not(self):
        at_a = self.lost([base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, held_at=base.END)])[1]
        at_t = self.lost([base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, held_at=T)])[1]
        self.assertEqual((at_a["groups"][0]["lost_ciks"], at_a["printed_is_description_at_a"]), (["3001"], True))
        self.assertEqual((at_t["groups"][0]["lost"], at_t["groups"][0]["corpus_size"]), (0, 1))

    def test_a_newer_filing_with_no_printed_text_is_no_description(self):
        textless = base.filing("new-3001", 3001, text=None, text_sha256=HASH, held_at=base.LATER)
        status, done, _err = self.lost([base.filing("old-3001", 3001, **OLDER), textless])
        row = done["groups"][0]
        self.assertEqual((status, row["lost"], row["other_textless"], done["printed_is_description_at_a"]), (0, 0, 1, False))

    def test_a_newer_filing_naming_the_filer_beside_a_lower_cik_counts_as_its_description(self):
        cofiled = base.filing("co-2999", 2999, held_at=base.LATER, ciks=["2999", "3001"])
        status, done, _err = self.lost([base.filing("old-3001", 3001, **OLDER), cofiled])
        self.assertEqual((status, done["groups"][0]["lost_ciks"]), (0, ["3001"]))

    def test_a_textless_best_whose_newer_description_was_held_by_t_unhashed_or_named_only_by_an_older_filing_is_no_loss(self):
        older_cofiling = base.filing("co-2999", 2999, period="2023-12-31", held_at=base.LATER, ciks=["2999", "3005"])
        filings = [base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, valid_at=base.LATER),
                   base.filing("old-3002", 3002, **{**OLDER, "text_sha256": None}), base.filing("new-3002", 3002, held_at=base.LATER),
                   base.filing("old-3004", 3004, **OLDER), base.filing("new-3004", 3004, held_at=T, valid_at=base.LATER),
                   base.filing("old-3005", 3005, **OLDER), base.filing("new-3005", 3005, valid_at=base.LATER), older_cofiling]
        status, done, _err = self.lost(filings)
        row = done["groups"][0]
        self.assertEqual((status, row["lost"], row["other_textless"], done["printed_is_description_at_a"]), (0, 0, 4, True))

    def test_a_printed_filing_held_after_a_is_no_loss_and_breaks_the_export_rule(self):
        filings = [base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, held_at="2026-06-09T00:00:00.000000Z")]
        status, done, _err = self.lost(filings)
        self.assertEqual((status, done["groups"][0]["lost"], done["printed_is_description_at_a"]), (0, 0, False))

    def test_each_group_is_read_at_its_own_t_and_the_summary_counts_groups_and_distinct_filers(self):
        stories = [lost_story("g1", 1), lost_story("g2", 2, at=base.shifted(86_400)), lost_story("g3", 3, at=base.shifted(3 * 86_400))]
        filings = [base.filing("old-3001", 3001, **OLDER), base.filing("new-3001", 3001, held_at=base.LATER)]
        status, done, _err = self.lost(filings, stories)
        rows = [(row["group_id"], row["lost"], row["other_textless"], row["corpus_size"], row["days_t_to_a"]) for row in done["groups"]]
        self.assertEqual((status, rows), (0, [("g1", 1, 0, 0, 6.5), ("g2", 1, 0, 0, 5.5), ("g3", 0, 0, 1, 3.5)]))
        self.assertEqual(done["summary"], {"groups": 3, "groups_with_lost": 2, "lost": 2, "lost_max": 1, "distinct_lost_filers": 1, "groups_issuer_lost": 0})

    def test_the_storys_own_issuer_among_the_lost_filers_is_reported(self):
        story = base.story("g1", 1, STORY, major=0.5)
        filings = [base.filing("old-1001", 1001, **OLDER), base.filing("new-1001", 1001, held_at=base.LATER)]
        status, done, _err = self.lost(filings, [story])
        self.assertEqual((status, done["groups"][0]["issuer_lost"], done["summary"]["groups_issuer_lost"]), (0, True, 1))

    def test_the_issuer_is_found_among_every_filer_of_a_lost_filing_not_its_lowest_cik_alone(self):
        story = base.story("g1", 1, STORY, major=0.5)
        cofiled = base.filing("old-1000", 1000, **OLDER, ciks=["1000", "1001"])
        status, done, _err = self.lost([cofiled, base.filing("new-1000", 1000, held_at=base.LATER)], [story])
        self.assertEqual((status, done["groups"][0]["lost_ciks"], done["groups"][0]["issuer_lost"]), (0, ["1000"], True))

    def test_the_issuer_is_read_on_the_roster_held_at_t_not_at_a(self):
        story = base.story("g1", 1, STORY, major=0.5)
        rosters = [base.roster(rows=[[1009, *ISSUER[1:]]]), base.roster(at=base.LATER, rows=[ISSUER])]
        filings = [base.filing("old-1001", 1001, **OLDER), base.filing("new-1001", 1001, held_at=base.LATER)]
        status, done, _err = self.lost(filings, [story], rosters=rosters)
        self.assertEqual((status, done["groups"][0]["lost_ciks"], done["groups"][0]["issuer_lost"]), (0, ["1001"], False))

    def test_an_export_cut_before_a_listed_group_is_refused_and_one_cut_at_its_t_is_read(self):
        status, done, err = self.lost([base.filing("x-3002", 3002)], at=base.EARLY)
        at_t = self.lost([base.filing("x-3002", 3002)], at=T)
        self.assertEqual((status, done, error_code(err)), (2, None, "census_before_groups"))
        self.assertEqual((at_t[0], at_t[1]["groups"][0]["days_t_to_a"]), (0, 0.0))


CONTACT = "Example Research desk@example.test"
ROBOTS_OPEN = b"User-agent: *\nDisallow: /private/\n"


class FakeListing:
    """Scripted GET answers by endpoint; records each endpoint and the attempt log as it stood then."""

    def __init__(self, folder: str, answers: dict[str, store_mod.Answer]):
        self.folder, self.answers, self.calls, self.log_at_call = folder, answers, [], []

    def __call__(self, env):
        store_mod.read_contact(env)
        return self

    def get(self, endpoint: str) -> store_mod.Answer:
        self.calls.append(endpoint)
        log = pathlib.Path(self.folder, trial_c.ATTEMPTS_FILE)
        self.log_at_call.append([json.loads(line)["event"] for line in log.read_text().splitlines()] if log.exists() else [])
        return self.answers[endpoint]


REGISTERED_ROW = (trial_c.STAGE2_PROVIDER, "0.00000005", "0.00000048", trial_c.STAGE2_TAG)


def listing_body(*endpoints: tuple[str, ...], build: str = trial_c.STAGE2_MODEL) -> bytes:
    """The route list as read 2026-12-17: no `canonical_slug`; each endpoint names the build after " | ".
    An endpoint is (provider, prompt, completion[, tag]), the tag the lower-cased provider unless given;
    with none given, the registered endpoint alone."""
    rows = [{**endpoint_row(name, prompt, completion, (tag or [name.lower()])[0], build), "supported_parameters": ["response_format", "structured_outputs", "max_tokens"]}
            for name, prompt, completion, *tag in endpoints or (REGISTERED_ROW,)]
    return json.dumps({"data": {"id": store_mod.STAGE2_ROUTE, "endpoints": rows}}).encode()


class RoutePrice(unittest.TestCase):
    """`trial_c.py route-price`: robots.txt, a pause, then the route list, with no key (answer 89.1)."""

    def setUp(self):
        self.folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(self.folder, ignore_errors=True))
        self.record = os.path.join(self.folder, "record")

    def read(self, listing: store_mod.Answer, robots: store_mod.Answer | None = None, contact: str | None = CONTACT) -> tuple[int, dict | None, str, FakeListing, list]:
        fake = FakeListing(self.record, {store_mod.ROBOTS_ENDPOINT: robots or store_mod.Answer(200, ROBOTS_OPEN, None), store_mod.ROUTE_LIST_ENDPOINT: listing})
        slept, out, err = [], io.StringIO(), io.StringIO()
        env = {store_mod.CONTACT_VARIABLE: contact}.get
        with redirect_stdout(out), redirect_stderr(err):
            status = trial_c.main(["route-price", "--record", self.record], env=env, clock=lambda: CLOCK, sleep=slept.append, transport_factory=fake)
        return status, json.loads(out.getvalue()) if out.getvalue() else None, err.getvalue(), fake, slept

    def test_robots_then_after_7_seconds_the_route_list_and_every_listed_price_in_micro_usd_per_mtok(self):
        body = listing_body(REGISTERED_ROW, ("Cheap", "0.0000000498", "0.0000001992"), ("Dear", "0.0000001", "0.0000005"),
                            ("Odd", "0.00000004", "0.000001"), ("Flat", "0.00000005", "0.0000001"))
        status, done, _err, fake, slept = self.read(store_mod.Answer(200, body, None))
        prices = {e["provider"]: (e["micro_usd_per_mtok"], e["at_registered_price"], e["at_or_below_registered"]) for e in done["endpoints"]}
        self.assertEqual((status, fake.calls, slept), (0, [store_mod.ROBOTS_ENDPOINT, store_mod.ROUTE_LIST_ENDPOINT], [7]))
        self.assertEqual(prices, {"Cheap": ([49_800, 199_200], False, True), "Dear": ([100_000, 500_000], False, False), "Flat": ([50_000, 100_000], False, True),
                                  "Odd": ([40_000, 1_000_000], False, False), "Wafer": ([50_000, 480_000], True, True)})
        self.assertEqual((done["lowest_at_or_below_registered"], done["slug_matches"], done["registered_micro_usd_per_mtok"]),
                         ({"provider": "Cheap", "tag": "cheap"}, True, [50_000, 480_000]))
        self.assertEqual((done["read_at"], done["listing_sha256"]), ("2026-06-09T12:10:00.000000Z", hashlib.sha256(body).hexdigest()))

    def test_each_get_is_opened_in_the_record_before_the_socket_and_closed_after_with_its_body(self):
        body = listing_body(("Cheap", "0.0000000498", "0.0000001992"))
        _status, _done, _err, fake, _slept = self.read(store_mod.Answer(200, body, None))
        lines = [json.loads(line) for line in pathlib.Path(self.record, trial_c.ATTEMPTS_FILE).read_text().splitlines()]
        self.assertEqual(fake.log_at_call, [["opened"], ["opened", "closed", "opened"]])
        self.assertEqual([(line["event"], line["endpoint"], line.get("status")) for line in lines],
                         [("opened", store_mod.ROBOTS_ENDPOINT, None), ("closed", store_mod.ROBOTS_ENDPOINT, 200),
                          ("opened", store_mod.ROUTE_LIST_ENDPOINT, None), ("closed", store_mod.ROUTE_LIST_ENDPOINT, 200)])
        self.assertEqual(pathlib.Path(self.record, f"{hashlib.sha256(body).hexdigest()}.body").read_bytes(), body)

    def test_a_robots_txt_disallowing_the_path_for_every_agent_stops_before_the_route_list(self):
        robots = store_mod.Answer(200, b"User-agent: *\nDisallow: /api/\n", None)
        status, done, err, fake, _slept = self.read(store_mod.Answer(200, listing_body(), None), robots)
        self.assertEqual((status, done, error_code(err), fake.calls), (8, None, "robots_disallowed", [store_mod.ROBOTS_ENDPOINT]))

    def test_no_robots_txt_allows_the_route_list_and_an_unread_one_stops_transient(self):
        absent = self.read(store_mod.Answer(200, listing_body(), None), store_mod.Answer(404, b"", None))
        failed = self.read(store_mod.Answer(200, listing_body(), None), store_mod.Answer(None, b"", "timeout"))
        self.assertEqual([(s, f.calls[-1]) for s, _d, _e, f, _sl in (absent, failed)], [(0, store_mod.ROUTE_LIST_ENDPOINT), (7, store_mod.ROBOTS_ENDPOINT)])
        self.assertEqual(error_code(failed[2]), "robots_unread")

    def test_a_route_list_asking_for_a_key_or_payment_is_reported_key_needed(self):
        codes = [self.read(store_mod.Answer(status, b"{}", None))[:3:2] for status in (401, 402, 403)]
        self.assertEqual([(s, error_code(e)) for s, e in codes], [(8, "key_needed")] * 3)

    def test_a_route_list_unanswered_or_without_endpoints_is_unread(self):
        cases = {"busy": store_mod.Answer(503, b"", None), "limited": store_mod.Answer(429, b"", None), "gone": store_mod.Answer(404, b"", None),
                 "no_list": store_mod.Answer(200, b'{"data": {}}', None)}
        codes = {name: self.read(answer)[:3:2] for name, answer in cases.items()}
        self.assertEqual({k: (s, error_code(e)) for k, (s, e) in codes.items()},
                         {"busy": (7, "route_unread"), "limited": (7, "route_unread"), "gone": (8, "route_unread"), "no_list": (8, "route_unread")})

    def test_a_robots_txt_answered_with_an_error_stops_before_the_route_list(self):
        reads = [self.read(store_mod.Answer(200, listing_body(), None), store_mod.Answer(status, b"", None)) for status in (503, 403)]
        self.assertEqual([(s, error_code(e), f.calls) for s, _d, e, f, _sl in reads], [(7, "robots_unread", [store_mod.ROBOTS_ENDPOINT]),
                                                                                    (8, "robots_unread", [store_mod.ROBOTS_ENDPOINT])])

    def test_a_robots_group_for_another_named_agent_does_not_stop_the_read(self):
        robots = store_mod.Answer(200, b"User-agent: bellwether\nDisallow: /api/\n\nUser-agent: *\nDisallow: /private/\n", None)
        status, done, _err, fake, _slept = self.read(store_mod.Answer(200, listing_body(), None), robots)
        self.assertEqual((status, done["robots_status"], fake.calls[-1]), (0, 200, store_mod.ROUTE_LIST_ENDPOINT))

    def test_the_read_time_is_stamped_before_the_route_lists_socket_and_each_line_is_synced(self):
        ticks = iter(range(60))
        synced = []
        fake = FakeListing(self.record, {store_mod.ROBOTS_ENDPOINT: store_mod.Answer(200, ROBOTS_OPEN, None),
                                         store_mod.ROUTE_LIST_ENDPOINT: store_mod.Answer(200, listing_body(), None)})
        clock = lambda: CLOCK + dt.timedelta(seconds=next(ticks))
        with redirect_stdout(io.StringIO()) as out, mock.patch.object(trial_c.os, "fsync", synced.append):
            status = trial_c.main(["route-price", "--record", self.record], env={store_mod.CONTACT_VARIABLE: CONTACT}.get, clock=clock, sleep=lambda s: None,
                                  transport_factory=fake)
        lines = [json.loads(line) for line in pathlib.Path(self.record, trial_c.ATTEMPTS_FILE).read_text().splitlines()]
        read_at = json.loads(out.getvalue())["read_at"]
        self.assertEqual((status, len(synced)), (0, 4))
        self.assertTrue(lines[1]["at"] < read_at < lines[2]["at"], (read_at, lines))

    def test_an_endpoint_without_a_provider_name_is_left_out_not_fatal(self):
        body = json.loads(listing_body())
        body["data"]["endpoints"].append({"tag": "nameless", "pricing": {"prompt": "0.00000001", "completion": "0.00000001"}})
        status, done, _err, _fake, _slept = self.read(store_mod.Answer(200, json.dumps(body).encode(), None))
        self.assertEqual((status, [e["tag"] for e in done["endpoints"]]), (0, [trial_c.STAGE2_TAG]))

    def test_the_listing_transport_follows_no_redirect(self):
        transport = store_mod.ListingTransport({store_mod.CONTACT_VARIABLE: CONTACT}.get)
        handlers = [type(h) for h in transport._opener.handlers if isinstance(h, urllib.request.HTTPRedirectHandler)]
        self.assertEqual(handlers, [store_mod._NoRedirect])

    def test_another_build_or_a_missing_parameter_is_reported_not_hidden(self):
        newer = "deepseek/deepseek-v4.1-flash-20261201"
        body = json.loads(listing_body(("Cheap", "0.0000000498", "0.0000001992"), build=newer))
        body["data"]["endpoints"][0]["supported_parameters"] = ["response_format"]
        listed = self.read(store_mod.Answer(200, json.dumps(body).encode(), None))[1]
        registered = json.loads(listing_body(("Cheap", "0.0000000498", "0.0000001992")))["data"]
        slug = self.read(store_mod.Answer(200, json.dumps({"data": {**registered, "canonical_slug": newer}}).encode(), None))[1]
        self.assertEqual((listed["slug_matches"], listed["listed_builds"], listed["endpoints"][0]["parameters_missing"]), (False, [newer], ["structured_outputs"]))
        self.assertEqual((slug["slug_matches"], slug["listed_canonical_slug"]), (False, newer))
        pinned = json.loads(listing_body())["data"]
        other_id = self.read(store_mod.Answer(200, json.dumps({"data": {**pinned, "id": "deepseek/deepseek-v5"}}).encode(), None))
        self.assertEqual((other_id[0], other_id[1]["slug_matches"], other_id[1]["verdict"]["stop"]), (8, False, "route_changed"))

    def test_one_provider_listed_twice_is_told_apart_by_tag_and_a_time_of_day_price_is_flagged(self):
        body = json.loads(listing_body(("Wafer", "0.00000005", "0.00000048"), ("Wafer", "0.00000019", "0.00000065"), ("Wafer", "0.00000005", "0.00000048")))
        for endpoint, tag in zip(body["data"]["endpoints"], ("wafer/us", "wafer/mxfp4", "wafer/eu")):
            endpoint["tag"] = tag
        body["data"]["endpoints"][0]["pricing"]["overrides"] = [{"utc_start": 0, "utc_end": 1400, "prompt": "0.0000001", "completion": "0.000001"}]
        done = self.read(store_mod.Answer(200, json.dumps(body).encode(), None))[1]
        rows = [(e["tag"], e["micro_usd_per_mtok"], e["price_overrides"], e["build"]) for e in done["endpoints"]]
        self.assertEqual(rows, [("wafer/eu", [50_000, 480_000], False, trial_c.STAGE2_MODEL), ("wafer/mxfp4", [190_000, 650_000], False, trial_c.STAGE2_MODEL),
                                ("wafer/us", [50_000, 480_000], True, trial_c.STAGE2_MODEL)])
        self.assertEqual(done["lowest_at_or_below_registered"], {"provider": "Wafer", "tag": "wafer/eu"})

    def test_the_verdict_is_the_sends_own_check_of_the_registered_endpoint_alone(self):
        timed = [{"utc_start": 0, "utc_end": 1400, "prompt": "0.0000001", "completion": "0.00000048"}]
        others = [("Wafer", "0.00000019", "0.00000065", "wafer/mxfp4"), ("Cheap", "0.00000001", "0.00000001")]
        bodies = {"registered": listing_body(REGISTERED_ROW, *others), "price": listing_body(("Wafer", "0.00000005", "0.00000049", "wafer/us"), *others),
                  "build": listing_body(REGISTERED_ROW, build="deepseek/deepseek-v4.1-flash-20261201"), "tag_missing": listing_body(*others),
                  "tag_twice": listing_body(REGISTERED_ROW, REGISTERED_ROW), "provider": listing_body(("Other", "0.00000005", "0.00000048", "wafer/us"))}
        overridden = json.loads(bodies["registered"])
        overridden["data"]["endpoints"][0]["pricing"]["overrides"] = timed
        bodies["time_of_day"] = json.dumps(overridden).encode()
        discounted = json.loads(bodies["registered"])
        discounted["data"]["endpoints"][0]["pricing"]["discount"] = 0.3
        bodies["discount"], bodies["listed_2026_12_17"] = json.dumps(discounted).encode(), LISTED_2026_12_17
        read, sent = {}, {}
        for name, body in bodies.items():
            status, done, _err, _fake, _slept = self.read(store_mod.Answer(200, body, None))
            read[name] = (status, done["verdict"]["stop"])
            sender = Caps.sender(self, FakeTransport(None, routes=body))
            try:
                sent[name] = (0, sender.call("stage2", "g", "k1", b"{}", 1_000) and None)
            except store_mod.Stopped as stopped:
                sent[name] = (8, stopped.code)
        self.assertEqual(read, {"registered": (0, None), "price": (8, "price_changed"), "build": (8, "route_changed"), "tag_missing": (8, "route_changed"),
                                "tag_twice": (8, "route_changed"), "provider": (8, "route_changed"), "time_of_day": (8, "price_changed"),
                                "discount": (8, "price_discounted"), "listed_2026_12_17": (0, None)})
        self.assertEqual(sent, read)

    def test_no_contact_stops_before_any_request(self):
        status, _done, err, fake, _slept = self.read(store_mod.Answer(200, listing_body(), None), contact=None)
        unaddressed = self.read(store_mod.Answer(200, listing_body(), None), contact="Example Research")
        bell = self.read(store_mod.Answer(200, listing_body(), None), contact="Example\x07Research desk@example.test")
        self.assertEqual((status, error_code(err), fake.calls, error_code(unaddressed[2]), unaddressed[3].calls), (2, "credential_contact_missing", [], "credential_contact_missing", []))
        self.assertEqual((bell[0], error_code(bell[2]), bell[3].calls), (2, "input_unparseable", []))

    def test_the_listing_socket_sends_a_get_with_the_contact_and_no_key_to_the_two_named_addresses_only(self):
        sent = []

        class Opened:
            status = 200

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self, limit):
                return b"{}"

        def opener_open(request, timeout):
            sent.append((request.get_method(), request.full_url, request.data, dict(request.header_items())))
            return Opened()

        transport = store_mod.ListingTransport({store_mod.CONTACT_VARIABLE: CONTACT, store_mod.KEY_FILE_VARIABLE: "/no/key"}.get)
        with mock.patch.object(transport._opener, "open", opener_open):
            transport.get(store_mod.ROUTE_LIST_ENDPOINT)
            with self.assertRaises(probe.Refused):
                transport.get(store_mod.STAGE2_ENDPOINT)
        self.assertEqual(sent, [("GET", store_mod.ROUTE_LIST_ENDPOINT, None, {"User-agent": CONTACT})])


if __name__ == "__main__":
    unittest.main()
