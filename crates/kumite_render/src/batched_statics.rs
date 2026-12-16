//! Per-material, per-tile merged static meshes for the opaque main pass.
//!
//! (Round 13, from Claude's code reply #3, adapted to the real code. Gated behind a runtime
//! flag — `KUMITE_BATCH` or `kumite_batch.txt` — default off; the stage loader builds it and
//! the main loop draws it, per blend bucket 0 and 4, right after that bucket's `set_pipeline`.)
//!
//! VERIFIED against the repo (round 13): `StaticVertex` is `bytemuck::Pod` (lib.rs:128);
//! static meshes are already in world space; `Texture` and `StaticVertex` are `crate::Texture`
//! and `crate::StaticVertex`; the static pipeline's layout includes group 2 (the spin layout,
//! lib.rs:1104), so the shared identity spin group binds there, though `vs_static` never reads
//! it; a batch's vertices keep their `cell.w`, so a floor-cell mesh is still moved by whole
//! windows — and a batch holding one is culled by the CPU cell cull (`FrameCull::off`, round 27),
//! which models the shader's wrap and reach test, instead of the old never-cull rule (round 23,
//! when every stage mesh on device had `cell.w > 0.5` and excluding floor-cell meshes emptied
//! the batcher entirely).
//!
//! What the draw loops branch on, and where it lands: `blend` is in the key (0 or 4 only);
//! `late`/`first` are always false for statics (only `sorted_mesh` sky meshes set them, via
//! `.late()`/`.first()`); `flat` only gates the glow colour pass, which never sees blend 0/4;
//! `sorted`/`spin` never occur on a `static_mesh` mesh. So `flags` is 0 for every batchable
//! static today — it exists so a future branch has somewhere to go, not because one does now.

use crate::cell_cull::{CellSpan, FrameCull};
use crate::draw_state::DrawState;
use crate::static_batch::{self, BatchError, BatchLimits, Indices, MeshSrc, PlanStats};
use crate::{StaticVertex, Texture};
use glam::Vec3;
use std::collections::HashMap;
use std::sync::Arc;
use wgpu::util::DeviceExt as _;

/// What the stage loader already has for one batchable mesh. Only pass meshes for which
/// `static_batch::batchable(..)` is true. `cells` marks a floor-cell mesh (any vertex with
/// `cell.w > 0.5`): its batch's span is computed from the vertices' `cell` arrays at build
/// time, so the batch is culled by the cell test, not by its bounds. Everything else
/// the draw loops branch on (`first`, `late`, `flat`, ...) must be encoded in `flags`, or the
/// mesh must not be passed.
pub struct BatchInput<'a> {
    pub texture: &'a Arc<Texture>,
    pub blend: u8,
    pub flags: u8,
    /// A floor-cell mesh (any vertex's `cell.w > 0.5`).
    pub cells: bool,
    pub bounds: [Vec3; 2],
    pub vertices: &'a [StaticVertex],
    pub indices: Option<&'a [u32]>,
}

/// One stage static supplied to the floor-only mega-batcher. Unlike `BatchInput`,
/// this deliberately carries no GPU texture handle or pipeline flags: the floor
/// shadow shader samples only the shadow picture at group 1.
pub struct FloorShadowInput<'a> {
    pub texture_key: usize,
    pub blend: u8,
    pub bounds: [Vec3; 2],
    pub vertices: &'a [StaticVertex],
    pub indices: Option<&'a [u32]>,
}

/// An index/vertex buffer for one spatial group of floor-shadow statics.
pub struct FloorShadowMegaBatch {
    pub vbuf: wgpu::Buffer,
    pub ibuf: wgpu::Buffer,
    pub format: wgpu::IndexFormat,
    pub count: u32,
    /// Union of the members' real bounds, not their flat tiling anchors.
    pub bounds: [Vec3; 2],
    /// Union of the members' floor-cell spans; Some means cell-aware culling.
    pub cell_span: Option<CellSpan>,
    /// Input indices in ascending source-static order.
    pub members: Vec<usize>,
}
impl FloorShadowMegaBatch {
    pub fn has_cells(&self) -> bool {
        self.cell_span.is_some()
    }
}

/// Floor-only batches plus the source statics which must retain per-mesh drawing.
/// Owned by `BatchedStatics`, so the buffers share the stage lifetime.
pub struct FloorShadowMegaBatches {
    pub batches: Vec<FloorShadowMegaBatch>,
    /// Source-static indices whose bounds are non-finite or whose individual mesh
    /// exceeds the same per-batch limits as the main static planner.
    pub loose: Vec<usize>,
    /// Vertex bytes duplicated into the floor-only GPU buffers.
    pub vertex_bytes: u64,
}

/// Every floor-shadow material uses one key: texture, blend and static flags are
/// irrelevant because this pipeline binds the shadow picture at group 1 and does
/// not bind/sample the mesh texture.
#[inline]
fn floor_shadow_key(_texture_key: usize, _blend: u8) -> u64 {
    0
}

/// Shared pure planning path for the builder and coverage tests. It uses the same
/// cell-span/tile-anchor policy and BatchLimits as the main static batcher.
fn floor_shadow_plan(inputs: &[FloorShadowInput<'_>], limits: BatchLimits) -> Result<(Vec<Option<CellSpan>>, static_batch::Plan), BatchError> {
    let spans: Vec<Option<CellSpan>> = inputs.iter().map(|i| CellSpan::of(i.vertices.iter().map(|v| v.cell))).collect();
    let srcs: Vec<MeshSrc<'_>> = inputs
        .iter()
        .zip(&spans)
        .map(|(i, span)| MeshSrc { key: floor_shadow_key(i.texture_key, i.blend), bounds: static_batch::tile_anchor(i.bounds, *span), vertices: bytemuck::cast_slice(i.vertices), indices: i.indices })
        .collect();
    let plan = static_batch::plan(&srcs, std::mem::size_of::<StaticVertex>(), limits)?;
    Ok((spans, plan))
}

impl FloorShadowMegaBatches {
    pub fn build(device: &wgpu::Device, inputs: &[FloorShadowInput<'_>], limits: BatchLimits) -> Result<Self, BatchError> {
        let (spans, plan) = floor_shadow_plan(inputs, limits)?;
        let stride = std::mem::size_of::<StaticVertex>();
        let mut batches = Vec::with_capacity(plan.batches.len());
        let mut loose = plan.loose;
        let mut vertex_bytes = 0u64;

        for b in &plan.batches {
            let vertex_count = b.vertices.len().checked_div(stride).unwrap_or(0);
            let packed = static_batch::pack_indices(&b.indices, vertex_count);
            let format = match packed {
                Indices::U16(_) => wgpu::IndexFormat::Uint16,
                Indices::U32(_) => wgpu::IndexFormat::Uint32,
            };
            let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("floor-shadow mega vertices"), contents: &b.vertices, usage: wgpu::BufferUsages::VERTEX });
            let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("floor-shadow mega indices"), contents: packed.bytes(), usage: wgpu::BufferUsages::INDEX });
            vertex_bytes += b.vertices.len() as u64;

            // `plan` tiles by the cell span, but its bounds are unions of those
            // degenerate anchors. Culling must use the true source bounds.
            let bounds = b.members.iter().filter_map(|&m| inputs.get(m)).map(|i| i.bounds).reduce(|a, c| [a[0].min(c[0]), a[1].max(c[1])]).unwrap_or(b.bounds);
            let cell_span = CellSpan::union_all(b.members.iter().map(|&m| spans.get(m).copied().flatten()));
            batches.push(FloorShadowMegaBatch { vbuf, ibuf, format, count: u32::try_from(packed.len()).unwrap_or(u32::MAX), bounds, cell_span, members: b.members.clone() });
        }

        loose.sort_unstable();
        loose.dedup();
        // Minimise (but cannot eliminate) cross-tile ordering changes. Each batch's
        // own member order is already ascending, as produced by `static_batch::plan`.
        batches.sort_by_key(|b| b.members.first().copied().unwrap_or(usize::MAX));
        Ok(Self { batches, loose, vertex_bytes })
    }
}

pub struct GpuBatch {
    pub key: u64,
    pub blend: u8,
    pub texture: Arc<Texture>,
    pub vbuf: wgpu::Buffer,
    pub ibuf: wgpu::Buffer,
    pub format: wgpu::IndexFormat,
    pub count: u32,
    /// Union of the members' real bounds (not the tiling anchors).
    pub bounds: [Vec3; 2],
    /// Union of the members' floor-cell spans (`CellSpan::union_all`); None when no member has a floor-cell vertex.
    pub cell_span: Option<CellSpan>,
    /// The original input indices this batch holds, ascending (round 32: the ordered
    /// draw list is built from these; the default path does not read them).
    pub members: Vec<usize>,
}

impl GpuBatch {
    pub fn has_cells(&self) -> bool {
        self.cell_span.is_some()
    }
    /// Certainly not visible this frame (see `FrameCull::off`).
    pub fn off(&self, cull: &FrameCull) -> bool {
        cull.off(self.bounds, self.cell_span)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HazardReport {
    pub total: usize,
    pub sample: Vec<(usize, usize)>,
}

pub struct BatchedStatics {
    pub batches: Vec<GpuBatch>,
    /// Per input index: true if the mesh is drawn by a batch, so the per-mesh loop must skip it.
    pub batched: Vec<bool>,
    /// Input indices to draw individually, after the batches.
    pub loose: Vec<usize>,
    /// Every batched input index in plan order (batch by batch, members as packed):
    /// the order the batches draw their meshes in. Round 30's A/B isolation chain
    /// renders per-mesh in this order (the C0 step) to separate draw order from the
    /// cull predicates. Loose inputs are not in it; they draw after the batches.
    pub member_order: Vec<usize>,
    /// Draw order for the ordered path (round 32): `Batch(id)` / `Loose(static index)`
    /// covering every static in original index order. Empty unless the batches were
    /// built with `ordered` — the render loops then take their default
    /// batch-then-mesh order.
    pub ordered_draw: Vec<static_batch::DrawItem>,
    pub stats: PlanStats,
    pub vertex_bytes: u64,
    pub hazards: Option<HazardReport>,
    /// Optional floor-only plan. None means the exact pre-mega floor path.
    pub floor_shadow_mega: Option<FloorShadowMegaBatches>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrawCounts {
    pub drawn: u32,
    pub culled: u32,
}

impl BatchedStatics {
    /// `ordered` (round 32): plan contiguous runs (`plan_runs`) instead of tiles and
    /// record `ordered_draw` in static-index space. `input_statics` maps each input
    /// to its index in the stage's statics (the inputs are only the batchable subset,
    /// so input indices are NOT static indices) and `num_statics` is the statics
    /// count; both are read only when `ordered` is on.
    pub fn build(device: &wgpu::Device, inputs: &[BatchInput<'_>], limits: BatchLimits, check_hazards: bool, ordered: bool, input_statics: &[usize], num_statics: usize) -> Result<Self, BatchError> {
        Self::build_with_extent(device, inputs, limits, check_hazards, ordered, input_statics, num_statics, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_with_extent(
        device: &wgpu::Device,
        inputs: &[BatchInput<'_>],
        limits: BatchLimits,
        check_hazards: bool,
        ordered: bool,
        input_statics: &[usize],
        num_statics: usize,
        max_extent: Option<f32>,
    ) -> Result<Self, BatchError> {
        let mut ids: HashMap<usize, u32> = HashMap::new();
        let mut textures: Vec<Arc<Texture>> = Vec::new();
        let mut srcs = Vec::with_capacity(inputs.len());
        // (round 27: each input's floor-cell span, from its vertices' `cell` arrays — the
        // batch's span is the union of its members', and `plan` tiles by the span centre.)
        let spans: Vec<Option<CellSpan>> = inputs.iter().map(|i| CellSpan::of(i.vertices.iter().map(|v| v.cell))).collect();
        for (inp, span) in inputs.iter().zip(&spans) {
            let addr = Arc::as_ptr(inp.texture) as usize;
            let id = *ids.entry(addr).or_insert_with(|| {
                textures.push(Arc::clone(inp.texture));
                u32::try_from(textures.len() - 1).unwrap_or(u32::MAX)
            });
            srcs.push(MeshSrc {
                key: static_batch::pack_key(id, inp.flags, inp.blend),
                bounds: static_batch::tile_anchor(inp.bounds, *span),
                vertices: bytemuck::cast_slice(inp.vertices),
                indices: inp.indices,
            });
        }
        let stride = std::mem::size_of::<StaticVertex>();
        let plan = if ordered {
            // (round 32: the ordered plan — contiguous runs, so interleaving batches
            // with loose meshes in index order reproduces the per-mesh order.
            // `max_extent` keeps each run's bounds small enough to cull.)
            const ORDERED_MAX_EXTENT: f32 = 100.0;
            static_batch::plan_runs(&srcs, stride, limits, ORDERED_MAX_EXTENT)?
        } else if let Some(max_extent) = max_extent {
            let real_bounds: Vec<[Vec3; 2]> = inputs.iter().map(|i| i.bounds).collect();
            static_batch::plan_spatial(&srcs, stride, limits, max_extent, &real_bounds)?
        } else {
            static_batch::plan(&srcs, stride, limits)?
        };
        let stats = static_batch::stats(&plan, inputs.len(), stride);
        log::info!("{}", stats.summary(stride));

        let hazards = check_hazards.then(|| {
            let bounds: Vec<[Vec3; 2]> = inputs.iter().map(|i| i.bounds).collect();
            let blends: Vec<u8> = inputs.iter().map(|i| i.blend).collect();
            let (total, sample) = static_batch::reorder_hazards(&bounds, &blends, &plan, 0.01, 8);
            log::info!("static batching: {total} draw-order hazards (overlapping meshes whose order flipped), first {sample:?}");
            HazardReport { total, sample }
        });

        let mut batched = vec![false; inputs.len()];
        let mut loose = plan.loose.clone();
        let mut vertex_bytes = 0u64;
        let mut batches = Vec::with_capacity(plan.batches.len());
        for b in &plan.batches {
            let id = usize::try_from(static_batch::texture_of(b.key)).unwrap_or(usize::MAX);
            let Some(texture) = textures.get(id) else {
                loose.extend(b.members.iter().copied()); // cannot happen; draw them individually rather than lose them
                continue;
            };
            for &m in &b.members {
                if let Some(f) = batched.get_mut(m) {
                    *f = true;
                }
            }
            let vertex_count = b.vertices.len().checked_div(stride).unwrap_or(0);
            let packed = static_batch::pack_indices(&b.indices, vertex_count);
            let format = match packed {
                Indices::U16(_) => wgpu::IndexFormat::Uint16,
                Indices::U32(_) => wgpu::IndexFormat::Uint32,
            };
            let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("static batch vertices"), contents: &b.vertices, usage: wgpu::BufferUsages::VERTEX });
            let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("static batch indices"), contents: packed.bytes(), usage: wgpu::BufferUsages::INDEX });
            vertex_bytes += b.vertices.len() as u64;
            // (round 27: the batch's floor-cell span is the union of its members' spans, and
            // its bounds are the members' real bounds — `b.bounds` is a union of tiling
            // anchors, which are degenerate boxes at y = 0, not where the meshes are.)
            let cell_span = CellSpan::union_all(b.members.iter().map(|&m| spans.get(m).copied().flatten()));
            let bounds = b.members.iter().filter_map(|&m| inputs.get(m)).map(|i| i.bounds).reduce(|a, c| [a[0].min(c[0]), a[1].max(c[1])]).unwrap_or(b.bounds);
            batches.push(GpuBatch {
                key: b.key,
                blend: static_batch::blend_of(b.key),
                texture: Arc::clone(texture),
                vbuf,
                ibuf,
                format,
                count: u32::try_from(packed.len()).unwrap_or(u32::MAX),
                bounds,
                cell_span,
                members: b.members.clone(),
            });
        }
        loose.sort_unstable();
        loose.dedup();
        // (from the real plan, not the GPU batches: a batch dropped above for a missing
        // texture — which cannot happen — would still name its members here, and the
        // isolation render would draw them per-mesh in plan order, which is the point)
        let member_order: Vec<usize> = plan.batches.iter().flat_map(|b| b.members.iter().copied()).collect();
        // (round 32: the ordered draw list, in static-index space — batch members are
        // mapped input -> static, and every static no batch holds (a loose input, a
        // non-batchable blend, a dropped batch's members) is a `Loose` item, so the
        // list covers the whole stage in index order)
        let ordered_draw = if ordered {
            let member_statics: Vec<Vec<usize>> = batches.iter().map(|b| b.members.iter().filter_map(|&m| input_statics.get(m).copied()).collect()).collect();
            build_draw_order(&member_statics, num_statics)
        } else {
            Vec::new()
        };
        log::info!("static batching: tile {:.1}, {} of {} batches hold floor cells", limits.cell_size, batches.iter().filter(|b| b.has_cells()).count(), batches.len());
        if ordered {
            let loose_statics = ordered_draw.iter().filter(|i| matches!(i, static_batch::DrawItem::Loose(_))).count();
            log::info!(
                "static batching: ordered plan, {} batches + {} loose = {} draws for {} statics (per-mesh would be {})",
                batches.len(),
                loose_statics,
                batches.len() + loose_statics,
                num_statics,
                num_statics
            );
        }
        Ok(Self { batches, batched, loose, member_order, ordered_draw, stats, vertex_bytes, hazards, floor_shadow_mega: None })
    }

    /// Some when the ordered plan was built (round 32): the render loops interleave
    /// batches and loose meshes in this order instead of batches-then-meshes.
    pub fn ordered(&self) -> Option<&[static_batch::DrawItem]> {
        if self.ordered_draw.is_empty() {
            None
        } else {
            Some(&self.ordered_draw)
        }
    }

    /// Draw the visible batches of one blend bucket. Call right after that bucket's
    /// `set_pipeline`, BEFORE the per-mesh loop for the loose and ineligible meshes.
    /// `identity_spin`: pass the shared identity spin group if the static pipeline's layout
    /// has group 2, otherwise None. (Round 20: the layout split — the static pipeline's layout
    /// is the two-group one now, so callers pass None; the parameter stays for the day a
    /// batchable shader reads the spin group.) `group_of` picks the texture's bind group (your
    /// `texture.group(filter)`). `cull` is the frame's cell cull (None: no culling — the
    /// `no_cull` bisect); a batch is dropped only when `FrameCull::off` says it is certainly
    /// not visible, which models the shader's wrap and reach test (round 27).
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, blend: u8, cull: Option<&FrameCull>, identity_spin: Option<&wgpu::BindGroup>, group_of: impl Fn(&Texture) -> &wgpu::BindGroup) -> DrawCounts {
        let mut state = DrawState::default(); // fresh: the caller has just set the pipeline
        if let Some(g) = identity_spin {
            pass.set_bind_group(2, g, &[]);
        }
        let mut counts = DrawCounts::default();
        for b in self.batches.iter().filter(|b| b.blend == blend) {
            if cull.is_some_and(|c| b.off(c)) {
                counts.culled += 1;
                continue;
            }
            state.group(pass, 1, group_of(b.texture.as_ref()));
            state.vertex0(pass, &b.vbuf, 0..b.vbuf.size());
            state.index(pass, &b.ibuf, 0..b.ibuf.size(), b.format);
            pass.draw_indexed(0..b.count, 0, 0..1);
            counts.drawn += 1;
        }
        counts
    }

    /// General form of `draw` for any pass that draws opaque / cut-out statics with the static
    /// vertex layout (round 14, from Claude's code reply #4). `keep` decides per batch (cull
    /// against the picture this pass renders to); `texture` is Some for passes that bind
    /// group 1 (main, glow depth) and None for passes that do not (floor shadow). For passes
    /// whose vertex shader may not wrap floor cells the way the main pass does, the caller's
    /// `keep` must itself keep every batch with `has_cells()` unless it models the wrap
    /// (round 27: the floor-shadow pass renders to the shadow picture, not the screen, so it
    /// keeps cell batches outright). Does not touch group 2: no static pipeline
    /// the callers use declares it (round 20's layout split), so there is nothing to bind —
    /// the floor-shadow and glow-depth passes bind no spin group at their start any more.
    pub fn draw_with(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        blend_ok: impl Fn(u8) -> bool,
        mut keep: impl FnMut(&GpuBatch) -> bool,
        texture: Option<&dyn Fn(&Texture) -> &wgpu::BindGroup>,
    ) -> DrawCounts {
        let mut state = DrawState::default(); // fresh: the caller has just set the pipeline
        let mut counts = DrawCounts::default();
        for b in self.batches.iter().filter(|b| blend_ok(b.blend)) {
            if !keep(b) {
                counts.culled += 1;
                continue;
            }
            if let Some(group_of) = texture {
                state.group(pass, 1, group_of(b.texture.as_ref()));
            }
            state.vertex0(pass, &b.vbuf, 0..b.vbuf.size());
            state.index(pass, &b.ibuf, 0..b.ibuf.size(), b.format);
            pass.draw_indexed(0..b.count, 0, 0..1);
            counts.drawn += 1;
        }
        counts
    }

    /// (batches the cell cull would drop, batches) among those with `blend_ok`, for the profile log.
    pub fn count_off(&self, cull: &FrameCull, blend_ok: impl Fn(u8) -> bool) -> (u32, u32) {
        self.batches.iter().filter(|b| blend_ok(b.blend)).fold((0, 0), |(off, all), b| (off + u32::from(b.off(cull)), all + 1))
    }
}

/// The ordered draw list (round 32): every `Batch(bid)` at its first member's static
/// index and every other static as `Loose(i)`, in static index order. A batch whose
/// texture was missing at build time never reaches `batch_members`, so its meshes
/// appear as `Loose` — the list still covers every static exactly once.
fn build_draw_order(batch_members: &[Vec<usize>], num_statics: usize) -> Vec<static_batch::DrawItem> {
    let mut batch_of = vec![None::<usize>; num_statics];
    for (bid, members) in batch_members.iter().enumerate() {
        for &m in members {
            if let Some(slot) = batch_of.get_mut(m) {
                *slot = Some(bid);
            }
        }
    }
    let mut emitted = vec![false; batch_members.len()];
    let mut out = Vec::with_capacity(num_statics);
    for (i, owner) in batch_of.iter().enumerate() {
        match owner {
            Some(bid) if !emitted[*bid] => {
                emitted[*bid] = true;
                out.push(static_batch::DrawItem::Batch(*bid));
            }
            Some(_) => {}
            None => out.push(static_batch::DrawItem::Loose(i)),
        }
    }
    out
}

#[cfg(test)]
mod ordered_tests {
    use super::build_draw_order;
    use crate::static_batch::DrawItem;

    #[test]
    fn draw_order_is_static_index_order() {
        // Batch 0 holds statics 0-1, static 2 is loose (a non-batchable blend or a
        // loose input), batch 1 holds 3-4, static 5 is loose.
        let order = build_draw_order(&[vec![0, 1], vec![3, 4]], 6);
        assert_eq!(order, vec![DrawItem::Batch(0), DrawItem::Loose(2), DrawItem::Batch(1), DrawItem::Loose(5)]);
    }

    #[test]
    fn dropped_batch_members_fall_back_to_loose() {
        // The batch that would have held statics 2-3 was dropped at build time, so
        // only batch 0 is listed; 2 and 3 still draw, in order.
        let order = build_draw_order(&[vec![0, 1]], 4);
        assert_eq!(order, vec![DrawItem::Batch(0), DrawItem::Loose(2), DrawItem::Loose(3)]);
    }

    #[test]
    fn no_batches_is_all_loose() {
        assert_eq!(build_draw_order(&[], 3), vec![DrawItem::Loose(0), DrawItem::Loose(1), DrawItem::Loose(2)]);
        assert!(build_draw_order(&[], 0).is_empty());
    }
}

#[cfg(test)]
mod floor_shadow_mega_tests {
    use super::{floor_shadow_key, floor_shadow_plan, FloorShadowInput};
    use crate::{static_batch::BatchLimits, StaticVertex};
    use glam::Vec3;

    fn vertex(cell: [f32; 4]) -> StaticVertex {
        StaticVertex { pos: [0.0; 3], uv: [0.0; 2], color: [1.0; 4], cell, normal: [0.0; 4] }
    }

    #[test]
    fn all_blends_share_one_key_and_all_nonempty_statics_are_covered_once() {
        let triangle = [vertex([1.0, 2.0, 0.0, 1.0]); 3];
        let too_big = vec![vertex([1.0, 2.0, 0.0, 1.0]); 19];
        let empty_vertices: [StaticVertex; 0] = [];
        let vertices_without_indices = [vertex([1.0, 2.0, 0.0, 1.0]); 3];
        let indices = [0u32, 1, 2];
        let empty_indices: [u32; 0] = [];
        let bounds = [Vec3::ZERO, Vec3::ONE];
        let non_finite_bounds = [Vec3::splat(f32::NAN), Vec3::splat(f32::NAN)];

        let inputs = [
            FloorShadowInput { texture_key: 10, blend: 0, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 11, blend: 1, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 12, blend: 2, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 13, blend: 3, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 14, blend: 4, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 15, blend: 5, bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 16, blend: 0, bounds, vertices: &too_big, indices: Some(&indices) },
            FloorShadowInput { texture_key: 17, blend: 5, bounds: non_finite_bounds, vertices: &triangle, indices: Some(&indices) },
            FloorShadowInput { texture_key: 18, blend: 0, bounds, vertices: &empty_vertices, indices: Some(&empty_indices) },
            FloorShadowInput { texture_key: 19, blend: 0, bounds, vertices: &vertices_without_indices, indices: Some(&empty_indices) },
        ];
        let limits = BatchLimits { cell_size: 10.0, max_vertices: 18, max_indices: 64 };
        let (spans, plan) = floor_shadow_plan(&inputs, limits).expect("valid synthetic meshes");

        assert!(spans[..6].iter().all(Option::is_some));
        assert_eq!(plan.batches.len(), 1);
        assert_eq!(plan.batches[0].members, (0..6).collect::<Vec<_>>());
        assert_eq!(plan.loose, vec![6, 7]);

        let mut expected_vertices: Vec<u8> = Vec::new();
        for _ in 0..6 {
            expected_vertices.extend_from_slice(bytemuck::cast_slice(&triangle));
        }
        assert_eq!(plan.batches[0].vertices, expected_vertices);
        assert_eq!(plan.batches[0].indices, (0..6u32).flat_map(|i| [i * 3, i * 3 + 1, i * 3 + 2]).collect::<Vec<_>>());

        let mut coverage = vec![0usize; inputs.len()];
        for batch in &plan.batches {
            for &member in &batch.members {
                coverage[member] += 1;
            }
        }
        for &member in &plan.loose {
            coverage[member] += 1;
        }
        assert_eq!(coverage, vec![1, 1, 1, 1, 1, 1, 1, 1, 0, 0]);

        for texture in [0, 1, usize::MAX] {
            for blend in 0..=5 {
                assert_eq!(floor_shadow_key(texture, blend), 0);
            }
        }
    }
}
