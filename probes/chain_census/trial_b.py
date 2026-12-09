"""Trial B of the linking trials: the draw of the groups agents and the owner label, 0 USD, no model.

The rules are docs/design/architecture.md section 3.5, "Linking trials A-D", Trial B, with its
amendments of 2026-12-09; what they left open is under "Trial B: implementation details". Groups,
first sightings and strata are Trial A's. `draw` writes one batch per labeller (group id and text
only) and, into a folder of its own, a private key for the adjudicator; `owner` reads that key and
both agents' labels and writes the owner's list and its key the same way. Stdlib only, offline; the
clock is read only to refuse a window.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import hashlib
import json
import os
import pathlib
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
# The owner check (registered 2026-12-08).
OWNER_INSIDE_SEED, OWNER_INSIDE, OWNER_INSIDE_POSITIVES = "link-owner/2:", 15, 5
OWNER_AUDIT_SEED, OWNER_AUDIT = "link-owner-out/2:", 30
OWNER_AUDIT_ROLES = (REGISTERED, G2_NOT_E1)
OWNER_POOL_ROLES = (REGISTERED, G2_NOT_E1, EXTENSION)
# Amendment (3) of 2026-12-09, owner: a list holding no test draw audits its own draw.
OWNER_LATER_AUDIT_ROLES = (EXTENSION,)
OWNER_BLOCKS = ("test", "extension")
# Added at implementation: `link-owner/2` order put the inside set at the head of the list.
OWNER_LIST_SEED = "link-owner-list/1:"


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


def refuse_list_beside_inputs(draws: list[tuple[str, str, list[str]]], out: pathlib.Path, key_out: pathlib.Path) -> None:
    """The owner is given the list folder: no draw key, batch or agent label file may be in it or
    hold it. The labellers are given the batch folder: the list's key must not be in it or hold it."""
    refuse_key_beside(out, key_out)
    for key_path, batch_path, label_paths in draws:
        for path in (key_path, batch_path, *label_paths):
            if nested(out, pathlib.Path(path).parent):
                raise probe.Refused("list_beside_inputs", f"the owner's list folder {out} and the folder of {path} must not contain one another")
        if nested(key_out, pathlib.Path(batch_path).parent):
            raise probe.Refused("key_beside_batches", f"the owner list's key folder {key_out} and the batch folder of {batch_path} must not contain one another")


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


# ---- the owner check -------------------------------------------------------------------------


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


def read_labels(path: str, wanted: set[str]) -> dict[str, str]:
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    labels: dict[str, str] = {}
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) != 2 or fields[1] not in LABELS or fields[0] in labels:
                raise probe.Refused("input_unparseable", f"a label line is not one group_id, then {'|'.join(LABELS)}")
            labels[fields[0]] = fields[1]
    if set(labels) != wanted:
        raise probe.Refused("labels_mismatch", f"{path}: {len(labels)} labels for {len(wanted)} drawn groups, not the same set")
    return labels


def owner_sets(groups: dict[str, dict], positive: set[str], audit_roles: tuple[str, ...] = OWNER_AUDIT_ROLES) -> dict[str, list[str]]:
    """inside: 15 registered E1 groups by `link-owner/2`, the last non-positives replaced by the
    next positives until 5; flagged: every positive of R-1's draw and the extension; audit: 30
    outside non-positives of `audit_roles` by `link-owner-out/2`."""

    def has(group_id: str, roles: tuple[str, ...]) -> bool:
        return bool(set(groups[group_id]["roles"]) & set(roles))

    inside_pool = sorted((g for g in groups if has(g, (REGISTERED,)) and groups[g]["stratum"] in INSIDE), key=lambda g: digest(OWNER_INSIDE_SEED, g))
    chosen = inside_pool[:OWNER_INSIDE]
    missing = OWNER_INSIDE_POSITIVES - sum(1 for g in chosen if g in positive)
    if missing > 0:
        further = [g for g in inside_pool[OWNER_INSIDE:] if g in positive][:missing]
        others = [g for g in chosen if g not in positive]
        dropped = set(others[len(others) - len(further) :])
        chosen = [g for g in chosen if g not in dropped] + further
    audit_pool = sorted((g for g in groups if has(g, audit_roles) and groups[g]["stratum"] in OUTSIDE and g not in positive), key=lambda g: digest(OWNER_AUDIT_SEED, g))
    flagged = sorted(g for g in groups if has(g, OWNER_POOL_ROLES) and g in positive)
    return {"inside": chosen, "flagged": flagged, "audit": audit_pool[:OWNER_AUDIT]}


def read_draw(key_path: str, batch_path: str, label_paths: list[str]) -> tuple[dict, dict[str, dict], dict[str, str], set[str]]:
    """One draw's key, texts and positives: a group either agent labels `category`."""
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
    positive = {g for g in groups if any(one[g] == POSITIVE for one in labels)}
    return meta, groups, texts, positive


def run_owner(draws: list[tuple[str, str, list[str]]], out: pathlib.Path, key_out: pathlib.Path) -> dict:
    """One owner list over the test block's draw and, when given, the extension's; a later list
    over the extension alone audits the extension's own non-positives."""
    refuse_list_beside_inputs(draws, out, key_out)
    read = [read_draw(*one) for one in draws]
    blocks = [meta["block"] for meta, *_ in read]
    joined = len(read) == 2 and blocks[0] == "test" and "extension" in parts(blocks[1])
    if len(read) > 1 and (not joined or len({meta["calibration"] for meta, *_ in read}) > 1):
        raise probe.Refused("blocks_mismatch", f"the owner list joins a test draw and an extension draw of one kind, not {blocks}")
    groups: dict[str, dict] = {}
    texts: dict[str, str] = {}
    positive: set[str] = set()
    for _, more, more_texts, more_positive in read:
        if set(more) & set(groups):
            raise probe.Refused("groups_overlap", "a group is in both draws")
        groups.update(more)
        texts.update(more_texts)
        positive |= more_positive
    sets = owner_sets(groups, positive, OWNER_AUDIT_ROLES if "test" in blocks else OWNER_LATER_AUDIT_ROLES)
    members: dict[str, list[str]] = collections.defaultdict(list)
    for name, chosen in sets.items():
        for group_id in chosen:
            members[group_id].append(name)
    order = sorted(members, key=lambda g: digest(OWNER_LIST_SEED, g))
    names = ("owner-batch.ndjson", "owner-key.ndjson")
    if (out / names[0]).exists() or (key_out / names[1]).exists():
        raise probe.Refused("output_exists", f"{out} or {key_out} already holds an owner list")
    out.mkdir(parents=True, exist_ok=True)
    key_out.mkdir(parents=True, exist_ok=True)
    files = {
        names[0]: write_new(out / names[0], [{"group_id": g, "text": texts[g]} for g in order]),
        names[1]: write_new(key_out / names[1], [{"group_id": g, "sets": members[g]} for g in order]),
    }
    return {
        "schema": SCHEMA,
        "block": "+".join(blocks),
        "calibration": read[0][0]["calibration"],
        "sets": {name: len(chosen) for name, chosen in sets.items()},
        "inside_positives": sum(1 for g in sets["inside"] if g in positive),
        "groups": len(order),
        "files": files,
        "exit": probe.EXIT_OK,
    }


# ---- the command line ------------------------------------------------------------------------


def render_human(result: dict) -> str:
    out = [f"{result['schema']} block {result['block']}{' (calibration)' if result['calibration'] else ''}\n"]
    if "drawn" in result:
        out.append(f"window {result['window']['from']} .. {result['window']['to']}; first sighted {result['first_sighted'][0]} .. {result['first_sighted'][1]}\n")
        main, sensitivity = result["strata"]["r1_main"], result["strata"]["r1_sensitivity"]
        rows = [[k, main.get(k, 0), sensitivity.get(k, 0)] for k in sorted(set(main) | set(sensitivity))]
        out.append(probe.table("strata (first sighting, block)", ["stratum", "R-1 main: block grouped alone", "sensitivity: the draw's grouping"], rows))
        rows = [[role, stratum, n] for role, cells in result["drawn"].items() for stratum, n in cells.items()]
        out.append(probe.table(f"drawn: {result['groups']} groups", ["role", "stratum", "groups"], rows))
        out.append(f"shortfall: {result['shortfall'] or 'none'}\n")
    else:
        out.append(probe.table(f"owner list: {result['groups']} groups", ["set", "groups"], [[k, v] for k, v in result["sets"].items()]))
        out.append(f"inside positives: {result['inside_positives']}\n")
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
    owning = commands.add_parser("owner", help="the owner's list from a key and both agents' labels")
    owning.add_argument("key", help="key.ndjson of a draw")
    owning.add_argument("batch", help="a batch file of the same draw, for the texts")
    owning.add_argument("labels", nargs=2, help="per agent, TSV of group_id then category|not_category|unsure")
    owning.add_argument("--extension", nargs=4, metavar=("KEY", "BATCH", "LABELS_1", "LABELS_2"), help="the extension draw's key, batch and labels, joined into the same list")
    owning.add_argument("--out", required=True, help="a folder for the owner's list, apart from every input file's folder")
    owning.add_argument("--key-out", required=True, help="a folder for the owner list's key, apart from --out and from the batch's folder")
    for sub in (drawing, owning):
        sub.add_argument("--format", choices=("human", "json"), default="human")
        sub.add_argument("--json", action="store_const", const="json", dest="format")
    args = parser.parse_args(argv)
    try:
        if args.command == "draw":
            result = run_draw(args.window, args.block, pathlib.Path(args.out), pathlib.Path(args.key_out), args.calibration, dt.datetime.now(dt.timezone.utc))
        else:
            draws = [(args.key, args.batch, args.labels)]
            if args.extension:
                draws.append((args.extension[0], args.extension[1], args.extension[2:]))
            result = run_owner(draws, pathlib.Path(args.out), pathlib.Path(args.key_out))
    except probe.Refused as why:
        error = {"code": why.code, "message": str(why), "retryable": False, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n" if args.format == "json" else render_human(result))
    return result["exit"]


if __name__ == "__main__":
    raise SystemExit(main())
