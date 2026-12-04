"""The input of `probe.py`: one local JSON file read from the collector's host, read-only.

Three reads over ssh, each a command with no redirection, so nothing is written remotely:
`sqlite3 -readonly -json` twice (attempt rows with their payload url; deferred rows with
their closing attempt) and `journalctl -o cat` once (the run envelopes `newsvault collect`
prints). The output file and its sha256 are written here, on the machine that runs this;
`content_sha256` leaves `exported_at` out and is the digest two exports of one window share.

Stdlib only. The ssh target and the store's remote path come from the environment and are
never committed; an absent one aborts with a named code (requirement R6).
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import pathlib
import shlex
import subprocess
import sys

import probe

SCHEMA = "per_host_replay.export/1"
SSH_VAR = "REPLAY_SSH"
STORE_VAR = "REPLAY_STORE"
UNIT_VAR = "REPLAY_UNIT"
DEFAULT_UNIT = "newsvault-collect"
SOURCE = "open_web_wires"
# A run opens attempts for up to one period after its start, and prints its envelope at its end.
MARGIN = dt.timedelta(hours=1)
STAMP = "%Y-%m-%dT%H:%M:%SZ"
JOURNAL_STAMP = "%Y-%m-%d %H:%M:%S UTC"
EXIT_USAGE = 2
EXIT_TRANSIENT = 7
SSH_TIMEOUT_S = 300

ATTEMPTS_SQL = """
SELECT a.attempt_id, a.run_id, a.opened_at, a.requested_at, a.received_at, a.closed_at,
       a.transport_status, a.outcome, a.verdict, a.story_id, a.listed_by,
       p.url, p.phase, p.headers
FROM attempts a LEFT JOIN payloads p USING (attempt_id)
WHERE a.source = '{source}' AND a.opened_at >= '{since}' AND a.opened_at < '{until}'
ORDER BY a.opened_at
"""

DEFERRED_SQL = """
SELECT d.deferred_id, d.run_id, d.host, d.url, d.phase, d.story_id, d.reason, d.deferred_at,
       c.closed_as, c.closed_at, c.run_id AS closed_run_id, c.attempt_id AS closed_by,
       a.opened_at AS closer_opened_at, a.requested_at AS closer_requested_at, a.received_at AS closer_received_at,
       a.closed_at AS closer_closed_at, a.transport_status AS closer_status,
       a.outcome AS closer_outcome
FROM deferred d
LEFT JOIN deferred_closed c USING (deferred_id)
LEFT JOIN attempts a ON a.attempt_id = c.attempt_id
WHERE d.source = '{source}' AND d.deferred_at >= '{since}' AND d.deferred_at < '{until}'
ORDER BY d.deferred_id
"""

# What `probe.py` reads of an envelope; the rest (titles, cross-check rows) stays remote.
ENVELOPE_KEYS = ("schema", "run_id", "source", "at", "deadline", "slot", "busy", "exit")
ATTEMPT_KEYS = (
    "attempt_id",
    "url",
    "phase",
    "outcome",
    "transport_status",
    "not_sent",
    "followed_from",
)
DEFERRED_KEYS = ("host", "url", "phase", "reason", "go_at", "story_id")


def refuse(code: str, message: str, status: int) -> None:
    error = {"code": code, "message": message, "retryable": status == EXIT_TRANSIENT}
    sys.stderr.write(json.dumps({"error": error}) + "\n")
    raise SystemExit(status)


def needed(var: str) -> str:
    value = os.environ.get(var, "").strip()
    if not value:
        refuse("input_missing", f"environment variable {var} is not set", EXIT_USAGE)
    return value


def instant(text: str) -> dt.datetime:
    try:
        return dt.datetime.strptime(text, STAMP).replace(tzinfo=dt.timezone.utc)
    except ValueError:
        refuse("bad_instant", f"{text!r} is not like 2026-12-02T15:00:00Z", EXIT_USAGE)
        raise


def remote(target: str, argv: list[str]) -> str:
    """`argv` run on `target`; its stdout comes back here and nothing is redirected there."""
    command = ["ssh", "-o", "BatchMode=yes", target, " ".join(shlex.quote(part) for part in argv)]
    try:
        done = subprocess.run(command, capture_output=True, text=True, timeout=SSH_TIMEOUT_S, check=False)
    except (OSError, subprocess.TimeoutExpired) as why:
        refuse("remote_unreachable", f"{argv[0]}: {why}", EXIT_TRANSIENT)
        raise
    if done.returncode != 0:
        refuse(
            "remote_failed",
            f"{argv[0]} exited {done.returncode}: {done.stderr.strip()[:300]}",
            EXIT_TRANSIENT,
        )
    return done.stdout


def rows(target: str, store: str, sql: str) -> list[dict]:
    out = remote(target, ["sqlite3", "-readonly", "-json", store, " ".join(sql.split())])
    return json.loads(out) if out.strip() else []


def envelopes_of(journal: str) -> list[dict]:
    """Every top-level JSON object of the journal text: `newsvault collect` prints one per run,
    indented, so it opens with a bare `{` line and closes with a bare `}` line. A line at
    column 0 between the two is systemd's own: its "Finished" line landed inside 11 of the 67
    envelopes read 2026-12-04."""
    found, block = [], None
    for line in journal.splitlines():
        if block is None:
            if line == "{":
                block = [line]
            continue
        if line.startswith(" ") or line == "}":
            block.append(line)
        if line == "}":
            found.append(json.loads("\n".join(block)))
            block = None
    return found


def trimmed(envelope: dict) -> dict:
    kept = {key: envelope.get(key) for key in ENVELOPE_KEYS}
    kept["attempts"] = [{key: row.get(key) for key in ATTEMPT_KEYS} for row in envelope.get("attempts") or []]
    kept["deferred"] = [{key: row.get(key) for key in DEFERRED_KEYS} for row in envelope.get("deferred") or []]
    return kept


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--from", dest="since", required=True, help="first run start, e.g. 2026-12-02T15:00:00Z")
    parser.add_argument("--to", dest="until", required=True, help="exclusive bound on a run's start")
    parser.add_argument(
        "--out",
        required=True,
        type=pathlib.Path,
        help="local file to write; <out>.sha256 beside it",
    )
    args = parser.parse_args()
    since, until = instant(args.since), instant(args.until)
    if until <= since:
        refuse("empty_range", "--to is not after --from", EXIT_USAGE)
    target, store = needed(SSH_VAR), needed(STORE_VAR)
    unit = os.environ.get(UNIT_VAR, "").strip() or DEFAULT_UNIT
    bounds = {
        "source": SOURCE,
        "since": since.strftime(STAMP),
        # Deferred rows are read to the same bound: a run's rows are written before its end.
        "until": (until + MARGIN).strftime(STAMP),
    }
    attempts = rows(target, store, ATTEMPTS_SQL.format(**bounds))
    deferred = rows(target, store, DEFERRED_SQL.format(**bounds))
    journal = remote(
        target,
        [
            "journalctl",
            "--user",
            "-u",
            unit,
            "--utc",
            "-o",
            "cat",
            "--no-pager",
            "--since",
            since.strftime(JOURNAL_STAMP),
            "--until",
            (until + MARGIN).strftime(JOURNAL_STAMP),
        ],
    )
    kept = [
        trimmed(envelope)
        for envelope in envelopes_of(journal)
        if envelope.get("source") == SOURCE and bounds["since"] <= str(envelope.get("at")) < until.strftime(STAMP)
    ]
    runs = {envelope["run_id"] for envelope in kept}
    export = {
        "schema": SCHEMA,
        "source": SOURCE,
        "from": bounds["since"],
        "to": until.strftime(STAMP),
        probe.EXPORTED_AT: dt.datetime.now(dt.timezone.utc).strftime(STAMP),
        "envelopes": kept,
        "attempts": [row for row in attempts if row["run_id"] in runs],
        "deferred": [row for row in deferred if row["run_id"] in runs],
    }
    text = json.dumps(export, sort_keys=True, separators=(",", ":")) + "\n"
    args.out.write_text(text)
    digest = hashlib.sha256(text.encode()).hexdigest()
    pathlib.Path(f"{args.out}.sha256").write_text(f"{digest}  {args.out.name}\n")
    summary = {
        "schema": SCHEMA,
        "out": str(args.out),
        "sha256": digest,
        "content_sha256": probe.content_digest(export),
        "runs": len(kept),
        "attempts": len(export["attempts"]),
        "deferred": len(export["deferred"]),
    }
    sys.stdout.write(json.dumps(summary) + "\n")


if __name__ == "__main__":
    main()
