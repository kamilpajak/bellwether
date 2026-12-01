//! The structural checks' renderer is apart from the cut: `services/filingvault/src/render.rs`
//! names no `filing_contract` item, so a fault of the cut's tokenizer is not also the checks'
//! fault (architecture.md section 12.4, option C, owner decision 2026-12-01). A TEXT scan of the
//! file's code lines, comments dropped. Unguarded: a sibling module of `filingvault` that wraps
//! the tokenizer and that `render.rs` then calls by its own name. Row: §8 FV10.

use std::path::Path;

const ROW: &str = "docs/design/architecture.md section 8 row FV10";
pub const RENDERER: &str = "services/filingvault/src/render.rs";
/// Each a way to reach the cut's code from the renderer.
const NAMES: [&str; 3] = ["filing_contract", "section::", "tokenize"];

/// `None` when the renderer's code names none of [`NAMES`].
pub fn renderer_failure(root: &Path) -> Option<String> {
    let text = match std::fs::read_to_string(root.join(RENDERER)) {
        Ok(text) => text,
        Err(why) => {
            return Some(format!(
                "{RENDERER} could not be read: {why}. The invariant is {ROW}.\n"
            ))
        }
    };
    let offenders: Vec<String> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter_map(|(at, line)| {
            NAMES
                .iter()
                .find(|name| line.contains(*name))
                .map(|name| format!("    * {RENDERER}:{} names `{name}`", at + 1))
        })
        .collect();
    (!offenders.is_empty()).then(|| {
        format!(
            "the structural checks' renderer reaches the cut:\n\n{}\n\nIt must read the bytes on its own. The invariant is {ROW}.\n",
            offenders.join("\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    type Outcome = Result<(), Box<dyn std::error::Error>>;

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf()
    }

    /// Over this tree. Mutation 2026-12-01, `use filing_contract::section::tokenize;` added to
    /// `render.rs`: red here.
    #[test]
    fn the_structural_checks_renderer_names_nothing_of_the_cut() {
        assert_eq!(renderer_failure(&workspace_root()), None);
    }

    #[test]
    fn a_renderer_line_naming_the_cut_fails_and_a_comment_does_not() -> Outcome {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(RENDERER);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &file,
            "//! apart from filing_contract\nuse filing_contract::section::tokenize;\nfn a() {}\n",
        )?;
        let failure = renderer_failure(dir.path()).unwrap_or_default();
        assert_eq!(
            (
                failure.contains("render.rs:2 names `filing_contract`"),
                failure.contains(":1 ")
            ),
            (true, false)
        );
        Ok(())
    }
}
