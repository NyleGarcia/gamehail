//! The `gamehaild` daemon's own parts: the `claude` backend, the pipeline and screenshots.
//! `main.rs` holds the command line; a library so the tests in `tests/` can reach these.

use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Child,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

pub mod backend;
pub mod pipeline;
pub mod screen;

/// Lock, and carry on if another thread panicked while holding it: one failed question must
/// not take every later one with it.
pub(crate) fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The first executable called `name` on `PATH` (`shutil.which`).
pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|file| {
            file.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Wait for `child` to exit, for at most `limit`. `false` when it is still running.
pub(crate) fn wait_for(child: &mut Child, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while let Ok(None) = child.try_wait() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}
