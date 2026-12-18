"""A dedicated category question to stage 2's pinned route: one answer per copy group (owner answer 92.1).

Each group's first-sighting text, refused as stage 2 refuses it, goes to the sealed question named by
`--prompt-seal`. Every vendor call goes through `trial_c_store`: its store, attempt rows, route check,
cap and socket. The cap counts the whole `--store`, and `--send` takes only the track's one store
(`TRACK_STORE`), so the cap counts the whole track (answer 92.1: at most 1.00 USD). Without `--send`
nothing leaves the machine and no store is opened. Stdlib only.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import decimal
import hashlib
import json
import math
import os
import pathlib
import re
import sys
import time
import urllib.request

import probe
import trial_a
import trial_b
import trial_c
import trial_c_store as store_mod

SCHEMA = "chain_census.category_question/1"
LINES_SCHEMA = "chain_census.category_question.answers/1"
TRACK_CAP_MICROS = 1_000_000
MAX_TOKENS = 120
TEMPERATURE = 0
KIND_MAX = 200
DRAW = 0
STAGE = "stage2"
KEY_SPACE = "category-question/1"
SAMPLE_SEED = "category-pilot/1:"
GROUP_ID = re.compile(r"[0-9a-f]{64}")

# Seal sha256 per question name; a name is read only under the seal recorded here. Drafts a-c, sealed
# 2026-12-18 from `link-pre/7` before the rehearsal week was asked (answer 92.1).
REGISTERED_PROMPTS: dict[str, str | None] = {
    "category-a/1": "cdb2eb6aa691f53173193651409aa04fab0e2e968bb11a280cc548d405a79e29",
    "category-b/1": "43d916918bb30613ccd29a65c25af92ca1f69ae7116333629fae294d0bd081c2",
    "category-c/1": "eb3178790d4ae092c7adf2d96ef1bbb00c699d1f7391514c1301725fa916ca09",
}
# Filter seal sha256 per filter name: the question, the cut, the model and the route, sealed 2026-12-18
# from the rehearsal week's dev table and before any label of Trial B2's week was read (answer 92.1).
REGISTERED_FILTERS: dict[str, dict[str, str]] = {
    "category-b/1 p(category) >= 0.20": {
        "prompt": "category-b/1",
        "cut": "0.20",
        "seal_sha256": "56b3b592e7861e18a75955b2ee1e3e3fa3aa32854a51a8aa05d711e26ae9ba5e",
    },
}
# The track's one store: its first run and its spend when the filter was sealed (2026-12-18, 5 runs, the
# stated cost summed over `category-question/store`). A send to any other store would count from 0 µUSD.
TRACK_STORE: dict | None = {"first_run_id": "20261218T131443080620Z-1", "spent_at_seal_micro_usd": 221_774}
SINGLE, TWO_STEP = "single", "two_step"
SHAPES = {"category-a/1": SINGLE, "category-b/1": SINGLE, "category-c/1": TWO_STEP}
ANSWER_KEYS = {
    SINGLE: ("category_event", "confidence", "kind"),
    TWO_STEP: ("fresh_event", "category_event", "confidence", "kind"),
}
PROPERTY_TYPES = {"fresh_event": "boolean", "category_event": "boolean", "confidence": "number", "kind": "string"}


# ---- the request ---------------------------------------------------------------------------------


def response_format(prompt_name: str, shape: str) -> dict:
    """Strict, properties in the order the question asks them; code checks every range."""
    keys = ANSWER_KEYS[shape]
    schema = {
        "type": "object",
        "additionalProperties": False,
        "required": list(keys),
        "properties": {key: {"type": PROPERTY_TYPES[key]} for key in keys},
    }
    name = re.sub(r"[^a-z0-9]+", "_", prompt_name.lower())
    return {"type": "json_schema", "json_schema": {"name": name, "strict": True, "schema": schema}}


def request_body(prompt: dict, shape: str, state: str) -> bytes:
    body = {
        "model": trial_c.STAGE2_MODEL,
        "messages": [
            {"role": "system", "content": prompt["system"]},
            {"role": "user", "content": prompt["user"].replace(trial_c.PLACEHOLDER, state)},
        ],
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        "response_format": response_format(prompt["name"], shape),
        "reasoning": {"enabled": False},
        "provider": {
            "order": [trial_c.STAGE2_TAG],
            "allow_fallbacks": False,
            "require_parameters": True,
            "max_price": {
                "prompt": trial_c.STAGE2_INPUT_PRICE / trial_c.US_PER_MTOK,
                "completion": trial_c.STAGE2_OUTPUT_PRICE / trial_c.US_PER_MTOK,
            },
        },
        "usage": {"include": True},
    }
    return json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()


def worst_case(body: bytes) -> int:
    """`trial_c.stage2_worst`'s rule at this question's `max_tokens`: every body byte an input token."""
    return math.ceil(len(body) * trial_c.STAGE2_INPUT_PRICE / trial_c.US_PER_MTOK) + math.ceil(
        MAX_TOKENS * trial_c.STAGE2_OUTPUT_PRICE / trial_c.US_PER_MTOK
    )


def request_key(body: bytes) -> str:
    return trial_c.digest(f"{KEY_SPACE}:{trial_c.digest(body)}:{DRAW}".encode())


def plan(prompt: dict, shape: str, first: dict) -> tuple[str | None, dict | None, bytes]:
    """The refusal that keeps a group from being sent (stage 2's two), the planned request, its body."""
    state = first["text"]
    if trial_c.STORY_MARKER in state:
        return "marker_in_state", None, b""
    if len(state.encode()) > trial_c.STATE_LIMIT:
        return "state_over_limit", None, b""
    body = request_body(prompt, shape, state)
    return None, {"key": request_key(body), "bytes": len(body), "worst_case": worst_case(body)}, body


# ---- the answer ----------------------------------------------------------------------------------


def valid(answer, shape: str) -> bool:
    if not isinstance(answer, dict) or set(answer) != set(ANSWER_KEYS[shape]):
        return False
    flags = [answer[key] for key in ANSWER_KEYS[shape] if PROPERTY_TYPES[key] == "boolean"]
    confidence, kind = answer["confidence"], answer["kind"]
    if not all(isinstance(flag, bool) for flag in flags) or not isinstance(kind, str) or len(kind) > KIND_MAX:
        return False
    if isinstance(confidence, bool) or not isinstance(confidence, (int, float)):
        return False
    if not 0 <= confidence <= 1:  # also NaN and ±inf; an int past float's range raised OverflowError in isfinite
        return False
    return not (shape == TWO_STEP and answer["category_event"] and not answer["fresh_event"])


def read_answer(outcome: str, body: bytes, shape: str) -> dict:
    """The stored answer read: `ok` with the fields and `score`, p(category) as the model states it; any
    other outcome under the store's own name."""
    if outcome != "ok":
        return {"outcome": outcome}
    drop, content = trial_c.model_content(body)
    if drop:
        return {"outcome": drop}
    try:
        answer = json.loads(content)
    except (ValueError, RecursionError):
        return {"outcome": "unparseable"}
    if not valid(answer, shape):
        return {"outcome": "schema_violation"}
    score = answer["confidence"] if answer["category_event"] else 1 - answer["confidence"]
    return {"outcome": "ok", **answer, "score": score}


def p_category(answer: dict) -> decimal.Decimal:
    """From `repr(confidence)`: in float 1 − 0.8 is 0.19999999999999996, under a 0.20 cut."""
    confidence = decimal.Decimal(repr(answer["confidence"]))
    return confidence if answer["category_event"] else 1 - confidence


def filters_of(prompt_name: str) -> dict[str, dict[str, str]]:
    return {name: one for name, one in REGISTERED_FILTERS.items() if one["prompt"] == prompt_name}


def inside(line: dict, one: dict[str, str]) -> bool:
    """A group without an `ok` answer is outside every filter."""
    return line["outcome"] == "ok" and p_category(line) >= decimal.Decimal(one["cut"])


# ---- the send gate ---------------------------------------------------------------------------------


class CategoryAuthority:
    """Proof that `authorise` read a registered seal and a cap within answer 92.1's. Nothing else makes one."""

    _seal = object()

    def __init__(self, seal: object, prompt_name: str, cap: int):
        if seal is not CategoryAuthority._seal:
            raise probe.Refused("send_unauthorised", "a category authority is made only by authorise()")
        self.prompt_name, self.cap = prompt_name, cap


def check_cap(cap: int | None) -> int:
    if cap is None:
        raise probe.Refused("invalid_argument", "--send needs --cap-micro-usd")
    if not 0 < cap <= TRACK_CAP_MICROS:
        raise probe.Refused("cap_refused", f"--cap-micro-usd {cap}: this track's cap is 1 to {TRACK_CAP_MICROS} µUSD (answer 92.1)")
    return cap


def authorise(send: bool, prompt: dict, cap: int | None) -> CategoryAuthority | None:
    """None for a dry run; `trial_c.load_prompt` has already refused a seal not registered here."""
    if not send:
        return None
    return CategoryAuthority(CategoryAuthority._seal, prompt["name"], check_cap(cap))


class CategoryTransport(store_mod.UrllibTransport):
    """Trial C's keyed socket, made from a CategoryAuthority instead of an R-1 SendAuthority."""

    def __init__(self, authority: CategoryAuthority, env):
        if not isinstance(authority, CategoryAuthority):
            raise probe.Refused("send_unauthorised", "a transport needs a CategoryAuthority")
        self._key = store_mod.read_key(env)
        self._opener = urllib.request.build_opener(store_mod._NoRedirect())


def open_track_store(path: str) -> store_mod.Store:
    """The track's one store, refused before anything is created in a folder that holds no store."""
    if TRACK_STORE is None:
        return store_mod.Store(path)
    want = f"this track's store (first run {TRACK_STORE['first_run_id']}, at least {TRACK_STORE['spent_at_seal_micro_usd']} µUSD spent)"
    if not pathlib.Path(path, store_mod.DATABASE).is_file():
        raise probe.Refused("track_store_mismatch", f"{path} holds no store; --send takes only {want}")
    store = store_mod.Store(path)
    started, spent = store.run_events("started"), store.spent()
    if not started or started[0][0] != TRACK_STORE["first_run_id"] or spent < TRACK_STORE["spent_at_seal_micro_usd"]:
        store.close()
        first = started[0][0] if started else None
        raise probe.Refused("track_store_mismatch", f"{path}: first run {first}, {spent} µUSD spent; --send takes only {want}")
    return store


# ---- inputs ----------------------------------------------------------------------------------------


def key_ids(path: str) -> list[str]:
    """The group ids of a `trial_b.py draw` key file."""
    lines = trial_c.read_ndjson(path)
    if not lines or lines[0].get("schema") != trial_b.KEY_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {trial_b.KEY_SCHEMA} file")
    return [line.get("group_id") for line in lines[1:] if line.get("type") == "group"]


def listed_ids(path: str) -> list[str]:
    if not pathlib.Path(path).is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    return [line.strip() for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines() if line.strip()]


def chosen(args) -> list[dict]:
    """The first sightings asked about, in observation order: the listed groups, or every first sighting."""
    if args.key and args.ids:
        raise probe.Refused("invalid_argument", "--key and --ids are exclusive")
    ids = key_ids(args.key) if args.key else listed_ids(args.ids) if args.ids else None
    if ids is None:
        firsts = trial_a.prepare(trial_a.read_window(args.window))["firsts"]
        ids = [first["group_id"] for first in firsts]
    if not ids or any(not isinstance(g, str) or not GROUP_ID.fullmatch(g) for g in ids) or len(set(ids)) != len(ids):
        raise probe.Refused("input_unparseable", "the group list is empty, repeats an id, or holds one that is not 64 hex characters")
    if args.sample is not None:
        if not 0 < args.sample <= len(ids):
            raise probe.Refused("invalid_argument", f"--sample {args.sample}: 1 to {len(ids)}")
        ids = trial_c.seeded(args.sample_seed, ids)[: args.sample]
    return trial_c.chosen_firsts(args.window, dict.fromkeys(ids, "category"))


# ---- the run ---------------------------------------------------------------------------------------


def pins() -> dict:
    """What one store holds for every run: the tool, the route and its price; the question varies."""
    return {
        "tool": SCHEMA, "model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_PROVIDER,
        "tag": trial_c.STAGE2_TAG, "price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE], "max_tokens": MAX_TOKENS,
    }


def run(args, env, clock, sleep, transport_factory) -> tuple[dict, list[dict]]:
    prompt = trial_c.load_prompt(args.prompt_seal, REGISTERED_PROMPTS)
    shape = SHAPES[prompt["name"]]
    authority = authorise(args.send, prompt, args.cap_micro_usd)
    firsts = chosen(args)
    seal_sha256 = trial_c.digest(pathlib.Path(args.prompt_seal).read_bytes())
    meta = {"type": "meta", "schema": LINES_SCHEMA, "prompt": prompt["name"], "seal_sha256": seal_sha256,
            "pair_sha256": prompt["pair_sha256"], "shape": shape, "window": args.window, "groups": len(firsts),
            "mode": "send" if authority else "dry_run", **pins()}
    filters = filters_of(prompt["name"])
    if filters:
        meta["filters"] = {name: {"cut": one["cut"], "seal_sha256": one["seal_sha256"]} for name, one in filters.items()}
    result = {"schema": SCHEMA, "mode": meta["mode"], "prompt": prompt["name"], "seal_sha256": seal_sha256, "groups": len(firsts), "stopped": None}
    sender = None
    if authority is not None:
        store = open_track_store(args.store)
        try:
            transport = transport_factory(authority, env)
            run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
            sender = store_mod.Sender(store, transport, run_id, trial_c.registered_route(), clock, sleep, authority.cap)
            sender.start(pins())
            store.run_event(run_id, "question", clock(), {"prompt": prompt["name"], "seal_sha256": seal_sha256, "groups": len(firsts), "cap": authority.cap})
        except (store_mod.Stopped, probe.Refused):
            store.close()
            raise
        result.update({"run_id": run_id, "store_spent_before_micro_usd": store.spent(), "cap_micro_usd": authority.cap})
        meta["run_id"] = run_id
    lines: list[dict] = [meta]
    reason = "completed"
    try:
        for first in firsts:
            refused, planned, body = plan(prompt, shape, first)
            line = {"type": "group", "group_id": first["group_id"], "observed_at": first["observed_at"], "request": planned}
            if refused is not None:
                line["outcome"] = refused
            elif sender is None:
                line["outcome"] = "not_sent"
            else:
                outcome, answer = sender.call(STAGE, first["group_id"], planned["key"], body, planned["worst_case"])
                line.update(read_answer(outcome, answer, shape))
            if filters:
                line["filters"] = {name: inside(line, one) for name, one in filters.items()}
            lines.append(line)
    except store_mod.Stopped as why:
        result["stopped"] = {"code": why.code, "message": str(why)}
        reason = why.code
    except BaseException as why:
        reason = f"crashed: {type(why).__name__}"
        raise
    finally:
        if sender is not None:
            sender.end(reason)
            result["store_spent_after_micro_usd"] = sender.store.spent()
            sender.store.close()
    return result | summary(lines[1:]), lines


def summary(groups: list[dict]) -> dict:
    planned = [g["request"] for g in groups if g["request"] is not None]
    answered = [g for g in groups if g["outcome"] == "ok"]
    return {
        "outcomes": dict(sorted(collections.Counter(g["outcome"] for g in groups).items())),
        "category_event": dict(sorted(collections.Counter(str(g["category_event"]).lower() for g in answered).items())),
        "requests": len(planned),
        "body_bytes": sum(p["bytes"] for p in planned),
        "worst_case_micro_usd": sum(p["worst_case"] for p in planned),
        "largest_worst_case_micro_usd": max((p["worst_case"] for p in planned), default=0),
    }


def write_lines(path: pathlib.Path, lines: list[dict]) -> str:
    """All lines to a partial file, then renamed over nothing: an existing file is never replaced."""
    data = "".join(json.dumps(line, sort_keys=True, ensure_ascii=False) + "\n" for line in lines).encode()
    partial = path.with_name(path.name + ".partial")
    with open(partial, "wb") as out:
        out.write(data)
        out.flush()
        os.fsync(out.fileno())
    os.link(partial, path)
    partial.unlink()
    return hashlib.sha256(data).hexdigest()


def main(argv: list[str] | None = None, env=None, clock=None, sleep=None, transport_factory=CategoryTransport) -> int:
    argv = sys.argv[1:] if argv is None else argv
    parser = argparse.ArgumentParser(prog="category_question.py", description=__doc__.splitlines()[0])
    parser.add_argument("--window", required=True, help="the window file window.py wrote")
    parser.add_argument("--prompt-seal", required=True, help="the question's seal file; system.txt and user.txt lie beside it")
    parser.add_argument("--key", help="a trial_b.py key file: ask about its groups")
    parser.add_argument("--ids", help="a file of group ids, one a line (neither --key nor --ids: every first sighting)")
    parser.add_argument("--sample", type=int, help="ask about this many of the listed groups, the lowest sha256(seed + id) first")
    parser.add_argument("--sample-seed", default=SAMPLE_SEED, help=f"the seed of --sample (default {SAMPLE_SEED})")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--dry-run", action="store_true", help="build every request and its worst case; send nothing")
    mode.add_argument("--send", action="store_true", help="send; needs --store and --cap-micro-usd")
    parser.add_argument("--store", help="the track's one store folder (with --send); its cap counts every run in it")
    parser.add_argument("--cap-micro-usd", type=int, help=f"the store's spend cap in µUSD, at most {TRACK_CAP_MICROS}")
    parser.add_argument("--out", required=True, help="the NDJSON file to write: a meta line, then one line per group; never replaced")
    args = parser.parse_args(argv)
    if args.send and not args.store:
        return trial_c.refusal(probe.Refused("invalid_argument", "--send needs --store"))
    out = pathlib.Path(args.out)
    try:
        if not out.parent.is_dir() or not os.access(out.parent, os.W_OK | os.X_OK):
            raise probe.Refused("invalid_argument", f"--out names a file in {out.parent}, which does not exist or is not writable")
        if out.exists() or out.with_name(out.name + ".partial").exists():
            raise probe.Refused("output_exists", f"{args.out} or its .partial already exists: name a new file")
        result, lines = run(args, env or os.environ.get, clock or (lambda: dt.datetime.now(dt.timezone.utc)), sleep or time.sleep, transport_factory)
    except (probe.Refused, store_mod.Stopped) as why:
        return trial_c.refusal(why)
    try:
        result["out_sha256"] = write_lines(out, lines)
    except OSError as why:
        again = "with --send, a rerun on the same --store reads every answered request back at 0 USD"
        return trial_c.refusal(probe.Refused("output_unwritten", f"{args.out} could not be written ({why.strerror}); {again}", trial_c.EXIT_STOPPED))
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n")
    return trial_c.EXIT_STOPPED if result["stopped"] else probe.EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
