//! No committed fixture of the market context holds a vendor row:
//! `docs/design/architecture.md` section 8 row MV3. Every file under `tests/fixtures` of the two
//! crates that read the price vendor's answers is JSON, and every element of an array under a
//! `results` member holds at least one string, each starting with `ZZ`. Assumed, not checked:
//! no listed ticker starts with `ZZ`. A member with no `tests/fixtures` directory holds no
//! fixture; a scan that read no row at all is a failure.
//! Not seen: a row committed outside `results` or stripped of its strings, a value written in a
//! `.rs` file, and a fixture of any other crate.

use std::path::Path;

use crate::line_ends::{walk_files, HiddenFiles};
use crate::{resolve_members, Member};

/// The crates whose tests read the vendor's bodies: its facts crate and the market context.
pub const MARKET_CRATES: [&str; 2] = ["providers/massive", "services/marketvault"];
/// What every string of a synthetic row starts with.
pub const SYNTHETIC: &str = "ZZ";
const FIXTURES: &str = "tests/fixtures";
/// The member of the vendor's body that holds its rows (section 13.2).
const ROWS: &str = "results";
const ROW: &str = "docs/design/architecture.md section 8 row MV3";

fn strings_of<'a>(value: &'a serde_json::Value, found: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(text) => found.push(text),
        serde_json::Value::Array(items) => items.iter().for_each(|item| strings_of(item, found)),
        serde_json::Value::Object(members) => {
            members
                .values()
                .for_each(|member| strings_of(member, found));
        }
        _ => {}
    }
}

/// What is wrong with each row of every `results` array anywhere in `value`, and how many
/// rows were read.
fn row_problems(value: &serde_json::Value, problems: &mut Vec<String>, read: &mut usize) {
    match value {
        serde_json::Value::Array(items) => items
            .iter()
            .for_each(|item| row_problems(item, problems, read)),
        serde_json::Value::Object(members) => {
            for (name, member) in members {
                if let (ROWS, serde_json::Value::Array(rows)) = (name.as_str(), member) {
                    *read += rows.len();
                    for (index, row) in rows.iter().enumerate() {
                        let mut strings = Vec::new();
                        strings_of(row, &mut strings);
                        if strings.is_empty() {
                            problems.push(format!("row {index} holds no string"));
                        } else if !strings.iter().all(|text| text.starts_with(SYNTHETIC)) {
                            problems.push(format!(
                                "row {index} holds a string that does not start with {SYNTHETIC}"
                            ));
                        }
                    }
                }
                row_problems(member, problems, read);
            }
        }
        _ => {}
    }
}

/// `file: problem` for every fixture of [`MARKET_CRATES`], and how many rows were read. `Err`
/// when one of the crates is no member.
pub fn fixture_problems(root: &Path, members: &[Member]) -> Result<(Vec<String>, usize), String> {
    let (mut problems, mut read) = (Vec::new(), 0);
    for market in MARKET_CRATES {
        if !members.iter().any(|member| member.path == market) {
            return Err(format!("no workspace member is at `{market}`"));
        }
        let fixtures = root.join(market).join(FIXTURES);
        if !fixtures.is_dir() {
            continue;
        }
        for relative in walk_files(&fixtures, HiddenFiles::Listed)? {
            let file = format!("{market}/{FIXTURES}/{relative}");
            let bytes = std::fs::read(fixtures.join(&relative))
                .map_err(|why| format!("{file} could not be read: {why}"))?;
            match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Err(_) => problems.push(format!("{file}: is not JSON")),
                Ok(value) => {
                    let mut found = Vec::new();
                    row_problems(&value, &mut found, &mut read);
                    problems.extend(
                        found
                            .into_iter()
                            .map(|problem| format!("{file}: {problem}")),
                    );
                }
            }
        }
    }
    Ok((problems, read))
}

/// The check: `None` when at least one row was read and no fixture holds a problem.
pub fn market_fixture_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let scan = resolve_members(root_manifest).and_then(|members| fixture_problems(root, &members));
    let problems = match scan {
        Err(why) => vec![why],
        Ok((mut problems, 0)) => {
            problems.push(format!(
                "no `{ROWS}` row under `{FIXTURES}` of `{}` was read",
                MARKET_CRATES.join("` or `")
            ));
            problems
        }
        Ok((problems, _)) => problems,
    };
    (!problems.is_empty()).then(|| {
        format!(
            concat!(
                "A fixture of the market context is not synthetic. {} problem(s):\n\n{}\n\n",
                "Why this matters: this repository is public and the vendor's terms forbid ",
                "publishing a price,\na volume or a return of a single stock. A fixture is built ",
                "by hand: every row named `{}…`,\nno number taken from an answer. The invariant ",
                "is {}.\n",
            ),
            problems.len(),
            problems
                .iter()
                .map(|problem| format!("    * {problem}"))
                .collect::<Vec<String>>()
                .join("\n"),
            SYNTHETIC,
            ROW,
        )
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const BOTH: &str = "[workspace]\nmembers = [\"providers/massive\", \
         \"services/marketvault\"]\nresolver = \"2\"\n";
    const MASSIVE_FIXTURE: &str = "providers/massive/tests/fixtures/a.json";
    const MARKET_FIXTURE: &str = "services/marketvault/tests/fixtures/deep/b.json";

    fn both() -> Tree {
        Tree::new(BOTH)
            .crate_at("providers/massive", &manifest("massive", INHERITS))
            .crate_at("services/marketvault", &manifest("marketvault", INHERITS))
    }

    /// Section 8 row MV3's fixture clause over this workspace. Mutations 2026-12-28, each red here: a row of
    /// `providers/massive/tests/fixtures/grouped_daily.3rows.json` renamed `AB1`; a row's name
    /// removed; the file made no JSON; the file removed.
    #[test]
    fn the_committed_market_fixtures_hold_only_rows_named_zz() {
        let failure = market_fixture_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    /// Mutations 2026-12-28, each red here: the prefix check made always true, or true of a row
    /// one of whose strings starts with `ZZ`; a row with no string accepted; either crate dropped
    /// from `MARKET_CRATES`; a `results` array below the top level not read.
    #[test]
    fn a_results_row_with_a_string_that_does_not_start_zz_or_with_no_string_is_named() {
        let tree = both();
        tree.write(
            MASSIVE_FIXTURE,
            r#"{"results": [{"T": "ZZA", "c": 1}, {"T": "AB1", "c": 1}, {"T": "ZZB", "x": "AB"}]}"#,
        );
        tree.write(
            MARKET_FIXTURE,
            r#"[{"body": {"results": [{"T": "ZZA"}, {"c": 1}]}}]"#,
        );
        let failure = market_fixture_failure(&tree.root_manifest()).expect("expected a failure");
        let named = [
            format!("{MASSIVE_FIXTURE}: row 1 holds a string that does not start with ZZ"),
            format!("{MASSIVE_FIXTURE}: row 2 holds a string that does not start with ZZ"),
            format!("{MARKET_FIXTURE}: row 1 holds no string"),
        ]
        .map(|problem| failure.contains(&problem));
        assert_eq!(
            (
                named,
                failure.contains("row 0"),
                failure.contains("3 problem(s)")
            ),
            ([true; 3], false, true),
            "{failure}"
        );
    }

    /// A scan that read no row found nothing: no fixture at all, a fixture with no `results`
    /// row, and a crate that is no member, each fail. Mutations 2026-12-28, each red here: a file
    /// that is no JSON skipped; a scan of no row passing; a crate that is no member skipped.
    #[test]
    fn a_fixture_that_is_no_json_and_a_tree_holding_no_fixture_fail() {
        let unread = both();
        unread.write(MASSIVE_FIXTURE, "T,o,h,l,c\n");
        let rowless = both();
        rowless.write(MASSIVE_FIXTURE, r#"{"status": "ZZ", "results": []}"#);
        let one = Tree::new("[workspace]\nmembers = [\"providers/massive\"]\nresolver = \"2\"\n")
            .crate_at("providers/massive", &manifest("massive", INHERITS));
        let clean = both();
        clean.write(MARKET_FIXTURE, r#"{"results": [{"T": "ZZA"}]}"#);
        let [unread, none, rowless, one] = [unread, both(), rowless, one]
            .map(|tree| market_fixture_failure(&tree.root_manifest()).unwrap_or_default());
        assert_eq!(
            (
                unread.contains(&format!("{MASSIVE_FIXTURE}: is not JSON")),
                [&none, &rowless].map(|failure| failure.contains("no `results` row under")),
                one.contains("no workspace member is at `services/marketvault`"),
                market_fixture_failure(&clean.root_manifest()),
            ),
            (true, [true; 2], true, None),
            "{unread}\n{none}\n{rowless}\n{one}"
        );
    }
}
