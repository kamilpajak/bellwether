//! The no-print scan: `docs/design/architecture.md` section 8 row MV3. No code line above the
//! test marker of a file under `src` of the four crates a vendor body passes through names a
//! print macro or one of the process's two streams, `main.rs` excepted. So `cli::render` is
//! the one writer, and the no-price test, which reads what `render` wrote, reads every byte.
//! Measured 2026-12-28: an `eprintln!` of the body in `collect.rs` left that test green.
//! Not seen: a stream reached under another name (a `use … as`, a function pointer, a device
//! file opened by path), a print inside a dependency, a file under `tests/`, and a target whose
//! source a manifest places outside `src`.

use std::path::Path;

use crate::clocks::rust_files;
use crate::resolve_members;
use crate::sockets::{MARKET_CONTEXT, MARKET_VENDOR};

/// The seam that receives a vendor's body, and the store's core, which writes it as a blob.
const SEAM: &str = "vendor-wire";
const CORE: &str = "vault-core";
/// The crates whose code is handed the vendor's bodies.
pub const PRINT_FREE: [&str; 4] = [MARKET_CONTEXT, MARKET_VENDOR, SEAM, CORE];
/// Each, called as a macro, writes to a process stream.
pub const PRINT_MACROS: [&str; 5] = ["print", "println", "eprint", "eprintln", "dbg"];
/// Each, called as a function, hands out a process stream.
pub const STREAMS: [&str; 2] = ["stdout", "stderr"];
/// The binary's entry: it takes the two streams and hands them to `cli::render`.
const ENTRY: &str = "main.rs";
const TEST_MARKER: &str = "#[cfg(test)]";
const ROW: &str = "docs/design/architecture.md section 8 row MV3";

/// One code line naming a print macro or a process stream, as the scan found it.
#[derive(Debug, PartialEq, Eq)]
pub struct PrintNamed {
    /// Path relative to the workspace root, spelled with `/`.
    pub file: String,
    /// 1-indexed, as an editor counts.
    pub line: usize,
    pub word: &'static str,
}

/// The line with any `//` comment cut off; `sinks::code_of` names what that misreads.
fn code_of(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

/// `word` as a whole word of `code` with `call` right after it.
fn calls(code: &str, word: &str, call: char) -> bool {
    let part_of_a_word = |letter: char| letter.is_alphanumeric() || letter == '_';
    code.match_indices(word).any(|(at, _)| {
        !code[..at].chars().next_back().is_some_and(part_of_a_word)
            && code[at + word.len()..].starts_with(call)
    })
}

/// The first print macro or stream a code line names.
fn named_on(line: &str) -> Option<&'static str> {
    let code = code_of(line);
    PRINT_MACROS
        .into_iter()
        .find(|word| calls(code, word, '!'))
        .or_else(|| STREAMS.into_iter().find(|word| calls(code, word, '(')))
}

/// Every such line above the test marker of each file under a [`PRINT_FREE`] member's `src`,
/// [`ENTRY`] excepted. `Err` when one is no member or has no `src`: a scan that read nothing
/// found nothing.
pub fn prints_named(root: &Path, members: &[crate::Member]) -> Result<Vec<PrintNamed>, String> {
    let mut found = Vec::new();
    for free in PRINT_FREE {
        let member = members
            .iter()
            .find(|member| member.path == free)
            .ok_or_else(|| format!("no workspace member is at `{free}`"))?;
        let src = root.join(&member.path).join("src");
        for file in rust_files(&src)? {
            if file == src.join(ENTRY) {
                continue;
            }
            let text = std::fs::read_to_string(&file)
                .map_err(|why| format!("{} could not be read: {why}", file.display()))?;
            let above = text.lines().take_while(|line| line.trim() != TEST_MARKER);
            for (index, line) in above.enumerate() {
                if let Some(word) = named_on(line) {
                    found.push(PrintNamed {
                        file: file
                            .strip_prefix(root)
                            .unwrap_or(&file)
                            .to_string_lossy()
                            .replace('\\', "/"),
                        line: index + 1,
                        word,
                    });
                }
            }
        }
    }
    Ok(found)
}

/// The check: `None` when no such line exists.
pub fn print_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let found = resolve_members(root_manifest).and_then(|members| prints_named(root, &members));
    match found {
        Err(why) => Some(format!("{why}\n\nThe invariant is {ROW}.\n")),
        Ok(found) if found.is_empty() => None,
        Ok(found) => Some(format!(
            concat!(
                "`{}` write to a process stream outside `cli::render` on {} code line(s):\n\n",
                "{}\n\nWhy this matters: these crates are handed the vendor's bodies, and the ",
                "licence forbids\nprinting a price, a volume or a return of a single stock. The ",
                "no-price test reads the two\nbuffers it hands to `cli::render`; a line printed ",
                "beside them reaches the terminal and the\njournal unread. A TEXT scan of `{}` ",
                "called as a macro and `{}` called as a function. The\ninvariant is {}.\n",
            ),
            PRINT_FREE.join("` and `"),
            found.len(),
            found
                .iter()
                .map(|named| format!("    * {}:{} names `{}`", named.file, named.line, named.word))
                .collect::<Vec<String>>()
                .join("\n"),
            PRINT_MACROS.join("`, `"),
            STREAMS.join("`, `"),
            ROW,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const FOUR_CRATES: &str = "[workspace]\nmembers = [\"services/marketvault\", \
         \"providers/massive\", \"vendor-wire\", \"vault-core\"]\nresolver = \"2\"\n";
    /// Written out, never built from the constants: a changed constant must not change the
    /// fixture. Lines 1 to 7 are findings; 8 is a comment, 9 holds longer words and a stream
    /// that is not called, and 11 is below the test marker, which shares a source line with 9
    /// because CI's size step counts every line that starts with the marker.
    const ELEVEN_LINES: &str = "fn a() { println!(\"{}\", 1); }\n\
        fn b() { eprintln!(\"{}\", 1); }\n\
        fn c() { print!(\"x\"); }\n\
        fn d() { eprint!(\"x\"); }\n\
        fn e(v: u8) -> u8 { dbg!(v) }\n\
        fn f() -> std::io::Stdout { std::io::stdout() }\n\
        fn g() -> std::io::Stderr { std::io::stderr() }\n\
        // println!(\"in a comment\") and std::io::stderr()\n\
        fn h(o: &mut dyn Write) { writeln!(o, \"stdout: one\").ok(); let _stderr = 0; }\n#[cfg(test)]\n\
        mod tests { fn i() { println!(\"in a test\"); } }\n";

    fn four_crates() -> Tree {
        Tree::new(FOUR_CRATES)
            .crate_at("services/marketvault", &manifest("marketvault", INHERITS))
            .crate_at("providers/massive", &manifest("massive", INHERITS))
            .crate_at("vendor-wire", &manifest("vendor-wire", INHERITS))
            .crate_at("vault-core", &manifest("vault-core", INHERITS))
    }

    /// §8 row MV3's stream clause over this workspace. Mutations 2026-12-28, each red here: an
    /// `eprintln!` of the body in `services/marketvault/src/collect.rs`, in
    /// `vendor-wire/src/wire.rs`, in `vault-core/src/blobs.rs`; `std::io::stderr()` written to
    /// in `providers/massive/src/lib.rs`.
    #[test]
    fn no_code_line_of_the_market_crates_names_a_print_macro_or_a_process_stream() {
        let failure = print_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    /// Mutations 2026-12-28, each red here: `PRINT_FREE` without `services/marketvault`, without
    /// `providers/massive`, without `vendor-wire`, without `vault-core`; `main.rs` scanned; the
    /// lines below the test marker scanned; a member that is absent skipped; a comment scanned;
    /// a longer word taken for the shorter; a subdirectory of `src` skipped.
    #[test]
    fn each_print_and_each_stream_is_seen_and_the_entry_a_test_module_and_a_comment_are_not() {
        let tree = four_crates();
        tree.write("services/marketvault/src/collect.rs", ELEVEN_LINES);
        tree.write("services/marketvault/src/sub/deep.rs", ELEVEN_LINES);
        tree.write("services/marketvault/src/main.rs", ELEVEN_LINES);
        tree.write("services/marketvault/tests/cli.rs", ELEVEN_LINES);
        tree.write("providers/massive/src/lib.rs", ELEVEN_LINES);
        tree.write("vendor-wire/src/wire.rs", ELEVEN_LINES);
        tree.write("vault-core/src/blobs.rs", ELEVEN_LINES);
        let failure = print_failure(&tree.root_manifest()).unwrap_or_default();
        let words = [
            "println", "eprintln", "print", "eprint", "dbg", "stdout", "stderr",
        ];
        let seen = |file: &str| {
            (1..=11)
                .map(|line| {
                    let word = words.get(line - 1).copied().unwrap_or("println");
                    failure.contains(&format!("{file}:{line} names `{word}`"))
                })
                .collect::<Vec<bool>>()
        };
        let findings = [
            true, true, true, true, true, true, true, false, false, false, false,
        ];
        let absent = Tree::new("[workspace]\nmembers = [\"vendor-wire\"]\nresolver = \"2\"\n")
            .crate_at("vendor-wire", &manifest("vendor-wire", INHERITS));
        assert_eq!(
            (
                [
                    "services/marketvault/src/collect.rs",
                    "services/marketvault/src/sub/deep.rs",
                    "providers/massive/src/lib.rs",
                    "vendor-wire/src/wire.rs",
                    "vault-core/src/blobs.rs",
                ]
                .map(seen),
                failure.contains("src/main.rs"),
                failure.contains("tests/cli.rs"),
                failure.contains("on 35 code line(s)"),
                print_failure(&four_crates().root_manifest()),
                print_failure(&absent.root_manifest())
                    .is_some_and(|why| why.contains("no workspace member is at")),
            ),
            (
                [(); 5].map(|()| findings.to_vec()),
                false,
                false,
                true,
                None,
                true
            ),
            "{failure}"
        );
    }
}
