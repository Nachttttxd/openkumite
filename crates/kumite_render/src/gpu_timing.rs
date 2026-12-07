//! Conditional render-pass timestamp readback for the device profiler.
//!
//! The renderer owns one encoder and submits once per frame. This module owns a
//! small ring of query/readback resources; slots remain busy until their async map
//! callback has consumed and unmapped the buffer.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const SLOT_COUNT: usize = 3;
const PASS_COUNT: usize = 15;
const QUERY_COUNT: u32 = (PASS_COUNT * 2) as u32;
const READBACK_BYTES: u64 = QUERY_COUNT as u64 * 8;
const RESOLVE_BYTES: u64 = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Pass {
    Main = 0,
    EarlyModels = 1,
    ResolveUnder = 2,
    ResolveFinal = 3,
    OverlayUnder = 4,
    Reload = 5,
    ShadowPicture = 6,
    Characters = 7,
    GlowDepth = 8,
    GlowColour = 9,
    GlowBlur0 = 10,
    GlowBlur1 = 11,
    GlowAdd = 12,
    Blit = 13,
    Overlay = 14,
}

impl Pass {
    const ALL: [Self; PASS_COUNT] = [
        Self::Main,
        Self::EarlyModels,
        Self::ResolveUnder,
        Self::ResolveFinal,
        Self::OverlayUnder,
        Self::Reload,
        Self::ShadowPicture,
        Self::Characters,
        Self::GlowDepth,
        Self::GlowColour,
        Self::GlowBlur0,
        Self::GlowBlur1,
        Self::GlowAdd,
        Self::Blit,
        Self::Overlay,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Main => "main-stage",
            Self::EarlyModels => "early-models",
            Self::ResolveUnder => "resolve-under",
            Self::ResolveFinal => "resolve-final",
            Self::OverlayUnder => "overlay-under",
            Self::Reload => "msaa-reload",
            Self::ShadowPicture => "shadow-picture",
            Self::Characters => "characters",
            Self::GlowDepth => "glow-depth",
            Self::GlowColour => "glow-colour",
            Self::GlowBlur0 => "glow-blur-0",
            Self::GlowBlur1 => "glow-blur-1",
            Self::GlowAdd => "glow-add",
            Self::Blit => "blit",
            Self::Overlay => "overlay",
        }
    }

    const fn query_range(self) -> std::ops::Range<u32> {
        let start = self as u32 * 2;
        start..start + 2
    }

    pub(super) const fn mask(self) -> u16 {
        1 << self as u8
    }
}

pub(super) fn writes(query_set: &wgpu::QuerySet, pass: Pass) -> wgpu::RenderPassTimestampWrites<'_> {
    let range = pass.query_range();
    wgpu::RenderPassTimestampWrites { query_set, beginning_of_pass_write_index: Some(range.start), end_of_pass_write_index: Some(range.end - 1) }
}

struct Slot {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    busy: Arc<AtomicBool>,
}

pub(super) struct GpuTimestamps {
    slots: [Slot; SLOT_COUNT],
    next_slot: usize,
    next_frame_id: u64,
    dropped_full: u64,
    period_ns: f64,
}

impl GpuTimestamps {
    pub(super) fn new(device: &wgpu::Device, period_ns: f64) -> Self {
        let slots = std::array::from_fn(|i| {
            let label = format!("gpu timestamp slot {i}");
            Slot {
                queries: device.create_query_set(&wgpu::QuerySetDescriptor { label: Some(&label), ty: wgpu::QueryType::Timestamp, count: QUERY_COUNT }),
                resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("GPU timestamp resolve"),
                    size: RESOLVE_BYTES,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("GPU timestamp readback"),
                    size: READBACK_BYTES,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                busy: Arc::new(AtomicBool::new(false)),
            }
        });
        Self { slots, next_slot: 0, next_frame_id: 0, dropped_full: 0, period_ns }
    }

    /// Reserve a slot without waiting. `None` means the ring is full; callers
    /// then omit writes, resolve, copy and mapping for this frame.
    pub(super) fn reserve(&mut self) -> Option<usize> {
        for delta in 0..SLOT_COUNT {
            let index = (self.next_slot + delta) % SLOT_COUNT;
            if self.slots[index].busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                self.next_slot = (index + 1) % SLOT_COUNT;
                return Some(index);
            }
        }
        self.dropped_full = self.dropped_full.saturating_add(1);
        log::warn!("gpu-timestamp: ring full; skipped frame (total skipped {})", self.dropped_full);
        None
    }

    pub(super) fn query_set(&self, slot: usize) -> &wgpu::QuerySet {
        &self.slots[slot].queries
    }

    pub(super) fn cancel(&self, slot: usize) {
        self.slots[slot].busy.store(false, Ordering::Release);
    }

    /// Resolve the selected pass pairs and copy each pair into its stable
    /// eight-byte-indexed readback location in the same frame encoder.
    pub(super) fn encode_readback(&self, slot: usize, mask: u16, encoder: &mut wgpu::CommandEncoder) {
        let resources = &self.slots[slot];
        for pass in Pass::ALL {
            if mask & pass.mask() == 0 {
                continue;
            }
            let range = pass.query_range();
            let destination_offset = u64::from(range.start) * 8;
            encoder.resolve_query_set(&resources.queries, range, &resources.resolve, 0);
            encoder.copy_buffer_to_buffer(&resources.resolve, 0, &resources.readback, destination_offset, 16);
        }
    }

    /// Begin mapping only after the queue submission. The callback receives the
    /// originating submission's frame ID, reads and unmaps, then releases the slot.
    pub(super) fn map_submitted(&mut self, slot: usize, mask: u16, device: &wgpu::Device) {
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let resources = &self.slots[slot];
        let buffer = resources.readback.clone();
        let callback_buffer = buffer.clone();
        let busy = Arc::clone(&resources.busy);
        let period_ns = self.period_ns;
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            match result {
                Ok(()) => {
                    match callback_buffer.slice(..).get_mapped_range() {
                        Ok(mapped) => {
                            for pass in Pass::ALL {
                                if mask & pass.mask() == 0 {
                                    continue;
                                }
                                let range = pass.query_range();
                                let start_offset = range.start as usize * 8;
                                let end_offset = (range.end as usize - 1) * 8;
                                let start = u64::from_ne_bytes(mapped[start_offset..start_offset + 8].try_into().unwrap_or([0; 8]));
                                let end = u64::from_ne_bytes(mapped[end_offset..end_offset + 8].try_into().unwrap_or([0; 8]));
                                let elapsed_ms = end.saturating_sub(start) as f64 * period_ns / 1_000_000.0;
                                log::info!("gpu-timestamp: frame={} pass={} ms={:.4}", frame_id, pass.label(), elapsed_ms);
                            }
                        }
                        Err(error) => log::warn!("gpu-timestamp: frame={frame_id} mapped-range failed: {error}"),
                    }
                    callback_buffer.unmap();
                }
                Err(error) => log::warn!("gpu-timestamp: frame={frame_id} map failed: {error}"),
            }
            busy.store(false, Ordering::Release);
        });
        // Poll exactly once without waiting so native backends can deliver map callbacks.
        // This is called only while the renderer profiler is enabled.
        if let Err(error) = device.poll(wgpu::PollType::Poll) {
            log::warn!("gpu-timestamp: nonblocking poll failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_ranges_are_unique_pairs_and_masks_are_unique() {
        let mut seen = 0u32;
        let mut masks = 0u16;
        for pass in Pass::ALL {
            let range = pass.query_range();
            assert_eq!(range.end - range.start, 2);
            assert_eq!(seen & (1u32 << range.start), 0);
            assert_eq!(seen & (1u32 << (range.start + 1)), 0);
            seen |= (1 << range.start) | (1 << (range.start + 1));
            assert_eq!(masks & pass.mask(), 0);
            masks |= pass.mask();
        }
        assert_eq!(seen, (1u32 << QUERY_COUNT) - 1);
        assert_eq!(masks, (1 << PASS_COUNT) - 1);
    }

    #[test]
    fn readback_layout_fits_query_pairs_and_resolve_alignment_is_met() {
        assert_eq!(READBACK_BYTES, PASS_COUNT as u64 * 16);
        assert_eq!(RESOLVE_BYTES % wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT, 0);
        for pass in Pass::ALL {
            assert!(u64::from(pass.query_range().start) * 8 + 16 <= READBACK_BYTES);
        }
    }
}
