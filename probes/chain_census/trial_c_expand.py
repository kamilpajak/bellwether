"""S1 of the search plan (owner answer 94.1): one query-expansion call per category phrase, and its reader.

`trial_c.py expand` asks stage 2's pinned route, through `trial_c_store`'s gate, store and socket, for the
generic annual-report vocabulary of each category phrase a stage-2 replay holds; without `--send` it only
plans. `trial_c.py --expansion FILE --lead` (a dry run) adds the terms to that category's stage-3 query.
Calls are store rows of stage `stage2`, the route they go to; the expansion's pins keep its store apart.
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

SCHEMA = "chain_census.trial_c.expansion/1"
PURPOSE = "s1-expand/1"
# The seal's own sha256; the prompt is read by path from it, as stage 2's is.
REGISTERED_EXPANSIONS: dict[str, str | None] = {"s1-expand/1": "18f6069800d44ea827404589db42ba28e26da475ac55e71ef5f95982130d2a1f"}
TEMPERATURE = 0.0
MAX_TOKENS = 300
TERMS_MAX = 15
RESPONSE_NAME = "s1_expand_1"


def body_of(prompt: dict, phrase: str) -> bytes:
    """Stage 2's body on its pinned endpoint, with the expansion's prompt, schema, temperature and length."""
    schema = {"type": "object", "additionalProperties": False, "required": ["terms"],
              "properties": {"terms": {"type": "array", "items": {"type": "string"}}}}
    body = {
        "model": trial_c.STAGE2_MODEL,
        "messages": [
            {"role": "system", "content": prompt["system"]},
            {"role": "user", "content": prompt["user"].replace(trial_c.PLACEHOLDER, phrase)},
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


def read_terms(outcome: str, body: bytes) -> dict:
    """The answer's terms, or the outcome that drops them: each term folded to ASCII, 1 to 4 runs, at most
    40 characters; 1 to 15 terms; a term twice is kept once."""
    if outcome != "ok":
        return {"outcome": "failed" if outcome == "failed" else "unparseable", "terms": []}
    drop, content = trial_c.model_content(body)
    if drop:
        return {"outcome": drop, "terms": []}
    try:
        answer = json.loads(content)
    except (ValueError, RecursionError):
        return {"outcome": "unparseable", "terms": []}
    terms = answer.get("terms") if isinstance(answer, dict) and set(answer) == {"terms"} else None
    if not isinstance(terms, list) or not all(isinstance(term, str) for term in terms):
        return {"outcome": "schema_violation", "terms": []}
    kept = list(dict.fromkeys(trial_c.fold(term).strip().lower() for term in terms))
    if not 1 <= len(kept) <= TERMS_MAX or any(not legal(term) for term in kept):
        return {"outcome": "schema_violation", "terms": []}
    return {"outcome": "ok", "terms": kept}


def legal(term: str) -> bool:
    runs = trial_c.runs_of(term)
    return 1 <= len(runs) <= trial_c.KEYWORD_RUNS and len(term) <= trial_c.KEYWORD_CHARS and term.isascii()


def phrases_of(replay_path: str, groups: dict[str, str]) -> list[tuple[str, str]]:
    """(group, category text) of every listed group's replayed categories, in list order, each once; read
    through stage 2's checks with no name protected, so the text is the one the chain's category holds."""
    found: dict[tuple[str, str], None] = {}
    replay = trial_c.read_replay(replay_path)
    for group_id in groups:
        for draw in range(trial_c.STAGE2_DRAWS):
            if (group_id, draw) not in replay:
                continue
            for category in trial_c.read_stage2("ok", replay[(group_id, draw)], {}, {})["categories"]:
                found[(group_id, category["text"])] = None
    return list(found)


def drop_names(terms: list[str], roster_keys: dict) -> tuple[list[str], list[str]]:
    """Each term without its runs that spell a roster name at T (`trial_c.name_key`); a term left with no run
    is dropped. The terms kept and the runs dropped."""
    kept, dropped = [], []
    for term in terms:
        runs = trial_c.runs_of(term)
        named = set()
        for n, run in enumerate(runs):
            for key in roster_keys.get(run, ()):
                if tuple(runs[n : n + len(key)]) == key:
                    named.update(range(n, n + len(key)))
        dropped.extend(runs[n] for n in sorted(named))
        left = " ".join(run for n, run in enumerate(runs) if n not in named)
        if left:
            kept.append(left)
    return kept, dropped


def read_expansion(path: str, groups_sha256: str) -> dict:
    """The terms by (group, category text) of a completed `expand --send` on this group list."""
    file = pathlib.Path(path)
    if not file.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    try:
        result = json.loads(file.read_bytes())
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(result, dict) or result.get("schema") != SCHEMA or result.get("mode") != "send":
        raise probe.Refused("expansion_mismatch", f"{path} is not the result of a {SCHEMA} send")
    if result.get("stopped") is not None:
        raise probe.Refused("expansion_incomplete", f"{path} is a stopped expansion run: {result['stopped'].get('code')}")
    if result.get("groups_sha256") != groups_sha256:
        raise probe.Refused("expansion_mismatch", f"{path} expanded another group list")
    terms = {(one["group_id"], one["phrase"]): {"outcome": one["outcome"], "terms": one["terms"]} for one in result["phrases"]}
    return {"terms": terms, "sha256": trial_c.digest(file.read_bytes()), "prompt": result.get("prompt")}


def run(args, env, clock, sleep, transport_factory) -> dict:
    authority = store_mod.authorise(args.send, args.r1_marker, args.panel_result)
    if authority is not None and (not args.store or args.cap_micro_usd is None):
        raise probe.Refused("invalid_argument", "--send needs --store and --cap-micro-usd")
    if args.cap_micro_usd is not None and not 0 < args.cap_micro_usd <= store_mod.CAP_MICROS:
        raise probe.Refused("invalid_argument", f"--cap-micro-usd is 1 to {store_mod.CAP_MICROS}")
    labels, groups = trial_c.read_groups(args.groups)
    groups_sha256 = trial_c.digest(pathlib.Path(args.groups).read_bytes())
    if authority is not None:
        trial_c.check_sent_labels(labels, authority)
    prompt = trial_c.load_prompt(args.prompt_seal, REGISTERED_EXPANSIONS)
    phrases = phrases_of(args.replay, groups)
    transport = transport_factory(authority, env) if authority is not None else None
    replay_sha256 = trial_c.digest(pathlib.Path(args.replay).read_bytes())
    result = {"schema": SCHEMA, "mode": "send" if authority else "dry_run", "prompt": prompt["name"], "prompt_pair_sha256": prompt["pair_sha256"]}
    result.update({"model": trial_c.STAGE2_MODEL, "provider": trial_c.STAGE2_TAG, "groups_sha256": groups_sha256, "replay_sha256": replay_sha256})
    result.update({"cap_micro_usd": args.cap_micro_usd, "temperature": TEMPERATURE, "max_tokens": MAX_TOKENS})
    planned = []
    for group_id, phrase in phrases:
        body = body_of(prompt, phrase)
        one = {"group_id": group_id, "phrase": phrase, "key": trial_c.request_key("expand", body, 0), "bytes": len(body), "worst_case": worst_of(body)}
        planned.append((one | {"outcome": "not_sent" if authority is None else "not_reached", "terms": []}, body))
    sender, stop, reason = None, None, "crashed"
    if authority is not None:
        store = store_mod.Store(args.store)
        run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
        sender = store_mod.Sender(store, transport, run_id, trial_c.registered_route(), clock, sleep, args.cap_micro_usd)
        pins = {"purpose": PURPOSE, "model": trial_c.STAGE2_MODEL, "route": store_mod.STAGE2_ROUTE, "provider": trial_c.STAGE2_TAG}
        pins.update({"price": [trial_c.STAGE2_INPUT_PRICE, trial_c.STAGE2_OUTPUT_PRICE], "prompt_pair_sha256": prompt["pair_sha256"]})
        pins.update({"groups_sha256": groups_sha256, "replay_sha256": replay_sha256, "r1_marker": authority.marker_sha256})
        try:
            sender.start(pins)
        except store_mod.Stopped:
            store.close()
            raise
        result["run_id"] = run_id
    try:
        for one, body in planned:
            if sender is None:
                continue
            outcome, answer = sender.call("stage2", one["group_id"], one["key"], body, one["worst_case"])
            one.update(read_terms(outcome, answer))
        reason = "completed"
    except store_mod.Stopped as why:
        stop, reason = {"code": why.code, "message": str(why)}, why.code
    finally:
        if sender is not None:
            sender.end(reason)
            result["spent_micro_usd"] = sender.store.spent()
            sender.store.close()
    result["phrases"] = [one for one, _body in planned]
    result["worst_case_micro_usd"] = sum(one["worst_case"] for one, _body in planned)
    result["stopped"] = stop
    return result


def main(argv: list[str], env, clock, sleep, transport_factory) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py expand", description="S1's query expansion, one call per replayed category phrase (owner answer 94.1)")
    parser.add_argument("--groups", required=True, help=f"the group list, a {trial_c.GROUPS_SCHEMA} file")
    parser.add_argument("--replay", required=True, help="the stage-2 replay whose category texts are expanded")
    parser.add_argument("--prompt-seal", required=True, help="the expansion prompt's seal file; the prompt files lie beside it")
    parser.add_argument("--send", action="store_true", help="send; needs --r1-marker, --panel-result, --store and --cap-micro-usd")
    parser.add_argument("--r1-marker", help="the registered R-1 marker file, as for a Trial C send")
    parser.add_argument("--panel-result", help="with --send: the panel result the R-1 marker names")
    parser.add_argument("--store", help="the expansion's own store folder")
    parser.add_argument("--cap-micro-usd", type=int, help="the store's whole spend may not pass this, in µUSD")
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
    envelope = {"schema": SCHEMA, "mode": result["mode"], "phrases": len(result["phrases"]), "outcomes": dict(sorted(outcomes.items()))}
    envelope.update({"stopped": result["stopped"], "spent_micro_usd": result.get("spent_micro_usd"), "worst_case_micro_usd": result["worst_case_micro_usd"]})
    sys.stdout.write(json.dumps(envelope, sort_keys=True) + "\n")
    return trial_c.EXIT_STOPPED if result["stopped"] else probe.EXIT_OK
