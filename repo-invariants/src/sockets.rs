//! The no-socket scan: `docs/design/architecture.md` section 8 row FV1. The store core, the
//! filing contract, the filings context, the market context and its vendor's facts crate name the
//! standard library's socket module nowhere. A
//! text scan over CODE lines of every `.rs` file below each, build scripts and `tests/` included,
//! because the module is reached with no manifest line: rows FV1 and R4 read manifests only.

use std::path::Path;

use crate::clients::{FILING_CONTRACT, STORE_CORE};
use crate::clocks::rust_files;
use crate::resolve_members;

/// The path segment of `std::net` and of `std::os::unix::net`, matched as a whole word.
pub const SOCKET_MODULE: &str = "net";
const ROW: &str = "docs/design/architecture.md section 8 row FV1";
/// The filings context: it sends through `vendor-wire`'s `Wire` alone, and `filings show`
/// sends nothing (section 12.5).
pub const FILINGS_CONTEXT: &str = "services/filingvault";
/// The market context and its vendor's facts crate: the first sends through the seam alone, the
/// second sends nothing (section 13.6).
pub const MARKET_CONTEXT: &str = "services/marketvault";
pub const MARKET_VENDOR: &str = "providers/massive";
/// The members that open no socket: store mechanics, pure functions over stored bytes, a vendor's
/// facts, and the contexts whose transport is the seam's.
pub const SOCKET_FREE: [&str; 5] = [
    STORE_CORE,
    FILING_CONTRACT,
    FILINGS_CONTEXT,
    MARKET_CONTEXT,
    MARKET_VENDOR,
];

/// One code line naming [`SOCKET_MODULE`], as the scan found it.
#[derive(Debug, PartialEq, Eq)]
pub struct SocketNamed {
    /// Path relative to the workspace root, spelled with `/`.
    pub file: String,
    /// 1-indexed, as an editor counts.
    pub line: usize,
}

/// The line with any `//` comment cut off; `sinks::code_of` names what that misreads.
fn code_of(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

fn names_the_module(line: &str) -> bool {
    code_of(line)
        .split(|letter: char| !(letter.is_alphanumeric() || letter == '_'))
        .any(|word| word == SOCKET_MODULE)
}

/// Every code line below a [`SOCKET_FREE`] member's directory naming [`SOCKET_MODULE`], test
/// modules included. `Err` when one is no member or holds no Rust file: a scan that read nothing
/// found nothing.
pub fn sockets_named(root: &Path, members: &[crate::Member]) -> Result<Vec<SocketNamed>, String> {
    let mut files = Vec::new();
    for free in SOCKET_FREE {
        let member = members
            .iter()
            .find(|member| member.path == free)
            .ok_or_else(|| format!("no workspace member is at `{free}`"))?;
        let held = rust_files(&root.join(&member.path))?;
        if held.is_empty() {
            return Err(format!("`{free}` holds no Rust file"));
        }
        files.extend(held);
    }
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file)
            .map_err(|why| format!("{} could not be read: {why}", file.display()))?;
        for (index, line) in text.lines().enumerate() {
            if names_the_module(line) {
                found.push(SocketNamed {
                    file: file
                        .strip_prefix(root)
                        .unwrap_or(&file)
                        .to_string_lossy()
                        .replace('\\', "/"),
                    line: index + 1,
                });
            }
        }
    }
    Ok(found)
}

/// The check: `None` when no code line of a [`SOCKET_FREE`] member names the socket module.
pub fn socket_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let found = resolve_members(root_manifest).and_then(|members| sockets_named(root, &members));
    match found {
        Err(why) => Some(format!("{why}\n\nThe invariant is {ROW}.\n")),
        Ok(found) if found.is_empty() => None,
        Ok(found) => Some(format!(
            concat!(
                "`{}` name the word `{}` on {} code line(s):\n\n{}\n\n",
                "Why this matters: the store core holds store mechanics, the filing contract ",
                "pure functions\nand each context sends through the seam, so no socket is ",
                "opened from any of them; transport is ",
                "`vendor-wire`'s. A TEXT scan of whole words: a ",
                "local so named is a finding too,\nand a socket reached through a dependency is ",
                "not seen. The invariant is {}.\n",
            ),
            SOCKET_FREE.join("` and `"),
            SOCKET_MODULE,
            found.len(),
            found
                .iter()
                .map(|named| format!("    * {}:{}", named.file, named.line))
                .collect::<Vec<String>>()
                .join("\n"),
            ROW,
        )),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const CORE_AND_SEAM: &str = "[workspace]\nmembers = [\"vault-core\", \"filing-contract\", \
         \"services/filingvault\", \"services/marketvault\", \"providers/massive\", \
         \"vendor-wire\"]\nresolver = \"2\"\n";
    /// Written out, never built from [`SOCKET_MODULE`]: a changed constant must not change the
    /// fixture. Lines 1 to 3 are findings; 4 is a comment and 5 holds longer words only.
    const FIVE_LINES: &str = "use std::net::TcpStream;\n\
        use std::{fs, net};\n\
        use std::os::unix::net::UnixStream;\n\
        // std::net in a comment\n\
        fn f(network: u8) -> u8 { network } // and the internet\n";

    fn core_and_seam() -> Tree {
        Tree::new(CORE_AND_SEAM)
            .crate_at("vault-core", &manifest("vault-core", INHERITS))
            .crate_at("filing-contract", &manifest("filing-contract", INHERITS))
            .crate_at("services/filingvault", &manifest("filingvault", INHERITS))
            .crate_at("services/marketvault", &manifest("marketvault", INHERITS))
            .crate_at("providers/massive", &manifest("massive", INHERITS))
            .crate_at("vendor-wire", &manifest("vendor-wire", INHERITS))
    }

    /// §8 row FV1's socket clause over this workspace. Mutations 2026-11-25, each red here:
    /// `use std::net::TcpStream;` in `vault-core/src/lib.rs`, in a new `vault-core/build.rs` and
    /// in a new `vault-core/tests/wire.rs`; `use std::{fs, net};` in `vault-core/src/lease.rs`;
    /// `std::os::unix::net::UnixStream` in a function of `sqlite.rs`. Mutations 2026-12-28, each
    /// red here: the socket module named in `services/marketvault/src/plan.rs`, in
    /// `services/marketvault/tests/pace.rs` and in `providers/massive/src/lib.rs`.
    #[test]
    fn no_socket_free_member_names_the_socket_module_on_a_code_line() {
        let failure = socket_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    /// Mutations 2026-12-28, each red here: `SOCKET_FREE` without `services/marketvault`, without
    /// `providers/massive`.
    #[test]
    fn each_spelling_of_the_socket_module_is_seen_and_a_comment_or_a_longer_word_is_not() {
        let tree = core_and_seam();
        tree.write("vault-core/src/wire.rs", FIVE_LINES);
        tree.write("vendor-wire/src/wire.rs", FIVE_LINES);
        tree.write("vault-core/build.rs", FIVE_LINES);
        tree.write("vault-core/tests/wire.rs", FIVE_LINES);
        tree.write("filing-contract/src/manifest/mod.rs", FIVE_LINES);
        tree.write("services/filingvault/src/show.rs", FIVE_LINES);
        tree.write("services/marketvault/tests/pace.rs", FIVE_LINES);
        tree.write("providers/massive/src/lib.rs", FIVE_LINES);
        let failure = socket_failure(&tree.root_manifest()).expect("expected a failure");
        let named = [1, 2, 3, 4, 5].map(|line| failure.contains(&format!("src/wire.rs:{line}")));
        let outside_src = [
            "vault-core/build.rs:1",
            "vault-core/tests/wire.rs:1",
            "filing-contract/src/manifest/mod.rs:3",
            "services/filingvault/src/show.rs:2",
            "services/marketvault/tests/pace.rs:1",
            "providers/massive/src/lib.rs:3",
        ]
        .map(|place| failure.contains(place));
        assert_eq!(
            (named, outside_src, failure.contains("vendor-wire/src")),
            ([true, true, true, false, false], [true; 6], false),
            "{failure}"
        );
    }

    #[test]
    fn a_workspace_whose_store_core_is_absent_is_a_failure_and_a_clean_one_passes() {
        let clean = core_and_seam();
        let absent = Tree::new("[workspace]\nmembers = [\"vendor-wire\"]\nresolver = \"2\"\n")
            .crate_at("vendor-wire", &manifest("vendor-wire", INHERITS));
        let failure = socket_failure(&absent.root_manifest()).unwrap_or_default();
        assert_eq!(
            (
                socket_failure(&clean.root_manifest()),
                failure.contains("no workspace member is at")
            ),
            (None, true),
            "{failure}"
        );
    }
}
