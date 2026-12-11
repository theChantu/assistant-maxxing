//! Temporary folders for tests.
//!
//! A test's database folder can't always be deleted when the test ends: on Windows a file can't be
//! removed while open, and the connection pool closes its connections in the background after the
//! test has finished. `tempfile` then gives up silently, and every run left hundreds of databases
//! in the system's temporary folder.
//!
//! So each test process makes its folders inside one run folder of its own, under
//! `assistant-maxxing-tests`, and holds a lock on that run folder until it exits. The first test to
//! ask for a folder removes the run folders of processes that have finished, whose files are all
//! closed by then. Whatever one run leaves behind is gone by the end of the next.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime},
};

use tempfile::TempDir;

/// The file in each run folder that its process keeps locked while it runs.
const LOCK: &str = "running.lock";

/// A run folder without a lock file is one whose process stopped before taking the lock; this
/// long after it was made, it is safe to remove.
const UNLOCKED_GRACE: Duration = Duration::from_secs(60);

/// This process's run folder, and the open lock file that marks it as in use.
struct Run {
    path: PathBuf,
    _lock: File,
}

/// A new temporary folder for one test, removed when it is dropped if nothing still has it open,
/// and otherwise by the next test run.
pub(crate) fn tempdir() -> io::Result<TempDir> {
    tempfile::Builder::new()
        .prefix("test-")
        .tempdir_in(run_folder()?)
}

fn run_folder() -> io::Result<&'static Path> {
    static RUN: OnceLock<Run> = OnceLock::new();
    static SETUP: Mutex<()> = Mutex::new(());
    if let Some(run) = RUN.get() {
        return Ok(&run.path);
    }
    // Tests start together; only the first sets up, the rest wait and use its folder.
    let _setting_up = SETUP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(run) = RUN.get() {
        return Ok(&run.path);
    }
    let root = std::env::temp_dir().join("assistant-maxxing-tests");
    std::fs::create_dir_all(&root)?;
    remove_finished_runs(&root);
    let path = tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(&root)?
        .keep();
    let lock = File::create(path.join(LOCK))?;
    lock.lock()?;
    Ok(&RUN.get_or_init(|| Run { path, _lock: lock }).path)
}

/// Removes the run folders under `root` whose process has finished: its lock can be taken, or it
/// never took one and is old enough not to be starting up.
fn remove_finished_runs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && finished(&path) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn finished(run: &Path) -> bool {
    match File::open(run.join(LOCK)) {
        Ok(lock) => lock.try_lock().is_ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::metadata(run)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| {
                SystemTime::now()
                    .duration_since(modified)
                    .is_ok_and(|age| age > UNLOCKED_GRACE)
            }),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with_database(root: &Path, name: &str) -> PathBuf {
        let run = root.join(name);
        std::fs::create_dir_all(run.join("test-1")).unwrap();
        std::fs::write(run.join("test-1").join("assistant.db"), b"data").unwrap();
        run
    }

    #[test]
    fn removes_finished_runs_and_keeps_running_ones() {
        let root = tempfile::tempdir().unwrap();
        let running = run_with_database(root.path(), "run-running");
        let held = File::create(running.join(LOCK)).unwrap();
        held.lock().unwrap();
        let finished = run_with_database(root.path(), "run-finished");
        File::create(finished.join(LOCK)).unwrap();
        let starting = run_with_database(root.path(), "run-starting");

        remove_finished_runs(root.path());

        assert!(running.join("test-1").join("assistant.db").exists());
        assert!(!finished.exists());
        assert!(
            starting.exists(),
            "a new run folder may not have taken its lock yet"
        );
    }

    #[test]
    fn test_folders_live_in_this_runs_folder() {
        let directory = tempdir().unwrap();
        let run = directory.path().parent().unwrap();
        assert!(run.join(LOCK).exists());
        assert!(!finished(run), "this process holds its run's lock");
    }
}
