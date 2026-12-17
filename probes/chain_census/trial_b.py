"""Trial B of the linking trials: the draw of the groups agents and the owner label, 0 USD, no model.

The rules are docs/design/architecture.md section 3.5, "Linking trials A-D", Trial B, with its
amendments; what they left open is under "Trial B: implementation details". Groups, first
sightings and strata are Trial A's. `draw` writes one batch per labeller (group id and text only)
and, into a folder of its own, a private key for the adjudicator. `audit3` writes the reviewer's
first 100 agreed negatives and `queue` the owner's sittings (amendment (5) of 2026-12-09).
`census` writes the reviewer's chunks of every other outside group no series calls `category`
(agreed negatives and `unsure` against `not_category`, answer 81) and `panel` reads
R-1, R-1g and F-1 on the two labeller series and the reviewer (amendment 2026-12-16). Block `b2`
is Trial B2, the last block of Trial B, read alone under rubric `link-pre/7` (amendment
2026-12-17); block `b2-more` holds Trial C's further groups of B2's week (answer 86), which `panel`
reads beside B2 for Trial C only. Stdlib only, offline; the clock is read only to refuse a window.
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
import random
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
# Answer 86 (2026-12-17), owner: 200 more inside-E1 groups of B2's week when B2 gives Trial C fewer
# than 20 events; the 80 / 120 split of the dropped forward block (amendment 2026-12-17, row 20).
B2_MORE_DRAW = {"E1 and G2": 80, "E1 not G2": 120}

REGISTERED, TOP_UP, G2_NOT_E1, EXTENSION, FORWARD, MORE = "registered", "top_up", "g2_not_e1", "extension", "trial_c_forward", "b2_more"
INSIDE = ("E1 and G2", "E1 not G2")
OUTSIDE = ("outside E1, not issuer_own", "outside E1, issuer_own")
# Per block: the registered window, the first-sighting block inside it, and the draws in the order
# they take groups from each stratum's digest order.
BLOCKS = {
    "test": ((export.BLIND_FROM, export.BLIND_UNTIL), (export.BLIND_FROM, export.BLIND_UNTIL), ((REGISTERED, trial_a.TRIAL_B_DRAW), (TOP_UP, trial_a.TRIAL_B_TOP_UP))),
    "extension": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((EXTENSION, trial_a.TRIAL_B_EXTENSION),)),
    "trial-c-forward": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((FORWARD, TRIAL_C_FORWARD),)),
    "b2": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((REGISTERED, trial_a.TRIAL_B_DRAW), (TOP_UP, trial_a.TRIAL_B_TOP_UP))),
    "b2-more": ((export.BLIND_FROM, FORWARD_TO), (FORWARD_FROM, FORWARD_TO), ((MORE, B2_MORE_DRAW),)),
}
# Amendment (3) of 2026-12-09, owner: the two week-2 blocks may be drawn as one, so neither
# batch is one kind of group. They share a window and draw from different strata.
WEEK_2 = "extension+trial-c-forward"
DRAWABLE = (*sorted(BLOCKS), WEEK_2)
# Amendment 2026-12-17, owner: Trial B2 draws the test block's strata, sizes and roles again from
# the groups first sighted 2026-12-15..21, by a seed of its own; the extension is never drawn, and
# Trial C's forward block is dropped because Trial C takes its events from B2 (answer 85.6).
B2, B2_SEED = "b2", "link-b2/1:"
# Answer 86: block `b2-more` leaves out every group B2's key holds and keeps rule 4(b).
B2_MORE, B2_MORE_SEED = "b2-more", "link-b2-more/1:"
DRAW_SEEDS = {B2: B2_SEED, B2_MORE: B2_MORE_SEED}
EARLIER_STORY_BLOCKS = (B2, B2_MORE)
CLOSED_BLOCKS = ("extension", "trial-c-forward", WEEK_2)
# Blocks whose G2 not E1 groups are drawn whole and whose reviewer reads a first sample of 100.
SAMPLED_BLOCKS = ("test", B2)

LABELLERS = ("agent-1", "agent-2")
BATCH_SEED = "link-batch/1:"
LABELS = ("category", "not_category", "unsure")
POSITIVE = "category"
# The groups R-1, F-1 and the owner read: never the top-up or Trial C's forward block.
OWNER_POOL_ROLES = (REGISTERED, G2_NOT_E1, EXTENSION)
OWNER_BLOCKS = ("test", "extension")
READ_BLOCKS = (*OWNER_BLOCKS, B2)
# Amendment (5) of 2026-12-09, owner answer 11: the owner's role in Trial B.
AUDITOR, AUDIT3_SEED, AUDIT3_SIZE, AUDIT3_FLAGS = "agent-3", "link-audit3/1:", 100, ("category", "unsure")
QUEUE_SEED, SPOT_SEED = "link-owner-queue/1:", "link-owner-spot/1:"
SITTING_MAX, SITTINGS_PER_WEEK, SPOT_PER_WEEK = 10, 7, 5
# The registered owner-check rule, kept by amendment (5): per agent, κ ≥ 0.6 AND ≥ 70%.
KAPPA_MIN, HIT_MIN = fractions.Fraction(3, 5), fractions.Fraction(7, 10)
WILSON_Z = statistics.NormalDist().inv_cdf(0.975)
QUEUE_SETS = ("agent_positive", "agent_disagree", "audit3_flag")
PLAN_SCHEMA = "chain_census.trial_b.owner_plan/1"
# Amendment 2026-12-16, owner answers 80.1-80.4: R-1's truth is the panel of the two labeller series
# and the reviewer, who reads every outside agreed negative (the census); answer 81 adds the outside
# groups whose two series differ with no `category`.
CENSUS_SCHEMA, PANEL_SCHEMA = "chain_census.trial_b.census/1", "chain_census.trial_b.panel/1"
PANEL_NAME = "R-1 (panel truth: link-pre/6 applied by two LLM labeller series and an LLM reviewer; no human validation)"
PANEL_NAME_B2 = "R-1 of Trial B2 (panel truth: link-pre/7 applied by two LLM labeller series and an LLM reviewer; no human validation)"
OWNER_SELECTION = "queue-selected, not random"
CENSUS_CHUNK, CHUNK_WRAP = 60, 1000
REVIEWER_TEMPLATE_SHA256 = "91125cfdfb7c0ef6ae386bd71abefb228803e999fce57087ccd75bbdf91229ba"
# instruction-agent-3-v7b.template.txt: the v6b text with rubric link-pre/7 in place of link-pre/6 and
# "V1-V13" on lines 5 and 31 (answer 85.7); the v7 text, e59c2485…22c6, is refused.
REVIEWER_TEMPLATE_SHA256_B2 = "3e70e231e0235c1e405b750df03aa552bdccda43000346e257b9d868b859e3e4"
REVIEWER_INPUT_LINE = "- Your only input is this one file: "
# A chunk failing the format check twice counts every one of its groups as flagged in reading (iii).
REVIEWER_FLAGS = (*AUDIT3_FLAGS, "failed")
READINGS, KILL_READINGS = ("both", "either", "flagged"), ("both", "either")
G2_NOT_E1_STRATUM = "G2 not E1"
R1_STRATA = (*INSIDE, *OUTSIDE, G2_NOT_E1_STRATUM)
RATE_ROLES = (REGISTERED, EXTENSION)
R1_SEED, R1_DRAWS, R1_BAR, F1_KILL = 20261208, 20_000, 0.5, 0.06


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


def draw(firsts: list[dict], block: str, first_sighted: tuple[int, int], drawn_for_b2: set[str] | None = None) -> dict:
    """Each stratum in the block's digest order (`link-entry/2`, B2's `link-b2/1`, `link-b2-more/1`);
    each draw of the block takes the next groups. B2 and `b2-more` also leave out a group holding a
    story observed before their range; `b2-more` every group `drawn_for_b2` names."""
    if (block == B2_MORE) != (drawn_for_b2 is not None):
        code = "b2_draw_missing" if block == B2_MORE else "b2_key_unexpected"
        raise probe.Refused(code, f"B2's drawn groups are read by block {B2_MORE} alone, which leaves every one of them out (answer 86); block {block}")
    seed = DRAW_SEEDS.get(block, trial_a.TRIAL_B_SEED)
    in_range = [f for f in firsts if first_sighted[0] <= f["t"] < first_sighted[1]]
    inside_block = [f for f in in_range if block not in EARLIER_STORY_BLOCKS or f.get("earliest", f["t"]) >= first_sighted[0]]
    left_out = drawn_for_b2 or set()
    if left_out - {f["group_id"] for f in inside_block}:
        raise probe.Refused("b2_key_mismatch", f"{len(left_out - {f['group_id'] for f in inside_block})} groups of B2's key are not groups of this window's block")
    ordered: dict[str, list[dict]] = collections.defaultdict(list)
    for first in sorted((f for f in inside_block if f["group_id"] not in left_out), key=lambda f: digest(seed, f["group_id"])):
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
    if block in SAMPLED_BLOCKS:
        every = [f for f in inside_block if f["g2"] and not f["e1"]]
        counts[G2_NOT_E1] = {"G2 not E1": len(every)}
        for first in sorted(every, key=lambda f: digest(seed, f["group_id"])):
            add(first, G2_NOT_E1)
    made = {"drawn": drawn, "counts": counts, "shortfall": shortfall, "strata": trial_a.strata(inside_block)}
    if block == B2_MORE:
        made["excluded_b2"] = len(left_out)
    return made | ({"excluded_earlier_story": len(in_range) - len(inside_block)} if block in EARLIER_STORY_BLOCKS else {})


def r1_strata(window: dict, first_sighted: tuple[int, int], firsts: list[dict], drawn_from: dict) -> dict:
    """R-1's stratum sizes, amendment (3) of 2026-12-09, decision 6: main = the block's stories grouped
    alone, as `test` is; sensitivity = the draw's grouping over the whole window."""
    whole = (probe.micros(window["meta"]["from"]), probe.micros(window["meta"]["to"]))
    alone = firsts
    if first_sighted != whole:
        stories = [s for s in window["stories"] if first_sighted[0] <= s["t"] < first_sighted[1]]
        alone = trial_a.prepare({**window, "stories": stories})["firsts"]
    return {"r1_main": trial_a.strata(alone), "r1_sensitivity": drawn_from}


def key_line(group_id: str, entry: dict, seed: str = trial_a.TRIAL_B_SEED) -> dict:
    first = entry["first"]
    return {
        "type": "group",
        "group_id": group_id,
        "stratum": trial_a.stratum_of(first),
        "roles": entry["roles"],
        "g2": first["g2"],
        "p": None if first["p"] is None else str(first["p"]),
        "e1_025": first["e1_025"],
        "entry_digest": digest(seed, group_id),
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


def read_b2_key(path: str | None, block: str, out: pathlib.Path, calibration: bool) -> tuple[set[str] | None, dict | None]:
    """B2's draw key, which block `b2-more` needs and no other block reads: its groups and sha256."""
    if block != B2_MORE:
        if path is not None:
            raise probe.Refused("b2_key_unexpected", f"block {block} reads no B2 key; only {B2_MORE} does")
        return None, None
    if path is None:
        raise probe.Refused("b2_draw_missing", f"block {B2_MORE} leaves out every group drawn for B2: pass B2's key.ndjson (answer 86)")
    if not os.path.exists(path):
        raise probe.Refused("b2_draw_missing", f"B2's key {path} does not exist", probe.EXIT_ABSENT)
    if nested(out, pathlib.Path(path).parent):
        raise probe.Refused("key_beside_batches", f"the batch folder {out} and the folder of B2's key {path} must not contain one another")
    meta, groups = read_key(path)
    if meta.get("block") != B2 or meta.get("calibration") != calibration:
        raise probe.Refused("b2_key_mismatch", f"{path} is the key of block {meta.get('block')!r} (calibration {meta.get('calibration')}), not of B2 (calibration {calibration})")
    return set(groups), {"sha256": hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest(), "groups": len(groups)}


def run_draw(window_path: str, block: str, out: pathlib.Path, key_out: pathlib.Path, calibration: bool, now: dt.datetime, b2_key: str | None = None) -> dict:
    if block not in DRAWABLE:
        raise probe.Refused("block_unknown", f"a block is one of {', '.join(DRAWABLE)}, not {block!r}")
    if block in CLOSED_BLOCKS:
        raise probe.Refused("block_closed", f"block {block} is never drawn: Trial B has no extension, B2 is its last block, and Trial C takes its events from B2 (amendment 2026-12-17, answer 85.6)")
    refuse_key_beside(out, key_out)
    drawn_for_b2, b2_key_seen = read_b2_key(b2_key, block, out, calibration)
    meta = read_meta(window_path)
    first_sighted = block_range(meta, block, calibration, now)
    names = [f"batch-{labeller}.ndjson" for labeller in LABELLERS]
    if any((out / name).exists() for name in names) or (key_out / "key.ndjson").exists():
        raise probe.Refused("output_exists", f"{out} or {key_out} already holds a draw")
    window = trial_a.read_window(window_path)
    prepared = trial_a.prepare(window)
    firsts = prepared["firsts"]
    for group, first in zip(prepared["groups"], firsts):
        first["earliest"] = min(story["t"] for story in group)
    made = draw(firsts, block, first_sighted, drawn_for_b2)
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
    if b2_key_seen is not None:
        head["b2_key"] = b2_key_seen
    out.mkdir(parents=True, exist_ok=True)
    key_out.mkdir(parents=True, exist_ok=True)
    files = {}
    for labeller in LABELLERS:
        files[f"batch-{labeller}.ndjson"] = write_new(out / f"batch-{labeller}.ndjson", batch_lines(made["drawn"], labeller))
    key = [{"type": "meta", **head, "schema": KEY_SCHEMA}] + [key_line(g, e, DRAW_SEEDS.get(block, trial_a.TRIAL_B_SEED)) for g, e in sorted(made["drawn"].items())]
    files["key.ndjson"] = write_new(key_out / "key.ndjson", key)
    result = {**head, "drawn": made["counts"], "groups": len(made["drawn"]), "shortfall": made["shortfall"], "files": files}
    for name in ("excluded_earlier_story", "excluded_b2"):
        if name in made:
            result[name] = made[name]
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


def read_draw(key_path: str, batch_path: str, label_paths: list[str], blocks: tuple[str, ...] = READ_BLOCKS) -> tuple[dict, dict[str, dict], dict[str, str], dict[str, tuple[str, ...]]]:
    """One draw's key, texts and both agents' labels."""
    meta, groups = read_key(key_path)
    if not set(parts(str(meta.get("block")))) & set(blocks):
        raise probe.Refused("block_not_owned", f"{key_path}: this command reads the blocks {', '.join(blocks)}, not {meta.get('block')!r}")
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
    found: dict = {"blocks": blocks, "metas": [meta for meta, *_ in read], "calibration": read[0][0]["calibration"], "groups": {}, "texts": {}, "labels": {}}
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
    check_audit3_key(key_path, expected)
    return read_labels(labels_path, set(expected))


def check_audit3_key(key_path: str, expected: list[str]) -> None:
    if not os.path.exists(key_path):
        raise probe.Refused("input_absent", f"{key_path} does not exist", probe.EXIT_ABSENT)
    with open(key_path, encoding="utf-8") as handle:
        lines = [record(line, key_path) for line in handle]
    if not lines or lines[0].get("schema") != PLAN_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{key_path} is not an audit key")
    held = [line.get("group_id") for line in lines[1:]]
    if sorted(held) != sorted(expected):
        raise probe.Refused("audit3_mismatch", f"{key_path} holds {len(held)} groups, not the {len(expected)} the draws' sample gives")


def run_queue(draws: list[tuple[str, str, list[str]]], audit3: tuple[str, str], out: pathlib.Path, key_out: pathlib.Path) -> dict:
    refuse_list_beside_inputs(draws, out, key_out, audit3)
    found = read_draws(draws)
    if B2 in found["blocks"]:
        raise probe.Refused("block_not_owned", "Trial B2 has no owner sittings (amendment 2026-12-17)")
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


def read_owner(plan_paths: list[str], owner_paths: list[str], pool: list[str]) -> tuple[dict[str, dict], dict[str, str], int]:
    """The owner plans and the owner's label files in the order given: a later label of a group
    replaces an earlier one. A plan naming a group outside the draws' pool is another draw's."""
    plan = read_plan(plan_paths)
    if set(plan) - set(pool):
        raise probe.Refused("owner_plan_mismatch", f"{len(set(plan) - set(pool))} groups of the owner plan are not in the draws' pool")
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
    return plan, owner, replaced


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


# ---- the reviewer's census, amendment 2026-12-16 ------------------------------------------------


def no_category(given: tuple[str, ...]) -> bool:
    """Neither series `category`: an agreed negative, or `unsure` against `not_category`."""
    return not any(map(is_positive, given))


def census_groups(pool: list[str], groups: dict[str, dict], labels: dict[str, tuple[str, ...]], reviewed: set[str]) -> list[str]:
    """Every outside group of the pool neither series calls `category` (answer 81, item 7) that the
    reviewer has not read, in its batch order."""
    chosen = [g for g in pool if no_category(labels[g]) and groups[g]["stratum"] in OUTSIDE and g not in reviewed]
    return sorted(chosen, key=lambda g: digest(f"{BATCH_SEED}{AUDITOR}:", g))


def wrap_text(text: str) -> str:
    """The run document's wrap rule: a line over 1,000 characters breaks at its last space before."""
    out = []
    for line in text.split("\n"):
        while len(line) > CHUNK_WRAP:
            cut = line.rfind(" ", 0, CHUNK_WRAP)
            if cut <= 0:
                out.append(line[:CHUNK_WRAP])
                line = line[CHUNK_WRAP:]
                continue
            out.append(line[:cut])
            line = line[cut + 1 :]
        out.append(line)
    return "\n".join(out)


def chunk_text(number: int, part: list[str], texts: dict[str, str]) -> str:
    n = len(part)
    head = f"BATCH {AUDITOR} chunk {number:02d}: {n} groups. Each group starts with a line '=== GROUP <n> of {n}: <group_id> ===' and ends with '=== END <group_id> ==='.\n"
    return head + "".join(f"\n=== GROUP {j} of {n}: {g} ===\n{wrap_text(texts[g])}\n=== END {g} ===\n" for j, g in enumerate(part, start=1))


def read_template(path: str, block: str) -> str:
    """The reviewer text registered for the block: `link-pre/7`'s for B2, `link-pre/6`'s otherwise."""
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    raw = pathlib.Path(path).read_bytes()
    wanted = REVIEWER_TEMPLATE_SHA256_B2 if block == B2 else REVIEWER_TEMPLATE_SHA256
    if hashlib.sha256(raw).hexdigest() != wanted:
        raise probe.Refused("template_unregistered", f"{path} is not the reviewer text registered for block {block} (sha256 {wanted})")
    return raw.decode("utf-8")


def reviewer_prompt(template: str, chunk_path: pathlib.Path, n: int) -> str:
    """The registered reviewer text with only the input path and `<N>` changed (amendment 2026-12-15, row 4)."""
    lines = template.split("\n")
    at = [i for i, line in enumerate(lines) if line.startswith(REVIEWER_INPUT_LINE)]
    if len(at) != 1:
        raise probe.Refused("template_unexpected", f"the reviewer text holds {len(at)} input-path lines, not 1")
    lines[at[0]] = f"{REVIEWER_INPUT_LINE}{chunk_path}"
    return "\n".join(lines).replace("<N>", str(n))


def write_text(path: pathlib.Path, text: str) -> str:
    with open(path, "x", encoding="utf-8") as out:
        out.write(text)
    return hashlib.sha256(path.read_bytes()).hexdigest()


def first_reviewed(found: dict, audit3_key: str | None) -> list[str]:
    """The reviewer's first 100: the test or B2 draw's sample, read only when the draws hold that block."""
    test_pool = [g for g in found["pool"] if EXTENSION not in found["groups"][g]["roles"]]
    if set(found["blocks"]) & set(SAMPLED_BLOCKS):
        if audit3_key is None:
            raise probe.Refused("audit3_missing", "the test draw's reviewer sample key is needed: its groups keep their labels")
        sample = audit3_sample(test_pool, found["labels"])
        check_audit3_key(audit3_key, sample)
        return sample
    if audit3_key is not None:
        raise probe.Refused("audit3_unexpected", f"the reviewer sample belongs to the test or B2 draw, not to {found['blocks']}")
    return []


def run_census(draw: tuple[str, str, list[str]], audit3_key: str | None, template_path: str, out: pathlib.Path, prompts_out: pathlib.Path, key_out: pathlib.Path) -> dict:
    """The reviewer's census chunks, their prompts and, apart, the census key."""
    more = (audit3_key,) if audit3_key else ()
    for folder in (out, prompts_out):
        refuse_list_beside_inputs([draw], folder, key_out, more)
    found = read_draws([draw])
    template = read_template(template_path, found["blocks"][0])
    pool, labels, groups = found["pool"], found["labels"], found["groups"]
    first = first_reviewed(found, audit3_key)
    census = census_groups(pool, groups, labels, set(first))
    if any(p.name.startswith("chunk-") for folder in (out, prompts_out) for p in folder.glob("*")) or (key_out / "census-key.ndjson").exists():
        raise probe.Refused("output_exists", f"{out}, {prompts_out} or {key_out} already holds a census")
    for folder in (out, prompts_out, key_out):
        folder.mkdir(parents=True, exist_ok=True)
    files = {}
    placed = []
    for at in range(0, len(census), CENSUS_CHUNK):
        number, part = at // CENSUS_CHUNK + 1, census[at : at + CENSUS_CHUNK]
        chunk = out / f"chunk-{number:02d}.txt"
        files[chunk.name] = write_text(chunk, chunk_text(number, part, found["texts"]))
        files[f"chunk-{number:02d}.ids"] = write_text(out / f"chunk-{number:02d}.ids", "".join(f"{g}\n" for g in part))
        files[f"chunk-{number:02d}.prompt.txt"] = write_text(prompts_out / f"chunk-{number:02d}.prompt.txt", reviewer_prompt(template, chunk.resolve(), len(part)))
        placed += [{"group_id": g, "chunk": number, "position": n} for n, g in enumerate(part, start=1)]
    outside = [g for g in pool if no_category(labels[g]) and groups[g]["stratum"] in OUTSIDE]
    differ = sum(1 for g in outside if len(set(labels[g])) > 1)
    counts = {"outside_agreed_negatives": len(outside) - differ, "outside_differ_no_category": differ, "first_reviewed": len(first), "census": len(census), "chunks": math.ceil(len(census) / CENSUS_CHUNK)}
    meta = {"type": "meta", "schema": CENSUS_SCHEMA, "block": found["blocks"][0], "calibration": found["calibration"], **counts}
    files["census-key.ndjson"] = write_new(key_out / "census-key.ndjson", [meta] + placed)
    return {"schema": SCHEMA, "command": "census", "block": meta["block"], "calibration": meta["calibration"], "pool": len(pool), "agreed_negatives": len(agreed_negatives(pool, labels)), **counts, "files": files, "exit": probe.EXIT_OK}


# ---- R-1 on the panel, amendment 2026-12-16 ------------------------------------------------------


def read_census(paths: list[tuple[str, str]], failed: list[str], found: dict, first: list[str]) -> dict[str, tuple[str, str]]:
    """Each draw's census key must be the census its labels give. A chunk named in `failed` failed
    the format check twice: its groups carry no label and count as flagged."""
    expected: dict[str, list[str]] = {}
    for block in found["blocks"]:
        block_pool = [g for g in found["pool"] if (EXTENSION in found["groups"][g]["roles"]) == ("extension" in parts(block))]
        expected[block] = census_groups(block_pool, found["groups"], found["labels"], set(first))
    keys: dict[str, tuple[dict[str, int], str]] = {}
    for key_path, labels_path in paths:
        if not os.path.exists(key_path):
            raise probe.Refused("input_absent", f"{key_path} does not exist", probe.EXIT_ABSENT)
        with open(key_path, encoding="utf-8") as handle:
            lines = [record(line, key_path) for line in handle]
        if not lines or lines[0].get("schema") != CENSUS_SCHEMA:
            raise probe.Refused("input_schema_mismatch", f"{key_path} is not a census key")
        block = lines[0].get("block")
        chunks = {line.get("group_id"): line.get("chunk") for line in lines[1:]}
        if block in keys or block not in expected or sorted(chunks) != sorted(expected[block]):
            raise probe.Refused("census_mismatch", f"{key_path} is not the census of block {block} the draws' labels give")
        keys[block] = (chunks, labels_path)
    if set(keys) != set(expected):
        raise probe.Refused("census_missing", f"no census key for {sorted(set(expected) - set(keys))}")
    failing: dict[str, set[int]] = collections.defaultdict(set)
    for one in failed:
        block, _, number = one.rpartition(":")
        if block not in keys or not number.isdigit() or int(number) not in set(keys[block][0].values()):
            raise probe.Refused("census_mismatch", f"--census-failed {one!r} names no chunk of a census key")
        failing[block].add(int(number))
    reviewer: dict[str, tuple[str, str]] = {}
    for block, (chunks, labels_path) in keys.items():
        lost = {g for g, number in chunks.items() if number in failing[block]}
        reviewer.update({g: ("failed", "census_failed") for g in lost})
        reviewer.update({g: (label, "census") for g, label in read_labels(labels_path, set(chunks) - lost).items()})
    return reviewer


def readings_of(pool: list[str], groups: dict[str, dict], labels: dict[str, tuple[str, ...]], reviewer: dict[str, tuple[str, str]]) -> dict[str, dict[str, bool]]:
    """(i) both series `category`; (ii) either; (iii) (ii) or a reviewer flag, `category`, `unsure`
    or a twice-failed chunk, on an outside group, agreed negative or not. Inside E1: reported only."""
    found = {}
    for g in pool:
        both, either = all(map(is_positive, labels[g])), any(map(is_positive, labels[g]))
        flag = reviewer.get(g, (None, None))[0] in REVIEWER_FLAGS and groups[g]["stratum"] in OUTSIDE
        found[g] = {"both": both, "either": either, "flagged": either or flag}
    return found


def cells_of(pool: list[str], groups: dict[str, dict], positive: dict[str, bool]) -> dict[str, tuple[int, int]]:
    """Per stratum (k, n) over the seeded draws; G2 not E1 over every such group, as R-1g's own stratum."""
    cells = {}
    for stratum in R1_STRATA:
        if stratum == G2_NOT_E1_STRATUM:
            members = [g for g in pool if G2_NOT_E1 in groups[g]["roles"]]
        else:
            members = [g for g in pool if groups[g]["stratum"] == stratum and set(groups[g]["roles"]) & set(RATE_ROLES)]
        cells[stratum] = (sum(1 for g in members if positive[g]), len(members))
    return cells


def sizes_of(metas: list[dict], reading: str) -> dict[str, int]:
    """R-1's stratum sizes summed over the draws (amendment (3) of 2026-12-09, decision 6)."""
    sizes = collections.Counter()
    for meta in metas:
        strata = meta.get("strata")
        if not isinstance(strata, dict) or not isinstance(strata.get(reading), dict):
            raise probe.Refused("input_schema_mismatch", "a draw key's meta line holds no R-1 stratum sizes")
        sizes.update({s: strata[reading].get(s, 0) for s in R1_STRATA})
    return dict(sizes)


def interval(values: list[float]) -> dict:
    """2.5 and 97.5 percentiles as nearest ranks, and the median."""
    ordered = sorted(values)
    rank = lambda q: ordered[math.ceil(q * len(ordered)) - 1]
    return {"low": rank(fractions.Fraction(1, 40)), "median": statistics.median(ordered), "high": rank(fractions.Fraction(39, 40))}


def estimate(cells: dict[str, tuple[int, int]], sizes: dict[str, int], draws: int = R1_DRAWS) -> dict:
    """Jeffreys Beta(k + 0.5, n − k + 0.5) per stratum × its size; R-1 = E1's share of all category
    groups, R-1g = G2's, F-1 = E1's weighted inside rate."""
    for stratum, (_, n) in cells.items():
        if sizes.get(stratum, 0) and not n:
            raise probe.Refused("stratum_unlabelled", f"{stratum} holds {sizes[stratum]} groups and no labelled one")
    inside_size = sum(sizes.get(s, 0) for s in INSIDE)
    if not inside_size:
        raise probe.Refused("strata_empty", "no E1 group in the stratum sizes")
    rng = random.Random(R1_SEED)
    found: dict[str, list[float]] = {"r1": [], "r1g": [], "f1": []}
    for _ in range(draws):
        weight = {s: sizes.get(s, 0) * rng.betavariate(k + 0.5, n - k + 0.5) for s, (k, n) in cells.items()}
        total = sum(weight[s] for s in (*INSIDE, *OUTSIDE))
        inside = sum(weight[s] for s in INSIDE)
        found["r1"].append(inside / total)
        found["r1g"].append((weight["E1 and G2"] + weight[G2_NOT_E1_STRATUM]) / total)
        found["f1"].append(inside / inside_size)
    return {name: interval(values) for name, values in found.items()} | {"draws": draws, "seed": R1_SEED}


def decide(by_reading: dict[str, dict], last: bool, b2: bool = False) -> dict:
    """Pass: R-1's lower bound ≥ 0.50 in (i), (ii) and (iii). Kill: its upper bound < 0.50 in (i) or
    (ii); (iii) never kills. G2 is killed only when its upper bound < 0.50 in (i) and (ii); G2 not
    killed: R-1 is `cannot_discriminate`. F-1 kills on an upper bound < 0.06 in (i) or (ii). In between
    after the test block alone goes to B2, which stands where the closed extension stood; after the last
    block (the joined 14-day read, or B2) to the owner's choice. B2's `cannot_discriminate` goes to the
    owner's choice as its in between does (answer 85.5); the test block's goes nowhere."""
    r1 = {r: by_reading[r]["r1"] for r in READINGS}
    if any(r1[r]["high"] < R1_BAR for r in KILL_READINGS):
        r1_verdict = "kill"
    elif all(r1[r]["low"] >= R1_BAR for r in READINGS):
        r1_verdict = "pass"
    else:
        r1_verdict = "in_between"
    g2_killed = all(by_reading[r]["r1g"]["high"] < R1_BAR for r in KILL_READINGS)
    verdict = r1_verdict if g2_killed else "cannot_discriminate"
    following = {"pass": "r1_marker", "in_between": "owner_chooses" if last else B2, "cannot_discriminate": "owner_chooses" if b2 else None}.get(verdict)
    f1_killed = any(by_reading[r]["f1"]["high"] < F1_KILL for r in KILL_READINGS)
    return {"r1": r1_verdict, "g2_killed": g2_killed, "verdict": verdict, "next": following, "f1": "kill" if f1_killed else "report"}


def read_panel(found: dict, positive_by_reading: dict[str, dict[str, bool]]) -> dict:
    by_reading = {}
    sizes = sizes_of(found["metas"], "r1_main")
    for reading, positive in positive_by_reading.items():
        cells = cells_of(found["pool"], found["groups"], positive)
        by_reading[reading] = {"cells": cells, **estimate(cells, sizes)}
    return by_reading


def owner_report(plan_paths: list[str], owner_paths: list[str], found: dict, readings: dict[str, dict[str, bool]]) -> dict:
    """Report only: the owner's labels of the closed queue against each series, and R-1 with the
    owner's binary label in place of the panel's on the groups the owner labelled."""
    plan, owner, replaced = read_owner(plan_paths, owner_paths, found["pool"])
    series = {}
    for n, name in enumerate(LABELLERS):
        pairs = [(found["labels"][g][n], owner[g]) for g in sorted(owner)]
        series[name] = {"agreement": wilson(sum(1 for agent, mine in pairs if is_positive(agent) == is_positive(mine)), len(pairs)), **agent_check(pairs)}
    replacing = {r: {g: is_positive(owner[g]) if g in owner else one[r] for g, one in readings.items()} for r in READINGS}
    by_reading = read_panel(found, replacing)
    return {
        "selection": OWNER_SELECTION,
        "labelled": len(owner),
        "replaced": replaced,
        "series": series,
        "rates": owner_rates(plan, owner),
        "owner_replaces": {r: {"cells": one["cells"], "r1": one["r1"]} for r, one in by_reading.items()},
        "owner_replaces_decision": {k: v for k, v in decide(by_reading, False).items() if k != "next"},
    }


def read_more(more: tuple[str, str, list[str]], found: dict, b2_key_path: str) -> dict:
    """Answer 86's further groups, beside the B2 draw whose key their draw left out; Trial C only."""
    if found["blocks"] != [B2]:
        raise probe.Refused("more_without_b2", f"the further groups are read beside B2's draw alone, not beside {found['blocks']}")
    meta, groups, _, labels = read_draw(*more, blocks=(B2_MORE,))
    b2_sha256 = hashlib.sha256(pathlib.Path(b2_key_path).read_bytes()).hexdigest()
    if (meta.get("b2_key") or {}).get("sha256") != b2_sha256 or meta.get("calibration") != found["calibration"]:
        raise probe.Refused("more_mismatch", f"{more[0]} was not drawn beside the B2 key {b2_key_path} (sha256 {b2_sha256})")
    if set(groups) & set(found["groups"]):
        raise probe.Refused("groups_overlap", "a group is in B2's draw and in the further groups")
    return {"groups": groups, "labels": labels}


def trial_c_groups(found: dict, readings: dict[str, dict[str, bool]], more: dict | None) -> dict:
    """Trial C's groups (amendment 2026-12-17, row 18, and answer 86): reading (i) of the pool, and
    the top-up and further groups both series label `category`. Its events are F-5's count, not this."""
    both = lambda given: all(map(is_positive, given))
    counts = {
        "reading_i": sum(1 for one in readings.values() if one["both"]),
        "top_up_both": sum(1 for g, line in found["groups"].items() if TOP_UP in line["roles"] and both(found["labels"][g])),
        "b2_more_drawn": None if more is None else len(more["groups"]),
        "b2_more_both": None if more is None else sum(1 for g in more["groups"] if both(more["labels"][g])),
    }
    return counts | {"groups": counts["reading_i"] + counts["top_up_both"] + (counts["b2_more_both"] or 0)}


def run_panel(draws: list[tuple[str, str, list[str]]], audit3: tuple[str, str] | None, census: list[tuple[str, str]], failed: list[str], owner_plans: list[str], owner_labels: list[str], out: pathlib.Path, more: tuple[str, str, list[str]] | None = None) -> dict:
    """R-1, R-1g and F-1 on the panel, read three ways, and the panel file Trial C and F-5 read."""
    if owner_labels and not owner_plans:
        raise probe.Refused("owner_plan_missing", "owner labels are read only against their owner plan")
    found = read_draws(draws)
    further = read_more(more, found, draws[0][0]) if more else None
    pool, groups, labels = found["pool"], found["groups"], found["labels"]
    first = first_reviewed(found, audit3[0] if audit3 else None)
    reviewer = {g: (label, "audit3") for g, label in (read_labels(audit3[1], set(first)) if first else {}).items()}
    reviewer.update(read_census(census, failed, found, first))
    readings = readings_of(pool, groups, labels, reviewer)
    if (out / "panel.ndjson").exists():
        raise probe.Refused("output_exists", f"{out} already holds a panel file")
    by_reading = read_panel(found, {r: {g: one[r] for g, one in readings.items()} for r in READINGS})
    sensitivity_sizes = sizes_of(found["metas"], "r1_sensitivity")
    sensitivity = {r: estimate(by_reading[r]["cells"], sensitivity_sizes)["r1"] for r in READINGS}
    decision = decide(by_reading, len(found["blocks"]) > 1 or B2 in found["blocks"], b2=B2 in found["blocks"])
    name = PANEL_NAME_B2 if B2 in found["blocks"] else PANEL_NAME
    flags = {where: sum(1 for g, (label, _) in reviewer.items() if label in REVIEWER_FLAGS and (groups[g]["stratum"] in OUTSIDE) == (where == "outside")) for where in ("outside", "inside")}
    unsure = {name: dict(sorted(collections.Counter(groups[g]["stratum"] for g in pool if labels[g][n] == "unsure").items())) for n, name in enumerate(LABELLERS)}
    owner = owner_report(owner_plans, owner_labels, found, readings) if owner_plans else None
    meta = {"type": "meta", "schema": PANEL_SCHEMA, "name": name, "blocks": found["blocks"], "calibration": found["calibration"], "verdict": decision["verdict"]}
    lines = [meta]
    for g in sorted(groups):
        line = {"group_id": g, "stratum": groups[g]["stratum"], "roles": groups[g]["roles"], "agents": list(labels[g]), "pool": g in readings, "reviewer": reviewer.get(g, (None, None))[0], "reviewer_source": reviewer.get(g, (None, None))[1]}
        line |= readings.get(g) or {"both": all(map(is_positive, labels[g])), "either": None, "flagged": None}
        lines.append(line)
    for g, line in sorted((further or {"groups": {}})["groups"].items()):
        given = further["labels"][g]
        lines.append({"group_id": g, "stratum": line["stratum"], "roles": line["roles"], "agents": list(given), "pool": False, "reviewer": None, "reviewer_source": None, "both": all(map(is_positive, given)), "either": None, "flagged": None})
    out.mkdir(parents=True, exist_ok=True)
    files = {"panel.ndjson": write_new(out / "panel.ndjson", lines)}
    return {
        "schema": SCHEMA,
        "command": "panel",
        "name": name,
        "block": "+".join(found["blocks"]),
        "calibration": found["calibration"],
        "pool": len(pool),
        "sizes": {"r1_main": sizes_of(found["metas"], "r1_main"), "r1_sensitivity": sensitivity_sizes},
        "reviewer": {"first_reviewed": len(first), "census": sum(1 for _, source in reviewer.values() if source != "audit3"), "census_failed": sum(1 for _, source in reviewer.values() if source == "census_failed"), "flags_outside": flags["outside"], "flags_inside_reported_only": flags["inside"]},
        "unsure": unsure,
        "readings": {r: {"cells": {s: list(c) for s, c in one["cells"].items()}, **{m: one[m] for m in ("r1", "r1g", "f1")}} for r, one in by_reading.items()},
        "r1_sensitivity": sensitivity,
        "estimator": {"draws": by_reading["both"]["draws"], "seed": R1_SEED},
        "decision": decision,
        "trial_c": trial_c_groups(found, readings, further),
        "owner": owner,
        "files": files,
        "exit": probe.EXIT_OK,
    }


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
        if "excluded_earlier_story" in result:
            out.append(f"left out, holding a story observed before the block: {result['excluded_earlier_story']}\n")
        if "excluded_b2" in result:
            out.append(f"left out, drawn for B2: {result['excluded_b2']}\n")
    elif result["command"] == "audit3":
        out.append(f"pool {result['pool']}; agreed negatives {result['agreed_negatives']}; audit sample {result['sample']}\n")
    elif result["command"] == "queue":
        rows = [[k, v] for k, v in result["queue"].items()] + [["spot", result["spot"]], ["spot missing", result["spot_missing"]], ["sittings", result["sittings"]], ["weeks", result["weeks"]]]
        out.append(probe.table(f"owner plan over a pool of {result['pool']}", ["item", "groups"], rows))
    elif result["command"] == "census":
        out.append(f"pool {result['pool']}; agreed negatives {result['agreed_negatives']}, outside {result['outside_agreed_negatives']}; outside, series differ with no category {result['outside_differ_no_category']}; read in the first sample {result['first_reviewed']}; census {result['census']} in {result['chunks']} chunks\n")
    else:
        out.append(f"{result['name']}\n")
        decision = result["decision"]
        out.append(f"R-1: {decision['r1']}; G2 killed: {decision['g2_killed']}; verdict: {decision['verdict']}; next: {decision['next']}; F-1: {decision['f1']}\n")
        rows = [[r, m, f"{one[m]['low']:.3f}", f"{one[m]['median']:.3f}", f"{one[m]['high']:.3f}"] for r, one in result["readings"].items() for m in ("r1", "r1g", "f1")]
        out.append(probe.table(f"readings (Jeffreys, {result['estimator']['draws']} draws, seed {result['estimator']['seed']}; (iii) never kills)", ["reading", "measure", "2.5%", "median", "97.5%"], rows))
        rows = [[r, s, f"{k} / {n}"] for r, one in result["readings"].items() for s, (k, n) in one["cells"].items()]
        out.append(probe.table("cells: category / labelled", ["reading", "stratum", "k / n"], rows))
        out.append(probe.table("reviewer", ["item", "groups"], [[k, v] for k, v in result["reviewer"].items()]))
        out.append(probe.table("Trial C's groups (its events are F-5's count)", ["item", "groups"], [[k, "-" if v is None else v] for k, v in result["trial_c"].items()]))
        if result["owner"]:
            owner = result["owner"]
            rows = [[name, "-" if one["agreement"] is None else f"{one['agreement']['k']} / {one['agreement']['n']}", "-" if one["kappa"] is None else f"{one['kappa']:.3f}"] for name, one in owner["series"].items()]
            out.append(probe.table(f"owner, report only ({owner['selection']}): {owner['labelled']} labelled", ["series", "agree", "κ"], rows))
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
    drawing.add_argument("--b2-key", help="for --block b2-more only: B2's key.ndjson, whose groups are left out")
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
    censusing = commands.add_parser("census", help="the reviewer's census chunks and prompts: every outside group neither series calls category, not yet reviewed")
    censusing.add_argument("key", help="key.ndjson of one draw: the test draw, the extension (merged week-2) draw, or the b2 draw")
    censusing.add_argument("batch", help="a batch file of the same draw, for the texts")
    censusing.add_argument("labels", nargs=2, help="per labeller series, TSV of group_id then category|not_category|unsure")
    censusing.add_argument("--audit3", metavar="AUDIT3_KEY", help="audit3-key.ndjson of the test or b2 draw: those groups keep their labels")
    censusing.add_argument("--template", required=True, help="the reviewer text registered for the block: instruction-agent-3-v6b.template.txt, for b2 instruction-agent-3-v7b.template.txt")
    censusing.add_argument("--out", required=True, help="the folder for chunk-NN.txt and chunk-NN.ids")
    censusing.add_argument("--prompts-out", required=True, help="the folder for chunk-NN.prompt.txt")
    censusing.add_argument("--key-out", required=True, help="a folder for census-key.ndjson, apart from --out, --prompts-out and the batch's folder")
    paneling = commands.add_parser("panel", help="R-1, R-1g and F-1 on the panel of both series and the reviewer, read three ways")
    paneling.add_argument("key", help="key.ndjson of the test draw, or of the b2 draw, read alone")
    paneling.add_argument("batch", help="a batch file of the same draw")
    paneling.add_argument("labels", nargs=2, help="per labeller series, TSV of group_id then a label")
    paneling.add_argument("--extension", nargs=4, metavar=("KEY", "BATCH", "LABELS_1", "LABELS_2"), help="the extension draw, joined for the 14-day read")
    paneling.add_argument("--more", nargs=4, metavar=("KEY", "BATCH", "LABELS_1", "LABELS_2"), help="the b2-more draw beside the b2 draw: Trial C's groups only, never R-1")
    paneling.add_argument("--audit3", nargs=2, metavar=("AUDIT3_KEY", "LABELS_3"), help="the reviewer's first sample and its labels")
    paneling.add_argument("--census", nargs=2, action="append", default=[], required=True, metavar=("CENSUS_KEY", "LABELS"), help="per draw, census-key.ndjson and the joined labels of its passing chunks")
    paneling.add_argument("--census-failed", action="append", default=[], metavar="BLOCK:N", help="a census chunk that failed the format check twice")
    paneling.add_argument("--owner-plan", nargs="*", default=[], help="owner-key.ndjson of the closed queue, report only")
    paneling.add_argument("--owner", nargs="*", default=[], help="the owner's label files, report only; a later file's label replaces an earlier one")
    paneling.add_argument("--out", required=True, help="a folder for panel.ndjson")
    for sub in (drawing, auditing, queueing, censusing, paneling):
        sub.add_argument("--format", choices=("human", "json"), default="human")
        sub.add_argument("--json", action="store_const", const="json", dest="format")
    args = parser.parse_args(argv)
    try:
        if args.command == "draw":
            result = run_draw(args.window, args.block, pathlib.Path(args.out), pathlib.Path(args.key_out), args.calibration, dt.datetime.now(dt.timezone.utc), args.b2_key)
        elif args.command == "census":
            result = run_census((args.key, args.batch, args.labels), args.audit3, args.template, pathlib.Path(args.out), pathlib.Path(args.prompts_out), pathlib.Path(args.key_out))
        elif args.command == "panel":
            draws = [(args.key, args.batch, args.labels)] + ([(args.extension[0], args.extension[1], args.extension[2:])] if args.extension else [])
            more = (args.more[0], args.more[1], args.more[2:]) if args.more else None
            result = run_panel(draws, tuple(args.audit3) if args.audit3 else None, [tuple(one) for one in args.census], args.census_failed, args.owner_plan, args.owner, pathlib.Path(args.out), more)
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
