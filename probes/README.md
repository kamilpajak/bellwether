# probes

A probe is a measurement script kept so its number can be re-derived. It is not a service and not
production code: it answers one question whose answer we do not know in advance, writes a result
file, and is expected to run rarely.

**The boundary that matters is not internal versus external, it is whether the answer is known in
advance.** A test checks our code against our expectations and has its answer up front. A probe
measures something we do not control — a vendor's volume, our own archive's composition, the
standard error of a statistic — and could return anything.

**A probe is kept only if it will be run again** (rule 3 of `../CONTRIBUTING.md`). The table below
is the list, and the count: six scripts and six packages, each with a second run ahead of it.
Roughly as many measurements from the same work were
deliberately not kept: their numbers are in `../docs/design/` with the construction that produced
them, which is what a reader needs. A script that answered its question once is a receipt.

| file | the question it answers | when it runs again |
|---|---|---|
| `parity_baseline.py` | does an independent reading of the archive rules agree with the Rust one, day by day? | at every migration stage. It writes a baseline over the real lake and nothing reads it; the comparison is `newsvault_parity.py` |
| `newsvault_parity.py` | do the two readings agree field by field, on the shapes the lake holds none of? | whenever either reader's rules change. **This is the archive-reading parity gate** (memo §5.1): its committed `expected.json` is read by `services/newsvault/tests/parity.rs`, so `cargo test` compares the Rust reader against a second implementation without running Python |
| `panel_recount.py` | how many company-sessions does the panel treat, under which rule version? | on every rule change, which is requirement R18 |
| `panel_power.py` | what is the measured power of the registered procedure on this panel? | on every panel rebuild |
| `matcher_audit.py` | what is the entity precision of the counterparty matcher, and what does the text cap cost? | on every change to the matching rules |
| `news_gap.py` | how stale may the newest item be before that is an incident? | against `open-web-feed` (architecture §11), because the thresholds it produced are provisional |
| `vendor_probe/` | four questions about a news vendor (Rust `main.rs`, a standalone crate with its own HTTP client, so no CI step compiles it); **run 2026-11-14**. The one-time 12-month history decision, its three dated amendments and their numbers are in `vendor_probe/PREREGISTRATION.md`: NewsAPI.ai is closed (509.85 USD after its one narrowing, above 300), Webz.io registers no lag until a one-month order is measured. Those amended numbers came from one-off scripts, not from `main.rs`, whose Q4 still uses the first construction | once more at least 7 days later for the stability half, on the Webz.io one-month order, and whenever a vendor's plan changes |
| `observation_lag/` | how many seconds after a filing's acceptance does EDGAR's daily index carry it, which is the `MeasuredLag` a `vendor_archive` window is refused without (R11); **run 2026-11-13, 27 requests of a registered 30: 94,922 s, band 24 h - 7 d**; the same two days again on 2026-11-25, 27 requests: 94,922 s again, and neither index file's write instant, size or row count had moved in those 12 days; **the annual forms on the same two days, run 2026-11-25, 26 requests: 86,741 s over 23 lags, band 24 h - 7 d**, which is the lag the filings context is refused without (architecture §12.3) | on any change to the daily-index construction; on another index day or quarter, which the three runs do not cover; for the annual forms on a February or March index day, which two November days do not cover |
| `newsvault_parity/` | the corpus `newsvault_parity.py` runs over, one partition per shape the archive lacks, plus that probe's pre-registration and its committed output | rebuilt with `--write-corpus` when a shape is added |
| `section_cut/` | how many of the business-section cuts in the working pool fail each structural check, per form and method (architecture §12.4, option C)? Its registration, and `filingvault sections check`, whose output is `filing-contract/cut-trust.json`; **not run yet**, the store holds no filing before step 17's first night. Second question: where does each cut start and end, per form family and method? `export/` (Rust, a standalone crate linking the tree's `filing-contract`, so no CI step compiles it) writes each cut and its blocks to a local directory; `boundary.py` classifies them offline and scores a seeded sample read by eye; registered in architecture §12.4 ("Where a cut starts and ends"), no file of its own; **run 2026-12-05 over 5,396 documents, 3,707 cuts of version 2: 3,666 starts at the heading and 3,363 ends at the next item by the rule; 102 readings, weighted disagreement 0.0043 and 0.0718; searches after the count name at least 9 wrong ends inside the 3,363**; **run again 2026-12-07 after the fill, 9,038 documents, 7,022 cuts: 6,946 starts at the heading, 6,451 ends at the next item; 107 readings, weighted disagreement 0.0050 and 0.0655**; `test_boundary.py`, 91 tests, `python3 -B -m unittest discover -s probes/section_cut`, run by no gate | at every `extract_version` |
| `per_host_replay/` | of the `deferred` rows a run wrote on a host that was not slowed, how many would one thread have asked in that run had it not slept another host's wait, and how often does a timeout in flight still defer a free host (architecture §10, "Per-host queues")? `export.py` reads the store and the collector's journal over ssh, read-only, into one local file (`REPLAY_SSH`, `REPLAY_STORE`; a named abort without them); `probe.py` replays that file offline under three loops, and its `blocking` loop is the validation against the real rows; **run 2026-12-04 over 66 runs: 65 exact; 144 rows on hosts not slowed, 23 left under the loop of PR #134**; registered in architecture §11.5 (S7-D11), no file of its own; `test_replay.py`, 22 tests, `python3 -m unittest discover -s probes/per_host_replay`, run by no gate | after the deploy of the wait that does not block the other hosts, over the 14 days its trigger counts (§11.5) |
| `chain_census/` | trial 0 of a question chain that is not approved (architecture §3.5, "Trial 0 of a question chain"; descriptive, no pass condition): how many stories pass each of two gate readings a day, for how many a company is established by ticker, exchange and name together, how many of those companies have a business section visible at the story's cutoff on each of four rungs, what the register holds at one instant, and what a BM25 search of the story text returns with no model? `export.py` reads three stores read-only (`CENSUS_SSH`, `CENSUS_MODELGATE`, `CENSUS_NEWS`, `CENSUS_FILINGS`, `CENSUS_WEEK1`, `CENSUS_FILINGVAULT`, `CENSUS_WORK`; a named abort without one) into one local file that is never committed; `probe.py` reads that file offline and prints aggregate counts only; **run 2026-12-05 at 14:30Z, preliminary, the filings fill not finished: of 301 gate-passing `issuer_own` stories in production's first five days a company is established for 42, a section is in the store for 23 of those and was held at the story's cutoff for 9**; **run again 2026-12-07: exit 2, `two_extract_versions`, since the deploy of cut version 2 left both versions' rows in the store; counts 3 to 5 not produced**; since the owner's decision of 2026-12-07 it reads the `sections` rows of the `extract_version` the `filingvault` of the checked-out tree names and aborts `extract_version_absent` when that version has none (architecture §3.5); **run under it 2026-12-07 at A = 18:00Z over a re-read of the modelgate and news stores and the kept filings copy, exit 0, controls not void: of 346 gate-passing `issuer_own` `production` stories a company is established for 44, a section is visible at the story's cutoff for 40 and was held for 11; the BM25 search puts the story's own section first for 23 of 40 on the `visible` rung**; no file of its own for the registration; `test_census.py`, 43 tests, `python3 -B -m unittest discover -s probes/chain_census`, run by no gate | on any change of the gate text, the tag rule or the cut's `extract_version` |

- Inputs from the environment and a named abort when one is absent (requirement R6 applied to the measurement scripts), six scripts by their code: `news_gap.py`, `panel_power.py`, `parity_baseline.py`, `observation_lag/probe.py`, `per_host_replay/export.py`, `chain_census/export.py`.
- Run 2026-12-04 with an empty environment under macOS's `/usr/bin/python3`: `per_host_replay/export.py` exits 2 with `input_missing`, and `chain_census/export.py` the same on 2026-12-05; `news_gap.py` and `panel_power.py` exit on `import numpy` and `parity_baseline.py` on `import pandas`, before their input check.

`matcher_audit.py` and `panel_recount.py` do **not** — both
die on `import ahocorasick` before any input check, and there is no dependency list in the tree to
install from, so neither can be re-run today. Rule 3 keeps a script so its number can be
re-derived, which makes that a defect and not a detail.

Two rules, both of which exist because of the predecessor's history:

**A probe's decision rule is written before it runs.** The memo's doctrine is to pre-register before
testing, and that applies to a vendor evaluation as much as to a study: a threshold chosen after
seeing the number is not a threshold. Each probe therefore ships a `PREREGISTRATION.md` stating
what each possible answer will mean, committed before any key exists.

**A probe is not a vendor client.** It talks to a vendor URL directly, which production code here
may not do — every vendor call in a service goes through that vendor's one canonical client. If a
vendor is adopted, its calls move behind such a client and the probe stays as the record of why.
