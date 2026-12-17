"""The input of `probe.py`: one local NDJSON file, read from three stores without writing to them.

Remote reads are `sqlite3 -readonly` and `tar -cf -` over ssh, both to stdout, so nothing is
written on the stores' host. The filings database arrives as a `.dump` and is rebuilt here, beside
the blobs the reader needs, so the section text is printed by `filingvault filings show` itself
and carries its recorded digest. Story text, company names and accession numbers stay in the
output file, which never enters the repository.

Stdlib only, plus the `zstd` and `ssh` commands and a built `filingvault`. Every location comes
from the environment and is never committed; an absent one aborts by name (requirement R6).
"""

from __future__ import annotations

import argparse
import datetime as dt
import email.utils
import gzip
import hashlib
import io
import json
import os
import pathlib
import shlex
import sqlite3
import subprocess
import sys
import tarfile

import probe

SSH_VAR = "CENSUS_SSH"
MODELGATE_VAR = "CENSUS_MODELGATE"
NEWS_VAR = "CENSUS_NEWS"
FILINGS_VAR = "CENSUS_FILINGS"
WEEK1_VAR = "CENSUS_WEEK1"
BINARY_VAR = "CENSUS_FILINGVAULT"
WORK_VAR = "CENSUS_WORK"
QUESTION_VERSION = "d71ed865becab8f43806117bb981283e05c26de60400b4af123b411f8c9875d2"
SETS = ("week1", "production")
ROSTER_SOURCE = "roster"
ROSTER_FIELDS = ["cik", "name", "ticker", "exchange"]
EXIT_TRANSIENT = 7
VERSION_DIGITS = 64
SSH_TIMEOUT_S = 1800
HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent.parent
RULES = REPO / "services/filingvault/rules/filingvault.rules.json"
# The linking trials' test window (architecture §3.5, "Linking trials A-D") is unread until it closes.
BLIND_FROM = "2026-12-08T00:00:00Z"
BLIND_UNTIL = "2026-12-15T00:00:00Z"
# Amendment 2026-12-17: Trial B2's week stays unread until it closes.
B2_BLIND_FROM, B2_BLIND_UNTIL = "2026-12-15T00:00:00Z", "2026-12-22T00:00:00Z"
LAG_POLICY = REPO / "services/filingvault/policy/observation-lag.json"

LABELS_SQL = """
SELECT l.story_id, l.observed_at, l.seq, r.state_truncated, r.request_sha256, a.response_sha256
FROM labels l JOIN requests r USING (idempotency_key)
JOIN attempt_events o ON o.idempotency_key = l.idempotency_key AND o.event = 'opened'
JOIN attempt_events a ON a.attempt_id = o.attempt_id AND a.event = 'answered'
JOIN attempt_events f ON f.attempt_id = o.attempt_id AND f.event = 'finalised'
WHERE r.question_version = '{version}' AND r.repeat_index = 0 AND f.outcome = 'ok'
  AND l.observed_at < '{before}' AND f.at <= '{before}'
ORDER BY l.seq
"""
QUESTIONS_SQL = "SELECT file_sha256 FROM question_docs WHERE question_version = '{version}'"
ROSTER_SQL = """
SELECT a.received_at, p.raw_blob, p.headers
FROM attempts a JOIN payloads p USING (attempt_id)
WHERE a.source = '{source}' AND a.verdict = 'usable' AND a.received_at <= '{at}'
ORDER BY a.received_at
"""
FILINGS_SQL = """
SELECT f.accession, f.form, f.period, f.valid_at, f.valid_day, f.valid_tz, f.observed_at,
       f.lowest_cik,
       (SELECT group_concat(x.cik) FROM filers x WHERE x.accession = f.accession) AS ciks,
       a.received_at, a.verdict, s.verdict AS section, s.text_sha256
FROM filings f
LEFT JOIN documents d ON d.accession = f.accession AND d.type = f.form
LEFT JOIN attempts a ON a.seq = d.seq
LEFT JOIN sections s ON s.raw_blob = a.raw_blob AND s.form = f.form AND s.extract_version = ?
ORDER BY f.accession
"""
NEEDED_BLOBS_SQL = """
SELECT raw_blob FROM attempts WHERE raw_blob IS NOT NULL AND kind != 'document'
UNION SELECT raw_blob FROM sections WHERE verdict = 'cut'
"""


def needed(var: str) -> str:
    value = os.environ.get(var, "").strip()
    if not value:
        raise probe.Refused("input_missing", f"environment variable {var} is not set")
    return value


class Store:
    """One store directory, here or behind ssh; every read is a command with no redirection."""

    def __init__(self, root: str, target: str | None = None):
        self.root = root.rstrip("/")
        self.target = target

    def _run(self, argv: list[str], stdin: bytes | None = None) -> bytes:
        command = argv
        if self.target is not None:
            line = " ".join(shlex.quote(part) for part in argv)
            command = ["ssh", "-o", "BatchMode=yes", self.target, line]
        try:
            done = subprocess.run(command, input=stdin, capture_output=True, timeout=SSH_TIMEOUT_S, check=False)
        except (OSError, subprocess.TimeoutExpired) as why:
            raise probe.Refused("remote_unreachable", f"{argv[0]}: {why}", EXIT_TRANSIENT) from why
        if done.returncode != 0:
            detail = done.stderr.decode(errors="replace").strip()[:300]
            raise probe.Refused("remote_failed", f"{argv[0]} exited {done.returncode}: {detail}", EXIT_TRANSIENT)
        return done.stdout

    def sql(self, database: str, query: str) -> list[dict]:
        flat = " ".join(query.split())
        out = self._run(["sqlite3", "-readonly", "-json", f"{self.root}/{database}", flat])
        return json.loads(out) if out.strip() else []

    def dump(self, database: str) -> str:
        return self._run(["sqlite3", "-readonly", f"{self.root}/{database}", ".dump"]).decode()

    def files(self, paths: list[str]) -> dict[str, bytes]:
        """The named files under the store, by path; an absent one is a named abort."""
        if not paths:
            return {}
        listing = ("\n".join(paths) + "\n").encode()
        packed = self._run(["tar", "-cf", "-", "-C", self.root, "-T", "-"], stdin=listing)
        found = {}
        with tarfile.open(fileobj=io.BytesIO(packed), mode="r:") as archive:
            for member in archive:
                handle = archive.extractfile(member)
                if handle is not None:
                    found[member.name] = handle.read()
        absent = [path for path in paths if path not in found]
        if absent:
            raise probe.Refused("input_missing", f"{len(absent)} named files are absent from {self.root}")
        return found


def stories_of(store: Store, name: str, before: str) -> tuple[list[dict], dict]:
    """One label set: each story's two answers, and its text when it passes G1."""
    docs = store.sql("gate.sqlite", QUESTIONS_SQL.format(version=QUESTION_VERSION))
    if len(docs) != 1:
        raise probe.Refused("input_missing", f"{name}: the store holds no question document {QUESTION_VERSION[:8]}")
    blob = f"blobs/{docs[0]['file_sha256']}"
    questions = {q["id"]: q for q in json.loads(store.files([blob])[blob])["questions"]}
    options = {key: [o["id"] for o in questions[key]["options"]] for key in (probe.SIGNIFICANCE, probe.ROLE)}
    rows = store.sql("gate.sqlite", LABELS_SQL.format(version=QUESTION_VERSION, before=before))
    if len({row["story_id"] for row in rows}) != len(rows):
        raise probe.Refused("input_unparseable", f"{name}: a story holds more than one answered label")
    answered = store.files(sorted({f"blobs/{row['response_sha256']}" for row in rows}))
    stories = []
    for row in rows:
        answers = json.loads(answered[f"blobs/{row['response_sha256']}"]).get("answers") or {}
        read = {key: (answers.get(key) or {}).get("probabilities") for key in options}
        stories.append(
            {
                "type": "story",
                "set": name,
                "story_id": row["story_id"],
                "observed_at": row["observed_at"],
                "state_truncated": bool(row["state_truncated"]),
                "answers": read,
                "text": None,
                "request": row["request_sha256"],
            }
        )
    passing = [s for s in stories if (probe.gates_of(s["answers"], options) or {}).get("G1")]
    asked = store.files(sorted({f"blobs/{s['request']}" for s in passing}))
    for story in passing:
        story["text"] = json.loads(asked[f"blobs/{story['request']}"])["state"]
    for story in stories:
        del story["request"]
    return stories, options


def blob_path(digest: str) -> str:
    return f"blobs/sha256/{digest[:2]}/{digest[2:4]}/{digest}.zst"


def unzstd(packed: bytes, dictionaries: list[bytes], digest: str, work: pathlib.Path) -> bytes:
    """The stored bytes of a blob; the digest decides which dictionary, if any, was the right one."""
    source = work / "blob.zst"
    source.write_bytes(packed)
    for number, dictionary in enumerate([None, *dictionaries]):
        argv = ["zstd", "-dc", str(source)]
        if dictionary is not None:
            held = work / f"dictionary.{number}"
            held.write_bytes(dictionary)
            argv[1:1] = ["-D", str(held)]
        done = subprocess.run(argv, capture_output=True, check=False)
        if done.returncode == 0 and hashlib.sha256(done.stdout).hexdigest() == digest:
            for left in work.glob("dictionary.*"):
                left.unlink()
            source.unlink()
            return done.stdout
    raise probe.Refused("input_unparseable", f"blob {digest[:8]} decodes to its digest under no dictionary")


def rosters_of(store: Store, at: str, work: pathlib.Path) -> tuple[list[dict], int]:
    """Every usable roster copy received by `at`, with the two times `roster show` reads."""
    rows = store.sql("commit.sqlite3", ROSTER_SQL.format(source=ROSTER_SOURCE, at=at))
    names = [f"blobs/dictionaries/{d['digest']}" for d in store.sql("commit.sqlite3", "SELECT digest FROM dictionaries")]
    dictionaries = list(store.files(names).values())
    packed = store.files(sorted({blob_path(row["raw_blob"]) for row in rows}))
    copies, refused = [], 0
    for row in rows:
        headers = {name.lower(): value for name, value in json.loads(row["headers"])}
        dated = headers.get("last-modified") or headers.get("date")
        if dated is None:
            raise probe.Refused("input_unparseable", "a roster copy has no last-modified and no date header")
        valid = email.utils.parsedate_to_datetime(dated).astimezone(dt.timezone.utc)
        valid_at = valid.strftime("%Y-%m-%dT%H:%M:%S.%fZ")
        if probe.micros(row["received_at"]) < probe.micros(valid_at):
            refused += 1
            continue
        body = unzstd(packed[blob_path(row["raw_blob"])], dictionaries, row["raw_blob"], work)
        if body[:2] == b"\x1f\x8b":
            body = gzip.decompress(body)
        parsed = json.loads(body)
        if parsed.get("fields") != ROSTER_FIELDS:
            raise probe.Refused("input_schema_mismatch", f"roster fields {parsed.get('fields')!r}")
        copies.append(
            {
                "type": "roster",
                "sha256": row["raw_blob"],
                "valid_at": valid_at,
                "observed_at": row["received_at"],
                "rows": parsed["data"],
            }
        )
    return copies, refused


def copy_filings(store: Store, work: pathlib.Path) -> pathlib.Path:
    """The filings database rebuilt from a dump, and every blob the reader needs not yet here."""
    root = work / "filingvault"
    root.mkdir(parents=True, exist_ok=True)
    (root / "LOCK").touch()
    database = root / "filings.sqlite3"
    database.unlink(missing_ok=True)
    version = store.sql("filings.sqlite3", "PRAGMA user_version")[0]["user_version"]
    local = sqlite3.connect(database)
    local.executescript(store.dump("filings.sqlite3"))
    local.execute(f"PRAGMA user_version = {int(version)}")
    local.commit()
    wanted = [blob_path(digest) for (digest,) in local.execute(NEEDED_BLOBS_SQL)]
    local.close()
    missing = [path for path in wanted if not (root / path).exists()]
    for path, data in store.files(missing).items():
        target = root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    return root


def binary_version(binary: str, root: pathlib.Path) -> tuple[str, int]:
    """The `extract_version` compiled into `filingvault` from the checked-out `filing-contract`,
    and how many held primary documents have no `sections` row under it, by a dry run; any such
    document refuses the export (`uncut_under_version`, architecture §3.5)."""
    argv = [binary, "sections", "extract", "--store", str(root), "--dry-run", "--format", "json"]
    done = subprocess.run(argv, capture_output=True, check=False)
    if done.returncode != 0:
        detail = done.stderr.decode(errors="replace").strip()[:300]
        raise probe.Refused("reader_failed", f"sections extract --dry-run exited {done.returncode}: {detail}")
    try:
        report = json.loads(done.stdout)
    except ValueError as why:
        raise probe.Refused("input_unparseable", f"sections extract --dry-run printed no JSON: {why}") from why
    version, planned = report.get("extract_version"), report.get("planned")
    if not isinstance(version, str) or len(version) != VERSION_DIGITS or not isinstance(planned, int):
        raise probe.Refused("input_unparseable", f"sections extract --dry-run named no extract_version: {version!r}")
    if planned > 0:
        message = f"{planned} held primary documents have no sections row of extract_version {version[:8]}"
        raise probe.Refused("uncut_under_version", message, EXIT_TRANSIENT)
    return version, planned


def filing_records(root: pathlib.Path, at: str, version: str) -> tuple[dict[str, dict], int]:
    """Every stored filing by accession under the named extract version, and the attempt bound at `at`."""
    local = sqlite3.connect(f"file:{root / 'filings.sqlite3'}?mode=ro", uri=True)
    local.row_factory = sqlite3.Row
    rows = local.execute("SELECT count(*) FROM sections WHERE extract_version = ?", (version,)).fetchone()[0]
    if rows == 0:
        raise probe.Refused("extract_version_absent", f"the store holds no sections row of extract_version {version[:8]}")
    closed = probe.stamp(probe.micros(at))
    bound = local.execute("SELECT max(seq) FROM attempts WHERE closed_at <= ?", (closed,)).fetchone()[0]
    if bound is None:
        raise probe.Refused("input_missing", f"no attempt closed by {at}")
    records: dict[str, dict] = {}
    for row in local.execute(FILINGS_SQL, (version,)):
        if row["accession"] in records:
            raise probe.Refused("input_unparseable", "a filing holds two primary documents")
        held = row["verdict"] == "usable" and row["received_at"] is not None and row["received_at"] <= closed
        records[row["accession"]] = {
            "type": "filing",
            "accession": row["accession"],
            "form": row["form"],
            "period": row["period"],
            "valid_at": row["valid_at"],
            "valid_day": row["valid_day"],
            "valid_tz": row["valid_tz"],
            "observed_at": row["observed_at"],
            "lowest_cik": row["lowest_cik"],
            "ciks": (row["ciks"] or row["lowest_cik"]).split(","),
            "held_at": row["received_at"] if held else None,
            "section": row["section"] if held else None,
            "text_sha256": row["text_sha256"],
            "text": None,
        }
    local.close()
    return records, bound


def show(binary: str, root: pathlib.Path, at: str, version: str, bound: int, into: pathlib.Path) -> int:
    """`filingvault filings show` over the local copy, its NDJSON written to `into`."""
    argv = [binary, "filings", "show", "--at", at, "--store", str(root), "--rules", str(RULES)]
    argv += ["--lag-policy", str(LAG_POLICY), "--through-seq", str(bound), "--limit", "10000000"]
    argv += ["--fields", "description_from", "--extract-version", version]
    argv += ["--section-text", "--accept-unmeasured-cut", "--format", "ndjson"]
    with open(into, "wb") as out:
        done = subprocess.run(argv, stdout=out, stderr=subprocess.PIPE, check=False)
    if done.returncode not in (0, 1, 8):
        detail = done.stderr.decode(errors="replace").strip()[:300]
        raise probe.Refused("reader_failed", f"filings show exited {done.returncode}: {detail}")
    return done.returncode


def write_filings(out, records: dict[str, dict], shown: pathlib.Path, at: str) -> dict:
    """Filing lines, each description with the text the reader printed, checked against ours."""
    by_cik: dict[str, list[probe.Filing]] = {}
    for record in records.values():
        filing = probe.Filing(record)
        for cik in filing.ciks:
            by_cik.setdefault(cik, []).append(filing)
    cutoff = probe.micros(at)
    written: set[str] = set()
    disagree = filers = 0
    with open(shown, encoding="utf-8") as lines:
        for line in lines:
            record = json.loads(line)
            if record.get("type") != "filer":
                continue
            filers += 1
            theirs = record.get("description_from")
            ours = probe.description(by_cik.get(str(int(record["cik"])), []), "held", cutoff)
            if (theirs or {}).get("accession") != (ours.accession if ours else None):
                disagree += 1
                continue
            if theirs is None or theirs["accession"] in written:
                continue
            text = theirs["business"]["text"]
            mine = records[theirs["accession"]]
            if hashlib.sha256(text.encode()).hexdigest() != mine["text_sha256"]:
                raise probe.Refused("input_unparseable", "a printed section is not its recorded digest")
            out.write(json.dumps({**mine, "text": text}) + "\n")
            written.add(theirs["accession"])
    if disagree:
        raise probe.Refused("register_disagrees", f"{disagree} of {filers} filers: the reader names another description")
    candidates = 0
    for accession, record in records.items():
        is_candidate = probe.Filing(record).candidate
        candidates += is_candidate
        if accession not in written:
            out.write(json.dumps(record) + "\n")
    return {"filers_shown": filers, "candidates": candidates, "with_text": len(written)}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="export.py", description=__doc__.splitlines()[0])
    parser.add_argument("--at", required=True, help="the run's instant A, like 2026-12-05T14:30:00Z")
    parser.add_argument("--out", required=True, help="the local NDJSON file to write")
    args = parser.parse_args(argv)
    try:
        return export(args.at, pathlib.Path(args.out), dt.datetime.now(dt.timezone.utc))
    except probe.Refused as why:
        retryable = why.status == EXIT_TRANSIENT
        error = {"code": why.code, "message": str(why), "retryable": retryable, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status


def refuse_blind(start: int, end: int, now: dt.datetime) -> None:
    """Refuses a read of stories observed in [start, end) that reaches the test window or Trial B2's
    week before that span closes."""
    for first, until in ((BLIND_FROM, BLIND_UNTIL), (B2_BLIND_FROM, B2_BLIND_UNTIL)):
        lower, upper = probe.micros(first), probe.micros(until)
        if start < upper and end > lower and probe.micros(now.isoformat()) < upper:
            raise probe.Refused("window_blind", f"the read reaches stories observed from {first}, unread until {until}")


def export(at: str, out_path: pathlib.Path, now: dt.datetime) -> int:
    if probe.micros(at) > probe.micros(now.isoformat()):
        raise probe.Refused("invalid_argument", f"--at {at} is after now")
    refuse_blind(0, probe.micros(at), now)
    # Stored instants carry microseconds; text order is time order only between equal shapes.
    at = probe.stamp(probe.micros(at))
    target, binary = needed(SSH_VAR), needed(BINARY_VAR)
    work = pathlib.Path(needed(WORK_VAR))
    sources = {"week1": Store(needed(WEEK1_VAR)), "production": Store(needed(MODELGATE_VAR), target)}
    news, filings = Store(needed(NEWS_VAR), target), Store(needed(FILINGS_VAR), target)
    work.mkdir(parents=True, exist_ok=True)

    stories, options, seen = [], None, set()
    for name in SETS:
        found, read = stories_of(sources[name], name, at)
        if options not in (None, read):
            raise probe.Refused("input_schema_mismatch", "the two stores disagree on the question document")
        options = read
        stories += [story for story in found if story["story_id"] not in seen]
        seen.update(story["story_id"] for story in found)
    copies, refused = rosters_of(news, at, work)
    root = copy_filings(filings, work)
    version, uncut = binary_version(binary, root)
    records, bound = filing_records(root, at, version)
    shown = work / "filings-show.ndjson"
    status = show(binary, root, at, version, bound, shown)

    meta = {
        "type": "meta",
        "schema": probe.EXPORT_SCHEMA,
        "at": at,
        "exported_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "sets": list(SETS),
        "options": options,
        "question_version": QUESTION_VERSION,
        "extract_version": version,
    }
    with open(out_path, "w", encoding="utf-8") as out:
        out.write(json.dumps(meta) + "\n")
        out.writelines(json.dumps(line) + "\n" for line in [*copies, *stories])
        counted = write_filings(out, records, shown, at)
        lines = {"roster": len(copies), "story": len(stories), "filing": len(records)}
        facts = {**counted, "through_seq": bound, "show_exit": status, "roster_copies_refused": refused, "uncut_under_version": uncut}
        out.write(json.dumps({"type": "summary", "lines": lines, "filings": facts}) + "\n")
    digest = hashlib.sha256(out_path.read_bytes()).hexdigest()
    pathlib.Path(f"{out_path}.sha256").write_text(f"{digest}  {out_path.name}\n", encoding="utf-8")
    report = {"schema": probe.EXPORT_SCHEMA, "at": at, "out": str(out_path), "sha256": digest, "lines": lines, "filings": facts}
    sys.stdout.write(json.dumps(report, sort_keys=True) + "\n")
    return probe.EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
