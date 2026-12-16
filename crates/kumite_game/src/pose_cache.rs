//! Exact result cache for `shown_pose`. Caches the bone pose only; the
//! placement matrix is always recomputed by the caller.

use glam::Mat4;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

const CAP: usize = 64;

/// Starts at 1 so that 0 can mean "not applicable" inside `PoseKey`.
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

/// Names one content state of the pose-read fields of a `Body`.
/// `fresh()` on construction and after every mutation of those fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PoseVersion(u64);

impl PoseVersion {
    pub(crate) fn fresh() -> Self {
        Self(NEXT_VERSION.fetch_add(1, Ordering::Relaxed))
    }
    pub(crate) fn get(self) -> u64 {
        self.0
    }
}

/// Everything `shown_pose` reads. Cheap fields first so a mismatch exits early.
#[derive(PartialEq, Eq)]
pub(crate) struct PoseKey {
    pub(crate) body_ver: u64,
    pub(crate) body_root: usize,
    pub(crate) body_scale: i32,
    pub(crate) body_size: i32,
    /// bones, slots, twins, hidden lengths: tripwire only, not content.
    pub(crate) lens: [usize; 4],
    /// 0 unless `partner`.
    pub(crate) other_ver: u64,
    /// 0 unless `partner`.
    pub(crate) other_scale: i32,
    /// 0 unless `thrown`.
    pub(crate) other_size: i32,
    pub(crate) clip: Option<(usize, usize)>,
    pub(crate) partner: bool,
    pub(crate) thrown: bool,
    /// Flattened `Turns` plus `f32::to_bits` of the blend factor.
    pub(crate) ease: Option<([i16; 162], u32)>,
}

struct Entry {
    key: PoseKey,
    pose: Vec<Mat4>,
    used: u64,
}

pub(crate) struct PoseCache {
    entries: Vec<Entry>,
    tick: u64,
}

impl PoseCache {
    pub(crate) const fn new() -> Self {
        Self { entries: Vec::new(), tick: 0 }
    }

    pub(crate) fn get(&mut self, key: &PoseKey) -> Option<Vec<Mat4>> {
        self.tick += 1;
        let t = self.tick;
        for e in self.entries.iter_mut() {
            if e.key == *key {
                e.used = t;
                return Some(e.pose.clone());
            }
        }
        None
    }

    pub(crate) fn put(&mut self, key: PoseKey, pose: &[Mat4]) {
        self.tick += 1;
        let t = self.tick;
        if let Some(e) = self.entries.iter_mut().find(|e| e.key == key) {
            e.pose.clear();
            e.pose.extend_from_slice(pose);
            e.used = t;
            return;
        }
        if self.entries.len() >= CAP {
            let mut idx = 0;
            let mut min = u64::MAX;
            for (i, e) in self.entries.iter().enumerate() {
                if e.used < min {
                    min = e.used;
                    idx = i;
                }
            }
            self.entries.swap_remove(idx);
        }
        self.entries.push(Entry { key, pose: pose.to_vec(), used: t });
    }
}

// One cache per thread: no locks, no Send/Sync requirements. The borrow is
// never held while the uncached pose is computed.
thread_local! {
    static CACHE: RefCell<PoseCache> = const { RefCell::new(PoseCache::new()) };
    static STATS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

pub(crate) fn lookup(key: &PoseKey) -> Option<Vec<Mat4>> {
    let hit = CACHE.with(|c| c.borrow_mut().get(key));
    STATS.with(|s| {
        let (h, m) = s.get();
        s.set(if hit.is_some() { (h + 1, m) } else { (h, m + 1) });
    });
    hit
}

pub(crate) fn store(key: PoseKey, pose: &[Mat4]) {
    CACHE.with(|c| c.borrow_mut().put(key, pose));
}

/// (hits, misses) for the calling thread.
pub fn pose_cache_stats() -> (u64, u64) {
    STATS.with(|s| s.get())
}

#[cfg(feature = "pose-cache-verify")]
fn mat_bits(m: &Mat4) -> [u32; 16] {
    let cols = m.to_cols_array();
    let mut out = [0u32; 16];
    for (d, s) in out.iter_mut().zip(cols.iter()) {
        *d = s.to_bits();
    }
    out
}

#[cfg(feature = "pose-cache-verify")]
pub(crate) fn assert_same_mat4(what: &str, a: &Mat4, b: &Mat4) {
    assert!(mat_bits(a) == mat_bits(b), "pose-cache-verify: {what} differs\n a={a:?}\n b={b:?}");
}

#[cfg(feature = "pose-cache-verify")]
pub(crate) fn assert_same_pose(what: &str, cached: &[Mat4], fresh: &[Mat4]) {
    assert!(cached.len() == fresh.len(), "pose-cache-verify: {what}: bone count {} vs {}", cached.len(), fresh.len());
    for (i, (a, b)) in cached.iter().zip(fresh.iter()).enumerate() {
        assert!(mat_bits(a) == mat_bits(b), "pose-cache-verify: {what}: bone {i} differs\n cached={a:?}\n fresh={b:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> PoseKey {
        PoseKey { body_ver: n, body_root: 0, body_scale: 0, body_size: 4096, lens: [0; 4], other_ver: 0, other_scale: 0, other_size: 0, clip: Some((1, 2)), partner: false, thrown: false, ease: None }
    }

    fn pose(n: usize) -> Vec<Mat4> {
        vec![Mat4::from_translation(glam::Vec3::splat(n as f32)); 3]
    }

    #[test]
    fn versions_are_unique_and_nonzero() {
        let a = PoseVersion::fresh();
        let b = PoseVersion::fresh();
        assert!(a != b);
        assert!(a.get() != 0 && b.get() != 0);
    }

    #[test]
    fn every_key_field_distinguishes() {
        let mut ease_last = [0i16; 162];
        ease_last[161] = 1;
        let variants = vec![
            PoseKey { body_ver: 2, ..key(1) },
            PoseKey { body_root: 1, ..key(1) },
            PoseKey { body_scale: 1, ..key(1) },
            PoseKey { body_size: 1, ..key(1) },
            PoseKey { lens: [1, 0, 0, 0], ..key(1) },
            PoseKey { lens: [0, 0, 0, 1], ..key(1) },
            PoseKey { other_ver: 9, ..key(1) },
            PoseKey { other_scale: 1, ..key(1) },
            PoseKey { other_size: 1, ..key(1) },
            PoseKey { clip: Some((1, 3)), ..key(1) },
            PoseKey { clip: None, ..key(1) },
            PoseKey { partner: true, ..key(1) },
            PoseKey { thrown: true, ..key(1) },
            PoseKey { ease: Some(([0; 162], 0)), ..key(1) },
            PoseKey { ease: Some((ease_last, 0)), ..key(1) },
            PoseKey { ease: Some(([0; 162], 1)), ..key(1) },
        ];
        for v in &variants {
            assert!(*v != key(1));
        }
    }

    #[test]
    fn lru_evicts_least_recently_used() {
        let mut c = PoseCache::new();
        for i in 0..CAP as u64 {
            c.put(key(i), &pose(i as usize));
        }
        assert!(c.get(&key(0)).is_some()); // refresh 0
        c.put(key(1000), &pose(1)); // evicts key(1), the oldest untouched
        assert!(c.get(&key(1)).is_none());
        assert!(c.get(&key(0)).is_some());
        assert!(c.get(&key(1000)).is_some());
        assert_eq!(c.entries.len(), CAP);
    }

    #[test]
    fn put_same_key_replaces() {
        let mut c = PoseCache::new();
        c.put(key(1), &pose(1));
        c.put(key(1), &pose(2));
        assert_eq!(c.entries.len(), 1);
        assert!(c.get(&key(1)).unwrap() == pose(2));
    }

    #[test]
    fn lookup_store_stats() {
        // Each test runs on its own thread, so the thread-local stats start at zero.
        assert!(lookup(&key(5)).is_none());
        store(key(5), &pose(5));
        assert!(lookup(&key(5)).unwrap() == pose(5));
        assert_eq!(pose_cache_stats(), (1, 1));
    }
}
