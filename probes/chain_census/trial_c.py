"""Trial C of the linking trials: stages 2, 3 and 4 on one group list, as a dry run or a paid run.

Rules: docs/design/architecture.md section 3.5, "Linking trials A-D", Trial C, and the stage-2 design
it registers (`ripple-category/3`; checks 0-8). Built before R-1 under the owner's answer 13 of
2026-12-10: not merged, and no paid call before R-1 passes or the owner's E1 is chosen (answers 85.5,
88.6), which `trial_c_store.authorise` holds. Without `--send` nothing leaves the machine and no store
is opened. `trial_c.py groups` writes the group list from Trial B2's panel; `trial_c.py lost-filers`
counts per group the filers a late export lost (offline, 0 USD); `trial_c.py route-price` reads the
stage-2 route's listed prices with no key (answer 89.1); `trial_c.py bars` reads L1-L11 offline
(`trial_c_bars.py`); `trial_c.py expand` asks S1's query expansion (`trial_c_expand.py`, answer 94.1),
read by a dry run's `--expansion` beside `--lead`; `trial_c.py class-phrase` asks search-loop candidate c3's class
phrase (`trial_c_class.py`), read by a dry run's `--fill` beside `--fold-ies`; `trial_c.py pick` asks search-loop
idea R1's pick over a dry run's `--pick-pool` (`trial_c_pick.py`), read back by a dry run's `--pick`;
`kind-replay`, `read-batches`, `read-check`, `read-picks`, `arm-pairs` and `arm-rule` serve Trial B2's search arms R2, R3, R5 and
R6 (`trial_c_arms.py`). Stdlib only.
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
import pathlib
import re
import stat
import sys
import time
import unicodedata
import urllib.robotparser

import probe
import trial_a
import trial_b
import trial_c_store as store_mod

SCHEMA = "chain_census.trial_c/1"
GROUPS_SCHEMA = "chain_census.trial_c.groups/1"
EXTRACT_VERSION = "9e03a3d0c4a3da6340b895b844044c2ebef10eb8cd90779753df9ba8f35fd51e"
MAX_GROUPS = 60
LABELS = ("category", "not_category")
EXIT_STOPPED = 8
# Amendment 2026-12-17 row 21 (4), answer 86: below 20 F-5 events every result is marked.
MIN_EVENTS = 20
SMALL_SAMPLE = "too small a sample"

# Sealed files this trial may read: the seal file's own sha256, as the registration records it.
REGISTERED_PROMPTS = {"ripple-category/3": "537333ee5e804c8d3a64eb0eb31e3d37c6ac0dcb75b5c2f6249b04776d92bd73"}
# `None`: registered by name; its loader seal's sha256 is recorded once the seal exists. Answers 88.1-88.2:
# ripple-link/4's bytes plus answer 71's `passage_kind` wording, question_version 78b118d4…, sealed 2026-12-17.
REGISTERED_QUESTIONS: dict[str, str | None] = {"ripple-link/5": "8936860d023505bf7ca4f97e77a7dacaa360260dc36bd32e7a346827c3ea37e8"}
PROMPT_FILES = ("system.txt", "user.txt")
PAIR_LINE = "system.txt+user.txt"
PLACEHOLDER = "{state}"
SEAL_LINE = re.compile(r"^([0-9a-f]{64})  (\S+)")

# ---- stage 2 (STAGE2-FINAL sections 1, 2.4, 2.5) ----------------------------------------------

STAGE2_MODEL = "deepseek/deepseek-v4.1-flash-20260910"
# Answer 89.5: the endpoint the route list read 2026-12-17T15:17:32Z lists under this tag, at this price.
# `provider.order` naming a tag is not verified at 0 USD; a refused body fails and stops on `three_failed`.
STAGE2_PROVIDER = "Wafer"
STAGE2_TAG = "wafer/us"
STAGE2_INPUT_PRICE = 50_000
STAGE2_OUTPUT_PRICE = 480_000
STAGE2_TEMPERATURE = 0.7
STAGE2_MAX_TOKENS = 1_000
STAGE2_DRAWS = 2
PROVIDER_MAX_BYTES = 64
STATE_LIMIT = 13_000
STORY_MARKER = "STORY>>>"
UNPINNED = "unpinned"
TEXT_MAX = 300
KEYWORDS_MIN, KEYWORDS_MAX = 5, 15
KEYWORD_CHARS, KEYWORD_RUNS = 40, 4
NAME_ONE_RUN_MIN = 4
SIGN_WORDS = re.compile(
    r"\b(rise|rises|rising|risen|rose|fall|falls|falling|fallen|fell|benefit|benefits|benefited|benefitted|"
    r"benefiting|benefitting|hurt|hurts|hurting|gain|gains|gained|gaining|loss|losses|boost|boosts|boosted|"
    r"boosting|threat|threats|opportunity|opportunities)\b"
)

# ---- stage 3 (FINAL section 4.3, STAGE2-FINAL section 3) --------------------------------------

TOP = 10
NEAR = (40, 45)
CONTROL_SEED = "link-control/1:"
# `story_names` (answer 93.1): A-3's flag read 0.36 precision, 59 of its 63 `no` a common word or phrase
# equal to the key (2026-12-15), so a one-run name needs one of these forms after it, legal words allowed
# between; `co`, `company`, `group`, `holdings` alone do not count.
STORY_NAME_RUNS = 2
CORPORATE_FORMS = ("inc", "incorporated", "corp", "corporation", "ltd", "limited", "plc", "llc")
# Answer 94.1, S1 of the search plan (section 3): a section's first 500 tokens scored as a second BM25
# field with its own df and mean length, added at weight 1. Fixed before any run, never tuned.
LEAD_TOKENS = 500
# Search loop `search-loop/RULE.md` (2026-12-19): a token ending in `ie` of at least this many runes folds to stem + `y`.
IES_MIN = 4
LEAD_WEIGHT = 1.0
# ---- stage 4 (FINAL section 4.4, v1 section 4.3) ----------------------------------------------

STAGE4_MODEL = "typesafe/jev-1.13-20260917"
STAGE4_INPUT_PRICE = 42_000
STAGE4_CEILING = 1_504
STAGE4_STORY_BYTES = 6_000
QUESTIONS_SCHEMA = "modelgate.questions/1"
MAX_QUESTIONS_BYTES = 22_600
# The passage is sent as written, yet its heading keeps the bytes mask_worth/2's unmasked arm measured
# (architecture section 3.5, amended 2026-12-12 (3), row 9); answer 88.2 keeps it in ripple-link/5.
STATE_HEADINGS = (
    "Category of companies:\n",
    "\n\nPassage of one company's annual report (its names written as \"[COMPANY]\" and every web or mail address as \"https://example.com\"):\n",
    "\n\nNews story (its first 6,000 bytes):\n",
)
# The seal of a question document names the passage heading it is sent under.
HEADING_FILE = "heading-a-as-measured.txt"
VERDICT_READS = {
    "passage_kind": ("business_description",),
    "company_in_category": ("sells_it_today", "develops_not_yet_sold", "buys_or_uses_it"),
    "event_concerns_business": ("directly", "through_its_category"),
}
NARROW = ("sells_it_today",)
REUSABLE = ("linked", "not_linked", "bad_passage")
ARMS = ("category", "near_negative", "random_control")
# The link of a run: stage 4's verdict, or the rank rule (no stage 4): the top RANK_K of each category's
# stage-3 ranking, k fixed before any rerun (chain iteration 1, change 1; chain v2 of answer 93.1); the top
# RANK_REPORTED_K is printed only.
LINK_MODES = ("stage4", "rank")
RANK_K, RANK_REPORTED_K = 1, 2
# ---- the verdict memory (D5) ------------------------------------------------------------------

CACHE_JACCARD = 0.3
CACHE_SHARED = 6
CACHE_SPAN_US = 7 * 86_400 * 1_000_000

US_PER_MTOK = 1_000_000


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---- sealed files ----------------------------------------------------------------------------


def read_seal(path: str, registry: dict[str, str | None], kind: str) -> tuple[str, dict[str, str], pathlib.Path]:
    """The seal's name and file hashes, refused unless its own sha256 is the registered one."""
    seal = pathlib.Path(path)
    if not seal.is_file():
        raise probe.Refused(f"{kind}_unsealed", f"{path}: no seal file", probe.EXIT_ABSENT)
    raw = seal.read_bytes()
    lines = raw.decode("utf-8", errors="replace").splitlines()
    name = lines[0].removesuffix(" seal") if lines and lines[0].endswith(" seal") else None
    if name is None or not any(line.startswith("sealed_at_utc ") for line in lines):
        raise probe.Refused(f"{kind}_unsealed", f"{path} is not a seal: no name line or no sealed_at_utc line")
    if name not in registry:
        raise probe.Refused(f"{kind}_unregistered", f"{name} is not registered for Trial C")
    if registry[name] is None:
        raise probe.Refused(f"{kind}_unsealed", f"{name} is registered, but no seal of it is recorded yet")
    if digest(raw) != registry[name]:
        raise probe.Refused(f"{kind}_mismatch", f"the seal of {name} is not the registered one")
    hashes = {m.group(2): m.group(1) for m in map(SEAL_LINE.match, lines) if m}
    return name, hashes, seal.parent


def sealed_bytes(folder: pathlib.Path, file: str, hashes: dict[str, str], kind: str) -> bytes:
    path = folder / file
    if file not in hashes or not path.is_file():
        raise probe.Refused(f"{kind}_mismatch", f"{file}: not named by the seal or not beside it")
    if path.stat().st_mode & (stat.S_IWUSR | stat.S_IWGRP | stat.S_IWOTH):
        raise probe.Refused(f"{kind}_unsealed", f"{file} is writable: a sealed file has its write bits removed")
    data = path.read_bytes()
    if digest(data) != hashes[file]:
        raise probe.Refused(f"{kind}_mismatch", f"{file} has another sha256 than its seal names")
    return data


def load_prompt(seal_path: str, registry: dict[str, str | None] | None = None) -> dict:
    name, hashes, folder = read_seal(seal_path, REGISTERED_PROMPTS if registry is None else registry, "prompt")
    system, user = (sealed_bytes(folder, file, hashes, "prompt") for file in PROMPT_FILES)
    if digest(system + user) != hashes.get(PAIR_LINE):
        raise probe.Refused("prompt_mismatch", "system.txt then user.txt is not the sealed pair")
    if user.decode("utf-8").count(PLACEHOLDER) != 1:
        raise probe.Refused("prompt_mismatch", f"user.txt must hold {PLACEHOLDER} exactly once")
    return {"name": name, "system": system.decode("utf-8"), "user": user.decode("utf-8"), "pair_sha256": hashes[PAIR_LINE]}


def quoted(text: str) -> str:
    """A JSON string as serde_json writes it: non-ASCII kept, control characters escaped."""
    return json.dumps(text, ensure_ascii=False)


def encode_questions(questions: list[dict]) -> str:
    """modelgate's `question::encode`, byte for byte: per id its type, instructions and criteria."""
    parts = []
    for question in questions:
        criteria = ",".join(f"{quoted(o['id'])}:{quoted(o['description'])}" for o in question["options"])
        parts.append(
            f"{quoted(question['id'])}:{{\"type\":{quoted(question['type'])},"
            f"\"instructions\":{quoted(question['instructions'])},\"criteria\":{{{criteria}}}}}"
        )
    return "{" + ",".join(parts) + "}"


def load_questions(seal_path: str, registry: dict[str, str | None] | None = None) -> dict:
    """The stage-4 question document: sealed, modelgate's schema, and the options the verdict reads."""
    name, hashes, folder = read_seal(seal_path, REGISTERED_QUESTIONS if registry is None else registry, "questions")
    files = [file for file in hashes if file.endswith(".json")]
    files = [file for file in files if "/" not in file] or files
    if len(files) != 1:
        raise probe.Refused("questions_mismatch", "the seal must name one .json question document beside it, or else one below it")
    doc = json.loads(sealed_bytes(folder, files[0], hashes, "questions"))
    if doc.get("schema") != QUESTIONS_SCHEMA or doc.get("name") != name:
        raise probe.Refused("questions_mismatch", f"the document is not a {QUESTIONS_SCHEMA} file named {name}")
    if sealed_bytes(folder, HEADING_FILE, hashes, "questions") != STATE_HEADINGS[1].encode():
        raise probe.Refused("questions_mismatch", f"{HEADING_FILE} is not the passage heading this code sends")
    orders = {q["id"]: [o["id"] for o in q["options"]] for q in doc["questions"]}
    for question, needed in VERDICT_READS.items():
        if question not in orders or not set(needed) <= set(orders[question]):
            raise probe.Refused("questions_mismatch", f"the document lacks {question} or an option the verdict reads")
    wire = encode_questions(doc["questions"])
    if len(wire.encode()) > MAX_QUESTIONS_BYTES:
        raise probe.Refused("questions_mismatch", f"the encoded questions exceed {MAX_QUESTIONS_BYTES} bytes")
    return {"name": name, "wire": wire, "wire_sha256": digest(wire.encode()), "orders": orders}


# ---- stage 2: the request ----------------------------------------------------------------------


def response_format(prompt_name: str) -> dict:
    """STAGE2-FINAL section 2.4: strict, with no length or count keyword; code checks every limit."""
    category = {
        "type": "object",
        "additionalProperties": False,
        "required": ["text", "keywords"],
        "properties": {"text": {"type": "string"}, "keywords": {"type": "array", "items": {"type": "string"}}},
    }
    schema = {
        "type": "object",
        "additionalProperties": False,
        "required": ["answer", "categories"],
        "properties": {
            "answer": {"type": "string", "enum": ["no_category", "category"]},
            "categories": {"type": "array", "items": category},
        },
    }
    name = re.sub(r"[^a-z0-9]+", "_", prompt_name.lower())
    return {"type": "json_schema", "json_schema": {"name": name, "strict": True, "schema": schema}}


def stage2_body(prompt: dict, state: str, provider: str) -> bytes:
    body = {
        "model": STAGE2_MODEL,
        "messages": [
            {"role": "system", "content": prompt["system"]},
            {"role": "user", "content": prompt["user"].replace(PLACEHOLDER, state)},
        ],
        "temperature": STAGE2_TEMPERATURE,
        "max_tokens": STAGE2_MAX_TOKENS,
        "response_format": response_format(prompt["name"]),
        "reasoning": {"enabled": False},
        "provider": {
            "order": [provider],
            "allow_fallbacks": False,
            "require_parameters": True,
            "max_price": {"prompt": STAGE2_INPUT_PRICE / US_PER_MTOK, "completion": STAGE2_OUTPUT_PRICE / US_PER_MTOK},
        },
        "usage": {"include": True},
    }
    return json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode()


def stage2_worst(body: bytes) -> int:
    """Every body byte an input token at the input price, plus `max_tokens` at the output price."""
    return math.ceil(len(body) * STAGE2_INPUT_PRICE / US_PER_MTOK) + math.ceil(STAGE2_MAX_TOKENS * STAGE2_OUTPUT_PRICE / US_PER_MTOK)


def stage2_ceiling(prompt: dict) -> int:
    """The worst case of the largest legal call: the prompt's body with an empty state and a 64-byte
    provider, plus the 13,000-byte state budget. A longer body, such as a state whose JSON escapes
    take it past the budget, is refused before any row is written."""
    fixed = stage2_body(prompt, "", "p" * PROVIDER_MAX_BYTES)
    return stage2_worst(fixed + b" " * STATE_LIMIT)


def stage4_worst(body: bytes) -> int:
    """modelgate's `cap::worst_case`: bytes × input price, rounded up."""
    return math.ceil(len(body) * STAGE4_INPUT_PRICE / US_PER_MTOK)


def request_key(stage: str, body: bytes, draw: int) -> str:
    """Two draws send the same bytes, so the draw is part of the key."""
    return digest(f"trial-c/1:{stage}:{digest(body)}:{draw}".encode())


# ---- stage 2: reading the answer (checks 1-8) --------------------------------------------------


def fold(text: str) -> str:
    return "".join(c for c in unicodedata.normalize("NFKD", text) if not unicodedata.combining(c))


def runs_of(text: str) -> list[str]:
    return probe.RUN.findall(text.lower())


def name_key(name: str) -> tuple[str, ...] | None:
    """A full name, legal words dropped: kept at 2 or more runs, or 1 run of 4 or more characters."""
    runs = tuple(run for run in runs_of(name) if run not in probe.LEGAL)
    if len(runs) >= 2 or (len(runs) == 1 and len(runs[0]) >= NAME_ONE_RUN_MIN):
        return runs
    return None


def keys_by_first(names) -> dict[str, set[tuple[str, ...]]]:
    keys: dict[str, set] = collections.defaultdict(set)
    for name in names:
        key = name_key(name or "")
        if key is not None:
            keys[key[0]].add(key)
    return keys


def holds_key(text: str, keys: dict[str, set[tuple[str, ...]]]) -> list[str]:
    runs = runs_of(text)
    return sorted(
        " ".join(key) for n, run in enumerate(runs) for key in keys.get(run, ()) if tuple(runs[n : n + len(key)]) == key
    )


def model_content(body: bytes) -> tuple[str | None, str | None]:
    """(drop code, content) of an OpenRouter chat answer: checks 2 and 3 up to the parse."""
    try:
        choice = json.loads(body)["choices"][0]
        message = choice["message"]
    except (ValueError, KeyError, IndexError, TypeError, RecursionError):
        return "unparseable", None
    if not isinstance(message, dict):
        return "unparseable", None
    if message.get("refusal") or choice.get("finish_reason") == "content_filter":
        return "refused", None
    if choice.get("finish_reason") == "length" or not isinstance(message.get("content"), str):
        return "unparseable", None
    return None, message["content"]


def schema_ok(answer) -> bool:
    if not isinstance(answer, dict) or set(answer) != {"answer", "categories"}:
        return False
    categories = answer["categories"]
    if answer["answer"] not in ("no_category", "category") or not isinstance(categories, list):
        return False
    for category in categories:
        if not isinstance(category, dict) or set(category) != {"text", "keywords"}:
            return False
        if not isinstance(category["text"], str) or not isinstance(category["keywords"], list):
            return False
        if not all(isinstance(word, str) for word in category["keywords"]):
            return False
    return (answer["answer"] == "category") == (1 <= len(categories) <= 2) and (answer["answer"] == "no_category") == (not categories)


def limited(category: dict) -> dict | None:
    """Check 5: folded to ASCII, then the limits; None when one is broken."""
    text = fold(category["text"])
    words, seen = [], set()
    for word in (fold(w).strip() for w in category["keywords"]):
        if word.lower() not in seen:
            seen.add(word.lower())
            words.append(word)
    pieces = [text, *words]
    if len(text) > TEXT_MAX or not KEYWORDS_MIN <= len(words) <= KEYWORDS_MAX:
        return None
    if any(len(w) > KEYWORD_CHARS or not 1 <= len(runs_of(w)) <= KEYWORD_RUNS for w in words):
        return None
    if any(c.isalpha() and not c.isascii() for piece in pieces for c in piece):
        return None
    return {"text": text, "keywords": words}


def read_stage2(outcome: str, body: bytes, protected: dict, roster_keys: dict) -> dict:
    """Checks 1-8 of STAGE2-FINAL section 2.5 over a stored answer; the bytes stay the record."""
    if outcome != "ok":
        return {"outcome": "failed" if outcome == "failed" else "unparseable", "categories": []}
    drop, content = model_content(body)
    if drop:
        return {"outcome": drop, "categories": []}
    try:
        answer = json.loads(content)
    except (ValueError, RecursionError):
        return {"outcome": "unparseable", "categories": []}
    if not isinstance(answer, dict):
        return {"outcome": "unparseable", "categories": []}
    if not schema_ok(answer):
        return {"outcome": "schema_violation", "categories": []}
    checked = [limited(category) for category in answer["categories"]]
    if any(category is None for category in checked):
        return {"outcome": "schema_violation", "categories": []}
    kept, removed = [], []
    for category in checked:
        words = [w for w in category["keywords"] if not holds_key(w, protected)]
        removed.extend(w for w in category["keywords"] if w not in words)
        if not holds_key(category["text"], protected) and len(words) >= KEYWORDS_MIN:
            kept.append({"text": category["text"], "keywords": words})
    if checked and not kept:
        return {"outcome": "names_a_company", "categories": [], "removed_keywords": removed}
    for category in kept:
        category["roster_name_hits"] = sorted({hit for piece in (category["text"], *category["keywords"]) for hit in holds_key(piece, roster_keys)})
        category["sign_words"] = len(SIGN_WORDS.findall(" ".join((category["text"], *category["keywords"])).lower()))
    return {"outcome": "ok", "categories": kept, "removed_keywords": removed, "removed_categories": len(checked) - len(kept)}


# ---- stage 3: the register on the held rung ------------------------------------------------------


def fold_ies(counted: collections.Counter) -> collections.Counter:
    """A token of at least `IES_MIN` runes ending in `ie` becomes its stem + `y` (`therapie` -> `therapy`)."""
    merged: collections.Counter = collections.Counter()
    for token, n in counted.items():
        merged[token[:-2] + "y" if len(token) >= IES_MIN and token.endswith("ie") else token] += n
    return merged


class FullIndex(probe.Index):
    """Whole sections with every token posted: stage-2 keywords are unknown until stage 2 answers. With
    `lead`, each section's first `LEAD_TOKENS` tokens are posted again as a field of their own; with `fold`,
    every token is folded by `fold_ies`."""

    def __init__(self, vocabulary: set[str], lead: bool = False, fold: bool = False):
        super().__init__(vocabulary)
        self.lead = probe.Index(set()) if lead else None
        self.fold = fold

    def add(self, filing: probe.Filing, text: str) -> None:
        counted = tokens(self, text)
        doc = len(self.length)
        filing.doc = doc
        self.length.append(sum(counted.values()))
        self.filing.append(filing)
        post(self, doc, counted)
        if self.lead is not None:
            lead = fold_ies(lead_of(text)) if self.fold else lead_of(text)
            self.lead.length.append(sum(lead.values()))
            post(self.lead, doc, lead)


def tokens(index: probe.Index, text: str) -> collections.Counter:
    """`probe.tokens_of`, folded when the index was built folded, so a query meets the index's own tokens."""
    counted = probe.tokens_of(text)
    return fold_ies(counted) if getattr(index, "fold", False) else counted


def post(index: probe.Index, doc: int, counted: collections.Counter) -> None:
    for token, tf in counted.items():
        index.posting.setdefault(token, array.array("I")).append(doc)
        index.tfs.setdefault(token, array.array("I")).append(tf)


def lead_of(text: str) -> collections.Counter:
    """The section's first `LEAD_TOKENS` runs, counted as `probe.tokens_of` counts a whole section."""
    return probe.tokens_of(" ".join(probe.RUN.findall(text.lower())[:LEAD_TOKENS]))


def read_register(path: str, lead: bool = False, fold: bool = False) -> dict:
    """Rosters and filings of the export Trial C reads (amendment (3), decisions 3 and 8)."""
    if not pathlib.Path(path).is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    meta, rosters, filings, summary, stories, offset = None, [], [], None, 0, 0
    index = FullIndex(set(), lead, fold)
    with open(path, "rb") as handle:
        for line in handle:
            record = json.loads(line)
            kind = record.get("type")
            if kind == "meta":
                if record.get("schema") != probe.EXPORT_SCHEMA:
                    raise probe.Refused("input_schema_mismatch", f"export schema {record.get('schema')!r}")
                if record.get("extract_version") != EXTRACT_VERSION:
                    raise probe.Refused("extract_version_mismatch", f"the export reads cut {str(record.get('extract_version'))[:8]}, not cut v3")
                meta = record
            elif kind == "roster":
                rosters.append(probe.Roster(record))
            elif kind == "story":
                stories += 1
            elif kind == "filing":
                filing = probe.Filing(record)
                filing.offset = offset
                filing.hashed = bool(record.get("text_sha256"))
                filings.append(filing)
                if filing.candidate and record.get("text") is not None:
                    index.add(filing, record["text"])
            elif kind == "summary":
                summary = record
            offset += len(line)
    if meta is None or summary is None:
        raise probe.Refused("input_missing", "the export holds no meta or no summary line: it was cut short")
    if summary.get("lines") != {"roster": len(rosters), "story": stories, "filing": len(filings)}:
        raise probe.Refused("input_missing", f"the export counts {summary.get('lines')}, read otherwise")
    if not rosters or not filings:
        raise probe.Refused("input_missing", "the export holds no roster or no filing line")
    return {"meta": meta, "at": probe.micros(meta["at"]), "rosters": rosters, "filings": filings, "index": index, "path": path}


def section_text(register: dict, filing: probe.Filing) -> str:
    with open(register["path"], "rb") as handle:
        handle.seek(filing.offset)
        return json.loads(handle.readline())["text"]


def ranked(corpus: probe.Corpus, query: collections.Counter, t: int) -> list[str]:
    """CIKs in BM25 order on the corpus at `t`; ties go to the lower CIK (probe.Corpus.search)."""
    _size, docs = corpus.search(query, t, [])
    return [corpus.index.filing[doc].lowest for doc in docs]


def field_scores(corpus: probe.Corpus, index: probe.Index, query: collections.Counter) -> dict[int, float]:
    """BM25 of `probe.Corpus.search` over one field of the admitted documents: df and mean length of that field."""
    eligible, length = corpus.eligible, index.length
    if corpus.size == 0:
        return {}
    mean = sum(n for doc, n in enumerate(length) if eligible[doc]) / corpus.size
    scores: dict[int, float] = collections.defaultdict(float)
    for token in query:
        hits = [(d, tf) for d, tf in zip(index.posting.get(token, ()), index.tfs.get(token, ())) if eligible[d]]
        if not hits:
            continue
        rarity = probe.idf(corpus.size, len(hits))
        for doc, tf in hits:
            scores[doc] += rarity * probe.weight(tf, length[doc], mean)
    return scores


def lead_ranked(corpus: probe.Corpus, query: collections.Counter) -> list[str]:
    """CIKs by whole-section BM25 plus `LEAD_WEIGHT` × lead-field BM25 (answer 94.1); ties to the lower CIK."""
    whole, lead = field_scores(corpus, corpus.index, query), field_scores(corpus, corpus.index.lead, query)
    total = {doc: whole.get(doc, 0.0) + LEAD_WEIGHT * lead.get(doc, 0.0) for doc in whole.keys() | lead.keys()}
    order = sorted(total, key=lambda doc: (-total[doc], int(corpus.index.filing[doc].lowest)))
    return [corpus.index.filing[doc].lowest for doc in order]


def by_cik(ciks: set[str]) -> list[str]:
    return sorted(ciks, key=int)


def story_name_keys(roster: probe.Roster) -> tuple[dict[str, dict[tuple[str, ...], set[str]]], dict[str, set[str]]]:
    """For `story_names`. Keys (first run → key → CIKs) of a name with 2 or more runs once legal words are
    dropped: those runs, and the name as written without its leading and trailing legal words (`Bank of
    America`). One run left: run → CIKs, counted by `story_named` only before a corporate form."""
    keys: dict = collections.defaultdict(lambda: collections.defaultdict(set))
    one_run: dict[str, set[str]] = collections.defaultdict(set)
    for cik, name, _ticker, _exchange in roster.rows:
        written = runs_of(name or "")
        inner = [n for n, run in enumerate(written) if run not in probe.LEGAL]
        runs = tuple(written[n] for n in inner)
        if len(runs) >= STORY_NAME_RUNS:
            for key in {runs, tuple(written[inner[0] : inner[-1] + 1])}:
                keys[key[0]][key].add(str(int(cik)))
        elif runs:
            one_run[runs[0]].add(str(int(cik)))
    return keys, one_run


def capital_runs(text: str) -> list[tuple[str, bool]]:
    """`runs_of(text)`, each with whether it, or the first run of its whitespace-separated word, starts with a
    character not written in lower case in `text`: the `s` of `Macy's` follows `Macy`, `ADR` of `plc/ADR` is its own."""
    origin = [n for n, char in enumerate(text) for _ in char.lower()]
    cased: list[tuple[str, bool]] = []
    word, after = False, None
    for m in probe.RUN.finditer(text.lower()):
        start = origin[m.start()]
        if after is None or any(char.isspace() for char in text[after:start]):
            word = not text[start].islower()
        cased.append((m.group(), word or not text[start].islower()))
        after = origin[m.end() - 1] + 1
    return cased


def form_after(runs: list[str], n: int) -> bool:
    """From run n on, legal words, if any, and then a corporate form."""
    return next((run for run in runs[n:] if run in CORPORATE_FORMS or run not in probe.LEGAL), None) in CORPORATE_FORMS


def story_named(text: str, roster: probe.Roster) -> set[str]:
    """CIKs whose name stands in the text as consecutive runs (a `story_name_keys` key), each word not a
    legal word in a word written with a capital initial (operator X under answer 92) or a corporate form after them;
    or whose one run is followed by legal words, if any, and then a corporate form (`Booking Holdings Inc`)."""
    keys, one_run = story_name_keys(roster)
    cased = capital_runs(text)
    runs = [run for run, _capital in cased]
    found: set[str] = set()
    for n, run in enumerate(runs):
        for key, ciks in keys.get(run, {}).items():
            end = n + len(key)
            capitals = all(capital or word in probe.LEGAL for word, capital in cased[n:end])
            if tuple(runs[n:end]) == key and (capitals or form_after(runs, end)):
                found.update(ciks)
        if run in one_run and form_after(runs, n + 1):
            found.update(one_run[run])
    return found


def exclusions(text: str, roster: probe.Roster | None, named_may_exclude: bool) -> dict[str, list[str]]:
    """Tagged companies (resolved issuer, or every CIK of a tag's ticker and exchange), the companies
    the text names in full (`story_names`, PAIR-LABELS-v5; answer 93.1) and, when A-3 lets its flag
    exclude, the flag's companies. They never enter a new-link arm."""
    if roster is None:
        return {"is_issuer": [], "possible_issuer": [], "story_names": [], "named_in_story": []}
    issuer = set(probe.resolve_story(text, roster)["ciks"])
    tagged = {
        cik
        for _at, exchange, ticker in probe.tags_of(text)
        for cik, _key, listed in roster.by_ticker.get(ticker, [])
        if exchange is not None and listed == exchange
    }
    story = story_named(text, roster) - tagged - issuer
    named = trial_a.named_ciks(text, trial_a.flag_keys(roster)) if named_may_exclude else set()
    return {"is_issuer": by_cik(issuer), "possible_issuer": by_cik(tagged - issuer), "story_names": by_cik(story),
            "named_in_story": by_cik(named - tagged - issuer)}


def excluded_set(excluded: dict) -> set[str]:
    return {cik for ciks in excluded.values() for cik in ciks}


def roster_names(roster: probe.Roster | None, ciks: set[str]) -> list[str]:
    if roster is None:
        return []
    return [name for cik, name, _t, _e in roster.rows if str(int(cik)) in ciks and name]


def eligible_ciks(corpus: probe.Corpus) -> list[str]:
    return [cik for cik, filing in corpus.best.items() if filing.doc is not None and corpus.eligible[filing.doc]]


def control_for(corpus: probe.Corpus, skip: set[str], seed: str) -> str | None:
    """One random control per category call: the admitted company with the lowest seeded digest."""
    pool = [cik for cik in eligible_ciks(corpus) if cik not in skip]
    return min(pool, key=lambda cik: digest(f"{CONTROL_SEED}{seed}:{cik}".encode())) if pool else None


def has_term(corpus: probe.Corpus, keywords: list[str]) -> bool:
    """`register_has_term`: every token of one keyword in one admitted section at T."""
    eligible, posting = corpus.eligible, corpus.index.posting
    for word in keywords:
        docs = None
        for token in tokens(corpus.index, word):
            found = {doc for doc in posting.get(token, ()) if eligible[doc]}
            docs = found if docs is None else docs & found
        if docs:
            return True
    return False


def category_search(corpus: probe.Corpus, category: dict, t: int, skip: set[str], seed: str, extra: list[str] = (), lead: bool = False) -> dict:
    """Keywords only, as the set of their tokens (STAGE2-FINAL section 3.1); under answer 94.1 also the
    expansion's `extra` terms, and with `lead` the lead field."""
    query = collections.Counter(dict.fromkeys(tokens(corpus.index, " ".join((*category["keywords"], *extra))), 1))
    order = lead_ranked(corpus, query) if lead else ranked(corpus, query, t)
    new = [cik for cik in order if cik not in skip]
    control = control_for(corpus, skip | set(new[: NEAR[1]]), seed)
    return {
        "top10": order[:TOP],
        "category": new[:TOP],
        "near_negative": new[NEAR[0] : NEAR[1]],
        "random_control": [control] if control else [],
        "register_has_term": has_term(corpus, category["keywords"]),
        "tokens": sorted(query),
    }


def cut_bytes(text: str, limit: int) -> str:
    return text.encode()[:limit].decode(errors="ignore")


def best_passage(register: dict, corpus: probe.Corpus, cik: str, tokens: list[str]) -> str | None:
    """The filer's passage that scores highest for the category tokens, scored and sent as written
    (≤ 3,500 B, as `trial_a.passages_of` cuts it); ties go to the earlier passage."""
    filing = corpus.best.get(cik)
    if filing is None:
        return None
    passages = trial_a.passages_of(section_text(register, filing))
    if not passages:
        return None
    counted = [probe.tokens_of(p) for p in passages]
    lengths = [sum(c.values()) for c in counted]
    mean = (sum(lengths) / len(lengths)) or 1.0
    eligible, posting = corpus.eligible, corpus.index.posting
    rarity = {t: probe.idf(corpus.size, sum(1 for d in posting.get(t, ()) if eligible[d])) for t in tokens}

    def score(n: int) -> float:
        return sum(rarity[t] * probe.weight(counted[n][t], lengths[n], mean) for t in tokens if counted[n][t])

    chosen = max(range(len(passages)), key=lambda n: (score(n), -n))
    return passages[chosen]


# ---- stage 4: the request and the verdict ----------------------------------------------------


def stage4_state(category_text: str, passage: str, story: str) -> str:
    head, middle, tail = STATE_HEADINGS
    return f"{head}{category_text}{middle}{passage}{tail}{cut_bytes(story, STAGE4_STORY_BYTES)}"


def stage4_body(questions: dict, state: str) -> bytes:
    """modelgate's `modelgate.request/2` layout: model, state, questions, in that order."""
    return f'{{"model":{quoted(STAGE4_MODEL)},"state":{quoted(state)},"questions":{questions["wire"]}}}'.encode()


def is_probability(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and store_mod.finite(value)


def verdict(body: bytes, orders: dict, counted: tuple[str, ...] = VERDICT_READS["company_in_category"]) -> str:
    """v1 section 4.3, fixed before any answer: top option by argmax, ties to the option listed first."""
    try:
        answers = json.loads(body).get("answers") or {}
    except (ValueError, AttributeError, RecursionError):
        return "unanswered"
    if not isinstance(answers, dict):
        return "unanswered"
    top = {}
    for question in VERDICT_READS:
        probabilities = answers[question].get("probabilities") if isinstance(answers.get(question), dict) else None
        if not isinstance(probabilities, dict) or not all(is_probability(p) for p in probabilities.values()):
            return "unanswered"
        top[question] = probe.top_option(probabilities, orders[question])
        if top[question] is None:
            return "unanswered"
    if top["passage_kind"] not in VERDICT_READS["passage_kind"]:
        return "bad_passage"
    if top["company_in_category"] in counted and top["event_concerns_business"] in VERDICT_READS["event_concerns_business"]:
        return "linked"
    return "not_linked"


class VerdictMemory:
    """D5: a later category reuses an earlier one's verdicts when its keyword tokens' Jaccard ≥ 0.3,
    its top 10 shares ≥ 6 filers, and it is observed within 7 days of the earlier T. An entry that
    matched keeps the source's T; nothing is merged after the fact (`also_matches`)."""

    def __init__(self):
        self.entries: list[dict] = []

    def match(self, group_id: str, t: int, tokens: frozenset[str], top10: list[str]) -> tuple[dict | None, list[str]]:
        found = []
        for entry in self.entries:
            union = tokens | entry["tokens"]
            jaccard = len(tokens & entry["tokens"]) / len(union) if union else 0.0
            if (
                entry["group_id"] != group_id
                and 0 <= t - entry["t"] <= CACHE_SPAN_US
                and jaccard >= CACHE_JACCARD
                and len(set(top10) & set(entry["top10"])) >= CACHE_SHARED
            ):
                found.append(entry)
        source = min(found, key=lambda e: e["t"]) if found else None
        return source, [e["key"] for e in found]

    def add(self, key: str, group_id: str, t: int, tokens: frozenset[str], top10: list[str], source: dict | None) -> dict:
        entry = {"key": key, "group_id": group_id, "t": source["t"] if source else t, "tokens": tokens, "top10": list(top10), "verdicts": {}}
        self.entries.append(entry)
        return entry


# ---- inputs ------------------------------------------------------------------------------------


def read_ndjson(path: str) -> list[dict]:
    if not pathlib.Path(path).is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    lines = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            try:
                record = json.loads(line)
            except ValueError:
                record = None
            if not isinstance(record, dict):
                raise probe.Refused("input_unparseable", f"{path}: a line is not one JSON object")
            lines.append(record)
    return lines


def read_groups(path: str) -> tuple[dict, dict[str, str]]:
    """The Trial C group list: a meta line, then one `group_id` and its label a line, at most 60."""
    lines = read_ndjson(path)
    if not lines or lines[0].get("schema") != GROUPS_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {GROUPS_SCHEMA} file")
    groups = {line["group_id"]: line.get("label") for line in lines[1:]}
    if len(groups) != len(lines) - 1 or any(label not in LABELS for label in groups.values()):
        raise probe.Refused("input_unparseable", "a group is listed twice or carries another label")
    if not groups or len(groups) > MAX_GROUPS:
        raise probe.Refused("invalid_argument", f"{len(groups)} groups: Trial C takes 1 to {MAX_GROUPS}")
    return lines[0], groups


def check_sent_labels(meta: dict, authority: store_mod.SendAuthority) -> None:
    """A paid run's labels, which L2 reads, are B2's under `link-pre/7` from a real draw (answer 85.6),
    from the panel and verdict the R-1 marker names."""
    if meta.get("block") != GROUPS_BLOCK or meta.get("rubric") != GROUPS_RUBRIC or meta.get("calibration") is not False:
        found = {key: meta.get(key) for key in ("block", "rubric", "calibration")}
        raise probe.Refused("groups_not_b2", f"--send reads a group list `trial_c.py groups` wrote from B2's panel, not {found}")
    if (meta.get("panel_sha256"), meta.get("verdict")) != (authority.panel_sha256, authority.verdict):
        found = {key: meta.get(key) for key in ("panel_sha256", "verdict")}
        raise probe.Refused("groups_marker_mismatch", f"the group list comes from {found}, the R-1 marker from panel {authority.panel_sha256[:12]}… ({authority.verdict})")


def chosen_firsts(window_path: str, groups: dict[str, str]) -> list[dict]:
    firsts = {f["group_id"]: f for f in trial_a.prepare(trial_a.read_window(window_path))["firsts"]}
    missing = sorted(set(groups) - set(firsts))
    if missing:
        raise probe.Refused("group_not_in_window", f"{len(missing)} listed groups are no first sighting of the window")
    return sorted((firsts[g] for g in groups), key=lambda f: (f["t"], f["group_id"]))


def read_replay(path: str | None) -> dict[tuple[str, int], bytes]:
    """Stage-2 answers given offline as the model's message content, read through checks 2-8."""
    if path is None:
        return {}
    answers = {}
    for line in read_ndjson(path):
        body = {"choices": [{"message": {"content": line["content"]}, "finish_reason": "stop"}]}
        answers[(line["group_id"], int(line["draw"]))] = json.dumps(body).encode()
    return answers


def read_oracle(path: str | None) -> dict[str, str]:
    if path is None:
        return {}
    lines = read_ndjson(path)
    if any(not isinstance(line.get("group_id"), str) or not isinstance(line.get("phrase"), str) for line in lines):
        raise probe.Refused("input_unparseable", f"{path}: an oracle line lacks a string group_id or phrase")
    oracle = {line["group_id"]: line["phrase"] for line in lines}
    if len(oracle) != len(lines):
        raise probe.Refused("input_unparseable", f"{path}: a group is listed twice")
    return oracle


def check_oracle(path: str | None, oracle: dict[str, str], groups: dict[str, str]) -> None:
    """The oracle file `groups` wrote beside the list: one phrase per `category` group, no other."""
    categories = {group for group, label in groups.items() if label == "category"}
    if path is None and categories:
        raise probe.Refused("oracle_missing", f"the group list holds {len(categories)} `category` groups: --oracle needs the oracle.ndjson `trial_c.py groups` wrote")
    if set(oracle) != categories:
        raise probe.Refused("oracle_mismatch", f"{path} names {len(set(oracle) - categories)} groups the list does not hold as `category` and misses {len(categories - set(oracle))}")


# ---- the group list from Trial B2's panel (amendment 2026-12-17 rows 18 and 20; answers 85.6, 86, 88.5) ----

GROUPS_BLOCK, GROUPS_RUBRIC = trial_b.B2, "link-pre/7"
CATEGORY_CAP = 45
# Answer 88.10: below 15 inside `not_category` controls L2 cannot be read and `groups` exits 8.
MIN_NEGATIVES = 15
CATEGORY_SEED = "link-c/1:"
NEGATIVE_SEED = "link-c-neg/1:"
PANEL_FILE = "panel.ndjson"
PHRASE_FIELDS = 5
# Answer 89.4: an inside agreed negative the reviewer flagged is no `not_category` control.
REVIEWER_FLAGGED = trial_b.AUDIT3_FLAGS
REVIEWER_VALUES = (None, *trial_b.LABELS, "failed")


def seeded(seed: str, ids) -> list[str]:
    return sorted(ids, key=lambda g: digest(f"{seed}{g}".encode()))


def read_panel_file(path: str) -> tuple[dict, list[dict]]:
    """`trial_b.py panel`'s panel.ndjson, of B2's draw alone."""
    lines = read_ndjson(path)
    meta = lines[0] if lines else {}
    if meta.get("type") != "meta" or meta.get("schema") != trial_b.PANEL_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {trial_b.PANEL_SCHEMA} file")
    if meta.get("blocks") != [GROUPS_BLOCK] or meta.get("name") != trial_b.PANEL_NAME_B2:
        raise probe.Refused("panel_not_b2", f"{path} reads the blocks {meta.get('blocks')}: Trial C reads B2's panel alone (answer 85.6)")
    rows = lines[1:]
    for row in rows:
        agents = row.get("agents")
        if not isinstance(row.get("group_id"), str) or not isinstance(row.get("roles"), list) or not isinstance(row.get("pool"), bool) or not isinstance(row.get("both"), bool):
            raise probe.Refused("input_unparseable", f"{path}: a panel line lacks its group_id, roles, pool or both")
        if not isinstance(agents, list) or len(agents) != len(trial_b.LABELLERS) or any(a not in trial_b.LABELS for a in agents):
            raise probe.Refused("input_unparseable", f"{path}: a panel line does not hold one label per series")
        if "reviewer" not in row or row["reviewer"] not in REVIEWER_VALUES:
            raise probe.Refused("input_unparseable", f"{path}: a panel line lacks the reviewer's label or holds another value")
    if len({row["group_id"] for row in rows}) != len(rows):
        raise probe.Refused("input_unparseable", f"{path}: a group is listed twice")
    return meta, rows


def panel_counts(rows: list[dict]) -> dict:
    """`trial_b.trial_c_groups` read back from the panel file's `both` column."""
    more = [row for row in rows if trial_b.MORE in row["roles"]]
    counts = {
        "reading_i": sum(1 for row in rows if row["pool"] and row["both"]),
        "top_up_both": sum(1 for row in rows if trial_b.TOP_UP in row["roles"] and row["both"]),
        "b2_more_drawn": len(more) if more else None,
        "b2_more_both": sum(1 for row in more if row["both"]) if more else None,
    }
    return counts | {"groups": counts["reading_i"] + counts["top_up_both"] + (counts["b2_more_both"] or 0)}


def check_panel_result(path: str, panel_path: str, meta: dict, counts: dict) -> None:
    """The panel command's JSON result must be the one that wrote this panel file, and count what it holds."""
    try:
        result = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    except FileNotFoundError as why:
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT) from why
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{path} is not one JSON value") from why
    if not isinstance(result, dict) or result.get("schema") != trial_b.SCHEMA or result.get("command") != "panel":
        raise probe.Refused("input_schema_mismatch", f"{path} is not the JSON result of trial_b.py panel")
    if result.get("block") != GROUPS_BLOCK:
        raise probe.Refused("panel_not_b2", f"{path} reads block {result.get('block')!r}: Trial C reads B2's panel alone (answer 85.6)")
    panel_sha256 = digest(pathlib.Path(panel_path).read_bytes())
    files = result.get("files") if isinstance(result.get("files"), dict) else {}
    if files.get(PANEL_FILE) != panel_sha256 or result.get("calibration") != meta.get("calibration"):
        raise probe.Refused("panel_mismatch", f"{path} did not write {panel_path} (sha256 {panel_sha256[:12]}…)")
    if result.get("trial_c") != counts:
        raise probe.Refused("panel_mismatch", f"{path} counts Trial C's groups {result.get('trial_c')}, the panel file {counts}")


def read_phrase_lines(pairs: list[tuple[str, str]], rows: list[dict]) -> tuple[dict[str, tuple[str, str]], ...]:
    """Per series, each group's label and field 3 (the category's noun phrase) from the labellers'
    returned lines: 5 TAB-separated fields, `#` lines skipped. Pair 1 holds B2's draw, pair 2 the
    further draw; each holds its draw's groups with the labels the panel read."""
    draws = [[row for row in rows if trial_b.MORE not in row["roles"]], [row for row in rows if trial_b.MORE in row["roles"]]]
    draws = [draw for draw in draws if draw]
    if len(pairs) != len(draws):
        raise probe.Refused("phrases_mismatch", f"{len(pairs)} --phrases pairs for {len(draws)} draws in the panel (B2, then the further draw)")
    series: tuple[dict[str, tuple[str, str]], ...] = tuple({} for _ in trial_b.LABELLERS)
    for pair, draw in zip(pairs, draws):
        for n, (merged, path) in enumerate(zip(series, pair)):
            found: dict[str, tuple[str, str]] = {}
            if not pathlib.Path(path).is_file():
                raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
            for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines():
                if line.startswith("#"):
                    continue
                fields = line.split("\t")
                if len(fields) != PHRASE_FIELDS or fields[1] not in trial_b.LABELS:
                    raise probe.Refused("input_unparseable", f"{path}: a line is not {PHRASE_FIELDS} TAB-separated fields with a label")
                if fields[0] in found:
                    raise probe.Refused("input_unparseable", f"{path}: {fields[0]} is labelled twice in one series")
                found[fields[0]] = (fields[1], fields[2].strip())
            if {g: label for g, (label, _phrase) in found.items()} != {row["group_id"]: row["agents"][n] for row in draw}:
                raise probe.Refused("phrases_mismatch", f"{path} does not hold the panel's groups of its draw with series {n + 1}'s labels")
            merged.update(found)
    return series


def oracle_phrase(group_id: str, series: tuple[dict[str, tuple[str, str]], ...]) -> dict:
    """Both series' phrases; one when they read alike, else both, so the query is their tokens' union."""
    phrases = []
    for found in series:
        _label, phrase = found[group_id]
        if not phrase:
            raise probe.Refused("phrases_mismatch", f"{group_id}: a series gives an empty phrase for a group the panel reads as both `category`")
        phrases.append(phrase)
    alike = len({p.casefold() for p in phrases}) == 1
    return {"group_id": group_id, "phrase": phrases[0] if alike else "; ".join(phrases), "phrases": phrases}


def select_groups(rows: list[dict], counts: dict) -> dict:
    """B2's reading (i), top-up and further groups both series call `category`: B2's own first, 45 of
    them by `link-c/1` when more (answer 88.5), then the further groups by `link-c/1` up to 45 (answer
    88.9); then B2's inside pool agreed negatives the reviewer did not flag by `link-c-neg/1` to 60
    (answer 89.4)."""
    source = {}
    for row in rows:
        if row["both"]:
            source[row["group_id"]] = "reading_i" if row["pool"] else "top_up_both" if trial_b.TOP_UP in row["roles"] else "b2_more_both" if trial_b.MORE in row["roles"] else None
    source = {g: s for g, s in source.items() if s is not None}
    if counts["b2_more_drawn"] is not None and counts["reading_i"] + counts["top_up_both"] > CATEGORY_CAP:
        raise probe.Refused("more_after_cap", f"B2 alone gives {counts['reading_i'] + counts['top_up_both']} category groups, over {CATEGORY_CAP}: the further draw does not run (answer 88.5)")
    own = seeded(CATEGORY_SEED, [g for g, s in source.items() if s != "b2_more_both"])[:CATEGORY_CAP]
    further = seeded(CATEGORY_SEED, [g for g, s in source.items() if s == "b2_more_both"])
    category = own + further[: CATEGORY_CAP - len(own)]
    stratum = {row["group_id"]: row.get("stratum") for row in rows}
    agreed = [row for row in rows if row["pool"] and row.get("stratum") in trial_b.INSIDE and not trial_b.agents_queue(tuple(row["agents"]))]
    pool = [row["group_id"] for row in agreed if row["reviewer"] not in REVIEWER_FLAGGED]
    need = MAX_GROUPS - len(category)
    negatives = seeded(NEGATIVE_SEED, pool)[:need]
    lines = [{"group_id": g, "label": "category", "source": source[g], "stratum": stratum[g]} for g in category]
    lines += [{"group_id": g, "label": "not_category", "source": "inside_agreed_negative", "stratum": stratum[g]} for g in negatives]
    found = {"category_available": len(source), "category": len(category), "negatives_available": len(pool), "negatives": len(negatives)}
    found |= {"negatives_reviewer_flagged": len(agreed) - len(pool)}
    return {"lines": lines, "counts": found | {"shortfall": need - len(negatives)}}


def run_groups(panel_path: str, result_path: str, phrase_pairs: list[tuple[str, str]], out: pathlib.Path) -> dict:
    """Trial C's group list and oracle phrases from B2's panel; never the test block's."""
    targets = (out / "groups.ndjson", out / "oracle.ndjson")
    if any(target.exists() for target in targets):
        raise probe.Refused("output_exists", f"{out} already holds a group list or an oracle file")
    meta, rows = read_panel_file(panel_path)
    counts = panel_counts(rows)
    check_panel_result(result_path, panel_path, meta, counts)
    chosen = select_groups(rows, counts)
    series = read_phrase_lines(phrase_pairs, rows)
    oracle = [oracle_phrase(line["group_id"], series) for line in chosen["lines"] if line["label"] == "category"]
    head = {"type": "meta", "schema": GROUPS_SCHEMA, "block": GROUPS_BLOCK, "rubric": GROUPS_RUBRIC, "calibration": meta.get("calibration")}
    head |= {"panel_sha256": digest(pathlib.Path(panel_path).read_bytes()), "verdict": meta.get("verdict")}
    out.mkdir(parents=True, exist_ok=True)
    files = {targets[0].name: trial_b.write_new(targets[0], [head, *chosen["lines"]]), targets[1].name: trial_b.write_new(targets[1], oracle)}
    status = EXIT_STOPPED if chosen["counts"]["negatives"] < MIN_NEGATIVES else probe.EXIT_OK
    return {"schema": SCHEMA, "command": "groups", "block": GROUPS_BLOCK, "rubric": GROUPS_RUBRIC, "trial_c": counts, **chosen["counts"], "files": files, "exit": status}


# ---- filers a late export lost, per group (answers 88.3 and 89.4) -------------------------------

LOST_SCHEMA = "chain_census.trial_c.lost_filers/1"
LOST_RUNG = "held"
DAY_US = 86_400 * 1_000_000
LOST_RULE = ("on stage 3's `held` corpus at the group's T, a filer (lowest CIK) whose best filing has no printed text "
             "but a text_sha256, and a printed candidate filing naming it (CIK among its filers) with a greater "
             "(period, valid, accession) held in (T, A]; the construction measured on Trial A's export 2026-12-16")


def lost_filers(window_path: str, census_path: str, groups_path: str) -> dict:
    """Per listed group, the filers whose section the export left out because a newer description of
    theirs was held between the group's T and the export's A."""
    _meta, groups = read_groups(groups_path)
    firsts = chosen_firsts(window_path, groups)
    register = read_register(census_path)
    at, filings = register["at"], register["filings"]
    if at < max(f["t"] for f in firsts):
        raise probe.Refused("census_before_groups", "the export's A is before a listed group's first sighting")
    printed_naming: dict[str, list[probe.Filing]] = collections.defaultdict(list)
    by_filer: dict[str, list[probe.Filing]] = collections.defaultdict(list)
    for filing in filings:
        for cik in filing.ciks:
            by_filer[cik].append(filing)
            if filing.doc is not None:
                printed_naming[cik].append(filing)
    described = {d.accession for d in (probe.description(fs, LOST_RUNG, at) for fs in by_filer.values()) if d is not None}
    corpus = probe.Corpus(register["index"], filings, LOST_RUNG)
    rows, distinct = [], set()
    for first in firsts:
        t = first["t"]
        corpus.advance(t)
        issuer = set(exclusions(first["text"], probe.roster_at(register["rosters"], t), False)["is_issuer"])
        lost, other = [], 0
        for low, best in sorted(corpus.best.items(), key=lambda item: int(item[0])):
            if best.doc is not None:
                continue
            later = [g for g in printed_naming.get(low, ()) if g.order() > best.order() and t < g.held <= at]
            if best.hashed and later:
                lost.append((low, best))
            else:
                other += 1
        distinct.update(low for low, _best in lost)
        rows.append({
            "group_id": first["group_id"], "label": groups[first["group_id"]], "observed_at": first["observed_at"],
            "days_t_to_a": (at - t) / DAY_US, "corpus_size": corpus.size, "lost": len(lost), "other_textless": other,
            "lost_ciks": [low for low, _best in lost], "lost_accessions": [best.accession for _low, best in lost],
            "issuer_lost": bool(issuer & {cik for _low, best in lost for cik in best.ciks}),
        })
    counts = [row["lost"] for row in rows]
    summary = {"groups": len(rows), "groups_with_lost": sum(1 for n in counts if n), "lost": sum(counts), "lost_max": max(counts),
               "distinct_lost_filers": len(distinct), "groups_issuer_lost": sum(1 for row in rows if row["issuer_lost"])}
    printed = {filing.accession for filing in filings if filing.doc is not None}
    inputs = {name: digest(pathlib.Path(path).read_bytes()) for name, path in (("window", window_path), ("census", census_path), ("groups", groups_path))}
    return {"schema": LOST_SCHEMA, "command": "lost-filers", "rung": LOST_RUNG, "rule": LOST_RULE, "census_at": register["meta"]["at"],
            "inputs_sha256": inputs, "printed_is_description_at_a": printed == described, "summary": summary, "groups": rows, "exit": probe.EXIT_OK}


def lost_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py lost-filers", description="Per Trial C group, the filers a late export lost (answer 88.3)")
    parser.add_argument("--window", required=True, help="the window file window.py wrote")
    parser.add_argument("--census", required=True, help="the export.py file of Trial C's A")
    parser.add_argument("--groups", required=True, help=f"the group list, a {GROUPS_SCHEMA} file")
    args = parser.parse_args(argv)
    try:
        result = lost_filers(args.window, args.census, args.groups)
    except probe.Refused as why:
        return refusal(why)
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n")
    return result["exit"]


# ---- the route list's price now, read with no key (answer 89.1) --------------------------------

ROUTE_PRICE_SCHEMA = "chain_census.trial_c.route_price/1"
ATTEMPTS_FILE = "attempts.ndjson"
NEEDS_PARAMETERS = ("response_format", "structured_outputs")
KEY_STATUSES = (401, 402, 403)
ROBOTS_ABSENT = 404


def at_stamp(clock) -> str:
    return f"{clock():%Y-%m-%dT%H:%M:%S.%fZ}"


def append_line(path: pathlib.Path, line: dict) -> None:
    with open(path, "a", encoding="utf-8") as log:
        log.write(json.dumps(line, sort_keys=True) + "\n")
        log.flush()
        os.fsync(log.fileno())


def logged_get(transport, endpoint: str, folder: pathlib.Path, clock) -> store_mod.Answer:
    """One GET between an `opened` line written before the socket and a `closed` line after it, the
    body kept beside them under its sha256."""
    log = folder / ATTEMPTS_FILE
    append_line(log, {"event": "opened", "endpoint": endpoint, "at": at_stamp(clock)})
    answer = transport.get(endpoint)
    body_sha256 = digest(answer.body)
    kept = folder / f"{body_sha256}.body"
    if not kept.exists():
        kept.write_bytes(answer.body)
    append_line(log, {"event": "closed", "endpoint": endpoint, "at": at_stamp(clock), "status": answer.status,
                      "failure": answer.failure, "response_sha256": body_sha256, "bytes": len(answer.body)})
    return answer


def unread(code: str, endpoint: str, answer: store_mod.Answer) -> probe.Refused:
    transient = answer.status is None or answer.status == 429 or answer.status >= 500
    return probe.Refused(code, f"{endpoint}: status {answer.status}, {answer.failure}", store_mod.EXIT_TRANSIENT if transient else EXIT_STOPPED)


def robots_allow(answer: store_mod.Answer) -> bool:
    """robots.txt read for `*` on the route list's path; no robots.txt allows it."""
    if answer.status == ROBOTS_ABSENT:
        return True
    if answer.status is None or not 200 <= answer.status < 300:
        raise unread("robots_unread", store_mod.ROBOTS_ENDPOINT, answer)
    rules = urllib.robotparser.RobotFileParser()
    rules.parse(answer.body.decode("utf-8", "replace").splitlines())
    return rules.can_fetch("*", store_mod.ROUTE_LIST_ENDPOINT)


def listed_endpoints(body: bytes) -> tuple[dict, list[dict]]:
    try:
        parsed = json.loads(body)
    except (ValueError, RecursionError):
        parsed = None
    data = parsed.get("data") if isinstance(parsed, dict) else None
    if not isinstance(data, dict) or not isinstance(data.get("endpoints"), list):
        raise probe.Refused("route_unread", "the route list holds no endpoint list", EXIT_STOPPED)
    registered = (STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE)
    endpoints = []
    for endpoint in data["endpoints"]:
        if not isinstance(endpoint, dict) or not isinstance(endpoint.get("provider_name"), str):
            continue
        pricing = endpoint.get("pricing") if isinstance(endpoint.get("pricing"), dict) else {}
        price = (store_mod.price_of(pricing.get("prompt")), store_mod.price_of(pricing.get("completion")))
        parameters = endpoint.get("supported_parameters") if isinstance(endpoint.get("supported_parameters"), list) else []
        endpoints.append({
            "provider": endpoint["provider_name"], "tag": endpoint.get("tag"), "build": store_mod.endpoint_build(endpoint),
            "prompt": pricing.get("prompt"), "completion": pricing.get("completion"), "price_overrides": bool(pricing.get("overrides")),
            "micro_usd_per_mtok": list(price), "at_registered_price": price == registered,
            "at_or_below_registered": None not in price and all(p <= r for p, r in zip(price, registered)),
            "parameters_missing": [name for name in NEEDS_PARAMETERS if name not in parameters],
        })
    # Sorted by provider and tag: the first of equal prices is the pin rule's "then name".
    return data, sorted(endpoints, key=lambda e: (e["provider"], str(e["tag"])))


def registered_route() -> store_mod.Route:
    return store_mod.Route(STAGE2_MODEL, STAGE2_PROVIDER, STAGE2_TAG, STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE, STAGE4_INPUT_PRICE)


def route_price(env, clock, sleep, folder: pathlib.Path, transport_factory=store_mod.ListingTransport) -> dict:
    """The registered route's listing now (answers 89.1 and 89.7). No key, no send, no store: robots.txt,
    then the route list, each between attempt lines in `folder`; `verdict` is the send's own check of
    the registered endpoint, and a stop in it exits 8."""
    transport = transport_factory(env)
    folder.mkdir(parents=True, exist_ok=True)
    robots = logged_get(transport, store_mod.ROBOTS_ENDPOINT, folder, clock)
    if not robots_allow(robots):
        raise probe.Refused("robots_disallowed", f"robots.txt disallows {store_mod.ROUTE_LIST_ENDPOINT} for *", EXIT_STOPPED)
    sleep(store_mod.LISTING_PACE_S)
    read_at = at_stamp(clock)
    answer = logged_get(transport, store_mod.ROUTE_LIST_ENDPOINT, folder, clock)
    if answer.status in KEY_STATUSES:
        raise probe.Refused("key_needed", f"the route list answered {answer.status}: it is not read with no key", EXIT_STOPPED)
    if answer.status is None or not 200 <= answer.status < 300:
        raise unread("route_unread", store_mod.ROUTE_LIST_ENDPOINT, answer)
    data, endpoints = listed_endpoints(answer.body)
    eligible = [e for e in endpoints if e["at_or_below_registered"]]
    lowest = min(eligible, key=lambda e: e["micro_usd_per_mtok"]) if eligible else None
    builds = sorted({str(e["build"]) for e in endpoints})
    stop, why, _provider = store_mod.route_verdict(answer.body, registered_route())
    return {
        "schema": ROUTE_PRICE_SCHEMA, "command": "route-price", "read_at": read_at, "endpoint": store_mod.ROUTE_LIST_ENDPOINT,
        "route": store_mod.STAGE2_ROUTE, "model": STAGE2_MODEL, "listed_id": data.get("id"), "listed_canonical_slug": data.get("canonical_slug"),
        "listed_builds": builds, "slug_matches": data.get("id") == store_mod.STAGE2_ROUTE and data.get("canonical_slug", STAGE2_MODEL) == STAGE2_MODEL and builds == [STAGE2_MODEL],
        "registered_micro_usd_per_mtok": [STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE], "endpoints": endpoints,
        "lowest_at_or_below_registered": {"provider": lowest["provider"], "tag": lowest["tag"]} if lowest else None,
        "registered_endpoint": {"provider": STAGE2_PROVIDER, "tag": STAGE2_TAG}, "verdict": {"stop": stop, "why": why},
        "listing_sha256": digest(answer.body), "robots_status": robots.status, "exit": EXIT_STOPPED if stop else probe.EXIT_OK,
    }


def route_price_main(argv: list[str], env, clock, sleep, transport_factory) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py route-price", description="The registered stage-2 route's listed prices now, read with no key (answer 89.1)")
    parser.add_argument("--record", required=True, help="a folder for the attempt lines and the bodies read")
    args = parser.parse_args(argv)
    try:
        result = route_price(env, clock, sleep, pathlib.Path(args.record), transport_factory)
    except probe.Refused as why:
        return refusal(why)
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n")
    return result["exit"]


# ---- one group, group-atomic ------------------------------------------------------------------


STAGE4_GROUP_CALLS = STAGE2_DRAWS * 2 * (TOP + (NEAR[1] - NEAR[0]) + 1)


def rank_top(draws: list[dict], k: int, arm: str = "category") -> list[str]:
    """The union over draws and categories of each `arm` list's first k CIKs."""
    return by_cik({cik for read in draws for category in read["categories"] for cik in category[arm][:k]})


def rank_rule(draws: list[dict]) -> dict:
    """The links, the reported top k and, for L5a and L5b (operator Q under answer 92), the near negatives'
    and the random control's top 1 of each category: no request is built for any of them."""
    rule = {"k": RANK_K, "links": rank_top(draws, RANK_K), "reported": rank_top(draws, RANK_REPORTED_K)}
    return rule | {arm: rank_top(draws, RANK_K, arm) for arm in ARMS[1:]}


def stage4_bound(link: str) -> int:
    """Every stage-4 call of one group at its ceiling; none under the rank rule, which builds no stage 4."""
    return 0 if link == "rank" else STAGE4_GROUP_CALLS * STAGE4_CEILING


def group_bound(stage2_ceiling_micros: int, link: str = "stage4") -> int:
    """The most one group can cost: every stage-2 and stage-4 call at its ceiling, each retried once."""
    return 2 * (STAGE2_DRAWS * stage2_ceiling_micros + stage4_bound(link))


class Chain:
    def __init__(self, register: dict, prompt: dict, questions: dict | None, provider: str, named_may_exclude: bool, link: str = "stage4",
                 expansion: dict | None = None, fill: dict | None = None, picker=None):
        self.register, self.prompt, self.questions, self.provider = register, prompt, questions, provider
        self.link = link
        self.expansion = expansion
        self.fill = fill
        self.picker = picker
        self.named_may_exclude = named_may_exclude
        self.corpus = probe.Corpus(register["index"], register["filings"], "held")
        self.memory = VerdictMemory()
        self.stage2_ceiling = stage2_ceiling(prompt)

    def stage2_request(self, first: dict, draw: int) -> tuple[str | None, dict | None, bytes]:
        """The outcome that keeps a draw from being sent, else None; the planned request; its body."""
        state = first["text"]
        if STORY_MARKER in state:
            return "marker_in_state", None, b""
        if len(state.encode()) > STATE_LIMIT:
            return "state_over_limit", None, b""
        body = stage2_body(self.prompt, state, self.provider)
        worst, key = stage2_worst(body), request_key("stage2", body, draw)
        planned = {"key": key, "bytes": len(body), "worst_case": worst}
        return ("per_call_ceiling" if worst > self.stage2_ceiling else None), planned, body

    def stage2(self, first: dict, draw: int, protected: dict, roster_keys: dict, sender, replay: dict) -> dict:
        refused, planned, body = self.stage2_request(first, draw)
        if planned is None:
            return {"outcome": refused, "categories": []}
        key, worst = planned["key"], planned["worst_case"]
        if refused is not None:
            return {"outcome": refused, "categories": [], "request": planned}
        if sender is not None:
            outcome, answer = sender.call("stage2", first["group_id"], key, body, worst)
        elif (first["group_id"], draw) in replay:
            outcome, answer = "ok", replay[(first["group_id"], draw)]
        else:
            return {"outcome": "not_sent", "categories": [], "request": planned}
        return {**read_stage2(outcome, answer, protected, roster_keys), "request": planned}

    def group(self, first: dict, label: str, sender, replay: dict, oracle: dict) -> dict:
        t, text, group_id = first["t"], first["text"], first["group_id"]
        self.corpus.advance(t)
        roster = probe.roster_at(self.register["rosters"], t)
        excluded = exclusions(text, roster, self.named_may_exclude)
        named = excluded_set(excluded)
        protected = keys_by_first(roster_names(roster, excluded_set({k: v for k, v in excluded.items() if k != "story_names"})))
        skip = named | {lowest for lowest, filing in self.corpus.best.items() if filing.ciks & named}
        roster_keys = keys_by_first(name for _c, name, _t, _e in (roster.rows if roster else []))
        record = {"group_id": group_id, "observed_at": first["observed_at"], "label": label, "excluded": excluded}
        record["excluded_co_filers"] = by_cik(skip - named)
        record["corpus_held"] = self.corpus.size
        story_query = tokens(self.corpus.index, text)
        record["story_text"] = [c for c in ranked(self.corpus, story_query, t) if c not in skip][:TOP]
        if group_id in oracle:
            record["oracle"] = [c for c in ranked(self.corpus, tokens(self.corpus.index, oracle[group_id]), t) if c not in skip][:TOP]
        record["draws"], record["stage4"] = [], []
        try:
            unsent = 0
            if sender is not None:
                for draw in range(STAGE2_DRAWS):
                    refused, planned, _body = self.stage2_request(first, draw)
                    unsent += refused is None and not sender.store.is_final(planned["key"])
            if unsent:
                sender.reserve(unsent * 2 * self.stage2_ceiling + 2 * stage4_bound(self.link))
            for draw in range(STAGE2_DRAWS):
                read = self.stage2(first, draw, protected, roster_keys, sender, replay)
                for n, category in enumerate(read["categories"]):
                    extra = self.expand(group_id, category, roster_keys)
                    category.update(category_search(self.corpus, category, t, skip, f"{group_id}:{draw}:{n}", extra, self.register["index"].lead is not None))
                record["draws"].append(read)
            filled = self.filled(group_id, record["draws"], roster_keys)
            if filled is not None:
                record["fill"] = filled
                if filled["category"] is not None:
                    filled["category"].update(category_search(self.corpus, filled["category"], t, skip, f"{group_id}:fill:0"))
            if self.link == "rank":
                fill_reads = [{"categories": [filled["category"]]}] if filled is not None and filled["category"] is not None else []
                record["rank_rule"] = rank_rule(record["draws"] + fill_reads)
                if self.picker is not None:
                    self.picker.group(self, first, roster, skip, record["draws"] + fill_reads, record)
            else:
                self.stage4(first, record["draws"], sender, reserved=bool(unsent), requests=record["stage4"])
        except store_mod.Stopped as why:
            why.record = record
            raise
        return record

    def expand(self, group_id: str, category: dict, roster_keys: dict) -> list[str]:
        """The expansion's terms for this category, the runs spelling a roster name at T dropped (answer 94.1)."""
        if self.expansion is None:
            return []
        import trial_c_expand

        found = self.expansion["terms"].get((group_id, category["text"]))
        if found is None:
            raise probe.Refused("expansion_missing", f"the expansion holds no answer for a category of group {group_id[:12]}")
        kept, dropped = trial_c_expand.drop_names(found["terms"], roster_keys)
        category["expansion"] = {"outcome": found["outcome"], "terms": kept, "dropped_name_runs": dropped}
        return kept

    def filled(self, group_id: str, draws: list[dict], roster_keys: dict) -> dict | None:
        """Candidate c3's class phrase as the group's one category, only when no draw holds a category; a
        phrase holding a roster name key at T is dropped and the group keeps none (`search-loop/RULE.md`)."""
        if self.fill is None or any(read["categories"] for read in draws):
            return None
        found = self.fill["phrases"].get(group_id)
        if found is None or found["outcome"] != "ok":
            return {"outcome": "absent" if found is None else found["outcome"], "category": None}
        names = holds_key(found["phrase"], roster_keys)
        if names:
            return {"outcome": "names_a_company", "category": None}
        return {"outcome": "ok", "category": {"text": found["phrase"], "keywords": [found["phrase"]], "source": self.fill["prompt"]}}

    def stage4(self, first: dict, draws: list[dict], sender, reserved: bool = False, requests: list[dict] | None = None) -> list[dict]:
        """One request per (draw, company): the category that ranks it higher carries it; a verdict the
        memory holds for the company is reused and nothing is sent. A group whose stage-2 draws were all
        read back reserves here: each request not answered for good at its ceiling, retried once.
        `requests` is filled in place, so a stop leaves the requests answered before it in the caller's record."""
        best: dict[tuple[int, str], tuple] = {}
        for draw, read in enumerate(draws):
            for n, category in enumerate(read["categories"]):
                for priority, arm in enumerate(ARMS):
                    for rank, cik in enumerate(category[arm]):
                        place = (priority, rank, n)
                        if (draw, cik) not in best or place < best[(draw, cik)][0]:
                            best[(draw, cik)] = (place, arm)
        requests = [] if requests is None else requests
        planned = []
        for draw, read in enumerate(draws):
            for n, category in enumerate(read["categories"]):
                tokens = frozenset(category["tokens"])
                source, also = self.memory.match(first["group_id"], first["t"], tokens, category["top10"])
                entry = self.memory.add(f"{first['group_id']}:{draw}:{n}", first["group_id"], first["t"], tokens, category["top10"], source)
                category["cache"] = {"source": source["key"] if source else None, "also_matches": also}
                owned = sorted((key[1], value) for key, value in best.items() if key[0] == draw and value[0][2] == n)
                for cik, ((_p, rank, _n), arm) in sorted(owned, key=lambda item: (ARMS.index(item[1][1]), item[1][0][1])):
                    one = {"draw": draw, "category": n, "cik": cik, "arm": arm, "rank": rank}
                    if arm == "category" and source and cik in source["top10"] and cik in source["verdicts"]:
                        one["reused_from"] = source["key"]
                        one["verdict"] = source["verdicts"][cik]
                        entry["verdicts"][cik] = one["verdict"]
                    else:
                        planned.append((one, entry, self.prepare(one, category, first)))
                    requests.append(one)
        if sender is not None and not reserved:
            keys = [one["key"] for one, _entry, body in planned if body is not None]
            sender.reserve(sum(2 * STAGE4_CEILING for key in keys if not sender.store.is_final(key)))
        for one, entry, body in planned:
            if body is not None:
                self.ask(one, body, first["group_id"], sender)
            if one["arm"] == "category" and (one.get("verdict") in REUSABLE or one["outcome"] == "not_sent"):
                entry["verdicts"][one["cik"]] = one.get("verdict")
        return requests

    def prepare(self, one: dict, category: dict, first: dict) -> bytes | None:
        """The pair's body, or None with the outcome that keeps the pair unsent."""
        if self.questions is None:
            one["outcome"] = "no_question_document"
            return None
        passage = best_passage(self.register, self.corpus, one["cik"], category["tokens"])
        if passage is None:
            one["outcome"] = "no_passage"
            return None
        body = stage4_body(self.questions, stage4_state(category["text"], passage, first["text"]))
        worst, key = stage4_worst(body), request_key("stage4", body, 0)
        one.update({"key": key, "bytes": len(body), "worst_case": worst})
        if worst > STAGE4_CEILING:
            one["outcome"] = "per_call_ceiling"
            return None
        return body

    def ask(self, one: dict, body: bytes, group_id: str, sender) -> None:
        """One stage-4 request through the sender's caps."""
        if sender is None:
            one["outcome"] = "not_sent"
            return
        outcome, answer = sender.call("stage4", group_id, one["key"], body, one["worst_case"])
        one["outcome"] = outcome
        if outcome == "ok":
            one["verdict"] = verdict(answer, self.questions["orders"])
            one["verdict_narrow"] = verdict(answer, self.questions["orders"], NARROW)


# ---- the run ------------------------------------------------------------------------------------


def summary(records: list[dict]) -> dict:
    stage2 = collections.Counter(read["outcome"] for r in records for read in r["draws"])
    stage4 = collections.Counter(one.get("outcome", "reused") for r in records for one in r["stage4"])
    worst = sum(read.get("request", {}).get("worst_case", 0) for r in records for read in r["draws"])
    worst += sum(one.get("worst_case", 0) for r in records for one in r["stage4"])
    return {
        "groups": len(records),
        "stage2_outcomes": dict(sorted(stage2.items())),
        "categories": sum(len(read["categories"]) for r in records for read in r["draws"]),
        "stage4_outcomes": dict(sorted(stage4.items())),
        "stage4_reused": sum(1 for r in records for one in r["stage4"] if "reused_from" in one),
        "worst_case_micro_usd": worst,
        "cap_micro_usd": store_mod.CAP_MICROS,
    }


def run(args, env, clock, sleep, transport_factory=store_mod.UrllibTransport) -> dict:
    authority = store_mod.authorise(args.send, args.r1_marker, args.panel_result)
    if authority is not None and (not args.provider or args.provider == UNPINNED):
        raise probe.Refused("provider_missing", "--send needs --provider: one pinned provider")
    if args.provider and len(args.provider.encode()) > PROVIDER_MAX_BYTES:
        raise probe.Refused("invalid_argument", f"--provider is over {PROVIDER_MAX_BYTES} bytes")
    if authority is not None and args.stage2_replay:
        raise probe.Refused("invalid_argument", "--stage2-replay is for a dry run only")
    if authority is not None and (args.lead or args.expansion):
        raise probe.Refused("invalid_argument", "--lead and --expansion are for a dry run only (answer 94.1)")
    if authority is not None and (args.fold_ies or args.fill):
        raise probe.Refused("invalid_argument", "--fold-ies and --fill are for a dry run only (search loop, candidate c3)")
    if (args.fold_ies or args.fill) and args.link != "rank":
        raise probe.Refused("invalid_argument", "--fold-ies and --fill change the rank rule's search only: they need --link rank")
    if args.fill and (args.lead or args.expansion):
        raise probe.Refused("invalid_argument", "--fill reads the class phrase alone over whole sections: not with --lead or --expansion")
    if (args.pick_pool or args.pick) and (authority is not None or args.link != "rank" or args.lead or args.expansion):
        raise probe.Refused("invalid_argument", "--pick-pool and --pick are for a dry run with --link rank, whole-section BM25 alone (search loop R1)")
    if (args.pick_top is not None or args.pick_words is not None) and not (args.pick_pool or args.pick):
        raise probe.Refused("invalid_argument", "--pick-top and --pick-words shape a pick pool: they need --pick-pool or --pick")
    if authority is not None and not args.question_seal:
        raise probe.Refused("invalid_argument", "--send needs --question-seal")
    if authority is not None and args.f5_events is None:
        raise probe.Refused("invalid_argument", "--send needs --f5-events: F-5's count of distinct events over Trial C's groups")
    if args.f5_events is not None and args.f5_events < 0:
        raise probe.Refused("invalid_argument", "--f5-events is a count, 0 or more")
    if authority is not None and args.provider != STAGE2_TAG:
        raise probe.Refused("provider_unregistered", f"--provider is not the registered endpoint {STAGE2_TAG!r} (answer 89.5)")
    labels, groups = read_groups(args.groups)
    groups_sha256 = digest(pathlib.Path(args.groups).read_bytes())
    if authority is not None:
        check_sent_labels(labels, authority)
    oracle = read_oracle(args.oracle)
    check_oracle(args.oracle, oracle, groups)
    transport = transport_factory(authority, env) if authority is not None else None
    prompt = load_prompt(args.prompt_seal)
    questions = load_questions(args.question_seal) if args.question_seal else None
    firsts = chosen_firsts(args.window, groups)
    expansion = None
    if args.expansion:
        import trial_c_expand

        expansion = trial_c_expand.read_expansion(args.expansion, groups_sha256)
    fill = None
    if args.fill:
        import trial_c_class

        fill = trial_c_class.read_fill(args.fill, groups_sha256, args.stage2_replay)
    picker, pick_header, picks = None, None, None
    if args.pick_pool or args.pick:
        import trial_c_pick

        args.pick_top = trial_c_pick.POOL if args.pick_top is None else args.pick_top
        args.pick_words = trial_c_pick.WORDS if args.pick_words is None else args.pick_words
        if not TOP <= args.pick_top <= trial_c_pick.POOL or not 1 <= args.pick_words <= trial_c_pick.WORDS_MAX:
            raise probe.Refused("invalid_argument", f"--pick-top is {TOP} to {trial_c_pick.POOL} and --pick-words 1 to {trial_c_pick.WORDS_MAX}")
        pick_header = trial_c_pick.pool_header(args, groups_sha256, fill)
        picks = trial_c_pick.read_picks(args.pick, pick_header) if args.pick else None
        picker = trial_c_pick.Picker(picks, args.pick_top, args.pick_words)
    register = read_register(args.census, args.lead, args.fold_ies)
    if register["at"] < max(f["t"] for f in firsts):
        raise probe.Refused("census_before_groups", "the export's A is before a listed group's first sighting")
    chain = Chain(register, prompt, questions, args.provider or UNPINNED, args.a3_excludes, args.link, expansion, fill, picker)
    replay = read_replay(args.stage2_replay)
    result = {"schema": SCHEMA, "mode": "send" if authority else "dry_run", "prompt": prompt["name"], "link": args.link}
    if args.lead or expansion:
        result["search"] = {"lead_tokens": LEAD_TOKENS if args.lead else None, "lead_weight": LEAD_WEIGHT if args.lead else None,
                            "expansion_sha256": expansion["sha256"] if expansion else None, "expansion_prompt": expansion["prompt"] if expansion else None}
    if args.fold_ies or fill:
        result.setdefault("search", {"lead_tokens": None, "lead_weight": None, "expansion_sha256": None, "expansion_prompt": None})
        result["search"] |= {"fold_ies": args.fold_ies, "fill": {"sha256": fill["sha256"], "prompt": fill["prompt"]} if fill else None}
    if picks is not None:
        result.setdefault("search", {"lead_tokens": None, "lead_weight": None, "expansion_sha256": None, "expansion_prompt": None,
                                     "fold_ies": False, "fill": None})
        result["search"]["pick"] = {"sha256": picks["sha256"], "prompt": picks["prompt"]}
    result.update({"prompt_pair_sha256": prompt["pair_sha256"], "questions": questions["name"] if questions else None})
    result["questions_wire_sha256"] = questions["wire_sha256"] if questions else None
    result["oracle_sha256"] = digest(pathlib.Path(args.oracle).read_bytes()) if args.oracle else None
    result.update({"provider": chain.provider, "extract_version": EXTRACT_VERSION, "census_at": register["meta"]["at"]})
    stage4_ceiling = None if args.link == "rank" else STAGE4_CEILING
    result["ceilings_micro_usd"] = {"stage2": chain.stage2_ceiling, "stage4": stage4_ceiling, "group": group_bound(chain.stage2_ceiling, args.link)}
    result["labels"] = {key: labels.get(key) for key in ("block", "rubric", "calibration", "panel_sha256", "verdict")} | {"groups_sha256": groups_sha256}
    caveats = [authority.caveat] if authority is not None and authority.caveat else []
    caveats += [SMALL_SAMPLE] if args.f5_events is not None and args.f5_events < MIN_EVENTS else []
    result.update({"f5_events": args.f5_events, "caveats": caveats})
    sender, records, stop, reason = None, [], None, "crashed"
    if authority is not None:
        store = store_mod.Store(args.store)
        run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
        sender = store_mod.Sender(store, transport, run_id, registered_route(), clock, sleep, store_mod.CAP_MICROS)
        pins = {"stage2_model": STAGE2_MODEL, "stage2_route": store_mod.STAGE2_ROUTE, "stage4_model": STAGE4_MODEL, "provider": chain.provider}
        pins["stage2_provider"] = STAGE2_PROVIDER
        pins.update({"stage2_price": [STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE], "stage4_price": STAGE4_INPUT_PRICE})
        pins.update({"prompt_pair_sha256": prompt["pair_sha256"], "questions": questions["name"], "r1_marker": authority.marker_sha256})
        pins["questions_wire_sha256"] = questions["wire_sha256"]
        pins.update({"f5_events": args.f5_events, "caveats": caveats, "groups_sha256": groups_sha256})
        # Only under the rank rule, so a store a stage-4 run started keeps its pins.
        pins.update({"link": args.link} if args.link == "rank" else {})
        try:
            sender.start(pins)
        except store_mod.Stopped:
            store.close()
            raise
        result["run_id"] = run_id
    try:
        for first in firsts:
            record = chain.group(first, groups[first["group_id"]], sender, replay, oracle)
            if caveats:
                record["caveats"] = caveats
            records.append(record)
        reason = "completed"
    except store_mod.Stopped as why:
        stop = {"code": why.code, "message": str(why), "group": getattr(why, "record", None)}
        if stop["group"] is not None:
            stop["group"]["worst_case_micro_usd"] = summary([stop["group"]])["worst_case_micro_usd"]
            stop["group"].update({"caveats": caveats} if caveats else {})
        reason = why.code
    except BaseException as why:
        reason = f"crashed: {type(why).__name__}"
        raise
    finally:
        if sender is not None:
            sender.end(reason)
            result["spent_micro_usd"] = sender.store.spent()
            sender.store.close()
    if picker is not None and stop is None:
        picker.finish()
        if args.pick_pool:
            result["pick_pool_sha256"] = trial_c_pick.write_pool(args.pick_pool, pick_header, picker)
    result.update({"stopped": stop, "summary": summary(records), "groups": records})
    return result


def refusal(why) -> int:
    status = getattr(why, "status", EXIT_STOPPED)
    error = {"code": why.code, "message": str(why), "retryable": status == store_mod.EXIT_TRANSIENT, "details": {}, "suggestions": []}
    sys.stderr.write(json.dumps({"error": error}) + "\n")
    return status


def groups_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py groups", description="Trial C's group list and oracle phrases from Trial B2's panel")
    parser.add_argument("--panel", required=True, help=f"{PANEL_FILE} that trial_b.py panel wrote for B2 (step 13, or M5 with --more)")
    parser.add_argument("--panel-result", required=True, help="the JSON that same panel command printed (--json)")
    parser.add_argument("--phrases", nargs=2, action="append", required=True, metavar=("LINES_1", "LINES_2"),
                        help="per draw (B2, then b2-more), each series' returned label lines, 5 TAB-separated fields")
    parser.add_argument("--out", required=True, help="a folder for groups.ndjson and oracle.ndjson")
    args = parser.parse_args(argv)
    try:
        result = run_groups(args.panel, args.panel_result, [tuple(pair) for pair in args.phrases], pathlib.Path(args.out))
    except probe.Refused as why:
        return refusal(why)
    sys.stdout.write(json.dumps(result, sort_keys=True) + "\n")
    return result["exit"]


def main(argv: list[str] | None = None, env=None, clock=None, sleep=None, transport_factory=store_mod.UrllibTransport) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ["groups"]:
        return groups_main(argv[1:])
    if argv[:1] == ["lost-filers"]:
        return lost_main(argv[1:])
    if argv[:1] == ["bars"]:
        import trial_c_bars

        return trial_c_bars.main(argv[1:])
    if argv[:1] == ["expand"]:
        import trial_c_expand

        return trial_c_expand.main(argv[1:], env or os.environ.get, clock or (lambda: dt.datetime.now(dt.timezone.utc)), sleep or time.sleep, transport_factory)
    if argv[:1] == ["class-phrase"]:
        import trial_c_class

        return trial_c_class.main(argv[1:], env or os.environ.get, clock or (lambda: dt.datetime.now(dt.timezone.utc)), sleep or time.sleep, transport_factory)
    if argv[:1] == ["pick"]:
        import trial_c_pick

        return trial_c_pick.main(argv[1:], env or os.environ.get, clock or (lambda: dt.datetime.now(dt.timezone.utc)), sleep or time.sleep, transport_factory)
    if argv[:1] and argv[0] in ("kind-replay", "read-batches", "read-check", "read-picks", "arm-pairs", "arm-rule"):
        import trial_c_arms

        return trial_c_arms.main(argv)
    if argv[:1] == ["route-price"]:
        listing_factory = store_mod.ListingTransport if transport_factory is store_mod.UrllibTransport else transport_factory
        return route_price_main(argv[1:], env or os.environ.get, clock or (lambda: dt.datetime.now(dt.timezone.utc)), sleep or time.sleep, listing_factory)
    parser = argparse.ArgumentParser(prog="trial_c.py", description=__doc__.splitlines()[0])
    parser.add_argument("--window", required=True, help="the window file window.py wrote")
    parser.add_argument("--census", required=True, help="the export.py file of Trial C's A")
    parser.add_argument("--groups", required=True, help=f"the group list, a {GROUPS_SCHEMA} file")
    parser.add_argument("--prompt-seal", required=True, help="the stage-2 prompt's seal file; the prompt files lie beside it")
    parser.add_argument("--question-seal", help="the stage-4 question document's seal file")
    parser.add_argument("--provider", help="the one provider stage 2 is pinned to")
    parser.add_argument("--a3-excludes", action="store_true", help="A-3 passed: the named flag excludes")
    parser.add_argument("--stage2-replay", help="dry run: stage-2 answers as message contents, one per group and draw")
    parser.add_argument("--link", choices=LINK_MODES, default="stage4", help=f"`rank` links the top {RANK_K} of each category's ranking and builds no stage-4 request (answer 93.1)")
    parser.add_argument("--f5-events", type=int, help="F-5's count of distinct events over Trial C's groups (needed with --send); below 20 every result is marked")
    parser.add_argument("--lead", action="store_true", help="dry run: stage 3 adds BM25 over each section's first 500 tokens (answer 94.1)")
    parser.add_argument("--expansion", help="dry run: a `trial_c.py expand --send` result; its terms join each category's query (answer 94.1)")
    parser.add_argument("--fold-ies", action="store_true", help="dry run, --link rank: index and queries fold a token ending in `ie` to `y` (search loop c3)")
    parser.add_argument("--fill", help="dry run, --link rank: a `trial_c.py class-phrase --send` result; its phrase is the category of a group no draw gives one (search loop c3)")
    parser.add_argument("--pick-pool", help="dry run, --link rank: write each category list's top 30 filers, masked, for `trial_c.py pick` (search loop R1)")
    parser.add_argument("--pick-top", type=int, help="with --pick-pool or --pick: the pool's filers per list, 10 to 30 (default 30; Trial B2's search arms: 10)")
    parser.add_argument("--pick-words", type=int, help="with --pick-pool or --pick: the words of each filer's text, 1 to 400 (default 80; Trial B2's search arms: 400)")
    parser.add_argument("--pick", help="dry run, --link rank: a `trial_c.py pick --send` result; its picks are the links, `none` no link (search loop R1)")
    parser.add_argument("--oracle", help="oracle.ndjson of trial_c.py groups: the labellers' category phrase per group, for the 0-USD oracle arm")
    parser.add_argument("--send", action="store_true", help="send to the vendors; needs --r1-marker, --store, --provider")
    parser.add_argument("--r1-marker", help="the registered R-1 marker file: a pass, the owner's E1 after B2's in between (fallback_E1), or the owner's override (answer 92.1)")
    parser.add_argument("--panel-result", help="with --send: the JSON trial_b.py panel printed for the B2 panel the R-1 marker names")
    parser.add_argument("--store", help="Trial C's own store folder (with --send)")
    parser.add_argument("--out", required=True, help="the result JSON file to write")
    args = parser.parse_args(argv)
    if args.send and not args.store:
        return refusal(probe.Refused("invalid_argument", "--send needs --store: Trial C's own store folder"))
    env = env or os.environ.get
    clock = clock or (lambda: dt.datetime.now(dt.timezone.utc))
    sleep = sleep or time.sleep
    out = pathlib.Path(args.out)
    try:
        if not out.parent.is_dir() or not os.access(out.parent, os.W_OK | os.X_OK):
            raise probe.Refused("invalid_argument", f"--out names a file in {out.parent}, which does not exist or is not writable")
        result = run(args, env, clock, sleep, transport_factory)
    except (probe.Refused, store_mod.Stopped) as why:
        return refusal(why)
    try:
        out.write_text(json.dumps(result, sort_keys=True) + "\n", encoding="utf-8")
    except OSError as why:
        again = "with --send, a rerun on the same --store reads every answered request back at 0 USD and rebuilds the result"
        return refusal(probe.Refused("output_unwritten", f"{args.out} could not be written ({why.strerror}); {again}", EXIT_STOPPED))
    stopped = result["stopped"] and {"code": result["stopped"]["code"], "message": result["stopped"]["message"], "group_id": (result["stopped"]["group"] or {}).get("group_id")}
    envelope = {"schema": SCHEMA, "mode": result["mode"], "stopped": stopped, "caveats": result["caveats"], "spent_micro_usd": result.get("spent_micro_usd")}
    sys.stdout.write(json.dumps(envelope | result["summary"], sort_keys=True) + "\n")
    return EXIT_STOPPED if result["stopped"] else probe.EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
