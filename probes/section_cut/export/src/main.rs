//! Exports the section cut and the tokenizer's blocks of every listed document, for
//! `../boundary.py` (architecture.md section 12.4, "Where a cut starts and ends").
//!
//! `section_cut_export <raw_dir> <list.tsv> <out_dir>`: `raw_dir` holds `<sha256>.html`, the list
//! is `sha256<TAB>form` per line. Writes `<out_dir>/index.tsv` (the schema and `extract_version`,
//! then one line per document) and `<out_dir>/blocks/<sha256>.tsv` (start, end, text per block)
//! for every cut. Offline. The output holds filing text: keep it outside the tree.

use filing_contract::section::{extract_version, section, tokenize, Outcome, Rules};
use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

const SCHEMA: &str = "section_cut_boundary.export/1";
const EXIT_USAGE: u8 = 2;
const EXIT_NOT_FOUND: u8 = 4;

fn refuse(code: &str, message: &str, status: u8) -> ExitCode {
    eprintln!(r#"{{"error":{{"code":"{code}","message":"{message}","retryable":false}}}}"#);
    ExitCode::from(status)
}

fn one_line(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], " ")
}

fn export(raw: &Path, list: &str, out: &Path) -> Result<(), ExitCode> {
    let rules =
        Rules::committed().map_err(|_| refuse("rules_unreadable", "section.rules", EXIT_USAGE))?;
    let version = extract_version()
        .map_err(|_| refuse("version_unreadable", "extract_version", EXIT_USAGE))?;
    let blocks_dir = out.join("blocks");
    std::fs::create_dir_all(&blocks_dir)
        .map_err(|_| refuse("out_unwritable", "the blocks directory", EXIT_USAGE))?;
    let mut index = format!("{SCHEMA}\t{version}\n");
    for line in list.lines() {
        let mut fields = line.split('\t');
        let (Some(digest), Some(form)) = (fields.next(), fields.next()) else {
            return Err(refuse("list_line", "expected sha256<TAB>form", EXIT_USAGE));
        };
        let bytes = std::fs::read(raw.join(format!("{digest}.html")))
            .map_err(|_| refuse("document_missing", digest, EXIT_NOT_FOUND))?;
        match section(&bytes, form, false, &rules) {
            Outcome::Cut(cut) => {
                let tokens = tokenize(&bytes)
                    .map_err(|_| refuse("cut_without_tokens", digest, EXIT_USAGE))?;
                let mut text = String::new();
                for block in &tokens.blocks {
                    writeln!(
                        text,
                        "{}\t{}\t{}",
                        block.start,
                        block.end,
                        one_line(&block.text)
                    )
                    .map_err(|_| refuse("out_unwritable", digest, EXIT_USAGE))?;
                }
                std::fs::write(blocks_dir.join(format!("{digest}.tsv")), text)
                    .map_err(|_| refuse("out_unwritable", digest, EXIT_USAGE))?;
                let span = cut.span;
                writeln!(
                    index,
                    "{digest}\t{form}\tcut\t\t{}\t{}\t{}",
                    span.method.name(),
                    span.start,
                    span.end
                )
            }
            Outcome::Refused { refusal, method } => writeln!(
                index,
                "{digest}\t{form}\trefused\t{}\t{}\t\t",
                refusal.name(),
                method.map_or("", |method| method.name())
            ),
        }
        .map_err(|_| refuse("out_unwritable", digest, EXIT_USAGE))?;
    }
    std::fs::write(out.join("index.tsv"), index)
        .map_err(|_| refuse("out_unwritable", "index.tsv", EXIT_USAGE))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [raw, list, out] = args.as_slice() else {
        return refuse(
            "usage",
            "section_cut_export <raw_dir> <list.tsv> <out_dir>",
            EXIT_USAGE,
        );
    };
    let Ok(list) = std::fs::read_to_string(list) else {
        return refuse("list_missing", "the list file", EXIT_NOT_FOUND);
    };
    match export(Path::new(raw), &list, Path::new(out)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(status) => status,
    }
}
