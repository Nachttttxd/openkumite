//! wgpu renderer for OpenKumite.
//!
//! Everything is in the converted assets' space: glTF metres, right-handed, y up.
//!
//! Draw kinds:
//! - [`SkinnedModel`]: characters, standard 4-joint linear blend skinning (the converter turned the engine's
//!   seam welding into skin weights). Skinning matrices are uploaded per frame with [`Renderer::update_bones`].
//! - [`StaticMesh`]: stage floor and props (unlit, texture × vertex colour, like the original hardware stage code).
//! - Sky meshes: the backdrop drum, drawn first, rotation-only, centred on the camera, without depth.
//! - Debug lines ([`LineVertex`]): drawn last, on top of everything.
//!
//! An [`Overlay`] (the debug UI) can draw into the frame after the scene, before it is presented.

use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use wgpu::util::DeviceExt;

mod gpu_timing;

pub use wgpu;

/// Debug line vertex: world position (metres), RGBA colour. Pairs of vertices form lines.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    pub color: [f32; 4],
}

/// Something drawn over the finished scene (e.g. a debug UI), into the same frame.
pub trait Overlay {
    /// 2D drawn behind the characters: after the sky and the stage, before the fighters (the original hardware game's
    /// HUD list B, linked behind the 3D characters). It goes into the 3D scene's target: `scale` is that target's size
    /// over the window's (the render scale).
    fn draw_under(&mut self, _device: &wgpu::Device, _queue: &wgpu::Queue, _encoder: &mut wgpu::CommandEncoder, _target: &wgpu::TextureView, _size: [u32; 2], _scale: f32) {}
    fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, size: [u32; 2]);

    /// Optional timing-aware counterpart. Existing overlays keep their behavior
    /// through this default; implementations that own a distinct render pass may
    /// attach `timestamp_writes` and return true only when they emitted that pass.
    fn draw_under_timed(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        scale: f32,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> bool {
        let _ = timestamp_writes;
        self.draw_under(device, queue, encoder, target, size, scale);
        false
    }

    fn draw_timed(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: [u32; 2],
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> bool {
        let _ = timestamp_writes;
        self.draw(device, queue, encoder, target, size);
        false
    }
}

/// Per-frame numbers for the debug UI.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderStats {
    /// The frame was not drawn (window hidden / surface lost).
    pub skipped: u32,
    pub draw_calls: u32,
    pub triangles: u32,
    pub lines: u32,
}

/// Effect particles for one frame: camera-facing (or floor) quads as triangles, textured from an atlas whose
/// alpha is the sprite's brightness. `alpha` quads are blended over, `additive` ones add light.
pub struct Particles<'a> {
    pub texture: &'a Texture,
    pub alpha: &'a [StaticVertex],
    pub additive: &'a [StaticVertex],
    /// Untextured triangles in their vertex colours, blended over / added (drawn first, in the order given:
    /// sort them back to front).
    pub flat_alpha: &'a [StaticVertex],
    pub flat_add: &'a [StaticVertex],
    /// Textured quads as the PS2's GS draws them (Tekken Tag's arenas' particles): blended by the texture's alpha
    /// times the colour's / adding the texture times the colour, nothing cut away (drawn last).
    pub soft_alpha: &'a [StaticVertex],
    pub soft_add: &'a [StaticVertex],
    /// More pictures' soft quads (Tekken Tag's characters' sheets): each texture's blended and added ones.
    pub sheets: &'a [(Arc<Texture>, Vec<StaticVertex>, Vec<StaticVertex>)],
}

/// Ledger 113 pipeline-create counters, shared (`Arc`) between the
/// constructor, the `make_pipes` closure (MSAA/glow rebuilds) and the
/// renderer, because pipeline creation happens before toggles/profiler
/// exist. Timing is recorded at creation (~100 clock reads at startup,
/// none per frame, none on wasm) and only reported through
/// `take_write_counters` when `pipeline_probe` is on.
#[derive(Default)]
struct PipelineProbeCounts {
    attempts: AtomicU64,
    total_us: AtomicU64,
    max_us: AtomicU64,
    max_label: std::sync::Mutex<&'static str>,
}
impl PipelineProbeCounts {
    #[cfg(not(target_arch = "wasm32"))]
    fn record(&self, us: u64, label: &'static str) {
        self.attempts.fetch_add(1, Relaxed);
        self.total_us.fetch_add(us, Relaxed);
        if us > self.max_us.fetch_max(us, Relaxed) {
            if let Ok(mut held) = self.max_label.lock() {
                *held = label;
            }
        }
    }
    /// Snapshot and reset; `report` false discards (toggle off).
    fn take(&self, report: bool) -> diag::PipelineCounters {
        let taken = diag::PipelineCounters {
            attempts: self.attempts.swap(0, Relaxed),
            total_us: self.total_us.swap(0, Relaxed),
            max_us: self.max_us.swap(0, Relaxed),
            max_label: self.max_label.lock().map(|mut held| std::mem::take(&mut *held)).unwrap_or_default(),
        };
        if report {
            taken
        } else {
            diag::PipelineCounters::default()
        }
    }
}

/// Every renderer `create_render_pipeline` goes here (ledger 113).
/// wgpu creation is infallible, so attempts are returns.
fn create_render_pipeline_counted(device: &wgpu::Device, desc: &wgpu::RenderPipelineDescriptor<'_>, label: &'static str, counts: &PipelineProbeCounts) -> wgpu::RenderPipeline {
    #[cfg(not(target_arch = "wasm32"))]
    let t0 = std::time::Instant::now();
    let pipeline = device.create_render_pipeline(desc);
    #[cfg(not(target_arch = "wasm32"))]
    counts.record(t0.elapsed().as_micros() as u64, label);
    #[cfg(target_arch = "wasm32")]
    let _ = (label, counts);
    pipeline
}

/// Ledger 114 shader-module counters: both `create_shader_module`
/// sites are in the constructor before toggles exist, so timing is
/// recorded at startup (2 clock reads, none per frame, none on
/// wasm) and only reported when `shader_module_probe` is on.
#[derive(Default)]
struct ShaderModuleProbeCounts {
    creates: AtomicU64,
    total_us: AtomicU64,
    max_us: AtomicU64,
    max_label: std::sync::Mutex<&'static str>,
    total_bytes: AtomicU64,
    max_bytes: AtomicU64,
}
impl ShaderModuleProbeCounts {
    #[cfg(not(target_arch = "wasm32"))]
    fn record(&self, us: u64, label: &'static str, bytes: u64) {
        self.creates.fetch_add(1, Relaxed);
        self.total_us.fetch_add(us, Relaxed);
        self.total_bytes.fetch_add(bytes, Relaxed);
        if us > self.max_us.fetch_max(us, Relaxed) {
            if let Ok(mut held) = self.max_label.lock() {
                *held = label;
            }
            self.max_bytes.store(bytes, Relaxed);
        }
    }
    fn take(&self, report: bool) -> diag::ShaderModuleCounters {
        let taken = diag::ShaderModuleCounters {
            creates: self.creates.swap(0, Relaxed),
            total_us: self.total_us.swap(0, Relaxed),
            max_us: self.max_us.swap(0, Relaxed),
            max_label: self.max_label.lock().map(|mut held| std::mem::take(&mut *held)).unwrap_or_default(),
            total_bytes: self.total_bytes.swap(0, Relaxed),
            max_bytes: self.max_bytes.swap(0, Relaxed),
        };
        if report {
            taken
        } else {
            diag::ShaderModuleCounters::default()
        }
    }
}

/// Every renderer `create_shader_module` goes here (ledger 114).
fn create_shader_module_counted(device: &wgpu::Device, label: &'static str, source: std::borrow::Cow<'_, str>, counts: &ShaderModuleProbeCounts) -> wgpu::ShaderModule {
    let bytes = source.len() as u64;
    #[cfg(not(target_arch = "wasm32"))]
    let t0 = std::time::Instant::now();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(source) });
    #[cfg(not(target_arch = "wasm32"))]
    counts.record(t0.elapsed().as_micros() as u64, label, bytes);
    #[cfg(target_arch = "wasm32")]
    let _ = (label, bytes, counts);
    module
}

/// Counters of the animation's queue traffic, read once a second by the app's log
/// (only counted while profiling). Round 29, Claude reply #12.
struct WriteCounts {
    direct: AtomicU64,
    queued: AtomicU64,
    queued_bytes: AtomicU64,
    texture_rects: AtomicU64,
    mip_rebuilds: AtomicU64,
    mip_levels: AtomicU64,
    mip_gen_textures: AtomicU64,
    mip_gen_levels: AtomicU64,
    mip_gen_bytes: AtomicU64,
    spin_skipped: AtomicU64,
    bone_skipped: AtomicU64,
    bone_queued: AtomicU64,
    bone_direct: AtomicU64,
    bone_copies: AtomicU64,
    probe_writes: AtomicU64,
    probe_bytes: AtomicU64,
    probe_queued: AtomicU64,
    probe_direct: AtomicU64,
    probe_total_us: AtomicU64,
    probe_max_us: AtomicU64,
    tex_uploads: AtomicU64,
    tex_bytes: AtomicU64,
    tex_max_bytes: AtomicU64,
    tex_max_width: AtomicU64,
    tex_max_height: AtomicU64,
    tex_total_us: AtomicU64,
    tex_max_us: AtomicU64,
    sub_submits: AtomicU64,
    sub_buffers: AtomicU64,
    sub_empty: AtomicU64,
    sub_total_us: AtomicU64,
    sub_max_us: AtomicU64,
    sub_hist: [AtomicU64; 5],
    fin_finishes: AtomicU64,
    fin_total_us: AtomicU64,
    fin_max_us: AtomicU64,
    pre_acq_calls: AtomicU64,
    pre_acq_total_us: AtomicU64,
    pre_acq_max_us: AtomicU64,
    pre_acq_min_us: AtomicU64,
    pre_acq_jump_us: AtomicU64,
    pre_acq_stalls: AtomicU64,
    pre_acq_stall_us: AtomicU64,
    pre_acq_last_us: AtomicU64,
    pre_pres_calls: AtomicU64,
    pre_pres_total_us: AtomicU64,
    pre_pres_max_us: AtomicU64,
    pre_pres_min_us: AtomicU64,
    pre_pres_jump_us: AtomicU64,
    pre_pres_stalls: AtomicU64,
    pre_pres_stall_us: AtomicU64,
    pre_pres_last_us: AtomicU64,
    ts_readbacks: AtomicU64,
    ts_passes: AtomicU64,
    ts_encode_total_us: AtomicU64,
    ts_encode_max_us: AtomicU64,
    ts_map_total_us: AtomicU64,
    ts_map_max_us: AtomicU64,
    bg_creates: AtomicU64,
    bg_total_us: AtomicU64,
    bg_max_us: AtomicU64,
}

impl Default for WriteCounts {
    fn default() -> Self {
        // mins start at MAX so fetch_min records the first sample
        Self { pre_acq_min_us: AtomicU64::new(u64::MAX), pre_pres_min_us: AtomicU64::new(u64::MAX), ..Self::zeroed() }
    }
}

impl WriteCounts {
    fn zeroed() -> Self {
        Self {
            direct: AtomicU64::new(0),
            queued: AtomicU64::new(0),
            queued_bytes: AtomicU64::new(0),
            texture_rects: AtomicU64::new(0),
            mip_rebuilds: AtomicU64::new(0),
            mip_levels: AtomicU64::new(0),
            mip_gen_textures: AtomicU64::new(0),
            mip_gen_levels: AtomicU64::new(0),
            mip_gen_bytes: AtomicU64::new(0),
            spin_skipped: AtomicU64::new(0),
            bone_skipped: AtomicU64::new(0),
            bone_queued: AtomicU64::new(0),
            bone_direct: AtomicU64::new(0),
            bone_copies: AtomicU64::new(0),
            probe_writes: AtomicU64::new(0),
            probe_bytes: AtomicU64::new(0),
            probe_queued: AtomicU64::new(0),
            probe_direct: AtomicU64::new(0),
            probe_total_us: AtomicU64::new(0),
            probe_max_us: AtomicU64::new(0),
            tex_uploads: AtomicU64::new(0),
            tex_bytes: AtomicU64::new(0),
            tex_max_bytes: AtomicU64::new(0),
            tex_max_width: AtomicU64::new(0),
            tex_max_height: AtomicU64::new(0),
            tex_total_us: AtomicU64::new(0),
            tex_max_us: AtomicU64::new(0),
            sub_submits: AtomicU64::new(0),
            sub_buffers: AtomicU64::new(0),
            sub_empty: AtomicU64::new(0),
            sub_total_us: AtomicU64::new(0),
            sub_max_us: AtomicU64::new(0),
            sub_hist: std::array::from_fn(|_| AtomicU64::new(0)),
            fin_finishes: AtomicU64::new(0),
            fin_total_us: AtomicU64::new(0),
            fin_max_us: AtomicU64::new(0),
            pre_acq_calls: AtomicU64::new(0),
            pre_acq_total_us: AtomicU64::new(0),
            pre_acq_max_us: AtomicU64::new(0),
            pre_acq_min_us: AtomicU64::new(0),
            pre_acq_jump_us: AtomicU64::new(0),
            pre_acq_stalls: AtomicU64::new(0),
            pre_acq_stall_us: AtomicU64::new(0),
            pre_acq_last_us: AtomicU64::new(0),
            pre_pres_calls: AtomicU64::new(0),
            pre_pres_total_us: AtomicU64::new(0),
            pre_pres_max_us: AtomicU64::new(0),
            pre_pres_min_us: AtomicU64::new(0),
            pre_pres_jump_us: AtomicU64::new(0),
            pre_pres_stalls: AtomicU64::new(0),
            pre_pres_stall_us: AtomicU64::new(0),
            pre_pres_last_us: AtomicU64::new(0),
            ts_readbacks: AtomicU64::new(0),
            ts_passes: AtomicU64::new(0),
            ts_encode_total_us: AtomicU64::new(0),
            ts_encode_max_us: AtomicU64::new(0),
            ts_map_total_us: AtomicU64::new(0),
            ts_map_max_us: AtomicU64::new(0),
            bg_creates: AtomicU64::new(0),
            bg_total_us: AtomicU64::new(0),
            bg_max_us: AtomicU64::new(0),
        }
    }

    /// Ledger 109: one acquire/present sample into the probe atomics.
    #[cfg(not(target_arch = "wasm32"))]
    fn record_present_probe(&self, acquire: bool, us: u64) {
        let (calls, total, max, min, jump, stalls, stall_total, last) = if acquire {
            (&self.pre_acq_calls, &self.pre_acq_total_us, &self.pre_acq_max_us, &self.pre_acq_min_us, &self.pre_acq_jump_us, &self.pre_acq_stalls, &self.pre_acq_stall_us, &self.pre_acq_last_us)
        } else {
            (
                &self.pre_pres_calls,
                &self.pre_pres_total_us,
                &self.pre_pres_max_us,
                &self.pre_pres_min_us,
                &self.pre_pres_jump_us,
                &self.pre_pres_stalls,
                &self.pre_pres_stall_us,
                &self.pre_pres_last_us,
            )
        };
        if calls.fetch_add(1, Relaxed) > 0 {
            jump.fetch_max(us.abs_diff(last.load(Relaxed)), Relaxed);
        }
        last.store(us, Relaxed);
        total.fetch_add(us, Relaxed);
        max.fetch_max(us, Relaxed);
        min.fetch_min(us, Relaxed);
        if us >= diag::PRESENT_STALL_US {
            stalls.fetch_add(1, Relaxed);
            stall_total.fetch_add(us, Relaxed);
        }
    }
}

/// What one `update_bones` call did (round 31): the exact bytes were already
/// on the GPU (or queued for it), gathered into the frame's one staging
/// upload, or written directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoneWrite {
    Skipped,
    Queued { bytes: usize },
    Direct { bytes: usize },
}

/// The exact-bytes skip test: bit equality, so `-0.0` against `0.0` is a
/// change and a length change is never skippable.
/// Round 55 (DeepSeek): the from..to index range for blend pipeline `k` of a skinned
/// model. Semantics match the pre-round-55 expression exactly:
/// range = [blend_from, layers[0], layers[1], count]; from = range[k/2],
/// to = range[k/2+1]; skip when from >= to or k/2 is outside the pair list.
#[inline]
fn blend_range(blend_from: u32, layers: [u32; 2], count: u32, k: usize) -> Option<(u32, u32)> {
    let pairs = [(blend_from, layers[0]), (layers[0], layers[1]), (layers[1], count)];
    let &(from, to) = pairs.get(k / 2)?;
    if from >= to {
        return None;
    }
    Some((from, to))
}

fn bones_unchanged(last: Option<&[u8]>, bytes: &[u8]) -> bool {
    last.is_some_and(|l| l == bytes)
}

/// A captured frame: tightly packed RGBA8.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Vertex of a skinned character mesh (see the crate docs).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SkinVertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub joints: [u16; 4],
    pub weights: [f32; 4],
    /// Bind-pose normal (zero: lit by the face's own normal).
    pub normal: [f32; 3],
    /// Tekken Tag's fighters' depth bias, lighting and its two values (`kumite_assets::SkinVertex::look`).
    pub look: [f32; 4],
}

/// Towards the fighters' light where the stage has none (metres' axes, y up; not normalised).
pub const DEFAULT_LIGHT: Vec3 = Vec3::new(0.35, 0.8, 0.5);

/// The fighters' shadows (0x8003AFCC): each fighter's shadow mesh moved along the light onto the floor, drawn in
/// one opaque colour after the stage, before the fighters; or (Tekken Tag's, 0x340E28) the floor under it darkened.
#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    /// Towards the light (metres' axes, y up): the shadow falls the other way.
    pub toward: Vec3,
    /// The floor's height (metres).
    pub floor: f32,
    /// sRGB.
    pub colour: Vec3,
    /// Tekken Tag's: the floor darkened by this much (0-1, of its displayed colour) once under each fighter's
    /// shadow, however its triangles overlap (the game draws the silhouette into a picture first); None: opaque.
    pub alpha: Option<f32>,
    /// The two fighters (metres) the shadow picture lies about (the PS2 draws one about each, 0x3424A8); None:
    /// about what the camera looks at.
    pub around: Option<[Vec3; 2]>,
}

/// A stage's light for the fighters (the original's per-stage table 0x80096C78, NCCS): the ambient, the key light's
/// colour and the direction towards it (metres' axes), the material colour (128 = 1); a fill straight from above in
/// `fill` (Tekken 3's: half the key colour).
#[derive(Clone, Copy, Debug)]
pub struct StageLight {
    pub ambient: Vec3,
    pub key: Vec3,
    pub toward: Vec3,
    pub material: Vec3,
    pub fill: Vec3,
    /// Tekken 2's Hong Kong: the fill's colour goes from the first to the second and back, its phase on a 4096 turn
    /// stepped by the third a frame (0x80070F74).
    pub pulse: Option<([u8; 3], [u8; 3], u32)>,
    /// Tekken Tag's: its two other lights (colour, towards each), and no fill from above.
    pub more: Option<[(Vec3, Vec3); 2]>,
}

/// Vertex of a static (stage) mesh: world position, atlas UV, RGBA modulation colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct StaticVertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    /// Tekken Tag's floor cell: its centre (x, z, metres, moved with the floor), its level of detail (0: every
    /// level) and the floor's count of levels; zeros elsewhere
    pub cell: [f32; 4],
    /// Tekken Tag's arena: the normal and (w) how the microcode makes the texture coordinates from it (shader.wgsl
    /// `env_uv`; 0: as stored)
    pub normal: [f32; 4],
}

/// Camera in metre space (y up), like the web viewer.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub eye: Vec3,
    pub target: Vec3,
    pub fov_y: f32,
    /// The picture stretched up and down by so much (Tekken Tag: the PS2 projects as square pixels onto its 640 x 448
    /// screen, which a 4:3 television shows 480 / 448 as high).
    pub y_stretch: f32,
    /// The picture's middle moved right, in halves of the original's 4:3 width (Tekken 3's PS1 projects about x
    /// 192, OFX, of the 368 it shows).
    pub x_shift: f32,
    /// The picture turned anticlockwise about the line of sight (radians).
    pub roll: f32,
    /// The backdrop drum's placement (world, metres) and its view-space Y scale.
    pub sky: Mat4,
    pub sky_y_scale: f32,
    /// Draw the drum before the stage meshes (the stage stages.json names) instead of after them.
    pub sky_first: bool,
    /// The drum's panels seen from behind are not drawn (the original hardware's NCLIP: one of the original's drums,
    /// which the camera can stand outside of); off for a drum around the camera (an extra stage's, Ball's strip).
    pub sky_cull: bool,
    /// The drum is a model drawn with depth (an arcade stage's, Tekken Tag's arenas): one depth buffer for it, the
    /// floor and the fighters, so the floor hides what of the model lies under it (the arcade's helipad tower below
    /// the deck) and the model the fighters behind it. The arcade game sorts its faces instead, and so do the
    /// original's drums here; sorted by triangle, a model's large faces come out in the wrong order.
    pub sky_depth: bool,
    /// The drum is an arcade stage's scene, which the arcade draws after its floor (OT 1010, the floor's tiles 1018 to
    /// 1021, 0x801D8FD0 / 0x801A96DC): its faces on the floor's level (the ground, 5 cm under it) over the floor, and
    /// its colours scaling its texels' bytes, 128 = 1, as the GPU does.
    pub sky_scene: bool,
    /// The drum's rows kept straight across the screen, as a panorama drawn in screen space (Tekken 2's, 0x80084560):
    /// a vertex's height over its depth, not over its distance (a drum of unit radius around the eye).
    pub sky_rows: bool,
    /// The stage's fill behind everything (sRGB 0..255), else the renderer's clear colour.
    pub background: Option<[u8; 3]>,
    /// The stage meshes' placement (the floor follows the fighters by whole map periods).
    pub floor: Mat4,
    /// The hit light on the fighters: colour × strength and its position (metres).
    pub hit_light: Option<([f32; 3], Vec3)>,
    /// Tekken Tag's floor cells: their levels of detail and their window.
    pub floor_levels: Option<FloorLevels>,
    /// Tekken Tag's arena fog: FOGCOL (sRGB 0..1) and the coefficient's line (255 + slope x depth in mm).
    pub fog: Option<([f32; 3], [f32; 2])>,
    /// Eddy's grass: the floor cells' vertices moved by a lattice ([`Grass`]).
    pub grass: Option<Grass>,
    /// Tekken Tag's: the 3D pass drawn on the frame's sRGB bytes (textures, colours, blending and fog as the PS2's GS
    /// has them), where the frame has a plain view; else in its linear colour.
    pub gamma: bool,
    /// The stage meshes cut to x0..x1, z0..z1 (metres): the original's finite floor patch, where it shows.
    pub floor_clip: Option<[f32; 4]>,
    /// Tekken 3's floor colours per vertex ([`FloorShades`]).
    pub floor_shades: Option<FloorShades>,
    /// An arena with walls (the extra levels): both fighters (metres) and a margin; stage surfaces above
    /// the floor in a tube from the camera to either fighter, nearer the camera than that fighter by more than the
    /// margin, are cut away, so walls and props between the camera and the fight do not hide it.
    pub cutaway: Option<([Vec3; 2], f32)>,
    /// With the cutaway: cut everything above the floor nearer the camera than the nearer fighter (less the margin),
    /// not just the tubes (the camera was raised over the walls).
    pub cutaway_all: bool,
    /// Stage surfaces above the floor beyond this z (metres; the camera's side of a route) are not drawn.
    pub near_cut: Option<f32>,
    /// Tekken Tag's arena scenery (not its floor, nor a mesh whose vertices' `cell.w` is negative): a triangle with a
    /// corner nearer than this depth (metres; 0: none) is not drawn, as the microcode's z guard (VU1 block row
    /// 10.w, gp-0x67B0) drops it.
    pub scenery_cut: f32,
    /// The stage's light for the fighters (None: a plain key light).
    pub light: Option<StageLight>,
    /// The fighters' shadows on the floor (None: none).
    pub shadow: Option<Shadow>,
}

/// Tekken Tag's floor cells (metres): a cell shows the level of detail its square's mean depth picks (0x340408: the
/// square `half` each way from its centre; past `limits[k]` level k + 2 when the floor has it); with a `window` of
/// cells of size `cell` (0: none), each cell is moved by whole windows into the window on `centre` (0x341218), and
/// not drawn further than `reach` from it.
#[derive(Clone, Copy, Debug)]
pub struct FloorLevels {
    pub limits: [f32; 4],
    pub half: [f32; 2],
    pub cell: [f32; 2],
    pub window: [f32; 2],
    pub reach: f32,
    pub centre: [f32; 2],
}

/// Tekken 3's floor colours (128 = as drawn) at the vertices of its 11 x 11 grid round `centre` (x, z, metres): rows
/// of 11 from the least x, the rows from the greatest z, `tile` (m) apart; the floor beyond takes the nearest edge's.
#[derive(Clone, Copy, Debug)]
pub struct FloorShades {
    pub centre: [f32; 2],
    pub tile: f32,
    pub shades: [u8; 121],
}

impl Camera {
    /// A camera with the backdrop at the origin.
    pub fn new(eye: Vec3, target: Vec3, fov_y: f32) -> Self {
        Self {
            eye,
            target,
            fov_y,
            y_stretch: 1.0,
            x_shift: 0.0,
            roll: 0.0,
            sky: Mat4::IDENTITY,
            sky_y_scale: 1.0,
            sky_first: false,
            sky_cull: true,
            sky_depth: false,
            sky_scene: false,
            sky_rows: false,
            background: None,
            floor: Mat4::IDENTITY,
            hit_light: None,
            floor_clip: None,
            floor_levels: None,
            fog: None,
            gamma: false,
            grass: None,
            floor_shades: None,
            cutaway: None,
            cutaway_all: false,
            near_cut: None,
            scenery_cut: 0.0,
            light: None,
            shadow: None,
        }
    }

    /// The projection for a picture of `aspect` (width / height).
    pub fn projection(&self, aspect: f32) -> Mat4 {
        Mat4::from_translation(Vec3::new(self.x_shift * 4.0 / 3.0 / aspect, 0.0, 0.0))
            * Mat4::from_scale(Vec3::new(1.0, self.y_stretch, 1.0))
            * glam::camera::rh::proj::directx::perspective(self.fov_y, aspect, 0.05, 400.0)
    }

    /// The view matrix: a right-handed look-at, y up, then the roll.
    pub fn view(&self) -> Mat4 {
        Mat4::from_rotation_z(self.roll) * glam::camera::rh::view::look_at_mat4(self.eye, self.target, Vec3::Y)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],     // proj · view
    sky_view_proj: [[f32; 4]; 4], // proj · drum Y scale · view · drum placement
    floor: [[f32; 4]; 4],         // stage mesh placement
    light_dir: [f32; 4],
    hit_colour: [f32; 4],
    hit_pos: [f32; 4],
    floor_clip: [f32; 4],
    eye: [f32; 4],
    forward: [f32; 4],
    cutaway: [f32; 4],   // x, y, z (metres) of fighter 1, margin (0 = off)
    cutaway2: [f32; 4],  // x, y, z of fighter 2, 1 = cut all nearer than the nearer fighter
    near_cut: [f32; 4],  // z beyond which stage surfaces above the floor go, 1 = on; Camera::scenery_cut
    key_color: [f32; 4], // the stage light's key colour, w = 1 when there is one
    ambient: [f32; 4],
    material: [f32; 4],
    fill: [f32; 4],
    shadow: [f32; 4], // the light's x / y and z / y, the floor's height, 1 = on
    shadow_colour: [f32; 4],
    // Tekken Tag's shadow picture: its centre's x, z (metres), 1 / its half size, the darkening (0: none)
    shadow_map: [f32; 4],
    // Tekken Tag's floor cells: the depth limits; the half size of a cell's square (x, z), 1 = on, the reach; the
    // window (cells x, z) and the cell's size; the window's centre (x, z), the picture's aspect
    floor_levels: [f32; 4],
    floor_cell: [f32; 4],
    floor_window: [f32; 4],
    floor_centre: [f32; 4],
    // Tekken Tag's two other lights: towards each, its colour
    lights: [[f32; 4]; 4],
    // Tekken Tag's arena: the eye in the drum's placement (metres), the camera's x and y axes (world)
    sky_eye: [f32; 4],
    view_x: [f32; 4],
    view_y: [f32; 4],
    // Tekken Tag's arena fog: its colour (linear), the coefficient's line (w = 1 when on)
    fog_colour: [f32; 4],
    fog_line: [f32; 4],
    // x 1: the 3D pass on the frame's sRGB bytes (Camera::gamma); y 1: an arcade scene (Camera::sky_scene)
    gamma: [f32; 4],
    // Eddy's grass: the first corner (x, z), a cell (x, z); corners a row, rows, the lattice's height (m), 1 when on
    // (each corner's move is StageArrays::grass)
    grass_grid: [f32; 4],
    grass_info: [f32; 4],
    // OpenKumite's enhancements: x 1 soft shadows
    enhance: [f32; 4],
    // Tekken 3's floor colours: the grid's centre (x, z), its tile, the PS1's line in pixels (0: off)
    // (the colours are StageArrays::floor_shades)
    floor_grid: [f32; 4],
}

/// Ledger 148: the two large vertex-only arrays split out of [`Globals`]
/// (5,856 B -> Globals 736 B + StageArrays 5,120 B) into group 0 binding 1,
/// mirroring ledger 141's bones split: a second large uniform block is the
/// remaining Adreno 619 (#418) suspect after derivatives (ledger 147).
/// Vertex visibility only: grass is read in `grass_move`, floor_shades in
/// `static_vertex`, both vertex paths.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StageArrays {
    grass: [[f32; 4]; GRASS],
    floor_shades: [[f32; 4]; 31],
}

/// Ledger 155: one-shot sentinel over the StageArrays endpoints
/// (grass first/last, floor_shades first/last scalar) through the
/// production buffer + a separate diagnostic compute bind group.
/// PASS kills gross endpoint offset/stride mismatch only; middle
/// elements can still be wrong (escalate to a visual sentinel then).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const GLOBALS_SENTINEL_EXPECTED: [i32; 4] = [101, 211, 307, 401];
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const GLOBALS_SENTINEL_POISON: i32 = -777;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const GLOBALS_SENTINEL_WGSL: &str = r#"
struct StageArrays {
    grass: array<vec4<f32>, 289>,
    floor_shades: array<vec4<f32>, 31>,
};
@group(0) @binding(0) var<uniform> stage_arrays: StageArrays;
@group(0) @binding(1) var<storage, read_write> sentinel_out: array<i32, 4>;
@compute @workgroup_size(1)
fn main() {
    sentinel_out[0] = i32(stage_arrays.grass[0].x);
    sentinel_out[1] = i32(stage_arrays.grass[288].x);
    sentinel_out[2] = i32(stage_arrays.floor_shades[0].x);
    sentinel_out[3] = i32(stage_arrays.floor_shades[30].w);
}
"#;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn globals_sentinel_arrays() -> StageArrays {
    let mut arrays = StageArrays { grass: [[0.0; 4]; GRASS], floor_shades: [[0.0; 4]; 31] };
    arrays.grass[0][0] = GLOBALS_SENTINEL_EXPECTED[0] as f32;
    arrays.grass[GRASS - 1][0] = GLOBALS_SENTINEL_EXPECTED[1] as f32;
    arrays.floor_shades[0][0] = GLOBALS_SENTINEL_EXPECTED[2] as f32;
    arrays.floor_shades[30][3] = GLOBALS_SENTINEL_EXPECTED[3] as f32;
    arrays
}

/// A dispatched sentinel awaiting its async map (ledger 155).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct GlobalsSentinelPending {
    staging: wgpu::Buffer,
    mapped: Arc<std::sync::Mutex<Option<bool>>>,
}

/// Eddy's grass lattice's corners at most (17 x 17).
pub const GRASS: usize = 289;

/// Eddy's grass (0x3D43A8, 0x3E13C8): the floor cells drawn through a lattice of x, z cells and y 0..`size` (m), a
/// top corner at each corner of the cells from `first` (x, z) by `cell`, `row` a row in `rows`, its move `moves` (m); a vertex
/// moves by its cell's top corners' moves (bilinearly) x its height / `size`.
#[derive(Clone, Copy, Debug)]
pub struct Grass {
    pub first: [f32; 2],
    pub cell: [f32; 2],
    pub row: u32,
    pub rows: u32,
    pub size: f32,
    pub moves: [[f32; 4]; GRASS],
}

/// The 3D pass's pipelines for one colour target format.
struct Pipes {
    skinned_pipeline: wgpu::RenderPipeline,
    /// A character's blended primitives (Tekken Tag's) by kind: multiplying, additive (GS ALPHA 0x89, 0x48), ordinary;
    /// each first its texels of As >= 0x80 with their depth, then the others without.
    skinned_blend_pipelines: [wgpu::RenderPipeline; 6],
    /// Ledger 94 opt-in `ttt_frag_fast` variants (lit_ttt_fast entry points; shade slots
    /// reuse the shade entry points, which never call lit()).
    skinned_pipeline_ttt_fast: wgpu::RenderPipeline,
    skinned_blend_pipelines_ttt_fast: [wgpu::RenderPipeline; 6],
    /// Ledger 97 opt-in `ttt_light_fast`: vs_skinned_light_fast + ttt_fast fragment entries.
    skinned_pipeline_light_fast: wgpu::RenderPipeline,
    skinned_blend_pipelines_light_fast: [wgpu::RenderPipeline; 6],
    /// Ledger 118 opt-in `skinned_slim_varyings`: VsOutSlim sets (+ light-fast vertex).
    skinned_pipeline_slim: wgpu::RenderPipeline,
    skinned_blend_pipelines_slim: [wgpu::RenderPipeline; 6],
    skinned_pipeline_slim_light_fast: wgpu::RenderPipeline,
    skinned_pipeline_slim_zero_skip: wgpu::RenderPipeline,
    skinned_blend_pipelines_slim_zero_skip: [wgpu::RenderPipeline; 6],
    skinned_pipeline_slim_light_fast_zero_skip: wgpu::RenderPipeline,
    skinned_blend_pipelines_slim_light_fast_zero_skip: [wgpu::RenderPipeline; 6],
    skinned_blend_pipelines_slim_light_fast: [wgpu::RenderPipeline; 6],
    /// The fighters' shadows.
    shadow_pipeline: wgpu::RenderPipeline,
    shadow_pipeline_slim: wgpu::RenderPipeline,
    floor_shadow_pipeline: wgpu::RenderPipeline,
    /// Force's blob shadows: the floor darkened (the original hardware's subtraction).
    blob_pipeline: wgpu::RenderPipeline,
    static_pipeline: wgpu::RenderPipeline,
    static_z_pipeline: wgpu::RenderPipeline,
    static_fringe_pipeline: wgpu::RenderPipeline,
    static_pipeline_slim: wgpu::RenderPipeline,
    static_z_pipeline_slim: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    /// The drum with depth (`Camera::sky_depth`).
    sky_depth_pipeline: wgpu::RenderPipeline,
    /// The stage's added and multiplying strips: on the floor (vs_static) and on the model (vs_sky), each kind.
    stage_blends: Vec<wgpu::RenderPipeline>,
    backdrop_pipeline: wgpu::RenderPipeline,
    negative_pipeline: wgpu::RenderPipeline,
    sky_pipeline_slim: wgpu::RenderPipeline,
    sky_depth_pipeline_slim: wgpu::RenderPipeline,
    backdrop_pipeline_slim: wgpu::RenderPipeline,
    negative_pipeline_slim: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    particle_alpha: wgpu::RenderPipeline,
    particle_add: wgpu::RenderPipeline,
    soft_alpha: wgpu::RenderPipeline,
    soft_add: wgpu::RenderPipeline,
    particle_alpha_slim: wgpu::RenderPipeline,
    particle_add_slim: wgpu::RenderPipeline,
    soft_alpha_slim: wgpu::RenderPipeline,
    soft_add_slim: wgpu::RenderPipeline,
    floor_shadow_pipeline_slim: wgpu::RenderPipeline,
    blob_pipeline_slim: wgpu::RenderPipeline,
    /// Anti-aliased: the resolved picture drawn back into the samples (after the HUD under the fighters).
    reload: wgpu::RenderPipeline,
}

/// RGBA texture with its bind group.
pub struct Texture {
    bind_group: wgpu::BindGroup,
    /// The same texture through the smooth (linear) sampler, for [`RenderSettings::smooth_textures`].
    bind_group_smooth: wgpu::BindGroup,
    /// Through its mipmaps, trilinear and anisotropic, for [`RenderSettings::mipmaps`].
    bind_group_filtered: wgpu::BindGroup,
    /// Plain Rgba8Unorm views of the same texels (ledger 90 gamma_plain_textures):
    /// sampling returns the sRGB bytes themselves, no hardware decode.
    bind_group_plain: wgpu::BindGroup,
    bind_group_plain_smooth: wgpu::BindGroup,
    bind_group_plain_filtered: wgpu::BindGroup,
    texture: wgpu::Texture,
    /// With mipmaps: its texels (the face animation's copies make the levels again).
    texels: Option<std::sync::Mutex<Vec<u8>>>,
}

impl Texture {
    /// Its size in texels (the app's stage-animation census logs channel texture sizes).
    pub fn dimensions(&self) -> [u32; 2] {
        [self.texture.width(), self.texture.height()]
    }

    /// Its bind group for the texture filter (0 sharp, 1 smooth, 2 filtered;
    /// 3/4/5 the same through plain views, ledger 90).
    fn group(&self, filter: usize) -> &wgpu::BindGroup {
        match filter {
            0 => &self.bind_group,
            1 => &self.bind_group_smooth,
            2 => &self.bind_group_filtered,
            3 => &self.bind_group_plain,
            4 => &self.bind_group_plain_smooth,
            _ => &self.bind_group_plain_filtered,
        }
    }
}

/// The frame's texture-filter index: plain views (3..=5) only when the
/// ledger-90 gamma_plain_textures A/B is active inside the gamma path.
fn frame_texture_filter(filter: usize, plain_gamma: bool) -> usize {
    if plain_gamma {
        filter + 3
    } else {
        filter
    }
}

#[cfg(test)]
mod frame_texture_filter_tests {
    use super::frame_texture_filter;
    #[test]
    fn plain_views_only_when_active() {
        assert_eq!([0, 1, 2].map(|f| frame_texture_filter(f, false)), [0, 1, 2]);
        assert_eq!([0, 1, 2].map(|f| frame_texture_filter(f, true)), [3, 4, 5]);
    }
}

/// How frames are drawn (the OPTION menu's GRAPHICS, or the command line).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    /// The 3D scene's resolution over the window's (0.25 .. 2: below 1 coarser, above 1 supersampled).
    pub scale: f32,
    /// Wait for the display's refresh.
    pub vsync: bool,
    /// Textures filtered (linear) instead of the original hardware's sharp texels.
    pub smooth_textures: bool,
    /// Anti-aliasing: the 3D scene's samples a pixel (1: none; 2 or 4, as the GPU has them).
    pub msaa: u32,
    /// Textures made from now on have mipmaps (3 levels), drawn trilinear and 16x anisotropic.
    pub mipmaps: bool,
    /// Tekken Tag's shadows soft: their picture finer, its edge averaged over 3 cm.
    pub soft_shadows: bool,
    /// The added lights (sparks, flames, the stages' lamps) glow: blurred and added again.
    pub glow: bool,
    /// The fighters and the camera drawn between the game's 60 Hz steps ([`Renderer::set_motion`]).
    pub smooth_motion: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self { scale: 1.0, vsync: true, smooth_textures: false, msaa: 1, mipmaps: false, soft_shadows: false, glow: false, smooth_motion: false }
    }
}

/// The 3D scene's own target when the render scale is not 1 or it is anti-aliased: colour (with a non-sRGB view for
/// the HUD drawn under the fighters), depth, and the bind group the final pass samples it through.
/// The glow's targets at half the scene's size: its picture and the blur's (and their bind groups), the depth.
/// Ledger 149: the glow's post pipelines (blurs x/y, adds frame/gamma),
/// made lazily on the first glow frame with [`Renderer::glow_pipes`] —
/// strict skip: with glow never wanted, no glow pipeline is created at
/// all (Manus count on public main: 63 off / 96 on; this tree's larger
/// `Pipes` sets make it 207 off / 310 on — see ledger149 notes).
struct GlowPipelines {
    blur: [wgpu::RenderPipeline; 2],
    add: [wgpu::RenderPipeline; 2],
}

struct Glow {
    size: [u32; 2],
    views: [wgpu::TextureView; 2],
    groups: [wgpu::BindGroup; 2],
    depth: wgpu::TextureView,
}

struct SceneTarget {
    size: [u32; 2],
    colour: wgpu::Texture,
    depth: wgpu::TextureView,
    group: wgpu::BindGroup,
    /// Anti-aliased: the samples' colour and depth (their count, the pass's format), resolved into `colour`; and
    /// `colour` as the reload reads it, through either view.
    msaa: Option<(u32, wgpu::TextureFormat, wgpu::TextureView, wgpu::TextureView)>,
    reload: [wgpu::BindGroup; 2],
}

pub struct SkinnedModel {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    count: u32,
    /// The indices from here to `count` are drawn blended, after every model's others: multiplying ones to
    /// `layers[0]`, additive ones to `layers[1]`, then ordinary ones.
    blend_from: u32,
    layers: [u32; 2],
    /// The skinning matrices (ledger 164): one read-only storage buffer of
    /// `MAX_BONES` matrices, group 2 binding 0 (a uniform array on wasm/WebGL2).
    bones: wgpu::Buffer,
    bones_group: wgpu::BindGroup,
    texture: Arc<Texture>,
    /// The shadow mesh (vertices, indices, count), on the same bones.
    shadow: Option<(wgpu::Buffer, wgpu::Buffer, u32)>,
    /// Stable identity plus a change counter for everything the shadow-picture vertex shader reads from this model.
    shadow_identity: u64,
    shadow_revision: AtomicU64,
    /// `set_fill` writes this otherwise separately from the pose matrices.
    last_fill: std::sync::Mutex<Option<[u8; 64]>>,
    /// Smooth motion: the step of its last skinning matrices, the step's before and its own.
    motion: std::sync::Mutex<(u64, Vec<Mat4>, Vec<Mat4>)>,
    /// Round 31: the exact bone bytes last sent (or queued) for this model,
    /// for the unchanged skip. `None` until the first write, which is always
    /// direct. Disjoint from `set_fill`'s last bone: updates write at most
    /// `MAX_BONES - 1` matrices (all but the last).
    last_bones: std::sync::Mutex<Option<Vec<u8>>>,
    /// Drawn with the stage, before the overlay's under part (Tekken Tag's arenas' people farther than the HUD's
    /// depth, 1 m behind the farther fighter, 0x3C0098: the HUD covers them).
    early: std::sync::atomic::AtomicBool,
}

static NEXT_SHADOW_MODEL_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShadowPictureKey {
    /// Exact bits of g.shadow.xy/z and g.shadow_map.xyz; alpha is not read by the picture pass.
    globals: [u32; 6],
    /// Ordered shadow-channel inputs: model identity and shadow-affecting mutation revision.
    models: Vec<(u64, u64)>,
}

/// Opt-in alternate-frame shadow-picture updates (ledger 102, DeepSeek
/// state machine adapted to the real cache): the existing key cache
/// already skips unchanged frames for free, so this only defers a
/// *changed* redraw by one eligible frame. The caller must not commit
/// the new key on a skip (the existing commit is redraw-gated), so the
/// next eligible frame redraws. `due` flips once per eligible,
/// non-bypass frame — cache hits count as the skip frame — and an
/// invalidated key (`shadow_picture_key == None`: first frame,
/// `soft_shadows` recreation, bypass) always redraws immediately.
#[derive(Debug)]
struct AlternateShadows {
    due: bool,
}
impl Default for AlternateShadows {
    fn default() -> Self {
        Self { due: true }
    }
}
impl AlternateShadows {
    fn reset(&mut self) {
        self.due = true;
    }
    /// Returns `(redraw, alternate_skip)`. Call exactly once per frame
    /// at the shadow-picture decision; `needed` is the existing
    /// key-diff decision, `ineligible_or_bypass` covers no shadow
    /// picture this frame or the `shadow_picture` bisect skip.
    fn decide(&mut self, enabled: bool, ineligible_or_bypass: bool, needed: bool, invalidated: bool) -> (bool, bool) {
        if !enabled || ineligible_or_bypass {
            self.due = true;
            return (needed, false);
        }
        let due = self.due;
        self.due = !due;
        if needed && invalidated {
            self.due = false;
            return (true, false);
        }
        if needed && !due {
            return (false, true);
        }
        (needed, false)
    }
}

/// Model-key reasons are a classification, not an exclusive per-redraw total:
/// a globals change may coincide with either model reason. Identity/order and
/// revision are mutually exclusive: revisions are compared only when the
/// ordered identity sequence is unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ShadowPictureKeyChangeReasons {
    globals: bool,
    model_identity_order: bool,
    model_revision: bool,
}

fn shadow_picture_key_change_reasons(old: &ShadowPictureKey, new: &ShadowPictureKey) -> ShadowPictureKeyChangeReasons {
    let same_model_order = old.models.len() == new.models.len() && old.models.iter().zip(&new.models).all(|(a, b)| a.0 == b.0);
    ShadowPictureKeyChangeReasons {
        globals: old.globals != new.globals,
        model_identity_order: !same_model_order,
        model_revision: same_model_order && old.models.iter().zip(&new.models).any(|(a, b)| a.1 != b.1),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ShadowPictureDrawCounts {
    draws: u64,
    indices: u64,
    max_indices: u64,
}
impl ShadowPictureDrawCounts {
    fn record(&mut self, indices: u32) {
        let indices = u64::from(indices);
        self.draws += 1;
        self.indices += indices;
        self.max_indices = self.max_indices.max(indices);
    }
}

/// CPU-only accounting for the existing shadow-picture decision and draw
/// list. This owns no GPU object and stores no per-frame/model samples.
#[derive(Debug, Default)]
struct ShadowPictureProbe {
    submitted_frames: u64,
    eligible: u64,
    ineligible: u64,
    redraws: u64,
    cache_hits: u64,
    alternate_skips: u64,
    bypass: u64,
    key_first_invalidated: u64,
    key_globals_changed: u64,
    key_model_identity_order_changed: u64,
    key_model_revision_changed: u64,
    shadow_models_total: u64,
    max_shadow_models: u64,
    eligible_over_cap_frames: u64,
    over_cap_redraws: u64,
    truncated_models: u64,
    mask_draws: u64,
    mask_indices: u64,
    max_indices_per_draw: u64,
    max_draws_per_redraw: u64,
    max_indices_per_redraw: u64,
    target_side_last: u32,
    channel_cap_last: usize,
    target_side_128: u64,
    target_side_1024: u64,
    target_side_2048: u64,
    target_side_other: u64,
    soft_shadows_last: bool,
    soft_shadows_on: u64,
    soft_shadows_off: u64,
    /// First GPU-anchored window after enabling starts partway through a second.
    window_partial: bool,
    /// A busy timestamp callback deferred a boundary snapshot for this window.
    window_deferred: bool,
    since: Option<std::time::Instant>,
    gpu_window_start: Option<std::time::Instant>,
}
impl ShadowPictureProbe {
    fn record_frame(
        &mut self,
        eligible: bool,
        bypass: bool,
        redraw: bool,
        alternate_skip: bool,
        old_key: Option<&ShadowPictureKey>,
        new_key: Option<&ShadowPictureKey>,
        target_side: u32,
        soft_shadows: bool,
        shadow_models: usize,
        channel_cap: usize,
    ) {
        self.submitted_frames += 1;
        self.target_side_last = target_side;
        self.channel_cap_last = channel_cap;
        match target_side {
            128 => self.target_side_128 += 1,
            1024 => self.target_side_1024 += 1,
            2048 => self.target_side_2048 += 1,
            _ => self.target_side_other += 1,
        }
        self.soft_shadows_last = soft_shadows;
        if soft_shadows {
            self.soft_shadows_on += 1;
        } else {
            self.soft_shadows_off += 1;
        }
        if bypass {
            self.bypass += 1;
        }

        if !eligible {
            self.ineligible += 1;
            return;
        }

        self.eligible += 1;
        self.shadow_models_total += shadow_models as u64;
        self.max_shadow_models = self.max_shadow_models.max(shadow_models as u64);
        let over_cap = shadow_models > channel_cap;
        if over_cap {
            self.eligible_over_cap_frames += 1;
        }

        // A bypass is counted separately and is neither a cache hit nor a redraw.
        if bypass {
            return;
        }
        if !redraw {
            // An alternate-frame deferral is not a cache hit: the key
            // changed and the picture is one frame stale.
            if alternate_skip {
                self.alternate_skips += 1;
            } else {
                self.cache_hits += 1;
            }
            return;
        }

        self.redraws += 1;
        if over_cap {
            self.over_cap_redraws += 1;
            self.truncated_models += shadow_models.saturating_sub(channel_cap) as u64;
        }
        match (old_key, new_key) {
            (None, _) | (_, None) => self.key_first_invalidated += 1,
            (Some(old), Some(new)) => {
                let reasons = shadow_picture_key_change_reasons(old, new);
                self.key_globals_changed += reasons.globals as u64;
                self.key_model_identity_order_changed += reasons.model_identity_order as u64;
                self.key_model_revision_changed += reasons.model_revision as u64;
            }
        }
    }

    fn record_draws(&mut self, draws: ShadowPictureDrawCounts) {
        self.mask_draws += draws.draws;
        self.mask_indices += draws.indices;
        self.max_indices_per_draw = self.max_indices_per_draw.max(draws.max_indices);
        self.max_draws_per_redraw = self.max_draws_per_redraw.max(draws.draws);
        self.max_indices_per_redraw = self.max_indices_per_redraw.max(draws.indices);
    }

    fn summary_line(&self) -> String {
        let redraws = self.redraws.max(1) as f64;
        let eligible = self.eligible.max(1) as f64;
        format!(
            "shadow-picture-probe: 1s summary window_source={} window_partial={} window_deferred={} submitted={} eligible={} ineligible={} redraws={} cache_hits={} alternate_skips={} bypass={} key_first_invalidated={} key_globals={} key_model_identity_order={} key_model_revision={} mask_draws={} draws_per_redraw={:.2} mask_indices={} indices_per_redraw={:.1} max_indices_per_draw={} max_draws_per_redraw={} max_indices_per_redraw={} shadow_models_total={} shadow_models_per_eligible={:.2} max_shadow_models={} channel_cap={} eligible_over_cap={} over_cap_redraws={} truncated_models={} target_side_last={} target_side_128={} target_side_1024={} target_side_2048={} target_side_other={} soft_shadows_last={} soft_on={} soft_off={}",
            if self.gpu_window_start.is_some() { "gpu-anchor" } else { "local" },
            self.window_partial,
            self.window_deferred,
            self.submitted_frames,
            self.eligible,
            self.ineligible,
            self.redraws,
            self.cache_hits,
            self.alternate_skips,
            self.bypass,
            self.key_first_invalidated,
            self.key_globals_changed,
            self.key_model_identity_order_changed,
            self.key_model_revision_changed,
            self.mask_draws,
            self.mask_draws as f64 / redraws,
            self.mask_indices,
            self.mask_indices as f64 / redraws,
            self.max_indices_per_draw,
            self.max_draws_per_redraw,
            self.max_indices_per_redraw,
            self.shadow_models_total,
            self.shadow_models_total as f64 / eligible,
            self.max_shadow_models,
            self.channel_cap_last,
            self.eligible_over_cap_frames,
            self.over_cap_redraws,
            self.truncated_models,
            self.target_side_last,
            self.target_side_128,
            self.target_side_1024,
            self.target_side_2048,
            self.target_side_other,
            self.soft_shadows_last,
            self.soft_shadows_on,
            self.soft_shadows_off,
        )
    }

    /// When timestamps are active, flush only after the async GPU aggregator
    /// advances its own window anchor. `gpu_window_busy` defers the check; it
    /// never blocks the render thread. Without GPU timestamps, use a local
    /// one-second window. This is called before adding the current submitted
    /// frame, so a newly observed boundary closes the preceding bucket first.
    /// The first GPU bucket is marked partial because the toggle may be enabled
    /// midway through an already-running timestamp window.
    fn check_flush(&mut self, now: std::time::Instant, gpu_window_start: Option<std::time::Instant>, gpu_window_busy: bool) -> Option<String> {
        if gpu_window_busy {
            self.window_deferred = true;
            return None;
        }

        let boundary = if let Some(start) = gpu_window_start {
            self.since = None;
            match self.gpu_window_start {
                None => {
                    self.gpu_window_start = Some(start);
                    self.window_partial = true;
                    return None;
                }
                Some(previous) if previous != start => {
                    self.gpu_window_start = Some(start);
                    true
                }
                Some(_) => {
                    // The lock became available without a window transition:
                    // there was no missed boundary to report.
                    self.window_deferred = false;
                    false
                }
            }
        } else {
            self.gpu_window_start = None;
            let Some(previous) = self.since else {
                self.since = Some(now);
                return None;
            };
            if now.duration_since(previous).as_secs() < 1 {
                return None;
            }
            self.since = Some(now);
            true
        };

        if !boundary {
            return None;
        }
        if self.submitted_frames == 0 {
            self.window_partial = false;
            self.window_deferred = false;
            return None;
        }

        let line = self.summary_line();
        let next_gpu_window = self.gpu_window_start;
        let next_since = if next_gpu_window.is_some() { None } else { Some(now) };
        *self = Self { gpu_window_start: next_gpu_window, since: next_since, ..Default::default() };
        Some(line)
    }
}

impl SkinnedModel {
    /// Draw the model before the overlay's under part, or with the characters (`early`).
    pub fn set_early(&self, on: bool) {
        self.early.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// The model's texture (its own: the face animation writes into it).
    pub fn texture(&self) -> &Texture {
        &self.texture
    }
}

/// Advance a sorted mesh's position-generation key (round 59). On u64 wrap, forget
/// both caches keyed by it, so an old generation-0 entry cannot become valid again.
fn advance_sky_generation(generation: &mut u64, sort_meter: &mut crate::sort_cache::SortSkipMeter, centroids: &mut Option<(u64, Vec<Vec3>)>) {
    let wrapped = *generation == u64::MAX;
    *generation = generation.wrapping_add(1);
    if wrapped {
        sort_meter.forget();
        *centroids = None;
    }
}

pub struct StaticMesh {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    count: u32,
    texture: Arc<Texture>,
    /// Drawn without depth, sorted far to near each frame as the original hardware's ordering table does (the backdrop
    /// drum): its positions and triangles.
    sorted: Option<(Vec<Vec3>, Vec<[u32; 3]>)>,
    /// 0 drawn over what is behind it; 1 added to it, 2 multiplying it, 3 blended over it (Tekken Tag's lights and
    /// gloss, its painted shadows, its fades: drawn after the stage, depth-tested, never written); 4 its texels of full
    /// alpha drawn with the stage, the others blended with the strips (Tekken Tag's grass).
    blend: u8,
    /// A sky mesh drawn after the stage's strips, as the PS2 draws an arena's objects after the arena (0x3D10D0
    /// after 0x3DE6C0): its painted shadows do not darken them.
    late: bool,
    /// A sky mesh drawn before the floor and the stage, without depth: an arcade stage's helicopter, whose own
    /// ordering table the game links behind the floor's (0x801E2B28: entry 1022).
    first: bool,
    /// Level (its height under a hundredth of its width): an added one is light cast on a floor, not a lamp, and
    /// does not glow.
    flat: bool,
    /// Its points' lowest and highest corners: the floor shadow skips a mesh wholly off the shadow picture.
    bounds: [Vec3; 2],
    /// A floor-cell mesh (a vertex's `cell.w`, the floor's count of levels, over a half): the shader moves its
    /// vertices by whole windows into the window, so its bounds do not say where it is drawn — never culled.
    cells: bool,
    /// Its floor-cell vertices summarised (round 25, [`cell_cull::CellSpan`]): `None` if no
    /// vertex is a floor cell. The CPU cell cull (measure-first only, for now) reads this;
    /// `cells` is `cell_span.is_some()`.
    cell_span: Option<cell_cull::CellSpan>,
    /// A sky mesh moved each frame by one rigid transform (a stage's turning part, the Bowl's ball and pins,
    /// an ending's held props): the transform, and the uniform buffer + bind group carrying it to `vs_sky`.
    /// None: the mesh never moves, and the shader turns its vertices by the identity.
    spin: Option<Spin>,
    /// How many times [`Renderer::move_mesh`] rewrote this mesh's positions (round 24): the
    /// sort-skip meter's generation — a Track mesh's positions change, so a sort that
    /// reuses the previous order must know. A Spin mesh's positions never change (only its
    /// matrix does), so its generation stays 0.
    generation: u64,
    /// The sort-skip meter (round 24): how often `sort_mesh` is called with inputs identical
    /// to the previous call's. A `RefCell` because `sort_mesh` takes the mesh by shared
    /// reference; the render thread is the only reader, so no lock is needed.
    sort_meter: std::cell::RefCell<crate::sort_cache::SortSkipMeter>,
    /// Per-triangle vertex sums, cached by generation (round 26): the centroid depth key
    /// needs `p_a + p_b + p_c` per triangle, computed once per generation instead of once
    /// per frame. `None` until the first cull-off sort.
    centroids: std::cell::RefCell<Option<(u64, Vec<Vec3>)>>,
    /// What `ibuf` holds (round 26): the last index list written, so the write is skipped
    /// when the order is unchanged.
    last_indices: std::cell::RefCell<Vec<u32>>,
    /// How many `sort_mesh` calls left the index order unchanged (write skipped) / rewrote
    /// it (round 26): logged once a second with the sort-skip line.
    order_same: std::cell::Cell<u64>,
    order_changed: std::cell::Cell<u64>,
    /// Number of non-padding indices in the latest sorted order (round 28, Manus sky-draw
    /// shrink). Unsorted meshes and meshes not yet sorted draw their original full count;
    /// a sorted mesh draws only its kept triangles, not the degenerate culled tail.
    kept: std::cell::Cell<u32>,
    /// Drawn by a [`batched_statics::BatchedStatics`] batch instead of the per-mesh loop (round 13):
    /// set at stage load for batchable meshes, when batching is enabled. The mesh's own buffers
    /// stay — the floor-shadow and glow passes still draw it individually.
    batched: bool,
}

/// A non-owning mesh sequence. `Slice` views the owner's contiguous mesh storage directly;
/// `Ordered` applies a validated in-range index sequence without materializing references. `Refs`
/// keeps compatibility with callers that already have a reference slice. No variant clones
/// or owns meshes, so mutations to a mesh remain visible to the renderer.
pub struct MeshList<'a, T> {
    source: MeshListSource<'a, T>,
}

enum MeshListSource<'a, T> {
    Slice(&'a [T]),
    Refs(&'a [&'a T]),
    Ordered(&'a [T], &'a [usize]),
}

impl<T> Copy for MeshListSource<'_, T> {}
impl<T> Clone for MeshListSource<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for MeshList<'_, T> {}
impl<T> Clone for MeshList<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, T> MeshList<'a, T> {
    /// View every item in a contiguous owner slice, in its original order.
    pub fn slice(items: &'a [T]) -> Self {
        Self { source: MeshListSource::Slice(items) }
    }

    /// View an existing list of references without copying it.
    pub fn refs(items: &'a [&'a T]) -> Self {
        Self { source: MeshListSource::Refs(items) }
    }

    /// View `items` in the given index sequence. Repeated or omitted indices are preserved;
    /// callers that require a permutation must establish that invariant themselves. Returns
    /// `None` if any index is out of range. The diagnostic A/B caller supplies `Scene.batch_order`,
    /// which is built as a permutation; indices are checked once, not during rendering.
    pub fn ordered(items: &'a [T], order: &'a [usize]) -> Option<Self> {
        order.iter().all(|&i| i < items.len()).then_some(Self { source: MeshListSource::Ordered(items, order) })
    }

    pub fn len(self) -> usize {
        match self.source {
            MeshListSource::Slice(items) => items.len(),
            MeshListSource::Refs(items) => items.len(),
            MeshListSource::Ordered(_, order) => order.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn get(self, index: usize) -> Option<&'a T> {
        match self.source {
            MeshListSource::Slice(items) => items.get(index),
            MeshListSource::Refs(items) => items.get(index).copied(),
            MeshListSource::Ordered(items, order) => order.get(index).and_then(|&i| items.get(i)),
        }
    }

    pub fn iter(self) -> MeshListIter<'a, T> {
        let source = match self.source {
            MeshListSource::Slice(items) => MeshListIterSource::Slice(items.iter()),
            MeshListSource::Refs(items) => MeshListIterSource::Refs(items.iter().copied()),
            MeshListSource::Ordered(items, order) => MeshListIterSource::Ordered(items, order.iter()),
        };
        MeshListIter { source }
    }

    /// An identity component for ordered views, used to keep visibility-cache keys distinct.
    fn order_identity(self) -> usize {
        match self.source {
            MeshListSource::Ordered(_, order) => order.as_ptr() as usize,
            _ => 0,
        }
    }
}

enum MeshListIterSource<'a, T> {
    Slice(std::slice::Iter<'a, T>),
    Refs(std::iter::Copied<std::slice::Iter<'a, &'a T>>),
    Ordered(&'a [T], std::slice::Iter<'a, usize>),
}

/// Iterator returned by [`MeshList::iter`].
pub struct MeshListIter<'a, T> {
    source: MeshListIterSource<'a, T>,
}

impl<'a, T> Iterator for MeshListIter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.source {
            MeshListIterSource::Slice(items) => items.next(),
            MeshListIterSource::Refs(items) => items.next(),
            MeshListIterSource::Ordered(items, order) => order.next().map(|&i| &items[i]),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match &self.source {
            MeshListIterSource::Slice(items) => items.len(),
            MeshListIterSource::Refs(items) => items.len(),
            MeshListIterSource::Ordered(_, order) => order.len(),
        };
        (len, Some(len))
    }
}

impl<T> ExactSizeIterator for MeshListIter<'_, T> {}

impl<'a, T> IntoIterator for MeshList<'a, T> {
    type Item = &'a T;
    type IntoIter = MeshListIter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// A repeatable borrowed view of the frame's skinned models (round 55, Manus): the
/// factory supplies a fresh ordered iterator per traversal, so no per-frame
/// `Vec<&SkinnedModel>` is collected. Stored inline; no heap allocation.
pub struct ModelListView<F, I> {
    factory: F,
    _iterator: std::marker::PhantomData<fn() -> I>,
}

impl<F, I> ModelListView<F, I> {
    pub fn new(factory: F) -> Self {
        Self { factory, _iterator: std::marker::PhantomData }
    }
}

impl<F, I> ModelListView<F, I>
where
    F: Fn() -> I,
{
    /// Start a fresh traversal in the sequence's original order.
    pub fn iter(&self) -> I {
        (self.factory)()
    }
}

impl<'model, F, I> IntoIterator for &ModelListView<F, I>
where
    F: Fn() -> I,
    I: Iterator<Item = &'model SkinnedModel>,
{
    type Item = &'model SkinnedModel;
    type IntoIter = I;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// A sky mesh's rigid transform for this frame: the matrix, and the uniform buffer + bind group carrying it
/// to `vs_sky` (made on the first [`Renderer::spin_mesh`] call, so a mesh that never moves has none).
struct Spin {
    matrix: Mat4,
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
}

/// The points' lowest and highest corners. (Reference for the fused summary's differential test.)
#[cfg(test)]
fn bounds(vertices: &[StaticVertex]) -> [Vec3; 2] {
    vertices.iter().fold([Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)], |[lo, hi], v| [lo.min(Vec3::from(v.pos)), hi.max(Vec3::from(v.pos))])
}

/// Whether a mesh within `bounds` lies wholly off the shadow picture: the shader's `shadow_picture_at` of its corners
/// (through the floor's transform) all past one edge, a little past for the soft shadows' taps.
/// `off_shadow_picture` with the per-frame part (the light's basis and origin) worked out once and
/// no heap allocation per mesh. Same result for every input, NaN included (a NaN corner never
/// culls). (Round 20, from Claude's code reply #5: the old function builds a Vec per call and
/// recomputes a normalize, a cross and an across vector every time — up to 5616 calls a frame
/// on stage 0, in the floor-shadow loop.)
#[derive(Clone, Copy)]
struct ShadowPictureCull {
    floor: Mat4,
    a: Vec3,
    b: Vec3,
    o: Vec3,
    scale: f32,
}

impl ShadowPictureCull {
    fn new(floor: Mat4, shadow: [f32; 4], shadow_map: [f32; 4]) -> Self {
        let l = Vec3::new(shadow[0], 1.0, shadow[1]).normalize();
        let across = Vec3::new(l.z, 0.0, -l.x);
        let a = if across.length_squared() > 1e-12 { across.normalize() } else { Vec3::X };
        Self { floor, a, b: l.cross(a), o: Vec3::new(shadow_map[0], shadow[2], shadow_map[1]), scale: shadow_map[2] }
    }

    fn off(&self, [lo, hi]: [Vec3; 2]) -> bool {
        // still true while every corner so far is past that edge: [a high, a low, b high, b low]
        let mut past = [true; 4];
        for i in 0..8u32 {
            let corner = Vec3::new(if i & 1 != 0 { hi.x } else { lo.x }, if i & 2 != 0 { hi.y } else { lo.y }, if i & 4 != 0 { hi.z } else { lo.z });
            let d = self.floor.transform_point3(corner) - self.o;
            let (pa, pb) = (d.dot(self.a) * self.scale, d.dot(self.b) * self.scale);
            past[0] &= pa > 1.05;
            past[1] &= pa < -1.05;
            past[2] &= pb > 1.05;
            past[3] &= pb < -1.05;
            if !past.iter().any(|&p| p) {
                return false; // a corner on the picture's side of every edge: visible
            }
        }
        true
    }

    /// The shadow picture as a clip matrix (round 33, DeepSeek floor-shadow culling
    /// job, Muse form): world -> (pa / 1.05, pb / 1.05, 0.5, 1), where pa/pb are
    /// `off`'s picture coordinates, so `off_screen(bounds, floor, picture_view_proj())`
    /// tests the same picture `off` does (the 0.1% guard widens it a hair — the safe
    /// direction). There is no stored view_proj to expose: the picture is 2D.
    fn picture_view_proj(&self) -> Mat4 {
        let s = self.scale / 1.05;
        Mat4::from_cols(
            Vec4::new(self.a.x * s, self.b.x * s, 0.0, 0.0),
            Vec4::new(self.a.y * s, self.b.y * s, 0.0, 0.0),
            Vec4::new(self.a.z * s, self.b.z * s, 0.0, 0.0),
            Vec4::new(-self.a.dot(self.o) * s, -self.b.dot(self.o) * s, 0.5, 1.0),
        )
    }

    /// Whether a floor-cell batch is certainly off the shadow picture after the
    /// shader's wrap (round 33): `cell_mesh_off` against the picture matrix, with
    /// the shader's place (`floor`, as `vs_floor_shadow` passes `g.floor` to the
    /// same `static_vertex` the main pass uses — the wrap is identical).
    fn off_cell(&self, bounds: [Vec3; 2], cells: Option<cell_cull::CellSpan>, win: &cell_cull::CellWindow, picture: Mat4) -> bool {
        cell_cull::cell_mesh_off(bounds, cells, win, self.floor, picture)
    }
}

/// (Ledger 89, DeepSeek floor-shadow scissor job, Muse fixes: bounds are local, so the
/// geometry extent along `l` is taken from `floor`-transformed corners — the packet form
/// treated bounds as world and a translated floor would shrink the rect; the union/cells
/// at the call site cover only actual floor-shadow candidates, not every static.)
/// The screen-space footprint, in pixels of `target`, containing every fragment
/// `fs_floor_shadow` can darken, given the frame's floor-shadow geometry within local
/// `bounds`. The keep region is the prism `{ o + s*a + t*b + u*l : |s|,|t| <= r, u free }`
/// (`shadow_picture_at` tests only `s`/`t`; `(a,b,l)` orthonormal, `l = a x b`). With `u`
/// bounded to the geometry's extent along `l` that slab is a box; its eight corners bound
/// every darkening fragment and their screen AABB contains any interior projection (all
/// `w > 0`). Outside the picture the shader returns 1.0 and the pipeline blend is
/// `times` (Zero, Src) — verified in `floor_shadow_pipeline` — so clipped fragments are
/// the blend identity. `None` (full target) for a degenerate light/projection/target or
/// any cell geometry (the wrap's drawn positions are not bounded by `bounds`).
fn shadow_screen_footprint(cull: &ShadowPictureCull, view_proj: Mat4, target: [u32; 2], bounds: [Vec3; 2]) -> Option<[u32; 4]> {
    let [w, h] = target;
    if w == 0 || h == 0 || !(view_proj.is_finite() && cull.floor.is_finite() && cull.o.is_finite()) {
        return None;
    }
    if !(cull.scale.is_finite() && cull.scale > 0.0 && bounds[0].is_finite() && bounds[1].is_finite()) {
        return None;
    }
    let l = cull.a.cross(cull.b);
    if !(l.is_finite() && l.length_squared() > 0.5) {
        return None;
    }
    // Soft-shadow taps reach 0.015 m in world; the 5% guard widens in the safe direction.
    let r = (1.0 / cull.scale + 0.015) * 1.05;
    let (mut lmin, mut lmax) = (f32::INFINITY, f32::NEG_INFINITY);
    for i in 0..8u32 {
        let c = Vec3::new(if i & 1 != 0 { bounds[1].x } else { bounds[0].x }, if i & 2 != 0 { bounds[1].y } else { bounds[0].y }, if i & 4 != 0 { bounds[1].z } else { bounds[0].z });
        let t = cull.floor.transform_point3(c).dot(l);
        lmin = lmin.min(t);
        lmax = lmax.max(t);
    }
    if !(lmin.is_finite() && lmax.is_finite()) {
        return None;
    }
    let o_l = cull.o.dot(l);
    let (t0, t1) = (lmin - o_l, lmax - o_l);
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for &sv in &[-r, r] {
        for &tv in &[-r, r] {
            for &u in &[t0, t1] {
                let p = cull.o + cull.a * sv + cull.b * tv + l * u;
                let c = view_proj * p.extend(1.0);
                if !(c.w.is_finite() && c.w > 0.0) {
                    return None;
                }
                let (nx, ny) = (c.x / c.w, c.y / c.w);
                if !(nx.is_finite() && ny.is_finite()) {
                    return None;
                }
                lo[0] = lo[0].min((nx * 0.5 + 0.5) * w as f32);
                lo[1] = lo[1].min((0.5 - ny * 0.5) * h as f32);
                hi[0] = hi[0].max((nx * 0.5 + 0.5) * w as f32);
                hi[1] = hi[1].max((0.5 - ny * 0.5) * h as f32);
            }
        }
    }
    let x0 = (lo[0].floor() - 1.0).max(0.0);
    let y0 = (lo[1].floor() - 1.0).max(0.0);
    let x1 = (hi[0].ceil() + 1.0).min(w as f32);
    let y1 = (hi[1].ceil() + 1.0).min(h as f32);
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

fn shadow_scissor_rect(cull: &ShadowPictureCull, view_proj: Mat4, target: [u32; 2], bounds: [Vec3; 2], cells: bool) -> Option<[u32; 4]> {
    if cells {
        return None;
    }
    shadow_screen_footprint(cull, view_proj, target, bounds)
}

/// (Ledger 104, DeepSeek glow footprint, Muse fixes: DeepSeek's form
/// projected raw bounds with no floor transform and no behind-camera
/// guard, and covered every static. Here bounds are local, so corners go
/// through `floor` then `view_proj`; any corner with `w <= 0` or
/// non-finite clip returns `None` (full target), as do floor cells
/// (wrap positions unbounded by `bounds`) and a full-target rect.)
/// Screen-space footprint in pixels of `target` containing every fragment
/// the glow colour pass can write for geometry within local `bounds`.
fn glow_scissor_rect(floor: Mat4, view_proj: Mat4, target: [u32; 2], bounds: [Vec3; 2], cells: bool) -> Option<[u32; 4]> {
    if cells || target[0] == 0 || target[1] == 0 || !(floor.is_finite() && view_proj.is_finite() && bounds[0].is_finite() && bounds[1].is_finite()) {
        return None;
    }
    let clip = view_proj * floor;
    let (mut lo, mut hi) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    for i in 0..8u32 {
        let c = Vec3::select(glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0), bounds[1], bounds[0]);
        let p = clip * c.extend(1.0);
        if !(p.is_finite() && p.w > 0.0) {
            return None;
        }
        let (nx, ny) = (p.x / p.w, p.y / p.w);
        lo[0] = lo[0].min((nx * 0.5 + 0.5) * target[0] as f32);
        lo[1] = lo[1].min((0.5 - ny * 0.5) * target[1] as f32);
        hi[0] = hi[0].max((nx * 0.5 + 0.5) * target[0] as f32);
        hi[1] = hi[1].max((0.5 - ny * 0.5) * target[1] as f32);
    }
    let x0 = (lo[0].floor() - 1.0).max(0.0);
    let y0 = (lo[1].floor() - 1.0).max(0.0);
    let x1 = (hi[0].ceil() + 1.0).min(target[0] as f32);
    let y1 = (hi[1].ceil() + 1.0).min(target[1] as f32);
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let rect = [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32];
    (rect != [0, 0, target[0], target[1]]).then_some(rect)
}

#[cfg(test)]
mod glow_footprint_tests {
    use super::*;

    #[test]
    fn centered_bounds_clip_to_middle() {
        // Identity floor/projection: bounds x/y in -0.5..0.5 -> middle half.
        let rect = glow_scissor_rect(Mat4::IDENTITY, Mat4::IDENTITY, [100, 100], [Vec3::new(-0.5, -0.5, 0.0), Vec3::new(0.5, 0.5, 0.5)], false);
        assert_eq!(rect, Some([24, 24, 52, 52]));
    }

    #[test]
    fn cells_full_and_behind_camera_fall_back() {
        let b = [Vec3::new(-0.5, -0.5, 0.0), Vec3::new(0.5, 0.5, 0.5)];
        assert_eq!(glow_scissor_rect(Mat4::IDENTITY, Mat4::IDENTITY, [100, 100], b, true), None);
        let full = [Vec3::new(-2.0, -2.0, 0.0), Vec3::new(2.0, 2.0, 0.5)];
        assert_eq!(glow_scissor_rect(Mat4::IDENTITY, Mat4::IDENTITY, [100, 100], full, false), None);
        // A projection flipping w negative for these corners: no rect.
        let flip = Mat4::from_cols(Vec4::X, Vec4::Y, Vec4::Z, Vec4::new(0.0, 0.0, 0.0, -1.0));
        assert_eq!(glow_scissor_rect(Mat4::IDENTITY, flip, [100, 100], b, false), None);
        assert_eq!(glow_scissor_rect(Mat4::IDENTITY, Mat4::IDENTITY, [0, 100], b, false), None);
    }
}

#[cfg(test)]
fn off_shadow_picture([lo, hi]: [Vec3; 2], floor: Mat4, shadow: [f32; 4], shadow_map: [f32; 4]) -> bool {
    let l = Vec3::new(shadow[0], 1.0, shadow[1]).normalize();
    let across = Vec3::new(l.z, 0.0, -l.x);
    let a = if across.length_squared() > 1e-12 { across.normalize() } else { Vec3::X };
    let (b, o) = (l.cross(a), Vec3::new(shadow_map[0], shadow[2], shadow_map[1]));
    let at: Vec<[f32; 2]> =
        (0..8).map(|i| floor.transform_point3(Vec3::select(glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0), hi, lo)) - o).map(|d| [d.dot(a) * shadow_map[2], d.dot(b) * shadow_map[2]]).collect();
    (0..2).any(|j| at.iter().all(|p| p[j] > 1.05) || at.iter().all(|p| p[j] < -1.05))
}

/// A mesh is culled only when it is outside the picture by more than this fraction of w, so
/// rounding in the vertex shader can never drop a mesh that touches an edge.
pub const CULL_GUARD: f32 = 1.001;

/// Whether a mesh within `bounds` lies wholly off the screen: its corners (through `place`) all
/// behind the camera, or all past one edge of the picture. The picture's clip space is the DirectX one (x and y in
/// -w..w, z in 0..w), as `Camera::projection` makes it; a corner behind the camera flips its clip, so a mesh
/// straddling the camera's plane is kept. (Round 11: the eight corners live on the stack — no heap
/// allocation per call, about 10-15k a frame at stage 0 — and a 0.1% guard in the safe direction
/// keeps a mesh a float error from the edge. The z tests stay: no static is pushed to z == w, and
/// the drum is never culled, so they are legitimate culls.)
pub fn off_screen(bounds: [Vec3; 2], place: Mat4, view_proj: Mat4) -> bool {
    off_screen_guarded(bounds, place, view_proj, CULL_GUARD)
}

/// As `off_screen`, with `guard` >= 1.0 widening the picture (1.0 + pad in NDC units).
pub fn off_screen_guarded([lo, hi]: [Vec3; 2], place: Mat4, view_proj: Mat4, guard: f32) -> bool {
    if !(lo.is_finite() && hi.is_finite() && place.is_finite() && view_proj.is_finite()) {
        return false;
    }
    off_screen_with_clip([lo, hi], view_proj * place, guard)
}

/// Reusable exact-input transform for a set of bounds tested against the same `place` and camera.
/// Construction preserves the original finite-input guard and multiplication order; only the
/// repeated `view_proj * place` product is hoisted out of per-copy/per-mesh cull tests
/// (round 40, Manus strip-cull job).
#[derive(Clone, Copy, Debug)]
pub(crate) struct OffScreenTransform {
    clip_from_local: Mat4,
    inputs_finite: bool,
}

impl OffScreenTransform {
    pub(crate) fn new(place: Mat4, view_proj: Mat4) -> Self {
        let inputs_finite = place.is_finite() && view_proj.is_finite();
        Self { clip_from_local: if inputs_finite { view_proj * place } else { Mat4::ZERO }, inputs_finite }
    }

    pub(crate) fn off_screen(self, bounds: [Vec3; 2], guard: f32) -> bool {
        if !self.inputs_finite || !(bounds[0].is_finite() && bounds[1].is_finite()) {
            return false;
        }
        off_screen_with_clip(bounds, self.clip_from_local, guard)
    }
}

fn off_screen_with_clip([lo, hi]: [Vec3; 2], m: Mat4, guard: f32) -> bool {
    let guard = if guard.is_finite() && guard >= 1.0 { guard } else { CULL_GUARD };
    // bit 0/1: left/right of the picture, bit 2/3: below/above, bit 4: before the near plane, bit 5:
    // past the far one (z lives in 0..w). A corner proves "outside" only when w > 0; a corner at
    // w <= 0 clears every bit (the mesh straddles or is behind the camera). The guard widens the
    // x/y sides and the near plane by the same 0.1% of w, so a mesh a float error from a plane is
    // kept — but the far test stays strict: a perspective projection compresses the whole region
    // past the far plane into at most near/(far-near) past w (0.1% for a 0.1/100 camera, 0.0125%
    // for the game's 0.05/400), so any relative guard there would swallow the far cull entirely
    // (round 12: a 0.1% far guard failed `far_geometry_is_culled` — a box at z = 500 sits at
    // ndc_z = 1.001, inside the guard). The strict far test is safe: no static sits at z == w,
    // and the drum is never culled (round 10).
    let mut all_out = 0b11_1111u8;
    let mut all_behind = true;
    for i in 0..8u32 {
        let corner = Vec3::new(if i & 1 != 0 { hi.x } else { lo.x }, if i & 2 != 0 { hi.y } else { lo.y }, if i & 4 != 0 { hi.z } else { lo.z });
        let c = m * corner.extend(1.0);
        if c.w <= 0.0 {
            all_out = 0;
        } else {
            // NaN falls through to here: no bit set, so the mesh is kept
            all_behind = false;
            let w = c.w * guard;
            let mut code = 0u8;
            if c.x < -w {
                code |= 1;
            }
            if c.x > w {
                code |= 2;
            }
            if c.y < -w {
                code |= 4;
            }
            if c.y > w {
                code |= 8;
            }
            if c.z < -c.w * (guard - 1.0) {
                code |= 16;
            }
            // (strict: see the comment above — a relative guard here would eat the far cull)
            if c.z > c.w {
                code |= 32;
            }
            all_out &= code;
        }
        if all_out == 0 && !all_behind {
            return false; // visible meshes leave after a few corners
        }
    }
    all_behind || all_out != 0
}

/// (Round 54, ChatGPT floor-shadow+glow job.) The floor-shadow per-mesh keep test,
/// lazy: an invisible non-cell mesh cannot draw whatever the shadow picture says, so
/// its eight-corner shadow test is skipped; cell meshes and `no_shadow_cull` keep
/// their original early exits. Result identical to
/// `no_shadow_cull || has_cells || (!shadow_off && screen_visible)`.
#[inline]
fn floor_shadow_mesh_keep(no_shadow_cull: bool, has_cells: bool, screen_visible: impl FnOnce() -> bool, shadow_off: impl FnOnce() -> bool) -> bool {
    no_shadow_cull || has_cells || (screen_visible() && !shadow_off())
}

/// Whether each static is drawn this frame: its floor-cell exemption, or its bounds on screen.
/// The predicate the main, strips, floor-shadow and glow passes all share (each tests the same
/// bounds through the same `floor` and `view_proj`), computed once per frame into `out` — one
/// `off_screen` per static per frame instead of one per pass (round 13: 3-4 evaluations per
/// static per frame before — the main loop, the floor shadow, and the glow depth/colour passes
/// when glow is on). `out` is reused across frames (grown as needed); entries are in the
/// statics list's order, so a pass reads `out[i]` for `statics[i]` — never for a sky mesh.
/// (The per-mesh path only: a batched static is drawn by its batch, and the batch is culled
/// as a whole by the frame's cell cull instead — round 27.)
fn statics_visible<'a>(meshes: impl Iterator<Item = (&'a [Vec3; 2], bool)>, floor: Mat4, view_proj: Mat4, out: &mut Vec<bool>) {
    out.clear();
    out.extend(meshes.map(|(bounds, cells)| cells || !off_screen(*bounds, floor, view_proj)));
}

/// (Round 53, DeepSeek prep-visible job, adapted to the real `cells: bool`.) When every
/// static is a floor-cell mesh, `statics_visible` yields all-true regardless of camera —
/// yet walking 5616 large `StaticMesh` values to learn that cost 2.13 ms/frame on Tag.
/// This caches the all-cells verdict for one statics list identity (first/last mesh
/// address + length, plus the index-sequence address for ordered views; the scene's
/// canonical statics are contiguous and stable across frames) and the frame then fills
/// `visible` with one resize. A different
/// list recomputes through the exact generic path and re-caches; stage load also calls
/// `Renderer::invalidate_visible_cache`, so a reloaded stage at a reused address with the
/// same length can never inherit the old verdict. Mixed lists never take the fast path.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StaticsVisibleCache {
    first: usize,
    last: usize,
    len: usize,
    order: usize,
    all_cells: bool,
}

impl StaticsVisibleCache {
    fn key(statics: MeshList<'_, StaticMesh>) -> (usize, usize, usize, usize) {
        let len = statics.len();
        let first = statics.get(0).map_or(0, |m| std::ptr::from_ref(m) as usize);
        let last = len.checked_sub(1).and_then(|i| statics.get(i)).map_or(0, |m| std::ptr::from_ref(m) as usize);
        (first, last, len, statics.order_identity())
    }
    fn of(statics: MeshList<'_, StaticMesh>) -> Self {
        let (first, last, len, order) = Self::key(statics);
        Self { first, last, len, order, all_cells: statics.iter().all(|m| m.cells) }
    }
    fn fast_path(cache: Option<Self>, statics: MeshList<'_, StaticMesh>) -> bool {
        cache.is_some_and(|c| c.all_cells && (c.first, c.last, c.len, c.order) == Self::key(statics))
    }
    /// (Round 54, DeepSeek prep-visible job, adapted to the real cache.) Whether the
    /// verdict must be recomputed for `statics`: only a different list identity does.
    /// A mixed list previously re-walked every mesh's `cells` flag through `of` on
    /// EVERY frame (the generic branch unconditionally re-cached), a second full
    /// walk beside `statics_visible` itself; the same list's verdict cannot change
    /// without a stage reload, which invalidates the cache.
    fn stale(cache: Option<Self>, statics: MeshList<'_, StaticMesh>) -> bool {
        !cache.is_some_and(|c| (c.first, c.last, c.len, c.order) == Self::key(statics))
    }
}

/// The strips pass's list (round 25, DeepSeek reply #2 §3): the stage's added, multiplying
/// and blended strips, in draw order — (the pipeline's base, whether the mesh is one of the
/// sky's, its index in its list). The exact chain the frame built per frame before, kept
/// verbatim: the statics' non-4 blends then 4s, then the sky's, then the late meshes,
/// opaque with the stage's depth, then their own strips. The first filter is deliberately
/// `blend != 4 && matches!(blend, 1..=4)` (blend 0 is excluded by both halves, so the
/// chain is blends 1-3 then 4 — do not simplify it). Built once at stage load and cached
/// on the scene; the frame passes a subset when the sky is hidden. Returns how many of
/// the entries are statics (the first chains, before the sky's): the frame passes that
/// prefix when the sky is hidden, and the whole list otherwise.
pub fn build_strips(statics: &[StaticMesh], sky: &[StaticMesh], strips: &mut Vec<(usize, bool, usize)>) -> usize {
    strips.clear();
    strips.extend(
        statics
            .iter()
            .enumerate()
            .filter(|(_, m)| m.blend != 4 && matches!(m.blend, 1..=4) && !m.late)
            .map(|(i, _)| (0, false, i))
            .chain(statics.iter().enumerate().filter(|(_, m)| m.blend == 4 && !m.late).map(|(i, _)| (0, false, i)))
            .chain(sky.iter().enumerate().filter(|(_, m)| matches!(m.blend, 1..=4) && !m.late).map(|(i, _)| (3, true, i)))
            .chain(sky.iter().enumerate().filter(|(_, m)| m.late && matches!(m.blend, 0 | 4)).map(|(i, _)| (usize::MAX, true, i)))
            .chain(sky.iter().enumerate().filter(|(_, m)| m.late && matches!(m.blend, 1..=3)).map(|(i, _)| (3, true, i))),
    );
    // the statics part is a prefix (chains 1-2, all `false`): the first sky entry's index
    strips.iter().position(|(_, is_sky, _)| *is_sky).unwrap_or(strips.len())
}

/// Whether a static mesh's strip is off-screen under the CPU cell cull (round 26,
/// DeepSeek reply #2, MEASURE-FIRST): the same predicate the would-cull count uses, run
/// per strip inside the strips pass. The cull is gated behind `STRIP_CELL_CULL`
/// below (enabled round 27) and the `no_strip_cell_cull` A/B toggle.
fn strip_cell_culled(m: &StaticMesh, cull: &cell_cull::PreparedFrameCull) -> bool {
    cull.off(m.bounds, m.cell_span)
}

/// Ledger 144: whether the main-pass loose-mesh cell cull applies to a mesh.
/// Pure filter decision (order preservation: culling only removes draws, never
/// reorders); sky, late/first, batched and non-main blends are untouched.
fn loose_cull_applies(is_statics: bool, blend: u8, late: bool, first: bool, batched: bool) -> bool {
    is_statics && matches!(blend, 0 | 4 | 5) && !late && !first && !batched
}

/// (Round 54, ChatGPT strips-pass job.) Find a strip batch beginning at `strip_index`
/// using the batches' strictly increasing start indices (`strip_batch::build` flushes
/// disjoint runs in ascending strip order). `cursor` advances past batches the strip
/// loop has passed and consumes a batch when its start is reached — including a
/// rejected candidate, exactly as the old per-strip `binary_search_by_key` considered
/// each batch only at its start. Equivalent for strictly increasing starts; tested
/// against binary search below, including accepted-batch jumps.
fn next_strip_batch_index<T>(batches: &[T], cursor: &mut usize, strip_index: usize, start: impl Fn(&T) -> usize) -> Option<usize> {
    while let Some(batch) = batches.get(*cursor) {
        let batch_start = start(batch);
        if batch_start < strip_index {
            *cursor += 1;
        } else if batch_start == strip_index {
            let found = *cursor;
            *cursor += 1;
            return Some(found);
        } else {
            return None;
        }
    }
    None
}

// `stage_blends` keeps the six legacy entries first (three static, then three sky).
// The opt-in static-strip variants are appended in blend order 1, 2, 3, 4.
const FAST_STATIC_STRIP_PIPELINE_BASE: usize = 6;

#[inline]
fn fast_static_strip_pipeline_index(blend: u8) -> Option<usize> {
    match blend {
        1..=4 => Some(FAST_STATIC_STRIP_PIPELINE_BASE + usize::from(blend) - 1),
        _ => None,
    }
}

// Ledger 123: slim static strips at 10..14, slim+fast at 14..18.
fn slim_static_strip_pipeline_index(blend: u8, fast: bool) -> Option<usize> {
    match blend {
        1..=4 => Some(if fast { 14 } else { 10 } + usize::from(blend) - 1),
        _ => None,
    }
}

#[cfg(test)]
mod fast_static_strip_pipeline_tests {
    use super::{fast_static_strip_pipeline_index, slim_static_strip_pipeline_index};

    #[test]
    fn fast_pipeline_slots_cover_only_static_strip_blends() {
        assert_eq!(fast_static_strip_pipeline_index(1), Some(6));
        assert_eq!(fast_static_strip_pipeline_index(2), Some(7));
        assert_eq!(fast_static_strip_pipeline_index(3), Some(8));
        assert_eq!(fast_static_strip_pipeline_index(4), Some(9));
        assert_eq!(fast_static_strip_pipeline_index(0), None);
        assert_eq!(fast_static_strip_pipeline_index(5), None);
        assert_eq!(slim_static_strip_pipeline_index(1, false), Some(10));
        assert_eq!(slim_static_strip_pipeline_index(4, true), Some(17));
        assert_eq!(slim_static_strip_pipeline_index(0, false), None);
    }
}

/// (Round 54.) A non-cell mesh that is `visible` after the normal prep-visible
/// computation has already passed the ordinary bounds cull (`cells || !off_screen`
/// with `cells == false`), and its strip cell-cull cannot then return true: a
/// non-cell mesh's `cell_span` is `None` (the same bounds test, same place/view_proj/
/// guard) or `UNBOUNDED` (never culled), never a finite span — `summarize_static_vertices`
/// only builds a finite span from cell vertices, which would set `cells`. The proof
/// fails when `visible` was all-filled (`no_cull` or the all-cells cache fast path),
/// so the caller passes that as `plain_bounds_were_tested`.
#[inline]
fn plain_strip_cell_cull_is_redundant(plain_bounds_were_tested: bool, cells: bool) -> bool {
    plain_bounds_were_tested && !cells
}

/// (Ledger 100, DeepSeek strips-fallback job.) Look up a rejected strip
/// batch's cached `strip_cell_culled` result for the per-strip fallback.
/// `range` is the strip-index span the batch scan actually evaluated
/// (a prefix of the batch: the scan breaks at the first invisible or,
/// when the cull applies, culled member), and `cache[k]` is the result
/// for `range.0 + k` — `None` for a member whose cull was redundant and
/// never evaluated. `matches_view` guarantees `strips[range.0 + k]` is
/// exactly that member, and the predicate is pure against the
/// frame-constant prepared cull, so a hit is the value the fallback
/// would recompute. Any miss returns `None` and the caller recomputes.
#[inline]
fn strip_cull_cache_lookup(range: Option<(usize, usize)>, cache: &[Option<bool>], strip_index: usize) -> Option<bool> {
    let (start, end) = range?;
    if strip_index < start || strip_index >= end {
        return None;
    }
    cache.get(strip_index - start).copied().flatten()
}

#[cfg(test)]
mod strip_cull_cache_tests {
    use super::strip_cull_cache_lookup;

    #[test]
    fn lookup_hits_only_the_scanned_prefix() {
        // Batch at strip 10; scan evaluated members 10 (kept), 11
        // (redundant, never evaluated), 12 (culled, scan broke here).
        let cache = [Some(false), None, Some(true)];
        let range = Some((10, 13));
        assert_eq!(strip_cull_cache_lookup(range, &cache, 10), Some(false));
        assert_eq!(strip_cull_cache_lookup(range, &cache, 11), None, "redundant member: caller recomputes/skips as before");
        assert_eq!(strip_cull_cache_lookup(range, &cache, 12), Some(true));
        assert_eq!(strip_cull_cache_lookup(range, &cache, 13), None, "past the scanned prefix");
        assert_eq!(strip_cull_cache_lookup(range, &cache, 9), None, "before the batch");
        assert_eq!(strip_cull_cache_lookup(None, &cache, 10), None, "no rejected batch cached");
        assert_eq!(strip_cull_cache_lookup(Some((10, 99)), &cache, 50), None, "range longer than cache still misses safely");
    }
}

/// (Round 27: enabled — the round-26 probe showed 73–89% of static strips would be culled
/// on every stage, far above the 5–10% threshold, so the cull is on and the probe line
/// counts what it drops.)
const STRIP_CELL_CULL: bool = true;

/// The `n` largest sky meshes by triangle count, as `(triangles, indices)`, largest first.
/// (Round 27, DeepSeek reply #3: the next log shows whether stage 3's 18,577 triangles are
/// one huge mesh or spread across many small ones. The caller is non-wasm only, so the
/// helper is too — otherwise the wasm build warns it is never used.)
#[cfg(not(target_arch = "wasm32"))]
fn top_n_by_triangles(mut sizes: Vec<(usize, usize)>, n: usize) -> Vec<(usize, usize)> {
    sizes.sort_by_key(|a| std::cmp::Reverse(a.0));
    sizes.truncate(n);
    sizes
}

/// Whether the points lie level ([`StaticMesh::flat`]). (Reference for the fused summary's differential test.)
#[cfg(test)]
fn level(vertices: &[StaticVertex]) -> bool {
    let [lo, hi] = bounds(vertices);
    hi.y - lo.y <= 0.01 * (hi.x - lo.x).max(hi.z - lo.z)
}

/// Static-mesh metadata that is computed together during stage loading.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StaticVertexSummary {
    flat: bool,
    bounds: [Vec3; 2],
    cells: bool,
    cell_span: Option<cell_cull::CellSpan>,
}

/// Compute the four per-vertex summaries in one pass rather than rescanning the same
/// converted stage vertices for level, bounds, cell presence, and cell span.
fn summarize_static_vertices(vertices: &[StaticVertex]) -> StaticVertexSummary {
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let (mut cell_lo, mut cell_hi) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    let (mut has_cells, mut has_cell_vertices, mut plain, mut valid_cell_span) = (false, false, false, true);

    for vertex in vertices {
        let pos = Vec3::from(vertex.pos);
        lo = lo.min(pos);
        hi = hi.max(pos);

        let c = vertex.cell;
        has_cells |= c[3] > 0.5;
        if !(c[0].is_finite() && c[1].is_finite() && c[3].is_finite()) {
            valid_cell_span = false;
        } else if c[3] > 0.5 {
            has_cell_vertices = true;
            cell_lo = [cell_lo[0].min(c[0]), cell_lo[1].min(c[1])];
            cell_hi = [cell_hi[0].max(c[0]), cell_hi[1].max(c[1])];
        } else {
            plain = true;
        }
    }

    let cell_span = if !valid_cell_span {
        Some(cell_cull::CellSpan::UNBOUNDED)
    } else if has_cell_vertices {
        Some(cell_cull::CellSpan { lo: cell_lo, hi: cell_hi, plain })
    } else {
        None
    };
    StaticVertexSummary { flat: hi.y - lo.y <= 0.01 * (hi.x - lo.x).max(hi.z - lo.z), bounds: [lo, hi], cells: has_cells, cell_span }
}

impl StaticMesh {
    /// The mesh as one added to (1) or multiplying (2) what is behind it.
    pub fn blended(self, blend: u8) -> Self {
        Self { blend, ..self }
    }

    /// The mesh drawn after the stage's strips (`late`).
    pub fn late(self) -> Self {
        Self { late: true, ..self }
    }

    /// The mesh drawn before the stage, or not (`first`).
    pub fn first(self, first: bool) -> Self {
        Self { first, ..self }
    }

    /// Another texture on the mesh (a stage's flame: its next picture).
    pub fn set_texture(&mut self, texture: Arc<Texture>) {
        self.texture = texture;
    }

    /// Its points' lowest and highest corners — the same bounds [`Renderer::static_mesh`] computed
    /// from its vertices (what the batching inputs and the cull read).
    pub fn bounds(&self) -> [Vec3; 2] {
        self.bounds
    }

    /// Drawn by a batch instead of the per-mesh loop (set at stage load, when batching is on).
    pub fn set_batched(&mut self, batched: bool) {
        self.batched = batched;
    }
}

/// Tekken Tag's fighters with swaying nodes skin on up to 160 (Law's sleeves: nodes 134-147; Lei's coat: 159), and
/// the last one is the model's light 2. Ledger 164: the shader holds them in one read-only
/// storage buffer (`bones`, group 2 binding 0) instead of uniform arrays — ledger 141's
/// 81+80 uniform split did not fix the Adreno 619's exploding skinned geometry (upstream
/// issue #418, still present on ledger 143 with Tekken 3 joints <19, so the hi half was
/// never indexed), leaving dynamic uniform-array indexing in the vertex shader as the
/// suspect form on its 2022 Vulkan driver. Wasm/WebGL2 has no vertex storage buffers, so
/// there the same buffer is a uniform array (10,304 bytes, inside WebGL2's 16 KB block
/// limit) and the shader declaration is rewritten to match (`Renderer::new`).
pub const MAX_BONES: usize = 161;

/// The scratch pool's buffers are rewritten in place via `queue.write_buffer` when a slot is
/// reused (round 19): without COPY_DST wgpu validation fails — "Usage flags
/// BufferUsages(VERTEX) of Buffer with '' label do not contain required usage flags
/// BufferUsages(COPY_DST)" — and the default uncaptured-error handler panics on it, which is
/// the device's Bowl / Force / Tag Brawl / arcade-loading error (back to the main menu, or a
/// force close when the panic lands outside the guarded step/draw).
const SCRATCH_USAGE: wgpu::BufferUsages = wgpu::BufferUsages::VERTEX.union(wgpu::BufferUsages::COPY_DST);

/// The final pass: the scene's target stretched over the window (a full-screen triangle).
/// Ledger 157: explicit LOD 0 everywhere (scene/glow targets are mip_level_count 1,
/// so identical output) — no implicit-LOD derivatives in the post passes either,
/// closing the ledger147 BLIT/glow caveat always-on, not just under the toggle.
const BLIT_WGSL: &str = "
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let uv = vec2(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}
@fragment fn fs(i: Out) -> @location(0) vec4<f32> { return textureSampleLevel(tex, samp, i.uv, 0.0); }
// the glow (OpenKumite's): the added light past a quarter (not a floor's faint gloss) blurred along x, then y (9 taps
// 1.5 texels apart, gaussian), then added to the scene
fn blur(uv: vec2<f32>, dir: vec2<f32>, cut: f32) -> vec4<f32> {
    let px = 1.5 * dir / vec2<f32>(textureDimensions(tex));
    let w = array(0.227, 0.194, 0.121, 0.054, 0.016);
    var c = max(textureSampleLevel(tex, samp, uv, 0.0) - cut, vec4(0.0)) * w[0];
    for (var k = 1; k < 5; k++) {
        c += (max(textureSampleLevel(tex, samp, uv + px * f32(k), 0.0) - cut, vec4(0.0)) + max(textureSampleLevel(tex, samp, uv - px * f32(k), 0.0) - cut, vec4(0.0))) * w[k];
    }
    return c;
}
@fragment fn fs_blur_x(i: Out) -> @location(0) vec4<f32> { return blur(i.uv, vec2(1.0, 0.0), 0.25); }
@fragment fn fs_blur_y(i: Out) -> @location(0) vec4<f32> { return blur(i.uv, vec2(0.0, 1.0), 0.0); }
@fragment fn fs_glow(i: Out) -> @location(0) vec4<f32> { return vec4(textureSampleLevel(tex, samp, i.uv, 0.0).rgb * 0.8, 0.0); }
";
/// The glow's picture (its half-resolution targets).
const GLOW: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Tekken Tag's shadow picture: its texels a side, and its half size across the light (metres: 0x342128's scale
/// 1 / gp-0x67A4, 5800 mm a side).
const SHADOW_MAP: u32 = 1024;
/// ... with soft shadows ([`RenderSettings::soft_shadows`]).
const SHADOW_MAP_SOFT: u32 = 2048;
const SHADOW_HALF: f32 = 2.9;

/// Tekken Tag's shadow picture side: eighth on an integrated GPU (ledger 85, Manus round 77: quarter;
/// ledger 88: eighth — the picture pass draws only the fighters' silhouettes, at most four, into this
/// fixed-size target, and it still cost 1.4-9.0 ms on the Mali-G57, so its fill is worth quartering
/// again); full on a discrete GPU. Soft shadows keep their 2048. The picture is sampled by
/// world-space UV, so fewer texels soften the shadow without changing its coverage.
fn shadow_side(device_type: wgpu::DeviceType, soft: bool) -> u32 {
    if soft {
        SHADOW_MAP_SOFT
    } else if device_type == wgpu::DeviceType::IntegratedGpu {
        SHADOW_MAP / 8
    } else {
        SHADOW_MAP
    }
}

/// Shadows with zero alpha have no visible contribution. Exclude them from both the shadow-picture
/// route and the legacy opaque-shadow route; otherwise an alpha-zero map shadow would fall through
/// to the legacy pass, whose fragment shader is intentionally opaque.
fn visible_shadow(shadow: Option<Shadow>) -> Option<Shadow> {
    shadow.filter(|s| s.toward.y > 0.01 && s.alpha.is_none_or(|alpha| alpha > 0.0))
}

/// The group-0 globals layout's entries (ledgers 148/159): `g` (binding 0,
/// vertex+fragment) and `stage_arrays` (binding 1, VERTEX only — grass and
/// floor_shades are read only on vertex paths), built once and shared as
/// `bones_bind_group_layout_entries` is, so the reflection test can assert
/// the layout visibility matches the stages that actually reach each
/// binding instead of a device finding out. Binding 1 keeps its
/// min_binding_size; binding 0 keeps None (layout unchanged from ledger 148).
fn globals_bind_group_layout_entries() -> [wgpu::BindGroupLayoutEntry; 2] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<StageArrays>() as u64) },
            count: None,
        },
    ]
}

/// The group-2 bones layout's entry (ledger 164): the shader's `bones` storage
/// buffer (group 2 binding 0, `shader.wgsl`), built once and shared as
/// `spin_bind_group_layout_entries` is, so the WGSL test can assert the layout matches the
/// shader's binding table instead of a device finding out. On wasm it is a uniform
/// buffer instead (WebGL2 has no vertex storage buffers; the shader declaration is
/// rewritten to `var<uniform>` there).
fn bones_bind_group_layout_entries() -> [wgpu::BindGroupLayoutEntry; 1] {
    [wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: if cfg!(target_arch = "wasm32") { wgpu::BufferBindingType::Uniform } else { wgpu::BufferBindingType::Storage { read_only: true } },
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new((MAX_BONES * 64) as u64),
        },
        count: None,
    }]
}

/// The group-2 spin layout's entries (round 11): the shader's `spin` uniform (group 2 binding 1,
/// `shader.wgsl`) is one entry here, built once and shared — `Renderer::new` builds the layout from
/// it, and the WGSL test asserts it matches the shader's binding table, so a layout edit without a
/// shader edit (or the reverse) fails the test instead of a device. (The skinned meshes' bones
/// are bindings 0 and 2 of the same group in their own layout — the two never share a pipeline,
/// so the bindings do not collide.)
fn spin_bind_group_layout_entries() -> [wgpu::BindGroupLayoutEntry; 1] {
    [wgpu::BindGroupLayoutEntry {
        binding: 1,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }]
}
/// Mipmapped textures' levels: the texels and three halvings (more would blend an atlas's parts together).
const MIPS: u32 = 4;

/// Ledger 146: levels generated for a texture under the mipmaps setting or
/// the texture_mips toggle (1 = no chain). Capped by MIPS and by size.
fn mip_levels_for(width: u32, height: u32, generate: bool) -> u32 {
    if generate {
        MIPS.min(32 - width.max(height).leading_zeros())
    } else {
        1
    }
}

/// Ledger 146 fix: `texture_filtered`'s full chain (down to 1x1, as the
/// extra levels always had), but only when generating — the mipmaps
/// setting or the texture_mips toggle. Off means level 0 alone, so the
/// A/B control generates no mips on any upload path.
fn filtered_mip_levels(width: u32, height: u32, generate: bool) -> u32 {
    if generate {
        32 - width.max(height).leading_zeros()
    } else {
        1
    }
}

/// Ledger 146 counters: extra texel bytes of levels 1..levels (each
/// halved, at least 1), shared by both upload paths.
fn mip_extra_bytes(width: u32, height: u32, levels: u32) -> u64 {
    let (mut w, mut h, mut extra) = (width, height, 0u64);
    for _ in 1..levels {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        extra += u64::from(w) * u64::from(h) * 4;
    }
    extra
}

#[cfg(test)]
mod mip_levels_tests {
    use super::{filtered_mip_levels, mip_extra_bytes, mip_levels_for};
    #[test]
    fn chain_only_when_generating() {
        assert_eq!(mip_levels_for(256, 256, false), 1);
        assert_eq!(mip_levels_for(256, 256, true), 4);
        assert_eq!(mip_levels_for(2, 2, true), 2);
        assert_eq!(mip_levels_for(1, 1, true), 1);
        assert_eq!(mip_levels_for(1024, 8, true), 4);
        // texture_filtered: full chain when generating, none when off
        assert_eq!(filtered_mip_levels(256, 256, false), 1);
        assert_eq!(filtered_mip_levels(256, 256, true), 9);
        assert_eq!(filtered_mip_levels(1024, 8, true), 11);
        assert_eq!(filtered_mip_levels(1, 1, true), 1);
        assert_eq!(mip_extra_bytes(256, 256, 1), 0);
        assert_eq!(mip_extra_bytes(256, 256, 4), (128 * 128 + 64 * 64 + 32 * 32) * 4);
        assert_eq!(mip_extra_bytes(3, 5, 3), 12); // 1x2 + 1x1 texels
    }
}

pub struct Renderer {
    /// What the window surfaces are made with (Android makes its window again after the background).
    instance: wgpu::Instance,
    /// Window surface, or `None` when rendering offscreen (tests, screenshots).
    surface: Option<wgpu::Surface<'static>>,
    /// Offscreen colour target, always kept at the window size (headless mode renders into it;
    /// a windowed renderer keeps it too, so an offscreen render — the batch A/B — can be read
    /// back with [`Renderer::capture`]).
    offscreen: Option<wgpu::Texture>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// What the scene is drawn as: the surface's format, or its sRGB view when it has no sRGB format.
    frame_format: wgpu::TextureFormat,
    depth: wgpu::TextureView,
    globals: wgpu::Buffer,
    /// Ledger 148: StageArrays uniform (group 0 binding 1).
    stage_arrays: wgpu::Buffer,
    globals_group: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    bones_layout: wgpu::BindGroupLayout,
    /// A sky mesh's rigid transform for this frame ([`StaticMesh::spin`], group 2 binding 1): its layout,
    /// and the shared identity bind group bound for a mesh that never moves (its buffer lives in the group).
    spin_layout: wgpu::BindGroupLayout,
    spin_identity_group: wgpu::BindGroup,
    sampler: wgpu::Sampler,
    /// Linear, mipmapped, tiling both ways: textures that ask for it (the extra levels').
    sampler_filtered: wgpu::Sampler,
    /// Linear, the atlas's addressing: the smooth textures setting.
    sampler_smooth: wgpu::Sampler,
    /// Sharp texels tiling both ways, and the same filtered.
    sampler_tiled: [wgpu::Sampler; 2],
    /// Trilinear, 16x anisotropic: the atlas's addressing, and tiling both ways.
    sampler_aniso: [wgpu::Sampler; 2],
    /// Linear, and trilinear 16x anisotropic, both clamped both ways: Tekken Tag's pictures the GS clamps.
    sampler_clamped: [wgpu::Sampler; 2],
    /// Ledger 146 texture_mips: trilinear, anisotropy 1, LOD clamped to the
    /// generated chain; addressing (repeat/clamp, repeat/repeat, clamp/clamp)
    /// matching the aniso/clamped filtered groups it replaces.
    sampler_mip: [wgpu::Sampler; 3],
    /// The scene's upscale (nearest: a lower resolution shows its pixels) and downscale (linear) to the window.
    blit_nearest: wgpu::Sampler,
    blit_linear: wgpu::Sampler,
    blit_pipeline: wgpu::RenderPipeline,
    /// The glow ([`RenderSettings::glow`]): its post pipelines (ledger 149:
    /// made when first wanted, never eagerly), the 3D pass's pipelines for
    /// its picture (made when first wanted), its targets.
    glow_pipelines: Option<GlowPipelines>,
    /// Makes [`Renderer::glow_pipelines`] on the first glow frame.
    make_glow_pipelines: Box<dyn Fn() -> GlowPipelines>,
    glow_pipes: Option<Pipes>,
    glow: Option<Glow>,
    /// Ledger 160: set once `set_settings` has run — the first call applies
    /// saved settings at startup and must not prewarm glow (strict skip);
    /// a later glow false->true menu toggle prewarms off the gameplay frame.
    settings_applied: bool,
    settings: RenderSettings,
    /// Diagnostics for a device bisect run (round 12): passes to skip ([`diag::PassToggles`]) and
    /// per-phase timings ([`diag::FrameProfiler`]). Default: nothing skipped, no profiler — the
    /// frame loop is unchanged.
    toggles: diag::PassToggles,
    /// Cached compatible static-strip runs built once from stage source geometry.
    strip_batches: std::cell::RefCell<Vec<strip_batch::StripBatch>>,
    /// Ledger 116 opt-in mega strip segments; built at stage load only
    /// when `strip_mega_batches` is on, empty (legacy) otherwise.
    mega_strip_batches: std::cell::RefCell<Vec<strip_batch::MegaStripBatch>>,
    /// Ledger 139 opt-in evidence accumulator (load-time only).
    evidence: std::cell::RefCell<diag::EvidenceProbe>,
    /// Ledger 143 ScreenEvidence sample counter.
    screen_evidence_frames: u64,
    /// Recreate the pre-round-34 stage/strip pass boundary for the GPU picture A/B only.
    #[cfg(test)]
    separate_stage_strips_for_test: bool,
    profiler: Option<diag::FrameProfiler>,
    /// GPU pass timestamps are allocated only when the created device supports them;
    /// per-frame work is gated by `profiler` and this optional ring.
    gpu_timestamps: Option<gpu_timing::GpuTimestamps>,
    /// The heartbeat watchdog (round 21): a side thread that names the phase the main thread
    /// is stuck in, so a ~10 s stall shows up in logcat even if Android kills the app. Started
    /// in [`Renderer::init`]; lives as long as the renderer. Wasm: a no-op stub.
    /// Never read — the field's job is ownership: dropping it stops the thread, so its
    /// presence is the use (the same keep-alive pattern as the staged `preload` module).
    #[allow(dead_code)]
    watchdog: watchdog::Watchdog,
    /// This frame's draw calls by pass ([`diag::CallBreakdown`], round 21): what the frame's
    /// call count is made of. Logged with the profiler report; the overlay's `draw_calls`
    /// is unchanged (the glow passes never counted in it — see the breakdown's `glow`).
    last_calls: diag::CallBreakdown,
    /// How many of this frame's statics the CPU cell cull WOULD have culled (round 25,
    /// measure-first only): (culled, total). Logged with the profiler report; the cull
    /// itself is not enabled for per-mesh statics, so the frame still draws them all —
    /// but the batch cull IS enabled in the main pass (round 27), so `last_would_cull_batches`
    /// counts what it drops.
    last_would_cull: (u32, u32),
    submit_split: SubmitSplit,
    /// Ledger 150 frame-gap median rings + previous frame end (present_probe only).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    gap_probe: diag::FrameGapProbe,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    last_frame_end: Option<std::time::Instant>,
    /// Ledger 152 OKM1 emit state (okm1_probe + profiler only):
    /// frame counter, pending records awaiting GPU merge keyed by
    /// gpu_timing frame id. Bounded pending (8). Epoch + app sim
    /// interval are shared via diag (ledger 153).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_frame: u64,
    /// Ledger 163: pending keyed by (session gen, gpu serial).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_pending: Vec<(u64, u64, diag::Okm1Record)>,
    /// Ledger 163: latched session gen + armed state; a change at
    /// frame start resets prev_t1/pending (stale counted).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_gen: u64,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_armed: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_counters: diag::Okm1Counters,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_counters_logged: diag::Okm1Counters,
    /// Ledger 152 P0: previous frame's t1; the OKM1 envelope is the
    /// full frame period [prev_t1, t1), not the render call alone
    /// (GPU main anchored at pres_s otherwise starts before t0 and
    /// the parser residual goes invalid-negative).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    okm1_prev_t1: Option<i64>,
    /// Ledger 155 globals sentinel: pending readback + one-shot latch.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    globals_sentinel_pending: Option<GlobalsSentinelPending>,
    globals_sentinel_done: bool,
    prep_visible_split: PrepVisibleSplit,
    strip_cull_split: StripCullSplit,
    shadow_scissor_split: ShadowScissorSplit,
    /// How many of this frame's main-pass batches (blend 0 or 4) the cell cull dropped:
    /// (culled, total). Logged with the profiler report (round 27).
    last_would_cull_batches: (u32, u32),
    /// Floor-shadow batches kept / total (blend 0 or 4) this frame (round 33):
    /// the cell cull's delta, logged with the profiler report.
    last_floor_shadow_batches: (u32, u32),
    scene: Option<SceneTarget>,
    /// The 3D pass's pipelines: drawing in the frame's linear colour, and (Tekken Tag's) in its sRGB bytes, so that
    /// blending and modulation happen on them as on the PS2's GS ([`Camera::gamma`]).
    pipes: [Pipes; 2],
    /// Makes [`Renderer::pipes`] for a format and a sample count.
    make_pipes: Box<dyn Fn(wgpu::TextureFormat, u32, bool) -> Pipes>,
    /// Ledger 158: the adreno_deriv_safe value the live pipes/glow_pipes
    /// were built with. Frame start asserts it equals the toggle snapshot;
    /// set_toggles builds replacements first and swaps only on success, so
    /// a failed build reverts to the old pipes and the old flag together.
    pipes_deriv_safe: bool,
    /// The sample counts the scene can be drawn with (1, and 2 or 4 where the GPU has them).
    msaa_ok: Vec<u32>,
    /// Smooth motion ([`Renderer::set_motion`]): the game's step and the share of the next gone; the camera's step,
    /// the step before's camera and its own.
    motion: (u64, f32),
    motion_camera: Option<(u64, Camera, Camera)>,
    /// Tekken Tag's shadows (0x340E28): each fighter's silhouette along the light into a channel of a picture of the
    /// floor's plane around the camera's target, then the floor drawn again darkened where the picture covers it.
    shadow_map: wgpu::Texture,
    /// Ledger 140: depth for the shadow picture's highest-height-wins, replacing the
    /// 0.7.4 BlendOperation::Max pipelines (Adreno startup-crash suspect, upstream #474).
    shadow_depth: wgpu::Texture,
    shadow_map_group: wgpu::BindGroup,
    shadow_map_pipelines: Vec<wgpu::RenderPipeline>,
    shadow_map_pipelines_slim: Vec<wgpu::RenderPipeline>,
    /// Key of the contents currently submitted to `shadow_map`; `None` means the texture must be cleared/redrawn.
    shadow_picture_key: Option<ShadowPictureKey>,
    /// Opt-in CPU-only accounting; it owns no texture, buffer, or pipeline.
    shadow_picture_probe: ShadowPictureProbe,
    /// Opt-in alternate-frame shadow-picture parity (ledger 102).
    alternate_shadows: AlternateShadows,
    /// Opt-in render-scale logging (ledger 101); owns no GPU resources.
    render_scale_probe: diag::RenderScaleProbe,
    /// This frame's blob shadows ([`Renderer::set_blob_shadows`]).
    blobs: Vec<StaticVertex>,
    /// Scratch for [`Renderer::sort_mesh`] (round 26, [`sort_order::SortScratch`]: reused
    /// across frames, grown as needed): a sky mesh's clip positions, its far-to-near
    /// triangle order, and the radix sort's temporary pairs.
    sort_scratch: crate::sort_order::SortScratch,
    sort_indices: Vec<u32>,
    /// This frame's sky index-range writes, gathered for one upload (round 28, Claude
    /// reply #11): `sort_mesh` queues changed ranges here instead of a `write_buffer` each,
    /// and `record_sky_uploads` sends them as one write into `sky_staging` plus GPU copies.
    sky_uploads: sky_upload::SkyUploads<wgpu::Buffer>,
    /// The persistent staging buffer the gathered sky ranges are written into (grown as
    /// needed, never shrunk). `None` until the first consolidated frame.
    sky_staging: Option<wgpu::Buffer>,
    /// The last frame recorded sky copies into an encoder that was never submitted (an
    /// early return after encoder creation): the next frame's sort must not trust the
    /// meshes' shadows (see `render_with_target`).
    sky_unsubmitted: bool,
    /// This frame's animation writes (spin matrices, Track vertex lists), gathered for
    /// one upload (round 29, Claude reply #12): `spin_mesh`/`move_mesh` queue here
    /// instead of a `write_buffer` each, and `record_anim_uploads` sends them as one
    /// write into `anim_staging` plus GPU copies in the frame's encoder. Behind a
    /// mutex because those methods take `&self`; a lost frame's copies are replayed
    /// by the next encoder (see `sky_upload::AnimQueue`).
    anim: std::sync::Mutex<sky_upload::AnimQueue<wgpu::Buffer>>,
    /// The persistent staging buffer for the gathered animation writes.
    anim_staging: Option<wgpu::Buffer>,
    /// Round 31: this frame's bone writes, gathered like `anim` but in their
    /// own queue and staging buffer, so a bone copy can never be reordered
    /// against an animation copy to the same buffer (they never share a
    /// destination: bones buffers are per-model uniforms). Recorded by
    /// `record_bone_uploads` in the frame's encoder before any pass, beside
    /// `record_anim_uploads`; a lost frame's copies replay in the next
    /// encoder, exactly as the animation queue's do.
    bone_anim: std::sync::Mutex<sky_upload::AnimQueue<wgpu::Buffer>>,
    /// The persistent staging buffer for the gathered bone writes.
    bone_staging: Option<wgpu::Buffer>,
    /// Animation queue-traffic counters (counted only while profiling).
    counts: WriteCounts,
    /// Ledger 113 pipeline-create counters (shared with `make_pipes`).
    pipeline_counts: Arc<PipelineProbeCounts>,
    /// Ledger 114 shader-module-create counters (constructor sites).
    shader_module_counts: Arc<ShaderModuleProbeCounts>,
    /// The write-cost probe (round 28): made on first use, only with the `write_probe`
    /// toggle and profiling on. Native only — wasm keeps the per-mesh writes.
    #[cfg(not(target_arch = "wasm32"))]
    probe: Option<write_probe::WriteProbe>,
    /// When the sort-skip hit rate was last logged (round 24; native only — wasm has no
    /// wall clock here, so the meter still accumulates there but nothing logs it).
    #[cfg(not(target_arch = "wasm32"))]
    sort_skip_log: Option<std::time::Instant>,
    /// Scratch for the statics the camera can see this frame (reused across frames, grown as
    /// needed): one entry per static, in the statics list's order — `cells || !off_screen(...)`,
    /// the predicate the main, strips, floor-shadow and glow passes all share, computed once in
    /// `render_with` instead of once per pass (round 13: 3-4 evaluations per static per frame
    /// before). Indexed by the statics list's position, never by a sky mesh's.
    visible: Vec<bool>,
    /// Retained overflow for early/front classification past 64 models (round 58, ChatGPT).
    early_scratch: Vec<bool>,
    /// Round 53: the all-cells verdict for the current statics list (see `StaticsVisibleCache`).
    visible_cache: std::cell::Cell<Option<StaticsVisibleCache>>,
    /// The frame's transient vertices (lines, blob shadows, particles, backdrop, the negative triangle):
    /// one buffer per list, reused across frames and grown as needed, instead of a fresh buffer each
    /// frame. The slots are handed out in order within a frame (the second half, reset at the top of
    /// `render_with`), so no two live lists share one; `queue.write_buffer` on the same queue runs
    /// before the pass that reads it.
    scratch: std::sync::Mutex<(Vec<(wgpu::Buffer, u64)>, usize)>,
    /// 2D pictures behind everything in the next frames, drawn first in this order (an arcade stage's sky): triangles
    /// in the original's 4:3 picture's own space (x and y -1..1 across it, y up; a wider window shows more of x),
    /// each with its texture.
    pub backdrop: Vec<(Arc<Texture>, Vec<StaticVertex>)>,
    /// A colour the picture is taken from, over the scene (Tekken Tag's ending op 24: ALPHA (Cs - Cd) x Ad).
    pub negative: Option<[f32; 3]>,
    /// A white texel for the untextured particles.
    white: Option<Arc<Texture>>,
    /// The frame before: the 4:3 middle of what the 3D was drawn in, for a mesh that shows it (blend 5: Tekken 2's
    /// Devil stage's window, which shows the other frame buffer), and its bind group.
    previous: Option<(wgpu::Texture, wgpu::BindGroup, wgpu::BindGroup)>,
    adapter_name: String,
    /// The GPU's kind (discrete, integrated, software; a browser does not tell).
    device_type: wgpu::DeviceType,
    /// Copy the next presented window frame back to memory (see [`Renderer::request_capture`]).
    capture_next: bool,
    captured: Option<Result<Image>>,
    pub clear: wgpu::Color,
}

/// Remembers which group-2 bind group is bound, so static meshes (all sharing the identity
/// group) bind it once instead of once per draw — about 5600 redundant binds a frame at stage 0.
/// Pointer compare only: nothing is dereferenced, so no lifetime ties it to the pass. Reset after
/// every `set_pipeline`, because a pipeline switch can drop the binding. (Round 11: only worth
/// it where one pipeline draws many meshes — the first-sky loop and the order loop. The strips
/// and glow loops switch pipeline per mesh, so there is nothing to dedup there.)
/// A visibility hint is meaningful only in static-mesh index space (round 54).
/// `None` means this is a sky mesh or the index is unavailable; only `Some(false)`
/// may reject a static early — `Some(true)` is never proof bounds were tested.
#[inline]
fn stage_visibility_hint(visible: &[bool], is_statics: bool, index: usize) -> Option<bool> {
    if is_statics {
        visible.get(index).copied()
    } else {
        None
    }
}

/// Round 54 (DeepSeek submit-split, adapted: std Instant, real CurrentSurfaceTexture
/// arms): CPU timings for acquire / finish+submit / bookkeeping / present, so the next
/// device log names which bound dominates the submit phase. Zero cost when profiler off.
#[derive(Default, Debug)]
struct SubmitSplit {
    acquire_us: u64,
    acquire_calls: u64,
    acquire_occluded: u64,
    acquire_other: u64,
    submit_us: u64,
    submit_calls: u64,
    bookkeeping_us: u64,
    bookkeeping_calls: u64,
    present_us: u64,
    present_calls: u64,
    since: Option<std::time::Instant>,
}
impl SubmitSplit {
    fn record_acquire(&mut self, us: u64, occluded: bool, other: bool) {
        self.acquire_us += us;
        self.acquire_calls += 1;
        self.acquire_occluded += u64::from(occluded);
        self.acquire_other += u64::from(other);
    }
    fn total_calls(&self) -> u64 {
        self.acquire_calls + self.submit_calls + self.bookkeeping_calls + self.present_calls
    }
    fn check_flush(&mut self, now: std::time::Instant) -> Option<String> {
        let Some(prev) = self.since else {
            if self.total_calls() > 0 {
                self.since = Some(now);
            }
            return None;
        };
        let elapsed = now.duration_since(prev);
        if elapsed.as_secs() < 1 {
            return None;
        }
        let secs = elapsed.as_secs_f64().max(1.0);
        let per = |us: u64, n: u64| if n == 0 { 0.0 } else { us as f64 / 1000.0 / n as f64 };
        let line = (self.total_calls() > 0).then(|| format!(
            "submit-split: acquire {:.2} ms x{:.1}/s ({} occluded, {} other), submit {:.2} ms x{:.1}/s, bookkeeping {:.2} ms x{:.1}/s, present {:.2} ms x{:.1}/s; totals acquire {:.1} submit {:.1} present {:.1} ms/s",
            per(self.acquire_us, self.acquire_calls), self.acquire_calls as f64 / secs,
            self.acquire_occluded, self.acquire_other,
            per(self.submit_us, self.submit_calls), self.submit_calls as f64 / secs,
            per(self.bookkeeping_us, self.bookkeeping_calls), self.bookkeeping_calls as f64 / secs,
            per(self.present_us, self.present_calls), self.present_calls as f64 / secs,
            self.acquire_us as f64 / 1000.0 / secs,
            self.submit_us as f64 / 1000.0 / secs,
            self.present_us as f64 / 1000.0 / secs));
        *self = SubmitSplit { since: Some(now), ..Default::default() };
        line
    }
}
/// Round 54 (DeepSeek prep-visible job, adapted: std Instant — `web_time` is not a
/// dependency — and the real `StaticsVisibleCache` paths): which prep-visible fill
/// fired and what it cost, so the next device log names whether the phase time is
/// the all-cells fast fill, the mixed generic walk, the `no_cull` fill, or empty.
/// Zero cost when the profiler is off.
#[derive(Default, Debug)]
struct PrepVisibleSplit {
    fast_us: u64,
    fast_calls: u64,
    mixed_us: u64,
    mixed_calls: u64,
    no_cull_us: u64,
    no_cull_calls: u64,
    empty_us: u64,
    empty_calls: u64,
    since: Option<std::time::Instant>,
}
impl PrepVisibleSplit {
    fn record(&mut self, path: PrepVisiblePath, us: u64) {
        let (total, calls) = match path {
            PrepVisiblePath::Fast => (&mut self.fast_us, &mut self.fast_calls),
            PrepVisiblePath::Mixed => (&mut self.mixed_us, &mut self.mixed_calls),
            PrepVisiblePath::NoCull => (&mut self.no_cull_us, &mut self.no_cull_calls),
            PrepVisiblePath::Empty => (&mut self.empty_us, &mut self.empty_calls),
        };
        *total += us;
        *calls += 1;
    }
    fn total_calls(&self) -> u64 {
        self.fast_calls + self.mixed_calls + self.no_cull_calls + self.empty_calls
    }
    fn check_flush(&mut self, now: std::time::Instant) -> Option<String> {
        let Some(prev) = self.since else {
            if self.total_calls() > 0 {
                self.since = Some(now);
            }
            return None;
        };
        let elapsed = now.duration_since(prev);
        if elapsed.as_secs() < 1 {
            return None;
        }
        let secs = elapsed.as_secs_f64().max(1.0);
        let per = |us: u64, n: u64| if n == 0 { 0.0 } else { us as f64 / n as f64 };
        let total_us = self.fast_us + self.mixed_us + self.no_cull_us + self.empty_us;
        let line = (self.total_calls() > 0).then(|| {
            format!(
                "prep-visible-split: total {:.3} ms/s [fast {}x{:.1}us, mixed {}x{:.1}us, no_cull {}x{:.1}us, empty {}x{:.1}us]",
                total_us as f64 / 1000.0 / secs,
                self.fast_calls,
                per(self.fast_us, self.fast_calls),
                self.mixed_calls,
                per(self.mixed_us, self.mixed_calls),
                self.no_cull_calls,
                per(self.no_cull_us, self.no_cull_calls),
                self.empty_calls,
                per(self.empty_us, self.empty_calls)
            )
        });
        *self = PrepVisibleSplit { since: Some(now), ..Default::default() };
        line
    }
}
/// Ledger 89: the strip-cell-cull probe logged one INFO line per frame (17,838 lines in
/// the ledger88 device session) and the logging itself may cost fps. Counts aggregate
/// here and one summary line is emitted per second, same pattern as SubmitSplit.
/// Per-frame strip draw instrumentation (ledger 96). Counts populated only
/// when `strip_draw_probe` is enabled; merged batches count each member once.
#[derive(Clone, Copy, Debug, Default)]
struct StripDrawProbeSample {
    static_candidates: u64,
    sky_candidates: u64,
    batch_draws: u64,
    static_draws: u64,
    sky_draws: u64,
    visibility_skips: u64,
    cell_cull_skips: u64,
    batch_fallbacks: u64,
    cull_cache_reuses: u64,
    mega_draws: u64,
    mega_members_skipped: u64,
    mega_fallbacks: u64,
    bind_vertex_sets: u64,
    bind_vertex_skips: u64,
    bind_index_sets: u64,
    bind_index_skips: u64,
    submitted_indices: u64,
    max_draw_indices: u64,
    triangles: u64,
    cpu_us: u64,
}

/// Ledger 119 opt-in (Croli Opus): full-buffer binding cache local to one
/// strips-loop invocation (one render pass). A rebind of the exact same
/// `wgpu::Buffer` object (field address + size, plus index format) with the
/// same full range is redundant in WebGPU — vertex/index bindings persist
/// across pipeline/bind-group changes — so it is skipped. First bind always
/// emitted (cache starts empty, prior stage draws bound other buffers).
/// Pipelines/groups stay with DrawState. Counters surface via strip probe.
#[derive(Clone, Copy, Default)]
struct StripBindCache {
    enabled: bool,
    vertex: Option<(usize, u64)>,
    index: Option<(usize, u64, wgpu::IndexFormat)>,
    vertex_sets: u64,
    vertex_skips: u64,
    index_sets: u64,
    index_skips: u64,
}
impl StripBindCache {
    fn new(enabled: bool) -> Self {
        Self { enabled, ..Default::default() }
    }
    fn vertex_full(&mut self, pass: &mut wgpu::RenderPass<'static>, buffer: &wgpu::Buffer) {
        let key = (std::ptr::from_ref(buffer) as usize, buffer.size());
        if self.enabled && self.vertex == Some(key) {
            self.vertex_skips = self.vertex_skips.saturating_add(1);
            return;
        }
        pass.set_vertex_buffer(0, buffer.slice(..));
        self.vertex = Some(key);
        self.vertex_sets = self.vertex_sets.saturating_add(1);
    }
    fn index_full(&mut self, pass: &mut wgpu::RenderPass<'static>, buffer: &wgpu::Buffer, format: wgpu::IndexFormat) {
        let key = (std::ptr::from_ref(buffer) as usize, buffer.size(), format);
        if self.enabled && self.index == Some(key) {
            self.index_skips = self.index_skips.saturating_add(1);
            return;
        }
        pass.set_index_buffer(buffer.slice(..), format);
        self.index = Some(key);
        self.index_sets = self.index_sets.saturating_add(1);
    }
}
#[derive(Default, Debug)]
struct StripCullSplit {
    frames: u64,
    culled: u64,
    total: u64,
    cull_us: u64,
    probe_frames: u64,
    probe: StripDrawProbeSample,
    since: Option<std::time::Instant>,
}
impl StripCullSplit {
    fn record(&mut self, culled: usize, total: usize, cull_us: u128) {
        if total == 0 {
            return;
        }
        self.frames += 1;
        self.culled += culled as u64;
        self.total += total as u64;
        self.cull_us += cull_us.min(u64::MAX as u128) as u64;
    }
    fn record_draw_probe(&mut self, sample: StripDrawProbeSample) {
        self.probe_frames = self.probe_frames.saturating_add(1);
        macro_rules! add {
            ($field:ident) => {
                self.probe.$field = self.probe.$field.saturating_add(sample.$field);
            };
        }
        add!(static_candidates);
        add!(sky_candidates);
        add!(batch_draws);
        add!(static_draws);
        add!(sky_draws);
        add!(visibility_skips);
        add!(cell_cull_skips);
        add!(batch_fallbacks);
        add!(cull_cache_reuses);
        add!(mega_draws);
        add!(mega_members_skipped);
        add!(mega_fallbacks);
        add!(bind_vertex_sets);
        add!(bind_vertex_skips);
        add!(bind_index_sets);
        add!(bind_index_skips);
        add!(submitted_indices);
        add!(triangles);
        add!(cpu_us);
        self.probe.max_draw_indices = self.probe.max_draw_indices.max(sample.max_draw_indices);
    }
    fn check_flush(&mut self, now: std::time::Instant) -> Option<String> {
        let Some(prev) = self.since else {
            if self.frames > 0 || self.probe_frames > 0 {
                self.since = Some(now);
            }
            return None;
        };
        let elapsed = now.duration_since(prev);
        if elapsed.as_secs() < 1 {
            return None;
        }
        let frames = self.frames.max(1) as f64;
        let cull_line = (self.frames > 0 && self.culled > 0).then(|| {
            format!(
                "strip-cell-cull: 1s summary frames={} culled={:.1} of {:.1} static strips/frame, strip_cull_us={:.1}/frame",
                self.frames,
                self.culled as f64 / frames,
                self.total as f64 / frames,
                self.cull_us as f64 / frames
            )
        });
        let probe_line = (self.probe_frames > 0).then(|| {
            let n = self.probe_frames as f64;
            let p = self.probe;
            format!(
                "strip-draw-probe: 1s summary frames={} static_candidates={:.1}/frame sky_candidates={:.1}/frame batch_draws={:.1}/frame static_draws={:.1}/frame sky_draws={:.1}/frame visibility_skips={:.1}/frame cell_cull_skips={:.1}/frame batch_fallbacks={:.1}/frame cull_cache_reuses={:.1}/frame mega_draws={:.1}/frame mega_members_skipped={:.1}/frame mega_fallbacks={:.1}/frame bind_vertex_sets={:.1}/frame bind_vertex_skips={:.1}/frame bind_index_sets={:.1}/frame bind_index_skips={:.1}/frame indices={:.1}/frame max_draw_indices={} triangles={:.1}/frame cpu_us={:.1}/frame",
                self.probe_frames,
                p.static_candidates as f64 / n,
                p.sky_candidates as f64 / n,
                p.batch_draws as f64 / n,
                p.static_draws as f64 / n,
                p.sky_draws as f64 / n,
                p.visibility_skips as f64 / n,
                p.cell_cull_skips as f64 / n,
                p.batch_fallbacks as f64 / n,
                p.cull_cache_reuses as f64 / n,
                p.mega_draws as f64 / n,
                p.mega_members_skipped as f64 / n,
                p.mega_fallbacks as f64 / n,
                p.bind_vertex_sets as f64 / n,
                p.bind_vertex_skips as f64 / n,
                p.bind_index_sets as f64 / n,
                p.bind_index_skips as f64 / n,
                p.submitted_indices as f64 / n,
                p.max_draw_indices,
                p.triangles as f64 / n,
                p.cpu_us as f64 / n,
            )
        });
        let line = match (cull_line, probe_line) {
            (Some(cull), Some(probe)) => Some(format!("{cull}; {probe}")),
            (Some(cull), None) => Some(cull),
            (None, Some(probe)) => Some(probe),
            (None, None) => None,
        };
        *self = StripCullSplit { since: Some(now), ..Default::default() };
        line
    }
}
/// Ledger 89: whether the opt-in `shadow_footprint` scissor actually engages on real
/// stages (huge candidate bounds / cell candidates / behind-camera corners all yield
/// None = full target) and how much of the target it keeps when it does. One summary
/// line per second, only while the toggle is on; zero cost otherwise.
#[derive(Default, Debug)]
struct ShadowScissorSplit {
    frames: u64,
    engaged: u64,
    cells_blocked: u64,
    coverage_pct: f64,
    since: Option<std::time::Instant>,
}
impl ShadowScissorSplit {
    fn record(&mut self, engaged: bool, cells: bool, coverage_pct: f64) {
        self.frames += 1;
        if engaged {
            self.engaged += 1;
            self.coverage_pct += coverage_pct;
        } else if cells {
            self.cells_blocked += 1;
        }
    }
    fn check_flush(&mut self, now: std::time::Instant) -> Option<String> {
        let Some(prev) = self.since else {
            if self.frames > 0 {
                self.since = Some(now);
            }
            return None;
        };
        if now.duration_since(prev).as_secs() < 1 {
            return None;
        }
        let line = (self.frames > 0).then(|| {
            format!(
                "shadow-footprint: 1s summary frames={} engaged={} cells_blocked={} other_none={} avg_coverage={:.1}% of target",
                self.frames,
                self.engaged,
                self.cells_blocked,
                self.frames - self.engaged - self.cells_blocked,
                if self.engaged > 0 { self.coverage_pct / self.engaged as f64 } else { 0.0 }
            )
        });
        *self = ShadowScissorSplit { since: Some(now), ..Default::default() };
        line
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum PrepVisiblePath {
    Fast,
    Mixed,
    NoCull,
    Empty,
}
#[inline]
fn nanos_to_us(d: std::time::Duration) -> u64 {
    (d.as_nanos() / 1000) as u64
}

struct SpinBinder {
    last: *const wgpu::BindGroup,
}
impl SpinBinder {
    fn new() -> Self {
        Self { last: std::ptr::null() }
    }
    /// Call after every `set_pipeline`.
    fn reset(&mut self) {
        self.last = std::ptr::null();
    }
    fn needs(&mut self, group: &wgpu::BindGroup) -> bool {
        let p: *const wgpu::BindGroup = group;
        if std::ptr::eq(self.last, p) {
            false
        } else {
            self.last = p;
            true
        }
    }
}

/// Ledger 98: present mode for the vsync setting, with the opt-in
/// `present_no_vsync` A/B override forcing `AutoNoVsync`. Toggle off
/// returns exactly the old vsync ternary.
fn present_mode_for(vsync: bool, present_no_vsync: bool) -> wgpu::PresentMode {
    if present_no_vsync || !vsync {
        wgpu::PresentMode::AutoNoVsync
    } else {
        wgpu::PresentMode::AutoVsync
    }
}

impl Renderer {
    /// Create the renderer for a window (anything wgpu can make a surface from).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(target: impl Into<wgpu::SurfaceTarget<'static>>, width: u32, height: u32) -> Result<Self> {
        pollster::block_on(Self::new_async(target, width, height))
    }

    /// The same, waiting for the GPU without blocking (a browser cannot block).
    pub async fn new_async(target: impl Into<wgpu::SurfaceTarget<'static>>, width: u32, height: u32) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance.create_surface(target)?;
        Self::init(instance, Some(surface), width, height).await
    }

    /// Create an offscreen renderer of a fixed size; read frames back with [`Renderer::capture`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn headless(width: u32, height: u32) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        pollster::block_on(Self::init(instance, None, width, height))
    }

    async fn init(instance: wgpu::Instance, surface: Option<wgpu::Surface<'static>>, width: u32, height: u32) -> Result<Self> {
        // (round 21: the heartbeat watchdog — start it first, so even a slow adapter request or
        // pipeline compile shows up as a named phase in logcat. It lives in the renderer.)
        let watchdog = watchdog::start(std::time::Duration::from_secs(2), |m| log::error!("watchdog: {m}"));
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: surface.as_ref(),
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await
            .context("no GPU adapter")?;
        let info = adapter.get_info();
        log::info!("GPU: {info:?}");
        // (custom driver proof: which mode was requested vs the adapter/
        // driver string actually loaded above — a log decides custom vs
        // vendor, same rule as the PanVK tests)
        if let Ok(mode) = std::env::var("OPENKUMITE_DRIVER_MODE") {
            log::info!(
                "custom driver: mode={mode} loaded adapter={:?} driver={:?} driver_info={:?} backend={:?}",
                info.name, info.driver, info.driver_info, info.backend
            );
        }
        let adapter_name = format!("{} ({:?})", info.name, info.backend);
        // (in a browser, WebGL2's limits so it runs on either WebGPU or WebGL2)
        let base = if cfg!(target_arch = "wasm32") { wgpu::Limits::downlevel_webgl2_defaults() } else { wgpu::Limits::downlevel_defaults() };
        // (2x anti-aliasing, where the adapter has it, needs its own formats' features)
        let adapter_features = adapter.features();
        let mut required_features = adapter_features & wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        let timestamp_features = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES;
        if adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY) && adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES) {
            required_features |= timestamp_features;
        }
        let (device, queue) =
            adapter.request_device(&wgpu::DeviceDescriptor { label: Some("openkumite"), required_features, required_limits: base.using_resolution(adapter.limits()), ..Default::default() }).await?;
        let timestamp_period_ns = queue.get_timestamp_period();
        let device_features = device.features();
        let timestamp_supported = device_features.contains(timestamp_features) && timestamp_period_ns.is_finite() && timestamp_period_ns > 0.0;
        log::info!(
            "GPU timestamp capability: backend={:?} adapter={} adapter_flags={:?} device_flags={:?} period_ns={} enabled={}",
            info.backend,
            info.name,
            adapter_features,
            device_features,
            timestamp_period_ns,
            timestamp_supported
        );
        let gpu_timestamps = timestamp_supported.then(|| gpu_timing::GpuTimestamps::new(&device, f64::from(timestamp_period_ns)));
        let max = device.limits().max_texture_dimension_2d;
        let (width, height) = (width.clamp(1, max), height.clamp(1, max));
        let config = match &surface {
            Some(surface) => {
                let mut c = surface.get_default_config(&adapter, width, height).context("surface not supported by the adapter")?;
                c.present_mode = wgpu::PresentMode::AutoVsync;
                // allow copying window frames back (screenshots), when the surface supports it
                if surface.get_capabilities(&adapter).usages.contains(wgpu::TextureUsages::COPY_SRC) {
                    c.usage |= wgpu::TextureUsages::COPY_SRC;
                }
                // overlays (egui) blend in gamma space: they draw through a non-sRGB view of the frame, where the
                // device allows other view formats (WebGL 2 does not: there they draw into the frame as it is)
                let views = adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS);
                if views && c.format.remove_srgb_suffix() != c.format {
                    c.view_formats.push(c.format.remove_srgb_suffix());
                }
                // a surface without an sRGB format (a WebGPU canvas: bgra8unorm): the frame is drawn through an
                // sRGB view of it, so its linear colours are encoded as everywhere else
                if views && !c.format.is_srgb() && c.format.add_srgb_suffix() != c.format {
                    c.view_formats.push(c.format.add_srgb_suffix());
                }
                surface.configure(&device, &c);
                c
            }
            None => wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                color_space: Default::default(),
                width,
                height,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 2,
                alpha_mode: wgpu::CompositeAlphaMode::Auto,
                view_formats: vec![wgpu::TextureFormat::Rgba8Unorm],
            },
        };
        // (round 18: always kept, not only headless — the batch A/B renders offscreen on a
        // windowed renderer and reads the frame back; one window-size texture, ~3 MB at 720p)
        let offscreen = Some(make_offscreen(&device, &config));
        let srgb = config.format.add_srgb_suffix();
        let frame_format = if config.view_formats.contains(&srgb) { srgb } else { config.format };
        let depth = make_depth(&device, &config);

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Ledger 148: StageArrays (grass + floor_shades, 5,120 B) in its own
        // vertex-only uniform at group 0 binding 1; Globals drops to 736 B.
        let stage_arrays = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stage arrays"),
            size: std::mem::size_of::<StageArrays>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("globals"), entries: &globals_bind_group_layout_entries() });
        let globals_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: stage_arrays.as_entire_binding() }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let bones_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("bones"), entries: &bones_bind_group_layout_entries() });
        // (group 2 binding 1 in the shader: the skinned meshes' bones are bindings 0 and 2 of the same group, in
        // their own layout — the two never share a pipeline, so the bindings do not collide)
        let spin_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("spin"), entries: &spin_bind_group_layout_entries() });
        let spin_identity_group = {
            let spin_identity =
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("spin identity"), contents: bytemuck::bytes_of(&Mat4::IDENTITY), usage: wgpu::BufferUsages::UNIFORM });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("spin identity"),
                layout: &spin_layout,
                entries: &[wgpu::BindGroupEntry { binding: 1, resource: spin_identity.as_entire_binding() }],
            })
        };
        // original-hardware look: nearest filtering, clamped atlas.
        let sampler =
            device.create_sampler(&wgpu::SamplerDescriptor { label: Some("nearest"), address_mode_u: wgpu::AddressMode::Repeat, address_mode_v: wgpu::AddressMode::ClampToEdge, ..Default::default() });

        let sampler_filtered = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("filtered"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let sampler_smooth = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("smooth"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tiled = |filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("tiled"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            })
        };
        let sampler_tiled = [tiled(wgpu::FilterMode::Nearest), tiled(wgpu::FilterMode::Linear)];
        let sampler_aniso = [wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::Repeat].map(|v| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("aniso"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: v,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: 16,
                ..Default::default()
            })
        });
        let sampler_clamped = [(wgpu::MipmapFilterMode::Nearest, 1), (wgpu::MipmapFilterMode::Linear, 16)].map(|(mipmap_filter, anisotropy_clamp)| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("clamped"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter,
                anisotropy_clamp,
                ..Default::default()
            })
        });
        let sampler_mip =
            [(wgpu::AddressMode::Repeat, wgpu::AddressMode::ClampToEdge), (wgpu::AddressMode::Repeat, wgpu::AddressMode::Repeat), (wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::ClampToEdge)]
                .map(|(address_mode_u, address_mode_v)| {
                    device.create_sampler(&wgpu::SamplerDescriptor {
                        label: Some("mip trilinear"),
                        address_mode_u,
                        address_mode_v,
                        mag_filter: wgpu::FilterMode::Linear,
                        min_filter: wgpu::FilterMode::Linear,
                        mipmap_filter: wgpu::MipmapFilterMode::Linear,
                        lod_min_clamp: 0.0,
                        lod_max_clamp: (MIPS - 1) as f32,
                        anisotropy_clamp: 1,
                        ..Default::default()
                    })
                });
        let blit_nearest = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("blit nearest"), ..Default::default() });
        let blit_linear =
            device.create_sampler(&wgpu::SamplerDescriptor { label: Some("blit linear"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let pipeline_counts = Arc::new(PipelineProbeCounts::default());
        let shader_module_counts = Arc::new(ShaderModuleProbeCounts::default());
        let blit_shader = create_shader_module_counted(&device, "blit", BLIT_WGSL.into(), &shader_module_counts);
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("blit"), bind_group_layouts: &[Some(&texture_layout)], immediate_size: 0 });
        let blit_pipeline = create_render_pipeline_counted(
            &device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("blit"),
                layout: Some(&blit_layout),
                vertex: wgpu::VertexState { module: &blit_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &blit_shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: frame_format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            },
            "blit",
            &pipeline_counts,
        );
        // (the glow's passes: the blit's triangle)
        let (post_device, post_layout, post_shader, post_counts) = (device.clone(), blit_layout.clone(), blit_shader.clone(), pipeline_counts.clone());
        let post = move |fs: &'static str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            create_render_pipeline_counted(
                &post_device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some(fs),
                    layout: Some(&post_layout),
                    vertex: wgpu::VertexState { module: &post_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &post_shader,
                        entry_point: Some(fs),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    multiview_mask: None,
                    cache: None,
                },
                fs,
                &post_counts,
            )
        };
        // Ledger 149: no eager glow pipelines — `post` moves into the lazy
        // glow factory below (after `gamma` is known).
        // shortcut: WebGL 2 (GLSL ES 3.0) has no noperspective, so there Tekken 3's floor shade is interpolated with
        // perspective; the w trick (shade * w and w, divided per pixel) would match it, if WebGL ever needs it exact
        let source = include_str!("shader.wgsl");
        // Ledger 164: wasm/WebGL2 has no vertex storage buffers — the bones declaration
        // becomes a uniform array there (the layout entry and buffer usage follow suit).
        let source = if cfg!(target_arch = "wasm32") { source.replace("var<storage, read> bones", "var<uniform> bones") } else { source.to_string() };
        let source = if cfg!(target_arch = "wasm32") && info.backend == wgpu::Backend::Gl { source.replace("@interpolate(linear) ", "").into() } else { source.into() };
        let shader = create_shader_module_counted(&device, "openkumite", source, &shader_module_counts);
        let layout = |groups: &[Option<&wgpu::BindGroupLayout>]| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: groups, immediate_size: 0 });
        let skinned_layout = layout(&[Some(&globals_layout), Some(&texture_layout), Some(&bones_layout)]);
        // (round 20, the layout split: only `vs_sky` reads the spin group (shader.wgsl:478, 494) —
        // every other static entry point never references group 2, so they take a two-group layout
        // [globals, texture] and can never fail on a group-2 binding. A sky draw binds its mesh's
        // own spin group, or the shared identity, at group 2 — and the bones group a skinned draw
        // leaves there cannot touch a pipeline whose layout does not declare the index. This
        // replaces round 14's `bind_spin_identity` calls (and round 20's two more): the class of
        // error Force and Ball hit on build 63b6b000e — a bones group still bound where a
        // static-layout pipeline expects spin — is gone by construction, not by rebinding.)
        let static_layout = layout(&[Some(&globals_layout), Some(&texture_layout)]);
        let sky_layout = layout(&[Some(&globals_layout), Some(&texture_layout), Some(&spin_layout)]);

        let skin_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Uint16x4, 3 => Float32x4, 4 => Float32x3, 5 => Float32x4];
        let static_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
        use wgpu::CompareFunction::{Always, Less, LessEqual};
        let skin_vb = [wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<SkinVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &skin_attrs }];
        let line_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
        let line_layout = layout(&[Some(&globals_layout)]);
        let tri = wgpu::PrimitiveTopology::TriangleList;
        // Tekken Tag's: a fighter a channel (its triangles cover it once, however they overlap: the highest kept), no
        // depth
        let (shadow_map, shadow_map_group, shadow_depth) = shadow_picture(&device, &texture_layout, &sampler_smooth, shadow_side(info.device_type, false));
        let shadow_map_pipelines = [wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN, wgpu::ColorWrites::BLUE, wgpu::ColorWrites::ALPHA]
            .map(|write_mask| {
                create_render_pipeline_counted(
                    &device,
                    &wgpu::RenderPipelineDescriptor {
                        label: Some("shadow picture"),
                        layout: Some(&skinned_layout),
                        vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow_map"), compilation_options: Default::default(), buffers: &[Some(skin_vb[0].clone())] },
                        primitive: wgpu::PrimitiveState { topology: tri, cull_mode: None, ..Default::default() },
                        depth_stencil: Some(wgpu::DepthStencilState {
                            format: wgpu::TextureFormat::Depth32Float,
                            depth_write_enabled: Some(true),
                            depth_compare: Some(Less),
                            stencil: Default::default(),
                            bias: Default::default(),
                        }),
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &shader,
                            entry_point: Some("fs_shadow_map"),
                            compilation_options: Default::default(),
                            targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    },
                    "shadow picture",
                    &pipeline_counts,
                )
            })
            .to_vec();
        let shadow_map_pipelines_slim = [wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN, wgpu::ColorWrites::BLUE, wgpu::ColorWrites::ALPHA]
            .map(|write_mask| {
                create_render_pipeline_counted(
                    &device,
                    &wgpu::RenderPipelineDescriptor {
                        label: Some("shadow picture slim"),
                        layout: Some(&skinned_layout),
                        vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow_map_slim"), compilation_options: Default::default(), buffers: &[Some(skin_vb[0].clone())] },
                        primitive: wgpu::PrimitiveState { topology: tri, cull_mode: None, ..Default::default() },
                        depth_stencil: Some(wgpu::DepthStencilState {
                            format: wgpu::TextureFormat::Depth32Float,
                            depth_write_enabled: Some(true),
                            depth_compare: Some(Less),
                            stencil: Default::default(),
                            bias: Default::default(),
                        }),
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &shader,
                            entry_point: Some("fs_shadow_map_slim"),
                            compilation_options: Default::default(),
                            targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    },
                    "shadow picture slim",
                    &pipeline_counts,
                )
            })
            .to_vec();
        // the 3D pass's pipelines for a colour target format and a sample count (kept: anti-aliasing changes it)
        let (dev, reload_layout, blit_shader, pipe_counts) = (device.clone(), blit_layout.clone(), blit_shader.clone(), pipeline_counts.clone());
        let make_pipes = move |format: wgpu::TextureFormat, samples: u32, deriv_safe: bool| -> Pipes {
            let device = &dev;
            let skin_vb = [wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<SkinVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &skin_attrs }];
            let static_vb = [wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<StaticVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &static_attrs }];
            let line_vb = [wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<LineVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &line_attrs }];
            let make = |label: &'static str,
                        layout: &wgpu::PipelineLayout,
                        vs: &str,
                        fs: &str,
                        buffers: &[wgpu::VertexBufferLayout],
                        depth_write: bool,
                        depth_compare: wgpu::CompareFunction,
                        topology: wgpu::PrimitiveTopology,
                        blend: Option<wgpu::BlendState>| {
                // anti-aliased, the cut-outs' edges as coverage (the alpha itself not written); not the backdrops'
                // (fs_unlit: their half-transparent texels' edges would show as lines)
                let coverage = samples > 1 && matches!(fs, "fs_lit" | "fs_static" | "fs_lit_slim");
                // Ledger 147/158: override constants are always passed
                // explicitly (0.0/1.0), never left to the WGSL defaults,
                // so a pipeline's derivative behaviour is in its cache
                // key and cannot drift if a default ever changes.
                let constants: [(&str, f64); 2] = [("coverage", f64::from(coverage)), ("adreno_deriv_safe", f64::from(deriv_safe))];
                create_render_pipeline_counted(
                    device,
                    &wgpu::RenderPipelineDescriptor {
                        label: Some(label),
                        layout: Some(layout),
                        vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), compilation_options: Default::default(), buffers: &buffers.iter().cloned().map(Some).collect::<Vec<_>>() },
                        primitive: wgpu::PrimitiveState { topology, cull_mode: None, ..Default::default() },
                        depth_stencil: Some(wgpu::DepthStencilState {
                            format: DEPTH,
                            depth_write_enabled: Some(depth_write),
                            depth_compare: Some(depth_compare),
                            stencil: Default::default(),
                            bias: Default::default(),
                        }),
                        multisample: wgpu::MultisampleState { count: samples, alpha_to_coverage_enabled: coverage, ..Default::default() },
                        fragment: Some(wgpu::FragmentState {
                            module: &shader,
                            entry_point: Some(fs),
                            compilation_options: wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() },
                            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: if coverage { wgpu::ColorWrites::COLOR } else { wgpu::ColorWrites::ALL } })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    },
                    label,
                    &pipe_counts,
                )
            };
            let skinned_pipeline = make("skinned", &skinned_layout, "vs_skinned", "fs_lit", &skin_vb, true, Less, tri, None);
            let keep_alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
            let times_alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::SrcAlpha, operation: wgpu::BlendOperation::Add };
            let add_colour = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
            // a character's blended primitive (Tekken Tag's): over what is drawn by its texture's alpha, depth written by
            // its texels of As >= 0x80 only (TEST_2 0x5180B); its overlays lie on the opaque layer, which the GS's ZTST
            // GEQUAL lets them cover
            let layer = |label, fs, z, color| make(label, &skinned_layout, "vs_skinned", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let blend = wgpu::BlendState::ALPHA_BLENDING;
            let skinned_blend_pipelines = [
                layer("skinned shade z", "fs_lit_shade_z", true, times_alpha),
                layer("skinned shade", "fs_lit_shade", false, times_alpha),
                layer("skinned add z", "fs_lit_add_z", true, add_colour),
                layer("skinned add", "fs_lit_add", false, add_colour),
                make("skinned blend z", &skinned_layout, "vs_skinned", "fs_lit_blend_z", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend", &skinned_layout, "vs_skinned", "fs_lit_blend", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let skinned_pipeline_ttt_fast = make("skinned ttt fast", &skinned_layout, "vs_skinned", "fs_lit_ttt_fast", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_ttt_fast = [
                layer("skinned shade z fast", "fs_lit_shade_z", true, times_alpha),
                layer("skinned shade fast", "fs_lit_shade", false, times_alpha),
                layer("skinned add z fast", "fs_lit_add_z_ttt_fast", true, add_colour),
                layer("skinned add fast", "fs_lit_add_ttt_fast", false, add_colour),
                make("skinned blend z fast", &skinned_layout, "vs_skinned", "fs_lit_blend_z_ttt_fast", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend fast", &skinned_layout, "vs_skinned", "fs_lit_blend_ttt_fast", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let layer_light_fast = |label, fs, z, color| make(label, &skinned_layout, "vs_skinned_light_fast", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let skinned_pipeline_light_fast = make("skinned light fast", &skinned_layout, "vs_skinned_light_fast", "fs_lit_ttt_fast", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_light_fast = [
                layer_light_fast("skinned shade z light fast", "fs_lit_shade_z", true, times_alpha),
                layer_light_fast("skinned shade light fast", "fs_lit_shade", false, times_alpha),
                layer_light_fast("skinned add z light fast", "fs_lit_add_z_ttt_fast", true, add_colour),
                layer_light_fast("skinned add light fast", "fs_lit_add_ttt_fast", false, add_colour),
                make("skinned blend z light fast", &skinned_layout, "vs_skinned_light_fast", "fs_lit_blend_z_ttt_fast", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend light fast", &skinned_layout, "vs_skinned_light_fast", "fs_lit_blend_ttt_fast", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let layer_slim = |label, fs, z, color| make(label, &skinned_layout, "vs_skinned_slim", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let skinned_pipeline_slim = make("skinned slim", &skinned_layout, "vs_skinned_slim", "fs_lit_slim", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_slim = [
                layer_slim("skinned shade z slim", "fs_lit_shade_z_slim", true, times_alpha),
                layer_slim("skinned shade slim", "fs_lit_shade_slim", false, times_alpha),
                layer_slim("skinned add z slim", "fs_lit_add_z_slim", true, add_colour),
                layer_slim("skinned add slim", "fs_lit_add_slim", false, add_colour),
                make("skinned blend z slim", &skinned_layout, "vs_skinned_slim", "fs_lit_blend_z_slim", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend slim", &skinned_layout, "vs_skinned_slim", "fs_lit_blend_slim", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let layer_slim_zero_skip =
                |label, fs, z, color| make(label, &skinned_layout, "vs_skinned_slim_zero_skip", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let skinned_pipeline_slim_zero_skip = make("skinned slim zero skip", &skinned_layout, "vs_skinned_slim_zero_skip", "fs_lit_slim", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_slim_zero_skip = [
                layer_slim_zero_skip("skinned shade z slim zero skip", "fs_lit_shade_z_slim", true, times_alpha),
                layer_slim_zero_skip("skinned shade slim zero skip", "fs_lit_shade_slim", false, times_alpha),
                layer_slim_zero_skip("skinned add z slim zero skip", "fs_lit_add_z_slim", true, add_colour),
                layer_slim_zero_skip("skinned add slim zero skip", "fs_lit_add_slim", false, add_colour),
                make("skinned blend z slim zero skip", &skinned_layout, "vs_skinned_slim_zero_skip", "fs_lit_blend_z_slim", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend slim zero skip", &skinned_layout, "vs_skinned_slim_zero_skip", "fs_lit_blend_slim", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let layer_slim_light_fast =
                |label, fs, z, color| make(label, &skinned_layout, "vs_skinned_slim_light_fast", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let skinned_pipeline_slim_light_fast = make("skinned slim light fast", &skinned_layout, "vs_skinned_slim_light_fast", "fs_lit_slim", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_slim_light_fast = [
                layer_slim_light_fast("skinned shade z slim light fast", "fs_lit_shade_z_slim", true, times_alpha),
                layer_slim_light_fast("skinned shade slim light fast", "fs_lit_shade_slim", false, times_alpha),
                layer_slim_light_fast("skinned add z slim light fast", "fs_lit_add_z_slim", true, add_colour),
                layer_slim_light_fast("skinned add slim light fast", "fs_lit_add_slim", false, add_colour),
                make("skinned blend z slim light fast", &skinned_layout, "vs_skinned_slim_light_fast", "fs_lit_blend_z_slim", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend slim light fast", &skinned_layout, "vs_skinned_slim_light_fast", "fs_lit_blend_slim", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let layer_slim_lf_zero_skip =
                |label, fs, z, color| make(label, &skinned_layout, "vs_skinned_slim_light_fast_zero_skip", fs, &skin_vb, z, LessEqual, tri, Some(wgpu::BlendState { color, alpha: keep_alpha }));
            let skinned_pipeline_slim_light_fast_zero_skip =
                make("skinned slim light fast zero skip", &skinned_layout, "vs_skinned_slim_light_fast_zero_skip", "fs_lit_slim", &skin_vb, true, Less, tri, None);
            let skinned_blend_pipelines_slim_light_fast_zero_skip = [
                layer_slim_lf_zero_skip("skinned shade z slim lf zero skip", "fs_lit_shade_z_slim", true, times_alpha),
                layer_slim_lf_zero_skip("skinned shade slim lf zero skip", "fs_lit_shade_slim", false, times_alpha),
                layer_slim_lf_zero_skip("skinned add z slim lf zero skip", "fs_lit_add_z_slim", true, add_colour),
                layer_slim_lf_zero_skip("skinned add slim lf zero skip", "fs_lit_add_slim", false, add_colour),
                make("skinned blend z slim lf zero skip", &skinned_layout, "vs_skinned_slim_light_fast_zero_skip", "fs_lit_blend_z_slim", &skin_vb, true, LessEqual, tri, Some(blend)),
                make("skinned blend slim lf zero skip", &skinned_layout, "vs_skinned_slim_light_fast_zero_skip", "fs_lit_blend_slim", &skin_vb, false, LessEqual, tri, Some(blend)),
            ];
            let static_pipeline = make("static", &static_layout, "vs_static", "fs_static", &static_vb, true, Less, tri, None);
            // Tekken Tag's grass: its full texels with depth, then the rest blended over them (`blend` 4)
            let static_z_pipeline = make("static z", &static_layout, "vs_static", "fs_static_z", &static_vb, true, Less, tri, None);
            let static_fringe_pipeline =
                make("static fringe", &static_layout, "vs_static", "fs_static_fringe", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: blend.color, alpha: keep_alpha }));
            let static_pipeline_slim = make("static slim", &static_layout, "vs_static_slim", "fs_static_slim", &static_vb, true, Less, tri, None);
            let static_z_pipeline_slim = make("static z slim", &static_layout, "vs_static_slim", "fs_static_z_slim", &static_vb, true, Less, tri, None);
            let sky_pipeline = make("sky", &sky_layout, "vs_sky", "fs_unlit", &static_vb, false, Always, tri, None);
            let sky_depth_pipeline = make("sky depth", &sky_layout, "vs_sky", "fs_unlit", &static_vb, true, Less, tri, None);
            // (what is drawn kept as it is: the blends' alpha)
            let keep = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
            let backdrop_pipeline = make("backdrop", &static_layout, "vs_backdrop", "fs_unlit", &static_vb, false, Always, tri, None);
            let sub = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Subtract };
            let negative_pipeline = make("negative", &static_layout, "vs_backdrop", "fs_unlit", &static_vb, false, Always, tri, Some(wgpu::BlendState { color: sub, alpha: keep }));
            let sky_pipeline_slim = make("sky slim", &sky_layout, "vs_sky_slim", "fs_unlit_slim", &static_vb, false, Always, tri, None);
            let sky_depth_pipeline_slim = make("sky depth slim", &sky_layout, "vs_sky_slim", "fs_unlit_slim", &static_vb, true, Less, tri, None);
            let backdrop_pipeline_slim = make("backdrop slim", &static_layout, "vs_backdrop_slim", "fs_unlit_slim", &static_vb, false, Always, tri, None);
            let negative_pipeline_slim = make("negative slim", &static_layout, "vs_backdrop_slim", "fs_unlit_slim", &static_vb, false, Always, tri, Some(wgpu::BlendState { color: sub, alpha: keep }));
            let line_pipeline = make("lines", &line_layout, "vs_line", "fs_line", &line_vb, false, Always, wgpu::PrimitiveTopology::LineList, None);
            // particles: depth-tested against the scene, never written
            let particle_alpha = make("particles alpha", &static_layout, "vs_particle", "fs_particle_alpha", &static_vb, false, Less, tri, Some(wgpu::BlendState::ALPHA_BLENDING));
            let add = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
            let particle_add = make("particles add", &static_layout, "vs_particle", "fs_particle_add", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: add, alpha: keep }));
            let soft_alpha = make("particles soft alpha", &static_layout, "vs_particle", "fs_particle_soft_alpha", &static_vb, false, Less, tri, Some(wgpu::BlendState::ALPHA_BLENDING));
            let soft_add = make("particles soft add", &static_layout, "vs_particle", "fs_particle_soft_add", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: add, alpha: keep }));
            // shadows: opaque, depth-tested against the stage (the original sorts them behind what stands nearer), never
            // written
            let shade = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Dst, dst_factor: wgpu::BlendFactor::SrcAlpha, operation: wgpu::BlendOperation::Add };
            // the strips lie on the faces they light or shade (Hwoarang's floor: its stone added over the same quads), so
            // they pass where the depth is equal
            let mut stage_blends: Vec<wgpu::RenderPipeline> = ["vs_static", "vs_sky"]
                .into_iter()
                .flat_map(|vs| {
                    [("fs_stage_add", add), ("fs_stage_shade", shade), ("fs_stage_blend", wgpu::BlendState::ALPHA_BLENDING.color)]
                        // (round 20: the layout split — the `vs_sky` strips keep the three-group
                        // layout, the `vs_static` ones take the two-group one)
                        .map(|(fs, c)| {
                            make("stage strips", if vs == "vs_sky" { &sky_layout } else { &static_layout }, vs, fs, &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: c, alpha: keep }))
                        })
                })
                .collect();
            // Keep the legacy six entries at 0..6. The four appended pipelines are
            // opt-in static-strip-only variants: blends 1, 2, 3, then the grass fringe.
            stage_blends.extend([
                make("stage strips fast static add", &static_layout, "vs_static_fast", "fs_stage_add", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: add, alpha: keep })),
                make("stage strips fast static shade", &static_layout, "vs_static_fast", "fs_stage_shade", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: shade, alpha: keep })),
                make(
                    "stage strips fast static blend",
                    &static_layout,
                    "vs_static_fast",
                    "fs_stage_blend",
                    &static_vb,
                    false,
                    LessEqual,
                    tri,
                    Some(wgpu::BlendState { color: wgpu::BlendState::ALPHA_BLENDING.color, alpha: keep }),
                ),
                make("static fringe fast", &static_layout, "vs_static_fast", "fs_static_fringe", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: blend.color, alpha: keep_alpha })),
            ]);
            for vs in ["vs_static_slim", "vs_static_slim_fast"] {
                stage_blends.extend([
                    make("stage strips slim add", &static_layout, vs, "fs_stage_add_slim", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: add, alpha: keep })),
                    make("stage strips slim shade", &static_layout, vs, "fs_stage_shade_slim", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: shade, alpha: keep })),
                    make(
                        "stage strips slim blend",
                        &static_layout,
                        vs,
                        "fs_stage_blend_slim",
                        &static_vb,
                        false,
                        LessEqual,
                        tri,
                        Some(wgpu::BlendState { color: wgpu::BlendState::ALPHA_BLENDING.color, alpha: keep }),
                    ),
                    make("static fringe slim", &static_layout, vs, "fs_static_fringe_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: blend.color, alpha: keep_alpha })),
                ]);
            }
            stage_blends.extend([
                make("sky strips slim add", &sky_layout, "vs_sky_slim", "fs_stage_add_slim", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: add, alpha: keep })),
                make("sky strips slim shade", &sky_layout, "vs_sky_slim", "fs_stage_shade_slim", &static_vb, false, LessEqual, tri, Some(wgpu::BlendState { color: shade, alpha: keep })),
                make(
                    "sky strips slim blend",
                    &sky_layout,
                    "vs_sky_slim",
                    "fs_stage_blend_slim",
                    &static_vb,
                    false,
                    LessEqual,
                    tri,
                    Some(wgpu::BlendState { color: wgpu::BlendState::ALPHA_BLENDING.color, alpha: keep }),
                ),
            ]);
            let shadow_pipeline = make("shadows", &skinned_layout, "vs_shadow", "fs_shadow", &skin_vb, false, Less, tri, None);
            let shadow_pipeline_slim = make("shadows slim", &skinned_layout, "vs_shadow_slim", "fs_shadow_slim", &skin_vb, false, Less, tri, None);
            // the frame times a fragment's factor (the floor's shadow, the blobs)
            let times = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::Src, operation: wgpu::BlendOperation::Add };
            // the floor again over itself (a hair nearer), its depth written: a strip on the same face (Jin-A's gloss,
            // the wall's reflection in the floor) does not take the factor again, the floor darkened once
            // (x 1 - alpha) as on the PS2
            let floor_shadow_pipeline = make("floor shadow", &static_layout, "vs_floor_shadow", "fs_floor_shadow", &static_vb, true, Less, tri, Some(wgpu::BlendState { color: times, alpha: keep }));
            // blobs: the frame times the fragment's factor
            let blob_pipeline = make("blob shadows", &static_layout, "vs_world", "fs_blob", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: times, alpha: keep }));
            let particle_alpha_slim = make("particles alpha slim", &static_layout, "vs_particle_slim", "fs_particle_alpha_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState::ALPHA_BLENDING));
            let particle_add_slim =
                make("particles add slim", &static_layout, "vs_particle_slim", "fs_particle_add_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: add, alpha: keep }));
            let soft_alpha_slim =
                make("particles soft alpha slim", &static_layout, "vs_particle_slim", "fs_particle_soft_alpha_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState::ALPHA_BLENDING));
            let soft_add_slim =
                make("particles soft add slim", &static_layout, "vs_particle_slim", "fs_particle_soft_add_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: add, alpha: keep }));
            let floor_shadow_pipeline_slim =
                make("floor shadow slim", &static_layout, "vs_floor_shadow_slim", "fs_floor_shadow_slim", &static_vb, true, Less, tri, Some(wgpu::BlendState { color: times, alpha: keep }));
            let blob_pipeline_slim = make("blob shadows slim", &static_layout, "vs_world_slim", "fs_blob_slim", &static_vb, false, Less, tri, Some(wgpu::BlendState { color: times, alpha: keep }));
            // anti-aliased: the picture so far (with the HUD drawn under the fighters) back into the samples
            let reload = create_render_pipeline_counted(
                device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some("reload"),
                    layout: Some(&reload_layout),
                    vertex: wgpu::VertexState { module: &blit_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    primitive: Default::default(),
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: DEPTH,
                        depth_write_enabled: Some(false),
                        depth_compare: Some(Always),
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                    fragment: Some(wgpu::FragmentState {
                        module: &blit_shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    multiview_mask: None,
                    cache: None,
                },
                "reload",
                &pipe_counts,
            );
            Pipes {
                skinned_pipeline,
                skinned_blend_pipelines,
                skinned_pipeline_ttt_fast,
                skinned_blend_pipelines_ttt_fast,
                skinned_pipeline_light_fast,
                skinned_blend_pipelines_light_fast,
                skinned_pipeline_slim,
                skinned_blend_pipelines_slim,
                skinned_pipeline_slim_light_fast,
                skinned_pipeline_slim_zero_skip,
                skinned_blend_pipelines_slim_zero_skip,
                skinned_pipeline_slim_light_fast_zero_skip,
                skinned_blend_pipelines_slim_light_fast_zero_skip,
                skinned_blend_pipelines_slim_light_fast,
                shadow_pipeline,
                shadow_pipeline_slim,
                floor_shadow_pipeline,
                blob_pipeline,
                static_pipeline,
                static_z_pipeline,
                static_fringe_pipeline,
                static_pipeline_slim,
                static_z_pipeline_slim,
                sky_pipeline,
                sky_depth_pipeline,
                stage_blends,
                backdrop_pipeline,
                negative_pipeline,
                sky_pipeline_slim,
                sky_depth_pipeline_slim,
                backdrop_pipeline_slim,
                negative_pipeline_slim,
                line_pipeline,
                particle_alpha,
                particle_add,
                soft_alpha,
                soft_add,
                particle_alpha_slim,
                particle_add_slim,
                soft_alpha_slim,
                soft_add_slim,
                floor_shadow_pipeline_slim,
                blob_pipeline_slim,
                reload,
            }
        };
        // (the frame's linear colour; its sRGB bytes where it has a plain view, else the same)
        let plain = config.format.remove_srgb_suffix();
        let gamma = if plain == config.format || config.view_formats.contains(&plain) { plain } else { frame_format };
        // (round 21: the pipeline compile is a constant-cost ANR candidate — a large WGSL module
        // across dozens of pipelines is slow on a Mali driver — so it runs inside a named phase)
        let pipes = watchdog::scope("make-pipes", || [make_pipes(frame_format, 1, false), make_pipes(gamma, 1, false)]);
        let add = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        let keep = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        // Ledger 149: the glow post pipelines compile on the first glow
        // frame (in `glow_target`), not at startup — strict skip when glow
        // is off / never eligible.
        let make_glow_pipelines = move || {
            // Ledger 160: when gamma == frame_format the two add pipelines
            // would be descriptor-identical — compile one, clone the handle.
            let add0 = post("fs_glow", frame_format, Some(wgpu::BlendState { color: add, alpha: keep }));
            let add1 = if gamma == frame_format { add0.clone() } else { post("fs_glow", gamma, Some(wgpu::BlendState { color: add, alpha: keep })) };
            GlowPipelines { blur: ["fs_blur_x", "fs_blur_y"].map(|fs| post(fs, GLOW, None)), add: [add0, add1] }
        };
        // the anti-aliasing the scene's formats can have (and resolve)
        let samples_ok = |n: u32| {
            let ok = |f: wgpu::TextureFormat, resolve: bool| {
                let fl = adapter.get_texture_format_features(f).flags;
                fl.sample_count_supported(n) && (!resolve || fl.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE))
            };
            (n == 4 || device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)) && ok(frame_format, true) && ok(gamma, true) && ok(DEPTH, false)
        };
        let msaa_ok = [1, 2, 4].into_iter().filter(|&n| n == 1 || samples_ok(n)).collect();
        Ok(Self {
            instance,
            surface,
            offscreen,
            device,
            queue,
            config,
            frame_format,
            depth,
            globals,
            stage_arrays,
            globals_group,
            texture_layout,
            bones_layout,
            spin_layout,
            spin_identity_group,
            sampler,
            sampler_filtered,
            sampler_smooth,
            sampler_tiled,
            sampler_aniso,
            sampler_clamped,
            sampler_mip,
            blit_nearest,
            blit_linear,
            blit_pipeline,
            glow_pipelines: None,
            make_glow_pipelines: Box::new(make_glow_pipelines),
            glow_pipes: None,
            glow: None,
            settings_applied: false,
            settings: RenderSettings::default(),
            toggles: Default::default(),
            strip_batches: Default::default(),
            mega_strip_batches: Default::default(),
            evidence: Default::default(),
            screen_evidence_frames: 0,
            #[cfg(test)]
            separate_stage_strips_for_test: false,
            profiler: None,
            gpu_timestamps,
            watchdog,
            last_calls: diag::CallBreakdown::default(),
            last_would_cull: (0, 0),
            submit_split: SubmitSplit::default(),
            gap_probe: diag::FrameGapProbe::default(),
            last_frame_end: None,
            okm1_frame: 0,
            okm1_pending: Vec::new(),
            okm1_gen: 0,
            okm1_armed: false,
            okm1_counters: diag::Okm1Counters::default(),
            okm1_counters_logged: diag::Okm1Counters::default(),
            okm1_prev_t1: None,
            globals_sentinel_pending: None,
            globals_sentinel_done: false,
            prep_visible_split: PrepVisibleSplit::default(),
            strip_cull_split: StripCullSplit::default(),
            shadow_scissor_split: ShadowScissorSplit::default(),
            last_would_cull_batches: (0, 0),
            last_floor_shadow_batches: (0, 0),
            scene: None,
            pipes,
            make_pipes: Box::new(make_pipes),
            pipes_deriv_safe: false,
            msaa_ok,
            motion: (0, 1.0),
            motion_camera: None,
            shadow_map,
            shadow_depth,
            shadow_map_group,
            shadow_map_pipelines,
            shadow_map_pipelines_slim,
            shadow_picture_key: None,
            shadow_picture_probe: ShadowPictureProbe::default(),
            alternate_shadows: AlternateShadows::default(),
            render_scale_probe: diag::RenderScaleProbe::default(),
            blobs: Vec::new(),
            sort_scratch: Default::default(),
            sort_indices: Vec::new(),
            sky_uploads: Default::default(),
            sky_staging: None,
            sky_unsubmitted: false,
            anim: Default::default(),
            anim_staging: None,
            bone_anim: Default::default(),
            bone_staging: None,
            counts: Default::default(),
            pipeline_counts,
            shader_module_counts,
            #[cfg(not(target_arch = "wasm32"))]
            probe: None,
            #[cfg(not(target_arch = "wasm32"))]
            sort_skip_log: None,
            visible: Vec::new(),
            early_scratch: Vec::new(),
            visible_cache: std::cell::Cell::new(None),
            scratch: Default::default(),
            backdrop: Vec::new(),
            negative: None,
            previous: None,
            white: None,
            adapter_name,
            device_type: info.device_type,
            capture_next: false,
            captured: None,
            clear: wgpu::Color { r: 0.06, g: 0.067, b: 0.085, a: 1.0 },
        }
        .with_white())
    }

    fn with_white(mut self) -> Self {
        self.white = Some(self.texture(1, 1, &[255; 4]));
        self
    }

    /// Renderer `create_bind_group` calls after construction go here
    /// (ledger 112): timed only with probe + profiler (non-wasm).
    fn create_bind_group_counted(&self, desc: &wgpu::BindGroupDescriptor<'_>) -> wgpu::BindGroup {
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = (self.toggles.bind_group_create_probe && self.profiler.is_some()).then(std::time::Instant::now);
        let group = self.device.create_bind_group(desc);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t0) = t0 {
            let us = t0.elapsed().as_micros() as u64;
            let c = &self.counts;
            c.bg_creates.fetch_add(1, Relaxed);
            c.bg_total_us.fetch_add(us, Relaxed);
            c.bg_max_us.fetch_max(us, Relaxed);
        }
        group
    }

    fn bind(&self, view: &wgpu::TextureView, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
        self.create_bind_group_counted(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) }],
        })
    }

    /// Change how frames are drawn: the render scale, vsync (the surface reconfigured), the texture filter.
    pub fn set_settings(&mut self, s: RenderSettings) {
        let msaa = self.msaa_ok.iter().copied().filter(|&n| n <= s.msaa).max().unwrap_or(1);
        let s = RenderSettings { scale: s.scale.clamp(0.1, 4.0), msaa, ..s };
        if s.msaa != self.settings.msaa {
            // Ledger 158: build-then-swap with the frame flag snapshot.
            let deriv_safe = self.toggles.adreno_deriv_safe;
            let pipes = [(self.make_pipes)(self.frame_format, msaa, deriv_safe), (self.make_pipes)(self.overlay_format(), msaa, deriv_safe)];
            self.pipes = pipes;
            self.pipes_deriv_safe = deriv_safe;
        }
        if s.soft_shadows != self.settings.soft_shadows {
            let side = shadow_side(self.device_type, s.soft_shadows);
            (self.shadow_map, self.shadow_map_group, self.shadow_depth) = shadow_picture(&self.device, &self.texture_layout, &self.sampler_smooth, side);
            self.shadow_picture_key = None;
        }
        if s.vsync != self.settings.vsync {
            self.config.present_mode = present_mode_for(s.vsync, self.toggles.present_no_vsync);
            if let Some(surface) = &self.surface {
                surface.configure(&self.device, &self.config);
            }
        }
        if (s.scale - self.settings.scale).abs() > 1e-6 {
            log::info!("render-scale: scale={} window={}x{}", s.scale, self.config.width, self.config.height);
        }
        // Ledger 160: prewarm glow on a post-startup enable (menu toggle);
        // the first call applies saved settings — strict skip at startup.
        if self.settings_applied && s.glow && !self.settings.glow {
            self.ensure_glow_pipelines();
        }
        self.settings_applied = true;
        self.settings = s;
        self.log_evidence_settings("set_settings");
        self.observe_render_scale("set_settings");
    }

    /// Ledger 101 probe hook: scene size mirrors `scene_target`'s formula.
    fn observe_render_scale(&mut self, context: &str) {
        if !self.toggles.render_scale_probe {
            return;
        }
        let scale = self.settings.scale;
        let max = self.max_texture();
        let scene = [((self.config.width as f32 * scale).round() as u32).clamp(1, max), ((self.config.height as f32 * scale).round() as u32).clamp(1, max)];
        if let Some(line) = self.render_scale_probe.observe(scale, [self.config.width, self.config.height], scene, context) {
            log::info!("{line}");
        }
    }

    /// Ledger 139: one settings line for the evidence capture.
    fn log_evidence_settings(&self, context: &str) {
        if self.toggles.evidence_probe {
            let s = &self.settings;
            log::info!(
                "evidence-settings: {context} scale={} msaa={} window={}x{} mipmaps={} smooth={} glow={} soft_shadows={} frame_format={:?} depth_format={:?}",
                s.scale,
                s.msaa,
                self.config.width,
                self.config.height,
                s.mipmaps,
                s.smooth_textures,
                s.glow,
                s.soft_shadows,
                self.frame_format,
                DEPTH
            );
        }
    }

    /// Passes to skip for a device bisect run ([`diag::PassToggles`]): default skips nothing.
    pub fn set_toggles(&mut self, toggles: diag::PassToggles) {
        if self.toggles.shadow_picture_probe != toggles.shadow_picture_probe {
            self.shadow_picture_probe = ShadowPictureProbe::default();
        }
        if self.toggles.alternate_shadows != toggles.alternate_shadows {
            self.alternate_shadows.reset();
        }
        if self.toggles.present_no_vsync != toggles.present_no_vsync {
            self.config.present_mode = present_mode_for(self.settings.vsync, toggles.present_no_vsync);
            if let Some(surface) = &self.surface {
                surface.configure(&self.device, &self.config);
            }
        }
        let probe_was = self.toggles.render_scale_probe;
        // Ledger 147/158: derivative-safe shaders are an override
        // constant, so flipping the toggle rebuilds every 3D pipeline
        // set once. Build-then-swap: replacements are built into locals
        // with the new flag snapshot first; only then are pipes,
        // glow_pipes and pipes_deriv_safe swapped together. A panic /
        // device error mid-build therefore reverts cleanly — old pipes,
        // old glow pipes and the old flag stay live and consistent, and
        // self.toggles (assigned below) still holds the old value, so a
        // later set_toggles retries the flip. BLIT/glow post pipelines
        // are deliberately NOT rebuilt: BLIT_WGSL declares no override
        // and samples explicit LOD 0 (ledger 157, asserted in tests).
        if self.toggles.adreno_deriv_safe != toggles.adreno_deriv_safe {
            let deriv_safe = toggles.adreno_deriv_safe;
            let pipes = [(self.make_pipes)(self.frame_format, self.settings.msaa, deriv_safe), (self.make_pipes)(self.overlay_format(), self.settings.msaa, deriv_safe)];
            let glow_pipes = self.glow_pipes.as_ref().map(|_| (self.make_pipes)(GLOW, 1, deriv_safe));
            self.pipes = pipes;
            if glow_pipes.is_some() {
                self.glow_pipes = glow_pipes;
            }
            self.pipes_deriv_safe = deriv_safe;
            log::info!("adreno_deriv_safe={} (pipelines rebuilt)", deriv_safe);
        }
        if toggles.globals_sentinel && !self.toggles.globals_sentinel {
            self.globals_sentinel_done = false;
        }
        self.toggles = toggles;
        // Ledger 156: prove the applied state in the log. Requested
        // words are logged by the app; this is the effective
        // snapshot the renderer will actually draw with, including
        // explicit off states (config X vs no config).
        log::info!("{}", self.toggles.effective_line());
        self.arm_egui_submit_probe();
        self.arm_okm1_probe();
        // Ledger 110: mirror the cpu-poll probe into a live profiler
        // (set_profiler does the same for the toggles-first order the
        // app uses at startup).
        if let Some(profiler) = self.profiler.as_mut() {
            profiler.set_poll_probe(self.toggles.cpu_poll_probe);
        }
        if self.toggles.render_scale_probe != probe_was {
            self.render_scale_probe = diag::RenderScaleProbe::new(self.toggles.render_scale_probe);
            self.observe_render_scale("init (toggles)");
        }
    }

    /// Select the old two-pass implementation only for an image-equivalence test.
    #[cfg(test)]
    pub(crate) fn separate_stage_strips_for_test(&mut self, separate: bool) {
        self.separate_stage_strips_for_test = separate;
    }

    /// Whether the frame profiler is on (round 28: the app's step statistics record and
    /// log only while it is, alongside the frame profile).
    pub fn profiling(&self) -> bool {
        self.profiler.is_some()
    }

    /// Merge a stage's batchable statics into per-material, per-tile batches (round 13, from
    /// Claude's code reply #3). Only pass meshes for which [`static_batch::batchable`] is true
    /// — and never a floor-cell mesh (its vertices are moved by whole windows, so a batch's
    /// bounds would misjudge it). The returned batches own their GPU buffers; the per-mesh
    /// [`StaticMesh`]es stay for the floor-shadow and glow passes. An error (a bad limit, a
    /// misaligned mesh) means: draw per-mesh, the stage still loads.
    /// `ordered`/`input_statics`/`num_statics` are round 32's ordered planner: see
    /// [`batched_statics::BatchedStatics::build`].
    #[allow(clippy::too_many_arguments)]
    pub fn build_batches(
        &self,
        inputs: &[batched_statics::BatchInput<'_>],
        limits: static_batch::BatchLimits,
        check_hazards: bool,
        ordered: bool,
        input_statics: &[usize],
        num_statics: usize,
    ) -> Result<batched_statics::BatchedStatics, static_batch::BatchError> {
        batched_statics::BatchedStatics::build(&self.device, inputs, limits, check_hazards, ordered, input_statics, num_statics)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_batches_with_extent(
        &self,
        inputs: &[batched_statics::BatchInput<'_>],
        limits: static_batch::BatchLimits,
        check_hazards: bool,
        ordered: bool,
        input_statics: &[usize],
        num_statics: usize,
        max_extent: Option<f32>,
    ) -> Result<batched_statics::BatchedStatics, static_batch::BatchError> {
        batched_statics::BatchedStatics::build_with_extent(&self.device, inputs, limits, check_hazards, ordered, input_statics, num_statics, max_extent)
    }

    /// Prepare stable, same-texture/same-blend runs for the strips pass. Source arrays align
    /// with `statics`; unsupported or malformed runs remain on the ordinary per-mesh path.
    /// The returned savings are the maximum per-frame reduction when every run member survives
    /// the existing per-mesh culls.
    pub fn build_strip_batches(&self, statics: &[StaticMesh], sky: &[StaticMesh], source_vertices: &[Vec<StaticVertex>], source_indices: &[&[u32]]) -> strip_batch::StripBatchStats {
        if self.toggles.evidence_probe {
            // blend census at the one point blends are final
            let mut blends = [0u64; 6];
            let mut blend_tris = [0u64; 6];
            for m in statics.iter().chain(sky) {
                let b = usize::from(m.blend.min(5));
                blends[b] += 1;
                blend_tris[b] += u64::from(m.count / 3);
            }
            log::info!("evidence-blends: meshes_by_blend[0..5]={blends:?} tris_by_blend={blend_tris:?} statics={} sky={}", statics.len(), sky.len());
            log::info!("{}", self.evidence.borrow().summary());
            *self.evidence.borrow_mut() = diag::EvidenceProbe::default();
            self.log_evidence_settings("stage-load");
        }
        let (batches, stats) = strip_batch::build(&self.device, statics, sky, source_vertices, source_indices);
        *self.strip_batches.borrow_mut() = batches;
        // Ledger 116: mega buffers only when opted in at stage load;
        // enabling later leaves this empty and the draw loop falls
        // back to the exact legacy path.
        if self.toggles.strip_mega_batches {
            let (mega, mega_stats) = strip_batch::build_mega(&self.device, statics, sky, source_vertices, source_indices);
            log::info!("{}", mega_stats.summary(true));
            *self.mega_strip_batches.borrow_mut() = mega;
        } else {
            log::info!("{}", strip_batch::MegaStripStats::default().summary(false));
            self.mega_strip_batches.borrow_mut().clear();
        }
        stats
    }

    /// Release the previous scene's cached strip buffers before loading a new stage.
    pub fn clear_strip_batches(&self) {
        self.strip_batches.borrow_mut().clear();
        self.mega_strip_batches.borrow_mut().clear();
    }

    /// Ledger 162: the one arm writer for the egui submit probe.
    /// `set_toggles` and `set_profiler` both funnel here so the arm
    /// condition can never diverge by call order: non-wasm only
    /// (the app paint path has no `Instant` on wasm), `submit_probe`
    /// toggle on, and a profiler present to drain/report. The diag
    /// setter edge-triggers a counter reset on arming.
    /// Ledger 163: the one arm writer for OKM1 (same funnel rule
    /// as egui, ledger 162): non-wasm + toggle + profiler.
    fn arm_okm1_probe(&self) {
        diag::set_okm1_probe(!cfg!(target_arch = "wasm32") && self.toggles.okm1_probe && self.profiler.is_some());
    }

    fn arm_egui_submit_probe(&self) {
        diag::set_egui_submit_probe(!cfg!(target_arch = "wasm32") && self.toggles.submit_probe && self.profiler.is_some());
    }

    /// Per-phase timings for a device bisect run, reported every `every` frames
    /// ([`diag::FrameProfiler`]).
    pub fn set_profiler(&mut self, every: u32) {
        let mut profiler = diag::FrameProfiler::new(every);
        profiler.set_poll_probe(self.toggles.cpu_poll_probe);
        self.profiler = Some(profiler);
        self.arm_egui_submit_probe();
        self.arm_okm1_probe();
        self.shadow_picture_probe = ShadowPictureProbe::default();
    }

    /// A phase mark for a device bisect run (no-op unless the profiler is on).
    /// The app marks its own phases ("step", "draw") around the renderer's
    /// ("prep", "stage", ...), so a report splits the frame into logic work
    /// and render work; a phase never marked simply does not appear.
    pub fn mark_phase(&mut self, name: &'static str) {
        diag::mark(&mut self.profiler, name);
    }

    /// The scene's target for the render scale and the anti-aliasing drawn in `format` (None at 1 without: the frame
    /// itself), made or remade for its size.
    fn scene_target(&mut self, format: wgpu::TextureFormat) -> Option<&SceneTarget> {
        let (scale, samples) = (self.settings.scale, self.settings.msaa);
        if (scale - 1.0).abs() < 1e-3 && samples == 1 {
            self.scene = None;
            return None;
        }
        let max = self.max_texture();
        let size = [((self.config.width as f32 * scale).round() as u32).clamp(1, max), ((self.config.height as f32 * scale).round() as u32).clamp(1, max)];
        if self.scene.as_ref().is_none_or(|t| t.size != size) {
            log::info!("render-scale: scale={scale} scene={}x{} window={}x{} msaa={samples}", size[0], size[1], self.config.width, self.config.height);
            let overlay = [self.overlay_format()];
            let views: &[wgpu::TextureFormat] = if overlay[0] != self.frame_format { &overlay } else { &[] };
            let colour = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene"),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.frame_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: views,
            });
            let depth = self
                .device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("scene depth"),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: DEPTH,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            // a lower resolution shows its pixels (nearest); a higher one is averaged down (linear)
            let sampler = if scale <= 1.0 { &self.blit_nearest } else { &self.blit_linear };
            let group = self.bind(&colour.create_view(&Default::default()), sampler);
            let reload = [colour.create_view(&Default::default()), colour.create_view(&wgpu::TextureViewDescriptor { format: Some(overlay[0]), ..Default::default() })]
                .map(|v| self.bind(&v, &self.blit_nearest));
            self.scene = Some(SceneTarget { size, colour, depth, group, msaa: None, reload });
        }
        let t = self.scene.as_mut()?;
        if samples == 1 {
            t.msaa = None;
        } else if t.msaa.as_ref().is_none_or(|m| m.0 != samples || m.1 != format) {
            let make = |label, format| {
                self.device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d { width: t.size[0], height: t.size[1], depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: samples,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            t.msaa = Some((samples, format, make("scene samples", format), make("scene samples depth", DEPTH)));
        }
        self.scene.as_ref()
    }

    /// The glow's pipelines and targets, made or remade for its size.
    /// Ledger 160: compile the glow pipelines once (post + 3D pipes).
    /// Called from `glow_target` on the first glow frame, and prewarmed
    /// from `set_settings` on a post-startup glow enable so the ~103
    /// compiles land in the menu, not mid-gameplay.
    fn ensure_glow_pipelines(&mut self) {
        if self.glow_pipelines.is_none() {
            // Ledger 149: blur/add pipelines compile here, first glow frame.
            self.glow_pipelines = Some(watchdog::scope("make-glow-post", || (self.make_glow_pipelines)()));
        }
        if self.glow_pipes.is_none() {
            // (round 21: the glow's pipelines compile on the first glow frame — a named phase)
            let deriv_safe = self.toggles.adreno_deriv_safe;
            self.glow_pipes = Some(watchdog::scope("make-pipes-glow", || (self.make_pipes)(GLOW, 1, deriv_safe)));
        }
    }

    fn glow_target(&mut self, size: [u32; 2]) {
        self.ensure_glow_pipelines();
        if self.glow.as_ref().is_some_and(|g| g.size == size) {
            return;
        }
        let make = |format, usage| {
            self.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("glow"),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let views = [(); 2].map(|_| make(GLOW, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING));
        let groups = [0, 1].map(|k| self.bind(&views[k], &self.blit_linear));
        let depth = make(DEPTH, wgpu::TextureUsages::RENDER_ATTACHMENT);
        self.glow = Some(Glow { size, views, groups, depth });
    }

    /// The GPU's largest texture side: frames and the 3D scene's target are at most this.
    pub fn max_texture(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        // (a window larger than the GPU's textures: the frame at the limit, stretched)
        let (width, height) = (width.min(self.max_texture()), height.min(self.max_texture()));
        self.config.width = width;
        self.config.height = height;
        if let Some(s) = &self.surface {
            s.configure(&self.device, &self.config);
        }
        // (round 18: kept at the window size even with a surface — see the field's doc)
        self.offscreen = Some(make_offscreen(&self.device, &self.config));
        self.depth = make_depth(&self.device, &self.config);
        self.observe_render_scale("resize");
    }

    /// The window's surface dropped (None: Android took the window away, the app in the background; draw nothing
    /// meanwhile) or made again for its new window, at its size. The GPU's resources stay.
    pub fn set_surface(&mut self, target: Option<wgpu::SurfaceTarget<'static>>, width: u32, height: u32) -> Result<()> {
        self.surface = None;
        if let Some(t) = target {
            self.surface = Some(self.instance.create_surface(t)?);
            self.resize(width, height);
        }
        Ok(())
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Colour format an [`Overlay`] renders into: the frame's format without sRGB encoding (UI libraries
    /// such as egui blend in gamma space).
    pub fn overlay_format(&self) -> wgpu::TextureFormat {
        let plain = self.config.format.remove_srgb_suffix();
        if plain == self.config.format || self.config.view_formats.contains(&plain) {
            plain
        } else {
            self.config.format
        }
    }

    pub fn size(&self) -> [u32; 2] {
        [self.config.width, self.config.height]
    }

    /// GPU name and backend.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// The GPU's kind (discrete, integrated, software; `Other` in a browser).
    pub fn device_type(&self) -> wgpu::DeviceType {
        self.device_type
    }

    /// Copy the next window frame back; collect it with [`Renderer::take_capture`].
    pub fn request_capture(&mut self) {
        self.capture_next = true;
    }

    pub fn take_capture(&mut self) -> Option<Result<Image>> {
        self.captured.take()
    }

    pub fn aspect(&self) -> f32 {
        self.config.width as f32 / self.config.height as f32
    }

    /// Upload an RGBA8 texture (sRGB colours, alpha 0 = transparent texel).
    pub fn texture(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        self.upload(width, height, rgba, [&self.sampler, &self.sampler_smooth, &self.sampler_aniso[0]], 0)
    }

    /// Upload an RGBA8 texture whose texels are filtered (linear, no mipmaps) whatever the setting, but the enhanced
    /// look's: as the PS2 draws Tekken Tag's fighters.
    pub fn texture_smooth(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        self.upload(width, height, rgba, [&self.sampler_smooth, &self.sampler_smooth, &self.sampler_aniso[0]], 0)
    }

    /// Upload an RGBA8 texture that tiles both ways, its texels filtered (linear, no mipmaps) whatever the setting, but
    /// the enhanced look's: as the PS2 draws Tekken Tag's arenas.
    pub fn texture_smooth_tiled(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        self.upload(width, height, rgba, [&self.sampler_tiled[1], &self.sampler_tiled[1], &self.sampler_aniso[1]], 1)
    }

    /// Upload an RGBA8 texture clamped both ways, its texels filtered (linear, no mipmaps) whatever the setting, but
    /// the enhanced look's: Tekken Tag's arena pictures the GS clamps (CLAMP REGION_CLAMP).
    pub fn texture_smooth_clamped(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        self.upload(width, height, rgba, [&self.sampler_clamped[0], &self.sampler_clamped[0], &self.sampler_clamped[1]], 2)
    }

    /// Upload an RGBA8 texture that tiles both ways, its texels sharp (or smooth by the setting).
    pub fn texture_tiled(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        self.upload(width, height, rgba, [&self.sampler_tiled[0], &self.sampler_tiled[1], &self.sampler_aniso[1]], 1)
    }

    /// The renderer's own `encoder.finish()` calls go through here
    /// (ledger 108): with `finish_probe` + profiler on (non-wasm) it
    /// times the finish call itself into atomics; otherwise exactly
    /// the plain finish, no clock read.
    fn finish_counted(&self, enc: wgpu::CommandEncoder) -> wgpu::CommandBuffer {
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = (self.toggles.finish_probe && self.profiler.is_some()).then(std::time::Instant::now);
        let buffer = enc.finish();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t0) = t0 {
            let us = t0.elapsed().as_micros() as u64;
            let c = &self.counts;
            c.fin_finishes.fetch_add(1, Relaxed);
            c.fin_total_us.fetch_add(us, Relaxed);
            c.fin_max_us.fetch_max(us, Relaxed);
        }
        buffer
    }

    /// The renderer's own `queue.submit` calls go through here
    /// (ledger 107): with `submit_probe` + profiler on (non-wasm) it
    /// times the submit call itself (encoder finish already done by
    /// the caller) into atomics; otherwise exactly the plain submit,
    /// no clock read. The egui overlay's extra submit lives in the
    /// app and is not counted.
    fn submit_counted(&self, buffers: impl IntoIterator<Item = wgpu::CommandBuffer>) {
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = (self.toggles.submit_probe && self.profiler.is_some()).then(std::time::Instant::now);
        #[cfg(not(target_arch = "wasm32"))]
        let mut n = 0u64;
        #[cfg(not(target_arch = "wasm32"))]
        let buffers = buffers.into_iter().inspect(|_| n += 1);
        self.queue.submit(buffers);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t0) = t0 {
            let us = t0.elapsed().as_micros() as u64;
            let c = &self.counts;
            c.sub_submits.fetch_add(1, Relaxed);
            c.sub_buffers.fetch_add(n, Relaxed);
            if n == 0 {
                c.sub_empty.fetch_add(1, Relaxed);
            }
            c.sub_total_us.fetch_add(us, Relaxed);
            c.sub_max_us.fetch_max(us, Relaxed);
            c.sub_hist[diag::submit_hist_bucket(us)].fetch_add(1, Relaxed);
        }
    }

    /// Every `queue.write_texture` goes through here (ledger 106): with
    /// `texture_upload_probe` + profiler on (non-wasm) it times the call
    /// and records bytes/dimensions into atomics; otherwise exactly the
    /// plain write, no clock read.
    fn write_texture_counted(&self, info: wgpu::TexelCopyTextureInfo<'_>, data: &[u8], layout: wgpu::TexelCopyBufferLayout, size: wgpu::Extent3d) {
        #[cfg(not(target_arch = "wasm32"))]
        let t0 = (self.toggles.texture_upload_probe && self.profiler.is_some()).then(std::time::Instant::now);
        self.queue.write_texture(info, data, layout, size);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t0) = t0 {
            let us = t0.elapsed().as_micros() as u64;
            let c = &self.counts;
            c.tex_uploads.fetch_add(1, Relaxed);
            c.tex_bytes.fetch_add(data.len() as u64, Relaxed);
            c.tex_max_bytes.fetch_max(data.len() as u64, Relaxed);
            c.tex_max_width.fetch_max(u64::from(size.width), Relaxed);
            c.tex_max_height.fetch_max(u64::from(size.height), Relaxed);
            c.tex_total_us.fetch_add(us, Relaxed);
            c.tex_max_us.fetch_max(us, Relaxed);
        }
    }

    fn upload(&self, width: u32, height: u32, rgba: &[u8], [sharp, smooth, filtered]: [&wgpu::Sampler; 3], mip_variant: usize) -> Arc<Texture> {
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        // (the levels by the setting when it is made; one for a texel)
        // ledger 146: texture_mips generates the chain whatever the setting
        let levels = mip_levels_for(width, height, self.settings.mipmaps || self.toggles.texture_mips);
        // ledger 146: sample the chain trilinear/aniso-1, not 16x aniso
        let filtered = if self.toggles.texture_mips { &self.sampler_mip[mip_variant] } else { filtered };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
        });
        self.write_texture_counted(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Default::default(), aspect: Default::default() },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * width), rows_per_image: Some(height) },
            size,
        );
        // (sharp and smooth: the texels alone, as the original's)
        let view = tex.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });
        let bind_group = self.bind(&view, sharp);
        let bind_group_smooth = self.bind(&view, smooth);
        let bind_group_filtered = self.bind(&tex.create_view(&Default::default()), filtered);
        let plain = wgpu::TextureViewDescriptor { format: Some(wgpu::TextureFormat::Rgba8Unorm), mip_level_count: Some(1), ..Default::default() };
        let plain_view = tex.create_view(&plain);
        let bind_group_plain = self.bind(&plain_view, sharp);
        let bind_group_plain_smooth = self.bind(&plain_view, smooth);
        let plain_full = wgpu::TextureViewDescriptor { format: Some(wgpu::TextureFormat::Rgba8Unorm), ..Default::default() };
        let bind_group_plain_filtered = self.bind(&tex.create_view(&plain_full), filtered);
        if self.toggles.evidence_probe {
            self.evidence.borrow_mut().record_texture(width, height, rgba, levels);
        }
        if levels > 1 {
            self.count_mip_gen(width, height, levels);
        }
        let texels = (levels > 1).then(|| std::sync::Mutex::new(rgba.to_vec()));
        let texture = Texture { bind_group, bind_group_smooth, bind_group_filtered, bind_group_plain, bind_group_plain_smooth, bind_group_plain_filtered, texture: tex, texels };
        self.write_mips(&texture, rgba);
        Arc::new(texture)
    }

    /// A mipmapped texture's levels from its texels ([`halve`]).
    fn write_mips(&self, texture: &Texture, rgba: &[u8]) {
        let (mut w, mut h) = (texture.texture.width(), texture.texture.height());
        let mut px = rgba.to_vec();
        for level in 1..texture.texture.mip_level_count() {
            let Some((nw, nh, out)) = halve(w, h, &px) else { return };
            self.write_texture_counted(
                wgpu::TexelCopyTextureInfo { texture: &texture.texture, mip_level: level, origin: Default::default(), aspect: Default::default() },
                &out,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * nw), rows_per_image: Some(nh) },
                wgpu::Extent3d { width: nw, height: nh, depth_or_array_layers: 1 },
            );
            (w, h, px) = (nw, nh, out);
        }
    }

    /// Ledger 146 counters, both upload paths: one texture, its levels,
    /// the extra levels' texel bytes.
    fn count_mip_gen(&self, width: u32, height: u32, levels: u32) {
        self.counts.mip_gen_textures.fetch_add(1, Relaxed);
        self.counts.mip_gen_levels.fetch_add(u64::from(levels), Relaxed);
        self.counts.mip_gen_bytes.fetch_add(mip_extra_bytes(width, height, levels), Relaxed);
    }

    /// Upload an RGBA8 texture for linear filtering, tiling both ways, with
    /// mipmaps (box-filtered on the CPU) only under the mipmaps setting or
    /// the ledger-146 texture_mips toggle — off, level 0 alone, so the A/B
    /// control generates no mips here either. Transparent texels keep their
    /// alpha; the mip levels average the opaque texels' colours so cut-outs
    /// do not darken at their edges.
    pub fn texture_filtered(&self, width: u32, height: u32, rgba: &[u8]) -> Arc<Texture> {
        let generate = self.settings.mipmaps || self.toggles.texture_mips;
        let target = filtered_mip_levels(width, height, generate);
        let mut levels = vec![(width, height, rgba.to_vec())];
        while (levels.len() as u32) < target {
            let Some((w, h, px)) = levels.last() else { break };
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            let mut out = vec![0u8; (nw * nh * 4) as usize];
            for y in 0..nh {
                for x in 0..nw {
                    let (mut c, mut a, mut n) = ([0u32; 3], 0u32, 0u32);
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let (sx, sy) = ((2 * x + dx).min(w - 1), (2 * y + dy).min(h - 1));
                        let i = ((sy * w + sx) * 4) as usize;
                        a += px[i + 3] as u32;
                        if px[i + 3] >= 128 {
                            n += 1;
                            for k in 0..3 {
                                c[k] += px[i + k] as u32;
                            }
                        }
                    }
                    let o = ((y * nw + x) * 4) as usize;
                    for k in 0..3 {
                        out[o + k] = c[k].checked_div(n).unwrap_or(0) as u8;
                    }
                    out[o + 3] = (a / 4) as u8;
                }
            }
            levels.push((nw, nh, out));
        }
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
        });
        for (level, (w, h, px)) in levels.iter().enumerate() {
            self.write_texture_counted(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level as u32, origin: Default::default(), aspect: Default::default() },
                px,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(*h) },
                wgpu::Extent3d { width: *w, height: *h, depth_or_array_layers: 1 },
            );
        }
        if self.toggles.evidence_probe {
            self.evidence.borrow_mut().record_texture(width, height, rgba, levels.len() as u32);
        }
        if levels.len() > 1 {
            self.count_mip_gen(width, height, levels.len() as u32);
        }
        let view = tex.create_view(&Default::default());
        let bind_group = self.bind(&view, &self.sampler_filtered);
        let bind_group_smooth = self.bind(&view, &self.sampler_filtered);
        let bind_group_filtered = self.bind(&view, &self.sampler_filtered);
        let plain_view = tex.create_view(&wgpu::TextureViewDescriptor { format: Some(wgpu::TextureFormat::Rgba8Unorm), ..Default::default() });
        let bind_group_plain = self.bind(&plain_view, &self.sampler_filtered);
        let bind_group_plain_smooth = self.bind(&plain_view, &self.sampler_filtered);
        let bind_group_plain_filtered = self.bind(&plain_view, &self.sampler_filtered);
        Arc::new(Texture { bind_group, bind_group_smooth, bind_group_filtered, bind_group_plain, bind_group_plain_smooth, bind_group_plain_filtered, texture: tex, texels: None })
    }

    /// Replace the texels of rectangle (x, y, w, h) of `texture` with `rgba` (RGBA8 rows): the face animation's
    /// copies and the channels' path. A mipmapped texture has its levels made again, once.
    pub fn update_texture(&self, texture: &Texture, rect: [u32; 4], rgba: &[u8]) {
        if self.update_texture_rect(texture, rect, rgba) {
            self.rebuild_mips(texture);
        }
    }

    /// `update_texture` without the mip rebuild: the rectangle goes to level 0 and into the texture's CPU texels now.
    /// True if the texture is mipmapped, so `rebuild_mips` must follow once the frame's last rectangle is in
    /// (round 29: the channels share one rebuild per texture per frame instead of one whole-texture
    /// rebuild per rectangle — the same final mips, since `write_mips` re-derives every level from the texels).
    pub fn update_texture_rect(&self, texture: &Texture, [x, y, w, h]: [u32; 4], rgba: &[u8]) -> bool {
        self.write_texture_counted(
            wgpu::TexelCopyTextureInfo { texture: &texture.texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: Default::default() },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.count(|c| {
            c.texture_rects.fetch_add(1, Relaxed);
        });
        // mipmapped: the rectangle into its texels (the levels are made again by `rebuild_mips`)
        let Some(Ok(mut texels)) = texture.texels.as_ref().map(|t| t.lock()) else { return false };
        let tw = texture.texture.width() as usize;
        for (row, line) in rgba.chunks_exact(4 * w as usize).take(h as usize).enumerate() {
            let at = ((y as usize + row) * tw + x as usize) * 4;
            if let Some(dest) = texels.get_mut(at..at + line.len()) {
                dest.copy_from_slice(line);
            }
        }
        true
    }

    /// The mip levels made again from the texture's CPU texels (all rectangles in so far).
    pub fn rebuild_mips(&self, texture: &Texture) {
        let Some(Ok(texels)) = texture.texels.as_ref().map(|t| t.lock()) else { return };
        self.count(|c| {
            c.mip_rebuilds.fetch_add(1, Relaxed);
            c.mip_levels.fetch_add(u64::from(texture.texture.mip_level_count()), Relaxed);
        });
        self.write_mips(texture, &texels);
    }

    /// A character's GPU model: `indices` from `blend_from` on are its blended primitives': multiplying ones to
    /// `layers[0]`, additive ones to `layers[1]`, then ordinary ones (`kumite_assets::Character::layers`).
    pub fn skinned(&self, vertices: &[SkinVertex], indices: &[u32], blend_from: usize, layers: [usize; 2], texture: Arc<Texture>) -> SkinnedModel {
        if self.toggles.skin_weight_probe {
            let mut probe = diag::SkinWeightProbe::default();
            probe.record(vertices);
            log::info!("{}", probe.summary());
        }
        if self.toggles.vertex_pack_probe {
            let mut probe = diag::VertexPackProbe::default();
            probe.record_skinned(vertices);
            log::info!("{}", probe.summary());
        }
        if self.toggles.index_width_probe {
            let mut probe = diag::IndexWidthProbe::default();
            probe.record(vertices.len(), indices);
            log::info!("{}", probe.summary("skinned"));
        }
        let vbuf = self.buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX);
        let ibuf = self.buffer(bytemuck::cast_slice(indices), wgpu::BufferUsages::INDEX);
        let bones = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bones"),
            size: (MAX_BONES * 64) as u64,
            usage: (if cfg!(target_arch = "wasm32") { wgpu::BufferUsages::UNIFORM } else { wgpu::BufferUsages::STORAGE }) | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bones_group = self.create_bind_group_counted(&wgpu::BindGroupDescriptor {
            label: Some("bones"),
            layout: &self.bones_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: bones.as_entire_binding() }],
        });
        let count = indices.len() as u32;
        let blend_from = (blend_from as u32).min(count);
        let layers = layers.map(|l| (l as u32).clamp(blend_from, count));
        SkinnedModel {
            vbuf,
            ibuf,
            count,
            blend_from,
            layers: [layers[0], layers[1].max(layers[0])],
            bones,
            bones_group,
            texture,
            shadow: None,
            shadow_identity: NEXT_SHADOW_MODEL_ID.fetch_add(1, Relaxed),
            shadow_revision: AtomicU64::new(0),
            last_fill: std::sync::Mutex::new(None),
            motion: Default::default(),
            last_bones: Default::default(),
            early: Default::default(),
        }
    }

    /// Give a model its shadow mesh (skinned to the model's joints).
    pub fn set_shadow(&self, model: &mut SkinnedModel, vertices: &[SkinVertex], indices: &[u32]) {
        let v = self.buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX);
        let i = self.buffer(bytemuck::cast_slice(indices), wgpu::BufferUsages::INDEX);
        model.shadow = (!indices.is_empty()).then_some((v, i, indices.len() as u32));
        model.shadow_revision.fetch_add(1, Relaxed);
    }

    /// The next frame's blob shadows (Force, 0x800793B8): triangles on the floor (metres), each vertex's
    /// colour the amount (of 1) taken off the floor's displayed colour.
    pub fn set_blob_shadows(&mut self, vertices: Vec<StaticVertex>) {
        self.blobs = vertices;
    }

    /// A Tekken Tag model's own light 2 (towards it, its colour, 128 = 1), or the camera's: kept in its last bone.
    pub fn set_fill(&self, model: &SkinnedModel, fill: Option<(Vec3, Vec3)>) {
        let m = fill.map_or(Mat4::ZERO, |(toward, colour)| Mat4::from_cols(toward.extend(0.0), colour.extend(1.0), glam::Vec4::ZERO, glam::Vec4::ZERO));
        let bytes: [u8; 64] = bytemuck::cast(m);
        let changed = match model.last_fill.lock() {
            Ok(mut last) => {
                let changed = last.as_ref() != Some(&bytes);
                if changed {
                    *last = Some(bytes);
                }
                changed
            }
            Err(_) => true,
        };
        if changed {
            model.shadow_revision.fetch_add(1, Relaxed);
        }
        // Bone 160 is the buffer's last entry.
        self.queue.write_buffer(&model.bones, ((MAX_BONES - 1) * 64) as u64, &bytes);
    }

    /// One model's bone bytes straight to its buffer at offset 0 (ledger 164's
    /// single storage buffer). Empty bytes write nothing.
    fn write_bones_direct(&self, model: &SkinnedModel, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.queue.write_buffer(&model.bones, 0, bytes);
        }
    }

    /// Skinning matrices (joint world × inverse bind, including the fighter's placement), index = joint (the last
    /// bone kept for [`Self::set_fill`]).
    ///
    /// Round 31 (DeepSeek reply, verified): `place_people`'s per-person
    /// `write_buffer` was the scene-place cost (13.30 ms on stage 3, the
    /// per-call fixed cost rounds 28-29 convicted). Now: exact unchanged
    /// bytes skip entirely; changed bytes go direct per mesh by default
    /// (round 39; `no_bone_per_mesh` gathers them into the bone queue for
    /// one staging upload in the frame's encoder). The first write for a model
    /// and any length change go direct and reset the remembered bytes; a
    /// poisoned lock goes direct. Smooth motion still steps its state
    /// machine and materialises the blend before the byte compare, so its
    /// picture is unchanged. Wasm keeps direct writes (`ANIM_CONSOLIDATE`
    /// is false there) but still skips exact repeats.
    pub fn update_bones(&self, model: &SkinnedModel, bones: &[Mat4]) -> BoneWrite {
        self.update_bones_impl(model, bones, false)
    }

    /// Background people (round 52 split policy): queued staging by
    /// default, direct only under `background_bone_per_mesh`.
    pub fn update_bones_queued(&self, model: &SkinnedModel, bones: &[Mat4]) -> BoneWrite {
        self.update_bones_impl(model, bones, true)
    }

    fn update_bones_impl(&self, model: &SkinnedModel, bones: &[Mat4], background: bool) -> BoneWrite {
        // Ledger 105: clock only when probe + profiler (the counters' window).
        #[cfg(not(target_arch = "wasm32"))]
        let probe_t0 = (self.toggles.bone_write_probe && self.profiler.is_some()).then(std::time::Instant::now);
        let n = bones.len().min(MAX_BONES - 1);
        let (step, k) = self.motion;
        // Materialise the bytes to send: the smooth-motion blend, or the
        // matrices as given.
        let blended;
        let bytes: &[u8] = if let (true, Ok(mut m)) = (self.settings.smooth_motion, model.motion.lock()) {
            // smooth motion: between the last step's matrices and these, by the time since this step
            if m.0 != step || m.2.len() != n {
                let first = m.2.len() != n;
                m.0 = step;
                m.1 = if first { bones[..n].to_vec() } else { std::mem::take(&mut m.2) };
            }
            m.2 = bones[..n].to_vec();
            blended = m.1.iter().zip(&m.2).map(|(a, b)| *a + (*b - *a) * k).collect::<Vec<Mat4>>();
            bytemuck::cast_slice(&blended)
        } else {
            bytemuck::cast_slice(&bones[..n])
        };
        let len = bytes.len();
        // Exact-bytes skip against the last bytes sent or queued. The
        // remembered buffer is reused, so a changed frame pays one memcpy.
        let fresh_or_resized = match model.last_bones.lock() {
            Ok(mut last) => {
                if bones_unchanged(last.as_deref(), bytes) {
                    self.count(|c| {
                        c.bone_skipped.fetch_add(1, Relaxed);
                    });
                    return BoneWrite::Skipped;
                }
                let fresh = last.as_ref().is_none_or(|l| l.len() != len);
                match last.as_mut() {
                    Some(buf) => {
                        buf.clear();
                        buf.extend_from_slice(bytes);
                    }
                    None => *last = Some(bytes.to_vec()),
                }
                fresh
            }
            Err(_) => {
                // Poisoned: never trust the remembered bytes.
                model.shadow_revision.fetch_add(1, Relaxed);
                self.write_bones_direct(model, bytes);
                self.count(|c| {
                    c.bone_direct.fetch_add(1, Relaxed);
                });
                #[cfg(not(target_arch = "wasm32"))]
                self.record_bone_probe(probe_t0, len, false);
                return BoneWrite::Direct { bytes: len };
            }
        };
        model.shadow_revision.fetch_add(1, Relaxed);
        if !fresh_or_resized && self.queue_bones(model, bytes, background) {
            self.count(|c| {
                c.bone_queued.fetch_add(1, Relaxed);
            });
            #[cfg(not(target_arch = "wasm32"))]
            self.record_bone_probe(probe_t0, len, true);
            return BoneWrite::Queued { bytes: len };
        }
        self.write_bones_direct(model, bytes);
        self.count(|c| {
            c.bone_direct.fetch_add(1, Relaxed);
        });
        #[cfg(not(target_arch = "wasm32"))]
        self.record_bone_probe(probe_t0, len, false);
        BoneWrite::Direct { bytes: len }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn record_bone_probe(&self, t0: Option<std::time::Instant>, bytes: usize, queued: bool) {
        let Some(t0) = t0 else { return };
        let us = t0.elapsed().as_micros() as u64;
        let c = &self.counts;
        c.probe_writes.fetch_add(1, Relaxed);
        c.probe_bytes.fetch_add(bytes as u64, Relaxed);
        if queued {
            c.probe_queued.fetch_add(1, Relaxed);
        } else {
            c.probe_direct.fetch_add(1, Relaxed);
        }
        c.probe_total_us.fetch_add(us, Relaxed);
        c.probe_max_us.fetch_max(us, Relaxed);
    }

    /// Queue bone `bytes` for `model`'s buffer to be copied in when the
    /// frame's encoder is made, as `queue_anim` does for animation writes: one
    /// staging copy (ledger 164). False: the caller writes it now.
    fn queue_bones(&self, model: &SkinnedModel, bytes: &[u8], background: bool) -> bool {
        // Round 52 split: principals direct by default (`no_bone_per_mesh`
        // queues them); background people queued by default
        // (`background_bone_per_mesh` makes them direct).
        let per_mesh = if background { self.toggles.background_bone_per_mesh } else { self.toggles.bone_per_mesh };
        if !Self::ANIM_CONSOLIDATE || self.toggles.anim_per_mesh || per_mesh {
            return false;
        }
        let Ok(mut q) = self.bone_anim.lock() else { return false };
        q.push(model.bones.clone(), 0, bytes);
        if q.pending_bytes() > Self::ANIM_BLOB_CAP {
            // Flush oldest first, or a lost frame's copies would replay in a
            // later encoder over these newer bytes.
            let taken = q.take_all();
            drop(q);
            self.drain_anim_direct(&taken);
        }
        true
    }

    /// Beside `record_anim_uploads`, before any pass reads a bones buffer:
    /// the frame's gathered bone writes, one staging write plus GPU copies.
    fn record_bone_uploads(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bone_anim: &std::sync::Mutex<sky_upload::AnimQueue<wgpu::Buffer>>,
        staging_slot: &mut Option<wgpu::Buffer>,
        enc: &mut wgpu::CommandEncoder,
        counts: &WriteCounts,
        counting: bool,
    ) {
        let Ok(mut guard) = bone_anim.lock() else { return };
        let up = guard.for_encoder();
        if up.is_empty() {
            return;
        }
        let need = up.bytes() as u64;
        let have = staging_slot.as_ref().map_or(0, wgpu::Buffer::size);
        if have < need {
            *staging_slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bone staging"),
                size: sky_upload::staging_capacity(need, have),
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some(staging) = staging_slot.as_ref() else { return };
        queue.write_buffer(staging, 0, up.blob());
        for c in up.copies() {
            enc.copy_buffer_to_buffer(staging, c.src, &c.dst, c.dst_offset, c.len);
            if counting {
                counts.bone_copies.fetch_add(1, Relaxed);
            }
        }
        guard.recorded();
    }

    /// After the frame's `queue.submit`, beside `anim_submitted`.
    fn bone_submitted(&self) {
        if let Ok(mut q) = self.bone_anim.lock() {
            q.submitted();
        }
    }

    /// Smooth motion: the game's step now and the share of the next one gone (0..1); the fighters and the camera
    /// are drawn that far from the step before to this one.
    pub fn set_motion(&mut self, step: u64, k: f32) {
        self.motion = (step, k.clamp(0.0, 1.0));
    }

    /// The camera between the step before's and `cam` (smooth motion), else `cam`.
    fn smooth_camera(&mut self, cam: &Camera) -> Camera {
        let (step, k) = self.motion;
        if !self.settings.smooth_motion {
            return *cam;
        }
        let (at, before, now) = self.motion_camera.get_or_insert((step, *cam, *cam));
        if *at != step {
            (*at, *before) = (step, *now);
        }
        *now = *cam;
        let b = *before;
        Camera { eye: b.eye.lerp(cam.eye, k), target: b.target.lerp(cam.target, k), fov_y: b.fov_y + (cam.fov_y - b.fov_y) * k, roll: b.roll + (cam.roll - b.roll) * k, ..*cam }
    }

    pub fn static_mesh(&self, vertices: &[StaticVertex], indices: &[u32], texture: Arc<Texture>) -> StaticMesh {
        if self.toggles.evidence_probe {
            self.evidence.borrow_mut().record_mesh(false, vertices, indices, texture.dimensions());
        }
        if self.toggles.static_vertex_probe {
            let mut probe = diag::StaticVertexProbe::default();
            probe.record(vertices);
            log::info!("{}", probe.summary());
        }
        if self.toggles.vertex_pack_probe {
            let mut probe = diag::VertexPackProbe::default();
            probe.record_static(vertices);
            log::info!("{}", probe.summary());
        }
        if self.toggles.index_width_probe {
            let mut probe = diag::IndexWidthProbe::default();
            probe.record(vertices.len(), indices);
            log::info!("{}", probe.summary("sorted"));
        }
        if self.toggles.index_width_probe {
            let mut probe = diag::IndexWidthProbe::default();
            probe.record(vertices.len(), indices);
            log::info!("{}", probe.summary("static"));
        }
        let summary = summarize_static_vertices(vertices);
        StaticMesh {
            vbuf: self.buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX),
            ibuf: self.buffer(bytemuck::cast_slice(indices), wgpu::BufferUsages::INDEX),
            count: indices.len() as u32,
            texture,
            sorted: None,
            blend: 0,
            late: false,
            first: false,
            flat: summary.flat,
            bounds: summary.bounds,
            cells: summary.cells,
            cell_span: summary.cell_span,
            spin: None,
            generation: 0,
            sort_meter: std::cell::RefCell::new(crate::sort_cache::SortSkipMeter::default()),
            centroids: Default::default(),
            last_indices: Default::default(),
            order_same: Default::default(),
            order_changed: Default::default(),
            kept: std::cell::Cell::new(indices.len() as u32),
            batched: false,
        }
    }

    /// A mesh drawn without depth whose triangles are put in order each frame, the farthest first (the original
    /// hardware's ordering table, by each polygon's average depth): the backdrop drum, whose panels overlap.
    pub fn sorted_mesh(&self, vertices: &[StaticVertex], indices: &[u32], texture: Arc<Texture>) -> StaticMesh {
        if self.toggles.evidence_probe {
            self.evidence.borrow_mut().record_mesh(true, vertices, indices, texture.dimensions());
        }
        if self.toggles.static_vertex_probe {
            let mut probe = diag::StaticVertexProbe::default();
            probe.record(vertices);
            log::info!("{}", probe.summary());
        }
        if self.toggles.vertex_pack_probe {
            let mut probe = diag::VertexPackProbe::default();
            probe.record_static(vertices);
            log::info!("{}", probe.summary());
        }
        let positions = vertices.iter().map(|v| Vec3::from_array(v.pos)).collect();
        let tris = indices.as_chunks::<3>().0.to_vec();
        let summary = summarize_static_vertices(vertices);
        StaticMesh {
            vbuf: self.buffer(bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST),
            ibuf: self.buffer(bytemuck::cast_slice(indices), wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST),
            count: indices.len() as u32,
            texture,
            sorted: Some((positions, tris)),
            blend: 0,
            late: false,
            first: false,
            flat: summary.flat,
            bounds: summary.bounds,
            cells: summary.cells,
            cell_span: summary.cell_span,
            spin: None,
            generation: 0,
            sort_meter: std::cell::RefCell::new(crate::sort_cache::SortSkipMeter::default()),
            centroids: Default::default(),
            last_indices: Default::default(),
            order_same: Default::default(),
            order_changed: Default::default(),
            kept: std::cell::Cell::new(indices.len() as u32),
            batched: false,
        }
    }

    /// A sorted mesh's vertices moved (as many as it was made with: a stage's turning part).
    pub fn move_mesh(&self, m: &mut StaticMesh, vertices: &[StaticVertex]) {
        let Some((positions, _)) = m.sorted.as_mut().filter(|s| s.0.len() == vertices.len()) else { return };
        // (the mesh's own positions, reused: a fresh Vec per moving mesh per frame before)
        positions.clear();
        positions.extend(vertices.iter().map(|v| Vec3::from_array(v.pos)));
        // (round 24: the sort-skip meter's generation — the positions changed, so a sort
        // that reuses the previous order must not treat this call as identical. This also
        // settles Claude's question: `move_mesh` DOES update the CPU-side `m.sorted`
        // positions, so sorting a Track mesh never uses stale positions.)
        advance_sky_generation(&mut m.generation, m.sort_meter.get_mut(), m.centroids.get_mut());
        // (round 29: gathered into the frame's one animation upload; the CPU positions
        // and generation above are already current, so sorting never sees stale data)
        let bytes = bytemuck::cast_slice(vertices);
        if !self.queue_anim(&m.vbuf, 0, bytes) {
            self.queue.write_buffer(&m.vbuf, 0, bytes);
            self.count(|c| {
                c.direct.fetch_add(1, Relaxed);
            });
        }
    }

    /// A sky mesh's rigid transform for this frame (a stage's turning part, the Bowl's ball and pins, an
    /// ending's held props): the matrix `vs_sky` turns its vertices by, and `sort_mesh` turns its positions
    /// by — so its vertex buffer is never rewritten, only the 64-byte matrix is uploaded. The uniform buffer
    /// + bind group are made on the first call; the mesh's positions stay as made.
    ///
    /// A mesh whose vertices genuinely deform — a Track mesh, whose colours change too — still uses
    /// [`Self::move_mesh`].
    pub fn spin_mesh(&self, m: &mut StaticMesh, matrix: Mat4) {
        let mut fresh = false;
        let spin = m.spin.get_or_insert_with(|| {
            fresh = true;
            let buffer =
                self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("spin"), size: 64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let group = self.create_bind_group_counted(&wgpu::BindGroupDescriptor {
                label: Some("spin"),
                layout: &self.spin_layout,
                entries: &[wgpu::BindGroupEntry { binding: 1, resource: buffer.as_entire_binding() }],
            });
            Spin { matrix: Mat4::IDENTITY, buffer, group }
        });
        if !fresh && !self.toggles.anim_per_mesh && sky_upload::same_bits(&spin.matrix, &matrix) {
            // already what the buffer holds (a replayed frame, if one was lost, sends it anyway)
            self.count(|c| {
                c.spin_skipped.fetch_add(1, Relaxed);
            });
            return;
        }
        spin.matrix = matrix;
        let bytes = bytemuck::bytes_of(&matrix);
        // the first call writes at once, so a new buffer never waits uninitialised for a copy;
        // later calls gather into the frame's one animation upload (round 29)
        if fresh || !self.queue_anim(&spin.buffer, 0, bytes) {
            self.queue.write_buffer(&spin.buffer, 0, bytes);
            self.count(|c| {
                c.direct.fetch_add(1, Relaxed);
            });
        }
    }

    /// The diagnostic toggles as set (the app gates the batch A/B on them).
    pub fn toggles(&self) -> diag::PassToggles {
        self.toggles
    }

    /// The `anim_per_mesh` toggle: per-call animation writes, as before round 29.
    pub fn anim_per_mesh(&self) -> bool {
        self.toggles.anim_per_mesh
    }

    /// The `mips_each` toggle: rebuild mips after every channel rectangle, as before round 29.
    pub fn mips_each(&self) -> bool {
        self.toggles.mips_each
    }

    fn count(&self, f: impl FnOnce(&WriteCounts)) {
        if self.profiler.is_some() {
            f(&self.counts);
        }
    }

    /// The animation write counters since the last call, then back to zero.
    pub fn take_write_counters(&self) -> diag::WriteCounters {
        let c = &self.counts;
        diag::WriteCounters {
            direct: c.direct.swap(0, Relaxed),
            queued: c.queued.swap(0, Relaxed),
            queued_bytes: c.queued_bytes.swap(0, Relaxed),
            texture_rects: c.texture_rects.swap(0, Relaxed),
            mip_rebuilds: c.mip_rebuilds.swap(0, Relaxed),
            mip_levels: c.mip_levels.swap(0, Relaxed),
            mip_gen_textures: c.mip_gen_textures.swap(0, Relaxed),
            mip_gen_levels: c.mip_gen_levels.swap(0, Relaxed),
            mip_gen_bytes: c.mip_gen_bytes.swap(0, Relaxed),
            spin_skipped: c.spin_skipped.swap(0, Relaxed),
            bone_skipped: c.bone_skipped.swap(0, Relaxed),
            bone_queued: c.bone_queued.swap(0, Relaxed),
            bone_direct: c.bone_direct.swap(0, Relaxed),
            bone_copies: c.bone_copies.swap(0, Relaxed),
            bone_probe: diag::BoneProbe {
                writes: c.probe_writes.swap(0, Relaxed),
                bytes: c.probe_bytes.swap(0, Relaxed),
                queued: c.probe_queued.swap(0, Relaxed),
                direct: c.probe_direct.swap(0, Relaxed),
                total_us: c.probe_total_us.swap(0, Relaxed),
                max_us: c.probe_max_us.swap(0, Relaxed),
            },
            texture_probe: diag::TextureUploadCounters {
                uploads: c.tex_uploads.swap(0, Relaxed),
                bytes: c.tex_bytes.swap(0, Relaxed),
                max_bytes: c.tex_max_bytes.swap(0, Relaxed),
                max_width: c.tex_max_width.swap(0, Relaxed),
                max_height: c.tex_max_height.swap(0, Relaxed),
                total_us: c.tex_total_us.swap(0, Relaxed),
                max_us: c.tex_max_us.swap(0, Relaxed),
            },
            submit_probe: {
                let mut sc = diag::SubmitCounters {
                    submits: c.sub_submits.swap(0, Relaxed),
                    command_buffers: c.sub_buffers.swap(0, Relaxed),
                    empty_submits: c.sub_empty.swap(0, Relaxed),
                    total_us: c.sub_total_us.swap(0, Relaxed),
                    max_us: c.sub_max_us.swap(0, Relaxed),
                    hist: std::array::from_fn(|i| c.sub_hist[i].swap(0, Relaxed)),
                    ..Default::default()
                };
                diag::take_egui_submit(&mut sc);
                sc
            },
            finish_probe: diag::FinishCounters { finishes: c.fin_finishes.swap(0, Relaxed), total_us: c.fin_total_us.swap(0, Relaxed), max_us: c.fin_max_us.swap(0, Relaxed) },
            present_probe: diag::PresentAcquireCounters {
                acquire_calls: c.pre_acq_calls.swap(0, Relaxed),
                acquire_total_us: c.pre_acq_total_us.swap(0, Relaxed),
                acquire_max_us: c.pre_acq_max_us.swap(0, Relaxed),
                acquire_min_us: c.pre_acq_min_us.swap(u64::MAX, Relaxed),
                acquire_max_jump_us: c.pre_acq_jump_us.swap(0, Relaxed),
                acquire_stalls: c.pre_acq_stalls.swap(0, Relaxed),
                acquire_stall_total_us: c.pre_acq_stall_us.swap(0, Relaxed),
                last_acquire_us: c.pre_acq_last_us.swap(0, Relaxed),
                present_calls: c.pre_pres_calls.swap(0, Relaxed),
                present_total_us: c.pre_pres_total_us.swap(0, Relaxed),
                present_max_us: c.pre_pres_max_us.swap(0, Relaxed),
                present_min_us: c.pre_pres_min_us.swap(u64::MAX, Relaxed),
                present_max_jump_us: c.pre_pres_jump_us.swap(0, Relaxed),
                present_stalls: c.pre_pres_stalls.swap(0, Relaxed),
                present_stall_total_us: c.pre_pres_stall_us.swap(0, Relaxed),
                last_present_us: c.pre_pres_last_us.swap(0, Relaxed),
            },
            timestamp_probe: diag::TimestampReadbackCounters {
                readbacks: c.ts_readbacks.swap(0, Relaxed),
                passes: c.ts_passes.swap(0, Relaxed),
                encode_total_us: c.ts_encode_total_us.swap(0, Relaxed),
                encode_max_us: c.ts_encode_max_us.swap(0, Relaxed),
                map_total_us: c.ts_map_total_us.swap(0, Relaxed),
                map_max_us: c.ts_map_max_us.swap(0, Relaxed),
            },
            bind_group_create_probe: diag::BindGroupCreateCounters { creates: c.bg_creates.swap(0, Relaxed), total_us: c.bg_total_us.swap(0, Relaxed), max_us: c.bg_max_us.swap(0, Relaxed) },
            pipeline_probe: self.pipeline_counts.take(self.toggles.pipeline_probe),
            shader_module_probe: self.shader_module_counts.take(self.toggles.shader_module_probe),
        }
    }

    /// Spin matrices and moved vertex lists go out as one write plus GPU copies.
    /// The web build keeps the per-call writes.
    const ANIM_CONSOLIDATE: bool = !cfg!(target_arch = "wasm32");

    /// Pending animation bytes past this (a long stretch of frames that never reach
    /// an encoder) go out as ordinary writes, oldest first.
    const ANIM_BLOB_CAP: usize = 4 << 20;

    /// Queue `bytes` for `dst` to be copied in when the frame's encoder is made.
    /// False: the caller writes it now.
    fn queue_anim(&self, dst: &wgpu::Buffer, offset: u64, bytes: &[u8]) -> bool {
        if !Self::ANIM_CONSOLIDATE || self.toggles.anim_per_mesh {
            return false;
        }
        let Ok(mut q) = self.anim.lock() else { return false };
        q.push(dst.clone(), offset, bytes);
        self.count(|c| {
            c.queued.fetch_add(1, Relaxed);
            c.queued_bytes.fetch_add(bytes.len() as u64, Relaxed);
        });
        if q.pending_bytes() > Self::ANIM_BLOB_CAP {
            // flush a lost frame's inflight copies first (take_all is oldest-first),
            // or they would replay in a later encoder over these newer bytes
            let taken = q.take_all();
            drop(q);
            self.drain_anim_direct(&taken);
        }
        true
    }

    fn drain_anim_direct(&self, up: &sky_upload::SkyUploads<wgpu::Buffer>) {
        for c in up.copies() {
            let (a, b) = (c.src as usize, (c.src + c.len) as usize);
            self.queue.write_buffer(&c.dst, c.dst_offset, &up.blob()[a..b]);
        }
    }

    /// Right after `record_sky_uploads`: the frame's spin matrices and moved vertex
    /// lists, one write plus GPU copies, before any pass reads them.
    // (an associated function taking the fields, like `record_sky_uploads`: the
    // caller holds a borrow of `self.pipes` across the encoder's creation)
    fn record_anim_uploads(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        anim: &std::sync::Mutex<sky_upload::AnimQueue<wgpu::Buffer>>,
        staging_slot: &mut Option<wgpu::Buffer>,
        enc: &mut wgpu::CommandEncoder,
    ) {
        let Ok(mut guard) = anim.lock() else { return };
        let up = guard.for_encoder();
        if up.is_empty() {
            return;
        }
        let need = up.bytes() as u64;
        let have = staging_slot.as_ref().map_or(0, wgpu::Buffer::size);
        if have < need {
            *staging_slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("animation staging"),
                size: sky_upload::staging_capacity(need, have),
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some(staging) = staging_slot.as_ref() else { return };
        queue.write_buffer(staging, 0, up.blob());
        for c in up.copies() {
            enc.copy_buffer_to_buffer(staging, c.src, &c.dst, c.dst_offset, c.len);
        }
        guard.recorded();
    }

    /// After the frame's `queue.submit`: nothing left to replay.
    fn anim_submitted(&self) {
        if let Ok(mut q) = self.anim.lock() {
            q.submitted();
        }
    }

    /// A sky mesh's spin bind group (its own, or the shared identity one when it never moves): `vs_sky`
    /// turns its vertices by it.
    fn spin_group<'a>(&'a self, m: &'a StaticMesh) -> &'a wgpu::BindGroup {
        m.spin.as_ref().map(|s| &s.group).unwrap_or(&self.spin_identity_group)
    }

    /// One `write_buffer` + GPU copies per frame for the sky index ranges (round 28, Claude
    /// reply #11). The web build keeps the per-mesh writes.
    const SKY_CONSOLIDATE: bool = !cfg!(target_arch = "wasm32");

    /// Pending sky bytes past this (many frames that never reached an encoder) go out as ordinary writes.
    const SKY_BLOB_CAP: usize = 8 << 20;

    /// Called once per frame right after the command encoder is created, before any pass:
    /// the frame's gathered sky ranges go into the staging buffer with one `write_buffer`,
    /// then one GPU copy per changed mesh. Sets `sky_unsubmitted` until the submit, so an
    /// early return that drops the encoder is caught by the next frame.
    // (an associated function taking the fields, not `&mut self`: the caller holds a
    // borrow of `self.pipes` across the encoder's creation, and the fields are disjoint)
    fn record_sky_uploads(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        uploads: &mut sky_upload::SkyUploads<wgpu::Buffer>,
        staging_slot: &mut Option<wgpu::Buffer>,
        unsubmitted: &mut bool,
        enc: &mut wgpu::CommandEncoder,
    ) {
        if uploads.is_empty() {
            return;
        }
        let need = uploads.bytes() as u64;
        let have = staging_slot.as_ref().map_or(0, wgpu::Buffer::size);
        if have < need {
            let size = sky_upload::staging_capacity(need, have);
            *staging_slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sky index staging"),
                size,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some(staging) = staging_slot.as_ref() else { return };
        queue.write_buffer(staging, 0, uploads.blob());
        for c in uploads.copies() {
            enc.copy_buffer_to_buffer(staging, c.src, &c.dst, c.dst_offset, c.len);
        }
        uploads.clear();
        *unsubmitted = true;
    }

    /// Push pending sky bytes through ordinary writes, oldest first.
    fn drain_sky_direct(&mut self) {
        for c in self.sky_uploads.copies() {
            let (a, b) = (c.src as usize, (c.src + c.len) as usize);
            self.queue.write_buffer(&c.dst, c.dst_offset, &self.sky_uploads.blob()[a..b]);
        }
        self.sky_uploads.clear();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn probe_writes(&mut self, slot: usize) {
        if self.profiler.is_none() || !self.toggles.write_probe {
            return;
        }
        let probe = self.probe.get_or_insert_with(|| write_probe::WriteProbe::new(&self.device));
        if let Some(r) = probe.run(slot, &self.queue) {
            let when = if slot == 0 { "before-sort" } else { "after-present" };
            log::info!("write-probe {when}: 8 x 4 KB min/median/max {}/{}/{} us, 1 x 32 KB {} us", r.min_us, r.median_us, r.max_us, r.big_us);
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn probe_writes(&mut self, _slot: usize) {}

    /// A sorted mesh's triangles far to near under `view_proj` (stable: ties keep their order).
    /// Only the changed index range is written, and all of a frame's ranges go out as one
    /// upload (round 28). The draw submits only the kept triangles (Manus sky-draw shrink).
    fn sort_mesh(&mut self, m: &StaticMesh, view_proj: Mat4, cull: bool) {
        /// Per-triangle vertex sums give the depth key with one dot product when no facing test is needed.
        /// Not bit-equal to the per-vertex keys (reassociated sums): set to `false` for the exact old keys.
        const CENTROID_DEPTH: bool = true;

        let Some((pos, tris)) = &m.sorted else { return };
        // (round 28: the key/skip check gets its own phase, so the old prep-sort-write span
        // splits into key + diff + write + sky-upload in the next log)
        diag::mark(&mut self.profiler, "prep-sort-key");
        // the sort-skip: when this call's inputs repeat the previous call's exactly, the previous order is still right
        let key = crate::sort_cache::SortKey::new(view_proj, m.spin.as_ref().map_or(Mat4::IDENTITY, |s| s.matrix), m.generation, cull);
        let same = {
            let mut meter = m.sort_meter.borrow_mut();
            let same = meter.last_key() == Some(key);
            meter.observe(key);
            same
        };
        if same {
            return;
        }
        // (a turning part's positions as made, turned by its frame's matrix here: the same transform the
        // shader applies to its vertices, so the order is the turned mesh's)
        let view = m.spin.as_ref().map_or(view_proj, |s| view_proj * s.matrix);
        diag::mark(&mut self.profiler, "prep-sort-sort");
        let use_sums = CENTROID_DEPTH && !cull;
        let mut cache = m.centroids.borrow_mut();
        if use_sums {
            crate::sort_order::refresh_centroid_cache(&mut cache, m.generation, pos, tris);
        }
        let sums = cache.as_ref().filter(|_| use_sums).map(|(_, v)| v.as_slice());
        crate::sort_order::triangle_order(pos, tris, sums, view, cull, &mut self.sort_scratch, &mut self.sort_indices);
        let indices = &mut self.sort_indices;
        // (culled ones: degenerate triangles in their places; the draw stops at the kept count)
        m.kept.set(crate::sort_order::pad_indices(indices, m.count));
        diag::mark(&mut self.profiler, "prep-sort-diff");
        let changed = crate::sort_order::changed_range(&mut m.last_indices.borrow_mut(), indices.as_slice());
        diag::mark(&mut self.profiler, "prep-sort-write");
        let Some(range) = changed else {
            m.order_same.set(m.order_same.get() + 1);
            return;
        };
        m.order_changed.set(m.order_changed.get() + 1);
        let offset = (range.start * 4) as u64;
        let part = &indices[range];
        if Self::SKY_CONSOLIDATE && !self.toggles.sky_per_mesh {
            // queued; `record_sky_uploads` sends the frame's ranges as one write plus GPU copies
            self.sky_uploads.push(m.ibuf.clone(), offset, part);
            if self.sky_uploads.bytes() > Self::SKY_BLOB_CAP {
                self.drain_sky_direct();
            }
        } else {
            self.queue.write_buffer(&m.ibuf, offset, bytemuck::cast_slice(part));
        }
    }

    fn buffer(&self, data: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: data, usage })
    }

    /// A vertex buffer holding `data`, reused across frames: the next slot's buffer, grown when the data
    /// outgrows it, else rewritten in place via `queue.write_buffer` — so the buffers carry
    /// COPY_DST (round 19: VERTEX-only failed validation on the reuse path). Callers get a cloned
    /// handle, so no borrow of the renderer is held across the passes. (A poisoned lock falls back
    /// to a fresh buffer: the old behaviour.)
    fn stage(&self, data: &[u8]) -> wgpu::Buffer {
        let Ok(mut scratch) = self.scratch.lock() else { return self.buffer(data, wgpu::BufferUsages::VERTEX) };
        let (bufs, next) = &mut *scratch;
        let slot = *next;
        *next += 1;
        if slot >= bufs.len() {
            bufs.push((self.buffer(data, SCRATCH_USAGE), data.len() as u64));
            return bufs[slot].0.clone();
        }
        let (buf, cap) = &mut bufs[slot];
        if data.len() as u64 > *cap {
            *buf = self.buffer(data, SCRATCH_USAGE);
            *cap = data.len() as u64;
        } else {
            self.queue.write_buffer(buf, 0, data);
        }
        buf.clone()
    }

    /// Round 53: a new stage's statics are final — drop the cached all-cells verdict so a
    /// list reusing the old allocation's address/length cannot inherit it.
    pub fn invalidate_visible_cache(&self) {
        self.visible_cache.set(None);
    }

    /// Draw one frame: sky meshes first (camera-centred, no depth), then static meshes, the overlay's "under"
    /// part, then characters, particles and the debug `lines`; then the `overlay`, and present.
    #[allow(clippy::too_many_arguments)] // one frame's independent parts
    pub fn render_with(
        &mut self,
        cam: &Camera,
        sky: &[&StaticMesh],
        statics: &[&StaticMesh],
        // the stage's strips, built once at stage load and cached on the scene (round 25):
        // (the pipeline's base, whether the mesh is one of the sky's, its index in its list)
        strips: &[(usize, bool, usize)],
        // the stage's merged statics, when batching is on (None: every static draws per-mesh)
        batched: Option<&batched_statics::BatchedStatics>,
        models: &[&SkinnedModel],
        particles: Option<&Particles>,
        lines: &[LineVertex],
        overlay: Option<&mut dyn Overlay>,
    ) -> Result<RenderStats> {
        let out = self.render_with_mesh_lists(cam, MeshList::refs(sky), MeshList::refs(statics), strips, batched, models, particles, lines, overlay);
        // (custom driver crash marker: the first successful frame proves the
        // driver survived startup — clear it once; custom_driver.rs)
        if out.is_ok() {
            static CLEARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !CLEARED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                if let Ok(marker) = std::env::var("OPENKUMITE_DRIVER_MARKER") {
                    if std::fs::remove_file(&marker).is_ok() {
                        log::info!("custom driver: first frame OK, crash marker cleared");
                    }
                }
            }
        }
        out
    }

    /// Draw a frame from borrowed mesh-list views. Use this when the meshes are already stored
    /// contiguously or in an index order, avoiding a per-frame `Vec<&StaticMesh>` conversion.
    #[allow(clippy::too_many_arguments)]
    pub fn render_with_mesh_lists(
        &mut self,
        cam: &Camera,
        sky: MeshList<'_, StaticMesh>,
        statics: MeshList<'_, StaticMesh>,
        strips: &[(usize, bool, usize)],
        batched: Option<&batched_statics::BatchedStatics>,
        models: &[&SkinnedModel],
        particles: Option<&Particles>,
        lines: &[LineVertex],
        overlay: Option<&mut dyn Overlay>,
    ) -> Result<RenderStats> {
        let model_list = ModelListView::new(|| models.iter().copied());
        self.render_with_mesh_lists_and_models(cam, sky, statics, strips, batched, &model_list, particles, lines, overlay)
    }

    /// Borrowed-model counterpart to [`Renderer::render_with_mesh_lists`]. The factory
    /// supplies a fresh ordered iterator for every pass through the model sequence.
    #[allow(clippy::too_many_arguments)]
    pub fn render_with_mesh_lists_and_models<'a, F, I>(
        &mut self,
        cam: &Camera,
        sky: MeshList<'_, StaticMesh>,
        statics: MeshList<'_, StaticMesh>,
        strips: &[(usize, bool, usize)],
        batched: Option<&batched_statics::BatchedStatics>,
        models: &ModelListView<F, I>,
        particles: Option<&Particles>,
        lines: &[LineVertex],
        overlay: Option<&mut dyn Overlay>,
    ) -> Result<RenderStats>
    where
        F: Fn() -> I,
        I: Iterator<Item = &'a SkinnedModel>,
    {
        self.render_with_target(cam, sky, statics, strips, batched, models, particles, lines, overlay, false)
    }

    /// The A/B harness's entry point (round 27, Manus Job 4): the same frame as
    /// `render_with`, but drawn into the offscreen texture `capture()` reads, so the pixel
    /// comparison compares what was actually rendered. No overlay: the A/B compares the 3D
    /// frame only.
    #[allow(clippy::too_many_arguments)]
    pub fn render_offscreen_with(
        &mut self,
        cam: &Camera,
        sky: &[&StaticMesh],
        statics: &[&StaticMesh],
        strips: &[(usize, bool, usize)],
        batched: Option<&batched_statics::BatchedStatics>,
        models: &[&SkinnedModel],
        particles: Option<&Particles>,
        lines: &[LineVertex],
    ) -> Result<RenderStats> {
        self.render_offscreen_with_mesh_lists(cam, MeshList::refs(sky), MeshList::refs(statics), strips, batched, models, particles, lines)
    }

    /// Offscreen counterpart to [`Renderer::render_with_mesh_lists`], used by the A/B harness.
    #[allow(clippy::too_many_arguments)]
    pub fn render_offscreen_with_mesh_lists(
        &mut self,
        cam: &Camera,
        sky: MeshList<'_, StaticMesh>,
        statics: MeshList<'_, StaticMesh>,
        strips: &[(usize, bool, usize)],
        batched: Option<&batched_statics::BatchedStatics>,
        models: &[&SkinnedModel],
        particles: Option<&Particles>,
        lines: &[LineVertex],
    ) -> Result<RenderStats> {
        let model_list = ModelListView::new(|| models.iter().copied());
        self.render_offscreen_with_mesh_lists_and_models(cam, sky, statics, strips, batched, &model_list, particles, lines)
    }

    /// Offscreen counterpart to [`Renderer::render_with_mesh_lists_and_models`], used by
    /// the A/B harness.
    #[allow(clippy::too_many_arguments)]
    pub fn render_offscreen_with_mesh_lists_and_models<'a, F, I>(
        &mut self,
        cam: &Camera,
        sky: MeshList<'_, StaticMesh>,
        statics: MeshList<'_, StaticMesh>,
        strips: &[(usize, bool, usize)],
        batched: Option<&batched_statics::BatchedStatics>,
        models: &ModelListView<F, I>,
        particles: Option<&Particles>,
        lines: &[LineVertex],
    ) -> Result<RenderStats>
    where
        F: Fn() -> I,
        I: Iterator<Item = &'a SkinnedModel>,
    {
        self.render_with_target(cam, sky, statics, strips, batched, models, particles, lines, None, true)
    }

    /// The shared frame implementation behind `render_with` and `render_offscreen_with`.
    /// `offscreen` draws into the offscreen texture instead of the window surface.
    #[allow(clippy::too_many_arguments)] // one frame's independent parts
    fn render_with_target<'a, F, I>(
        &mut self,
        cam: &Camera,
        sky: MeshList<'_, StaticMesh>,
        statics: MeshList<'_, StaticMesh>,
        // the stage's strips, built once at stage load and cached on the scene (round 25):
        // (the pipeline's base, whether the mesh is one of the sky's, its index in its list)
        strips: &[(usize, bool, usize)],
        // the stage's merged statics, when batching is on (None: every static draws per-mesh)
        batched: Option<&batched_statics::BatchedStatics>,
        models: &ModelListView<F, I>,
        particles: Option<&Particles>,
        lines: &[LineVertex],
        mut overlay: Option<&mut dyn Overlay>,
        offscreen: bool,
    ) -> Result<RenderStats>
    where
        F: Fn() -> I,
        I: Iterator<Item = &'a SkinnedModel>,
    {
        let mut stats = RenderStats::default();
        // (round 21: the per-pass draw-call breakdown — what the frame's call count is made of.
        // Stored in `self.last_calls` at the end of the frame and logged with the profiler report.)
        let mut calls = crate::diag::CallBreakdown::default();
        // (round 33: floor-shadow batch total for the kept-of-total profile line)
        let mut fs_batches_total = 0u32;
        // (ledger 89: shadow_footprint engagement probe, stored/flushed at frame end)
        let mut shadow_scissor_probe: Option<(bool, bool, f64)> = None;
        // (a device bisect run: the passes to skip, read once; the profiler, inert unless enabled)
        let tog = self.toggles;
        // Ledger 158: frame-start flag snapshot must match the flag the
        // live pipelines were built with (build-then-swap in set_toggles).
        debug_assert_eq!(tog.adreno_deriv_safe, self.pipes_deriv_safe, "pipes built for a different adreno_deriv_safe than the frame snapshot");
        // Ledger 152: OKM1 per-frame timeline (opt-in + profiler).
        #[cfg(not(target_arch = "wasm32"))]
        let okm_on = tog.okm1_probe && self.profiler.is_some();
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let okm_on = false;
        #[cfg(not(target_arch = "wasm32"))]
        let okm_sim = if okm_on { diag::take_okm1_sim() } else { (-1, -1) };
        // Ledger 154: input interval + draw-prep start (app-side).
        #[cfg(not(target_arch = "wasm32"))]
        let (okm_inp, okm_prep_s) = if okm_on { (diag::take_okm1_input(), diag::take_okm1_prep_start()) } else { ((-1, -1), -1) };
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let okm_sim: (i64, i64) = (-1, -1);
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let (okm_inp, okm_prep_s): ((i64, i64), i64) = ((-1, -1), -1);
        // Ledger 163: latch gate + session gen once per frame. An
        // arm/disarm edge since last frame invalidates prev_t1 and
        // pending; their completions are stale, counted not merged.
        #[cfg(not(target_arch = "wasm32"))]
        let okm_gen = diag::okm1_gen();
        #[cfg(target_arch = "wasm32")]
        let okm_gen = self.okm1_gen;
        if okm_gen != self.okm1_gen || okm_on != self.okm1_armed {
            self.okm1_counters.stale_completions += self.okm1_pending.len() as u64;
            self.okm1_pending.clear();
            self.okm1_prev_t1 = None;
            self.okm1_gen = okm_gen;
            self.okm1_armed = okm_on;
        }
        if let Some(ts) = self.gpu_timestamps.as_ref() {
            self.okm1_counters.dropped_done += ts.take_okm1_dropped_done();
        }
        #[allow(unused_variables)]
        let okm_t0 = if okm_on {
            // Merge GPU durations that landed since last frame,
            // keyed by (gen, serial); unmatched = stale, counted.
            if let Some(ts) = self.gpu_timestamps.as_ref() {
                for (gid, gm, go) in ts.drain_okm1() {
                    if let Some(pos) = self.okm1_pending.iter().position(|(gen, id, _)| *gen == okm_gen && *id == gid) {
                        let (_, _, mut rec) = self.okm1_pending.remove(pos);
                        rec.merge_gpu(gm, go);
                        self.okm1_counters.merged += 1;
                        log::info!("{}", rec.line());
                    } else {
                        self.okm1_counters.stale_completions += 1;
                    }
                }
            }
            self.okm1_prev_t1
        } else {
            // Keep the merge queue from growing when probe is off;
            // drained completions are stale, counted.
            if let Some(ts) = self.gpu_timestamps.as_ref() {
                self.okm1_counters.stale_completions += ts.drain_okm1().len() as u64;
            }
            None
        };
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let okm_t0: Option<i64> = None;
        #[allow(unused_mut, unused_assignments, unused_variables)]
        let (mut okm_sub_s, mut okm_sub_e, mut okm_fw_s, mut okm_fw_e, mut okm_gpu_id) = (-1i64, -1i64, -1i64, -1i64, None::<u64>);
        // Ledger 161: partition stamps (present_probe + profiler
        // only; None otherwise, zero cost off).
        #[cfg(not(target_arch = "wasm32"))]
        let gap_on = tog.present_probe && self.profiler.is_some();
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let gap_on = false;
        #[cfg(not(target_arch = "wasm32"))]
        let (gap_prev_end, gap_entry) = if gap_on { (self.last_frame_end, Some(std::time::Instant::now())) } else { (None, None) };
        #[cfg(target_arch = "wasm32")]
        #[allow(unused_variables)]
        let (gap_prev_end, gap_entry): (Option<std::time::Instant>, Option<std::time::Instant>) = (None, None);
        #[allow(unused_mut, unused_assignments, unused_variables)]
        let (mut gap_acq, mut gap_pres): ((Option<std::time::Instant>, Option<std::time::Instant>), (Option<std::time::Instant>, Option<std::time::Instant>)) = ((None, None), (None, None));
        diag::mark(&mut self.profiler, "prep");
        // (the transient vertex buffers start over each frame)
        if let Ok(mut scratch) = self.scratch.lock() {
            scratch.1 = 0;
        }
        let cam = &self.smooth_camera(cam);
        let proj = cam.projection(self.aspect());
        let view = cam.view();
        let view_proj = proj * view;
        let sky_view_proj = proj * Mat4::from_scale(Vec3::new(1.0, cam.sky_y_scale, 1.0)) * view * cam.sky;
        // (round 23: prep is the slow phase on device — 45.7 ms of a 98.9 ms frame on the
        // 10 fps arcade fight — so it is split here: the sort, the strips list, and the
        // visible cull each get their own span, and the next log names the culprit.)
        if std::mem::take(&mut self.sky_unsubmitted) {
            // (round 28: the last frame recorded sky copies into an encoder that was never
            // submitted — an early return after encoder creation, e.g. `overlay_view()?` —
            // so what each sky mesh's shadow says the GPU holds may be wrong: make every
            // mesh sort and write in full this frame. A frame that returns before the
            // encoder exists needs none of this: the pending copies simply carry over.)
            for m in sky {
                m.last_indices.borrow_mut().clear();
                m.sort_meter.borrow_mut().forget();
            }
        }
        diag::mark(&mut self.profiler, "probe");
        self.probe_writes(0);
        diag::mark(&mut self.profiler, "prep-sort");
        // the drum's panels in the order the game's ordering table draws them: far first
        for m in sky {
            self.sort_mesh(m, sky_view_proj, cam.sky_cull);
        }
        // (round 24: the sort-skip hit rate, once a second — the meters are cumulative
        // since the stage loaded, so the rate converges on how often a re-sort repeats
        // its previous inputs exactly. Near 0, skipping is useless and the fix is a
        // cheaper sort; high, skipping works for static-camera scenes.)
        #[cfg(not(target_arch = "wasm32"))]
        {
            let now = std::time::Instant::now();
            if self.sort_skip_log.is_none_or(|t| now.duration_since(t).as_secs() >= 1) {
                self.sort_skip_log = Some(now);
                let (same, changed) = sky.iter().map(|m| m.sort_meter.borrow()).fold((0u64, 0u64), |(s, c), meter| (s + meter.same, c + meter.changed));
                let n = same + changed;
                if n > 0 {
                    log::info!("sort-skip: {same} of {n} sort_mesh calls repeated their inputs exactly ({:.1}% hit rate)", 100.0 * same as f64 / n as f64);
                }
                // (round 26: the order log — how often a sort left the index order unchanged,
                // so the index buffer was not rewritten, and the per-frame sky cost)
                let (kept, rewritten) = sky.iter().fold((0u64, 0u64), |(s, c), m| (s + m.order_same.get(), c + m.order_changed.get()));
                let (tris, bytes) = sky.iter().filter_map(|m| m.sorted.as_ref().map(|(_, t)| (t.len(), u64::from(m.count) * 4))).fold((0usize, 0u64), |(a, b), (t, y)| (a + t, b + y));
                log::info!(
                    "sort-order: {kept} of {} sort_mesh calls left the index order unchanged (write skipped); sky triangles {tris}, index bytes {bytes} per frame, cull-off meshes {}",
                    kept + rewritten,
                    sky.iter().filter(|_| !cam.sky_cull).count()
                );
                // (round 27, DeepSeek reply #3: the largest sky meshes, so the next log
                // shows whether one huge mesh or many small ones carry the triangles)
                let sizes: Vec<(usize, usize)> = sky.iter().filter_map(|m| m.sorted.as_ref().map(|(_, t)| (t.len(), m.count as usize))).collect();
                let top = top_n_by_triangles(sizes, 5);
                log::info!("sort-largest: top-5 sky meshes by triangles: {}", top.iter().map(|(t, c)| format!("{t}t/{c}i")).collect::<Vec<_>>().join(", "));
            }
        }
        // (round 25: the strips list arrives prebuilt — `build_strips` at stage load, cached on
        // the scene — so the frame no longer rebuilds it from 5616 meshes. The mark stays: the
        // profiler's prep-strips phase now reads ~0, which is the point.)
        diag::mark(&mut self.profiler, "prep-strips");
        // (the statics the camera can see, once per frame: the main, strips, floor-shadow and glow
        // passes all test the same bounds through the same floor and view_proj — one off_screen per
        // static per frame instead of one per pass; `no_cull` marks every static visible, so the
        // passes all draw it — the culling A/B)
        diag::mark(&mut self.profiler, "prep-visible");
        let prep_path = if statics.is_empty() {
            PrepVisiblePath::Empty
        } else if tog.no_cull {
            PrepVisiblePath::NoCull
        } else if StaticsVisibleCache::fast_path(self.visible_cache.get(), statics) {
            PrepVisiblePath::Fast
        } else {
            PrepVisiblePath::Mixed
        };
        let prep_t0 = self.profiler.is_some().then(std::time::Instant::now);
        if tog.no_cull || prep_path == PrepVisiblePath::Fast {
            // no_cull, or (round 53) every static is a cell mesh so the generic predicate is
            // all-true anyway: one fill instead of walking every StaticMesh.
            self.visible.clear();
            self.visible.resize(statics.len(), true);
        } else {
            statics_visible(statics.iter().map(|m| (&m.bounds, m.cells)), cam.floor, view_proj, &mut self.visible);
            // (round 54: only a different list recomputes the verdict — a mixed list
            // no longer re-walks every `cells` flag each frame just to re-cache false)
            if StaticsVisibleCache::stale(self.visible_cache.get(), statics) {
                self.visible_cache.set(Some(StaticsVisibleCache::of(statics)));
            }
        }
        if let Some(t0) = prep_t0 {
            self.prep_visible_split.record(prep_path, nanos_to_us(t0.elapsed()));
            if let Some(line) = self.prep_visible_split.check_flush(std::time::Instant::now()) {
                log::info!("{line}");
            }
        }

        // Ledger 143 ScreenEvidence: sampled projected-bounds census.
        if tog.evidence_probe {
            self.screen_evidence_frames += 1;
            if self.screen_evidence_frames % 120 == 1 {
                let scene = [((self.config.width as f32 * self.settings.scale).round()).max(1.0), ((self.config.height as f32 * self.settings.scale).round()).max(1.0)];
                let clip = view_proj * cam.floor;
                let mut ev = diag::ScreenEvidence { scene_px: f64::from(scene[0] * scene[1]), ..Default::default() };
                for (m, vis) in statics.iter().zip(self.visible.iter()) {
                    if !vis {
                        continue;
                    }
                    let mut lo = [f32::INFINITY; 2];
                    let mut hi = [f32::NEG_INFINITY; 2];
                    let mut behind = false;
                    for i in 0..8 {
                        let c = Vec3::select(glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0), m.bounds[1], m.bounds[0]);
                        let p = clip * c.extend(1.0);
                        if !(p.w > 0.0 && p.is_finite()) {
                            behind = true;
                            break;
                        }
                        let ndc = [p.x / p.w, p.y / p.w];
                        lo = [lo[0].min(ndc[0]), lo[1].min(ndc[1])];
                        hi = [hi[0].max(ndc[0]), hi[1].max(ndc[1])];
                    }
                    let px = if behind {
                        None
                    } else {
                        let w = (hi[0].clamp(-1.0, 1.0) - lo[0].clamp(-1.0, 1.0)).max(0.0) * 0.5 * scene[0];
                        let h = (hi[1].clamp(-1.0, 1.0) - lo[1].clamp(-1.0, 1.0)).max(0.0) * 0.5 * scene[1];
                        Some(f64::from(w * h))
                    };
                    ev.record(m.blend, u64::from(m.count / 3), px);
                }
                log::info!("{}", ev.summary());
            }
        }
        // Tekken Tag's shadows: alpha zero contributes nothing, and must not fall through to the opaque legacy pass.
        let active_shadow = visible_shadow(cam.shadow);
        let map_shadow = active_shadow.and_then(|s| s.alpha);
        // (its picture about the fighters, reaching its half size past each, as the PS2's one about each fighter)
        let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z);
        let (centre, half) = active_shadow.and_then(|s| s.around).map_or((cam.target, SHADOW_HALF), |[a, b]| ((a + b) / 2.0, SHADOW_HALF + flat(a - b).length() / 2.0));
        // (Tekken Tag's: in the frame's sRGB bytes, where it has a plain view)
        let gamma = cam.gamma && !self.overlay_format().is_srgb();
        // (ledger 90 opt-in: plain texture views only inside the gamma path)
        let plain_gamma = tog.gamma_plain_textures && gamma;
        let g = Globals {
            view_proj: view_proj.to_cols_array_2d(),
            sky_view_proj: sky_view_proj.to_cols_array_2d(),
            floor: cam.floor.to_cols_array_2d(),
            hit_colour: cam.hit_light.map_or([0.0; 4], |(c, _)| [c[0], c[1], c[2], 0.0]),
            hit_pos: cam.hit_light.map_or([0.0; 4], |(_, p)| [p.x, p.y, p.z, 1.0]),
            light_dir: cam.light.map_or(DEFAULT_LIGHT, |l| l.toward).normalize().extend(0.0).to_array(),
            floor_clip: cam.floor_clip.unwrap_or([0.0; 4]),
            eye: cam.eye.extend(1.0).to_array(),
            forward: (cam.target - cam.eye).normalize_or_zero().extend(0.0).to_array(),
            cutaway: cam.cutaway.map_or([0.0; 4], |(p, m)| [p[0].x, p[0].y, p[0].z, m]),
            cutaway2: cam.cutaway.map_or([0.0; 4], |(p, _)| [p[1].x, p[1].y, p[1].z, f32::from(u8::from(cam.cutaway_all))]),
            near_cut: [cam.near_cut.unwrap_or(0.0), f32::from(u8::from(cam.near_cut.is_some())), cam.scenery_cut, 0.0],
            key_color: cam.light.map_or([0.0; 4], |l| [l.key.x, l.key.y, l.key.z, if l.more.is_some() { 2.0 } else { 1.0 }]),
            ambient: cam.light.map_or([0.0; 4], |l| l.ambient.extend(0.0).to_array()),
            material: cam.light.map_or([0.0; 4], |l| l.material.extend(0.0).to_array()),
            fill: cam.light.map_or([0.0; 4], |l| l.fill.extend(0.0).to_array()),
            shadow: active_shadow.map_or([0.0; 4], |s| [s.toward.x / s.toward.y, s.toward.z / s.toward.y, s.floor, 1.0]),
            shadow_map: map_shadow.map_or([0.0; 4], |a| [centre.x, centre.z, 1.0 / half, a]),
            floor_levels: cam.floor_levels.map_or([0.0; 4], |l| l.limits),
            floor_cell: cam.floor_levels.map_or([0.0; 4], |l| [l.half[0], l.half[1], 1.0, l.reach]),
            floor_window: cam.floor_levels.map_or([0.0; 4], |l| [l.window[0], l.window[1], l.cell[0], l.cell[1]]),
            floor_centre: cam.floor_levels.map_or([0.0; 4], |l| [l.centre[0], l.centre[1], proj.y_axis.y / proj.x_axis.x, 0.0]),
            shadow_colour: active_shadow.map_or([0.0; 4], |s| {
                // sRGB to the frame's linear colour (as it is on its sRGB bytes)
                let lin = |v: f32| {
                    if gamma {
                        v
                    } else if v <= 0.04045 {
                        v / 12.92
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                };
                [lin(s.colour.x), lin(s.colour.y), lin(s.colour.z), 1.0]
            }),
            lights: cam.light.and_then(|l| l.more).map_or([[0.0; 4]; 4], |[(c1, l1), (c2, l2)]| {
                [l1.normalize_or_zero().extend(0.0).to_array(), c1.extend(0.0).to_array(), l2.normalize_or_zero().extend(0.0).to_array(), c2.extend(0.0).to_array()]
            }),
            sky_eye: cam.sky.inverse().transform_point3(cam.eye).extend(f32::from(u8::from(cam.sky_rows))).to_array(),
            view_x: view.row(0).to_array(),
            view_y: view.row(1).to_array(),
            fog_colour: cam.fog.map_or([0.0; 4], |(c, _)| {
                let lin = |v: f32| {
                    if gamma || v <= 0.04045 {
                        if gamma {
                            v
                        } else {
                            v / 12.92
                        }
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                };
                [lin(c[0]), lin(c[1]), lin(c[2]), 1.0]
            }),
            gamma: [f32::from(u8::from(gamma)), f32::from(u8::from(cam.sky_scene)), f32::from(u8::from(plain_gamma)), 0.0],
            grass_grid: cam.grass.map_or([0.0; 4], |l| [l.first[0], l.first[1], l.cell[0], l.cell[1]]),
            grass_info: cam.grass.map_or([0.0; 4], |l| [l.row as f32, l.rows as f32, l.size, 1.0]),
            fog_line: cam.fog.map_or([0.0; 4], |(_, l)| [l[0], l[1], 0.0, 1.0]),
            enhance: [f32::from(u8::from(self.settings.soft_shadows)), 0.0, 0.0, 0.0],
            floor_grid: cam.floor_shades.map_or([0.0; 4], |f| [f.centre[0], f.centre[1], f.tile, (self.config.height as f32 * self.settings.scale).round().max(1.0) / 480.0]),
        };
        // Ledger 148: uploaded beside Globals every frame (zero-filled when absent, as before).
        let arrays = StageArrays {
            grass: cam.grass.map_or([[0.0; 4]; GRASS], |l| l.moves),
            floor_shades: std::array::from_fn(|i| std::array::from_fn(|k| cam.floor_shades.and_then(|f| f.shades.get(4 * i + k).copied()).map_or(0.0, f32::from))),
        };
        // The shadow-picture shaders read only these six global floats and the ordered first four
        // shadow-bearing models' immutable shadow geometry/current bone-buffer contents. Stage
        // geometry and floor transforms are consumers of this texture, not producers of its pixels.
        let shadow_key = map_shadow.map(|_| ShadowPictureKey {
            globals: [g.shadow[0], g.shadow[1], g.shadow[2], g.shadow_map[0], g.shadow_map[1], g.shadow_map[2]].map(f32::to_bits),
            models: models.iter().filter(|m| m.shadow.is_some()).take(self.shadow_map_pipelines.len()).map(|m| (m.shadow_identity, m.shadow_revision.load(Relaxed))).collect(),
        });
        // (round 27: the frame's cell cull, shared by the per-static probe and the batch
        // cull — one formula, so a batch is only culled when every member would be. The
        // window is built from the same vectors the Globals above are built from. The grass
        // pad is per mesh (or per batch union): the lattice's largest vector plus the
        // mesh's own max height — `grass_move` moves a vertex by a lattice vector (at most
        // L) and down by up to its own height (its second term is `y * (1 - h)`, `h` in
        // [0,1]), so L + max(hi.y, 0) bounds it; when there is no grass the pad is exactly
        // 0. `cam.floor` is a pure translation (the app sets it from one, the default is the
        // identity), so the local pad maps 1:1 to world space. The shader's cell-LEVEL drop
        // is not modelled — it only drops more, so ignoring it keeps the cull conservative.
        // The per-static count is still measure-only, but the batch cull IS enabled in the
        // main pass; the counts are logged only while profiling, so the measurement costs
        // nothing when logging is off.)
        let grass_lattice = cam.grass.map(|g| g.moves.iter().map(|m| (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt()).fold(0.0, f32::max));
        let frame_cull = cell_cull::FrameCull { view_proj, place: cam.floor, window: cell_cull::CellWindow::from_globals(g.floor_cell, g.floor_window, g.floor_centre, 0.0), grass_lattice };
        if self.profiler.is_some() {
            let would_cull = statics.iter().filter(|m| frame_cull.off(m.bounds, m.cell_span)).count();
            self.last_would_cull = (u32::try_from(would_cull).unwrap_or(u32::MAX), u32::try_from(statics.len()).unwrap_or(u32::MAX));
            self.last_would_cull_batches = batched.map_or((0, 0), |bs| bs.count_off(&frame_cull, |b| b == 0 || b == 4));
        }
        self.queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&g));
        self.queue.write_buffer(&self.stage_arrays, 0, bytemuck::bytes_of(&arrays));

        diag::mark(&mut self.profiler, "surface");
        // (round 27, Manus Job 4: the offscreen A/B path skips the surface entirely, so the
        // frame lands in the offscreen texture `capture()` reads.)
        let frame = if offscreen {
            None
        } else {
            match &self.surface {
                Some(surface) => {
                    let t_acquire = self.profiler.is_some().then(std::time::Instant::now);
                    #[cfg(not(target_arch = "wasm32"))]
                    if gap_on {
                        gap_acq.0 = t_acquire;
                    }
                    let tex = surface.get_current_texture();
                    #[cfg(not(target_arch = "wasm32"))]
                    if gap_on {
                        gap_acq.1 = Some(std::time::Instant::now());
                    }
                    if let Some(t) = t_acquire {
                        let us = nanos_to_us(t.elapsed());
                        let (occ, other) = match &tex {
                            wgpu::CurrentSurfaceTexture::Occluded => (true, false),
                            wgpu::CurrentSurfaceTexture::Success(_) | wgpu::CurrentSurfaceTexture::Suboptimal(_) => (false, false),
                            _ => (false, true),
                        };
                        self.submit_split.record_acquire(us, occ, other);
                        #[cfg(not(target_arch = "wasm32"))]
                        if self.toggles.present_probe {
                            self.counts.record_present_probe(true, us);
                        }
                    }
                    match tex {
                        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
                        wgpu::CurrentSurfaceTexture::Occluded => return Ok(RenderStats { skipped: 1, ..stats }), // window hidden: skip the frame
                        other => {
                            log::warn!("surface: {other:?}; reconfiguring");
                            surface.configure(&self.device, &self.config);
                            return Ok(stats);
                        }
                    }
                }
                None => None,
            }
        };
        let frame_view = match &frame {
            Some(f) => f.texture.create_view(&wgpu::TextureViewDescriptor { format: Some(self.frame_format), ..Default::default() }),
            None => self.offscreen.as_ref().context("no render target")?.create_view(&Default::default()),
        };
        // the 3D (and the HUD under the fighters) into the scene's target at the render scale, or the frame
        let overlay_format = self.overlay_format();
        // (the texture filter: 0 sharp, 1 smooth, 2 filtered; +3 plain views, ledger 90)
        let smooth = frame_texture_filter(if self.settings.mipmaps || tog.texture_mips { 2 } else { usize::from(self.settings.smooth_textures) }, plain_gamma);
        let scene = self.scene_target(if gamma { overlay_format } else { self.frame_format }).map(|t| {
            let ov = wgpu::TextureViewDescriptor { format: Some(overlay_format), ..Default::default() };
            (t.colour.create_view(&Default::default()), t.colour.create_view(&ov), t.depth.clone(), t.size)
        });
        // the frame before, wanted by a mesh: what the 3D is drawn in, its 4:3 middle (the original's picture) copied
        // after it
        let source = match (&self.scene, &frame) {
            (Some(t), _) if scene.is_some() => Some(t.colour.clone()),
            (_, Some(f)) => self.config.usage.contains(wgpu::TextureUsages::COPY_SRC).then(|| f.texture.clone()),
            (_, None) => self.offscreen.clone(),
        }
        .filter(|_| sky.iter().any(|m| m.blend == 5));
        let rect = source.as_ref().map(|s| {
            let (w, h) = (s.width(), s.height());
            let (cw, ch) = if w * 3 > h * 4 { (h * 4 / 3, h) } else { (w, w * 3 / 4) };
            (wgpu::Origin3d { x: (w - cw) / 2, y: (h - ch) / 2, z: 0 }, wgpu::Extent3d { width: cw.max(1), height: ch.max(1), depth_or_array_layers: 1 })
        });
        if let (Some(s), Some((_, size))) = (&source, rect) {
            if self.previous.as_ref().is_none_or(|p| p.0.size() != size || p.0.format() != s.format()) {
                let (format, srgb) = (s.format(), s.format().add_srgb_suffix());
                let plain = format.remove_srgb_suffix();
                let views = [srgb, plain];
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("previous frame"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &views,
                });
                // (sampled through its sRGB view: its bytes are the frame's; the plain
                // view beside it serves ledger 90's gamma_plain_textures A/B)
                let group = self.bind(&texture.create_view(&wgpu::TextureViewDescriptor { format: Some(srgb), ..Default::default() }), &self.sampler);
                let plain_group = self.bind(&texture.create_view(&wgpu::TextureViewDescriptor { format: Some(plain), ..Default::default() }), &self.sampler);
                self.previous = Some((texture, group, plain_group));
            }
        }
        // anti-aliased: the passes draw into the samples, resolved into the scene's target
        let msaa = self.scene.as_ref().and_then(|t| t.msaa.as_ref().map(|m| (m.2.clone(), m.3.clone(), t.reload[usize::from(gamma)].clone())));
        // the glow's pipelines and targets, wanted with something added to glow
        let glows = !tog.glow
            && self.settings.glow
            && (particles.is_some_and(|p| !p.additive.is_empty() || !p.soft_add.is_empty() || !p.flat_add.is_empty() || p.sheets.iter().any(|s| !s.2.is_empty()))
                || statics.iter().chain(sky).any(|m| m.blend == 1 && !m.flat));
        if glows {
            let size = scene.as_ref().map_or([self.config.width, self.config.height], |s| s.3).map(|d| (d / 2).max(1));
            self.glow_target(size);
        }
        // (round 54, ChatGPT floor-shadow+glow: one prepared frame cull shared by the
        // floor-shadow and glow-depth batch tests, built only when either can run;
        // equivalence with `FrameCull::off` is cell_cull's differential tests)
        let prepared_effect_cull = ((!tog.floor_shadow && map_shadow.is_some()) || glows).then(|| frame_cull.prepare());
        let pipes = &self.pipes[usize::from(gamma)];
        let view_tex = match &scene {
            Some(s) if gamma => s.1.clone(),
            Some(s) => s.0.clone(),
            None if gamma => {
                let desc = wgpu::TextureViewDescriptor { format: Some(overlay_format), ..Default::default() };
                match &frame {
                    Some(f) => f.texture.create_view(&desc),
                    None => self.offscreen.as_ref().context("no render target")?.create_view(&desc),
                }
            }
            None => frame_view.clone(),
        };
        let depth_view = scene.as_ref().map_or_else(|| self.depth.clone(), |s| s.2.clone());
        let (resolved, view_tex, depth_view) = match &msaa {
            Some((c, d, _)) => (Some(view_tex), c.clone(), d.clone()),
            None => (None, view_tex, depth_view),
        };
        let line_buf = (!lines.is_empty()).then(|| self.stage(bytemuck::cast_slice(lines)));
        let blobs = std::mem::take(&mut self.blobs);
        // (ledger 99, opt-in `no_particle_shadows`: staging nothing for the blob/
        // particle paths makes every downstream draw — characters and the glow
        // redraw alike — skip them, and saves the staging writes too)
        let blob_buf = (!tog.no_particle_shadows && !blobs.is_empty()).then(|| (self.stage(bytemuck::cast_slice(&blobs)), blobs.len() as u32));
        let flat_bufs: Vec<(&wgpu::RenderPipeline, wgpu::Buffer, u32)> = particles
            .filter(|_| !tog.no_particle_shadows)
            .map(|p| {
                [
                    (if tog.particle_slim_varyings { &pipes.particle_alpha_slim } else { &pipes.particle_alpha }, p.flat_alpha),
                    (if tog.particle_slim_varyings { &pipes.particle_add_slim } else { &pipes.particle_add }, p.flat_add),
                ]
                .into_iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(pipe, v)| (pipe, self.stage(bytemuck::cast_slice(v)), v.len() as u32))
                .collect()
            })
            .unwrap_or_default();
        let bufs = |list: Vec<(&'static str, &[StaticVertex])>| -> Vec<(&wgpu::RenderPipeline, wgpu::Buffer, u32)> {
            let pipe = |k: &str| match (k, tog.particle_slim_varyings) {
                ("alpha", true) => &pipes.particle_alpha_slim,
                ("add", true) => &pipes.particle_add_slim,
                ("soft_alpha", true) => &pipes.soft_alpha_slim,
                (_, true) => &pipes.soft_add_slim,
                ("alpha", false) => &pipes.particle_alpha,
                ("add", false) => &pipes.particle_add,
                ("soft_alpha", false) => &pipes.soft_alpha,
                _ => &pipes.soft_add,
            };
            list.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (pipe(k), self.stage(bytemuck::cast_slice(v)), v.len() as u32)).collect()
        };
        // the atlas's, then each sheet's
        let particle_bufs: Vec<(&Texture, Vec<(&wgpu::RenderPipeline, wgpu::Buffer, u32)>)> = particles
            .filter(|_| !tog.no_particle_shadows)
            .map(|p| {
                let mut out = vec![(p.texture, bufs(vec![("alpha", p.alpha), ("add", p.additive), ("soft_alpha", p.soft_alpha), ("soft_add", p.soft_add)]))];
                out.extend(p.sheets.iter().map(|(t, a, b)| (&**t, bufs(vec![("soft_alpha", a), ("soft_add", b)]))));
                out
            })
            .unwrap_or_default();
        // (hoisted out of the closure below, so it captures only `offscreen`: a whole-`self` borrow here would
        // clash with the profiler marks further down)
        let overlay_format = self.overlay_format();
        let overlay_view = || -> Result<wgpu::TextureView> {
            let desc = wgpu::TextureViewDescriptor { format: Some(overlay_format), ..Default::default() };
            Ok(match &frame {
                Some(f) => f.texture.create_view(&desc),
                None => self.offscreen.as_ref().context("no render target")?.create_view(&desc),
            })
        };
        #[cfg(not(target_arch = "wasm32"))]
        if okm_on {
            okm_sub_s = diag::okm1_now_us();
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        let timestamp_slot = if self.profiler.is_some() { self.gpu_timestamps.as_mut().and_then(gpu_timing::GpuTimestamps::reserve) } else { None };
        let timestamp_queries = timestamp_slot.and_then(|slot| self.gpu_timestamps.as_ref().map(|timestamps| timestamps.query_set(slot).clone()));
        let timestamp_mask = std::cell::Cell::new(0u16);
        let marker_mask = std::cell::Cell::new(0u8);
        let write_marker = |pass: &mut wgpu::RenderPass<'static>, marker: gpu_timing::Marker| {
            if tog.main_character_timestamp_probe {
                if let Some(queries) = timestamp_queries.as_ref() {
                    pass.write_timestamp(queries, marker.query_index());
                    marker_mask.set(marker_mask.get() | marker.bit());
                }
            }
        };
        // (round 28: the frame's gathered sky ranges, recorded before any pass reads an
        // index buffer — one write into the staging buffer, then the GPU copies)
        diag::mark(&mut self.profiler, "sky-upload");
        Self::record_sky_uploads(&self.device, &self.queue, &mut self.sky_uploads, &mut self.sky_staging, &mut self.sky_unsubmitted, &mut enc);
        diag::mark(&mut self.profiler, "anim-upload");
        Self::record_anim_uploads(&self.device, &self.queue, &self.anim, &mut self.anim_staging, &mut enc);
        diag::mark(&mut self.profiler, "bone-upload");
        Self::record_bone_uploads(&self.device, &self.queue, &self.bone_anim, &mut self.bone_staging, &mut enc, &self.counts, self.profiler.is_some());
        // the stage's fill (sRGB) in the frame's linear colour, else the default
        let fill = cam.background.map_or(self.clear, |c| {
            let lin = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let byte = |v: u8| v as f64 / 255.0;
            if gamma {
                return wgpu::Color { r: byte(c[0]), g: byte(c[1]), b: byte(c[2]), a: 1.0 };
            }
            wgpu::Color { r: lin(c[0]), g: lin(c[1]), b: lin(c[2]), a: 1.0 }
        });
        let pass_desc = |label, clear: bool| {
            let colour = if clear { wgpu::LoadOp::Clear(fill) } else { wgpu::LoadOp::Load };
            let depth = if clear { wgpu::LoadOp::Clear(1.0) } else { wgpu::LoadOp::Load };
            (label, colour, depth, wgpu::StoreOp::Store)
        };
        let begin = |enc: &mut wgpu::CommandEncoder,
                     (label, colour, depth, depth_store): (&'static str, wgpu::LoadOp<wgpu::Color>, wgpu::LoadOp<f32>, wgpu::StoreOp),
                     timestamp_pass: Option<gpu_timing::Pass>| {
            let timestamp_writes = timestamp_pass.and_then(|pass| {
                timestamp_queries.as_ref().map(|queries| {
                    timestamp_mask.set(timestamp_mask.get() | pass.mask());
                    gpu_timing::writes(queries, pass)
                })
            });
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view_tex,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: colour, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &depth_view, depth_ops: Some(wgpu::Operations { load: depth, store: depth_store }), stencil_ops: None }),
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            .forget_lifetime()
        };
        // the samples resolved into the scene's target
        let resolve = |enc: &mut wgpu::CommandEncoder, timestamp_pass: gpu_timing::Pass| {
            let Some(target) = &resolved else { return };
            let timestamp_writes = timestamp_queries.as_ref().map(|queries| {
                timestamp_mask.set(timestamp_mask.get() | timestamp_pass.mask());
                gpu_timing::writes(queries, timestamp_pass)
            });
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("resolve"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view_tex,
                    depth_slice: None,
                    resolve_target: Some(target),
                    // (round 14: the MSAA surface is never read after the resolve — the next
                    // frame clears it, and the glow add and blit read the resolved target —
                    // so its contents are discarded, not stored)
                    ops: pass_ops::load_color_discard(),
                })],
                depth_stencil_attachment: None,
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        };
        // (a drum drawn first is no model over the floor: a wall, a drum around the camera)
        let sky_depth = cam.sky_depth && !cam.sky_first;
        // (the frame's visibility, read by every pass below: a shared borrow of one field — the
        // passes only read it, and the last read is the glow colour pass, so the borrow ends
        // before `capture_next` is written at the end of the frame)
        let visible = &self.visible;
        // (ledger 85, ChatGPT round 93: draw_skinned is defined before the stage pass so the
        // early models can draw inside it, after the strips — one tile pass boundary fewer on
        // Mali; overlay/shadow/characters order unchanged. In test builds the old separate
        // early pass is retained, because the separate-strips test drops the stage pass.)
        // the characters' opaque primitives, then their blended layers
        // (round 55, DeepSeek adapted to the Manus model view: draws through DrawState,
        // pipeline set lazily on first draw per slot so empty blend pipelines cost no
        // wgpu call; one early/front classification snapshot shared by both passes
        // instead of two Vec<&SkinnedModel> partitions per frame. Groups/buffers rebind
        // per model — distinct resources, nothing exact to dedupe beyond pipeline sets
        // and the single-model buffer repeat DrawState already handles.)
        let draw_skinned = |pass: &mut wgpu::RenderPass<'static>,
                            is_early: &[bool],
                            want_early: bool,
                            same_layout: bool,
                            ttt_frag_fast: bool,
                            ttt_light_fast: bool,
                            skinned_slim: bool,
                            stats: &mut RenderStats,
                            calls: &mut crate::diag::CallBreakdown| {
            let mut state = crate::draw_state::DrawState::default();
            let set_skinned_pipeline = |state: &mut crate::draw_state::DrawState, pass: &mut wgpu::RenderPass<'static>, p: &wgpu::RenderPipeline| {
                if same_layout {
                    state.pipeline_same_layout(pass, p);
                } else {
                    state.pipeline(pass, p);
                }
            };
            // (ledger 94: fast pipelines only for the characters pass, never early/stage models)
            let light_fast = ttt_light_fast && !want_early;
            let fast = ttt_frag_fast && !want_early;
            // (ledger 118: caller CPU-gates slim on Tag mode; never early)
            // (ledger 128: caller gates early slim; light_fast stays non-early)
            let slim = skinned_slim;
            let opaque_pipeline = if slim && light_fast && tog.skin_zero_skip {
                &pipes.skinned_pipeline_slim_light_fast_zero_skip
            } else if slim && light_fast {
                &pipes.skinned_pipeline_slim_light_fast
            } else if slim && tog.skin_zero_skip {
                &pipes.skinned_pipeline_slim_zero_skip
            } else if slim {
                &pipes.skinned_pipeline_slim
            } else if light_fast {
                &pipes.skinned_pipeline_light_fast
            } else if fast {
                &pipes.skinned_pipeline_ttt_fast
            } else {
                &pipes.skinned_pipeline
            };
            let blend_pipelines = if slim && light_fast && tog.skin_zero_skip {
                &pipes.skinned_blend_pipelines_slim_light_fast_zero_skip
            } else if slim && light_fast {
                &pipes.skinned_blend_pipelines_slim_light_fast
            } else if slim && tog.skin_zero_skip {
                &pipes.skinned_blend_pipelines_slim_zero_skip
            } else if slim {
                &pipes.skinned_blend_pipelines_slim
            } else if light_fast {
                &pipes.skinned_blend_pipelines_light_fast
            } else if fast {
                &pipes.skinned_blend_pipelines_ttt_fast
            } else {
                &pipes.skinned_blend_pipelines
            };
            for (i, m) in models.iter().enumerate() {
                if is_early.get(i).copied().unwrap_or(false) != want_early {
                    continue;
                }
                // (round 36, Manus submit-audit2: a model whose primitives are all blended has an
                // empty opaque range — skip its setters and draw; triangles still count, the
                // blended layers below draw them)
                if m.blend_from > 0 {
                    set_skinned_pipeline(&mut state, pass, opaque_pipeline);
                    state.group(pass, 1, m.texture.group(smooth));
                    state.group(pass, 2, &m.bones_group);
                    state.vertex0(pass, &m.vbuf, 0..m.vbuf.size());
                    state.index(pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.blend_from, 0, 0..1);
                    stats.draw_calls += 1;
                    calls.fighters += 1;
                }
                stats.triangles += m.count / 3;
            }
            // (Law's satin: the environment-mapped opaque layer, multiplied by the next one's alpha, the third added)
            for (k, pipe) in blend_pipelines.iter().enumerate() {
                for (i, m) in models.iter().enumerate() {
                    if is_early.get(i).copied().unwrap_or(false) != want_early {
                        continue;
                    }
                    let Some((from, to)) = blend_range(m.blend_from, m.layers, m.count, k) else { continue };
                    set_skinned_pipeline(&mut state, pass, pipe);
                    state.group(pass, 1, m.texture.group(smooth));
                    state.group(pass, 2, &m.bones_group);
                    state.vertex0(pass, &m.vbuf, 0..m.vbuf.size());
                    state.index(pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(from..to, 0, 0..1);
                    stats.draw_calls += 1;
                    calls.fighters += 1;
                }
            }
        };
        let mut early_stack = [false; EARLY_STACK_CAP];
        let is_early: &[bool];
        diag::mark(&mut self.profiler, "stage");
        {
            let mut pass = begin(&mut enc, pass_desc("stage", true), Some(gpu_timing::Pass::Main));
            write_marker(&mut pass, gpu_timing::Marker::StageBegin);
            // (round 54, ChatGPT stage-pass: one pass-local DrawState for backdrop,
            // sky-first and the main buckets; strips keep their own fresh state)
            let mut draw_state = crate::draw_state::DrawState::default();
            pass.set_bind_group(0, &self.globals_group, &[]);
            // the 2D pictures behind everything, their 4:3 picture's x brought to the window's
            let squeeze = (4.0 / 3.0) / self.aspect();
            for (texture, vertices) in &self.backdrop {
                let vertices: Vec<StaticVertex> = vertices.iter().map(|v| StaticVertex { pos: [v.pos[0] * squeeze, v.pos[1], 0.0], ..*v }).collect();
                let vbuf = self.stage(bytemuck::cast_slice(&vertices));
                draw_state.pipeline(&mut pass, if tog.sky_slim_varyings { &pipes.backdrop_pipeline_slim } else { &pipes.backdrop_pipeline });
                draw_state.group(&mut pass, 1, texture.group(smooth));
                pass.set_vertex_buffer(0, vbuf.slice(..));
                pass.draw(0..vertices.len() as u32, 0..1);
                stats.draw_calls += 1;
            }
            draw_state.pipeline(&mut pass, if tog.sky_slim_varyings { &pipes.sky_pipeline_slim } else { &pipes.sky_pipeline });
            let mut binder = SpinBinder::new();
            for m in sky.iter().filter(|m| m.first) {
                draw_state.group(&mut pass, 1, m.texture.group(smooth));
                let g = self.spin_group(m);
                if binder.needs(g) {
                    pass.set_bind_group(2, g, &[]);
                }
                draw_state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                draw_state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                let kept = m.kept.get();
                pass.draw_indexed(0..kept, 0, 0..1);
                stats.draw_calls += 1;
                stats.triangles += kept / 3;
            }
            // the drum goes after the floor without depth (the game's OT 1010 vs 1021), or first on the stage
            // stages.json names; a model with depth after the floor, against its depth
            let drum = if tog.sky_slim_varyings {
                if sky_depth {
                    &pipes.sky_depth_pipeline_slim
                } else {
                    &pipes.sky_pipeline_slim
                }
            } else if sky_depth {
                &pipes.sky_depth_pipeline
            } else {
                &pipes.sky_pipeline
            };
            let order = if cam.sky_first { [(drum, sky), (&pipes.static_pipeline, statics)] } else { [(&pipes.static_pipeline, statics), (drum, sky)] };
            let mut binder = SpinBinder::new();
            for (pipeline, meshes) in order {
                // (the grass's full texels: a sky mesh's cut as the drum's)
                let slim_statics = std::ptr::eq(pipeline, &pipes.static_pipeline) && tog.static_slim_varyings;
                let pipeline = if slim_statics { &pipes.static_pipeline_slim } else { pipeline };
                let full = if slim_statics {
                    &pipes.static_z_pipeline_slim
                } else if std::ptr::eq(pipeline, &pipes.static_pipeline) {
                    &pipes.static_z_pipeline
                } else {
                    pipeline
                };
                // (a stage mesh the camera cannot see is not drawn: its bounds through the floor — never a
                // floor-cell mesh, whose vertices the shader moves by whole windows, and never the drum's
                // meshes, which are placed by the sky, not the floor)
                let is_statics = slim_statics || std::ptr::eq(pipeline, &pipes.static_pipeline);
                let ordered = if is_statics && !tog.statics { batched.and_then(|bs| bs.ordered()) } else { None };
                let batch_cull = (!(tog.no_cull || tog.no_cell_cull)).then_some(&frame_cull);
                // Ledger 144: loose statics share the batches' conservative FrameCull
                // (wrap/reach/plain/UNBOUNDED modelled); off with no_cull/no_cell_cull.
                let loose_cull = (tog.loose_cell_cull && batch_cull.is_some()).then(|| frame_cull.prepare());
                // Ledger 145: member trim shares the prepared cull; off with no_cull/no_cell_cull.
                let batch_trim = (tog.batch_trim && batch_cull.is_some()).then(|| frame_cull.prepare());
                for (blend, pipeline) in [(0, pipeline), (5, pipeline), (4, full)] {
                    draw_state.pipeline(&mut pass, pipeline);
                    // (ledger 103, DeepSeek, opt-in: group 2 goes through the
                    // DrawState cache below, so the blend 0 -> 5 -> 4
                    // same-drum-pipeline boundaries can skip a redundant
                    // spin-group re-bind; default off keeps the per-blend
                    // `binder.reset()` exactly as before)
                    if !tog.main_batch_spin_dedup {
                        binder.reset();
                    }
                    let previous_group = if blend == 5 { self.previous.as_ref().map(|p| if plain_gamma { &p.2 } else { &p.1 }) } else { None };
                    // (round 32, DeepSeek ordered-planner job: with the ordered plan
                    // built, this bucket's batches and loose statics draw interleaved
                    // in static index order — the per-mesh order — with the same keep
                    // tests as the default loops below. Blend 5 has no batches, so its
                    // bucket is loose-only, exactly as per-mesh. Sky meshes never take
                    // this path: the batches are statics only.)
                    if is_statics && !tog.statics {
                        if let Some(order) = ordered {
                            let cull = batch_cull;
                            for item in order {
                                match item {
                                    static_batch::DrawItem::Batch(bid) => {
                                        let Some(b) = batched.and_then(|bs| bs.batches.get(*bid)) else { continue };
                                        if b.blend != blend || cull.is_some_and(|c| b.off(c)) {
                                            continue;
                                        }
                                        draw_state.group(&mut pass, 1, b.texture.group(smooth));
                                        draw_state.vertex0(&mut pass, &b.vbuf, 0..b.vbuf.size());
                                        draw_state.index(&mut pass, &b.ibuf, 0..b.ibuf.size(), b.format);
                                        let (draws, tris, saved) = b.draw_ranges(&mut pass, batch_trim.as_ref());
                                        stats.draw_calls += draws;
                                        calls.main_batches += draws;
                                        calls.batch_tris_submitted = calls.batch_tris_submitted.saturating_add(tris);
                                        calls.batch_tris_saved = calls.batch_tris_saved.saturating_add(saved);
                                        calls.batch_trim_extra_draws = calls.batch_trim_extra_draws.saturating_add(draws.saturating_sub(1));
                                    }
                                    static_batch::DrawItem::Loose(i) => {
                                        let hint = stage_visibility_hint(visible, true, *i);
                                        if hint == Some(false) {
                                            continue;
                                        }
                                        let Some(m) = statics.get(*i) else { continue };
                                        if m.blend != blend || m.late || m.first || (hint != Some(true) && !visible[*i]) {
                                            continue;
                                        }
                                        let count_loose = loose_cull_applies(true, blend, m.late, m.first, m.batched);
                                        if count_loose && loose_cull.as_ref().is_some_and(|c| c.off(m.bounds, m.cell_span)) {
                                            calls.loose_culled += 1;
                                            calls.loose_tris_saved = calls.loose_tris_saved.saturating_add(m.count / 3);
                                            continue;
                                        }
                                        let group = if blend == 5 {
                                            let Some(group) = previous_group else { continue };
                                            group
                                        } else {
                                            m.texture.group(smooth)
                                        };
                                        // Count submitted only once the draw is certain
                                        // (blend 5 without a previous group draws nothing).
                                        if count_loose {
                                            calls.loose_tris_submitted = calls.loose_tris_submitted.saturating_add(m.count / 3);
                                        }
                                        draw_state.group(&mut pass, 1, group);
                                        draw_state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                                        draw_state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                                        pass.draw_indexed(0..m.count, 0, 0..1);
                                        stats.draw_calls += 1;
                                        calls.main_meshes += 1;
                                        stats.triangles += m.count / 3;
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    // (batched statics: one draw per batch, right after the bucket's pipeline is
                    // set — the batch's shader is the bucket's (opaque for 0, cut-out for 4), its
                    // texture group is the batch's; the per-mesh loop below skips batched meshes.
                    // Blend 5 stays per-mesh: its group is the previous draw's, not a texture's.
                    // `tog.statics` skips the whole stage, batches included)
                    if is_statics && matches!(blend, 0 | 4) && !tog.statics {
                        if let Some(bs) = batched {
                            // (round 20: the layout split — the static pipeline's layout is the
                            // two-group one now, so no group-2 binding is passed. Round 27: the
                            // batches are culled by the frame's cell cull, unless `no_cull`.)
                            let c = bs.draw(&mut pass, blend, batch_cull, batch_trim.as_ref(), None, |t| t.group(smooth));
                            stats.draw_calls += c.drawn;
                            calls.main_batches += c.drawn;
                            calls.batch_tris_submitted = calls.batch_tris_submitted.saturating_add(c.tris);
                            calls.batch_tris_saved = calls.batch_tris_saved.saturating_add(c.tris_saved);
                            calls.batch_trim_extra_draws = calls.batch_trim_extra_draws.saturating_add(c.extra_draws);
                            if c.drawn != 0 {
                                draw_state.forget_bindings();
                            }
                        }
                    }
                    for i in 0..meshes.len() {
                        let hint = stage_visibility_hint(visible, is_statics && !tog.statics, i);
                        if hint == Some(false) {
                            continue;
                        }
                        let Some(m) = meshes.get(i) else { continue };
                        if m.blend != blend || m.late || m.first || (m.batched && batched.is_some()) || (tog.statics && is_statics) || (is_statics && hint != Some(true) && !visible[i]) {
                            continue;
                        }
                        let count_loose = loose_cull_applies(is_statics, blend, m.late, m.first, m.batched && batched.is_some());
                        if count_loose && loose_cull.as_ref().is_some_and(|c| c.off(m.bounds, m.cell_span)) {
                            calls.loose_culled += 1;
                            calls.loose_tris_saved = calls.loose_tris_saved.saturating_add(m.count / 3);
                            continue;
                        }
                        let group = if blend == 5 {
                            let Some(group) = previous_group else { continue };
                            group
                        } else {
                            m.texture.group(smooth)
                        };
                        if count_loose {
                            calls.loose_tris_submitted = calls.loose_tris_submitted.saturating_add(m.count / 3);
                        }
                        draw_state.group(&mut pass, 1, group);
                        // (a sky mesh's turn: its own matrix, or the identity when it never moves)
                        if !is_statics {
                            let g = self.spin_group(m);
                            // (ledger 103 opt-in: through the DrawState cache,
                            // mirroring the strips pass; a pipeline change
                            // invalidates the cache, so cross-order and
                            // cross-pipeline binds still emit. The sky-first
                            // pre-pass bypasses this cache, so the first
                            // main-batch bind still emits. Default off keeps
                            // `binder.needs()`.)
                            if tog.main_batch_spin_dedup {
                                draw_state.group(&mut pass, 2, g);
                            } else if binder.needs(g) {
                                pass.set_bind_group(2, g, &[]);
                            }
                        }
                        draw_state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                        draw_state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                        let draw_count = if is_statics { m.count } else { m.kept.get() };
                        pass.draw_indexed(0..draw_count, 0, 0..1);
                        stats.draw_calls += 1;
                        calls.main_meshes += 1;
                        stats.triangles += draw_count / 3;
                    }
                }
            }
            // The strips remain the final draws in this attachment pass. They share the stage's
            // color/depth views and preserve the old clear/load and stage-before-strips order.
            diag::mark(&mut self.profiler, "strips");
            let strip_draw_probe_on = tog.strip_draw_probe;
            let strip_draw_probe_t0 = strip_draw_probe_on.then(std::time::Instant::now);
            let mut strip_draw_sample = StripDrawProbeSample::default();
            let strip_probe = if !tog.strips && !strips.is_empty() {
                let cell_window = cell_cull::CellWindow::from_globals(g.floor_cell, g.floor_window, g.floor_centre, 0.0);
                let grass_lattice = cam.grass.map(|gr| gr.moves.iter().map(|mv| (mv[0] * mv[0] + mv[1] * mv[1] + mv[2] * mv[2]).sqrt()).fold(0.0, f32::max));
                // (round 40, Manus strip-cull job: the predicate timing below was two
                // unconditional `Instant::now` per strip per frame; time it only
                // while the profiler is on, as every other probe here does)
                let measure_strip_cull = self.profiler.is_some();
                // (round 40, Manus: prepare view_proj * floor once for every strip
                // check in this pass, merged members and individual strips alike)
                let cull_prepare_t0 = measure_strip_cull.then(std::time::Instant::now);
                let strip_cull = cell_cull::FrameCull { view_proj, place: cam.floor, window: cell_window, grass_lattice }.prepare();
                // (round 54: `visible[i]` proves a plain mesh passed its bounds cull only
                // when prep-visible ran the generic predicate — not on the no_cull fill or
                // the all-cells cache fill. Checked after prep-visible; a stale all-cells
                // identity hit conservatively disables the skip.)
                let plain_bounds_were_tested = !tog.no_cull && !StaticsVisibleCache::fast_path(self.visible_cache.get(), statics);
                let mut strip_cull_probe = (0usize, 0usize, cull_prepare_t0.map_or(std::time::Duration::ZERO, |t0| t0.elapsed())); // (culled, static_strips, predicate CPU)
                let mut draw_strips = |pass: &mut wgpu::RenderPass<'static>| {
                    pass.set_bind_group(0, &self.globals_group, &[]);
                    // (round 14: the strips repeat pipelines — a stage_blends entry is shared by
                    // every strip of one blend — so the pipeline is set only when it changes.
                    // Group 1 also uses the state cache; a pipeline change invalidates its cached
                    // groups because the new layout may require a fresh binding.)
                    let mut state = crate::draw_state::DrawState::default();
                    let mut strip_bind_cache = StripBindCache::new(tog.strip_bind_dedup);
                    let strip_batches = self.strip_batches.borrow();
                    let mega_batches = self.mega_strip_batches.borrow();
                    let use_mega_batches = tog.strip_mega_batches && !tog.no_strip_batches && !mega_batches.is_empty();
                    let mut mega_cursor = 0usize;
                    // (round 54: pass invariants hoisted; batch starts strictly increase, so
                    // one monotonic cursor replaces a binary search per strip)
                    let use_strip_batches = !tog.no_strip_batches && !strip_batches.is_empty();
                    let apply_strip_cell_cull = STRIP_CELL_CULL && !tog.no_strip_cell_cull;
                    let opaque = if sky_depth { &pipes.sky_depth_pipeline } else { &pipes.sky_pipeline };
                    let mut batch_cursor = 0usize;
                    // (ledger 100: rejected-batch cull cache, opt-in. The buffer is
                    // allocated once per strips pass and reused across batches,
                    // indexed by member offset — no per-batch allocation, no search.)
                    let cull_cache_on = tog.strip_fallback_cull_cache;
                    let mut cull_cache: Vec<Option<bool>> = Vec::new();
                    let mut cull_cache_range: Option<(usize, usize)> = None;
                    let mut strip_index = 0;
                    while strip_index < strips.len() {
                        // Ledger 116 opt-in mega segment: exact per-member
                        // culls (same predicate as the legacy batch scan),
                        // coalesced visible sub-range draws. Any mismatch
                        // falls through to the legacy path below before
                        // any draw side effect.
                        if use_mega_batches {
                            if let Some(mega_index) = next_strip_batch_index(mega_batches.as_slice(), &mut mega_cursor, strip_index, |batch| batch.start) {
                                let mega = &mega_batches[mega_index];
                                let pipeline = if tog.strip_slim_varyings {
                                    slim_static_strip_pipeline_index(mega.blend, tog.fast_static_cell_ops).and_then(|index| pipes.stage_blends.get(index))
                                } else if tog.fast_static_cell_ops {
                                    fast_static_strip_pipeline_index(mega.blend).and_then(|index| pipes.stage_blends.get(index))
                                } else if mega.blend == 4 {
                                    Some(&pipes.static_fringe_pipeline)
                                } else {
                                    pipes.stage_blends.get(usize::from(mega.blend) - 1)
                                };
                                let first_mesh = mega.members.first().and_then(|first| statics.get(first.mesh_index));
                                if mega.matches_view(strips, statics) {
                                    if let (Some(m), Some(pipeline)) = (first_mesh, pipeline) {
                                        let mut member_visible: Vec<bool> = Vec::with_capacity(mega.members.len());
                                        let mut would_cull = 0usize;
                                        let mut evaluated = 0usize;
                                        for member in &mega.members {
                                            if !visible[member.mesh_index] {
                                                member_visible.push(false);
                                                continue;
                                            }
                                            let Some(mesh) = statics.get(member.mesh_index) else {
                                                member_visible.push(false);
                                                continue;
                                            };
                                            evaluated += 1;
                                            if plain_strip_cell_cull_is_redundant(plain_bounds_were_tested, mesh.cells) {
                                                member_visible.push(true);
                                            } else {
                                                let cull_t0 = measure_strip_cull.then(std::time::Instant::now);
                                                let culled = strip_cell_culled(mesh, &strip_cull);
                                                if let Some(t0) = cull_t0 {
                                                    strip_cull_probe.2 += t0.elapsed();
                                                }
                                                if culled {
                                                    would_cull += 1;
                                                }
                                                member_visible.push(!(culled && apply_strip_cell_cull));
                                            }
                                        }
                                        let ranges = strip_batch::plan_visible_ranges(&mega.members, &member_visible);
                                        strip_cull_probe.0 += would_cull;
                                        strip_cull_probe.1 += evaluated;
                                        if strip_draw_probe_on {
                                            strip_draw_sample.static_candidates = strip_draw_sample.static_candidates.saturating_add(mega.members.len() as u64);
                                            strip_draw_sample.mega_draws = strip_draw_sample.mega_draws.saturating_add(ranges.len() as u64);
                                            let skipped = member_visible.iter().filter(|&&v| !v).count() as u64;
                                            strip_draw_sample.mega_members_skipped = strip_draw_sample.mega_members_skipped.saturating_add(skipped);
                                            for &(_, count) in &ranges {
                                                let indices = u64::from(count);
                                                strip_draw_sample.submitted_indices = strip_draw_sample.submitted_indices.saturating_add(indices);
                                                strip_draw_sample.max_draw_indices = strip_draw_sample.max_draw_indices.max(indices);
                                                strip_draw_sample.triangles = strip_draw_sample.triangles.saturating_add(u64::from(count / 3));
                                            }
                                        }
                                        if !ranges.is_empty() {
                                            state.pipeline(pass, pipeline);
                                            state.group(pass, 1, m.texture.group(smooth));
                                            strip_bind_cache.vertex_full(pass, &mega.vbuf);
                                            strip_bind_cache.index_full(pass, &mega.ibuf, wgpu::IndexFormat::Uint32);
                                            for &(start, count) in &ranges {
                                                pass.draw_indexed(start..start + count, 0, 0..1);
                                                stats.draw_calls += 1;
                                                calls.strips += 1;
                                                stats.triangles += count / 3;
                                            }
                                        }
                                        strip_index += mega.len;
                                        continue;
                                    }
                                }
                                if strip_draw_probe_on {
                                    strip_draw_sample.mega_fallbacks = strip_draw_sample.mega_fallbacks.saturating_add(1);
                                }
                            }
                        }
                        if let Some(batch_index) = if use_strip_batches { next_strip_batch_index(strip_batches.as_slice(), &mut batch_cursor, strip_index, |batch| batch.start) } else { None } {
                            let batch = &strip_batches[batch_index];
                            cull_cache_range = None;
                            if cull_cache_on {
                                // Cleared even when matches_view fails, so a stale
                                // previous batch can never be published for this one.
                                cull_cache.clear();
                            }
                            if batch.matches_view(strips, statics) {
                                let mut all_visible = true;
                                let mut would_cull = 0usize;
                                for &member in &batch.members {
                                    if !visible[member] {
                                        all_visible = false;
                                        break;
                                    }
                                    let Some(m) = statics.get(member) else {
                                        all_visible = false;
                                        break;
                                    };
                                    // (round 54: a visible plain member cannot be cell-culled —
                                    // prep-visible already proved it; would_cull unchanged)
                                    if plain_strip_cell_cull_is_redundant(plain_bounds_were_tested, m.cells) {
                                        if cull_cache_on {
                                            cull_cache.push(None);
                                        }
                                    } else {
                                        let cull_t0 = measure_strip_cull.then(std::time::Instant::now);
                                        let culled = strip_cell_culled(m, &strip_cull);
                                        if let Some(t0) = cull_t0 {
                                            strip_cull_probe.2 += t0.elapsed();
                                        }
                                        if cull_cache_on {
                                            cull_cache.push(Some(culled));
                                        }
                                        if culled {
                                            would_cull += 1;
                                            if apply_strip_cell_cull {
                                                all_visible = false;
                                                break;
                                            }
                                        }
                                    }
                                }
                                if all_visible {
                                    let pipeline = if tog.strip_slim_varyings {
                                        slim_static_strip_pipeline_index(batch.blend, tog.fast_static_cell_ops).and_then(|index| pipes.stage_blends.get(index))
                                    } else if tog.fast_static_cell_ops {
                                        fast_static_strip_pipeline_index(batch.blend).and_then(|index| pipes.stage_blends.get(index))
                                    } else if batch.blend == 4 {
                                        Some(&pipes.static_fringe_pipeline)
                                    } else {
                                        pipes.stage_blends.get(usize::from(batch.blend) - 1)
                                    };
                                    if let (Some(m), Some(pipeline)) = (batch.members.first().and_then(|&first| statics.get(first)), pipeline) {
                                        strip_cull_probe.0 += would_cull;
                                        strip_cull_probe.1 += batch.members.len();
                                        if strip_draw_probe_on {
                                            strip_draw_sample.static_candidates = strip_draw_sample.static_candidates.saturating_add(batch.members.len() as u64);
                                            strip_draw_sample.batch_draws = strip_draw_sample.batch_draws.saturating_add(1);
                                            let indices = u64::from(batch.index_count);
                                            strip_draw_sample.submitted_indices = strip_draw_sample.submitted_indices.saturating_add(indices);
                                            strip_draw_sample.max_draw_indices = strip_draw_sample.max_draw_indices.max(indices);
                                            strip_draw_sample.triangles = strip_draw_sample.triangles.saturating_add(u64::from(batch.index_count / 3));
                                        }
                                        state.pipeline(pass, pipeline);
                                        state.group(pass, 1, m.texture.group(smooth));
                                        strip_bind_cache.vertex_full(pass, &batch.vbuf);
                                        strip_bind_cache.index_full(pass, &batch.ibuf, wgpu::IndexFormat::Uint32);
                                        pass.draw_indexed(0..batch.index_count, 0, 0..1);
                                        stats.draw_calls += 1;
                                        calls.strips += 1;
                                        stats.triangles += batch.index_count / 3;
                                        strip_index += batch.len;
                                        continue;
                                    }
                                }
                            }
                            // (ledger 100: the batch was not drawn — rejected, or no
                            // pipeline/first mesh — so the fallback below reuses the
                            // scan's cull results for the evaluated prefix. A drawn
                            // batch `continue`s above and never publishes a cache.)
                            if cull_cache_on && !cull_cache.is_empty() {
                                cull_cache_range = Some((strip_index, strip_index + cull_cache.len()));
                            }
                            if strip_draw_probe_on {
                                strip_draw_sample.batch_fallbacks = strip_draw_sample.batch_fallbacks.saturating_add(1);
                            }
                        }
                        let &(base, is_sky, i) = &strips[strip_index];
                        if strip_draw_probe_on {
                            if is_sky {
                                strip_draw_sample.sky_candidates = strip_draw_sample.sky_candidates.saturating_add(1);
                            } else {
                                strip_draw_sample.static_candidates = strip_draw_sample.static_candidates.saturating_add(1);
                            }
                        }
                        // (a stage strip the camera cannot see is not drawn either: base 0 is the stage's meshes,
                        // and `visible[i]` is that mesh's bit — base 0 is always a static, so `i` is its index;
                        // round 54: test it before acquiring the mesh reference)
                        if base == 0 && !visible[i] {
                            if strip_draw_probe_on {
                                strip_draw_sample.visibility_skips = strip_draw_sample.visibility_skips.saturating_add(1);
                            }
                            strip_index += 1;
                            continue;
                        }
                        let Some(m) = (if is_sky { sky.get(i) } else { statics.get(i) }) else {
                            strip_index += 1;
                            continue;
                        };
                        // (round 26, DeepSeek reply #2: the probe — `visible[i]` only guards statics
                        // (base == 0), so the count below is the static strips only; sky blend-4 strips
                        // are skipped by the pipeline match below and are never passed here.)
                        if base == 0 {
                            // (the denominator counts every visible static strip, even when
                            // the redundant plain-mesh cull below is skipped)
                            strip_cull_probe.1 += 1;
                            if !plain_strip_cell_cull_is_redundant(plain_bounds_were_tested, m.cells) {
                                // (ledger 100: reuse the rejected batch scan's result
                                // for this exact strip when cached; counts below are
                                // unchanged, only the duplicate predicate work is saved)
                                let cached = if cull_cache_on { strip_cull_cache_lookup(cull_cache_range, &cull_cache, strip_index) } else { None };
                                let culled = if let Some(culled) = cached {
                                    if strip_draw_probe_on {
                                        strip_draw_sample.cull_cache_reuses = strip_draw_sample.cull_cache_reuses.saturating_add(1);
                                    }
                                    culled
                                } else {
                                    let cull_t0 = measure_strip_cull.then(std::time::Instant::now);
                                    let culled = strip_cell_culled(m, &strip_cull);
                                    if let Some(t0) = cull_t0 {
                                        strip_cull_probe.2 += t0.elapsed();
                                    }
                                    culled
                                };
                                if culled {
                                    strip_cull_probe.0 += 1;
                                    if apply_strip_cell_cull {
                                        if strip_draw_probe_on {
                                            strip_draw_sample.cell_cull_skips = strip_draw_sample.cell_cull_skips.saturating_add(1);
                                        }
                                        strip_index += 1;
                                        continue;
                                    }
                                }
                            }
                        }
                        let pipeline = match (base, m.blend) {
                            (usize::MAX, _) => Some(opaque),
                            (0, blend) if tog.strip_slim_varyings => slim_static_strip_pipeline_index(blend, tog.fast_static_cell_ops).and_then(|index| pipes.stage_blends.get(index)),
                            (3, blend) if tog.sky_slim_varyings && (1..=3).contains(&blend) => pipes.stage_blends.get(18 + usize::from(blend) - 1),
                            (0, blend) if tog.fast_static_cell_ops => fast_static_strip_pipeline_index(blend).and_then(|index| pipes.stage_blends.get(index)),
                            // the grass's other texels (a sky mesh's were cut with the drum)
                            (0, 4) => Some(&pipes.static_fringe_pipeline),
                            (_, 4) => None,
                            _ => pipes.stage_blends.get(base + usize::from(m.blend) - 1),
                        };
                        let Some(pipeline) = pipeline else {
                            strip_index += 1;
                            continue;
                        };
                        state.pipeline(pass, pipeline);
                        state.group(pass, 1, m.texture.group(smooth));
                        // (a sky strip's turn: its own matrix, or the identity when it never moves)
                        if is_sky {
                            // (round 54: group 2 through the same DrawState cache as group 1 —
                            // consecutive non-spinning sky strips share the identity group;
                            // a pipeline change invalidates the cache, so the first bind and
                            // every post-pipeline-change bind are still emitted)
                            state.group(pass, 2, self.spin_group(m));
                        }
                        strip_bind_cache.vertex_full(pass, &m.vbuf);
                        strip_bind_cache.index_full(pass, &m.ibuf, wgpu::IndexFormat::Uint32);
                        let draw_count = if is_sky { m.kept.get() } else { m.count };
                        if strip_draw_probe_on {
                            if is_sky {
                                strip_draw_sample.sky_draws = strip_draw_sample.sky_draws.saturating_add(1);
                            } else {
                                strip_draw_sample.static_draws = strip_draw_sample.static_draws.saturating_add(1);
                            }
                            let indices = u64::from(draw_count);
                            strip_draw_sample.submitted_indices = strip_draw_sample.submitted_indices.saturating_add(indices);
                            strip_draw_sample.max_draw_indices = strip_draw_sample.max_draw_indices.max(indices);
                            strip_draw_sample.triangles = strip_draw_sample.triangles.saturating_add(u64::from(draw_count / 3));
                        }
                        pass.draw_indexed(0..draw_count, 0, 0..1);
                        stats.draw_calls += 1;
                        calls.strips += 1;
                        stats.triangles += draw_count / 3;
                        strip_index += 1;
                    }
                    if strip_draw_probe_on && strip_bind_cache.enabled {
                        strip_draw_sample.bind_vertex_sets = strip_draw_sample.bind_vertex_sets.saturating_add(strip_bind_cache.vertex_sets);
                        strip_draw_sample.bind_vertex_skips = strip_draw_sample.bind_vertex_skips.saturating_add(strip_bind_cache.vertex_skips);
                        strip_draw_sample.bind_index_sets = strip_draw_sample.bind_index_sets.saturating_add(strip_bind_cache.index_sets);
                        strip_draw_sample.bind_index_skips = strip_draw_sample.bind_index_skips.saturating_add(strip_bind_cache.index_skips);
                    }
                    write_marker(pass, gpu_timing::Marker::StripsEnd);
                    strip_cull_probe
                };
                #[cfg(test)]
                let strip_probe = if self.separate_stage_strips_for_test {
                    drop(pass);
                    let mut strips_pass = begin(&mut enc, ("stage strips", wgpu::LoadOp::Load, wgpu::LoadOp::Load, wgpu::StoreOp::Store), None);
                    draw_strips(&mut strips_pass)
                } else {
                    draw_strips(&mut pass)
                };
                #[cfg(not(test))]
                let strip_probe = draw_strips(&mut pass);
                drop(draw_strips);
                strip_probe
            } else {
                write_marker(&mut pass, gpu_timing::Marker::StripsEnd);
                (0, 0, std::time::Duration::ZERO)
            };
            // (ledger 89: aggregate, one line per second — the per-frame line flooded
            // the ledger88 log with 17,838 lines)
            if strip_draw_probe_on && !tog.strips && !strips.is_empty() {
                if let Some(t0) = strip_draw_probe_t0 {
                    strip_draw_sample.cpu_us = t0.elapsed().as_micros().min(u64::MAX as u128) as u64;
                }
                self.strip_cull_split.record_draw_probe(strip_draw_sample);
            }
            self.strip_cull_split.record(strip_probe.0, strip_probe.1, strip_probe.2.as_micros());
            if let Some(line) = self.strip_cull_split.check_flush(std::time::Instant::now()) {
                log::info!("{line}");
            }
            #[cfg(not(test))]
            {
                // (ledger 85: early models after every strip, in the stage pass itself; the
                // classification is taken here, at the same point relative to the early draws
                // as before, so no early_scratch borrow is held across the stage's self calls)
                is_early = fill_early_flags(&mut early_stack, &mut self.early_scratch, models.iter().map(|m| m.early.load(std::sync::atomic::Ordering::Relaxed)));
                diag::mark(&mut self.profiler, "characters");
                if !tog.fighters && is_early.iter().any(|&e| e) {
                    pass.set_bind_group(0, &self.globals_group, &[]);
                    draw_skinned(
                        &mut pass,
                        is_early,
                        true,
                        tog.skinned_pipeline_same_layout,
                        tog.ttt_frag_fast,
                        tog.ttt_light_fast,
                        tog.skinned_slim_varyings && tog.early_slim_varyings && cam.light.is_some_and(|l| l.more.is_some()),
                        &mut stats,
                        &mut calls,
                    );
                }
            }
        }
        // (round 55: single early/front classification, one atomic read per model per
        // frame at the same point the partition read them; stack for the common case,
        // heap fallback past the cap)
        #[cfg(test)]
        {
            is_early = fill_early_flags(&mut early_stack, &mut self.early_scratch, models.iter().map(|m| m.early.load(std::sync::atomic::Ordering::Relaxed)));
            diag::mark(&mut self.profiler, "characters");
            if !tog.fighters && is_early.iter().any(|&e| e) {
                let mut pass = begin(&mut enc, ("early models", wgpu::LoadOp::Load, wgpu::LoadOp::Load, wgpu::StoreOp::Store), Some(gpu_timing::Pass::EarlyModels));
                pass.set_bind_group(0, &self.globals_group, &[]);
                draw_skinned(
                    &mut pass,
                    is_early,
                    true,
                    tog.skinned_pipeline_same_layout,
                    tog.ttt_frag_fast,
                    tog.ttt_light_fast,
                    tog.skinned_slim_varyings && tog.early_slim_varyings && cam.light.is_some_and(|l| l.more.is_some()),
                    &mut stats,
                    &mut calls,
                );
            }
        }
        // the 2D drawn behind the fighters, then the fighters over it
        if let Some(o) = overlay.as_deref_mut() {
            resolve(&mut enc, gpu_timing::Pass::ResolveUnder);
            let pass = gpu_timing::Pass::OverlayUnder;
            let timestamp_writes = timestamp_queries.as_ref().map(|queries| gpu_timing::writes(queries, pass));
            let timestamp_enabled = timestamp_writes.is_some();
            let emitted = match &scene {
                Some((_, ov, _, size)) => o.draw_under_timed(&self.device, &self.queue, &mut enc, ov, *size, size[0] as f32 / self.config.width as f32, timestamp_writes),
                None => o.draw_under_timed(&self.device, &self.queue, &mut enc, &overlay_view()?, [self.config.width, self.config.height], 1.0, timestamp_writes),
            };
            if timestamp_enabled && emitted {
                timestamp_mask.set(timestamp_mask.get() | pass.mask());
            }
            if let Some((_, _, group)) = &msaa {
                let mut pass = begin(&mut enc, ("reload", wgpu::LoadOp::Load, wgpu::LoadOp::Load, wgpu::StoreOp::Store), Some(gpu_timing::Pass::Reload));
                pass.set_pipeline(&pipes.reload);
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        diag::mark(&mut self.profiler, "shadow_picture");
        if tog.shadow_picture {
            // A skipped diagnostic pass does not establish that this frame's inputs match the
            // texture, even if the old key happened to match before the bypass.
            self.shadow_picture_key = None;
        }
        let shadow_picture_needed = !tog.shadow_picture && shadow_key.as_ref().is_some_and(|key| self.shadow_picture_key.as_ref() != Some(key));
        let (redraw_shadow_picture, alternate_shadow_skip) =
            self.alternate_shadows.decide(tog.alternate_shadows, tog.shadow_picture || shadow_key.is_none(), shadow_picture_needed, self.shadow_picture_key.is_none());
        if redraw_shadow_picture {
            // Ledger 140 (Adreno, upstream #474): highest height wins via depth (clip z
            // encodes height, Less), one pass per channel clearing depth only, colour
            // cleared on the first and loaded after — no BlendOperation::Max pipeline.
            let view = self.shadow_map.create_view(&Default::default());
            let depth_view = self.shadow_depth.create_view(&Default::default());
            let mut first = true;
            for ((m, shadow), pipeline) in
                models.iter().filter_map(|m| m.shadow.as_ref().map(|shadow| (m, shadow))).zip(if tog.shadow_slim_varyings { &self.shadow_map_pipelines_slim } else { &self.shadow_map_pipelines })
            {
                let timestamp_writes = if first {
                    timestamp_queries.as_ref().map(|queries| {
                        let pass = gpu_timing::Pass::ShadowPicture;
                        timestamp_mask.set(timestamp_mask.get() | pass.mask());
                        gpu_timing::writes(queries, pass)
                    })
                } else {
                    None
                };
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shadow picture"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: if first { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth_view,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                        stencil_ops: None,
                    }),
                    timestamp_writes,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                first = false;
                pass.set_bind_group(0, &self.globals_group, &[]);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(1, m.texture.group(smooth), &[]);
                pass.set_bind_group(2, &m.bones_group, &[]);
                let (vbuf, ibuf, count) = shadow;
                pass.set_vertex_buffer(0, vbuf.slice(..));
                pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..*count, 0, 0..1);
                stats.draw_calls += 1;
            }
            if first {
                // No shadow models: still clear the picture (old single-pass behaviour).
                let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shadow picture clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth_view,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
        }
        {
            // (ledger 85, ChatGPT round 92: characters is the last scene-depth user this frame —
            // resolve/glow/blit never read it and the next frame clears it, so discard the tile
            // depth store instead of writing it back)
            let mut pass = begin(&mut enc, ("characters", wgpu::LoadOp::Load, wgpu::LoadOp::Load, wgpu::StoreOp::Discard), Some(gpu_timing::Pass::Characters));
            pass.set_bind_group(0, &self.globals_group, &[]);
            // the shadows first, on the floor under the fighters (Tekken Tag's after them, below)
            if !tog.no_particle_shadows && !tog.fighters && map_shadow.is_none() && active_shadow.is_some() {
                pass.set_pipeline(if tog.shadow_slim_varyings { &pipes.shadow_pipeline_slim } else { &pipes.shadow_pipeline });
                let mut state = crate::draw_state::DrawState::default();
                for m in models {
                    let Some((vbuf, ibuf, count)) = &m.shadow else { continue };
                    state.group(&mut pass, 1, m.texture.group(smooth));
                    state.group(&mut pass, 2, &m.bones_group);
                    state.vertex0(&mut pass, vbuf, 0..vbuf.size());
                    state.index(&mut pass, ibuf, 0..ibuf.size(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*count, 0, 0..1);
                    stats.draw_calls += 1;
                }
            }
            if let (Some((buf, n)), Some(white)) = (&blob_buf, self.white.as_ref()) {
                pass.set_pipeline(if tog.particle_slim_varyings { &pipes.blob_pipeline_slim } else { &pipes.blob_pipeline });
                pass.set_bind_group(1, white.group(frame_texture_filter(0, plain_gamma)), &[]);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..*n, 0..1);
                stats.draw_calls += 1;
            }
            if !tog.fighters {
                write_marker(&mut pass, gpu_timing::Marker::CharactersBegin);
                draw_skinned(
                    &mut pass,
                    is_early,
                    false,
                    tog.skinned_pipeline_same_layout,
                    tog.ttt_frag_fast,
                    tog.ttt_light_fast,
                    tog.skinned_slim_varyings && cam.light.is_some_and(|l| l.more.is_some()),
                    &mut stats,
                    &mut calls,
                );
                write_marker(&mut pass, gpu_timing::Marker::CharactersEnd);
            }
            // Tekken Tag's: the floor darkened under the shadow picture, after the fighters: its depth, a hair nearer
            // than the floor's, would hide their feet where they meet it
            if !tog.floor_shadow && !tog.shadow_picture && map_shadow.is_some() {
                pass.set_pipeline(if tog.particle_slim_varyings { &pipes.floor_shadow_pipeline_slim } else { &pipes.floor_shadow_pipeline });
                // (round 20: the cull's per-frame part, worked out once — the old call
                // recomputed the light basis and allocated a Vec per mesh)
                let shadow_cull = ShadowPictureCull::new(cam.floor, g.shadow, g.shadow_map);
                pass.set_bind_group(1, &self.shadow_map_group, &[]);
                // (round 33, DeepSeek floor-shadow culling job, adopted with fixes: a
                // floor-cell batch is no longer kept outright. `vs_floor_shadow` runs
                // the same `static_vertex` wrap as the main pass, so a cell batch is
                // dropped when `cell_mesh_off` proves every reachable wrap copy is off
                // the shadow picture, or (unless `no_cull`) off the main screen via
                // `frame_cull` — either alone means it darkens no visible pixel.
                // `no_shadow_cell_cull` restores the outright keep for the A/B pair;
                // `no_shadow_cull` still keeps everything. Non-cell batches keep the
                // pre-round-33 predicate verbatim. Both batch loops below share this
                // one predicate; the per-mesh loop still keeps cell meshes outright,
                // so the batched-vs-per-mesh A/B proves the cull picture-identical.)
                let shadow_picture = shadow_cull.picture_view_proj();
                let prepared_frame_cull = prepared_effect_cull.unwrap_or_else(|| frame_cull.prepare());
                let shadow_screen_cull = OffScreenTransform::new(Mat4::IDENTITY, view_proj);
                // (ledger 89, DeepSeek scissor, opt-in `shadow_footprint`): clip this pass to
                // the shadow picture's on-screen footprint; clipped fragments are the blend
                // identity (shader 1.0 outside, `times` blend). None = full target: degenerate
                // light/projection, or any candidate with floor cells (wrap unbounded here).
                // Union/cells cover only actual candidates (blend 0/4 batches + loose statics),
                // a superset of what is drawn, so a keep test cannot shrink the rect.
                let shadow_target = scene.as_ref().map_or([self.config.width, self.config.height], |sc| sc.3);
                let shadow_scissor = if tog.shadow_footprint {
                    let mut union: Option<[Vec3; 2]> = None;
                    let mut cells = false;
                    let mut add = |b: [Vec3; 2], c: bool| {
                        cells |= c;
                        union = Some(match union {
                            Some(u) => [u[0].min(b[0]), u[1].max(b[1])],
                            None => b,
                        });
                    };
                    if let Some(bs) = batched {
                        if let Some(mega) = &bs.floor_shadow_mega {
                            for b in &mega.batches {
                                add(b.bounds, b.has_cells());
                            }
                            for &i in &mega.loose {
                                if let Some(m) = statics.get(i) {
                                    add(m.bounds, m.cells);
                                }
                            }
                        } else {
                            for b in &bs.batches {
                                if b.blend == 0 || b.blend == 4 {
                                    add(b.bounds, b.has_cells());
                                }
                            }
                            for m in statics.iter() {
                                if !m.batched {
                                    add(m.bounds, m.cells);
                                }
                            }
                        }
                    } else {
                        for m in statics.iter() {
                            add(m.bounds, m.cells);
                        }
                    }
                    let rect = union.and_then(|u| shadow_scissor_rect(&shadow_cull, view_proj, shadow_target, u, cells));
                    let coverage = rect.map_or(0.0, |[_, _, w, h]| 100.0 * f64::from(w) * f64::from(h) / (f64::from(shadow_target[0].max(1)) * f64::from(shadow_target[1].max(1))));
                    shadow_scissor_probe = Some((rect.is_some(), cells, coverage));
                    rect
                } else {
                    None
                };
                if let Some([sx, sy, sw, sh]) = shadow_scissor {
                    pass.set_scissor_rect(sx, sy, sw, sh);
                }
                let floor_shadow_keep = |b: &batched_statics::GpuBatch| -> bool {
                    if tog.no_shadow_cull {
                        return true;
                    }
                    if b.has_cells() {
                        if tog.no_shadow_cell_cull {
                            return true;
                        }
                        let mut win = frame_cull.window;
                        win.grass_pad = frame_cull.grass_lattice.map_or(0.0, |l| l + b.bounds[1].y.max(0.0));
                        if shadow_cull.off_cell(b.bounds, b.cell_span, &win, shadow_picture) {
                            return false;
                        }
                        tog.no_cull || !prepared_frame_cull.off(b.bounds, b.cell_span)
                    } else {
                        !shadow_cull.off(b.bounds) && (tog.no_cull || !shadow_screen_cull.off_screen(b.bounds, CULL_GUARD))
                    }
                };
                let floor_shadow_mega_keep = |b: &batched_statics::FloorShadowMegaBatch| -> bool {
                    if tog.no_shadow_cull {
                        return true;
                    }
                    if b.has_cells() {
                        if tog.no_shadow_cell_cull {
                            return true;
                        }
                        let mut win = frame_cull.window;
                        win.grass_pad = frame_cull.grass_lattice.map_or(0.0, |l| l + b.bounds[1].y.max(0.0));
                        if shadow_cull.off_cell(b.bounds, b.cell_span, &win, shadow_picture) {
                            return false;
                        }
                        tog.no_cull || !prepared_frame_cull.off(b.bounds, b.cell_span)
                    } else {
                        !shadow_cull.off(b.bounds) && (tog.no_cull || !shadow_screen_cull.off_screen(b.bounds, CULL_GUARD))
                    }
                };
                let floor_shadow_mega = batched.and_then(|bs| bs.floor_shadow_mega.as_ref());
                if self.profiler.is_some() {
                    fs_batches_total = floor_shadow_mega.map_or_else(
                        || batched.map_or(0, |bs| u32::try_from(bs.batches.iter().filter(|b| b.blend == 0 || b.blend == 4).count()).unwrap_or(u32::MAX)),
                        |mega| u32::try_from(mega.batches.len()).unwrap_or(u32::MAX),
                    );
                }
                // (round 14: the batched statics replace their per-mesh floor-shadow draws
                // too — the loop's keep test is exactly `!shadow_cull.off(...) &&
                // visible[i]`, a pure cull on the mesh bounds (verified: the body uses
                // nothing else of the mesh), so the same test on the batch bounds is a
                // superset. No texture group here: group 1 is the shadow map, and the
                // pipeline's two-group layout declares no group 2 (round 20), so the bones
                // group the skinned draws left there cannot touch it. The loop draws every
                // blend, so both batchable blends (0 and 4) are covered. It does not honour
                // tog.statics — pre-existing; the batched draw mirrors it.)
                // (round 32: the ordered plan interleaves batches and loose statics in
                // index order here too, with the same keep tests as the default loops;
                // group 1 stays the shadow map — neither side binds a texture)
                if let Some(mega) = floor_shadow_mega {
                    for b in &mega.batches {
                        if !floor_shadow_mega_keep(b) {
                            continue;
                        }
                        pass.set_vertex_buffer(0, b.vbuf.slice(..));
                        pass.set_index_buffer(b.ibuf.slice(..), b.format);
                        pass.draw_indexed(0..b.count, 0, 0..1);
                        stats.draw_calls += 1;
                        calls.floor_shadow_batches += 1;
                    }
                    for &i in &mega.loose {
                        let Some(m) = statics.get(i) else { continue };
                        if !floor_shadow_mesh_keep(tog.no_shadow_cull, m.cells, || visible[i], || shadow_cull.off(m.bounds)) {
                            continue;
                        }
                        pass.set_vertex_buffer(0, m.vbuf.slice(..));
                        pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..m.count, 0, 0..1);
                        stats.draw_calls += 1;
                        calls.floor_shadow_meshes += 1;
                    }
                } else {
                    let ordered = batched.and_then(|bs| bs.ordered());
                    if let Some(order) = ordered {
                        for item in order {
                            match item {
                                static_batch::DrawItem::Batch(bid) => {
                                    let Some(b) = batched.and_then(|bs| bs.batches.get(*bid)) else { continue };
                                    let keep = floor_shadow_keep(b);
                                    if !keep {
                                        continue;
                                    }
                                    pass.set_vertex_buffer(0, b.vbuf.slice(..));
                                    pass.set_index_buffer(b.ibuf.slice(..), b.format);
                                    pass.draw_indexed(0..b.count, 0, 0..1);
                                    stats.draw_calls += 1;
                                    calls.floor_shadow_batches += 1;
                                }
                                static_batch::DrawItem::Loose(i) => {
                                    let Some(m) = statics.get(*i) else { continue };
                                    if !floor_shadow_mesh_keep(tog.no_shadow_cull, m.cells, || visible[*i], || shadow_cull.off(m.bounds)) {
                                        continue;
                                    }
                                    pass.set_vertex_buffer(0, m.vbuf.slice(..));
                                    pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                                    pass.draw_indexed(0..m.count, 0, 0..1);
                                    stats.draw_calls += 1;
                                    calls.floor_shadow_meshes += 1;
                                }
                            }
                        }
                    } else if let Some(bs) = batched {
                        // (round 33: the shared `floor_shadow_keep` above — cell batches
                        // are culled reach-aware against the shadow picture and the main
                        // screen; round 27's outright keep is the `no_shadow_cell_cull`
                        // bisect, round 30's `no_shadow_cull` still keeps every batch)
                        let c = bs.draw_with(&mut pass, |b| b == 0 || b == 4, &floor_shadow_keep, None);
                        stats.draw_calls += c.drawn;
                        calls.floor_shadow_batches += c.drawn;
                    }
                    // (a mesh wholly off the picture would only be multiplied by 1: #418, 5616 meshes on stage 0;
                    // and one the camera cannot see darkens nothing on screen — its `visible` bit)
                    // (round 32: the ordered branch above already drew the loose statics;
                    // round 31: keep cell meshes, mirroring the batched side's `has_cells`
                    // keep — the predicate mismatch Claude's round-30 isolation convicted
                    // for stage 14's 158,224 px diff. A cell mesh's bounds do not say
                    // where the shader draws it.)
                    if ordered.is_none() {
                        for (i, m) in statics.iter().enumerate() {
                            if (batched.is_some() && m.batched) || !floor_shadow_mesh_keep(tog.no_shadow_cull, m.cells, || visible[i], || shadow_cull.off(m.bounds)) {
                                continue;
                            }
                            pass.set_vertex_buffer(0, m.vbuf.slice(..));
                            pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                            pass.draw_indexed(0..m.count, 0, 0..1);
                            stats.draw_calls += 1;
                            calls.floor_shadow_meshes += 1;
                        }
                    }
                }
                if shadow_scissor.is_some() {
                    // Only this pass is scissored: restore for particles/HUD that follow.
                    pass.set_scissor_rect(0, 0, shadow_target[0], shadow_target[1]);
                }
            }
            // (round 56, ChatGPT setters + DeepSeek particles, adopted once in real form:
            // the four particle pipelines and the negative pipeline are all created with
            // the exact same static_layout, so one pass-local DrawState may dedupe
            // adjacent pipeline/group-1 setters across the flat, textured and negative
            // draws without reordering blending. Empty lists were already filtered when
            // the buffers were staged; a texture with no buffers now binds nothing.
            // Vertex buffers are distinct stage() scratch slots, so they still bind
            // per draw. The fallback shadow loop above already used DrawState.)
            let mut particle_state = crate::draw_state::DrawState::default();
            if let (false, Some(white)) = (flat_bufs.is_empty(), self.white.as_ref()) {
                particle_state.group(&mut pass, 1, white.group(frame_texture_filter(0, plain_gamma)));
                for (pipe, buf, n) in &flat_bufs {
                    particle_state.pipeline_same_layout(&mut pass, pipe);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..*n, 0..1);
                    stats.draw_calls += 1;
                    stats.triangles += n / 3;
                }
            }
            for (texture, bufs) in &particle_bufs {
                if bufs.is_empty() {
                    continue;
                }
                particle_state.group(&mut pass, 1, texture.group(frame_texture_filter(0, plain_gamma)));
                for (pipe, buf, n) in bufs {
                    particle_state.pipeline_same_layout(&mut pass, pipe);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..*n, 0..1);
                    stats.draw_calls += 1;
                    stats.triangles += n / 3;
                }
            }
            if let (Some(c), Some(white)) = (self.negative, self.white.as_ref()) {
                let v = |x: f32, y: f32| StaticVertex { pos: [x, y, 0.0], uv: [0.0; 2], color: [c[0], c[1], c[2], 1.0], cell: [0.0; 4], normal: [0.0; 4] };
                let vbuf = self.stage(bytemuck::cast_slice(&[v(-1.0, -1.0), v(3.0, -1.0), v(-1.0, 3.0)]));
                particle_state.pipeline_same_layout(&mut pass, if tog.sky_slim_varyings { &pipes.negative_pipeline_slim } else { &pipes.negative_pipeline });
                particle_state.group(&mut pass, 1, white.group(frame_texture_filter(0, plain_gamma)));
                pass.set_vertex_buffer(0, vbuf.slice(..));
                pass.draw(0..3, 0..1);
                stats.draw_calls += 1;
            }
            if let Some(buf) = &line_buf {
                pass.set_pipeline(&pipes.line_pipeline);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..lines.len() as u32, 0..1);
                stats.draw_calls += 1;
                stats.lines = lines.len() as u32 / 2;
            }
        }
        resolve(&mut enc, gpu_timing::Pass::ResolveFinal);
        // the glow: the added lights drawn again into its picture at half size (behind the stage and the fighters,
        // drawn first), blurred, added to the scene
        diag::mark(&mut self.profiler, "glow");
        if let (true, Some(gp), Some(gl), Some(post_pipes)) = (glows, self.glow_pipes.as_ref(), self.glow.as_ref(), self.glow_pipelines.as_ref()) {
            // (round 14: the glow passes share one `target` closure, but their attachments
            // have different lifetimes — the depth pass's colour is cleared again before
            // anything reads it, and the colour pass's depth is never read after it — so
            // the caller passes full ops, and the provably-dead stores are Discard)
            let target =
                |enc: &mut wgpu::CommandEncoder, label, view: &wgpu::TextureView, depth: Option<wgpu::Operations<f32>>, colour: wgpu::Operations<wgpu::Color>, timestamp_pass: gpu_timing::Pass| {
                    let timestamp_writes = timestamp_queries.as_ref().map(|queries| {
                        timestamp_mask.set(timestamp_mask.get() | timestamp_pass.mask());
                        gpu_timing::writes(queries, timestamp_pass)
                    });
                    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some(label),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: colour })],
                        depth_stencil_attachment: depth.map(|ops| wgpu::RenderPassDepthStencilAttachment { view: &gl.depth, depth_ops: Some(ops), stencil_ops: None }),
                        timestamp_writes,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    })
                    .forget_lifetime()
                };
            {
                // (the depth pass's colour is discarded: the colour pass clears the same
                // view first, so nothing ever reads it. Its depth is stored: the colour
                // pass Loads it for the glow fragments' depth test.)
                let mut pass = target(&mut enc, "glow depth", &gl.views[0], Some(pass_ops::clear_depth_store()), pass_ops::clear_color_discard(wgpu::Color::BLACK), gpu_timing::Pass::GlowDepth);
                let prepared_frame_cull = prepared_effect_cull.unwrap_or_else(|| frame_cull.prepare());
                pass.set_bind_group(0, &self.globals_group, &[]);
                pass.set_pipeline(&gp.static_pipeline);
                // (a mesh the camera cannot see writes depth no on-screen glow fragment tests
                // against: its triangles cover no on-screen pixel, and the blur after the colour
                // pass does no depth test — so the depth pass culls like the main pass, floor-cell
                // meshes exempt as there, whose vertices the shader moves by whole windows)
                // (round 14: the batched statics replace their per-mesh glow-depth draws too —
                // the same `visible` keep test, on the batch bounds. The pipeline's two-group
                // layout declares no group 2 (round 20), so draw_with need not bind one.)
                // (round 21: the batched glow-depth draws never counted in `stats.draw_calls`
                // (pre-existing — the glow passes don't increment it), but the breakdown counts
                // them, so an engaged batcher does not make `glow` read 0.)
                // (round 32: the ordered plan interleaves here too, same keep tests)
                let ordered = batched.and_then(|bs| bs.ordered());
                if let Some(order) = ordered {
                    let mut state = crate::draw_state::DrawState::default();
                    for item in order {
                        match item {
                            static_batch::DrawItem::Batch(bid) => {
                                let Some(b) = batched.and_then(|bs| bs.batches.get(*bid)) else { continue };
                                if !(tog.no_cull || tog.no_cell_cull || !prepared_frame_cull.off(b.bounds, b.cell_span)) {
                                    continue;
                                }
                                state.group(&mut pass, 1, b.texture.group(smooth));
                                state.vertex0(&mut pass, &b.vbuf, 0..b.vbuf.size());
                                state.index(&mut pass, &b.ibuf, 0..b.ibuf.size(), b.format);
                                pass.draw_indexed(0..b.count, 0, 0..1);
                                calls.glow += 1;
                            }
                            static_batch::DrawItem::Loose(i) => {
                                if !visible.get(*i).copied().unwrap_or(false) {
                                    continue;
                                }
                                let Some(m) = statics.get(*i) else { continue };
                                if !matches!(m.blend, 0 | 4) {
                                    continue;
                                }
                                state.group(&mut pass, 1, m.texture.group(smooth));
                                state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                                state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                                pass.draw_indexed(0..m.count, 0, 0..1);
                                calls.glow += 1;
                            }
                        }
                    }
                } else if let Some(bs) = batched {
                    // (round 27: the glow depth pass uses `vs_static` with the same view_proj
                    // as the main pass, so the frame's cell cull applies here too.)
                    calls.glow += bs
                        .draw_with(&mut pass, |b| b == 0 || b == 4, |b| tog.no_cull || tog.no_cell_cull || !prepared_frame_cull.off(b.bounds, b.cell_span), Some(&|t: &Texture| t.group(smooth)))
                        .drawn;
                }
                if ordered.is_none() {
                    // (fresh state: the batch helper above uses its own DrawState)
                    let mut state = crate::draw_state::DrawState::default();
                    for (i, m) in statics.iter().enumerate() {
                        if !visible[i] || !matches!(m.blend, 0 | 4) || (batched.is_some() && m.batched) {
                            continue;
                        }
                        state.group(&mut pass, 1, m.texture.group(smooth));
                        state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                        state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..m.count, 0, 0..1);
                        calls.glow += 1;
                    }
                }
                pass.set_pipeline(&gp.skinned_pipeline);
                let mut skinned_state = crate::draw_state::DrawState::default();
                for m in models.iter().filter(|m| m.blend_from > 0) {
                    skinned_state.group(&mut pass, 1, m.texture.group(smooth));
                    skinned_state.group(&mut pass, 2, &m.bones_group);
                    skinned_state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                    skinned_state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.blend_from, 0, 0..1);
                    calls.glow += 1;
                }
            }
            {
                // (the colour pass's depth is discarded: the blur and the add have no depth
                // attachment, so nothing reads it after this pass. Its colour is stored:
                // the blur reads it.)
                let mut pass = target(&mut enc, "glow", &gl.views[0], Some(pass_ops::load_depth_discard()), pass_ops::clear_color_store(wgpu::Color::BLACK), gpu_timing::Pass::GlowColour);
                pass.set_bind_group(0, &self.globals_group, &[]);
                // (ledger 104, opt-in `glow_footprint`): scissor to the visible
                // blend-1 statics' footprint, but only when nothing else draws
                // in this pass — sky blend-1 meshes turn about a pivot past
                // their bounds and added particle/flat quads have no bounds
                // here, so either present means full target. The depth pass
                // is untouched; outside the rect this pass only clears black.
                if tog.glow_footprint {
                    let blocked = sky.iter().any(|m| m.blend == 1 && !m.flat)
                        || flat_bufs.iter().any(|(pipe, _, _)| std::ptr::eq(*pipe, &pipes.particle_add))
                        || particle_bufs.iter().flat_map(|(_, bufs)| bufs).any(|(pipe, _, _)| std::ptr::eq(*pipe, &pipes.particle_add) || std::ptr::eq(*pipe, &pipes.soft_add));
                    if !blocked {
                        let mut union: Option<[Vec3; 2]> = None;
                        let mut cells = false;
                        for (i, m) in statics.iter().enumerate() {
                            if m.blend == 1 && !m.flat && visible[i] {
                                cells |= m.cells;
                                union = Some(match union {
                                    Some(u) => [u[0].min(m.bounds[0]), u[1].max(m.bounds[1])],
                                    None => m.bounds,
                                });
                            }
                        }
                        if let Some([sx, sy, sw, sh]) = union.and_then(|u| glow_scissor_rect(cam.floor, view_proj, gl.size, u, cells)) {
                            pass.set_scissor_rect(sx, sy, sw, sh);
                        }
                    }
                }
                // (round 20: the layout split — the colour pass's statics draw under `gp.stage_blends`,
                // the `vs_static` ones on the two-group layout and the sky ones on the three-group
                // one; a sky item binds its own spin group at index 2, the particles after them
                // draw on two-group pipelines and need none)
                // (round 14: the colour pass draws every blend-1 static first (base 0), then
                // every blend-1 sky mesh (base 3) — two pipelines, stage_blends[0] and
                // stage_blends[3] — so all but two set_pipeline calls are repeats. The groups
                // are still set raw every mesh, so only the pipeline cache is used.)
                let mut state = crate::draw_state::DrawState::default();
                for (base, m) in
                    statics.iter().enumerate().filter(|(i, m)| m.blend == 1 && !m.flat && visible[*i]).map(|(_, m)| (0, m)).chain(sky.iter().filter(|m| m.blend == 1 && !m.flat).map(|m| (3, m)))
                {
                    // (a blend-1 mesh the camera cannot see draws no fragment for the blur to
                    // spread — vs_static moves no vertex past its bounds — so the colour pass
                    // culls its statics like the main pass, by the same `visible` bit; sky meshes
                    // stay exempt, as there, since vs_sky turns them about a pivot past their
                    // static bounds)
                    let Some(pipeline) = gp.stage_blends.get(base) else { continue };
                    state.pipeline(&mut pass, pipeline);
                    state.group(&mut pass, 1, m.texture.group(smooth));
                    // (a sky strip's turn in the glow, as in the stage strips)
                    if base == 3 {
                        state.group(&mut pass, 2, self.spin_group(m));
                    }
                    state.vertex0(&mut pass, &m.vbuf, 0..m.vbuf.size());
                    state.index(&mut pass, &m.ibuf, 0..m.ibuf.size(), wgpu::IndexFormat::Uint32);
                    let draw_count = if base == 3 { m.kept.get() } else { m.count };
                    pass.draw_indexed(0..draw_count, 0, 0..1);
                    calls.glow += 1;
                }
                // (the particles' added kinds, in the glow's pipelines)
                let added = |pipe: &wgpu::RenderPipeline| {
                    [(&pipes.particle_add, &gp.particle_add), (&pipes.soft_add, &gp.soft_add), (&pipes.particle_add_slim, &gp.particle_add), (&pipes.soft_add_slim, &gp.soft_add)]
                        .into_iter()
                        .find(|(p, _)| std::ptr::eq(*p, pipe))
                        .map(|(_, g)| g)
                };
                // (group 1 is bound raw below, outside the cache: forget cached bindings
                // so no later state.group could skip a needed rebind; pipeline/vertex
                // dedupe stays valid across the raw group binds)
                state.forget_bindings();
                if let Some(white) = self.white.as_ref() {
                    pass.set_bind_group(1, white.group(frame_texture_filter(0, plain_gamma)), &[]);
                    for (pipe, buf, n) in &flat_bufs {
                        let Some(g) = added(pipe) else { continue };
                        state.pipeline(&mut pass, g);
                        state.vertex0(&mut pass, buf, 0..buf.size());
                        pass.draw(0..*n, 0..1);
                        calls.glow += 1;
                    }
                }
                for (texture, bufs) in &particle_bufs {
                    pass.set_bind_group(1, texture.group(frame_texture_filter(0, plain_gamma)), &[]);
                    for (pipe, buf, n) in bufs {
                        let Some(g) = added(pipe) else { continue };
                        state.pipeline(&mut pass, g);
                        state.vertex0(&mut pass, buf, 0..buf.size());
                        pass.draw(0..*n, 0..1);
                        calls.glow += 1;
                    }
                }
            }
            for (k, pipeline) in post_pipes.blur.iter().enumerate() {
                let timestamp_pass = if k == 0 { gpu_timing::Pass::GlowBlur0 } else { gpu_timing::Pass::GlowBlur1 };
                let mut pass = target(&mut enc, "glow blur", &gl.views[1 - k], None, pass_ops::clear_color_store(wgpu::Color::BLACK), timestamp_pass);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &gl.groups[k], &[]);
                pass.draw(0..3, 0..1);
            }
            let mut pass = target(&mut enc, "glow add", resolved.as_ref().unwrap_or(&view_tex), None, pass_ops::load_color_store(), gpu_timing::Pass::GlowAdd);
            pass.set_pipeline(&post_pipes.add[usize::from(gamma)]);
            pass.set_bind_group(0, &gl.groups[0], &[]);
            pass.draw(0..3, 0..1);
        }
        if let (Some(s), Some((at, size)), Some(p)) = (&source, rect, &self.previous) {
            enc.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: s, mip_level: 0, origin: at, aspect: Default::default() },
                wgpu::TexelCopyTextureInfo { texture: &p.0, mip_level: 0, origin: Default::default(), aspect: Default::default() },
                size,
            );
        }
        // the scene to the window
        diag::mark(&mut self.profiler, "blit");
        if let (Some(t), Some(_)) = (self.scene.as_ref(), &scene) {
            let timestamp_writes = timestamp_queries.as_ref().map(|queries| {
                let pass = gpu_timing::Pass::Blit;
                timestamp_mask.set(timestamp_mask.get() | pass.mask());
                gpu_timing::writes(queries, pass)
            });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &frame_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(self.clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.blit_pipeline);
            pass.set_bind_group(0, &t.group, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some(o) = overlay {
            let pass = gpu_timing::Pass::Overlay;
            let timestamp_writes = timestamp_queries.as_ref().map(|queries| gpu_timing::writes(queries, pass));
            let timestamp_enabled = timestamp_writes.is_some();
            let emitted = o.draw_timed(&self.device, &self.queue, &mut enc, &overlay_view()?, [self.config.width, self.config.height], timestamp_writes);
            if timestamp_enabled && emitted {
                timestamp_mask.set(timestamp_mask.get() | pass.mask());
            }
        }
        let readback = match (&frame, self.capture_next) {
            (Some(f), true) if self.config.usage.contains(wgpu::TextureUsages::COPY_SRC) => Some(self.copy_out(&mut enc, &f.texture)),
            (Some(_), true) => {
                self.captured = Some(Err(anyhow::anyhow!("this window's frames cannot be read back")));
                None
            }
            _ => None,
        };
        self.capture_next = false;
        diag::mark(&mut self.profiler, "submit");
        let profiling = self.profiler.is_some();
        let t_submit = profiling.then(std::time::Instant::now);
        let timestamp_mask = timestamp_mask.get();
        let marker_mask = marker_mask.get();
        if let (Some(slot), Some(timestamps)) = (timestamp_slot, self.gpu_timestamps.as_ref()) {
            if timestamp_mask != 0 || marker_mask != 0 {
                // Ledger 111: time the resolve+copy encode only when
                // the probe + profiler are on (non-wasm); else plain.
                #[cfg(not(target_arch = "wasm32"))]
                let ts_t0 = ((self.toggles.timestamp_probe || self.toggles.present_probe) && self.profiler.is_some()).then(std::time::Instant::now);
                timestamps.encode_readback(slot, timestamp_mask, marker_mask, &mut enc);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(ts_t0) = ts_t0 {
                    let us = ts_t0.elapsed().as_micros() as u64;
                    let c = &self.counts;
                    c.ts_readbacks.fetch_add(1, Relaxed);
                    c.ts_passes.fetch_add(u64::from(timestamp_mask.count_ones()), Relaxed);
                    c.ts_encode_total_us.fetch_add(us, Relaxed);
                    c.ts_encode_max_us.fetch_max(us, Relaxed);
                }
            } else {
                timestamps.cancel(slot);
            }
        }
        self.submit_counted([self.finish_counted(enc)]);
        #[cfg(not(target_arch = "wasm32"))]
        if okm_on {
            okm_sub_e = diag::okm1_now_us();
        }
        // Count only after queue.submit returned, but snapshot/flush the prior
        // timestamp window before map_submitted can advance its async Agg.
        // This is before key commit, so the old key is still available.
        if tog.shadow_picture_probe {
            let (gpu_window_start, gpu_window_busy) = if self.profiler.is_some() {
                match self.gpu_timestamps.as_ref() {
                    Some(timestamps) => match timestamps.try_window_start() {
                        Some(start) => (Some(start), false),
                        None => (None, true),
                    },
                    None => (None, false),
                }
            } else {
                (None, false)
            };
            if let Some(line) = self.shadow_picture_probe.check_flush(std::time::Instant::now(), gpu_window_start, gpu_window_busy) {
                log::info!("{line}");
            }

            let eligible = map_shadow.is_some();
            let channel_cap = self.shadow_map_pipelines.len();
            let mut shadow_models = 0usize;
            let mut draws = ShadowPictureDrawCounts::default();
            if eligible {
                // One repeatable traversal counts every shadow-bearing model and
                // mirrors filter_map(...).zip(pipelines) for the first cap draws.
                for model in models.iter() {
                    if let Some((_, _, count)) = model.shadow.as_ref() {
                        if redraw_shadow_picture && shadow_models < channel_cap {
                            draws.record(*count);
                        }
                        shadow_models += 1;
                    }
                }
            }
            self.shadow_picture_probe.record_frame(
                eligible,
                tog.shadow_picture,
                redraw_shadow_picture,
                alternate_shadow_skip,
                self.shadow_picture_key.as_ref(),
                shadow_key.as_ref(),
                self.shadow_map.width(),
                self.settings.soft_shadows,
                shadow_models,
                channel_cap,
            );
            if redraw_shadow_picture {
                self.shadow_picture_probe.record_draws(draws);
            }
        }
        if let (Some(slot), Some(timestamps)) = (timestamp_slot, self.gpu_timestamps.as_mut()) {
            if timestamp_mask != 0 || marker_mask != 0 {
                // Ledger 111: time map_async + the one nonblocking
                // poll inside map_submitted, probe + profiler only.
                #[cfg(not(target_arch = "wasm32"))]
                let ts_t0 = ((self.toggles.timestamp_probe || self.toggles.present_probe || self.toggles.okm1_probe) && self.profiler.is_some()).then(std::time::Instant::now);
                #[cfg(not(target_arch = "wasm32"))]
                if okm_on {
                    okm_fw_s = diag::okm1_now_us();
                }
                let gid = timestamps.map_submitted(slot, timestamp_mask, marker_mask, &self.device);
                #[cfg(not(target_arch = "wasm32"))]
                if okm_on {
                    okm_gpu_id = Some(gid);
                    okm_fw_e = diag::okm1_now_us();
                }
                #[cfg(target_arch = "wasm32")]
                let _ = gid;
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(ts_t0) = ts_t0 {
                    let us = ts_t0.elapsed().as_micros() as u64;
                    let c = &self.counts;
                    if self.toggles.timestamp_probe {
                        c.ts_map_total_us.fetch_add(us, Relaxed);
                        c.ts_map_max_us.fetch_max(us, Relaxed);
                    }
                    if self.toggles.present_probe {
                        self.gap_probe.record(diag::FrameGapProbe::POLL, us);
                    }
                }
            }
        }
        if redraw_shadow_picture {
            self.shadow_picture_key = shadow_key;
        }
        let t_book = profiling.then(std::time::Instant::now);
        self.sky_unsubmitted = false;
        self.anim_submitted();
        self.bone_submitted();
        let t_present = profiling.then(std::time::Instant::now);
        let had_frame = frame.is_some();
        // (shown before the readback: a failed capture does not drop the frame)
        if let Some(f) = frame {
            self.queue.present(f);
        }
        if let (Some(t0), Some(t1), Some(t2)) = (t_submit, t_book, t_present) {
            let t_end = std::time::Instant::now();
            self.submit_split.submit_us += nanos_to_us(t1 - t0);
            self.submit_split.submit_calls += 1;
            self.submit_split.bookkeeping_us += nanos_to_us(t2 - t1);
            self.submit_split.bookkeeping_calls += 1;
            if had_frame {
                let present_us = nanos_to_us(t_end - t2);
                self.submit_split.present_us += present_us;
                self.submit_split.present_calls += 1;
                #[cfg(not(target_arch = "wasm32"))]
                if self.toggles.present_probe {
                    self.counts.record_present_probe(false, present_us);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if gap_on {
                    gap_pres = (Some(t2), Some(t_end));
                }
            }
            if let Some(line) = self.submit_split.check_flush(t_end) {
                log::info!("{line}");
            }
        }
        // Ledger 152: emit base OKM1 line; GPU durations merge via
        // a duplicate line when the timestamp map lands.
        #[cfg(not(target_arch = "wasm32"))]
        if okm_on && okm_t0.is_none() {
            // First probed frame: no previous t1, envelope unknown;
            // seed prev_t1 and emit nothing (no invalid residual).
            self.okm1_prev_t1 = Some(diag::okm1_now_us());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let (true, Some(t0)) = (okm_on, okm_t0) {
            let now = diag::okm1_now_us();
            if now <= t0 {
                // Ledger 163: invalid dt is a discontinuity, never
                // fabricated to t0+1; reseed and emit nothing.
                self.okm1_counters.discontinuities += 1;
                self.okm1_prev_t1 = Some(now);
            } else {
                let pres_s = if had_frame { t_present.map_or(-1, diag::okm1_us) } else { -1 };
                // Ledger 153: sim only when it lies inside this frame's
                // envelope; a stale/outside interval is absent, never
                // misattributed to pool C.
                let (sim_s, sim_e) = if okm_sim.0 >= t0 && okm_sim.1 <= now { okm_sim } else { (-1, -1) };
                // Ledger 154: same envelope rule for input; prep closes
                // at sub_s (encoder creation), absent if either end is
                // missing/outside (never fabricated).
                let (inp_s, inp_e) = if okm_inp.0 >= t0 && okm_inp.1 <= now { okm_inp } else { (-1, -1) };
                let (prep_s, prep_e) = if okm_prep_s >= t0 && okm_sub_s >= okm_prep_s && okm_sub_s <= now { (okm_prep_s, okm_sub_s) } else { (-1, -1) };
                let rec = diag::Okm1Record {
                    f: self.okm1_frame,
                    t0,
                    // P0: acq_e absent; parser D=[t0,acq_e) would
                    // misattribute the whole loop gap to acquire.
                    acq_e: -1,
                    sim_s,
                    sim_e,
                    sub_s: okm_sub_s,
                    sub_e: okm_sub_e,
                    pres_s,
                    t1: now,
                    fw_s: okm_fw_s,
                    fw_e: okm_fw_e,
                    gm: -1,
                    gm_end: -1,
                    go: -1,
                    go_end: -1,
                    inp_s,
                    inp_e,
                    prep_s,
                    prep_e,
                };
                self.okm1_prev_t1 = Some(rec.t1);
                self.okm1_frame = self.okm1_frame.wrapping_add(1);
                log::info!("{}", rec.line());
                if let Some(gid) = okm_gpu_id {
                    diag::okm1_pending_push(&mut self.okm1_pending, 8, (self.okm1_gen, gid, rec), &mut self.okm1_counters);
                }
            }
            // Ledger 163: emit counters when changed, throttled to
            // every 120 probed frames (plus first change).
            if self.okm1_counters != self.okm1_counters_logged && (self.okm1_frame.is_multiple_of(120) || self.okm1_counters_logged == diag::Okm1Counters::default()) {
                log::info!("{}", self.okm1_counters.line(self.okm1_gen));
                self.okm1_counters_logged = self.okm1_counters;
            }
        }
        // (round 28: the probe's second slot — after the submit+present block, before
        // end_frame; present is conditional, so this is the first point that is always
        // past both)
        diag::mark(&mut self.profiler, "probe");
        self.probe_writes(1);
        // (a device bisect run: the per-phase timings, every 60 frames by default; the
        // per-pass call breakdown alongside it, so a frame's call count is explained)
        self.last_calls = calls;
        self.last_floor_shadow_batches = (calls.floor_shadow_batches, fs_batches_total);
        if let Some((engaged, cells, coverage)) = shadow_scissor_probe {
            self.shadow_scissor_split.record(engaged, cells, coverage);
            if let Some(line) = self.shadow_scissor_split.check_flush(std::time::Instant::now()) {
                log::info!("{line}");
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if gap_on {
            let end = std::time::Instant::now();
            if let (Some(prev), Some(entry), (Some(acq_s), Some(acq_e)), (Some(pres_s), Some(pres_e))) = (gap_prev_end, gap_entry, gap_acq, gap_pres) {
                let us = |a: std::time::Instant, b: std::time::Instant| b.duration_since(a).as_micros() as u64;
                self.gap_probe.record_partition([us(prev, entry), us(entry, acq_s), us(acq_s, acq_e), us(acq_e, pres_s), us(pres_s, pres_e), us(pres_e, end)], us(prev, end));
            }
            self.last_frame_end = Some(end);
        }
        if let Some(report) = diag::end_frame(&mut self.profiler) {
            log::info!("frame profile:\n{report}");
            if let Some(line) = self.gap_probe.summary() {
                log::info!("{line}");
            }
            self.gap_probe.reset();
            log::info!("{}", self.last_calls.summary(stats.draw_calls));
            log::info!(
                "would cull {} of {} statics, {} of {} main-pass batches (cell cull; batches are culled in the main pass), floor-shadow batches kept {} of {}",
                self.last_would_cull.0,
                self.last_would_cull.1,
                self.last_would_cull_batches.0,
                self.last_would_cull_batches.1,
                self.last_floor_shadow_batches.0,
                self.last_floor_shadow_batches.1
            );
        }
        if let Some((buf, padded)) = readback {
            self.captured = Some(self.read_back(&buf, padded));
        }
        // Ledger 155: after submit+present, so the sentinel write +
        // compute sit between frames and the next production write
        // overwrites the endpoints before any draw reads them.
        self.globals_sentinel_step(tog.globals_sentinel);
        Ok(stats)
    }

    /// Ledger 155: one-shot StageArrays endpoint sentinel (opt-in
    /// `globals_sentinel`). Dispatches after a presented frame, then
    /// polls the async map on later frames (never blocks) and logs
    /// PASS/FAIL once. Production layout/pipelines untouched: the
    /// production buffer is bound through a separate COMPUTE layout
    /// (uniform, no dynamic offset, min size = StageArrays, exactly
    /// as group 0 binding 1 declares it).
    fn globals_sentinel_step(&mut self, on: bool) {
        if !on || self.globals_sentinel_done {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            // WebGL2 has no compute; never dispatch there.
            log::info!("globals-sentinel: SKIP (wasm, no compute)");
            self.globals_sentinel_done = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(pending) = self.globals_sentinel_pending.take() {
                let _ = self.device.poll(wgpu::PollType::Poll);
                let mapped = pending.mapped.lock().ok().and_then(|mut m| m.take());
                match mapped {
                    None => self.globals_sentinel_pending = Some(pending),
                    Some(false) => {
                        log::warn!("globals-sentinel: FAIL map error (expected {GLOBALS_SENTINEL_EXPECTED:?})");
                        self.globals_sentinel_done = true;
                    }
                    Some(true) => {
                        let got = {
                            let slice = pending.staging.slice(..);
                            slice.get_mapped_range().ok().map(|data| {
                                let mut got = [GLOBALS_SENTINEL_POISON; 4];
                                for (i, chunk) in data.as_chunks::<4>().0.iter().take(4).enumerate() {
                                    got[i] = i32::from_le_bytes(*chunk);
                                }
                                got
                            })
                        };
                        pending.staging.unmap();
                        match got {
                            Some(got) if got == GLOBALS_SENTINEL_EXPECTED => {
                                log::info!("globals-sentinel: PASS grass.first/last + floor_shades.first/last = {got:?}");
                            }
                            other => {
                                log::warn!("globals-sentinel: FAIL got {other:?} expected {GLOBALS_SENTINEL_EXPECTED:?} (poison {GLOBALS_SENTINEL_POISON} = dispatch never wrote)");
                            }
                        }
                        self.globals_sentinel_done = true;
                    }
                }
                return;
            }
            let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("globals sentinel"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<StageArrays>() as u64),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                        count: None,
                    },
                ],
            });
            let output = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("globals sentinel out"),
                size: 16,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("globals sentinel staging"),
                size: 16,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("globals sentinel"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: self.stage_arrays.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: output.as_entire_binding() }],
            });
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("globals sentinel"), source: wgpu::ShaderSource::Wgsl(GLOBALS_SENTINEL_WGSL.into()) });
            let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("globals sentinel"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
            let pipeline = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("globals sentinel"),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
            // Poison first, then sentinel endpoints into the production
            // buffer; both writes flush ahead of the compute submit, and
            // the next frame's production write lands after it.
            self.queue.write_buffer(&output, 0, bytemuck::bytes_of(&[GLOBALS_SENTINEL_POISON; 4]));
            self.queue.write_buffer(&self.stage_arrays, 0, bytemuck::bytes_of(&globals_sentinel_arrays()));
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("globals sentinel") });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("globals sentinel"), timestamp_writes: None });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            enc.copy_buffer_to_buffer(&output, 0, &staging, 0, 16);
            self.submit_counted([self.finish_counted(enc)]);
            let mapped = Arc::new(std::sync::Mutex::new(None));
            let callback = Arc::clone(&mapped);
            staging.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                if let Ok(mut slot) = callback.lock() {
                    *slot = Some(result.is_ok());
                }
            });
            self.globals_sentinel_pending = Some(GlobalsSentinelPending { staging, mapped });
            log::info!("globals-sentinel: dispatched (expected {GLOBALS_SENTINEL_EXPECTED:?})");
        }
    }

    /// Queue a copy of `tex` into a mappable buffer (rows padded to 256 bytes).
    fn copy_out(&self, enc: &mut wgpu::CommandEncoder, tex: &wgpu::Texture) -> (wgpu::Buffer, u32) {
        let (w, h) = (self.config.width, self.config.height);
        let padded = (4 * w).div_ceil(256) * 256; // rows must be 256-byte aligned for copies
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: Default::default(), aspect: Default::default() },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        (buf, padded)
    }

    /// Map a buffer from [`Renderer::copy_out`] and unpack it to RGBA8 (BGRA surfaces are swizzled).
    fn read_back(&self, buf: &wgpu::Buffer, padded: u32) -> Result<Image> {
        let (w, h) = (self.config.width, self.config.height);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        let data = slice.get_mapped_range().map_err(|e| anyhow::anyhow!("map: {e:?}"))?;
        let mut rgba = Vec::with_capacity((4 * w * h) as usize);
        for row in 0..h as usize {
            rgba.extend_from_slice(&data[row * padded as usize..row * padded as usize + 4 * w as usize]);
        }
        if matches!(self.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb) {
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Ok(Image { width: w, height: h, rgba })
    }

    /// Read back the last offscreen frame as tightly packed RGBA8 (headless mode, or after an
    /// offscreen render on a windowed renderer — the batch A/B's capture. A window frame is
    /// never read back this way: after a normal window frame, this still holds the last
    /// offscreen render, not the window's frame).
    pub fn capture(&self) -> Result<Image> {
        let tex = self.offscreen.as_ref().context("capture needs a headless renderer")?;
        let mut enc = self.device.create_command_encoder(&Default::default());
        let (buf, padded) = self.copy_out(&mut enc, tex);
        self.submit_counted([self.finish_counted(enc)]);
        self.read_back(&buf, padded)
    }
}

/// The next mip level of RGBA8 texels (None: fewer texels than `w` x `h`): each texel the four above it, their
/// colours weighted by their alpha (a cut-out's transparent texels do not darken its edges), the alpha averaged.
fn halve(w: u32, h: u32, px: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for (i, o) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % nw, i as u32 / nw);
        let (mut c, mut a, mut k) = ([0u32; 3], 0u32, 0u32);
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let at = (((2 * y + dy).min(h - 1) * w + (2 * x + dx).min(w - 1)) * 4) as usize;
            let t = px.get(at..at + 4)?;
            // (+1: a block all transparent keeps its colours' average)
            let weight = u32::from(t[3]) + 1;
            (a, k) = (a + u32::from(t[3]), k + weight);
            for (c, t) in c.iter_mut().zip(t) {
                *c += u32::from(*t) * weight;
            }
        }
        for (o, c) in o.iter_mut().zip(c) {
            *o = (c / k) as u8;
        }
        o[3] = (a / 4) as u8;
    }
    Some((nw, nh, out))
}

/// Tekken Tag's shadow picture of `side` texels a side, and its bind group.
fn shadow_picture(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler, side: u32) -> (wgpu::Texture, wgpu::BindGroup, wgpu::Texture) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shadow picture"),
        size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) }],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shadow picture depth"),
        size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    (texture, group, depth)
}

fn make_offscreen(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: config.format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &config.view_formats,
    })
}

fn make_depth(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

pub mod batched_statics;
pub mod cell_cull;
pub mod diag;
pub mod draw_state;
pub mod pass_ops;
pub mod sky_upload;
pub mod sort_cache;
pub mod sort_order;
pub mod static_batch;
pub mod strip_batch;
pub mod vertex_stats;
pub mod watchdog;
#[cfg(not(target_arch = "wasm32"))]
pub mod write_probe;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_gpu;

const EARLY_STACK_CAP: usize = 64;
fn fill_early_flags<'a>(stack: &'a mut [bool; EARLY_STACK_CAP], overflow: &'a mut Vec<bool>, flags: impl Iterator<Item = bool>) -> &'a [bool] {
    overflow.clear();
    let mut len = 0usize;
    for flag in flags {
        if len < EARLY_STACK_CAP {
            stack[len] = flag;
        } else {
            if len == EARLY_STACK_CAP {
                overflow.extend_from_slice(stack);
            }
            overflow.push(flag);
        }
        len += 1;
    }
    if len <= EARLY_STACK_CAP {
        &stack[..len]
    } else {
        overflow.as_slice()
    }
}

#[cfg(test)]
mod stage_submit_tests {
    use super::{
        loose_cull_applies, nanos_to_us, shadow_picture_key_change_reasons, stage_visibility_hint, AlternateShadows, PrepVisiblePath, PrepVisibleSplit, ShadowPictureDrawCounts, ShadowPictureKey,
        ShadowPictureProbe, ShadowScissorSplit, StripCullSplit, StripDrawProbeSample, SubmitSplit,
    };
    use std::time::Duration;

    #[test]
    fn visibility_hint_only_rejects_false_statics() {
        let visible = [false, true, false];
        assert_eq!(stage_visibility_hint(&visible, true, 0), Some(false));
        assert_eq!(stage_visibility_hint(&visible, true, 1), Some(true));
        assert_eq!(stage_visibility_hint(&[false], false, 0), None);
        assert_eq!(stage_visibility_hint(&[], true, 0), None);
        // Ledger 144: loose cull is a pure filter on main statics only.
        assert!(loose_cull_applies(true, 0, false, false, false));
        assert!(loose_cull_applies(true, 4, false, false, false));
        assert!(loose_cull_applies(true, 5, false, false, false));
        assert!(!loose_cull_applies(false, 0, false, false, false));
        assert!(!loose_cull_applies(true, 2, false, false, false));
        assert!(!loose_cull_applies(true, 0, true, false, false));
        assert!(!loose_cull_applies(true, 0, false, true, false));
        assert!(!loose_cull_applies(true, 0, false, false, true));
    }

    #[test]
    fn submit_split_flush_emits_and_resets() {
        let mut s = SubmitSplit::default();
        let t0 = std::time::Instant::now();
        s.record_acquire(1000, false, false);
        s.record_acquire(200, true, false);
        s.submit_us = 2000;
        s.submit_calls = 1;
        s.bookkeeping_us = 50;
        s.bookkeeping_calls = 1;
        s.present_us = 300;
        s.present_calls = 1;
        assert!(s.check_flush(t0).is_none());
        assert!(s.check_flush(t0 + Duration::from_millis(500)).is_none());
        let line = s.check_flush(t0 + Duration::from_millis(1000)).expect("flush");
        assert!(line.starts_with("submit-split:"), "{line}");
        assert!(line.contains("1 occluded, 0 other"), "{line}");
        assert!(line.contains("submit 2.00 ms"), "{line}");
        assert_eq!(s.acquire_calls, 0);
        assert_eq!(nanos_to_us(Duration::from_nanos(1500)), 1);
    }

    #[test]
    fn prep_visible_split_flush_emits_and_resets() {
        // (round 54, DeepSeek prep-visible job adapted)
        let mut s = PrepVisibleSplit::default();
        let t0 = std::time::Instant::now();
        s.record(PrepVisiblePath::Fast, 100);
        s.record(PrepVisiblePath::Mixed, 2000);
        s.record(PrepVisiblePath::NoCull, 50);
        s.record(PrepVisiblePath::Empty, 5);
        assert!(s.check_flush(t0).is_none(), "first flush only opens the window");
        assert!(s.check_flush(t0 + Duration::from_millis(500)).is_none());
        let line = s.check_flush(t0 + Duration::from_millis(1000)).expect("flush");
        assert!(line.starts_with("prep-visible-split:"), "{line}");
        assert!(line.contains("fast 1x100.0us"), "{line}");
        assert!(line.contains("mixed 1x2000.0us"), "{line}");
        assert!(line.contains("no_cull 1x50.0us"), "{line}");
        assert!(line.contains("empty 1x5.0us"), "{line}");
        assert_eq!(s.total_calls(), 0);
    }

    #[test]
    fn strip_cull_split_flush_emits_and_resets() {
        let mut s = StripCullSplit::default();
        let t0 = std::time::Instant::now();
        s.record(0, 0, 999);
        assert_eq!(s.frames, 0, "empty frames are not counted");
        s.record(80, 100, 40);
        s.record(60, 100, 20);
        assert!(s.check_flush(t0).is_none(), "first flush only opens the window");
        assert!(s.check_flush(t0 + Duration::from_millis(500)).is_none());
        let line = s.check_flush(t0 + Duration::from_millis(1000)).expect("flush");
        assert!(line.starts_with("strip-cell-cull: 1s summary frames=2"), "{line}");
        assert!(line.contains("culled=70.0 of 100.0"), "{line}");
        assert!(line.contains("strip_cull_us=30.0/frame"), "{line}");
        assert_eq!(s.frames, 0);
    }

    #[test]
    fn strip_draw_probe_flush_emits_averages_and_resets() {
        let mut s = StripCullSplit::default();
        let t0 = std::time::Instant::now();
        s.record_draw_probe(StripDrawProbeSample {
            static_candidates: 10,
            sky_candidates: 4,
            batch_draws: 1,
            static_draws: 2,
            sky_draws: 3,
            visibility_skips: 2,
            cell_cull_skips: 1,
            batch_fallbacks: 1,
            cull_cache_reuses: 5,
            submitted_indices: 90,
            max_draw_indices: 60,
            triangles: 30,
            cpu_us: 100,
            ..Default::default()
        });
        s.record_draw_probe(StripDrawProbeSample {
            static_candidates: 6,
            sky_candidates: 2,
            batch_draws: 1,
            static_draws: 0,
            sky_draws: 1,
            visibility_skips: 0,
            cell_cull_skips: 3,
            batch_fallbacks: 0,
            cull_cache_reuses: 1,
            submitted_indices: 60,
            max_draw_indices: 45,
            triangles: 20,
            cpu_us: 200,
            ..Default::default()
        });
        assert!(s.check_flush(t0).is_none());
        assert!(s.check_flush(t0 + std::time::Duration::from_millis(500)).is_none());
        let line = s.check_flush(t0 + std::time::Duration::from_millis(1000)).expect("probe window flush");
        assert!(line.starts_with("strip-draw-probe: 1s summary frames=2"), "{line}");
        for want in [
            "static_candidates=8.0/frame",
            "sky_candidates=3.0/frame",
            "batch_draws=1.0/frame",
            "static_draws=1.0/frame",
            "sky_draws=2.0/frame",
            "visibility_skips=1.0/frame",
            "cell_cull_skips=2.0/frame",
            "batch_fallbacks=0.5/frame",
            "cull_cache_reuses=3.0/frame",
            "indices=75.0/frame",
            "max_draw_indices=60",
            "triangles=25.0/frame",
            "cpu_us=150.0/frame",
        ] {
            assert!(line.contains(want), "{want} in {line}");
        }
        assert_eq!(s.probe_frames, 0);
        assert_eq!(s.probe.submitted_indices, 0);
        assert_eq!(s.probe.max_draw_indices, 0);
    }

    #[test]
    fn strip_draw_probe_saturates_totals() {
        let mut s = StripCullSplit::default();
        let sample = StripDrawProbeSample { static_candidates: u64::MAX, submitted_indices: u64::MAX, max_draw_indices: u64::MAX, cpu_us: u64::MAX, ..Default::default() };
        s.record_draw_probe(sample);
        s.record_draw_probe(sample);
        assert_eq!(s.probe_frames, 2);
        assert_eq!(s.probe.static_candidates, u64::MAX);
        assert_eq!(s.probe.submitted_indices, u64::MAX);
        assert_eq!(s.probe.max_draw_indices, u64::MAX);
        assert_eq!(s.probe.cpu_us, u64::MAX);
    }

    #[test]
    fn strip_draw_probe_without_samples_emits_no_line() {
        let mut s = StripCullSplit::default();
        let t0 = std::time::Instant::now();
        assert!(s.check_flush(t0).is_none());
        assert!(s.check_flush(t0 + std::time::Duration::from_secs(2)).is_none());
    }

    #[test]
    fn shadow_scissor_split_flush_emits_and_resets() {
        let mut s = ShadowScissorSplit::default();
        let t0 = std::time::Instant::now();
        s.record(true, false, 25.0);
        s.record(true, false, 35.0);
        s.record(false, true, 0.0);
        s.record(false, false, 0.0);
        assert!(s.check_flush(t0).is_none(), "first flush only opens the window");
        assert!(s.check_flush(t0 + Duration::from_millis(500)).is_none());
        let line = s.check_flush(t0 + Duration::from_millis(1000)).expect("flush");
        assert!(line.starts_with("shadow-footprint: 1s summary frames=4 engaged=2"), "{line}");
        assert!(line.contains("cells_blocked=1 other_none=1"), "{line}");
        assert!(line.contains("avg_coverage=30.0%"), "{line}");
        assert_eq!(s.frames, 0);
    }

    #[test]
    fn blend_range_matches_original_range_array_expression() {
        // (round 55, DeepSeek)
        let configs: &[(u32, [u32; 2], u32)] = &[(0, [5, 10], 20), (0, [0, 0], 5), (3, [5, 5], 10), (10, [3, 7], 15), (100, [0, 0], 100), (0, [20, 20], 20)];
        for &(bf, layers, count) in configs {
            for k in 0..8 {
                let range = [bf, layers[0], layers[1], count];
                let expected = match (range.get(k / 2), range.get(k / 2 + 1)) {
                    (Some(&from), Some(&to)) if from < to => Some((from, to)),
                    _ => None,
                };
                assert_eq!(super::blend_range(bf, layers, count, k), expected, "bf={bf} layers={layers:?} count={count} k={k}");
            }
        }
        assert_eq!(super::blend_range(0, [5, 10], 20, 100), None);
    }

    #[test]
    fn shadow_picture_models_keep_order_and_zip_caps_at_four_channels() {
        // (round 55, ChatGPT: a model without a shadow consumes no mask channel)
        let models = [(0usize, Some(100usize)), (1, None), (2, Some(102)), (3, Some(103)), (4, Some(104)), (5, Some(105))];
        let pipelines = [0usize, 1, 2, 3];
        let actual: Vec<_> = models.iter().filter_map(|(model, shadow)| shadow.as_ref().map(|shadow| (*model, *shadow))).zip(pipelines.iter().copied()).collect();
        assert_eq!(actual, vec![((0, 100), 0), ((2, 102), 1), ((3, 103), 2), ((4, 104), 3)]);
        let none: [(usize, Option<usize>); 3] = [(0, None), (1, None), (2, None)];
        assert_eq!(none.iter().filter_map(|(m, sh)| sh.as_ref().map(|sh| (*m, *sh))).zip(pipelines.iter().copied()).count(), 0);
    }

    fn shadow_probe_key(globals: [u32; 6], models: Vec<(u64, u64)>) -> ShadowPictureKey {
        ShadowPictureKey { globals, models }
    }

    #[test]
    fn shadow_picture_probe_local_window_flushes_and_resets() {
        let mut p = ShadowPictureProbe::default();
        let t0 = std::time::Instant::now();
        assert!(p.check_flush(t0, None, false).is_none(), "empty initial window opens without a line");

        let key = shadow_probe_key([1; 6], vec![(10, 20)]);
        p.record_frame(true, false, true, false, None, Some(&key), 128, false, 5, 4);
        let mut draws = ShadowPictureDrawCounts::default();
        draws.record(17);
        draws.record(9);
        p.record_draws(draws);
        assert!(p.check_flush(t0 + Duration::from_millis(999), None, false).is_none());
        let line = p.check_flush(t0 + Duration::from_secs(1), None, false).expect("one-second summary");
        assert!(line.starts_with("shadow-picture-probe: 1s summary window_source=local window_partial=false window_deferred=false submitted=1"), "{line}");
        assert!(line.contains("eligible=1 ineligible=0 redraws=1 cache_hits=0 alternate_skips=0 bypass=0"), "{line}");
        assert!(line.contains("mask_draws=2 draws_per_redraw=2.00 mask_indices=26 indices_per_redraw=26.0"), "{line}");
        assert!(line.contains("max_indices_per_draw=17 max_draws_per_redraw=2 max_indices_per_redraw=26"), "{line}");
        assert!(line.contains("eligible_over_cap=1 over_cap_redraws=1 truncated_models=1"), "{line}");
        assert!(line.contains("target_side_last=128 target_side_128=1"), "{line}");
        assert!(line.contains("shadow_models_total=5 shadow_models_per_eligible=5.00"), "{line}");
        assert!(line.contains("soft_shadows_last=false soft_on=0 soft_off=1"), "{line}");
        assert_eq!(p.submitted_frames, 0, "flush resets the counters");
        assert!(p.check_flush(t0 + Duration::from_secs(3), None, false).is_none(), "empty windows stay silent");
    }

    #[test]
    fn shadow_picture_probe_waits_for_shared_gpu_window_to_advance() {
        let mut p = ShadowPictureProbe::default();
        let t0 = std::time::Instant::now();
        let gpu0 = t0;
        let gpu1 = t0 + Duration::from_secs(1);
        let key = shadow_probe_key([1; 6], vec![]);
        assert!(p.check_flush(t0, Some(gpu0), false).is_none(), "initial GPU anchor only opens the window");
        p.record_frame(true, false, true, false, None, Some(&key), 128, false, 0, 4);
        assert!(p.check_flush(t0 + Duration::from_secs(2), None, true).is_none(), "busy callback lock is never waited on");
        let line = p.check_flush(t0 + Duration::from_secs(2), Some(gpu1), false).expect("GPU window advance flushes");
        assert!(line.contains("submitted=1 eligible=1 ineligible=0 redraws=1"), "{line}");
        assert!(line.contains("window_source=gpu-anchor window_partial=true window_deferred=true"), "{line}");
    }

    #[test]
    fn shadow_picture_probe_reason_split_and_overlap_are_explicit() {
        let old = shadow_probe_key([1; 6], vec![(10, 20), (11, 21)]);
        let globals_and_revision = shadow_probe_key([2; 6], vec![(10, 22), (11, 21)]);
        let reasons = shadow_picture_key_change_reasons(&old, &globals_and_revision);
        assert!(reasons.globals);
        assert!(!reasons.model_identity_order);
        assert!(reasons.model_revision);

        let reordered = shadow_probe_key([1; 6], vec![(11, 21), (10, 22)]);
        let reasons = shadow_picture_key_change_reasons(&old, &reordered);
        assert!(!reasons.globals);
        assert!(reasons.model_identity_order);
        assert!(!reasons.model_revision, "revision is classified only for an unchanged identity sequence");

        let mut p = ShadowPictureProbe::default();
        p.record_frame(true, false, true, false, None, Some(&old), 128, false, 0, 4);
        p.record_frame(true, false, true, false, Some(&old), Some(&globals_and_revision), 128, false, 2, 4);
        p.record_frame(true, false, true, false, Some(&old), Some(&reordered), 128, false, 5, 4);
        assert_eq!(p.key_first_invalidated, 1);
        assert_eq!(p.key_globals_changed, 1);
        assert_eq!(p.key_model_revision_changed, 1);
        assert_eq!(p.key_model_identity_order_changed, 1);
        assert_eq!(p.over_cap_redraws, 1);
        assert_eq!(p.truncated_models, 1);
    }

    #[test]
    fn alternate_shadows_defers_changed_redraws_only() {
        let mut a = AlternateShadows::default();
        // Disabled: the existing key decision passes through untouched.
        assert_eq!(a.decide(false, false, true, false), (true, false));
        assert_eq!(a.decide(false, false, false, false), (false, false));
        // Enabled, key changes every frame: redraw, skip, redraw, skip.
        assert_eq!(a.decide(true, false, true, false), (true, false));
        assert_eq!(a.decide(true, false, true, false), (false, true));
        assert_eq!(a.decide(true, false, true, false), (true, false));
        assert_eq!(a.decide(true, false, true, false), (false, true));
        // Parity is frame-anchored: a cache hit on a due frame does not
        // bank a redraw, so the next changed frame still skips and the
        // one after redraws (redraws stay on alternate frames).
        assert_eq!(a.decide(true, false, false, false), (false, false));
        assert_eq!(a.decide(true, false, true, false), (false, true));
        assert_eq!(a.decide(true, false, true, false), (true, false));
    }

    #[test]
    fn alternate_shadows_invalidation_and_ineligible_force_redraw() {
        let mut a = AlternateShadows::default();
        assert_eq!(a.decide(true, false, true, false), (true, false));
        // Invalidated key (soft_shadows recreation / first frame) redraws
        // even on the skip frame, and the frame after it skips again.
        assert_eq!(a.decide(true, false, true, true), (true, false));
        assert_eq!(a.decide(true, false, true, false), (false, true));
        // Ineligible/bypass frames restart parity, so returning to an
        // eligible frame (e.g. a new stage) redraws instead of showing
        // the previous picture.
        assert_eq!(a.decide(true, true, false, false), (false, false));
        assert_eq!(a.decide(true, false, true, false), (true, false));
        // Toggle reset (set_toggles) restarts with an update frame.
        a.reset();
        assert_eq!(a.decide(true, false, true, false), (true, false));
        assert_eq!(a.decide(true, false, true, false), (false, true));
    }

    #[test]
    fn shadow_picture_probe_counts_alternate_skip_separately() {
        let key = shadow_probe_key([1; 6], vec![]);
        let changed = shadow_probe_key([2; 6], vec![]);
        let mut p = ShadowPictureProbe::default();
        p.record_frame(true, false, false, true, Some(&key), Some(&changed), 128, false, 0, 4);
        p.record_frame(true, false, false, false, Some(&key), Some(&key), 128, false, 0, 4);
        assert_eq!(p.alternate_skips, 1);
        assert_eq!(p.cache_hits, 1);
        assert_eq!(p.redraws, 0);
    }

    #[test]
    fn shadow_picture_probe_counts_bypass_ineligible_and_cache_hit_separately() {
        let key = shadow_probe_key([1; 6], vec![]);
        let mut p = ShadowPictureProbe::default();
        p.record_frame(true, true, false, false, None, Some(&key), 128, false, 0, 4);
        p.record_frame(false, true, false, false, None, None, 128, false, 0, 4);
        p.record_frame(true, false, false, false, Some(&key), Some(&key), 2048, true, 0, 4);
        assert_eq!(p.submitted_frames, 3);
        assert_eq!(p.eligible, 2);
        assert_eq!(p.ineligible, 1);
        assert_eq!(p.bypass, 2);
        assert_eq!(p.cache_hits, 1);
        assert_eq!(p.redraws, 0);
        assert_eq!(p.target_side_128, 2);
        assert_eq!(p.target_side_2048, 1);
        assert_eq!(p.soft_shadows_on, 1);
        assert_eq!(p.soft_shadows_off, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ledger 89 DeepSeek scissor tests (+ Muse floor-translation case).
    fn scissor_cull(floor: Mat4) -> ShadowPictureCull {
        ShadowPictureCull::new(floor, [0.2, 0.1, 0.0, 1.0], [0.0, 0.0, 0.5, 1.0])
    }
    fn scissor_camera() -> Mat4 {
        glam::camera::rh::proj::directx::perspective(1.0, 16.0 / 9.0, 0.1, 100.0) * glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 2.0, 6.0), Vec3::ZERO, Vec3::Y)
    }
    fn scissor_bounds() -> [Vec3; 2] {
        [Vec3::new(-2.0, -0.01, -2.0), Vec3::new(2.0, 0.01, 2.0)]
    }
    #[test]
    fn shadow_scissor_rect_within_target_and_contains_centre() {
        let c = scissor_cull(Mat4::IDENTITY);
        let vp = scissor_camera();
        let [x, y, w, h] = shadow_scissor_rect(&c, vp, [640, 360], scissor_bounds(), false).expect("footprint");
        assert!(w > 0 && h > 0 && x + w <= 640 && y + h <= 360);
        let clip = vp * c.o.extend(1.0);
        let px = (clip.x / clip.w * 0.5 + 0.5) * 640.0;
        let py = (0.5 - clip.y / clip.w * 0.5) * 360.0;
        assert!(px >= x as f32 && px <= (x + w) as f32 && py >= y as f32 && py <= (y + h) as f32);
    }
    #[test]
    fn shadow_scissor_translated_floor_still_contains_centre() {
        // Bounds are local; a translated floor must widen/shift the l extent, not shrink it.
        let c = scissor_cull(Mat4::from_translation(Vec3::new(25.0, 0.0, 0.0)));
        let vp = scissor_camera();
        let rect = shadow_scissor_rect(&c, vp, [640, 360], scissor_bounds(), false);
        if let Some([x, y, w, h]) = rect {
            let clip = vp * c.o.extend(1.0);
            let px = (clip.x / clip.w * 0.5 + 0.5) * 640.0;
            let py = (0.5 - clip.y / clip.w * 0.5) * 360.0;
            assert!(px >= x as f32 && px <= (x + w) as f32 && py >= y as f32 && py <= (y + h) as f32);
        }
    }
    #[test]
    fn shadow_scissor_restrictions_return_none() {
        let c = scissor_cull(Mat4::IDENTITY);
        assert!(shadow_scissor_rect(&c, scissor_camera(), [640, 360], scissor_bounds(), true).is_none());
        assert!(shadow_scissor_rect(&c, Mat4::ZERO, [640, 360], scissor_bounds(), false).is_none());
        assert!(shadow_scissor_rect(&c, scissor_camera(), [0, 360], scissor_bounds(), false).is_none());
        let zero_scale = ShadowPictureCull::new(Mat4::IDENTITY, [0.2, 0.1, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]);
        assert!(shadow_scissor_rect(&zero_scale, scissor_camera(), [640, 360], scissor_bounds(), false).is_none());
    }

    #[test]
    fn shadow_picture_resolution_matches_gpu_cost_tiers() {
        assert_eq!(shadow_side(wgpu::DeviceType::IntegratedGpu, false), 128);
        assert_eq!(shadow_side(wgpu::DeviceType::DiscreteGpu, false), 1024);
        assert_eq!(shadow_side(wgpu::DeviceType::IntegratedGpu, true), 2048);
    }

    #[test]
    fn alpha_zero_disables_both_shadow_routes_but_none_keeps_legacy_shadow() {
        let shadow = |alpha| Shadow { toward: Vec3::Y, floor: 0.0, colour: Vec3::ZERO, alpha, around: None };
        assert!(visible_shadow(Some(shadow(Some(0.0)))).is_none());
        assert!(visible_shadow(Some(shadow(Some(0.5)))).is_some());
        assert!(visible_shadow(Some(shadow(None))).is_some());
        assert!(visible_shadow(Some(Shadow { toward: Vec3::ZERO, ..shadow(None) })).is_none());
        assert!(visible_shadow(None).is_none());
    }

    #[test]
    fn sky_generation_wrap_invalidates_sort_and_centroid_caches() {
        let mut generation = u64::MAX;
        let key = crate::sort_cache::SortKey::new(Mat4::IDENTITY, Mat4::IDENTITY, 0, false);
        let mut meter = crate::sort_cache::SortSkipMeter::default();
        assert!(!meter.observe(key));
        let mut centroids = Some((0, vec![Vec3::new(1.0, 2.0, 3.0)]));
        advance_sky_generation(&mut generation, &mut meter, &mut centroids);
        assert_eq!(generation, 0);
        assert_eq!(meter.last_key(), None);
        assert!(centroids.is_none());
    }

    #[test]
    fn floor_shadow_lazy_mesh_keep_matches_original_predicate() {
        use std::cell::Cell;
        for no_shadow_cull in [false, true] {
            for has_cells in [false, true] {
                for screen_visible in [false, true] {
                    for shadow_off in [false, true] {
                        let visibility_calls = Cell::new(0usize);
                        let shadow_calls = Cell::new(0usize);
                        let expected = no_shadow_cull || has_cells || (!shadow_off && screen_visible);
                        let actual = floor_shadow_mesh_keep(
                            no_shadow_cull,
                            has_cells,
                            || {
                                visibility_calls.set(visibility_calls.get() + 1);
                                screen_visible
                            },
                            || {
                                shadow_calls.set(shadow_calls.get() + 1);
                                shadow_off
                            },
                        );
                        assert_eq!(actual, expected, "nsc={no_shadow_cull}, cells={has_cells}, visible={screen_visible}, off={shadow_off}");
                        let should_read_visibility = !no_shadow_cull && !has_cells;
                        assert_eq!(visibility_calls.get(), usize::from(should_read_visibility));
                        assert_eq!(shadow_calls.get(), usize::from(should_read_visibility && screen_visible));
                    }
                }
            }
        }
    }

    fn metadata_test_vertex(pos: [f32; 3], cell: [f32; 4]) -> StaticVertex {
        StaticVertex { pos, uv: [0.0; 2], color: [0.0; 4], cell, normal: [0.0; 4] }
    }

    fn assert_static_vertex_summary_matches_reference(vertices: &[StaticVertex]) {
        let expected = StaticVertexSummary {
            flat: level(vertices),
            bounds: bounds(vertices),
            cells: vertices.iter().any(|v| v.cell[3] > 0.5),
            cell_span: cell_cull::CellSpan::of(vertices.iter().map(|v| v.cell)),
        };
        let actual = summarize_static_vertices(vertices);
        assert_eq!(actual.flat, expected.flat);
        assert_eq!(actual.bounds.map(|v| v.to_array().map(f32::to_bits)), expected.bounds.map(|v| v.to_array().map(f32::to_bits)));
        assert_eq!(actual.cells, expected.cells);
        assert_eq!(actual.cell_span, expected.cell_span);
    }

    #[test]
    fn fused_static_vertex_summary_matches_reference_for_empty_varied_and_edge_inputs() {
        assert_static_vertex_summary_matches_reference(&[]);
        assert_static_vertex_summary_matches_reference(&[
            metadata_test_vertex([f32::NAN, 1.0, 2.0], [0.0, 0.0, 0.0, 0.0]),
            metadata_test_vertex([f32::INFINITY, -3.0, f32::NEG_INFINITY], [2.0, -1.0, 0.0, 1.0]),
            metadata_test_vertex([4.0, 7.0, 8.0], [f32::NAN, 0.0, 0.0, 1.0]),
            metadata_test_vertex([-2.0, 5.0, 3.0], [1.0, 4.0, 0.0, f32::INFINITY]),
        ]);

        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 32) as u32
        };
        for len in 0..192 {
            let mut vertices = Vec::with_capacity(len);
            for i in 0..len {
                let pos = [next() as i32 as f32 / 97.0, next() as i32 as f32 / 131.0, next() as i32 as f32 / 173.0];
                let mut cell = [next() as i32 as f32 / 101.0, next() as i32 as f32 / 109.0, 0.0, if i % 3 == 0 { 1.0 } else { 0.0 }];
                if i % 37 == 0 {
                    cell[0] = f32::NAN;
                }
                if i % 41 == 0 {
                    cell[1] = f32::INFINITY;
                }
                if i % 43 == 0 {
                    cell[3] = f32::NEG_INFINITY;
                }
                vertices.push(metadata_test_vertex(pos, cell));
            }
            assert_static_vertex_summary_matches_reference(&vertices);
        }
    }

    /// Law-A's floor light (an added plane 360 m wide) is level, its lanterns' glow (51 m high) not: only those glow.
    #[test]
    fn the_floor_shadow_skips_only_meshes_off_its_picture() {
        // (light straight down, the picture 2.9 m about the origin: its half size's inverse)
        let (shadow, map) = ([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0 / 2.9, 0.5]);
        let off = |lo: [f32; 3], hi: [f32; 3]| super::off_shadow_picture([Vec3::from(lo), Vec3::from(hi)], Mat4::IDENTITY, shadow, map);
        assert!(!off([-10.0, 0.0, -10.0], [10.0, 0.0, 10.0]), "the floor under the fighters");
        assert!(!off([2.5, 0.0, 2.5], [4.0, 3.0, 4.0]), "across the picture's corner");
        assert!(off([4.0, 0.0, -1.0], [6.0, 5.0, 1.0]), "a wall past its edge");
        assert!(off([-1.0, 0.0, -9.0], [1.0, 0.0, -4.0]), "the floor behind");
        // (the picture moved with the fighters)
        assert!(!super::off_shadow_picture([Vec3::new(4.0, 0.0, -1.0), Vec3::new(6.0, 5.0, 1.0)], Mat4::IDENTITY, shadow, [5.0, 0.0, 1.0 / 2.9, 0.5]));
    }

    /// `ShadowPictureCull` agrees with the reference `off_shadow_picture` on 2000 random
    /// cases — the light basis precomputed once, the corners checked one at a time with an
    /// early exit, and no allocation per mesh. (Round 20, from Claude's code reply #5.)
    #[test]
    fn shadow_picture_cull_matches_the_reference() {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 40) as f32 / (1u64 << 24) as f32 // 0..1
        };
        let mut culled = 0;
        for _ in 0..2000 {
            let shadow = [next() * 2.0 - 1.0, next() * 2.0 - 1.0, next() * 10.0, 0.0];
            let shadow_map = [next() * 20.0 - 10.0, next() * 20.0 - 10.0, 0.01 + next() * 0.2, 0.0];
            let floor = Mat4::from_translation(Vec3::new(next() * 10.0, 0.0, next() * 10.0)) * Mat4::from_rotation_y(next() * std::f32::consts::TAU);
            let c = Vec3::new(next() * 100.0 - 50.0, next() * 20.0, next() * 100.0 - 50.0);
            let h = Vec3::new(next() * 10.0, next() * 10.0, next() * 10.0);
            let bounds = [c - h, c + h];
            let want = super::off_shadow_picture(bounds, floor, shadow, shadow_map);
            assert_eq!(want, super::ShadowPictureCull::new(floor, shadow, shadow_map).off(bounds));
            culled += usize::from(want);
        }
        assert!(culled > 0 && culled < 2000, "the random cases must hit both outcomes ({culled} culled)");
    }

    /// The picture matrix (round 33) tests the same picture as `off`: with the wrap
    /// inactive, `off_cell` may keep a batch `off` drops (the guard widens the
    /// picture a hair) but must never drop one `off` keeps.
    #[test]
    fn shadow_picture_matrix_never_culls_more_than_off() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (s >> 40) as f32 / (1u64 << 24) as f32
        };
        let win = crate::cell_cull::CellWindow { active: false, span: [0.0; 2], centre: [0.0; 2], reach: 0.0, grass_pad: 0.0 };
        let mut culled = 0;
        for _ in 0..2000 {
            let shadow = [next() * 2.0 - 1.0, next() * 2.0 - 1.0, next() * 10.0, 0.0];
            let shadow_map = [next() * 20.0 - 10.0, next() * 20.0 - 10.0, 0.01 + next() * 0.2, 0.0];
            let floor = Mat4::from_translation(Vec3::new(next() * 10.0, 0.0, next() * 10.0));
            let c = Vec3::new(next() * 100.0 - 50.0, next() * 20.0, next() * 100.0 - 50.0);
            let h = Vec3::new(next() * 10.0, next() * 10.0, next() * 10.0);
            let bounds = [c - h, c + h];
            let sc = super::ShadowPictureCull::new(floor, shadow, shadow_map);
            if sc.off_cell(bounds, None, &win, sc.picture_view_proj()) {
                assert!(sc.off(bounds), "off_cell culled a batch off keeps: {bounds:?}");
                culled += 1;
            }
        }
        assert!(culled > 0, "the random cases must cull some ({culled})");
    }

    /// A mesh the camera cannot see is off the screen: wholly behind it, past one edge, nearer than the
    /// near plane, or past the far one — but one straddling the camera's plane or an edge is kept.
    #[test]
    fn a_mesh_off_the_screen_is_culled() {
        let cam = Camera::new(Vec3::new(0.0, 1.0, 5.0), Vec3::new(0.0, 1.0, 0.0), 0.8);
        let view_proj = cam.projection(1.0) * cam.view();
        let off = |lo: [f32; 3], hi: [f32; 3]| super::off_screen([Vec3::from(lo), Vec3::from(hi)], Mat4::IDENTITY, view_proj);
        assert!(!off([-1.0, 0.0, -1.0], [1.0, 2.0, 1.0]), "the fight in front of the camera");
        assert!(!off([1.0, 0.0, -1.0], [3.0, 2.0, 1.0]), "straddling the right edge");
        assert!(off([10.0, 0.0, -1.0], [12.0, 2.0, 1.0]), "a wall far to the right");
        assert!(off([-12.0, 0.0, -1.0], [-10.0, 2.0, 1.0]), "a wall far to the left");
        assert!(off([0.0, 10.0, -1.0], [1.0, 12.0, 1.0]), "above the picture");
        assert!(off([0.0, 0.0, 6.0], [1.0, 2.0, 8.0]), "behind the camera");
        assert!(!off([0.0, 0.0, 4.0], [1.0, 2.0, 6.0]), "straddling the camera's plane");
        assert!(off([0.0, 0.0, 4.97], [1.0, 2.0, 4.99]), "nearer than the near plane");
        assert!(off([0.0, 0.0, -500.0], [1.0, 2.0, -450.0]), "past the far plane");
        // (the floor moved with the fighters: a mesh's bounds go through it)
        let floor = Mat4::from_translation(Vec3::new(11.0, 0.0, 0.0));
        assert!(super::off_screen([Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 2.0, 1.0)], floor, view_proj), "shifted past the right edge");
        assert!(!super::off_screen([Vec3::new(-11.0, 0.0, -1.0), Vec3::new(-9.0, 2.0, 1.0)], floor, view_proj), "shifted into the picture");
    }

    /// Regression (round 19): the scratch pool's buffers are rewritten in place via
    /// `queue.write_buffer` when a slot is reused, so they need COPY_DST as well as VERTEX.
    /// Without it the device raised "Usage flags BufferUsages(VERTEX) ... do not contain
    /// required usage flags BufferUsages(COPY_DST)" and panicked in wgpu's default
    /// uncaptured-error handler (Bowl / Force / Tag Brawl / arcade loading + START).
    #[test]
    fn the_scratch_buffers_allow_queue_writes() {
        assert!(super::SCRATCH_USAGE.contains(wgpu::BufferUsages::COPY_DST), "the scratch pool is rewritten via queue.write_buffer");
        assert!(super::SCRATCH_USAGE.contains(wgpu::BufferUsages::VERTEX), "the scratch pool holds vertex data");
    }

    /// The cull's cases in a fixed camera (round 11, from Claude's code reply, adapted: the z
    /// tests are kept, so far geometry is culled, and there is no Culler or shadow_reach here).
    /// The repo's own right-handed helpers, as `Camera::projection`/`view` use them: DirectX clip
    /// space (z in 0..w), eye 5 behind the origin, looking at it.
    fn cull_cam() -> Mat4 {
        glam::camera::rh::proj::directx::perspective(60f32.to_radians(), 1.0, 0.1, 100.0) * glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 0.0, -5.0), Vec3::ZERO, Vec3::Y)
    }
    fn cull_boxed(c: Vec3, h: f32) -> [Vec3; 2] {
        [c - Vec3::splat(h), c + Vec3::splat(h)]
    }
    fn cull_off(c: Vec3, h: f32) -> bool {
        super::off_screen(cull_boxed(c, h), Mat4::IDENTITY, cull_cam())
    }

    #[test]
    fn visible_boxes_are_kept() {
        assert!(!cull_off(Vec3::ZERO, 1.0));
        assert!(!cull_off(Vec3::new(-3.0, 0.0, 0.0), 1.0)); // straddles the left edge
        assert!(!cull_off(Vec3::new(3.0, 0.0, 0.0), 1.0));
        assert!(!cull_off(Vec3::new(0.0, 3.0, 0.0), 1.0));
        assert!(!cull_off(Vec3::new(0.0, -3.0, 0.0), 1.0));
    }

    #[test]
    fn boxes_past_one_edge_are_culled() {
        assert!(cull_off(Vec3::new(-50.0, 0.0, 0.0), 1.0));
        assert!(cull_off(Vec3::new(50.0, 0.0, 0.0), 1.0));
        assert!(cull_off(Vec3::new(0.0, 50.0, 0.0), 1.0));
        assert!(cull_off(Vec3::new(0.0, -50.0, 0.0), 1.0));
    }

    #[test]
    fn behind_camera_is_culled_straddling_is_kept() {
        assert!(cull_off(Vec3::new(0.0, 0.0, -20.0), 1.0));
        assert!(!cull_off(Vec3::new(0.0, 0.0, -5.0), 1.0)); // the camera plane cuts it
        assert!(!cull_off(Vec3::ZERO, 1000.0)); // swallows the camera
    }

    #[test]
    fn bad_numbers_are_kept() {
        assert!(!super::off_screen([Vec3::NAN; 2], Mat4::IDENTITY, cull_cam()));
        assert!(!super::off_screen([Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY)], Mat4::IDENTITY, cull_cam()));
        assert!(!super::off_screen(cull_boxed(Vec3::ZERO, 1.0), Mat4::IDENTITY, Mat4::from_cols_array(&[f32::NAN; 16])));
    }

    #[test]
    fn guard_widens_the_picture() {
        let b = cull_boxed(Vec3::new(-50.0, 0.0, 0.0), 1.0);
        assert!(super::off_screen_guarded(b, Mat4::IDENTITY, cull_cam(), 1.001));
        assert!(!super::off_screen_guarded(b, Mat4::IDENTITY, cull_cam(), 30.0));
    }

    #[test]
    fn the_visible_bit_matches_the_predicate() {
        // (round 13: the bit is computed once per frame instead of once per pass, so a flipped
        // polarity here would draw nothing or everything — the expectations are hand-computed
        // from the cull tests above, not from the expression itself)
        let cases: [([Vec3; 2], bool); 5] = [
            (cull_boxed(Vec3::ZERO, 1.0), false),                 // on screen
            (cull_boxed(Vec3::new(50.0, 0.0, 0.0), 1.0), false),  // wholly past the right edge
            (cull_boxed(Vec3::new(50.0, 0.0, 0.0), 1.0), true),   // a floor-cell mesh, off screen
            ([Vec3::NAN; 2], false),                              // bad numbers are kept
            (cull_boxed(Vec3::new(0.0, 0.0, -20.0), 1.0), false), // behind the camera
        ];
        let mut out = vec![false; 99]; // a longer buffer is truncated, not kept
        super::statics_visible(cases.iter().map(|(b, c)| (b, *c)), Mat4::IDENTITY, cull_cam(), &mut out);
        assert_eq!(out, vec![true, false, true, true, false]);
    }

    #[test]
    fn mesh_list_views_preserve_full_empty_and_ordered_sequences() {
        let meshes = [10, 20, 30, 40];
        let full = MeshList::slice(&meshes);
        let old_full: Vec<_> = meshes.iter().collect();
        assert_eq!(full.iter().collect::<Vec<_>>(), old_full);
        assert_eq!(full.len(), meshes.len());

        let empty = MeshList::<i32>::slice(&[]);
        assert!(empty.is_empty());
        assert_eq!(empty.iter().count(), 0);

        let refs: Vec<_> = meshes.iter().collect();
        assert_eq!(MeshList::refs(&refs).iter().copied().collect::<Vec<_>>(), meshes);

        let order = [2, 0, 3];
        let ordered = MeshList::ordered(&meshes, &order).expect("in-range order gives a view");
        let old_ordered: Vec<_> = order.iter().filter_map(|&i| meshes.get(i)).collect();
        assert_eq!(ordered.len(), order.len());
        assert_eq!(ordered.get(1), Some(&10));
        assert_eq!(ordered.iter().collect::<Vec<_>>(), old_ordered);
        assert_eq!(ordered.iter().copied().collect::<Vec<_>>(), [30, 10, 40]);
        let repeated_order = [2, 0, 2];
        let repeated = MeshList::ordered(&meshes, &repeated_order).expect("repeated in-range indices are valid");
        let old_repeated: Vec<_> = repeated_order.iter().filter_map(|&i| meshes.get(i)).collect();
        assert_eq!(repeated.iter().collect::<Vec<_>>(), old_repeated);
        assert!(MeshList::ordered(&meshes, &[4]).is_none(), "invalid indices must not enter the renderer");
    }

    #[test]
    fn the_all_cells_visible_cache_only_fires_for_the_same_list() {
        // (round 53: the fast fill is exactly the generic all-true result, but only for the
        // list the verdict was computed on — a mixed list or a different list recomputes)
        let empty: MeshList<'_, super::StaticMesh> = MeshList::slice(&[]);
        let cache = super::StaticsVisibleCache::of(empty);
        assert!(cache.all_cells, "empty is all-cells by vacuity");
        assert!(super::StaticsVisibleCache::fast_path(Some(cache), empty));
        assert!(!super::StaticsVisibleCache::fast_path(None, empty));
        let mixed = super::StaticsVisibleCache { all_cells: false, ..cache };
        assert!(!super::StaticsVisibleCache::fast_path(Some(mixed), empty));
        let other_len = super::StaticsVisibleCache { len: 3, ..cache };
        assert!(!super::StaticsVisibleCache::fast_path(Some(other_len), empty));
        // (round 54: the same list never recomputes its verdict, mixed or not; a
        // different list or no cache does)
        assert!(!super::StaticsVisibleCache::stale(Some(cache), empty));
        assert!(!super::StaticsVisibleCache::stale(Some(mixed), empty), "mixed verdict is cached, not re-walked per frame");
        assert!(super::StaticsVisibleCache::stale(Some(other_len), empty));
        assert!(super::StaticsVisibleCache::stale(None, empty));
    }

    #[test]
    fn strip_batch_cursor_matches_binary_search() {
        // (round 54: the monotonic cursor must return exactly what the old per-strip
        // binary_search_by_key returned, for every strip index)
        let cases: &[&[usize]] = &[&[], &[0], &[2], &[0, 3], &[2, 5, 11], &[0, 1, 4, 9, 15]];
        for starts in cases {
            assert!(starts.windows(2).all(|w| w[0] < w[1]), "batch starts must be strictly increasing");
            let mut cursor = 0usize;
            for strip_index in 0..24 {
                let expected = starts.binary_search_by_key(&strip_index, |start| *start).ok();
                let actual = super::next_strip_batch_index(starts, &mut cursor, strip_index, |start| *start);
                assert_eq!(actual, expected, "strip index {strip_index}, starts {starts:?}");
            }
            assert_eq!(cursor, starts.len());
        }
    }

    #[test]
    fn strip_batch_cursor_matches_when_batches_are_skipped_or_rejected() {
        // (round 54: an accepted batch jumps strip_index over its members; a rejected
        // candidate falls back per-strip — the cursor must match binary search either way)
        let starts = [1usize, 5, 10];
        let lengths = [2usize, 3, 2];
        for mask in 0u8..8 {
            let mut strip_index = 0usize;
            let mut cursor = 0usize;
            while strip_index < 16 {
                let expected = starts.binary_search_by_key(&strip_index, |start| *start).ok();
                let actual = super::next_strip_batch_index(&starts, &mut cursor, strip_index, |start| *start);
                assert_eq!(actual, expected, "mask={mask}, strip={strip_index}");
                if let Some(k) = expected {
                    if mask & (1 << k) != 0 {
                        strip_index += lengths[k];
                        continue;
                    }
                }
                strip_index += 1;
            }
            assert_eq!(cursor, starts.len());
        }
        let batches: [usize; 0] = [];
        let mut cursor = 0;
        for strip_index in 0..16 {
            assert_eq!(super::next_strip_batch_index(&batches, &mut cursor, strip_index, |start| *start), None);
        }
        assert_eq!(cursor, 0);
    }

    #[test]
    fn plain_bounds_visibility_proves_the_strip_cull_false() {
        // (round 54: for a non-cell mesh, a visible bit from the generic prep-visible
        // predicate means the later strip cell-cull — None span or UNBOUNDED — is false)
        let bounds_cases = [[Vec3::new(-0.5, -0.5, 0.2), Vec3::new(0.5, 0.5, 0.8)], [Vec3::new(4.0, -0.5, 0.2), Vec3::new(5.0, 0.5, 0.8)], [Vec3::splat(f32::NAN), Vec3::splat(f32::NAN)]];
        let transforms = [
            (Mat4::IDENTITY, Mat4::IDENTITY),
            (Mat4::from_translation(Vec3::new(0.25, 0.0, 0.0)), Mat4::IDENTITY),
            (Mat4::IDENTITY, Mat4::from_scale(Vec3::new(0.5, 0.75, 1.0))),
            (Mat4::IDENTITY, Mat4::from_scale(Vec3::splat(f32::NAN))),
        ];
        for active in [false, true] {
            for (place, view_proj) in transforms {
                let frame =
                    cell_cull::FrameCull { view_proj, place, window: cell_cull::CellWindow { active, span: [10.0, 10.0], centre: [0.0, 0.0], reach: 100.0, grass_pad: 0.0 }, grass_lattice: Some(2.0) };
                let prepared = frame.prepare();
                for bounds in bounds_cases {
                    let mut visible = Vec::new();
                    super::statics_visible(std::iter::once((&bounds, false)), place, view_proj, &mut visible);
                    let original_bounds_cull = super::off_screen(bounds, place, view_proj);
                    assert_eq!(visible, [!original_bounds_cull]);
                    let original_strip_cull = prepared.off(bounds, None);
                    assert_eq!(original_strip_cull, original_bounds_cull);
                    if visible[0] {
                        assert!(!original_strip_cull);
                        assert!(!prepared.off(bounds, Some(cell_cull::CellSpan::UNBOUNDED)));
                    }
                }
            }
        }
    }

    #[test]
    fn plain_strip_cull_skip_requires_both_proofs() {
        assert!(super::plain_strip_cell_cull_is_redundant(true, false));
        assert!(!super::plain_strip_cell_cull_is_redundant(false, false), "no proof prep-visible ran: retain culling");
        assert!(!super::plain_strip_cell_cull_is_redundant(true, true), "floor-cell meshes still need the cell cull");
        assert!(!super::plain_strip_cell_cull_is_redundant(false, true));
    }

    #[test]
    fn non_cell_metadata_has_no_finite_cell_span() {
        // (round 54: the metadata construction the plain-skip proof rests on)
        let ordinary = super::summarize_static_vertices(&[metadata_test_vertex([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0])]);
        assert!(!ordinary.cells);
        assert_eq!(ordinary.cell_span, None);
        let unmodelable = super::summarize_static_vertices(&[metadata_test_vertex([0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0, 0.0])]);
        assert!(!unmodelable.cells);
        assert_eq!(unmodelable.cell_span, Some(cell_cull::CellSpan::UNBOUNDED));
    }

    #[test]
    fn far_geometry_is_culled() {
        // (the z tests are kept — round 10 refuted the sky-dome risk — so geometry past the
        // far plane is culled, not kept as Claude's no-z version had it)
        assert!(cull_off(Vec3::new(0.0, 0.0, 500.0), 1.0));
    }

    #[test]
    fn geometry_before_the_near_plane_is_culled() {
        // (the camera sits at z = -5, the near plane at z = -4.9: a box wholly nearer than that
        // is past the near plane)
        assert!(cull_off(Vec3::new(0.0, 0.0, -4.95), 0.01));
    }

    #[test]
    fn the_z_guard_keeps_a_box_on_the_near_plane() {
        // (identity view_proj: w = 1, so clip z is the world's z and the near guard's margin is
        // 0.001 — round 12: the near test was unguarded before, so a mesh a float error from the
        // plane was culled. The far test stays strict: a box wholly just past the far plane is
        // culled even though it sits inside a 0.1% guard — a relative far guard would swallow the
        // far cull entirely, since the whole region past the far plane is at most near/(far-near)
        // past w.)
        let at = |lo: [f32; 3], hi: [f32; 3]| super::off_screen([Vec3::from(lo), Vec3::from(hi)], Mat4::IDENTITY, Mat4::IDENTITY);
        assert!(!at([-0.5, -0.5, 0.0], [0.5, 0.5, 0.5]), "near face exactly on z = 0");
        assert!(!at([-0.5, -0.5, -0.0005], [0.5, 0.5, -0.0001]), "wholly before the near plane but inside the margin: kept");
        assert!(at([-0.5, -0.5, -0.01], [0.5, 0.5, -0.005]), "wholly before the plane, past the margin");
        assert!(!at([-0.5, -0.5, 0.5], [0.5, 0.5, 1.0005]), "far face 0.05% past the plane, straddling: kept");
        assert!(at([-0.5, -0.5, 1.0001], [0.5, 0.5, 1.0005]), "wholly past the far plane, inside a 0.1% guard: culled (the far test is strict)");
        assert!(at([-0.5, -0.5, 1.002], [0.5, 0.5, 1.5]), "wholly past the far plane, past the margin");
    }

    #[test]
    fn a_floors_added_light_is_level() {
        let v = |pos: [f32; 3]| StaticVertex { pos, uv: [0.0; 2], color: [1.0; 4], cell: [0.0; 4], normal: [0.0; 4] };
        assert!(level(&[v([-151.7, -1.0, -211.4]), v([211.4, -1.0, 59.7]), v([0.0, -1.0, 0.0])]));
        assert!(!level(&[v([28.8, -0.26, -124.8]), v([142.7, 51.0, -14.3])]));
    }

    /// A mip level keeps a cut-out's colour at its edge (the transparent texels' black does not bleed in).
    #[test]
    fn mips_weigh_by_alpha() {
        let px = [200, 100, 50, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(halve(2, 2, &px), Some((1, 1, vec![197, 98, 49, 63])));
        assert_eq!(halve(2, 2, &px[..8]), None);
    }

    /// The game's shader parses and validates: wgpu only validates it at runtime on a GPU, and
    /// this VM has none, so `cargo test` is the check now — a typo in a binding or a type error
    /// fails here instead of on the device. It reads the same `include_str!` the renderer uses.
    #[test]
    fn the_shader_parses_and_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("shader.wgsl")).expect("shader.wgsl parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("shader.wgsl validates");
        // The spin channel (round 2): group 2 binding 1 must be a mat4x4<f32> uniform, beside the
        // bones storage buffer at binding 0 — a wrong binding number would otherwise only fail on a device.
        let spin = module.global_variables.iter().find_map(|(_, v)| v.binding.as_ref().filter(|b| b.group == 2 && b.binding == 1).map(|_| v.ty));
        let spin = spin.expect("group 2 binding 1 (spin) exists");
        assert!(
            matches!(
                &module.types[spin].inner,
                naga::TypeInner::Matrix { columns: naga::VectorSize::Quad, rows: naga::VectorSize::Quad, scalar: naga::Scalar { kind: naga::ScalarKind::Float, width: 4 } }
            ),
            "spin is a mat4x4<f32>"
        );
        assert!(module.entry_points.iter().any(|e| e.name == "vs_sky"), "vs_sky exists");
        // The bones channel (ledger 164): group 2 binding 0 must be a read-only storage
        // array of 161 mat4x4<f32> — the skinned meshes' bone count. A mismatch with the
        // Rust side would only fail on a device.
        let bones = module.global_variables.iter().find(|(_, v)| v.binding.as_ref().is_some_and(|b| b.group == 2 && b.binding == 0)).expect("group 2 binding 0 (bones) exists").1;
        assert!(
            matches!(bones.space, naga::AddressSpace::Storage { access } if access.contains(naga::StorageAccess::LOAD) && !access.contains(naga::StorageAccess::STORE)),
            "bones is read-only storage"
        );
        let naga::TypeInner::Array { base, size, stride: _ } = &module.types[bones.ty].inner else { panic!("bones is an array") };
        assert!(matches!(size, naga::ArraySize::Constant(c) if c.get() as usize == super::MAX_BONES), "bones has MAX_BONES entries");
        assert!(
            matches!(
                &module.types[*base].inner,
                naga::TypeInner::Matrix { columns: naga::VectorSize::Quad, rows: naga::VectorSize::Quad, scalar: naga::Scalar { kind: naga::ScalarKind::Float, width: 4 } }
            ),
            "bones are mat4x4<f32>"
        );
        assert!(!module.global_variables.iter().any(|(_, v)| v.binding.as_ref().is_some_and(|b| b.group == 2 && b.binding == 2)), "no binding 2 (ledger 141's hi half is gone)");
        // The full binding table (round 11): every global with a binding, so any shader edit
        // that adds, removes or moves a binding fails here until the table — and the Rust
        // layout — is updated with it.
        let mut table: Vec<(u32, u32, &str)> = module
            .global_variables
            .iter()
            .filter_map(|(_, v)| {
                let b = v.binding.as_ref()?;
                let kind = match &module.types[v.ty].inner {
                    naga::TypeInner::Struct { .. } => "uniform struct",
                    naga::TypeInner::Image { .. } => "texture",
                    naga::TypeInner::Sampler { .. } => "sampler",
                    naga::TypeInner::Array { .. } if matches!(v.space, naga::AddressSpace::Storage { .. }) => "storage array",
                    naga::TypeInner::Array { .. } => "uniform array",
                    naga::TypeInner::Matrix { .. } => "uniform matrix",
                    _ => "other",
                };
                Some((b.group, b.binding, kind))
            })
            .collect();
        table.sort();
        assert_eq!(
            table,
            vec![(0, 0, "uniform struct"), (0, 1, "uniform struct"), (1, 0, "texture"), (1, 1, "sampler"), (2, 0, "storage array"), (2, 1, "uniform matrix")],
            "the shader's binding table"
        );
        // The Rust side's group-2 bones layout (ledger 164): binding 0 only, the same
        // entry the renderer builds — read-only storage natively, uniform on wasm.
        let entries = bones_bind_group_layout_entries();
        assert_eq!(entries.len(), 1, "one bones entry");
        assert_eq!(entries[0].binding, 0, "bones is binding 0");
        assert_eq!(entries[0].visibility, wgpu::ShaderStages::VERTEX, "bones are vertex-visible");
        let want_ty = if cfg!(target_arch = "wasm32") { wgpu::BufferBindingType::Uniform } else { wgpu::BufferBindingType::Storage { read_only: true } };
        assert!(
            matches!(entries[0].ty, wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: Some(n) } if ty == want_ty && n.get() == (super::MAX_BONES * 64) as u64),
            "bones buffer type and size"
        );
        assert!(entries[0].count.is_none(), "bones have no count");
        // The Rust side's group-2 spin layout (round 11): the same entries the renderer builds,
        // so a layout edit without a shader edit — or the reverse — fails here.
        let entries = spin_bind_group_layout_entries();
        assert_eq!(entries.len(), 1, "one spin entry");
        assert_eq!(entries[0].binding, 1, "spin is binding 1");
        assert_eq!(entries[0].visibility, wgpu::ShaderStages::VERTEX, "spin is vertex-visible");
        assert!(matches!(entries[0].ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }), "spin is a uniform buffer");
        assert!(entries[0].count.is_none(), "spin has no count");
    }

    /// vs_sky turns the normal by the spin, as it turns the position: only the spun normal may
    /// reach env_uv. (Round 11: Claude's token-count version of this test was wrong for this
    /// body — `fog_of(normal, ...)` also reads the raw normal, legitimately, because only its
    /// w component is used and rotation leaves w alone — so this asserts the shape instead of
    /// counting the token.)
    #[test]
    fn vs_sky_uses_only_the_spun_normal() {
        let src = include_str!("shader.wgsl");
        let start = src.find("fn sky_vertex").expect("sky_vertex exists");
        let body_start = start + src[start..].find('{').expect("vs_sky has a body");
        let rest = &src[body_start..];
        let end = ["\nfn ", "\n@vertex", "\n@fragment"].iter().filter_map(|m| rest.find(m)).min().unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(body.contains("spin3 * normal.xyz"), "the normal is turned by the spin");
        assert!(!body.contains("env_uv(uv, normal,"), "no raw normal reaches env_uv");
        assert!(body.contains("fog_of(normal,"), "fog_of still reads the raw normal's w");
    }

    /// Ledger 94: lit_ttt_fast returns for Tekken Tag before any derivative work, and every
    /// fast entry point the pipelines name exists in the shader.
    #[test]
    fn ttt_frag_fast_shader_shape() {
        let src = include_str!("shader.wgsl");
        let start = src.find("fn lit_ttt_fast").expect("lit_ttt_fast exists");
        let body = &src[start..];
        let branch = body.find("g.key_color.w > 1.5").expect("Tag branch");
        let deriv = body.find("dpdx(i.world)").expect("derivatives still present for other modes");
        assert!(branch < deriv, "Tag return precedes derivative work");
        for entry in ["fs_lit_ttt_fast", "fs_lit_blend_ttt_fast", "fs_lit_blend_z_ttt_fast", "fs_lit_add_ttt_fast", "fs_lit_add_z_ttt_fast"] {
            assert!(src.contains(&format!("fn {entry}")), "{entry} exists");
        }
    }

    /// Ledger 142: Adreno startup suspects removed — fs_floor_shadow(_slim)
    /// take steepness from the vertex normal (no dpdx/dpdy), and vs_particle
    /// (_slim) are minimal (no static_vertex / identity matrix).
    #[test]
    fn adreno_startup_shader_shape() {
        let src = include_str!("shader.wgsl");
        for entry in ["fn fs_floor_shadow(", "fn fs_floor_shadow_slim(", "fn vs_particle(", "fn vs_particle_slim("] {
            let start = src.find(entry).unwrap_or_else(|| panic!("{entry} exists"));
            let rest = &src[start..];
            let end = ["\nfn ", "\n@vertex", "\n@fragment"].iter().filter_map(|m| rest[1..].find(m).map(|i| i + 1)).min().unwrap_or(rest.len());
            let body = &rest[..end];
            assert!(!body.contains("dpdx(") && !body.contains("dpdy("), "{entry} has no derivatives");
            assert!(!body.contains("static_vertex(pos"), "{entry} does not drag in static_vertex");
        }
    }

    /// Ledger 147: adreno_deriv_safe override gates every derivative /
    /// implicit-LOD use in lit/static paths (texel, cut, lit, lit_ttt_fast).
    #[test]
    fn adreno_deriv_safe_shader_shape() {
        let src = include_str!("shader.wgsl");
        assert!(src.contains("override adreno_deriv_safe: bool = false;"));
        assert!(src.contains("if (adreno_deriv_safe) { t = textureSampleLevel(tex, samp, uv, 0.0); }"));
        assert!(src.contains("if (coverage && !adreno_deriv_safe)"));
        // Both lit paths: derivative flat normal only in the else branch.
        assert_eq!(src.matches("if (adreno_deriv_safe) {\n        let nn = i.normal;").count(), 2);
        assert_eq!(src.matches("dpdx(i.world)").count(), 2);
        let module = naga::front::wgsl::parse_str(src).expect("shader.wgsl parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("shader.wgsl validates");
    }

    /// Ledger 158: explicit override constants, build-then-swap revert,
    /// and BLIT/glow post pipelines excluded from the toggle rebuild.
    #[test]
    fn deriv_safe_build_then_swap_and_blit_excluded() {
        // BLIT/glow post shader has no override to flip (ledger 157 LOD 0),
        // so set_toggles must not rebuild blit/glow-post pipelines.
        assert!(!BLIT_WGSL.contains("override"), "BLIT_WGSL declares no override");
        assert!(!BLIT_WGSL.contains("adreno_deriv_safe"));
        let src = include_str!("lib.rs");
        // Overrides always explicit, never defaulted.
        assert!(src.contains("[("), "constants array present");
        assert!(src.contains("f64::from(deriv_safe)"), "adreno_deriv_safe passed explicitly");
        assert!(src.contains("f64::from(coverage)"), "coverage passed explicitly");
        assert!(!src.contains(concat!("deriv_safe_pipes", ".load")), "no shared atomic flag read per pipeline");
        assert!(!src.contains(concat!("self.deriv_safe", ".store")), "flag not stored before build");
        // Build-then-swap: locals built before any assignment to self.
        let flip = src.split("if self.toggles.adreno_deriv_safe != toggles.adreno_deriv_safe {").nth(1).expect("flip block");
        let build = flip.find("let pipes =").expect("build locals");
        let swap = flip.find("self.pipes = pipes;").expect("swap");
        assert!(build < swap, "build before swap");
        assert!(!flip[..flip.find("log::info!").unwrap()].contains("blit_pipeline"), "blit not rebuilt on flip");
        assert!(!flip[..flip.find("log::info!").unwrap()].contains("glow_pipelines"), "glow post not rebuilt on flip");
        assert!(flip.contains("self.glow_pipes = glow_pipes;"), "glow 3D pipes rebuilt on flip");
    }

    /// Ledger 157: BLIT/glow post passes sample explicit LOD 0 only —
    /// no implicit-LOD textureSample( (derivatives) in BLIT_WGSL.
    #[test]
    fn blit_wgsl_explicit_lod_only() {
        assert!(!BLIT_WGSL.contains("textureSample("), "no implicit-LOD sample in post passes");
        assert_eq!(BLIT_WGSL.matches("textureSampleLevel(").count(), 5);
        let module = naga::front::wgsl::parse_str(BLIT_WGSL).expect("BLIT_WGSL parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("BLIT_WGSL validates");
    }

    /// Ledger 148: Globals split — 736 B Globals + 5,120 B StageArrays at
    /// group 0 binding 1 (vertex-only arrays), shader reads stage_arrays.
    #[test]
    fn globals_split_stage_arrays() {
        assert_eq!(std::mem::size_of::<Globals>(), 736);
        assert_eq!(std::mem::size_of::<StageArrays>(), 5120);
        assert_eq!(std::mem::offset_of!(StageArrays, floor_shades), 4624);
        let src = include_str!("shader.wgsl");
        assert!(src.contains("struct StageArrays {"));
        assert!(src.contains("@group(0) @binding(1) var<uniform> stage_arrays: StageArrays;"));
        assert!(src.contains("stage_arrays.grass[k]"));
        assert!(src.contains("stage_arrays.floor_shades[n / 4u][n % 4u]"));
        assert!(!src.contains("g.grass[") && !src.contains("g.floor_shades"));
        let module = naga::front::wgsl::parse_str(src).expect("shader.wgsl parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("shader.wgsl validates");
    }

    /// Ledger 159: Globals/StageArrays reflection — the stages that
    /// transitively reach each bound global (entry-point call graph over
    /// the naga IR) must match the bind-group layout visibility, so a
    /// fragment read of the vertex-only `stage_arrays` (binding 1) fails
    /// here instead of as a device validation error. Struct spans/member
    /// offsets reflected from WGSL must match the Rust mirrors.
    #[test]
    fn globals_reflection_vertex_only_and_layout() {
        fn collect(module: &naga::Module, fun: &naga::Function, visited: &mut std::collections::HashSet<usize>, globals: &mut std::collections::HashSet<usize>) {
            for (_, expr) in fun.expressions.iter() {
                if let naga::Expression::GlobalVariable(h) = expr {
                    globals.insert(h.index());
                }
            }
            fn walk(module: &naga::Module, block: &naga::Block, visited: &mut std::collections::HashSet<usize>, globals: &mut std::collections::HashSet<usize>) {
                for stmt in block.iter() {
                    match stmt {
                        naga::Statement::Block(b) => walk(module, b, visited, globals),
                        naga::Statement::If { accept, reject, .. } => {
                            walk(module, accept, visited, globals);
                            walk(module, reject, visited, globals);
                        }
                        naga::Statement::Switch { cases, .. } => {
                            for case in cases {
                                walk(module, &case.body, visited, globals);
                            }
                        }
                        naga::Statement::Loop { body, continuing, .. } => {
                            walk(module, body, visited, globals);
                            walk(module, continuing, visited, globals);
                        }
                        naga::Statement::Call { function, .. } if visited.insert(function.index()) => {
                            collect(module, &module.functions[*function], visited, globals);
                        }
                        _ => {}
                    }
                }
            }
            walk(module, &fun.body, visited, globals);
        }
        fn reflected_stages(src: &str) -> std::collections::BTreeMap<(u32, u32), wgpu::ShaderStages> {
            let module = naga::front::wgsl::parse_str(src).expect("WGSL parses");
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("WGSL validates");
            let mut stages: std::collections::BTreeMap<(u32, u32), wgpu::ShaderStages> = std::collections::BTreeMap::new();
            for ep in &module.entry_points {
                let stage = match ep.stage {
                    naga::ShaderStage::Vertex => wgpu::ShaderStages::VERTEX,
                    naga::ShaderStage::Fragment => wgpu::ShaderStages::FRAGMENT,
                    naga::ShaderStage::Compute => wgpu::ShaderStages::COMPUTE,
                    other => panic!("unexpected stage {other:?} in {}", ep.name),
                };
                let (mut visited, mut globals) = (std::collections::HashSet::new(), std::collections::HashSet::new());
                collect(&module, &ep.function, &mut visited, &mut globals);
                for (handle, var) in module.global_variables.iter() {
                    if globals.contains(&handle.index()) {
                        if let Some(b) = &var.binding {
                            *stages.entry((b.group, b.binding)).or_insert_with(wgpu::ShaderStages::empty) |= stage;
                        }
                    }
                }
            }
            stages
        }

        let src = include_str!("shader.wgsl");
        let stages = reflected_stages(src);
        // Every bound global, with exactly the stages reaching it:
        // g vertex+fragment; stage_arrays/bones/spin vertex only;
        // tex/samp fragment only. No compute in the main shader.
        assert_eq!(
            stages,
            std::collections::BTreeMap::from([
                ((0, 0), wgpu::ShaderStages::VERTEX_FRAGMENT),
                ((0, 1), wgpu::ShaderStages::VERTEX),
                ((1, 0), wgpu::ShaderStages::FRAGMENT),
                ((1, 1), wgpu::ShaderStages::FRAGMENT),
                ((2, 0), wgpu::ShaderStages::VERTEX),
                ((2, 1), wgpu::ShaderStages::VERTEX),
            ]),
            "reflected stage visibility per binding"
        );
        // The group-0 layout the renderer builds matches that reflection.
        let entries = globals_bind_group_layout_entries();
        assert_eq!(entries.iter().map(|e| e.binding).collect::<Vec<_>>(), vec![0, 1]);
        for entry in &entries {
            assert_eq!(entry.visibility, stages[&(0, entry.binding)], "globals binding {} visibility == reflected stages", entry.binding);
            assert!(entry.count.is_none());
        }
        assert!(matches!(entries[0].ty, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }));
        assert!(matches!(
            entries[1].ty,
            wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: Some(n) } if n.get() == std::mem::size_of::<StageArrays>() as u64
        ));
        // Sentinel shader: its StageArrays is compute-only (its own layout).
        assert_eq!(reflected_stages(GLOBALS_SENTINEL_WGSL)[&(0, 0)], wgpu::ShaderStages::COMPUTE);

        // Reflected struct layout == Rust mirrors (span + member offsets).
        let module = naga::front::wgsl::parse_str(src).expect("shader.wgsl parses");
        let struct_of = |group: u32, binding: u32| {
            let var = module.global_variables.iter().find(|(_, v)| v.binding.as_ref().is_some_and(|b| b.group == group && b.binding == binding)).map(|(_, v)| v).expect("bound global");
            match &module.types[var.ty].inner {
                naga::TypeInner::Struct { members, span } => (members.iter().map(|m| (m.name.clone().unwrap_or_default(), m.offset)).collect::<Vec<_>>(), *span),
                other => panic!("binding {group}/{binding} is not a struct: {other:?}"),
            }
        };
        let (members, span) = struct_of(0, 0);
        assert_eq!(span as usize, std::mem::size_of::<Globals>(), "Globals WGSL span == Rust size");
        assert_eq!(members.last().map(|(n, o)| (n.as_str(), *o as usize)), Some(("floor_grid", std::mem::offset_of!(Globals, floor_grid))));
        let (members, span) = struct_of(0, 1);
        assert_eq!(span as usize, std::mem::size_of::<StageArrays>(), "StageArrays WGSL span == Rust size");
        assert_eq!(members, vec![("grass".to_string(), 0), ("floor_shades".to_string(), std::mem::offset_of!(StageArrays, floor_shades) as u32)], "StageArrays member offsets");
    }

    /// Ledger 155: globals sentinel endpoints, offsets, WGSL shape.
    #[test]
    fn globals_sentinel_endpoints_and_shader() {
        assert!(!diag::PassToggles::default().globals_sentinel);
        assert!(diag::PassToggles::parse("globals_sentinel").expect("known").globals_sentinel);
        assert!(!diag::PassToggles::parse("globals_sentinel,no_globals_sentinel").expect("known").globals_sentinel);
        assert!(diag::PassToggles::parse("globals_sentinel_typo").is_err());
        let arrays = globals_sentinel_arrays();
        assert_eq!(arrays.grass[0][0], 101.0);
        assert_eq!(arrays.grass[GRASS - 1][0], 211.0);
        assert_eq!(arrays.floor_shades[0][0], 307.0);
        assert_eq!(arrays.floor_shades[30][3], 401.0);
        // Endpoint byte offsets: grass last x, floor first, floor last w.
        assert_eq!((GRASS - 1) * 16, 4608);
        assert_eq!(std::mem::offset_of!(StageArrays, floor_shades), 4624);
        assert_eq!(4624 + 30 * 16 + 12, 5116);
        assert_eq!(GLOBALS_SENTINEL_EXPECTED, [101, 211, 307, 401]);
        let module = naga::front::wgsl::parse_str(GLOBALS_SENTINEL_WGSL).expect("sentinel WGSL parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).expect("sentinel WGSL validates");
        // Production layout untouched: sentinel binds via its own layout.
        let src = include_str!("lib.rs");
        assert!(src.contains("fn globals_sentinel_step(&mut self, on: bool)"));
        assert!(src.contains("self.globals_sentinel_step(tog.globals_sentinel);"));
    }

    /// Ledger 149: glow blur/add pipelines are lazy (strict skip) — no
    /// eager fields, factory stored, created in `glow_target` on the
    /// first glow frame beside `glow_pipes`.
    #[test]
    fn glow_pipelines_lazy_strict_skip() {
        let src = include_str!("lib.rs");
        assert!(src.contains("glow_pipelines: Option<GlowPipelines>,"));
        assert!(src.contains("make_glow_pipelines: Box<dyn Fn() -> GlowPipelines>,"));
        assert!(src.contains("glow_pipelines: None,"));
        // No eager blur/add fields or constructor creations remain.
        assert!(!src.contains(concat!("glow_blur", ": [wgpu::RenderPipeline; 2]")));
        assert!(!src.contains(concat!("let glow_blur", " =")));
        assert!(!src.contains(concat!("let glow_add", " =")));
        // Created only from glow_target, through the stored factory.
        let call = concat!("(self.make_glow_pipelines)", "()");
        assert_eq!(src.matches(call).count(), 1);
        let ensure = src.find(concat!("fn ensure_glow_pipelines", "(&mut self)")).expect("ensure exists");
        let create = src.find(call).expect("factory call exists");
        assert!(ensure < create, "factory runs inside ensure_glow_pipelines");
        // Ledger 160: prewarm only on post-startup enable; deduped add.
        assert!(src.contains("if self.settings_applied && s.glow && !self.settings.glow"));
        assert!(src.contains("fn ensure_glow_pipelines(&mut self)"));
        assert!(src.contains("if gamma == frame_format { add0.clone() }"));
    }

    /// Ledger 97: vs_skinned_light_fast exists and never calls ttt_light.
    #[test]
    fn ttt_light_fast_shader_shape() {
        let src = include_str!("shader.wgsl");
        let start = src.find("fn vs_skinned_light_fast").expect("fast vertex exists");
        let rest = &src[start..];
        let end = rest.find("\n// The way to the eye").expect("body end");
        assert!(!rest[..end].contains("ttt_light(o"), "no per-vertex light colour");
        assert!(rest[..end].contains("ttt_env(o.normal)"), "env kept");
    }

    /// Ledger 118: slim entries exist; VsOutSlim carries only clip/uv/color/env.
    #[test]
    fn skinned_slim_shader_shape() {
        let src = include_str!("shader.wgsl");
        let start = src.find("struct VsOutSlim").expect("VsOutSlim exists");
        let body = &src[start..start + src[start..].find("};").expect("struct end")];
        for field in ["clip", "uv", "color", "env"] {
            assert!(body.contains(field), "{field} kept");
        }
        for dropped in ["world", "normal", "dropped", "fog", "shade"] {
            assert!(!body.contains(dropped), "{dropped} dropped");
        }
        for entry in [
            "vs_skinned_slim",
            "vs_skinned_slim_light_fast",
            "fs_lit_slim",
            "fs_lit_blend_slim",
            "fs_lit_blend_z_slim",
            "fs_lit_shade_slim",
            "fs_lit_shade_z_slim",
            "fs_lit_add_slim",
            "fs_lit_add_z_slim",
        ] {
            assert!(src.contains(&format!("fn {entry}")), "{entry} exists");
        }
    }

    /// Ledger 98: present_no_vsync forces AutoNoVsync; off is the old ternary.
    #[test]
    fn present_mode_for_honours_present_no_vsync() {
        assert_eq!(present_mode_for(true, false), wgpu::PresentMode::AutoVsync);
        assert_eq!(present_mode_for(false, false), wgpu::PresentMode::AutoNoVsync);
        assert_eq!(present_mode_for(true, true), wgpu::PresentMode::AutoNoVsync);
        assert_eq!(present_mode_for(false, true), wgpu::PresentMode::AutoNoVsync);
    }

    /// A roll turns the picture anticlockwise: what is to the right of the target goes up.
    #[test]
    fn roll_raises_the_right() {
        let cam = Camera { roll: 0.2, ..Camera::new(Vec3::new(0.0, 1.0, 5.0), Vec3::new(0.0, 1.0, 0.0), 0.8) };
        let p = cam.view().transform_point3(Vec3::new(1.0, 1.0, 0.0));
        assert!(p.x > 0.9 && p.y > 0.15 && (p.z + 5.0).abs() < 1e-5, "{p:?}");
    }

    // (Round 27, DeepSeek reply #3: the top-5 largest sky meshes log.)
    #[test]
    fn top_n_by_triangles_takes_the_largest_in_descending_order() {
        let v = super::top_n_by_triangles(vec![(10, 30), (500, 1500), (7, 21), (250, 750), (99, 297)], 3);
        assert_eq!(v, vec![(500, 1500), (250, 750), (99, 297)]);
    }

    #[test]
    fn top_n_by_triangles_fewer_than_n_returns_all() {
        let v = super::top_n_by_triangles(vec![(3, 9), (1, 3)], 5);
        assert_eq!(v, vec![(3, 9), (1, 3)]);
    }

    #[test]
    fn top_n_by_triangles_empty_input_is_empty() {
        assert!(super::top_n_by_triangles(vec![], 5).is_empty());
    }

    // (Round 31: the bone exact-bytes skip, DeepSeek's design strengthened —
    // bit equality, not float equality.)
    #[test]
    fn bones_unchanged_is_bit_equality() {
        let a = bytemuck::bytes_of(&Mat4::IDENTITY).to_vec();
        assert!(super::bones_unchanged(Some(&a), &a));
        // -0.0 against 0.0 differs in bits: not skippable.
        let mut neg = Mat4::IDENTITY;
        neg.x_axis.x = -0.0;
        let pos = Mat4::from_cols(glam::Vec4::new(0.0, 0.0, 0.0, 0.0), neg.y_axis, neg.z_axis, neg.w_axis);
        assert!(!super::bones_unchanged(Some(bytemuck::bytes_of(&pos)), bytemuck::bytes_of(&neg)));
        // A changed element is not skippable.
        let mut moved = Mat4::IDENTITY;
        moved.w_axis.x = 1.0;
        assert!(!super::bones_unchanged(Some(&a), bytemuck::bytes_of(&moved)));
    }

    #[test]
    fn bones_unchanged_never_skips_fresh_or_resized() {
        let a = vec![0u8; 64];
        assert!(!super::bones_unchanged(None, &a), "first write is never a skip");
        assert!(!super::bones_unchanged(Some(&a), &a[..32]), "n shrinking is not skippable");
        let bigger = vec![0u8; 128];
        assert!(!super::bones_unchanged(Some(&a), &bigger), "n growing is not skippable");
        assert!(super::bones_unchanged(Some(&[]), &[]), "empty against empty is unchanged");
    }

    #[test]
    fn bone_updates_stay_disjoint_from_the_fill_bone() {
        // Ledger 164's single buffer: update_bones writes at most MAX_BONES-1
        // matrices from offset 0; set_fill writes the last entry. Never overlap.
        assert_eq!(super::MAX_BONES, 161);
        let update_end = (super::MAX_BONES - 1) * std::mem::size_of::<Mat4>();
        let fill_at = (super::MAX_BONES - 1) * 64;
        assert_eq!(update_end, fill_at, "update range ends exactly where the fill bone begins");
        assert_eq!(fill_at + 64, super::MAX_BONES * 64, "the fill bone is the buffer's last entry");
    }

    #[test]
    fn retained_early_flags_match_and_retain_capacity() {
        let mut overflow = Vec::new();
        for len in [0usize, 1, 63, 64, 65, 128, 256] {
            let flags: Vec<bool> = (0..len).map(|i| i % 3 == 0).collect();
            let mut stack = [false; super::EARLY_STACK_CAP];
            assert_eq!(super::fill_early_flags(&mut stack, &mut overflow, flags.iter().copied()), flags.as_slice());
        }
        let cap = overflow.capacity();
        assert!(cap >= 256);
        let mut stack = [false; super::EARLY_STACK_CAP];
        assert_eq!(super::fill_early_flags(&mut stack, &mut overflow, [true, false].into_iter()), &[true, false]);
        assert_eq!(overflow.capacity(), cap);
    }
}
