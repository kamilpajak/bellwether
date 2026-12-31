# bellwether

A bellwether is the animal whose bell the flock follows. In a filing, a small company names the
customers and suppliers it depends on. When one of those named counterparties is in the news, the
companies behind it are worth a look before anyone has looked.

This repository builds the pipeline that finds them — and it is, first of all, a pipeline that
refuses to lie to itself about time.

## What it produces

A **shortlist of companies worth reviewing**, with the evidence that put each one there: which
counterparty was in the news, which filing disclosed the relationship, and the exact character span
in that filing where the disclosure sits.

It produces proposals for a person to read and argue with. It does not produce orders, position
sizes, or anything an execution system would accept. That boundary is structural rather than a
policy: no service here holds credentials for an order queue or knows a path to one.

**Nothing here is validated.** No strategy in this repository has an established edge, and none
earns capital. It is a research instrument and it is not investment advice.

## Why it exists, in one measurement

The predecessor system computed the statistical power of its own study as **88.2%** using the
textbook formula for independent observations. Measured through the randomization procedure the
study would actually run, the answer was **27.4%**, and after the input archive was corrected,
**10.9%**. The exchangeable unit was the trading session — 47 of them — not the row, of which there
were thousands.

The formula was not wrong. It was answering a different question than the one asked, and nothing in
the system could tell the difference. Every design rule here exists because something like that
happened and was measured.

## The discipline

Each item carries two instants that are **separate types and cannot be compared with each other**:
when the world published it, and when we could first have known it. A single query decides
visibility and it requires both, because the half-question — "was it published before T?" — is the
one whose answer leaked in 60.2% of a 69-probe retrieval test while the full question leaked in none.
The two instants cannot be compared with each other, so that leak cannot happen by confusing them;
the accessors are public, so a caller who sets out to ask the half-question still can.

From the same source: the archive is complete and append-only, and any cap is a derived view;
a missing input aborts rather than becoming an empty result; a discarded failure is a lint error
rather than a warning, which is as far as the compiler can be made to care — §8 row R5 says how far
that reaches; counting is counting and never multiplication; and units are types, so basis points
and standard deviations cannot be added together.

Two implementations of the archive-reading rules, one here and one written independently in pandas,
were run over 156 days of the predecessor's news lake and agreed on every field on **156 of 156
days**, including a digest of the sorted item-id set. That agreement is the gate this project has to
keep passing.

## Layout

| path | what it holds |
|---|---|
| `docs/design/` | the founding design memo: requirements, architecture, and what is still open |
| `docs/inherited/` | two documents carried from the predecessor: the mandatory research gates, and the postmortem of eleven closed strategy paradigms |
| `pit/` | the point-in-time contract: two instants that are separate types, and the arm that keeps a publication **date** from being assumed into an instant |
| `canon/` | the canonical form every identity is hashed over, with the vectors a second reader in another language must reproduce |
| `vendor-wire/` | the vendor conversation: the coverage ledger's write half, the pace, and the one HTTP client that talks to a data vendor — a send consumes a permit that only a written attempt row hands out |
| `news-provider/` | the news skeleton over it: the adapter trait, the driver that opens and closes every slot, and the conformance checks an adapter runs. It holds no HTTP client and re-exports `vendor-wire` |
| `providers/` | one crate per vendor adapter, and two crates of a vendor's facts: `sec-edgar`, what is true of SEC's host for every caller, and `massive`, what is true of the price vendor's host for its one caller. Each declares no HTTP dependency at all |
| `vault-core/` | store mechanics every archive needs, whatever it stores: the blob store and its verify walk, the lease, the one SQLite opener, the log copy and the backup's pack. It depends on no other crate of this repository |
| `services/newsvault/` | the archive: the commit log, the coverage reader and the segment export, in Rust |
| `services/filingvault/` | the filings context: which annual reports SEC lists per index day, with an attempt row for every call and `ledger check` over days |
| `services/marketvault/` | the market context: which sessions' daily bars the price vendor served, with an attempt row for every call and a committed session calendar. No command prints a price. On the VPS since 2026-12-31, 489 sessions held (`docs/design/architecture.md` §13.8) |
| `services/modelgate/` | the only exit to a language model: `decide` calls behind an attempt ledger, a cost cap and a pinned build, and the record-only `shadow run`. Nothing has been sent to a model |
| `snapshot-contract/` | the Snapshot contract `vault` hands `derive`: the column list, the manifest, the visibility predicate every reader of stored times calls, the writer and the validator `newsvault cut` runs before it renames a cut into place |
| `panel-contract/` | the panel manifest contract: the shape the statistics tier may read, and the validator that refuses a row count that is really a product |
| `repo-invariants/` | the one invariant that is a property of the repository rather than of a crate |

`docs/design/architecture.md` is the contract layer: what crosses each service boundary, in what
shape, and — in its §8 — the single place each invariant is enforced. That table's status column is
the only count of which invariants are enforced and which are not yet, and every enforced one states
its ceiling.

`docs/design/successor_system_design_2026_11_11.md` is the document to read before changing anything
here. It carries eighteen numbered requirements, each paired with the measurement that forced it,
and it names the decisions that are still open rather than writing around them.

`docs/inherited/paradigm_failures_postmortem.md` is the more useful of the two inherited documents:
eleven strategy paradigms that were tried and closed, with what each cost and what of it was worth
keeping. It is here so this project is not free to repeat them.

## Running the archive reader

```
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --no-fail-fast          # 273 tests, plus three compile_fail doc tests and their controls
cargo run -p newsvault -- day 2026-07-01 --lake <path-to-lake> --format json
cargo run -p newsvault -- ledger --at 2026-07-31T00:00:00Z --from 2026-07-01 --to 2026-07-30 --check
cargo run -p newsvault -- publish --at 2026-07-31T00:00:00Z
cargo run -p newsvault -- items --at 2026-07-31T00:00:00Z --per-story latest
cargo run -p newsvault -- schema           # machine-readable description of the command tree
python3 probes/newsvault_parity.py         # a second reading of the same rules, compared field by field
```

The last one needs `pandas` and `pyarrow` and a built binary, and it is the only thing here that is
not run by CI. Why a second implementation of the reading rules is kept, and what its digests do and
do not prove: `probes/newsvault_parity/PREREGISTRATION.md`.

## Running a collection

Three commands fetch from a vendor and write what came back to the store:

- `collect`: items, attempt rows, blobs and a run envelope. Every input it reads is a file whose
  digest the run envelope names, so a second reader can reproduce what the run filtered by.
- `robots refresh`: attempt rows, `robots` rows, blobs, a run envelope and pace files; never the
  hosts file.
- `roster fetch`: SEC's daily company file as received, after SEC's robots.txt, under attempt rows
  of its own; no item rows. `roster show --at` names the copy current at an instant.
- Each takes `--pace-root`, an existing absolute directory whose `pace/` holds the pace files of
  every command that sends; without it, the store. Where it is mounted and why:
  `docs/design/architecture.md` §12.2.
- An open-web `collect`, dry run included, is refused `robots_unverified` (exit 4) until a
  `robots refresh` without `--dry-run` has ledgered a fetch of each admitted host matching its pin.

`BELLWETHER_SEC_CONTACT` (edgar_press) and `BELLWETHER_FEED_CONTACT` (open_web_wires) carry the
contact address the User-Agent sends; each is substituted inside the one HTTP client and reaches
no plan and no ledger row. One source per invocation; which files each source takes is
`newsvault schema --format=json`.

```
export BELLWETHER_SEC_CONTACT='bellwether <your address>'
cargo run -p newsvault -- collect --source edgar_press --window 2026-11-10 \
  --calendar <calendar.json> --listing <quarter index.json> \
  --roster <cik roster.json> --rules providers/edgar-press/rules/edgar-press.rules.json \
  --dry-run --format json
export BELLWETHER_FEED_CONTACT='bellwether-feed <your address>'
cargo run -p newsvault -- robots refresh --source open_web_wires \
  --hosts providers/open-web-feed/hosts/open_web_wires.hosts.json \
  --rules providers/open-web-feed/rules/open-web-feed.rules.json --format json
cargo run -p newsvault -- collect --source open_web_wires --window today \
  --hosts providers/open-web-feed/hosts/open_web_wires.hosts.json \
  --rules providers/open-web-feed/rules/open-web-feed.rules.json --dry-run --format json
cargo run -p newsvault -- roster fetch --dry-run --format json
cargo run -p newsvault -- roster show --at 2026-11-23T02:00:00Z --format json
```

`robots refresh` fetches each hosts-file row's robots.txt under the ledger and compares it with the
row's `robots` pin; it never writes the hosts file. Exit 1 means a pin differs.

`unwrap`, `expect` and `panic!` are denied by lint and `unsafe` is forbidden. The table is
`[workspace.lints]` in the root `Cargo.toml`, and each crate opts in with
`[lints] workspace = true`. What that floor does not cover is §8 row G1 of
`docs/design/architecture.md` (the stanza is opt-in) and row R5 (the forms and opt-outs it misses).

## Status

- Early.
- Of the five services named in the design, `vault` exists and `modelgate` has `decide` calls and a
  record-only shadow command (2026-11-23) that has sent nothing to a model. The other three have no code.
- The shadow's image, wrapper, unit, timer and alerts are written under `deploy/` and not installed
  (2026-11-23).
- The design is a draft with decisions still open, including which news vendor the archive is built
  on, and the handover criterion that, with build steps 3 and 6, decides when the predecessor may stop.
