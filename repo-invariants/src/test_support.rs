//! The seam's test door: `docs/design/architecture.md` section 13.7. `vendor-wire` hands other
//! crates' tests a `Wire` whose sleeper does not sleep through its `testing` modules, and one
//! attribute line per module keeps them out of a build without the feature. A text scan, because
//! row N1 reads manifests: it keeps the FEATURE off normal edges and never sees that line.

use std::path::{Path, PathBuf};

use crate::clocks::rust_files;
use crate::layout::MARKER;
use crate::{resolve_members, Member};

const SEAM_CRATE: &str = "vendor-wire";
const ROW: &str = "docs/design/architecture.md section 13.7";
/// How a test module of the seam is made public, matched as whole words on a code line.
pub const DOOR: &str = "pub mod testing";
/// The one line allowed directly above a [`DOOR`].
pub const DOOR_CFG: &str = "#[cfg(any(test, feature = \"loopback-only\"))]";
/// The file of `Wire`, whose constructor with a replaceable sleeper stays inside the crate.
const WIRE_FILE: &str = "wire.rs";
const CONSTRUCTOR: &str = "fn with_sleeper";
const CONSTRUCTOR_IN_CRATE: &str = "pub(crate) fn with_sleeper";

/// One [`DOOR`] line, as the scan found it.
#[derive(Debug, PartialEq, Eq)]
pub struct Door {
    /// Path relative to the workspace root, spelled with `/`.
    pub file: String,
    /// 1-indexed, as an editor counts.
    pub line: usize,
    /// Whether the line above it is exactly [`DOOR_CFG`], indentation apart.
    pub guarded: bool,
}

/// One [`CONSTRUCTOR`] declaration above [`WIRE_FILE`]'s test marker.
#[derive(Debug, PartialEq, Eq)]
pub struct Constructor {
    pub line: usize,
    /// Whether it is declared [`CONSTRUCTOR_IN_CRATE`].
    pub in_crate: bool,
}

/// The line with any `//` comment cut off; `sinks::code_of` names what that misreads.
fn code_of(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

/// Whether `code` holds `words` with no identifier letter after them, so a longer name is no match.
fn declares(code: &str, words: &str) -> bool {
    code.split(words)
        .skip(1)
        .any(|rest| !rest.starts_with(|next: char| next.is_alphanumeric() || next == '_'))
}

fn seam_src(root: &Path, members: &[Member]) -> Result<PathBuf, String> {
    members
        .iter()
        .find(|member| member.path == SEAM_CRATE)
        .map(|member| root.join(&member.path).join("src"))
        .ok_or_else(|| format!("no workspace member is at `{SEAM_CRATE}`"))
}

fn read(file: &Path) -> Result<String, String> {
    std::fs::read_to_string(file)
        .map_err(|why| format!("{} could not be read: {why}", file.display()))
}

/// Every [`DOOR`] line under the seam's `src`, guarded or not, in file order.
pub fn doors(root: &Path, members: &[Member]) -> Result<Vec<Door>, String> {
    let mut found = Vec::new();
    for file in rust_files(&seam_src(root, members)?)? {
        let text = read(&file)?;
        let mut above = "";
        for (index, line) in text.lines().enumerate() {
            if declares(code_of(line), DOOR) {
                found.push(Door {
                    file: file
                        .strip_prefix(root)
                        .unwrap_or(&file)
                        .to_string_lossy()
                        .replace('\\', "/"),
                    line: index + 1,
                    guarded: above.trim() == DOOR_CFG,
                });
            }
            above = line;
        }
    }
    Ok(found)
}

/// Every [`CONSTRUCTOR`] declared in [`WIRE_FILE`] before its first test marker. The door's own
/// function of that name sits below the marker and is public there.
pub fn sleeper_constructors(root: &Path, members: &[Member]) -> Result<Vec<Constructor>, String> {
    let text = read(&seam_src(root, members)?.join(WIRE_FILE))?;
    Ok(text
        .lines()
        .take_while(|line| line.trim_start() != MARKER)
        .enumerate()
        .filter(|(_, line)| declares(code_of(line), CONSTRUCTOR))
        .map(|(index, line)| Constructor {
            line: index + 1,
            in_crate: line.trim_start().starts_with(CONSTRUCTOR_IN_CRATE),
        })
        .collect())
}

/// The check: `None` when every [`DOOR`] of the seam sits directly under [`DOOR_CFG`] and the
/// sleeper constructor is there and stays in the crate. A seam with no constructor to read is a
/// failure: a scan that read nothing found nothing.
pub fn test_door_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let scan = || -> Result<Vec<String>, String> {
        let members = resolve_members(root_manifest)?;
        let wire = format!("{SEAM_CRATE}/src/{WIRE_FILE}");
        let mut problems: Vec<String> = doors(root, &members)?
            .iter()
            .filter(|door| !door.guarded)
            .map(|door| {
                format!(
                    "    * {}:{} declares `{DOOR}` and the line above it is not `{DOOR_CFG}`",
                    door.file, door.line
                )
            })
            .collect();
        let constructors = sleeper_constructors(root, &members)?;
        if constructors.is_empty() {
            problems.push(format!(
                "    * {wire} declares no `{CONSTRUCTOR}` above its `{MARKER}` line"
            ));
        }
        for constructor in constructors.iter().filter(|found| !found.in_crate) {
            problems.push(format!(
                "    * {wire}:{} declares `{CONSTRUCTOR}` and not as `{CONSTRUCTOR_IN_CRATE}`",
                constructor.line
            ));
        }
        Ok(problems)
    };
    match scan() {
        Err(why) => Some(format!("{why}\n\nThe invariant is {ROW}.\n")),
        Ok(problems) if problems.is_empty() => None,
        Ok(problems) => Some(format!(
            concat!(
                "The seam's test door is open outside its tests. {} problem(s):\n\n{}\n\n",
                "Why this matters: the `testing` modules of `{}` build a `Wire` over a sleeper ",
                "that does not\nsleep. Row N1 keeps the feature off every normal edge and reads no ",
                "source line, so with the\nattribute gone or widened, or the constructor public, a ",
                "release build offers an unpaced\n`Wire` while fmt, clippy and the suite stay green ",
                "(measured 2026-12-27). A TEXT scan: a test\nmodule under another name is not seen, ",
                "and neither is production code that calls the door,\nwhich only a build without ",
                "the feature refuses. The invariant is {}.\n",
            ),
            problems.len(),
            problems.join("\n"),
            SEAM_CRATE,
            ROW,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const SEAM_AND_NEWS: &str =
        "[workspace]\nmembers = [\"vendor-wire\", \"news-provider\"]\nresolver = \"2\"\n";
    /// Written out, never built from [`DOOR_CFG`]: a changed constant must not change the fixture.
    const GUARDED_DOOR: &str = "#[cfg(any(test, feature = \"loopback-only\"))]\npub mod testing {\n    pub fn with_sleeper() {}\n}\n";
    const IN_CRATE: &str = "impl Wire {\n    pub(crate) fn with_sleeper() {}\n}\n";

    /// A `wire.rs` of the real one's shape: the constructor, the test marker, the door below it.
    fn wire_file(constructor: &str) -> String {
        format!("{constructor}{MARKER}\nmod tests {{}}\n{GUARDED_DOOR}")
    }

    /// The seam with a clean `wire.rs`, and the news skeleton beside it.
    fn seam() -> Tree {
        let tree = Tree::new(SEAM_AND_NEWS)
            .crate_at("vendor-wire", &manifest("vendor-wire", INHERITS))
            .crate_at("news-provider", &manifest("news-provider", INHERITS));
        tree.write("vendor-wire/src/wire.rs", &wire_file(IN_CRATE));
        tree
    }

    /// Section 13.7 over this workspace. Mutations 2026-12-27, each red here: the cfg line above
    /// `testing` deleted, then given a third term, in `clock.rs`, in `ledger.rs` and in `wire.rs`
    /// of `vendor-wire/src`, one at a time; `Wire::with_sleeper` made `pub`.
    #[test]
    fn the_seams_testing_modules_sit_under_loopback_only_and_with_sleeper_stays_in_the_crate() {
        let failure = test_door_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    /// The gate's reach, asserted, so the test above is not green over nothing. Mutation
    /// 2026-12-27, `testing` renamed `test_kit` in `vendor-wire/src/clock.rs`: red here alone.
    #[test]
    fn the_scan_reads_three_testing_modules_and_one_sleeper_constructor_in_the_seam() {
        let manifest = root_manifest();
        let root = manifest.parent().unwrap_or(Path::new("."));
        let read = resolve_members(&manifest).and_then(|members| {
            Ok((
                doors(root, &members)?,
                sleeper_constructors(root, &members)?,
            ))
        });
        let (doors, constructors) = read.unwrap_or_default();
        let files: Vec<&str> = doors.iter().map(|door| door.file.as_str()).collect();
        assert_eq!(
            (files, constructors.len()),
            (
                vec![
                    "vendor-wire/src/clock.rs",
                    "vendor-wire/src/ledger.rs",
                    "vendor-wire/src/wire.rs"
                ],
                1
            )
        );
    }

    /// Mutation 2026-12-27, `guarded` always true: red here.
    #[test]
    fn a_testing_module_whose_line_above_is_not_the_exact_cfg_is_named_and_a_guarded_one_is_not() {
        let tree = seam();
        tree.write(
            "vendor-wire/src/clock.rs",
            "/// The test clocks.\npub mod testing {}\n",
        );
        tree.write(
            "vendor-wire/src/ledger.rs",
            "#[cfg(any(test, feature = \"loopback-only\", debug_assertions))]\npub mod testing {}\n",
        );
        tree.write(
            "vendor-wire/src/robots.rs",
            "#[cfg(any(test, feature = \"loopback-only\"))]\n\n    pub mod testing;\n",
        );
        tree.write("vendor-wire/src/budget/pace.rs", "pub mod testing{}\n");
        tree.write(
            "vendor-wire/src/contact.rs",
            "// pub mod testing {}\npub mod testing_notes {}\npub(crate) mod testing {}\n",
        );
        tree.write("news-provider/src/queue.rs", "pub mod testing {}\n");
        let failure = test_door_failure(&tree.root_manifest()).unwrap_or_default();
        let named = [
            "vendor-wire/src/clock.rs:2 declares",
            "vendor-wire/src/ledger.rs:2 declares",
            "vendor-wire/src/robots.rs:3 declares",
            "vendor-wire/src/budget/pace.rs:1 declares",
        ]
        .map(|place| failure.contains(place));
        let not_named = ["wire.rs", "contact.rs", "news-provider"].map(|at| failure.contains(at));
        assert_eq!(
            (named, not_named, failure.contains("4 problem(s)")),
            ([true; 4], [false; 3], true),
            "{failure}"
        );
    }

    /// Mutation 2026-12-27, `in_crate` always true: red here.
    #[test]
    fn a_public_sleeper_constructor_above_the_test_marker_is_named_and_the_door_below_it_is_not() {
        let tree = seam();
        tree.write(
            "vendor-wire/src/wire.rs",
            &wire_file("impl Wire {\n    pub fn with_sleeper() {}\n}\n"),
        );
        let failure = test_door_failure(&tree.root_manifest()).unwrap_or_default();
        assert_eq!(
            (
                failure.contains("vendor-wire/src/wire.rs:2 declares `fn with_sleeper`"),
                failure.contains("1 problem(s)"),
            ),
            (true, true),
            "{failure}"
        );
    }

    /// Mutation 2026-12-27, the empty-constructors problem removed: red here.
    #[test]
    fn a_seam_with_no_sleeper_constructor_or_no_seam_at_all_fails_and_a_clean_one_passes() {
        let renamed = seam();
        renamed.write(
            "vendor-wire/src/wire.rs",
            &wire_file("impl Wire {\n    pub fn with_sleepers() {}\n}\n"),
        );
        let absent = Tree::new("[workspace]\nmembers = [\"news-provider\"]\nresolver = \"2\"\n")
            .crate_at("news-provider", &manifest("news-provider", INHERITS));
        let [renamed, absent] = [renamed, absent]
            .map(|tree| test_door_failure(&tree.root_manifest()).unwrap_or_default());
        assert_eq!(
            (
                test_door_failure(&seam().root_manifest()),
                renamed.contains("declares no `fn with_sleeper` above its"),
                absent.contains("no workspace member is at `vendor-wire`"),
            ),
            (None, true, true),
            "{renamed}\n{absent}"
        );
    }
}
