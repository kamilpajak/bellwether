//! `extract_version` (architecture.md section 12.4): the rules file's sha256 and the files under
//! `src/section/`, so the trust file, the manifest parser and the rest of the crate can change
//! without moving the version a trust row names.

use canon::{CanonError, Digest, FileDigest};

/// The committed rules, `filing-contract/section.rules`.
pub const RULES_TEXT: &str = include_str!("../../section.rules");

/// Every file under `src/section/`, as compiled. A file missing here is caught by
/// `every_section_source_file_is_in_the_extract_version`, which reads the directory.
const SOURCES: [(&str, &str); 3] = [
    ("mod.rs", include_str!("mod.rs")),
    ("tokens.rs", include_str!("tokens.rs")),
    ("version.rs", include_str!("version.rs")),
];

/// The version of the code and rules that cut a section.
pub fn extract_version() -> Result<Digest, CanonError> {
    version_of(RULES_TEXT, &SOURCES)
}

fn version_of(rules: &str, sources: &[(&str, &str)]) -> Result<Digest, CanonError> {
    let digests: Vec<(&str, FileDigest)> = sources
        .iter()
        .map(|(name, text)| (*name, FileDigest::of(text.as_bytes())))
        .collect();
    let named: Vec<(&str, &str)> = digests
        .iter()
        .map(|(name, digest)| (*name, digest.hex()))
        .collect();
    canon::digest::extract_version(FileDigest::of(rules.as_bytes()).hex(), &named)
}

#[cfg(test)]
mod tests {
    use super::{extract_version, version_of, RULES_TEXT, SOURCES};

    fn crate_root() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn listed(directory: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(crate_root().join(directory))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// The version covers the section's directory and nothing else (§8 row FV7): a file added
    /// there and left out, or a file of `src/manifest/` named here, is red.
    #[test]
    fn every_section_source_file_is_in_the_extract_version() {
        let named: Vec<String> = SOURCES.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(listed("src/section"), named);
    }

    #[test]
    fn every_listed_section_source_is_the_file_it_names() {
        let differing: Vec<&str> = SOURCES
            .iter()
            .filter(|(name, text)| {
                std::fs::read_to_string(crate_root().join("src/section").join(name))
                    .ok()
                    .as_deref()
                    != Some(*text)
            })
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(differing, Vec::<&str>::new());
    }

    /// The rules slot is the committed rules file, read back from disk.
    #[test]
    fn the_rules_slot_is_the_committed_rules_file() {
        let on_disk = std::fs::read_to_string(crate_root().join("section.rules")).ok();
        assert_eq!(on_disk.as_deref(), Some(RULES_TEXT));
    }

    /// One byte of the rules or of one source is a new version.
    #[test]
    fn one_byte_of_rules_or_code_changes_the_extract_version() {
        let versions = [
            version_of("form 10-K", &[("mod.rs", "fn a() {}")]).ok(),
            version_of("form 10-K ", &[("mod.rs", "fn a() {}")]).ok(),
            version_of("form 10-K", &[("mod.rs", "fn b() {}")]).ok(),
        ];
        assert!(versions.iter().all(Option::is_some));
        assert_ne!(versions[0], versions[1]);
        assert_ne!(versions[0], versions[2]);
    }

    /// The committed vector of the construction (CLAUDE.md: new digests ship one).
    #[test]
    fn the_extract_version_of_one_source_is_its_committed_vector() {
        let version = version_of("form 10-K", &[("mod.rs", "fn a() {}")])
            .map(|digest| digest.hex().to_owned());
        assert_eq!(version.as_deref(), Ok(VECTOR));
    }

    const VECTOR: &str = "6a228264d1ab82ddf5ee5e24d1d7d39f607006489c87975cd6ca47d56442c6f8";

    #[test]
    fn the_binary_has_an_extract_version() {
        assert!(extract_version().is_ok());
    }

    /// §8 row FV7: the trust file lies outside `src/`, so writing a row moves no version. Red
    /// when it is moved into `src/section/` (the directory test is red too).
    #[test]
    fn writing_the_trust_file_leaves_the_extract_version_unchanged() {
        let root = crate_root();
        let inside_src = walk(&root.join("src")).iter().any(|path| {
            path.file_name()
                .is_some_and(|name| name == "cut-trust.json")
        });
        let named = SOURCES.iter().any(|(name, _)| name.contains("trust"));
        assert_eq!(
            (root.join("cut-trust.json").is_file(), inside_src, named),
            (true, false, false)
        );
    }

    /// §8 row FV7: no file of `src/manifest/` is a source of the version. Red when one is listed.
    #[test]
    fn a_change_under_src_manifest_leaves_the_extract_version_unchanged() {
        let manifest: Vec<String> = walk(&crate_root().join("src/manifest"))
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        let shared: Vec<&str> = SOURCES
            .iter()
            .filter(|(_, text)| manifest.iter().any(|file| file == text))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!((manifest.len(), shared), (2, Vec::<&str>::new()));
    }

    fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }
}
