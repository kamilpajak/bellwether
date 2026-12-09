"""Trial B of the linking trials: the draw of the groups agents and the owner label, 0 USD, no model.

The rules are docs/design/architecture.md section 3.5, "Linking trials A-D", Trial B, with its
amendments of 2026-12-09; what they left open is under "Trial B: implementation details". Groups,
first sightings and strata are Trial A's. `draw` writes one batch per labeller (group id and text
only) and, into a folder of its own, a private key for the adjudicator. The owner's role is
amendment (5): `audit3` writes the third agent's batch of agreed negatives, `queue` the owner's
sittings, `truth` merges the owner's labels with the agents'. Stdlib only, offline; the clock is
read only to refuse a window.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import fractions
import hashlib
import json
import math
import os
import pathlib
import statistics
import sys

import export
import probe
import trial_a

SCHEMA = "chain_census.trial_b/1"
KEY_SCHEMA = "chain_census.trial_b.key/1"

FORWARD_FROM, FORWARD_TO = "2026-12-15T00:00:00Z", "2026-12-22T00:00:00Z"
# Owner decision (1) of 2026-12-09, section 3.5 "amended 2026-12-09 (2), owner".
TRIAL_C_FORWARD = {"E1 and G2": 80, "E1 not G2": 120}

REGISTERED, TOP_UP, G2_NOT_E1, EXTENSION, FORWARD = "registered", "top_up", "g2_not_e1", "extension", "trial_c_forward"
INSIDE = ("E1 and G2", "E1 not G2")
OUTSIDE = ("outside E1, not issuer_own", "outside E1, issuer_own")
# Per block: the registered window, the first-sighting block inside it, and the draws in the order
# they take groups from each stratum's digest order.
BLOCKS = {
    "test": ((export.BLIND_FROM, export.BLIND_UNTIL), (export.BLIND_FROM, export.BLIND_UNTIL), ((REGISTERED, trial_a.TRIAL_B_DRAW), (TOP_UP, trial_a.TRIAL_B_TOP_UP))),
    "extension": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((EXTENSION, trial_a.TRIAL_B_EXTENSION),)),
    "trial-c-forward": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((FORWARD, TRIAL_C_FORWARD),)),
}
# Amendment (3) of 2026-12-09, owner: the two week-2 blocks may be drawn as one, so neither
# batch is one kind of group. They share a window and draw from different strata.
WEEK_2 = "extension+trial-c-forward"
DRAWABLE = (*sorted(BLOCKS), WEEK_2)

LABELLERS = ("agent-1", "agent-2")
BATCH_SEED = "link-batch/1:"
LABELS = ("category", "not_category", "unsure")
POSITIVE = "category"
# The groups R-1, F-1 and the owner read: never the top-up or Trial C's forward block.
OWNER_POOL_ROLES = (REGISTERED, G2_NOT_E1, EXTENSION)
OWNER_BLOCKS = ("test", "extension")
# Amendment (5) of 2026-12-09, owner answer 11: the owner's role in Trial B.
AUDITOR, AUDIT3_SEED, AUDIT3_SIZE, AUDIT3_FLAGS = "agent-3", "link-audit3/1:", 100, ("category", "unsure")
QUEUE_SEED, SPOT_SEED = "link-owner-queue/1:", "link-owner-spot/1:"
SITTING_MAX, SITTINGS_PER_WEEK, SPOT_PER_WEEK = 10, 7, 5
# The registered owner-check rule, kept by amendment (5): per agent, κ ≥ 0.6 AND ≥ 70%.
KAPPA_MIN, HIT_MIN = fractions.Fraction(3, 5), fractions.Fraction(7, 10)
WILSON_Z = statistics.NormalDist().inv_cdf(0.975)
QUEUE_SETS = ("agent_positive", "agent_disagree", "audit3_flag")
PLAN_SCHEMA, TRUTH_SCHEMA = "chain_census.trial_b.owner_plan/1", "chain_census.trial_b.truth/1"


def digest(seed: str, group_id: str) -> str:
    return hashlib.sha256(f"{seed}{group_id}".encode()).hexdigest()


def parts(block: str) -> tuple[str, ...]:
    return tuple(block.split("+"))


def nested(one: pathlib.Path, other: pathlib.Path) -> bool:
    """The two folders are one, or one holds the other."""
    one, other = one.resolve(), other.resolve()
    return one == other or one in other.parents or other in one.parents


def refuse_key_beside(out: pathlib.Path, key_out: pathlib.Path) -> None:
    """A labeller is given its batch folder; the key must not be in it, nor hold it."""
    if nested(out, key_out):
        raise probe.Refused("key_beside_batches", f"the key folder {key_out} and the batch folder {out} must not contain one another")


def refuse_list_beside_inputs(draws: list[tuple[str, str, list[str]]], out: pathlib.Path, key_out: pathlib.Path, more: tuple[str, ...] = ()) -> None:
    """A reader (the third agent, the owner) is given `out`: no draw key, batch, label file or
    other input may be in it or hold it. The labellers are given the batch folder: the new key
    must not be in it or hold it."""
    refuse_key_beside(out, key_out)
    for path in (*(p for key_path, batch_path, label_paths in draws for p in (key_path, batch_path, *label_paths)), *more):
        if nested(out, pathlib.Path(path).parent):
            raise probe.Refused("list_beside_inputs", f"the folder {out} and the folder of {path} must not contain one another")
    for _, batch_path, _ in draws:
        if nested(key_out, pathlib.Path(batch_path).parent):
            raise probe.Refused("key_beside_batches", f"the key folder {key_out} and the batch folder of {batch_path} must not contain one another")


# ---- the window and the clock ----------------------------------------------------------------


def record(line: str, path: str) -> dict:
    try:
        parsed = json.loads(line)
    except ValueError:
        parsed = None
    if not isinstance(parsed, dict):
        raise probe.Refused("input_unparseable", f"{path}: a line is not one JSON object")
    return parsed


def read_meta(path: str) -> dict:
    """The window file's first line only, so a refused window has no story read."""
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    with open(path, encoding="utf-8") as handle:
        meta = record(handle.readline() or "{}", path)
    if meta.get("type") != "meta" or meta.get("schema") != trial_a.WINDOW_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"window schema {meta.get('schema')!r}")
    return meta


def block_range(meta: dict, block: str, calibration: bool, now: dt.datetime) -> tuple[int, int]:
    """Refuses a window not closed, still blind, or not the block's registered one; returns the
    first-sighting range. A calibration window is its own block."""
    start, end = probe.micros(meta["from"]), probe.micros(meta["to"])
    if end > probe.micros(now.isoformat()):
        raise probe.Refused("window_open", f"the window ends {meta['to']}, after now")
    export.refuse_blind(start, end, now)
    if calibration:
        return start, end
    window, first_sighted, _ = BLOCKS[parts(block)[0]]
    if (start, end) != (probe.micros(window[0]), probe.micros(window[1])):
        raise probe.Refused("window_not_registered", f"block {block} reads the window {window[0]} .. {window[1]}, not {meta['from']} .. {meta['to']}")
    return probe.micros(first_sighted[0]), probe.micros(first_sighted[1])


# ---- the draw --------------------------------------------------------------------------------


def draw(firsts: list[dict], block: str, first_sighted: tuple[int, int]) -> dict:
    """Each stratum in `link-entry/2` digest order; each draw of the block takes the next groups."""
    inside_block = [f for f in firsts if first_sighted[0] <= f["t"] < first_sighted[1]]
    ordered: dict[str, list[dict]] = collections.defaultdict(list)
    for first in sorted(inside_block, key=lambda f: digest(trial_a.TRIAL_B_SEED, f["group_id"])):
        ordered[trial_a.stratum_of(first)].append(first)
    drawn: dict[str, dict] = {}
    counts: dict[str, dict[str, int]] = {}
    shortfall: dict[str, int] = {}
    taken: collections.Counter = collections.Counter()

    def add(first: dict, role: str) -> None:
        entry = drawn.setdefault(first["group_id"], {"first": first, "roles": []})
        entry["roles"].append(role)

    for role, wanted in (one for name in parts(block) for one in BLOCKS[name][2]):
        counts[role] = {}
        for stratum, n in wanted.items():
            chosen = ordered[stratum][taken[stratum] : taken[stratum] + n]
            taken[stratum] += len(chosen)
            counts[role][stratum] = len(chosen)
            if len(chosen) < n:
                shortfall[f"{role}: {stratum}"] = n - len(chosen)
            for first in chosen:
                add(first, role)
    if block == "test":
        every = [f for f in inside_block if f["g2"] and not f["e1"]]
        counts[G2_NOT_E1] = {"G2 not E1": len(every)}
        for first in sorted(every, key=lambda f: digest(trial_a.TRIAL_B_SEED, f["group_id"])):
            add(first, G2_NOT_E1)
    return {"drawn": drawn, "counts": counts, "shortfall": shortfall, "strata": trial_a.strata(inside_block)}


def r1_strata(window: dict, first_sighted: tuple[int, int], firsts: list[dict], drawn_from: dict) -> dict:
    """R-1's stratum sizes, amendment (3) of 2026-12-09, decision 6: main = the block's stories grouped
    alone, as `test` is; sensitivity = the draw's grouping over the whole window."""
    whole = (probe.micros(window["meta"]["from"]), probe.micros(window["meta"]["to"]))
    alone = firsts
    if first_sighted != whole:
        stories = [s for s in window["stories"] if first_sighted[0] <= s["t"] < first_sighted[1]]
        alone = trial_a.prepare({**window, "stories": stories})["firsts"]
    return {"r1_main": trial_a.strata(alone), "r1_sensitivity": drawn_from}


def key_line(group_id: str, entry: dict) -> dict:
    first = entry["first"]
    return {
        "type": "group",
        "group_id": group_id,
        "stratum": trial_a.stratum_of(first),
        "roles": entry["roles"],
        "g2": first["g2"],
        "p": None if first["p"] is None else str(first["p"]),
        "e1_025": first["e1_025"],
        "entry_digest": digest(trial_a.TRIAL_B_SEED, group_id),
        "seq": first["seq"],
        "observed_at": first["observed_at"],
        "size": first["size"],
    }


def batch_lines(drawn: dict, labeller: str) -> list[dict]:
    """Group id and text only, in an order of the labeller's own seed, so neither the stratum nor
    the draw shows through a line or its position."""
    order = sorted(drawn, key=lambda group_id: digest(f"{BATCH_SEED}{labeller}:", group_id))
    return [{"group_id": group_id, "text": drawn[group_id]["first"]["text"]} for group_id in order]


def write_new(path: pathlib.Path, lines: list[dict]) -> str:
    with open(path, "x", encoding="utf-8") as out:
        out.writelines(json.dumps(line) + "\n" for line in lines)
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_draw(window_path: str, block: str, out: pathlib.Path, key_out: pathlib.Path, calibration: bool, now: dt.datetime) -> dict:
    if block not in DRAWABLE:
        raise probe.Refused("block_unknown", f"a block is one of {', '.join(DRAWABLE)}, not {block!r}")
    refuse_key_beside(out, key_out)
    meta = read_meta(window_path)
    first_sighted = block_range(meta, block, calibration, now)
    names = [f"batch-{labeller}.ndjson" for labeller in LABELLERS]
    if any((out / name).exists() for name in names) or (key_out / "key.ndjson").exists():
        raise probe.Refused("output_exists", f"{out} or {key_out} already holds a draw")
    window = trial_a.read_window(window_path)
    firsts = trial_a.prepare(window)["firsts"]
    made = draw(firsts, block, first_sighted)
    made["strata"] = r1_strata(window, first_sighted, firsts, made["strata"])
    head = {
        "schema": SCHEMA,
        "registration": trial_a.REGISTRATION,
        "block": block,
        "calibration": calibration,
        "window": {key: meta[key] for key in ("from", "to", "question_version")},
        "first_sighted": [probe.stamp(first_sighted[0]), probe.stamp(first_sighted[1])],
        "strata": made["strata"],
    }
    out.mkdir(parents=True, exist_ok=True)
    key_out.mkdir(parents=True, exist_ok=True)
    files = {}
    for labeller in LABELLERS:
        files[f"batch-{labeller}.ndjson"] = write_new(out / f"batch-{labeller}.ndjson", batch_lines(made["drawn"], labeller))
    key = [{"type": "meta", **head, "schema": KEY_SCHEMA}] + [key_line(g, e) for g, e in sorted(made["drawn"].items())]
    files["key.ndjson"] = write_new(key_out / "key.ndjson", key)
    result = {**head, "drawn": made["counts"], "groups": len(made["drawn"]), "shortfall": made["shortfall"], "files": files}
    result["exit"] = probe.EXIT_CONTROL if made["shortfall"] else probe.EXIT_OK
    return result


# ---- the owner's role, amendment (5) ---------------------------------------------------------


def read_key(path: str) -> tuple[dict, dict[str, dict]]:
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    meta, groups = None, {}
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            parsed = record(line, path)
            if parsed.get("type") == "meta":
                meta = parsed
            elif isinstance(parsed.get("group_id"), str) and isinstance(parsed.get("roles"), list):
                groups[parsed["group_id"]] = parsed
            else:
                raise probe.Refused("input_unparseable", f"{path}: a key line is neither the meta nor a group")
    if meta is None or meta.get("schema") != KEY_SCHEMA:
        raise probe.Refused("input_schema_mismatch", "the key holds no meta line of the key schema")
    return meta, groups


def label_lines(path: str) -> list[tuple[str, str]]:
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    lines = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) != 2 or fields[1] not in LABELS:
                raise probe.Refused("input_unparseable", f"{path}: a label line is not one group_id, then {'|'.join(LABELS)}")
            lines.append((fields[0], fields[1]))
    return lines


def read_labels(path: str, wanted: set[str]) -> dict[str, str]:
    labels: dict[str, str] = {}
    for group_id, label in label_lines(path):
        if group_id in labels:
            raise probe.Refused("input_unparseable", f"{path}: {group_id} is labelled twice")
        labels[group_id] = label
    if set(labels) != wanted:
        raise probe.Refused("labels_mismatch", f"{path}: {len(labels)} labels for {len(wanted)} drawn groups, not the same set")
    return labels


def read_draw(key_path: str, batch_path: str, label_paths: list[str]) -> tuple[dict, dict[str, dict], dict[str, str], dict[str, tuple[str, ...]]]:
    """One draw's key, texts and both agents' labels."""
    meta, groups = read_key(key_path)
    if not set(parts(str(meta.get("block")))) & set(OWNER_BLOCKS):
        raise probe.Refused("block_not_owned", f"{key_path}: the owner reads the blocks {', '.join(OWNER_BLOCKS)}, not {meta.get('block')!r}")
    if not os.path.exists(batch_path):
        raise probe.Refused("input_absent", f"{batch_path} does not exist", probe.EXIT_ABSENT)
    texts: dict[str, str] = {}
    with open(batch_path, encoding="utf-8") as handle:
        for line in handle:
            parsed = record(line, batch_path)
            if not isinstance(parsed.get("group_id"), str) or not isinstance(parsed.get("text"), str):
                raise probe.Refused("input_unparseable", f"{batch_path}: a batch line is not a group_id and a text")
            texts[parsed["group_id"]] = parsed["text"]
    if set(texts) != set(groups):
        raise probe.Refused("labels_mismatch", "the batch and the key hold different groups")
    labels = [read_labels(path, set(groups)) for path in label_paths]
    return meta, groups, texts, {g: tuple(one[g] for one in labels) for g in groups}


def read_draws(draws: list[tuple[str, str, list[str]]]) -> dict:
    """The test draw alone, an extension draw alone, or the test draw joined by an extension draw."""
    read = [read_draw(*one) for one in draws]
    blocks = [meta["block"] for meta, *_ in read]
    joined = len(read) == 2 and blocks[0] == "test" and "extension" in parts(blocks[1])
    if len(read) > 1 and (not joined or len({meta["calibration"] for meta, *_ in read}) > 1):
        raise probe.Refused("blocks_mismatch", f"the owner reads a test draw and an extension draw of one kind, not {blocks}")
    found: dict = {"blocks": blocks, "calibration": read[0][0]["calibration"], "groups": {}, "texts": {}, "labels": {}}
    for _, groups, texts, labels in read:
        if set(groups) & set(found["groups"]):
            raise probe.Refused("groups_overlap", "a group is in both draws")
        found["groups"].update(groups)
        found["texts"].update(texts)
        found["labels"].update(labels)
    found["pool"] = sorted(g for g, line in found["groups"].items() if set(line["roles"]) & set(OWNER_POOL_ROLES))
    return found


def is_positive(label: str) -> bool:
    return label == POSITIVE


def agents_queue(given: tuple[str, ...]) -> bool:
    """Either agent `category`, or the two labels differ as written (`unsure` against `not_category`)."""
    return any(is_positive(one) for one in given) or len(set(given)) > 1


def agreed_negatives(pool: list[str], labels: dict[str, tuple[str, ...]]) -> list[str]:
    """Both agents give the same label and it is not `category`."""
    return [g for g in pool if not agents_queue(labels[g])]


def audit3_sample(pool: list[str], labels: dict[str, tuple[str, ...]]) -> list[str]:
    return sorted(agreed_negatives(pool, labels), key=lambda g: digest(AUDIT3_SEED, g))[:AUDIT3_SIZE]


def run_audit3(draws: list[tuple[str, str, list[str]]], out: pathlib.Path, key_out: pathlib.Path) -> dict:
    """The third agent's batch: 100 agreed negatives of the pool, group id and text only."""
    refuse_list_beside_inputs(draws, out, key_out)
    found = read_draws(draws)
    sample = audit3_sample(found["pool"], found["labels"])
    names = (f"batch-{AUDITOR}.ndjson", "audit3-key.ndjson")
    if (out / names[0]).exists() or (key_out / names[1]).exists():
        raise probe.Refused("output_exists", f"{out} or {key_out} already holds an audit batch")
    out.mkdir(parents=True, exist_ok=True)
    key_out.mkdir(parents=True, exist_ok=True)
    order = sorted(sample, key=lambda g: digest(f"{BATCH_SEED}{AUDITOR}:", g))
    meta = {"type": "meta", "schema": PLAN_SCHEMA, "blocks": found["blocks"], "calibration": found["calibration"], "agreed_negatives": len(agreed_negatives(found["pool"], found["labels"]))}
    files = {
        names[0]: write_new(out / names[0], [{"group_id": g, "text": found["texts"][g]} for g in order]),
        names[1]: write_new(key_out / names[1], [meta] + [{"group_id": g} for g in sorted(sample)]),
    }
    return {"schema": SCHEMA, "command": "audit3", "block": "+".join(found["blocks"]), "calibration": found["calibration"], "pool": len(found["pool"]), "agreed_negatives": meta["agreed_negatives"], "sample": len(sample), "files": files, "exit": probe.EXIT_OK}


def owner_queue(pool: list[str], labels: dict[str, tuple[str, ...]], audit: dict[str, str]) -> list[str]:
    """Every group the agents queue, and every group the third agent calls `category` or `unsure`;
    in `link-owner-queue/1` order."""
    chosen = {g for g in pool if agents_queue(labels[g])} | {g for g, label in audit.items() if label in AUDIT3_FLAGS}
    return sorted(chosen, key=lambda g: digest(QUEUE_SEED, g))


def sittings_of(queue: list[str], spot_pool: list[str]) -> tuple[list[dict], int]:
    """A plan week is 7 sittings of at most 10: up to 65 queued groups and the next 5 spot groups,
    mixed in `link-owner-queue/1` order. At least one week, so the spot check is never skipped."""
    spots = sorted(spot_pool, key=lambda g: digest(SPOT_SEED, g))
    per_week = SITTING_MAX * SITTINGS_PER_WEEK - SPOT_PER_WEEK
    sittings: list[dict] = []
    missing = 0
    for week in range(max(1, math.ceil(len(queue) / per_week))):
        spot = spots[week * SPOT_PER_WEEK : (week + 1) * SPOT_PER_WEEK]
        missing += SPOT_PER_WEEK - len(spot)
        items = sorted(queue[week * per_week : (week + 1) * per_week] + spot, key=lambda g: digest(QUEUE_SEED, g))
        for at in range(0, len(items), SITTING_MAX):
            sittings.append({"week": week + 1, "groups": items[at : at + SITTING_MAX], "spot": set(spot)})
    return sittings, missing


def read_audit3(key_path: str, labels_path: str, expected: list[str]) -> dict[str, str]:
    """The third agent's labels, only when its key holds exactly the sample the draws give."""
    if not os.path.exists(key_path):
        raise probe.Refused("input_absent", f"{key_path} does not exist", probe.EXIT_ABSENT)
    with open(key_path, encoding="utf-8") as handle:
        lines = [record(line, key_path) for line in handle]
    if not lines or lines[0].get("schema") != PLAN_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{key_path} is not an audit key")
    held = [line.get("group_id") for line in lines[1:]]
    if sorted(held) != sorted(expected):
        raise probe.Refused("audit3_mismatch", f"{key_path} holds {len(held)} groups, not the {len(expected)} the draws' sample gives")
    return read_labels(labels_path, set(expected))


def run_queue(draws: list[tuple[str, str, list[str]]], audit3: tuple[str, str], out: pathlib.Path, key_out: pathlib.Path) -> dict:
    refuse_list_beside_inputs(draws, out, key_out, audit3)
    found = read_draws(draws)
    pool, labels = found["pool"], found["labels"]
    sample = audit3_sample(pool, labels)
    audit = read_audit3(*audit3, sample)
    queue = owner_queue(pool, labels, audit)
    queued = set(queue)
    spot_pool = [g for g in agreed_negatives(pool, labels) if g not in queued]
    sittings, spot_missing = sittings_of(queue, spot_pool)
    if any(p.name.startswith("sitting-") for p in out.glob("*")) or (key_out / "owner-key.ndjson").exists():
        raise probe.Refused("output_exists", f"{out} or {key_out} already holds an owner plan")
    out.mkdir(parents=True, exist_ok=True)
    key_out.mkdir(parents=True, exist_ok=True)
    placed: dict[str, dict] = {}
    files = {}
    for number, sitting in enumerate(sittings, start=1):
        name = f"sitting-{number:03d}.ndjson"
        lines = [{"position": n, "group_id": g, "text": found["texts"][g]} for n, g in enumerate(sitting["groups"], start=1)]
        files[name] = write_new(out / name, lines)
        for n, g in enumerate(sitting["groups"], start=1):
            placed[g] = {"week": sitting["week"], "sitting": number, "position": n, "spot": g in sitting["spot"]}
    key = [{"type": "meta", "schema": PLAN_SCHEMA, "blocks": found["blocks"], "calibration": found["calibration"], "audit3_sample": len(sample), "spot_missing": spot_missing}]
    for g in pool:
        positive = any(is_positive(one) for one in labels[g])
        sets = [name for name, member in (("agent_positive", positive), ("agent_disagree", not positive and agents_queue(labels[g])), ("audit3_flag", audit.get(g) in AUDIT3_FLAGS), ("spot", placed.get(g, {}).get("spot", False))) if member]
        where = {k: placed[g][k] for k in ("week", "sitting", "position")} if g in placed else {"week": None, "sitting": None, "position": None}
        line = found["groups"][g]
        key.append({"group_id": g, "stratum": line["stratum"], "roles": line["roles"], "agents": list(labels[g]), "audit3": audit.get(g), "sets": sets, **where})
    files["owner-key.ndjson"] = write_new(key_out / "owner-key.ndjson", key)
    return {
        "schema": SCHEMA,
        "command": "queue",
        "block": "+".join(found["blocks"]),
        "calibration": found["calibration"],
        "pool": len(pool),
        "queue": {name: sum(1 for line in key[1:] if name in line["sets"]) for name in QUEUE_SETS} | {"total": len(queue)},
        "spot": sum(1 for p in placed.values() if p["spot"]),
        "spot_missing": spot_missing,
        "sittings": len(sittings),
        "weeks": max((s["week"] for s in sittings), default=0),
        "files": files,
        "exit": probe.EXIT_CONTROL if spot_missing else probe.EXIT_OK,
    }


def wilson(k: int, n: int) -> dict | None:
    """Wilson score interval, 95%."""
    if n == 0:
        return None
    p, z2 = k / n, WILSON_Z * WILSON_Z
    centre = (p + z2 / (2 * n)) / (1 + z2 / n)
    half = WILSON_Z * math.sqrt(p * (1 - p) / n + z2 / (4 * n * n)) / (1 + z2 / n)
    return {"k": k, "n": n, "rate": p, "low": max(0.0, centre - half), "high": min(1.0, centre + half)}


def agent_check(pairs: list[tuple[str, str]]) -> dict:
    """One agent against the owner on every owner-labelled group, binary (`unsure` is not
    `category`): Cohen's κ and the share of the owner's `category` groups the agent calls
    `category`. An undefined κ or no owner `category` group is not a pass."""
    n = len(pairs)
    agent_yes = sum(1 for agent, _ in pairs if is_positive(agent))
    owner_yes = sum(1 for _, owner in pairs if is_positive(owner))
    both = sum(1 for agent, owner in pairs if is_positive(agent) and is_positive(owner))
    agree = sum(1 for agent, owner in pairs if is_positive(agent) == is_positive(owner))
    kappa = None
    if n:
        expected = fractions.Fraction(agent_yes * owner_yes + (n - agent_yes) * (n - owner_yes), n * n)
        if expected != 1:
            kappa = (fractions.Fraction(agree, n) - expected) / (1 - expected)
    hit = fractions.Fraction(both, owner_yes) if owner_yes else None
    passed = kappa is not None and hit is not None and kappa >= KAPPA_MIN and hit >= HIT_MIN
    return {"n": n, "kappa": None if kappa is None else float(kappa), "owner_category": owner_yes, "hit": None if hit is None else float(hit), "pass": passed}


def read_plan(paths: list[str]) -> dict[str, dict]:
    groups: dict[str, dict] = {}
    for path in paths:
        if not os.path.exists(path):
            raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
        with open(path, encoding="utf-8") as handle:
            lines = [record(line, path) for line in handle]
        if not lines or lines[0].get("schema") != PLAN_SCHEMA or "audit3_sample" not in lines[0]:
            raise probe.Refused("input_schema_mismatch", f"{path} is not an owner plan key")
        for line in lines[1:]:
            if line.get("group_id") in groups:
                raise probe.Refused("groups_overlap", f"{line.get('group_id')} is in two plans")
            groups[line["group_id"]] = line
    return groups


def merge_truth(plan: dict[str, dict], owner: dict[str, str], agents_count: bool) -> dict[str, dict]:
    """The owner's final label where the owner labelled; else, only when both agents pass the
    registered rule, the agents' agreed label. `unsure` is not `category`."""
    truth = {}
    for g, line in plan.items():
        if g in owner:
            truth[g] = {"truth": POSITIVE if is_positive(owner[g]) else "not_category", "source": "owner"}
        elif agents_count and len({is_positive(one) for one in line["agents"]}) == 1:
            truth[g] = {"truth": POSITIVE if is_positive(line["agents"][0]) else "not_category", "source": "agents"}
    return truth


def owner_rates(plan: dict[str, dict], owner: dict[str, str]) -> dict:
    def overturned(groups: list[str]) -> dict | None:
        agreed = [g for g in groups if g in owner and len({is_positive(one) for one in plan[g]["agents"]}) == 1]
        return wilson(sum(1 for g in agreed if is_positive(owner[g]) != is_positive(plan[g]["agents"][0])), len(agreed))

    sampled = [g for g, line in plan.items() if line["audit3"] is not None]
    in_set = {name: [g for g, line in plan.items() if name in line["sets"]] for name in (*QUEUE_SETS, "spot")}
    split = [g for g, line in plan.items() if g in owner and len({is_positive(one) for one in line["agents"]}) == 2]
    return {
        "owner_overturn": overturned(list(owner)),
        "owner_overturn_agreed_positive": overturned(in_set["agent_positive"]),
        "owner_overturn_agent_disagree": overturned(in_set["agent_disagree"]),
        "owner_overturn_audit3_flag": overturned(in_set["audit3_flag"]),
        "spot_overturn": overturned(in_set["spot"]),
        "audit3_flag_rate": wilson(sum(1 for g in sampled if plan[g]["audit3"] in AUDIT3_FLAGS), len(sampled)),
        "owner_category_on_split": wilson(sum(1 for g in split if is_positive(owner[g])), len(split)),
    }


def run_truth(plan_paths: list[str], owner_paths: list[str], out: pathlib.Path) -> dict:
    """Owner label files in the order given: a later label of a group replaces an earlier one."""
    plan = read_plan(plan_paths)
    served = {g for g, line in plan.items() if line["sitting"] is not None}
    owner: dict[str, str] = {}
    replaced = 0
    for path in owner_paths:
        seen: set[str] = set()
        for g, label in label_lines(path):
            if g not in served:
                raise probe.Refused("owner_label_unplanned", f"{path}: {g} is in no sitting of the plan")
            if g in seen:
                raise probe.Refused("input_unparseable", f"{path}: {g} is labelled twice")
            seen.add(g)
            replaced += g in owner
            owner[g] = label
    rates = owner_rates(plan, owner)
    checks = {name: agent_check([(plan[g]["agents"][n], owner[g]) for g in owner]) for n, name in enumerate(LABELLERS)}
    agents_count = all(check["pass"] for check in checks.values())
    missing = sorted(served - set(owner))
    verdict = "incomplete" if missing else "truth"
    result = {"schema": SCHEMA, "command": "truth", "verdict": verdict, "groups": len(plan), "owner_labelled": len(owner), "owner_replaced": replaced, "unlabelled": len(missing), "agents": checks, "agents_count": agents_count, "rates": rates, "files": {}}
    if verdict == "truth":
        truth = merge_truth(plan, owner, agents_count)
        lines = [{"type": "meta", "schema": TRUTH_SCHEMA, "plans": len(plan_paths), "agents_count": agents_count}] + [{"group_id": g, "stratum": plan[g]["stratum"], "roles": plan[g]["roles"], **truth[g]} for g in sorted(truth)]
        if (out / "truth.ndjson").exists():
            raise probe.Refused("output_exists", f"{out} already holds a truth file")
        out.mkdir(parents=True, exist_ok=True)
        result["files"]["truth.ndjson"] = write_new(out / "truth.ndjson", lines)
        result["truth"] = dict(collections.Counter(line["truth"] for line in truth.values()))
    result["exit"] = probe.EXIT_OK if verdict == "truth" else probe.EXIT_CONTROL
    return result


# ---- the command line ------------------------------------------------------------------------


def render_human(result: dict) -> str:
    out = [f"{result['schema']} {result.get('command', 'draw')}" + (f" block {result['block']}{' (calibration)' if result['calibration'] else ''}" if "block" in result else "") + "\n"]
    if "drawn" in result:
        out.append(f"window {result['window']['from']} .. {result['window']['to']}; first sighted {result['first_sighted'][0]} .. {result['first_sighted'][1]}\n")
        main, sensitivity = result["strata"]["r1_main"], result["strata"]["r1_sensitivity"]
        rows = [[k, main.get(k, 0), sensitivity.get(k, 0)] for k in sorted(set(main) | set(sensitivity))]
        out.append(probe.table("strata (first sighting, block)", ["stratum", "R-1 main: block grouped alone", "sensitivity: the draw's grouping"], rows))
        rows = [[role, stratum, n] for role, cells in result["drawn"].items() for stratum, n in cells.items()]
        out.append(probe.table(f"drawn: {result['groups']} groups", ["role", "stratum", "groups"], rows))
        out.append(f"shortfall: {result['shortfall'] or 'none'}\n")
    elif result["command"] == "audit3":
        out.append(f"pool {result['pool']}; agreed negatives {result['agreed_negatives']}; audit sample {result['sample']}\n")
    elif result["command"] == "queue":
        rows = [[k, v] for k, v in result["queue"].items()] + [["spot", result["spot"]], ["spot missing", result["spot_missing"]], ["sittings", result["sittings"]], ["weeks", result["weeks"]]]
        out.append(probe.table(f"owner plan over a pool of {result['pool']}", ["item", "groups"], rows))
    else:
        out.append(f"verdict: {result['verdict']}; owner labelled {result['owner_labelled']}, unlabelled {result['unlabelled']}, replaced {result['owner_replaced']}; agents count as truth: {result['agents_count']}\n")
        rows = [[name, one["n"], "-" if one["kappa"] is None else f"{one['kappa']:.3f}", one["owner_category"], "-" if one["hit"] is None else f"{one['hit']:.3f}", one["pass"]] for name, one in result["agents"].items()]
        out.append(probe.table("each agent against the owner (pass: κ ≥ 0.6 and ≥ 0.70)", ["agent", "groups", "κ", "owner category", "share called category", "pass"], rows))
        rows = [[name, "-", "-", "-"] if one is None else [name, f"{one['k']} / {one['n']}", f"{one['rate']:.3f}", f"{one['low']:.3f}-{one['high']:.3f}"] for name, one in result["rates"].items()]
        out.append(probe.table("rates (Wilson 95%)", ["rate", "k / n", "point", "interval"], rows))
    out.append(probe.table("files", ["file", "sha256"], [[k, v] for k, v in result["files"].items()]))
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="trial_b.py", description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    drawing = commands.add_parser("draw", help="draw a block's groups from a closed window file")
    drawing.add_argument("window", help="the NDJSON file window.py wrote")
    drawing.add_argument("--block", choices=DRAWABLE, required=True)
    drawing.add_argument("--out", required=True, help="a local folder for the batches, never committed")
    drawing.add_argument("--key-out", required=True, help="a local folder for the key, outside --out and not holding it")
    drawing.add_argument("--calibration", action="store_true", help="any closed window, its whole span as the block (W)")
    auditing = commands.add_parser("audit3", help="the third agent's batch of 100 agreed negatives")
    queueing = commands.add_parser("queue", help="the owner's sittings from both agents' and the third agent's labels")
    for sub in (auditing, queueing):
        sub.add_argument("key", help="key.ndjson of a draw")
        sub.add_argument("batch", help="a batch file of the same draw, for the texts")
        sub.add_argument("labels", nargs=2, help="per agent, TSV of group_id then category|not_category|unsure")
        sub.add_argument("--extension", nargs=4, metavar=("KEY", "BATCH", "LABELS_1", "LABELS_2"), help="the extension draw's key, batch and labels, joined to the test draw")
        sub.add_argument("--out", required=True, help="the folder the reader is given, apart from every input file's folder")
        sub.add_argument("--key-out", required=True, help="a folder for the key, apart from --out and from the batch's folder")
    queueing.add_argument("--audit3", nargs=2, required=True, metavar=("AUDIT3_KEY", "LABELS_3"), help="audit3-key.ndjson and the third agent's labels")
    truthing = commands.add_parser("truth", help="the truth R-1, F-1 and Trial C read, from owner plans and the owner's labels")
    truthing.add_argument("plans", nargs="+", help="owner-key.ndjson of each plan")
    truthing.add_argument("--owner", nargs="*", default=[], help="the owner's label files, TSV of group_id then a label; a later file's label replaces an earlier one")
    truthing.add_argument("--out", required=True, help="a folder for truth.ndjson")
    for sub in (drawing, auditing, queueing, truthing):
        sub.add_argument("--format", choices=("human", "json"), default="human")
        sub.add_argument("--json", action="store_const", const="json", dest="format")
    args = parser.parse_args(argv)
    try:
        if args.command == "draw":
            result = run_draw(args.window, args.block, pathlib.Path(args.out), pathlib.Path(args.key_out), args.calibration, dt.datetime.now(dt.timezone.utc))
        elif args.command == "truth":
            result = run_truth(args.plans, args.owner, pathlib.Path(args.out))
        else:
            draws = [(args.key, args.batch, args.labels)]
            if args.extension:
                draws.append((args.extension[0], args.extension[1], args.extension[2:]))
            if args.command == "audit3":
                result = run_audit3(draws, pathlib.Path(args.out), pathlib.Path(args.key_out))
            else:
                result = run_queue(draws, tuple(args.audit3), pathlib.Path(args.out), pathlib.Path(args.key_out))
    except probe.Refused as why:
        error = {"code": why.code, "message": str(why), "retryable": False, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n" if args.format == "json" else render_human(result))
    return result["exit"]


if __name__ == "__main__":
    raise SystemExit(main())
