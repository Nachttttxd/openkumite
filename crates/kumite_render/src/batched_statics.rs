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
    pub stats: PlanStats,
    pub vertex_bytes: u64,
    pub hazards: Option<HazardReport>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrawCounts {
    pub drawn: u32,
    pub culled: u32,
}

impl BatchedStatics {
    pub fn build(device: &wgpu::Device, inputs: &[BatchInput<'_>], limits: BatchLimits, check_hazards: bool) -> Result<Self, BatchError> {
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
        let plan = static_batch::plan(&srcs, stride, limits)?;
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
            });
        }
        loose.sort_unstable();
        loose.dedup();
        // (from the real plan, not the GPU batches: a batch dropped above for a missing
        // texture — which cannot happen — would still name its members here, and the
        // isolation render would draw them per-mesh in plan order, which is the point)
        let member_order: Vec<usize> = plan.batches.iter().flat_map(|b| b.members.iter().copied()).collect();
        log::info!("static batching: tile {:.1}, {} of {} batches hold floor cells", limits.cell_size, batches.iter().filter(|b| b.has_cells()).count(), batches.len());
        Ok(Self { batches, batched, loose, member_order, stats, vertex_bytes, hazards })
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
