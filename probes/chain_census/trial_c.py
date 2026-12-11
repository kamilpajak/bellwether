"""Trial C of the linking trials: stages 2, 3 and 4 on one group list, as a dry run or a paid run.

Rules: docs/design/architecture.md section 3.5, "Linking trials A-D", Trial C, and the stage-2 design
it registers (`ripple-category/3`; checks 0-8). Built before R-1 under the owner's answer 13 of
2026-12-10: not merged, and no paid call before R-1 passes, which `trial_c_store.authorise` holds.
Without `--send` nothing leaves the machine and no store is opened. Stdlib only.
"""

from __future__ import annotations

import argparse
import array
import collections
import datetime as dt
import fractions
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

import probe
import trial_a
import trial_b
import trial_c_store as store_mod

SCHEMA = "chain_census.trial_c/1"
GROUPS_SCHEMA = "chain_census.trial_c.groups/1"
EXTRACT_VERSION = "d6daabfc59033d7f29f389c76d27b9b1ec57f732383fc8509d4001a6ce1f9db8"
MAX_GROUPS = 60
LABELS = ("category", "not_category")
EXIT_STOPPED = 8

# Sealed files this trial may read: the seal file's own sha256, as the registration records it.
REGISTERED_PROMPTS = {"ripple-category/3": "537333ee5e804c8d3a64eb0eb31e3d37c6ac0dcb75b5c2f6249b04776d92bd73"}
# `None`: registered by name; its loader seal's sha256 is recorded once the seal exists.
REGISTERED_QUESTIONS: dict[str, str | None] = {"ripple-link/4": "a1addc0bf831bb5cde2951906835c6262ce5f808c05cde0dab334993410d266f"}
PROMPT_FILES = ("system.txt", "user.txt")
PAIR_LINE = "system.txt+user.txt"
PLACEHOLDER = "{state}"
SEAL_LINE = re.compile(r"^([0-9a-f]{64})  (\S+)")

# ---- stage 2 (STAGE2-FINAL sections 1, 2.4, 2.5) ----------------------------------------------

STAGE2_MODEL = "deepseek/deepseek-v4.1-flash-20260910"
STAGE2_INPUT_PRICE = 50_500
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
MASK = "[COMPANY]"
MASK_ADDRESS = "https://example.com"
# Owner answer 34 (2026-12-11) for both placeholders; answers 29 and 30 (2026-12-11), with 22, 26 and
# 23's "never a single common word", for what is hidden.
# Rules: docs/design/architecture.md, Trial C implementation details, row "name masking".
NAME, TICKER = "name", "ticker"
NAME_MIN = 2
EXCHANGE = (
    r"(?:NYSE(?:[ \t]+(?:American|Arca|MKT))?"
    r"|(?:Nasdaq|NASDAQ)(?:[ \t]+(?:Global[ \t]+Select|Global|Capital|Stock|GS|GM|CM)(?:[ \t]+Market)?)?"
    r"|AMEX|Cboe|TSXV|TSX|OTCQX|OTCQB|OTC)"
)
BEFORE_TICKER = re.compile(r"(?<![A-Za-z0-9])" + EXCHANGE + r"\s*:\s*$")
TICKER_LOOKBACK = 80
LEGAL_FORMS = probe.LEGAL - {"the", "of", "and"}
JOINED_FORMS = frozenset(("as", "bv", "cv", "spa", "sab"))
LETTER_GAP = re.compile(r"[./]")
SENTENCE_END = re.compile(r"[\"'”’)\]]*(?:[ \t]*(?:\r?\n|\Z)|\s+[A-Z])")
TLD = r"(?:com|net|org|gov|edu|info|biz|io|ai|co|us|ca|uk|de|fr|nl|ch|il|in|cn|hk|tw|jp|kr|sg|au|mx|br|tr)"
ADDRESS = re.compile(
    r"(?:https?://|www\.)[^\s<>\"“”]+"
    r"|[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+"
    r"|(?<![A-Za-z0-9.@/-])[A-Za-z0-9][A-Za-z0-9-]*(?:\.[A-Za-z0-9-]+)*\." + TLD + r"(?:/[^\s<>\"“”]*)?(?![A-Za-z0-9@-])"
)
ADDRESS_TAIL = ".,;:!?)]}'\"’”"
SHORT_SUFFIXES = frozenset(("usa", "us", "america", "americas", "international", "intl", "global", "worldwide", "adr"))
CONNECTORS = frozenset(("the", "of", "and", "for", "de"))
SPELLED = {"corporation": "corp", "incorporated": "inc", "company": "co", "limited": "ltd"}
ANNOTATION = re.compile(r"\s*/\s*(?:[A-Za-z]{2,}[A-Za-z ]*)?/?\s*$")
WRITTEN_LOWER = re.compile(r"(?<![A-Za-z0-9./@])[a-z0-9]+(?![A-Za-z0-9/@]|\.[A-Za-z0-9])")
COMMON_FILERS = 2
WORD = re.compile(r"[A-Za-z0-9]+")
NAME_GAP = re.compile(r"[ ,.&'-]*")

# ---- stage 4 (FINAL section 4.4, v1 section 4.3) ----------------------------------------------

STAGE4_MODEL = "typesafe/jev-1.13-20260917"
STAGE4_INPUT_PRICE = 42_000
STAGE4_CEILING = 1_504
STAGE4_STORY_BYTES = 6_000
QUESTIONS_SCHEMA = "modelgate.questions/1"
MAX_QUESTIONS_BYTES = 22_600
STATE_HEADINGS = (
    "Category of companies:\n",
    f"\n\nPassage of one company's annual report (its names written as \"{MASK}\" and every web or mail address as \"{MASK_ADDRESS}\"):\n",
    "\n\nNews story (its first 6,000 bytes):\n",
)
VERDICT_READS = {
    "passage_kind": ("business_description",),
    "company_in_category": ("sells_it_today", "develops_not_yet_sold", "buys_or_uses_it"),
    "event_concerns_business": ("directly", "through_its_category"),
}
NARROW = ("sells_it_today",)
ANSWERED = ("linked", "not_linked", "bad_passage")
REUSABLE = ANSWERED
ARMS = ("category", "near_negative", "random_control")
# The twin arm, owner answers 29 and 31 (2026-12-11): docs/design/architecture.md, Trial C
# implementation details, row "twin arm". Seed, share, floor, both tests and alpha fixed before any send.
TWIN_SEED = "link-twin/1:"
TWIN_SHARE_PERCENT = 20
TWIN_FLOOR = 30
TWIN_SENDS = ("twin", "repeat")
REPEAT_DRAW = 1
TWIN_ALPHA = fractions.Fraction(5, 100)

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
    orders = {q["id"]: [o["id"] for o in q["options"]] for q in doc["questions"]}
    for question, needed in VERDICT_READS.items():
        if question not in orders or not set(needed) <= set(orders[question]):
            raise probe.Refused("questions_mismatch", f"the document lacks {question} or an option the verdict reads")
    wire = encode_questions(doc["questions"])
    if len(wire.encode()) > MAX_QUESTIONS_BYTES:
        raise probe.Refused("questions_mismatch", f"the encoded questions exceed {MAX_QUESTIONS_BYTES} bytes")
    return {"name": name, "wire": wire, "orders": orders}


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
    except (ValueError, KeyError, IndexError, TypeError):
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
    except ValueError:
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


class FullIndex(probe.Index):
    """Whole sections with every token posted: stage-2 keywords are unknown until stage 2 answers."""

    def add(self, filing: probe.Filing, text: str) -> None:
        counted = probe.tokens_of(text)
        doc = len(self.length)
        filing.doc = doc
        self.length.append(sum(counted.values()))
        self.filing.append(filing)
        for token, tf in counted.items():
            self.posting.setdefault(token, array.array("I")).append(doc)
            self.tfs.setdefault(token, array.array("I")).append(tf)


def read_register(path: str) -> dict:
    """Rosters and filings of the export Trial C reads (amendment (3), decisions 3 and 8)."""
    if not pathlib.Path(path).is_file():
        raise probe.Refused("input_absent", f"{path} does not exist", probe.EXIT_ABSENT)
    meta, rosters, filings, summary, stories, offset = None, [], [], None, 0, 0
    index = FullIndex(set())
    carriers: dict[str, set[str]] | None = None
    writers: dict[str, set[str]] = collections.defaultdict(set)
    with open(path, "rb") as handle:
        for line in handle:
            record = json.loads(line)
            kind = record.get("type")
            if kind == "meta":
                if record.get("schema") != probe.EXPORT_SCHEMA:
                    raise probe.Refused("input_schema_mismatch", f"export schema {record.get('schema')!r}")
                if record.get("extract_version") != EXTRACT_VERSION:
                    raise probe.Refused("extract_version_mismatch", f"the export reads cut {str(record.get('extract_version'))[:8]}, not cut v2")
                meta = record
            elif kind == "roster":
                if carriers is not None:
                    raise probe.Refused("input_schema_mismatch", "a roster line after a filing line: export.py writes every roster copy first")
                rosters.append(probe.Roster(record))
            elif kind == "story":
                stories += 1
            elif kind == "filing":
                filing = probe.Filing(record)
                filing.offset = offset
                filings.append(filing)
                if carriers is None:
                    if meta is None:
                        raise probe.Refused("input_schema_mismatch", "a filing line before the meta line")
                    carriers = word_carriers(rosters, probe.micros(meta["at"]))
                if filing.candidate and record.get("text") is not None:
                    index.add(filing, record["text"])
                    written_lower(writers, carriers, filing, record["text"])
            elif kind == "summary":
                summary = record
            offset += len(line)
    if meta is None or summary is None:
        raise probe.Refused("input_missing", "the export holds no meta or no summary line: it was cut short")
    if summary.get("lines") != {"roster": len(rosters), "story": stories, "filing": len(filings)}:
        raise probe.Refused("input_missing", f"the export counts {summary.get('lines')}, read otherwise")
    if not rosters or not filings:
        raise probe.Refused("input_missing", "the export holds no roster or no filing line")
    at = probe.micros(meta["at"])
    common = common_words(writers)
    masks = name_masks_at(rosters, at, common)
    return {"meta": meta, "at": at, "rosters": rosters, "filings": filings, "index": index, "path": path, "masks": masks, "common": common}


def word_carriers(rosters: list[probe.Roster], at: int) -> dict[str, set[str]]:
    """Each one-word form of the roster copy at `at` and the CIKs that carry it; none without a copy."""
    if probe.roster_at(rosters, at) is None:
        return {}
    carriers: dict[str, set[str]] = collections.defaultdict(set)
    for cik, rows in roster_rows_at(rosters, at).items():
        for word in one_word_forms(rows):
            carriers[word].add(cik)
    return carriers


def written_lower(writers: dict[str, set[str]], carriers: dict[str, set[str]], filing: probe.Filing, text: str) -> None:
    """Adds the filer to each carried word this section writes in lower case, outside a web or mail
    address, unless one of the section's filers carries the word."""
    if not carriers:
        return
    for word in set(WRITTEN_LOWER.findall(text)) & carriers.keys():
        if len(writers[word]) < COMMON_FILERS and not filing.ciks & carriers[word]:
            writers[word].add(filing.lowest)


def section_text(register: dict, filing: probe.Filing) -> str:
    with open(register["path"], "rb") as handle:
        handle.seek(filing.offset)
        return json.loads(handle.readline())["text"]


def ranked(corpus: probe.Corpus, query: collections.Counter, t: int) -> list[str]:
    """CIKs in BM25 order on the corpus at `t`; ties go to the lower CIK (probe.Corpus.search)."""
    _size, docs = corpus.search(query, t, [])
    return [corpus.index.filing[doc].lowest for doc in docs]


def by_cik(ciks: set[str]) -> list[str]:
    return sorted(ciks, key=int)


def exclusions(text: str, roster: probe.Roster | None, named_may_exclude: bool) -> dict[str, list[str]]:
    """Tagged companies (resolved issuer, or every CIK of a tag's ticker and exchange) and, when A-3
    lets the flag exclude, the companies the text names. They never enter a new-link arm."""
    if roster is None:
        return {"is_issuer": [], "possible_issuer": [], "named_in_story": []}
    issuer = set(probe.resolve_story(text, roster)["ciks"])
    tagged = {
        cik
        for _at, exchange, ticker in probe.tags_of(text)
        for cik, _key, listed in roster.by_ticker.get(ticker, [])
        if exchange is not None and listed == exchange
    }
    named = trial_a.named_ciks(text, trial_a.flag_keys(roster)) if named_may_exclude else set()
    return {"is_issuer": by_cik(issuer), "possible_issuer": by_cik(tagged - issuer), "named_in_story": by_cik(named - tagged - issuer)}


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
        for token in probe.tokens_of(word):
            found = {doc for doc in posting.get(token, ()) if eligible[doc]}
            docs = found if docs is None else docs & found
        if docs:
            return True
    return False


def category_search(corpus: probe.Corpus, category: dict, t: int, skip: set[str], seed: str) -> dict:
    """Keywords only, as the set of their tokens (STAGE2-FINAL section 3.1)."""
    query = collections.Counter(dict.fromkeys(probe.tokens_of(" ".join(category["keywords"])), 1))
    order = ranked(corpus, query, t)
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


def name_words(name: str | None) -> list[str]:
    """A roster name as lower-case words: a trailing `/..` mark of 0 or ≥ 2 letters dropped, a
    leading `the` dropped, a trailing run of ≥ 2 one-letter words that spells a legal form joined
    (`S.A.`, `A/S`), and spelled-out legal forms written short."""
    words = probe.RUN.findall(ANNOTATION.sub("", name or "").lower())
    words = words[1:] if words[:1] == ["the"] else words
    run = len(words)
    while run and len(words[run - 1]) == 1:
        run -= 1
    if len(words) - run >= 2 and "".join(words[run:]) in LEGAL_FORMS | JOINED_FORMS:
        words = words[:run] + ["".join(words[run:])]
    return [SPELLED.get(word, word) for word in words]


def name_forms(name: str | None) -> tuple[list[str], list[str]]:
    """The full name (less trailing legal forms), which answer 29 masks, and the short form (also
    less trailing place words and `adr`, unless that leaves a connector such as `of` last), which
    only the common-word definition still reads (`one_word_forms`)."""
    full = name_words(name)
    while full and full[-1] in LEGAL_FORMS | JOINED_FORMS:
        full.pop()
    short = list(full)
    while short and short[-1] in LEGAL_FORMS | JOINED_FORMS | SHORT_SUFFIXES:
        if short[-1] in SHORT_SUFFIXES and len(short) >= 2 and short[-2] in CONNECTORS:
            break
        short.pop()
    return full, short


def one_word_forms(rows: list[tuple[str | None, str | None]]) -> set[str]:
    """Every form of these rows that is one word: a full name, a short form, the name's first word
    or a ticker, lower case."""
    found = {form[0] for name, _ticker in rows for form in name_forms(name) if len(form) == 1}
    found |= {words[0] for name, _ticker in rows if (words := name_words(name))}
    return found | {s[0].lower() for _name, ticker in rows if len(s := WORD.findall(ticker or "")) == 1}


def name_mask(rows: list[tuple[str | None, str | None]], common: frozenset[str] = frozenset()) -> frozenset[tuple[tuple[str, ...], str]]:
    """Answer 29, per roster row: the full name (`NAME`, any case; a one-word name that is a common
    word takes the name's next word) and the ticker (`TICKER`, in exchange notation only)."""
    mask: set[tuple[tuple[str, ...], str]] = set()
    for name, ticker in rows:
        words = name_words(name)
        phrase = tuple(name_forms(name)[0])
        if len(phrase) == 1 and phrase[0] in common:
            phrase = tuple(words[:2]) if len(words) >= 2 else ()
        if len("".join(phrase)) >= NAME_MIN:
            mask.add((phrase, NAME))
        symbol = tuple(WORD.findall((ticker or "").upper()))
        if symbol:
            mask.add((symbol, TICKER))
    return frozenset(mask)


def roster_rows_at(rosters: list[probe.Roster], at: int) -> dict[str, list[tuple[str | None, str | None]]]:
    roster = probe.roster_at(rosters, at)
    if roster is None:
        raise probe.Refused("input_missing", "no roster copy is visible at the export's instant")
    rows: dict[str, list] = collections.defaultdict(list)
    for cik, name, ticker, _exchange in roster.rows:
        rows[str(int(cik))].append((name, ticker))
    return rows


def common_words(writers: dict[str, set[str]]) -> frozenset[str]:
    """Answer 23's "single common word": written in lower case in the held sections of at least
    `COMMON_FILERS` filers, none of which carries that word as a one-word form."""
    return frozenset(word for word, filers in writers.items() if len(filers) >= COMMON_FILERS)


def name_masks_at(rosters: list[probe.Roster], at: int, common: frozenset[str] = frozenset()) -> dict[str, frozenset[tuple[tuple[str, ...], str]]]:
    return {cik: name_mask(found, common) for cik, found in roster_rows_at(rosters, at).items()}


def joined(text: str, words: list[re.Match], start: int, end: int) -> bool:
    """Words start..end-1 are separated by spaces and `,.&'-` only."""
    return all(NAME_GAP.fullmatch(text, words[n - 1].end(), words[n].start()) for n in range(start + 1, end))


def overlaps(spans: list[tuple[int, int]], start: int, end: int) -> bool:
    return any(s < end and start < e for s, e in spans)


def taken_legal(text: str, words: list[re.Match], lower: list[str], at: int) -> int:
    """How many words at `at` are one legal form written with a capital: a legal-form word, or ≥ 2
    one-letter words parted by `.` or `/` that spell one (`L.P.`, `A/S`); 0 when none."""
    if not words[at].group()[0].isupper():
        return 0
    if lower[at] in LEGAL_FORMS:
        return 1
    end = at + 1
    while end < len(words) and len(lower[end]) == 1 and LETTER_GAP.fullmatch(text, words[end - 1].end(), words[end].start()):
        end += 1
    return end - at if len(lower[at]) == 1 and end - at >= 2 and "".join(lower[at:end]) in LEGAL_FORMS | JOINED_FORMS else 0


def name_end(text: str, words: list[re.Match], lower: list[str], stop: int) -> tuple[int, int]:
    """From the word after a match: the legal-form words taken in, and the span's end, which takes a
    period right after them (`Inc.`, `L.P.`, `Bancorp.`) unless that period also ends the sentence."""
    while stop < len(words) and joined(text, words, stop - 1, stop + 1) and (count := taken_legal(text, words, lower, stop)):
        stop += count
    end = words[stop - 1].end()
    if text[end : end + 1] == "." and not SENTENCE_END.match(text, end + 1):
        end += 1
    return stop, end


def address_spans(text: str) -> list[tuple[int, int]]:
    """Each web or mail address, less trailing punctuation."""
    spans = []
    for found in ADDRESS.finditer(text):
        end = found.end()
        while end > found.start() and text[end - 1] in ADDRESS_TAIL:
            end -= 1
        spans.append((found.start(), end))
    return spans


def name_spans(text: str, mask: frozenset[tuple[tuple[str, ...], str]]) -> list[tuple[int, int]]:
    """Character spans of `mask` in `text`, none inside a web or mail address: full names first, the
    longest match at each word, spelled-out legal forms compared short; then tickers in exchange
    notation."""
    words = list(WORD.finditer(text))
    lower = [SPELLED.get(found.group().lower(), found.group().lower()) for found in words]
    names = [phrase for phrase, kind in mask if kind == NAME]
    addresses = address_spans(text)
    spans: list[tuple[int, int]] = []

    def free(start: int, end: int) -> bool:
        return not overlaps(addresses, start, end) and not overlaps(spans, start, end)

    n = 0
    while n < len(words):
        stop, end = n, None
        for phrase in names:
            last = n + len(phrase)
            if tuple(lower[n:last]) == phrase and joined(text, words, n, last) and last > stop:
                stop, end = name_end(text, words, lower, last)
        if end is None or not free(words[n].start(), end):
            n += 1
            continue
        spans.append((words[n].start(), end))
        n = stop
    for symbol in sorted((phrase for phrase, kind in mask if kind == TICKER), key=lambda s: (-len(s), s)):
        pattern = re.compile(r"(?<![A-Za-z0-9])" + r"[.\-/]".join(map(re.escape, symbol)) + r"(?![A-Za-z0-9])")
        for found in pattern.finditer(text):
            after = BEFORE_TICKER.search(text[max(0, found.start() - TICKER_LOOKBACK) : found.start()])
            if after and free(found.start(), found.end()):
                spans.append((found.start(), found.end()))
    return sorted(spans)


def mask_text(text: str, mask: frozenset[tuple[tuple[str, ...], str]], written: str = MASK, address: str | None = MASK_ADDRESS) -> str:
    """Each span `name_spans` finds becomes `written`, and each web or mail address `address`;
    `address` None leaves the addresses as written."""
    spans = [(start, end, written) for start, end in name_spans(text, mask)]
    if address is not None:
        spans += [(start, end, address) for start, end in address_spans(text)]
    out, last = [], 0
    for start, end, by in sorted(spans):
        out += [text[last:start], by]
        last = end
    out.append(text[last:])
    return "".join(out)


def cut_bytes(text: str, limit: int) -> str:
    return text.encode()[:limit].decode(errors="ignore")


def best_passage(register: dict, corpus: probe.Corpus, cik: str, tokens: list[str]) -> tuple[str, str] | None:
    """The filer's passage that scores highest for the category tokens, scored with its names
    blanked and its addresses as written; ≤ 3,500 B masked, and as written for the twin arm."""
    filing = corpus.best.get(cik)
    if filing is None:
        return None
    mask = frozenset().union(*(register["masks"].get(c, frozenset()) for c in filing.ciks))
    passages = trial_a.passages_of(section_text(register, filing))
    if not passages:
        return None
    counted = [probe.tokens_of(mask_text(p, mask, " ", None)) for p in passages]
    lengths = [sum(c.values()) for c in counted]
    mean = (sum(lengths) / len(lengths)) or 1.0
    eligible, posting = corpus.eligible, corpus.index.posting
    rarity = {t: probe.idf(corpus.size, sum(1 for d in posting.get(t, ()) if eligible[d])) for t in tokens}

    def score(n: int) -> float:
        return sum(rarity[t] * probe.weight(counted[n][t], lengths[n], mean) for t in tokens if counted[n][t])

    chosen = max(range(len(passages)), key=lambda n: (score(n), -n))
    return cut_bytes(mask_text(passages[chosen], mask), trial_a.PASSAGE_BYTES), cut_bytes(passages[chosen], trial_a.PASSAGE_BYTES)


# ---- stage 4: the request and the verdict ----------------------------------------------------


def stage4_state(category_text: str, passage: str, story: str) -> str:
    head, middle, tail = STATE_HEADINGS
    return f"{head}{category_text}{middle}{passage}{tail}{cut_bytes(story, STAGE4_STORY_BYTES)}"


def stage4_body(questions: dict, state: str) -> bytes:
    """modelgate's `modelgate.request/2` layout: model, state, questions, in that order."""
    return f'{{"model":{quoted(STAGE4_MODEL)},"state":{quoted(state)},"questions":{questions["wire"]}}}'.encode()


def twin_share(candidates: int) -> int:
    """Twins owed after `candidates` twin candidates: 20%, rounded up."""
    return -(-candidates * TWIN_SHARE_PERCENT // 100)


def twin_keys(one: dict) -> list[str]:
    """The keys of a pair's twin sends still to be asked."""
    return [one[send]["key"] for send in TWIN_SENDS if send in one and "outcome" not in one[send]]


def twin_digest(group_id: str, draw: int, cik: str) -> str:
    return digest(f"{TWIN_SEED}{group_id}:{draw}:{cik}".encode())


def upper_tail(k: int, n: int) -> fractions.Fraction:
    """P(X ≥ k) for X ~ Binomial(n, 1/2), exact; 1 when n is 0."""
    return fractions.Fraction(sum(math.comb(n, i) for i in range(k, n + 1)), 2**n)


def excess_flips(unmasked_only: int, repeat_only: int) -> dict:
    """Answer 31's first test: the one-sided exact test on the paired flip indicators, i.e. the
    exact binomial on the discordant pairs, more unmasking flips than repeat flips."""
    p = upper_tail(unmasked_only, unmasked_only + repeat_only)
    return {"unmasked_only": unmasked_only, "repeat_only": repeat_only, "p_one_sided": float(p), "significant": p <= TWIN_ALPHA}


def one_way(to_linked: int, from_linked: int) -> dict:
    """Answer 31's second test: the exact two-sided McNemar test on `linked` masked against unmasked."""
    p = min(fractions.Fraction(1), 2 * upper_tail(max(to_linked, from_linked), to_linked + from_linked))
    return {"to_linked": to_linked, "from_linked": from_linked, "p_two_sided": float(p), "significant": p <= TWIN_ALPHA}


def smallest_significant(against: int, room: int, sides: int) -> int | None:
    """The smallest count, against `against` discordant pairs the other way, that a test of `sides`
    sides reads as significant within `room` pairs; None when no count that fits is."""
    return next((k for k in range(against, room + 1) if sides * upper_tail(k, k + against) <= TWIN_ALPHA), None)


def smallest_excess(against: int, read: int, sides: int) -> dict:
    """Answer 32: the smallest excess over `against` a test could read as a brand effect at `read`
    pairs, as a count and as a share of the pairs read."""
    count = smallest_significant(against, read - against, sides) if read else None
    return {"against": against, "needed": count, "excess_share": None if count is None else (count - against) / read}


def twin_reading(records: list[dict]) -> dict:
    """Answer 31: of the twin pairs whose masked, unmasked and repeated verdicts all came back, each
    distinct key triple once, a brand effect only when either test is significant at alpha 0.05; else
    no measurable brand effect."""
    asked = [one for record in records for one in record["stage4"] if "twin" in one]
    answered = [one for one in asked if all(side.get("verdict") in ANSWERED for side in (one, one["twin"], one["repeat"]))]
    read = list({(one["key"], one["twin"]["key"], one["repeat"]["key"]): one for one in answered}.values())
    unmasked = [one["verdict"] != one["twin"]["verdict"] for one in read]
    repeated = [one["verdict"] != one["repeat"]["verdict"] for one in read]
    linked = [(one["verdict"] == "linked", one["twin"]["verdict"] == "linked") for one in read]
    excess = excess_flips(sum(u and not r for u, r in zip(unmasked, repeated)), sum(r and not u for u, r in zip(unmasked, repeated)))
    lean = one_way(sum(after and not before for before, after in linked), sum(before and not after for before, after in linked))
    if not read:
        reading = "not_read"
    else:
        reading = "brand_effect" if excess["significant"] or lean["significant"] else "no_measurable_brand_effect"
    return {
        "candidates": sum(1 for record in records for one in record["stage4"] if one.get("unmasked_differs")),
        "twins": dict(sorted(collections.Counter(one["twin"]["selected_by"] for one in asked).items())),
        "read_pairs": len(answered),
        "read": len(read),
        "unmasked_differ": sum(unmasked),
        "repeat_differ": sum(repeated),
        "unmasked_interval": trial_b.wilson(sum(unmasked), len(read)),
        "repeat_interval": trial_b.wilson(sum(repeated), len(read)),
        "excess_flips": excess,
        "one_way": lean,
        "smallest_detectable": {
            "excess_flips": smallest_excess(excess["repeat_only"], len(read), 1),
            "one_way": smallest_excess(min(lean["to_linked"], lean["from_linked"]), len(read), 2),
        },
        "reading": reading,
    }


def is_probability(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def verdict(body: bytes, orders: dict, counted: tuple[str, ...] = VERDICT_READS["company_in_category"]) -> str:
    """v1 section 4.3, fixed before any answer: top option by argmax, ties to the option listed first."""
    try:
        answers = json.loads(body).get("answers") or {}
    except (ValueError, AttributeError):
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


def read_groups(path: str) -> dict[str, str]:
    """The Trial C group list: a meta line, then one `group_id` and its label a line, at most 60."""
    lines = read_ndjson(path)
    if not lines or lines[0].get("schema") != GROUPS_SCHEMA:
        raise probe.Refused("input_schema_mismatch", f"{path} is not a {GROUPS_SCHEMA} file")
    groups = {line["group_id"]: line.get("label") for line in lines[1:]}
    if len(groups) != len(lines) - 1 or any(label not in LABELS for label in groups.values()):
        raise probe.Refused("input_unparseable", "a group is listed twice or carries another label")
    if not groups or len(groups) > MAX_GROUPS:
        raise probe.Refused("invalid_argument", f"{len(groups)} groups: Trial C takes 1 to {MAX_GROUPS}")
    return groups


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
    return {} if path is None else {line["group_id"]: line["phrase"] for line in read_ndjson(path)}


# ---- one group, group-atomic ------------------------------------------------------------------


STAGE4_GROUP_CALLS = STAGE2_DRAWS * 2 * (TOP + (NEAR[1] - NEAR[0]) + 1)


TWIN_GROUP_CALLS = len(TWIN_SENDS) * twin_share(STAGE4_GROUP_CALLS)


def group_bound(stage2_ceiling_micros: int) -> int:
    """The most one group can cost: every stage-2 and stage-4 call and both sends of every twin its
    share can owe at its ceiling, each retried once."""
    return 2 * (STAGE2_DRAWS * stage2_ceiling_micros + (STAGE4_GROUP_CALLS + TWIN_GROUP_CALLS) * STAGE4_CEILING)


class Chain:
    def __init__(self, register: dict, prompt: dict, questions: dict | None, provider: str, named_may_exclude: bool):
        self.register, self.prompt, self.questions, self.provider = register, prompt, questions, provider
        self.named_may_exclude = named_may_exclude
        self.corpus = probe.Corpus(register["index"], register["filings"], "held")
        self.memory = VerdictMemory()
        self.stage2_ceiling = stage2_ceiling(prompt)
        self.candidates, self.twins = 0, 0
        self.spare: list[tuple[str, str, dict, tuple[bytes, bytes]]] = []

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
        protected = keys_by_first(roster_names(roster, named))
        skip = named | {lowest for lowest, filing in self.corpus.best.items() if filing.ciks & named}
        roster_keys = keys_by_first(name for _c, name, _t, _e in (roster.rows if roster else []))
        record = {"group_id": group_id, "observed_at": first["observed_at"], "label": label, "excluded": excluded}
        record["excluded_co_filers"] = by_cik(skip - named)
        record["corpus_held"] = self.corpus.size
        story_query = probe.tokens_of(text)
        record["story_text"] = [c for c in ranked(self.corpus, story_query, t) if c not in skip][:TOP]
        if group_id in oracle:
            record["oracle"] = [c for c in ranked(self.corpus, probe.tokens_of(oracle[group_id]), t) if c not in skip][:TOP]
        unsent = 0
        if sender is not None:
            for draw in range(STAGE2_DRAWS):
                refused, planned, _body = self.stage2_request(first, draw)
                unsent += refused is None and not sender.store.is_final(planned["key"])
        if unsent:
            sender.reserve(unsent * 2 * self.stage2_ceiling + 2 * (STAGE4_GROUP_CALLS + TWIN_GROUP_CALLS) * STAGE4_CEILING)
        draws = []
        for draw in range(STAGE2_DRAWS):
            read = self.stage2(first, draw, protected, roster_keys, sender, replay)
            for n, category in enumerate(read["categories"]):
                category.update(category_search(self.corpus, category, t, skip, f"{group_id}:{draw}:{n}"))
            draws.append(read)
        record["draws"] = draws
        record["stage4"] = self.stage4(first, draws, sender, reserved=bool(unsent))
        return record

    def stage4(self, first: dict, draws: list[dict], sender, reserved: bool = False) -> list[dict]:
        """One request per (draw, company): the category that ranks it higher carries it; a verdict the
        memory holds for the company is reused and nothing is sent. A group whose stage-2 draws were all
        read back reserves here: each request and twin not answered for good at its ceiling, retried once."""
        best: dict[tuple[int, str], tuple] = {}
        for draw, read in enumerate(draws):
            for n, category in enumerate(read["categories"]):
                for priority, arm in enumerate(ARMS):
                    for rank, cik in enumerate(category[arm]):
                        place = (priority, rank, n)
                        if (draw, cik) not in best or place < best[(draw, cik)][0]:
                            best[(draw, cik)] = (place, arm)
        requests, planned = [], []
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
        self.choose_twins(first["group_id"], planned)
        if sender is not None and not reserved:
            keys = [one["key"] for one, _entry, bodies in planned if bodies is not None]
            keys += [key for one, _entry, bodies in planned if bodies is not None for key in twin_keys(one)]
            sender.reserve(sum(2 * STAGE4_CEILING for key in keys if not sender.store.is_final(key)))
        for one, entry, bodies in planned:
            if bodies is not None:
                self.ask(one, bodies[0], first["group_id"], sender)
                self.ask_twin(one, bodies, first["group_id"], sender)
            if one["arm"] == "category" and (one.get("verdict") in REUSABLE or one["outcome"] == "not_sent"):
                entry["verdicts"][one["cik"]] = one.get("verdict")
        return requests

    def choose_twins(self, group_id: str, planned: list[tuple]) -> None:
        """Twin candidates are the pairs whose masked and unmasked bodies differ. A group owes 20% of
        the candidates so far, rounded up, less the twins chosen before it, taken by the lowest seeded
        digest; candidates not taken stay spare for the floor until 30 twins are chosen."""
        found = []
        for one, _entry, bodies in planned:
            if bodies is not None:
                one["unmasked_differs"] = bodies[0] != bodies[1]
                if one["unmasked_differs"]:
                    found.append((twin_digest(group_id, one["draw"], one["cik"]), group_id, one, bodies))
        found.sort(key=lambda item: item[0])
        self.candidates += len(found)
        owed = max(0, twin_share(self.candidates) - self.twins)
        for _digest, _group, one, bodies in found[:owed]:
            self.mark_twin(one, bodies, "share")
        self.spare = [] if self.twins >= TWIN_FLOOR else self.spare + found[owed:]

    def mark_twin(self, one: dict, bodies: tuple[bytes, bytes], selected_by: str) -> None:
        """The unmasked twin and answer 31's repeat: the masked body again, under its own key."""
        masked, unmasked = bodies
        worst = stage4_worst(unmasked)
        one["twin"] = {"key": request_key("stage4", unmasked, 0), "bytes": len(unmasked), "worst_case": worst, "selected_by": selected_by}
        one["repeat"] = {"key": request_key("stage4", masked, REPEAT_DRAW), "bytes": len(masked), "worst_case": stage4_worst(masked)}
        if worst > STAGE4_CEILING:
            one["twin"]["outcome"] = "per_call_ceiling"
            one["repeat"]["outcome"] = "twin_over_ceiling"
        self.twins += 1

    def top_up(self, sender) -> None:
        """After the last group: spare candidates by the lowest seeded digest, until min(30, candidates)
        twins are chosen; reserved and sent as a group is."""
        owed = min(TWIN_FLOOR, self.candidates) - self.twins
        if owed <= 0:
            return
        chosen = sorted(self.spare, key=lambda item: item[0])[:owed]
        for _digest, _group, one, bodies in chosen:
            self.mark_twin(one, bodies, "floor")
        if sender is not None:
            keys = [key for _d, _g, one, _b in chosen for key in twin_keys(one)]
            sender.reserve(sum(2 * STAGE4_CEILING for key in keys if not sender.store.is_final(key)))
        for _digest, group_id, one, bodies in chosen:
            self.ask_twin(one, bodies, group_id, sender)

    def prepare(self, one: dict, category: dict, first: dict) -> tuple[bytes, bytes] | None:
        """The masked body and its unmasked twin, or None with the outcome that keeps the pair unsent."""
        if self.questions is None:
            one["outcome"] = "no_question_document"
            return None
        passage = best_passage(self.register, self.corpus, one["cik"], category["tokens"])
        if passage is None:
            one["outcome"] = "no_passage"
            return None
        masked, unmasked = (stage4_body(self.questions, stage4_state(category["text"], text, first["text"])) for text in passage)
        worst, key = stage4_worst(masked), request_key("stage4", masked, 0)
        one.update({"key": key, "bytes": len(masked), "worst_case": worst})
        if worst > STAGE4_CEILING:
            one["outcome"] = "per_call_ceiling"
            return None
        return masked, unmasked

    def ask_twin(self, one: dict, bodies: tuple[bytes, bytes], group_id: str, sender) -> None:
        """A chosen pair's two twin sends after its masked one: unmasked, then the masked repeat."""
        if "twin" in one:
            self.ask(one["twin"], bodies[1], group_id, sender)
            self.ask(one["repeat"], bodies[0], group_id, sender)

    def ask(self, one: dict, body: bytes, group_id: str, sender) -> None:
        """One stage-4 request, a pair's or its twin's, through the sender's caps; a twin over its
        ceiling already carries its outcome."""
        if "outcome" in one:
            return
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
    worst += sum(one[send]["worst_case"] for r in records for one in r["stage4"] if "twin" in one for send in TWIN_SENDS)
    return {
        "groups": len(records),
        "stage2_outcomes": dict(sorted(stage2.items())),
        "categories": sum(len(read["categories"]) for r in records for read in r["draws"]),
        "stage4_outcomes": dict(sorted(stage4.items())),
        "stage4_reused": sum(1 for r in records for one in r["stage4"] if "reused_from" in one),
        "twin": twin_reading(records),
        "worst_case_micro_usd": worst,
        "cap_micro_usd": store_mod.CAP_MICROS,
    }


def run(args, env, clock, sleep, transport_factory=store_mod.UrllibTransport) -> dict:
    authority = store_mod.authorise(args.send, args.r1_marker)
    if authority is not None and (not args.provider or args.provider == UNPINNED):
        raise probe.Refused("provider_missing", "--send needs --provider: one pinned provider")
    if args.provider and len(args.provider.encode()) > PROVIDER_MAX_BYTES:
        raise probe.Refused("invalid_argument", f"--provider is over {PROVIDER_MAX_BYTES} bytes")
    if authority is not None and args.stage2_replay:
        raise probe.Refused("invalid_argument", "--stage2-replay is for a dry run only")
    if authority is not None and not args.question_seal:
        raise probe.Refused("invalid_argument", "--send needs --question-seal")
    transport = transport_factory(authority, env) if authority is not None else None
    prompt = load_prompt(args.prompt_seal)
    questions = load_questions(args.question_seal) if args.question_seal else None
    groups = read_groups(args.groups)
    firsts = chosen_firsts(args.window, groups)
    register = read_register(args.census)
    if register["at"] < max(f["t"] for f in firsts):
        raise probe.Refused("census_before_groups", "the export's A is before a listed group's first sighting")
    chain = Chain(register, prompt, questions, args.provider or UNPINNED, args.a3_excludes)
    replay, oracle = read_replay(args.stage2_replay), read_oracle(args.oracle)
    result = {"schema": SCHEMA, "mode": "send" if authority else "dry_run", "prompt": prompt["name"]}
    result.update({"prompt_pair_sha256": prompt["pair_sha256"], "questions": questions["name"] if questions else None})
    result.update({"provider": chain.provider, "extract_version": EXTRACT_VERSION, "census_at": register["meta"]["at"]})
    result["ceilings_micro_usd"] = {"stage2": chain.stage2_ceiling, "stage4": STAGE4_CEILING, "group": group_bound(chain.stage2_ceiling)}
    sender, records, stop, reason = None, [], None, "crashed"
    if authority is not None:
        store = store_mod.Store(args.store)
        run_id = f"{clock():%Y%m%dT%H%M%S%fZ}-{len(store.run_events('started')) + 1}"
        route = store_mod.Route(STAGE2_MODEL, chain.provider, STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE, STAGE4_INPUT_PRICE)
        sender = store_mod.Sender(store, transport, run_id, route, clock, sleep, store_mod.CAP_MICROS)
        pins = {"stage2_model": STAGE2_MODEL, "stage2_route": store_mod.STAGE2_ROUTE, "stage4_model": STAGE4_MODEL, "provider": chain.provider}
        pins.update({"stage2_price": [STAGE2_INPUT_PRICE, STAGE2_OUTPUT_PRICE], "stage4_price": STAGE4_INPUT_PRICE})
        pins.update({"prompt_pair_sha256": prompt["pair_sha256"], "questions": questions["name"], "r1_marker": authority.marker_sha256})
        try:
            sender.start(pins)
        except store_mod.Stopped:
            store.close()
            raise
        result["run_id"] = run_id
    try:
        for first in firsts:
            records.append(chain.group(first, groups[first["group_id"]], sender, replay, oracle))
        chain.top_up(sender)
        reason = "completed"
    except store_mod.Stopped as why:
        stop = {"code": why.code, "message": str(why)}
        reason = why.code
    except BaseException as why:
        reason = f"crashed: {type(why).__name__}"
        raise
    finally:
        if sender is not None:
            sender.end(reason)
            result["spent_micro_usd"] = sender.store.spent()
            sender.store.close()
    result.update({"stopped": stop, "summary": summary(records), "groups": records})
    return result


def main(argv: list[str] | None = None, env=None, clock=None, sleep=None, transport_factory=store_mod.UrllibTransport) -> int:
    parser = argparse.ArgumentParser(prog="trial_c.py", description=__doc__.splitlines()[0])
    parser.add_argument("--window", required=True, help="the window file window.py wrote")
    parser.add_argument("--census", required=True, help="the export.py file of Trial C's A")
    parser.add_argument("--groups", required=True, help=f"the group list, a {GROUPS_SCHEMA} file")
    parser.add_argument("--prompt-seal", required=True, help="the stage-2 prompt's seal file; the prompt files lie beside it")
    parser.add_argument("--question-seal", help="the stage-4 question document's seal file")
    parser.add_argument("--provider", help="the one provider stage 2 is pinned to")
    parser.add_argument("--a3-excludes", action="store_true", help="A-3 passed: the named flag excludes")
    parser.add_argument("--stage2-replay", help="dry run: stage-2 answers as message contents, one per group and draw")
    parser.add_argument("--oracle", help="the labellers' category phrase per group, for the 0-USD oracle arm")
    parser.add_argument("--send", action="store_true", help="send to the vendors; needs --r1-marker, --store, --provider")
    parser.add_argument("--r1-marker", help="the registered R-1 pass marker file")
    parser.add_argument("--store", help="Trial C's own store folder (with --send)")
    parser.add_argument("--out", required=True, help="the result JSON file to write")
    args = parser.parse_args(argv)
    if args.send and not args.store:
        parser.error("--send needs --store")
    env = env or os.environ.get
    clock = clock or (lambda: dt.datetime.now(dt.timezone.utc))
    sleep = sleep or time.sleep
    try:
        result = run(args, env, clock, sleep, transport_factory)
    except (probe.Refused, store_mod.Stopped) as why:
        status = getattr(why, "status", EXIT_STOPPED)
        error = {"code": why.code, "message": str(why), "retryable": status == store_mod.EXIT_TRANSIENT, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return status
    pathlib.Path(args.out).write_text(json.dumps(result, sort_keys=True) + "\n", encoding="utf-8")
    sys.stdout.write(json.dumps({"schema": SCHEMA, "mode": result["mode"], "stopped": result["stopped"], **result["summary"]}, sort_keys=True) + "\n")
    return EXIT_STOPPED if result["stopped"] else probe.EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
