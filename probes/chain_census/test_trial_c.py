"""Tests of `trial_c.py` and `trial_c_store.py` on made-up fixtures; no network, no model.

Run: `python3 -B -m unittest discover -s probes/chain_census`. No gate runs them.
"""

from __future__ import annotations

import collections
import datetime as dt
import fractions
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
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import probe
import test_trial_a as base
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
KEYWORDS = ["helium", "liquid helium", "cryogenics", "superconducting magnet", "industrial gases"]
CATEGORY = {"answer": "category", "categories": [{"text": "Users of liquid helium.", "keywords": KEYWORDS}]}
NO_CATEGORY = {"answer": "no_category", "categories": []}
STORY = "Acme Widgets Inc (Nasdaq: ACME) says a helium plant stopped. Borealis Mining Corp agreed. " + base.FILLER
T = base.T
CLOCK = dt.datetime(2026, 6, 9, 12, 10, tzinfo=dt.timezone.utc)
GROUP_BOUND_FITS = 10_000_000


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
    seal = write_sealed(pathlib.Path(folder, "questions"), "ripple-link/test", {"ripple-link-test.json": json.dumps(QUESTIONS).encode()}, False)
    return seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()}


def helium_text(n: int) -> str:
    """`helium` n times in a section of 61 words, so the BM25 rank follows n alone."""
    return " ".join(["helium"] * n + ["cryogenics"] + ["other"] * (60 - n))


def helium_filings(count: int = 50, held: str = base.EARLY) -> list[dict]:
    """CIK 2000 + i holds `helium` (50 - i) times: rank i on a helium query."""
    return [base.filing(f"h{i}", 2000 + i, helium_text(50 - i), held_at=held) for i in range(count)]


def named_helium_filings(count: int = 50) -> list[dict]:
    """As `helium_filings`, each section opening with its filer's roster name, so masking changes it."""
    return [base.filing(f"h{i}", 2000 + i, f"Gasco{i} Holdings Inc. " + helium_text(50 - i)) for i in range(count)]


def census(folder: str, filings: list[dict], rows: list | None = None, at: str = base.END, version: str = trial_c.EXTRACT_VERSION) -> str:
    meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": at, "sets": ["production"], "options": base.OPTIONS, "extract_version": version}
    rosters = [base.roster(rows=rows or [ISSUER, NAMED, *[[2000 + i, f"Gasco{i} Holdings", f"GAS{i}", "NYSE"] for i in range(60)]])]
    lines = {"roster": len(rosters), "story": 0, "filing": len(filings)}
    return base.write_lines(folder, "census.ndjson", [meta, *rosters, *filings, {"type": "summary", "lines": lines}])


def groups_file(folder: str, groups: dict[str, str]) -> str:
    lines = [{"schema": trial_c.GROUPS_SCHEMA}, *({"group_id": g, "label": label} for g, label in groups.items())]
    return base.write_lines(folder, "groups.ndjson", lines)


def chat(content: dict | str, provider: str = "pinned-host", cost: float = 0.0002, **choice) -> bytes:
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


def listing(provider: str = "Pinned Host", prompt="0.0000000505", completion="0.00000048", **data) -> bytes:
    """A route list as OpenRouter's endpoints listing is believed to spell it (not verified at 0 USD)."""
    endpoint = {"provider_name": provider, "pricing": {"prompt": prompt, "completion": completion}}
    body = {"id": store_mod.STAGE2_ROUTE, "canonical_slug": trial_c.STAGE2_MODEL, "endpoints": [endpoint], **data}
    return json.dumps({"data": body}).encode()


def route(provider: str = "pinned-host") -> store_mod.Route:
    return store_mod.Route(trial_c.STAGE2_MODEL, provider, trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE, trial_c.STAGE4_INPUT_PRICE)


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

    def argv(self, *more: str) -> list[str]:
        return ["--window", self.window, "--census", self.census, "--groups", self.groups, "--prompt-seal", self.prompt,
                "--question-seal", self.questions, "--out", self.out, *more]

    def replay(self, answers: dict[tuple[str, int], dict]) -> str:
        lines = [{"group_id": g, "draw": d, "content": json.dumps(a)} for (g, d), a in answers.items()]
        return base.write_lines(self.folder, "replay.ndjson", lines)

    def marker(self, **changed) -> str:
        marker = {"schema": store_mod.R1_MARKER_SCHEMA, **store_mod.R1_MARKER_NEEDS, **changed}
        path = pathlib.Path(self.folder, "r1-pass.json")
        path.write_text(json.dumps(marker, sort_keys=True), encoding="utf-8")
        return str(path)

    def main(self, argv: list[str], transport=None) -> tuple[int, dict | None, str]:
        made = []

        def factory(authority, env):
            made.append(authority)
            return transport or FakeTransport(self.store)

        err = io.StringIO()
        with redirect_stdout(io.StringIO()), redirect_stderr(err):
            status = trial_c.main(argv, env=lambda name: None, clock=lambda: CLOCK, sleep=lambda s: None, transport_factory=factory)
        result = json.loads(pathlib.Path(self.out).read_text()) if os.path.exists(self.out) else None
        self.factory_calls = made
        return status, result, err.getvalue()


def registered_marker(path: str):
    return mock.patch.object(store_mod, "R1_MARKER_SHA256", hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest())


class PromptSeal(unittest.TestCase):

    def test_the_registry_holds_ripple_category_3s_seal_alone_as_the_registration_records_it(self):
        self.assertEqual(trial_c.REGISTERED_PROMPTS, {"ripple-category/3": "537333ee5e804c8d3a64eb0eb31e3d37c6ac0dcb75b5c2f6249b04776d92bd73"})

    def test_the_registry_holds_ripple_link_4s_seal_of_2026_12_11_alone_owner_answer_34(self):
        self.assertEqual(trial_c.REGISTERED_QUESTIONS, {"ripple-link/4": "a1addc0bf831bb5cde2951906835c6262ce5f808c05cde0dab334993410d266f"})

    def test_another_seal_named_ripple_link_4_is_refused_and_ripple_link_3_is_unregistered(self):
        with tempfile.TemporaryDirectory() as folder:
            seals = {}
            for name in ("ripple-link/4", "ripple-link/3"):
                seals[name] = write_sealed(pathlib.Path(folder, name.replace("/", "-")), name, {"q.json": json.dumps({**QUESTIONS, "name": name}).encode()}, False)
            codes = []
            for name, seal in seals.items():
                with self.assertRaises(probe.Refused) as refused:
                    trial_c.load_questions(seal)
                codes.append(refused.exception.code)
        self.assertEqual(codes, ["questions_mismatch", "questions_unregistered"])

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
            data = pathlib.Path(folder, "stage4", "q.json").read_bytes()
            seal = pathlib.Path(folder, "SEAL-loader.txt")
            seal.write_text(f"ripple-link/test seal\nsealed_at_utc 2026-06-01T00:00:00Z\n{hashlib.sha256(data).hexdigest()}  stage4/q.json\n", encoding="utf-8")
            doc = trial_c.load_questions(str(seal), {"ripple-link/test": hashlib.sha256(seal.read_bytes()).hexdigest()})
        self.assertEqual(doc["name"], "ripple-link/test")

    def test_a_seal_over_a_whole_folder_reads_the_one_json_beside_it_and_not_the_desk_files_below(self):
        desk = json.dumps({"pairs": []}).encode()
        files = {"q.json": json.dumps(QUESTIONS).encode(), "notes.md": b"labels", "desk/pairs.json": desk, "desk-a29/pairs.json": desk}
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
            seal = write_sealed(pathlib.Path(folder), "ripple-link/test", {"q.json": json.dumps(short).encode()}, False)
            with self.assertRaises(probe.Refused) as lacking:
                trial_c.load_questions(seal, {"ripple-link/test": hashlib.sha256(pathlib.Path(seal).read_bytes()).hexdigest()})
        self.assertEqual(lacking.exception.code, "questions_mismatch")
        self.assertEqual(unregistered.exception.code, "questions_unregistered")
        committed = pathlib.Path(__file__).resolve().parents[2] / "services/modelgate/questions/ripple-shadow-3.json"
        wire = trial_c.encode_questions(json.loads(committed.read_text(encoding="utf-8"))["questions"])
        self.assertEqual(len(wire.encode()), 22_573)


class Stage2Request(unittest.TestCase):
    def prompt(self) -> dict:
        return {"name": "ripple-category/3", "system": SYSTEM, "user": USER}

    def test_the_body_pins_one_provider_and_disables_reasoning_with_no_tool(self):
        body = json.loads(trial_c.stage2_body(self.prompt(), "A story.", "one-host"))
        self.assertEqual((body["model"], body["temperature"], body["max_tokens"]), (trial_c.STAGE2_MODEL, 0.7, 1000))
        self.assertEqual(body["reasoning"], {"enabled": False})
        self.assertEqual(body["provider"], {"order": ["one-host"], "allow_fallbacks": False, "require_parameters": True,
                                            "max_price": {"prompt": 0.0505, "completion": 0.48}})
        self.assertFalse({"tools", "plugins", "web_search_options"} & set(body))
        self.assertEqual(body["messages"][1]["content"], USER.replace("{state}", "A story."))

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

    def test_the_tagged_issuer_never_enters_a_new_link_arm_and_the_named_one_only_when_a3_passes(self):
        filings = [base.filing("issuer", 1001, helium_text(60)), base.filing("named", 1002, helium_text(59)), *helium_filings(12)]
        open_ = self.group(self.chain_for(filings))["draws"][0]["categories"][0]
        closed = self.group(self.chain_for(filings, named=True))["draws"][0]["categories"][0]
        self.assertEqual(open_["top10"][:2], ["1001", "1002"])
        self.assertEqual((open_["category"][0], closed["category"][0]), ("1002", "2000"))
        self.assertNotIn("1001", open_["category"] + open_["near_negative"] + open_["random_control"])

    def test_near_negatives_are_ranks_41_to_45_and_the_control_lies_outside_the_top_45(self):
        category = self.group(self.chain_for(helium_filings(50) + [base.filing("cold", 4000, "steel " * 10)]))["draws"][0]["categories"][0]
        self.assertEqual(category["near_negative"], [str(2000 + i) for i in range(40, 45)])
        self.assertNotIn(category["random_control"][0], [str(2000 + i) for i in range(45)])

    def test_register_has_term_needs_every_token_of_one_keyword_in_one_section(self):
        chain = self.chain_for([base.filing("a", 5000, "liquid nitrogen"), base.filing("b", 5001, "helium gas")])
        chain.corpus.advance(probe.micros(T))
        self.assertFalse(trial_c.has_term(chain.corpus, ["liquid helium"]))
        self.assertTrue(trial_c.has_term(chain.corpus, ["liquid nitrogen", "argon"]))


class Stage4(unittest.TestCase):

    def test_the_body_is_model_state_and_questions_and_the_passage_hides_the_filers_names(self):
        scenario = Scenario(self, filings=[base.filing("named", 1002, "Borealis Mining Corp sells liquid helium. " * 3)])
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        planned = [one for one in result["groups"][0]["stage4"] if one["cik"] == "1002"]
        self.assertEqual((status, planned[0]["outcome"]), (0, "not_sent"))
        mask = trial_c.name_mask([("Borealis Mining Corp", "BORE")])
        passage = trial_c.mask_text("Borealis Mining Corp sells helium; Borealis-Mining buys BORE kits.", mask)
        self.assertEqual(passage, "[COMPANY] sells helium; [COMPANY] buys BORE kits.")
        state = trial_c.stage4_state("Users of liquid helium.", "[COMPANY] sells helium.", "s" * 7_000)
        self.assertIn('\n\nPassage of one company\'s annual report (its names written as "[COMPANY]" and every web or mail address as "https://example.com"):\n[COMPANY] sells helium.', state)
        body = trial_c.stage4_body({"wire": '{"q":1}'}, state)
        self.assertTrue(body.startswith(b'{"model":"typesafe/jev-1.13-20260917","state":"Category of companies:\\n'))
        self.assertTrue(body.endswith(b',"questions":{"q":1}}'))
        self.assertEqual(state.count("s" * 6_000), 1)
        self.assertNotIn("s" * 6_001, state)

    def test_a_common_word_of_the_name_stays_in_the_passage(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        passage = trial_c.mask_text("Larkspur Homes Inc (NYSE: LKH) builds homes in 13 states.", mask)
        self.assertEqual(passage, "[COMPANY] (NYSE: [COMPANY]) builds homes in 13 states.")

    def test_the_first_word_alone_is_never_hidden_owner_answer_29(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        passage = trial_c.mask_text("Larkspur builds homes; LARKSPUR too; Larkspur, Inc. hires; a larkspur flower.", mask)
        self.assertEqual(passage, "Larkspur builds homes; LARKSPUR too; Larkspur, Inc. hires; a larkspur flower.")
        self.assertEqual({kind for _phrase, kind in mask}, {trial_c.NAME, trial_c.TICKER})

    def test_a_name_that_starts_with_a_place_is_hidden_whole_and_nothing_less_owner_answer_29(self):
        mask = trial_c.name_mask([("Texas Larkspur Inc", None), ("Zapatero Texas Corp", None)])
        passage = trial_c.mask_text("Texas Larkspur sells in Texas; Zapatero too; Zapatero Texas, Corp. too.", mask)
        self.assertEqual(passage, "[COMPANY] sells in Texas; Zapatero too; [COMPANY] too.")

    def test_a_ticker_is_hidden_only_in_exchange_notation_owner_answer_26(self):
        mask = trial_c.name_mask([("Allway Insurance Inc", "ALL")])
        text = "ALL drivers. (NYSE: ALL), Nasdaq Global Select Market:ALL, under the symbol “ALL”, symbol ALL; NYSE ALL; all."
        passage = trial_c.mask_text(text, mask)
        self.assertEqual(passage, "ALL drivers. (NYSE: [COMPANY]), Nasdaq Global Select Market:[COMPANY], under the symbol “ALL”, symbol ALL; NYSE ALL; all.")

    def test_an_exchange_name_counts_only_as_registered_and_as_a_whole_word(self):
        mask = trial_c.name_mask([("Allway Insurance Inc", "ALL")])
        text = "(NASDAQ: ALL) (nasdaq: ALL) (ZOTC: ALL) (OTCQX: ALL)"
        self.assertEqual(trial_c.mask_text(text, mask), "(NASDAQ: [COMPANY]) (nasdaq: ALL) (ZOTC: ALL) (OTCQX: [COMPANY])")

    def test_a_ticker_is_hidden_only_as_written_in_capitals_and_after_otc_too(self):
        mask = trial_c.name_mask([("Allway Insurance Inc", "ALL")])
        self.assertEqual(trial_c.mask_text("(NYSE: all) (NYSE: All) (OTC: ALL)", mask), "(NYSE: all) (NYSE: All) (OTC: [COMPANY])")

    def test_a_full_name_of_two_characters_is_hidden(self):
        mask = trial_c.name_mask([("QZ Corp", None)])
        self.assertEqual(trial_c.mask_text("QZ sells pumps; qz too.", mask), "[COMPANY] sells pumps; [COMPANY] too.")

    def test_a_ticker_of_two_words_is_hidden_whole_before_a_ticker_of_its_first_word(self):
        phrases = sorted(trial_c.name_mask([("Larkspur Homes Inc", "LKH"), ("Larkspur Homes Inc", "LKH-B")]))
        text = "(NYSE: LKH.B) and (NYSE: LKH) and (NYSE: LKH/B) and (NYSE: LKH B)"
        self.assertEqual(trial_c.mask_text(text, frozenset(phrases)), "(NYSE: [COMPANY]) and (NYSE: [COMPANY]) and (NYSE: [COMPANY]) and (NYSE: [COMPANY] B)")

    def test_the_mask_is_the_name_less_legal_forms_and_a_leading_the_and_the_ticker_owner_answer_29(self):
        mask = trial_c.name_mask([("The Larkspur Homes Co /DE/", "LKH-B"), ("Q Corp", "Q")])
        expected = {(("larkspur", "homes"), trial_c.NAME), (("LKH", "B"), trial_c.TICKER), (("Q",), trial_c.TICKER)}
        self.assertEqual(mask, expected)

    def test_name_words_parted_by_other_punctuation_are_not_the_name(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        self.assertEqual(trial_c.mask_text("larkspur; homes in 13 states.", mask), "larkspur; homes in 13 states.")

    def test_the_longest_name_of_two_filers_is_hidden_whole_in_either_order(self):
        phrases = sorted(trial_c.name_mask([("Larkspur Inc", None), ("Larkspur Homes Inc", None)]))
        for mask in (phrases, phrases[::-1]):
            with self.subTest(first=mask[0]):
                self.assertEqual(trial_c.mask_text("Larkspur Homes builds homes.", mask), "[COMPANY] builds homes.")

    def test_the_short_form_is_not_hidden_owner_answer_29(self):
        mask = trial_c.name_mask([("Larkspur Homes USA Inc", "LKH")])
        passage = trial_c.mask_text("Larkspur Homes builds homes. Larkspur Homes USA, Inc is listed.", mask)
        self.assertEqual(passage, "Larkspur Homes builds homes. [COMPANY] is listed.")

    def test_a_single_common_word_of_the_name_is_never_hidden_alone(self):
        mask = trial_c.name_mask([("Kettle Holding Co Inc", "JVX")], frozenset({"kettle"}))
        passage = trial_c.mask_text("Kettle Holding Company roasts and sells kettle corn; Kettle stores too.", mask)
        self.assertEqual(passage, "[COMPANY] roasts and sells kettle corn; Kettle stores too.")

    def test_a_one_word_short_form_is_not_hidden_owner_answer_29(self):
        mask = trial_c.name_mask([("Zapatero Global Inc", None)], frozenset({"kettle"}))
        self.assertEqual(trial_c.mask_text("Zapatero sells kettles; Zapatero Global too.", mask), "Zapatero sells kettles; [COMPANY] too.")

    def test_a_full_name_whose_first_word_is_common_is_hidden_whole_and_the_word_alone_stays(self):
        mask = trial_c.name_mask([("Beacon Global Corp", None)], frozenset({"beacon"}))
        self.assertEqual(trial_c.mask_text("Beacon Global sells a radio beacon. Beacon too.", mask), "[COMPANY] sells a radio beacon. Beacon too.")

    def test_a_ticker_that_is_a_common_word_is_hidden_in_exchange_notation(self):
        mask = trial_c.name_mask([("Allway Insurance Inc", "ALL")], frozenset({"all"}))
        passage = trial_c.mask_text("We insure all drivers. ALL trades (NYSE: ALL); Allway Insurance too.", mask)
        self.assertEqual(passage, "We insure all drivers. ALL trades (NYSE: [COMPANY]); [COMPANY] too.")

    def test_a_one_word_name_that_is_common_is_not_hidden_at_all(self):
        mask = trial_c.name_mask([("KETTLE", None)], frozenset({"kettle"}))
        self.assertEqual((mask, trial_c.mask_text("Kettle sells kettle corn.", mask)), (frozenset(), "Kettle sells kettle corn."))

    def test_a_place_suffix_is_dropped_from_the_short_form(self):
        self.assertEqual(trial_c.name_forms("Larkspur International Inc"), (["larkspur", "international"], ["larkspur"]))

    def test_a_place_word_after_a_connector_stays_in_the_short_form(self):
        self.assertEqual(trial_c.name_forms("Ironwood of America Corp"), (["ironwood", "of", "america"], ["ironwood", "of", "america"]))
        for name, short in (("Ironwood Fund for America Inc", ["ironwood", "fund", "for", "america"]), ("Ironwood de America Inc", ["ironwood", "de", "america"])):
            with self.subTest(name=name):
                self.assertEqual(trial_c.name_forms(name)[1], short)
        mask = trial_c.name_mask([("Ironwood of America Corp", None)])
        self.assertEqual(trial_c.mask_text("an ironwood of the coast; Ironwood of America lends", mask), "an ironwood of the coast; [COMPANY] lends")

    def test_a_roster_mark_and_joined_letters_are_not_part_of_the_name(self):
        cases = {
            "Larkspur Motor Corp /ADR": ["larkspur", "motor"],
            "LARKSPUR SUPPLY CORP /NEW/": ["larkspur", "supply"],
            "Larkspur Hollow & Co/MN": ["larkspur", "hollow"],
            "Larkspur Fjord A/S": ["larkspur", "fjord"],
            "Banco Larkspur S.A.": ["banco", "larkspur"],
            "Larkspur Holdings (US), Inc.": ["larkspur"],
        }
        self.assertEqual({name: trial_c.name_forms(name)[1] for name in cases}, cases)

    def test_a_spelled_out_legal_form_in_the_text_matches_the_rosters_short_one(self):
        texts = {}
        for name, text in (("Beacon Corp", "Beacon Corporation makes a beacon; the beacon group."), ("Beacon Corporation", "Beacon Corp makes a beacon.")):
            texts[name] = trial_c.mask_text(text, trial_c.name_mask([(name, None)], frozenset({"beacon"})))
        self.assertEqual(texts, {"Beacon Corp": "[COMPANY] makes a beacon; the beacon group.", "Beacon Corporation": "[COMPANY] makes a beacon."})

    def test_the_passage_pick_counts_a_word_of_the_filers_name(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "We build homes in 13 states. " * 5
        rows = [[6000, "Larkspur Homes Inc", "LKH", "NYSE"]]
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=rows)
        chain.corpus.advance(probe.micros(T))
        self.assertIn("homes", trial_c.best_passage(chain.register, chain.corpus, "6000", ["home"])[0])

    def test_the_passage_pick_scores_the_masked_text_so_a_name_holding_the_token_wins_no_pick(self):
        text = "Helium Quarrow Inc ships crates. " * 100 + "\n" + "We sell liquid helium to labs. " + "Steel beams for bridges. " * 60
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Helium Quarrow Inc", "HQW", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        masked, unmasked = trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium"])
        self.assertEqual((masked.startswith("We sell liquid helium"), unmasked.startswith("We sell liquid helium")), (True, True))

    def test_the_twin_passage_is_the_same_pick_with_its_names_and_addresses_as_written(self):
        text = "Steel beams for bridges. " * 150 + "\n" + "Larkspur Homes Inc (NYSE: LKH, www.larkspur.com) builds homes in 13 states. " * 5
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Larkspur Homes Inc", "LKH", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        masked, unmasked = trial_c.best_passage(chain.register, chain.corpus, "6000", ["home"])
        self.assertEqual(unmasked, "Larkspur Homes Inc (NYSE: LKH, www.larkspur.com) builds homes in 13 states. " * 5)
        self.assertEqual(masked, "[COMPANY] (NYSE: [COMPANY], https://example.com) builds homes in 13 states. " * 5)

    def test_the_masked_passage_is_cut_to_3500_bytes_after_its_addresses_grow(self):
        line = "We sell kits at a.co now. "
        text = "Steel beams for bridges. " * 150 + "\n" + line * 100
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Larkspur Homes Inc", "LKH", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        masked, unmasked = trial_c.best_passage(chain.register, chain.corpus, "6000", ["kit"])
        self.assertEqual((masked, unmasked), (("We sell kits at https://example.com now. " * 100)[:3500], line * 100))

    def test_the_passage_pick_scores_each_address_as_written_not_as_the_example_address(self):
        text = "Visit www.larkspur.com for news. " * 100 + "\n" + "We sell an example kit to labs. " + "Steel beams for bridges. " * 60
        chain = Stage3.chain_for(self, [base.filing("h", 6000, text)], rows=[[6000, "Larkspur Homes Inc", "LKH", "NYSE"]])
        chain.corpus.advance(probe.micros(T))
        masked, unmasked = trial_c.best_passage(chain.register, chain.corpus, "6000", ["example"])
        self.assertEqual((masked.startswith("We sell an example kit"), unmasked.startswith("We sell an example kit")), (True, True))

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


class MaskProbeOneErrors(unittest.TestCase):
    """Arm R's error classes in `mask_rules_vs_model` (mask-probe/1, amendment (8), 2026-12-10): each
    fixture has the shape of a span the blind checker quoted, with an invented filer name."""

    def test_a_legal_forms_period_goes_with_it_unless_it_also_ends_the_sentence(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        text = (
            "Larkspur Homes, Inc. (“Larkspur Homes,” “we”) builds homes. References to Larkspur Homes Inc., a Delaware corporation. "
            'Larkspur Homes Inc. is a builder; it changed its name to "Larkspur Homes Inc." from "Old Name Inc." '
            "We are Larkspur Homes Inc.\nOverview\nIt is Larkspur Homes Inc. The end is Larkspur Homes Inc."
        )
        expected = (
            "[COMPANY] (“[COMPANY],” “we”) builds homes. References to [COMPANY], a Delaware corporation. "
            '[COMPANY] is a builder; it changed its name to "[COMPANY]" from "Old Name Inc." '
            "We are [COMPANY].\nOverview\nIt is [COMPANY]. The end is [COMPANY]."
        )
        self.assertEqual(trial_c.mask_text(text, mask), expected)

    def test_a_period_after_a_name_word_that_is_no_legal_form_goes_too(self):
        mask = trial_c.name_mask([("Larkspur Financial Bancorp", None)])
        self.assertEqual(trial_c.mask_text("Larkspur Financial Bancorp., an Ohio corporation", mask), "[COMPANY], an Ohio corporation")

    def test_a_legal_form_of_one_letter_words_and_its_period_go_too(self):
        mask = trial_c.name_mask([("Larkspur Partners LP", None), ("Kettle Fjord A/S", None)])
        text = "Larkspur Partners, L.P. is a fund; Larkspur Partners, L.P. Its units; Kettle Fjord A/S ships."
        self.assertEqual(trial_c.mask_text(text, mask), "[COMPANY] is a fund; [COMPANY]. Its units; [COMPANY] ships.")

    def test_a_lower_case_legal_word_after_the_name_is_text_and_stays(self):
        mask = trial_c.name_mask([("Larkspur Holding Limited", None)])
        text = "Larkspur Holding Limited, incorporated in Seychelles, and Larkspur incorporated a unit."
        self.assertEqual(trial_c.mask_text(text, mask), "[COMPANY], incorporated in Seychelles, and [COMPANY] incorporated a unit.")

    def test_every_web_or_mail_address_holding_the_name_becomes_the_example_address_owner_answer_34(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        text = (
            "Visit www.larkspur.com, https://ir.larkspur.com/governance/ and http://www.larkspurhomes.com/ir. "
            "Write to ir-info@larkspur.com. See https://investors.lkh.com and larkspur.com.tr."
        )
        expected = (
            "Visit https://example.com, https://example.com and https://example.com. "
            "Write to https://example.com. See https://example.com and https://example.com."
        )
        self.assertEqual(trial_c.mask_text(text, mask), expected)

    def test_a_name_of_two_words_split_by_punctuation_inside_an_address_goes_with_the_whole_address(self):
        mask = trial_c.name_mask([("Beacon Global Corp", None)], frozenset({"beacon"}))
        text = "See www.beacon-global.com or www.beacon.org; Beacon-Global too."
        self.assertEqual(trial_c.mask_text(text, mask), "See https://example.com or https://example.com; [COMPANY] too.")

    def test_a_ticker_in_exchange_notation_inside_an_address_goes_with_the_whole_address(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        text = "Quotes at https://www.nyse.com/quote/NYSE:LKH and (NYSE: LKH)."
        self.assertEqual(trial_c.mask_text(text, mask), "Quotes at https://example.com and (NYSE: [COMPANY]).")

    def test_a_bare_host_is_an_address_for_each_of_the_29_endings_and_no_other(self):
        endings = "com net org gov edu info biz io ai co us ca uk de fr nl ch il in cn hk tw jp kr sg au mx br tr".split()
        written = {ending: trial_c.mask_text(f"See larkspur.{ending} now.", frozenset()) for ending in [*endings, "xyz"]}
        expected = {ending: "See https://example.com now." for ending in endings} | {"xyz": "See larkspur.xyz now."}
        self.assertEqual((len(endings), written), (29, expected))

    def test_an_address_without_the_name_becomes_the_example_address_too(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "HOME")])
        text = "Filings at www.sec.gov/edgar, write to help@example.org, see www.homeowners.org; Larkspur Homes too."
        self.assertEqual(trial_c.mask_text(text, mask), "Filings at https://example.com, write to https://example.com, see https://example.com; [COMPANY] too.")

    def test_a_name_match_that_reaches_into_an_address_is_dropped_and_the_address_replaced(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        self.assertEqual(trial_c.mask_text("Listed on Larkspur Homes.com; Larkspur Homes sells.", mask), "Listed on Larkspur https://example.com; [COMPANY] sells.")

    def test_a_possessive_keeps_its_ending_after_the_placeholder(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        text = "Larkspur Homes Inc.'s homes, Larkspur Homes’ sales and Larkspur Homes's staff."
        self.assertEqual(trial_c.mask_text(text, mask), "[COMPANY]'s homes, [COMPANY]’ sales and [COMPANY]'s staff.")

    def test_no_address_placeholder_leaves_every_address_as_written(self):
        mask = trial_c.name_mask([("Larkspur Homes Inc", "LKH")])
        text = "Larkspur Homes at www.larkspur.com and ir@larkspur.com."
        self.assertEqual(trial_c.mask_text(text, mask, " ", None), "  at www.larkspur.com and ir@larkspur.com.")

    def test_a_ticker_after_symbol_or_ticker_without_an_exchange_name_stays_owner_answer_30(self):
        mask = trial_c.name_mask([("Lantern Gas Corp", "LNG")])
        text = "We ship LNG under the symbol LNG and the ticker “LNG”; Symbol LNG; changed our trading symbol to LNG. (NYSE American: LNG)"
        expected = "We ship LNG under the symbol LNG and the ticker “LNG”; Symbol LNG; changed our trading symbol to LNG. (NYSE American: [COMPANY])"
        self.assertEqual(trial_c.mask_text(text, mask), expected)

    def test_a_run_of_the_names_first_words_is_not_hidden_owner_answer_29(self):
        mask = trial_c.name_mask([("Crimson Ridge Resorts Inc", "CRR")])
        text = "Crimson Ridge operates casinos. Crimson Ridge Resorts, Inc. is listed. Crimson employs 9,000. Crimson Bank lends; Crimson, Inc. hires; crimson ridge."
        expected = "Crimson Ridge operates casinos. [COMPANY] is listed. Crimson employs 9,000. Crimson Bank lends; Crimson, Inc. hires; crimson ridge."
        self.assertEqual(trial_c.mask_text(text, mask), expected)

    def test_a_run_of_first_words_is_not_hidden_when_the_first_word_is_common(self):
        mask = trial_c.name_mask([("Granite Financial Bankshares Inc", None)], frozenset({"granite"}))
        text = "Granite Financial lends. Granite counters; Granite Peak Bank; GRANITE FINANCIAL BANKSHARES."
        self.assertEqual(trial_c.mask_text(text, mask), "Granite Financial lends. Granite counters; Granite Peak Bank; [COMPANY].")

    def test_a_name_that_starts_with_a_place_is_its_full_name_and_its_ticker(self):
        mask = trial_c.name_mask([("Alaska Larkspur Silver Corp", "LKSVF")])
        expected = {(("alaska", "larkspur", "silver"), trial_c.NAME), (("LKSVF",), trial_c.TICKER)}
        self.assertEqual(mask, expected)
        self.assertEqual(trial_c.mask_text("Alaska Larkspur trades as OTC: LKSVF, symbol LKSVF.", mask), "Alaska Larkspur trades as OTC: [COMPANY], symbol LKSVF.")


QUESTIONS_ORDERS = {q["id"]: [o["id"] for o in q["options"]] for q in QUESTIONS["questions"]}


class CommonWords(unittest.TestCase):
    """Owner answer 23's "single common word", read from the export's held sections."""

    ROWS = [[7001, "Kettle Holding Co Inc", "JVX", "Nasdaq"], [7002, "Zapatero Global Inc", "ZPT", "NYSE"]]

    def common(self, filings: list[dict]) -> frozenset[str]:
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        return trial_c.read_register(census(folder, filings, self.ROWS))["common"]

    def test_a_word_two_other_filers_write_in_lower_case_is_common(self):
        filings = [base.filing("a", 7003, "we sell kettle corn"), base.filing("b", 7004, "a kettle. And more")]
        self.assertEqual(self.common(filings), {"kettle"})

    def test_one_other_filer_is_not_enough(self):
        self.assertEqual(self.common([base.filing("a", 7003, "we sell kettle corn")]), set())

    def test_the_carriers_own_section_and_a_co_filed_one_do_not_count(self):
        filings = [base.filing("own", 7001, "kettle corn"), base.filing("co", 7005, "kettle corn", ciks=["7001", "7005"]), base.filing("a", 7003, "kettle")]
        self.assertEqual(self.common(filings), set())

    def test_a_capital_letter_or_a_web_or_mail_address_does_not_count(self):
        texts = ["Zapatero and Kettle stores", "Kettle or Zapatero", "see www.zapatero.com", "write to zapatero@example.org", "zapatero/kettle", "a zapatero.Kettle"]
        self.assertEqual(self.common([base.filing(f"f{n}", 7010 + n, text) for n, text in enumerate(texts)]), set())

    def test_the_end_of_a_sentence_counts(self):
        filings = [base.filing("a", 7003, "we sell zapatero."), base.filing("b", 7004, "the zapatero, and")]
        self.assertEqual(self.common(filings), {"zapatero"})

    def test_a_ticker_written_in_lower_case_by_two_filers_is_common(self):
        filings = [base.filing("a", 7003, "the zpt unit"), base.filing("b", 7004, "zpt")]
        self.assertEqual(self.common(filings), {"zpt"})

    def test_the_register_hides_no_common_word_alone(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        filings = [base.filing("a", 7003, "kettle corn"), base.filing("b", 7004, "kettle"), base.filing("own", 7001, "Kettle sells kettle corn")]
        masks = trial_c.read_register(census(folder, filings, self.ROWS))["masks"]
        self.assertEqual(masks["7001"], {(("kettle", "holding"), trial_c.NAME), (("JVX",), trial_c.TICKER)})

    def test_a_first_name_word_two_other_filers_write_in_lower_case_is_common_and_never_hidden_alone(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        rows = [*self.ROWS, [7007, "Steel Larkspur Inc", "SLK", "NYSE"]]
        filings = [base.filing("a", 7003, "we roll steel coils"), base.filing("b", 7004, "steel. And more")]
        register = trial_c.read_register(census(folder, filings, rows))
        text = "Steel Processing divisions; New Process Steel, L.P.; SHEET STEEL PRODUCTS; Steel Larkspur Inc. ships."
        passage = trial_c.mask_text(text, register["masks"]["7007"])
        self.assertEqual((register["common"], passage), ({"steel"}, "Steel Processing divisions; New Process Steel, L.P.; SHEET STEEL PRODUCTS; [COMPANY] ships."))

    def test_the_register_masks_each_filers_full_name_and_ticker_and_nothing_else_owner_answer_29(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        rows = [*self.ROWS, [7006, "Texas Larkspur Inc", "TXL", "NYSE"]]
        masks = trial_c.read_register(census(folder, [base.filing("a", 7003, "kettle")], rows))["masks"]
        expected = {
            "7001": {(("kettle",), trial_c.NAME), (("JVX",), trial_c.TICKER)},
            "7002": {(("zapatero", "global"), trial_c.NAME), (("ZPT",), trial_c.TICKER)},
            "7006": {(("texas", "larkspur"), trial_c.NAME), (("TXL",), trial_c.TICKER)},
        }
        self.assertEqual(masks, expected)

    def test_two_sections_of_one_filer_count_as_one_filer(self):
        filings = [base.filing("a", 7003, "kettle corn"), base.filing("a2", 7003, "a kettle")]
        self.assertEqual(self.common(filings), set())

    def test_a_section_that_is_not_held_does_not_count(self):
        for changed in ({"form": "10-K/A"}, {"held_at": None}, {"section": None}):
            with self.subTest(changed=changed):
                filings = [base.filing("a", 7003, "kettle corn"), base.filing("b", 7004, "a kettle", **changed)]
                self.assertEqual(self.common(filings), set())

    def test_carriers_are_read_from_the_roster_copy_at_the_exports_instant(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": base.END, "sets": ["production"], "options": base.OPTIONS, "extract_version": trial_c.EXTRACT_VERSION}
        rosters = [base.roster(rows=self.ROWS[:1]), base.roster(at=base.LATER, rows=self.ROWS)]
        filings = [base.filing("a", 7003, "the zapatero unit"), base.filing("b", 7004, "zapatero")]
        lines = [*[meta], *rosters, *filings, {"type": "summary", "lines": {"roster": 2, "story": 0, "filing": 2}}]
        self.assertEqual(trial_c.read_register(base.write_lines(folder, "census.ndjson", lines))["common"], {"zapatero"})

    def test_a_roster_line_after_a_filing_line_or_a_filing_line_before_the_meta_line_is_refused(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        meta = {"type": "meta", "schema": probe.EXPORT_SCHEMA, "at": base.END, "sets": ["production"], "options": base.OPTIONS, "extract_version": trial_c.EXTRACT_VERSION}
        filing, roster = base.filing("a", 7003, "kettle"), base.roster(rows=self.ROWS)
        codes = []
        for order in ([meta, filing, roster], [filing, meta, roster]):
            lines = [*order, {"type": "summary", "lines": {"roster": 1, "story": 0, "filing": 1}}]
            with self.assertRaises(probe.Refused) as refused:
                trial_c.read_register(base.write_lines(folder, "census.ndjson", lines))
            codes.append(refused.exception.code)
        self.assertEqual(codes, ["input_schema_mismatch", "input_schema_mismatch"])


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
        status, result, err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host"))
        self.assertEqual((status, json.loads(err)["error"]["code"], result), (2, "send_needs_r1_marker", None))
        self.assertEqual(scenario.factory_calls, [])
        self.assertFalse(os.path.exists(scenario.store))

    def test_a_marker_is_refused_while_none_is_registered_or_when_its_sha256_differs(self):
        scenario = Scenario(self)
        argv = scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", scenario.marker())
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
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", path), transport)
        self.assertEqual((status, result["mode"], len(scenario.factory_calls)), (0, "send", 1))
        self.assertTrue(transport.sent)
        self.assertEqual(set(transport.rows_at_send), {("opened",)})
        db = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE))
        events = db.execute("SELECT event, count(*) FROM attempt_events GROUP BY event ORDER BY event").fetchall()
        started = json.loads(db.execute("SELECT detail FROM run_events WHERE event = 'started'").fetchone()[0])
        calls = len(transport.sent) + transport.route_reads
        self.assertEqual(events, [("answered", calls), ("finalised", calls), ("opened", calls)])
        self.assertEqual((started["provider"], started["stage2_price"], started["stage4_price"]), ("pinned-host", [50_500, 480_000], 42_000))
        verdicts = {one.get("verdict") for one in result["groups"][0]["stage4"]}
        self.assertEqual(verdicts, {"linked"})

    def test_a_rerun_reads_every_answered_request_back_and_sends_nothing(self):
        scenario = Scenario(self)
        path = scenario.marker()
        argv = scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", path)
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
        self.assertEqual((trial_c.TWIN_GROUP_CALLS, trial_c.group_bound(1_632)), (26, 277_248))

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
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", path), transport)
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

    def test_a_later_group_of_the_same_category_reuses_the_earlier_verdicts_and_sends_fewer_requests(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"})
        transport = FakeTransport(scenario.store)
        path = scenario.marker()
        with registered_marker(path):
            status, result, _err = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", path), transport)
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


def send_run(scenario: Scenario, transport: FakeTransport, *more: str) -> tuple[int, dict | None, str]:
    path = scenario.marker()
    with registered_marker(path):
        return scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "pinned-host", "--r1-marker", path, *more), transport)


def error_code(err: str) -> str:
    return json.loads(err)["error"]["code"]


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

    def test_an_answer_whose_message_or_probabilities_have_another_shape_is_read_not_raised(self):
        message = [trial_c.model_content(body)[0] for body in (b'{"choices":[{"message":null}]}', b'{"choices":[{"message":"x"}]}')]
        shapes = (b'{"answers":[1]}', b'{"answers":{"passage_kind":{"probabilities":[1]}}}',
                  b'{"answers":{"passage_kind":{"probabilities":{"business_description":"0.9"}}}}')
        self.assertEqual(message, ["unparseable", "unparseable"])
        self.assertEqual({trial_c.verdict(body, QUESTIONS_ORDERS) for body in shapes}, {"unanswered"})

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
        self.assertIn("helium", trial_c.best_passage(chain.register, chain.corpus, "6000", ["helium"])[0])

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
        reads = {a: f for a, f in sender.store.db.execute("SELECT attempt_id, outcome FROM attempt_events WHERE event = 'finalised'")}
        self.assertEqual([(stage, provider, pin_in, pin_out) for _a, stage, provider, pin_in, pin_out, _r in rows], [
            ("route", None, None, None), ("stage2", "pinned-host", 50_500, 480_000),
            ("route", None, None, None), ("stage2", "pinned-host", 50_500, 480_000), ("stage4", None, 42_000, None)])
        self.assertEqual([r for _a, stage, _p, _i, _o, r in rows if stage == "stage2"], [rows[0][0], rows[2][0]])
        self.assertEqual({reads[rows[0][0]], reads[rows[2][0]]}, {"ok"})

    def test_a_route_list_that_drops_the_provider_or_changes_the_slug_or_price_refuses_the_send(self):
        cases = {
            "route_changed": [listing(provider="Other Host"), listing(id="deepseek/deepseek-v5"),
                              listing(canonical_slug="deepseek/deepseek-v4.1-flash-20261201")],
            "price_changed": [listing(prompt="0.00000006"), listing(completion="0.00000049"), listing(prompt=None),
                              listing(prompt="1e999999"), listing(endpoints=[*json.loads(listing())["data"]["endpoints"],
                                                                             *json.loads(listing(prompt="0.00000006"))["data"]["endpoints"]])],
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

    def test_a_route_list_without_a_canonical_slug_or_with_other_providers_at_other_prices_is_sent(self):
        pinned = json.loads(listing())["data"]
        other = json.loads(listing(provider="Other Host", prompt="0.00000006"))["data"]["endpoints"]
        body = json.dumps({"data": {"id": pinned["id"], "endpoints": [*other, *pinned["endpoints"]]}}).encode()
        sender = Caps.sender(self, FakeTransport(None, routes=body))
        self.assertEqual((sender.call("stage2", "g", "k1", b"{}", 1_000)[0], len(sender.transport.sent)), ("ok", 1))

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
        other = FakeTransport(scenario.store, routes=listing(provider="other-host"))
        path = scenario.marker()
        with registered_marker(path):
            provider = scenario.main(scenario.argv("--send", "--store", scenario.store, "--provider", "other-host", "--r1-marker", path), other)
        dearer = FakeTransport(scenario.store)
        with mock.patch.object(trial_c, "STAGE2_OUTPUT_PRICE", 490_000):
            price = send_run(scenario, dearer)
        codes = [(status, error_code(err)) for status, _result, err in (provider, price)]
        self.assertEqual((codes, other.sent, dearer.sent, other.route_reads), ([(8, "pins_changed")] * 2, [], [], 0))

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
            status, result, _err = scenario.main(scenario.argv("--send", "--store", store, "--provider", "pinned-host", "--r1-marker", path), transport)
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

    def test_a_rerun_of_a_group_stopped_in_stage_4_reserves_its_unanswered_twins_too(self):
        scenario = Scenario(self, filings=named_helium_filings())
        stopped = send_run(scenario, FakeTransport(scenario.store, statuses=[200, 200, 200, 200, 200, 503, 503, 503]))
        self.assertEqual(stopped[1]["stopped"]["code"], "three_failed")
        spent, before = spent_in(scenario.store), store_mod.Store(self.copy(scenario.store))
        _s, result, _t = self.rerun(scenario, self.copy(scenario.store), store_mod.CAP_MICROS)
        requests = result["groups"][0]["stage4"]
        shared = [one[send]["key"] for one in requests if one.get("twin", {}).get("selected_by") == "share" for send in trial_c.TWIN_SENDS]
        open_twins = [key for key in shared if not before.is_final(key)]
        open_pairs = [one["key"] for one in requests if "key" in one and not before.is_final(one["key"])]
        before.close()
        need = 2 * trial_c.STAGE4_CEILING * (len(open_pairs) + len(open_twins))
        short = self.rerun(scenario, self.copy(scenario.store), spent + need - 1)
        exact = self.rerun(scenario, self.copy(scenario.store), spent + need)
        self.assertGreater(len(open_twins), 0)
        self.assertEqual((short[1]["stopped"]["code"], short[2].sent), ("cost_cap_reached", []))
        self.assertTrue(exact[2].sent)

    def test_a_rerun_with_one_stage_2_draw_unanswered_reserves_that_draw_and_all_of_stage_4(self):
        scenario = Scenario(self)
        self.assertEqual(send_run(scenario, FakeTransport(scenario.store, statuses=[200, 503, 503]))[0], 0)
        spent = spent_in(scenario.store)
        ceiling = trial_c.stage2_ceiling(trial_c.load_prompt(scenario.prompt))
        need = 2 * ceiling + 2 * (trial_c.STAGE4_GROUP_CALLS + trial_c.TWIN_GROUP_CALLS) * trial_c.STAGE4_CEILING
        short = self.rerun(scenario, self.copy(scenario.store), spent + need - 1)
        exact = self.rerun(scenario, self.copy(scenario.store), spent + need)
        self.assertEqual([(s, (r["stopped"] or {}).get("code"), len(t.sent)) for s, r, t in (short, exact)][0], (8, "cost_cap_reached", 0))
        self.assertEqual((exact[0], [e for e, _b in exact[2].sent][:1]), (0, [store_mod.STAGE2_ENDPOINT]))


def second_send_links():
    """A stage-4 answer that links only on the second send of the same bytes: the repeat, never the pair."""
    sent = collections.Counter()

    def answer(body: bytes) -> bytes:
        sent[body] += 1
        return jev() if sent[body] > 1 else jev(company="not_in_category")

    return answer


def by_brand(body: bytes) -> bytes:
    """A stage-4 answer that links only when the passage shows the filer's name."""
    return jev() if b"Gasco" in body else jev(company="not_in_category")


class Twins(unittest.TestCase):
    """Owner answer 29: a seeded share of stage-4 pairs asked masked and unmasked."""

    def chain(self) -> trial_c.Chain:
        chain = Stage3.chain_for(self, helium_filings(3))
        chain.questions = {"orders": QUESTIONS_ORDERS}
        return chain

    @staticmethod
    def planned(*pairs: tuple[int, str, bool]) -> list[tuple]:
        bodies = {(draw, cik): (b"m" * 1_000 + f"{draw}:{cik}".encode(), b"u" * 1_000 + f"{draw}:{cik}".encode()) for draw, cik, _d in pairs}
        return [({"draw": d, "cik": c}, {}, bodies[(d, c)] if differs else bodies[(d, c)][:1] * 2) for d, c, differs in pairs]

    @staticmethod
    def lowest(group_id: str, pairs: list[tuple[int, str]]) -> list[tuple[int, str]]:
        return sorted(pairs, key=lambda pair: hashlib.sha256(f"link-twin/1:{group_id}:{pair[0]}:{pair[1]}".encode()).hexdigest())

    def test_the_seed_is_link_twin_1_over_group_draw_and_cik(self):
        self.assertEqual(trial_c.twin_digest("g1", 1, "2003"), hashlib.sha256(b"link-twin/1:g1:1:2003").hexdigest())

    def test_the_share_is_20_percent_rounded_up_and_the_floor_30(self):
        shares = [trial_c.twin_share(n) for n in (0, 1, 5, 6, 64, 146, 150)]
        self.assertEqual((shares, trial_c.TWIN_FLOOR), ([0, 1, 1, 2, 13, 30, 30], 30))

    def test_each_group_owes_the_share_of_all_candidates_so_far_by_the_lowest_digest(self):
        chain = self.chain()
        first = self.planned((0, "1", True), (0, "2", True), (1, "1", True), (1, "3", False))
        second = self.planned((0, "4", True), (1, "4", True))
        third = self.planned(*((d, str(c), True) for d in (0, 1) for c in (5, 6)))
        for group_id, planned in (("g1", first), ("g2", second), ("g3", third)):
            chain.choose_twins(group_id, planned)
        twinned = [[(one["draw"], one["cik"]) for one, _e, _b in planned if "twin" in one] for planned in (first, second, third)]
        self.assertEqual(twinned[0], self.lowest("g1", [(0, "1"), (0, "2"), (1, "1")])[:1])
        self.assertEqual(twinned[1], [])
        self.assertEqual(twinned[2], self.lowest("g3", [(d, str(c)) for d in (0, 1) for c in (5, 6)])[:1])
        self.assertEqual((chain.candidates, chain.twins, len(chain.spare)), (9, 2, 7))
        self.assertEqual([one["unmasked_differs"] for one, _e, _b in first], [True, True, True, False])

    def test_the_floor_takes_spare_candidates_by_the_lowest_digest_until_30_or_all(self):
        chain = self.chain()
        pairs = [(d, str(c)) for d in (0, 1) for c in range(20)]
        planned = self.planned(*((d, c, True) for d, c in pairs))
        chain.choose_twins("g1", planned)
        chain.top_up(None)
        chosen = {(one["draw"], one["cik"]): one["twin"]["selected_by"] for one, _e, _b in planned if "twin" in one}
        order = self.lowest("g1", pairs)
        self.assertEqual(chosen, {**{pair: "floor" for pair in order[8:30]}, **{pair: "share" for pair in order[:8]}})
        self.assertEqual({one["twin"]["outcome"] for one, _e, _b in planned if one.get("twin", {}).get("selected_by") == "floor"}, {"not_sent"})
        small = self.chain()
        few = self.planned((0, "1", True), (0, "2", True))
        small.choose_twins("g1", few)
        small.top_up(None)
        self.assertEqual((small.twins, sum("twin" in one for one, _e, _b in few)), (2, 2))

    def test_a_twin_body_over_the_stage_4_ceiling_is_never_sent_nor_its_repeat(self):
        chain = self.chain()
        big = b"u" * (trial_c.STAGE4_CEILING * 1_000 // 42 + 1_000)
        planned = [({"draw": 0, "cik": "1"}, {}, (b"m" * 1_000, big))]
        chain.choose_twins("g1", planned)
        sender = Caps.sender(self)
        chain.ask_twin(planned[0][0], planned[0][2], "g1", sender)
        sides = (planned[0][0]["twin"]["outcome"], planned[0][0]["repeat"]["outcome"])
        self.assertEqual((sides, sender.transport.sent), (("per_call_ceiling", "twin_over_ceiling"), []))

    def test_the_repeat_is_the_masked_body_again_under_its_own_key_owner_answer_31(self):
        chain = self.chain()
        planned = self.planned((0, "1", True))
        chain.choose_twins("g1", planned)
        one, _entry, (masked, unmasked) = planned[0]
        keys = (trial_c.request_key("stage4", masked, 0), one["twin"]["key"], one["repeat"]["key"])
        self.assertEqual(one["repeat"], {"key": trial_c.request_key("stage4", masked, 1), "bytes": len(masked), "worst_case": trial_c.stage4_worst(masked)})
        self.assertEqual((one["twin"]["key"], len(set(keys))), (trial_c.request_key("stage4", unmasked, 0), 3))
        sender = Caps.sender(self)
        chain.ask_twin(one, (masked, unmasked), "g1", sender)
        self.assertEqual([body for _endpoint, body in sender.transport.sent], [unmasked, masked])

    def test_the_floor_reserves_both_sends_of_its_twins_before_any_send(self):
        need = 4 * 2 * 2 * trial_c.STAGE4_CEILING
        outcomes = []
        for cap in (need - 1, need):
            chain = self.chain()
            chain.choose_twins("g1", self.planned((0, "1", True), (0, "2", True), (0, "3", True), (0, "4", True), (0, "5", True), (0, "6", True)))
            sender = Caps.sender(self, cap=cap)
            try:
                chain.top_up(sender)
                outcomes.append(("completed", len(sender.transport.sent)))
            except store_mod.Stopped as why:
                outcomes.append((why.code, len(sender.transport.sent)))
        self.assertEqual((trial_c.twin_share(6), outcomes), (2, [("cost_cap_reached", 0), ("completed", 8)]))

    def test_a_dry_run_names_the_twins_and_sends_nothing(self):
        scenario = Scenario(self, filings=named_helium_filings())
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        requests = result["groups"][0]["stage4"]
        twins = {(one["draw"], one["cik"]): one["twin"]["selected_by"] for one in requests if "twin" in one}
        order = self.lowest("g1", [(one["draw"], one["cik"]) for one in requests])
        self.assertEqual((status, len(requests)), (0, 32))
        self.assertEqual(twins, {**{pair: "share" for pair in order[:7]}, **{pair: "floor" for pair in order[7:30]}})
        reading = result["summary"]["twin"]
        self.assertEqual({key: reading[key] for key in ("candidates", "twins", "read", "unmasked_interval", "reading")},
                         {"candidates": 32, "twins": {"floor": 23, "share": 7}, "read": 0, "unmasked_interval": None, "reading": "not_read"})
        self.assertEqual({one["repeat"]["outcome"] for one in requests if "twin" in one}, {"not_sent"})

    def test_the_runs_worst_case_counts_every_twin_and_repeat_body(self):
        scenario = Scenario(self, filings=named_helium_filings())
        replay = scenario.replay({("g1", d): CATEGORY for d in range(2)})
        _status, result, _err = scenario.main(scenario.argv("--stage2-replay", replay))
        requests = result["groups"][0]["stage4"]
        twins = sum(one[send]["worst_case"] for one in requests if "twin" in one for send in ("twin", "repeat"))
        pairs = sum(one.get("worst_case", 0) for one in requests)
        draws = sum(read["request"]["worst_case"] for read in result["groups"][0]["draws"])
        self.assertEqual(result["summary"]["worst_case_micro_usd"], draws + pairs + twins)

    def test_all_three_bodies_of_a_twin_are_sent_inside_open_attempts_and_all_verdicts_recorded(self):
        scenario = Scenario(self, filings=named_helium_filings())
        transport = FakeTransport(scenario.store, stage4=by_brand)
        status, result, _err = send_run(scenario, transport)
        requests = result["groups"][0]["stage4"]
        twins = [one for one in requests if "twin" in one]
        sent = [body for endpoint, body in transport.sent if endpoint == store_mod.STAGE4_ENDPOINT]
        twin_keys = {one["twin"]["key"] for one in twins}
        repeat_keys = {one["repeat"]["key"] for one in twins}
        keys = {one["key"] for one in requests} | twin_keys | repeat_keys
        self.assertEqual((status, len(twins), len(sent), len(repeat_keys)), (0, 30, len(keys), len(twin_keys)))
        self.assertEqual(set(transport.rows_at_send), {("opened",)})
        self.assertEqual({(one["verdict"], one["twin"]["verdict"], one["repeat"]["verdict"]) for one in twins}, {("not_linked", "linked", "not_linked")})
        self.assertEqual(sum(b"Gasco" in body for body in sent), len(twin_keys))
        masked = collections.Counter(body for body in sent if b"Gasco" not in body)
        self.assertEqual(sum(masked.values()) - len(masked), len(repeat_keys))
        rows = sqlite3.connect(pathlib.Path(scenario.store, store_mod.DATABASE)).execute(
            f"SELECT count(*) FROM requests WHERE idempotency_key IN ({', '.join('?' * len(keys))})", sorted(keys)
        ).fetchone()[0]
        self.assertEqual(rows, len(keys))
        reading = result["summary"]["twin"]
        triples = {(one["key"], one["twin"]["key"], one["repeat"]["key"]) for one in twins}
        self.assertEqual((len(triples), reading["read_pairs"], reading["read"]), (17, 30, 17))
        self.assertEqual((reading["unmasked_differ"], reading["repeat_differ"], reading["reading"]), (17, 0, "brand_effect"))

    def test_the_masked_verdict_is_the_first_send_and_the_only_one_the_memory_keeps_owner_answer_31(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"}, filings=named_helium_filings())
        _status, result, _err = send_run(scenario, FakeTransport(scenario.store, stage4=second_send_links()))
        twins = [one for one in result["groups"][0]["stage4"] if "twin" in one]
        sides = {(one["verdict"], one["twin"]["verdict"], one["repeat"]["verdict"], "verdict_narrow" in one["repeat"]) for one in twins}
        reused = {one["verdict"] for one in result["groups"][1]["stage4"] if "reused_from" in one}
        self.assertEqual((sides, reused), ({("not_linked", "not_linked", "linked", True)}, {"not_linked"}))
        reading = result["summary"]["twin"]
        self.assertEqual((reading["unmasked_differ"], reading["repeat_differ"] == reading["read"] > 0, reading["reading"]), (0, True, "no_measurable_brand_effect"))

    def test_the_repeats_worst_case_is_its_own_masked_body_not_the_twins(self):
        chain = self.chain()
        planned = [({"draw": 0, "cik": "1"}, {}, (b"m" * 1_000, b"u" * 3_000))]
        chain.choose_twins("g1", planned)
        one = planned[0][0]
        self.assertEqual((one["repeat"]["worst_case"], one["twin"]["worst_case"]), (trial_c.stage4_worst(b"m" * 1_000), trial_c.stage4_worst(b"u" * 3_000)))
        self.assertLess(one["repeat"]["worst_case"], one["twin"]["worst_case"])

    def test_twin_keys_name_both_sends_and_none_of_a_twin_over_the_ceiling(self):
        chain = self.chain()
        planned = [({"draw": 0, "cik": "1"}, {}, (b"m" * 1_000, b"u" * 1_001)), ({"draw": 0, "cik": "2"}, {}, (b"m" * 1_000, b"u" * (trial_c.STAGE4_CEILING * 1_000 // 42 + 1_000)))]
        for one, _entry, bodies in planned:
            chain.mark_twin(one, bodies, "share")
        self.assertEqual([trial_c.twin_keys(one) for one, _e, _b in planned], [[planned[0][0]["twin"]["key"], planned[0][0]["repeat"]["key"]], []])

    def test_a_twins_verdict_never_enters_the_verdict_memory(self):
        scenario = Scenario(self, stories=same_event_groups(), groups={"g1": "category", "g2": "category"}, filings=named_helium_filings())
        _status, result, _err = send_run(scenario, FakeTransport(scenario.store, stage4=by_brand))
        reused = {one["verdict"] for one in result["groups"][1]["stage4"] if "reused_from" in one}
        self.assertEqual(reused, {"not_linked"})


def twin_record(*verdicts: tuple[str, str, str], keys: list[int] | None = None) -> list[dict]:
    """Twin pairs as (masked, unmasked, repeat) verdicts; pair n's key triple is n's unless `keys` maps it."""
    pairs = [
        {"verdict": masked, "key": f"m{n}", "twin": {"verdict": unmasked, "key": f"u{n}", "selected_by": "share"},
         "repeat": {"verdict": repeat, "key": f"r{n}"}, "unmasked_differs": True}
        for n, (masked, unmasked, repeat) in zip(keys or range(len(verdicts)), verdicts)
    ]
    return [{"stage4": pairs}]


class TwinReading(unittest.TestCase):
    """Answer 31, written before any send: a brand effect only when unmasking flips verdicts clearly
    more often than the unchanged repeat does, or when the masked/unmasked flips lean one way."""

    NOT, LINKED, BAD = "not_linked", "linked", "bad_passage"

    def reading(self, *counted: tuple[int, tuple[str, str, str]]) -> dict:
        return trial_c.twin_reading(twin_record(*(verdicts for count, verdicts in counted for _ in range(count))))

    def test_unmasking_flips_matched_by_repeat_flips_are_no_measurable_brand_effect(self):
        reading = self.reading((3, (self.NOT, self.LINKED, self.LINKED)), (3, (self.LINKED, self.NOT, self.NOT)), (24, (self.LINKED,) * 3))
        self.assertEqual((reading["unmasked_differ"], reading["repeat_differ"], reading["reading"]), (6, 6, "no_measurable_brand_effect"))

    def test_five_unmasking_flips_with_a_steady_repeat_are_a_brand_effect_and_four_are_not(self):
        five = self.reading((3, (self.NOT, self.LINKED, self.NOT)), (2, (self.LINKED, self.NOT, self.LINKED)), (25, (self.NOT,) * 3))
        four = self.reading((2, (self.NOT, self.LINKED, self.NOT)), (2, (self.LINKED, self.NOT, self.LINKED)), (26, (self.NOT,) * 3))
        self.assertEqual((five["excess_flips"]["p_one_sided"], five["one_way"]["significant"], five["reading"]), (1 / 32, False, "brand_effect"))
        self.assertEqual((four["excess_flips"]["p_one_sided"], four["one_way"]["significant"], four["reading"]), (1 / 16, False, "no_measurable_brand_effect"))

    def test_the_flip_test_is_one_sided_more_repeat_flips_are_no_brand_effect(self):
        reading = self.reading((6, (self.BAD, self.BAD, self.NOT)), (24, (self.BAD,) * 3))
        self.assertEqual((reading["excess_flips"]["unmasked_only"], reading["excess_flips"]["repeat_only"]), (0, 6))
        self.assertEqual((reading["excess_flips"]["p_one_sided"], reading["reading"]), (1.0, "no_measurable_brand_effect"))

    def test_flips_that_lean_one_way_are_a_brand_effect_even_when_the_repeat_flips_as_often(self):
        six = self.reading((6, (self.NOT, self.LINKED, self.LINKED)), (24, (self.NOT,) * 3))
        five = self.reading((5, (self.LINKED, self.NOT, self.NOT)), (25, (self.NOT,) * 3))
        self.assertEqual((six["excess_flips"]["significant"], six["one_way"], six["reading"]),
                         (False, {"to_linked": 6, "from_linked": 0, "p_two_sided": 1 / 32, "significant": True}, "brand_effect"))
        self.assertEqual((five["one_way"]["from_linked"], five["one_way"]["p_two_sided"], five["reading"]), (5, 1 / 16, "no_measurable_brand_effect"))

    def test_one_way_is_read_on_linked_alone_a_flip_to_bad_passage_counts_as_from_linked(self):
        reading = self.reading((6, (self.LINKED, self.BAD, self.BAD)), (6, (self.NOT, self.BAD, self.BAD)))
        self.assertEqual((reading["one_way"]["to_linked"], reading["one_way"]["from_linked"], reading["reading"]), (0, 6, "brand_effect"))

    def test_exact_p_values_at_the_registered_alpha(self):
        self.assertEqual(trial_c.TWIN_ALPHA, fractions.Fraction(1, 20))
        self.assertEqual([trial_c.excess_flips(b, c)["p_one_sided"] for b, c in ((0, 0), (5, 0), (5, 1), (9, 3))], [1.0, 1 / 32, 7 / 64, 299 / 4096])
        self.assertEqual([trial_c.one_way(b, c)["p_two_sided"] for b, c in ((0, 0), (3, 3), (0, 6), (9, 2))], [1.0, 1.0, 1 / 32, 134 / 2048])

    def test_a_pair_is_read_only_when_all_three_verdicts_came_back(self):
        records = twin_record(("linked", "bad_passage", "linked"), ("not_linked", "not_linked", "unanswered"), ("linked", "unanswered", "linked"), ("failed", "linked", "linked"))
        reading = trial_c.twin_reading(records)
        self.assertEqual((reading["read"], reading["unmasked_differ"], reading["repeat_differ"]), (1, 1, 0))

    def test_pairs_that_flip_on_both_sends_are_concordant_and_left_out_of_test_1(self):
        reading = self.reading((5, (self.LINKED, self.NOT, self.LINKED)), (5, (self.NOT, self.LINKED, self.LINKED)), (20, (self.NOT,) * 3))
        self.assertEqual((reading["excess_flips"]["unmasked_only"], reading["excess_flips"]["repeat_only"]), (5, 0))
        self.assertEqual((reading["one_way"]["p_two_sided"], reading["excess_flips"]["p_one_sided"], reading["reading"]), (1.0, 1 / 32, "brand_effect"))

    def test_test_2_reads_the_unmasked_verdict_never_the_repeat(self):
        reading = self.reading((6, (self.NOT, self.LINKED, self.NOT)), (6, (self.NOT, self.NOT, self.BAD)), (18, (self.NOT,) * 3))
        self.assertEqual((reading["excess_flips"]["significant"], reading["one_way"]["to_linked"], reading["reading"]), (False, 6, "brand_effect"))

    def test_each_flip_rate_has_its_own_wilson_interval(self):
        reading = self.reading((3, (self.NOT, self.LINKED, self.NOT)), (1, (self.NOT, self.NOT, self.LINKED)), (26, (self.NOT,) * 3))
        self.assertEqual((reading["unmasked_interval"], reading["repeat_interval"]), (trial_c.trial_b.wilson(3, 30), trial_c.trial_b.wilson(1, 30)))

    def test_pairs_with_one_key_triple_are_read_once_since_their_verdicts_are_one_answer(self):
        flips = [(self.NOT, self.LINKED, self.NOT), (self.NOT, self.LINKED, self.NOT), (self.LINKED, self.NOT, self.LINKED)]
        steady = [(self.NOT,) * 3] * 24
        twice = trial_c.twin_reading(twin_record(*flips, *flips, *steady, keys=[0, 1, 2, 0, 1, 2, *range(3, 27)]))
        apart = trial_c.twin_reading(twin_record(*flips, *flips, *steady))
        self.assertEqual((twice["read_pairs"], twice["read"], twice["excess_flips"]["unmasked_only"], twice["reading"]), (30, 27, 3, "no_measurable_brand_effect"))
        self.assertEqual((apart["read"], apart["excess_flips"]["p_one_sided"], apart["reading"]), (30, 1 / 64, "brand_effect"))

    def test_no_twin_read_is_reported_as_not_read(self):
        self.assertEqual(trial_c.twin_reading(twin_record())["reading"], "not_read")

    def test_no_measurable_brand_effect_prints_the_pairs_read_and_the_smallest_excess_each_test_reads_owner_answer_32(self):
        reading = self.reading((3, (self.NOT, self.NOT, self.LINKED)), (1, (self.LINKED, self.NOT, self.LINKED)), (3, (self.NOT, self.LINKED, self.NOT)), (23, (self.NOT,) * 3))
        self.assertEqual((reading["read"], reading["reading"], reading["smallest_detectable"]),
                         (30, "no_measurable_brand_effect", {"excess_flips": {"against": 3, "needed": 10, "excess_share": 7 / 30},
                                                              "one_way": {"against": 1, "needed": 8, "excess_share": 7 / 30}}))

    def test_the_smallest_excess_is_the_registered_tests_threshold_and_none_when_the_pairs_read_cannot_hold_it(self):
        self.assertEqual([trial_c.smallest_excess(c, 268, 1)["needed"] for c in (0, 3, 5, 8, 12)], [5, 10, 13, 18, 23])
        self.assertEqual([trial_c.smallest_excess(3, n, 1)["needed"] for n in (12, 13)], [None, 10])
        self.assertEqual([trial_c.smallest_excess(0, n, 2)["needed"] for n in (5, 6)], [None, 6])
        self.assertEqual(trial_c.twin_reading(twin_record())["smallest_detectable"]["excess_flips"], {"against": 0, "needed": None, "excess_share": None})

    def test_the_smallest_excess_is_a_share_of_the_key_triples_read_not_of_the_pairs_answered(self):
        flips, steady = [(self.NOT, self.LINKED, self.NOT)] * 3, [(self.NOT,) * 3] * 24
        twice = trial_c.twin_reading(twin_record(*flips, *flips, *steady, keys=[0, 1, 2, 0, 1, 2, *range(3, 27)]))
        self.assertEqual((twice["read_pairs"], twice["read"], twice["smallest_detectable"]["excess_flips"]), (30, 27, {"against": 0, "needed": 5, "excess_share": 5 / 27}))


class Transport(unittest.TestCase):
    def transport(self, opened) -> store_mod.UrllibTransport:
        folder = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(folder, ignore_errors=True))
        key = pathlib.Path(folder, "key")
        key.write_text("sk-test\n", encoding="utf-8")
        key.chmod(0o600)
        transport = store_mod.UrllibTransport(store_mod.SendAuthority(store_mod.SendAuthority._seal, "0" * 64), lambda name: str(key))
        transport._opener = mock.Mock()
        transport._opener.open.side_effect = opened
        return transport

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


if __name__ == "__main__":
    unittest.main()
