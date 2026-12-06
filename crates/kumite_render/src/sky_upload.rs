//! One frame's sky index-range writes, gathered into one staging blob plus a list of GPU copies.
//! (Round 28, Claude reply #11: `Queue::write_buffer` allocates a fresh staging buffer per call,
//! and the round-27 log shows ~14 changed sky ranges a frame costing milliseconds each under
//! load. Gathering the frame's ranges into one blob makes it one `write_buffer` into a persistent
//! staging buffer plus one `copy_buffer_to_buffer` per changed mesh in the frame's encoder — the
//! same bytes land in each index buffer, only the transport changes. Pure bookkeeping, no wgpu,
//! so the deferred-vs-direct equivalence is testable without a GPU.)

/// `len` bytes at `src` in the blob go to `dst_offset` (bytes) of `dst`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCopy<D> {
    pub dst: D,
    pub dst_offset: u64,
    pub src: u64,
    pub len: u64,
}

#[derive(Debug)]
pub struct SkyUploads<D> {
    blob: Vec<u8>,
    copies: Vec<PendingCopy<D>>,
}

impl<D> Default for SkyUploads<D> {
    fn default() -> Self {
        Self { blob: Vec::new(), copies: Vec::new() }
    }
}

impl<D> SkyUploads<D> {
    /// Queue `indices` to land at `dst_offset` bytes of `dst`. Offsets stay multiples of 4.
    pub fn push(&mut self, dst: D, dst_offset: u64, indices: &[u32]) {
        if indices.is_empty() {
            return;
        }
        let bytes: &[u8] = bytemuck::cast_slice(indices);
        let src = self.blob.len() as u64;
        self.blob.extend_from_slice(bytes);
        self.copies.push(PendingCopy { dst, dst_offset, src, len: bytes.len() as u64 });
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.blob.len()
    }

    pub fn count(&self) -> usize {
        self.copies.len()
    }

    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    pub fn copies(&self) -> &[PendingCopy<D>] {
        &self.copies
    }

    /// Keeps both allocations, so a steady frame allocates nothing here.
    pub fn clear(&mut self) {
        self.blob.clear();
        self.copies.clear();
    }
}

/// Staging buffer size for `need` bytes: a power of two, at least 64 KiB, growing at least twofold.
pub fn staging_capacity(need: u64, have: u64) -> u64 {
    need.max(have.saturating_mul(2)).max(64 << 10).next_power_of_two()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sort_order::changed_range;
    use std::collections::HashMap;

    struct Rng(u64);
    impl Rng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 32) as u32
        }
    }

    fn apply(up: &SkyUploads<u32>, gpu: &mut HashMap<u32, Vec<u32>>) {
        for c in up.copies() {
            let bytes = &up.blob()[c.src as usize..(c.src + c.len) as usize];
            let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b)).collect();
            let at = (c.dst_offset / 4) as usize;
            gpu.entry(c.dst).or_default()[at..at + words.len()].copy_from_slice(&words);
        }
    }

    #[test]
    fn deferred_copies_leave_the_gpu_exactly_where_direct_writes_would() {
        let lens = [30usize, 3, 300, 99, 6, 600];
        let made: Vec<Vec<u32>> = lens.iter().map(|&n| (0..n as u32).collect()).collect();
        let start: HashMap<u32, Vec<u32>> = made.iter().enumerate().map(|(m, v)| (m as u32, v.clone())).collect();
        let (mut direct, mut deferred) = (start.clone(), start);
        let mut last: Vec<Vec<u32>> = vec![Vec::new(); lens.len()]; // the shadow starts empty, the buffers hold the as-made indices
        let mut up = SkyUploads::<u32>::default();
        let mut rng = Rng(0xC0FFEE);
        for frame in 0..300 {
            for m in 0..lens.len() {
                let mut now = if last[m].is_empty() { made[m].clone() } else { last[m].clone() };
                match rng.next_u32() % 8 {
                    0 => {} // the same order again
                    1 => {
                        for i in (1..now.len()).rev() {
                            now.swap(i, rng.next_u32() as usize % (i + 1));
                        }
                    }
                    _ => {
                        for _ in 0..1 + rng.next_u32() % 4 {
                            let (a, b) = (rng.next_u32() as usize % now.len(), rng.next_u32() as usize % now.len());
                            now.swap(a, b);
                        }
                    }
                }
                if let Some(range) = changed_range(&mut last[m], &now) {
                    if let Some(g) = direct.get_mut(&(m as u32)) {
                        g[range.clone()].copy_from_slice(&now[range.clone()]);
                    }
                    up.push(m as u32, (range.start * 4) as u64, &now[range]);
                }
            }
            if frame % 7 == 3 {
                continue; // a frame that never reaches its encoder: the pending copies carry over
            }
            apply(&up, &mut deferred);
            up.clear();
            assert_eq!(deferred, direct, "frame {frame}");
        }
        apply(&up, &mut deferred);
        assert_eq!(deferred, direct);
        for m in 0..lens.len() {
            assert_eq!(deferred[&(m as u32)], last[m], "mesh {m}: the GPU holds exactly what the shadow says");
        }
    }

    #[test]
    fn offsets_stay_aligned_and_empty_pushes_add_nothing() {
        let mut up = SkyUploads::<u32>::default();
        up.push(1, 8, &[]);
        assert!(up.is_empty());
        up.push(1, 8, &[1, 2, 3]);
        up.push(2, 0, &[4]);
        assert_eq!((up.count(), up.bytes()), (2, 16));
        assert!(up.copies().iter().all(|c| c.src % 4 == 0 && c.len % 4 == 0 && c.dst_offset % 4 == 0));
        assert_eq!(up.copies()[1], PendingCopy { dst: 2, dst_offset: 0, src: 12, len: 4 });
        up.clear();
        assert!(up.is_empty() && up.bytes() == 0);
    }

    #[test]
    fn staging_grows_in_powers_of_two_and_never_below_the_need() {
        assert_eq!(staging_capacity(1, 0), 64 << 10);
        assert_eq!(staging_capacity(100_000, 0), 131_072);
        assert_eq!(staging_capacity(70_000, 65_536), 131_072);
        assert_eq!(staging_capacity(10, 262_144), 524_288); // asked to grow: at least twice what it had
        assert!(staging_capacity(1 << 40, 0) >= 1 << 40);
    }
}
