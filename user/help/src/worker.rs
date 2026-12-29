//! Non-blocking background worker for disk help-directory loading and search.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};

use crate::corpus::{HelpCorpus, SearchHit};

/// Result pushed back from the background help worker thread.
#[derive(Clone, Debug)]
pub enum WorkerEvent {
    /// Finished scanning an optional disk help directory.
    DiskLoaded {
        corpus: HelpCorpus,
        loaded_count: usize,
        warning: Option<String>,
    },
    /// Completed an asynchronous search query.
    SearchReady {
        seq: u64,
        query: String,
        hits: Vec<SearchHit>,
    },
}

struct SharedState {
    stop: bool,
    pending_dir: Option<(String, bool)>, // (path, warn_if_missing)
    pending_search: Option<(u64, String)>,
    events: Vec<WorkerEvent>,
}

/// Background thread handling disk `.md` scans and ranked full-text search
/// so the `fe-ui` window loop never blocks on filesystem I/O.
pub struct HelpWorker {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl HelpWorker {
    pub fn spawn(initial_corpus: HelpCorpus) -> HelpWorker {
        let shared = Arc::new((
            Mutex::new(SharedState {
                stop: false,
                pending_dir: None,
                pending_search: None,
                events: Vec::new(),
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            let mut corpus = initial_corpus;
            loop {
                let (dir_req, search_req) = {
                    let (lock, cv) = &*bg;
                    let mut st = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    loop {
                        if st.stop {
                            return;
                        }
                        if st.pending_dir.is_some() || st.pending_search.is_some() {
                            break (st.pending_dir.take(), st.pending_search.take());
                        }
                        let (st2, _) = match cv.wait_timeout(st, Duration::from_millis(250)) {
                            Ok(v) => v,
                            Err(p) => p.into_inner(),
                        };
                        st = st2;
                    }
                };

                if let Some((dir, warn_if_missing)) = dir_req {
                    let mut updated = HelpCorpus::builtin();
                    let (loaded_count, warning) = match updated.merge_from_dir(&dir) {
                        Ok(n) => (n, None),
                        Err(msg) => (0, if warn_if_missing { Some(msg) } else { None }),
                    };
                    corpus = updated.clone();
                    let (lock, _) = &*bg;
                    let mut st = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    st.events.push(WorkerEvent::DiskLoaded {
                        corpus: updated,
                        loaded_count,
                        warning,
                    });
                }

                if let Some((seq, query)) = search_req {
                    let hits = corpus.search(&query);
                    let (lock, _) = &*bg;
                    let mut st = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    st.events
                        .push(WorkerEvent::SearchReady { seq, query, hits });
                }
            }
        });

        HelpWorker {
            shared,
            handle: Some(handle),
        }
    }

    /// Requests a background scan of `dir` for `.md` help pages.
    pub fn load_dir(&self, dir: String, warn_if_missing: bool) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.pending_dir = Some((dir, warn_if_missing));
        cv.notify_one();
    }

    /// Queues a background search query (coalescing superseded keystrokes).
    pub fn request_search(&self, seq: u64, query: String) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.pending_search = Some((seq, query));
        cv.notify_one();
    }

    /// Non-blocking drain of all completed worker events.
    pub fn poll_events(&self) -> Vec<WorkerEvent> {
        let (lock, _) = &*self.shared;
        let Ok(mut st) = lock.try_lock() else {
            return Vec::new();
        };
        core::mem::take(&mut st.events)
    }

    pub fn stop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            st.stop = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for HelpWorker {
    fn drop(&mut self) {
        self.stop();
    }
}
