"""Candidate c3 of the search loop (`search-loop/RULE.md`, fixed 2026-12-19 before any run): one class-phrase
call per `category` group whose stage-2 replay holds no category, and its reader.

`trial_c.py class-phrase` asks stage 2's pinned route, through `trial_c_store`'s gate, store and socket, for
one 3-12 word phrase naming the kind of companies the group's story concerns; without `--send` it only plans.
`trial_c.py --fill FILE --fold-ies --link rank` (a dry run) gives that phrase to a group no draw gives a
category. The model proposes words only: a phrase holding a roster name key at T is dropped by the dry run.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import pathlib
import sys

import probe
import trial_c
import trial_c_store as store_mod

SCHEMA = "chain_census.trial_c.class_phrase/1"
PURPOSE = "c3-class-phrase/1"
# The seal's own sha256; the prompt is read by path from it, as stage 2's is.
REGISTERED_CLASS_PROMPTS: dict[str, str | None] = {"c3-class-phrase/1": "65576cfb16ca45fc84ae7d920a30b53e1a22fd888cf34d66f8db0c3ff2f91c77"}
TEMPERATURE = 0.0
MAX_TOKENS = 120
RUNS_MIN, RUNS_MAX = 3, 12
RESPONSE_NAME = "c3_class_phrase_1"


def body_of(prompt: dict, story: str) -> bytes:
    """Stage 2's body on its pinned endpoint, with the class prompt, schema, temperature and length."""
    schema = {"type": "object", "additionalProperties": False, "required": ["phrase"], "properties": {"phrase": {"type": "string"}}}
    body = {
        "model": trial_c.STAGE2_MODEL,
        "messages": [
            {"role": "system", "content": prompt["system"]},
            {"role": "user", "content": prompt["user"].replace(trial_c.PLACEHOLDER, story)},
        ],
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        "response_format": {"type": "json_schema", "json_schema": {"name": RESPONSE_NAME, "strict": True, "schema": schema}},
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


def read_phrase(outcome: str, body: bytes) -> dict:
    """The answer's phrase folded to ASCII and lowercased, or the outcome that drops it: 3 to 12 runs, at most
    `trial_c.TEXT_MAX` characters, no letter outside ASCII."""
    if outcome != "ok":
        return {"outcome": "failed" if outcome == "failed" else "unparseable", "phrase": None}
    drop, content = trial_c.model_content(body)
    if drop:
        return {"outcome": drop, "phrase": None}
    try:
        answer = json.loads(content)
    except (ValueError, RecursionError):
        return {"outcome": "unparseable", "phrase": None}
    phrase = answer.get("phrase") if isinstance(answer, dict) and set(answer) == {"phrase"} else None
    if not isinstance(phrase, str):
        return {"outcome": "schema_violation", "phrase": None}
    phrase = " ".join(trial_c.fold(phrase).lower().split())
    if not RUNS_MIN <= len(trial_c.runs_of(phrase)) <= RUNS_MAX or len(phrase) > trial_c.TEXT_MAX:
        return {"outcome": "schema_violation", "phrase": None}
    if any(c.isalpha() and not c.isascii() for c in phrase):
        return {"outcome": "schema_violation", "phrase": None}
    return {"outcome": "ok", "phrase": phrase}


def empty_groups(replay_path: str, groups: dict[str, str]) -> list[str]:
    """The listed `category` groups none of whose replayed draws holds a category, in list order; read through
    stage 2's checks with no name protected, as `trial_c_expand.phrases_of` reads them."""
    replay = trial_c.read_replay(replay_path)
    empty = []
    for group_id, label in groups.items():
        if label != "category":
            continue
        reads = [trial_c.read_stage2("ok", replay[(group_id, draw)], {}, {}) for draw in range(trial_c.STAGE2_DRAWS) if (group_id, draw) in replay]
        if not any(read["categories"] for read in reads):
            empty.append(group_id)
    return empty


def read_fill(path: str, groups_sha256: str, replay_path: str | None) -> dict:
    """The phrases by group of a completed `class-phrase --send` on this group list and this replay."""
    file = pathlib.Path(path)
    if not file.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    try:
        result = json.loads(file.read_bytes())
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(result, dict) or result.get("schema") != SCHEMA or result.get("mode") != "send":
        raise probe.Refused("fill_mismatch", f"{path} is not the result of a {SCHEMA} send")
    if result.get("stopped") is not None:
        raise probe.Refused("fill_incomplete", f"{path} is a stopped class-phrase run: {result['stopped'].get('code')}")
    if result.get("groups_sha256") != groups_sha256:
        raise probe.Refused("fill_mismatch", f"{path} asked another group list")
    if replay_path is None or result.get("replay_sha256") != trial_c.digest(pathlib.Path(replay_path).read_bytes()):
        raise probe.Refused("fill_mismatch", f"{path} chose its groups on another stage-2 replay than --stage2-replay")
    phrases = {one["group_id"]: {"outcome": one["outcome"], "phrase": one["phrase"]} for one in result["phrases"]}
    return {"phrases": phrases, "sha256": trial_c.digest(file.read_bytes()), "prompt": result.get("prompt")}


def run(args, env, clock, sleep, transport_factory) -> dict:
    authority = store_mod.authorise(args.send, args.r1_marker, args.panel_result)
    if authority is not None and (not args.store or args.cap_micro_usd is None):
        raise probe.Refused("invalid_argument", "--send needs --store and --cap-micro-usd")
    if args.cap_micro_usd is not None and not 0 < args.cap_micro_usd <= store_mod.CAP_MICROS:
        raise probe.Refused("invalid_argument", f"--cap-micro-usd is 1 to {store_mod.CAP_MICROS}")
    import trial_c_pick

    trial_c_pick.check_budget(args)
    labels, groups = trial_c.read_groups(args.groups)
    groups_sha256 = trial_c.digest(pathlib.Path(args.groups).read_bytes())
    if authority is not None:
        trial_c.check_sent_labels(labels, authority)
    prompt = trial_c.load_prompt(args.prompt_seal, REGISTERED_CLASS_PROMPTS)
    empty = empty_groups(args.replay, groups)
    stories = {first["group_id"]: first["text"] for first in trial_c.chosen_firsts(args.window, {g: groups[g] for g in empty})} if empty else {}
    transport = transport_factory(authority, env) if authority is not None else None
    replay_sha256 = trial_c.digest(pathlib.Path(args.replay).read_bytes())
    window_sha256 = trial_c.digest(pathlib.Path(args.window).read_bytes())
    result = {"schema": SCHEMA, "mode": "send" if authority else "dry_run", "prompt": prompt["name"], "prompt_pair_sha256": prompt["pair_sha256"]}
    result.update({"model": trial_c.STAGE2_MODEL, "provider": trial_c.STAGE2_TAG, "groups_sha256": groups_sha256, "replay_sha256": replay_sha256})
    result.update({"window_sha256": window_sha256, "cap_micro_usd": args.cap_micro_usd, "temperature": TEMPERATURE, "max_tokens": MAX_TOKENS})
    planned = []
    for group_id in empty:
        story = stories[group_id]
        if trial_c.STORY_MARKER in story or len(story.encode()) > trial_c.STATE_LIMIT:
            planned.append(({"group_id": group_id, "outcome": "state_refused", "phrase": None}, None))
            continue
        body = body_of(prompt, story)
        one = {"group_id": group_id, "key": trial_c.request_key("class-phrase", body, 0), "bytes": len(body), "worst_case": worst_of(body)}
        planned.append((one | {"outcome": "not_sent" if authority is None else "not_reached", "phrase": None}, body))
    sender, stop, reason = None, None, "crashed"
    if authority is not None:
        store = store_mod.Store(args.store)
        run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
        sender = store_mod.Sender(store, transport, run_id, trial_c.registered_route(), clock, sleep, args.cap_micro_usd, args.budget_micro_usd)
        pins = {"purpose": PURPOSE, "model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_TAG}
        pins.update({"price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE], "prompt_pair_sha256": prompt["pair_sha256"]})
        pins.update({"groups_sha256": groups_sha256, "replay_sha256": replay_sha256, "window_sha256": window_sha256, "r1_marker": authority.marker_sha256})
        try:
            sender.start(pins, store_mod.LOOP_SHARED_PINS, store_mod.LOOP_MARKER_PINS)
        except store_mod.Stopped:
            store.close()
            raise
        result["run_id"] = run_id
    try:
        for one, body in planned:
            if sender is None or body is None:
                continue
            outcome, answer = sender.call("stage2", one["group_id"], one["key"], body, one["worst_case"])
            one.update(read_phrase(outcome, answer))
        reason = "completed"
    except store_mod.Stopped as why:
        stop, reason = {"code": why.code, "message": str(why)}, why.code
    finally:
        if sender is not None:
            sender.end(reason)
            result["spent_micro_usd"] = sender.store.spent()
            sender.store.close()
    result["phrases"] = [one for one, _body in planned]
    result["worst_case_micro_usd"] = sum(one.get("worst_case", 0) for one, _body in planned)
    result["stopped"] = stop
    return result


def main(argv: list[str], env, clock, sleep, transport_factory) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py class-phrase", description="Search-loop candidate c3: one class-phrase call per `category` group with no replayed category")
    parser.add_argument("--groups", required=True, help=f"the group list, a {trial_c.GROUPS_SCHEMA} file")
    parser.add_argument("--window", required=True, help="the window file window.py wrote; each group's first sighting is its story")
    parser.add_argument("--replay", required=True, help="the stage-2 replay; a `category` group none of whose draws holds a category is asked")
    parser.add_argument("--prompt-seal", required=True, help="the class prompt's seal file; the prompt files lie beside it")
    parser.add_argument("--send", action="store_true", help="send; needs --r1-marker, --panel-result, --store and --cap-micro-usd")
    parser.add_argument("--r1-marker", help="the registered R-1 marker file, as for a Trial C send")
    parser.add_argument("--panel-result", help="with --send: the panel result the R-1 marker names")
    parser.add_argument("--store", help="the search loop's store folder")
    parser.add_argument("--cap-micro-usd", type=int, help="the store's whole spend may not pass this, in µUSD")
    parser.add_argument("--budget-micro-usd", type=int, help="with --send: the spend of this store's runs under the same R-1 marker may not pass this, in µUSD")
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
    for one in result["phrases"]:
        outcomes[one["outcome"]] = outcomes.get(one["outcome"], 0) + 1
    envelope = {"schema": SCHEMA, "mode": result["mode"], "groups": len(result["phrases"]), "outcomes": dict(sorted(outcomes.items()))}
    envelope.update({"stopped": result["stopped"], "spent_micro_usd": result.get("spent_micro_usd"), "worst_case_micro_usd": result["worst_case_micro_usd"]})
    sys.stdout.write(json.dumps(envelope, sort_keys=True) + "\n")
    return trial_c.EXIT_STOPPED if result["stopped"] else probe.EXIT_OK
