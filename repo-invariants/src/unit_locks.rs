//! No unit takes another store's host lock, and each service that writes a store starts under
//! that store's own: `docs/design/architecture.md` section 8 row FV8. Text scans of
//! `deploy/systemd/` over [`STORES`]: a store's unit files, every script one of them starts from
//! the scripts' directory, and each service's `ExecStart`. Text, so a lock taken through a name
//! the scan does not read is not seen.

use std::path::Path;

const UNIT_DIR: &str = "deploy/systemd";
/// Where a unit starts a script from, as the install puts it.
const SCRIPT_DIR: &str = "%h/.local/lib/bellwether/";
const SERVICE: &str = ".service";

/// One store's units: every file of `deploy/systemd/` whose name starts with `prefix`.
#[derive(Debug)]
pub struct Store {
    pub prefix: &'static str,
    /// The file name of its host lock.
    pub lock: &'static str,
    /// Its services that write nothing in it, and so start without the lock.
    pub readers: &'static [&'static str],
}

/// A new store adds its row here.
pub const STORES: [Store; 3] = [
    Store {
        prefix: "newsvault-",
        lock: "bellwether-store.lock",
        readers: &["newsvault-watchdog.service"],
    },
    Store {
        prefix: "filingvault-",
        lock: "bellwether-filingvault.lock",
        readers: &[],
    },
    Store {
        prefix: "marketvault-",
        lock: "bellwether-marketvault.lock",
        readers: &[],
    },
];

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|why| format!("{} could not be read: {why}", path.display()))
}

fn unit_files(dir: &Path, prefix: &str) -> Result<Vec<String>, String> {
    let listed = |why: std::io::Error| format!("{} could not be listed: {why}", dir.display());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(listed)? {
        let name = entry
            .map_err(listed)?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with(prefix) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Every file the scan reads for one store, by name: its unit files and each script they start.
pub fn scanned(root: &Path, store: &Store) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut names = unit_files(&dir, store.prefix)?;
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

/// `file:line lock` of each line naming another store's lock in a file [`scanned`] reads for a
/// store, store by store; comment lines skipped.
pub fn locks_of_another_store(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut found = Vec::new();
    for store in &STORES {
        for name in scanned(root, store)? {
            for (index, line) in read(&dir.join(&name))?.lines().enumerate() {
                if line.trim_start().starts_with('#') {
                    continue;
                }
                for other in STORES.iter().filter(|other| other.lock != store.lock) {
                    if line.contains(other.lock) {
                        found.push(format!("{name}:{} {}", index + 1, other.lock));
                    }
                }
            }
        }
    }
    Ok(found)
}

/// Every `ExecStart=` line of a unit, continuations joined.
fn starts(text: &str) -> Vec<String> {
    let mut starts = Vec::new();
    let mut open: Option<String> = None;
    for line in text.lines() {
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
    starts
}

/// Each service of a store, its `readers` left out, with no `ExecStart` or with one that does
/// not begin by taking the store's own lock without waiting.
pub fn services_without_their_lock(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut unlocked = Vec::new();
    for store in &STORES {
        let locked = format!(
            "ExecStart=/usr/bin/flock --nonblock --conflict-exit-code 7 %t/{} ",
            store.lock
        );
        for name in unit_files(&dir, store.prefix)? {
            if !name.ends_with(SERVICE) || store.readers.contains(&name.as_str()) {
                continue;
            }
            let starts = starts(&read(&dir.join(&name))?);
            if starts.is_empty() || starts.iter().any(|start| !start.starts_with(&locked)) {
                unlocked.push(name);
            }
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

    /// Section 8 row FV8, which lists the mutations. Each store's files are named, so a scan that
    /// reads fewer of them is red, and each excused reader is named a second time.
    #[test]
    fn no_unit_takes_another_stores_lock() {
        let root = here();
        let read: Vec<Vec<String>> = STORES
            .iter()
            .map(|store| scanned(&root, store).unwrap())
            .collect();
        assert_eq!(
            STORES.map(|store| store.readers),
            [&["newsvault-watchdog.service"][..], &[], &[]]
        );
        assert_eq!(
            read,
            vec![
                vec![
                    "newsvault-backup",
                    "newsvault-backup.service",
                    "newsvault-backup.timer",
                    "newsvault-collect.service",
                    "newsvault-collect.timer",
                    "newsvault-robots-refresh.service",
                    "newsvault-roster.service",
                    "newsvault-roster.timer",
                    "newsvault-unit-result",
                    "newsvault-watchdog",
                    "newsvault-watchdog.service",
                    "newsvault-watchdog.timer",
                ],
                vec![
                    "filingvault-backup.service",
                    "filingvault-backup.timer",
                    "filingvault-collect.service",
                    "filingvault-collect.timer",
                    "filingvault-coverage",
                    "filingvault-extract.service",
                    "filingvault-extract.timer",
                    "newsvault-backup",
                    "newsvault-unit-result",
                ],
                vec![
                    "marketvault-backup.service",
                    "marketvault-backup.timer",
                    "marketvault-collect.service",
                    "marketvault-collect.timer",
                    "marketvault-coverage",
                    "newsvault-backup",
                    "newsvault-unit-result",
                ],
            ]
        );
        assert_eq!(
            (
                locks_of_another_store(&root).unwrap(),
                services_without_their_lock(&root).unwrap(),
            ),
            (Vec::<String>::new(), Vec::<String>::new())
        );
    }

    /// The control: for each store a planted service that takes another store's lock is named by
    /// both scans, as is a script it starts, a second `ExecStart` without the lock and a service
    /// that starts nothing; a comment, a reader and a service under its own lock are not.
    #[test]
    fn a_planted_lock_of_another_store_or_a_service_without_its_own_is_named() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path().join(UNIT_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let [news, filings, market] = STORES.map(|store| store.lock);
        let unit = |lock: &str| {
            format!(
                "# %t/{news} %t/{filings} %t/{market} in a comment\nExecStart=/usr/bin/flock \
                 --nonblock --conflict-exit-code 7 %t/{lock} \\\n    {SCRIPT_DIR}starter\n"
            )
        };
        let twice = format!("{}ExecStart=/usr/bin/docker run x\n", unit(filings));
        for (name, text) in [
            ("newsvault-collect.service", unit(filings)),
            ("newsvault-watchdog.service", "ExecStart=x\n".to_owned()),
            ("filingvault-collect.service", unit(filings)),
            ("filingvault-extract.service", twice),
            ("marketvault-backup.service", "[Service]\n".to_owned()),
            ("marketvault-collect.service", unit(news)),
            (
                "starter",
                format!("#!/bin/sh\nflock \"$X/{market}\" true\n"),
            ),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        assert_eq!(
            (
                locks_of_another_store(temp.path()).unwrap(),
                services_without_their_lock(temp.path()).unwrap(),
            ),
            (
                vec![
                    format!("newsvault-collect.service:2 {filings}"),
                    format!("starter:2 {market}"),
                    format!("starter:2 {market}"),
                    format!("marketvault-collect.service:2 {news}"),
                ],
                vec![
                    "newsvault-collect.service".to_owned(),
                    "filingvault-extract.service".to_owned(),
                    "marketvault-backup.service".to_owned(),
                    "marketvault-collect.service".to_owned(),
                ],
            )
        );
    }
}
