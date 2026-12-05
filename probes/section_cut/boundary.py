"""Classifies where each business-section cut starts and ends, offline.

Registered, with every rule below: docs/design/architecture.md section 12.4, "Where a cut starts
and ends". Input is the directory `export/` writes: the cut and the tokenizer's blocks of every
document. The item reading here is written apart from the cut's and is wider; the blocks are the
cut's own tokenizer's. No pass threshold: the counts describe, and a later decision reads them.

Stdlib only. Tests: `python3 -B -m unittest discover -s probes/section_cut`.
"""

from __future__ import annotations

import argparse
import bisect
import dataclasses
import hashlib
import json
import pathlib
import re
import statistics
import sys

SCHEMA = "section_cut_boundary/1"
EXPORT_SCHEMA = "section_cut_boundary.export/1"
INDEX = "index.tsv"
BLOCKS = "blocks"
SHORT_WORDS = 20
CLUSTER_ITEMS = 8
CLUSTER_GAP_BLOCKS = 3
FURNITURE_BLOCKS = 3
FURNITURE_WORDS = 10
PAGE_DIGITS = 3
TAIL_SHORT = 50
TAIL_LONG = 500
SAMPLE_SEED = "filingvault-cut-boundary/1"
SAMPLE_RIGHT = 20
SAMPLE_OTHER = 10
SHEET_BEFORE = 8
SHEET_AFTER = 6
SHEET_INNER_WORDS = 12
SHEET_CHARS = 160
EXIT_USAGE = 2
EXIT_NOT_FOUND = 4

START = "start"
END = "end"
AT_HEADING = "at_heading"
IN_CONTENTS = "in_contents"
BEFORE_HEADING = "before_heading"
AFTER_HEADING = "after_heading"
CANNOT_TELL = "cannot_tell"
AT_NEXT_ITEM = "at_next_item"
RUNS_THROUGH = "runs_through"
STOPS_EARLY = "stops_early"
START_CLASSES = (AT_HEADING, IN_CONTENTS, BEFORE_HEADING, AFTER_HEADING, CANNOT_TELL)
END_CLASSES = (AT_NEXT_ITEM, RUNS_THROUGH, STOPS_EARLY, CANNOT_TELL)
LABEL = "label"
TITLE = "title"
RUNS_THROUGH_LABEL = "runs_through_label"
RUNS_THROUGH_TITLE = "runs_through_title"
END_STRATA = (AT_NEXT_ITEM, RUNS_THROUGH_LABEL, RUNS_THROUGH_TITLE, STOPS_EARLY, CANNOT_TELL)
RIGHT = (AT_HEADING, AT_NEXT_ITEM)
ALL = "all"

WORD = re.compile(r"[^\W_]+")
NUMBER = re.compile(r"\d{1,2}[a-z]?")
GLUED = re.compile(r"(items?)(\d{1,2}[a-z]?)")
ITEM_WORDS = ("item", "items")
PART_NUMBERS = ("i", "ii", "iii", "iv", "1", "2", "3", "4")
PARENTHESIS = re.compile(r"^\D*\d+\s*\(")


@dataclasses.dataclass(frozen=True)
class Rule:
    """One form family's items: the section's own, and the titles the wide reading knows."""

    own: str
    # A letter set apart from the number (`Item 4.A.`) names this item only before its title.
    titles: dict[str, tuple[str, ...]]
    # A block that is one of these titles alone heads the item with no label.
    alone: dict[tuple[str, ...], tuple[str, ...]]


def _titles(text: dict[str, str]) -> dict[str, tuple[str, ...]]:
    return {item: tuple(title.split()) for item, title in text.items()}


def _alone(text: dict[str, tuple[str, ...]]) -> dict[tuple[str, ...], tuple[str, ...]]:
    return {tuple(title.split()): items for title, items in text.items()}


TEN_K = Rule(
    own="1",
    titles=_titles(
        {
            "1a": "risk factors",
            "1b": "unresolved staff comments",
            "1c": "cybersecurity",
            "7a": "quantitative and qualitative disclosures",
            "9a": "controls and procedures",
            "9b": "other information",
            "9c": "disclosure regarding foreign jurisdictions",
        }
    ),
    alone=_alone(
        {
            "business": ("1",),
            "business and properties": ("1", "2"),
            "risk factors": ("1a",),
            "unresolved staff comments": ("1b",),
            "cybersecurity": ("1c",),
            "properties": ("2",),
            "legal proceedings": ("3",),
            "mine safety disclosures": ("4",),
        }
    ),
)
TWENTY_F = Rule(
    own="4",
    titles=_titles({"4a": "unresolved staff comments"}),
    alone=_alone(
        {
            "information on the company": ("4",),
            "unresolved staff comments": ("4a",),
            "operating and financial review and prospects": ("5",),
        }
    ),
)
FAMILIES = {"10-K": TEN_K, "10-KT": TEN_K, "20-F": TWENTY_F}


def family_of(form: str) -> str:
    return form.removesuffix("/A")


def words_of(text: str) -> list[str]:
    return WORD.findall(text.lower())


@dataclasses.dataclass(frozen=True)
class Reading:
    """The items a short block heads, and whether a label or a title alone said so."""

    items: tuple[str, ...]
    by: str


def read_items(words: list[str], text: str, after: list[str], rule: Rule) -> Reading | None:
    """The wide item reading of one block; `after` is the next block's words."""
    if not words or len(words) > SHORT_WORDS:
        return None
    words = list(words)
    if len(words) > 2 and words[0] == "part" and words[1] in PART_NUMBERS:
        words = words[2:]
    glued = GLUED.fullmatch(words[0])
    if glued:
        words[0:1] = [glued.group(1), glued.group(2)]
    if words[0] in ITEM_WORDS and len(words) > 1 and NUMBER.fullmatch(words[1]):
        return Reading(_label_items(words, text, after, rule), LABEL)
    if len(words) > 1 and NUMBER.fullmatch(words[0]):
        words = words[1:]
    if len(words) > 1 and words[-1].isdigit() and len(words[-1]) <= PAGE_DIGITS:
        words = words[:-1]
    items = rule.alone.get(tuple(words))
    return Reading(items, TITLE) if items else None


def _label_items(words: list[str], text: str, after: list[str], rule: Rule) -> tuple[str, ...]:
    number, rest = words[1], words[2:]
    apart = number.isdigit() and rest and len(rest[0]) == 1 and rest[0].isalpha() and not PARENTHESIS.match(text)
    if apart:
        lettered = number + rest[0]
        title = rule.titles.get(lettered)
        named = rest[1:] or after
        if title and tuple(named[: len(title)]) == title:
            number, rest = lettered, rest[1:]
    items = [number]
    at = 0
    while at < len(rest):
        if rest[at] == "and" and at + 1 < len(rest) and NUMBER.fullmatch(rest[at + 1]):
            items.append(rest[at + 1])
            at += 2
        elif words[0] == "items" and NUMBER.fullmatch(rest[at]):
            items.append(rest[at])
            at += 1
        else:
            break
    return tuple(items)


def contents(readings: list[Reading | None], counts: list[int]) -> list[bool]:
    """Per block, whether it lies inside a contents cluster."""
    inside = [False] * len(readings)
    members: list[int] = []
    named: list[str] = []
    last: tuple[str, ...] = ()
    gap = 0

    def close() -> None:
        if len(set(named)) >= CLUSTER_ITEMS:
            for index in range(members[0], members[-1] + 1):
                inside[index] = True
        members.clear()
        named.clear()

    for index, reading in enumerate(readings):
        if reading is None:
            gap += 1
            if members and (gap > CLUSTER_GAP_BLOCKS or counts[index] > SHORT_WORDS):
                close()
            continue
        if any(item in named and item not in last for item in reading.items):
            close()
        members.append(index)
        named.extend(reading.items)
        last = reading.items
        gap = 0
    close()
    return inside


@dataclasses.dataclass(frozen=True)
class Block:
    start: int
    end: int
    text: str


@dataclasses.dataclass(frozen=True)
class Document:
    """One cut: its form, method and span, and the document's blocks that hold a word."""

    digest: str
    form: str
    method: str
    start: int
    end: int
    blocks: list[Block]


@dataclasses.dataclass(frozen=True)
class Verdict:
    """One boundary's class, the block it was read at, and the numbers that go with the class."""

    name: str
    at: int | None = None
    why: str | None = None
    items: tuple[str, ...] = ()
    by: str | None = None
    words: int | None = None
    blocks: int | None = None
    earlier_heading: bool = False

    @property
    def stratum(self) -> str:
        if self.name == RUNS_THROUGH:
            return RUNS_THROUGH_LABEL if self.by == LABEL else RUNS_THROUGH_TITLE
        return self.name


class Read:
    """A document under the wide reading: per block its words, its items and its cluster."""

    def __init__(self, document: Document, rule: Rule) -> None:
        self.document = document
        self.rule = rule
        blocks = document.blocks
        words = [words_of(block.text) for block in blocks]
        self.counts = [len(each) for each in words]
        self.readings = [
            read_items(each, blocks[index].text, words[index + 1] if index + 1 < len(words) else [], rule)
            for index, each in enumerate(words)
        ]
        self.inside = contents(self.readings, self.counts)
        body = [reading for reading, inside in zip(self.readings, self.inside) if reading and not inside]
        combined = any(rule.own in reading.items and len(reading.items) > 1 for reading in body)
        self.own = {item for reading in body if rule.own in reading.items for item in reading.items} if combined else set()
        self.own.add(rule.own)
        starts = [block.start for block in blocks]
        self.first = bisect.bisect_left(starts, document.start)
        self.after = bisect.bisect_left(starts, document.end)

    def heads_own(self, index: int) -> bool:
        reading = self.readings[index]
        return reading is not None and not self.inside[index] and self.rule.own in reading.items

    def heads_other(self, index: int) -> bool:
        reading = self.readings[index]
        return reading is not None and not self.inside[index] and not self.own.intersection(reading.items)

    def furniture(self, first: int, until: int) -> bool:
        """Whether the blocks `[first, until)` are few, short and head no item."""
        between = range(first, until)
        return (
            len(between) <= FURNITURE_BLOCKS
            and sum(self.counts[index] for index in between) <= FURNITURE_WORDS
            and all(self.readings[index] is None for index in between)
        )

    def words(self, first: int, until: int) -> int:
        return sum(self.counts[first:until])

    def start(self) -> tuple[Verdict, int | None]:
        """The start's class, and the own heading the span holds when it holds one."""
        first, after = self.first, self.after
        if first >= after:
            return Verdict(CANNOT_TELL, why="no_block_in_span"), None
        if self.inside[first]:
            return Verdict(IN_CONTENTS, at=first), None
        heading = next((index for index in range(first, after) if self.heads_own(index)), None)
        earlier = next((index for index in range(first - 1, -1, -1) if self.heads_own(index)), None)
        if heading is not None:
            lead = heading - first
            if self.furniture(first, heading):
                return Verdict(AT_HEADING, at=first, blocks=lead, earlier_heading=earlier is not None), heading
            if earlier is None:
                return Verdict(BEFORE_HEADING, at=first, words=self.words(first, heading), blocks=lead), heading
            return Verdict(CANNOT_TELL, at=first, why="heading_on_both_sides"), heading
        if earlier is None:
            return Verdict(CANNOT_TELL, at=first, why="no_own_heading"), None
        between = tuple(
            self.readings[index].items[0] for index in range(earlier + 1, first) if self.heads_other(index)
        )
        return Verdict(AFTER_HEADING, at=first, words=self.words(earlier + 1, first), items=between), None

    def end(self, heading: int | None) -> Verdict:
        first, after = self.first, self.after
        if first >= after:
            return Verdict(CANNOT_TELL, why="no_block_in_span")
        inner = [index for index in range((first if heading is None else heading) + 1, after) if self.heads_other(index)]
        if inner:
            items = tuple(dict.fromkeys(self.readings[index].items[0] for index in inner))
            by = LABEL if any(self.readings[index].by == LABEL for index in inner) else TITLE
            return Verdict(RUNS_THROUGH, at=after, items=items, by=by, words=self.words(inner[0], after))
        following = next((index for index in range(after, len(self.readings)) if self.heads_other(index)), None)
        if following is None:
            return Verdict(CANNOT_TELL, at=after, why="no_later_item_heading")
        reading = self.readings[following]
        if self.furniture(after, following):
            return Verdict(AT_NEXT_ITEM, at=after, items=reading.items[:1], by=reading.by, blocks=following - after)
        return Verdict(STOPS_EARLY, at=after, items=reading.items[:1], words=self.words(after, following))


def classify(document: Document) -> tuple[Verdict, Verdict, Read]:
    read = Read(document, FAMILIES[family_of(document.form)])
    start, heading = read.start()
    return start, read.end(heading), read


def refuse(code: str, message: str, status: int) -> None:
    error = {"code": code, "message": message, "retryable": False}
    sys.stderr.write(json.dumps({"error": error}) + "\n")
    raise SystemExit(status)


@dataclasses.dataclass(frozen=True)
class Entry:
    """One line of the export's index: a document and what the cut made of it."""

    digest: str
    form: str
    verdict: str
    refusal: str
    method: str
    start: int
    end: int


def read_index(export: pathlib.Path) -> tuple[str, str, list[Entry]]:
    """The export's `extract_version`, its index's sha256 and its documents."""
    try:
        raw = (export / INDEX).read_bytes()
    except OSError as why:
        refuse("export_missing", f"{export / INDEX}: {why}", EXIT_NOT_FOUND)
        raise
    lines = raw.decode().splitlines()
    head = lines[0].split("\t") if lines else []
    if len(head) != 2 or head[0] != EXPORT_SCHEMA:
        refuse("export_schema", f"expected {EXPORT_SCHEMA}, read {head[:1]!r}", EXIT_USAGE)
    entries = []
    for line in lines[1:]:
        digest, form, verdict, refusal, method, start, end = line.split("\t")
        entries.append(Entry(digest, form, verdict, refusal, method, int(start or 0), int(end or 0)))
    if not entries:
        refuse("export_empty", "the export holds no document", EXIT_USAGE)
    return head[1], hashlib.sha256(raw).hexdigest(), entries


def read_document(export: pathlib.Path, entry: Entry) -> Document:
    path = export / BLOCKS / f"{entry.digest}.tsv"
    try:
        lines = path.read_text().splitlines()
    except OSError as why:
        refuse("blocks_missing", f"{path}: {why}", EXIT_NOT_FOUND)
        raise
    blocks = []
    for line in lines:
        start, end, text = line.split("\t", 2)
        if WORD.search(text):
            blocks.append(Block(int(start), int(end), text))
    return Document(entry.digest, entry.form, entry.method, entry.start, entry.end, blocks)


def sample_key(boundary: str, digest: str) -> str:
    return hashlib.sha256(f"{SAMPLE_SEED}:{boundary}:{digest}".encode()).hexdigest()


def draw(strata: dict[tuple[str, str], list[str]]) -> dict[tuple[str, str], list[str]]:
    """Per stratum the digests to read: the first by the seeded order, all when fewer."""
    drawn = {}
    for (boundary, stratum), digests in strata.items():
        size = SAMPLE_RIGHT if stratum in RIGHT else SAMPLE_OTHER
        drawn[(boundary, stratum)] = sorted(digests, key=lambda digest: sample_key(boundary, digest))[:size]
    return drawn


def _triple(values: list[int]) -> dict | None:
    if not values:
        return None
    return {"min": min(values), "median": statistics.median(values), "max": max(values)}


def _bump(table: dict, key: str) -> None:
    table[key] = table.get(key, 0) + 1


class Row:
    """The counts of one (family, method)."""

    def __init__(self) -> None:
        self.cuts = 0
        self.start = dict.fromkeys(START_CLASSES, 0)
        self.end = dict.fromkeys(END_STRATA, 0)
        self.pairs: dict[str, int] = {}
        self.why: dict[str, int] = {}
        self.lead_blocks = {"none": 0, "one_to_three": 0}
        self.earlier_heading = 0
        self.lead_words: list[int] = []
        self.skipped = {"none": 0, "at_most_50": 0, "over_50": 0}
        self.skipped_past_item = 0
        self.ends_at: dict[str, int] = {}
        self.end_gap = {"none": 0, "one_to_three": 0}
        self.through: dict[str, dict[str, int]] = {LABEL: {}, TITLE: {}}
        self.tail = {by: {"at_most_50": 0, "51_to_500": 0, "over_500": 0} for by in (LABEL, TITLE)}
        self.missed: list[int] = []

    def add(self, start: Verdict, end: Verdict) -> None:
        self.cuts += 1
        self.start[start.name] += 1
        self.end[end.stratum] += 1
        _bump(self.pairs, f"{start.name}|{end.name}")
        for boundary, verdict in ((START, start), (END, end)):
            if verdict.why:
                _bump(self.why, f"{boundary}:{verdict.why}")
        if start.name == AT_HEADING:
            self.lead_blocks["none" if start.blocks == 0 else "one_to_three"] += 1
            self.earlier_heading += start.earlier_heading
        elif start.name == BEFORE_HEADING:
            self.lead_words.append(start.words or 0)
        elif start.name == AFTER_HEADING:
            skipped = start.words or 0
            self.skipped["none" if skipped == 0 else "at_most_50" if skipped <= TAIL_SHORT else "over_50"] += 1
            self.skipped_past_item += bool(start.items)
        if end.name == AT_NEXT_ITEM:
            _bump(self.ends_at, end.items[0])
            self.end_gap["none" if end.blocks == 0 else "one_to_three"] += 1
        elif end.name == RUNS_THROUGH:
            by = end.by or TITLE
            _bump(self.through[by], ">".join(end.items))
            tail = end.words or 0
            self.tail[by]["at_most_50" if tail <= TAIL_SHORT else "51_to_500" if tail <= TAIL_LONG else "over_500"] += 1
        elif end.name == STOPS_EARLY:
            self.missed.append(end.words or 0)

    def result(self, family: str, method: str) -> dict:
        return {
            "family": family,
            "method": method,
            "cuts": self.cuts,
            "start": self.start,
            "end": self.end,
            "start_end": dict(sorted(self.pairs.items())),
            "cannot_tell": dict(sorted(self.why.items())),
            "at_heading": {"blocks_before_the_heading": self.lead_blocks, "another_own_heading_earlier": self.earlier_heading},
            "before_heading": {"words_before_the_heading": _triple(self.lead_words)},
            "after_heading": {"words_skipped": self.skipped, "past_another_item_heading": self.skipped_past_item},
            "at_next_item": {"item": dict(sorted(self.ends_at.items())), "blocks_before_its_heading": self.end_gap},
            "runs_through": {
                by: {"items": dict(sorted(self.through[by].items())), "words_from_the_first_to_the_end": self.tail[by]}
                for by in (LABEL, TITLE)
            },
            "stops_early": {"words_to_the_next_item_heading": _triple(self.missed)},
        }


def score(readings: dict[tuple[str, str], str], drawn: dict, strata: dict, classes: dict) -> dict:
    """The eye's classes against the rule's, per stratum and weighted by each stratum's size."""
    wanted = {(boundary, digest) for (boundary, _), digests in drawn.items() for digest in digests}
    if set(readings) != wanted:
        refuse(
            "readings_incomplete",
            f"{len(wanted - set(readings))} drawn boundaries unread, {len(set(readings) - wanted)} read but not drawn",
            EXIT_USAGE,
        )
    rows = []
    weighted = {START: 0.0, END: 0.0}
    totals = {boundary: sum(len(digests) for (b, _), digests in strata.items() if b == boundary) for boundary in weighted}
    for (boundary, stratum), digests in sorted(drawn.items()):
        eye: dict[str, int] = {}
        agree = 0
        for digest in digests:
            read = readings[(boundary, digest)]
            if read not in (START_CLASSES if boundary == START else END_CLASSES):
                refuse("readings_class", f"{read!r} is no {boundary} class", EXIT_USAGE)
            _bump(eye, read)
            agree += read == classes[(boundary, digest)]
        population = len(strata[(boundary, stratum)])
        weighted[boundary] += population / totals[boundary] * (1 - agree / len(digests))
        rows.append(
            {"boundary": boundary, "stratum": stratum, "population": population, "read": len(digests), "agree": agree, "eye": dict(sorted(eye.items()))}
        )
    return {"strata": rows, "weighted_disagreement": {boundary: round(share, 4) for boundary, share in weighted.items()}}


def sheet(export: pathlib.Path, entries: dict[str, Entry], drawn: dict) -> str:
    """What the reader sees: the blocks around each drawn boundary. Filing text, never committed."""
    out = []
    for (boundary, stratum), digests in sorted(drawn.items()):
        for digest in digests:
            document = read_document(export, entries[digest])
            start, end, read = classify(document)
            verdict = start if boundary == START else end
            blocks = document.blocks
            at = read.first if boundary == START else read.after
            out.append(f"## {boundary}\t{digest}\t{stratum}\t{document.form}\t{document.method}\t{dataclasses.asdict(verdict)}")
            if boundary == END:
                out.append("-- blocks of at most %d words inside the span" % SHEET_INNER_WORDS)
                out.extend(
                    f"   {blocks[index].text[:SHEET_CHARS]}"
                    for index in range(read.first, read.after)
                    if read.counts[index] <= SHEET_INNER_WORDS
                )
            out.append("-- around the boundary")
            for index in range(max(0, at - SHEET_BEFORE), min(len(blocks), at + SHEET_AFTER)):
                mark = ">>" if index == at else "  "
                out.append(f"{mark} [{read.counts[index]}] {blocks[index].text[:SHEET_CHARS]}")
    return "\n".join(out) + "\n"


def report(export: pathlib.Path, readings_path: pathlib.Path | None, sheet_path: pathlib.Path | None) -> dict:
    version, index_sha256, entries = read_index(export)
    rows: dict[tuple[str, str], Row] = {}
    not_classified: dict[str, dict[str, int]] = {}
    strata: dict[tuple[str, str], list[str]] = {}
    classes: dict[tuple[str, str], str] = {}
    for entry in entries:
        family = family_of(entry.form)
        if entry.verdict != "cut":
            _bump(not_classified.setdefault(family, {}), entry.refusal)
            continue
        start, end, _ = classify(read_document(export, entry))
        for key in ((family, entry.method), (family, ALL), (ALL, entry.method), (ALL, ALL)):
            rows.setdefault(key, Row()).add(start, end)
        for boundary, verdict in ((START, start), (END, end)):
            strata.setdefault((boundary, verdict.stratum), []).append(entry.digest)
            classes[(boundary, entry.digest)] = verdict.name
    drawn = draw(strata)
    if sheet_path is not None:
        sheet_path.write_text(sheet(export, {entry.digest: entry for entry in entries}, drawn))
    scored = None
    if readings_path is not None:
        try:
            lines = readings_path.read_text().splitlines()
        except OSError as why:
            refuse("readings_missing", f"{readings_path}: {why}", EXIT_NOT_FOUND)
            raise
        read = {}
        for line in lines:
            boundary, digest, name = line.split("\t")[:3]
            read[(boundary, digest)] = name
        scored = score(read, drawn, strata, classes)
    return {
        "schema": SCHEMA,
        "extract_version": version,
        "export_index_sha256": index_sha256,
        "documents": len(entries),
        "cuts": rows[(ALL, ALL)].cuts if rows else 0,
        "not_classified": {family: dict(sorted(counts.items())) for family, counts in sorted(not_classified.items())},
        "rule": {
            "short_block_words": SHORT_WORDS,
            "cluster_items": CLUSTER_ITEMS,
            "cluster_gap_blocks": CLUSTER_GAP_BLOCKS,
            "furniture_blocks": FURNITURE_BLOCKS,
            "furniture_words": FURNITURE_WORDS,
        },
        "rows": [row.result(family, method) for (family, method), row in sorted(rows.items())],
        "sample": {
            "seed": SAMPLE_SEED,
            "per_stratum": {"at_heading_and_at_next_item": SAMPLE_RIGHT, "every_other": SAMPLE_OTHER},
            "drawn": [
                {
                    "boundary": boundary,
                    "stratum": stratum,
                    "population": len(strata[(boundary, stratum)]),
                    "drawn": len(digests),
                    "digests_sha256": hashlib.sha256("".join(f"{digest}\n" for digest in sorted(digests)).encode()).hexdigest(),
                }
                for (boundary, stratum), digests in sorted(drawn.items())
            ],
            "readings": scored,
        },
    }


def human(result: dict) -> str:
    out = [
        f"extract_version {result['extract_version']}",
        f"documents {result['documents']}, cuts {result['cuts']}",
        "",
        "start: " + "  ".join(START_CLASSES),
    ]
    width = max(len(f"{row['family']} {row['method']}") for row in result["rows"]) if result["rows"] else 0
    for row in result["rows"]:
        name = f"{row['family']} {row['method']}".ljust(width)
        out.append(f"{name}  n={row['cuts']:>5}  " + "  ".join(f"{row['start'][key]:>5}" for key in START_CLASSES))
    out += ["", "end: " + "  ".join(END_STRATA)]
    for row in result["rows"]:
        name = f"{row['family']} {row['method']}".ljust(width)
        out.append(f"{name}  n={row['cuts']:>5}  " + "  ".join(f"{row['end'][key]:>5}" for key in END_STRATA))
    readings = result["sample"]["readings"]
    if readings:
        out += ["", "sample: boundary stratum population read agree"]
        out += [
            f"{row['boundary']:<5} {row['stratum']:<20} {row['population']:>5} {row['read']:>3} {row['agree']:>3}"
            for row in readings["strata"]
        ]
        out.append(f"weighted disagreement: {readings['weighted_disagreement']}")
    return "\n".join(out) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--export", required=True, type=pathlib.Path, help="the directory export/ wrote")
    parser.add_argument("--format", choices=("json", "human"), default="json")
    parser.add_argument("--sheet", type=pathlib.Path, help="write the drawn sample's blocks here: filing text, keep it outside the tree")
    parser.add_argument("--readings", type=pathlib.Path, help="the eye's classes: boundary, digest, class, tab-separated")
    args = parser.parse_args()
    result = report(args.export, args.readings, args.sheet)
    sys.stdout.write(human(result) if args.format == "human" else json.dumps(result, indent=1) + "\n")


if __name__ == "__main__":
    main()
