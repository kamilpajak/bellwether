"""Replays real `open_web_wires` runs under three send loops, offline.

Answers one question: of the requests a run deferred on a host that was not slowed, how many
would one thread have asked in the same run had it not slept another host's wait
(docs/design/architecture.md section 10, "Per-host queues")? Input is the local file
`export.py` writes; nothing here opens a socket.

Three loops over the same lanes, each host's requests in the order the real run sent them,
then the rows it deferred:

- `blocking`: the loop deployed until the wait of section 10 ships. Strict round-robin, the
  thread sleeps the wait of the lane whose turn it is. It is the validation: it must give back
  each real run's requests and deferrals per host, and `validation` says where it does not.
- `nonblocking`: `news_provider::collect::Turns::turn`. A turn serves the first lane whose
  slot is open and sleeps, for the earliest slot, only when none is.
- `sender_per_host`: every lane on its own clock, the bound for a sender thread per host.

`blocking` replays each run alone. The other two are chained: a document answered in an
earlier run than the real one leaves the later runs' lanes.

Modelled, not measured, and stated in the output under `model.assumed`: an answer's duration
and status are the real ones whenever the request is asked; a deferred row's are its later
answer's; the send gate, robots, the follow-up cap, the per-IP pace and the store's write
lock are not simulated; the order inside a lane is the real one.

Stdlib only. Registered in docs/design/architecture.md section 11.5 (S7-D11).
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import email.utils
import hashlib
import json
import pathlib
import sys
import urllib.parse

SCHEMA = "per_host_replay/1"
EXPORT_SCHEMA = "per_host_replay.export/1"
MODES = ("blocking", "nonblocking", "sender_per_host")
CHAINED = MODES[1:]
# open-web-feed's `INTERVAL`, `per_host` for every host (section 8 row R19).
INTERVAL_S = 7.0
# `news_provider::wire::HOLD_CEILING`.
HOLD_CEILING_S = 24 * 3600.0
TOO_MANY_REQUESTS = 429
SERVER_ERRORS = range(500, 600)
RUN_DEADLINE = "run_deadline"
HOST_HELD = "host_held"
SENT = "sent"
RETRY_AFTER = "retry-after"
DAY_S = 86400.0
TIMEOUT_RULES = ("run", "always", "never")
EXPORTED_AT = "exported_at"
EXIT_USAGE = 2
EXIT_NOT_FOUND = 4
ASSUMED = (
    "an answer's duration and status are the real ones whenever the request is asked",
    "a deferred row's duration and status are those of the attempt that later answered it",
    "the order inside a host's lane is the order the real run sent, then the order it deferred",
    "a request costs the real gap from its row's opening to its send, and from its answer to its row's close",
    "not simulated: the send gate, robots, the follow-up cap, a per-IP pace, the store's write lock",
    "sender_per_host: no thread waits for another, so the one store writer costs nothing",
    "a stopped lane defers a url once: a request and the retry the real run deferred behind it are one row",
)


def content_digest(export: dict) -> str:
    """The export's sha256 without `exported_at`, so two reads of one window compare equal."""
    kept = {key: value for key, value in export.items() if key != EXPORTED_AT}
    return hashlib.sha256(json.dumps(kept, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def refuse(code: str, message: str, status: int) -> None:
    error = {"code": code, "message": message, "retryable": False}
    sys.stderr.write(json.dumps({"error": error}) + "\n")
    raise SystemExit(status)


def epoch(text: str | None) -> float | None:
    if not text:
        return None
    return dt.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def stamp(at: float) -> str:
    return dt.datetime.fromtimestamp(at, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def host_of(url: str) -> str:
    return (urllib.parse.urlsplit(url).hostname or "").lower()


def asks_to_slow_down(status: int | None) -> bool:
    return status == TOO_MANY_REQUESTS or status in SERVER_ERRORS


def hold_seconds(headers: str | None, received: float) -> float | None:
    """A usable `Retry-After` as seconds from `received`, capped as `Wire::heed` caps it."""
    if not headers:
        return None
    value = next((v for k, v in json.loads(headers) if k.lower() == RETRY_AFTER), None)
    if value is None:
        return None
    if value.strip().isdigit():
        return min(float(value), HOLD_CEILING_S)
    try:
        until = email.utils.parsedate_to_datetime(value).timestamp()
    except (TypeError, ValueError):
        return None
    return min(max(until - received, 0.0), HOLD_CEILING_S)


@dataclasses.dataclass
class Req:
    """One request of a lane: what asking it costs and what its answer does to its host."""

    url: str
    lane: str
    host: str
    pre: float
    dur: float
    post: float
    slow_down: bool = False
    timeout: bool = False
    hold: float | None = None
    # `sent`, or the reason the real run deferred it under.
    real: str = SENT
    # When the real collector had its answer: this attempt's, or the later one's.
    real_received: float | None = None


@dataclasses.dataclass
class Run:
    run_id: str
    at: float
    start: float
    deadline: float
    lanes: list[tuple[str, list[Req]]]
    # Whether a timeout doubled its host in this run (deployed 2026-12-03, v0.14.0).
    timeout_doubles: bool
    doublings: dict[str, int]


@dataclasses.dataclass
class Asked:
    req: Req
    requested: float
    received: float


@dataclasses.dataclass
class Outcome:
    asked: list[Asked] = dataclasses.field(default_factory=list)
    deferred: list[tuple[Req, str]] = dataclasses.field(default_factory=list)
    slept: float = 0.0
    # Per lane, section 11.5's `waited_s`: from the first look that found its slot closed.
    waited: dict[str, float] = dataclasses.field(default_factory=dict)

    def busy(self) -> dict[str, float]:
        """Per lane, `busy_s`: its wait plus the time its requests were in flight."""
        busy = dict(self.waited)
        for asked in self.asked:
            busy[asked.req.lane] = busy.get(asked.req.lane, 0.0) + asked.req.dur
        return busy


class Hosts:
    """What paces a host: its last grant, its doublings in this run, its hold."""

    def __init__(self, deadline: float, timeout_doubles: bool, holds: dict[str, float]):
        self.deadline = deadline
        self.timeout_doubles = timeout_doubles
        self.holds = holds
        self.granted: dict[str, float] = {}
        self.doublings: dict[str, int] = {}

    def go_at(self, host: str, now: float) -> float:
        """`Pace::read_reserve_write`: the later of now, the last grant plus the doubled
        interval, and the hold."""
        interval = INTERVAL_S * 2 ** self.doublings.get(host, 0)
        last = self.granted.get(host)
        slot = now if last is None else max(now, last + interval)
        return max(slot, self.holds.get(host, now))

    def late(self, host: str, now: float) -> str | None:
        """The reason a slot past the deadline defers its lane under, `None` when it is not."""
        if self.go_at(host, now) <= self.deadline:
            return None
        last = self.granted.get(host)
        ordinary = now if last is None else max(now, last + INTERVAL_S)
        return HOST_HELD if ordinary <= self.deadline else RUN_DEADLINE

    def ask(self, req: Req, granted: float, out: Outcome) -> float:
        """`req` sent in the slot granted at `granted`; the clock when its row is closed."""
        self.granted[req.host] = granted
        requested = granted + req.pre
        received = requested + req.dur
        out.asked.append(Asked(req, requested, received))
        if req.hold is not None:
            self.holds[req.host] = max(self.holds.get(req.host, received), received + req.hold)
        elif req.slow_down or (req.timeout and self.timeout_doubles):
            self.doublings[req.host] = self.doublings.get(req.host, 0) + 1
        return received + req.post


def stop(lane: list[Req], reason: str, out: Outcome) -> None:
    """One row per url: a request and the retry the real run deferred are one document."""
    rows: dict[str, Req] = {}
    for req in lane:
        rows.setdefault(req.url, req)
    out.deferred.extend((req, reason) for req in rows.values())
    lane.clear()


def blocking(run: Run, lanes: list[list[Req]], hosts: Hosts) -> Outcome:
    """Strict round-robin: the lane whose turn it is is served, its wait slept first."""
    out, now, turn = Outcome(), run.start, 0
    while any(lanes):
        at = next(i % len(lanes) for i in range(turn, turn + len(lanes)) if lanes[i % len(lanes)])
        turn, lane = at + 1, lanes[at]
        reason = hosts.late(lane[0].host, now)
        if reason:
            stop(lane, reason, out)
            continue
        granted = hosts.go_at(lane[0].host, now)
        out.slept += granted - now
        now = hosts.ask(lane.pop(0), granted, out)
    return out


def nonblocking(run: Run, lanes: list[list[Req]], hosts: Hosts) -> Outcome:
    """`Turns::turn`: the first open slot in turn order, else a sleep to the earliest."""
    out, now, turn = Outcome(), run.start, 0
    waiting: dict[int, float] = {}
    while any(lanes):
        served, earliest = None, None
        for at in (i % len(lanes) for i in range(turn, turn + len(lanes))):
            lane = lanes[at]
            if not lane:
                continue
            reason = hosts.late(lane[0].host, now)
            go_at = hosts.go_at(lane[0].host, now)
            if reason or go_at <= now:
                served = (at, reason, now)
                break
            waiting.setdefault(at, now)
            if earliest is None or go_at < earliest[1]:
                earliest = (at, go_at)
        if served is None:
            # The blocking `reserve` for the earliest lane: it claims the slot, then sleeps.
            at, granted = earliest
            out.slept += granted - now
            served = (at, None, granted)
        at, reason, granted = served
        turn, lane = at + 1, lanes[at]
        since = waiting.pop(at, granted)
        host = lane[0].lane
        out.waited[host] = out.waited.get(host, 0.0) + (granted - since)
        if reason:
            stop(lane, reason, out)
            continue
        now = hosts.ask(lane.pop(0), granted, out)
    return out


def sender_per_host(run: Run, lanes: list[list[Req]], hosts: Hosts) -> Outcome:
    """Each lane alone on the run's clock: a request waits only for its own host."""
    out = Outcome()
    for lane in lanes:
        now = run.start
        while lane:
            reason = hosts.late(lane[0].host, now)
            if reason:
                stop(lane, reason, out)
                break
            granted = hosts.go_at(lane[0].host, now)
            now = hosts.ask(lane.pop(0), granted, out)
    return out


LOOPS = {"blocking": blocking, "nonblocking": nonblocking, "sender_per_host": sender_per_host}


def simulate(mode: str, run: Run, lanes: list[tuple[str, list[Req]]], rule: str, holds: dict[str, float]) -> Outcome:
    doubles = {"run": run.timeout_doubles, "always": True, "never": False}[rule]
    hosts = Hosts(run.deadline, doubles, holds)
    return LOOPS[mode](run, [list(lane) for _, lane in lanes], hosts)


def runs_of(export: dict) -> list[Run]:
    """The export as runs, oldest first: each host's attempts in the order opened, then its
    deferred rows in the order the envelope lists them."""
    rows = {row["attempt_id"]: row for row in export["attempts"]}
    closers: dict[tuple[str, str], dict] = {}
    for row in export["deferred"]:
        closers.setdefault((row["run_id"], row["url"]), row)
    runs = []
    for envelope in sorted(export["envelopes"], key=lambda e: e["at"]):
        lanes: dict[str, list[Req]] = {}
        statuses = timeouts = 0
        opened = []
        for listed in envelope["attempts"]:
            row = rows[listed["attempt_id"]]
            requested, received = epoch(row["requested_at"]), epoch(row["received_at"])
            if requested is None or received is None:
                continue
            asked = (listed.get("followed_from") or {}).get("url") or listed["url"]
            status = row["transport_status"]
            req = Req(
                url=asked,
                lane=host_of(asked),
                host=host_of(listed["url"]),
                pre=requested - epoch(row["opened_at"]),
                dur=received - requested,
                post=max((epoch(row["closed_at"]) or received) - received, 0.0),
                slow_down=asks_to_slow_down(status),
                timeout=status is None,
                real_received=received,
            )
            req.hold = hold_seconds(row.get("headers"), received) if req.slow_down else None
            statuses += req.slow_down and req.hold is None
            timeouts += req.timeout
            opened.append(epoch(row["opened_at"]))
            lanes.setdefault(req.lane, []).append(req)
        for listed in envelope["deferred"]:
            row = closers.get((envelope["run_id"], listed["url"]), {})
            requested, received = (
                epoch(row.get("closer_requested_at")),
                epoch(row.get("closer_received_at")),
            )
            answered = requested is not None and received is not None
            status = row.get("closer_status")
            lanes.setdefault(listed["host"], []).append(
                Req(
                    url=listed["url"],
                    lane=listed["host"],
                    host=listed["host"],
                    pre=requested - epoch(row["closer_opened_at"]) if answered else 0.0,
                    dur=received - requested if answered else 0.0,
                    post=max(epoch(row["closer_closed_at"]) - received, 0.0) if answered else 0.0,
                    slow_down=asks_to_slow_down(status),
                    timeout=answered and status is None,
                    real=listed["reason"],
                    real_received=received if answered else None,
                )
            )
        doublings = {h["host"]: h["doublings"] for h in envelope["busy"]["hosts"] if h.get("host")}
        at = epoch(envelope["at"])
        runs.append(
            Run(
                run_id=envelope["run_id"],
                at=at,
                start=min(opened) if opened else at,
                deadline=epoch(envelope["deadline"]),
                lanes=list(lanes.items()),
                timeout_doubles=sum(doublings.values()) > statuses,
                doublings=doublings,
            )
        )
    return runs


def chained(mode: str, runs: list[Run], rule: str) -> list[Outcome]:
    """Every run in order. A document the loop answered in an earlier run than the real
    collector leaves the later runs' lanes; one it deferred where the real run asked it is
    carried to the back of its lane in the next run."""
    ahead: set[str] = set()
    behind: dict[str, Req] = {}
    holds: dict[str, float] = {}
    outcomes = []
    for run in runs:
        lanes = [(host, [req for req in lane if req.url not in ahead]) for host, lane in run.lanes]
        ahead -= {req.url for _, lane in run.lanes for req in lane if req.real == SENT}
        for req in list(behind.values()):
            lane = next((lane for host, lane in lanes if host == req.lane), None)
            if lane is None:
                lanes.append((req.lane, [req]))
            else:
                lane.append(req)
        out = simulate(mode, run, lanes, rule, holds)
        for asked in out.asked:
            behind.pop(asked.req.url, None)
            if asked.req.real != SENT:
                ahead.add(asked.req.url)
        for req, _ in out.deferred:
            if req.real == SENT:
                behind.setdefault(req.url, req)
        outcomes.append(out)
    return outcomes


def counted(pairs) -> dict:
    counts: dict = {}
    for key in pairs:
        counts[key] = counts.get(key, 0) + 1
    return counts


def by_host(out: Outcome) -> dict[str, dict]:
    hosts: dict[str, dict] = {}
    for asked in out.asked:
        hosts.setdefault(asked.req.lane, {"requests": 0, "deferred": {}})["requests"] += 1
    for req, reason in out.deferred:
        deferred = hosts.setdefault(req.lane, {"requests": 0, "deferred": {}})["deferred"]
        deferred[reason] = deferred.get(reason, 0) + 1
    return hosts


def real_by_host(run: Run) -> dict[str, dict]:
    return {
        host: {
            "requests": sum(req.real == SENT for req in lane),
            "deferred": counted(req.real for req in lane if req.real != SENT),
        }
        for host, lane in run.lanes
    }


def in_flight(reqs) -> dict:
    """The timeouts among `reqs` and the seconds the thread spent inside them."""
    timed_out = [req for req in reqs if req.timeout]
    return {"count": len(timed_out), "seconds": round(sum(req.dur for req in timed_out), 1)}


def is_slowed(lane: list[Req], doublings: int) -> bool:
    return doublings > 0 or any(req.real == SENT and (req.slow_down or req.timeout) for req in lane)


def report(export: dict, digest: str, rule: str) -> dict:
    runs = runs_of(export)
    alone = [simulate("blocking", run, run.lanes, rule, {}) for run in runs]
    replayed = {mode: chained(mode, runs, rule) for mode in CHAINED}
    # A document's real answer, and its first answer under each chained loop.
    real_answer: dict[str, float] = {}
    first_run: dict[str, int] = {}
    for at, run in enumerate(runs):
        for _, lane in run.lanes:
            for req in lane:
                if req.real != SENT:
                    first_run.setdefault(req.url, at)
                    if req.real_received is not None:
                        real_answer[req.url] = req.real_received
    answered: dict[str, dict[str, tuple[int, float]]] = {mode: {} for mode in CHAINED}
    for mode in CHAINED:
        for at, out in enumerate(replayed[mode]):
            for asked in out.asked:
                first = first_run.get(asked.req.url)
                # Not the attempt whose retry the real run deferred: that one it did ask.
                if first is not None and (asked.req.real != SENT or at > first):
                    answered[mode].setdefault(asked.req.url, (at, asked.received))

    rows, off = [], []
    for at, run in enumerate(runs):
        real = real_by_host(run)
        sims = {
            "blocking": by_host(alone[at]),
            **{mode: by_host(replayed[mode][at]) for mode in CHAINED},
        }
        timeouts = [req for _, lane in run.lanes for req in lane if req.real == SENT and req.timeout]
        outs = {"blocking": alone[at], **{mode: replayed[mode][at] for mode in CHAINED}}
        slowed = {host for host, lane in run.lanes if is_slowed(lane, run.doublings.get(host, 0))}
        hosts = []
        for host, lane in run.lanes:
            empty = {"requests": 0, "deferred": {}}
            deferred_here = {req.url for req in lane if req.real != SENT}
            entry = {
                "host": host,
                "slowed": host in slowed,
                "doublings": run.doublings.get(host, 0),
                "requests": {
                    "real": real[host]["requests"],
                    **{m: sims[m].get(host, empty)["requests"] for m in MODES},
                },
                "deferred": {
                    "real": real[host]["deferred"],
                    **{m: sims[m].get(host, empty)["deferred"] for m in MODES},
                },
                "deferred_documents_real": len(deferred_here),
                "answered_in_run": {},
                "minutes_removed": {},
                "timeouts": {
                    "real": in_flight(req for req in lane if req.real == SENT),
                    **{m: in_flight(a.req for a in outs[m].asked if a.req.lane == host) for m in MODES},
                },
            }
            for mode in CHAINED:
                here = [url for url in deferred_here if answered[mode].get(url, (None,))[0] == at]
                entry["answered_in_run"][mode] = len(here)
                # Booked on the run that answers the document, against its real answer.
                entry["minutes_removed"][mode] = round(
                    sum(real_answer[url] - answered[mode][url][1] for url in here if url in real_answer) / 60.0,
                    1,
                )
            hosts.append(entry)
            if (
                entry["requests"]["real"] != entry["requests"]["blocking"]
                or entry["deferred"]["real"] != entry["deferred"]["blocking"]
            ):
                off.append(
                    {
                        "run_id": run.run_id,
                        "host": host,
                        "requests": {
                            "real": entry["requests"]["real"],
                            "blocking": entry["requests"]["blocking"],
                        },
                        "deferred": {
                            "real": entry["deferred"]["real"],
                            "blocking": entry["deferred"]["blocking"],
                        },
                    }
                )
        unslowed_last = [asked.received for asked in replayed["nonblocking"][at].asked if asked.req.lane not in slowed]
        triggers = {
            mode: sorted(
                entry["host"]
                for entry in hosts
                if entry["doublings"] == 0
                and entry["deferred"][mode].get(RUN_DEADLINE, 0) > 0
                and any(req.lane != entry["host"] for req in timeouts)
            )
            for mode in ("real", "nonblocking")
        }
        real_end = max(
            (req.real_received for _, lane in run.lanes for req in lane if req.real == SENT),
            default=run.start,
        )
        sim_end = max((asked.received for asked in alone[at].asked), default=run.start)
        rows.append(
            {
                "run_id": run.run_id,
                "at": stamp(run.at),
                "deadline_s": round(run.deadline - run.at, 1),
                "timeout_doubles": run.timeout_doubles if rule == "run" else rule == "always",
                "slowed_hosts": sorted(slowed),
                "timeouts": {
                    "real": in_flight(timeouts),
                    **{m: in_flight(a.req for a in outs[m].asked) for m in MODES},
                },
                "slept_s": {
                    "blocking": round(alone[at].slept, 1),
                    "nonblocking": round(replayed["nonblocking"][at].slept, 1),
                },
                "busy_s": {host: round(sec, 1) for host, sec in sorted(replayed["nonblocking"][at].busy().items())},
                "unslowed_margin_s": round(run.deadline - max(unslowed_last), 1) if unslowed_last else None,
                "blocking_end_error_s": round(sim_end - real_end, 1),
                "trigger_hosts": triggers,
                "hosts": hosts,
            }
        )
    return {
        "schema": SCHEMA,
        "export": {
            "sha256": digest,
            "content_sha256": content_digest(export),
            "from": export["from"],
            "to": export["to"],
            "exported_at": export.get(EXPORTED_AT),
            "runs": len(runs),
            "attempts": len(export["attempts"]),
            "deferred": len(export["deferred"]),
        },
        "model": {
            "interval_s": INTERVAL_S,
            "timeout_rule": rule,
            "assumed": list(ASSUMED),
        },
        "validation": validation(rows, off),
        "totals": totals(rows, runs, first_run, real_answer, answered),
        "runs": rows,
    }


def validation(rows: list[dict], off: list[dict]) -> dict:
    wrong = {entry["run_id"] for entry in off}
    deferring = {row["run_id"] for row in rows if any(e["deferred"]["real"] for e in row["hosts"])}
    errors = sorted(abs(row["blocking_end_error_s"]) for row in rows)
    return {
        "construction": "blocking, each run alone, against the real requests and deferred rows per host and reason",
        "runs": len(rows),
        "runs_exact": len(rows) - len(wrong),
        "runs_with_a_deferred_row": len(deferring),
        "runs_with_a_deferred_row_exact": len(deferring - wrong),
        "end_error_s": {
            "construction": "per run, the last answer's received_at in the replay less the real one, absolute",
            "median": errors[len(errors) // 2],
            "max": errors[-1],
        },
        "requests_off": sum(abs(e["requests"]["real"] - e["requests"]["blocking"]) for e in off),
        "off": off,
    }


def totals(rows: list[dict], runs: list[Run], first_run: dict, real_answer: dict, answered: dict) -> dict:
    """Over the runs with a slowed host, the hosts that were not slowed: the question's rows."""
    slowed_runs = [row for row in rows if row["slowed_hosts"]]
    index = {row["run_id"]: at for at, row in enumerate(rows)}
    scope: dict[str, str] = {}
    scoped_rows: dict[str, int] = {}
    left = {mode: {} for mode in CHAINED}
    for row in slowed_runs:
        run = runs[index[row["run_id"]]]
        for host, lane in run.lanes:
            if host in row["slowed_hosts"]:
                continue
            for req in lane:
                if req.real != SENT:
                    scope.setdefault(req.url, host)
                    scoped_rows[host] = scoped_rows.get(host, 0) + 1
        for entry in row["hosts"]:
            if entry["slowed"]:
                continue
            for mode in CHAINED:
                rest = sum(entry["deferred"][mode].values())
                if rest:
                    left[mode][row["run_id"]] = left[mode].get(row["run_id"], 0) + rest
    result = {
        "runs": len(rows),
        "runs_with_a_slowed_host": [row["run_id"] for row in slowed_runs],
        "timeouts": {
            mode: {
                "count": sum(row["timeouts"][mode]["count"] for row in rows),
                "seconds": round(sum(row["timeouts"][mode]["seconds"] for row in rows), 1),
                "runs": sum(1 for row in rows if row["timeouts"][mode]["count"]),
            }
            for mode in ("real", *MODES)
        },
        "deferred_real": {
            "rows": sum(sum(e["deferred"]["real"].values()) for row in rows for e in row["hosts"]),
            "by_reason": counted_sum(rows, "real"),
        },
        "unslowed_hosts_in_slowed_runs": {
            "construction": "deferred rows of a host with no doubling and no slow-down answer or timeout of its own, in a run where another host has one",
            "rows": sum(scoped_rows.values()),
            "rows_by_host": scoped_rows,
            "documents": len(scope),
            "documents_by_host": counted(scope.values()),
            "documents_deferred_more_than_once": sum(
                1
                for url in scope
                if sum(req.url == url and req.real != SENT for run in runs for _, lane in run.lanes for req in lane) > 1
            ),
        },
        "unslowed_hosts_in_unslowed_runs": {
            row["run_id"]: {e["host"]: e["deferred"]["real"] for e in row["hosts"] if e["deferred"]["real"]}
            for row in rows
            if not row["slowed_hosts"] and any(e["deferred"]["real"] for e in row["hosts"])
        },
        "trigger_runs": {
            mode: [row["run_id"] for row in rows if row["trigger_hosts"][mode]] for mode in ("real", "nonblocking")
        },
    }
    for mode in CHAINED:
        earlier = {url: answered[mode][url] for url in scope if url in answered[mode] and url in real_answer}
        minutes = [(real_answer[url] - received) / 60.0 for url, (_, received) in earlier.items()]
        result[mode] = {
            "rows_deferred": sum(left[mode].values()),
            "documents_answered": len(earlier),
            "documents_answered_in_their_first_run": sum(1 for url, (at, _) in earlier.items() if at == first_run[url]),
            "documents_answered_a_run_or_more_late": sum(1 for url, (at, _) in earlier.items() if at > first_run[url]),
            "documents_not_answered_in_the_window": len(scope) - len(earlier),
            "minutes_removed": round(sum(minutes), 1),
            "minutes_construction": "per document, its real answer's received_at less its first answer's in the replay, summed",
            "rows_still_deferred_by_run": left[mode],
        }
    margins = [row["unslowed_margin_s"] for row in slowed_runs if row["unslowed_margin_s"] is not None]
    result["nonblocking"]["unslowed_margin_s"] = {
        "construction": "per slowed run, the deadline less the last answer of the hosts not slowed",
        "by_run": {row["run_id"]: row["unslowed_margin_s"] for row in slowed_runs},
        "min": min(margins) if margins else None,
        "max": max(margins) if margins else None,
    }
    days: dict[tuple[str, str], float] = {}
    for at, row in enumerate(rows):
        for host, busy in row["busy_s"].items():
            days[(row["at"][:10], host)] = days.get((row["at"][:10], host), 0.0) + busy
    result["nonblocking"]["busy_share_of_a_day"] = {
        "construction": "per UTC day and host, waited_s as section 11.5 defines it plus the requests' time in flight, summed over the day's runs in the export, over 86,400 s",
        "by_day": {
            f"{day} {host}": round(sec / DAY_S, 4) for (day, host), sec in sorted(days.items()) if sec / DAY_S >= 0.01
        },
    }
    return result


def counted_sum(rows: list[dict], mode: str) -> dict:
    counts: dict = {}
    for row in rows:
        for entry in row["hosts"]:
            for reason, n in entry["deferred"][mode].items():
                counts[reason] = counts.get(reason, 0) + n
    return counts


def human(result: dict) -> str:
    """Every run with a deferred row or a timeout, one line per host, then the totals."""
    lines = [
        (
            f"per_host_replay  export {result['export']['content_sha256'][:12]}  {result['export']['from']} to {result['export']['to']}"
            f"  runs {result['export']['runs']}  attempts {result['export']['attempts']}  deferred {result['export']['deferred']}"
        ),
        "",
        (
            f"{'run / host':<34}{'slowed':>7}{'req real':>9}{'block':>6}{'nonbl':>6}{'send':>6}"
            f"{'def real':>9}{'block':>6}{'nonbl':>6}{'send':>6}{'in-run':>7}{'min':>8}{'t/o':>4}{'t/o s':>7}"
        ),
    ]
    for row in result["runs"]:
        if not row["timeouts"]["real"]["count"] and not any(sum(e["deferred"]["real"].values()) for e in row["hosts"]):
            continue
        lines.append(
            f"{row['run_id']}  timeouts in flight {row['timeouts']['real']['count']} ({row['timeouts']['real']['seconds']} s), "
            f"nonblocking {row['timeouts']['nonblocking']['count']} ({row['timeouts']['nonblocking']['seconds']} s)"
        )
        for e in row["hosts"]:
            deferred = {mode: sum(e["deferred"][mode].values()) for mode in ("real", *MODES)}
            lines.append(
                f"  {e['host']:<32}{'yes' if e['slowed'] else '-':>7}{e['requests']['real']:>9}{e['requests']['blocking']:>6}"
                f"{e['requests']['nonblocking']:>6}{e['requests']['sender_per_host']:>6}{deferred['real']:>9}{deferred['blocking']:>6}"
                f"{deferred['nonblocking']:>6}{deferred['sender_per_host']:>6}{e['answered_in_run']['nonblocking']:>7}"
                f"{e['minutes_removed']['nonblocking']:>8}{e['timeouts']['real']['count']:>4}{e['timeouts']['real']['seconds']:>7}"
            )
    v, t = result["validation"], result["totals"]
    scope = t["unslowed_hosts_in_slowed_runs"]
    lines += [
        "",
        (
            f"validation       {v['runs_exact']} of {v['runs']} runs exact, {v['runs_with_a_deferred_row_exact']} of "
            f"{v['runs_with_a_deferred_row']} with a deferred row, {v['requests_off']} requests off, "
            f"end within {v['end_error_s']['max']} s"
        ),
        (
            f"timeouts         {t['timeouts']['real']['count']} in {t['timeouts']['real']['runs']} runs, {t['timeouts']['real']['seconds']} s; "
            f"nonblocking {t['timeouts']['nonblocking']['count']}, {t['timeouts']['nonblocking']['seconds']} s"
        ),
        f"unslowed hosts   {scope['rows']} deferred rows, {scope['documents']} documents, in {len(t['runs_with_a_slowed_host'])} slowed runs",
    ]
    for mode in CHAINED:
        m = t[mode]
        lines.append(
            f"{mode:<17}{m['rows_deferred']} rows deferred, "
            f"{m['documents_answered_in_their_first_run']} documents in their first run, "
            f"{m['documents_answered_a_run_or_more_late']} later, {m['minutes_removed']} min removed"
        )
    lines.append(
        f"trigger runs     real {len(t['trigger_runs']['real'])}, nonblocking {len(t['trigger_runs']['nonblocking'])}"
    )
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--export", required=True, type=pathlib.Path, help="the file export.py wrote")
    parser.add_argument("--format", choices=("json", "human"), default="json")
    parser.add_argument(
        "--timeout-rule",
        choices=TIMEOUT_RULES,
        default="run",
        help="whether a timeout doubles its host: as each run's envelope shows, always, or never",
    )
    args = parser.parse_args()
    try:
        raw = args.export.read_bytes()
    except OSError as why:
        refuse("export_missing", f"{args.export}: {why}", EXIT_NOT_FOUND)
        raise
    export = json.loads(raw)
    if export.get("schema") != EXPORT_SCHEMA:
        refuse("export_schema", f"expected {EXPORT_SCHEMA}, read {export.get('schema')!r}", EXIT_USAGE)
    if not export.get("envelopes"):
        refuse("export_empty", "the export holds no run envelope", EXIT_USAGE)
    result = report(export, hashlib.sha256(raw).hexdigest(), args.timeout_rule)
    sys.stdout.write(human(result) if args.format == "human" else json.dumps(result, indent=1) + "\n")


if __name__ == "__main__":
    main()
