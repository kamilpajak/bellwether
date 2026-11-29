//! The no-table scan: `docs/design/architecture.md` section 8 row FV1's SQL clause. No code line of
//! the store core's `src` above its test module names a table after a word of [`KEYWORDS`]: each
//! context reads and writes its own tables (section 12.1). A TEXT scan of one line at a time, so a
//! keyword in an error's text is a finding too, and a name that opens the next line is not seen.

use std::path::Path;

use crate::clients::STORE_CORE;
use crate::clocks::rust_files;
use crate::resolve_members;

/// The words SQL names a table after, matched case-sensitively as whole words.
pub const KEYWORDS: [&str; 7] = [
    "FROM",
    "INTO",
    "UPDATE",
    "TABLE",
    "JOIN",
    "ON",
    "REFERENCES",
];
/// SQLite's table-valued pragma functions, which name no table of a schema. `log_copy`'s size
/// query reads two, and a scan that sees none read nothing it should have.
pub const PRAGMA_PREFIX: &str = "pragma_";
/// The statement word whose call's arguments name a table: `PRAGMA table_info(blobs)`.
pub const PRAGMA: &str = "PRAGMA";
const QUOTES: [char; 6] = ['\\', '"', '\'', '`', '[', ']'];
const ROW: &str = "docs/design/architecture.md section 8 row FV1";
const TEST_MODULE: &str = "#[cfg(test)]";

/// One name after a keyword, as the scan found it.
#[derive(Debug, PartialEq, Eq)]
pub struct Named {
    /// Path relative to the workspace root, spelled with `/`.
    pub file: String,
    /// 1-indexed, as an editor counts.
    pub line: usize,
    pub table: String,
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// The line up to a `//` that opens a comment; one inside a string literal opens none.
fn code_of(line: &str) -> &str {
    let (mut quoted, mut escaped) = (false, false);
    for (at, letter) in line.char_indices() {
        match letter {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '/' if !quoted && line[at + 1..].starts_with('/') => return &line[..at],
            _ => {}
        }
    }
    line
}

fn is_name(name: &str) -> bool {
    name.starts_with(|letter: char| letter.is_alphabetic() || letter == '_')
}

/// Each name a call's comma list holds, its quotes dropped: `'blobs', main` is two.
fn arguments(inside: &str) -> Vec<String> {
    inside
        .split(',')
        .map(|argument| {
            let bare = argument.trim().trim_matches(QUOTES);
            bare.chars().take_while(|letter| is_word(*letter)).collect()
        })
        .filter(|name: &String| is_name(name))
        .collect()
}

/// The text after each whole-word `word` in `code` that a space follows.
fn after_each<'a>(code: &'a str, word: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    code.match_indices(word).filter_map(move |(at, _)| {
        let rest = &code[at + word.len()..];
        let whole = !code[..at].chars().next_back().is_some_and(is_word);
        (whole && rest.starts_with(char::is_whitespace)).then_some(rest)
    })
}

/// The names after one keyword: a comma list, each name's quotes and call parentheses dropped,
/// and the arguments of a `pragma_` call read as names too.
fn names_after(mut rest: &str) -> Vec<String> {
    let mut found = Vec::new();
    loop {
        let quoted = rest.trim_start().trim_start_matches(QUOTES);
        let name: String = quoted
            .chars()
            .take_while(|letter| is_word(*letter))
            .collect();
        if !is_name(&name) {
            return found;
        }
        let mut after = quoted[name.len()..].trim_start_matches(QUOTES).trim_start();
        let pragma = name.starts_with(PRAGMA_PREFIX);
        found.push(name);
        if let Some(call) = after.strip_prefix('(') {
            let (inside, tail) = call.split_once(')').unwrap_or((call, ""));
            if pragma {
                found.extend(arguments(inside));
            }
            after = tail.trim_start();
        }
        match after.strip_prefix(',') {
            Some(next) => rest = next,
            None => return found,
        }
    }
}

/// The names after a keyword and in a `PRAGMA` call on `line`, a `//` comment cut and the escapes
/// `\n`, `\t` and `\r` read as spaces, so a statement broken inside one string literal is whole.
fn tables_named(line: &str) -> Vec<String> {
    let code = code_of(line)
        .replace("\\n", "  ")
        .replace("\\t", "  ")
        .replace("\\r", "  ");
    let mut found = Vec::new();
    for keyword in KEYWORDS {
        found.extend(after_each(&code, keyword).flat_map(names_after));
    }
    for rest in after_each(&code, PRAGMA) {
        let named = rest
            .trim_start()
            .trim_start_matches(|letter| is_word(letter) || letter == '.');
        if let Some(call) = named.trim_start().strip_prefix('(') {
            found.extend(arguments(
                call.split_once(')').map_or(call, |(inside, _)| inside),
            ));
        }
    }
    found
}

/// Every name after a keyword on a line above the first test module of each `.rs` file under the
/// store core's `src`. `Err` when it is no member or `src` holds no Rust file.
pub fn tables_in_sql(root: &Path, members: &[crate::Member]) -> Result<Vec<Named>, String> {
    let member = members
        .iter()
        .find(|member| member.path == STORE_CORE)
        .ok_or_else(|| format!("no workspace member is at `{STORE_CORE}`"))?;
    let files = rust_files(&root.join(&member.path).join("src"))?;
    if files.is_empty() {
        return Err(format!("`{STORE_CORE}/src` holds no Rust file"));
    }
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file)
            .map_err(|why| format!("{} could not be read: {why}", file.display()))?;
        let lines = text.lines().enumerate();
        for (index, line) in lines.take_while(|(_, line)| line.trim_start() != TEST_MODULE) {
            for table in tables_named(line) {
                found.push(Named {
                    file: file
                        .strip_prefix(root)
                        .unwrap_or(&file)
                        .to_string_lossy()
                        .replace('\\', "/"),
                    line: index + 1,
                    table,
                });
            }
        }
    }
    Ok(found)
}

/// The check: `None` when every name found is a pragma function and at least one was found.
pub fn sql_failure(root_manifest: &Path) -> Option<String> {
    let root = root_manifest.parent().unwrap_or(Path::new("."));
    let found = match resolve_members(root_manifest).and_then(|m| tables_in_sql(root, &m)) {
        Ok(found) => found,
        Err(why) => return Some(format!("{why}\n\nThe invariant is {ROW}.\n")),
    };
    let (pragmas, tables): (Vec<Named>, Vec<Named>) = found
        .into_iter()
        .partition(|named| named.table.starts_with(PRAGMA_PREFIX));
    if pragmas.is_empty() {
        return Some(format!(
            "no `{PRAGMA_PREFIX}` name was seen in `{STORE_CORE}/src`, whose log copy reads \
             two: the scan read nothing.\n\nThe invariant is {ROW}.\n"
        ));
    }
    if tables.is_empty() {
        return None;
    }
    Some(format!(
        concat!(
            "`{}/src` names a table after `{}` or in a pragma's call on {} line(s):\n\n{}\n\n",
            "Why this matters: each context reads and writes its own tables, and the two `blobs` ",
            "tables differ;\na statement naming one belongs in that context, behind a trait the ",
            "store core takes\n(`vault_core::verify::BlobRows`). The invariant is {}.\n",
        ),
        STORE_CORE,
        KEYWORDS.join("`, `"),
        tables.len(),
        tables
            .iter()
            .map(|named| format!("    * {}:{} {}", named.file, named.line, named.table))
            .collect::<Vec<String>>()
            .join("\n"),
        ROW,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::tests::{manifest, root_manifest, Tree, INHERITS};

    const CORE: &str = "[workspace]\nmembers = [\"vault-core\"]\nresolver = \"2\"\n";
    const PRAGMA: &str = "const S: &str = \"SELECT 1 FROM pragma_page_size()\";\n";
    /// Written out, never built from [`KEYWORDS`]. Lines 1 to 5 and 7 to 12 hold findings; 6 is a
    /// comment, 7 also a longer word and a keyword before `(`, 13 a pragma with no call, and 15 is
    /// below the test module. Line 14's `#` is `\x23`: CI's size step fails a second such line.
    const LINES: &str = "const A: &str = \"SELECT digest FROM blobs\";\n\
        const B: &str = \"INSERT INTO \\\"items\\\" (x)\";\n\
        const C: &str = \"UPDATE runs SET x = 1\";\n\
        const D: &str = \"CREATE TABLE kept (x)\";\n\
        const E: &str = \"SELECT * FROM a JOIN b\";\n\
        // SELECT digest FROM blobs\n\
        const F: &str = \"FROMAGE FROM(x) FROM pragma_page_count(), pragma_page_size(), held\";\n\
        const H: &str = \"SELECT digest\\nFROM\\tsplit\";\n\
        const I: &str = \"SELECT 'https://x' FROM 'quoted'\";\n\
        const J: &str = \"CREATE INDEX i ON indexed (x) REFERENCES parent\";\n\
        const K: &str = \"SELECT name FROM pragma_table_info('shaped', main)\";\n\
        const L: &str = \"PRAGMA main.foreign_key_list(\\\"listed\\\")\";\n\
        const M: &str = \"PRAGMA user_version\";\n\
        \x23[cfg(test)]\n\
        const G: &str = \"SELECT x FROM below\";\n";

    fn core() -> Tree {
        Tree::new(CORE).crate_at("vault-core", &manifest("vault-core", INHERITS))
    }

    /// §8 row FV1's SQL clause over this workspace. Mutations 2026-11-29 are in that row.
    #[test]
    fn the_store_core_names_no_table_in_sql_text() {
        let failure = sql_failure(&root_manifest()).unwrap_or_default();
        assert!(failure.is_empty(), "\n\n{failure}\n");
    }

    #[test]
    fn each_keyword_before_a_name_is_seen_and_a_comment_a_longer_word_or_a_test_is_not() {
        let tree = core();
        tree.write("vault-core/src/sql.rs", LINES);
        let root = tree.root_manifest();
        let members = resolve_members(&root).unwrap();
        let found = tables_in_sql(root.parent().unwrap(), &members).unwrap();
        let seen: Vec<(usize, &str)> = found
            .iter()
            .map(|named| (named.line, named.table.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (1, "blobs"),
                (2, "items"),
                (3, "runs"),
                (4, "kept"),
                (5, "a"),
                (5, "b"),
                (7, "pragma_page_count"),
                (7, "pragma_page_size"),
                (7, "held"),
                (8, "split"),
                (9, "quoted"),
                (10, "indexed"),
                (10, "parent"),
                (11, "pragma_table_info"),
                (11, "shaped"),
                (11, "main"),
                (12, "listed"),
            ]
        );
    }

    #[test]
    fn a_core_that_is_absent_or_shows_no_pragma_is_a_failure_and_a_clean_one_passes() {
        let clean = core();
        clean.write("vault-core/src/log_copy.rs", PRAGMA);
        let unread = core();
        let absent = Tree::new("[workspace]\nmembers = [\"other\"]\nresolver = \"2\"\n")
            .crate_at("other", &manifest("other", INHERITS));
        let failure = |tree: &Tree| sql_failure(&tree.root_manifest()).unwrap_or_default();
        assert_eq!(
            (
                sql_failure(&clean.root_manifest()),
                failure(&unread).contains("the scan read nothing"),
                failure(&absent).contains("no workspace member is at"),
            ),
            (None, true, true)
        );
    }
}
