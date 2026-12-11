"""The company-index reading and the run constants of the section dated 2026-12-10, offline.

`python3 -B -m unittest discover -s probes/observation_lag`. No gate runs this file: `cargo test`
compiles no Python (probes/README.md). No test sends a request to a vendor: every vendor here
is a fake, and the redirect test answers itself on loopback.
"""

from __future__ import annotations

import argparse
import contextlib
import datetime as dt
import http.server
import io
import json
import os
import pathlib
import tempfile
import threading
import unittest
from typing import ClassVar
from unittest import mock

import probe

# The fixture sec-edgar's a_company_row_reads_its_form_from_the_form_type_column reads.
FIXTURE = (
    pathlib.Path(__file__).resolve().parents[2]
    / "providers/sec-edgar/tests/fixtures/company.20261207.idx"
)
# That Rust test's expected rows, in its order.
RUST_READ = [
    ("SCHEDULE 13G/A", "1770787", "20261207"),
    ("SCHEDULE 13G/A", "1770787", "20261207"),
    ("497K", "1969674", "20261207"),
    ("DEF 14A", "1757715", "20261207"),
    ("NT 10-Q", "1091326", "20261207"),
    ("10-K/A", "1871181", "20261207"),
    ("10-K", "1002590", "20261207"),
    ("10-K", "1999261", "20261207"),
    ("SEC STAFF LETTE", "2095898", "20261204"),
    ("SEC STAFF LETTE", "2149773", "20261204"),
]
HEADING = "Company Name                                                  Form Type   CIK"
FORM_AT = 62
CONTACT = "Example Research desk@example.test"
DAYS = ["2026-12-07", "2026-12-08", "2026-12-09"]


def company_line(name: str, form: str, cik: str, filed: str, accession: str) -> str:
    path = f"edgar/data/{cik}/{accession}.txt"
    return f"{name:<{FORM_AT}}{form:<17}{cik:<12}{filed:<12}{path}"


def company_body(day: str, lines: list[str]) -> str:
    head = [
        "Description:           Daily Index of EDGAR Dissemination Feed by Company Name",
        f"Last Data Received:    {day}",
        " ",
        HEADING,
        "      Date Filed  File Name",
        "-" * 141,
    ]
    return "\n".join(head + lines) + "\n"


class FakeVendor:
    """Serves a dict of url -> (status, headers, body); records each url and the contact."""

    made: ClassVar[list[FakeVendor]] = []
    pages: ClassVar[dict[str, tuple[int, dict, bytes]]] = {}

    def __init__(self, contact: str, budget: int, interval_s: float = 0.5) -> None:
        self.contact, self.budget, self.interval_s = contact, budget, interval_s
        self.spent = 0
        self.asked: list[str] = []
        FakeVendor.made.append(self)

    def get(self, url: str, cap: int, byte_range: str | None = None) -> tuple[int, dict, bytes]:
        if self.spent + 1 > self.budget:
            raise probe.Aborted("budget_exhausted", url)
        self.spent += 1
        self.asked.append(url)
        return FakeVendor.pages.get(url, (404, {}, b""))


def document(accepted: str) -> bytes:
    return f"<SEC-DOCUMENT>x\n<SEC-HEADER>x\n<ACCEPTANCE-DATETIME>{accepted}\n".encode()


def serve(accepted_by_day: dict[str, list[str]]) -> dict[str, tuple[int, dict, bytes]]:
    """Each day's index holds one 10-K row per acceptance, a `NT 10-K` row and a 497K row; each
    file was written at 22:07:13 New York on its day, stated by both header and listing."""
    pages, items = {}, []
    for day, accepted in accepted_by_day.items():
        date = dt.date.fromisoformat(day)
        stamp = f"{date:%Y%m%d}"
        lines = [
            company_line("EXAMPLE FUND", "497K", "1000001", stamp, f"0000000001-26-{stamp[4:]}")
        ]
        lines.append(
            company_line("EXAMPLE LATE CO", "NT 10-K", "1000002", stamp, "0000000002-26-000001")
        )
        for i, instant in enumerate(accepted):
            cik = f"20000{i:02d}"
            accession = f"00000000{i:02d}-26-{stamp[2:]}"
            lines.append(company_line(f"EXAMPLE CO {i}", "10-K", cik, stamp, accession))
            pages[f"{probe.ARCHIVES}/edgar/data/{cik}/{accession}.txt"] = (
                probe.PARTIAL,
                {},
                document(instant),
            )
        written = dt.datetime.combine(date, dt.time(22, 7, 13), tzinfo=probe.ZoneInfo(probe.ZONE))
        header = {
            probe.LAST_MODIFIED: f"{written.astimezone(dt.timezone.utc):%a, %d %b %Y %H:%M:%S} GMT"
        }
        pages[probe.index_url(date, "company")] = (
            probe.OK,
            header,
            company_body(day, lines).encode(),
        )
        items.append(
            {"name": f"company.{stamp}.idx", "last-modified": f"{written:%m/%d/%Y %I:%M:%S %p}"}
        )
    listing = json.dumps({"directory": {"item": items}}).encode()
    pages[probe.listing_url(dt.date.fromisoformat(DAYS[0]))] = (probe.OK, {}, listing)
    return pages


def args(
    days: list[str] = DAYS, forms: str = "annual", budget: int | None = None
) -> argparse.Namespace:
    return argparse.Namespace(days=days, forms=forms, budget=budget, index="company")


class CompanyRows(unittest.TestCase):
    def test_the_fixture_reads_as_sec_edgar_reads_it(self) -> None:
        rows, unread = probe.company_rows(FIXTURE.read_text())
        self.assertEqual(
            ([(r["form"], r["cik"], r["filed"]) for r in rows], unread), (RUST_READ, [])
        )

    def test_a_form_index_heading_is_no_company_index(self) -> None:
        body = FIXTURE.read_text().replace(
            HEADING, "Form Type   Company Name                                                  CIK"
        )
        with self.assertRaises(probe.Aborted) as refused:
            probe.company_rows(body)
        self.assertEqual(refused.exception.code, "index_unreadable")

    def test_a_line_off_the_form_column_does_not_read(self) -> None:
        tail = (
            "10-K             1002590     20261207    edgar/data/1002590/0000000000-26-000001.txt"
        )
        lines = [
            "A" * FORM_AT + tail,
            f"{'EXAMPLE CO':<{FORM_AT}} {tail}",
            f" {'EXAMPLE CO':<{FORM_AT - 1}}{tail}",
            f"{'EXAMPLE CO':<{FORM_AT}}{tail.removeprefix('10-K').lstrip()}",
        ]
        self.assertEqual(
            [probe.company_row(line, FORM_AT) for line in lines],
            [
                None,
                None,
                {
                    "form": "10-K",
                    "cik": "1002590",
                    "filed": "20261207",
                    "path": "edgar/data/1002590/0000000000-26-000001.txt",
                },
                None,
            ],
        )

    def test_a_column_offset_is_in_bytes_as_rust_slices(self) -> None:
        # A 2-byte character in the name moves the form column one character left.
        line = company_line("EXAMPLÉ CO", "10-K", "1000003", "20261207", "0000000003-26-000001")
        self.assertIsNone(probe.company_row(line, FORM_AT))
        self.assertEqual(
            probe.company_row(line[: FORM_AT - 1] + line[FORM_AT:], FORM_AT)["form"], "10-K"
        )

    def test_words_split_where_rust_splits_them(self) -> None:
        # U+001F is whitespace to str.split and not to char::is_whitespace: the form is not 10-K.
        line = company_line("EXAMPLE CO", "10-K\x1f", "1000004", "20261207", "0000000004-26-000001")
        self.assertEqual(probe.company_row(line, FORM_AT)["form"], "10-K\x1f")

    def test_lines_split_as_rust_lines_does(self) -> None:
        self.assertEqual(probe.rust_lines("a\r\nb\x0bc\n\n"), ["a", "b\x0bc", ""])


class CollectDay(unittest.TestCase):
    def test_the_company_index_is_asked_and_only_its_whole_annual_forms_sampled(self) -> None:
        day = dt.date(2026, 12, 7)
        FakeVendor.pages = {
            probe.index_url(day, "company"): (probe.OK, {}, FIXTURE.read_bytes()),
        }
        vendor = FakeVendor(CONTACT, 24)
        read = probe.collect_day(vendor, day, {}, {}, probe.zone(), "annual", "company")
        self.assertEqual(
            (vendor.asked[0].rsplit("/", 1)[1], read["rows_of_form"], read["rows_by_form"]["10-K"]),
            ("company.20261207.idx", 3, 2),
        )
        self.assertEqual(
            [url.rsplit("/", 2)[1] for url in vendor.asked[1:]], ["1871181", "1002590", "1999261"]
        )

    def test_an_unread_line_holding_a_listed_form_is_counted(self) -> None:
        day = dt.date(2026, 12, 7)
        body = FIXTURE.read_text() + "A" * (FORM_AT + 1) + " 10-K 1 20261207 edgar/data/1/x.txt\n"
        FakeVendor.pages = {probe.index_url(day, "company"): (probe.OK, {}, body.encode())}
        read = probe.collect_day(
            FakeVendor(CONTACT, 24), day, {}, {}, probe.zone(), "annual", "company"
        )
        self.assertEqual((read["lines_unread"], read["lines_unread_naming_form"]), (1, 1))


class Run(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        FakeVendor.made = []
        for patch in (
            mock.patch.object(probe, "Vendor", FakeVendor),
            mock.patch.object(probe, "OUT", pathlib.Path(self.dir.name) / probe.OUT.name),
            mock.patch.dict(os.environ, {"BELLWETHER_FEED_CONTACT": CONTACT}, clear=True),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def run_quietly(self, given: argparse.Namespace) -> int:
        with contextlib.redirect_stdout(io.StringIO()):
            return probe.run(given)

    def result(self) -> dict:
        (path,) = pathlib.Path(self.dir.name).glob("observation_lag_results.annual.company.*.json")
        return json.loads(path.read_text())

    def test_a_run_under_the_entry_stands(self) -> None:
        FakeVendor.pages = serve({day: [f"{day.replace('-', '')}060000"] for day in DAYS})
        self.assertEqual(self.run_quietly(args()), 0)
        verdict = self.result()["verdict"]
        # 22:07:13 after the day's start: the floor, above every 16:07:13 lag.
        self.assertEqual(
            (
                verdict["registered"]["seconds"],
                verdict["scalar_set_by"],
                verdict["against_standing_entry"],
            ),
            (79_633, "index_day_floor", "entry_stands"),
        )

    def test_each_write_instant_is_cross_read_and_the_probe_id_is_the_registered_one(self) -> None:
        FakeVendor.pages = serve({day: [f"{day.replace('-', '')}060000"] for day in DAYS})
        self.run_quietly(args())
        read = self.result()
        stamp = f"{dt.datetime.now(dt.timezone.utc):%Y%m%d}"
        self.assertEqual(
            (
                [day["write_instant_used"] for day in read["days"]],
                read["verdict"]["registered"]["probe_id"],
            ),
            (["both, 0 s apart"] * len(DAYS), f"edgar_index_write_annual-{stamp}"),
        )

    def against_entry_with_one_more_acceptance(self, accepted_on_12_08: str) -> tuple[int, str]:
        accepted = {day: [f"{day.replace('-', '')}060000"] for day in DAYS}
        accepted[DAYS[1]].append(accepted_on_12_08)
        FakeVendor.pages = serve(accepted)
        self.assertEqual(self.run_quietly(args()), 0)
        verdict = self.result()["verdict"]
        return verdict["registered"]["seconds"], verdict["against_standing_entry"]

    def test_a_run_above_the_entry_replaces_it(self) -> None:
        self.assertEqual(
            self.against_entry_with_one_more_acceptance("20261207200000"),
            (94_033, "replaces_entry_with_owner_yes"),
        )

    def test_a_run_at_the_entry_leaves_it_standing(self) -> None:
        self.assertEqual(
            self.against_entry_with_one_more_acceptance("20261207220132"),
            (86_741, "entry_stands"),
        )

    def test_the_run_reads_the_feed_contact_paces_one_second_and_spends_the_registered_count(
        self,
    ) -> None:
        FakeVendor.pages = serve({day: [f"{day.replace('-', '')}060000"] for day in DAYS})
        self.run_quietly(args())
        (vendor,) = FakeVendor.made
        self.assertEqual(
            (vendor.contact, vendor.interval_s, vendor.budget, vendor.spent), (CONTACT, 1.0, 24, 7)
        )
        self.assertNotIn(CONTACT, json.dumps(self.result()))

    def test_sec_contact_alone_is_no_contact_for_this_run(self) -> None:
        with (
            mock.patch.dict(os.environ, {"SEC_CONTACT": CONTACT}, clear=True),
            self.assertRaises(probe.Aborted) as refused,
        ):
            self.run_quietly(args())
        self.assertEqual((refused.exception.code, FakeVendor.made), ("contact_absent", []))

    def test_what_the_registration_fixed_cannot_be_chosen(self) -> None:
        refusals = []
        for given in (
            args(budget=25),
            args(days=DAYS[:2]),
            args(days=[*DAYS, "2026-12-10"]),
            args(days=[DAYS[0], *DAYS]),
            args(forms="8-K"),
        ):
            with self.assertRaises(probe.Aborted) as refused:
                self.run_quietly(given)
            refusals.append(refused.exception.code)
        self.assertEqual(
            refusals,
            [
                "budget_above_registration",
                "days_not_registered",
                "days_not_registered",
                "days_not_registered",
                "family_not_registered",
            ],
        )


class Answer(io.BytesIO):
    status, headers = probe.OK, {}


class Pace(unittest.TestCase):
    def test_the_next_request_waits_from_the_end_of_the_answer(self) -> None:
        clock = [100.0]
        slept: list[float] = []

        def answered(request, timeout):
            clock[0] += 5.0
            return Answer(b"x")

        with (
            mock.patch.object(probe.time, "monotonic", lambda: clock[0]),
            mock.patch.object(probe.time, "sleep", slept.append),
            mock.patch.object(probe.OPENER, "open", answered),
        ):
            vendor = probe.Vendor(CONTACT, 2, 1.0)
            vendor.get("https://example.test/a", 10)
            vendor.get("https://example.test/b", 10)
        self.assertEqual(slept, [1.0])

    def test_the_request_head_is_the_contact_and_no_compression(self) -> None:
        heads = []

        def answered(request, timeout):
            heads.append(dict(request.header_items()))
            return Answer(b"x")

        with mock.patch.object(probe.OPENER, "open", answered):
            probe.Vendor(CONTACT, 1, 1.0).get("https://example.test/a", 10, "bytes=0-9")
        self.assertEqual(
            heads,
            [{"User-agent": CONTACT, "Accept-encoding": "identity", "Range": "bytes=0-9"}],
        )

    def test_a_redirect_is_the_answer_and_its_target_is_not_asked(self) -> None:
        asked: list[str] = []

        class Redirecting(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                asked.append(self.path)
                self.send_response(301 if self.path == "/a" else probe.OK)
                self.send_header("Location", "/b")
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *_: object) -> None:
                return

        server = http.server.HTTPServer(("127.0.0.1", 0), Redirecting)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        vendor = probe.Vendor(CONTACT, 1, 1.0)
        status, _, _ = vendor.get(f"http://127.0.0.1:{server.server_port}/a", 10)
        self.assertEqual((status, asked, vendor.spent), (301, ["/a"], 1))


if __name__ == "__main__":
    unittest.main()
