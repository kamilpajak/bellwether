//! A vendor key, read from the file a `_FILE` variable names and from nowhere else (owner rule,
//! architecture.md section 13.6). Every error names the variable or the path and never the value,
//! and [`Secret`] prints no byte of it.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use crate::contact::{from_file, FileError};

/// The word the key reader's refusals name the file's value by.
const NOUN: &str = "key";
/// The mode bits of group and others: a key file holding any of them is refused.
const GROUP_AND_OTHERS: u32 = 0o077;
const MODE_BITS: u32 = 0o777;

/// Why no key was read. Each maps to one section 5.1 code through [`CredentialError::code`].
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("{file_variable} is not set")]
    Unset { file_variable: &'static str },
    #[error("{file_variable} names {}, readable by group or others (mode {mode:o}); chmod 600 it", .path.display())]
    Exposed {
        file_variable: &'static str,
        path: PathBuf,
        mode: u32,
    },
    /// A directory, as a container runtime makes at a mount target whose source is missing, or
    /// a device: its mode says nothing about a key.
    #[error("{file_variable} names {}, which is not a regular file", .path.display())]
    NotAFile {
        file_variable: &'static str,
        path: PathBuf,
    },
    /// A space, a byte order mark or a zero-width space inside a key is a paste fault. Measured
    /// 2026-12-28: a key behind a byte order mark was read whole, and its send failed in
    /// transport with no cause stored.
    #[error("{file_variable} names {}, whose key holds a character that is not printable ASCII", .path.display())]
    NotPrintableAscii {
        file_variable: &'static str,
        path: PathBuf,
    },
    #[error(transparent)]
    File(#[from] FileError),
}

impl CredentialError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unset { .. } | Self::File(FileError::Empty { .. }) => "credential_key_missing",
            Self::Exposed { .. } => "credential_key_exposed",
            Self::File(FileError::Absent { .. }) => "input_absent",
            Self::NotAFile { .. } | Self::File(FileError::Unreadable { .. }) => "io_failed",
            Self::NotPrintableAscii { .. } | Self::File(FileError::ControlCharacter { .. }) => {
                "input_unparseable"
            }
        }
    }
}

/// A key's value. No `Display`, no `Clone`, and a `Debug` that prints no byte of it.
pub struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Secret {
    /// The value, for the one caller that hands it to `Credentials`.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// The key from the file `file_variable` names: a regular file, its mode refused whatever it
/// holds, then the one rule of a mounted secret file, then printable ASCII alone. The path is
/// looked at twice, so a file swapped between the two looks is read unchecked.
pub fn read(
    file_variable: &'static str,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<Secret, CredentialError> {
    let path = PathBuf::from(env(file_variable).ok_or(CredentialError::Unset { file_variable })?);
    if let Ok(found) = std::fs::metadata(&path) {
        if !found.is_file() {
            return Err(CredentialError::NotAFile {
                file_variable,
                path,
            });
        }
        let mode = found.permissions().mode() & MODE_BITS;
        if mode & GROUP_AND_OTHERS != 0 {
            return Err(CredentialError::Exposed {
                file_variable,
                path,
                mode,
            });
        }
    }
    let value = from_file(file_variable, path.clone(), NOUN)?;
    if !value.chars().all(|letter| letter.is_ascii_graphic()) {
        return Err(CredentialError::NotPrintableAscii {
            file_variable,
            path,
        });
    }
    Ok(Secret(value))
}

#[cfg(test)]
mod tests {
    use super::{read, CredentialError, Secret};
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const FILE_VARIABLE: &str = "MASSIVE_API_KEY_FILE";
    /// A made-up value no other text of this crate holds, so finding it anywhere is a leak.
    const KEY: &str = "zz-made-up-key-5d1f0c7a";
    const OWNER_ONLY: u32 = 0o600;
    /// On every unix a character device, and of mode 0666.
    const DEVICE: &str = "/dev/null";

    fn named(path: &Path) -> impl Fn(&str) -> Option<OsString> + '_ {
        move |name| (name == FILE_VARIABLE).then(|| path.as_os_str().to_owned())
    }

    /// A key file of `bytes` under `mode`, kept alive by the directory returned with it.
    fn key_file(bytes: &[u8], mode: u32) -> Result<(tempfile::TempDir, PathBuf), std::io::Error> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("key");
        std::fs::write(&path, bytes)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        Ok((dir, path))
    }

    fn read_of(bytes: &[u8], mode: u32) -> Result<Result<Secret, CredentialError>, std::io::Error> {
        let (_dir, path) = key_file(bytes, mode)?;
        Ok(read(FILE_VARIABLE, named(&path)))
    }

    fn code_of(bytes: &[u8], mode: u32) -> Result<Option<&'static str>, std::io::Error> {
        Ok(read_of(bytes, mode)?.err().map(|why| why.code()))
    }

    /// Mutation 2026-12-28, the trailing newline kept: red here, by the white-space refusal.
    #[test]
    fn a_key_is_read_from_the_file_its_variable_names_with_one_trailing_newline_removed(
    ) -> TestResult {
        let with = read_of(format!("{KEY}\n").as_bytes(), OWNER_ONLY)?;
        let without = read_of(KEY.as_bytes(), OWNER_ONLY)?;
        assert_eq!(
            (
                with.ok().map(|key| key.expose().to_owned()),
                without.ok().map(|key| key.expose().to_owned())
            ),
            (Some(KEY.to_owned()), Some(KEY.to_owned()))
        );
        Ok(())
    }

    /// Never an empty key (R6). Mutations 2026-12-28, each red here: an unset variable read as
    /// an empty key; an empty file read as one.
    #[test]
    fn an_unset_variable_and_an_empty_file_are_missing_and_never_an_empty_key() -> TestResult {
        let unset = read(FILE_VARIABLE, |_| None).err().map(|why| why.code());
        assert_eq!(
            (
                unset,
                code_of(b"", OWNER_ONLY)?,
                code_of(b"\n", OWNER_ONLY)?
            ),
            (
                Some("credential_key_missing"),
                Some("credential_key_missing"),
                Some("credential_key_missing")
            )
        );
        Ok(())
    }

    /// The mode is refused before the content is: an exposed file that is empty or holds a
    /// space reads `credential_key_exposed`. Mutations 2026-12-28, each red here: the mode
    /// check dropped; `GROUP_AND_OTHERS` 0o007; the mode checked after the file is read.
    #[test]
    fn a_key_file_readable_by_group_or_others_is_refused_whatever_it_holds() -> TestResult {
        assert_eq!(
            [
                code_of(KEY.as_bytes(), 0o640)?,
                code_of(KEY.as_bytes(), 0o604)?,
                code_of(b"", 0o644)?,
                code_of(b"zz made up", 0o644)?,
                code_of(KEY.as_bytes(), 0o400)?
            ],
            [
                Some("credential_key_exposed"),
                Some("credential_key_exposed"),
                Some("credential_key_exposed"),
                Some("credential_key_exposed"),
                None
            ]
        );
        Ok(())
    }

    /// A directory of mode 0755 answered `credential_key_exposed` and "chmod 600 it" before
    /// 2026-12-28, and `/dev/null` is a character device of mode 0666. Mutations that day, each
    /// red here: the regular-file check dropped; the check refusing directories alone.
    #[test]
    fn a_path_that_is_no_regular_file_is_refused_under_its_own_text() -> TestResult {
        let dir = tempfile::TempDir::new()?;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))?;
        let refusal = |path: &Path| {
            let refused = read(FILE_VARIABLE, named(path)).err();
            (
                refused.as_ref().map(CredentialError::code),
                refused.map(|why| why.to_string()),
            )
        };
        let expected = |path: &Path| {
            (
                Some("io_failed"),
                Some(format!(
                    "{FILE_VARIABLE} names {}, which is not a regular file",
                    path.display()
                )),
            )
        };
        let device = Path::new(DEVICE);
        assert_eq!(
            (refusal(dir.path()), refusal(device)),
            (expected(dir.path()), expected(device))
        );
        Ok(())
    }

    /// A byte order mark and a zero-width space are neither white space nor control characters.
    /// Mutations 2026-12-28, each red here: the character check dropped; the check asking for
    /// white space alone; a file that is not UTF-8 read lossily.
    #[test]
    fn a_key_holding_a_character_that_is_not_printable_ascii_or_a_byte_that_is_not_utf8_is_refused(
    ) -> TestResult {
        let not_utf8 = read_of(&[0xff, 0xfe], OWNER_ONLY)?.err();
        assert_eq!(
            (
                [
                    code_of(b"zz made up", OWNER_ONLY)?,
                    code_of(b"zz\tmade", OWNER_ONLY)?,
                    code_of(format!("{KEY}\n\n").as_bytes(), OWNER_ONLY)?,
                    code_of(format!("{KEY}\r\n").as_bytes(), OWNER_ONLY)?,
                    code_of(format!("\u{feff}{KEY}").as_bytes(), OWNER_ONLY)?,
                    code_of(format!("{KEY}\u{200b}").as_bytes(), OWNER_ONLY)?,
                    code_of(format!("{KEY}\u{e9}").as_bytes(), OWNER_ONLY)?,
                ],
                not_utf8.as_ref().map(CredentialError::code),
                not_utf8.is_some_and(|why| why.to_string().ends_with("not UTF-8")),
            ),
            ([Some("input_unparseable"); 7], Some("io_failed"), true)
        );
        Ok(())
    }

    /// The key set in the `_FILE` variable by mistake is refused without being printed, by
    /// `{:?}` too. Mutations 2026-12-28, each red here: the relative value shown; `Debug`
    /// derived on `FileError`.
    #[test]
    fn an_absent_file_is_named_by_its_path_and_a_value_that_is_no_absolute_path_is_not_shown(
    ) -> TestResult {
        let dir = tempfile::TempDir::new()?;
        let absent = dir.path().join("absent");
        let named_absent = read(FILE_VARIABLE, named(&absent)).err();
        let mistaken = read(FILE_VARIABLE, |_| Some(OsString::from(KEY))).err();
        assert_eq!(
            (
                named_absent.as_ref().map(CredentialError::code),
                named_absent.is_some_and(|why| why.to_string().contains("absent")),
                mistaken.as_ref().map(CredentialError::code),
                format!("{mistaken:?}").contains(KEY),
                mistaken.map(|why| why.to_string()),
            ),
            (
                Some("input_absent"),
                true,
                Some("input_absent"),
                false,
                Some(format!(
                    "{FILE_VARIABLE} names a value that is not an absolute path (not shown), \
                     and no file is there"
                ))
            )
        );
        Ok(())
    }

    /// Each refusal is of a file whose bytes hold the key, and each names the variable. Mutations
    /// 2026-12-28, each red here: `#[derive(Debug)]` on `Secret`; the exposed refusal given the
    /// file's value as its path.
    #[test]
    fn no_error_text_and_no_debug_print_holds_the_value() -> TestResult {
        let mut shown = vec![format!("{:?}", read_of(KEY.as_bytes(), OWNER_ONLY)?)];
        for (bytes, mode) in [
            (format!("{KEY} {KEY}"), OWNER_ONLY),
            (format!("{KEY}\r\n"), OWNER_ONLY),
            (format!("\u{7}{KEY}"), OWNER_ONLY),
            (KEY.to_owned(), 0o644),
        ] {
            let refused = read_of(bytes.as_bytes(), mode)?.err();
            let text = refused
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            assert!(text.starts_with(FILE_VARIABLE), "{text}");
            shown.push(text);
            shown.push(format!("{refused:?}"));
        }
        let leaks: Vec<&String> = shown.iter().filter(|text| text.contains(KEY)).collect();
        assert_eq!(
            (leaks, shown.first().map(String::as_str)),
            (Vec::new(), Some("Ok(Secret(<redacted>))"))
        );
        Ok(())
    }
}
