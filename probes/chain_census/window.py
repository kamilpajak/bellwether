"""The input of `trial_a.py`: every story of one closed window, read from a modelgate store.

A story is a `labels` row of the question version, repeat 0, outcome `ok`, observed in [from, to).
Each line carries the story's vault `seq`, its request digest, its text (the sent `state`) and the
two answers E1 reads, nothing else of the response. The store is read as `export.py` reads it:
`sqlite3 -readonly` and `tar` to stdout, here or over ssh. Story text stays in the local output file.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import pathlib
import sys

import export
import probe
import trial_a

STORE_VAR = "WINDOW_MODELGATE"
SSH_VAR = "WINDOW_SSH"
WINDOW_SQL = """
SELECT l.story_id, l.observed_at, l.seq, r.state_truncated, r.request_sha256, a.response_sha256
FROM labels l JOIN requests r USING (idempotency_key)
JOIN attempt_events o ON o.idempotency_key = l.idempotency_key AND o.event = 'opened'
JOIN attempt_events a ON a.attempt_id = o.attempt_id AND a.event = 'answered'
JOIN attempt_events f ON f.attempt_id = o.attempt_id AND f.event = 'finalised'
WHERE r.question_version = '{version}' AND r.repeat_index = 0 AND f.outcome = 'ok'
  AND l.observed_at >= '{lower}' AND l.observed_at < '{upper}'
ORDER BY l.seq
"""


def day_bounds(start: int, end: int) -> tuple[str, str]:
    """Text bounds on whole UTC days that hold [start, end) and no day after the one `end` falls in;
    `end` at midnight reaches no part of its own day."""
    first = dt.datetime.fromtimestamp(start // 1_000_000, dt.timezone.utc).date()
    last = dt.datetime.fromtimestamp((end - 1) // 1_000_000, dt.timezone.utc).date()
    return first.isoformat(), (last + dt.timedelta(days=1)).isoformat()


def stories_in(store: export.Store, start: int, end: int) -> tuple[list[dict], dict]:
    docs = store.sql("gate.sqlite", export.QUESTIONS_SQL.format(version=export.QUESTION_VERSION))
    if len(docs) != 1:
        raise probe.Refused("input_missing", f"the store holds no question document {export.QUESTION_VERSION[:8]}")
    blob = f"blobs/{docs[0]['file_sha256']}"
    questions = {q["id"]: q for q in json.loads(store.files([blob])[blob])["questions"]}
    options = {key: [o["id"] for o in questions[key]["options"]] for key in trial_a.E1_READS}
    lower, upper = day_bounds(start, end)
    rows = store.sql("gate.sqlite", WINDOW_SQL.format(version=export.QUESTION_VERSION, lower=lower, upper=upper))
    rows = [row for row in rows if start <= probe.micros(row["observed_at"]) < end]
    if len({row["story_id"] for row in rows}) != len(rows):
        raise probe.Refused("input_unparseable", "a story holds more than one answered label")
    responses = store.files(sorted({f"blobs/{row['response_sha256']}" for row in rows}))
    requests = store.files(sorted({f"blobs/{row['request_sha256']}" for row in rows}))
    stories = []
    for row in rows:
        answers = json.loads(responses[f"blobs/{row['response_sha256']}"]).get("answers") or {}
        stories.append(
            {
                "type": "story",
                "story_id": row["story_id"],
                "seq": row["seq"],
                "observed_at": row["observed_at"],
                "request": row["request_sha256"],
                "state_truncated": bool(row["state_truncated"]),
                "answers": {key: (answers.get(key) or {}).get("probabilities") for key in trial_a.E1_READS},
                "text": json.loads(requests[f"blobs/{row['request_sha256']}"])["state"],
            }
        )
    return stories, options


def write_window(start_text: str, end_text: str, out_path: pathlib.Path, now: dt.datetime) -> dict:
    start, end = probe.micros(start_text), probe.micros(end_text)
    if end <= start:
        raise probe.Refused("invalid_argument", f"--to {end_text} is not after --from {start_text}")
    if end > probe.micros(now.isoformat()):
        raise probe.Refused("window_open", f"--to {end_text} is after now: the window is not closed")
    export.refuse_blind(start, end, now)
    root = os.environ.get(STORE_VAR, "").strip()
    if not root:
        raise probe.Refused("input_missing", f"environment variable {STORE_VAR} is not set")
    store = export.Store(root, os.environ.get(SSH_VAR, "").strip() or None)
    stories, options = stories_in(store, start, end)
    if not stories:
        raise probe.Refused("input_missing", "the window holds no story")
    meta = {
        "type": "meta",
        "schema": trial_a.WINDOW_SCHEMA,
        "from": probe.stamp(start),
        "to": probe.stamp(end),
        "exported_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "options": options,
        "question_version": export.QUESTION_VERSION,
    }
    with open(out_path, "w", encoding="utf-8") as out:
        out.write(json.dumps(meta) + "\n")
        out.writelines(json.dumps(story) + "\n" for story in stories)
        out.write(json.dumps({"type": "summary", "lines": {"story": len(stories)}}) + "\n")
    digest = hashlib.sha256(out_path.read_bytes()).hexdigest()
    pathlib.Path(f"{out_path}.sha256").write_text(f"{digest}  {out_path.name}\n", encoding="utf-8")
    return {"schema": trial_a.WINDOW_SCHEMA, "from": meta["from"], "to": meta["to"], "stories": len(stories), "sha256": digest}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="window.py", description=__doc__.splitlines()[0])
    parser.add_argument("--from", dest="start", required=True, help="first instant of the window, like 2026-12-08T00:00:00Z")
    parser.add_argument("--to", dest="end", required=True, help="the instant after the window, never after now")
    parser.add_argument("--out", required=True, help="the local NDJSON file to write")
    args = parser.parse_args(argv)
    try:
        report = write_window(args.start, args.end, pathlib.Path(args.out), dt.datetime.now(dt.timezone.utc))
    except probe.Refused as why:
        retryable = why.status == export.EXIT_TRANSIENT
        error = {"code": why.code, "message": str(why), "retryable": retryable, "details": {}, "suggestions": []}
        sys.stderr.write(json.dumps({"error": error}) + "\n")
        return why.status
    sys.stdout.write(json.dumps(report, sort_keys=True) + "\n")
    return probe.EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
