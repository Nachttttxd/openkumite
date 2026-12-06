// (Round 25, from Claude's code reply #8 §4 — adopted verbatim. The wiring is
// measure-first only: `cell_span` is set on each StaticMesh and `statics_visible`'s
// caller counts how many would be culled, but the cull itself is NOT enabled yet.
// The grass pad is sized per mesh in the caller — the lattice max plus the mesh's
// own max height — because `grass_move` can move a vertex by up to its own height
// as well as the lattice vector; see the caller. The shader's cell-LEVEL drop
// (`cell.z` vs `cell_level`) is deliberately NOT modelled: it only drops more, so
// ignoring it keeps the CPU cull conservative.)

//! CPU mirror of the vertex shader's floor-cell wrapping (`cell_shift` / `static_vertex` in shader.wgsl),
//! so a floor-cell mesh can be culled by where it is DRAWN, not where its bounds say it is.

use crate::{off_screen, OffScreenTransform};
use glam::{Mat4, Vec3};

/// The GPU's division can differ from the CPU's in the last bit; widen the shift range this much.
const BOUNDARY_EPS: f32 = 1.0e-3;
/// More possible wrap copies than this and the mesh is simply never culled.
const MAX_COPIES: f32 = 16.0;
const MAX_SHIFT_INDEX: f32 = 1.0e6;

/// A mesh's floor-cell vertices, summarised once at load.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellSpan {
    /// min/max of `cell.xy` over the vertices with `cell.w > 0.5` (x is world x, y is world z).
    pub lo: [f32; 2],
    pub hi: [f32; 2],
    /// Some vertices have `cell.w <= 0.5`: the shader never moves or drops those.
    pub plain: bool,
}

impl CellSpan {
    /// Marks a mesh that cannot be reasoned about (non-finite cell data): it is never culled.
    pub const UNBOUNDED: Self = Self { lo: [f32::NEG_INFINITY; 2], hi: [f32::INFINITY; 2], plain: true };

    /// `None` if no vertex is a floor cell (cull such a mesh by its bounds as usual).
    pub fn of(cells: impl IntoIterator<Item = [f32; 4]>) -> Option<Self> {
        let (mut lo, mut hi) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        let (mut any, mut plain) = (false, false);
        for c in cells {
            if !(c[0].is_finite() && c[1].is_finite() && c[3].is_finite()) {
                return Some(Self::UNBOUNDED);
            }
            if c[3] > 0.5 {
                any = true;
                lo = [lo[0].min(c[0]), lo[1].min(c[1])];
                hi = [hi[0].max(c[0]), hi[1].max(c[1])];
            } else {
                plain = true;
            }
        }
        any.then_some(Self { lo, hi, plain })
    }

    /// The span of a batch. A member with no cell vertices makes the batch `plain`.
    pub fn union_all(spans: impl IntoIterator<Item = Option<Self>>) -> Option<Self> {
        let mut acc: Option<Self> = None;
        let mut saw_plain_mesh = false;
        for s in spans {
            match (s, acc) {
                (None, _) => saw_plain_mesh = true,
                (Some(s), None) => acc = Some(s),
                (Some(s), Some(a)) => {
                    acc = Some(Self { lo: [a.lo[0].min(s.lo[0]), a.lo[1].min(s.lo[1])], hi: [a.hi[0].max(s.hi[0]), a.hi[1].max(s.hi[1])], plain: a.plain || s.plain });
                }
            }
        }
        acc.map(|mut a| {
            a.plain |= saw_plain_mesh;
            a
        })
    }
}

/// This frame's wrap parameters, taken from the same values the frame writes into the shader's globals.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellWindow {
    /// `floor_cell.z > 0.5`: the camera has floor levels, so the shader wraps and drops at all.
    pub active: bool,
    /// `floor_window.xy * floor_window.zw`
    pub span: [f32; 2],
    /// `floor_centre.xy`
    pub centre: [f32; 2],
    /// `floor_cell.w`
    pub reach: f32,
    /// At least the largest displacement `grass_move` can add to a vertex, in world units.
    pub grass_pad: f32,
}

impl CellWindow {
    pub fn from_globals(floor_cell: [f32; 4], floor_window: [f32; 4], floor_centre: [f32; 4], grass_pad: f32) -> Self {
        Self { active: floor_cell[2] > 0.5, span: [floor_window[0] * floor_window[2], floor_window[1] * floor_window[3]], centre: [floor_centre[0], floor_centre[1]], reach: floor_cell[3], grass_pad }
    }
}

/// Whether a floor-cell mesh is certainly not visible this frame. Conservative: any case that cannot
/// be modelled (NaN, a non-positive y span, too many possible wrap copies) returns false.
pub fn cell_mesh_off(bounds: [Vec3; 2], cells: Option<CellSpan>, win: &CellWindow, place: Mat4, view_proj: Mat4) -> bool {
    cell_mesh_off_inner(bounds, cells, win, place, view_proj, None)
}

fn cell_mesh_off_inner(bounds: [Vec3; 2], cells: Option<CellSpan>, win: &CellWindow, place: Mat4, view_proj: Mat4, transform: Option<OffScreenTransform>) -> bool {
    let Some(cs) = cells.filter(|_| win.active) else {
        return transform.map_or_else(|| off_screen(bounds, place, view_proj), |t| t.off_screen(bounds, crate::CULL_GUARD));
        // the shader does not move this mesh
    };
    let finite = cs.lo.iter().chain(&cs.hi).chain(&win.centre).all(|v| v.is_finite()) && win.grass_pad.is_finite();
    if !finite || win.span[0].is_nan() {
        return false;
    }
    // the shader leaves a vertex where it is when span.x <= 0
    let span = if win.span[0] > 0.0 { win.span } else { [0.0; 2] };
    let mut k = [(0.0f32, 0.0f32); 2];
    if span[0] > 0.0 {
        for (a, &s) in span.iter().enumerate() {
            if !(s > 0.0 && s.is_finite()) {
                return false;
            }
            let q = |v: f32| (win.centre[a] - v) / s + 0.5;
            let mut lo_k = (q(cs.hi[a]) - BOUNDARY_EPS).floor(); // the largest cell takes the smallest shift
            let mut hi_k = (q(cs.lo[a]) + BOUNDARY_EPS).floor();
            if cs.plain {
                lo_k = lo_k.min(0.0);
                hi_k = hi_k.max(0.0);
            }
            if !(lo_k.abs() < MAX_SHIFT_INDEX && hi_k.abs() < MAX_SHIFT_INDEX) {
                return false;
            }
            k[a] = (lo_k, hi_k);
        }
    }
    let copies = (k[0].1 - k[0].0 + 1.0) * (k[1].1 - k[1].0 + 1.0);
    if !(1.0..=MAX_COPIES).contains(&copies) {
        return false;
    }
    // vertices with cell.w > 0.5 are dropped when their shifted centre is beyond reach; plain ones never are
    let limit = win.reach * 1.001 + 1.0e-3;
    let by_reach = win.reach.is_finite() && win.reach > 0.0 && !cs.plain;
    let pad = Vec3::splat(win.grass_pad.max(0.0));
    let [lo, hi] = bounds;
    let (x0, x1, z0, z1) = (k[0].0 as i32, k[0].1 as i32, k[1].0 as i32, k[1].1 as i32);
    for kx in x0..=x1 {
        for kz in z0..=z1 {
            let (sx, sz) = (kx as f32 * span[0], kz as f32 * span[1]);
            if by_reach {
                let gap = |a: usize, shift: f32| (cs.lo[a] + shift - win.centre[a]).max(win.centre[a] - (cs.hi[a] + shift)).max(0.0);
                if gap(0, sx).hypot(gap(1, sz)) > limit {
                    continue; // nothing of this copy survives the shader's reach test
                }
            }
            let shift = Vec3::new(sx, 0.0, sz);
            let shifted_bounds = [lo + shift - pad, hi + shift + pad];
            let off = transform.map_or_else(|| off_screen(shifted_bounds, place, view_proj), |t| t.off_screen(shifted_bounds, crate::CULL_GUARD));
            if !off {
                return false;
            }
        }
    }
    true
}

/// Per-frame inputs of every cell-aware cull. The per-static probe and the batch cull share it, so
/// a batch is never culled unless every member would be.
#[derive(Clone, Copy, Debug)]
pub struct FrameCull {
    pub view_proj: Mat4,
    /// The matrix the shader applies to statics after the wrap (`cam.floor`).
    pub place: Mat4,
    pub window: CellWindow,
    /// The largest length of a grass lattice move, or None with no grass.
    pub grass_lattice: Option<f32>,
}

impl FrameCull {
    /// Prepare the shared matrix product once for a run of culls with these camera inputs.
    pub(crate) fn prepare(&self) -> PreparedFrameCull {
        PreparedFrameCull { window: self.window, grass_lattice: self.grass_lattice, transform: OffScreenTransform::new(self.place, self.view_proj) }
    }

    /// Certainly not visible this frame. `bounds` and `cells` are one mesh's, or a batch's union of its members'.
    pub fn off(&self, bounds: [Vec3; 2], cells: Option<CellSpan>) -> bool {
        let mut w = self.window;
        w.grass_pad = self.grass_lattice.map_or(0.0, |l| l + bounds[1].y.max(0.0));
        cell_mesh_off(bounds, cells, &w, self.place, self.view_proj)
    }
}

/// A `FrameCull` prepared once for a run of meshes. The cached transform is valid only for that
/// frame's fixed camera/place inputs; callers create a new value for each render pass/frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PreparedFrameCull {
    window: CellWindow,
    grass_lattice: Option<f32>,
    transform: OffScreenTransform,
}

impl PreparedFrameCull {
    /// Certainly not visible this frame. `bounds` and `cells` are one mesh's, or a batch's union of its members'.
    pub(crate) fn off(&self, bounds: [Vec3; 2], cells: Option<CellSpan>) -> bool {
        let mut w = self.window;
        w.grass_pad = self.grass_lattice.map_or(0.0, |l| l + bounds[1].y.max(0.0));
        cell_mesh_off_inner(bounds, cells, &w, Mat4::IDENTITY, Mat4::IDENTITY, Some(self.transform))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // identity view_proj: w = 1, the picture is x,y in -1..1, z in 0..1

    fn b(x0: f32, x1: f32) -> [Vec3; 2] {
        [Vec3::new(x0, -0.5, 0.2), Vec3::new(x1, 0.5, 0.8)]
    }
    fn at(x: f32) -> Option<CellSpan> {
        Some(CellSpan { lo: [x, 0.0], hi: [x, 0.0], plain: false })
    }
    fn win(centre_x: f32, span_x: f32, reach: f32) -> CellWindow {
        CellWindow { active: true, span: [span_x, 1000.0], centre: [centre_x, 0.0], reach, grass_pad: 0.0 }
    }
    fn off(bounds: [Vec3; 2], cells: Option<CellSpan>, w: CellWindow) -> bool {
        cell_mesh_off(bounds, cells, &w, Mat4::IDENTITY, Mat4::IDENTITY)
    }

    #[test]
    fn without_floor_levels_or_cells_it_is_the_plain_bounds_cull() {
        let mut inactive = win(0.0, 10.0, 1.0e9);
        inactive.active = false;
        assert!(off(b(5.0, 6.0), at(5.5), inactive));
        assert!(!off(b(-0.5, 0.5), at(0.0), inactive));
        assert!(off(b(5.0, 6.0), None, win(0.0, 10.0, 1.0e9)));
    }

    #[test]
    fn a_mesh_the_shader_wraps_into_view_is_kept() {
        // bounds say x = 10, but the shader shifts it by -10: it is drawn at x = 0
        assert!(!off(b(9.5, 10.5), at(10.0), win(0.0, 10.0, 1.0e9)));
        // a window too wide to wrap: it really is at x = 10, off the picture
        assert!(off(b(9.5, 10.5), at(10.0), win(0.0, 100.0, 1.0e9)));
    }

    #[test]
    fn beyond_reach_everything_is_dropped_even_when_on_screen() {
        assert!(off(b(-0.5, 0.5), at(0.0), win(1000.0, 1.0e6, 50.0)));
        assert!(!off(b(-0.5, 0.5), at(0.0), win(1000.0, 1.0e6, 5000.0)));
        let plain = Some(CellSpan { lo: [0.0; 2], hi: [0.0; 2], plain: true });
        assert!(!off(b(-0.5, 0.5), plain, win(1000.0, 1.0e6, 50.0))); // plain vertices are never dropped by distance
    }

    #[test]
    fn a_cell_on_the_wrap_boundary_keeps_both_candidate_copies() {
        // cell.x = 5 is exactly half a window from the centre: the GPU may pick shift 0 or -10
        assert!(!off(b(9.5, 10.5), at(5.0), win(0.0, 10.0, 1.0e9))); // the -10 copy lands in view
        assert!(!off(b(-0.5, 0.5), at(5.0), win(0.0, 10.0, 1.0e9))); // the 0 copy is in view
    }

    #[test]
    fn unmodelable_windows_never_cull() {
        let far = b(50.0, 51.0);
        let base = win(0.0, 10.0, 1.0e9);
        assert!(!off(far, at(50.0), CellWindow { span: [f32::NAN, 1.0], ..base }));
        assert!(!off(far, at(50.0), CellWindow { span: [10.0, 0.0], ..base })); // span.y <= 0: the shader divides by zero
        assert!(!off(far, at(50.0), CellWindow { centre: [f32::NAN, 0.0], ..base }));
        assert!(!off(far, at(50.0), CellWindow { grass_pad: f32::NAN, ..base }));
        assert!(!off(far, Some(CellSpan::UNBOUNDED), base));
        // span.x <= 0: the shader does not wrap, so the bounds are where it is drawn
        assert!(off(far, at(50.0), win(0.0, 0.0, 1.0e9)));
    }

    #[test]
    fn too_many_possible_copies_means_no_cull() {
        let wide = Some(CellSpan { lo: [0.0, 0.0], hi: [1000.0, 0.0], plain: false });
        assert!(!off(b(5000.0, 5001.0), wide, win(0.0, 1.0, 1.0e9)));
    }

    #[test]
    fn grass_padding_widens_the_bounds() {
        let near_edge = b(1.1, 1.3);
        assert!(off(near_edge, at(0.0), win(0.0, 1.0e6, 1.0e9)));
        let padded = CellWindow { grass_pad: 0.2, ..win(0.0, 1.0e6, 1.0e9) };
        assert!(!off(near_edge, at(0.0), padded));
    }

    /// Round 33 (DeepSeek floor-shadow culling job, corrected): against a
    /// shadow-picture-like projection (a 20 m square about the origin), a cell
    /// batch 15 m out wraps to 5..6 m — kept while the reach allows that copy,
    /// culled when the reach drops every copy. (A batch 100 m out with span 10
    /// wraps onto the centre and is kept; distance alone never culls.)
    #[test]
    fn shadow_picture_reach_decides_a_wrapped_batch() {
        let bounds = [Vec3::new(15.0, 0.0, 0.0), Vec3::new(16.0, 1.0, 1.0)];
        let span = Some(CellSpan { lo: [15.0, 0.0], hi: [16.0, 1.0], plain: false });
        let picture = Mat4::from_scale(Vec3::splat(1.0 / 10.0));
        assert!(!cell_mesh_off(bounds, span, &win(0.0, 10.0, 20.0), Mat4::IDENTITY, picture));
        assert!(cell_mesh_off(bounds, span, &win(0.0, 10.0, 2.0), Mat4::IDENTITY, picture));
        let far = [Vec3::new(100.0, 0.0, 0.0), Vec3::new(101.0, 1.0, 1.0)];
        let far_span = Some(CellSpan { lo: [100.0, 0.0], hi: [101.0, 1.0], plain: false });
        assert!(!cell_mesh_off(far, far_span, &win(0.0, 10.0, 20.0), Mat4::IDENTITY, picture));
    }

    #[test]
    fn cell_span_summarises_only_the_cell_vertices() {
        let s = CellSpan::of([[1.0, 2.0, 0.0, 1.0], [3.0, -4.0, 0.0, 1.0], [9.0, 9.0, 0.0, 0.0]]);
        assert_eq!(s, Some(CellSpan { lo: [1.0, -4.0], hi: [3.0, 2.0], plain: true }));
        assert_eq!(CellSpan::of([[1.0, 2.0, 0.0, 0.0]]), None);
        assert_eq!(CellSpan::of([[f32::NAN, 0.0, 0.0, 1.0]]), Some(CellSpan::UNBOUNDED));
    }

    #[test]
    fn union_marks_plain_when_a_member_has_no_cells() {
        let a = CellSpan { lo: [0.0; 2], hi: [1.0; 2], plain: false };
        let c = CellSpan { lo: [-1.0, 2.0], hi: [0.5, 3.0], plain: false };
        assert_eq!(CellSpan::union_all([Some(a), Some(c)]), Some(CellSpan { lo: [-1.0, 0.0], hi: [1.0, 3.0], plain: false }));
        assert_eq!(CellSpan::union_all([Some(a), None]), Some(CellSpan { lo: [0.0; 2], hi: [1.0; 2], plain: true }));
        assert_eq!(CellSpan::union_all([None, None]), None);
    }

    #[test]
    fn the_window_mirrors_the_globals() {
        let w = CellWindow::from_globals([4.0, 4.0, 1.0, 80.0], [2.0, 3.0, 5.0, 7.0], [10.0, 20.0, 0.0, 0.0], 0.1);
        assert_eq!((w.active, w.span, w.centre, w.reach), (true, [10.0, 21.0], [10.0, 20.0], 80.0));
        assert!(!CellWindow::from_globals([0.0; 4], [1.0; 4], [0.0; 4], 0.0).active);
    }

    // (Round 27, Claude reply #10: the batch cull shares the per-static probe's formula
    // through FrameCull, so a batch is only culled when every member would be.)
    fn tbox(x0: f32, x1: f32) -> [Vec3; 2] {
        [Vec3::new(x0, -0.5, 0.2), Vec3::new(x1, 0.5, 0.8)]
    }
    fn twin(centre_x: f32, span_x: f32, reach: f32) -> CellWindow {
        CellWindow { active: true, span: [span_x, 1000.0], centre: [centre_x, 0.0], reach, grass_pad: 0.0 }
    }
    fn frame(window: CellWindow) -> FrameCull {
        FrameCull { view_proj: Mat4::IDENTITY, place: Mat4::IDENTITY, window, grass_lattice: None }
    }

    #[test]
    fn prepared_frame_cull_matches_per_call_strip_cull() {
        let mut s = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 40) as f32 / (1u64 << 24) as f32
        };
        for i in 0..5000 {
            let window = CellWindow {
                active: next() < 0.8,
                span: [0.5 + next() * 200.0, 0.5 + next() * 200.0],
                centre: [next() * 400.0 - 200.0, next() * 400.0 - 200.0],
                reach: 1.0 + next() * 150.0,
                grass_pad: 0.0,
            };
            let place = Mat4::from_translation(Vec3::new(next() * 4.0 - 2.0, next() * 4.0 - 2.0, next() * 4.0 - 2.0));
            let view_proj = Mat4::from_scale(Vec3::splat(0.2 + next() * 1.5));
            let frame = FrameCull { view_proj, place, window, grass_lattice: if i % 2 == 0 { Some(next() * 0.5) } else { None } };
            let x = next() * 100.0 - 50.0;
            let z = next() * 100.0 - 50.0;
            let bounds = [Vec3::new(x, -0.5, z), Vec3::new(x + next() * 2.0, 0.5 + next(), z + next() * 2.0)];
            let cells = match i % 4 {
                0 => None,
                1 => Some(CellSpan::UNBOUNDED),
                _ => {
                    let cx = next() * 400.0 - 200.0;
                    let cz = next() * 400.0 - 200.0;
                    Some(CellSpan { lo: [cx, cz], hi: [cx + next() * 20.0, cz + next() * 20.0], plain: i % 3 == 0 })
                }
            };
            let mut per_call_window = window;
            per_call_window.grass_pad = frame.grass_lattice.map_or(0.0, |l| l + bounds[1].y.max(0.0));
            let reference = cell_mesh_off(bounds, cells, &per_call_window, place, view_proj);
            let prepared = frame.prepare().off(bounds, cells);
            assert_eq!(prepared, reference, "prepared cull differs at deterministic case {i}: {bounds:?}, {cells:?}, {window:?}");
        }
    }

    fn span(lo: [f32; 2], hi: [f32; 2], plain: bool) -> Option<CellSpan> {
        Some(CellSpan { lo, hi, plain })
    }
    /// What the batcher does for a batch: the union of its members' bounds and spans.
    fn union_of(members: &[([Vec3; 2], Option<CellSpan>)]) -> ([Vec3; 2], Option<CellSpan>) {
        let bounds = members.iter().map(|m| m.0).reduce(|a, c| [a[0].min(c[0]), a[1].max(c[1])]).unwrap_or([Vec3::ZERO; 2]);
        (bounds, CellSpan::union_all(members.iter().map(|m| m.1)))
    }

    #[test]
    fn a_batch_far_from_the_window_is_culled_and_one_overlapping_it_is_kept() {
        let w = twin(1000.0, 1.0e6, 50.0);
        let far = union_of(&[(tbox(-0.5, 0.0), span([0.0, 0.0], [0.0, 0.0], false)), (tbox(0.0, 0.5), span([10.0, 0.0], [10.0, 0.0], false))]);
        assert!(frame(w).off(far.0, far.1));
        let near = union_of(&[(tbox(-0.5, 0.0), span([980.0, 0.0], [980.0, 0.0], false)), (tbox(0.0, 0.5), span([1010.0, 0.0], [1010.0, 0.0], false))]);
        assert!(!frame(w).off(near.0, near.1));
        // one member far, one at the window: the union spans it, so the batch stays
        let mixed = union_of(&[(tbox(-0.5, 0.0), span([0.0, 0.0], [0.0, 0.0], false)), (tbox(0.0, 0.5), span([1000.0, 0.0], [1000.0, 0.0], false))]);
        assert!(!frame(w).off(mixed.0, mixed.1));
    }

    #[test]
    fn plain_and_unbounded_batches_are_never_reach_culled() {
        let w = twin(1000.0, 1.0e6, 50.0);
        let plain = union_of(&[(tbox(-0.5, 0.5), span([0.0, 0.0], [0.0, 0.0], true))]);
        assert!(!frame(w).off(plain.0, plain.1)); // far beyond reach, but its non-cell vertices are never dropped by distance
        let mixed = union_of(&[(tbox(-0.5, 0.0), span([0.0, 0.0], [0.0, 0.0], false)), (tbox(0.0, 0.5), None)]);
        assert_eq!(mixed.1.map(|s| s.plain), Some(true)); // a member without cell vertices makes the batch plain
        assert!(!frame(w).off(mixed.0, mixed.1));
        assert!(!frame(w).off(tbox(-0.5, 0.5), Some(CellSpan::UNBOUNDED)));
        assert!(!frame(w).off(tbox(-0.5, 0.5), None)); // no cell vertices: the plain bounds cull
        assert!(frame(w).off(tbox(5.0, 6.0), None));
    }

    #[test]
    fn a_culled_batch_never_contains_a_member_the_per_static_probe_would_keep() {
        let mut s = 0x1234_5678_9ABC_DEF0u64;
        let mut next = move || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 40) as f32 / (1u64 << 24) as f32
        };
        let (mut batches_off, mut batches) = (0u32, 0u32);
        for _ in 0..3000 {
            let w = CellWindow {
                active: next() < 0.9,
                span: [10.0 + next() * 200.0, 10.0 + next() * 200.0],
                centre: [next() * 400.0 - 200.0, next() * 400.0 - 200.0],
                reach: 5.0 + next() * 150.0,
                grass_pad: 0.0,
            };
            let lattice = if next() < 0.5 { Some(next() * 0.3) } else { None };
            let fc = FrameCull { view_proj: Mat4::IDENTITY, place: Mat4::IDENTITY, window: w, grass_lattice: lattice };
            let count = 1 + (next() * 4.0) as usize;
            let mut members: Vec<([Vec3; 2], Option<CellSpan>)> = Vec::new();
            for _ in 0..count {
                let (cx, cz) = (next() * 400.0 - 200.0, next() * 400.0 - 200.0);
                let (hx, hz) = (next() * 20.0, next() * 20.0);
                let x = next() * 4.0 - 2.0;
                let bounds = [Vec3::new(x - 0.5, -0.5, 0.2), Vec3::new(x + 0.5 + next(), 0.5, 0.8)];
                let kind = (next() * 10.0) as u32;
                let cs = CellSpan { lo: [cx, cz], hi: [cx + hx, cz + hz], plain: kind == 1 };
                members.push((bounds, if kind == 0 { None } else { Some(cs) }));
            }
            let (ub, us) = union_of(&members);
            batches += 1;
            if fc.off(ub, us) {
                batches_off += 1;
                for (mb, ms) in &members {
                    assert!(fc.off(*mb, *ms), "batch culled but a member kept: {mb:?} {ms:?} {w:?}");
                }
            }
        }
        assert!(batches_off > 0 && batches_off < batches, "{batches_off} of {batches}: the cases must hit both outcomes");
    }
}
