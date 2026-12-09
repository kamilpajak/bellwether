"""Trial A of the linking trials: the offline checks A-1 to A-5, 0 USD.

The rules are the ones registered in docs/design/architecture.md section 3.5, "Linking trials A-D";
what the registration left open is under it, "Trial A: implementation details". Reads the window
file `window.py` wrote and a Trial 0 export (`export.py`) for rosters and filings, and prints one
JSON value or tables for a person. Stdlib only, offline, no clock.
"""

from __future__ import annotations

import argparse
import array
import collections
import decimal
import hashlib
import itertools
import json
import os
import re
import statistics
import sys
import zlib

import probe

SCHEMA = "chain_census.trial_a/1"
WINDOW_SCHEMA = "chain_census.window/1"
REGISTRATION = "docs/design/architecture.md section 3.5, Linking trials A-D"

# ---- entry filter E1 and G2: the only answers read --------------------------------------------

E1_READS = (probe.SIGNIFICANCE, probe.ROLE)
E1_CUT = "0.20"
E1_CUT_READ_BESIDE = "0.25"


def p_major_critical(answers) -> decimal.Decimal | None:
    """P: the stored probabilities of `major` and `critical` summed as written, in decimal; None
    when unanswered. A float sum read 0.18 + 0.02 as 0.19999999999999998 and dropped W's seq 20663."""
    probabilities = answers.get(probe.SIGNIFICANCE)
    if not probabilities:
        return None
    return sum((decimal.Decimal(repr(probabilities.get(option, 0.0))) for option in probe.PASSING), decimal.Decimal(0))


def passes_e1(answers, cut: str = E1_CUT) -> bool:
    p = p_major_critical(answers)
    return p is not None and p >= decimal.Decimal(cut)


def top_role(answers, orders: dict) -> str | None:
    return probe.top_option(answers.get(probe.ROLE), orders[probe.ROLE])


def passes_g2(answers, orders: dict) -> bool:
    return bool((probe.gates_of(answers, orders) or {}).get("G2"))


# ---- Trial B: the registered draw counts, read by `trial_b.py` -------------------------------

TRIAL_B_SEED = "link-entry/2:"
# R-1's labels per stratum, lowest digest first; amended 2026-12-09: outside `issuer_own` 300 -> 600.
TRIAL_B_DRAW = {"E1 and G2": 80, "E1 not G2": 120, "outside E1, not issuer_own": 300, "outside E1, issuer_own": 600}
# The next groups in digest order after TRIAL_B_DRAW, same pass (2026-12-09); Trial C's pool only.
TRIAL_B_TOP_UP = {"E1 and G2": 80, "E1 not G2": 120}
TRIAL_B_EXTENSION = {"outside E1, issuer_own": 300}


# ---- copy groups -----------------------------------------------------------------------------

SHINGLE = 5
BANDS = 16
BAND_ROWS = 4
BUCKET_MAX = 400
NEAR = 0.9
PRIME = (1 << 61) - 1
WORD = re.compile(r"\w+")
# numpy 2.4 default_rng(20261130).integers(1, 2**31 - 1, 64), then .integers(0, 2**31 - 1, 64), both
# uint64: the draw of W's 10,317 groups (2026-12-07). Python ints give numpy's values: a·h + b < 2**64.
MINHASH_A = (
    1721914803, 1406940451, 943032787, 693246525, 1945589731, 1034536595, 1959597640, 10605624,
    1545574054, 936787068, 1269224577, 991445684, 827628814, 1089162165, 1932612923, 1463743190,
    1024688818, 1726277636, 1151644753, 1958586811, 1057290464, 1935159627, 1698848923, 1288133284,
    1690084202, 1585792787, 1177528260, 819975414, 122126299, 1451362960, 2032566310, 1563483848,
    1852559567, 771797570, 367651769, 1511737765, 1179382534, 218005363, 871372702, 885779927,
    2133624833, 129898758, 1806394745, 1834659626, 1794628963, 1232885566, 415070950, 522706488,
    1518377112, 180093509, 2049509350, 350501881, 1252101798, 838823715, 89106076, 1533364865,
    767661538, 1824963439, 2032660603, 1143004280, 487623451, 1733983817, 847446850, 1810465530,
)
MINHASH_B = (
    739805948, 787897549, 406277164, 1921527671, 1087908026, 1979786252, 1279625534, 580052411,
    1759224208, 407367118, 42702558, 1322877288, 773322348, 431174583, 1416535609, 2000671802,
    237798704, 552846725, 221950732, 1601630458, 2052902795, 406564812, 520260022, 1012229545,
    1154334449, 1975730658, 872494858, 679406728, 1828174426, 1563161237, 1306954571, 1346123732,
    642290073, 1209362141, 1369400290, 1074549451, 507439941, 1188114880, 763772258, 399835072,
    1246582222, 1281740396, 1351600319, 1676636460, 1573603930, 1395006272, 142113990, 1622586246,
    272389941, 751051741, 2041359960, 1367828331, 477083288, 2099728457, 2143269844, 1153037857,
    1979586239, 2021312321, 1026587159, 1794691122, 1867233659, 811936898, 1045103292, 2110896517,
)


def shingles(text: str) -> frozenset[int]:
    words = WORD.findall(text.lower())
    span = max(1, len(words) - SHINGLE + 1)
    return frozenset(zlib.crc32(" ".join(words[i : i + SHINGLE]).encode()) for i in range(span))


def signature(hashed: frozenset[int]) -> tuple[int, ...]:
    return tuple(min((a * h + b) % PRIME for h in hashed) for a, b in zip(MINHASH_A, MINHASH_B))


def copy_groups(stories: list[dict]) -> list[list[dict]]:
    """Union-find of one request and of near copies; each group in (seq, story_id) order."""
    stories = sorted(stories, key=lambda s: (s["seq"], s["story_id"]))
    parent = list(range(len(stories)))

    def root(i: int) -> int:
        while parent[i] != i:
            parent[i] = parent[parent[i]]
            i = parent[i]
        return i

    def join(i: int, j: int) -> None:
        parent[root(i)] = root(j)

    by_request: dict[str, int] = {}
    for i, story in enumerate(stories):
        if story["request"] in by_request:
            join(i, by_request[story["request"]])
        else:
            by_request[story["request"]] = i
    hashed, signed = [], {}
    for story in stories:
        if story["text"] not in signed:
            held = shingles(story["text"])
            signed[story["text"]] = (held, signature(held))
        hashed.append(signed[story["text"]])
    candidates: set[tuple[int, int]] = set()
    for band in range(BANDS):
        buckets: dict = collections.defaultdict(list)
        for i, (_, sig) in enumerate(hashed):
            buckets[sig[band * BAND_ROWS : (band + 1) * BAND_ROWS]].append(i)
        for members in buckets.values():
            if 1 < len(members) <= BUCKET_MAX:
                candidates.update(itertools.combinations(members, 2))
    for i, j in candidates:
        first, second = hashed[i][0], hashed[j][0]
        if len(first & second) / len(first | second) >= NEAR:
            join(i, j)
    grouped: dict[int, list[dict]] = collections.defaultdict(list)
    for i, story in enumerate(stories):
        grouped[root(i)].append(story)
    return sorted(grouped.values(), key=lambda group: (group[0]["seq"], group[0]["story_id"]))


# ---- first-sighting language (W's construction, 2026-12-07) -----------------------------------

STOPWORDS = {
    "en": " the and of to in for with is that on ",
    "fr": " le la les des et du une est pour dans au ",
    "de": " der die und das den mit für ist ein eine von ",
    "es": " el la los las del y en que para una con ",
    "it": " il di che per una della con nel sono ",
    "nl": " de het een van en voor met op zijn ",
    "pt": " o os da do das dos que para com uma ",
    "da": " og af til med for den det er som på ",
    "sv": " och att det som för med på av är en ",
    "fi": " ja on että se ovat oli myös ",
    "no": " og av til med for den det er som på ",
}
STOPWORDS_SET = {key: set(words.split()) for key, words in STOPWORDS.items()}
LATIN_WORD = re.compile(r"[a-zà-ÿäöüß]+")
CJK = r"[぀-ヿ一-鿿가-힯]"
SCRIPTS = (
    ("cjk", r"[぀-ヿ一-鿿]"),
    ("ko", r"[가-힯]"),
    ("cyr", r"[Ѐ-ӿ]"),
    ("he", r"[֐-׿]"),
    ("ar", r"[؀-ۿ]"),
    ("th", r"[฀-๿]"),
)
CS_ANY = r"[ěščřžýůťďň]"
CS_COUNT = r"[ěščřžůťďň]"
PL_COUNT = r"[ąęłńśźż]"


def language(text: str) -> str:
    words = LATIN_WORD.findall(text[:4000].lower())
    if len(words) < 20:
        guess = "cjk" if re.search(CJK, text) else "short"
    elif re.search(CJK + "{20,}", text[:4000]):
        guess = "cjk"
    else:
        scores = {key: sum(word in held for word in words) / len(words) for key, held in STOPWORDS_SET.items()}
        guess = max(scores, key=scores.get)
    head = text[:3000]
    letters = max(1, len(re.findall(r"\w", head)))
    for name, pattern in SCRIPTS:
        if len(re.findall(pattern, head)) / letters > 0.2:
            return name
    if re.search(CS_ANY, head[:2000]) and len(re.findall(CS_COUNT, head)) > 10:
        return "cs/sk"
    if len(re.findall(PL_COUNT, head)) > 10:
        return "pl"
    return guess


# ---- A-2: known item, whole sections against passages -----------------------------------------

ABOUT = re.compile(r"^About\s+\S")
ABOUT_HEADING_MAX = 120
PASSAGE_BYTES = 3500


def name_runs(rows: list[tuple[str, str | None]]) -> frozenset[str]:
    """The mask of a company: its roster names' runs of 2 or more characters, legal words kept, and
    its tickers' runs."""
    masked: set[str] = set()
    for name, ticker in rows:
        masked.update(run for run in probe.RUN.findall((name or "").lower()) if len(run) >= 2 and run not in probe.LEGAL)
        masked.update(run for run in probe.RUN.findall((ticker or "").lower()) if len(run) >= 2)
    return frozenset(masked)


def masked_tokens(text: str, mask: frozenset[str]) -> collections.Counter:
    kept = (run for run in probe.RUN.findall(text.lower()) if run not in mask)
    return probe.tokens_of(" ".join(kept))


def about_paragraph(text: str, key: str | None) -> str | None:
    """The line after an `About <name>` heading: the one naming the key, else the only heading."""
    lines = text.split("\n")
    headings = [
        n for n, line in enumerate(lines) if ABOUT.match(line.strip()) and len(line.strip()) <= ABOUT_HEADING_MAX
    ]
    chosen = [n for n in headings if key is not None and key in probe.RUN.findall(lines[n].lower())]
    pick = chosen[:1] or (headings if len(headings) == 1 else [])
    if not pick:
        return None
    following = (line.strip() for line in lines[pick[0] + 1 :])
    return next((line for line in following if line), None)


def cut_long_block(block: str) -> list[str]:
    """A block over the limit, cut at the last space before it; a run with no space at the limit."""
    pieces = []
    while len(block.encode()) > PASSAGE_BYTES:
        head = block.encode()[:PASSAGE_BYTES].decode(errors="ignore")
        cut = head.rfind(" ")
        cut = cut if cut > 0 else len(head)
        pieces.append(block[:cut])
        block = block[cut:].lstrip()
    if block:
        pieces.append(block)
    return pieces


def passages_of(text: str) -> list[str]:
    """Consecutive blocks (lines) joined while the passage stays within 3,500 bytes."""
    out: list[str] = []
    current: list[str] = []
    size = 0
    for block in (line for line in text.split("\n") if line.strip()):
        width = len(block.encode())
        if width > PASSAGE_BYTES:
            if current:
                out.append("\n".join(current))
            out.extend(cut_long_block(block))
            current, size = [], 0
        elif current and size + 1 + width > PASSAGE_BYTES:
            out.append("\n".join(current))
            current, size = [block], width
        else:
            size += width + (1 if current else 0)
            current.append(block)
    if current:
        out.append("\n".join(current))
    return out


class Passages:
    """Every passage of every indexed section; postings only for tokens some query holds."""

    def __init__(self, vocabulary: set[str]):
        self.vocabulary = vocabulary
        self.doc: list[int] = []
        self.length: list[int] = []
        self.posting: dict[str, list[tuple[int, int]]] = collections.defaultdict(list)
        self.doc_length: dict[int, int] = collections.defaultdict(int)
        self.doc_count: dict[int, int] = collections.defaultdict(int)

    def add(self, doc: int, text: str, mask: frozenset[str]) -> None:
        for passage in passages_of(text):
            counted = masked_tokens(passage, mask)
            number = len(self.length)
            self.doc.append(doc)
            self.length.append(sum(counted.values()))
            self.doc_length[doc] += self.length[-1]
            self.doc_count[doc] += 1
            for token in counted.keys() & self.vocabulary:
                self.posting[token].append((number, counted[token]))

    def search(self, query: collections.Counter, corpus: probe.Corpus) -> list[int]:
        """Section documents ranked by their best passage among the documents the corpus admits."""
        eligible = corpus.eligible
        admitted = [doc for doc in self.doc_count if eligible[doc]]
        size = sum(self.doc_count[doc] for doc in admitted)
        if size == 0:
            return []
        mean = sum(self.doc_length[doc] for doc in admitted) / size
        scores: dict[int, float] = collections.defaultdict(float)
        for token in query:
            hits = [(p, tf) for p, tf in self.posting.get(token, ()) if eligible[self.doc[p]]]
            if not hits:
                continue
            rarity = probe.idf(size, len(hits))
            for passage, tf in hits:
                scores[passage] += rarity * probe.weight(tf, self.length[passage], mean)
        best: dict[int, float] = {}
        for passage, score in scores.items():
            doc = self.doc[passage]
            best[doc] = max(best.get(doc, 0.0), score)
        return sorted(best, key=lambda doc: (-best[doc], int(corpus.index.filing[doc].lowest)))


# ---- A-3: the named flag ---------------------------------------------------------------------

FLAG_KEY_MIN = 4
A3_SEED = "link-a3/1:"
A3_DRAW = 100
A3_BAR = 0.90
A3_VERDICTS = ("named", "not_named")


def flag_key(name: str) -> tuple[str, ...] | None:
    """The name with its legal words dropped, as lower-case runs; None under 4 characters."""
    runs = tuple(run for run in probe.RUN.findall(name.lower()) if run not in probe.LEGAL)
    return runs if sum(len(run) for run in runs) >= FLAG_KEY_MIN else None


def flag_keys(roster: probe.Roster) -> dict[str, dict[tuple[str, ...], set[str]]]:
    """First run → name key → CIKs."""
    keys: dict = collections.defaultdict(lambda: collections.defaultdict(set))
    for cik, name, _ticker, _exchange in roster.rows:
        key = flag_key(name or "")
        if key is not None:
            keys[key[0]][key].add(str(int(cik)))
    return keys


def named_ciks(text: str, keys: dict) -> set[str]:
    """CIKs whose name key stands in the text as consecutive runs."""
    runs = probe.RUN.findall(text.lower())
    found: set[str] = set()
    for n, run in enumerate(runs):
        for key, ciks in keys.get(run, {}).items():
            if tuple(runs[n : n + len(key)]) == key:
                found.update(ciks)
    return found


def a3_digest(group_id: str, cik: str) -> str:
    return hashlib.sha256(f"{A3_SEED}{group_id}:{cik}".encode()).hexdigest()


# ---- reading the inputs ----------------------------------------------------------------------


def read_window(path: str) -> dict:
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    meta, stories, summary = None, [], None
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            try:
                record = json.loads(line)
            except ValueError:
                record = None
            if not isinstance(record, dict):
                raise probe.Refused("input_unparseable", f"{path}: a line is not one JSON object")
            kind = record.get("type")
            if kind == "meta":
                if record.get("schema") != WINDOW_SCHEMA:
                    raise probe.Refused("input_schema_mismatch", f"window schema {record.get('schema')!r}")
                meta = record
            elif kind == "story":
                stories.append(record)
            elif kind == "summary":
                summary = record
    if meta is None or summary is None:
        raise probe.Refused("input_missing", "the window file holds no meta or no summary line: it was cut short")
    if summary.get("lines") != {"story": len(stories)}:
        raise probe.Refused("input_missing", f"the window file counts {summary.get('lines')}, read {len(stories)}")
    if not stories:
        raise probe.Refused("input_missing", "the window file holds no story line")
    start, end = probe.micros(meta["from"]), probe.micros(meta["to"])
    for story in stories:
        story["t"] = probe.micros(story["observed_at"])
        if not start <= story["t"] < end:
            raise probe.Refused("input_unparseable", "a story observed outside the window")
        if set(story["answers"]) - set(E1_READS):
            raise probe.Refused("input_schema_mismatch", "a story carries an answer E1 does not read")
    return {"meta": meta, "stories": stories}


def read_census(path: str, vocabulary: set[str], vocabulary_a2: set[str]) -> dict:
    """Rosters and filings of a Trial 0 export; its stories are skipped. Two indexes: plain sections
    for A-1 and A-5, masked sections and their passages for A-2."""
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    meta, rosters, plain, masked, summary = None, [], [], [], None
    index, index_a2, passages = probe.Index(vocabulary), probe.Index(vocabulary_a2), Passages(vocabulary_a2)
    masks: dict[str, frozenset[str]] | None = None
    stories = 0
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            kind = record.get("type")
            if kind == "meta":
                if record.get("schema") != probe.EXPORT_SCHEMA:
                    raise probe.Refused("input_schema_mismatch", f"export schema {record.get('schema')!r}")
                meta = record
            elif kind == "roster":
                rosters.append(probe.Roster(record))
            elif kind == "story":
                stories += 1
            elif kind == "filing":
                if meta is None:
                    raise probe.Refused("input_missing", "a filing line came before the meta line")
                if masks is None:
                    masks = masks_at(rosters, probe.micros(meta["at"]))
                first, second = probe.Filing(record), probe.Filing(record)
                plain.append(first)
                masked.append(second)
                if first.candidate and record.get("text") is not None:
                    index.add(first, record["text"])
                    mask = frozenset().union(*(masks.get(cik, frozenset()) for cik in second.ciks))
                    add_masked(index_a2, second, record["text"], mask)
                    passages.add(second.doc, record["text"], mask)
            elif kind == "summary":
                summary = record
    if meta is None or summary is None:
        raise probe.Refused("input_missing", "the export holds no meta or no summary line: it was cut short")
    counted = {"roster": len(rosters), "story": stories, "filing": len(plain)}
    if summary.get("lines") != counted:
        raise probe.Refused("input_missing", f"the export counts {summary.get('lines')}, read {counted}")
    if not rosters or not plain:
        raise probe.Refused("input_missing", "the export holds no roster or no filing line")
    return {
        "meta": meta,
        "rosters": rosters,
        "filings": plain,
        "index": index,
        "filings_a2": masked,
        "index_a2": index_a2,
        "passages": passages,
    }


def masks_at(rosters: list[probe.Roster], at: int) -> dict[str, frozenset[str]]:
    roster = probe.roster_at(rosters, at)
    if roster is None:
        raise probe.Refused("input_missing", "no roster copy is visible at the export's instant")
    rows: dict[str, list] = collections.defaultdict(list)
    for cik, name, ticker, _exchange in roster.rows:
        rows[str(int(cik))].append((name, ticker))
    return {cik: name_runs(found) for cik, found in rows.items()}


def add_masked(index: probe.Index, filing: probe.Filing, text: str, mask: frozenset[str]) -> None:
    counted = masked_tokens(text, mask)
    doc = len(index.length)
    filing.doc = doc
    index.length.append(sum(counted.values()))
    index.filing.append(filing)
    for token in counted.keys() & index.vocabulary:
        index.posting.setdefault(token, array.array("I")).append(doc)
        index.tfs.setdefault(token, array.array("I")).append(counted[token])


# ---- the checks ------------------------------------------------------------------------------

A1_RATIO = 0.95
A1_SHARE = 0.90


def prepare(window: dict) -> dict:
    """Groups, first sightings and the queries each check needs, before any filing is read."""
    meta, stories = window["meta"], window["stories"]
    orders = meta["options"]
    groups = copy_groups(stories)
    firsts = []
    for group in groups:
        first = dict(group[0])
        first["group_id"] = first["story_id"]
        first["size"] = len(group)
        first["p"] = p_major_critical(first["answers"])
        first["e1"] = passes_e1(first["answers"])
        first["e1_025"] = passes_e1(first["answers"], E1_CUT_READ_BESIDE)
        first["g2"] = any(passes_g2(s["answers"], orders) for s in group)
        first["role"] = top_role(first["answers"], orders)
        firsts.append(first)
    vocabulary: set[str] = set()
    for first in firsts:
        if first["e1"]:
            first["query"] = probe.tokens_of(first["text"])
            vocabulary.update(first["query"])
    return {"groups": groups, "firsts": firsts, "vocabulary": vocabulary}


def a2_queries(firsts: list[dict], rosters: list[probe.Roster]) -> tuple[list[dict], dict, set[str]]:
    """Tagged `issuer_own` first sightings with an About paragraph, the issuer's names masked."""
    counts = {"issuer_own": 0, "one_company": 0, "no_about": 0, "queries": 0}
    queries, vocabulary = [], set()
    for first in firsts:
        if first["role"] != probe.ISSUER_OWN:
            continue
        counts["issuer_own"] += 1
        roster = probe.roster_at(rosters, first["t"])
        company = probe.resolve_story(first["text"], roster)
        if company["class"] != "one_company" or roster is None:
            continue
        counts["one_company"] += 1
        cik = company["ciks"][0]
        rows = [(name, ticker) for c, name, ticker, _ in roster.rows if str(int(c)) == cik]
        keys = {probe.name_key(name or "") for name, _ in rows} - {None}
        paragraph = next((p for p in (about_paragraph(first["text"], k) for k in sorted(keys)) if p), None)
        if paragraph is None:
            counts["no_about"] += 1
            continue
        query = masked_tokens(paragraph, name_runs(rows))
        counts["queries"] += 1
        queries.append({"group_id": first["group_id"], "t": first["t"], "cik": cik, "query": query})
        vocabulary.update(query)
    return queries, counts, vocabulary


def check_a1(firsts: list[dict], data: dict) -> dict:
    """Per E1 group: held corpus size ÷ visible corpus size at its first sighting's T."""
    chosen = sorted((f for f in firsts if f["e1"]), key=lambda f: f["t"])
    visible = probe.Corpus(data["index"], data["filings"], "visible")
    held = probe.Corpus(data["index"], data["filings"], "held")
    ratios, empty = [], 0
    for first in chosen:
        visible.advance(first["t"])
        held.advance(first["t"])
        if visible.size == 0:
            empty += 1
            ratios.append(0.0)
        else:
            ratios.append(held.size / visible.size)
    return {"visible_empty": empty, **a1_summary(ratios)}


def a1_summary(ratios: list[float]) -> dict:
    """The bar: median ≥ 0.95 AND at least 90% of groups ≥ 0.95."""
    at_bar = sum(1 for r in ratios if r >= A1_RATIO)
    median = statistics.median(ratios) if ratios else None
    share = at_bar / len(ratios) if ratios else None
    return {
        "groups": len(ratios),
        "median_ratio": median,
        "least_ratio": min(ratios, default=None),
        "groups_at_or_above_0_95": at_bar,
        "share_at_or_above_0_95": share,
        "deciles": deciles(ratios),
        "pass": median is not None and median >= A1_RATIO and share >= A1_SHARE,
    }


def deciles(values: list[float]) -> list[float] | None:
    if len(values) < 2:
        return None
    return [round(v, 4) for v in statistics.quantiles(values, n=10, method="inclusive")]


def check_a2(queries: list[dict], counts: dict, data: dict) -> dict:
    corpus = probe.Corpus(data["index_a2"], data["filings_a2"], "visible")
    by_cik: dict[str, list[probe.Filing]] = collections.defaultdict(list)
    for filing in data["filings_a2"]:
        for cik in filing.ciks:
            by_cik[cik].append(filing)
    whole, best, no_target = [], [], 0
    for query in sorted(queries, key=lambda q: q["t"]):
        corpus.advance(query["t"])
        target = corpus.docs_of({query["cik"]}, by_cik)
        if not target:
            no_target += 1
            continue
        _, ranked = corpus.search(query["query"], query["t"], [])
        whole.append(next((n + 1 for n, doc in enumerate(ranked) if doc in target), None))
        ranked = data["passages"].search(query["query"], corpus)
        best.append(next((n + 1 for n, doc in enumerate(ranked) if doc in target), None))
    return {**counts, "no_target": no_target, "scored": len(whole), "whole_section": ranks(whole), "best_passage": ranks(best)}


def ranks(found: list[int | None]) -> dict:
    scored = [r for r in found if r is not None]
    n = len(found)
    return {
        "rank_1": sum(1 for r in scored if r == 1),
        "top_10": sum(1 for r in scored if r <= probe.TOP),
        "recall_at_10": round(sum(1 for r in scored if r <= probe.TOP) / n, 4) if n else None,
        "unscored": n - len(scored),
        "median_rank": statistics.median(scored) if scored else None,
    }


def check_a3(firsts: list[dict], rosters: list[probe.Roster], labels: dict | None) -> tuple[dict, list[dict]]:
    flags = []
    keys_of: dict[int, dict] = {}
    for first in (f for f in firsts if f["e1"]):
        roster = probe.roster_at(rosters, first["t"])
        if roster is None:
            continue
        keys = keys_of.setdefault(id(roster), flag_keys(roster))
        names = {str(int(c)): name for c, name, _, _ in roster.rows}
        for cik in sorted(named_ciks(first["text"], keys), key=int):
            flags.append({"group_id": first["group_id"], "cik": cik, "name": names[cik], "digest": a3_digest(first["group_id"], cik)})
    drawn = sorted(flags, key=lambda flag: flag["digest"])[:A3_DRAW]
    result = {
        "flags": len(flags),
        "groups_flagged": len({flag["group_id"] for flag in flags}),
        "drawn": len(drawn),
        "labelled": None,
        "precision": None,
        "may_exclude": None,
    }
    if labels is not None:
        wanted = {(flag["group_id"], flag["cik"]) for flag in drawn}
        if set(labels) != wanted:
            raise probe.Refused("a3_labels_mismatch", f"{len(labels)} labels for {len(wanted)} drawn flags, not the same set")
        named = sum(1 for verdict in labels.values() if verdict == "named")
        result.update({"labelled": len(labels), "precision": round(named / len(labels), 4), "may_exclude": named / len(labels) >= A3_BAR})
    return result, drawn


def check_a4(stories: list[dict], groups: list[list[dict]], firsts: list[dict]) -> dict:
    joined = [group for group in groups if len(group) > 1]
    inside = sum(len(group) for group in joined)
    languages = collections.Counter(language(first["text"]) for first in firsts)
    return {
        "stories": len(stories),
        "groups": len(groups),
        "stories_in_groups": inside,
        "groups_of_two_or_more": len(joined),
        "redundant_share": round((inside - len(joined)) / len(stories), 4),
        "first_sighting_language": dict(languages.most_common()),
    }


def check_a5(firsts: list[dict], data: dict) -> dict:
    """Trial 0's controls over the story-text search of every E1 first sighting, both rungs."""
    chosen = sorted((f for f in firsts if f["e1"]), key=lambda f: f["t"])
    by_cik: dict[str, list[probe.Filing]] = collections.defaultdict(list)
    for filing in data["filings"]:
        for cik in filing.ciks:
            by_cik[cik].append(filing)
    searched = []
    for first in chosen:
        searched.append(
            {
                "story_id": first["group_id"],
                "t": first["t"],
                "text": first["text"],
                "query": first["query"],
                "company": probe.resolve_story(first["text"], probe.roster_at(data["rosters"], first["t"])),
            }
        )
    control = {"late_plants": 0, "late_admitted": 0, "late_returned": 0, "late_sections": 0}
    control.update({"twins": 0, "twins_alone": 0, "twin_ranks": []})
    probe.search_all(data["index"], data["filings"], by_cik, searched, control)
    leaked = control["late_returned"] + control["late_sections"]
    control["void"] = leaked > 0 or any(rank != 1 for rank in control["twin_ranks"])
    return control


def stratum_of(first: dict) -> str:
    """Trial B's stratum of a first sighting; G2 not E1 is counted beside it, not instead of it."""
    if first["e1"]:
        return "E1 and G2" if first["g2"] else "E1 not G2"
    return "outside E1, issuer_own" if first["role"] == probe.ISSUER_OWN else "outside E1, not issuer_own"


def strata(firsts: list[dict]) -> dict:
    cells = collections.Counter()
    for first in firsts:
        cells[stratum_of(first)] += 1
        if not first["e1"]:
            cells["G2 not E1"] += first["g2"]
        cells["not_answered"] += first["p"] is None
        cells["E1 at 0.25"] += first["e1_025"]
    return dict(sorted(cells.items()))


def read_labels(path: str | None) -> dict | None:
    if path is None:
        return None
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    labels = {}
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) != 3 or fields[2] not in A3_VERDICTS:
                raise probe.Refused("input_unparseable", "an A-3 label line is not group_id, cik, named|not_named")
            labels[(fields[0], str(int(fields[1])))] = fields[2]
    return labels


def trial_a(window: dict, census_path: str, labels: dict | None) -> tuple[dict, list[dict]]:
    prepared = prepare(window)
    firsts = prepared["firsts"]
    # Rosters arrive before filings in an export, but A-2's vocabulary must exist before its index.
    rosters = read_rosters(census_path)
    queries, counts, vocabulary_a2 = a2_queries(firsts, rosters)
    data = read_census(census_path, prepared["vocabulary"], vocabulary_a2)
    at = probe.micros(data["meta"]["at"])
    last = max(story["t"] for story in window["stories"])
    if at < last:
        raise probe.Refused("census_before_window", f"the export's instant {data['meta']['at']} is before the window's last story")
    a3, drawn = check_a3(firsts, data["rosters"], labels)
    control = check_a5(firsts, data)
    result = {
        "schema": SCHEMA,
        "registration": REGISTRATION,
        "window": {key: window["meta"][key] for key in ("from", "to", "question_version")},
        "census": {key: data["meta"].get(key) for key in ("at", "exported_at", "extract_version")},
        "strata": strata(firsts),
        "a1": check_a1(firsts, data),
        "a2": check_a2(queries, counts, data),
        "a3": a3,
        "a4": check_a4(window["stories"], prepared["groups"], firsts),
        "a5": control,
    }
    by_group = {first["group_id"]: first for first in firsts}
    draw = [
        {"group_id": flag["group_id"], "cik": flag["cik"], "name": flag["name"], "observed_at": by_group[flag["group_id"]]["observed_at"], "text": by_group[flag["group_id"]]["text"]}
        for flag in drawn
    ]
    return result, draw


def read_rosters(path: str) -> list[probe.Roster]:
    if not os.path.exists(path):
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    rosters = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            if line.startswith('{"type": "roster"'):
                rosters.append(probe.Roster(json.loads(line)))
            elif line.startswith('{"type": "filing"'):
                break
    return rosters


# ---- rendering -------------------------------------------------------------------------------


def render_human(result: dict) -> str:
    out = [f"window {result['window']['from']} .. {result['window']['to']}; census at {result['census']['at']}\n"]
    out.append(probe.table("strata (first sighting)", ["stratum", "groups"], [[k, v] for k, v in result["strata"].items()]))
    a1 = result["a1"]
    rows = [[k, a1[k]] for k in ("groups", "visible_empty", "median_ratio", "least_ratio", "groups_at_or_above_0_95", "share_at_or_above_0_95", "pass")]
    out.append(probe.table("A-1 held ÷ visible corpus size, E1 groups", ["measure", "value"], rows))
    a2 = result["a2"]
    rows = [[arm] + [a2[arm][k] for k in ("rank_1", "top_10", "recall_at_10", "unscored", "median_rank")] for arm in ("whole_section", "best_passage")]
    title = f"A-2 known item: {a2['scored']} scored of {a2['queries']} queries ({a2['no_target']} no target, {a2['no_about']} no About)"
    out.append(probe.table(title, ["arm", "rank1", "top10", "recall@10", "unscored", "median"], rows))
    a3 = result["a3"]
    out.append(probe.table("A-3 named flag", ["measure", "value"], [[k, v] for k, v in a3.items()]))
    a4 = result["a4"]
    rows = [[k, a4[k]] for k in ("stories", "groups", "stories_in_groups", "groups_of_two_or_more", "redundant_share")]
    out.append(probe.table("A-4 grouping", ["measure", "value"], rows))
    out.append(probe.table("A-4 first-sighting language", ["language", "groups"], list(a4["first_sighting_language"].items())))
    c = result["a5"]
    ranks_seen = collections.Counter(c["twin_ranks"])
    out.append(
        f"A-5 controls: late plants {c['late_plants']}, admitted {c['late_admitted']}, returned {c['late_returned']}; "
        f"late real sections {c['late_sections']}; twins {c['twins']} ({c['twins_alone']} alone), ranks {dict(ranks_seen)}; void {c['void']}\n"
    )
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="trial_a.py", description=__doc__.splitlines()[0])
    parser.add_argument("window", help="the NDJSON file window.py wrote")
    parser.add_argument("census", help="the NDJSON file export.py wrote, at an instant after the window's last story")
    parser.add_argument("--a3-draw", help="a local NDJSON file to write the drawn A-3 flags into, story text included")
    parser.add_argument("--a3-labels", help="TSV of group_id, cik, named|not_named for every drawn flag")
    parser.add_argument("--format", choices=("human", "json"), default="human")
    parser.add_argument("--json", action="store_const", const="json", dest="format")
    args = parser.parse_args(argv)
    try:
        result, draw = trial_a(read_window(args.window), args.census, read_labels(args.a3_labels))
    except probe.Refused as why:
        error = {"code": why.code, "message": str(why), "retryable": False, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status
    if args.a3_draw:
        with open(args.a3_draw, "w", encoding="utf-8") as out:
            out.writelines(json.dumps(line) + "\n" for line in draw)
    result["exit"] = probe.EXIT_CONTROL if result["a5"]["void"] else probe.EXIT_OK
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n" if args.format == "json" else render_human(result))
    return result["exit"]


if __name__ == "__main__":
    raise SystemExit(main())
