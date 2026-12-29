//! One admission gate for both hotkeys. A ticket follows a clip through background
//! verification, even after another recording has started. The idle replay buffer
//! never acquires one.
use std::sync::{Arc, Condvar, Mutex};

#[derive(Default)]
struct State {
    closing: bool,
    active: usize,
}

#[derive(Default, Clone)]
pub(super) struct ClipJobs {
    inner: Arc<(Mutex<State>, Condvar)>,
}

pub(super) struct ClipJob(ClipJobs);

impl ClipJobs {
    pub fn begin(&self) -> Option<ClipJob> {
        let mut state = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closing {
            return None;
        }
        state.active += 1;
        Some(ClipJob(self.clone()))
    }

    pub fn close(&self, value: bool) {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closing = value;
    }

    pub fn closing(&self) -> bool {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closing
    }

    pub fn pending(&self) -> bool {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            != 0
    }

    pub fn wait(&self) {
        let (lock, done) = &*self.inner;
        let state = lock.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            done.wait_while(state, |s| s.active != 0)
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
}

impl Drop for ClipJob {
    fn drop(&mut self) {
        let (lock, done) = &*self.0.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        if state.active == 0 {
            done.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_releases_job_and_cancelled_exit_reopens_both_entry_points() {
        let jobs = ClipJobs::default();
        let save = |ok: bool| -> Result<(), ()> {
            let _job = jobs.begin().ok_or(())?;
            if !ok {
                return Err(());
            }
            Ok(())
        };
        assert!(save(false).is_err());
        assert!(!jobs.pending());
        jobs.close(true);
        assert!(save(true).is_err());
        jobs.close(false);
        assert!(save(true).is_ok());
        assert!(!jobs.pending());
    }
}
