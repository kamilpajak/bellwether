"""Trial C on Trial B2: the search arms R2 and R3 (`architecture.md`, "Amended 2026-12-19: search arms R2 and R3
on Trial B2"), R5 and R6 ("Amended 2026-12-19 (2)": R2's batches and prompts read by readers on other models) and R7
and R8 ("Amended 2026-12-20": R6 and R5 shown the BM25 top 30), reported beside B2's registered chain v2 and never in
its place. Offline, 0 USD; every paid call is `trial_c.py class-phrase` or `trial_c.py pick`, through `trial_c_store`.

- `kind-replay`: category-b/1's `kind` as a stage-2 replay, the c3 arm's query (the dev week's
  `iteration-1/tools/make_kind_replay.py`).
- `read-batches`: the readers' batch files, ids and prompts: from a 10-filer, 400-word pick pool with the sealed
  template `r2-pick/1` (the dev week's `search-loop/r2/tools/render_r2_batches.py`), or from a 30-filer one with
  `r7-pick/1` (`search-loop/top30/tools/render_top30_batches.py`).
- `read-check`: saves and checks each reader's final message against its batch, its prompt and its transcript; for R5
  to R8 also the transcript's model.
- `read-picks`: the checked answers as a `trial_c.py pick` result, which a dry run's `--pick` reads.
- `arm-pairs`: the arms' picked pairs no earlier label file holds, rendered for two blind labeller series as TC8b.
- `arm-rule`: the dev loop's pass rule, its 10 of 40 events carried to B2's own F-5 count.
"""

from __future__ import annotations

import argparse
import collections
import json
import math
import pathlib
import re
import sqlite3
import sys

import probe
import trial_c
import trial_c_bars as bars
import trial_c_pick
import trial_c_store as store_mod

# ---- kind-replay -------------------------------------------------------------------------------

ANSWERS_SCHEMA, KIND_PROMPT = "chain_census.category_question.answers/1", "category-b/1"
# Amendment 2026-12-18 (2), row "question": the seal `category-question/questions/category-b-1/SEAL.txt`.
KIND_SEAL_SHA256 = "43d916918bb30613ccd29a65c25af92ca1f69ae7116333629fae294d0bd081c2"
KIND_REPLAY_SCHEMA = "chain_census.trial_c_arms.kind_replay/1"
KIND_RUN = re.compile(r"[a-z0-9]+")
KIND_TEXT_MAX, KIND_KEYWORDS_MIN, KIND_KEYWORDS_MAX, KIND_KEYWORD_CHARS = 300, 5, 15, 40
NO_CATEGORY = {"answer": "no_category", "categories": []}


def kind_keywords(kind: str) -> list[str]:
    """The kind's distinct lowercase runs, in order: stage 3's query holds exactly them; nothing is padded."""
    words = list(dict.fromkeys(KIND_RUN.findall(kind.lower())))
    if len(kind) > KIND_TEXT_MAX or not KIND_KEYWORDS_MIN <= len(words) <= KIND_KEYWORDS_MAX or any(len(w) > KIND_KEYWORD_CHARS for w in words):
        raise probe.Refused("kind_out_of_limits", f"a kind of {len(kind)} characters and {len(words)} runs is outside the stage-2 limits")
    return words


def read_answers(path: str) -> tuple[dict, dict[str, dict]]:
    lines = trial_c.read_ndjson(path)
    meta = lines[0] if lines else {}
    wanted = {"type": "meta", "schema": ANSWERS_SCHEMA, "prompt": KIND_PROMPT, "seal_sha256": KIND_SEAL_SHA256, "mode": "send"}
    if any(meta.get(k) != v for k, v in wanted.items()):
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {ANSWERS_SCHEMA} send of {KIND_PROMPT} under its seal")
    found: dict[str, dict] = {}
    for line in lines[1:]:
        if line.get("type") != "group":
            continue
        if line.get("group_id") in found:
            raise probe.Refused("input_unparseable", f"{path}: a group is answered twice")
        found[line.get("group_id")] = line
    return meta, found


def kind_replay(answers_path: str, groups_path: str) -> tuple[bytes, dict]:
    """Per listed group and draw one `{"content", "draw", "group_id"}` line: `category` with the kind when the answer
    is `ok`, `category_event` true and a kind is written; `no_category` otherwise, and for a group the question was
    not asked of (a further-draw group of M1-M6), counted `not_asked`."""
    meta, found = read_answers(answers_path)
    _labels, groups = trial_c.read_groups(groups_path)
    counts = collections.Counter({k: 0 for k in ("category", "no_category", "not_asked", "not_ok", "not_category_event", "event_with_empty_kind")})
    out = []
    for group_id in groups:
        answer = found.get(group_id)
        kind = answer.get("kind") if answer and isinstance(answer.get("kind"), str) else ""
        ok, event = bool(answer) and answer.get("outcome") == "ok", bool(answer) and answer.get("category_event") is True
        if ok and event and kind:
            content = {"answer": "category", "categories": [{"text": kind, "keywords": kind_keywords(kind)}]}
            counts["category"] += 1
        else:
            content = NO_CATEGORY
            counts["no_category"] += 1
            counts["not_asked"] += answer is None
            counts["not_ok"] += answer is not None and not ok
            counts["not_category_event"] += ok and not event
            counts["event_with_empty_kind"] += ok and event and not kind
        text = json.dumps(content, sort_keys=True)
        out.extend({"content": text, "draw": draw, "group_id": group_id} for draw in range(trial_c.STAGE2_DRAWS))
    data = "".join(json.dumps(line, sort_keys=True) + "\n" for line in out).encode()
    return data, {"groups": len(groups), "lines": len(out), **dict(counts), "answers_run_id": meta.get("run_id")}


def write_once(path: str, data: bytes) -> None:
    """Never replaced; read-only once written."""
    target = pathlib.Path(path)
    if not target.parent.is_dir():
        raise probe.Refused("invalid_argument", f"{target.parent} does not exist")
    try:
        with open(target, "xb") as fh:
            fh.write(data)
    except FileExistsError as why:
        raise probe.Refused("output_exists", f"{path} exists; it is never replaced") from why
    target.chmod(0o444)


def kind_replay_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py kind-replay", description="category-b/1's kind as a stage-2 replay for the c3 arm")
    parser.add_argument("--answers", required=True, help="the category-question send of amendment 2026-12-18 (2) row 2")
    parser.add_argument("--groups", required=True, help=f"Trial C's group list, a {trial_c.GROUPS_SCHEMA} file")
    parser.add_argument("--out", required=True, help="the replay file to write, never replaced")
    args = parser.parse_args(argv)
    try:
        data, counts = kind_replay(args.answers, args.groups)
        write_once(args.out, data)
    except probe.Refused as why:
        return trial_c.refusal(why)
    inputs = {"answers_sha256": file_sha(args.answers), "groups_sha256": file_sha(args.groups)}
    sys.stdout.write(json.dumps({"schema": KIND_REPLAY_SCHEMA, **counts, "inputs": inputs, "out_sha256": trial_c.digest(data)}, sort_keys=True) + "\n")
    return probe.EXIT_OK


def file_sha(path: str | pathlib.Path) -> str:
    return trial_c.digest(pathlib.Path(path).read_bytes())


# ---- read-batches ------------------------------------------------------------------------------

READ_PROMPT = "r2-pick/1"
# `search-loop/r2/prompt/`, sealed 2026-12-19T18:01:01Z before any R2 reader ran: the seal file and its template.
READ_SEAL_SHA256 = "aeee257457caab233dd6cb8ecc324fd09e0322bf39c56a51d22e77ebd7adeabf"
READ_TEMPLATE_SHA256 = "4826b9f5f0ccf0b3e112ff3dc2b0a72fce1c26eb7a80eb1f72bec6db21420ae3"
READ_SHOWN, READ_WORDS, READ_GROUPS_PER_BATCH, WRAP = 10, 400, 5, 1000
# `search-loop/top30/prompt/`, sealed 2026-12-20T17:51:35Z before any R7 or R8 reader ran: `r2-pick/1` with the candidate
# count (10 -> 30) and the number range (01 to 10 -> 01 to 30) alone changed.
TOP30_PROMPT = "r7-pick/1"
TOP30_SEAL_SHA256 = "ef62d488154d53b66650f4da86f1790ee12a2ee42f9a5336f6204ae4768fded9"
TOP30_TEMPLATE_SHA256 = "74740485358a1cd63969fedc2a0f67678dc381eb2f7bd958233750fcbf75652c"
TOP30_SHOWN, TOP30_GROUPS_PER_BATCH = 30, 3
READ_PLACEHOLDERS = ("{batch_path}", "{list_count}")
READ_MANIFEST_SCHEMA = "chain_census.trial_c_arms.reads/1"
BLIND = ("r1-pick", "r2-pick", "r3-pick", "r7-pick", "r8-pick", "top30", "search-r1-pick", "c3-class-phrase", "class-phrase", "BM25", "bm25")
# A business section may say `we rank among`, so only the prompt is checked for these.
PROMPT_BLIND = BLIND + ("rank", "ranked", "ranking")


def wrap(text: str) -> str:
    """Lines cut at the last space before `WRAP` characters, or at `WRAP` when a line has none."""
    out = []
    for line in text.split("\n"):
        while len(line) > WRAP:
            cut = line.rfind(" ", 0, WRAP)
            if cut <= 0:
                out.append(line[:WRAP])
                line = line[WRAP:]
                continue
            out.append(line[:cut])
            line = line[cut + 1:]
        out.append(line)
    return "\n".join(out)


def read_prompts() -> dict[str, dict]:
    """Prompt -> its seal and template sha256, the candidates a list shows and the batch split; read at call time."""
    return {READ_PROMPT: {"seal": READ_SEAL_SHA256, "template": READ_TEMPLATE_SHA256, "shown": READ_SHOWN, "sizes": batch_sizes},
            TOP30_PROMPT: {"seal": TOP30_SEAL_SHA256, "template": TOP30_TEMPLATE_SHA256, "shown": TOP30_SHOWN, "sizes": top30_sizes}}


def sealed_template(seal_path: str) -> tuple[str, dict, str]:
    """The prompt whose seal this file is, its registration and its template text."""
    seal = pathlib.Path(seal_path)
    if not seal.is_file():
        raise probe.Refused("input_absent", f"{seal_path} does not exist", probe.EXIT_ABSENT)
    found = [(name, spec) for name, spec in read_prompts().items() if spec["seal"] == file_sha(seal)]
    if len(found) != 1:
        raise probe.Refused("prompt_unregistered", f"{seal_path} is not the seal of {' or '.join(read_prompts())}")
    name, spec = found[0]
    template = seal.parent / "template.txt"
    if not template.is_file() or file_sha(template) != spec["template"]:
        raise probe.Refused("prompt_mismatch", "template.txt beside the seal is not the sealed template")
    text = template.read_text(encoding="utf-8")
    if any(text.count(p) != 1 for p in READ_PLACEHOLDERS):
        raise probe.Refused("prompt_mismatch", "the template must hold each placeholder exactly once")
    return name, spec, text


def read_pool(path: str, shown: int = READ_SHOWN) -> tuple[dict, str]:
    """A pick pool of the arms' shape: the BM25 top `shown` after the exclusions, 400 words each."""
    pool, sha = trial_c_pick.read_pool(path)
    if (pool["header"].get("pool"), pool["header"].get("words")) != (shown, READ_WORDS):
        raise probe.Refused("pool_mismatch", f"{path} is not a pool of the top {shown} at {READ_WORDS} words (--pick-top, --pick-words)")
    if any([c["nn"] for c in entry["candidates"]] != [f"{n:02d}" for n in range(1, len(entry["candidates"]) + 1)] for entry in pool["lists"]):
        raise probe.Refused("pool_mismatch", f"{path}: a list's candidates are not numbered 01 upwards")
    return pool, sha


def batch_sizes(groups: int) -> list[int]:
    """ceil(groups / 5) batches of near-equal size, the larger first: 43 groups give 5,5,5,5,5,5,5,4,4."""
    count = math.ceil(groups / READ_GROUPS_PER_BATCH)
    return [groups // count + (1 if i < groups % count else 0) for i in range(count)]


def top30_sizes(groups: int) -> list[int]:
    """3 groups a batch, the last takes the rest: 43 groups give 14 batches of 3 and one of 1, as the dev week's."""
    return [min(TOP30_GROUPS_PER_BATCH, groups - start) for start in range(0, groups, TOP30_GROUPS_PER_BATCH)]


def batch_text(number: int, entries: list[dict], shown: int = READ_SHOWN) -> tuple[str, list[str]]:
    """The reader's file and its ids lines; a list with no candidate is shown with none."""
    parts = [f"Batch {number:02d}: {len(entries)} lists. A list starts with '=== LIST L<n> ===' and ends with '=== END LIST L<n> ==='. "
             f"Inside: the story, the category phrase, then the candidates 'Candidate 01' to 'Candidate {shown:02d}'. "
             f"The file ends with the line '=== END OF BATCH {number:02d} ==='.\n"]
    ids = []
    for n, entry in enumerate(entries, 1):
        lid = f"L{n}"
        parts.append(f"\n=== LIST {lid} ===\n--- STORY ---\n{wrap(entry['story'])}\n--- END STORY ---\nCategory phrase: {entry['text']}\n")
        for cand in entry["candidates"]:
            parts.append(f"\n--- Candidate {cand['nn']} ---\n{wrap(cand['text'])}\n")
            ids.append(f"{number:02d}\t{lid}\t{cand['nn']}\t{entry['group_id']}\t{cand['cik']}\t{entry['list']}\t{entry['list_sha256']}\n")
        parts.append(f"=== END LIST {lid} ===\n")
    parts.append(f"\n=== END OF BATCH {number:02d} ===\n")
    return "".join(parts), ids


def blind_failure(prompt: str, text: str, entries: list[dict]) -> str | None:
    for words, body in ((PROMPT_BLIND, prompt), (BLIND, text)):
        for word in words:
            if re.search(r"\b" + re.escape(word) + r"\b", body):
                return f"{word!r} names the mechanism"
    tokens = set(text.split())
    if any(c["cik"] in tokens for entry in entries for c in entry["candidates"]):
        return "a candidate's CIK stands as a word"
    return None


def read_batches(pool_path: str, seal_path: str, out: str, dry: bool) -> dict:
    name, spec, template = sealed_template(seal_path)
    pool, pool_sha256 = read_pool(pool_path, spec["shown"])
    entries = [entry for entry in pool["lists"] if entry["candidates"]]
    groups = list(dict.fromkeys(entry["group_id"] for entry in entries))
    sizes = spec["sizes"](len(groups)) if groups else []
    root = pathlib.Path(out)
    summary = {"lists": len(entries), "groups": len(groups), "lists_without_candidates": len(pool["lists"]) - len(entries), "batches": sizes}
    if dry or not groups:
        return summary | {"written": False}
    if root.exists() and any(root.iterdir()):
        raise probe.Refused("output_exists", f"{out} is not empty: nothing is replaced")
    rows, ids_lines, start = [], [], 0
    for number, size in enumerate(sizes, 1):
        chosen, start = set(groups[start:start + size]), start + size
        mine = [entry for entry in entries if entry["group_id"] in chosen]
        text, ids = batch_text(number, mine, spec["shown"])
        batch = root / f"batches/batch-{number:02d}.txt"
        prompt = template.replace("{batch_path}", str(batch.resolve())).replace("{list_count}", str(len(mine)))
        why = blind_failure(prompt, text, mine)
        if why:
            raise probe.Refused("blind_failed", f"batch {number:02d}: {why}; nothing more written")
        ids_lines += ids
        put(batch, text)
        put(root / f"prompts/batch-{number:02d}.prompt.txt", prompt)
        rows.append({"batch": number, "lists": len(mine), "groups": len(chosen), "batch_file": f"batches/batch-{number:02d}.txt",
                     "batch_sha256": file_sha(batch), "prompt_file": f"prompts/batch-{number:02d}.prompt.txt",
                     "prompt_sha256": file_sha(root / f"prompts/batch-{number:02d}.prompt.txt"), "prompt_bytes": len(prompt.encode())})
    put(root / "ids/batches.ids", "".join(ids_lines))
    manifest = {"schema": READ_MANIFEST_SCHEMA, "prompt": name, "seal_sha256": spec["seal"], "template_sha256": spec["template"],
                "pool_sha256": pool_sha256, "pool_header": pool["header"], "lists": len(entries), "ids_sha256": file_sha(root / "ids/batches.ids"),
                "batches": rows}
    put(root / "ids/manifest.json", json.dumps(manifest, indent=1, sort_keys=True) + "\n")
    for folder in ("batches", "prompts"):
        (root / folder).chmod(0o555)
    return summary | {"written": True, "manifest_sha256": file_sha(root / "ids/manifest.json")}


def put(path: pathlib.Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "x", encoding="utf-8") as fh:
        fh.write(text)
    path.chmod(0o444)


def read_batches_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py read-batches", description="Arms R2 and R7: the readers' batches and prompts")
    parser.add_argument("--pool", required=True, help="the arms' pick pool (a dry run's --pick-pool with --pick-words 400 and --pick-top 10, or 30 for r7-pick/1)")
    parser.add_argument("--seal", required=True, help="r2-pick/1's or r7-pick/1's seal file; template.txt lies beside it")
    parser.add_argument("--out", required=True, help="an empty or absent folder for batches/, prompts/ and ids/")
    parser.add_argument("--dry-run", action="store_true", help="count lists and batches; write nothing")
    args = parser.parse_args(argv)
    try:
        summary = read_batches(args.pool, args.seal, args.out, args.dry_run)
    except probe.Refused as why:
        return trial_c.refusal(why)
    sys.stdout.write(json.dumps({"schema": READ_MANIFEST_SCHEMA, **summary}, sort_keys=True) + "\n")
    return probe.EXIT_OK


# ---- read-check --------------------------------------------------------------------------------

PICK_LINE = re.compile(r"(L\d+)[\t ]+(\d{2}|none)")
# A Read result line: its 1-based number, a tab (or an arrow), the file's line (R2's 9 dev transcripts, 2026-12-19).
READ_RESULT_LINE = re.compile(r" *(\d+)[\t\u2192](.*)")
HARNESS_HEAD, HARNESS_TAIL = "[Workflow harness — computed task]", "The computed task text follows:"
READ_TAG = "read:r2"
SUFFIX = re.compile(r"(retry1|limit[12])?")
# Arm -> its readers' description tag and the subfolder of read-batches' folder for its answers and reports. R5 and R6
# read R2's batches and prompts; only the reader's model differs, and their check confirms it (amendment 2026-12-19 (2)).
# R7 and R8 read the top-30 batches of `r7-pick/1` (amendment 2026-12-20).
READ_ARMS = {"R2": (READ_TAG, ""), "R5": ("r5pick", "r5"), "R6": ("r6pick", "r6"), "R7": ("r7pick", "r7"), "R8": ("r8pick", "r8")}
MODEL_CHECKED = ("R5", "R6", "R7", "R8")
ARM_PROMPTS = {"R2": READ_PROMPT, "R5": READ_PROMPT, "R6": READ_PROMPT, "R7": TOP30_PROMPT, "R8": TOP30_PROMPT}


def picks_block(text: str, name: str, want: list[tuple[str, set[str]]]) -> tuple[list[tuple[str, str]] | None, str | None, int]:
    """The answer lines of one batch, or why it is malformed; and the count of non-empty lines outside the block."""
    lines = [line.strip() for line in text.replace("\r\n", "\n").split("\n")]
    heads = [i for i, line in enumerate(lines) if line == f"PICKS {name}"]
    ends = [i for i, line in enumerate(lines) if line == "END PICKS"]
    if len(heads) != 1 or len(ends) != 1 or ends[0] <= heads[0]:
        return None, "no single PICKS ... END PICKS block", 0
    body = lines[heads[0] + 1:ends[0]]
    outside = sum(1 for i, line in enumerate(lines) if line and not heads[0] <= i <= ends[0])
    if len(body) != len(want):
        return None, f"{len(body)} lines for {len(want)} lists", outside
    got = []
    for line, (lid, shown) in zip(body, want):
        match = PICK_LINE.fullmatch(line)
        if not match or match.group(1) != lid:
            return None, f"the line for {lid} is not '{lid}<TAB><NN or none>'", outside
        if match.group(2) != trial_c_pick.NONE and match.group(2) not in shown:
            return None, f"{lid}: {match.group(2)} is not a shown number", outside
        got.append((lid, match.group(2)))
    return got, None, outside


def read_ids(root: pathlib.Path, manifest: dict) -> dict[int, dict[str, dict[str, tuple]]]:
    """batch -> list id -> NN -> (group, CIK, list, list sha256), checked against the manifest."""
    ids_path = root / "ids/batches.ids"
    if file_sha(ids_path) != manifest["ids_sha256"]:
        raise probe.Refused("input_schema_mismatch", "batches.ids differs from the manifest")
    ids: dict[int, dict[str, dict[str, tuple]]] = collections.defaultdict(dict)
    for row in ids_path.read_text(encoding="utf-8").splitlines():
        batch, lid, nn, group_id, cik, number, list_sha256 = row.split("\t")
        ids[int(batch)].setdefault(lid, {})[nn] = (group_id, cik, int(number), list_sha256)
    return ids


def wanted(lists: dict[str, dict]) -> list[tuple[str, set[str]]]:
    return [(lid, set(lists[lid])) for lid in sorted(lists, key=lambda x: int(x[1:]))]


def task_body(task: str) -> str | None:
    """The prompt as the harness sent it: None unless line 1 is the header and every later line is indented 2 spaces."""
    lines = task.split("\n")
    if len(lines) < 2 or not lines[0].startswith(HARNESS_HEAD) or not lines[0].endswith(HARNESS_TAIL):
        return None
    if not all(line.startswith("  ") for line in lines[1:]):
        return None
    return "\n".join(line[2:] for line in lines[1:])


def transcript_problems(found: list[pathlib.Path], prompt: str, batch: pathlib.Path, text: str, model: str | None = None) -> list[str]:
    """With a model (R5, R6), the answer may also come as the last assistant text with no SubagentHandback: 3 of the 9
    dev readers of R5 answered so, 0 of R6's 9 and 0 of R2's 9 (`wf_ebe1d26a-dfc`, 2026-12-19)."""
    if len(found) != 1:
        return ["no_transcript" if not found else "two_transcripts"]
    users, tools, results, models, said = [], [], {}, set(), []
    transcript = found[0].with_name(found[0].name.replace(".meta.json", ".jsonl"))
    for raw in transcript.read_text(encoding="utf-8").splitlines():
        line = json.loads(raw)
        message = line.get("message") or {}
        if line.get("type") == "user" and isinstance(message.get("content"), str):
            users.append(message["content"])
        if line.get("type") == "user" and isinstance(message.get("content"), list):
            results |= {t.get("tool_use_id"): t.get("content") for t in message["content"] if t.get("type") == "tool_result"}
        if line.get("type") == "assistant":
            models.add(str(message.get("model")))
        if line.get("type") == "assistant" and isinstance(message.get("content"), list):
            tools += [(t.get("name"), t.get("input") or {}, t.get("id")) for t in message["content"] if t.get("type") == "tool_use"]
            said += [t.get("text") for t in message["content"] if t.get("type") == "text"]
    problems = []
    task = next((u for u in users if u.startswith(HARNESS_HEAD)), "")
    if task_body(task) != prompt:
        problems.append("prompt_not_exact")
    if model is not None and models != {model}:
        problems.append(f"model {sorted(models)}")
    other = [t for t in tools if t[0] != "SubagentHandback" and not (t[0] == "Read" and t[1].get("file_path") == str(batch))]
    if other:
        problems.append(f"tools {sorted({t[0] for t in other})}")
    handback = [t for t in tools if t[0] == "SubagentHandback"]
    as_text = model is not None and not handback and bool(said) and said[-1] == text
    if not as_text and (len(handback) != 1 or handback[0][1].get("message") != text):
        problems.append("handback")
    reads = [results.get(t[2]) for t in tools if t[0] == "Read"]
    if not reads:
        problems.append("no_read")
    else:
        problems += read_gaps(reads, batch)
    return problems


def read_gaps(reads: list, batch: pathlib.Path) -> list[str]:
    """The batch's lines 1 to its `=== END OF BATCH NN ===` line, each shown by a Read result as the file holds it.
    R2's 9 dev transcripts (2026-12-19): 7 needed a second Read, the first having stopped at a line from 257 to 274."""
    shown: dict[int, str] = {}
    for content in reads:
        body = content if isinstance(content, str) else "".join(c.get("text", "") for c in content or [] if isinstance(c, dict))
        for line in body.split("\n"):
            match = READ_RESULT_LINE.fullmatch(line)
            if match:
                shown.setdefault(int(match.group(1)), match.group(2))
    lines = batch.read_text(encoding="utf-8").split("\n")
    end = max((n for n, line in enumerate(lines, 1) if line.startswith("=== END OF BATCH ")), default=len(lines))
    missing = [n for n in range(1, end + 1) if n not in shown]
    changed = [n for n in range(1, end + 1) if n in shown and shown[n] != lines[n - 1]]
    return ([f"read_incomplete {len(missing)} of {end} lines"] if missing else []) + ([f"read_differs {len(changed)} lines"] if changed else [])


def arm_folder(root: pathlib.Path, arm: str, model: str | None) -> tuple[str, pathlib.Path]:
    """The arm's tag and answers folder; R5 to R8 need the reader's model, R2 takes none (its check is as registered)."""
    if arm not in READ_ARMS:
        raise probe.Refused("invalid_argument", f"--arm is one of {', '.join(READ_ARMS)}")
    if arm in MODEL_CHECKED and not model:
        raise probe.Refused("invalid_argument", f"--model is required for {arm}")
    if arm not in MODEL_CHECKED and model:
        raise probe.Refused("invalid_argument", f"{arm}'s check is as registered: it takes no --model")
    tag, sub = READ_ARMS[arm]
    return tag, root / sub


def arm_manifest(root: pathlib.Path, arm: str) -> tuple[dict, dict]:
    """read-batches' manifest and its prompt's registration, refused unless the batches are of the arm's prompt."""
    manifest = json.loads((root / "ids/manifest.json").read_text(encoding="utf-8"))
    if manifest.get("prompt") != ARM_PROMPTS[arm]:
        raise probe.Refused("prompt_mismatch", f"{root} holds batches of {manifest.get('prompt')!r}; {arm} reads those of {ARM_PROMPTS[arm]}")
    return manifest, read_prompts()[ARM_PROMPTS[arm]]


def read_check(folder: str, output: str, transcripts: str, suffix: str, arm: str = "R2", model: str | None = None) -> list[dict]:
    """Saves each item's text as `[ARM/]answers/batch-NN[.SUFFIX].txt`, then checks it; one report a run, never replaced."""
    if not SUFFIX.fullmatch(suffix):
        raise probe.Refused("invalid_argument", "SUFFIX is '', retry1, limit1 or limit2")
    root = pathlib.Path(folder)
    tag_head, home = arm_folder(root, arm, model)
    manifest, _spec = arm_manifest(root, arm)
    rows_by_batch = {row["batch"]: row for row in manifest["batches"]}
    ids = read_ids(root, manifest)
    result = json.loads(pathlib.Path(output).read_text(encoding="utf-8"))["result"]
    items = json.loads(result) if isinstance(result, str) else result
    if not isinstance(items, list) or not items or any(not isinstance(i, dict) or i.get("kind") != "picks" or not isinstance(i.get("batch"), int) or isinstance(i.get("batch"), bool) for i in items):
        raise probe.Refused("input_unparseable", "the workflow output's result must list items of kind 'picks' with an integer batch")
    if len({i["batch"] for i in items}) != len(items) or any(i["batch"] not in rows_by_batch for i in items):
        raise probe.Refused("input_unparseable", "a batch is listed twice or is not in the manifest")
    report = home / f"private/check-reads{'-' + suffix if suffix else ''}.json"
    if report.exists():
        raise probe.Refused("output_exists", f"{report} exists: a suffix is used once")
    metas: dict[str, list[pathlib.Path]] = {}
    for meta in pathlib.Path(transcripts).glob("agent-*.meta.json"):
        metas.setdefault(json.loads(meta.read_text(encoding="utf-8")).get("description", ""), []).append(meta)
    rows = []
    for item in sorted(items, key=lambda i: i["batch"]):
        number, text = item["batch"], item.get("text") or ""
        row = rows_by_batch[number]
        batch, prompt_path = root / row["batch_file"], root / row["prompt_file"]
        dest = home / f"answers/batch-{number:02d}{'.' + suffix if suffix else ''}.txt"
        dest.parent.mkdir(parents=True, exist_ok=True)
        with open(dest, "x", encoding="utf-8") as fh:
            fh.write(text)
        problems = []
        if file_sha(batch) != row["batch_sha256"]:
            problems.append("batch_file_changed")
        if file_sha(prompt_path) != row["prompt_sha256"] or prompt_path.stat().st_size != row["prompt_bytes"]:
            problems.append("prompt_file_changed")
        _got, why, outside = picks_block(text, batch.name, wanted(ids[number]))
        if why:
            problems.append("format:" + why)
        tag = f"{tag_head}:{number:02d}"
        problems += transcript_problems(metas.get(tag, []), prompt_path.read_text(encoding="utf-8"), batch.resolve(), text, model)
        rows.append({"tag": tag, "batch": number, "suffix": suffix, "ok": not problems, "problems": problems, "lines_outside_block": outside,
                     "file": str(dest.relative_to(root)), "sha256": file_sha(dest)} | ({"model": model} if model else {}))
    report.parent.mkdir(parents=True, exist_ok=True)
    with open(report, "x", encoding="utf-8") as fh:
        json.dump(rows, fh, indent=1)
    return rows


def read_check_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py read-check", description="Arms R2, R5 to R8: save and check the readers' answers")
    parser.add_argument("folder", help="read-batches' folder")
    parser.add_argument("output", help="the workflow output: result = [{kind: picks, batch: <int>, text: <final message>}]")
    parser.add_argument("transcripts", help="the workflow run's transcript folder; each reader's description is read:r2:NN or rXpick:NN (X = 5 to 8)")
    parser.add_argument("suffix", help="'' for the first run; retry1 after a FAIL; limit1, limit2 after a usage limit")
    parser.add_argument("--arm", default="R2", help="R2 (default), R5, R6 (R2's batches), R7 or R8 (r7-pick/1's); R5 to R8 keep their answers and reports in r5/ to r8/")
    parser.add_argument("--model", help="R5 to R8: the model id every assistant message of each transcript must carry")
    args = parser.parse_args(argv)
    try:
        rows = read_check(args.folder, args.output, args.transcripts, args.suffix, args.arm, args.model)
    except probe.Refused as why:
        return trial_c.refusal(why)
    for row in rows:
        sys.stdout.write(f"{row['tag']} {'PASS' if row['ok'] else 'FAIL ' + str(row['problems'])}\n")
    sys.stdout.write(f"reads {args.suffix or 'first'} batches {len(rows)} pass {sum(r['ok'] for r in rows)} fail {sum(not r['ok'] for r in rows)}\n")
    return probe.EXIT_OK


# ---- read-picks --------------------------------------------------------------------------------


def passing_answers(root: pathlib.Path, batches: list[int], home: pathlib.Path | None = None, model: str | None = None) -> tuple[dict[int, pathlib.Path], dict[str, str]]:
    """Per batch its one passing answer; a batch with none is refused, whether it failed once or twice. With a model,
    each passing answer's check must have confirmed that model."""
    passing: dict[int, list[dict]] = collections.defaultdict(list)
    reports = {}
    for report in sorted(((home or root) / "private").glob("check-reads*.json")):
        reports[report.name] = file_sha(report)
        for row in json.loads(report.read_text(encoding="utf-8")):
            if row["ok"]:
                passing[row["batch"]].append(row)
    bad = [f"{b:02d} ({len(passing[b])} passing)" for b in batches if len(passing[b]) != 1]
    if bad:
        raise probe.Refused("reads_incomplete", f"batches without exactly one passing answer: {', '.join(bad)}; nothing written")
    files = {}
    for number in batches:
        row = passing[number][0]
        path = root / row["file"]
        if file_sha(path) != row["sha256"]:
            raise probe.Refused("input_schema_mismatch", f"{path} differs from its check report")
        if model is not None and row.get("model") != model:
            raise probe.Refused("model_mismatch", f"batch {number:02d}: its check confirmed {row.get('model')!r}, not {model!r}")
        files[number] = path
    return files, reports


def read_picks(folder: str, pool_path: str, model: str, run_id: str, arm: str = "R2") -> tuple[dict, dict]:
    root = pathlib.Path(folder)
    _tag, home = arm_folder(root, arm, model if arm in MODEL_CHECKED else None)
    manifest, spec = arm_manifest(root, arm)
    pool, pool_sha256 = read_pool(pool_path, spec["shown"])
    if manifest.get("schema") != READ_MANIFEST_SCHEMA or manifest.get("pool_sha256") != pool_sha256:
        raise probe.Refused("pool_mismatch", f"the batches were rendered from another pool than {pool_path}")
    by_list = {(e["group_id"], e["list_sha256"]): e for e in pool["lists"]}
    ids = read_ids(root, manifest)
    files, reports = passing_answers(root, [row["batch"] for row in manifest["batches"]], home, model if arm in MODEL_CHECKED else None)
    picks, outside = [], 0
    for row in manifest["batches"]:
        number = row["batch"]
        got, why, lines_outside = picks_block(files[number].read_text(encoding="utf-8"), pathlib.Path(row["batch_file"]).name, wanted(ids[number]))
        if why:
            raise probe.Refused("input_unparseable", f"batch {number:02d}: a passing answer does not parse: {why}")
        outside += lines_outside
        for lid, nn in got:
            values = list(ids[number][lid].values())
            group_id, _cik, number_in_group, list_sha256 = values[0]
            if any(v[0] != group_id or v[3] != list_sha256 for v in values):
                raise probe.Refused("input_schema_mismatch", f"batch {number:02d} {lid}: the ids mix lists")
            entry = by_list.get((group_id, list_sha256))
            if entry is None:
                raise probe.Refused("pool_mismatch", f"batch {number:02d} {lid}: not a list of the pool")
            cik = None if nn == trial_c_pick.NONE else ids[number][lid][nn][1]
            if cik is not None and {c["nn"]: c["cik"] for c in entry["candidates"]}.get(nn) != cik:
                raise probe.Refused("pool_mismatch", f"batch {number:02d} {lid}: {nn} is another filer in the pool")
            picks.append({"batch": number, "list_id": lid, "group_id": group_id, "list": number_in_group, "list_sha256": list_sha256,
                          "candidates": len(entry["candidates"]), "outcome": "ok", "pick": nn, "cik": cik})
    answered = {(p["group_id"], p["list_sha256"]) for p in picks}
    unshown = [key for key, entry in by_list.items() if not entry["candidates"]]
    if len(picks) != len(answered) or answered | set(unshown) != set(by_list):
        raise probe.Refused("input_schema_mismatch", "the answers do not cover every list of the pool with a candidate exactly once")
    picks += [{"batch": None, "list_id": None, "group_id": g, "list": by_list[(g, s)]["list"], "list_sha256": s, "candidates": 0,
               "outcome": "no_candidates", "pick": None, "cik": None} for g, s in unshown]
    result = {"schema": trial_c_pick.SCHEMA, "mode": "send", "stopped": None, "prompt": ARM_PROMPTS[arm], "model": model, "run_id": run_id,
              "provider": None, "temperature": None, "max_tokens": None, "cap_micro_usd": None, "spent_micro_usd": None, "worst_case_micro_usd": None,
              "pool_header": pool["header"], "pool_sha256": pool_sha256, "groups_sha256": pool["header"]["groups_sha256"],
              "prompt_pair_sha256": spec["template"], "seal_sha256": spec["seal"], "ids_sha256": manifest["ids_sha256"],
              "check_reports_sha256": reports, "answers_sha256": {f"{n:02d}": file_sha(p) for n, p in files.items()}, "picks": picks}
    if arm != "R2":
        result["reader_arm"] = arm
    shown = [p for p in picks if p["outcome"] == "ok"]
    counts = {"batches": len(files), "lists": len(shown), "picks": sum(p["pick"] != trial_c_pick.NONE for p in shown),
              "none": sum(p["pick"] == trial_c_pick.NONE for p in shown), "no_candidates": len(unshown),
              "by_number": dict(sorted(collections.Counter(p["pick"] for p in shown).items())), "lines_outside_block": outside}
    return result, counts


def read_picks_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py read-picks", description="Arms R2, R5 to R8: the checked answers as a pick result")
    parser.add_argument("--folder", required=True, help="read-batches' folder, holding read-check's answers and reports")
    parser.add_argument("--pool", required=True, help="the pool the batches were rendered from")
    parser.add_argument("--model", required=True, help="R2: the reader's agent type; R5 to R8: the model id read-check confirmed")
    parser.add_argument("--run-id", required=True, help="the workflow run id")
    parser.add_argument("--out", required=True, help="the pick result to write, never replaced")
    parser.add_argument("--arm", default="R2", help="R2 (default), R5, R6, R7 or R8: whose checked answers")
    args = parser.parse_args(argv)
    try:
        result, counts = read_picks(args.folder, args.pool, args.model, args.run_id, args.arm)
        data = json.dumps(result, sort_keys=True).encode() + b"\n"
        write_once(args.out, data)
    except probe.Refused as why:
        return trial_c.refusal(why)
    sys.stdout.write(json.dumps({**counts, "out_sha256": trial_c.digest(data)}, sort_keys=True) + "\n")
    return probe.EXIT_OK


# ---- arm-pairs ---------------------------------------------------------------------------------

PAIR_RULES_SHA256 = bars.PAIR_RULES_SHA256
# The labeller template of the rehearsal and TC8b (`trial-b2/tools/pairs-instruction-v1.template.txt`).
PAIR_TEMPLATE_SHA256 = "8d5f40b2c32c74ff2afdec77a9482817813bd4b98d3dee01a36fca655b1eb46e"
PAIR_SEED, PAIR_CHUNK = "link-pairs/1:", 60
SERIES = ("series-1", "series-2")
ARM_NAME = re.compile(r"[A-Za-z0-9]+")
# Arm -> (prompt, reader_arm) of its pick file: read-picks writes its arm's prompt and, for R5 to R8, the arm; R3's file
# is `trial_c.py pick`'s under its own prompt. Without the prompt an R2 file passed as R3, or the reverse, was accepted.
PICK_FILES = {"R2": (READ_PROMPT, None), "R3": ("r3-pick/1", None), "R5": (READ_PROMPT, "R5"), "R6": (READ_PROMPT, "R6"),
              "R7": (TOP30_PROMPT, "R7"), "R8": (TOP30_PROMPT, "R8")}
# The filers per list of a pick file's pool, by its arm: R7 and R8 picked over the top 30, the others over the top 10.
PICK_SHOWN = {"R7": TOP30_SHOWN, "R8": TOP30_SHOWN}


def arm_args(values: list[str], what: str) -> dict[str, str]:
    """`NAME=FILE` pairs, each name once, as written on the command line."""
    arms = {}
    for value in values:
        name, _, path = value.partition("=")
        if not ARM_NAME.fullmatch(name) or not path or name in arms:
            raise probe.Refused("invalid_argument", f"{what} is NAME=FILE, each name once: {value!r}")
        arms[name] = path
    return arms


def read_send(path: str) -> dict:
    """The registered chain v2's send: completed, under the rank rule, no stage-4 request."""
    result = bars.read_result(path)
    if result.get("mode") != "send" or result.get("stopped") is not None or result.get("link") != "rank":
        raise probe.Refused("input_schema_mismatch", f"{path} is not a completed send under the rank rule")
    if any(r.get("stage4") for r in result["groups"]) or any("rank_rule" not in r for r in result["groups"]):
        raise probe.Refused("input_schema_mismatch", f"{path} holds a stage-4 request or a group without a rank-rule record")
    return result


def read_arm(path: str, send: dict) -> dict:
    """An arm's dry run: the rank rule with the c3 search and a pick file, on the send's group list, census and
    exclusions; its `category` groups are the send's."""
    result = bars.read_result(path)
    search = result.get("search") or {}
    if result.get("mode") != "dry_run" or result.get("stopped") is not None or result.get("link") != "rank":
        raise probe.Refused("input_schema_mismatch", f"{path} is not a completed rank-rule dry run")
    if not search.get("fold_ies") or not search.get("fill") or not search.get("pick") or search.get("lead_tokens") or search.get("expansion_sha256"):
        raise probe.Refused("input_schema_mismatch", f"{path} is not the c3 search (fold, fill) with a pick file")
    for key in ("census_at", "extract_version", "oracle_sha256"):
        if result.get(key) != send.get(key):
            raise probe.Refused("input_schema_mismatch", f"{path}: {key} is not the send's")
    if result["labels"]["groups_sha256"] != send["labels"]["groups_sha256"]:
        raise probe.Refused("input_schema_mismatch", f"{path} ran on another group list than the send")
    mine = {r["group_id"]: r for r in result["groups"]}
    theirs = {r["group_id"]: r for r in send["groups"]}
    if set(mine) != set(theirs) or any(mine[g]["label"] != theirs[g]["label"] for g in mine):
        raise probe.Refused("input_schema_mismatch", f"{path}: the groups or their labels are not the send's")
    if any((mine[g]["excluded"], mine[g].get("excluded_co_filers")) != (theirs[g]["excluded"], theirs[g].get("excluded_co_filers")) for g in mine):
        raise probe.Refused("exclusions_differ", f"{path}: a group excludes other filers than the send")
    if any(r["label"] == "category" and "pick" not in r["rank_rule"] for r in result["groups"]):
        raise probe.Refused("input_schema_mismatch", f"{path}: a `category` group carries no pick rows")
    return result


def read_pick_file(path: str, arm: dict, shown: int = READ_SHOWN) -> dict:
    """The pick file the arm's run names by sha256, over a pool of the arm's shape."""
    raw = pathlib.Path(path).read_bytes() if pathlib.Path(path).is_file() else None
    if raw is None:
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    if trial_c.digest(raw) != arm["search"]["pick"]["sha256"]:
        raise probe.Refused("input_schema_mismatch", f"{path} is not the pick file its arm's run read")
    picks = json.loads(raw)
    header = picks.get("pool_header") or {}
    if (header.get("pool"), header.get("words"), header.get("fold_ies")) != (shown, READ_WORDS, True) or not header.get("fill_sha256"):
        raise probe.Refused("pool_mismatch", f"{path} picked over a pool that is not the top {shown} at {READ_WORDS} words with the c3 search")
    return picks


def category(result: dict) -> list[dict]:
    return [r for r in result["groups"] if r["label"] == "category"]


def picked_pairs(result: dict) -> set[tuple[str, str]]:
    return {(r["group_id"], c) for r in category(result) for c in r["rank_rule"]["links"]}


def read_label_files(paths: list[str]) -> dict[tuple[str, str], str]:
    """Every file's joined labels; a pair labelled in two files is refused."""
    labels: dict[tuple[str, str], str] = {}
    for path in paths:
        got = bars.read_pair_labels(path)
        both = set(got) & set(labels)
        if both:
            raise probe.Refused("labels_overlap", f"{path}: {len(both)} pairs are labelled in an earlier file")
        labels |= got
    return labels


def arm_pairs(args) -> dict:
    send = read_send(args.result)
    arms = {name: read_arm(path, send) for name, path in arm_args(args.arm, "--arm").items()}
    if not arms:
        raise probe.Refused("invalid_argument", "--arm names at least one arm run")
    for path, want in ((args.rules, PAIR_RULES_SHA256), (args.template, PAIR_TEMPLATE_SHA256)):
        if not pathlib.Path(path).is_file() or file_sha(path) != want:
            raise probe.Refused("input_schema_mismatch", f"{path} is not the registered text (sha256)")
    _meta, groups = trial_c.read_groups(args.groups)
    oracle = trial_c.read_oracle(args.oracle)
    if send["labels"]["groups_sha256"] != file_sha(args.groups) or send["oracle_sha256"] != file_sha(args.oracle):
        raise probe.Refused("input_schema_mismatch", "the group list or the oracle is not the send's")
    labelled = read_label_files(args.labels)
    sets = {name: picked_pairs(run) for name, run in arms.items()}
    records = {r["group_id"]: r for r in send["groups"]}
    union = set().union(*sets.values())
    excluded = {g: trial_c.excluded_set(r["excluded"]) | set(r.get("excluded_co_filers", [])) for g, r in records.items()}
    leaked = sorted((g, c) for g, c in union if c in excluded[g])
    if leaked:
        raise probe.Refused("excluded_pair", f"{len(leaked)} picked pairs name a company the group's record excludes; nothing written")
    new = {p for p in union if p not in labelled}
    register = trial_c.read_register(args.census)
    if register["meta"]["at"] != send["census_at"] or register["meta"]["extract_version"] != send["extract_version"]:
        raise probe.Refused("input_schema_mismatch", "the export is not the send's census")
    corpus = probe.Corpus(register["index"], register["filings"], "held")
    bodies, no_body = {}, []
    wanted_groups = {g for g, _c in new}
    for first in trial_c.chosen_firsts(args.window, {g: groups[g] for g in records}):
        g = first["group_id"]
        corpus.advance(first["t"])
        if g not in wanted_groups:
            continue
        story = trial_c.cut_bytes(first["text"], trial_c.STAGE4_STORY_BYTES)
        for _g, cik in sorted(p for p in new if p[0] == g):
            passage = trial_c.best_passage(register, corpus, cik, sorted(probe.tokens_of(oracle[g])))
            if passage is None:
                no_body.append((g, cik))
            else:
                bodies[(g, cik)] = (story, oracle[g], passage)
    if set(bodies) | set(no_body) != new:
        raise probe.Refused("input_schema_mismatch", "not every new pair is placed once")
    summary = {"arms": {name: {"pairs": len(s), "new": len(s & new)} for name, s in sets.items()}, "pairs": len(union),
               "already_labelled": len(union - new), "new": len(new), "no_body": len(no_body), "excluded_pairs": len(leaked),
               "groups_with_story_names": sum(1 for r in records.values() if r["excluded"].get("story_names"))}
    order = sorted(bodies, key=lambda p: (pair_hash(p[0]), pair_hash(p[0], p[1])))
    sizes = batch_split(len(order))
    summary["batches"] = sizes
    if args.dry_run or not order and not no_body:
        return summary | {"written": False}
    return summary | write_pairs(args, order, bodies, no_body, sets, sizes)


def pair_hash(*parts: str) -> str:
    return trial_c.digest((PAIR_SEED + ":".join(parts)).encode())


def batch_split(n: int) -> list[int]:
    if not n:
        return []
    count = math.ceil(n / PAIR_CHUNK)
    return [n // count + (1 if i < n % count else 0) for i in range(count)]


def write_pairs(args, order: list, bodies: dict, no_body: list, sets: dict, sizes: list[int]) -> dict:
    """TC8b's files under OUT/pairs: batches, ids (the last field names the arms a pair is in), prompts, manifest."""
    out = pathlib.Path(args.out) / "pairs"
    if out.exists():
        raise probe.Refused("output_exists", f"{out} exists: nothing is replaced")
    rules = pathlib.Path(args.rules).read_bytes().decode("utf-8")
    template = pathlib.Path(args.template).read_text(encoding="utf-8")
    rows, start, seen = [], 0, set()
    for number, size in enumerate(sizes, 1):
        chunk, start = order[start:start + size], start + size
        lines, ids, stories, last = [], [], 0, None
        for k, (g, cik) in enumerate(chunk, 1):
            story, text, passage = bodies[(g, cik)]
            if g != last:
                stories, last = stories + 1, g
                lines.append(f"\n=== STORY {stories} ===\n{wrap(story)}\n=== END STORY {stories} ===\n")
            pid = "p" + pair_hash(g, cik)[:10]
            if pid in seen:
                raise probe.Refused("input_schema_mismatch", "two pairs share a pair_id")
            seen.add(pid)
            lines.append(f"\n--- PAIR {k} of {size}: {pid} (story {stories}) ---\nCategory: {wrap(text)}\nPassage:\n{wrap(passage)}\n--- END PAIR {k} ---\n")
            ids.append(f"{k}\t{pid}\t{g}\t{cik}\t{','.join(name for name, s in sets.items() if (g, cik) in s)}\n")
        head = (f"Pair labels: {size} pairs under {stories} news stories. A story block starts with '=== STORY <s> ===' and ends with "
                f"'=== END STORY <s> ==='; the pairs of that story follow it, each from '--- PAIR <n> of {size}: <pair_id> (story <s>) ---' "
                f"to '--- END PAIR <n> ---'.\n")
        batch = out / f"batches/batch-{number:02d}.txt"
        put(batch, head + "".join(lines))
        put(out / f"batches/batch-{number:02d}.ids", "".join(ids))
        prompt = rules + template.replace("<BATCH>", str(batch.resolve())).replace("<N>", str(size))
        row = {"batch": number, "pairs": size, "stories": stories, "batch_sha256": file_sha(batch), "ids_sha256": file_sha(out / f"batches/batch-{number:02d}.ids")}
        for series in SERIES:
            path = out / f"prompts/{series}/batch-{number:02d}.prompt.txt"
            put(path, prompt)
            row[f"prompt_{series}"] = {"bytes": path.stat().st_size, "sha256": file_sha(path)}
        rows.append(row)
    put(out / "no-body.tsv", "".join(f"{g}\t{cik}\tno_passage\n" for g, cik in sorted(no_body)))
    inputs = {"result": file_sha(args.result), "groups": file_sha(args.groups), "oracle": file_sha(args.oracle), "window": file_sha(args.window),
              "export": file_sha(args.census), "rules": PAIR_RULES_SHA256, "template": PAIR_TEMPLATE_SHA256,
              "arms": {name: file_sha(path) for name, path in arm_args(args.arm, "--arm").items()}, "labels": [file_sha(p) for p in args.labels]}
    manifest = {"schema": "chain_census.trial_c_arms.pairs/1", "seed": PAIR_SEED, "chunk": PAIR_CHUNK, "pairs": len(order), "no_body": len(no_body),
                "sets": {name: len(s) for name, s in sets.items()}, "inputs": inputs, "batches": rows}
    put(out / "manifest.json", json.dumps(manifest, indent=1, sort_keys=True) + "\n")
    for folder in [out / "batches", out / "prompts", *(out / f"prompts/{s}" for s in SERIES)]:
        if folder.exists():
            folder.chmod(0o555)
    return {"written": True, "manifest_sha256": file_sha(out / "manifest.json")}


def arm_pairs_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py arm-pairs", description="The search arms' picked pairs no label file holds, for two blind series")
    parser.add_argument("--result", required=True, help="the registered chain v2's send result (TC8)")
    parser.add_argument("--arm", action="append", default=[], help="NAME=FILE: an arm's dry run with --pick; repeat per arm")
    parser.add_argument("--labels", action="append", default=[], help="a joined pair-label file whose pairs are not rendered again (TC8b's)")
    parser.add_argument("--groups", required=True, help="the send's group list")
    parser.add_argument("--oracle", required=True, help="the send's oracle phrases")
    parser.add_argument("--window", required=True, help="B2's window file")
    parser.add_argument("--census", required=True, help="the send's export")
    parser.add_argument("--rules", required=True, help="PAIR-LABELS-v5.md")
    parser.add_argument("--template", required=True, help="pairs-instruction-v1.template.txt")
    parser.add_argument("--out", required=True, help="the folder whose pairs/ subfolder is written")
    parser.add_argument("--dry-run", action="store_true", help="count; write nothing")
    args = parser.parse_args(argv)
    try:
        summary = arm_pairs(args)
    except probe.Refused as why:
        return trial_c.refusal(why)
    sys.stdout.write(json.dumps(summary, sort_keys=True) + "\n")
    return probe.EXIT_OK


# ---- arm-rule ----------------------------------------------------------------------------------

RULE_SCHEMA = "chain_census.trial_c_arms.rule/1"
# The dev loop's lines (`search-loop/RULE.md`, 2026-12-19): 10 of 40 events and a pair precision of 0.47.
DEV_EVENTS, DEV_EVENT_COUNT, PRECISION_LINE = 10, 40, 0.47
# c1-c5, abstain, R1, R2, R3, the ladder's R4, R5, R6 (`search-loop/ladder/RULE.md`, 2026-12-19), then the top 30's R7,
# R8 (`search-loop/top30/RULE.md`, 2026-12-20).
RULES_TRIED_ON_DEV = 14


def events_line(n: int) -> int:
    """The dev rule's 10 of 40 carried to N events: ceil(N × 10 / 40), in integers."""
    return -(-n * DEV_EVENTS // DEV_EVENT_COUNT)


def row_of(pairs: set[tuple[str, str]], labels: dict, events: dict[str, str]) -> dict:
    got = [labels.get(p) for p in sorted(pairs)]
    low = {events[g] for g, c in pairs if labels.get((g, c)) == "yes"}
    high = {events[g] for g, c in pairs if labels.get((g, c)) in ("yes", None)}
    yes = got.count("yes")
    return {"events": len(low), "events_if_unlabelled_were_yes": len(high), "pairs": len(pairs), "yes": yes, "no": got.count("no"),
            "unsure": got.count("unsure"), "unlabelled": got.count(None), "precision": yes / len(pairs) if pairs else None,
            "groups_with_a_link": len({g for g, _c in pairs})}


def marker_spend(store: str, marker_sha256: str) -> dict:
    """The runs a store started under one R-1 marker and their spend, read with the database opened read-only:
    `trial_c_store.Store.spent` over those runs (the stated cost of a closed attempt, else its worst case)."""
    path = pathlib.Path(store, store_mod.DATABASE)
    if not path.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        started = [(run, json.loads(detail)) for run, detail in db.execute("SELECT run_id, detail FROM run_events WHERE event = 'started' ORDER BY at, run_id")]
        runs = [run for run, detail in started if detail.get("r1_marker") == marker_sha256]
        rows = db.execute("SELECT o.attempt_id, o.worst_case, f.cost FROM attempt_events o LEFT JOIN attempt_events f "
                          "ON f.attempt_id = o.attempt_id AND f.event = 'finalised' WHERE o.event = 'opened'").fetchall()
    finally:
        db.close()
    by_run = collections.Counter()
    for attempt_id, worst, cost in rows:
        by_run[store_mod.run_of(attempt_id)] += cost if cost else worst
    purposes = {run: detail.get("purpose") for run, detail in started}
    return {"runs": [{"run_id": run, "purpose": purposes[run], "spent_micro_usd": by_run[run]} for run in runs],
            "spent_micro_usd": sum(by_run[run] for run in runs), "store_spent_micro_usd": sum(by_run.values())}


def arm_rule(args) -> dict:
    send = read_send(args.result)
    arms = arm_args(args.arm, "--arm")
    pick_files = arm_args(args.picks, "--picks")
    if not arms or set(arms) != set(pick_files):
        raise probe.Refused("invalid_argument", "--arm and --picks name the same arms, at least one")
    events = bars.read_events(args.f5_ids, args.f5_output, [r["group_id"] for r in category(send)])
    n = len(set(events.values()))
    if not n:
        raise probe.Refused("input_schema_mismatch", f"{args.result} holds no `category` group: no event to count")
    labels = read_label_files(args.pair_labels)
    reference = row_of(picked_pairs(send), labels, events)
    line = events_line(n)
    out = {"schema": RULE_SCHEMA, "n_events": n, "f5_events_of_the_send": send.get("f5_events"), "events_line": line, "events_line_construction": f"ceil({n} x {DEV_EVENTS} / {DEV_EVENT_COUNT})",
           "precision_line": PRECISION_LINE, "rules_tried_on_the_dev_week": RULES_TRIED_ON_DEV,
           "reference": {"name": "registered chain v2: stage 2 + the rank rule's top 1", **reference}, "arms": {}}
    for name, path in arms.items():
        run = read_arm(path, send)
        picks = read_pick_file(pick_files[name], run, PICK_SHOWN.get(name, READ_SHOWN))
        found = (picks.get("prompt"), picks.get("reader_arm"))
        if found != PICK_FILES.get(name):
            raise probe.Refused("pick_mismatch", f"{pick_files[name]} is a pick file of prompt {found[0]!r} and reader arm {found[1]!r}, not of arm {name}")
        row = row_of(picked_pairs(run), labels, events)
        labelled = row["unlabelled"] == 0 and reference["unlabelled"] == 0
        passed = labelled and row["pairs"] > 0 and row["events"] >= line and row["precision"] >= PRECISION_LINE and row["events"] >= reference["events"]
        rows = [one for r in category(run) for one in r["rank_rule"]["pick"]]
        outcomes = collections.Counter("none" if one["pick"] == trial_c_pick.NONE else ("picked" if one["cik"] else one["outcome"]) for one in rows)
        numbers = collections.Counter(one["pick"] for one in rows if one["cik"])
        out["arms"][name] = {**row, "verdict": "pass" if passed else "fail", "prompt": picks.get("prompt"), "model": picks.get("model"),
                             "report_only": {"lists": len(rows), "outcomes": dict(sorted(outcomes.items())), "picked_numbers": dict(sorted(numbers.items())),
                                             "pick_is_bm25_top_1": numbers.get("01", 0), "store_spent_after_the_picks_micro_usd": picks.get("spent_micro_usd")}}
    if args.store:
        out["spend_under_the_marker"] = marker_spend(args.store, file_sha(args.r1_marker))
    out["inputs_sha256"] = {"result": file_sha(args.result), "f5_ids": file_sha(args.f5_ids), "f5_output": file_sha(args.f5_output),
                            "pair_labels": [file_sha(p) for p in args.pair_labels], **{f"arm {k}": file_sha(v) for k, v in arms.items()},
                            **{f"picks {k}": file_sha(v) for k, v in pick_files.items()}}
    return out


def arm_rule_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py arm-rule", description="The dev loop's pass rule on Trial B2's search arms, scaled to B2's F-5 count")
    parser.add_argument("--result", required=True, help="the registered chain v2's send result (TC8): the reference and N")
    parser.add_argument("--arm", action="append", default=[], help="NAME=FILE: an arm's dry run with --pick")
    parser.add_argument("--picks", action="append", default=[], help="NAME=FILE: the pick file that arm's run read")
    parser.add_argument("--pair-labels", action="append", default=[], required=True, help="a joined pair-label file; repeat (TC8b's, then the arms')")
    parser.add_argument("--f5-ids", required=True, help="the last F-5's batch.ids, as TC8c reads it")
    parser.add_argument("--f5-output", required=True, help="that F-5's passing output")
    parser.add_argument("--store", help="with --r1-marker: report the spend of this store's runs under that marker (the loop store)")
    parser.add_argument("--r1-marker", help="the R-1 marker file the arms' paid runs sent under")
    args = parser.parse_args(argv)
    try:
        if bool(args.store) != bool(args.r1_marker):
            raise probe.Refused("invalid_argument", "--store and --r1-marker go together")
        out = arm_rule(args)
    except probe.Refused as why:
        return trial_c.refusal(why)
    sys.stdout.write(json.dumps(out, sort_keys=True) + "\n")
    return probe.EXIT_OK


COMMANDS = {"kind-replay": kind_replay_main, "read-batches": read_batches_main, "read-check": read_check_main,
            "read-picks": read_picks_main, "arm-pairs": arm_pairs_main, "arm-rule": arm_rule_main}


def main(argv: list[str]) -> int:
    return COMMANDS[argv[0]](argv[1:])


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
