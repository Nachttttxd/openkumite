//! Background loading for the select screen: one worker thread runs jobs in order; the main
//! thread takes finished results one per call, so a GPU upload can be paced at one per frame.
//! wasm has no threads: a job runs inside `poll_one`, one per call.
//!
//! (Round 20, from Claude's code reply #5 — the module the select-stutter fix is built on,
//! staged here before the device numbers land. The wiring against `Posers::step`/`load`
//! waits on the select-load/select-gpu profiler numbers: which phase dominates decides
//! whether the Preloader parses characters off-thread, paces GPU uploads, or both.)

use std::collections::HashSet;
use std::hash::Hash;

type Job<V> = Box<dyn FnOnce() -> V + Send>;

pub struct Preloader<K, V> {
    pending: HashSet<K>,
    #[cfg(not(target_arch = "wasm32"))]
    jobs: std::sync::mpsc::Sender<(K, Job<V>)>,
    #[cfg(not(target_arch = "wasm32"))]
    done: std::sync::mpsc::Receiver<(K, Option<V>)>,
    #[cfg(target_arch = "wasm32")]
    queue: std::collections::VecDeque<(K, Job<V>)>,
}

impl<K: Eq + Hash + Clone + Send + 'static, V: Send + 'static> Default for Preloader<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash + Clone + Send + 'static, V: Send + 'static> Preloader<K, V> {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new() -> Self {
        let (jobs, jobs_rx) = std::sync::mpsc::channel::<(K, Job<V>)>();
        let (done_tx, done) = std::sync::mpsc::channel::<(K, Option<V>)>();
        // Detached: when the Preloader drops, `jobs` closes and the worker ends after its current job.
        let spawned = std::thread::Builder::new().name("preload".into()).spawn(move || {
            for (key, job) in jobs_rx {
                // a job that panics (a corrupt file) reports None instead of wedging the queue
                let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).ok();
                if done_tx.send((key, value)).is_err() {
                    break;
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("preload: cannot start the worker thread: {e}");
        }
        Self { pending: HashSet::new(), jobs, done }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn new() -> Self {
        Self { pending: HashSet::new(), queue: std::collections::VecDeque::new() }
    }

    /// Queue `job` under `key`. False (and nothing queued) if that key is already pending.
    pub fn request(&mut self, key: K, job: impl FnOnce() -> V + Send + 'static) -> bool {
        if !self.pending.insert(key.clone()) {
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.jobs.send((key.clone(), Box::new(job))).is_err() {
            self.pending.remove(&key); // the worker never started or has gone
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        self.queue.push_back((key, Box::new(job)));
        true
    }

    pub fn is_pending(&self, key: &K) -> bool {
        self.pending.contains(key)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// At most one finished job per call. `None` inside means the job panicked.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_one(&mut self) -> Option<(K, Option<V>)> {
        let (key, value) = self.done.try_recv().ok()?;
        self.pending.remove(&key);
        Some((key, value))
    }

    #[cfg(target_arch = "wasm32")]
    pub fn poll_one(&mut self) -> Option<(K, Option<V>)> {
        let (key, job) = self.queue.pop_front()?;
        let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).ok();
        self.pending.remove(&key);
        Some((key, value))
    }
}

/// Roster positions to preload around `cursor`: nearest first, forward before back, never the
/// cursor, no repeats. `wrap` makes the roster a ring. A grid screen should map its own
/// neighbourhood onto roster order and pass the result through the same pacing.
pub fn neighbours(cursor: usize, len: usize, radius: usize, wrap: bool) -> Vec<usize> {
    let mut out = Vec::new();
    if cursor >= len {
        return out;
    }
    for d in 1..=radius {
        let (fwd, back) = if wrap { (Some((cursor + d) % len), Some((cursor + len - d % len) % len)) } else { (Some(cursor + d).filter(|&i| i < len), cursor.checked_sub(d)) };
        for i in [fwd, back].into_iter().flatten() {
            if i != cursor && !out.contains(&i) {
                out.push(i);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn drain(p: &mut Preloader<u32, u32>, want: usize) -> Vec<(u32, Option<u32>)> {
        let mut got = Vec::new();
        let start = Instant::now();
        while got.len() < want && start.elapsed() < Duration::from_secs(5) {
            match p.poll_one() {
                Some(r) => got.push(r),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        got
    }

    #[test]
    fn every_job_returns_once_in_order() {
        let mut p = Preloader::new();
        for k in 1..=3u32 {
            assert!(p.request(k, move || k * 10));
        }
        assert_eq!(drain(&mut p, 3), vec![(1, Some(10)), (2, Some(20)), (3, Some(30))]);
        assert_eq!(p.pending_len(), 0);
        assert!(p.poll_one().is_none());
    }

    #[test]
    fn a_pending_key_is_not_queued_twice_but_can_be_requested_again_after_it_is_taken() {
        let mut p = Preloader::new();
        assert!(p.request(7u32, || 1u32));
        assert!(!p.request(7, || 2));
        assert!(p.is_pending(&7));
        assert_eq!(drain(&mut p, 1), vec![(7, Some(1))]);
        assert!(p.request(7, || 3));
        assert_eq!(drain(&mut p, 1), vec![(7, Some(3))]);
    }

    #[test]
    fn a_panicking_job_reports_none_and_does_not_block_the_next() {
        let mut p = Preloader::new();
        assert!(p.request(1u32, || -> u32 { panic!("corrupt model") }));
        assert!(p.request(2, || 20));
        assert_eq!(drain(&mut p, 2), vec![(1, None), (2, Some(20))]);
    }

    #[test]
    fn neighbours_go_outwards_and_respect_the_edges() {
        assert_eq!(neighbours(5, 10, 2, false), vec![6, 4, 7, 3]);
        assert_eq!(neighbours(0, 10, 2, false), vec![1, 2]);
        assert_eq!(neighbours(9, 10, 2, false), vec![8, 7]);
        assert_eq!(neighbours(0, 10, 2, true), vec![1, 9, 2, 8]);
        assert_eq!(neighbours(0, 3, 5, true), vec![1, 2]);
        assert!(neighbours(0, 0, 3, true).is_empty());
        assert!(neighbours(4, 4, 3, false).is_empty());
    }
}
