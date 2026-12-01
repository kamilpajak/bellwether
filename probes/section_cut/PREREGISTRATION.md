# Section cut: structural checks (option C), registered 2026-12-01

Written 2026-12-01, before any run of the checks over a stored filing. Owner decision 2026-12-01:
option C is built in step 15; option A (two model labellers) is step 15b, after the fill. Design:
`docs/design/architecture.md` §12.4.

## What is counted

- Every `sections` row under one `extract_version` whose filing's lowest CIK is in the working pool.
- No label, no model call, no threshold. The counts never set `cut_trust`: it stays `unmeasured`.
- Reported per (`extract_version`, form, method). Refusals with no method go under `method: null`.

## The working pool

| item | value |
|---|---|
| member | a filer whose CIK, decimal with no leading zero, has a sha256 that is 0 or 1 modulo 10, read as one big-endian number |
| share | about 20% of filers |
| why | the checks and the step 15b trial read the pool; the step 15b test set is drawn outside it, so no rule is tuned on a test document |
| probe 1's 50 CIKs | not in the tree, so not added; step 15b excludes them from its test set |

## The checks

| id | passes when | number |
|---|---|---|
| C1 | the first rendered line at or after the start heads the section's item, and is not inside a contents cluster | a cluster: a run of lines of at most 15 words naming at least 8 distinct items; the run ends at a longer line or before a line naming an item it already named |
| C2 | no line heading another item among the lines of the section's first 200 words | 200 words |
| C3 | the first line at or after the end heads an item of the rule's `next` list | `filing-contract/section.rules`: 10-K `1a 1b 1c 2`; 20-F `4a 5` |
| C4 | no line inside the section heads another item | — |
| C5 | both methods place a span, and both ends lie within 200 bytes of each other | 200 bytes; `not_applicable` when one method places none |
| C6 | — (published only) | quantiles 0, 10, 50, 90, 100 of words, and of words per mille of the document's words |
| C7 | — (flagged only) | the filer's next non-amendment cut, by period, holds 1/2 to 2 times the words, ends included |

- A line heads an item when it has at most 15 words and starts `Item` or `Items`, a space, then 1 or 2 digits and at most one letter.
- The lines come from `services/filingvault/src/render.rs`, written apart from the cut's tokenizer (§8 row FV10).

## What a result means

- C1 to C4 failing on a cut is a suspected wrong cut, to be read by hand. It is not a measured error rate.
- C1, C3 and C5 pass by construction on many `heading` cuts, because the cut's heading rule and these checks read the same kind of line. So they are read per method, and C5 is agreement inside one rules file, not independent evidence.
- C6 and C7 are for reading. No number is attached to them.

## How it runs

- On the store's host, read-only, at a new `extract_version` or after the fill:
  `filingvault sections check --store <store> --trust filing-contract/cut-trust.json --preregistration probes/section_cut/PREREGISTRATION.md --format json`
- Its stdout is the whole trust file, this version's rows replaced. It is committed as `filing-contract/cut-trust.json`.
- Exit 1: the pool holds no row under this version; the file is printed unchanged.
- The rows hold counts only. No filing text enters the repository.
