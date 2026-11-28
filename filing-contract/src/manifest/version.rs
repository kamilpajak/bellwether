//! `manifest_version` (architecture.md section 12.4): the files under `src/manifest/`, so a fix
//! to the parser is a new version on every `filings` row it reads and a fix elsewhere is not. The
//! parser reads no rules file, so the rules slot is the digest of no bytes, as `universe_version`
//! is (owner decision 2026-11-28, step 11's plan Q10).

use canon::{CanonError, Digest, FileDigest};

/// Every file under `src/manifest/`, as compiled. A file missing here is caught by
/// `every_manifest_source_file_is_in_the_manifest_version`, which reads the directory.
const SOURCES: [(&str, &str); 2] = [
    ("mod.rs", include_str!("mod.rs")),
    ("version.rs", include_str!("version.rs")),
];

/// The version of the code that reads a manifest page.
pub fn manifest_version() -> Result<Digest, CanonError> {
    version_of(&SOURCES)
}

fn version_of(sources: &[(&str, &str)]) -> Result<Digest, CanonError> {
    let digests: Vec<(&str, FileDigest)> = sources
        .iter()
        .map(|(name, text)| (*name, FileDigest::of(text.as_bytes())))
        .collect();
    let named: Vec<(&str, &str)> = digests
        .iter()
        .map(|(name, digest)| (*name, digest.hex()))
        .collect();
    canon::digest::extract_version(FileDigest::of(&[]).hex(), &named)
}

#[cfg(test)]
mod tests {
    use super::{version_of, SOURCES};

    fn directory() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manifest")
    }

    /// A hidden entry is left out, as `open-web-feed`'s twin of this test does. Mutation
    /// 2026-11-28, `version.rs` dropped from `SOURCES`: red here.
    #[test]
    fn every_manifest_source_file_is_in_the_manifest_version() {
        let mut listed: Vec<String> = std::fs::read_dir(directory())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        listed.sort();
        let named: Vec<String> = SOURCES.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(listed, named);
    }

    /// Mutation 2026-11-28, `("version.rs", include_str!("mod.rs"))`: red here.
    #[test]
    fn every_listed_manifest_source_is_the_file_it_names() {
        let differing: Vec<&str> = SOURCES
            .iter()
            .filter(|(name, text)| {
                std::fs::read_to_string(directory().join(name))
                    .ok()
                    .as_deref()
                    != Some(*text)
            })
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(differing, Vec::<&str>::new());
    }

    /// One byte of one source is a new version.
    #[test]
    fn one_byte_of_manifest_code_changes_the_manifest_version() {
        let versions = [
            version_of(&[("mod.rs", "fn a() {}")]).ok(),
            version_of(&[("mod.rs", "fn b() {}")]).ok(),
        ];
        assert!(versions.iter().all(Option::is_some));
        assert_ne!(versions[0], versions[1]);
    }

    /// The committed vector (CLAUDE.md: new digests ship one), so the rules slot and the
    /// construction cannot change unseen. Mutation 2026-11-28, the rules slot the digest of
    /// `b"rules"`: red here.
    #[test]
    fn the_manifest_version_of_one_source_is_its_committed_vector() {
        let version = version_of(&[("mod.rs", "fn a() {}")]).map(|digest| digest.hex().to_owned());
        assert_eq!(
            version.as_deref(),
            Ok("e9dfb7fc99947af27e570a4bec75cbb01992a239d4b2f71e574338a632f9469f")
        );
    }
}
