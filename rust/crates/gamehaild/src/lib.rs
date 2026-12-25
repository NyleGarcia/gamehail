//! The `gamehaild` daemon's own parts: the `claude` backend, the pipeline and screenshots.
//! `main.rs` holds the command line; a library so the tests in `tests/` can reach these.

use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Child,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

pub mod advanced;
pub mod backend;
pub mod bridge;
pub mod card;
pub mod cards;
pub mod drafts;
pub mod hotkeys;
pub mod lab;
pub mod mcp;
pub mod names;
pub mod notes;
pub mod obs;
pub mod outputs;
pub mod pipeline;
pub mod prewarm;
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

/// End `child`: SIGTERM, and SIGKILL when it is still running after `grace`. `false` when it
/// had to be killed.
pub(crate) fn terminate(child: &mut Child, grace: Duration) -> bool {
    if !matches!(child.try_wait(), Ok(None)) {
        return true;
    }
    if let Some(pid) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    if wait_for(child, grace) {
        return true;
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// Tells a background thread to end, and wakes it if it is waiting (`threading.Event`).
#[derive(Default)]
pub struct Stop {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    pub fn set(&self) {
        *lock(&self.set) = true;
        self.changed.notify_all();
    }

    pub fn is_set(&self) -> bool {
        *lock(&self.set)
    }

    /// Wait up to `limit`, less when it is set meanwhile. Returns whether it is set.
    pub fn wait(&self, limit: Duration) -> bool {
        let waited = self
            .changed
            .wait_timeout_while(lock(&self.set), limit, |set| !*set);
        *waited.unwrap_or_else(PoisonError::into_inner).0
    }
}
