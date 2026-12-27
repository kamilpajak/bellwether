//! The conversation core names none of the eight news fields that left its request and its
//! `Opened` event: `docs/design/architecture.md` section 13.7, PR 2. A text scan of every code
//! line under `vendor-wire/src`, test modules included, because a field put back on either type
//! compiles and every other gate stays green.
//! Not covered: `Counts.listing_unusable` and `Counts.robots_disallowed`. They stay in the core
//! until one change moves them with `Counts.vendor_rows`, `Baseline` and `RequestPhase`; moved
//! alone they need a second channel at the close that the later change rewrites (that section's
//! "Rejected" and "Named debt").

use std::path::Path;

use crate::clocks::rust_files;
use crate::{resolve_members, Member};

const SEAM_CRATE: &str = "vendor-wire";
const ROW: &str = "docs/design/architecture.md section 13.7";
/// The eight names, matched as whole words on a code line.
pub const NEWS_FIELDS: [&str; 8] = [
    "universe_version",
    "listed_date",
    "names_ticker",
    "hosts_version",
    "extract_version",
    "story_id",
    "listed_by",
    "filter_params",
];
/// The two news names the scan does not look for: the module header says why.
pub const NOT_COVERED: [&str; 2] = ["listing_unusable", "robots_disallowed"];

/// One code line of the seam naming one of [`NEWS_FIELDS`].
#[derive(Debug, PartialEq, Eq)]
pub struct Named {
    /// Path relative to the workspace root, spelled with `/`.
    pub file: String,
    /// 1-indexed, as an editor counts.
    pub line: usize,
    pub field: &'static str,
}

/// The line with any `//` comment cut off; `sinks::code_of` names what that misreads.
fn code_of(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// Whether `code` holds `word` with no identifier letter on either side of it.
fn names(code: &str, word: &str) -> bool {
    code.match_indices(word).any(|(at, _)| {
        !code[..at].ends_with(is_word) && !code[at + word.len()..].starts_with(is_word)
    })
}

/// Every code line under the seam's `src` that names a news field, and the files read, each
/// relative to the workspace root.
pub fn news_fields(root: &Path, members: &[Member]) -> Result<(Vec<Named>, Vec<String>), String> {
    let src = members
        .iter()
        .find(|member| member.path == SEAM_CRATE)
        .map(|member| root.join(&member.path).join("src"))
        .ok_or_else(|| format!("no workspace member is at `{SEAM_CRATE}`"))?;
    let mut found = Vec::new();
    let mut read = Vec::new();
    for file in rust_files(&src)? {
        let text = std::fs::read_to_string(&file)
            .map_err(|why| format!("{} could not be read: {why}", file.display()))?;
        let name = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        for (index, line) in text.lines().enumerate() {
            for field in NEWS_FIELDS {
                if names(code_of(line), field) {
                    found.push(Named {
                        file: name.clone(),
                        line: index + 1,
                        field,
                    });
                }
            }
        }
        read.push(name);
    }
    Ok((found, read))
}

/// The check: `None` when no code line of the seam names one of [`NEWS_FIELDS`]. A seam with no
/// file to read is a failure: a scan that read nothing found nothing.
pub fn core_fields_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let scan = resolve_members(root_manifest).and_then(|members| news_fields(root, &members));
    let problems: Vec<String> = match scan {
        Err(why) => vec![format!("    * {why}")],
        Ok((_, read)) if read.is_empty() => {
            vec![format!(
                "    * `{SEAM_CRATE}/src` holds no `.rs` file to read"
            )]
        }
        Ok((found, _)) => found
            .iter()
            .map(|named| {
                format!(
                    "    * {}:{} names `{}`",
                    named.file, named.line, named.field
                )
            })
            .collect(),
    };
    (!problems.is_empty()).then(|| {
        format!(
            concat!(
                "The conversation core names a news field. {} problem(s):\n\n{}\n\n",
                "Why this matters: `{}` is linked by contexts that are not about news, and each ",
                "would fill\nsuch a field with a constant. The news part of a request lives in ",
                "`news_provider::request::Request`\nand that of an opening attempt in ",
                "`news_provider::Opening`. A TEXT scan of code lines: a news\nfield under another ",
                "name is not seen. Not covered: `{}` and `{}`, which `Counts` carries\nuntil one ",
                "change moves them with `Counts.vendor_rows`, `Baseline` and `RequestPhase`. ",
                "The invariant is {}.\n",
            ),
            problems.len(),
            problems.join("\n"),
            SEAM_CRATE,
            NOT_COVERED[0],
            NOT_COVERED[1],
            ROW,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const SEAM_ALONE: &str = "[workspace]\nmembers = [\"vendor-wire\"]\nresolver = \"2\"\n";

    fn failure_of(files: &[(&str, &str)]) -> String {
        let tree =
            Tree::new(SEAM_ALONE).crate_at("vendor-wire", &manifest("vendor-wire", INHERITS));
        for (file, body) in files {
            tree.write(&format!("vendor-wire/src/{file}"), body);
        }
        core_fields_failure(&tree.root_manifest()).unwrap_or_default()
    }

    fn failure_over(request: &str) -> String {
        failure_of(&[("request.rs", request)])
    }

    /// Section 13.7, PR 2, over this workspace. Mutations 2026-12-27, each red here: `pub
    /// listed_date: Option<String>,` added to `Request`; `story_id: Option<String>,` to `Opened`.
    #[test]
    fn the_conversation_core_names_none_of_the_eight_news_fields() {
        let failure = core_fields_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    /// The gate's reach, asserted, so the test above is not green over nothing: the two files
    /// that declare the request and the events are among those read.
    #[test]
    fn the_scan_reads_the_files_that_declare_the_core_request_and_its_events() {
        let manifest = root_manifest();
        let root = manifest.parent().unwrap_or(Path::new("."));
        let read = resolve_members(&manifest)
            .and_then(|members| news_fields(root, &members))
            .map(|(_, read)| read)
            .unwrap_or_default();
        let declares = |file: &str, item: &str| {
            read.iter().any(|name| name == file)
                && std::fs::read_to_string(root.join(file)).is_ok_and(|text| text.contains(item))
        };
        assert_eq!(
            (
                declares("vendor-wire/src/request.rs", "pub struct Request {"),
                declares("vendor-wire/src/ledger.rs", "pub enum AttemptEvent {"),
            ),
            (true, true),
            "{read:?}"
        );
    }

    /// The list, written a second time so a name dropped from [`NEWS_FIELDS`] is red here. The
    /// three names only `Opened` carried are also planted in the events' file, so a scan that
    /// lists `ledger.rs` and does not read it is red here too (section 13.7, mutation M8d).
    #[test]
    fn each_of_the_eight_names_on_a_code_line_is_named_with_its_line() {
        let eight = [
            "universe_version",
            "listed_date",
            "names_ticker",
            "hosts_version",
            "extract_version",
            "story_id",
            "listed_by",
            "filter_params",
        ];
        let on_opened = ["story_id", "listed_by", "filter_params"];
        let lines = |names: &[&str]| -> String {
            names
                .iter()
                .map(|field| format!("    pub {field}: u32,\n"))
                .collect()
        };
        let failure = failure_of(&[
            (
                "request.rs",
                &format!("pub struct Request {{\n{}}}\n", lines(&eight)),
            ),
            (
                "ledger.rs",
                &format!("pub struct Opened {{\n{}}}\n", lines(&on_opened)),
            ),
        ]);
        let named_in = |file: &str, names: &[&str]| -> Vec<bool> {
            names
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    failure.contains(&format!("{file}:{} names `{field}`", index + 2))
                })
                .collect()
        };
        assert_eq!(
            (
                named_in("request.rs", &eight),
                named_in("ledger.rs", &on_opened)
            ),
            (vec![true; eight.len()], vec![true; on_opened.len()]),
            "{failure}"
        );
    }

    /// The narrowing, held: a comment, a longer identifier and the two counts the core still
    /// carries are no finding.
    #[test]
    fn a_comment_a_longer_name_and_the_two_listing_counts_are_not_named() {
        let clean = concat!(
            "/// Not `filter_params`.\n",
            "pub struct Counts {\n",
            "    pub my_story_ids: u32, // story_id\n",
            "    pub listing_unusable: u32,\n",
            "    pub robots_disallowed: u32,\n",
            "}\n",
        );
        assert_eq!(failure_over(clean), "");
    }
}
