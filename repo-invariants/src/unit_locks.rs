//! A filings unit never holds the news store's lock: `docs/design/architecture.md` section 8 row
//! FV8. Text scans of `deploy/systemd/`: every `filingvault-*` file and every script one of them
//! starts from the scripts' directory, and the `ExecStart` of each filings service that writes
//! the filings store. Text, so a lock taken through a name the scan does not read is not seen.

use std::path::Path;

const UNIT_DIR: &str = "deploy/systemd";
const FILINGS_PREFIX: &str = "filingvault-";
/// The news units' host lock, and the filings units' own (section 12.2).
pub const NEWS_LOCK: &str = "bellwether-store.lock";
pub const FILINGS_LOCK: &str =
    "/usr/bin/flock --nonblock --conflict-exit-code 7 %t/bellwether-filingvault.lock";
/// Where a unit starts a script from, as the install puts it.
const SCRIPT_DIR: &str = "%h/.local/lib/bellwether/";
/// The filings services that write the store, and so hold the filings lock.
pub const WRITERS: [&str; 3] = [
    "filingvault-backup.service",
    "filingvault-collect.service",
    "filingvault-extract.service",
];

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|why| format!("{} could not be read: {why}", path.display()))
}

fn filings_units(dir: &Path) -> Result<Vec<String>, String> {
    let listed = |why: std::io::Error| format!("{} could not be listed: {why}", dir.display());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(listed)? {
        let name = entry
            .map_err(listed)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with(FILINGS_PREFIX) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Every file the scan reads, by name: the filings files and each script they start.
pub fn scanned(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut names = filings_units(&dir)?;
    for unit in names.clone() {
        let text = read(&dir.join(&unit))?;
        for (at, _) in text.match_indices(SCRIPT_DIR) {
            let started: String = text[at + SCRIPT_DIR.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !started.is_empty() && !names.contains(&started) {
                names.push(started);
            }
        }
    }
    names.sort();
    Ok(names)
}

/// `file:line` of each line naming the news lock in a file [`scanned`] reads; comment lines
/// skipped.
pub fn news_lock_in_filings_units(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut found = Vec::new();
    for name in scanned(root)? {
        for (index, line) in read(&dir.join(&name))?.lines().enumerate() {
            if !line.trim_start().starts_with('#') && line.contains(NEWS_LOCK) {
                found.push(format!("{name}:{}", index + 1));
            }
        }
    }
    Ok(found)
}

/// Each of [`WRITERS`] with no `ExecStart`, or with one that does not begin with
/// [`FILINGS_LOCK`]; every `ExecStart` line is read, continuations joined.
pub fn writers_without_the_filings_lock(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let locked = format!("ExecStart={FILINGS_LOCK} ");
    let mut unlocked = Vec::new();
    for name in WRITERS {
        let mut starts = Vec::new();
        let mut open: Option<String> = None;
        for line in read(&dir.join(name))?.lines() {
            let continued = line.ends_with('\\');
            let words = line.trim_end_matches('\\').trim();
            match open.as_mut() {
                Some(start) => {
                    start.push(' ');
                    start.push_str(words);
                }
                None if words.starts_with("ExecStart=") => open = Some(words.to_owned()),
                None => continue,
            }
            if !continued {
                starts.extend(open.take());
            }
        }
        starts.extend(open);
        if starts.is_empty() || starts.iter().any(|start| !start.starts_with(&locked)) {
            unlocked.push(name.to_owned());
        }
    }
    Ok(unlocked)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::tests::root_manifest;

    fn here() -> std::path::PathBuf {
        root_manifest().parent().unwrap().to_path_buf()
    }

    /// Section 8 row FV8. Mutations 2026-12-01, each red here: `%t/bellwether-store.lock` given
    /// to `filingvault-collect.service`; the filings lock dropped from `filingvault-backup.service`;
    /// `flock … bellwether-store.lock` written into the filingvault case of `newsvault-backup`; a
    /// second `ExecStart` without the filings lock in `filingvault-collect.service`; the filings
    /// lock dropped from `filingvault-extract.service`.
    #[test]
    fn no_filingvault_unit_takes_the_news_stores_lock() {
        let root = here();
        assert_eq!(
            (
                scanned(&root).unwrap(),
                news_lock_in_filings_units(&root).unwrap(),
                writers_without_the_filings_lock(&root).unwrap(),
            ),
            (
                vec![
                    "filingvault-backup.service".to_owned(),
                    "filingvault-backup.timer".to_owned(),
                    "filingvault-collect.service".to_owned(),
                    "filingvault-collect.timer".to_owned(),
                    "filingvault-coverage".to_owned(),
                    "filingvault-extract.service".to_owned(),
                    "filingvault-extract.timer".to_owned(),
                    "newsvault-backup".to_owned(),
                    "newsvault-unit-result".to_owned(),
                ],
                Vec::<String>::new(),
                Vec::<String>::new(),
            )
        );
    }

    /// The control: a planted unit taking the news lock, a script it starts naming it, a writer
    /// without the filings lock and a writer whose second `ExecStart` lacks it are each named.
    #[test]
    fn a_planted_news_lock_or_a_writer_without_its_lock_is_named() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path().join(UNIT_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let unit = |lock: &str| {
            format!(
                "# %t/bellwether-store.lock in a comment\nExecStart=/usr/bin/flock --nonblock \
                 --conflict-exit-code 7 %t/{lock} \\\n    {SCRIPT_DIR}starter\n"
            )
        };
        let second_start = format!(
            "{}ExecStart=/usr/bin/docker run filingvault\n",
            unit("bellwether-filingvault.lock")
        );
        std::fs::write(dir.join(WRITERS[0]), second_start).unwrap();
        std::fs::write(dir.join(WRITERS[1]), unit(NEWS_LOCK)).unwrap();
        std::fs::write(dir.join(WRITERS[2]), unit("bellwether-filingvault.lock")).unwrap();
        std::fs::write(
            dir.join("starter"),
            "#!/bin/sh\nflock \"$XDG_RUNTIME_DIR/bellwether-store.lock\" true\n",
        )
        .unwrap();
        assert_eq!(
            (
                news_lock_in_filings_units(temp.path()).unwrap(),
                writers_without_the_filings_lock(temp.path()).unwrap(),
            ),
            (
                vec![format!("{}:2", WRITERS[1]), "starter:2".to_owned()],
                vec![WRITERS[0].to_owned(), WRITERS[1].to_owned()],
            )
        );
    }
}
