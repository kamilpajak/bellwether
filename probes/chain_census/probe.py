"""Trial 0 of a question chain: a census of its controls and a search baseline with no model.

Every rule here is the one registered in docs/design/architecture.md section 3.5, "Trial 0 of a
question chain"; that section is the construction of each count and this file only computes it.
Reads one local NDJSON file written by `export.py` and prints one JSON value, or tables for a
person. Stdlib only, offline, no clock: the instant of a run is the export's `at`.
"""

from __future__ import annotations

import argparse
import array
import collections
import datetime as dt
import hashlib
import json
import math
import os
import re
import statistics
import sys
import zoneinfo

SCHEMA = "chain_census.result/2"
EXPORT_SCHEMA = "chain_census.export/1"
REGISTRATION = "docs/design/architecture.md section 3.5, Trial 0 of a question chain"
EXIT_OK = 0
EXIT_USAGE = 2
EXIT_ABSENT = 4
EXIT_CONTROL = 8

SIGNIFICANCE = "category_significance"
ROLE = "publisher_role"
PASSING = ("major", "critical")
ISSUER_OWN = "issuer_own"
GATES = ("G1", "G2")

PARENTHESIS = re.compile(r"\(([^()]{1,120})\)")
PIECE_SPLIT = re.compile(r"[;,/|]|\band\b")
TAG = re.compile(r"^\s*([A-Za-z][A-Za-z .]*?)\s*:\s*([A-Z0-9.\-]{1,10})\s*$")
RUN = re.compile(r"[a-z0-9]+")
NAME_WINDOW = 200
# The legal-form words the name step skips; a name made of these alone resolves nothing.
LEGAL = frozenset(
    ("inc", "incorporated", "corp", "corporation", "co", "company", "ltd", "limited", "plc")
    + ("llc", "lp", "sa", "nv", "ag", "se", "holdings", "holding", "group", "the", "of", "and")
    + ("trust", "de")
)
# (prefix or whole word of the normalised exchange words, the roster's `exchange` value)
EXCHANGE_PREFIXES = (
    ("NYSE", "NYSE"),
    ("AMEX", "NYSE"),
    ("NASDAQ", "Nasdaq"),
    ("OTC", "OTC"),
    ("PINK", "OTC"),
    ("CBOE", "CBOE"),
    ("BATS", "CBOE"),
)
LISTED = ("NYSE", "Nasdaq")
UNRESOLVED = ("ambiguous_rows", "name_mismatch", "exchange_differs", "ticker_absent", "other_exchange")
CLASSES = ("one_company", "several_companies", *UNRESOLVED, "no_tag", "no_roster_copy")

RUNGS = ("in_store", "valid_only", "visible", "held")
SEARCH_RUNGS = ("visible", "held")
K1 = 1.2
B = 0.75
TOP = 10
TWINS = 20
PLANT_OFFSET_US = 1_000_000
EARLY_10K_DAYS = 60
ROSTER_HEADS = (100, 500)
NEW_YORK = "America/New_York"
NEVER = 1 << 62


class Refused(Exception):
    """A named abort: `code` is stable, `status` is the process exit."""

    def __init__(self, code: str, message: str, status: int = EXIT_USAGE):
        super().__init__(message)
        self.code = code
        self.status = status


def micros(text: str) -> int:
    """An RFC 3339 instant as integer microseconds since the epoch."""
    try:
        at = dt.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError as why:
        raise Refused("input_unparseable", f"instant {text!r}: {why}") from why
    if at.tzinfo is None:
        raise Refused("input_unparseable", f"instant {text!r} carries no zone")
    delta = at - dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)
    return (delta.days * 86_400 + delta.seconds) * 1_000_000 + delta.microseconds


def stamp(at: int) -> str:
    whole = dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc) + dt.timedelta(microseconds=at)
    return whole.strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def end_of_day(day: str, zone: str) -> int:
    """The first instant after `day` in its own zone; an unknown zone is never reached."""
    try:
        tz = zoneinfo.ZoneInfo(zone)
    except (zoneinfo.ZoneInfoNotFoundError, ValueError):
        return NEVER
    start = dt.datetime.fromisoformat(day).replace(tzinfo=tz) + dt.timedelta(days=1)
    return micros(start.astimezone(dt.timezone.utc).isoformat())


def top_option(probabilities: dict | None, order: list[str]) -> str | None:
    """The greatest probability; a tie goes to the option the document lists first."""
    if not probabilities:
        return None
    return max(order, key=lambda option: (probabilities.get(option, -1.0), -order.index(option)))


def gates_of(answers: dict, orders: dict) -> dict | None:
    """Which gates a label passes, or None when either question has no answer."""
    size = top_option(answers.get(SIGNIFICANCE), orders[SIGNIFICANCE])
    role = top_option(answers.get(ROLE), orders[ROLE])
    if size is None or role is None:
        return None
    first = size in PASSING
    return {"G1": first, "G2": first and role == ISSUER_OWN}


# ---- count 2: the company a story is tied to -------------------------------------------------


def roster_exchange(words: str) -> str | None:
    flat = words.upper().replace(" ", "").replace(".", "")
    for prefix, exchange in EXCHANGE_PREFIXES:
        if flat.startswith(prefix):
            return exchange
    return None


def tags_of(text: str) -> list[tuple[int, str | None, str]]:
    """(offset of the `(`, roster exchange or None, ticker) for every tag, in text order."""
    found = []
    for group in PARENTHESIS.finditer(text):
        for piece in PIECE_SPLIT.split(group.group(1)):
            read = TAG.match(piece)
            if read and re.search("[A-Z]", read.group(2)):
                ticker = read.group(2).replace(".", "-")
                found.append((group.start(), roster_exchange(read.group(1)), ticker))
    return found


def name_key(name: str) -> str | None:
    for run in RUN.findall(name.lower()):
        if len(run) >= 2 and run not in LEGAL:
            return run
    return None


class Roster:
    """One copy: its two times and its rows by ticker."""

    def __init__(self, record: dict):
        self.valid = micros(record["valid_at"])
        self.observed = micros(record["observed_at"])
        self.rows = record["rows"]
        self.by_ticker: dict[str, list[tuple[str, str | None, str | None]]] = {}
        for cik, name, ticker, exchange in self.rows:
            if ticker:
                row = (str(int(cik)), name_key(name or ""), exchange)
                self.by_ticker.setdefault(ticker.upper(), []).append(row)

    def counts_from(self) -> int:
        return max(self.valid, self.observed)


def admitted(counts_from: int, cutoff: int) -> bool:
    """The one comparison of every visibility step: a thing counts at `cutoff` from `counts_from`."""
    return counts_from <= cutoff


def roster_at(rosters: list[Roster], cutoff: int) -> Roster | None:
    """The newest copy whose valid time and observation time are both at or before the cutoff."""
    seen = [copy for copy in rosters if admitted(copy.counts_from(), cutoff)]
    return max(seen, key=lambda copy: (copy.observed, copy.valid)) if seen else None


def resolve_tag(text: str, tag: tuple[int, str | None, str], roster: Roster) -> tuple[str, str | None]:
    at, exchange, ticker = tag
    if exchange is None:
        return "other_exchange", None
    rows = roster.by_ticker.get(ticker, [])
    listed = [row for row in rows if row[2] == exchange]
    if not listed:
        return ("exchange_differs" if rows else "ticker_absent"), None
    before = set(RUN.findall(text[max(0, at - NAME_WINDOW) : at].lower()))
    ciks = {cik for cik, key, _ in listed if key is not None and key in before}
    if len(ciks) == 1:
        return "resolved", next(iter(ciks))
    return ("ambiguous_rows" if ciks else "name_mismatch"), None


def resolve_story(text: str, roster: Roster | None) -> dict:
    """The story's class, the CIKs its resolved tags name, and the ticker-only contrast."""
    if roster is None:
        return {"class": "no_roster_copy", "ciks": [], "ticker_only": False}
    tags = tags_of(text)
    if not tags:
        return {"class": "no_tag", "ciks": [], "ticker_only": False}
    outcomes = [resolve_tag(text, tag, roster) for tag in tags]
    ciks = sorted({cik for outcome, cik in outcomes if outcome == "resolved"}, key=int)
    if len(ciks) == 1:
        kind = "one_company"
    elif ciks:
        kind = "several_companies"
    else:
        kind = next(name for name in UNRESOLVED if any(outcome == name for outcome, _ in outcomes))
    ticker_only = any(tag[2] in roster.by_ticker for tag in tags)
    return {"class": kind, "ciks": ciks, "ticker_only": ticker_only}


# ---- count 3: filings and the four rungs -----------------------------------------------------


class Filing:
    def __init__(self, record: dict):
        self.form: str = record["form"]
        self.period: str = record.get("period") or ""
        self.accession: str = record["accession"]
        self.ciks = frozenset(str(int(cik)) for cik in record["ciks"])
        self.lowest = str(int(record["lowest_cik"]))
        if record.get("valid_at"):
            self.valid = micros(record["valid_at"])
            self.valid_day = (
                dt.datetime.fromisoformat(record["valid_at"].replace("Z", "+00:00"))
                .astimezone(zoneinfo.ZoneInfo(NEW_YORK))
                .date()
            )
        else:
            self.valid = end_of_day(record["valid_day"], record["valid_tz"])
            self.valid_day = dt.date.fromisoformat(record["valid_day"])
        self.observed = micros(record["observed_at"])
        self.held = micros(record["held_at"]) if record.get("held_at") else NEVER
        self.section: str | None = record.get("section")
        self.candidate = not self.form.endswith("/A") and self.held != NEVER and self.section == "cut"
        self.doc: int | None = None

    def counts_from(self, rung: str) -> int:
        """The instant from which this filing counts on a rung."""
        if rung == "in_store":
            return -NEVER
        if rung == "valid_only":
            return self.valid
        if rung == "visible":
            return max(self.valid, self.observed)
        return max(self.valid, self.observed, self.held)

    def order(self) -> tuple[str, int, str]:
        return (self.period, self.valid, self.accession)


def description(filings: list[Filing], rung: str, cutoff: int) -> Filing | None:
    """The greatest (period, valid time, accession) among the candidates counted on the rung."""
    counted = [f for f in filings if f.candidate and admitted(f.counts_from(rung), cutoff)]
    return max(counted, key=Filing.order) if counted else None


# ---- count 5: the lexical baseline -----------------------------------------------------------


def tokens_of(text: str) -> collections.Counter:
    merged: collections.Counter = collections.Counter()
    for run, n in collections.Counter(RUN.findall(text.lower())).items():
        merged[run[:-1] if len(run) >= 4 and run.endswith("s") else run] += n
    return merged


def idf(size: int, df: int) -> float:
    return math.log(1.0 + (size - df + 0.5) / (df + 0.5))


def weight(tf: int, length: int, mean: float) -> float:
    return tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * length / mean))


class Index:
    """Whole sections as documents; postings only for tokens some query holds."""

    def __init__(self, vocabulary: set[str]):
        self.vocabulary = vocabulary
        self.tfs: dict[str, array.array] = {}
        self.posting: dict[str, array.array] = {}
        self.length: list[int] = []
        self.filing: list[Filing] = []

    def add(self, filing: Filing, text: str) -> None:
        counted = tokens_of(text)
        doc = len(self.length)
        filing.doc = doc
        self.length.append(sum(counted.values()))
        self.filing.append(filing)
        for token in counted.keys() & self.vocabulary:
            self.posting.setdefault(token, array.array("I")).append(doc)
            self.tfs.setdefault(token, array.array("I")).append(counted[token])


class Corpus:
    """The documents one rung admits as the cutoff moves forward: one per lowest CIK."""

    def __init__(self, index: Index, filings: list[Filing], rung: str):
        self.index = index
        self.rung = rung
        self.queue = sorted((f for f in filings if f.candidate), key=lambda f: f.counts_from(rung))
        self.times = [f.counts_from(rung) for f in self.queue]
        self.next = 0
        self.best: dict[str, Filing] = {}
        self.eligible = bytearray(len(index.length))
        self.size = 0
        self.total_length = 0
        self.text_missing = 0

    def _set(self, filing: Filing, on: bool) -> None:
        if filing.doc is None:
            self.text_missing += 1 if on else -1
            return
        self.eligible[filing.doc] = 1 if on else 0
        self.size += 1 if on else -1
        self.total_length += self.index.length[filing.doc] * (1 if on else -1)

    def advance(self, cutoff: int) -> None:
        """Admit every filing that counts at `cutoff`. Cutoffs must not go backwards."""
        while self.next < len(self.queue) and admitted(self.times[self.next], cutoff):
            filing = self.queue[self.next]
            self.next += 1
            held = self.best.get(filing.lowest)
            if held is None or filing.order() > held.order():
                if held is not None:
                    self._set(held, False)
                self.best[filing.lowest] = filing
                self._set(filing, True)

    def late(self, cutoff: int) -> int:
        """Admitted documents with a time of this rung after `cutoff`, read from the filing itself."""
        times = ("valid", "observed", "held") if self.rung == "held" else ("valid", "observed")
        admitted_docs = (f for doc, f in enumerate(self.index.filing) if self.eligible[doc])
        return sum(1 for f in admitted_docs if any(getattr(f, time) > cutoff for time in times))

    def docs_of(self, ciks: set[str], by_cik: dict) -> set[int]:
        """The admitted documents whose filing has one of `ciks` among its filers."""
        found = (f.doc for cik in ciks for f in by_cik.get(cik, ()) if f.doc is not None)
        return {doc for doc in found if self.eligible[doc]}

    def search(self, query: collections.Counter, cutoff: int, plants: list[dict]) -> tuple[int, list]:
        """BM25 over the admitted documents and over each plant the visibility step admits."""
        extra = [plant for plant in plants if admitted(plant["counts_from"], cutoff)]
        size = self.size + len(extra)
        if size == 0:
            return 0, []
        mean = (self.total_length + sum(plant["length"] for plant in extra)) / size
        scores: dict = collections.defaultdict(float)
        eligible, length = self.eligible, self.index.length
        for token in query:
            docs = self.index.posting.get(token, ())
            hits = [(d, t) for d, t in zip(docs, self.index.tfs.get(token, ())) if eligible[d]]
            planted = [(p["id"], p["tokens"][token], p["length"]) for p in extra if token in p["tokens"]]
            df = len(hits) + len(planted)
            if df == 0:
                continue
            rarity = idf(size, df)
            for doc, tf in hits:
                scores[doc] += rarity * weight(tf, length[doc], mean)
            for name, tf, own in planted:
                scores[name] += rarity * weight(tf, own, mean)

        def cik(doc) -> int:
            return -1 if isinstance(doc, str) else int(self.index.filing[doc].lowest)

        return size, sorted(scores, key=lambda doc: (-scores[doc], cik(doc)))


def plant_of(name: str, text: str, at: int) -> dict:
    """A synthetic section stamped valid, observed and held at one instant."""
    record = {
        "form": "10-K",
        "accession": name,
        "ciks": ["0"],
        "lowest_cik": "0",
        "valid_at": stamp(at),
        "observed_at": stamp(at),
        "held_at": stamp(at),
        "section": "cut",
    }
    counted = tokens_of(text)
    return {
        "id": name,
        "tokens": counted,
        "length": sum(counted.values()),
        "counts_from": Filing(record).counts_from("held"),
    }


# ---- reading the export ----------------------------------------------------------------------


def read_export(path: str) -> dict:
    """meta, rosters, stories and filings; filing text is indexed as it streams by."""
    if not os.path.exists(path):
        raise Refused("input_absent", f"{path} does not exist", EXIT_ABSENT)
    meta, rosters, stories, filings, pending = None, [], [], [], []
    index: Index | None = None
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            kind = record.get("type")
            if kind == "meta":
                if record.get("schema") != EXPORT_SCHEMA:
                    raise Refused("input_schema_mismatch", f"export schema {record.get('schema')!r}")
                meta = record
            elif kind == "roster":
                rosters.append(Roster(record))
            elif kind == "story":
                if index is not None:
                    raise Refused("input_unparseable", "a story line follows a filing line")
                stories.append(record)
            elif kind == "filing":
                if index is None:
                    index = build_index(meta, stories)
                filing = Filing(record)
                filings.append(filing)
                if filing.candidate and record.get("text") is not None:
                    index.add(filing, record["text"])
            elif kind == "summary":
                pending.append(record)
    if meta is None:
        raise Refused("input_missing", "the export holds no meta line")
    if not pending:
        raise Refused("input_missing", "the export holds no summary line: it was cut short")
    counted = {"roster": len(rosters), "story": len(stories), "filing": len(filings)}
    if pending[-1].get("lines") != counted:
        raise Refused("input_missing", f"the export counts {pending[-1].get('lines')}, read {counted}")
    for needed, held in (("roster", rosters), ("story", stories), ("filing", filings)):
        if not held:
            raise Refused("input_missing", f"the export holds no {needed} line")
    if index is None:
        index = build_index(meta, stories)
    return {"meta": meta, "rosters": rosters, "stories": stories, "filings": filings, "index": index}


def build_index(meta: dict | None, stories: list[dict]) -> Index:
    if meta is None:
        raise Refused("input_missing", "a filing line came before the meta line")
    vocabulary: set[str] = set()
    for story in stories:
        passed = gates_of(story["answers"], meta["options"])
        story["gates"] = passed
        if passed and passed["G1"]:
            if story.get("text") is None:
                raise Refused("input_missing", "a story that passes G1 carries no text")
            story["query"] = tokens_of(story["text"])
            vocabulary.update(story["query"])
    return Index(vocabulary)


# ---- the counts ------------------------------------------------------------------------------


def count_gate(stories: list[dict]) -> dict:
    def empty() -> dict:
        return {"labelled": 0, "not_answered": 0, "G1": 0, "G2": 0}

    days: dict = collections.defaultdict(empty)
    for story in stories:
        cell = days[story["observed_at"][:10]]
        cell["labelled"] += 1
        if story["gates"] is None:
            cell["not_answered"] += 1
        else:
            cell["G1"] += story["gates"]["G1"]
            cell["G2"] += story["gates"]["G2"]
    ordered = sorted(days)
    weeks: dict = collections.defaultdict(empty)
    total = empty()
    for day in ordered:
        iso = dt.date.fromisoformat(day).isocalendar()
        for key, value in days[day].items():
            weeks[f"{iso[0]}-W{iso[1]:02d}"][key] += value
            total[key] += value
    edges = {ordered[0], ordered[-1]} if ordered else set()
    return {
        "days": [{"day": day, "partial": day in edges, **days[day]} for day in ordered],
        "weeks": [{"week": week, **weeks[week]} for week in sorted(weeks)],
        "total": total,
    }


def share_stats(values: list[int]) -> dict | None:
    if not values:
        return None
    return {"least": min(values), "median": statistics.median(values), "greatest": max(values)}


def census(data: dict) -> dict:
    meta, rosters, filings, index = data["meta"], data["rosters"], data["filings"], data["index"]
    at = micros(meta["at"])
    by_cik: dict[str, list[Filing]] = collections.defaultdict(list)
    for filing in filings:
        for cik in filing.ciks:
            by_cik[cik].append(filing)
    sets: dict = {}
    control = {"late_plants": 0, "late_admitted": 0, "late_returned": 0, "late_sections": 0}
    control.update({"twins": 0, "twins_alone": 0, "twin_ranks": []})
    for name in meta["sets"]:
        stories = [s for s in data["stories"] if s["set"] == name]
        for story in stories:
            story["t"] = micros(story["observed_at"])
            if story["gates"] and story["gates"]["G1"]:
                story["company"] = resolve_story(story["text"], roster_at(rosters, story["t"]))
        passing = sorted((s for s in stories if s["gates"] and s["gates"]["G1"]), key=lambda s: s["t"])
        searched = search_all(index, filings, by_cik, passing, control)
        result = {
            "observed": {
                "first": min((s["observed_at"] for s in stories), default=None),
                "last": max((s["observed_at"] for s in stories), default=None),
            },
            "count1": count_gate(stories),
            "count2": {},
            "count3": {},
            "count5": {},
        }
        for gate in GATES:
            chosen = [s for s in passing if s["gates"][gate]]
            result["count2"][gate] = count_company(chosen)
            result["count3"][gate] = count_section(chosen, by_cik, at)
            result["count5"][gate] = {
                rung: count_search(chosen, searched[rung]) for rung in SEARCH_RUNGS
            }
        sets[name] = result
    leaked = control["late_returned"] + control["late_sections"]
    control["void"] = leaked > 0 or any(rank is None or rank > TOP for rank in control["twin_ranks"])
    return {
        "schema": SCHEMA,
        "registration": REGISTRATION,
        "at": meta["at"],
        "export": {key: meta.get(key) for key in ("exported_at", "extract_version", "question_version")},
        "rules": {"k1": K1, "b": B, "top": TOP, "name_window": NAME_WINDOW, "early_10k_days": EARLY_10K_DAYS},
        "sets": sets,
        "count4": count_register(rosters, filings, by_cik, at, index),
        "control": control,
    }


def count_company(stories: list[dict]) -> dict:
    classes = dict.fromkeys(CLASSES, 0)
    ciks: set[str] = set()
    truncated = ticker_only = 0
    for story in stories:
        company = story["company"]
        classes[company["class"]] += 1
        ticker_only += company["ticker_only"]
        if company["class"] == "one_company":
            ciks.update(company["ciks"])
        if company["class"] == "no_tag" and story.get("state_truncated"):
            truncated += 1
    return {
        "stories": len(stories),
        "classes": classes,
        "distinct_ciks": len(ciks),
        "no_tag_truncated": truncated,
        "ticker_only_would_tie": ticker_only,
    }


def count_section(stories: list[dict], by_cik: dict, at: int) -> dict:
    established = [s for s in stories if s["company"]["class"] == "one_company"]
    by_rung_stories = dict.fromkeys(RUNGS, 0)
    by_rung_ciks: dict[str, set] = {rung: set() for rung in RUNGS}
    for story in established:
        cik = story["company"]["ciks"][0]
        for rung in RUNGS:
            cutoff = at if rung == "in_store" else story["t"]
            if description(by_cik.get(cik, []), rung, cutoff) is not None:
                by_rung_stories[rung] += 1
                by_rung_ciks[rung].add(cik)
    return {
        "established_stories": len(established),
        "established_ciks": len({s["company"]["ciks"][0] for s in established}),
        "stories_with_a_section": by_rung_stories,
        "ciks_with_a_section": {rung: len(found) for rung, found in by_rung_ciks.items()},
    }


def search_all(index: Index, filings: list[Filing], by_cik: dict, passing: list[dict], control: dict) -> dict:
    """Every G1 story searched on both rungs, in cutoff order; the late plant rides every search."""
    twins = sorted(passing, key=lambda s: hashlib.sha256(s["story_id"].encode()).hexdigest())[:TWINS]
    twin_ids = {s["story_id"] for s in twins}
    found: dict = {rung: {} for rung in SEARCH_RUNGS}
    for rung in SEARCH_RUNGS:
        corpus = Corpus(index, filings, rung)
        for story in passing:
            cutoff = story["t"]
            corpus.advance(cutoff)
            control["late_sections"] += corpus.late(cutoff)
            late = plant_of("late", story["text"], cutoff + PLANT_OFFSET_US)
            size, ranked = corpus.search(story["query"], cutoff, [late])
            control["late_plants"] += 1
            control["late_admitted"] += admitted(late["counts_from"], cutoff)
            control["late_returned"] += "late" in ranked
            company = story["company"]
            named = corpus.docs_of(set(company["ciks"]), by_cik)
            own = named if company["class"] == "one_company" else set()
            found[rung][story["story_id"]] = {
                "size": size,
                "top_named": sum(1 for doc in ranked[:TOP] if doc in named),
                "top_own": sum(1 for doc in ranked[:TOP] if doc in own),
                "top": min(TOP, len(ranked)),
                "named_docs": len(named),
                "own_docs": len(own),
                "own_rank": next((n + 1 for n, doc in enumerate(ranked) if doc in own), None),
                "text_missing": corpus.text_missing,
            }
            if story["story_id"] in twin_ids:
                twin = plant_of("twin", story["text"], cutoff)
                _, again = corpus.search(story["query"], cutoff, [late, twin])
                control["twins"] += 1
                control["twins_alone"] += corpus.size == 0
                control["late_returned"] += "late" in again
                control["twin_ranks"].append(again.index("twin") + 1 if "twin" in again else None)
    return found


def count_search(stories: list[dict], found: dict) -> dict:
    sizes, ranks = [], []
    empty = text_missing = slots = named = company_slots = own_in_corpus = 0
    chance_company = chance_named = 0.0
    for story in stories:
        result = found[story["story_id"]]
        text_missing += result["text_missing"]
        if result["size"] == 0:
            empty += 1
            continue
        sizes.append(result["size"])
        slots += result["top"]
        named += result["top_named"]
        chance_named += result["top"] * result["named_docs"] / result["size"]
        company_slots += result["top_own"]
        chance_company += result["top"] * result["own_docs"] / result["size"]
        if result["own_docs"]:
            own_in_corpus += 1
        if result["own_rank"] is not None:
            ranks.append(result["own_rank"])
    return {
        "stories": len(stories),
        "searched": len(sizes),
        "empty_corpus": empty,
        "text_missing_pairs": text_missing,
        "corpus_size": share_stats(sizes),
        "own_section": {
            "established_stories": sum(1 for s in stories if s["company"]["class"] == "one_company"),
            "in_corpus": own_in_corpus,
            "scored": len(ranks),
            "rank_1": sum(1 for rank in ranks if rank == 1),
            "top_10": sum(1 for rank in ranks if rank <= TOP),
            "top_100": sum(1 for rank in ranks if rank <= 100),
            "median_rank": statistics.median(ranks) if ranks else None,
        },
        "top_slots": {
            "all": slots,
            "company": company_slots,
            "company_by_chance": round(chance_company, 3),
            "named": named,
            "named_by_chance": round(chance_named, 3),
        },
    }


def count_register(rosters: list[Roster], filings: list[Filing], by_cik: dict, at: int, index: Index) -> dict:
    roster = roster_at(rosters, at)
    if roster is None:
        raise Refused("input_missing", "no roster copy is visible at the run's instant")
    held = {cik: description(found, "held", at) for cik, found in by_cik.items()}

    def cell() -> dict:
        return {
            "rows": 0,
            "ciks": set(),
            "filers": set(),
            "described": collections.defaultdict(set),
            "undescribed": collections.defaultdict(set),
        }

    exchanges: dict = collections.defaultdict(cell)
    for cik, _name, _ticker, exchange in roster.rows:
        cik = str(int(cik))
        for key in (exchange or "none", "all"):
            into = exchanges[key]
            into["rows"] += 1
            into["ciks"].add(cik)
            stored = by_cik.get(cik)
            if not stored:
                continue
            into["filers"].add(cik)
            if held.get(cik) is not None:
                into["described"][held[cik].form].add(cik)
            else:
                into["undescribed"][max(stored, key=Filing.order).form].add(cik)
    roster_side = {
        key: {
            "rows": into["rows"],
            "ciks": len(into["ciks"]),
            "filers_of_a_stored_filing": len(into["filers"]),
            "with_a_description": {form: len(found) for form, found in sorted(into["described"].items())},
            "stored_and_no_description": {
                form: len(found) for form, found in sorted(into["undescribed"].items())
            },
        }
        for key, into in sorted(exchanges.items())
    }
    in_roster = exchanges["all"]["ciks"]
    listed = set().union(*(exchanges[key]["ciks"] for key in LISTED if key in exchanges))
    columns = ("filers", "in_roster", "listed", "not_in_roster")
    filings_side: dict = collections.defaultdict(lambda: dict.fromkeys(columns, 0))
    lowest: dict[str, list[Filing]] = collections.defaultdict(list)
    for filing in filings:
        lowest[filing.lowest].append(filing)
    for found in lowest.values():
        best = description(found, "held", at)
        if best is None:
            continue
        into = filings_side[best.form]
        into["filers"] += 1
        into["in_roster"] += bool(best.ciks & in_roster)
        into["listed"] += bool(best.ciks & listed)
        into["not_in_roster"] += not best.ciks & in_roster

    def early(filing: Filing | None) -> bool:
        if filing is None or filing.form != "10-K" or not filing.period:
            return False
        return (filing.valid_day - dt.date.fromisoformat(filing.period)).days <= EARLY_10K_DAYS

    heads = {}
    for head in ROSTER_HEADS:
        ciks = {str(int(row[0])) for row in roster.rows[:head]}
        heads[str(head)] = {"ciks": len(ciks), "with_a_description": sum(1 for c in ciks if held.get(c))}
    return {
        "roster_copy": {"valid_at": stamp(roster.valid), "observed_at": stamp(roster.observed)},
        "roster_side": roster_side,
        "filings_side": dict(sorted(filings_side.items())),
        "sections": {
            "candidate_filings": sum(1 for f in filings if f.candidate),
            "with_text": len(index.length),
        },
        "large_proxies": {
            "early_10k": {
                "roster_ciks": sum(1 for c in in_roster if early(held.get(c))),
                "listed_ciks": sum(1 for c in listed if early(held.get(c))),
            },
            "roster_order": heads,
        },
    }


# ---- rendering -------------------------------------------------------------------------------


def table(title: str, header: list[str], rows: list[list]) -> str:
    cells = [header] + [[str(value) for value in row] for row in rows]
    widths = [max(len(row[n]) for row in cells) for n in range(len(header))]
    lines = [title] + ["  ".join(v.ljust(w) for v, w in zip(row, widths)).rstrip() for row in cells]
    return "\n".join(lines) + "\n"


def render_human(result: dict) -> str:
    out = [f"at {result['at']}  ({result['registration']}; descriptive, no pass condition)\n"]
    for name, part in result["sets"].items():
        rows = [[w["week"], w["labelled"], w["not_answered"], w["G1"], w["G2"]] for w in part["count1"]["weeks"]]
        total = part["count1"]["total"]
        rows.append(["total", total["labelled"], total["not_answered"], total["G1"], total["G2"]])
        out.append(table(f"[{name}] count 1, by week", ["week", "labelled", "not_answered", "G1", "G2"], rows))
        rows = [
            [d["day"] + ("*" if d["partial"] else ""), d["labelled"], d["G1"], d["G2"]]
            for d in part["count1"]["days"]
        ]
        out.append(table(f"[{name}] count 1, by day (* partial)", ["day", "labelled", "G1", "G2"], rows))
        rows = [[kind] + [part["count2"][g]["classes"][kind] for g in GATES] for kind in CLASSES]
        rows.append(["distinct CIKs"] + [part["count2"][g]["distinct_ciks"] for g in GATES])
        rows.append(["ticker-only would tie"] + [part["count2"][g]["ticker_only_would_tie"] for g in GATES])
        out.append(table(f"[{name}] count 2, the company", ["class", *GATES], rows))
        rows = [
            [rung]
            + [
                f"{part['count3'][g]['stories_with_a_section'][rung]} / {part['count3'][g]['ciks_with_a_section'][rung]}"
                for g in GATES
            ]
            for rung in RUNGS
        ]
        rows.insert(
            0,
            ["established"]
            + [f"{part['count3'][g]['established_stories']} / {part['count3'][g]['established_ciks']}" for g in GATES],
        )
        out.append(table(f"[{name}] count 3, stories / CIKs with a section", ["rung", *GATES], rows))
        rows = []
        for gate in GATES:
            for rung in SEARCH_RUNGS:
                found = part["count5"][gate][rung]
                own, slots = found["own_section"], found["top_slots"]
                rows.append(
                    [
                        gate,
                        rung,
                        found["searched"],
                        found["empty_corpus"],
                        f"{found['corpus_size']['median']:g}" if found["corpus_size"] else "-",
                        own["in_corpus"],
                        own["rank_1"],
                        own["top_10"],
                        f"{own['median_rank']:g}" if own["median_rank"] is not None else "-",
                        f"{slots['company']}/{slots['all']}",
                        f"{slots['named']}/{slots['all']}",
                    ]
                )
        header = ["gate", "rung", "searched", "empty", "corpus", "own in corpus", "rank1", "top10", "median", "company slots", "named slots"]
        out.append(table(f"[{name}] count 5, lexical baseline", header, rows))
    register = result["count4"]
    forms = sorted({form for part in register["roster_side"].values() for form in part["with_a_description"]})
    rows = [
        [key, part["rows"], part["ciks"], part["filers_of_a_stored_filing"]]
        + [part["with_a_description"].get(form, 0) for form in forms]
        + [sum(part["stored_and_no_description"].values())]
        for key, part in register["roster_side"].items()
    ]
    out.append(table("count 4, roster side", ["exchange", "rows", "CIKs", "filers", *forms, "no description"], rows))
    rows = [[form, c["filers"], c["in_roster"], c["listed"], c["not_in_roster"]] for form, c in register["filings_side"].items()]
    out.append(table("count 4, filings side", ["form", "filers", "in roster", "NYSE/Nasdaq", "not in roster"], rows))
    large = register["large_proxies"]
    rows = [["early 10-K, roster CIKs", large["early_10k"]["roster_ciks"]], ["early 10-K, NYSE/Nasdaq", large["early_10k"]["listed_ciks"]]]
    rows += [[f"first {head} roster rows", f"{c['with_a_description']} of {c['ciks']}"] for head, c in large["roster_order"].items()]
    out.append(table("count 4, large-company proxies", ["proxy", "with a description"], rows))
    control = result["control"]
    out.append(
        f"control: late plants {control['late_plants']}, admitted {control['late_admitted']}, "
        f"returned {control['late_returned']}; late real sections {control['late_sections']}; "
        f"twins {control['twins']} ({control['twins_alone']} alone in the corpus), "
        f"ranks {control['twin_ranks']}; void {control['void']}\n"
    )
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="probe.py", description=__doc__.splitlines()[0])
    parser.add_argument("export", help="the NDJSON file export.py wrote")
    parser.add_argument("--format", choices=("human", "json"), default="human")
    parser.add_argument("--json", action="store_const", const="json", dest="format")
    args = parser.parse_args(argv)
    try:
        result = census(read_export(args.export))
    except Refused as why:
        error = {"code": why.code, "message": str(why), "retryable": False, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status
    result["exit"] = EXIT_CONTROL if result["control"]["void"] else EXIT_OK
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n" if args.format == "json" else render_human(result))
    return result["exit"]


if __name__ == "__main__":
    raise SystemExit(main())
