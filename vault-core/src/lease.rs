//! The store lease: an exclusive `flock` on a lock file the caller names, held while the value
//! lives. Which file, and in which directory, is the store's own layout.

use std::fs::{File, OpenOptions, TryLockError};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use crate::LeaseError;

/// A held lease. Dropping it unlocks the `flock` before the lock file is closed: closing alone
/// frees it only once no copy of the descriptor is left, and a child of this process holds one
/// from its creation to its `exec` (architecture.md section 12.2, the `ledger` lease flake).
#[derive(Debug)]
pub struct Lease {
    file: File,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A refused unlock leaves the release to the close that follows.
        self.file.unlock().unwrap_or_default();
    }
}

/// The lock file's descriptor: a store's test copies it as a child of the process would.
impl AsFd for Lease {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Lease {
    /// The single writer's: creates the lock file at `lock` when it is absent, never waits.
    pub fn take(lock: &Path) -> Result<Self, LeaseError> {
        let lease = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock)?;
        Self::locked(lease, lock)
    }

    /// The writer's lease, taken by a reader that must see no commit while it copies; `None` when
    /// no writer ever made `lock`. Opened read-only: `flock` needs no write access, so a read-only
    /// mount serves, and a writer started meanwhile is `LeaseHeld`.
    pub fn hold_to_copy(lock: &Path) -> Result<Option<Self>, LeaseError> {
        let lease = match File::open(lock) {
            Ok(lease) => lease,
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(failure) => return Err(LeaseError::Io(failure)),
        };
        Self::locked(lease, lock).map(Some)
    }

    fn locked(lease: File, lock: &Path) -> Result<Self, LeaseError> {
        match lease.try_lock() {
            Ok(()) => Ok(Self { file: lease }),
            Err(TryLockError::WouldBlock) => Err(LeaseError::LeaseHeld(lock.to_path_buf())),
            Err(TryLockError::Error(failure)) => Err(LeaseError::Io(failure)),
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// No name is the crate's: the lock file is whatever path the store passes.
    const LOCK: &str = "any-name.lock";

    #[test]
    fn a_second_taker_and_a_copying_reader_are_each_refused_while_the_lease_is_held() -> TestResult
    {
        let temp = TempDir::new()?;
        let lock = temp.path().join(LOCK);
        let held = Lease::take(&lock)?;
        let writer = Lease::take(&lock);
        let reader = Lease::hold_to_copy(&lock);
        let named =
            |refused: &LeaseError| matches!(refused, LeaseError::LeaseHeld(path) if *path == lock);
        assert!(
            writer.as_ref().is_err_and(named) && reader.as_ref().is_err_and(named),
            "{writer:?} {reader:?}"
        );
        drop(held);
        assert!(Lease::take(&lock).is_ok());
        Ok(())
    }

    /// `try_clone` is the copy of the descriptor a child holds from its creation to its `exec`.
    #[test]
    fn a_dropped_lease_is_free_while_a_copy_of_its_descriptor_stays_open() -> TestResult {
        let temp = TempDir::new()?;
        let lock = temp.path().join(LOCK);
        let held = Lease::take(&lock)?;
        let copy = held.file.try_clone()?;
        drop(held);
        let taken_again = Lease::take(&lock);
        drop(copy);
        assert!(taken_again.is_ok(), "{taken_again:?}");
        Ok(())
    }

    #[test]
    fn a_copying_reader_makes_no_lock_file_and_holds_the_one_a_writer_made() -> TestResult {
        let temp = TempDir::new()?;
        let lock = temp.path().join(LOCK);
        let before_a_writer = Lease::hold_to_copy(&lock)?.is_some();
        let made = lock.exists();
        drop(Lease::take(&lock)?);
        let reader = Lease::hold_to_copy(&lock)?;
        let writer_kept_out = matches!(Lease::take(&lock), Err(LeaseError::LeaseHeld(_)));
        assert_eq!(
            (before_a_writer, made, reader.is_some(), writer_kept_out),
            (false, false, true, true)
        );
        Ok(())
    }
}
