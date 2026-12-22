"""Trial C's own store, its send gate and its one keyed socket (architecture section 3.5, Trial C).

The store follows modelgate's ledger: every table refuses UPDATE and DELETE, one writer holds the
LOCK file, a request's blob is on disk before its row, an attempt is `opened` before the socket and
`answered` and `finalised` in one transaction after it. A send needs a `SendAuthority`, which only
`authorise` returns, and only for `--send` with the R-1 marker whose sha256 is registered here.
`ListingTransport` reads the route list and robots.txt with no key (answer 89.1).
"""

from __future__ import annotations

import datetime as dt
import decimal
import errno
import fcntl
import hashlib
import http.client
import json
import math
import os
import pathlib
import re
import sqlite3
import stat
import urllib.error
import urllib.request

import probe
import trial_b

USER_VERSION = 2
EXIT_TRANSIENT = 7
LOCK = "LOCK"
DATABASE = "trial-c.sqlite"
BLOBS = "blobs"
OUTCOMES = ("ok", "empty", "unparseable", "failed")
FINAL = ("ok", "empty", "unparseable")
DDL = """
CREATE TABLE run_events (run_id TEXT NOT NULL, event TEXT NOT NULL, at TEXT NOT NULL, detail TEXT NOT NULL,
  PRIMARY KEY (run_id, event));
CREATE TABLE requests (idempotency_key TEXT PRIMARY KEY, stage TEXT NOT NULL CHECK (stage IN ('route', 'stage2', 'stage4')),
  group_id TEXT NOT NULL, request_sha256 TEXT NOT NULL, body_bytes INTEGER NOT NULL, worst_case INTEGER NOT NULL);
CREATE TABLE attempt_events (attempt_id TEXT NOT NULL, event TEXT NOT NULL
  CHECK (event IN ('opened', 'answered', 'finalised', 'abandoned')),
  idempotency_key TEXT NOT NULL REFERENCES requests (idempotency_key), at TEXT NOT NULL, worst_case INTEGER,
  status INTEGER, failure TEXT, response_sha256 TEXT, outcome TEXT, cost INTEGER, model TEXT, provider TEXT,
  pinned_provider TEXT, price_input INTEGER, price_output INTEGER, route_read TEXT,
  PRIMARY KEY (attempt_id, event));
"""
APPEND_ONLY = "CREATE TRIGGER {table}_no_{verb} BEFORE {verb} ON {table} BEGIN SELECT RAISE(ABORT, 'append only'); END;"
TABLES = ("run_events", "requests", "attempt_events")

# The R-1 marker this trial sends under. None until the commit that registers R-1's pass, the owner's
# E1 after B2 (answer 88.6) or the owner's override (answer 92.1) writes its sha256 here.
R1_MARKER_SHA256: str | None = "4a8e4bad30752520fd68fefba0b6425f20dc8cdcca67a7c8daf0a2b5fb5d6776"
R1_MARKER_SCHEMA = "chain_census.trial_c.r1_marker/1"
# Answer 85.9 (d): a pass marker records "pass (Trial B2, link-pre/7)".
R1_MARKER_NEEDS = {"r1": "pass", "r1_both_agents": "pass", "r1_either_agent": "pass", "r1g": "g2_killed", "block": "b2", "rubric": "link-pre/7"}
# Answers 80.2, 85.5 and 88.6: after B2's in between or `cannot_discriminate` the owner's E1 opens the
# gate, R-1g not read; `not_readable`, a kill or the test block's verdict does not.
R1_FALLBACK = "fallback_E1"
R1_FALLBACK_NEEDS = {"r1": R1_FALLBACK, "block": "b2", "owner_choice": "E1"}
R1_FALLBACK_VERDICTS = ("in_between", "cannot_discriminate")
# Answer 92.1: Trial C on the B2 rehearsal week whatever its panel decided, reversing 88.11 for that
# run alone, so the override opens only on the rehearsal panel's file; `not_readable` opens nothing.
R1_OVERRIDE = "owner_override"
R1_OVERRIDE_NEEDS = {"r1": R1_OVERRIDE, "block": "b2", "owner_answer": "92.1"}
R1_OVERRIDE_VERDICTS = {"pass": "passed", "in_between": "in between", "cannot_discriminate": "could not discriminate", "kill": "killed"}
R1_OVERRIDE_PANEL_SHA256 = "182dbfc4ce36e5439890c4a244584ead93c5bae6772b03d90b4ba8a0c169b0ea"
# Answer 93.2: Trial C on B2 after B2 kills E1. B2's panel sha256, written by TC6's commit after B2's
# panel (2026-12-22) killed R-1; while None a 93.2 marker is refused. It opens on a kill of R-1 or F-1 only.
R1_OVERRIDE_B2_ANSWER = "93.2"
R1_OVERRIDE_B2_PANEL_SHA256: str | None = "0e45be9a9cb5fcf4ba3efa3a147b4d06f18312de7430fdacd7d527c733700cfc"
OVERRIDE_CAVEAT = "E1 R-1 {} on this week; Trial C run under owner answer {}"
OVERRIDE_B2_CAVEAT = "B2's decision kills {} on this week; Trial C run under owner answer {}"
DECISION_NAMES = {"r1": "R-1", "f1": "F-1"}
# Amendment 2026-12-17 (2) rows 2 and 3: a key beyond these is "anything else", refused.
MARKER_NAMES = ("schema", "panel_sha256", "panel_result_sha256")
R1_MARKER_KEYS = frozenset((*MARKER_NAMES, *R1_MARKER_NEEDS))
R1_FALLBACK_KEYS = frozenset((*MARKER_NAMES, *R1_FALLBACK_NEEDS, "b2_verdict"))
R1_OVERRIDE_KEYS = frozenset((*MARKER_NAMES, *R1_OVERRIDE_NEEDS, "panel_verdict"))
# Answer 88.11: a kill of R-1 or F-1 in B2's decision stops Trial C, under a pass or a fallback marker;
# either marker names the panel command's JSON result that holds that decision.
PASS_DECISION = {"verdict": "pass", "r1": "pass"}
DECISION_READS = {"r1": ("pass", "in_between", "kill"), "f1": ("report", "kill")}
KILL = "kill"
E1_CAVEAT = "E1 recall not established"
SHA256_HEX = re.compile(r"[0-9a-f]{64}")

# Public vendor addresses, as modelgate's `wire::ENDPOINT`; no argument names another.
STAGE2_ENDPOINT = "https://openrouter.ai/api/v1/chat/completions"
STAGE4_ENDPOINT = "https://openrouter.ai/api/v1/systemone"
STAGE2_ROUTE = "deepseek/deepseek-v4.1-flash"
ROUTE_LIST_ENDPOINT = f"https://openrouter.ai/api/v1/models/{STAGE2_ROUTE}/endpoints"
KEY_FILE_VARIABLE = "BELLWETHER_MODEL_KEY_FILE"
CALL_TIMEOUT_S = 60
RESPONSE_LIMIT_BYTES = 1 << 20


def now_text(at: dt.datetime) -> str:
    return at.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---- the send gate ---------------------------------------------------------------------------


class SendAuthority:
    """Proof that `authorise` read a registered R-1 marker. Nothing else constructs one. `caveat` is the
    label every record of a fallback run carries; `panel_sha256` and `verdict` name the B2 panel the
    marker was written from, which the sent group list must come from."""

    _seal = object()

    def __init__(self, seal: object, marker_sha256: str, panel_sha256: str, verdict: str, caveat: str | None = None):
        if seal is not SendAuthority._seal:
            raise probe.Refused("send_unauthorised", "a send authority is made only by authorise()")
        self.marker_sha256, self.panel_sha256, self.verdict = marker_sha256, panel_sha256, verdict
        self.caveat = caveat


def b2_decision(result_path: str | None, marker: dict, expected: dict, refusal: str, kill_stops: bool = True) -> dict:
    """The decision of the `trial_b.py panel` result an R-1 marker names by sha256: B2's, of the panel
    file the marker names, holding `expected`, and killing neither R-1 nor F-1 (else `refusal`) unless
    `kill_stops` is false (answer 92.1)."""
    named = marker.get("panel_result_sha256")
    if not isinstance(named, str) or not SHA256_HEX.fullmatch(named):
        raise probe.Refused("r1_marker_no_panel_result", "the R-1 marker names no sha256 of the B2 panel result it was written from")
    if not result_path:
        raise probe.Refused("send_needs_panel_result", "--send needs --panel-result: B2's decision decides whether the R-1 marker opens the gate")
    path = pathlib.Path(result_path)
    if not path.is_file():
        raise probe.Refused("input_absent", f"{result_path} does not exist", probe.EXIT_ABSENT)
    raw = path.read_bytes()
    if sha256(raw) != named:
        raise probe.Refused("panel_result_mismatch", f"{result_path} has sha256 {sha256(raw)[:12]}…, not the one the marker names")
    try:
        result = json.loads(raw)
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"{result_path} is not one JSON value") from why
    result = result if isinstance(result, dict) else {}
    decision = result.get("decision") if isinstance(result.get("decision"), dict) else {}
    files = result.get("files") if isinstance(result.get("files"), dict) else {}
    found = (result.get("schema"), result.get("command"), result.get("block"), files.get("panel.ndjson"))
    held = {key: decision.get(key) for key in expected}
    if found != (trial_b.SCHEMA, "panel", trial_b.B2, marker.get("panel_sha256")) or held != expected:
        raise probe.Refused("panel_result_mismatch", f"{result_path} is not the B2 panel result of the panel and decision the marker names: {found}, {held}")
    if any(decision.get(key) not in values for key, values in DECISION_READS.items()):
        raise probe.Refused("panel_result_mismatch", f"{result_path} holds no R-1 and F-1 decision: {decision}")
    killed = sorted(key for key in DECISION_READS if decision[key] == KILL)
    if killed and kill_stops:
        raise probe.Refused(refusal, f"B2's decision kills {' and '.join(killed)}: the R-1 marker does not open the gate (answer 88.11)")
    return decision


def authorise(send: bool, marker_path: str | None, panel_result_path: str | None = None) -> SendAuthority | None:
    """None for a dry run. For `--send`: the marker file, its registered sha256, its verdicts and B2's
    decision from the panel result it names; an override marker (answer 92.1 on the rehearsal panel, 93.2 on
    B2's once registered) reads the decision and opens on a kill too."""
    if not send:
        return None
    if not marker_path:
        raise probe.Refused("send_needs_r1_marker", "--send needs --r1-marker: no paid call before R-1 passes or the owner's E1 is registered")
    if R1_MARKER_SHA256 is None:
        raise probe.Refused("r1_marker_unregistered", "no R-1 marker is registered: neither R-1's pass nor the owner's E1 after B2")
    path = pathlib.Path(marker_path)
    if not path.is_file():
        raise probe.Refused("r1_marker_absent", f"{marker_path} does not exist", probe.EXIT_ABSENT)
    raw = path.read_bytes()
    digest = sha256(raw)
    if digest != R1_MARKER_SHA256:
        raise probe.Refused("r1_marker_mismatch", f"{marker_path} has sha256 {digest[:12]}…, not the registered one")
    try:
        marker = json.loads(raw)
    except ValueError as why:
        raise probe.Refused("r1_marker_unparseable", f"{marker_path}: {why}") from why
    if not isinstance(marker, dict) or marker.get("schema") != R1_MARKER_SCHEMA:
        raise probe.Refused("r1_marker_unparseable", f"{marker_path} is not a {R1_MARKER_SCHEMA} object")
    panel = marker.get("panel_sha256")
    if not isinstance(panel, str) or not SHA256_HEX.fullmatch(panel):
        raise probe.Refused("r1_marker_no_panel", f"{marker_path} names no sha256 of the B2 panel.ndjson it was written from")
    if marker.get("r1") == R1_OVERRIDE:
        answer = marker.get("owner_answer")
        bindings = {R1_OVERRIDE_NEEDS["owner_answer"]: R1_OVERRIDE_PANEL_SHA256, R1_OVERRIDE_B2_ANSWER: R1_OVERRIDE_B2_PANEL_SHA256}
        needs = {**R1_OVERRIDE_NEEDS, "owner_answer": answer if isinstance(answer, str) and answer in bindings else R1_OVERRIDE_NEEDS["owner_answer"]}
        missed = {key: marker.get(key) for key, value in needs.items() if marker.get(key) != value}
        if missed or marker.get("panel_verdict") not in R1_OVERRIDE_VERDICTS:
            raise probe.Refused("r1_override_refused", f"an override records answer {' or '.join(bindings)} and a verdict of {sorted(R1_OVERRIDE_VERDICTS)}: {missed or marker.get('panel_verdict')}")
        if set(marker) - R1_OVERRIDE_KEYS:
            raise probe.Refused("r1_override_refused", f"an override marker holds keys answer {answer} does not name: {sorted(set(marker) - R1_OVERRIDE_KEYS)}")
        if bindings[answer] is None:
            raise probe.Refused("r1_override_unregistered", f"answer {answer} names no panel yet: TC6's commit registers B2's panel sha256")
        if panel != bindings[answer]:
            raise probe.Refused("r1_override_refused", f"answer {answer} opens its own panel alone, not {panel[:12]}…")
        decision = b2_decision(panel_result_path, marker, {"verdict": marker["panel_verdict"]}, "r1_override_refused", kill_stops=False)
        caveat = OVERRIDE_CAVEAT.format(R1_OVERRIDE_VERDICTS[marker["panel_verdict"]], answer)
        if answer == R1_OVERRIDE_B2_ANSWER:
            killed = [DECISION_NAMES[key] for key in DECISION_READS if decision[key] == KILL]
            if not killed:
                raise probe.Refused("r1_override_refused", f"answer {answer} covers a kill of R-1 or F-1 alone (88.11's stop); B2's decision kills neither")
            caveat = OVERRIDE_B2_CAVEAT.format(" and ".join(killed), answer)
        return SendAuthority(SendAuthority._seal, digest, panel, marker["panel_verdict"], caveat)
    if marker.get("r1") == R1_FALLBACK:
        missed = {key: marker.get(key) for key, value in R1_FALLBACK_NEEDS.items() if marker.get(key) != value}
        if missed or marker.get("b2_verdict") not in R1_FALLBACK_VERDICTS:
            raise probe.Refused("r1_fallback_refused", f"E1 opens the gate only after B2's {' or '.join(R1_FALLBACK_VERDICTS)}: {missed or marker.get('b2_verdict')}")
        if set(marker) - R1_FALLBACK_KEYS:
            raise probe.Refused("r1_fallback_refused", f"a fallback marker holds keys row 3 does not name: {sorted(set(marker) - R1_FALLBACK_KEYS)}")
        b2_decision(panel_result_path, marker, {"verdict": marker["b2_verdict"]}, "r1_fallback_refused")
        return SendAuthority(SendAuthority._seal, digest, panel, marker["b2_verdict"], E1_CAVEAT)
    missed = {key: marker.get(key) for key, value in R1_MARKER_NEEDS.items() if marker.get(key) != value}
    if missed:
        raise probe.Refused("r1_not_passed", f"the marker does not record an R-1 pass of B2 under link-pre/7: {missed}")
    if set(marker) - R1_MARKER_KEYS:
        raise probe.Refused("r1_not_passed", f"a pass marker holds keys row 2 does not name: {sorted(set(marker) - R1_MARKER_KEYS)}")
    b2_decision(panel_result_path, marker, PASS_DECISION, "r1_pass_refused")
    return SendAuthority(SendAuthority._seal, digest, panel, "pass")


# ---- the key and the socket ------------------------------------------------------------------


def read_key(env) -> str:
    """modelgate's `ApiKey::read` rules: the file a variable names, mode 600, one trailing newline."""
    named = env(KEY_FILE_VARIABLE)
    if not named:
        raise probe.Refused("credential_key_missing", f"{KEY_FILE_VARIABLE} is not set")
    path = pathlib.Path(named)
    try:
        mode = path.stat().st_mode
    except FileNotFoundError as why:
        raise probe.Refused("input_absent", f"{KEY_FILE_VARIABLE} names a file that is not there", probe.EXIT_ABSENT) from why
    if mode & (stat.S_IRWXG | stat.S_IRWXO):
        raise probe.Refused("credential_key_exposed", f"{KEY_FILE_VARIABLE} names a file readable by group or others")
    try:
        text = path.read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError) as why:
        raise probe.Refused("io_failed", f"{KEY_FILE_VARIABLE} names a file that could not be read") from why
    value = text[:-1] if text.endswith("\n") else text
    if not value:
        raise probe.Refused("credential_key_missing", f"{KEY_FILE_VARIABLE} names a file that holds no key")
    if any(c.isspace() or not c.isprintable() for c in value):
        raise probe.Refused("input_unparseable", f"{KEY_FILE_VARIABLE} names a key with a control character or space")
    return value


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would carry the Authorization header to an address this file does not name."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Answer:
    """A status and its bytes, or the kind of transport failure, never the client's own text."""

    def __init__(self, status: int | None, body: bytes, failure: str | None):
        self.status, self.body, self.failure = status, body, failure


class UrllibTransport:
    """The only socket of Trial C that carries the key. Made only from a SendAuthority and the key file."""

    def __init__(self, authority: SendAuthority, env):
        if not isinstance(authority, SendAuthority):
            raise probe.Refused("send_unauthorised", "a transport needs a SendAuthority")
        self._key = read_key(env)
        self._opener = urllib.request.build_opener(_NoRedirect())

    def send(self, endpoint: str, body: bytes) -> Answer:
        """A POST of `body`, or for the route list a GET that carries no body."""
        if endpoint not in (STAGE2_ENDPOINT, STAGE4_ENDPOINT, ROUTE_LIST_ENDPOINT):
            raise probe.Refused("invalid_argument", "an endpoint this file does not name")
        listing = endpoint == ROUTE_LIST_ENDPOINT
        request = urllib.request.Request(endpoint, data=None if listing else body, method="GET" if listing else "POST")
        request.add_header("Authorization", f"Bearer {self._key}")
        if not listing:
            request.add_header("Content-Type", "application/json")
        try:
            with self._opener.open(request, timeout=CALL_TIMEOUT_S) as response:
                return Answer(response.status, response.read(RESPONSE_LIMIT_BYTES), None)
        except urllib.error.HTTPError as answered:
            try:
                return Answer(answered.code, answered.read(RESPONSE_LIMIT_BYTES), None)
            except (OSError, http.client.HTTPException):
                return Answer(answered.code, b"", None)
        except TimeoutError:
            return Answer(None, b"", "timeout")
        except urllib.error.URLError:
            return Answer(None, b"", "connection_failed")
        except OSError:
            return Answer(None, b"", "io")
        except http.client.HTTPException:
            return Answer(None, b"", "protocol")


# ---- the public route list, read with no key (answer 89.1) -----------------------------------

ROBOTS_ENDPOINT = "https://openrouter.ai/robots.txt"
CONTACT_VARIABLE = "BELLWETHER_FEED_CONTACT"
# open-web-feed's per-host floor (architecture section 8, row R19), as the 2026-12-10 probes paced it.
LISTING_PACE_S = 7


def read_contact(env) -> str:
    """The User-Agent's contact: observation_lag's check, one token holding local@domain.tld."""
    value = (env(CONTACT_VARIABLE) or "").strip()
    if not any("@" in t and t.split("@", 1)[0] and "." in t.split("@", 1)[1] for t in value.split()):
        raise probe.Refused("credential_contact_missing", f"{CONTACT_VARIABLE} is unset or carries no e-mail address")
    if any(not c.isprintable() for c in value):
        raise probe.Refused("input_unparseable", f"{CONTACT_VARIABLE} holds a control character")
    return value


class ListingTransport:
    """A GET of robots.txt or the route list: no key, no body, no redirect, the contact as User-Agent."""

    def __init__(self, env):
        self._contact = read_contact(env)
        self._opener = urllib.request.build_opener(_NoRedirect())

    def get(self, endpoint: str) -> Answer:
        if endpoint not in (ROBOTS_ENDPOINT, ROUTE_LIST_ENDPOINT):
            raise probe.Refused("invalid_argument", "an endpoint this file does not name")
        request = urllib.request.Request(endpoint, method="GET")
        request.add_header("User-Agent", self._contact)
        try:
            with self._opener.open(request, timeout=CALL_TIMEOUT_S) as response:
                return Answer(response.status, response.read(RESPONSE_LIMIT_BYTES), None)
        except urllib.error.HTTPError as answered:
            try:
                return Answer(answered.code, answered.read(RESPONSE_LIMIT_BYTES), None)
            except (OSError, http.client.HTTPException):
                return Answer(answered.code, b"", None)
        except TimeoutError:
            return Answer(None, b"", "timeout")
        except urllib.error.URLError:
            return Answer(None, b"", "connection_failed")
        except OSError:
            return Answer(None, b"", "io")
        except http.client.HTTPException:
            return Answer(None, b"", "protocol")


# ---- the store -------------------------------------------------------------------------------


MICROS_BOUND = 9e18  # modelgate `cap::micros_of`: no micro count at or past it; SQLite INTEGER ends at 2**63 - 1


def finite(value: int | float) -> bool:
    """`math.isfinite`, and False for an int past float's range, where `math.isfinite` raises OverflowError."""
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def micros_of(cost) -> int | None:
    """A vendor `usage.cost` in USD as micro-USD rounded up; 0, not a cost, or past `MICROS_BOUND` is
    None (modelgate)."""
    if isinstance(cost, bool) or not isinstance(cost, (int, float)) or not finite(cost) or cost <= 0:
        return None
    micros = cost * 1_000_000
    return math.ceil(micros) if micros < MICROS_BOUND else None


def reading_of(status: int | None, body: bytes, member: str) -> dict:
    """modelgate's `response::read`, with `member` the field that holds an answer (`choices` for
    stage 2's chat route, `answers` for stage 4's decide route): outcome, stated cost, model, provider."""
    try:
        parsed = json.loads(body)
    except (ValueError, RecursionError):
        parsed = None
    parsed = parsed if isinstance(parsed, dict) else None
    usage = (parsed or {}).get("usage")
    cost = micros_of(usage.get("cost")) if isinstance(usage, dict) else None
    if status is None or not 200 <= status < 300:
        outcome = "failed"
    elif parsed is None:
        outcome = "unparseable"
    elif parsed.get(member):
        outcome = "ok"
    elif parsed.get("error") is not None:
        outcome = "failed"
    else:
        outcome = "empty"
    model = (parsed or {}).get("model")
    provider = (parsed or {}).get("provider")
    return {
        "outcome": outcome,
        "cost": cost,
        "model": model if isinstance(model, str) else None,
        "provider": provider if isinstance(provider, str) else None,
    }


def stage4_costs(db: sqlite3.Connection) -> list[int]:
    """Stage-4 attempts not `failed`, in the order they closed: the stated cost, else the worst case."""
    rows = db.execute(
        "SELECT o.worst_case, f.cost FROM attempt_events f JOIN attempt_events o ON o.attempt_id = f.attempt_id "
        "AND o.event = 'opened' JOIN requests r ON r.idempotency_key = f.idempotency_key "
        "WHERE f.event = 'finalised' AND r.stage = 'stage4' AND f.outcome != 'failed' ORDER BY f.at, f.attempt_id"
    )
    return [cost if cost else worst for worst, cost in rows]


class Store:
    """One writer under LOCK; opened, swept and checked for its schema before any row is written."""

    def __init__(self, root: str):
        self.root = pathlib.Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        (self.root / BLOBS).mkdir(exist_ok=True)
        self._lock = open(self.root / LOCK, "a+b")
        try:
            fcntl.flock(self._lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as why:
            self._lock.close()
            if why.errno in (errno.EWOULDBLOCK, errno.EAGAIN):
                raise probe.Refused("store_locked", f"{root} is held by another writer", EXIT_TRANSIENT) from why
            raise
        self.db = sqlite3.connect(self.root / DATABASE, isolation_level=None)
        self.db.execute("PRAGMA synchronous = FULL")
        self.db.execute("PRAGMA temp_store = MEMORY")
        version = self.db.execute("PRAGMA user_version").fetchone()[0]
        if version == 0:
            self._create()
        elif version != USER_VERSION:
            raise probe.Refused("input_schema_mismatch", f"store user_version {version}, this code writes {USER_VERSION}")

    def _create(self) -> None:
        script = DDL + "".join(APPEND_ONLY.format(table=t, verb=v) for t in TABLES for v in ("UPDATE", "DELETE"))
        self.db.executescript(f"BEGIN; {script} PRAGMA user_version = {USER_VERSION}; COMMIT;")

    def close(self) -> None:
        self.db.close()
        self._lock.close()

    def put_blob(self, data: bytes) -> str:
        digest = sha256(data)
        target = self.root / BLOBS / digest
        if not target.exists():
            partial = target.with_suffix(".partial")
            with open(partial, "wb") as out:
                out.write(data)
                out.flush()
                os.fsync(out.fileno())
            os.replace(partial, target)
        return digest

    def blob(self, digest: str) -> bytes:
        return (self.root / BLOBS / digest).read_bytes()

    def run_event(self, run_id: str, event: str, at: dt.datetime, detail: dict) -> None:
        self.db.execute("INSERT INTO run_events VALUES (?, ?, ?, ?)", (run_id, event, now_text(at), json.dumps(detail, sort_keys=True)))

    def run_events(self, event: str) -> list[tuple[str, dict]]:
        rows = self.db.execute("SELECT run_id, detail FROM run_events WHERE event = ? ORDER BY at, run_id", (event,))
        return [(run_id, json.loads(detail)) for run_id, detail in rows]

    def sweep(self, at: dt.datetime) -> int:
        """Close every attempt a killed run left open: `abandoned`, counted as spent at its worst case."""
        open_ = self.db.execute(
            "SELECT o.attempt_id, o.idempotency_key FROM attempt_events o WHERE o.event = 'opened' AND NOT EXISTS "
            "(SELECT 1 FROM attempt_events e WHERE e.attempt_id = o.attempt_id AND e.event IN ('answered', 'abandoned'))"
        ).fetchall()
        for attempt_id, key in open_:
            self.db.execute(
                "INSERT INTO attempt_events (attempt_id, event, idempotency_key, at) VALUES (?, 'abandoned', ?, ?)",
                (attempt_id, key, now_text(at)),
            )
        return len(open_)

    def spent(self, runs: set[str] | None = None) -> int:
        """Micro-USD over the whole store, or over the attempts of `runs`: the stated cost where one closed an
        attempt, else its worst case."""
        rows = self.db.execute(
            "SELECT o.attempt_id, o.worst_case, f.cost FROM attempt_events o LEFT JOIN attempt_events f "
            "ON f.attempt_id = o.attempt_id AND f.event = 'finalised' WHERE o.event = 'opened'"
        )
        return sum(cost if cost else worst for attempt_id, worst, cost in rows if runs is None or run_of(attempt_id) in runs)

    def final_answer(self, key: str) -> tuple[str, bytes, str | None] | None:
        """Outcome, response bytes and provider of a request already answered for good; never sent again."""
        row = self.db.execute(
            "SELECT f.outcome, a.response_sha256, f.provider FROM attempt_events f JOIN attempt_events a "
            "ON a.attempt_id = f.attempt_id AND a.event = 'answered' WHERE f.event = 'finalised' AND f.idempotency_key = ? "
            f"AND f.outcome IN ({', '.join('?' * len(FINAL))}) ORDER BY f.at LIMIT 1",
            (key, *FINAL),
        ).fetchone()
        return None if row is None else (row[0], self.blob(row[1]), row[2])

    def is_final(self, key: str) -> bool:
        row = self.db.execute(
            f"SELECT 1 FROM attempt_events WHERE event = 'finalised' AND idempotency_key = ? AND outcome IN ({', '.join('?' * len(FINAL))})",
            (key, *FINAL),
        ).fetchone()
        return row is not None

    def stage4_costs(self) -> list[int]:
        return stage4_costs(self.db)

    def open_attempt(self, key: str, stage: str, group_id: str, body: bytes, worst: int, attempt_id: str, at: dt.datetime,
                     pins: tuple = (None, None, None, None)) -> None:
        """The request blob, its row once, then `opened` with the pinned provider, the price and the route
        read that confirmed them: written and committed before any byte leaves."""
        digest = self.put_blob(body)
        self.db.execute("BEGIN")
        self.db.execute(
            "INSERT OR IGNORE INTO requests VALUES (?, ?, ?, ?, ?, ?)", (key, stage, group_id, digest, len(body), worst)
        )
        self.db.execute(
            "INSERT INTO attempt_events (attempt_id, event, idempotency_key, at, worst_case, pinned_provider, price_input, "
            "price_output, route_read) VALUES (?, 'opened', ?, ?, ?, ?, ?, ?, ?)",
            (attempt_id, key, now_text(at), worst, *pins),
        )
        self.db.execute("COMMIT")

    def close_attempt(self, attempt_id: str, key: str, answer: Answer, reading: dict, got: dt.datetime) -> None:
        """The response blob first, then `answered` and `finalised` in one transaction."""
        digest = self.put_blob(answer.body)
        self.db.execute("BEGIN")
        self.db.execute(
            "INSERT INTO attempt_events (attempt_id, event, idempotency_key, at, status, failure, response_sha256) "
            "VALUES (?, 'answered', ?, ?, ?, ?, ?)",
            (attempt_id, key, now_text(got), answer.status, answer.failure, digest),
        )
        self.db.execute(
            "INSERT INTO attempt_events (attempt_id, event, idempotency_key, at, outcome, cost, model, provider) "
            "VALUES (?, 'finalised', ?, ?, ?, ?, ?, ?)",
            (attempt_id, key, now_text(got), reading["outcome"], reading["cost"], reading["model"], reading["provider"]),
        )
        self.db.execute("COMMIT")


# ---- the guards around every call (registration: "Guards for every trial", Trial C, L9) --------

CAP_MICROS = 1_500_000
QUIET_S = 120
HALF_HOUR_S = 1800
FAILED_IN_A_ROW = 3
L9_AFTER = 50
L9_MAX_MICROS = 200


# The search arms on Trial B2 (amendment 2026-12-19): one loop store holds the dev week's runs and B2's. These pins hold
# over the whole store; a week's group list is pinned per R-1 marker, and every other pin per purpose under that marker.
LOOP_SHARED_PINS = ("model", "route", "provider", "price")
LOOP_MARKER_PINS = ("groups_sha256",)


def run_of(attempt_id: str) -> str:
    """The run an attempt id belongs to: `Sender.next_attempt` appends `-NNNNNN` to the run id."""
    return attempt_id.rsplit("-", 1)[0]


class Stopped(Exception):
    """A registered stop: the run ends with exit 8 and an `ended` row naming `code`."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code


def quiet_wait(at: dt.datetime) -> float:
    """Seconds to wait so that no send falls within 2 minutes of :00 or :30."""
    into = (at.minute % 30) * 60 + at.second + at.microsecond / 1e6
    if into < QUIET_S:
        return QUIET_S - into
    if into > HALF_HOUR_S - QUIET_S:
        return HALF_HOUR_S - into + QUIET_S
    return 0.0


def provider_letters(name: str) -> str:
    return "".join(c for c in name.lower() if c.isalnum())


def same_provider(pinned: str, answered: str) -> bool:
    """Provider names compared on their letters and digits; the route's spelling is not verified."""
    return provider_letters(pinned) == provider_letters(answered)


class Route:
    """Stage 2's registered endpoint (answer 89.5): the model build, the provider and the endpoint's tag,
    its price in µUSD per million input and output tokens, and stage 4's input price."""

    def __init__(self, model: str, provider: str, tag: str, price_input: int, price_output: int, stage4_price: int):
        self.model, self.provider, self.tag = model, provider, tag
        self.price_input, self.price_output, self.stage4_price = price_input, price_output, stage4_price


def price_of(value) -> int | None:
    """A route list price, USD per token as text, in µUSD per million tokens; None unless whole."""
    if isinstance(value, bool) or not isinstance(value, (str, int, float)):
        return None
    try:
        micros = decimal.Decimal(str(value)) * 10**12
        return int(micros) if micros.is_finite() and micros == micros.to_integral_value() else None
    except (ArithmeticError, ValueError):
        return None


PRICED_KEYS = ("prompt", "completion")
TIMED_KEYS = ("utc_start", "utc_end")
OVERRIDES_KEY = "overrides"
DISCOUNT_KEY = "discount"
CACHE_READ_KEY = "input_cache_read"


def term_of(value) -> decimal.Decimal | None:
    """A listed pricing value as a finite decimal ≥ 0; None for anything else, null and bool included."""
    if isinstance(value, bool) or not isinstance(value, (str, int, float)):
        return None
    try:
        parsed = decimal.Decimal(str(value))
    except (ArithmeticError, ValueError):
        return None
    return parsed if parsed.is_finite() and parsed >= 0 else None


def terms_verdict(pricing: dict, skipped: tuple[str, ...], route: Route) -> tuple[str, str] | None:
    """Every pricing key but `skipped`: `discount` 0, `input_cache_read` at most the registered prompt
    price, any other key 0; each may be absent. The listing read 2026-12-17 lists `wafer/us` with
    `input_cache_read` 0.000000018 and `discount` 0. A stop code and why, or None."""
    prompt = decimal.Decimal(route.price_input).scaleb(-12)
    for key in sorted(k for k in pricing if k not in skipped):
        value = term_of(pricing[key])
        if value is None:
            return "price_unparseable", f"the pinned endpoint lists {key!r} as {pricing[key]!r}, not a decimal ≥ 0"
        if key == CACHE_READ_KEY:
            if value > prompt:
                return "price_cache_above_prompt", f"the pinned endpoint lists {key!r} at {value} USD per token, above its prompt price"
        elif value != 0:
            code = "price_discounted" if key == DISCOUNT_KEY else "price_extra_charged"
            return code, f"the pinned endpoint lists {key!r} at {value}"
    return None


BUILD_SEPARATOR = " | "


def endpoint_build(endpoint: dict) -> str | None:
    """The build an endpoint's `name` holds after " | "; the listing read 2026-12-17 has no `canonical_slug`."""
    name = endpoint.get("name")
    return name.split(BUILD_SEPARATOR, 1)[1] if isinstance(name, str) and BUILD_SEPARATOR in name else None


def route_verdict(body: bytes, route: Route) -> tuple[str | None, str, str | None]:
    """The route list against the registered endpoint (answer 89.5): a stop code or None, why, the provider.
    Read: the slug, then only the one endpoint tagged `route.tag`: provider, build in `name`, price and each
    `pricing.overrides` price, all equal to the registration, and every other pricing term of each as
    `terms_verdict` allows. Spellings as listed 2026-12-17T15:17:32Z."""
    try:
        parsed = json.loads(body)
    except (ValueError, RecursionError):
        parsed = None
    data = parsed.get("data") if isinstance(parsed, dict) else None
    if not isinstance(data, dict) or not isinstance(data.get("endpoints"), list):
        return "route_unread", "the route list holds no endpoint list", None
    if data.get("id") != STAGE2_ROUTE or data.get("canonical_slug", route.model) != route.model:
        return "route_changed", f"the route list names {data.get('id')!r} / {data.get('canonical_slug')!r}", None
    tagged = [e for e in data["endpoints"] if isinstance(e, dict) and e.get("tag") == route.tag]
    if len(tagged) != 1:
        return "route_changed", f"the route list lists the pinned endpoint {route.tag!r} {len(tagged)} times", None
    endpoint = tagged[0]
    provider = endpoint.get("provider_name")
    if not isinstance(provider, str) or not same_provider(route.provider, provider):
        return "route_changed", f"the pinned endpoint {route.tag!r} is listed for provider {provider!r}", None
    build = endpoint_build(endpoint)
    if build != route.model:
        return "route_changed", f"the pinned endpoint {route.tag!r} names build {build!r}", provider
    registered = (route.price_input, route.price_output)
    pricing = endpoint.get("pricing") if isinstance(endpoint.get("pricing"), dict) else {}
    price = (price_of(pricing.get("prompt")), price_of(pricing.get("completion")))
    if price != registered:
        return "price_changed", f"the pinned endpoint is listed at {price} µUSD per million tokens", provider
    terms = terms_verdict(pricing, (*PRICED_KEYS, OVERRIDES_KEY), route)
    if terms is not None:
        return *terms, provider
    overrides = pricing.get(OVERRIDES_KEY)
    if OVERRIDES_KEY in pricing and not isinstance(overrides, list):
        return "price_changed", "the pinned endpoint's time-of-day prices are not a list", provider
    for override in overrides or []:
        hours = (override.get("utc_start"), override.get("utc_end")) if isinstance(override, dict) else None
        timed = (price_of(override.get("prompt")), price_of(override.get("completion"))) if isinstance(override, dict) else None
        if timed != registered:
            return "price_changed", f"the pinned endpoint is listed at {timed} µUSD per million tokens for UTC {hours}", provider
        terms = terms_verdict(override, (*PRICED_KEYS, *TIMED_KEYS), route)
        if terms is not None:
            return terms[0], f"{terms[1]} for UTC {hours}", provider
    return None, "the registered route, endpoint, build, price and pricing terms", provider


class Sender:
    """Every vendor call of a run: cap, quiet window, attempt rows, one retry, and the stop rules."""

    def __init__(self, store: Store, transport, run_id: str, route: Route, clock, sleep, cap: int = CAP_MICROS, budget: int | None = None):
        self.store, self.transport, self.run_id, self.route = store, transport, run_id, route
        self.clock, self.sleep, self.cap, self.budget = clock, sleep, cap, budget
        self.marker: str | None = None
        self.failed_in_a_row = 0
        self.attempts = 0

    def start(self, detail: dict, shared: tuple[str, ...] = (), per_marker: tuple[str, ...] = ()) -> None:
        """Sweep, refuse a store a stop rule already closed or whose first run pinned other values, and
        record the run's pins and prices. With `shared` (a store several purposes write, `search-loop/RULE.md`):
        those pins against the store's first run, every pin against the first run of the same `purpose`. With
        `per_marker` too: those pins against the first run under the same `r1_marker`, and the purpose's first run
        is looked for under that marker alone."""
        at = self.clock()
        self.store.sweep(at)
        broken = self.store.run_events("cost_estimate_broken")
        if broken:
            raise Stopped("cost_estimate_broken", f"run {broken[0][0]} saw a cost above its worst case")
        started = self.store.run_events("started")
        if shared and started:
            changed = sorted(k for k in shared if detail.get(k) != started[0][1].get(k))
            if changed:
                raise Stopped("pins_changed", f"run {started[0][0]} pinned other values for {changed}")
            if per_marker:
                started = [one for one in started if one[1].get("r1_marker") == detail.get("r1_marker")]
                changed = sorted(k for k in per_marker if started and detail.get(k) != started[0][1].get(k))
                if changed:
                    raise Stopped("pins_changed", f"run {started[0][0]} pinned other values for {changed} under the same R-1 marker")
            started = [one for one in started if one[1].get("purpose") == detail.get("purpose")]
        if started and started[0][1] != detail:
            changed = sorted(k for k in detail.keys() | started[0][1].keys() if detail.get(k) != started[0][1].get(k))
            raise Stopped("pins_changed", f"run {started[0][0]} pinned other values for {changed}")
        self.check_l9()
        self.marker = detail.get("r1_marker")
        self.store.run_event(self.run_id, "started", at, detail)

    def marker_spent(self) -> int:
        """Micro-USD over this run and every earlier run of the store started under the same R-1 marker."""
        runs = {run for run, detail in self.store.run_events("started") if self.marker and detail.get("r1_marker") == self.marker}
        return self.store.spent(runs | {self.run_id})

    def next_attempt(self) -> str:
        self.attempts += 1
        return f"{self.run_id}-{self.attempts:06d}"

    def clear_to_send(self, stage: str, group_id: str) -> str | None:
        """Wait out the quiet window; for stage 2 then read the route list, again if the read ended
        inside a window. The route read's attempt id, or None for stage 4."""
        while True:
            wait = quiet_wait(self.clock())
            if wait:
                self.sleep(wait)
            if stage != "stage2":
                return None
            route_read = self.check_route(group_id)
            if not quiet_wait(self.clock()):
                return route_read

    def check_route(self, group_id: str) -> str:
        """Read the route list inside its own attempt row; stop unless `route_verdict` passes it. The
        read's attempt id."""
        attempt_id = self.next_attempt()
        key = sha256(f"trial-c/1:route:{attempt_id}".encode())
        self.store.open_attempt(key, "route", group_id, b"", 0, attempt_id, self.clock())
        answer = self.transport.send(ROUTE_LIST_ENDPOINT, b"")
        code, why, listed = route_verdict(answer.body, self.route) if 200 <= (answer.status or 0) < 300 else ("route_unread", f"status {answer.status}, {answer.failure}", None)
        outcome = "ok" if code is None else "failed"
        self.store.close_attempt(attempt_id, key, answer, {"outcome": outcome, "cost": None, "model": STAGE2_ROUTE, "provider": listed}, self.clock())
        if code is not None:
            raise Stopped(code, f"route read {attempt_id}: {why}")
        return attempt_id

    def end(self, reason: str) -> None:
        self.store.run_event(self.run_id, "ended", self.clock(), {"reason": reason, "spent": self.store.spent()})

    def reserve(self, bound: int) -> None:
        """Group-atomic sends: a group starts only when the worst case of what it has left to send fits."""
        if self.store.spent() + bound > self.cap:
            raise Stopped("cost_cap_reached", f"the next group's worst case {bound} µUSD does not fit under the cap")

    def check_l9(self) -> None:
        costs = self.store.stage4_costs()
        if len(costs) >= L9_AFTER and sum(costs[:L9_AFTER]) > L9_MAX_MICROS * L9_AFTER:
            raise Stopped("l9_cost_over", f"the first {L9_AFTER} stage-4 requests cost over {L9_MAX_MICROS} µUSD each")

    def call(self, stage: str, group_id: str, key: str, body: bytes, worst: int) -> tuple[str, bytes]:
        """The outcome and response bytes; an answered request is read back and never sent again."""
        done = self.store.final_answer(key)
        if done is not None:
            outcome, body, provider = done
            if stage == "stage2" and provider and not same_provider(self.route.provider, provider):
                raise Stopped("route_changed", f"request {key[:12]} was answered by another provider in an earlier run")
            return outcome, body
        endpoint, member = (STAGE2_ENDPOINT, "choices") if stage == "stage2" else (STAGE4_ENDPOINT, "answers")
        for attempt in range(2):
            if self.store.spent() + worst > self.cap:
                raise Stopped("cost_cap_reached", f"a call of worst case {worst} µUSD does not fit under the cap")
            if self.budget is not None and self.marker_spent() + worst > self.budget:
                raise Stopped("budget_reached", f"a call of worst case {worst} µUSD does not fit under the R-1 marker's budget of {self.budget} µUSD")
            route_read = self.clear_to_send(stage, group_id)
            if stage == "stage2":
                pins = (self.route.tag, self.route.price_input, self.route.price_output, route_read)
            else:
                pins = (None, self.route.stage4_price, None, None)
            attempt_id = self.next_attempt()
            self.store.open_attempt(key, stage, group_id, body, worst, attempt_id, self.clock(), pins)
            answer = self.transport.send(endpoint, body)
            reading = reading_of(answer.status, answer.body, member)
            self.store.close_attempt(attempt_id, key, answer, reading, self.clock())
            if reading["cost"] is not None and reading["cost"] > worst:
                self.store.run_event(self.run_id, "cost_estimate_broken", self.clock(), {"attempt_id": attempt_id})
                raise Stopped("cost_estimate_broken", f"attempt {attempt_id} cost {reading['cost']} µUSD over {worst}")
            if stage == "stage2" and reading["provider"] and not same_provider(self.route.provider, reading["provider"]):
                raise Stopped("route_changed", f"attempt {attempt_id} was answered by another provider")
            if reading["outcome"] != "failed":
                self.failed_in_a_row = 0
                if stage == "stage4":
                    self.check_l9()
                return reading["outcome"], answer.body
            self.failed_in_a_row += 1
            if self.failed_in_a_row >= FAILED_IN_A_ROW:
                raise Stopped("three_failed", f"{FAILED_IN_A_ROW} calls failed in a row")
            if not (answer.failure or answer.status == 429 or (answer.status or 0) >= 500):
                break
        return "failed", answer.body
