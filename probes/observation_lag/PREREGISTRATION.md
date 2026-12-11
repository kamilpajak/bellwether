# Pre-registration: EDGAR observation-lag probe

**Status:** REGISTERED 2026-11-13, before this probe has made a single request and therefore before
any number exists. Nothing below may be edited after the first run; a later disagreement with it
goes in a new section headed with its date.

**What this freeze is, and what it is not.** The text above the dated sections was written before
the probe made a request, and the amendments and the run were appended as new dated sections
rather than edited into it. That is a claim about how it was written, not a fact git can check:
the file's FIRST commit is after the run, so there is no earlier object to compare it against. A
later probe in this tree should be committed before its first request, which costs one commit and
turns the same discipline into evidence.

**Why this document exists.** The project's doctrine is to pre-register before measuring, and this
is a measurement whose answer decides whether a backfill may happen. The predecessor has a measured
case of the failure this prevents: six salience thresholds declared in advance all landed inside one
standard error, which only looked like an honest search because the thresholds came first. Here the
bands come first.

**What is blocked without it, measured 2026-11-13 against live EDGAR and recorded in
`docs/design/architecture.md` §10 D5.** A `vendor_archive` window is refused before its first
request unless a `MeasuredLag` with a probe id, a non-zero probe count and a non-zero lag stands
behind it (§8 row R11, enforced by `news_provider::provider::probed_lag` and asked by
`edgar-press`'s `plan`). Every window earlier than the run's own UTC date takes that arm. On the
other side, the vendor's quarter listing named `form.20261110.idx` and `form.20261112.idx` and
nothing for 2026-11-11 or 2026-11-13, so a same-day run plans zero requests with
`reason: window_not_published`. The two together leave one collecting path: a hand-passed `--at`
inside a published window. This probe is what ends that.

## What is being measured

**One sentence, in the units `pit::MeasuredLag` stores:** the number of whole seconds between a
filing's acceptance instant and the instant the vendor states it last wrote the daily index file
that names that filing.

### The construction

- **Which days.** 2026-11-10 and 2026-11-12. They are the two days the live quarter listing named
  on 2026-11-13, so they are the only two that a run dated after them reaches at all, and both sit
  on the `vendor_archive` side of `edgar-press`'s `Provenance` boundary — the exact arm that is
  being refused. Two days, not three, is a budget decision and its cost is in "What this probe
  cannot settle".
- **Which filings.** Form `8-K` rows only, because `providers/edgar-press/rules/edgar-press.rules.json`
  names `"form_types": ["8-K"]` (read 2026-11-13) and nothing else is stored, so nothing else would
  be dated by the registered lag. `8-K/A` is not included for the same reason: the rules do not name
  it. The roster is deliberately **not** applied — a universe filter would make our own CIK list
  part of a measurement about the vendor's publication, the same reason a market-capitalisation
  condition never goes into a model prompt.
- **How many, and which ones.** 12 per day, chosen before any acceptance instant is read: the day's
  `8-K` rows in the index file's own order, taking row `floor(i × n / 12)` for `i = 0 … 11`, where
  `n` is that day's `8-K` row count. Evenly spaced rather than the first 12, because the file is
  ordered by form type and then company name and the first 12 would be one end of the alphabet.
  For scale: the 2026-11-10 index held 5,429 filing rows of all forms, measured by download
  2026-11-12 (the number is in `edgar-press`'s `BODY_LIMIT` comment with that construction).
- **The two instants that are subtracted.**
  1. **Publication:** `<ACCEPTANCE-DATETIME>` from the filing's own `SEC-HEADER`, parsed
     `%Y%m%d%H%M%S` in `America/New_York` and converted to UTC. This is the same field, format and
     zone `edgar-press` stores as `ValidTime`, so the probe subtracts from the instant production
     will date the item by and not from a second reading of it.
  2. **Observation:** the instant the vendor states it last wrote `form.<day>.idx` — the
     `Last-Modified` response header on that file, cross-read against the `last-modified` field of
     the same entry in the quarter `index.json` when that field is served.
- **Why those two and not "when we read it".** A lag computed from our own fetch time measures our
  schedule, not the vendor's publication. Both instants above are the vendor's own statements and
  neither moves when the probe runs at a different hour.
- **One stated assumption inside the second instant.** `Last-Modified` is an HTTP date and carries
  its own zone. The quarter listing's `last-modified` field does not, and nothing in this tree
  records which zone it is in — the committed `quarter_index.json` fixture has no such field at all,
  so the probe reads it as `America/New_York`, the zone EDGAR files in. If the two instants come
  back about 5 hours apart (4 in summer), that is this assumption being wrong and not a vendor fact:
  the field is UTC, the fix is one constant in `probe.py`, and the run is repeated. Any other
  disagreement is the vendor's.
- **Sign and unit.** `observation − publication`, whole seconds, `i64`, which is what
  `MeasuredLag.seconds` holds. A positive lag means we could first have known the filing that many
  seconds after it was accepted.

### A third instant that exists and is not used

The daily index's own header line `Last Data Received: November 10, 2026` carries a **date and no
hour**. `pit::datedness` forbids folding a date into a midnight instant, so it cannot be subtracted
from an instant and it is read for one thing only: the probe prints it beside each day so a reader
can see whether the file claims the day it is named after.

### What the four `MeasuredLag` fields will hold

| field | value this probe produces |
|---|---|
| `probe_id` | `edgar_index_write-<UTC date of the run, %Y%m%d>`, e.g. `edgar_index_write-20261114`. It names the construction and the run, which is what makes a second run distinguishable from the first. |
| `probes` | the number of sampled filings for which **both** instants parsed. Not the number requested: a filing whose header the fetched prefix did not contain is reported as unusable and is not a probe. |
| `leaks` | the number of those filings whose own measured lag is **greater** than the registered scalar `seconds`. A single scalar dates every backfilled item, so a filing that appeared later than the scalar claims is a filing we would assert we saw before we could have. That is the leak this field counts, and it is the same question the Perplexity retrieval probe asked when the half-question admitted non-visible documents in 60.2% of 69 probes. |
| `seconds` | the registered scalar, chosen by the bands below and by nothing else. |

## The request budget

**27 requests to `www.sec.gov` for the registered run**, and **no run under this registration may
exceed 30**: 1 quarter `index.json`, 2 daily `form.<day>.idx`, and 12 filing documents on each of
the 2 days. The script counts every request, refuses the one that would cross `--budget` (default
30) with the code `budget_exhausted`, and prints the count it spent.

Two things keep each request small: a filing document is fetched with `Range: bytes=0-8191` and the
read is capped at 16 KiB whether or not the vendor honours the range, because
`<ACCEPTANCE-DATETIME>` is on the third line of the header; the two index files are read whole, at
about 600 KB each by the construction above.

**Pace: at most one request every 0.5 s**, 2 per second. SEC's stated fair-access ceiling is 10
requests a second per IP (the predecessor's vendor-quota table, read 2026-11-13; nothing in this
tree has measured it), the bucket is per IP and not per caller, and this host also carries the
predecessor's production EDGAR path and the Rust collector's own limiter. The probe therefore takes
a fifth of a ceiling it shares and does not pace to it.

## What each outcome will mean, decided now

The scalar is read off the **p90** of the per-filing lags and not off the median, because the
consequence of a scalar that is too small is a claim of knowledge we did not have, and the
consequence of one that is too large is losing an item from a cutoff it belonged in. Only the first
is a point-in-time violation.

| p90 of the per-filing lag | what it means |
|---|---|
| **≤ 24 h** | Register `seconds = ceil(p90)`. A backfill of `vendor_archive` windows from this source is permitted. A backfilled item's observation then falls on its publication day or the next one, so day-grain membership moves by at most one session, and `leaks`/`probes` travel with the lag and are disclosed by any panel built on it (R10). |
| **24 h – 7 d** | Register `seconds = ceil(p90)` — it is the measurement — and the backfill is permitted **only** with this written into the panel: every backfilled item's session membership moves by more than one session, so a day-grain study over backfilled days is measuring a shifted calendar. Any panel mixing backfilled and live items in one day column is refused under this band. |
| **> 7 d** | The daily index's write instant does not date filings usefully. This construction is closed and the only remaining path is the polling probe named below, which has not been written. |

| the sign of the lag | what it means |
|---|---|
| **every sampled filing positive** | The construction holds and the band table above decides. |
| **any single filing ≤ 0 s** | **Nothing is registered.** A file that contains a filing cannot have been last written before that filing was accepted, so an instant that says so is not the file's write instant for at least some rows, and we have no second instrument that could say which rows. The share is reported with the accession numbers beside it and is not cleaned away: a negative lag is a fact about the vendor. The threshold is one filing, and it is one because a single impossible pair falsifies what the instant means rather than being an outlier in a distribution. A computed scalar of exactly 0 s falls here too and is **not** raised to 1 s to get past `probed_lag`: 0 s puts the observation at the publication instant, which is the leak itself. |

| the two vendor instants | what it means |
|---|---|
| **agree within 60 s** | Use the `Last-Modified` header. The tolerance is 60 s because `Last-Modified` is served at second granularity and 60 s is three orders of magnitude below the smallest quantity any band above turns on. |
| **differ by more than 60 s on any probed day** | Nothing is registered. Two vendor statements about one file's last write that differ by more than a minute cannot both be that instant, and the probe cannot tell which is served from an origin and which from a cache. Both are reported per day. |
| **neither is served** | Nothing is registered, code `write_instant_absent`. The vendor states no write instant, this construction is unavailable, and the polling probe below is the only path. |

| the sample | what it means |
|---|---|
| **more than half of the sampled documents did not answer or carried no acceptance field** | Nothing is registered, code `sample_too_thin`. A distribution over whichever documents happened to answer is the silent-partial failure this project forbids; the refused count is printed beside every `n` either way. |

## What this probe cannot settle

- **When a given row first appeared in the index.** The vendor serves the file's **last** write and
  nothing else, so each per-filing lag is an **upper bound** on that filing's true appearance lag.
  That is the safe direction for a point-in-time system — an upper bound never claims earlier
  knowledge than we had — but it means the probe cannot tell a filing that appeared within a minute
  from one that appeared hours later. Measuring the per-row instant needs the **polling probe**:
  re-reading one live day's index on a fixed interval and recording the poll at which each row first
  appears, whose error is the poll interval and whose cost is one request per poll. It is named here
  and has not been written. This is the limit the task's own brief names, and the answer to it is
  the upper bound above rather than a sentence written around it.
- **Whether the index is rewritten after its day ends.** If EDGAR rewrites `form.<day>.idx` later,
  `Last-Modified` is that later write and every lag computed from it is inflated by the gap. The
  probe reports each day's write instant beside the day it names so a reader can see whether it sits
  inside that day, and a second run of the same two days **no sooner than 7 days later** answers it
  directly: an unchanged instant means the file is final, a moved one means this construction
  measures the latest rewrite. That second run is scheduled, not optional.
- **How many independent observations it has.** All 12 filings of one day share **one** write
  instant, so the spread of the per-filing lags is mostly the spread of acceptance times within a
  filing day, offset by a single number. For anything about the vendor's writing behaviour the
  exchangeable unit is the **day**, and this run has two. The predecessor measured exactly this
  mistake: treating rows as the unit where sessions were the unit overstated precision by 2.61×
  (`docs/design/successor_system_design_2026_11_11.md`, which carries that number's construction). No
  between-day claim, no standard error and no quantile beyond p90 may be read off this run.
- **The document phase.** `edgar-press` makes a second request per filing (`RequestPhase::Document`)
  and this probe measures only the index. A filing's document could become readable before or after
  its index row; the lag registered is the index's.
- **Whether the number has anywhere to go.** `EdgarPress::with_observation_lag` has **no production
  caller**: `services/newsvault/src/cmd_collect.rs`'s `open_provider` builds the provider without
  it (grep over the tree, 2026-11-13, the only other caller being
  `providers/edgar-press/tests/edgar_press.rs`). Producing the number therefore unblocks `plan` only
  after that one function passes it, which is a code change this probe does not make.
- **Correctness of the vendor's content**, and gate 3 of `docs/inherited/methodology-gates.md`: five
  sector-diverse anchor events triangulated across two sources with a stated tolerance. This probe
  is not a subset or a superset of that gate; it is about one timestamp, and clearing it permits a
  dated backfill and nothing further.

## Running it

```
SEC_CONTACT='Jane Doe jane@example.com' \
  python3 probes/observation_lag/probe.py --days 2026-11-10 2026-11-12
```

No third-party dependency, deliberately: `probes/README.md` records that two probes in this tree
cannot be re-run today because they die on an `import` with no dependency list to install from, and
rule 3 of `CONTRIBUTING.md` keeps a script so its number can be re-derived. The contact address is
read from the environment and never written to the output file, because SEC answers a User-Agent
with no contact with 403 and the address may not reach a committed artefact. The script aborts with
a named code when an input is absent rather than reporting an empty result, which is requirement R6
applied to itself.

---

## 2026-11-13, after review and before the first request: four changes, none to the text above

An adversarial pass over `probe.py` found that four of the registered rules either could not be
reached or guaranteed the thing they existed to prevent. Nothing above is edited; this section is
the disagreement with it, and every change here was made and exercised offline — zero requests —
**before** the probe's first request, which is the only moment at which the choice was still
available.

**1. The registered scalar is the MAX of the per-filing lags, not the p90.** `from_backfill` sets
`observed = valid + seconds`, so the scalar has to cover the WORST sampled lag or every filing
above it is dated before the file that first carried it was written — a point-in-time leak by
arithmetic. The asymmetry argument in "What each outcome will mean" selects the max and the table
then names the p90; this takes the argument. The p90 is still computed, reported and banded, and
decides nothing. Exercised offline on synthetic day-sets: an ordinary two-day shape registers
55,800 s under the max against 52,200 s under the p90, with **2 of 24** sampled filings above the
p90.

**2. `leaks` is 0 by construction under a max, and the report says so instead of presenting it as a
measurement.** The field was `sum(1 for lag in lags if lag > p90)` where p90 is the p90 of those
same lags, so for distinct lags it was pure quantile arithmetic: measured offline, two synthetic
day-sets whose lags differ by ten times both returned `leaks 2/24`, identical, while only `seconds`
moved. Under a max it is 0 and nothing the vendor does can move it. The quantity that CAN move is
reported beside it per day: the count of the day's rows of our form whose index `Date Filed` is not
that index's own day. The field itself keeps the meaning `pit::MeasuredLag` gives it.

**3. A write instant outside the day its file names is a refusal, code
`write_instant_outside_named_day`.** "What this probe cannot settle" names the rewrite question and
then leaves the datum printed and unused, so the realistic outcome space was `{register, permit}`
and no single read could falsify the construction. The allowance is stated rather than tuned: the
named day in `America/New_York` plus 24 hours. Exercised offline: a write instant three days after
the named day aborts, where it previously registered 309,272 s in the "permitted with disclosure"
band; a write at 23:59 the following day registers.

**4. Two boundary corrections and one split code.** `decide` refused on `usable * 2 <= requested`
where the text above refuses when MORE than half did not answer, so 6 usable of 12 refused against
a rule that permits it; it is now `usable * 2 < requested` and 6 of 12 registers, 5 of 12 refuses.
A day whose index holds no row of our form now refuses under its own code `no_rows_of_form` rather
than sharing `sample_too_thin` with "we asked and got nothing back". And ONE of the two vendor
statements is enough: the report names which one it used, because the committed listing fixture
carries the field on no entry at all, so one-served was the expected case and had no row.

Three further repairs with no bearing on the number: the result file is written in a `finally` with
the requests spent and the abort code, so a refused run is still a record of what it cost; a
`--budget` above the registered 30 is refused instead of silently accepted; and the quarter listing
is kept on disk as received, because `collect` wants it as a hashed input FILE and this is the one
request in the tree that fetches it.

## 2026-11-13, the run

```
SEC_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-11-10 2026-11-12
```

**27 requests of the registered 30**, exit 0, full output in `observation_lag_results.json` beside
this file.

| quantity | value | construction |
|---|---|---|
| registered `seconds` | **94,922 s = 26.37 h** | the MAX of 22 per-filing lags over 2 days, read 2026-11-13 |
| band | **24 h – 7 d** | the band table above, read off the registered scalar |
| `probes` / `leaks` | 22 / 0 | 22 of 24 sampled documents answered with an acceptance field; 0 because the scalar is the max |
| p90, which decides nothing | 57,561 s = 15.99 h | same 22 lags, index `min(floor(0.9 × 22), 21)` ascending; band ≤ 24 h |
| median | 42,085 s = 11.69 h | same 22 lags |
| per day, 2026-11-10 | n=11, median 21,432 s, max **94,922 s** | one write instant, 2026-11-11T03:01:42Z |
| per day, 2026-11-12 | n=11, median 42,085 s, max 57,561 s | one write instant, 2026-11-13T03:02:22Z |
| rows of form `8-K` | 384 of 5,429 and 549 of 7,805 | the two daily indexes as downloaded 2026-11-13 |
| rows whose `Date Filed` is not the index's own day | **0 of 384 and 0 of 549** | the contaminant shape the committed 502-row fixture holds 3 of; the `8-K` population of these two days holds none |
| index size as downloaded | 1,057,192 B and 1,520,327 B | `Content-Length` as read; the vendor's listing states `'1033 KB'` and `'1485 KB'`, rounded to KB and not bytes |

**The p90 rule would have landed in a different band.** 57,561 s is inside 24 h, so the registered
text would have permitted an undisclosed backfill while leaving 2 of 22 sampled filings dated
earlier than the index that carried them. The max does not, and the cost of the difference is one
band: disclosure is now required.

**The one stated assumption is no longer an assumption.** The listing serves `last-modified` as
`11/10/2026 10:01:42 PM` and the `Last-Modified` header the same instant, `0 s` apart on both days.
Had the listing field been UTC the two would have been 5 hours apart and the run would have refused
under `write_instants_disagree`, so the cross-read tested the zone rather than assuming it.

**What the run did not reach.** `write_instant_absent`, the one-statement arm, `no_rows_of_form`,
`sample_too_thin`, `negative_or_zero_lag` and `write_instant_outside_named_day` all stayed closed:
both statements were served on both days, both days carried rows of our form, 11 of 12 documents
answered on each, every lag was positive, and both write instants sat inside the day their file
names. Two documents answered `503` — one per day — and are reported as unusable rather than
dropped. The second run of these same two days, no sooner than 7 days later, is still owed: these
numbers cannot tell a final index file from one rewritten before the probe read it.

## 2026-11-15, a pointer above went stale; nothing above is edited

- The registration text cites `edgar-press`'s `BODY_LIMIT` comment for the 5,429 filing rows of 2026-11-10 and their construction. That comment now states the measured index sizes instead; the row counts and bytes are in the run section above and in `docs/design/architecture.md` §10.
- "About 600 KB each" above came from the fixture's 110-byte rows. The indexes read in the run were 1,057,192 B (2026-11-10) and 1,520,327 B (2026-11-12).

## 2026-11-25, the second run

- The run "What this probe cannot settle" schedules: the same two days, no sooner than 7 days after the first. Made 2026-11-25T20:48:52Z, 12 days 3 h 15 min after the first (2026-11-13T17:33:51Z, both `fetched_at`), with `probe.py` as committed (last change `5bc2f99`, 2026-11-15, a comment):

```
SEC_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-11-10 2026-11-12
```

- 27 requests of the registered 30, exit 0.
- Which file is which:

| file | run |
|---|---|
| `observation_lag_results.json` | the first, 2026-11-13 |
| `observation_lag_results.20261125.json` | the second, 2026-11-25; the script wrote it under the first's name in another directory and it is committed under this one |
| `quarter_index.2026Q4.json` | the quarter listing as the first run received it, 145 items |
| not committed | the quarter listing as the second run received it, 185 items |

- **The answer, for these two days: neither daily index was rewritten between the two reads.**

| quantity, per index file | `form.20261110.idx` | `form.20261112.idx` | first run against second |
|---|---|---|---|
| write instant, `Last-Modified` header | 2026-11-11T03:01:42Z | 2026-11-13T03:02:22Z | equal |
| write instant, quarter listing | `11/10/2026 10:01:42 PM` | `11/12/2026 10:02:22 PM` | equal; 0 s from the header on both reads |
| bytes downloaded | 1,057,192 | 1,520,327 | equal |
| rows of all forms | 5,429 | 7,805 | equal |
| rows of form `8-K` | 384 | 549 | equal |
| `8-K` rows whose `Date Filed` is not the index's own day | 0 | 0 | equal |
| accessions sampled | 12 | 12 | the same 12, in the same order |

- What moved is the sample, not the files: the two documents that answered `503` on 2026-11-13 answered.

| quantity | first run, 2026-11-13 | second run, 2026-11-25 | construction |
|---|---|---|---|
| registered `seconds` | 94,922 s | **94,922 s = 26.37 h** | the MAX of the per-filing lags; accession `0001654954-26-009633` on both reads |
| band | 24 h – 7 d | 24 h – 7 d | the band table above, read off the scalar |
| `probe_id` | `edgar_index_write-20261113` | `edgar_index_write-20261125` | the UTC date of the run |
| `probes` / `leaks` | 22 / 0 | 24 / 0 | sampled documents with an acceptance field; 0 because the scalar is the max |
| the two documents `503` on the first run | unusable | 53,787 s (`0001104659-26-124772`, 2026-11-10) and 21,611 s (`0002065708-26-000008`, 2026-11-12) | write instant minus acceptance |
| p90, which decides nothing | 57,561 s | 57,561 s | index `min(floor(0.9 × n), n − 1)` ascending: index 19 of 22 lags, index 21 of 24 |
| median | 42,085 s | 42,085 s | index `floor(0.5 × n)` ascending |
| per day, 2026-11-10 | n=11, median 21,432 s, max 94,922 s | n=12, median 47,870 s, p90 90,096 s, max 94,922 s | one write instant |
| per day, 2026-11-12 | n=11, median 42,085 s, max 57,561 s | n=12, median 42,085 s, p90 54,124 s, max 57,561 s | one write instant |

- Each of the 22 lags of the first run is the same number of seconds in the second.
- What this settles: `form.20261110.idx` and `form.20261112.idx` carried on 2026-11-25 the write instant they carried on 2026-11-13, so the 94,922 s is not the distance to a rewrite made in those 12 days.
- What it does not settle:
  - any other index day, and any quarter but 2026 Q4;
  - a rewrite later than 2026-11-25, 15 and 13 days after the days the files name;
  - a rewrite before the first read on 2026-11-13 that the vendor's stated instant does not show;
  - byte equality of the two reads: neither index body was kept, so it is inferred from equal bytes, row counts, write instants and sampled accessions.
- `news-provider/policy/observation-lag.json` still names `edgar_index_write-20261113` with 22 probes. It is not edited here: it is hashed whole into the news run envelope, and the scalar it carries did not move.

## 2026-11-25, registered before any request: the annual-forms run

- Why: the filings context refuses to collect without a `MeasuredLag` for (`edgar_filings`, `vendor_archive`) (`docs/design/architecture.md` §12.3), and the 94,922 s above was measured on `8-K` rows.
- This section's commit precedes the commit that gives `probe.py` its `--forms` option, and both precede the run's first request. For this section the freeze is a fact git can check.
- Nothing below is edited after the first request; the run and any disagreement go in later dated sections.

### What is measured

- One sentence, in the units `pit::MeasuredLag` stores: the number of whole seconds between an annual-form filing's acceptance instant and the instant the vendor states it last wrote the daily index file that names that filing.
- The two instants subtracted, the sign and the unit: as registered above, unchanged. Publication is `<ACCEPTANCE-DATETIME>` in `America/New_York`; observation is the `Last-Modified` header of `form.<day>.idx` cross-read against the quarter listing.
- The scalar: the MAX of the per-filing lags (amendment 2026-11-13, change 1).

### The construction

| choice | value | reason, and the rejected alternative |
|---|---|---|
| forms | `10-K`, `10-KT`, `20-F`, `40-F`, `10-K/A`, `10-KT/A`, `20-F/A`, `40-F/A`, matched on the row's first token exactly | the eight forms §12.3's table marks fetched, read 2026-11-25, and no other: nothing else would be dated by this lag. An exact match leaves out `10-K405`, `10-KSB` and `NT 10-K`, which that table does not fetch |
| pooling of forms | the eight forms are one population with one scalar | the policy file holds one `MeasuredLag` per (source, provenance). Rejected: one scalar per form, which needs a sample per form and a key the policy file does not have |
| days | 2026-11-10 and 2026-11-12 | below |
| rows, a day with 12 or more rows of these forms | 12: the day's rows of these forms in the index file's own order, row `floor(i × n / 12)` for `i = 0 … 11` | the registered even-spacing rule, unchanged. The file is ordered by form type and then company name, so the spacing gives each form about its share of the day's rows, and a form holding fewer than `n / 12` of them can get none |
| rows, a day with 1 to 11 | all of them, each once | below 12 the spacing rule repeats rows (`n = 6` gives rows 0, 0, 1, 1, 2, 2); the script did this until the `--forms` change and no `8-K` day reached it (384 and 549 rows) |
| a day with 0 | nothing is registered from the run, code `no_rows_of_form` | amendment 2026-11-13, change 4, unchanged. The other day's documents are still requested before the refusal, so the run costs up to 15 requests |
| roster | not applied | as registered above |

- Why the same two days and not two others:
  - their write instants are the only two in this tree read twice, 12 days apart, and found equal (the section above); any other day would owe its own second read before its number means a publication lag;
  - both families then subtract from the same two write instants, so a difference between the two scalars is a difference between the acceptance instants of the sampled rows and nothing else;
  - the choice reads no lag: no annual-form row of either day has been counted or read in this tree. The first run kept the total row count and the `8-K` row count of each file and not the files.
- Its cost: both days are in November, outside the February to March weeks when most annual reports are filed, so `n` may be under 12 on either day and is unknown until the index is read.
- If the run refuses with `no_rows_of_form`, the replacement days are fixed now so the count just seen cannot choose them: 2026-11-09 and 2026-11-13, the listed index days on either side (the listing read 2026-11-25 names both and names no `form.20261111.idx`). That run needs its own dated section before its first request, and its days owe a second read.

### The request budget

- 1 quarter `index.json` + 2 daily `form.<day>.idx` + at most 12 documents on each of 2 days = **at most 27 requests**; `3 + n₁ + n₂` when a day holds fewer than 12 rows.
- The ceiling stays 30 (`--budget` above it is refused), the pace stays one request every 0.5 s, and a document is asked with `Range: bytes=0-16383` and its read capped at 16 KiB, as the script has asked since its first commit (`1ed9593`); the registered text above says `bytes=0-8191`.

### What each outcome will mean, decided now

- Every table of "What each outcome will mean, decided now" and every change of the amendment dated 2026-11-13 applies unchanged, read off the MAX:

| outcome | meaning for (`edgar_filings`, `vendor_archive`) |
|---|---|
| registered, ≤ 24 h | the entry is written; a filing's observation falls on its publication day or the next |
| registered, 24 h – 7 d | the entry is written, with the session shift written into any panel built on it |
| registered, > 7 d | no entry; this construction is closed for these forms |
| `no_rows_of_form`, `sample_too_thin`, `negative_or_zero_lag`, `write_instants_disagree`, `write_instant_absent`, `write_instant_outside_named_day` | no entry; `filings collect` stays refused at exit 2 before any vendor call; a new dated section precedes any further request |

- If the annual-forms scalar differs from 94,922 s:

| question | decided now |
|---|---|
| which number the filings policy file takes | the annual-forms run's own `seconds`, `probe_id`, `probes` and `leaks`, whether its scalar is above, equal to or below 94,922 s |
| where | `services/filingvault/policy/observation-lag.json` (§12.3) |
| the news policy file | not edited by any outcome of this run |
| pooling | none: the 24 `8-K` lags and the annual-form lags never enter one max, median or p90, and neither entry borrows the other's number or probe id |

- `probe_id`: `edgar_index_write_annual-<UTC date of the run, %Y%m%d>`.
- `rows_by_form` is written per day and `form` per sampled filing, so the run section can name the forms that had no probe.

### What this run cannot settle

- Everything under "What this probe cannot settle" above, and the limits of the second run's section.
- A form with 0 sampled rows is dated by the scalar with no probe of its own.
- A scalar below 79,302 s (2026-11-10) or 79,342 s (2026-11-12). Each is the file's write instant minus the start of its index day in `America/New_York` (03:01:42Z − 05:00:00Z the day before; 03:02:22Z − 05:00:00Z). `pit::datedness::archive_observation` stamps an on-time row no earlier than its index day's start plus the scalar, so under a smaller scalar a row accepted before that start is stamped before the file that carried it was written, by the shortfall. It happens when no sampled row was accepted the evening before, and a max over a sample cannot see it. The run section states the shortfall if there is one; the rule above is not changed by it after the run.
- The annual season: a February or March index holds more rows of these forms, and whether it is written at the same hour is not measured by two November days.
- With `n` under 12 the max is taken over fewer acceptance instants, which makes it a weaker upper bound and not a tighter one.

### Running it

```
SEC_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-11-10 2026-11-12 --forms annual
```

- Without `--forms` the script is the `8-K` construction: checked offline on 2026-11-25 by replaying both committed results files through the script before and after the change (the PR that adds the option carries the check).
- It writes `observation_lag_results.annual.<UTC date>.json` and `quarter_index.2026Q4.annual.<UTC date>.json` beside itself and refuses with `result_exists`, before any request, when the first already exists.
- The results file's `sample_rule` string states the 12-or-more rule on every run; `rows_of_form` beside the length of `filings` shows which rule applied.

## 2026-11-25, before any request: a floor under the registered scalar

- Written after the section above was committed and before the annual-forms run's first request. Nothing above is edited; where this section and the one above disagree, this one holds.
- This section's commit precedes the commit that makes `probe.py` compute the floor.

### Why

- The rule that dates a backfilled row, read 2026-11-25 in `pit::datedness::archive_observation`: a row whose `Date Filed` is its index's day is observed at `max(acceptance, start of the index day) + seconds`. The start is midnight of the index day in the zone the caller hands in, which for EDGAR is `America/New_York` (`edgar-press`'s `KNOWN_ZONES`, the zone its `backfill_observation` passes).
- That instant is at or after the file's write instant only if `seconds ≥ write instant − start of the index day`.
- A sparse sample of annual-form rows may hold no row accepted before its index day began, so its max can fall under that number. The scalar would then date such a row before the file that carried it was written: a leak.

### The two bounds, from the write instants read on 2026-11-13 and 2026-11-25

| index day | start of the day, `America/New_York` | write instant | bound |
|---|---|---|---|
| 2026-11-10 | 2026-11-10T05:00:00Z | 2026-11-11T03:01:42Z | 79,302 s = 22 h 1 min 42 s |
| 2026-11-12 | 2026-11-12T05:00:00Z | 2026-11-13T03:02:22Z | 79,342 s = 22 h 2 min 22 s |

- These are the bounds if the run reads the same write instants. The run computes them from the instants it reads, not from this table.

### Registered now

- The scalar the filings policy takes is the larger of:
  - (a) the MAX of the per-filing lags, as registered in the section above;
  - (b) for each sampled day, the write instant used for that day minus the start of that day in `America/New_York`, in whole seconds; the larger of the two days.
- The band is read off that scalar.
- The results file records both: `max_lag_seconds` for (a), `floor_seconds` per day for (b), and `scalar_set_by`, `max_lag` or `index_day_floor`. Equal values are recorded as `max_lag`.
- `leaks` keeps its meaning: sampled filings whose own lag exceeds the scalar. The scalar is at least (a), so it stays 0 by construction.
- `probes` keeps its meaning. The floor adds no probe.
- This replaces two lines of the section above: "which number the filings policy file takes" is this scalar and not (a) alone, and the bullet on a scalar below 79,302 s or 79,342 s no longer describes a possible outcome.
- Every refusal still refuses. The floor is applied only where the section above would have registered (a).

### What the floor covers and what it does not

- Covered, on the two sampled days, sampled or not: every row whose `Date Filed` is its index's day. One accepted at or after the day's start has a lag under (b); one accepted before it is raised to the start by the dating rule.
- Not covered:
  - a day whose index is written later after its start than these two were. Its own bound is larger and nothing here measures it;
  - an index rewritten after the run reads it;
  - a caller that hands the dating rule another zone, or a change to that rule;
  - everything the section above lists, the shortfall bullet aside.

### The 8-K registration

- Not changed by this section: the script computes no floor without `--forms`, and no file or number of the two `8-K` runs moves.
- The same test on it: 94,922 s is above 79,302 s and above 79,342 s, by 15,620 s and 15,580 s. By this test the `8-K` scalar dated no on-time row of those two days before its index was written.

## 2026-11-25, the annual-forms run

- The run the two sections above register. Made 2026-11-25T21:15:41Z (`fetched_at`), with `probe.py` as committed (last change `36be857`, the floor), after both sections were on the main branch (`390532a` the registration, `1b1369f` the floor):

```
SEC_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-11-10 2026-11-12 --forms annual
```

- 26 requests of the registered 30: 1 quarter listing, 2 daily indexes, 11 and 12 documents.
- No refusal code was reached; the run registered.
- Which file is which:

| file | run |
|---|---|
| `observation_lag_results.annual.20261125.json` | this run, under the name the script gave it |
| not committed | `quarter_index.2026Q4.annual.20261125.json`, the quarter listing as this run received it, 185 items; nothing reads it, and the two write instants taken from it are `write_instant_listing` in the results file |

### The two index files, a third read

| quantity, per index file | `form.20261110.idx` | `form.20261112.idx` | against the reads of 2026-11-13 and 2026-11-25T20:48Z |
|---|---|---|---|
| write instant, `Last-Modified` header | 2026-11-11T03:01:42Z | 2026-11-13T03:02:22Z | equal |
| write instant, quarter listing | 2026-11-11T03:01:42Z | 2026-11-13T03:02:22Z | equal; 0 s from the header |
| bytes downloaded | 1,057,192 | 1,520,327 | equal |
| rows of all forms | 5,429 | 7,805 | equal |
| floor: write instant minus the day's start in `America/New_York` | 79,302 s | 79,342 s | the bounds the floor section computed from the earlier reads |

### The rows

| quantity | 2026-11-10 | 2026-11-12 | construction |
|---|---|---|---|
| rows of the eight forms | 11 of 5,429 | 12 of 7,805 | first token of the row matched exactly, `rows_of_form` |
| `10-K` | 7 | 10 | `rows_by_form` |
| `10-K/A` | 3 | 0 | `rows_by_form` |
| `20-F` | 1 | 1 | `rows_by_form` |
| `20-F/A` | 0 | 1 | `rows_by_form` |
| `10-KT`, `40-F`, `10-KT/A`, `40-F/A` | 0 each | 0 each | `rows_by_form` |
| rows whose `Date Filed` is not the index's own day | 0 of 11 | 0 of 12 | `rows_of_form_off_day` |
| sampled | all 11, each once | 12, rows 0 to 11 | the under-12 rule; at `n = 12` the spacing rule names every row |
| usable | 11 | 12 | sampled documents that answered with an acceptance field |
| median | 20,664 s | 21,692 s | index `floor(0.5 × n)` ascending |
| p90 | 21,544 s | 57,239 s | index `min(floor(0.9 × n), n − 1)` ascending |
| max | 86,741 s | 57,347 s | one write instant per day |

- Probes by form, both days: `10-K` 17, `10-K/A` 3, `20-F` 2, `20-F/A` 1; 23 in all.
- No probe: `10-KT`, `40-F`, `10-KT/A`, `40-F/A`, absent from both indexes. The registered lag dates them by the registration's pooling and not by a row.

### The verdict

| quantity | value | construction |
|---|---|---|
| registered `seconds` | **86,741 s = 24.09 h** | the larger of (a) the MAX of 23 per-filing lags over 2 days, 86,741 s, and (b) the floor, 79,342 s; `scalar_set_by` is `max_lag` |
| the filing that set it | accession `0001493152-26-050839`, a `10-K` in the 2026-11-10 index | accepted 2026-11-10T02:56:01Z, which is 21:56:01 on 2026-11-09 in `America/New_York`; `Date Filed` 20261110 |
| (a) above (b) | by 7,439 s (2026-11-10's floor) and 7,399 s (2026-11-12's) | no shortfall |
| band | **24 h – 7 d** | the band table, read off the registered scalar; 341 s above 24 h |
| `probe_id` | `edgar_index_write_annual-20261125` | the UTC date of the run |
| `probes` / `leaks` | 23 / 0 | 23 of 23 sampled documents answered with an acceptance field; 0 because the scalar is at least the max |
| median | 21,327 s = 5.92 h | the 23 lags, index 11 ascending |
| p90, which decides nothing | 57,239 s = 15.90 h | the 23 lags, index `min(floor(0.9 × 23), 22)` = 20 ascending; band ≤ 24 h |
| above the p90 | 2 of 23: 57,347 s and 86,741 s | what a p90 rule would have dated early |

- The outcome, by the registration's table: "registered, 24 h – 7 d": the entry for (`edgar_filings`, `vendor_archive`) is written, with the session shift written into any panel built on it.
- The entry: `probe_id` `edgar_index_write_annual-20261125`, `probes` 23, `leaks` 0, `seconds` 86,741.
- `services/filingvault/policy/observation-lag.json` is not created here: nothing in the tree reads it yet (`docs/design/architecture.md` §12.3, §12.8).
- `news-provider/policy/observation-lag.json` is not edited.

### Beside the 8-K scalar

| family | scalar | lags | set by a filing accepted |
|---|---|---|---|
| `8-K`, second run 2026-11-25 | 94,922 s | 24 | 2026-11-10T00:39:40Z (first run's results file) |
| annual forms | 86,741 s | 23 | 2026-11-10T02:56:01Z |

- The annual scalar is 8,181 s below the `8-K` one.
- Both maxima subtract from the same write instant, 2026-11-11T03:01:42Z, so the 8,181 s is the distance between the two acceptance instants.
- The two are not pooled: neither entry borrows the other's number or probe id.

### What the run did not reach

- Every refusal code stayed closed: both statements of the write instant were served on both days and agreed, both days carried rows of these forms, every sampled document answered, every lag was positive, both write instants sat inside the allowance.
- The 12-or-more spacing rule beyond `n = 12`: one day had 11 rows and the other exactly 12.
- A late row: 0 of 23 rows carried a `Date Filed` other than its index's day.
- Everything "What this run cannot settle" and "What the floor covers and what it does not" list, the shortfall bullet aside.

## 2026-12-10, registered before any request: the annual-forms run on `company.<day>.idx`

- Why: from 2026-12-07 SEC's quarter listing names no `form.<day>.idx`, and since the reader fix (`docs/design/architecture.md` §12.3, "The reader since 2026-12-10") the filings reader reads `company.<day>.idx`. The 86,741 s entry subtracts `form.` write instants.
- Nothing below is edited after the first request; the run goes in a later dated section.

### Known before registering, 0 requests

| fact | value | construction |
|---|---|---|
| `company.` write instants of this run's 2026-11-25 days | `company.20261110.idx` 2026-11-11T03:01:42Z and `company.20261112.idx` 2026-11-13T03:02:22Z, equal to `form.`'s to the second | the quarter listing received 2026-12-10T06:10Z (`last-modified`, New York) |
| so, on `company.` instants | the 23 lags and both floors of the annual-forms run are unchanged: 86,741 s | the same subtraction with equal instants |
| `company.` against `form.`, every day listed with both | 356 days of 2025 Q3 to 2026 Q4: `company.` written 0 s after `form.` on 283, 1 s after on 73 | the 5 past-quarter listings the store holds and the 2026-12-10 listing, read 2026-12-10 |
| days whose only index is `company.` | 2026-12-07, 12-08, 12-09: 3, 5 and 9 rows of the eight forms, 0 with another `Date Filed` | the daily-index format probe, 2026-12-10 (architecture §12.3) |

### The construction

| choice | value |
|---|---|
| index days | 2026-12-07, 2026-12-08 and 2026-12-09, the three above; fixed now, before any of their lags is read |
| file | `company.<day>.idx`; a row's form read as `sec_edgar::DailyIndex::Company` reads it, the words from the `Form Type` column to the CIK |
| write instant | the file's `Last-Modified` cross-read against the quarter listing, as registered for the first run |
| forms, rows a day, scalar | as the annual-forms run: the eight forms; all rows of a day under 12; the larger of the MAX of the per-filing lags and the per-day floor, over these 3 days |
| requests | 1 listing + 3 indexes + 17 documents = 21; ceiling 24; at least 1 s between requests; the contact header as the daily-index format probe sent it |

### What each outcome will mean, decided now

| outcome | then |
|---|---|
| scalar at or below 86,741 s | the entry stands; the run is recorded here and in architecture §12.3 |
| scalar above 86,741 s | the new scalar replaces the entry under `probe_id` `edgar_index_write_annual-<UTC date of the run, %Y%m%d>`, in its own PR with the owner's yes; the band is read off it as registered above |
| a refusal code of the sections above | no change to the entry; a new dated section precedes any further request |

- Built before it runs: `probe.py` reading `company.<day>.idx` by the rule above, in its own reviewed change; the run after the reader fix is deployed.
- Not covered: everything "What this run cannot settle" lists for the annual-forms run; a February or March day.

## 2026-12-11, before any request: the script for the `company.<day>.idx` run

- Nothing above is edited. This section states how `probe.py --index company` reads the section dated 2026-12-10; the run goes in a later dated section.

| the 2026-12-10 section's choice | how `probe.py --index company` reads it |
|---|---|
| file | `company.<day>.idx` (`index_url(day, "company")`); its write instant cross-read against the quarter listing's entry of that name |
| a row's form | `company_rows`: the words from the byte where the first heading line starting `Company Name` has `Form Type`, up to the CIK, joined by one space; CIK, date and path from the end. No row unless a space ends the name's column and a word starts at the form column. `sec_edgar::company_row`'s rule, with Rust's `str::lines`, `trim` and `split_whitespace` mirrored |
| a body with no such heading line | `index_unreadable`, exit 2 |
| form match | whole, against the eight forms: `NT 10-K` is not `10-K` |
| a line after the separator that reads as no row | counted per day, `lines_unread` and `lines_unread_naming_form`; no refusal, because the 2026-12-10 section names none. `filingvault` fails a day on such a line when it holds a listed form |
| days | 2026-12-07, 12-08 and 12-09, no other: `days_not_registered`, exit 2, before any request |
| forms | `--forms annual` only: `family_not_registered`, exit 2, before any request |
| ceiling | 24 by default; `--budget` above 24 is `budget_above_registration` |
| pace | at least 1 s from the end of one answer to the next request, the gap the daily-index format probe measured |
| contact | the User-Agent is the value of `BELLWETHER_FEED_CONTACT`, as the format probe sent it; unset or with no address: `contact_absent`, `contact_unaddressed`. Neither printed nor written |
| other request headers | `Accept-Encoding: identity`, as on every earlier run of this script; the format probe sent `gzip` and asked no document. The script decodes no gzip body, so a gzip answer would read as no acceptance field |
| redirects | none followed, as the format probe registered: a 3xx is the answer, counted once; an index's stops the run `http_failed`, a document's is `unusable`. urllib's default handler sent the target 0 s after the 3xx and did not count it (a loopback server, 2026-12-11) |
| the outcome table | `against_standing_entry`: `entry_stands` at or below 86,741 s, `replaces_entry_with_owner_yes` above; `standing_entry_seconds` beside it |
| files | `observation_lag_results.annual.company.<UTC date>.json` and `quarter_index.2026Q4.annual.company.<UTC date>.json`; `result_exists` before any request when the first exists |
| `probe_id` | `edgar_index_write_annual-<UTC date of the run, %Y%m%d>`, as registered |

- Changed for the `form.` runs too: their 0.5 s pace is measured from the end of an answer, no longer from the start of the previous request; a 3xx is not followed.
- Otherwise the `form.` construction is unchanged: one synthetic `form.` world (2 days, 33 rows each, 8-K and annual rows, some documents answering 503) replayed offline through the script before and after this change, under `--forms 8-K` and `--forms annual`, gave equal result files apart from `fetched_at` and equal stdout (2026-12-11).
- Tests: `test_probe.py`, `python3 -B -m unittest discover -s probes/observation_lag`, run by no gate. Its fixture for the form rule is `providers/sec-edgar/tests/fixtures/company.20261207.idx`, read against the rows that crate's `a_company_row_reads_its_form_from_the_form_type_column` expects.

### Running it

```
BELLWETHER_FEED_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-12-07 2026-12-08 2026-12-09 --forms annual --index company
```

## 2026-12-11, the annual-forms run on `company.<day>.idx`

- The run the sections dated 2026-12-10 and 2026-12-11 register. Nothing above is edited.
- Made 2026-12-11T10:29:35Z to 10:30:01Z (`fetched_at` 10:30:01Z), with `probe.py` as on the main branch at `111ac21`, after both sections were merged there:

```
BELLWETHER_FEED_CONTACT='<name and address>' python3 -I probes/observation_lag/probe.py \
  --days 2026-12-07 2026-12-08 2026-12-09 --forms annual --index company
```

- Run through a recorder that wraps `Vendor.get` only and keeps each request's head, status and body as the script read it; the construction is not changed by it. The `User-Agent` value is not kept.
- 21 requests of the registered 24: 1 quarter listing, 3 daily indexes, 3, 5 and 9 documents.
- Every answer was 200, the 17 document requests with `Range: bytes=0-16383` included; the script's read cap cut each document body at 16,385 B.
- Pace: consecutive answers ended 1.143 s to 1.531 s apart. The 1 s from an answer's end is the script's own wait; the recorder's call instants fall before that wait, so they do not measure the gap.
- Exit 0. No refusal code was reached; `against_standing_entry` is `entry_stands`.
- Not committed, because they name the sampled filings' accession numbers: the results file `observation_lag_results.annual.company.20261211.json` and the listing copy `quarter_index.2026Q4.annual.company.20261211.json`. Both are kept outside the repository with the request log and the 21 raw answers.

### The three index files

| quantity, per index file | `company.20261207.idx` | `company.20261208.idx` | `company.20261209.idx` |
|---|---|---|---|
| write instant, `Last-Modified` header | 2026-12-08T03:07:21Z | 2026-12-09T03:07:13Z | 2026-12-10T03:07:19Z |
| write instant, quarter listing | equal; 0 s from the header | equal; 0 s from the header | equal; 0 s from the header |
| bytes downloaded | 611,601 | 551,141 | 521,659 |
| size the listing states, rounded to KB | 598 KB | 539 KB | 510 KB |
| rows of all forms | 4,166 | 3,754 | 3,553 |
| lines after the separator that read as no row | 0 | 0 | 0 |
| floor: write instant minus the day's start in `America/New_York` | 79,641 s | 79,633 s | 79,639 s |

- Rows of all forms equal the `company.` line counts the daily-index format probe read on 2026-12-10 (architecture §12.3), and the listed sizes equal the ones it read.

### The rows

| quantity | 2026-12-07 | 2026-12-08 | 2026-12-09 | construction |
|---|---|---|---|---|
| rows of the eight forms | 3 | 5 | 9 | the form read whole from the `Form Type` column, `rows_of_form` |
| `10-K` | 2 | 2 | 7 | `rows_by_form` |
| `10-K/A` | 1 | 1 | 2 | `rows_by_form` |
| `20-F` | 0 | 1 | 0 | `rows_by_form` |
| `40-F/A` | 0 | 1 | 0 | `rows_by_form` |
| `10-KT`, `40-F`, `10-KT/A`, `20-F/A` | 0 each | 0 each | 0 each | `rows_by_form` |
| rows whose `Date Filed` is not the index's own day | 0 of 3 | 0 of 5 | 0 of 9 | `rows_of_form_off_day` |
| sampled and usable | 3 and 3 | 5 and 5 | 9 and 9 | the under-12 rule: all rows, each once |
| earliest acceptance | 2026-12-07T17:44:54Z | 2026-12-08T19:27:13Z | 2026-12-09T12:55:16Z | after the day's start, 05:00:00Z, on every day |
| median | 21,087 s | 20,957 s | 21,303 s | index `floor(0.5 × n)` ascending |
| p90 | 33,747 s | 27,600 s | 51,123 s | index `min(floor(0.9 × n), n − 1)` ascending |
| max | 33,747 s | 27,600 s | 51,123 s | one write instant per day |

- The rows per form equal the format probe's annual-form counts on all three days.
- Probes by form, three days: `10-K` 11, `10-K/A` 4, `20-F` 1, `40-F/A` 1; 17 in all.
- No probe: `10-KT`, `40-F`, `10-KT/A`, `20-F/A`.

### The verdict

| quantity | value | construction |
|---|---|---|
| registered `seconds` | **79,641 s = 22.12 h** | the larger of (a) the MAX of 17 per-filing lags, 51,123 s, and (b) the largest floor, 79,641 s (2026-12-07); `scalar_set_by` is `index_day_floor` |
| (b) above (a) | by 28,518 s | no sampled row was accepted before its index day began in New York, the case the floor was registered for |
| band of this run's scalar | ≤ 24 h | the band table, read off the scalar |
| `probe_id` | `edgar_index_write_annual-20261211` | the UTC date of the run |
| `probes` / `leaks` | 17 / 0 | 17 of 17 sampled documents answered with an acceptance field; 0 by construction |
| median, deciding nothing | 21,087 s = 5.86 h | the 17 lags, index 8 ascending |
| p90, deciding nothing | 47,423 s = 13.17 h | the 17 lags, index 15 ascending; 1 of 17 above it |
| against the standing entry | 7,100 s below 86,741 s | `against_standing_entry`: `entry_stands` |

- The outcome, by the table of the section dated 2026-12-10: "scalar at or below 86,741 s": the entry stands.
- The entry is unchanged: `probe_id` `edgar_index_write_annual-20261125`, `probes` 23, `leaks` 0, `seconds` 86,741, band 24 h – 7 d read off it. `services/filingvault/policy/observation-lag.json` is not edited.

### Beside the 2026-11-25 run

| run | index days | write instant, New York | floor per day | MAX of the lags | scalar, set by |
|---|---|---|---|---|---|
| 2026-11-25, `form.` | 2026-11-10, 11-12 | 22:01:42, 22:02:22 | 79,302 s, 79,342 s | 86,741 s | 86,741 s, `max_lag` |
| 2026-12-11, `company.` | 2026-12-07, 12-08, 12-09 | 22:07:21, 22:07:13, 22:07:19 | 79,641 s, 79,633 s, 79,639 s | 51,123 s | 79,641 s, `index_day_floor` |

- The three `company.` files were last written 291 s to 339 s later after their day's start than the two November `form.` files.
- 86,741 s is above each of the three floors, by 7,100 s to 7,108 s. By the test of the section "a floor under the registered scalar", the standing entry dates no on-time row of these three days before its index was written.

### What the run did not reach

- Every refusal code stayed closed: both statements of the write instant were served on all three days and agreed, every day carried rows of the eight forms, every sampled document answered, every lag was positive, every write instant sat inside the allowance.
- The 12-or-more spacing rule: no day reached 12 rows.
- A late row: 0 of 17 rows carried a `Date Filed` other than its index's day.
- A line that reads as no row: 0 on all three days.
- Not covered, as registered: everything "What this run cannot settle" lists for the annual-forms run; a February or March day; any day after 2026-12-09.
