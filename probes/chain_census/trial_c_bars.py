"""Trial C's bars L1-L11, read offline at 0 USD from a run's result, its store, the pair labels and
F-5's event map (architecture section 3.5, "Trial C: one paid run"; `trial_c.py bars`).

A bar whose input is absent, or whose pairs are not all labelled, is "not readable" with the reason;
nothing absent reads as a pass. Constructions fixed here, before any label exists: architecture
section 3.5, "Trial C, implementation details", row "bars".
"""

from __future__ import annotations

import argparse
import collections
import json
import math
import pathlib
import sqlite3
import sys

import probe
import trial_b
import trial_c
import trial_c_store as store_mod

SCHEMA = "chain_census.trial_c.bars/1"
PAIR_LABELS_SCHEMA = "chain_census.trial_c.pair_labels/1"
PAIR_RULES = "PAIR-LABELS-v5"
PAIR_RULES_SHA256 = "25bc5028733c6a4c056e4b656b0e4b7c6a5acfe855bae3266fafe6a538ea1989"
PAIR_LABELS = ("yes", "no", "unsure")
F5_HEADER = "# same-event/1; tools used: Read of the batch file only; no web, fetch or search tool"
NOT_READABLE = "not readable"
AT_K = 5
DRAFTS_READ = ("ok", "names_a_company", "schema_violation", "unparseable", "refused")
DRAFTS_PARSED = ("ok", "names_a_company")
ANSWERED = ("linked", "not_linked", "bad_passage")
# The registered table, "pass (written now)" and "if missed", verbatim.
TABLE = {
    "L1": ("≥ 95%; ≤ 5%", "prompt rejected"),
    "L2": ("≥ 75%; ≥ 80%; ≤ 1.0", "prompt rejected"),
    "L3": ("≥ 60%; ≤ 15%", "stop stage 2"),
    "L4": ("≥ 25% AND ≥ `story_text` + 10 pp", "drop stage 2; owner decides"),
    "L4o": ("report", "—"),
    "L5a": ("≤ 5%", "kill"),
    "L5b": ("≤ 20%", "owner decides"),
    "L5c": ("≥ 70%; ≥ 60%", "stop"),
    "L5e": ("stage 4 ≥ rank rule + 10 pp", "stage 4 dropped"),
    "L6": ("≤ 3%", "stop"),
    "L7": ("Wilson lower > 20% (n = 20: ≥ 8)", "under 20% point: kill"),
    "L8": ("report; at ≥ 80% the owner decides", "—"),
    "L9": ("≤ 200", "stop; cost table redone"),
    "L10": ("as A-5", "void"),
    "L11": ("wrong ≤ 10% of joins; missed reported", "cache off"),
}
# Chain v2 (the rank rule, no stage 4): L5c's precision line (answer 93.1), its pooled recall reported only (93.3);
# L7 by the registration's general rule (operator S under answer 92). L5a and L5b: the arms' top-1 pairs labelled
# (operator Q); the rank rule cannot decline a link, so no `linked` share exists and the `yes` share is reported only.
RANK_TABLE = {
    "L5a": ("report: random controls' top-1 pairs labelled `yes`", "—"),
    "L5b": ("report: near negatives' top-1 pairs labelled `yes`", "—"),
    "L5c": ("≥ 40%; pooled recall reported", "stop"),
    "L7": ("Wilson lower > 20%", "Wilson upper < 20%: kill"),
}
L5C_PRECISION_RANK = 0.40
NO_STAGE_4 = "no stage 4"
L4_FLOOR, L4_MARGIN = 0.25, 0.10
L5A_MAX, L5B_MAX = 0.05, 0.20
L5C_PRECISION, L5C_RECALL = 0.70, 0.60
L5E_MARGIN = 0.10
L7_LINE = 0.20
L11_WRONG_MAX = 0.10
L1_PARSED, L1_NAMES = 0.95, 0.05
L2_NONE, L2_SOME, L2_LINKS = 0.75, 0.80, 1.0


def unreadable(reason: str) -> dict:
    return {"status": NOT_READABLE, "reason": reason}


def share(k: int, n: int) -> float | None:
    return k / n if n else None


def interval_status(found: dict, line: float) -> str:
    """Per-event rule of the registration: pass on the Wilson lower bound at or above the line, missed
    on the upper bound below it, between otherwise."""
    return "pass" if found["low"] >= line else "missed" if found["high"] < line else "between"


def per_event(votes: dict[str, float]) -> dict | None:
    """One vote per event, each a share in [0, 1]; the Wilson interval of their mean at n = events."""
    return trial_b.wilson(sum(votes.values()), len(votes)) if votes else None


def sign_test(wins: int, losses: int) -> float | None:
    """One-sided exact binomial p of at least `wins` of `wins + losses` at one half; ties dropped."""
    n = wins + losses
    if not n:
        return None
    return sum(math.comb(n, k) for k in range(wins, n + 1)) / 2**n


# ---- inputs ------------------------------------------------------------------------------------


def read_result(path: str) -> dict:
    try:
        result = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    except FileNotFoundError as why:
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT) from why
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(result, dict) or result.get("schema") != trial_c.SCHEMA or not isinstance(result.get("groups"), list):
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {trial_c.SCHEMA} result")
    return result


def read_pair_labels(path: str) -> dict[tuple[str, str], str]:
    """A meta line naming PAIR-LABELS-v5 by sha256, then one `group_id`, `cik` and `label` a line."""
    lines = trial_c.read_ndjson(path)
    meta = lines[0] if lines else {}
    if (meta.get("schema"), meta.get("rules"), meta.get("rules_sha256")) != (PAIR_LABELS_SCHEMA, PAIR_RULES, PAIR_RULES_SHA256):
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {PAIR_LABELS_SCHEMA} file under {PAIR_RULES}")
    labels = {}
    for line in lines[1:]:
        pair = (line.get("group_id"), line.get("cik"))
        if not all(isinstance(x, str) for x in pair) or line.get("label") not in PAIR_LABELS:
            raise probe.Refused("input_unparseable", f"{path}: a line lacks a string group_id and cik or a label of {PAIR_LABELS}")
        if pair in labels:
            raise probe.Refused("input_unparseable", f"{path}: {pair[0]} {pair[1]} is labelled twice")
        labels[pair] = line["label"]
    return labels


def read_events(ids_path: str, output_path: str, groups: list[str]) -> dict[str, str]:
    """count_f5_events.py's rule: F-5's marked pairs with both ends among `groups` join them; a group
    with no edge, or outside F-5's input, is an event of its own. The event is its smallest group id."""
    for path in (ids_path, output_path):
        if not pathlib.Path(path).is_file():
            raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    ids = pathlib.Path(ids_path).read_text(encoding="utf-8").split()
    lines = pathlib.Path(output_path).read_text(encoding="utf-8").rstrip("\n").split("\n")
    if lines[0] != F5_HEADER or len(lines) != len(ids) + 2 or lines[-1] != f"# end: {len(ids)} lines":
        raise probe.Refused("input_unparseable", f"{output_path} is not F-5's output over {ids_path}")
    parent = {g: g for g in groups}

    def root(g: str) -> str:
        while parent[g] != g:
            g = parent[g]
        return g

    for n, line in enumerate(lines[1:-1], 1):
        fields = line.split("\t")
        if len(fields) != 4 or fields[0] != str(n) or fields[1] != ids[n - 1]:
            raise probe.Refused("input_unparseable", f"{output_path}: line {n} names another group than {ids_path}")
        marked = [] if fields[2] == "-" else fields[2].split(",")
        if any(not k.isdigit() or not 1 <= int(k) < n for k in marked):
            raise probe.Refused("input_unparseable", f"{output_path}: line {n} marks a line that is not before it")
        for k in marked:
            a, b = ids[int(k) - 1], ids[n - 1]
            if a in parent and b in parent:
                low, high = sorted((root(a), root(b)))
                parent[high] = low
    return {g: root(g) for g in groups}


def read_store_costs(folder: str) -> list[int]:
    path = pathlib.Path(folder, store_mod.DATABASE)
    if not path.is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    db = sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True)
    try:
        return store_mod.stage4_costs(db)
    finally:
        db.close()


# ---- what a result holds -----------------------------------------------------------------------


def arm_top(record: dict, k: int) -> set[str]:
    return {cik for read in record["draws"] for category in read["categories"] for cik in category["category"][:k]}


def asked(record: dict, arm: str) -> dict[str, list[dict]]:
    """Stage-4 requests of one arm with an answered verdict, by CIK (a CIK of two draws: both)."""
    found = collections.defaultdict(list)
    for one in record["stage4"]:
        if one["arm"] == arm and one.get("verdict") in ANSWERED:
            found[one["cik"]].append(one)
    return found


def linked(record: dict, arm: str = "category") -> set[str]:
    """A pair is linked when any of its answered requests in the arm is `linked`; under the rank rule
    (`trial_c.py --link rank`) the `category` arm's link is the rule's top k."""
    if arm == "category" and "rank_rule" in record:
        return set(record["rank_rule"]["links"])
    return {cik for cik, ones in asked(record, arm).items() if any(one["verdict"] == "linked" for one in ones)}


def missing(pairs: set[tuple[str, str]], labels: dict) -> int:
    return sum(1 for pair in pairs if pair not in labels)


def by_event(records: list[dict], events: dict[str, str]) -> dict[str, list[dict]]:
    grouped = collections.defaultdict(list)
    for record in records:
        grouped[events[record["group_id"]]].append(record)
    return dict(grouped)


def event_precision(grouped: dict[str, list[dict]], pick, labels: dict) -> dict[str, float]:
    """Per event, the share of its (group, CIK) pairs `pick` names that are labelled `yes`."""
    votes = {}
    for event, records in grouped.items():
        pairs = {(r["group_id"], cik) for r in records for cik in pick(r)}
        if pairs:
            votes[event] = sum(1 for pair in pairs if labels[pair] == "yes") / len(pairs)
    return votes


# ---- the bars ----------------------------------------------------------------------------------


def l1(records: list[dict]) -> dict:
    drafts = [read for r in records for read in r["draws"] if read["outcome"] in DRAFTS_READ]
    if not drafts:
        return unreadable("no stage-2 draft was answered")
    parsed = sum(1 for read in drafts if read["outcome"] in DRAFTS_PARSED)
    naming = sum(1 for read in drafts if read["outcome"] == "names_a_company" or read.get("removed_keywords") or read.get("removed_categories"))
    passed = parsed / len(drafts) >= L1_PARSED and naming / len(drafts) <= L1_NAMES
    return {"status": "pass" if passed else "missed", "drafts": len(drafts), "parsed": share(parsed, len(drafts)), "names_a_company": share(naming, len(drafts))}


def l2(records: list[dict]) -> dict:
    def drafts(label: str) -> list[dict]:
        return [read for r in records if r["label"] == label for read in r["draws"] if read["outcome"] in DRAFTS_READ]

    negatives, positives = drafts("not_category"), drafts("category")
    controls = [r for r in records if r["label"] == "not_category"]
    if not negatives or not positives:
        return unreadable(f"answered drafts: {len(negatives)} of `not_category` groups, {len(positives)} of `category` groups")
    none = share(sum(1 for read in negatives if read["outcome"] == "ok" and not read["categories"]), len(negatives))
    some = share(sum(1 for read in positives if read["outcome"] == "ok" and read["categories"]), len(positives))
    links = sum(len(linked(r)) for r in controls) / len(controls)
    passed = none >= L2_NONE and some >= L2_SOME and links <= L2_LINKS
    return {"status": "pass" if passed else "missed", "no_category_on_not_category": none, "category_on_category": some,
            "links_per_not_category_group": links, "drafts": {"not_category": len(negatives), "category": len(positives)}}


def l4(grouped: dict | None, labels: dict | None) -> tuple[dict, dict]:
    if grouped is None or labels is None:
        why = unreadable("needs the pair labels and F-5's event map")
        return why, why
    picks = {"category": lambda r: arm_top(r, AT_K), "story_text": lambda r: set(r["story_text"][:AT_K]), "oracle": lambda r: set(r.get("oracle", [])[:AT_K])}
    pairs = {(r["group_id"], cik) for records in grouped.values() for r in records for pick in picks.values() for cik in pick(r)}
    if missing(pairs, labels):
        why = unreadable(f"{missing(pairs, labels)} of {len(pairs)} top-{AT_K} pairs of the three arms have no pair label")
        return why, why
    votes = {arm: event_precision(grouped, pick, labels) for arm, pick in picks.items()}
    found = {arm: per_event(v) for arm, v in votes.items()}

    def against_story(arm: str) -> dict:
        if found[arm] is None or found["story_text"] is None:
            return unreadable(f"no event has a top-{AT_K} pair in the `{arm}` or the `story_text` arm")
        both = set(votes[arm]) & set(votes["story_text"])
        wins = sum(1 for e in both if votes[arm][e] > votes["story_text"][e])
        losses = sum(1 for e in both if votes[arm][e] < votes["story_text"][e])
        margin = found[arm]["rate"] >= found["story_text"]["rate"] + L4_MARGIN
        status = interval_status(found[arm], L4_FLOOR)
        status = "missed" if not margin else status
        return {"status": status, "precision_at_5": found[arm], "story_text": found["story_text"],
                "sign_test": {"wins": wins, "losses": losses, "ties": len(both) - wins - losses, "p_one_sided": sign_test(wins, losses)}}

    main = against_story("category")
    oracle = against_story("oracle")
    if main["status"] == NOT_READABLE:
        return main, unreadable(main["reason"])
    fault = None if main["status"] == "pass" else "stage 2" if oracle.get("status") == "pass" else "stage 3"
    return main, {"status": "report", "oracle": found["oracle"], "category": found["category"], "oracle_l4": oracle.get("status"), "fault": fault}


def l5a(records: list[dict]) -> dict:
    verdicts = [one["verdict"] for r in records for ones in asked(r, "random_control").values() for one in ones]
    if not verdicts:
        return unreadable("no random control was answered")
    found = trial_b.wilson(verdicts.count("linked"), len(verdicts))
    return {"status": "pass" if found["rate"] <= L5A_MAX else "missed", "linked": found}


def l5b(records: list[dict], labels: dict | None) -> dict:
    if labels is None:
        return unreadable("needs the pair labels")
    verdicts = [one["verdict"] for r in records for cik, ones in asked(r, "near_negative").items() if labels.get((r["group_id"], cik)) == "no" for one in ones]
    if not verdicts:
        return unreadable("no answered near negative is labelled `no`")
    found = trial_b.wilson(verdicts.count("linked"), len(verdicts))
    return {"status": "pass" if found["rate"] <= L5B_MAX else "missed", "linked": found}


def rank_arm(records: list[dict], labels: dict | None, arm: str) -> dict:
    """Under the rank rule, L5a (`random_control`) and L5b (`near_negative`): the share of the `category`
    groups' (group, CIK) pairs of the arm's top 1 labelled `yes`, a check of the labels and the base rate."""
    if labels is None:
        return unreadable("needs the pair labels")
    if any(arm not in r["rank_rule"] for r in records):
        return unreadable(f"the result's rank rule records no top 1 of `{arm}`")
    pairs = {(r["group_id"], cik) for r in records for cik in r["rank_rule"][arm]}
    if not pairs:
        return unreadable(f"no `{arm}` pair")
    if missing(pairs, labels):
        return unreadable(f"{missing(pairs, labels)} of {len(pairs)} `{arm}` top-1 pairs have no pair label")
    found = trial_b.wilson(sum(1 for pair in pairs if labels[pair] == "yes"), len(pairs))
    return {"status": "report", "top_1_labelled_yes": found}


def l5c(records: list[dict], grouped: dict | None, labels: dict | None, precision_line: float = L5C_PRECISION, rank: bool = False) -> dict:
    if grouped is None or labels is None:
        return unreadable("needs the pair labels and F-5's event map")
    links = {(r["group_id"], cik) for r in records for cik in linked(r)}
    if missing(links, labels):
        return unreadable(f"{missing(links, labels)} of {len(links)} pairs stage 4 linked in the `category` arm have no pair label")
    precision = per_event(event_precision(grouped, linked, labels))
    pool = {pair for pair, label in labels.items() if label == "yes" and pair[0] in {r["group_id"] for r in records}}
    recall = trial_b.wilson(len(pool & links), len(pool))
    if precision is None or (recall is None and not rank):
        return unreadable(f"{len(links)} linked pairs in the `category` arm, {len(pool)} pairs labelled `yes`")
    statuses = (interval_status(precision, precision_line),) + (() if rank else (interval_status(recall, L5C_RECALL),))
    status = "pass" if set(statuses) == {"pass"} else "missed" if "missed" in statuses else "between"
    return {"status": status, "precision": precision, "pooled_recall": recall}


def l5e(records: list[dict], labels: dict | None, rank_rule: bool = False) -> dict:
    if rank_rule:
        return unreadable("the run links by the rank rule: no stage 4 to compare with it")
    if labels is None:
        return unreadable("needs the pair labels")
    rank = {}
    for r in records:
        for cik, ones in asked(r, "category").items():
            rank[(r["group_id"], cik)] = min(one["rank"] for one in ones)
    if missing(set(rank), labels):
        return unreadable(f"{missing(set(rank), labels)} of {len(rank)} answered `category` pairs have no pair label")
    links = {(r["group_id"], cik) for r in records for cik in linked(r)}
    if not links:
        return unreadable("stage 4 linked no `category` pair")
    by_rank = sorted(rank, key=lambda pair: (rank[pair], pair))[: len(links)]
    stage4 = sum(1 for pair in links if labels[pair] == "yes") / len(links)
    rule = sum(1 for pair in by_rank if labels[pair] == "yes") / len(by_rank)
    return {"status": "pass" if stage4 >= rule + L5E_MARGIN else "missed", "links": len(links), "stage4_precision": stage4, "rank_rule_precision": rule}


def l7(grouped: dict | None, labels: dict | None, records: list[dict], rank: bool = False) -> dict:
    if grouped is None or labels is None:
        return unreadable("needs the pair labels and F-5's event map")
    links = {(r["group_id"], cik) for r in records for cik in linked(r)}
    if missing(links, labels):
        return unreadable(f"{missing(links, labels)} of {len(links)} pairs stage 4 linked in the `category` arm have no pair label")
    hits = {event: float(any(labels[(r["group_id"], cik)] == "yes" for r in rs for cik in linked(r))) for event, rs in grouped.items()}
    found = per_event(hits)
    if found is None:
        return unreadable("no event")
    killed = found["high"] < L7_LINE if rank else found["rate"] < L7_LINE
    status = "pass" if found["low"] > L7_LINE else "missed" if killed else "between"
    # Answer 93.1, reported only: the same hits over the events any labelled pair of which is `yes` (L7's ceiling).
    has_yes = {group for (group, _cik), label in labels.items() if label == "yes"}
    ceiling = {event: hit for event, hit in hits.items() if any(r["group_id"] in has_yes for r in grouped[event])}
    return {"status": status, "events_with_a_correct_new_link": found, "l7_over_events_with_any_yes": per_event(ceiling)}


def l9(costs: list[int] | None, rank: bool = False) -> dict:
    after = store_mod.L9_AFTER
    if rank:
        return unreadable(NO_STAGE_4)
    if costs is None:
        return unreadable("needs the store")
    if len(costs) < after:
        return unreadable(f"{len(costs)} stage-4 requests answered, under {after}")
    first = sum(costs[:after]) / after
    return {"status": "pass" if first <= store_mod.L9_MAX_MICROS else "missed", "first_50_micro_usd": first,
            "all_micro_usd": sum(costs) / len(costs), "requests": len(costs)}


def l11(records: list[dict], events: dict[str, str] | None) -> dict:
    if events is None:
        return unreadable("needs F-5's event map")
    joins, touched = [], set()
    for r in records:
        for read in r["draws"]:
            for category in read["categories"]:
                cache = category.get("cache") or {}
                sources = [cache["source"]] if cache.get("source") else []
                for key in sources + list(cache.get("also_matches") or []):
                    other = key.rsplit(":", 2)[0]
                    touched.add(frozenset((r["group_id"], other)))
                    if key in sources:
                        joins.append((r["group_id"], other))
    same = [frozenset(pair) for pair in _pairs([r["group_id"] for r in records]) if events[pair[0]] == events[pair[1]]]
    missed = sum(1 for pair in same if pair not in touched)
    if not joins:
        return {**unreadable("the cache joined no category"), "same_event_pairs": len(same), "missed": missed}
    known = [(a, b) for a, b in joins if b in events]
    if not known:
        return {**unreadable(f"{len(joins)} joins, each to a group outside the result's complete groups"), "same_event_pairs": len(same), "missed": missed}
    wrong = sum(1 for a, b in known if events[a] != events[b])
    return {"status": "pass" if wrong / len(known) <= L11_WRONG_MAX else "missed", "joins": len(known), "joins_outside": len(joins) - len(known),
            "wrong": wrong, "wrong_share": wrong / len(known), "same_event_pairs": len(same), "missed": missed}


def _pairs(ids: list[str]) -> list[tuple[str, str]]:
    return [(a, b) for n, a in enumerate(ids) for b in ids[n + 1 :]]


def read_bars(result: dict, labels: dict | None, events: dict[str, str] | None, costs: list[int] | None) -> dict:
    records = result["groups"]
    rank = result.get("link") == "rank"
    category = [r for r in records if r["label"] == "category"]
    grouped = by_event(category, events) if events is not None else None
    main, oracle = l4(grouped, labels)
    bars = {
        "L1": l1(records),
        "L2": l2(records),
        "L3": unreadable("no blind reader's file: the blind reader is not built"),
        "L4": main,
        "L4o": oracle,
        "L5a": rank_arm(category, labels, "random_control") if rank else l5a(records),
        "L5b": rank_arm(category, labels, "near_negative") if rank else l5b(records, labels),
        "L5c": l5c(category, grouped, labels, L5C_PRECISION_RANK if rank else L5C_PRECISION, rank),
        "L5e": l5e(category, labels, rank),
        "L6": {"status": NOT_READABLE, "reason": "not read (answer 90.3)"},
        "L7": l7(grouped, labels, category, rank),
        "L8": unreadable("`issuer_peer` is not built"),
        "L9": l9(costs, rank),
        "L10": unreadable("the run carries no A-5 control (late plant, twin, late section): not built"),
        "L11": l11(records, events),
    }
    table = TABLE | RANK_TABLE if rank else TABLE
    return {bar: {**found, "pass_line": table[bar][0], "if_missed": table[bar][1]} for bar, found in bars.items()}


def run_bars(args) -> dict:
    result = read_result(args.result)
    if result.get("stopped") is not None:
        raise probe.Refused("result_stopped", f"{args.result} is the result of a run that stopped: no bar is read from it (answer 90.4)")
    records = result["groups"]
    labels = read_pair_labels(args.pair_labels) if args.pair_labels else None
    events = read_events(args.f5_ids, args.f5_output, [r["group_id"] for r in records]) if args.f5_ids else None
    costs = read_store_costs(args.store) if args.store else None
    inputs = {"result": args.result, "pair_labels": args.pair_labels, "f5_ids": args.f5_ids, "f5_output": args.f5_output}
    shas = {name: trial_c.digest(pathlib.Path(path).read_bytes()) if path else None for name, path in inputs.items()}
    head = {"schema": SCHEMA, "mode": result.get("mode"), "caveats": result.get("caveats"), "stopped": bool(result.get("stopped"))}
    head |= {"groups": len(records), "events": len(set((events or {}).values())) if events is not None else None, "inputs_sha256": shas}
    return head | {"bars": read_bars(result, labels, events, costs)}


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py bars", description="Trial C's bars L1-L11, offline, 0 USD")
    parser.add_argument("--result", required=True, help="the result JSON a `trial_c.py` run wrote")
    parser.add_argument("--store", help="that run's store folder (L9)")
    parser.add_argument("--pair-labels", help=f"a {PAIR_LABELS_SCHEMA} file: one yes, no or unsure per group and CIK, under {PAIR_RULES}")
    parser.add_argument("--f5-ids", help="F-5's batch.ids (with --f5-output)")
    parser.add_argument("--f5-output", help="F-5's passing output over those ids")
    args = parser.parse_args(argv)
    try:
        if bool(args.f5_ids) != bool(args.f5_output):
            raise probe.Refused("invalid_argument", "--f5-ids and --f5-output go together")
        found = run_bars(args)
    except probe.Refused as why:
        return trial_c.refusal(why)
    sys.stdout.write(json.dumps(found, sort_keys=True) + "\n")
    return probe.EXIT_OK
