//! Stable, compatibility-checked batching for adjacent static stage strips.
//!
//! Sky strips deliberately remain individual: their sorted index order and per-mesh spin
//! binding are meaningful. Static runs merge only adjacent strips with identical blend
//! pipeline and texture, preserving triangle/index order. A run is used at draw time only
//! when every member passes the original per-mesh culls.

use crate::{MeshList, StaticMesh, StaticVertex, Texture};
use std::collections::HashMap;
use std::sync::Arc;
use wgpu::util::DeviceExt as _;

const MAX_VERTICES: usize = 65_536;
const MAX_INDICES: usize = 196_608;

pub struct StripBatch {
    pub start: usize,
    pub len: usize,
    pub members: Vec<usize>,
    pub blend: u8,
    pub texture_key: usize,
    pub mesh_keys: Vec<usize>,
    pub vbuf: wgpu::Buffer,
    pub ibuf: wgpu::Buffer,
    pub index_count: u32,
}

impl StripBatch {
    /// The descriptors still identify this exact consecutive list after the sky prefix grows
    /// (e.g. an ending adds late props). Refuse stale runs rather than risk drawing wrong data.
    pub fn matches(&self, strips: &[(usize, bool, usize)], statics: &[&StaticMesh]) -> bool {
        self.matches_view(strips, MeshList::refs(statics))
    }

    /// Same matching predicate as `matches`, without requiring a temporary reference slice.
    pub(crate) fn matches_view(&self, strips: &[(usize, bool, usize)], statics: MeshList<'_, StaticMesh>) -> bool {
        let Some(entries) = strips.get(self.start..self.start.saturating_add(self.len)) else { return false };
        if entries.len() != self.len || self.members.len() != self.len || self.mesh_keys.len() != self.len {
            return false;
        }
        entries.iter().zip(&self.members).zip(&self.mesh_keys).all(|((&(base, is_sky, index), &member), &mesh_key)| {
            let Some(mesh) = statics.get(member) else { return false };
            base == 0
                && !is_sky
                && index == member
                && mesh.blend == self.blend
                && Arc::as_ptr(&mesh.texture) as usize == self.texture_key
                && std::ptr::from_ref(&mesh.vbuf) as usize == mesh_key
                && mesh.sorted.is_none()
                && mesh.spin.is_none()
                && !mesh.late
                && !mesh.first
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StripBatchStats {
    pub source_draws: usize,
    pub merged_runs: usize,
    /// Maximum draw calls removed when every source strip in a run survives culling.
    pub max_saved_draws: usize,
}

struct CompactMesh {
    vertices: Vec<StaticVertex>,
    indices: Vec<u32>,
}

struct PendingRun {
    start: usize,
    blend: u8,
    texture: Arc<Texture>,
    members: Vec<usize>,
    mesh_keys: Vec<usize>,
    vertices: Vec<StaticVertex>,
    indices: Vec<u32>,
}

fn compact_mesh(vertices: &[StaticVertex], indices: &[u32]) -> Option<CompactMesh> {
    // Combining index streams is equivalent only when each source finishes a whole triangle.
    if indices.is_empty() || !indices.len().is_multiple_of(3) || indices.len() > MAX_INDICES {
        return None;
    }
    let mut remap = HashMap::<u32, u32>::new();
    let mut compact_vertices = Vec::new();
    let mut compact_indices = Vec::with_capacity(indices.len());
    for &old in indices {
        let source = vertices.get(old as usize)?;
        let new = if let Some(&new) = remap.get(&old) {
            new
        } else {
            if compact_vertices.len() >= MAX_VERTICES {
                return None;
            }
            let new = u32::try_from(compact_vertices.len()).ok()?;
            compact_vertices.push(*source);
            remap.insert(old, new);
            new
        };
        compact_indices.push(new);
    }
    Some(CompactMesh { vertices: compact_vertices, indices: compact_indices })
}

fn flush(device: &wgpu::Device, pending: &mut Option<PendingRun>, batches: &mut Vec<StripBatch>, stats: &mut StripBatchStats) {
    let Some(run) = pending.take() else { return };
    if run.members.len() < 2 || run.indices.is_empty() {
        return;
    }
    let Ok(index_count) = u32::try_from(run.indices.len()) else { return };
    let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("ordered stage-strip run vertices"),
        contents: bytemuck::cast_slice(&run.vertices),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ibuf =
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("ordered stage-strip run indices"), contents: bytemuck::cast_slice(&run.indices), usage: wgpu::BufferUsages::INDEX });
    stats.source_draws += run.members.len();
    stats.merged_runs += 1;
    stats.max_saved_draws += run.members.len() - 1;
    batches.push(StripBatch {
        start: run.start,
        len: run.members.len(),
        members: run.members,
        blend: run.blend,
        texture_key: Arc::as_ptr(&run.texture) as usize,
        mesh_keys: run.mesh_keys,
        vbuf,
        ibuf,
        index_count,
    });
}

/// Build GPU runs from the same canonical stage strip list used by `render_with`. Source
/// arrays line up with `statics`; failures are conservative (the legacy per-mesh draws win).
pub fn build(device: &wgpu::Device, statics: &[StaticMesh], sky: &[StaticMesh], source_vertices: &[Vec<StaticVertex>], source_indices: &[&[u32]]) -> (Vec<StripBatch>, StripBatchStats) {
    let mut strips = Vec::new();
    crate::build_strips(statics, sky, &mut strips);
    let mut batches = Vec::new();
    let mut stats = StripBatchStats::default();
    let mut pending: Option<PendingRun> = None;

    for (strip_index, &(base, is_sky, mesh_index)) in strips.iter().enumerate() {
        let candidate =
            if base == 0 && !is_sky { statics.get(mesh_index).filter(|mesh| (1..=4).contains(&mesh.blend) && mesh.sorted.is_none() && mesh.spin.is_none() && !mesh.late && !mesh.first) } else { None };
        let Some(mesh) = candidate else {
            flush(device, &mut pending, &mut batches, &mut stats);
            continue;
        };
        let Some((vertices, indices)) = source_vertices.get(mesh_index).zip(source_indices.get(mesh_index)) else {
            flush(device, &mut pending, &mut batches, &mut stats);
            continue;
        };
        if indices.len() != mesh.count as usize {
            flush(device, &mut pending, &mut batches, &mut stats);
            continue;
        }
        let Some(compact) = compact_mesh(vertices, indices) else {
            flush(device, &mut pending, &mut batches, &mut stats);
            continue;
        };

        let same_key = pending.as_ref().is_some_and(|run| run.blend == mesh.blend && Arc::ptr_eq(&run.texture, &mesh.texture));
        if pending.is_some() && !same_key {
            flush(device, &mut pending, &mut batches, &mut stats);
        }
        let would_exceed = pending.as_ref().is_some_and(|run| run.vertices.len() + compact.vertices.len() > MAX_VERTICES || run.indices.len() + compact.indices.len() > MAX_INDICES);
        if would_exceed {
            flush(device, &mut pending, &mut batches, &mut stats);
        }
        let run = pending.get_or_insert_with(|| PendingRun {
            start: strip_index,
            blend: mesh.blend,
            texture: Arc::clone(&mesh.texture),
            members: Vec::new(),
            mesh_keys: Vec::new(),
            vertices: Vec::new(),
            indices: Vec::new(),
        });
        let base_vertex = match u32::try_from(run.vertices.len()) {
            Ok(base) => base,
            Err(_) => {
                flush(device, &mut pending, &mut batches, &mut stats);
                continue;
            }
        };
        let Some(remapped) = compact.indices.iter().map(|&index| base_vertex.checked_add(index)).collect::<Option<Vec<_>>>() else {
            flush(device, &mut pending, &mut batches, &mut stats);
            continue;
        };
        run.vertices.extend(compact.vertices);
        run.indices.extend(remapped);
        run.members.push(mesh_index);
        run.mesh_keys.push(std::ptr::from_ref(&mesh.vbuf) as usize);
    }
    flush(device, &mut pending, &mut batches, &mut stats);
    (batches, stats)
}

// ===== strip_mega_batches, slice 1/3: pure planning data (no wgpu device, renderer, diag or buffers) =====

/// One source strip inside a mega segment. `index_start`/`index_count` count *indices* (not bytes) in the
/// segment's shared index list. Indices are already absolute in the segment's shared vertex list, so every
/// sub-range draws with base_vertex 0. `index_count` is a non-zero multiple of 3 (whole triangles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MegaMember {
    pub strip_index: usize,
    pub mesh_index: usize,
    pub index_start: u32,
    pub index_count: u32,
}

/// CPU-side plan for one contiguous same-blend/same-texture segment of eligible static strips.
/// `members` cover strips `start..start + len` in order and tile `indices` without gaps.
pub struct MegaStripPlan {
    pub start: usize,
    pub len: usize,
    pub blend: u8,
    pub texture_key: usize,
    pub mesh_keys: Vec<usize>,
    pub members: Vec<MegaMember>,
    pub vertices: Vec<StaticVertex>,
    pub indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MegaStripStats {
    pub source_draws: usize,
    pub plans: usize,
    pub max_saved_draws: usize,
    // Ledger 138: why mega plans are empty (device B mega_draws=0).
    pub strips_total: usize,
    pub reject_base_sky: usize,
    pub reject_ineligible: usize,
    pub reject_missing_source: usize,
    pub reject_count_mismatch: usize,
    pub reject_compact: usize,
    pub plans_len1_dropped: usize,
    pub uploaded: usize,
}
impl MegaStripStats {
    pub fn summary(&self, toggle_on: bool) -> String {
        format!(
            "mega-build: toggle={} strips={} plans={} uploaded={} source_draws={} max_saved={} reject_base_sky={} reject_ineligible={} reject_missing_source={} reject_count_mismatch={} reject_compact={} plans_len1_dropped={}",
            toggle_on, self.strips_total, self.plans, self.uploaded, self.source_draws, self.max_saved_draws,
            self.reject_base_sky, self.reject_ineligible, self.reject_missing_source, self.reject_count_mismatch,
            self.reject_compact, self.plans_len1_dropped
        )
    }
}

impl MegaStripPlan {
    #[allow(dead_code)] // slice-1 predicate; uploaded batch carries its own
    pub(crate) fn matches_view(&self, strips: &[(usize, bool, usize)], statics: MeshList<'_, StaticMesh>) -> bool {
        let Some(entries) = strips.get(self.start..self.start.saturating_add(self.len)) else { return false };
        if entries.len() != self.len || self.members.len() != self.len || self.mesh_keys.len() != self.len {
            return false;
        }
        entries.iter().zip(&self.members).zip(&self.mesh_keys).enumerate().all(|(offset, ((&(base, is_sky, index), member), &mesh_key))| {
            let Some(mesh) = statics.get(member.mesh_index) else { return false };
            base == 0
                && !is_sky
                && index == member.mesh_index
                && member.strip_index == self.start + offset
                && mesh.blend == self.blend
                && Arc::as_ptr(&mesh.texture) as usize == self.texture_key
                && std::ptr::from_ref(&mesh.vbuf) as usize == mesh_key
                && mesh.sorted.is_none()
                && mesh.spin.is_none()
                && !mesh.late
                && !mesh.first
        })
    }
}

struct PendingMega {
    start: usize,
    blend: u8,
    texture: Arc<Texture>,
    members: Vec<MegaMember>,
    mesh_keys: Vec<usize>,
    vertices: Vec<StaticVertex>,
    indices: Vec<u32>,
}

fn flush_mega(pending: &mut Option<PendingMega>, plans: &mut Vec<MegaStripPlan>, stats: &mut MegaStripStats) {
    let Some(run) = pending.take() else { return };
    if run.members.is_empty() || run.indices.is_empty() {
        return;
    }
    debug_assert!(run.members.iter().enumerate().all(|(offset, member)| member.strip_index == run.start + offset));
    debug_assert_eq!(run.members.last().map(|member| (member.index_start + member.index_count) as usize), Some(run.indices.len()));
    stats.source_draws += run.members.len();
    stats.plans += 1;
    stats.max_saved_draws += run.members.len() - 1;
    plans.push(MegaStripPlan {
        start: run.start,
        len: run.members.len(),
        blend: run.blend,
        texture_key: Arc::as_ptr(&run.texture) as usize,
        mesh_keys: run.mesh_keys,
        members: run.members,
        vertices: run.vertices,
        indices: run.indices,
    });
}

/// Mega counterpart of `build()` without a device: same eligibility and flush points.
/// Failures are conservative: the strip stays on the legacy per-mesh path.
pub fn build_mega_plans(statics: &[StaticMesh], sky: &[StaticMesh], source_vertices: &[Vec<StaticVertex>], source_indices: &[&[u32]]) -> (Vec<MegaStripPlan>, MegaStripStats) {
    let mut strips = Vec::new();
    crate::build_strips(statics, sky, &mut strips);
    let mut plans = Vec::new();
    let mut stats = MegaStripStats::default();
    let mut pending: Option<PendingMega> = None;
    stats.strips_total = strips.len();
    for (strip_index, &(base, is_sky, mesh_index)) in strips.iter().enumerate() {
        let candidate =
            if base == 0 && !is_sky { statics.get(mesh_index).filter(|mesh| (1..=4).contains(&mesh.blend) && mesh.sorted.is_none() && mesh.spin.is_none() && !mesh.late && !mesh.first) } else { None };
        let Some(mesh) = candidate else {
            if base != 0 || is_sky {
                stats.reject_base_sky += 1;
            } else {
                stats.reject_ineligible += 1;
            }
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        };
        let Some((vertices, indices)) = source_vertices.get(mesh_index).zip(source_indices.get(mesh_index)) else {
            stats.reject_missing_source += 1;
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        };
        if indices.len() != mesh.count as usize {
            stats.reject_count_mismatch += 1;
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        }
        let Some(compact) = compact_mesh(vertices, indices) else {
            stats.reject_compact += 1;
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        };
        let same_key = pending.as_ref().is_some_and(|run| run.blend == mesh.blend && Arc::ptr_eq(&run.texture, &mesh.texture));
        if pending.is_some() && !same_key {
            flush_mega(&mut pending, &mut plans, &mut stats);
        }
        let would_exceed = pending.as_ref().is_some_and(|run| run.vertices.len() + compact.vertices.len() > MAX_VERTICES || run.indices.len() + compact.indices.len() > MAX_INDICES);
        if would_exceed {
            flush_mega(&mut pending, &mut plans, &mut stats);
        }
        let run = pending.get_or_insert_with(|| PendingMega {
            start: strip_index,
            blend: mesh.blend,
            texture: Arc::clone(&mesh.texture),
            members: Vec::new(),
            mesh_keys: Vec::new(),
            vertices: Vec::new(),
            indices: Vec::new(),
        });
        let (Ok(base_vertex), Ok(index_start), Ok(index_count)) = (u32::try_from(run.vertices.len()), u32::try_from(run.indices.len()), u32::try_from(compact.indices.len())) else {
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        };
        let Some(remapped) = compact.indices.iter().map(|&index| base_vertex.checked_add(index)).collect::<Option<Vec<_>>>() else {
            flush_mega(&mut pending, &mut plans, &mut stats);
            continue;
        };
        run.vertices.extend(compact.vertices);
        run.indices.extend(remapped);
        run.members.push(MegaMember { strip_index, mesh_index, index_start, index_count });
        run.mesh_keys.push(std::ptr::from_ref(&mesh.vbuf) as usize);
    }
    flush_mega(&mut pending, &mut plans, &mut stats);
    (plans, stats)
}

/// Coalesces consecutive visible members into `(index_start, index_count)` draw ranges.
/// A culled member always closes the open range; ranges join only when exactly adjacent.
pub fn plan_visible_ranges(members: &[MegaMember], visible: &[bool]) -> Vec<(u32, u32)> {
    fn close(open: &mut Option<(u32, u32)>, ranges: &mut Vec<(u32, u32)>) {
        if let Some((start, end)) = open.take() {
            ranges.push((start, end - start));
        }
    }
    let mut ranges = Vec::new();
    let mut open: Option<(u32, u32)> = None;
    for (member, &is_visible) in members.iter().zip(visible) {
        let Some(end) = member.index_start.checked_add(member.index_count).filter(|_| is_visible) else {
            close(&mut open, &mut ranges);
            continue;
        };
        if member.index_count == 0 {
            continue;
        }
        open = match open {
            Some((start, open_end)) if open_end == member.index_start => Some((start, end)),
            _ => {
                close(&mut open, &mut ranges);
                Some((member.index_start, end))
            }
        };
    }
    close(&mut open, &mut ranges);
    ranges
}

/// Ledger 116 (slice 2): a slice-1 plan uploaded to GPU buffers.
/// `members` tile the index buffer; visible members draw as coalesced
/// sub-ranges (`plan_visible_ranges`), culled members are skipped
/// without killing the segment. Plans with `len < 2` are never
/// uploaded (no draw saved, geometry duplicated) — legacy draws them.
pub struct MegaStripBatch {
    pub start: usize,
    pub len: usize,
    pub blend: u8,
    pub texture_key: usize,
    pub mesh_keys: Vec<usize>,
    pub members: Vec<MegaMember>,
    pub vbuf: wgpu::Buffer,
    pub ibuf: wgpu::Buffer,
}

impl MegaStripBatch {
    /// Same predicate as `MegaStripPlan::matches_view`, on the uploaded
    /// batch. A stale/mismatched batch must fall back to legacy draws
    /// before any draw side effect.
    pub(crate) fn matches_view(&self, strips: &[(usize, bool, usize)], statics: MeshList<'_, StaticMesh>) -> bool {
        let Some(entries) = strips.get(self.start..self.start.saturating_add(self.len)) else { return false };
        if entries.len() != self.len || self.members.len() != self.len || self.mesh_keys.len() != self.len {
            return false;
        }
        entries.iter().zip(&self.members).zip(&self.mesh_keys).enumerate().all(|(offset, ((&(base, is_sky, index), member), &mesh_key))| {
            let Some(mesh) = statics.get(member.mesh_index) else { return false };
            base == 0
                && !is_sky
                && index == member.mesh_index
                && member.strip_index == self.start + offset
                && mesh.blend == self.blend
                && Arc::as_ptr(&mesh.texture) as usize == self.texture_key
                && std::ptr::from_ref(&mesh.vbuf) as usize == mesh_key
                && mesh.sorted.is_none()
                && mesh.spin.is_none()
                && !mesh.late
                && !mesh.first
        })
    }
}

/// Upload slice-1 plans with at least two members. Stats count only
/// uploaded batches, so `max_saved_draws` is the real ceiling.
pub fn build_mega(device: &wgpu::Device, statics: &[StaticMesh], sky: &[StaticMesh], source_vertices: &[Vec<StaticVertex>], source_indices: &[&[u32]]) -> (Vec<MegaStripBatch>, MegaStripStats) {
    let (plans, plan_stats) = build_mega_plans(statics, sky, source_vertices, source_indices);
    let mut batches = Vec::new();
    let mut stats = MegaStripStats {
        strips_total: plan_stats.strips_total,
        reject_base_sky: plan_stats.reject_base_sky,
        reject_ineligible: plan_stats.reject_ineligible,
        reject_missing_source: plan_stats.reject_missing_source,
        reject_count_mismatch: plan_stats.reject_count_mismatch,
        reject_compact: plan_stats.reject_compact,
        ..Default::default()
    };
    for plan in plans {
        if plan.len < 2 || plan.indices.is_empty() || plan.vertices.is_empty() {
            stats.plans_len1_dropped += 1;
            continue;
        }
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mega stage-strip segment vertices"),
            contents: bytemuck::cast_slice(&plan.vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mega stage-strip segment indices"),
            contents: bytemuck::cast_slice(&plan.indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        stats.source_draws += plan.len;
        stats.plans += 1;
        stats.uploaded += 1;
        stats.max_saved_draws += plan.len - 1;
        batches.push(MegaStripBatch { start: plan.start, len: plan.len, blend: plan.blend, texture_key: plan.texture_key, mesh_keys: plan.mesh_keys, members: plan.members, vbuf, ibuf });
    }
    (batches, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(x: f32) -> StaticVertex {
        StaticVertex { pos: [x, 0.0, 0.0], uv: [x, 0.0], color: [1.0; 4], cell: [0.0; 4], normal: [0.0; 4] }
    }

    #[test]
    fn compaction_keeps_indexed_triangle_sequence_and_vertex_values() {
        let vertices = [vertex(0.0), vertex(1.0), vertex(2.0), vertex(3.0)];
        let compact = compact_mesh(&vertices, &[2, 1, 0, 2, 0, 3]).expect("valid triangle indices compact");
        assert_eq!(compact.indices, [0, 1, 2, 0, 2, 3]);
        assert_eq!(compact.vertices.iter().map(|v| v.pos).collect::<Vec<_>>(), [vertices[2].pos, vertices[1].pos, vertices[0].pos, vertices[3].pos]);
    }

    #[test]
    fn compaction_rejects_partial_triangles_and_invalid_indices() {
        let vertices = [vertex(0.0), vertex(1.0), vertex(2.0)];
        assert!(compact_mesh(&vertices, &[0, 1, 2, 0]).is_none());
        assert!(compact_mesh(&vertices, &[0, 1, 3]).is_none());
    }

    // Ledger 117 (Arena slice 3, adapted to the real slice-1/2 API):
    // MegaMember / plan_visible_ranges / build_mega_plans /
    // MegaStripPlan::matches_view. StaticMesh needs GPU buffers, so
    // matches_view is exercised on its stale/mismatched rejections,
    // which must fall back to legacy draws before any side effect.
    fn member(strip_index: usize, index_start: u32, index_count: u32) -> MegaMember {
        MegaMember { strip_index, mesh_index: strip_index, index_start, index_count }
    }

    fn tiling_members() -> Vec<MegaMember> {
        vec![member(0, 0, 6), member(1, 6, 3), member(2, 9, 12), member(3, 21, 3)]
    }

    #[test]
    fn mega_visible_ranges_coalesce_all_visible_into_one_draw() {
        assert_eq!(plan_visible_ranges(&tiling_members(), &[true, true, true, true]), vec![(0, 24)]);
    }

    #[test]
    fn mega_visible_ranges_culled_member_splits_without_killing_run() {
        // The whole point of strip_mega_batches: one culled member no
        // longer rejects the segment; neighbours still coalesce.
        assert_eq!(plan_visible_ranges(&tiling_members(), &[true, false, true, true]), vec![(0, 6), (9, 15)]);
        assert_eq!(plan_visible_ranges(&tiling_members(), &[false, true, true, false]), vec![(6, 15)]);
        assert_eq!(plan_visible_ranges(&tiling_members(), &[true, false, false, true]), vec![(0, 6), (21, 3)]);
    }

    #[test]
    fn mega_visible_ranges_empty_and_all_culled_draw_nothing() {
        assert!(plan_visible_ranges(&[], &[]).is_empty());
        assert!(plan_visible_ranges(&tiling_members(), &[false, false, false, false]).is_empty());
        // Missing visibility flags count as culled, never as visible.
        assert_eq!(plan_visible_ranges(&tiling_members(), &[true]), vec![(0, 6)]);
        assert!(plan_visible_ranges(&tiling_members(), &[]).is_empty());
    }

    #[test]
    fn mega_visible_ranges_never_merge_across_gap_zero_or_overflow() {
        // Non-adjacent index ranges stay separate draws.
        let gapped = vec![member(0, 0, 3), member(1, 9, 3)];
        assert_eq!(plan_visible_ranges(&gapped, &[true, true]), vec![(0, 3), (9, 3)]);
        // A zero-length member draws nothing and does not break adjacency.
        let zero = vec![member(0, 0, 6), member(1, 6, 0), member(2, 6, 3)];
        assert_eq!(plan_visible_ranges(&zero, &[true, true, true]), vec![(0, 9)]);
        // An overflowing member is never drawn and closes the open range.
        let overflow = vec![member(0, 0, 6), member(1, u32::MAX - 2, 6), member(2, 6, 3)];
        assert_eq!(plan_visible_ranges(&overflow, &[true, true, true]), vec![(0, 6), (6, 3)]);
    }

    #[test]
    fn mega_build_plans_empty_input_is_empty() {
        let (plans, stats) = build_mega_plans(&[], &[], &[], &[]);
        assert!(plans.is_empty());
        assert_eq!(stats, MegaStripStats::default());
    }

    fn plan(start: usize, len: usize, members: Vec<MegaMember>, mesh_keys: Vec<usize>) -> MegaStripPlan {
        MegaStripPlan { start, len, blend: 1, texture_key: 0, mesh_keys, members, vertices: Vec::new(), indices: Vec::new() }
    }

    #[test]
    fn mega_plan_matches_view_rejects_stale_and_mismatched() {
        let strips = [(0usize, false, 0usize), (0, false, 1)];
        let empty_statics: &[StaticMesh] = &[];
        // Members point at meshes that no longer exist.
        let stale = plan(0, 2, vec![member(0, 0, 3), member(1, 3, 3)], vec![1, 2]);
        assert!(!stale.matches_view(&strips, MeshList::slice(empty_statics)));
        // Start beyond the strip list.
        let out_of_range = plan(5, 2, vec![member(5, 0, 3), member(6, 3, 3)], vec![1, 2]);
        assert!(!out_of_range.matches_view(&strips, MeshList::slice(empty_statics)));
        // Member/key counts disagreeing with len.
        let short_members = plan(0, 2, vec![member(0, 0, 3)], vec![1, 2]);
        assert!(!short_members.matches_view(&strips, MeshList::slice(empty_statics)));
        let short_keys = plan(0, 2, vec![member(0, 0, 3), member(1, 3, 3)], vec![1]);
        assert!(!short_keys.matches_view(&strips, MeshList::slice(empty_statics)));
        // Empty plan against empty strips is vacuously consistent only
        // when len is really zero; a len-2 plan never matches nothing.
        assert!(!stale.matches_view(&[], MeshList::slice(empty_statics)));
    }
}
