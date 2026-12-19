"""Search-loop idea R1 (`search-loop/r1/RULE.md`, 2026-12-19): a cheap model picks the one linked filer of each
category list out of that list's BM25 top 30, or none.

`trial_c.py --link rank --pick-pool FILE` (a dry run) writes, per distinct category list of a `category` group, the
story's first 3,000 characters, the category text and the top 30 filers after the story-name exclusions, each as the
first 80 words of its business section with its own name words and tickers replaced by `[COMPANY]`.
`trial_c.py pick` asks stage 2's pinned route, through `trial_c_store`'s gate, store and socket, for one strict
`{"pick": "NN" | "none"}` per list; without `--send` it only plans. `trial_c.py --link rank --pick FILE` (a dry run)
rebuilds every list, refuses one the pick file did not answer, and links the union of the picks: `none` is no link.
"""

from __future__ import annotations

import argparse
import collections
import json
import math
import os
import pathlib
import re
import sys

import probe
import trial_c
import trial_c_store as store_mod

POOL_SCHEMA = "chain_census.trial_c.pick_pool/1"
SCHEMA = "chain_census.trial_c.pick/1"
PURPOSE = "r1-pick/1"
# The seal's own sha256; the prompt is read by path from it, as stage 2's is.
REGISTERED_PICK_PROMPTS: dict[str, str | None] = {
    "r1-pick/1": "e2b058e34108a2799180220494c33ba602bb25f8a458bc6267c6986650bdebcf",
    # Search loop R3 (`search-loop/r3/RULE.md`), sealed 2026-12-19T18:16:51Z; registered for Trial B2's arm R3.
    "r3-pick/1": "28fc2537af4a7a0ad756f789840e0e03e696cd0983502de8be824a76f9306f91",
}
TEMPERATURE = 0.0
MAX_TOKENS = 16
RESPONSE_NAME = "r1_pick_1"
# Store purpose and response-schema name per prompt; R3's dev run set these two by `search-loop/r3/tools/pick_r3.py`.
ROLES = {"r3-pick/1": ("r3-pick/1", "r3_pick_1")}
POOL = 30
STORY_CHARS = 3_000
WORDS = 80
# R2 and R3 (Trial B2's search arms) read the BM25 top 10 at 400 words; a pool below `trial_c.TOP` cannot be checked.
WORDS_MAX = 400
MASK = "[COMPANY]"
NONE = "none"
# A one-word name run shorter than this is masked only as the whole name (`AT&T`), not on its own (`at`).
NAME_WORD_MIN = 3
# A one-letter ticker (`A`) is not masked: it would hide every sentence-initial article.
TICKER_MIN = 2
PLACEHOLDERS = ("story", "category", "candidates")
PLACEHOLDER = re.compile(r"\{(story|category|candidates)\}")
TICKER_RUN = re.compile(r"[A-Za-z0-9][A-Za-z0-9.\-]*")
EDGES = re.compile(r"^([^A-Za-z0-9]*)(.*?)([^A-Za-z0-9]*)$", re.S)
# The loop's one store holds every candidate's runs and two weeks (`trial_c_store.LOOP_SHARED_PINS`).
SHARED_PINS, MARKER_PINS = store_mod.LOOP_SHARED_PINS, store_mod.LOOP_MARKER_PINS


# ---- the prompt ------------------------------------------------------------------------------


def load_prompt(seal_path: str, registry: dict[str, str | None] | None = None) -> dict:
    """system.txt and user.txt under a registered seal; user.txt holds each of `PLACEHOLDERS` exactly once."""
    name, hashes, folder = trial_c.read_seal(seal_path, REGISTERED_PICK_PROMPTS if registry is None else registry, "prompt")
    system, user = (trial_c.sealed_bytes(folder, file, hashes, "prompt") for file in trial_c.PROMPT_FILES)
    if trial_c.digest(system + user) != hashes.get(trial_c.PAIR_LINE):
        raise probe.Refused("prompt_mismatch", "system.txt then user.txt is not the sealed pair")
    text = user.decode("utf-8")
    if any(text.count("{" + one + "}") != 1 for one in PLACEHOLDERS):
        raise probe.Refused("prompt_mismatch", f"user.txt must hold each of {PLACEHOLDERS} exactly once")
    return {"name": name, "system": system.decode("utf-8"), "user": text, "pair_sha256": hashes[trial_c.PAIR_LINE]}


def role_of(name: str) -> tuple[str, str]:
    """The store purpose and the response schema's name of a pick prompt."""
    return ROLES.get(name, (PURPOSE, RESPONSE_NAME))


def candidates_text(entry: dict) -> str:
    return "\n\n".join(f"Candidate {one['nn']}\n{one['text']}" for one in entry["candidates"])


def user_of(template: str, entry: dict) -> str:
    """One pass over the template: a placeholder inside a story or a passage is never filled."""
    values = {"story": entry["story"], "category": entry["text"], "candidates": candidates_text(entry)}
    return PLACEHOLDER.sub(lambda m: values[m.group(1)], template)


def body_of(prompt: dict, entry: dict) -> bytes:
    """Stage 2's body on its pinned endpoint; the answer's enum is this list's candidate numbers and `none`."""
    picks = [one["nn"] for one in entry["candidates"]] + [NONE]
    schema = {"type": "object", "additionalProperties": False, "required": ["pick"], "properties": {"pick": {"type": "string", "enum": picks}}}
    body = {
        "model": trial_c.STAGE2_MODEL,
        "messages": [{"role": "system", "content": prompt["system"]}, {"role": "user", "content": user_of(prompt["user"], entry)}],
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        "response_format": {"type": "json_schema", "json_schema": {"name": role_of(prompt.get("name", ""))[1], "strict": True, "schema": schema}},
        "reasoning": {"enabled": False},
        "provider": {
            "order": [trial_c.STAGE2_TAG],
            "allow_fallbacks": False,
            "require_parameters": True,
            "max_price": {"prompt": trial_c.STAGE2_INPUT_PRICE / trial_c.US_PER_MTOK, "completion": trial_c.STAGE2_OUTPUT_PRICE / trial_c.US_PER_MTOK},
        },
        "usage": {"include": True},
    }
    return json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()


def worst_of(body: bytes) -> int:
    """Every body byte an input token, plus `max_tokens` output tokens, at the pinned price."""
    rate_in, rate_out = trial_c.STAGE2_INPUT_PRICE / trial_c.US_PER_MTOK, trial_c.STAGE2_OUTPUT_PRICE / trial_c.US_PER_MTOK
    return math.ceil(len(body) * rate_in) + math.ceil(MAX_TOKENS * rate_out)


def read_pick(outcome: str, body: bytes, entry: dict) -> dict:
    """The picked candidate's number and CIK, `none` with no CIK, or the outcome that drops the answer."""
    if outcome != "ok":
        return {"outcome": "failed" if outcome == "failed" else "unparseable", "pick": None, "cik": None}
    drop, content = trial_c.model_content(body)
    if drop:
        return {"outcome": drop, "pick": None, "cik": None}
    try:
        answer = json.loads(content)
    except (ValueError, RecursionError):
        return {"outcome": "unparseable", "pick": None, "cik": None}
    pick = answer.get("pick") if isinstance(answer, dict) and set(answer) == {"pick"} else None
    by_nn = {one["nn"]: one["cik"] for one in entry["candidates"]}
    if pick == NONE:
        return {"outcome": "ok", "pick": NONE, "cik": None}
    if not isinstance(pick, str) or pick not in by_nn:
        return {"outcome": "schema_violation", "pick": None, "cik": None}
    return {"outcome": "ok", "pick": pick, "cik": by_nn[pick]}


# ---- the pool, in the dry chain ----------------------------------------------------------------


def mask_keys(roster: probe.Roster | None, ciks: set[str]) -> dict:
    """The company's own name runs (legal words dropped) and tickers, over every roster row of its CIKs at T."""
    words, names, tickers = set(), set(), set()
    for cik, name, ticker, _exchange in (roster.rows if roster else []):
        if str(int(cik)) not in ciks:
            continue
        runs = tuple(run for run in trial_c.runs_of(name or "") if run not in probe.LEGAL)
        if runs:
            names.add(runs)
        words.update(run for run in runs if len(run) >= NAME_WORD_MIN)
        if ticker and len(ticker) >= TICKER_MIN:
            tickers.add(ticker)
    return {"words": words, "names": names, "tickers": tickers}


def masked(word: str, keys: dict) -> bool:
    runs = trial_c.runs_of(word)
    if any(run in keys["words"] for run in runs) or (runs and tuple(runs) in keys["names"]):
        return True
    return any(part in keys["tickers"] for part in TICKER_RUN.findall(word))


def head_of(text: str, keys: dict, words: int = WORDS) -> str:
    """The section's first `words` whitespace-separated words; one holding a name run or a ticker is written `MASK`,
    the punctuation at its two ends kept."""
    return " ".join(EDGES.sub(lambda m: m.group(1) + MASK + m.group(3), word) if masked(word, keys) else word for word in text.split()[:words])


def list_sha256(entry: dict) -> str:
    fields = {key: entry[key] for key in ("group_id", "text", "story", "candidates")}
    return trial_c.digest(json.dumps(fields, ensure_ascii=False, sort_keys=True).encode())


def lists_of(chain, first: dict, roster: probe.Roster | None, skip: set[str], reads: list[dict], pool: int = POOL, words: int = WORDS) -> list[dict]:
    """One entry per distinct (text, tokens) category of the group, in draw order: its top `pool` filers after the
    exclusions, each its first `words` words, refused unless their first `trial_c.TOP` are the category's own list."""
    corpus, register, group_id = chain.corpus, chain.register, first["group_id"]
    story = first["text"][:STORY_CHARS]
    seen, entries = set(), []
    for read in reads:
        for category in read["categories"]:
            key = (category["text"], tuple(category["tokens"]))
            if key in seen:
                continue
            seen.add(key)
            query = collections.Counter(dict.fromkeys(category["tokens"], 1))
            new = [cik for cik in trial_c.ranked(corpus, query, first["t"]) if cik not in skip][:pool]
            if new[: trial_c.TOP] != category["category"]:
                raise probe.Refused("pool_mismatch", f"group {group_id[:12]}: the pool's first {trial_c.TOP} are not the category's list")
            candidates = []
            for n, cik in enumerate(new, 1):
                filing = corpus.best[cik]
                text = trial_c.section_text(register, filing)
                candidates.append({"nn": f"{n:02d}", "cik": cik, "text": head_of(text, mask_keys(roster, set(filing.ciks) | {cik}), words)})
            entry = {"group_id": group_id, "list": len(entries), "text": category["text"], "story": story, "candidates": candidates}
            entries.append(entry | {"list_sha256": list_sha256(entry)})
    return entries


class Picker:
    """Collects the pool of every group the chain ranks and, given a pick file, puts its picks in the rank rule."""

    def __init__(self, picks: dict | None, size: int = POOL, words: int = WORDS):
        self.pool: list[dict] = []
        self.picks = picks
        self.size, self.words = size, words
        self.used: set[tuple[str, str]] = set()

    def group(self, chain, first: dict, roster, skip: set[str], reads: list[dict], record: dict) -> None:
        """A `not_category` group has no list and keeps its BM25 rank rule: the rule reads `category` groups only."""
        if record["label"] != "category":
            return
        entries = lists_of(chain, first, roster, skip, reads, self.size, self.words)
        self.pool.extend(entries)
        if self.picks is None:
            return
        rows = []
        for entry in entries:
            key = (entry["group_id"], entry["list_sha256"])
            got = self.picks["picks"].get(key)
            if got is None:
                raise probe.Refused("pick_mismatch", f"group {entry['group_id'][:12]}: the pick file holds no answer for list {entry['list']}")
            self.used.add(key)
            rows.append({"list": entry["list"], "text": entry["text"], "list_sha256": entry["list_sha256"]} | got)
        record["rank_rule"]["links"] = trial_c.by_cik({row["cik"] for row in rows if row["cik"] is not None})
        record["rank_rule"]["pick"] = rows

    def finish(self) -> None:
        if self.picks is not None and set(self.picks["picks"]) != self.used:
            raise probe.Refused("pick_mismatch", f"the pick file answers {len(set(self.picks['picks']) - self.used)} lists this run does not rank")


def pool_header(args, groups_sha256: str, fill: dict | None) -> dict:
    """What a pool depends on besides the export: a pick file is applied only on a run with the same header."""
    header = {"groups_sha256": groups_sha256, "window_sha256": trial_c.digest(pathlib.Path(args.window).read_bytes())}
    header["replay_sha256"] = trial_c.digest(pathlib.Path(args.stage2_replay).read_bytes()) if args.stage2_replay else None
    header.update({"fold_ies": args.fold_ies, "fill_sha256": fill["sha256"] if fill else None})
    return header | {"pool": args.pick_top, "story_chars": STORY_CHARS, "words": args.pick_words, "mask": MASK}


def write_pool(path: str, header: dict, picker: Picker) -> str:
    data = json.dumps({"schema": POOL_SCHEMA, "header": header, "lists": picker.pool}, ensure_ascii=False, sort_keys=True).encode() + b"\n"
    pathlib.Path(path).write_bytes(data)
    return trial_c.digest(data)


def read_pool(path: str) -> tuple[dict, str]:
    file = pathlib.Path(path)
    if not file.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    raw = file.read_bytes()
    try:
        pool = json.loads(raw)
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(pool, dict) or pool.get("schema") != POOL_SCHEMA:
        raise probe.Refused("pool_mismatch", f"{path} is not a {POOL_SCHEMA} file")
    for entry in pool["lists"]:
        if entry.get("list_sha256") != list_sha256(entry):
            raise probe.Refused("pool_mismatch", f"{path}: a list's content differs from its sha256")
    return pool, trial_c.digest(raw)


def read_picks(path: str, header: dict) -> dict:
    """The picks by (group, list sha256) of a completed `pick --send` over a pool of this run's header."""
    file = pathlib.Path(path)
    if not file.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    try:
        result = json.loads(file.read_bytes())
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(result, dict) or result.get("schema") != SCHEMA or result.get("mode") != "send":
        raise probe.Refused("pick_mismatch", f"{path} is not the result of a {SCHEMA} send")
    if result.get("stopped") is not None:
        raise probe.Refused("pick_incomplete", f"{path} is a stopped pick run: {result['stopped'].get('code')}")
    if result.get("pool_header") != header:
        raise probe.Refused("pick_mismatch", f"{path} picked over a pool of another group list, window, replay, fold or fill")
    picks = {(one["group_id"], one["list_sha256"]): {"outcome": one["outcome"], "pick": one["pick"], "cik": one["cik"]} for one in result["picks"]}
    return {"picks": picks, "sha256": trial_c.digest(file.read_bytes()), "prompt": result.get("prompt")}


# ---- `trial_c.py pick` -------------------------------------------------------------------------

BUDGET_HELP = "with --send: the spend of this store's runs under the same R-1 marker may not pass this, in µUSD"


def check_budget(args) -> None:
    """A budget sits under the cap and needs a send: it is read from the store the send writes."""
    if args.budget_micro_usd is None:
        return
    if not args.send or args.cap_micro_usd is None or not 0 < args.budget_micro_usd <= args.cap_micro_usd:
        raise probe.Refused("invalid_argument", "--budget-micro-usd needs --send and is 1 to --cap-micro-usd")



def run(args, env, clock, sleep, transport_factory) -> dict:
    authority = store_mod.authorise(args.send, args.r1_marker, args.panel_result)
    if authority is not None and (not args.store or args.cap_micro_usd is None):
        raise probe.Refused("invalid_argument", "--send needs --store and --cap-micro-usd")
    if args.cap_micro_usd is not None and not 0 < args.cap_micro_usd <= store_mod.CAP_MICROS:
        raise probe.Refused("invalid_argument", f"--cap-micro-usd is 1 to {store_mod.CAP_MICROS}")
    check_budget(args)
    labels, _groups = trial_c.read_groups(args.groups)
    groups_sha256 = trial_c.digest(pathlib.Path(args.groups).read_bytes())
    if authority is not None:
        trial_c.check_sent_labels(labels, authority)
    prompt = load_prompt(args.prompt_seal)
    pool, pool_sha256 = read_pool(args.pool)
    if pool["header"].get("groups_sha256") != groups_sha256:
        raise probe.Refused("pool_mismatch", f"{args.pool} was built on another group list than --groups")
    transport = transport_factory(authority, env) if authority is not None else None
    result = {"schema": SCHEMA, "mode": "send" if authority else "dry_run", "prompt": prompt["name"], "prompt_pair_sha256": prompt["pair_sha256"]}
    result.update({"model": trial_c.STAGE2_MODEL, "provider": trial_c.STAGE2_TAG, "groups_sha256": groups_sha256, "pool_sha256": pool_sha256})
    result.update({"pool_header": pool["header"], "cap_micro_usd": args.cap_micro_usd, "temperature": TEMPERATURE, "max_tokens": MAX_TOKENS})
    planned = []
    for entry in pool["lists"]:
        one = {"group_id": entry["group_id"], "list": entry["list"], "list_sha256": entry["list_sha256"], "candidates": len(entry["candidates"])}
        if not entry["candidates"]:
            planned.append((one | {"outcome": "no_candidates", "pick": None, "cik": None}, None, entry))
            continue
        if trial_c.STORY_MARKER in entry["story"]:
            planned.append((one | {"outcome": "state_refused", "pick": None, "cik": None}, None, entry))
            continue
        body = body_of(prompt, entry)
        one.update({"key": trial_c.request_key("r1-pick", body, 0), "bytes": len(body), "worst_case": worst_of(body)})
        planned.append((one | {"outcome": "not_sent" if authority is None else "not_reached", "pick": None, "cik": None}, body, entry))
    sender, stop, reason = None, None, "crashed"
    if authority is not None:
        store = store_mod.Store(args.store)
        run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
        sender = store_mod.Sender(store, transport, run_id, trial_c.registered_route(), clock, sleep, args.cap_micro_usd, args.budget_micro_usd)
        pins = {"purpose": f"{role_of(prompt['name'])[0]}:{pool_sha256}", "model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_TAG}
        pins.update({"price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE], "prompt_pair_sha256": prompt["pair_sha256"]})
        pins.update({"groups_sha256": groups_sha256, "pool_sha256": pool_sha256, "r1_marker": authority.marker_sha256})
        try:
            sender.start(pins, SHARED_PINS, MARKER_PINS)
        except store_mod.Stopped:
            store.close()
            raise
        result["run_id"] = run_id
    try:
        for one, body, entry in planned:
            if sender is None or body is None:
                continue
            outcome, answer = sender.call("stage2", one["group_id"], one["key"], body, one["worst_case"])
            one.update(read_pick(outcome, answer, entry))
        reason = "completed"
    except store_mod.Stopped as why:
        stop, reason = {"code": why.code, "message": str(why)}, why.code
    finally:
        if sender is not None:
            sender.end(reason)
            result["spent_micro_usd"] = sender.store.spent()
            sender.store.close()
    result["picks"] = [one for one, _body, _entry in planned]
    result["worst_case_micro_usd"] = sum(one.get("worst_case", 0) for one, _body, _entry in planned)
    result["stopped"] = stop
    return result


def main(argv: list[str], env, clock, sleep, transport_factory) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py pick", description="Search-loop idea R1: one pick call per category list of a pick pool")
    parser.add_argument("--pool", required=True, help="the pool a dry run's --pick-pool wrote")
    parser.add_argument("--groups", required=True, help=f"the group list, a {trial_c.GROUPS_SCHEMA} file; the pool's own")
    parser.add_argument("--prompt-seal", required=True, help="the pick prompt's seal file; the prompt files lie beside it")
    parser.add_argument("--send", action="store_true", help="send; needs --r1-marker, --panel-result, --store and --cap-micro-usd")
    parser.add_argument("--r1-marker", help="the registered R-1 marker file, as for a Trial C send")
    parser.add_argument("--panel-result", help="with --send: the panel result the R-1 marker names")
    parser.add_argument("--store", help="the search loop's store folder")
    parser.add_argument("--cap-micro-usd", type=int, help="the store's whole spend may not pass this, in µUSD")
    parser.add_argument("--budget-micro-usd", type=int, help=BUDGET_HELP)
    parser.add_argument("--out", required=True, help="the result JSON file to write")
    args = parser.parse_args(argv)
    out = pathlib.Path(args.out)
    try:
        if not out.parent.is_dir() or not os.access(out.parent, os.W_OK | os.X_OK):
            raise probe.Refused("invalid_argument", f"--out names a file in {out.parent}, which does not exist or is not writable")
        result = run(args, env, clock, sleep, transport_factory)
    except (probe.Refused, store_mod.Stopped) as why:
        return trial_c.refusal(why)
    try:
        out.write_text(json.dumps(result, sort_keys=True) + "\n", encoding="utf-8")
    except OSError as why:
        again = "with --send, a rerun on the same --store reads every answered call back at 0 USD"
        return trial_c.refusal(probe.Refused("output_unwritten", f"{args.out} could not be written ({why.strerror}); {again}", trial_c.EXIT_STOPPED))
    outcomes: dict[str, int] = {}
    for one in result["picks"]:
        name = "none" if one["pick"] == NONE else ("picked" if one["cik"] else one["outcome"])
        outcomes[name] = outcomes.get(name, 0) + 1
    envelope = {"schema": SCHEMA, "mode": result["mode"], "lists": len(result["picks"]), "outcomes": dict(sorted(outcomes.items()))}
    envelope.update({"stopped": result["stopped"], "spent_micro_usd": result.get("spent_micro_usd"), "worst_case_micro_usd": result["worst_case_micro_usd"]})
    sys.stdout.write(json.dumps(envelope, sort_keys=True) + "\n")
    return trial_c.EXIT_STOPPED if result["stopped"] else probe.EXIT_OK
