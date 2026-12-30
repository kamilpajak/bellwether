//! `deploy/systemd/newsvault-backup <vault>` run night by night over a real store and the vault's
//! real binary, docker and `date` replaced by stubs, and the restore of what the nights left.
//! `services/marketvault/tests/backup.rs` includes this file by its path: one harness, two vaults.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

/// The backup folder under a bench.
pub const FOLDER: &str = "stub/ncdata/ncuser/files/Backups/bellwether";
/// Stands in for docker under the backup script. `run`: `$STUB_BINARY` on the words after `--` and
/// its path, with `/$STUB_VAULT` and `/out` mapped to their mounts; after a `snapshot` that exits
/// 0, `$STUB_AFTER`, when set, replaces the live log. `exec`: the Nextcloud container as a shell
/// over `$STUB_DIR/ncdata`; `occ` exits 0.
const DOCKER: &str = r#"#!/bin/sh
if [ "$1" = run ]; then
    for arg; do
        case $arg in
            type=bind,src=*,dst=/"$STUB_VAULT",readonly) store=${arg#type=bind,src=}; store=${store%%,dst=*} ;;
            type=bind,src=*,dst=/out) out=${arg#type=bind,src=}; out=${out%%,dst=*} ;;
        esac
    done
    while [ "$1" != -- ]; do shift; done
    shift 2
    n=$#
    for arg; do
        case $arg in
            /out/*) arg="$out/${arg#/out/}" ;;
            /"$STUB_VAULT") arg=$store ;;
        esac
        set -- "$@" "$arg"
    done
    shift "$n"
    [ "$1" = snapshot ] && [ -n "${STUB_AFTER-}" ] || exec "$STUB_BINARY" "$@"
    "$STUB_BINARY" "$@" || exit
    exec cp "$STUB_AFTER" "$store/${STUB_AFTER##*/}"
fi
shift
while :; do
    case $1 in -i) shift ;; -u) shift 2 ;; *) break ;; esac
done
shift
n=$#
for arg; do
    case $arg in /mnt/ncdata/*) arg="$STUB_DIR/ncdata/${arg#/mnt/ncdata/}" ;; esac
    set -- "$@" "$arg"
done
shift "$n"
case $1 in
    php) exit 0 ;;
    sh | mkdir | rm | mv | ls) cmd=$1; shift; exec "/bin/$cmd" "$@" ;;
esac
exit 127
"#;
/// `date -u +%s` and the name's stamp: each night is the one the test names.
const DATE: &str = "#!/bin/sh\ncase $2 in +%s) echo 0 ;; *) echo \"$STUB_STAMP\" ;; esac\n";

/// A home whose store of `vault` is `store`, an empty Nextcloud data directory and the two stubs.
pub fn bench(vault: &str, store: &Path) -> Result<TempDir, std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    let work = TempDir::new()?;
    for dir in [
        "home/.bellwether",
        "stub/bin",
        "stub/ncdata/ncuser/files",
        "textfile",
    ] {
        std::fs::create_dir_all(work.path().join(dir))?;
    }
    std::os::unix::fs::symlink(store, work.path().join("home/.bellwether").join(vault))?;
    for (name, text) in [("docker", DOCKER), ("date", DATE)] {
        let path = work.path().join("stub/bin").join(name);
        std::fs::write(&path, text)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(work)
}

/// One run of the script for `vault`, whose binary is `binary`, under the unit's shell; `after`,
/// when given, is a file named as the log, which is the live log from the snapshot on.
pub fn night(
    (vault, binary): (&str, &str),
    work: &Path,
    stamp: &str,
    after: Option<&Path>,
) -> Result<Output, std::io::Error> {
    let mut script = Command::new("/bin/dash");
    script
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/systemd/newsvault-backup"))
        .arg(vault)
        .current_dir(work)
        .env_clear()
        .env("HOME", work.join("home"))
        // macOS keeps `sha256sum` in /sbin.
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin:/sbin", work.join("stub/bin").display()),
        )
        .env("NEWSVAULT_IMAGE", "newsvault:test")
        .env("NEWSVAULT_TEXTFILE_DIR", work.join("textfile"))
        .env("NEXTCLOUD_CONTAINER", "nextcloud-aio-nextcloud")
        .env("NEXTCLOUD_DATA", "/mnt/ncdata")
        .env("NEXTCLOUD_USER", "ncuser")
        .env("NEXTCLOUD_FOLDER", "Backups/bellwether")
        .env("STUB_DIR", work.join("stub"))
        .env("STUB_VAULT", vault)
        .env("STUB_BINARY", binary)
        .env("STUB_STAMP", stamp)
        .stdin(Stdio::null());
    if let Some(after) = after {
        script.env("STUB_AFTER", after);
    }
    script.output()
}

/// The names in `dir`, sorted; none when it is absent.
pub fn listed(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The restore runbook's unpacking: the newest log archive, then every pack, into one directory
/// whose log is the archive's.
pub fn restore(folder: &Path) -> Result<TempDir, Box<dyn std::error::Error>> {
    let into = TempDir::new()?;
    let all = listed(folder);
    let newest = all
        .iter()
        .rfind(|name| name.ends_with(".tar.gz"))
        .ok_or("no log archive")?;
    let mut unpacked = vec![("-xzf", newest.clone())];
    unpacked.extend(
        all.iter()
            .filter(|name| name.ends_with(".tar"))
            .map(|name| ("-xf", name.clone())),
    );
    for (flag, name) in unpacked {
        let done = Command::new("tar")
            .arg(flag)
            .arg(folder.join(&name))
            .arg("-C")
            .arg(into.path())
            .status()?;
        if !done.success() {
            return Err(format!("tar {flag} {name}: {done}").into());
        }
    }
    Ok(into)
}
