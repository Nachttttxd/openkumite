//! On-device diagnostics: per-phase CPU timing and pass toggles for bisecting a slow frame.
//! (Round 12, from Claude's code reply #2.)

use std::fmt::Write as _;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Span {
    name: &'static str,
    total_us: u64,
    max_us: u64,
}

/// Sequential phase timer: `mark("x")` closes the previous phase and opens "x".
/// Time spent in `get_current_texture` is a good GPU/vsync-wait proxy: mark around it.
#[derive(Debug)]
pub struct FrameProfiler {
    spans: Vec<Span>,
    open: Option<(&'static str, u64)>,
    frame_start_us: Option<u64>,
    frame_total_us: u64,
    frame_max_us: u64,
    frames: u32,
    every: u32,
    /// Which CPU the render thread last ran on, per core (round 21: the Bowl per-session lottery
    /// looks like big.LITTLE core placement — a clean 2x — so one sample per frame says where it ran).
    cpu_hist: [u32; 16],
    /// Opt-in (ledger 110): time/count the existing per-frame
    /// `current_thread_cpu()` `/proc/thread-self/stat` read in
    /// `end_frame_at`. Off unless the renderer mirrors
    /// `PassToggles::cpu_poll_probe`; adds no polls of its own.
    poll_probe: bool,
    poll_counters: CpuPollCounters,
    #[cfg(not(target_arch = "wasm32"))]
    origin: std::time::Instant,
}

impl FrameProfiler {
    pub fn new(every: u32) -> Self {
        Self {
            spans: Vec::new(),
            open: None,
            frame_start_us: None,
            frame_total_us: 0,
            frame_max_us: 0,
            frames: 0,
            every: every.max(1),
            cpu_hist: [0; 16],
            poll_probe: false,
            poll_counters: CpuPollCounters::default(),
            #[cfg(not(target_arch = "wasm32"))]
            origin: std::time::Instant::now(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn now_us(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
    #[cfg(target_arch = "wasm32")]
    fn now_us(&self) -> u64 {
        0
    }

    pub fn mark(&mut self, name: &'static str) {
        let now = self.now_us();
        self.mark_at(name, now);
    }

    pub fn mark_at(&mut self, name: &'static str, now_us: u64) {
        if self.frame_start_us.is_none() {
            self.frame_start_us = Some(now_us);
        }
        self.close(now_us);
        self.open = Some((name, now_us));
    }

    fn close(&mut self, now_us: u64) {
        let Some((name, start)) = self.open.take() else { return };
        let d = now_us.saturating_sub(start);
        match self.spans.iter_mut().find(|s| s.name == name) {
            Some(s) => {
                s.total_us += d;
                s.max_us = s.max_us.max(d);
            }
            None => self.spans.push(Span { name, total_us: d, max_us: d }),
        }
    }

    /// Call once per frame after present. Returns a report every `every` frames.
    pub fn end_frame(&mut self) -> Option<String> {
        let now = self.now_us();
        self.end_frame_at(now)
    }

    pub fn end_frame_at(&mut self, now_us: u64) -> Option<String> {
        self.close(now_us);
        if let Some(start) = self.frame_start_us.take() {
            let d = now_us.saturating_sub(start);
            self.frame_total_us += d;
            self.frame_max_us = self.frame_max_us.max(d);
        }
        self.frames += 1;
        // (round 21: one core sample per frame — where the render thread ran)
        // Ledger 110 opt-in probe: time/count that same existing /proc read;
        // no extra polls, and no clock reads at all when off (or on wasm,
        // where the read is always a miss and now_us is stubbed to 0).
        #[cfg(not(target_arch = "wasm32"))]
        let poll_start = self.poll_probe.then(|| self.now_us());
        let cpu = current_thread_cpu();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t0) = poll_start {
            let dt = self.now_us().saturating_sub(t0);
            self.poll_counters.record(cpu.is_some(), dt);
        }
        if let Some(c) = cpu {
            if let Some(slot) = self.cpu_hist.get_mut(c as usize) {
                *slot += 1;
            }
        }
        if self.frames < self.every {
            return None;
        }
        let n = f64::from(self.frames);
        let ms = |us: u64| us as f64 / 1000.0;
        let mut out = String::new();
        for s in &self.spans {
            let _ = writeln!(out, "{}: avg {:.2} ms max {:.2} ms", s.name, ms(s.total_us) / n, ms(s.max_us));
        }
        let avg = ms(self.frame_total_us) / n;
        let fps = if avg > 0.0 { 1000.0 / avg } else { 0.0 };
        let _ = writeln!(out, "frame: avg {avg:.2} ms max {:.2} ms ({fps:.1} fps)", ms(self.frame_max_us));
        let _ = writeln!(out, "render thread cores: {:?}", self.cpu_hist.iter().enumerate().filter(|(_, n)| **n > 0).collect::<Vec<_>>());
        if self.poll_probe {
            let _ = writeln!(out, "{}", self.poll_counters.summary(self.frames));
        }
        self.poll_counters.reset();
        self.cpu_hist = [0; 16];
        self.spans.clear();
        self.frame_total_us = 0;
        self.frame_max_us = 0;
        self.frames = 0;
        Some(out)
    }

    /// Opt-in (ledger 110) device-poll probe. Default off; enabling it
    /// only adds two clock reads around the existing
    /// `current_thread_cpu` call — no additional device polls.
    /// Changing the setting discards any partial window.
    pub fn set_poll_probe(&mut self, on: bool) {
        if self.poll_probe != on {
            self.poll_probe = on;
            self.poll_counters.reset();
        }
    }

    pub fn poll_probe(&self) -> bool {
        self.poll_probe
    }
}

/// Ledger 121: exact rigid-weight classification (bit pattern, so -0/NaN/Inf
/// are non-rigid) for a future zero-weight skinning decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkinWeightProbe {
    pub vertices: u64,
    pub rigid_exact: u64,
    pub blended: u64,
    pub bytes: u64,
}
impl SkinWeightProbe {
    pub fn record(&mut self, vertices: &[crate::SkinVertex]) {
        let stride = std::mem::size_of::<crate::SkinVertex>() as u64;
        self.vertices = self.vertices.saturating_add(vertices.len() as u64);
        self.bytes = self.bytes.saturating_add((vertices.len() as u64).saturating_mul(stride));
        for v in vertices {
            let rigid =
                v.weights[0].to_bits() == 1.0f32.to_bits() && v.weights[1].to_bits() == 0.0f32.to_bits() && v.weights[2].to_bits() == 0.0f32.to_bits() && v.weights[3].to_bits() == 0.0f32.to_bits();
            if rigid {
                self.rigid_exact = self.rigid_exact.saturating_add(1);
            } else {
                self.blended = self.blended.saturating_add(1);
            }
        }
    }
    pub fn summary(self) -> String {
        let pct = if self.vertices == 0 { 0.0 } else { self.rigid_exact as f64 * 100.0 / self.vertices as f64 };
        format!("skin-weight-probe: vertices={} rigid_exact={} blended={} rigid_percent={:.2} bytes={}", self.vertices, self.rigid_exact, self.blended, pct, self.bytes)
    }
}

/// Ledger 124: StaticVertex distribution for packed/f16 decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaticVertexProbe {
    pub vertices: u64,
    pub bytes: u64,
    pub cell_all_zero: u64,
    pub cell_w_zero: u64,
    pub normal_w_zero: u64,
    pub normal_xyz_zero: u64,
    pub color_one: u64,
    pub color_alpha_one: u64,
    pub uv_in_unit: u64,
    pub pos_le_16: u64,
    pub pos_le_256: u64,
    pub pos_gt_f16_max: u64,
    pub negative_zero: u64,
    pub nan: u64,
    pub max_abs_pos_bits: u32,
}
impl StaticVertexProbe {
    pub fn record(&mut self, vertices: &[crate::StaticVertex]) {
        let stride = std::mem::size_of::<crate::StaticVertex>() as u64;
        self.vertices = self.vertices.saturating_add(vertices.len() as u64);
        self.bytes = self.bytes.saturating_add((vertices.len() as u64).saturating_mul(stride));
        for v in vertices {
            for f in v.pos.iter().chain(&v.uv).chain(&v.color).chain(&v.cell).chain(&v.normal) {
                if f.to_bits() == (-0.0f32).to_bits() {
                    self.negative_zero = self.negative_zero.saturating_add(1);
                }
                if f.is_nan() {
                    self.nan = self.nan.saturating_add(1);
                }
            }
            if v.cell.iter().all(|f| f.to_bits() == 0) {
                self.cell_all_zero = self.cell_all_zero.saturating_add(1);
            }
            if v.cell[3] == 0.0 {
                self.cell_w_zero = self.cell_w_zero.saturating_add(1);
            }
            if v.normal[3] == 0.0 {
                self.normal_w_zero = self.normal_w_zero.saturating_add(1);
            }
            if v.normal[..3].iter().all(|f| *f == 0.0) {
                self.normal_xyz_zero = self.normal_xyz_zero.saturating_add(1);
            }
            if v.color.iter().all(|f| f.to_bits() == 1.0f32.to_bits()) {
                self.color_one = self.color_one.saturating_add(1);
            }
            if v.color[3].to_bits() == 1.0f32.to_bits() {
                self.color_alpha_one = self.color_alpha_one.saturating_add(1);
            }
            if v.uv.iter().all(|f| (0.0..=1.0).contains(f)) {
                self.uv_in_unit = self.uv_in_unit.saturating_add(1);
            }
            let m = v.pos.iter().map(|f| f.abs()).fold(0.0f32, f32::max);
            self.max_abs_pos_bits = f32::from_bits(self.max_abs_pos_bits).max(m).to_bits();
            if m <= 16.0 {
                self.pos_le_16 = self.pos_le_16.saturating_add(1);
            }
            if m <= 256.0 {
                self.pos_le_256 = self.pos_le_256.saturating_add(1);
            }
            if m > 65_504.0 {
                self.pos_gt_f16_max = self.pos_gt_f16_max.saturating_add(1);
            }
        }
    }
    pub fn summary(self) -> String {
        format!("static-vertex-probe: vertices={} bytes={} cell_all_zero={} cell_w_zero={} normal_w_zero={} normal_xyz_zero={} color_one={} color_alpha_one={} uv_in_unit={} pos_le_16={} pos_le_256={} pos_gt_f16_max={} max_abs_pos={:?} negative_zero={} nan={}",
            self.vertices, self.bytes, self.cell_all_zero, self.cell_w_zero, self.normal_w_zero,
            self.normal_xyz_zero, self.color_one, self.color_alpha_one, self.uv_in_unit,
            self.pos_le_16, self.pos_le_256, self.pos_gt_f16_max,
            f32::from_bits(self.max_abs_pos_bits), self.negative_zero, self.nan)
    }
}

/// Ledger 130 (Croli Opus): exact packing evidence per candidate field.
fn f16_exact(v: f32) -> bool {
    // Exact f16 representability: zero, or normal/subnormal with 10-bit mantissa.
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = bits & 0x7f_ffff;
    if v == 0.0 {
        return true;
    }
    if (-14..=15).contains(&exp) {
        return mant & 0x1fff == 0;
    }
    if (-24..-14).contains(&exp) {
        // subnormal f16: value = mantissa10 * 2^-24, mantissa10 integer
        let scaled = v.abs() * 16_777_216.0;
        return scaled.fract() == 0.0 && scaled < 1024.0;
    }
    false
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FieldPack {
    pub finite: u64,
    pub nan: u64,
    pub inf: u64,
    pub min: f32,
    pub max: f32,
    pub unorm8_exact: u64,
    pub snorm8_exact: u64,
    pub f16_exact: u64,
}
impl FieldPack {
    fn record(&mut self, v: f32) {
        if v.is_nan() {
            self.nan += 1;
            return;
        }
        if v.is_infinite() {
            self.inf += 1;
            return;
        }
        if self.finite == 0 {
            self.min = v;
            self.max = v;
        } else {
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
        self.finite += 1;
        if (0.0..=1.0).contains(&v) && ((v * 255.0).round() / 255.0).to_bits() == v.to_bits() {
            self.unorm8_exact += 1;
        }
        if (-1.0..=1.0).contains(&v) && ((v * 127.0).round() / 127.0).to_bits() == v.to_bits() {
            self.snorm8_exact += 1;
        }
        if f16_exact(v) {
            self.f16_exact += 1;
        }
    }
    fn fmt(&self, name: &str) -> String {
        format!("{name}[n={} min={:?} max={:?} nan={} inf={} u8={} s8={} f16={}]", self.finite, self.min, self.max, self.nan, self.inf, self.unorm8_exact, self.snorm8_exact, self.f16_exact)
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct VertexPackProbe {
    pub color: FieldPack,
    pub cell: FieldPack,
    pub static_normal: FieldPack,
    pub weights: FieldPack,
    pub look: FieldPack,
    pub skin_normal: FieldPack,
}
impl VertexPackProbe {
    pub fn record_static(&mut self, vertices: &[crate::StaticVertex]) {
        for v in vertices {
            for f in v.color {
                self.color.record(f);
            }
            for f in v.cell {
                self.cell.record(f);
            }
            for f in v.normal {
                self.static_normal.record(f);
            }
        }
    }
    pub fn record_skinned(&mut self, vertices: &[crate::SkinVertex]) {
        for v in vertices {
            for f in v.weights {
                self.weights.record(f);
            }
            for f in v.look {
                self.look.record(f);
            }
            for f in v.normal {
                self.skin_normal.record(f);
            }
        }
    }
    pub fn summary(self) -> String {
        format!(
            "vertex-pack-probe: {} {} {} {} {} {}",
            self.color.fmt("color"),
            self.cell.fmt("cell"),
            self.static_normal.fmt("static_normal"),
            self.weights.fmt("weights"),
            self.look.fmt("look"),
            self.skin_normal.fmt("skin_normal")
        )
    }
}

/// Ledger 131 (Croli Opus): Uint16 index feasibility per upload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexWidthProbe {
    pub vertices: u64,
    pub indices: u64,
    pub max_index: u32,
}
impl IndexWidthProbe {
    pub fn record(&mut self, vertices: usize, indices: &[u32]) {
        self.vertices = vertices as u64;
        self.indices = indices.len() as u64;
        self.max_index = indices.iter().copied().max().unwrap_or(0);
    }
    pub fn u16_ok(self) -> bool {
        self.vertices <= 65_536 && self.max_index < 65_536
    }
    pub fn summary(self, kind: &str) -> String {
        let saved = if self.u16_ok() { self.indices * 2 } else { 0 };
        format!("index-width-probe: kind={kind} vertices={} indices={} max_index={} u16={} saved_bytes={saved}", self.vertices, self.indices, self.max_index, if self.u16_ok() { "yes" } else { "no" })
    }
}

/// Ledger 139 (evidence-first): one combined, opt-in, load-time capture
/// gating four Dec 12 premise-killed topics. CPU-only, read-only, no GPU
/// resources, zero cost when `evidence_probe` is off (callers check the
/// toggle first). It records proxies honestly named as such: world-space
/// triangle area is NOT screen coverage, and UV-area x texture size is an
/// upper-bound sampled-texel estimate, not measured cache traffic. The
/// device log from one `probe_preset` run is the evidence; gate thresholds
/// live in hidden_files/evidence-first-2026-12-13-plan.md (>=12.14% of
/// main for fragment/triangle/offline, >=16.18% texture-bound).
#[derive(Clone, Debug, Default)]
pub struct EvidenceProbe {
    pub meshes: u64,
    pub static_meshes: u64,
    pub sorted_meshes: u64,
    pub vertices: u64,
    pub triangles: u64,
    pub degenerate: u64,
    pub duplicate: u64,
    pub nonfinite: u64,
    /// World-area buckets m^2: [0, <1e-4, <1e-3, <1e-2, <0.1, <1, >=1]
    pub area_buckets: [u64; 7],
    pub world_area: f64,
    /// Sum |uv cross|/2 * tex_w*tex_h: sampled-texel upper bound.
    pub uv_texels: f64,
    pub textures: u64,
    pub texels: u64,
    pub texture_bytes: u64,
    pub mip_textures: u64,
    pub mip_levels: u64,
    pub alpha_zero: u64,
    pub alpha_partial: u64,
    pub alpha_full: u64,
    pub max_texture: [u32; 2],
}
impl EvidenceProbe {
    pub fn record_mesh(&mut self, sorted: bool, vertices: &[crate::StaticVertex], indices: &[u32], tex: [u32; 2]) {
        self.meshes += 1;
        if sorted {
            self.sorted_meshes += 1;
        } else {
            self.static_meshes += 1;
        }
        self.vertices = self.vertices.saturating_add(vertices.len() as u64);
        let mut seen = std::collections::HashSet::new();
        for tri in indices.as_chunks::<3>().0 {
            self.triangles += 1;
            let [a, b, c] = *tri;
            let (Some(va), Some(vb), Some(vc)) = (vertices.get(a as usize), vertices.get(b as usize), vertices.get(c as usize)) else {
                self.nonfinite += 1;
                self.degenerate += 1;
                self.area_buckets[0] += 1;
                continue;
            };
            // exact-duplicate: same three (pos,uv) bit patterns, any order
            let mut key = [(va.pos.map(f32::to_bits), va.uv.map(f32::to_bits)), (vb.pos.map(f32::to_bits), vb.uv.map(f32::to_bits)), (vc.pos.map(f32::to_bits), vc.uv.map(f32::to_bits))];
            key.sort();
            if !seen.insert(key) {
                self.duplicate += 1;
            }
            let ab = [vb.pos[0] - va.pos[0], vb.pos[1] - va.pos[1], vb.pos[2] - va.pos[2]];
            let ac = [vc.pos[0] - va.pos[0], vc.pos[1] - va.pos[1], vc.pos[2] - va.pos[2]];
            let cross = [ab[1] * ac[2] - ab[2] * ac[1], ab[2] * ac[0] - ab[0] * ac[2], ab[0] * ac[1] - ab[1] * ac[0]];
            let area = 0.5 * (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt();
            if !area.is_finite() {
                self.nonfinite += 1;
                self.degenerate += 1;
                self.area_buckets[0] += 1;
                continue;
            }
            let area = f64::from(area);
            self.world_area += area;
            if a == b || b == c || a == c || area == 0.0 {
                self.degenerate += 1;
            }
            let bucket = if area == 0.0 {
                0
            } else if area < 1e-4 {
                1
            } else if area < 1e-3 {
                2
            } else if area < 1e-2 {
                3
            } else if area < 0.1 {
                4
            } else if area < 1.0 {
                5
            } else {
                6
            };
            self.area_buckets[bucket] += 1;
            let uv_cross = (vb.uv[0] - va.uv[0]) * (vc.uv[1] - va.uv[1]) - (vb.uv[1] - va.uv[1]) * (vc.uv[0] - va.uv[0]);
            if uv_cross.is_finite() {
                self.uv_texels += 0.5 * f64::from(uv_cross.abs()) * f64::from(tex[0]) * f64::from(tex[1]);
            }
        }
    }
    pub fn record_texture(&mut self, width: u32, height: u32, rgba: &[u8], mip_levels: u32) {
        self.textures += 1;
        let texels = u64::from(width) * u64::from(height);
        self.texels = self.texels.saturating_add(texels);
        self.texture_bytes = self.texture_bytes.saturating_add(texels.saturating_mul(4));
        if mip_levels > 1 {
            self.mip_textures += 1;
        }
        self.mip_levels = self.mip_levels.saturating_add(u64::from(mip_levels));
        self.max_texture = [self.max_texture[0].max(width), self.max_texture[1].max(height)];
        for px in rgba.as_chunks::<4>().0 {
            match px[3] {
                0 => self.alpha_zero += 1,
                255 => self.alpha_full += 1,
                _ => self.alpha_partial += 1,
            }
        }
    }
    pub fn summary(&self) -> String {
        let pct = |n: u64| if self.triangles == 0 { 0.0 } else { n as f64 * 100.0 / self.triangles as f64 };
        format!(
            "evidence-probe: meshes={} static={} sorted={} vertices={} triangles={} degenerate={} ({:.2}%) duplicate_exact={} ({:.2}%) nonfinite={}\n\
             evidence-area: world_m2={:.2} buckets[0,<1e-4,<1e-3,<1e-2,<0.1,<1,>=1]={:?} tiny_lt_1e-3={} ({:.2}%) uv_texels_ub={:.0}\n\
             evidence-texture: textures={} texels={} rgba8_bytes={} mip_textures={} mip_levels={} max={}x{} alpha[0,partial,255]=[{},{},{}] format=Rgba8UnormSrgb",
            self.meshes,
            self.static_meshes,
            self.sorted_meshes,
            self.vertices,
            self.triangles,
            self.degenerate,
            pct(self.degenerate),
            self.duplicate,
            pct(self.duplicate),
            self.nonfinite,
            self.world_area,
            self.area_buckets,
            self.area_buckets[0] + self.area_buckets[1] + self.area_buckets[2],
            pct(self.area_buckets[0] + self.area_buckets[1] + self.area_buckets[2]),
            self.uv_texels,
            self.textures,
            self.texels,
            self.texture_bytes,
            self.mip_textures,
            self.mip_levels,
            self.max_texture[0],
            self.max_texture[1],
            self.alpha_zero,
            self.alpha_partial,
            self.alpha_full
        )
    }
}

/// Ledger 143 (Arena ScreenEvidence): screen-space correction to ledger
/// 139. World area cannot decide coverage/triangle gates; this records
/// projected bounds area (px, clamped to scene) of visible statics by
/// blend. Bounds px is an UPPER bound on covered px (overdraw_ub), and
/// tris in tiny-bounds meshes bound triangle-culling premise. Opt-in via
/// evidence_probe, sampled frame only, zero cost off.
#[derive(Clone, Debug, Default)]
pub struct ScreenEvidence {
    pub visible_meshes: u64,
    pub visible_tris: u64,
    pub bounds_px: f64,
    pub px_by_blend: [f64; 6],
    pub tris_by_blend: [u64; 6],
    /// meshes/tris whose projected bounds < [1,4,16,64] px
    pub tiny_meshes: [u64; 4],
    pub tiny_tris: [u64; 4],
    pub behind: u64,
    pub scene_px: f64,
}
impl ScreenEvidence {
    pub fn record(&mut self, blend: u8, tris: u64, bounds_px: Option<f64>) {
        self.visible_meshes += 1;
        self.visible_tris += tris;
        let b = usize::from(blend.min(5));
        self.tris_by_blend[b] += tris;
        match bounds_px {
            None => self.behind += 1,
            Some(px) => {
                let px = px.max(0.0);
                self.bounds_px += px;
                self.px_by_blend[b] += px;
                for (i, lim) in [1.0, 4.0, 16.0, 64.0].iter().enumerate() {
                    if px < *lim {
                        self.tiny_meshes[i] += 1;
                        self.tiny_tris[i] += tris;
                    }
                }
            }
        }
    }
    pub fn summary(&self) -> String {
        let over = if self.scene_px > 0.0 { self.bounds_px / self.scene_px } else { 0.0 };
        format!("evidence-screen: visible_meshes={} visible_tris={} bounds_px={:.0} scene_px={:.0} overdraw_ub={:.3} behind={} px_by_blend={:?} tris_by_blend={:?} tiny_meshes[<1,<4,<16,<64]={:?} tiny_tris={:?}",
            self.visible_meshes, self.visible_tris, self.bounds_px, self.scene_px, over, self.behind,
            self.px_by_blend.map(|v| v as u64), self.tris_by_blend, self.tiny_meshes, self.tiny_tris)
    }
}

/// Passes to skip, to bisect a slow frame on device. `true` = skip it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassToggles {
    pub statics: bool,
    pub strips: bool,
    pub glow: bool,
    pub floor_shadow: bool,
    pub fighters: bool,
    pub shadow_picture: bool,
    /// Draw every static even when the camera cannot see it: the culling A/B — what the
    /// `visible` bit bought vs what the passes cost (round 13, from Claude's code reply #3).
    /// Default off; `no_cull` in the skip list turns it on.
    pub no_cull: bool,
    /// Behaviour toggles (round 28, Claude reply #11): write each sky index range with its own
    /// `write_buffer`, as before the consolidation — the A/B that proves the per-call cost.
    pub sky_per_mesh: bool,
    /// Log how long a bare `write_buffer` takes before the sort and after present (needs profiling on).
    pub write_probe: bool,
    /// Bisect toggles (round 28, the stage-0 A/B 22-pixel diff): keep every main-pass and
    /// glow-depth batch (the CPU cell cull off, batching itself still on — `no_cull` also
    /// forces every static visible, which changes the per-mesh render too), and draw every
    /// static strip (the strip cell cull off).
    pub no_cell_cull: bool,
    pub no_strip_cell_cull: bool,
    /// Behaviour toggles (round 29, Claude reply #12): send spin matrices and Track vertex
    /// lists one `write_buffer` each, as before the animate-write consolidation (also turns
    /// off the unchanged-matrix skip and the hidden-Track skip), and rebuild a texture's
    /// mips after every channel update, as before the per-texture mip batching. Together
    /// they restore the pre-round-29 animate behaviour for the A/B.
    pub anim_per_mesh: bool,
    pub mips_each: bool,
    /// Bisect toggle (round 30, Claude reply #13): the floor-shadow pass keeps every
    /// static and every batch — no shadow-picture cull, no `visible` bit. The batched
    /// keep test and the per-mesh one differ for floor-cell meshes (a cell batch is
    /// kept outright, a cell mesh is dropped off-picture), so the A/B isolation chain
    /// runs a pair with this on both sides to convict or clear that predicate.
    pub no_shadow_cull: bool,
    /// Bisect toggle (round 33, DeepSeek floor-shadow culling job): the floor-shadow
    /// pass keeps every floor-cell batch outright, as before round 33 — the
    /// reach-aware cell cull off, for the A/B pair that proves it picture-identical.
    pub no_shadow_cell_cull: bool,
    /// Bisect toggle (round 33, Manus merge-strips job): draw every static strip
    /// individually, as before round 33 — the compatible-run batching off, for
    /// the A/B pair that proves it picture-identical.
    pub no_strip_batches: bool,
    /// Bisect toggle (round 32, DeepSeek ordered-planner job): build the ordered plan
    /// (`plan_runs`, contiguous runs) and draw batches and loose meshes interleaved in
    /// the original static index order across main, floor-shadow and glow-depth. Off
    /// (default): the tiled plan and the batch-then-mesh loops, bit-identical to
    /// round 31. On: the A/B harness proves the draw-order hypothesis on stages
    /// 0/11/2 (round-30 isolation convicted draw order there). `ordered` in the
    /// skip list turns it on; it is read at stage load, when the batches build.
    pub ordered: bool,
    /// Bone-write route (round 39, submit-regression bisect): DEFAULT ON —
    /// each changed model's bones go out as its own direct `write_buffer`
    /// (the exact-unchanged skip still applies), as before the round-31
    /// bone queue. The build-37 device log showed submit 25-32 ms with low
    /// call counts after rounds 31-37; the queue's staging write + GPU
    /// copies are a suspect, so direct is the default again and
    /// `no_bone_per_mesh` in the skip list re-enables the round-31 queue
    /// for the A/B pair. `bone_per_mesh` in the list is explicit default.
    pub bone_per_mesh: bool,
    /// Split bone policy (round 52): background people (`place_people`)
    /// queue by default (one staging upload); `background_bone_per_mesh`
    /// in the skip list reverts them to direct writes for the A/B.
    /// Principals keep `bone_per_mesh` (direct default).
    pub background_bone_per_mesh: bool,
    /// Opt-in (ledger 89): clip the floor-shadow pass to the shadow picture's
    /// on-screen footprint (`shadow_scissor_rect`). Blend identity verified;
    /// opt-in for the device A/B before any default flip.
    pub shadow_footprint: bool,
    /// Opt-in static-strip vertex path: skips floor-cell shift/distance work
    /// for non-cell vertices. Legacy path remains the default for A/B.
    pub fast_static_cell_ops: bool,
    /// Opt-in (ledger 90): in Tekken Tag's gamma path, sample ordinary
    /// textures through plain Rgba8Unorm views so texel() skips the
    /// linear_to_srgb pow() round trip. Default off for device A/B;
    /// smooth/filtered sampling then filters encoded bytes.
    pub gamma_plain_textures: bool,
    /// Opt-in (ledger 93): in `draw_skinned`, set the seven skinned
    /// pipelines through `DrawState::pipeline_same_layout`. All seven are
    /// created with the same `skinned_layout` object, so cached bind groups
    /// remain valid across pipeline switches. CPU/submit only; default off.
    pub skinned_pipeline_same_layout: bool,
    /// Opt-in (ledger 94): Tekken Tag fragment fast path. In Tekken Tag mode
    /// (`g.key_color.w > 1.5`) `lit_ttt_fast()` returns before the unused
    /// derivative/hit-light normalize work. Selects `*_ttt_fast` skinned
    /// pipelines for non-early character draws only; default off.
    pub ttt_frag_fast: bool,
    /// Opt-in (ledger 97): vs_skinned_light_fast skips per-vertex ttt_light()
    /// colour in Tekken Tag mode (colour stays 1; env/depth bias kept).
    /// Not visually identical — vertex-light cost probe; default off.
    pub ttt_light_fast: bool,
    /// Opt-in (ledger 118): slim VsOutSlim (clip/uv/color/env) skinned
    /// pipelines, Tag mode + non-early characters only (CPU-gated on
    /// cam.light.more, the same flag that sets key_color.w=2). Default off.
    pub skinned_slim_varyings: bool,
    /// Floor-only spatial mega-batches (ledger 91 opt-in, ledger 92
    /// DEFAULT ON): device A/B s0 Tag 18.7->19.2 fps, calls -34%,
    /// floor draws 837->12, visuals confirmed normal. Built at stage
    /// load; ordered mode keeps legacy. `no_floor_shadow_mega_batches`
    /// in the skip list restores legacy floor batching for the A/B;
    /// `floor_shadow_mega_batches` is explicit default.
    pub floor_shadow_mega_batches: bool,
    /// Opt-in (ledger 93): aggregate shadow-picture cache decisions and mask
    /// submissions. This probe does not alter the rendering path.
    pub shadow_picture_probe: bool,
    /// Opt-in (ledger 96): count main-stage strip candidates, skips,
    /// merged and individual draws, submitted indices, triangles and CPU time.
    /// Instrumentation only; does not change the strips rendering path.
    pub strip_draw_probe: bool,
    /// Opt-in (ledger 98): force `wgpu::PresentMode::AutoNoVsync`
    /// regardless of the user's vsync setting, reconfiguring the surface
    /// when toggled. Rendering, overlay draws, pipelines, shaders, and
    /// bind groups are unchanged; may tear. Default off.
    pub present_no_vsync: bool,
    /// Opt-in (ledger 99, DeepSeek): skip the fallback per-model shadow
    /// meshes, the blob shadows and all particle quads (flat, textured,
    /// soft and sheets, including their glow redraw) in one switch, and
    /// skip staging their transient buffers. NOT visually identical:
    /// particle effects disappear too — this is a cost probe for those
    /// paths, not a shipped look. Shadow-picture/floor-shadow passes are
    /// unaffected. Default off.
    pub no_particle_shadows: bool,
    /// Opt-in (ledger 100, DeepSeek): when a merged strip batch is
    /// rejected, reuse the per-member `strip_cell_culled` results its
    /// `all_visible` scan already computed for the per-strip fallback
    /// instead of recomputing the same pure predicate against the same
    /// frame-constant cull. Draws, order, pipelines and skip decisions
    /// are unchanged; only duplicate CPU predicate work is skipped.
    /// Reuse counts surface in the `strip_draw_probe` line. Default off.
    pub strip_fallback_cull_cache: bool,
    /// Opt-in (ledger 101, DeepSeek): log the effective render scale with
    /// window and scene sizes at toggle-on, on `set_settings` and on
    /// resize, deduplicated. Instrumentation only; default off.
    pub render_scale_probe: bool,
    /// Opt-in (ledger 102, DeepSeek): redraw the shadow picture at most
    /// every other eligible frame, reusing the previous picture (one
    /// frame stale) in between. A missing/invalidated key (first frame,
    /// `soft_shadows` change, bypass) always redraws. NOT visually
    /// identical on skip frames. Default off.
    pub alternate_shadows: bool,
    /// Opt-in (ledger 103, DeepSeek): in the main batch loop, bind the
    /// sky spin group (group 2) through the pass-local `DrawState`
    /// cache instead of a `SpinBinder` reset at every blend. Blend
    /// 0 -> 5 -> 4 share the drum pipeline for sky, so an identical
    /// spin group (typically the identity) need not re-bind at each
    /// blend boundary; a pipeline change invalidates the cache, so
    /// cross-order and cross-pipeline binds still emit (mirrors the
    /// strips pass). Draws/order/state unchanged. Default off.
    pub main_batch_spin_dedup: bool,
    /// Opt-in (ledger 104, DeepSeek): scissor the glow colour pass to the
    /// on-screen footprint of its visible blend-1 statics. Only engages
    /// when no sky blend-1 mesh and no added particle/flat buffer draws
    /// in that pass (their extents are not bounded by static bounds) and
    /// no candidate has floor cells; otherwise full target. Outside the
    /// footprint the pass only clears black, so clipped fragments are
    /// no-ops and the blur still spreads from the stored picture.
    /// Default off.
    pub glow_footprint: bool,
    /// Opt-in (ledger 105, DeepSeek): time each non-skipped `update_bones`
    /// call (smooth-motion blend, exact-bytes compare/copy and the direct
    /// write or queue push), split direct vs queued, reported beside
    /// `WriteCounters`. Needs the profiler/logging on, like the counters it
    /// rides with; no clock reads when off. Instrumentation only.
    pub bone_write_probe: bool,
    /// Opt-in (ledger 106, DeepSeek): count/time every `queue.write_texture`
    /// upload (initial, mip levels, filtered levels, rect updates; all
    /// Rgba8UnormSrgb here), reported beside `WriteCounters`. Needs the
    /// profiler/logging on; no clock reads when off. Instrumentation only.
    pub texture_upload_probe: bool,
    /// Opt-in (ledger 107, DeepSeek): time the renderer's own
    /// `queue.submit` calls (frame + capture; the egui overlay's extra
    /// submit in the app is not the renderer's and is not counted),
    /// reported beside `WriteCounters`. SubmitSplit already times
    /// finish+submit+shadow-probe accounting together; this isolates
    /// the submit call itself. Needs profiler/logging on; no clock
    /// reads when off. Instrumentation only.
    pub submit_probe: bool,
    /// Opt-in (ledger 108, DeepSeek): time the renderer's own
    /// `encoder.finish()` calls (frame + capture; the egui overlay
    /// encodes into the frame encoder and has no finish of its own),
    /// reported beside `WriteCounters`. SubmitSplit times
    /// finish+submit+accounting together and `submit_probe` isolates
    /// submit; this isolates finish. Needs profiler/logging on; no
    /// clock reads when off. Instrumentation only.
    pub finish_probe: bool,
    /// Opt-in (ledger 109, DeepSeek): report acquire (`get_current_texture`)
    /// and present (`queue.present`) CPU time with min/max-jump/stalls
    /// beside `WriteCounters`. SubmitSplit already reports their averages;
    /// this adds distribution. Reuses its profiler clocks; no extra clock
    /// reads. Needs profiler/logging on. Instrumentation only.
    pub present_probe: bool,
    /// Opt-in (ledger 110, DeepSeek): time/count the per-frame
    /// `/proc/thread-self/stat` read `FrameProfiler::end_frame_at`
    /// already performs for the core histogram. Default off; issues
    /// no polls itself. Needs profiler/logging on (the read only
    /// happens inside the profiler); no clock reads when off.
    /// Instrumentation only.
    pub cpu_poll_probe: bool,
    /// Opt-in (ledger 111, DeepSeek): time the CPU side of the GPU
    /// timestamp readback that already runs under the profiler
    /// (`gpu_timing`: 15 passes, resolve+copy encode, then
    /// map+poll after submit), reported beside `WriteCounters`.
    /// DeepSeek's generic query-set design duplicates that system, so
    /// this probes its overhead instead; no extra queries, resolves,
    /// maps or polls. Needs profiler/logging on; no clock reads when
    /// off. Instrumentation only.
    pub timestamp_probe: bool,
    /// Opt-in (ledger 112, DeepSeek toggle): time the renderer's own
    /// `create_bind_group` calls after construction (texture `bind()`,
    /// skinned bones, first spin group; constructor/shadow-picture
    /// free-fn groups have no toggles/profiler yet and are excluded),
    /// reported beside `WriteCounters`. Needs profiler/logging on;
    /// no clock reads when off. Instrumentation only.
    pub bind_group_create_probe: bool,
    /// Opt-in (ledger 113, DeepSeek): report `create_render_pipeline`
    /// CPU time (constructor blit/glow/shadow-picture + `make_pipes`
    /// twice, plus MSAA/glow rebuilds), beside `WriteCounters`, with
    /// the slowest pipeline's label. wgpu creation is infallible, so
    /// attempts are returns (no success/fail split exists to count).
    /// The constructor runs before toggles are read, so timing is
    /// recorded into counters at startup (~100 clock reads, none per
    /// frame; none on wasm) and only reported when this is on — the
    /// first taken window then holds the startup compile cost.
    /// Instrumentation only.
    pub pipeline_probe: bool,
    /// Opt-in (ledger 114): report `create_shader_module` CPU time
    /// beside `WriteCounters`, with the slowest module's label and
    /// WGSL source size. Exactly two sites exist, both in the
    /// renderer constructor (`blit`, `openkumite`) before toggles
    /// are read, so timing is recorded at startup (2 clock reads,
    /// none per frame; none on wasm) and only reported when this
    /// is on — the first taken window holds the startup cost.
    /// wgpu creation is infallible. Instrumentation only.
    pub shader_module_probe: bool,
    /// Opt-in (ledger 116, Arena slice 2): mega strip batches — one
    /// buffer per contiguous same-blend/same-texture segment with
    /// per-member index sub-ranges, so visible members draw as
    /// coalesced sub-range draws and a culled member no longer kills
    /// the whole run (legacy batches are all-or-nothing). Exact
    /// legacy fallback when off/unmatched; order/blend/texture/
    /// triangle order unchanged. Buffers build at stage load only
    /// when this is on. Default off.
    pub strip_mega_batches: bool,
    /// Opt-in (ledger 119, Croli Opus): cache identical full-buffer
    /// vertex/index bindings inside the strips loop; a rebind of the
    /// exact same Buffer object with the same full range/format is
    /// skipped. Draw order/pipeline/groups unchanged. Skips surface
    /// in the `strip_draw_probe` line. Default off.
    pub strip_bind_dedup: bool,
    /// Opt-in (ledger 120, Croli Opus): four in-pass timestamp markers
    /// (stage begin, strips end, characters begin/end) reported in the
    /// gpu-timestamp 1s line; incomplete regions omitted. Default off.
    pub main_character_timestamp_probe: bool,
    /// Opt-in (ledger 121, Croli Opus): at skinned-model upload, log exact
    /// rigid [1,0,0,0] weight share. Read-only. Default off.
    pub skin_weight_probe: bool,
    /// Opt-in (ledger 122, Croli Opus adapted): main statics through slim
    /// varyings (normal/env dropped, env_uv preserved). Default off.
    pub static_slim_varyings: bool,
    /// Opt-in (ledger 123, Croli Opus): static strips slim varyings.
    /// Default off.
    pub strip_slim_varyings: bool,
    /// Opt-in (ledger 124, Croli Opus): classify StaticVertex uploads.
    /// Read-only. Default off.
    pub static_vertex_probe: bool,
    /// Opt-in (ledger 125, Croli Opus): sky/backdrop slim varyings.
    /// Default off.
    pub sky_slim_varyings: bool,
    /// Opt-in (ledger 126, Croli Opus): particle/floor/blob slim varyings.
    /// Default off.
    pub particle_slim_varyings: bool,
    /// Opt-in (ledger 127, Croli Opus): shadow/shadow-picture slim varyings.
    pub shadow_slim_varyings: bool,
    /// Opt-in (ledger 128, Croli Opus): early models use slim pipelines too
    /// (requires skinned_slim_varyings + Tag gate). Default off.
    pub early_slim_varyings: bool,
    /// Opt-in (ledger 130): vertex packing range probe. Default off.
    pub vertex_pack_probe: bool,
    /// Opt-in (ledger 131): index width probe. Default off.
    pub index_width_probe: bool,
    /// Opt-in (ledger 135, Croli Opus): skip zero-weight bone loads in slim skinning.
    pub skin_zero_skip: bool,
    /// Opt-in (ledger 139): combined evidence capture, see EvidenceProbe.
    pub evidence_probe: bool,
}

impl Default for PassToggles {
    fn default() -> Self {
        Self {
            statics: false,
            strips: false,
            glow: false,
            floor_shadow: false,
            floor_shadow_mega_batches: true,
            fighters: false,
            shadow_picture: false,
            no_cull: false,
            sky_per_mesh: false,
            write_probe: false,
            no_cell_cull: false,
            no_strip_cell_cull: false,
            anim_per_mesh: false,
            mips_each: false,
            no_shadow_cull: false,
            no_shadow_cell_cull: false,
            no_strip_batches: false,
            ordered: false,
            bone_per_mesh: true,
            background_bone_per_mesh: false,
            shadow_footprint: false,
            fast_static_cell_ops: false,
            gamma_plain_textures: false,
            skinned_pipeline_same_layout: false,
            ttt_frag_fast: false,
            ttt_light_fast: false,
            skinned_slim_varyings: false,
            shadow_picture_probe: false,
            strip_draw_probe: false,
            present_no_vsync: false,
            no_particle_shadows: false,
            strip_fallback_cull_cache: false,
            render_scale_probe: false,
            alternate_shadows: false,
            main_batch_spin_dedup: false,
            glow_footprint: false,
            bone_write_probe: false,
            texture_upload_probe: false,
            submit_probe: false,
            finish_probe: false,
            present_probe: false,
            cpu_poll_probe: false,
            timestamp_probe: false,
            bind_group_create_probe: false,
            pipeline_probe: false,
            shader_module_probe: false,
            strip_mega_batches: false,
            strip_bind_dedup: false,
            main_character_timestamp_probe: false,
            skin_weight_probe: false,
            static_slim_varyings: false,
            strip_slim_varyings: false,
            static_vertex_probe: false,
            sky_slim_varyings: false,
            particle_slim_varyings: false,
            shadow_slim_varyings: false,
            early_slim_varyings: false,
            vertex_pack_probe: false,
            index_width_probe: false,
            skin_zero_skip: false,
            evidence_probe: false,
        }
    }
}

impl PassToggles {
    /// "statics,glow" or "statics glow"; an unknown word is an error naming it.
    pub fn parse(list: &str) -> Result<Self, String> {
        let mut t = Self::default();
        for word in list.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
            match word.to_ascii_lowercase().as_str() {
                "statics" => t.statics = true,
                "strips" => t.strips = true,
                "glow" => t.glow = true,
                "floor_shadow" => t.floor_shadow = true,
                "floor_shadow_mega_batches" => t.floor_shadow_mega_batches = true,
                "no_floor_shadow_mega_batches" => t.floor_shadow_mega_batches = false,
                "fighters" => t.fighters = true,
                "shadow_picture" => t.shadow_picture = true,
                "no_cull" => t.no_cull = true,
                "sky_per_mesh" => t.sky_per_mesh = true,
                "write_probe" => t.write_probe = true,
                "no_cell_cull" => t.no_cell_cull = true,
                "no_strip_cell_cull" => t.no_strip_cell_cull = true,
                "anim_per_mesh" => t.anim_per_mesh = true,
                "mips_each" => t.mips_each = true,
                "no_shadow_cull" => t.no_shadow_cull = true,
                "no_shadow_cell_cull" => t.no_shadow_cell_cull = true,
                "no_strip_batches" => t.no_strip_batches = true,
                "ordered" => t.ordered = true,
                "bone_per_mesh" => t.bone_per_mesh = true,
                "no_bone_per_mesh" => t.bone_per_mesh = false,
                "background_bone_per_mesh" => t.background_bone_per_mesh = true,
                "shadow_footprint" => t.shadow_footprint = true,
                "fast_static_cell_ops" => t.fast_static_cell_ops = true,
                "gamma_plain_textures" => t.gamma_plain_textures = true,
                "skinned_pipeline_same_layout" => t.skinned_pipeline_same_layout = true,
                "ttt_frag_fast" => t.ttt_frag_fast = true,
                "ttt_light_fast" => t.ttt_light_fast = true,
                "skinned_slim_varyings" => t.skinned_slim_varyings = true,
                "shadow_picture_probe" => t.shadow_picture_probe = true,
                "strip_draw_probe" => t.strip_draw_probe = true,
                "present_no_vsync" => t.present_no_vsync = true,
                "no_particle_shadows" => t.no_particle_shadows = true,
                "strip_fallback_cull_cache" => t.strip_fallback_cull_cache = true,
                "render_scale_probe" => t.render_scale_probe = true,
                "alternate_shadows" => t.alternate_shadows = true,
                "main_batch_spin_dedup" => t.main_batch_spin_dedup = true,
                "glow_footprint" => t.glow_footprint = true,
                "bone_write_probe" => t.bone_write_probe = true,
                "texture_upload_probe" => t.texture_upload_probe = true,
                "submit_probe" => t.submit_probe = true,
                "finish_probe" => t.finish_probe = true,
                "present_probe" => t.present_probe = true,
                "cpu_poll_probe" => t.cpu_poll_probe = true,
                "timestamp_probe" => t.timestamp_probe = true,
                "bind_group_create_probe" => t.bind_group_create_probe = true,
                "pipeline_probe" => t.pipeline_probe = true,
                "shader_module_probe" => t.shader_module_probe = true,
                "strip_mega_batches" => t.strip_mega_batches = true,
                "strip_bind_dedup" => t.strip_bind_dedup = true,
                "main_character_timestamp_probe" => t.main_character_timestamp_probe = true,
                "skin_weight_probe" => t.skin_weight_probe = true,
                "static_slim_varyings" => t.static_slim_varyings = true,
                "strip_slim_varyings" => t.strip_slim_varyings = true,
                "static_vertex_probe" => t.static_vertex_probe = true,
                "sky_slim_varyings" => t.sky_slim_varyings = true,
                "particle_slim_varyings" => t.particle_slim_varyings = true,
                "shadow_slim_varyings" => t.shadow_slim_varyings = true,
                "early_slim_varyings" => t.early_slim_varyings = true,
                "vertex_pack_probe" => t.vertex_pack_probe = true,
                "index_width_probe" => t.index_width_probe = true,
                "skin_zero_skip" => t.skin_zero_skip = true,
                "evidence_probe" => t.evidence_probe = true,
                // (ledger 132, Croli Opus: combined candidate preset; expands only,
                // active_names shows the real set)
                "probe_preset" => {
                    t.main_character_timestamp_probe = true;
                    t.strip_draw_probe = true;
                    t.skin_weight_probe = true;
                    t.static_vertex_probe = true;
                    t.vertex_pack_probe = true;
                    t.index_width_probe = true;
                    t.render_scale_probe = true;
                    t.shadow_picture_probe = true;
                    t.evidence_probe = true;
                }
                "perf_preset" => {
                    t.strip_mega_batches = true;
                    t.strip_bind_dedup = true;
                    t.skinned_pipeline_same_layout = true;
                    t.skinned_slim_varyings = true;
                    t.static_slim_varyings = true;
                    t.strip_slim_varyings = true;
                    t.sky_slim_varyings = true;
                    t.particle_slim_varyings = true;
                    t.shadow_slim_varyings = true;
                    t.early_slim_varyings = true;
                    t.skin_zero_skip = true;
                }
                // (ledger 129, Croli Opus: preset word, expands to the seven slim toggles;
                // active_names shows the expanded set, no hidden state)
                "all_slim_varyings" => {
                    t.skinned_slim_varyings = true;
                    t.static_slim_varyings = true;
                    t.strip_slim_varyings = true;
                    t.sky_slim_varyings = true;
                    t.particle_slim_varyings = true;
                    t.shadow_slim_varyings = true;
                    t.early_slim_varyings = true;
                }
                other => return Err(format!("unknown pass {other:?}")),
            }
        }
        Ok(t)
    }

    pub fn from_env() -> Self {
        match std::env::var("KUMITE_SKIP") {
            Ok(s) => Self::parse(&s).unwrap_or_else(|e| {
                log::warn!("KUMITE_SKIP: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Android cannot easily set environment variables: read a file you `adb push` instead,
    /// e.g. the app's external files dir. A missing file is the default (nothing skipped).
    pub fn from_file(path: &std::path::Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|s| Self::parse(&s).ok()).unwrap_or_default()
    }

    /// The words that are on, for the startup log line that proves which file was read.
    pub fn active_names(&self) -> Vec<&'static str> {
        let all = [
            ("statics", self.statics),
            ("strips", self.strips),
            ("glow", self.glow),
            ("floor_shadow", self.floor_shadow),
            ("fighters", self.fighters),
            ("shadow_picture", self.shadow_picture),
            ("no_cull", self.no_cull),
            ("sky_per_mesh", self.sky_per_mesh),
            ("write_probe", self.write_probe),
            ("no_cell_cull", self.no_cell_cull),
            ("no_strip_cell_cull", self.no_strip_cell_cull),
            ("anim_per_mesh", self.anim_per_mesh),
            ("mips_each", self.mips_each),
            ("no_shadow_cull", self.no_shadow_cull),
            ("no_shadow_cell_cull", self.no_shadow_cell_cull),
            ("no_strip_batches", self.no_strip_batches),
            ("ordered", self.ordered),
            ("no_bone_per_mesh", !self.bone_per_mesh),
            ("background_bone_per_mesh", self.background_bone_per_mesh),
            ("shadow_footprint", self.shadow_footprint),
            ("fast_static_cell_ops", self.fast_static_cell_ops),
            ("gamma_plain_textures", self.gamma_plain_textures),
            ("skinned_pipeline_same_layout", self.skinned_pipeline_same_layout),
            ("ttt_frag_fast", self.ttt_frag_fast),
            ("ttt_light_fast", self.ttt_light_fast),
            ("skinned_slim_varyings", self.skinned_slim_varyings),
            ("no_floor_shadow_mega_batches", !self.floor_shadow_mega_batches),
            ("shadow_picture_probe", self.shadow_picture_probe),
            ("strip_draw_probe", self.strip_draw_probe),
            ("present_no_vsync", self.present_no_vsync),
            ("no_particle_shadows", self.no_particle_shadows),
            ("strip_fallback_cull_cache", self.strip_fallback_cull_cache),
            ("render_scale_probe", self.render_scale_probe),
            ("alternate_shadows", self.alternate_shadows),
            ("main_batch_spin_dedup", self.main_batch_spin_dedup),
            ("glow_footprint", self.glow_footprint),
            ("bone_write_probe", self.bone_write_probe),
            ("texture_upload_probe", self.texture_upload_probe),
            ("submit_probe", self.submit_probe),
            ("finish_probe", self.finish_probe),
            ("present_probe", self.present_probe),
            ("cpu_poll_probe", self.cpu_poll_probe),
            ("timestamp_probe", self.timestamp_probe),
            ("bind_group_create_probe", self.bind_group_create_probe),
            ("pipeline_probe", self.pipeline_probe),
            ("shader_module_probe", self.shader_module_probe),
            ("strip_mega_batches", self.strip_mega_batches),
            ("strip_bind_dedup", self.strip_bind_dedup),
            ("main_character_timestamp_probe", self.main_character_timestamp_probe),
            ("skin_weight_probe", self.skin_weight_probe),
            ("static_slim_varyings", self.static_slim_varyings),
            ("strip_slim_varyings", self.strip_slim_varyings),
            ("static_vertex_probe", self.static_vertex_probe),
            ("sky_slim_varyings", self.sky_slim_varyings),
            ("particle_slim_varyings", self.particle_slim_varyings),
            ("shadow_slim_varyings", self.shadow_slim_varyings),
            ("early_slim_varyings", self.early_slim_varyings),
            ("vertex_pack_probe", self.vertex_pack_probe),
            ("index_width_probe", self.index_width_probe),
            ("skin_zero_skip", self.skin_zero_skip),
            ("evidence_probe", self.evidence_probe),
        ];
        all.iter().filter(|(_, on)| *on).map(|(name, _)| *name).collect()
    }
}

impl PassToggles {
    /// Record a bone write into `probe` when enabled; a no-op otherwise.
    /// The renderer records through atomics instead (its update path takes
    /// `&self`); this is the same accounting for direct callers/tests.
    pub fn probe_bone_write(&self, probe: &mut BoneProbe, us: u64, bytes: u64, queued: bool) {
        if self.bone_write_probe {
            probe.record(us, bytes, queued);
        }
    }
}

/// Opt-in (ledger 105) timing/split of non-skipped bone updates, reported
/// alongside `WriteCounters` (which already counts skipped/queued/direct).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BoneProbe {
    pub writes: u64,
    pub bytes: u64,
    pub queued: u64,
    pub direct: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl BoneProbe {
    pub fn record(&mut self, us: u64, bytes: u64, queued: bool) {
        self.writes += 1;
        self.bytes += bytes;
        self.total_us += us;
        self.max_us = self.max_us.max(us);
        if queued {
            self.queued += 1
        } else {
            self.direct += 1
        }
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.writes == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        let per = |x: u64| x as f64 / n;
        Some(format!(
            "bone-write-probe per frame: {:.1} writes ({:.1} direct + {:.1} queued), {:.1} KB, avg {:.1} us max {} us per write, {:.2} ms/frame",
            per(self.writes),
            per(self.direct),
            per(self.queued),
            per(self.bytes) / 1024.0,
            self.total_us as f64 / self.writes as f64,
            self.max_us,
            per(self.total_us) / 1000.0
        ))
    }
}

/// Opt-in (ledger 106) texture-upload window, reported alongside
/// `WriteCounters`. The renderer records through atomics (its upload
/// paths take `&self`); this is the taken snapshot. All uploads in this
/// renderer are Rgba8UnormSrgb, so no format histogram is kept.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TextureUploadCounters {
    pub uploads: u64,
    pub bytes: u64,
    pub max_bytes: u64,
    pub max_width: u64,
    pub max_height: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl TextureUploadCounters {
    pub fn record(&mut self, bytes: u64, width: u64, height: u64, us: u64) {
        self.uploads = self.uploads.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
        self.max_bytes = self.max_bytes.max(bytes);
        self.max_width = self.max_width.max(width);
        self.max_height = self.max_height.max(height);
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.uploads == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        let per = |x: u64| x as f64 / n;
        Some(format!(
            "texture-upload-probe per frame: {:.2} uploads, {:.1} KB ({:.1} KB max single, {}x{} max), avg {:.1} us max {} us, {:.2} ms/frame",
            per(self.uploads),
            per(self.bytes) / 1024.0,
            self.max_bytes as f64 / 1024.0,
            self.max_width,
            self.max_height,
            self.total_us as f64 / self.uploads as f64,
            self.max_us,
            per(self.total_us) / 1000.0
        ))
    }
}

/// Opt-in (ledger 107) queue-submit window, reported alongside
/// `WriteCounters`. The renderer records through atomics; this is the
/// taken snapshot. `total_us` is CPU time inside `queue.submit` only
/// (encoder finish excluded), an upper bound on GPU/vsync drain.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SubmitCounters {
    pub submits: u64,
    pub command_buffers: u64,
    pub empty_submits: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl SubmitCounters {
    pub fn record(&mut self, command_buffers: u64, us: u64) {
        self.submits = self.submits.saturating_add(1);
        self.command_buffers = self.command_buffers.saturating_add(command_buffers);
        if command_buffers == 0 {
            self.empty_submits = self.empty_submits.saturating_add(1);
        }
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.submits == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        let per = |x: u64| x as f64 / n;
        Some(format!(
            "submit-probe per frame: {:.2} submits ({:.2} command buffers, {:.2} empty), avg {:.1} us max {} us, {:.2} ms/frame",
            per(self.submits),
            per(self.command_buffers),
            per(self.empty_submits),
            self.total_us as f64 / self.submits as f64,
            self.max_us,
            per(self.total_us) / 1000.0
        ))
    }
}

/// Opt-in (ledger 108) encoder-finish window, reported alongside
/// `WriteCounters`. The renderer records through atomics; this is the
/// taken snapshot. `total_us` is CPU time inside `encoder.finish()`
/// only (encode and submit excluded).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FinishCounters {
    pub finishes: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl FinishCounters {
    pub fn record(&mut self, us: u64) {
        self.finishes = self.finishes.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.finishes == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        Some(format!(
            "finish-probe per frame: {:.2} finishes, avg {:.1} us max {} us, {:.2} ms/frame",
            self.finishes as f64 / n,
            self.total_us as f64 / self.finishes as f64,
            self.max_us,
            self.total_us as f64 / n / 1000.0
        ))
    }
}

/// Opt-in (ledger 112) bind-group-create window, reported alongside
/// `WriteCounters`. Renderer records through atomics; taken snapshot.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BindGroupCreateCounters {
    pub creates: u64,
    pub total_us: u64,
    pub max_us: u64,
}
impl BindGroupCreateCounters {
    pub fn record(&mut self, us: u64) {
        self.creates = self.creates.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.creates == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        Some(format!(
            "bind-group-create-probe per frame: {:.2} creates, avg {:.1} us max {} us, {:.2} ms/frame",
            self.creates as f64 / n,
            self.total_us as f64 / self.creates as f64,
            self.max_us,
            self.total_us as f64 / n / 1000.0
        ))
    }
}

/// Opt-in (ledger 113) pipeline-create window, reported alongside
/// `WriteCounters`. The renderer records through shared atomics (the
/// constructor and the `make_pipes` closure own no toggles yet); this
/// is the taken snapshot. `max_label` names the slowest single
/// creation. Attempts equal returns: wgpu pipeline creation has no
/// fallible result to split into success/fail.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PipelineCounters {
    pub attempts: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub max_label: &'static str,
}
impl PipelineCounters {
    pub fn record(&mut self, us: u64, label: &'static str) {
        self.attempts = self.attempts.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        if us > self.max_us {
            self.max_us = us;
            self.max_label = label;
        }
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.attempts == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        Some(format!(
            "pipeline-probe: {} attempts, avg {:.1} us max {} us ({}), total {:.2} ms, {:.2} ms/frame",
            self.attempts,
            self.total_us as f64 / self.attempts as f64,
            self.max_us,
            if self.max_label.is_empty() { "unlabelled" } else { self.max_label },
            self.total_us as f64 / 1000.0,
            self.total_us as f64 / n / 1000.0
        ))
    }
}

/// Opt-in (ledger 114) shader-module-create window, reported
/// alongside `WriteCounters`. Renderer records through shared
/// atomics (both creations are in the constructor, before toggles
/// exist); this is the taken snapshot. `max_label`/`max_bytes`
/// name/size the slowest single module's WGSL source.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ShaderModuleCounters {
    pub creates: u64,
    pub total_us: u64,
    pub max_us: u64,
    pub max_label: &'static str,
    pub total_bytes: u64,
    pub max_bytes: u64,
}
impl ShaderModuleCounters {
    pub fn record(&mut self, us: u64, label: &'static str, bytes: u64) {
        self.creates = self.creates.saturating_add(1);
        self.total_us = self.total_us.saturating_add(us);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        if us > self.max_us {
            self.max_us = us;
            self.max_label = label;
            self.max_bytes = bytes;
        }
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.creates == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        Some(format!(
            "shader-module-probe: {} creates ({:.1} KB source), avg {:.1} us max {} us ({} {:.1} KB), total {:.2} ms, {:.2} ms/frame",
            self.creates,
            self.total_bytes as f64 / 1024.0,
            self.total_us as f64 / self.creates as f64,
            self.max_us,
            if self.max_label.is_empty() { "unlabelled" } else { self.max_label },
            self.max_bytes as f64 / 1024.0,
            self.total_us as f64 / 1000.0,
            self.total_us as f64 / n / 1000.0
        ))
    }
}

/// Stall threshold for the ledger-109 present/acquire probe (2 ms).
pub const PRESENT_STALL_US: u64 = 2_000;

/// Opt-in (ledger 109) present/acquire window, reported alongside
/// `WriteCounters`. The renderer records through atomics; this is the
/// taken snapshot. Acquire is CPU time in `get_current_texture`
/// (vsync/GPU backpressure lands there); present is CPU time in
/// `queue.present` (enqueue only). Min/jump/stalls are what
/// SubmitSplit's averages cannot show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentAcquireCounters {
    pub acquire_calls: u64,
    pub acquire_total_us: u64,
    pub acquire_max_us: u64,
    pub acquire_min_us: u64,
    pub acquire_max_jump_us: u64,
    pub acquire_stalls: u64,
    pub acquire_stall_total_us: u64,
    pub last_acquire_us: u64,
    pub present_calls: u64,
    pub present_total_us: u64,
    pub present_max_us: u64,
    pub present_min_us: u64,
    pub present_max_jump_us: u64,
    pub present_stalls: u64,
    pub present_stall_total_us: u64,
    pub last_present_us: u64,
}

impl Default for PresentAcquireCounters {
    fn default() -> Self {
        Self {
            acquire_calls: 0,
            acquire_total_us: 0,
            acquire_max_us: 0,
            acquire_min_us: u64::MAX,
            acquire_max_jump_us: 0,
            acquire_stalls: 0,
            acquire_stall_total_us: 0,
            last_acquire_us: 0,
            present_calls: 0,
            present_total_us: 0,
            present_max_us: 0,
            present_min_us: u64::MAX,
            present_max_jump_us: 0,
            present_stalls: 0,
            present_stall_total_us: 0,
            last_present_us: 0,
        }
    }
}

fn record_timing(calls: &mut u64, total: &mut u64, max: &mut u64, min: &mut u64, jump: &mut u64, stalls: &mut u64, stall_total: &mut u64, last: &mut u64, us: u64) {
    if *calls > 0 {
        *jump = (*jump).max(us.abs_diff(*last));
    }
    *calls = calls.saturating_add(1);
    *last = us;
    *total = total.saturating_add(us);
    *max = (*max).max(us);
    *min = (*min).min(us);
    if us >= PRESENT_STALL_US {
        *stalls = stalls.saturating_add(1);
        *stall_total = stall_total.saturating_add(us);
    }
}

impl PresentAcquireCounters {
    pub fn record_acquire(&mut self, us: u64) {
        record_timing(
            &mut self.acquire_calls,
            &mut self.acquire_total_us,
            &mut self.acquire_max_us,
            &mut self.acquire_min_us,
            &mut self.acquire_max_jump_us,
            &mut self.acquire_stalls,
            &mut self.acquire_stall_total_us,
            &mut self.last_acquire_us,
            us,
        );
    }
    pub fn record_present(&mut self, us: u64) {
        record_timing(
            &mut self.present_calls,
            &mut self.present_total_us,
            &mut self.present_max_us,
            &mut self.present_min_us,
            &mut self.present_max_jump_us,
            &mut self.present_stalls,
            &mut self.present_stall_total_us,
            &mut self.last_present_us,
            us,
        );
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.acquire_calls == 0 && self.present_calls == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        let side = |calls: u64, total: u64, max: u64, min: u64, jump: u64, stalls: u64, stall_total: u64| {
            if calls == 0 {
                "none".to_owned()
            } else {
                format!(
                    "{:.2} calls avg {:.1} us max {} min {} jump {} ({} stalls >= {} us, {:.2} ms), {:.2} ms/frame",
                    calls as f64 / n,
                    total as f64 / calls as f64,
                    max,
                    min,
                    jump,
                    stalls,
                    PRESENT_STALL_US,
                    stall_total as f64 / 1000.0,
                    total as f64 / n / 1000.0
                )
            }
        };
        Some(format!(
            "present-probe per frame: acquire {}; present {}",
            side(self.acquire_calls, self.acquire_total_us, self.acquire_max_us, self.acquire_min_us, self.acquire_max_jump_us, self.acquire_stalls, self.acquire_stall_total_us),
            side(self.present_calls, self.present_total_us, self.present_max_us, self.present_min_us, self.present_max_jump_us, self.present_stalls, self.present_stall_total_us)
        ))
    }
}

/// GPU timestamp ticks to milliseconds. `period_ns` is
/// `Queue::get_timestamp_period()` (ns per tick), so ms =
/// ticks * period_ns / 1e6: 400 ticks at 2.5 ns/tick is 0.001 ms,
/// not 1 ms (DeepSeek's ledger-111 test was 1000x off). A bad
/// period (non-finite / non-positive) or reversed pair yields 0.
pub fn timestamp_ticks_to_ms(begin: u64, end: u64, period_ns: f64) -> f64 {
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return 0.0;
    }
    end.saturating_sub(begin) as f64 * period_ns / 1_000_000.0
}

/// Opt-in (ledger 111) CPU cost of the existing GPU timestamp
/// readback, reported alongside `WriteCounters`. The renderer
/// records through atomics; this is the taken snapshot. `encode`
/// is resolve+copy recording into the frame encoder; `map` is
/// `map_async` + the one nonblocking `device.poll` after submit
/// (the async callback itself is not timed). Passes = timestamped
/// passes in the readback mask.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimestampReadbackCounters {
    pub readbacks: u64,
    pub passes: u64,
    pub encode_total_us: u64,
    pub encode_max_us: u64,
    pub map_total_us: u64,
    pub map_max_us: u64,
}

impl TimestampReadbackCounters {
    pub fn record_encode(&mut self, passes: u64, us: u64) {
        self.readbacks = self.readbacks.saturating_add(1);
        self.passes = self.passes.saturating_add(passes);
        self.encode_total_us = self.encode_total_us.saturating_add(us);
        self.encode_max_us = self.encode_max_us.max(us);
    }
    pub fn record_map(&mut self, us: u64) {
        self.map_total_us = self.map_total_us.saturating_add(us);
        self.map_max_us = self.map_max_us.max(us);
    }
    pub fn summary(&self, frames: u32) -> Option<String> {
        if self.readbacks == 0 {
            return None;
        }
        let n = f64::from(frames.max(1));
        Some(format!(
            "timestamp-probe per frame: {:.2} readbacks ({:.1} passes), encode avg {:.1} us max {} us, map+poll avg {:.1} us max {} us, {:.2} ms/frame",
            self.readbacks as f64 / n,
            self.passes as f64 / n,
            self.encode_total_us as f64 / self.readbacks as f64,
            self.encode_max_us,
            self.map_total_us as f64 / self.readbacks as f64,
            self.map_max_us,
            (self.encode_total_us.saturating_add(self.map_total_us)) as f64 / n / 1000.0
        ))
    }
}

/// Opt-in (ledger 110) counters for the one device poll
/// `FrameProfiler::end_frame_at` already makes: the per-frame
/// `current_thread_cpu()` read of `/proc/thread-self/stat` (Linux/
/// Android; a miss elsewhere). The probe times that same call and
/// records hit/miss and cost; it issues no poll of its own.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CpuPollCounters {
    pub polls: u64,
    pub hits: u64,
    pub misses: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl CpuPollCounters {
    /// `hit` = the existing poll yielded a cpu; `us` = its measured
    /// wall time.
    pub fn record(&mut self, hit: bool, us: u64) {
        self.polls = self.polls.saturating_add(1);
        if hit {
            self.hits = self.hits.saturating_add(1);
        } else {
            self.misses = self.misses.saturating_add(1);
        }
        self.total_us = self.total_us.saturating_add(us);
        self.max_us = self.max_us.max(us);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Per-window report line for the profiler report.
    pub fn summary(&self, frames: u32) -> String {
        let n = f64::from(frames.max(1));
        let per = |x: u64| x as f64 / n;
        let avg_us = if self.polls == 0 { 0.0 } else { self.total_us as f64 / self.polls as f64 };
        format!(
            "cpu-poll-probe per frame: {:.1} polls ({:.1} hits + {:.1} misses), avg {avg_us:.1} us max {} us per poll, {:.1} us/frame",
            per(self.polls),
            per(self.hits),
            per(self.misses),
            self.max_us,
            per(self.total_us)
        )
    }
}

/// Opt-in render-scale probe (ledger 101): log scale + window + scene size
/// once when enabled and again whenever that triple actually changes
/// (scale quantized to thousandths). Invalid scales report once per state
/// transition. Disabled: `observe` returns `None` before touching state.
/// Call from toggle/settings/resize paths, never per frame.
#[derive(Debug, Default)]
pub struct RenderScaleProbe {
    enabled: bool,
    last: Option<ScaleState>,
    last_valid_milli: Option<i64>,
    logged: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScaleState {
    Valid(i64, [u32; 2], [u32; 2]),
    Invalid,
}

impl RenderScaleProbe {
    pub fn new(enabled: bool) -> Self {
        Self { enabled, ..Self::default() }
    }

    pub fn observe(&mut self, scale: f32, window: [u32; 2], scene: [u32; 2], context: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let state = if scale.is_finite() && scale > 0.0 { ScaleState::Valid((f64::from(scale) * 1000.0).round() as i64, window, scene) } else { ScaleState::Invalid };
        if self.last == Some(state) {
            return None;
        }
        self.last = Some(state);
        self.logged = self.logged.saturating_add(1);
        Some(match state {
            ScaleState::Valid(milli, window, scene) => {
                let note = match self.last_valid_milli {
                    None => "initial".to_owned(),
                    Some(prev) if prev == milli => "same scale".to_owned(),
                    Some(prev) => format!("changed from {:.3}", prev as f64 / 1000.0),
                };
                self.last_valid_milli = Some(milli);
                format!("render-scale-probe: scale={:.3} window={}x{} scene={}x{} ({note}) - {context}", milli as f64 / 1000.0, window[0], window[1], scene[0], scene[1])
            }
            ScaleState::Invalid => {
                let was = self.last_valid_milli.map(|m| format!(" (was {:.3})", m as f64 / 1000.0)).unwrap_or_default();
                format!("render-scale-probe: invalid scale {scale}{was} window={}x{} - {context}", window[0], window[1])
            }
        })
    }
}

#[cfg(test)]
mod fast_static_cell_ops_toggle_tests {
    use super::PassToggles;

    #[test]
    fn floor_shadow_mega_batches_is_default_on_with_opt_out() {
        assert!(PassToggles::default().floor_shadow_mega_batches);
        assert!(PassToggles::default().active_names().is_empty());

        let enabled = PassToggles::parse("floor_shadow_mega_batches").expect("known toggle");
        assert!(enabled.floor_shadow_mega_batches);
        assert!(enabled.active_names().is_empty());

        let disabled = PassToggles::parse("no_floor_shadow_mega_batches").expect("known toggle");
        assert!(!disabled.floor_shadow_mega_batches);
        assert_eq!(disabled.active_names(), vec!["no_floor_shadow_mega_batches"]);
        assert!(PassToggles::parse("no_floor_shadow_mega_batches floor_shadow_mega_batches").unwrap().floor_shadow_mega_batches);

        let composed = PassToggles::parse("shadow_footprint, fast_static_cell_ops, floor_shadow_mega_batches").expect("known toggles");
        assert!(composed.shadow_footprint);
        assert!(composed.fast_static_cell_ops);
        assert!(composed.floor_shadow_mega_batches);
    }

    #[test]
    fn fast_static_cell_ops_is_opt_in_and_reported() {
        assert!(!PassToggles::default().fast_static_cell_ops);

        let enabled = PassToggles::parse("fast_static_cell_ops").expect("known toggle");
        assert!(enabled.fast_static_cell_ops);
        assert_eq!(enabled.active_names(), vec!["fast_static_cell_ops"]);
    }

    #[test]
    fn gamma_plain_textures_is_opt_in_reported_and_composes() {
        assert!(!PassToggles::default().gamma_plain_textures);
        let enabled = PassToggles::parse("gamma_plain_textures").expect("known toggle");
        assert!(enabled.gamma_plain_textures);
        assert_eq!(enabled.active_names(), vec!["gamma_plain_textures"]);
        let composed = PassToggles::parse("shadow_footprint, fast_static_cell_ops, gamma_plain_textures").expect("known toggles");
        assert!(composed.shadow_footprint && composed.fast_static_cell_ops && composed.gamma_plain_textures);
    }

    #[test]
    fn fast_static_cell_ops_composes_with_existing_skip_words() {
        let enabled = PassToggles::parse("strips, fast_static_cell_ops").expect("known toggles");
        assert!(enabled.strips);
        assert!(enabled.fast_static_cell_ops);
    }

    #[test]
    fn skinned_pipeline_same_layout_toggle_default_parse_active() {
        let default = super::PassToggles::default();
        assert!(!default.skinned_pipeline_same_layout);
        assert!(!default.active_names().contains(&"skinned_pipeline_same_layout"));
        let parsed = super::PassToggles::parse("skinned_pipeline_same_layout").unwrap();
        assert!(parsed.skinned_pipeline_same_layout);
        assert!(parsed.active_names().contains(&"skinned_pipeline_same_layout"));
    }

    #[test]
    fn skinned_pipeline_same_layout_toggle_composes() {
        let parsed = super::PassToggles::parse("gamma_plain_textures,skinned_pipeline_same_layout no_floor_shadow_mega_batches").unwrap();
        assert!(parsed.gamma_plain_textures);
        assert!(parsed.skinned_pipeline_same_layout);
        assert!(!parsed.floor_shadow_mega_batches);
        let names = parsed.active_names();
        assert!(names.contains(&"gamma_plain_textures"));
        assert!(names.contains(&"skinned_pipeline_same_layout"));
        assert!(names.contains(&"no_floor_shadow_mega_batches"));
    }

    #[test]
    fn ttt_frag_fast_toggle_default_parse_active() {
        let default = super::PassToggles::default();
        assert!(!default.ttt_frag_fast);
        assert!(!default.active_names().contains(&"ttt_frag_fast"));
        let parsed = super::PassToggles::parse("ttt_frag_fast").unwrap();
        assert!(parsed.ttt_frag_fast);
        assert_eq!(parsed.active_names(), vec!["ttt_frag_fast"]);
    }

    #[test]
    fn ttt_frag_fast_toggle_composes_and_rejects_unknown() {
        let parsed = super::PassToggles::parse("ttt_frag_fast,no_floor_shadow_mega_batches").unwrap();
        assert!(parsed.ttt_frag_fast);
        assert!(!parsed.floor_shadow_mega_batches);
        let names = parsed.active_names();
        assert!(names.contains(&"ttt_frag_fast"));
        assert!(names.contains(&"no_floor_shadow_mega_batches"));
        assert!(super::PassToggles::parse("ttt_frag_fast nope").is_err());
    }

    #[test]
    fn ttt_light_fast_toggle_default_parse_active() {
        let default = super::PassToggles::default();
        assert!(!default.ttt_light_fast);
        assert!(!default.active_names().contains(&"ttt_light_fast"));
        let parsed = super::PassToggles::parse("ttt_light_fast,ttt_frag_fast").unwrap();
        assert!(parsed.ttt_light_fast && parsed.ttt_frag_fast);
        assert!(parsed.active_names().contains(&"ttt_light_fast"));
    }

    #[test]
    fn skinned_slim_varyings_toggle_default_parse_active() {
        let default = super::PassToggles::default();
        assert!(!default.skinned_slim_varyings);
        assert!(!default.active_names().contains(&"skinned_slim_varyings"));
        let parsed = super::PassToggles::parse("skinned_slim_varyings,ttt_light_fast").unwrap();
        assert!(parsed.skinned_slim_varyings && parsed.ttt_light_fast);
        assert!(parsed.active_names().contains(&"skinned_slim_varyings"));
    }

    #[test]
    fn shadow_picture_probe_is_opt_in_and_reported() {
        let default = PassToggles::default();
        assert!(!default.shadow_picture_probe);
        assert!(default.active_names().is_empty());

        let enabled = PassToggles::parse("shadow_picture_probe").expect("known toggle");
        assert!(enabled.shadow_picture_probe);
        assert_eq!(enabled.active_names(), vec!["shadow_picture_probe"]);

        let composed = PassToggles::parse("strips, shadow_picture_probe").expect("known toggles");
        assert!(composed.strips && composed.shadow_picture_probe);
        assert_eq!(composed.active_names(), vec!["strips", "shadow_picture_probe"]);
    }

    #[test]
    fn strip_draw_probe_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.strip_draw_probe);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("strip_draw_probe").expect("known toggle");
        assert!(enabled.strip_draw_probe);
        assert_eq!(enabled.active_names(), vec!["strip_draw_probe"]);
        let composed = PassToggles::parse("strips, strip_draw_probe").expect("known toggles");
        assert!(composed.strips);
        assert!(composed.strip_draw_probe);
        assert_eq!(composed.active_names(), vec!["strips", "strip_draw_probe"]);
        assert!(PassToggles::parse("strip_draw_probee").is_err());
    }

    #[test]
    fn strip_fallback_cull_cache_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.strip_fallback_cull_cache);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("strip_fallback_cull_cache").expect("known toggle");
        assert!(enabled.strip_fallback_cull_cache);
        assert_eq!(enabled.active_names(), vec!["strip_fallback_cull_cache"]);
        let composed = PassToggles::parse("strip_draw_probe, strip_fallback_cull_cache").expect("known toggles");
        assert!(composed.strip_draw_probe && composed.strip_fallback_cull_cache);
        assert_eq!(composed.active_names(), vec!["strip_draw_probe", "strip_fallback_cull_cache"]);
        assert!(PassToggles::parse("strip_fallback_cull_cachee").is_err());
    }

    #[test]
    fn strip_mega_batches_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.strip_mega_batches);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("strip_mega_batches").expect("known toggle");
        assert!(enabled.strip_mega_batches);
        assert_eq!(enabled.active_names(), vec!["strip_mega_batches"]);
        let composed = PassToggles::parse("strip_draw_probe, strip_mega_batches").expect("known toggles");
        assert!(composed.strip_draw_probe && composed.strip_mega_batches);
        assert!(PassToggles::parse("strip_mega_batchess").is_err());
    }

    #[test]
    fn strip_bind_dedup_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.strip_bind_dedup);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("strip_bind_dedup").expect("known toggle");
        assert!(enabled.strip_bind_dedup);
        assert_eq!(enabled.active_names(), vec!["strip_bind_dedup"]);
        let composed = PassToggles::parse("strip_draw_probe, strip_mega_batches, strip_bind_dedup").expect("known toggles");
        assert!(composed.strip_draw_probe && composed.strip_mega_batches && composed.strip_bind_dedup);
        assert!(PassToggles::parse("strip_bind_dedupp").is_err());
    }

    #[test]
    fn main_character_timestamp_probe_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.main_character_timestamp_probe);
        let enabled = PassToggles::parse("main_character_timestamp_probe").expect("known toggle");
        assert!(enabled.main_character_timestamp_probe);
        assert_eq!(enabled.active_names(), vec!["main_character_timestamp_probe"]);
        let composed = PassToggles::parse("strip_bind_dedup, main_character_timestamp_probe").expect("known toggles");
        assert!(composed.strip_bind_dedup && composed.main_character_timestamp_probe);
    }

    #[test]
    fn skin_weight_probe_is_opt_in_and_exact() {
        assert!(!PassToggles::default().skin_weight_probe);
        let enabled = PassToggles::parse("skin_weight_probe").expect("known toggle");
        assert!(enabled.skin_weight_probe);
        let rigid = crate::SkinVertex { pos: [0.0; 3], uv: [0.0; 2], joints: [0; 4], weights: [1.0, 0.0, 0.0, 0.0], normal: [0.0; 3], look: [0.0; 4] };
        let mut neg = rigid;
        neg.weights[1] = -0.0;
        let mut nan = rigid;
        nan.weights[2] = f32::NAN;
        let mut probe = super::SkinWeightProbe::default();
        probe.record(&[rigid, neg, nan]);
        assert_eq!((probe.vertices, probe.rigid_exact, probe.blended), (3, 1, 2));
        assert!(probe.summary().contains("rigid_percent=33.33"));
    }

    #[test]
    fn static_slim_varyings_is_opt_in_and_composes() {
        assert!(!PassToggles::default().static_slim_varyings);
        let enabled = PassToggles::parse("static_slim_varyings").expect("known toggle");
        assert!(enabled.static_slim_varyings);
        assert_eq!(enabled.active_names(), vec!["static_slim_varyings"]);
    }

    #[test]
    fn strip_slim_varyings_is_opt_in_and_composes() {
        assert!(!PassToggles::default().strip_slim_varyings);
        let enabled = PassToggles::parse("strip_slim_varyings, strip_mega_batches").expect("known toggles");
        assert!(enabled.strip_slim_varyings && enabled.strip_mega_batches);
    }

    #[test]
    fn static_vertex_probe_is_opt_in_and_counts() {
        assert!(!PassToggles::default().static_vertex_probe);
        assert!(PassToggles::parse("static_vertex_probe").expect("known").static_vertex_probe);
        let v = crate::StaticVertex { pos: [1.0, -0.0, 0.0], uv: [0.5, 0.5], color: [1.0; 4], cell: [0.0; 4], normal: [0.0; 4] };
        let mut probe = super::StaticVertexProbe::default();
        probe.record(&[v]);
        assert_eq!((probe.vertices, probe.cell_all_zero, probe.color_one, probe.negative_zero), (1, 1, 1, 1));
    }

    #[test]
    fn sky_slim_varyings_is_opt_in() {
        assert!(!PassToggles::default().sky_slim_varyings);
        assert!(PassToggles::parse("sky_slim_varyings").expect("known").sky_slim_varyings);
    }

    #[test]
    fn particle_slim_varyings_is_opt_in() {
        assert!(!PassToggles::default().particle_slim_varyings);
        assert!(PassToggles::parse("particle_slim_varyings").expect("known").particle_slim_varyings);
    }

    #[test]
    fn shadow_slim_varyings_is_opt_in() {
        assert!(!PassToggles::default().shadow_slim_varyings);
        assert!(PassToggles::parse("shadow_slim_varyings").expect("known").shadow_slim_varyings);
    }

    #[test]
    fn early_slim_varyings_is_opt_in() {
        assert!(!PassToggles::default().early_slim_varyings);
        assert!(PassToggles::parse("early_slim_varyings").expect("known").early_slim_varyings);
    }

    #[test]
    fn all_slim_varyings_preset_expands() {
        let t = PassToggles::parse("all_slim_varyings").expect("known");
        assert!(t.skinned_slim_varyings && t.static_slim_varyings && t.strip_slim_varyings && t.sky_slim_varyings && t.particle_slim_varyings && t.shadow_slim_varyings && t.early_slim_varyings);
        let names = t.active_names();
        for n in ["skinned_slim_varyings", "static_slim_varyings", "strip_slim_varyings", "sky_slim_varyings", "particle_slim_varyings", "shadow_slim_varyings", "early_slim_varyings"] {
            assert!(names.contains(&n), "{n}");
        }
        assert!(!names.contains(&"all_slim_varyings"));
    }

    #[test]
    fn vertex_pack_probe_exactness() {
        let mut p = super::VertexPackProbe::default();
        p.color.record(1.0);
        p.color.record(0.5);
        p.color.record(f32::NAN);
        assert_eq!(p.color.finite, 2);
        assert_eq!(p.color.nan, 1);
        assert_eq!(p.color.unorm8_exact, 1);
        assert_eq!(p.color.f16_exact, 2);
        assert!(PassToggles::parse("vertex_pack_probe").expect("known").vertex_pack_probe);
        assert!(!PassToggles::default().vertex_pack_probe);
    }

    #[test]
    fn index_width_probe_bounds() {
        let mut p = super::IndexWidthProbe::default();
        p.record(3, &[0, 1, 2]);
        assert!(p.u16_ok());
        p.record(70_000, &[0, 65_536]);
        assert!(!p.u16_ok());
        assert!(PassToggles::parse("index_width_probe").expect("known").index_width_probe);
    }

    #[test]
    fn perf_preset_expands() {
        let t = PassToggles::parse("perf_preset").expect("known");
        assert!(t.strip_mega_batches && t.strip_bind_dedup && t.skinned_pipeline_same_layout);
        assert!(t.skinned_slim_varyings && t.static_slim_varyings && t.strip_slim_varyings && t.sky_slim_varyings && t.particle_slim_varyings && t.shadow_slim_varyings && t.early_slim_varyings);
        assert!(!t.ttt_frag_fast && !t.ttt_light_fast && !t.present_no_vsync && !t.no_particle_shadows);
        assert!(!t.active_names().contains(&"perf_preset"));
    }

    #[test]
    fn probe_preset_expands() {
        let t = PassToggles::parse("probe_preset").expect("known");
        assert!(
            t.main_character_timestamp_probe
                && t.strip_draw_probe
                && t.skin_weight_probe
                && t.static_vertex_probe
                && t.vertex_pack_probe
                && t.index_width_probe
                && t.render_scale_probe
                && t.shadow_picture_probe
                && t.evidence_probe
        );
        assert!(!t.active_names().contains(&"probe_preset"));
    }

    #[test]
    fn presets_equal_spelled_out() {
        let slim = "skinned_slim_varyings,static_slim_varyings,strip_slim_varyings,sky_slim_varyings,particle_slim_varyings,shadow_slim_varyings,early_slim_varyings";
        assert_eq!(PassToggles::parse("all_slim_varyings").unwrap().active_names(), PassToggles::parse(slim).unwrap().active_names());
        let perf = format!("strip_mega_batches,strip_bind_dedup,skinned_pipeline_same_layout,skin_zero_skip,{slim}");
        assert_eq!(PassToggles::parse("perf_preset").unwrap().active_names(), PassToggles::parse(&perf).unwrap().active_names());
        let probe = "main_character_timestamp_probe,strip_draw_probe,skin_weight_probe,static_vertex_probe,vertex_pack_probe,index_width_probe,render_scale_probe,shadow_picture_probe,evidence_probe";
        assert_eq!(PassToggles::parse("probe_preset").unwrap().active_names(), PassToggles::parse(probe).unwrap().active_names());
        assert_eq!(PassToggles::parse("perf_preset,probe_preset").unwrap().active_names(), PassToggles::parse("probe_preset,perf_preset").unwrap().active_names());
        assert!(PassToggles::parse("perf_presetz").is_err());
    }

    #[test]
    fn evidence_probe_counts() {
        assert!(!super::PassToggles::default().evidence_probe);
        assert!(super::PassToggles::parse("evidence_probe").expect("known").evidence_probe);
        let v = |pos: [f32; 3], uv: [f32; 2]| crate::StaticVertex { pos, uv, color: [1.0; 4], cell: [0.0; 4], normal: [0.0; 4] };
        let verts = [v([0.0, 0.0, 0.0], [0.0, 0.0]), v([1.0, 0.0, 0.0], [1.0, 0.0]), v([0.0, 1.0, 0.0], [0.0, 1.0])];
        let mut p = super::EvidenceProbe::default();
        // one real tri, its exact duplicate (reordered), one degenerate
        p.record_mesh(false, &verts, &[0, 1, 2, 2, 1, 0, 0, 0, 1], [64, 64]);
        assert_eq!(p.triangles, 3);
        assert_eq!(p.duplicate, 1);
        assert_eq!(p.degenerate, 1);
        assert_eq!(p.area_buckets[5], 2); // 0.5 m^2 each
        assert!((p.uv_texels - 4096.0).abs() < 1.0); // 2 * 0.5*64*64
        p.record_texture(2, 1, &[0, 0, 0, 0, 0, 0, 0, 255], 1);
        assert_eq!((p.textures, p.texels, p.alpha_zero, p.alpha_full), (1, 2, 1, 1));
        assert!(p.summary().contains("evidence-probe:"));
    }

    #[test]
    fn screen_evidence_counts() {
        let mut e = super::ScreenEvidence { scene_px: 1000.0, ..Default::default() };
        e.record(1, 10, Some(0.5));
        e.record(1, 20, Some(100.0));
        e.record(9, 5, None);
        assert_eq!((e.visible_meshes, e.visible_tris, e.behind), (3, 35, 1));
        assert_eq!(e.tiny_tris, [10, 10, 10, 10]);
        assert!(e.summary().contains("overdraw_ub=0.100") || e.summary().contains("overdraw_ub=0.101"));
    }

    #[test]
    fn skin_zero_skip_is_opt_in() {
        assert!(!PassToggles::default().skin_zero_skip);
        assert!(PassToggles::parse("skin_zero_skip").expect("known").skin_zero_skip);
    }

    #[test]
    fn alternate_shadows_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.alternate_shadows);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("alternate_shadows").expect("known toggle");
        assert!(enabled.alternate_shadows);
        assert_eq!(enabled.active_names(), vec!["alternate_shadows"]);
        let composed = PassToggles::parse("shadow_picture_probe, alternate_shadows").expect("known toggles");
        assert!(composed.shadow_picture_probe && composed.alternate_shadows);
        assert_eq!(composed.active_names(), vec!["shadow_picture_probe", "alternate_shadows"]);
        assert!(PassToggles::parse("alternate_shadowss").is_err());
    }

    #[test]
    fn main_batch_spin_dedup_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.main_batch_spin_dedup);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("main_batch_spin_dedup").expect("known toggle");
        assert!(enabled.main_batch_spin_dedup);
        assert_eq!(enabled.active_names(), vec!["main_batch_spin_dedup"]);
        let composed = PassToggles::parse("fast_static_cell_ops, main_batch_spin_dedup, ordered").expect("known toggles");
        assert!(composed.fast_static_cell_ops && composed.main_batch_spin_dedup && composed.ordered);
        let names = composed.active_names();
        assert!(names.contains(&"main_batch_spin_dedup"));
        assert!(names.contains(&"fast_static_cell_ops"));
        assert!(names.contains(&"ordered"));
        assert!(PassToggles::parse("main_batch_spin_dedupp").is_err());
    }

    #[test]
    fn glow_footprint_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.glow_footprint);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("glow_footprint").expect("known toggle");
        assert!(enabled.glow_footprint);
        assert_eq!(enabled.active_names(), vec!["glow_footprint"]);
        assert!(PassToggles::parse("glow_footprintt").is_err());
    }

    #[test]
    fn bone_write_probe_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.bone_write_probe);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("bone_write_probe").expect("known toggle");
        assert!(enabled.bone_write_probe);
        assert_eq!(enabled.active_names(), vec!["bone_write_probe"]);
        let composed = PassToggles::parse("shadow_picture_probe,bone_write_probe").expect("known toggles");
        assert!(composed.shadow_picture_probe && composed.bone_write_probe);
        assert_eq!(composed.active_names(), vec!["shadow_picture_probe", "bone_write_probe"]);
        assert!(PassToggles::parse("bone_write_probe_typo").is_err());
    }

    #[test]
    fn bone_write_probe_records_split_timing_and_resets() {
        let off = PassToggles::default();
        let mut probe = super::BoneProbe::default();
        off.probe_bone_write(&mut probe, 10, 128, false);
        assert_eq!(probe, super::BoneProbe::default());
        assert!(probe.summary(60).is_none());
        let on = PassToggles::parse("bone_write_probe").expect("known toggle");
        on.probe_bone_write(&mut probe, 10, 128, false);
        on.probe_bone_write(&mut probe, 30, 272, true);
        assert_eq!((probe.writes, probe.direct, probe.queued, probe.bytes, probe.total_us, probe.max_us), (2, 1, 1, 400, 40, 30));
        let s = probe.summary(2).expect("writes recorded");
        assert!(s.contains("1.0 writes (0.5 direct + 0.5 queued)"), "{s}");
        assert!(s.contains("avg 20.0 us max 30 us"), "{s}");
        assert!(probe.summary(0).is_some());
        probe.reset();
        assert_eq!(probe, super::BoneProbe::default());
    }

    #[test]
    fn render_scale_probe_is_opt_in_and_deduplicated() {
        let default = PassToggles::default();
        assert!(!default.render_scale_probe);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("render_scale_probe").expect("known toggle");
        assert!(enabled.render_scale_probe);
        assert_eq!(enabled.active_names(), vec!["render_scale_probe"]);

        let mut off = super::RenderScaleProbe::default();
        assert_eq!(off.observe(0.25, [1280, 720], [320, 180], "init"), None);

        let mut p = super::RenderScaleProbe::new(true);
        let init = p.observe(0.25, [1280, 720], [320, 180], "init").expect("initial");
        assert!(init.contains("scale=0.250") && init.contains("scene=320x180") && init.contains("(initial)"), "{init}");
        assert_eq!(p.observe(0.2504, [1280, 720], [320, 180], "again"), None);
        let resized = p.observe(0.25, [1920, 1080], [480, 270], "resize").expect("resize");
        assert!(resized.contains("(same scale)") && resized.contains("scene=480x270"), "{resized}");
        let changed = p.observe(0.5, [1920, 1080], [960, 540], "set_settings").expect("change");
        assert!(changed.contains("changed from 0.250"), "{changed}");
        let bad = p.observe(f32::NAN, [1920, 1080], [0, 0], "set_settings").expect("invalid");
        assert!(bad.contains("invalid") && bad.contains("(was 0.500)"), "{bad}");
        assert_eq!(p.observe(0.0, [1920, 1080], [0, 0], "again"), None);
    }

    #[test]
    fn present_no_vsync_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.present_no_vsync);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("Present_No_VSync").expect("known toggle, case-insensitive");
        assert!(enabled.present_no_vsync);
        assert_eq!(enabled.active_names(), vec!["present_no_vsync"]);
        let composed = PassToggles::parse("statics, present_no_vsync, no_floor_shadow_mega_batches").unwrap();
        assert!(composed.statics && composed.present_no_vsync && !composed.floor_shadow_mega_batches);
        assert!(PassToggles::parse("present_no_vsync nope").is_err());
    }

    #[test]
    fn no_particle_shadows_is_opt_in_and_composes() {
        let default = PassToggles::default();
        assert!(!default.no_particle_shadows);
        assert!(default.active_names().is_empty());
        let enabled = PassToggles::parse("No_Particle_Shadows").expect("known toggle, case-insensitive");
        assert!(enabled.no_particle_shadows);
        assert_eq!(enabled.active_names(), vec!["no_particle_shadows"]);
        // orthogonal: enabling it flips no other switch
        assert!(!enabled.fighters && !enabled.floor_shadow && !enabled.shadow_picture);
        assert!(enabled.floor_shadow_mega_batches);
        let composed = PassToggles::parse("fighters, no_particle_shadows").unwrap();
        assert!(composed.fighters && composed.no_particle_shadows);
        assert!(PassToggles::parse("no_particle_shadow").is_err());
    }
}

/// Mark a phase on an optional profiler (a no-op when there is none). A free function so the frame loop can mark
/// the renderer's field without borrowing the whole renderer (which would clash with the live `pipes` borrow).
/// (Round 21: the watchdog's phase is named here too — this free function is called on every
/// frame whether profiling is on or not, while `FrameProfiler::mark` only runs when the profiler
/// exists, so naming it in the method would leave the watchdog blind on a normal device run.
/// The tests use `mark_at`, so they stay side-effect-free.)
pub fn mark(profiler: &mut Option<FrameProfiler>, name: &'static str) {
    crate::watchdog::phase(name);
    if let Some(p) = profiler {
        p.mark(name);
    }
}

/// End a frame on an optional profiler: the report, when a window completed.
pub fn end_frame(profiler: &mut Option<FrameProfiler>) -> Option<String> {
    profiler.as_mut().and_then(FrameProfiler::end_frame)
}

/// The pixel difference between two frames, for the batching A/B (round 14).
#[derive(Debug, Clone, PartialEq)]
pub struct ImageDiff {
    pub pixels: usize,
    pub differing: usize,
    pub max_channel: u8,
    pub mean_abs: f64,
    pub first: Option<(u32, u32)>,
}
impl ImageDiff {
    pub fn summary(&self) -> String {
        format!("image diff: {} of {} pixels differ, max channel delta {}, mean {:.4}, first at {:?}", self.differing, self.pixels, self.max_channel, self.mean_abs, self.first)
    }
}

/// Compares two tightly packed RGBA8 images; a pixel "differs" when any channel is off by more than `tol`.
pub fn diff_rgba(a: &[u8], b: &[u8], width: u32, tol: u8) -> Result<ImageDiff, String> {
    if a.len() != b.len() {
        return Err(format!("sizes differ: {} vs {} bytes", a.len(), b.len()));
    }
    let w = width as usize;
    if w == 0 || a.len() & 3 != 0 || (a.len() / 4).checked_rem(w).unwrap_or(1) != 0 {
        return Err(format!("{} bytes is not a whole number of rows of {width} RGBA pixels", a.len()));
    }
    let (mut differing, mut max_channel, mut sum, mut first) = (0usize, 0u8, 0u64, None);
    for (i, (pa, pb)) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()).enumerate() {
        let mut worst = 0u8;
        for (x, y) in pa.iter().zip(pb) {
            let d = x.abs_diff(*y);
            worst = worst.max(d);
            sum += u64::from(d);
        }
        max_channel = max_channel.max(worst);
        if worst > tol {
            differing += 1;
            if first.is_none() {
                first = Some((u32::try_from(i % w).unwrap_or(u32::MAX), u32::try_from(i / w).unwrap_or(u32::MAX)));
            }
        }
    }
    let mean_abs = if a.is_empty() { 0.0 } else { sum as f64 / a.len() as f64 };
    Ok(ImageDiff { pixels: a.len() / 4, differing, max_channel, mean_abs, first })
}

/// The verdict of a batching A/B (round 20, from Claude's code reply #5): tolerance 0 only
/// means something if the harness itself is deterministic, so the A/B renders per-mesh
/// twice and compares those two first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbVerdict {
    /// Batched frame equals the per-mesh frame.
    Identical,
    /// Two per-mesh renders differ, so this A/B proves nothing (something moves between frames).
    HarnessNotDeterministic,
    /// The per-mesh renders agree and the batched one does not.
    BatchingChangesPixels,
    /// Zero differing pixels but no fewer draw calls: batching never engaged, so the diff proves nothing.
    /// (Round 21, from Claude's code reply #6: the 0-diff line is trivial when the batched render
    /// quietly used the per-mesh path — the call count is the check that it did not.)
    BatchingNotEngaged,
}

/// One batching A/B: the control (per-mesh rendered twice) and the batched comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct AbReport {
    pub verdict: AbVerdict,
    pub control: ImageDiff,
    pub batched: ImageDiff,
    /// x0, y0, x1, y1 (inclusive) around every pixel where batching changed the picture.
    pub bbox: Option<[u32; 4]>,
}

impl AbReport {
    pub fn summary(&self) -> String {
        format!("batch A/B {:?}: control (per-mesh twice) [{}]; batched [{}]; changed area {:?}", self.verdict, self.control.summary(), self.batched.summary(), self.bbox)
    }
}

/// Smallest box around every pixel where `a` and `b` differ by more than `tol`.
pub fn diff_bbox(a: &[u8], b: &[u8], width: u32, tol: u8) -> Option<[u32; 4]> {
    let w = width as usize;
    if w == 0 || a.len() != b.len() || a.len() & 3 != 0 {
        return None;
    }
    let mut bb: Option<[u32; 4]> = None;
    for (i, (pa, pb)) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).enumerate() {
        if pa.iter().zip(pb).any(|(x, y)| x.abs_diff(*y) > tol) {
            let x = u32::try_from(i % w).unwrap_or(u32::MAX);
            let y = u32::try_from(i / w).unwrap_or(u32::MAX);
            bb = Some(match bb {
                None => [x, y, x, y],
                Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            });
        }
    }
    bb
}

/// `per_mesh_1` and `per_mesh_2` are two renders of the same frame without batching; `batched` is the third.
pub fn ab_report(per_mesh_1: &[u8], per_mesh_2: &[u8], batched: &[u8], width: u32, tol: u8) -> Result<AbReport, String> {
    let control = diff_rgba(per_mesh_1, per_mesh_2, width, tol)?;
    let diff = diff_rgba(per_mesh_1, batched, width, tol)?;
    let verdict = if control.differing > 0 {
        AbVerdict::HarnessNotDeterministic
    } else if diff.differing == 0 {
        AbVerdict::Identical
    } else {
        AbVerdict::BatchingChangesPixels
    };
    let bbox = if diff.differing > 0 { diff_bbox(per_mesh_1, batched, width, tol) } else { None };
    Ok(AbReport { verdict, control, batched: diff, bbox })
}

/// One batching A/B with its draw-call counts (round 21, from Claude's code reply #6): the
/// pixel verdict plus whether batching actually drew fewer calls.
#[derive(Debug, Clone, PartialEq)]
pub struct AbCallsReport {
    pub verdict: AbVerdict,
    pub report: AbReport,
    pub calls_per_mesh: u32,
    pub calls_batched: u32,
}

impl AbCallsReport {
    pub fn summary(&self) -> String {
        format!("batch A/B {:?}: draw calls per-mesh {} -> batched {}; {}", self.verdict, self.calls_per_mesh, self.calls_batched, self.report.summary())
    }
}

/// `calls_*` are the draw-call counts of the per-mesh render and of the batched render of the same frame.
pub fn ab_report_with_calls(per_mesh_1: &[u8], per_mesh_2: &[u8], batched: &[u8], width: u32, tol: u8, calls_per_mesh: u32, calls_batched: u32) -> Result<AbCallsReport, String> {
    let report = ab_report(per_mesh_1, per_mesh_2, batched, width, tol)?;
    let verdict = match report.verdict {
        AbVerdict::Identical if calls_per_mesh > 0 && calls_batched >= calls_per_mesh => AbVerdict::BatchingNotEngaged,
        v => v,
    };

    Ok(AbCallsReport { verdict, report, calls_per_mesh, calls_batched })
}

/// Draw calls by pass, to see what a frame's call count is made of (round 21, from Claude's
/// code reply #6). The glow passes never counted in the overlay's `draw_calls` (pre-existing),
/// so `glow` is counted here even though it is not in `total` — `known()` can exceed it and
/// `other` saturates at 0; the per-pass sizes are still the diagnostic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallBreakdown {
    pub main_batches: u32,
    pub main_meshes: u32,
    pub strips: u32,
    pub floor_shadow_batches: u32,
    pub floor_shadow_meshes: u32,
    pub glow: u32,
    pub fighters: u32,
}

impl CallBreakdown {
    pub fn known(&self) -> u32 {
        [self.main_batches, self.main_meshes, self.strips, self.floor_shadow_batches, self.floor_shadow_meshes, self.glow, self.fighters].iter().fold(0u32, |a, b| a.saturating_add(*b))
    }

    /// `total` is the frame's own draw-call counter; whatever the counters here miss shows as "other".
    pub fn summary(&self, total: u32) -> String {
        format!(
            "calls {total}: main batches {} + meshes {}, strips {}, floor-shadow batches {} + meshes {}, glow {}, fighters {}, other {}",
            self.main_batches,
            self.main_meshes,
            self.strips,
            self.floor_shadow_batches,
            self.floor_shadow_meshes,
            self.glow,
            self.fighters,
            total.saturating_sub(self.known())
        )
    }
}

/// CPU a thread last ran on, from a `/proc/<pid>/task/<tid>/stat` line (field 39, "processor").
/// (Round 21, from Claude's code reply #6: the Bowl per-session lottery test.)
pub fn last_cpu_from_stat(stat: &str) -> Option<u32> {
    // the command name sits in parentheses and may itself hold spaces or ')': skip past the last one
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    // fields continue at 3 (state) after the ')', so field 39 is the 37th token
    rest.split_whitespace().nth(36)?.parse().ok()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn current_thread_cpu() -> Option<u32> {
    last_cpu_from_stat(&std::fs::read_to_string("/proc/thread-self/stat").ok()?)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn current_thread_cpu() -> Option<u32> {
    None
}

/// Catch-up statistics of the fixed-step loop (round 28, Claude reply #11 §4: the loop
/// amplifies every non-step millisecond by 1/(1 - c/s), where c is the per-step cost and s
/// the step budget — the round-27 Tag Brawl regression was c rising, not the write stall).
/// Time only the sim steps themselves, not the work around them: the profiler's `step` span
/// runs to the next mark, so it is an upper bound on c, not c.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct StepStats {
    pub frames: u32,
    pub steps: u32,
    pub capped: u32,
    pub step_us: u64,
}

impl StepStats {
    pub fn record(&mut self, steps: u32, cap: u32, step_us: u64) {
        self.frames += 1;
        self.steps += steps;
        if steps >= cap {
            self.capped += 1;
        }
        self.step_us += step_us;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Cost per step, how much of the step budget it uses, and what an extra ms of non-step frame time costs.
    pub fn summary(&self, step_ms: f64) -> Option<String> {
        if self.frames == 0 || self.steps == 0 || step_ms <= 0.0 {
            return None;
        }
        let per_step = self.step_us as f64 / 1000.0 / f64::from(self.steps);
        let util = per_step / step_ms;
        let amp = if util < 1.0 { format!("{:.2}", 1.0 / (1.0 - util)) } else { "unbounded (spiral)".to_owned() };
        Some(format!(
            "steps: {:.2} per frame, {per_step:.2} ms per step ({:.0}% of the {step_ms:.2} ms budget), {} of {} frames at the cap; each extra ms of non-step frame time costs {amp} ms",
            f64::from(self.steps) / f64::from(self.frames),
            util * 100.0,
            self.capped,
            self.frames
        ))
    }
}

/// What the animation's queue traffic did in a profile window (the renderer counts;
/// `take_write_counters` reads and resets). Round 29, Claude reply #12. Note the face
/// path also counts texture rects, and the counters are only read when `animate`
/// reports, so a face-only scene's rects accumulate into the next animate window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WriteCounters {
    pub direct: u64,
    pub queued: u64,
    pub queued_bytes: u64,
    pub texture_rects: u64,
    pub mip_rebuilds: u64,
    pub mip_levels: u64,
    pub spin_skipped: u64,
    pub bone_skipped: u64,
    pub bone_queued: u64,
    pub bone_direct: u64,
    /// GPU copies recorded for queued bone writes (0 on the direct default).
    pub bone_copies: u64,
    /// Ledger 105 probe window (zero unless `bone_write_probe` + profiler).
    pub bone_probe: BoneProbe,
    /// Ledger 106 probe window (zero unless `texture_upload_probe` + profiler).
    pub texture_probe: TextureUploadCounters,
    /// Ledger 107 probe window (zero unless `submit_probe` + profiler).
    pub submit_probe: SubmitCounters,
    /// Ledger 108 probe window (zero unless `finish_probe` + profiler).
    pub finish_probe: FinishCounters,
    /// Ledger 109 probe window (zero unless `present_probe` + profiler).
    pub present_probe: PresentAcquireCounters,
    /// Ledger 111 probe window (zero unless `timestamp_probe` + profiler).
    pub timestamp_probe: TimestampReadbackCounters,
    /// Ledger 112 probe window (zero unless `bind_group_create_probe` + profiler).
    pub bind_group_create_probe: BindGroupCreateCounters,
    /// Ledger 113 probe window (reported only with `pipeline_probe`;
    /// the first window holds the constructor compile cost).
    pub pipeline_probe: PipelineCounters,
    /// Ledger 114 probe window (reported only with
    /// `shader_module_probe`; first window holds constructor cost).
    pub shader_module_probe: ShaderModuleCounters,
}

impl WriteCounters {
    pub fn summary(&self, frames: u32) -> String {
        let n = f64::from(frames.max(1));
        let per = |x: u64| x as f64 / n;
        let mut base = format!(
            "queue writes per frame: {:.1} direct buffer + {:.1} queued ({:.1} KB) + {:.1} texture rects, {:.1} mip rebuilds ({:.1} levels); {:.1} unchanged spin matrices skipped; bones {:.1} skipped + {:.1} queued + {:.1} direct + {:.1} copies",
            per(self.direct),
            per(self.queued),
            per(self.queued_bytes) / 1024.0,
            per(self.texture_rects),
            per(self.mip_rebuilds),
            per(self.mip_levels),
            per(self.spin_skipped),
            per(self.bone_skipped),
            per(self.bone_queued),
            per(self.bone_direct),
            per(self.bone_copies)
        );
        if let Some(probe) = self.bone_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.texture_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.submit_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.finish_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.present_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.timestamp_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.bind_group_create_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.pipeline_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        if let Some(probe) = self.shader_module_probe.summary(frames) {
            base.push_str("; ");
            base.push_str(&probe);
        }
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_upload_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.texture_upload_probe);
        assert!(!default.active_names().contains(&"texture_upload_probe"));
        let parsed = PassToggles::parse("texture_upload_probe,bone_write_probe").expect("known toggles");
        assert!(parsed.texture_upload_probe && parsed.bone_write_probe);
        assert!(PassToggles::parse("texture_upload_probe_typo").is_err());
        let mut c = TextureUploadCounters::default();
        assert!(c.summary(10).is_none());
        c.record(1024, 32, 32, 100);
        c.record(2048, 64, 16, 300);
        assert_eq!((c.uploads, c.bytes, c.max_bytes, c.max_width, c.max_height, c.total_us, c.max_us), (2, 3072, 2048, 64, 32, 400, 300));
        let s = c.summary(2).expect("uploads recorded");
        assert!(s.contains("1.00 uploads"), "{s}");
        assert!(s.contains("64x32 max"), "{s}");
        let mut z = TextureUploadCounters { uploads: u64::MAX, bytes: u64::MAX, total_us: u64::MAX, ..Default::default() };
        z.record(10, 1, 1, 5);
        assert_eq!((z.uploads, z.bytes, z.total_us), (u64::MAX, u64::MAX, u64::MAX));
    }

    #[test]
    fn submit_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.submit_probe);
        assert!(!default.active_names().contains(&"submit_probe"));
        let parsed = PassToggles::parse("submit_probe,texture_upload_probe").expect("known toggles");
        assert!(parsed.submit_probe && parsed.texture_upload_probe);
        assert!(PassToggles::parse("submit_probe_typo").is_err());
        let mut c = SubmitCounters::default();
        assert!(c.summary(10).is_none());
        c.record(1, 1000);
        c.record(0, 3000);
        assert_eq!((c.submits, c.command_buffers, c.empty_submits, c.total_us, c.max_us), (2, 1, 1, 4000, 3000));
        let s = c.summary(2).expect("submits recorded");
        assert!(s.contains("1.00 submits (0.50 command buffers, 0.50 empty)"), "{s}");
        assert!(s.contains("avg 2000.0 us max 3000 us"), "{s}");
        let mut z = SubmitCounters { submits: u64::MAX, command_buffers: u64::MAX, total_us: u64::MAX, ..Default::default() };
        z.record(1, 5);
        assert_eq!((z.submits, z.command_buffers, z.total_us), (u64::MAX, u64::MAX, u64::MAX));
    }

    #[test]
    fn finish_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.finish_probe);
        assert!(!default.active_names().contains(&"finish_probe"));
        let parsed = PassToggles::parse("finish_probe,submit_probe").expect("known toggles");
        assert!(parsed.finish_probe && parsed.submit_probe);
        assert!(PassToggles::parse("finish_probe_typo").is_err());
        let mut c = FinishCounters::default();
        assert!(c.summary(10).is_none());
        c.record(1000);
        c.record(3000);
        c.record(500);
        assert_eq!((c.finishes, c.total_us, c.max_us), (3, 4500, 3000));
        let s = c.summary(3).expect("finishes recorded");
        assert!(s.contains("1.00 finishes"), "{s}");
        assert!(s.contains("avg 1500.0 us max 3000 us"), "{s}");
        assert!(c.summary(0).expect("zero frames still reports").contains("3.00 finishes"));
        let mut z = FinishCounters { finishes: u64::MAX, total_us: u64::MAX, max_us: 0 };
        z.record(5);
        assert_eq!((z.finishes, z.total_us), (u64::MAX, u64::MAX));
    }

    #[test]
    fn present_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.present_probe);
        assert!(!default.active_names().contains(&"present_probe"));
        let parsed = PassToggles::parse("present_probe,finish_probe").expect("known toggles");
        assert!(parsed.present_probe && parsed.finish_probe);
        assert!(PassToggles::parse("present_probe_typo").is_err());
        let mut c = PresentAcquireCounters::default();
        assert!(c.summary(10).is_none());
        c.record_acquire(500);
        c.record_acquire(2500);
        c.record_acquire(700);
        c.record_present(200);
        c.record_present(300);
        assert_eq!((c.acquire_calls, c.acquire_total_us, c.acquire_max_us, c.acquire_min_us, c.acquire_max_jump_us, c.acquire_stalls, c.acquire_stall_total_us), (3, 3700, 2500, 500, 2000, 1, 2500));
        assert_eq!((c.present_calls, c.present_total_us, c.present_min_us, c.present_max_jump_us, c.present_stalls), (2, 500, 200, 100, 0));
        let s = c.summary(1).expect("recorded");
        assert!(s.contains("present-probe per frame: acquire 3.00 calls avg 1233.3 us max 2500 min 500 jump 2000 (1 stalls >= 2000 us, 2.50 ms), 3.70 ms/frame"), "{s}");
        assert!(s.contains("present 2.00 calls"), "{s}");
        let mut z = PresentAcquireCounters { acquire_calls: u64::MAX, acquire_total_us: u64::MAX, ..Default::default() };
        z.record_acquire(5);
        assert_eq!((z.acquire_calls, z.acquire_total_us), (u64::MAX, u64::MAX));
    }

    #[test]
    fn timestamp_probe_is_opt_in_tick_math_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.timestamp_probe);
        assert!(!default.active_names().contains(&"timestamp_probe"));
        let parsed = PassToggles::parse("timestamp_probe,cpu_poll_probe").expect("known toggles");
        assert!(parsed.timestamp_probe && parsed.cpu_poll_probe);
        assert!(PassToggles::parse("timestamp_probe_typo").is_err());
        // Tick math (flagged in DeepSeek's reply): period is ns/tick.
        assert!((timestamp_ticks_to_ms(0, 400, 2.5) - 0.001).abs() < 1e-12);
        assert!((timestamp_ticks_to_ms(0, 400_000, 2.5) - 1.0).abs() < 1e-12);
        assert!((timestamp_ticks_to_ms(0, 800_000, 2.5) - 2.0).abs() < 1e-12);
        assert_eq!(timestamp_ticks_to_ms(800_000, 0, 2.5), 0.0);
        assert_eq!(timestamp_ticks_to_ms(0, 400_000, f64::NAN), 0.0);
        assert_eq!(timestamp_ticks_to_ms(0, 400_000, 0.0), 0.0);
        let mut c = TimestampReadbackCounters::default();
        assert!(c.summary(10).is_none());
        c.record_encode(15, 100);
        c.record_map(300);
        c.record_encode(10, 200);
        c.record_map(100);
        assert_eq!((c.readbacks, c.passes, c.encode_total_us, c.encode_max_us, c.map_total_us, c.map_max_us), (2, 25, 300, 200, 400, 300));
        let s = c.summary(2).expect("readbacks recorded");
        assert!(s.contains("timestamp-probe per frame: 1.00 readbacks (12.5 passes)"), "{s}");
        assert!(s.contains("encode avg 150.0 us max 200 us, map+poll avg 200.0 us max 300 us, 0.35 ms/frame"), "{s}");
        let mut z = TimestampReadbackCounters { readbacks: u64::MAX, passes: u64::MAX, encode_total_us: u64::MAX, map_total_us: u64::MAX, ..Default::default() };
        z.record_encode(15, 5);
        z.record_map(5);
        assert_eq!((z.readbacks, z.passes, z.encode_total_us, z.map_total_us), (u64::MAX, u64::MAX, u64::MAX, u64::MAX));
    }

    #[test]
    fn cpu_poll_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.cpu_poll_probe);
        assert!(!default.active_names().contains(&"cpu_poll_probe"));
        let parsed = PassToggles::parse("cpu_poll_probe,present_probe").expect("known toggles");
        assert!(parsed.cpu_poll_probe && parsed.present_probe);
        assert!(PassToggles::parse("cpu_poll_probe_typo").is_err());
        let mut c = CpuPollCounters::default();
        assert!(c.summary(0).contains("0.0 polls (0.0 hits + 0.0 misses)"));
        c.record(true, 10);
        c.record(false, 30);
        assert_eq!((c.polls, c.hits, c.misses, c.total_us, c.max_us), (2, 1, 1, 40, 30));
        let s = c.summary(2);
        assert!(s.contains("1.0 polls (0.5 hits + 0.5 misses)"), "{s}");
        assert!(s.contains("avg 20.0 us max 30 us per poll, 20.0 us/frame"), "{s}");
        c.reset();
        assert_eq!(c, CpuPollCounters::default());
        let mut z = CpuPollCounters { polls: u64::MAX, hits: u64::MAX, total_us: u64::MAX, ..Default::default() };
        z.record(true, 5);
        assert_eq!((z.polls, z.hits, z.total_us), (u64::MAX, u64::MAX, u64::MAX));
    }

    #[test]
    fn profiler_cpu_poll_probe_reports_once_per_window_then_resets() {
        let mut p = FrameProfiler::new(1);
        assert!(!p.poll_probe());
        p.mark_at("a", 0);
        let report = p.end_frame_at(1000).expect("window");
        assert!(!report.contains("cpu-poll-probe"), "{report}");
        assert_eq!(p.poll_counters, CpuPollCounters::default());

        p.set_poll_probe(true);
        assert!(p.poll_probe());
        p.mark_at("a", 0);
        let report = p.end_frame_at(1000).expect("window");
        // On wasm the timing is stubbed out, so no poll is recorded;
        // the line still proves the probe window ran.
        #[cfg(not(target_arch = "wasm32"))]
        assert!(report.contains("cpu-poll-probe per frame: 1.0 polls"), "{report}");
        #[cfg(target_arch = "wasm32")]
        assert!(report.contains("cpu-poll-probe per frame: 0.0 polls"), "{report}");
        assert_eq!(p.poll_counters, CpuPollCounters::default());

        p.set_poll_probe(false);
        p.mark_at("a", 0);
        let report = p.end_frame_at(1000).expect("window");
        assert!(!report.contains("cpu-poll-probe"), "{report}");
        assert_eq!(p.poll_counters, CpuPollCounters::default());
    }

    #[test]
    fn profiler_averages_and_reports_every_n_frames() {
        let mut p = FrameProfiler::new(2);
        let mut report = String::new();
        for _ in 0..2 {
            p.mark_at("a", 0);
            p.mark_at("b", 1000);
            if let Some(r) = p.end_frame_at(3000) {
                report = r;
            }
        }
        assert!(report.contains("a: avg 1.00 ms max 1.00 ms"), "{report}");
        assert!(report.contains("b: avg 2.00 ms max 2.00 ms"), "{report}");
        assert!(report.contains("frame: avg 3.00 ms"), "{report}");
    }

    #[test]
    fn no_shadow_cell_cull_toggle_is_off_by_default_and_parses() {
        assert!(!PassToggles::default().no_shadow_cell_cull);
        let t = PassToggles::parse("no_shadow_cell_cull,no_shadow_cull").unwrap();
        assert!(t.no_shadow_cell_cull && t.no_shadow_cull);
        assert_eq!(t.active_names(), ["no_shadow_cull", "no_shadow_cell_cull"]);
    }

    #[test]
    fn ordered_toggle_is_off_by_default_and_parses() {
        assert!(!PassToggles::default().ordered);
        assert!(PassToggles::parse("ordered").unwrap().ordered);
        // Round 39: direct bone writes are the default; the queue is opt-in.
        assert!(PassToggles::default().bone_per_mesh);
        assert!(!PassToggles::parse("no_bone_per_mesh").unwrap().bone_per_mesh);
        assert!(PassToggles::parse("no_bone_per_mesh bone_per_mesh").unwrap().bone_per_mesh);
        assert_eq!(PassToggles::parse("no_bone_per_mesh").unwrap().active_names(), ["no_bone_per_mesh"]);
        let t = PassToggles::parse("ordered,no_cull").unwrap();
        assert!(t.ordered && t.no_cull);
        assert_eq!(t.active_names(), ["no_cull", "ordered"]);
    }

    #[test]
    fn toggles_parse_words_and_reject_unknown() {
        assert_eq!(PassToggles::parse("statics, GLOW").map(|t| (t.statics, t.glow, t.strips)), Ok((true, true, false)));
        assert!(PassToggles::parse("statics,bogus").is_err());
        assert_eq!(PassToggles::parse(""), Ok(PassToggles::default()));
    }

    #[test]
    fn step_stats_report_cost_utilisation_and_amplification() {
        let mut s = StepStats::default();
        s.record(4, 10, 40_000);
        let text = s.summary(16.0).unwrap_or_default();
        assert!(text.contains("10.00 ms per step") && text.contains("62%") && text.contains("2.67"), "{text}");
        s.record(10, 10, 200_000); // 14 steps, 240 ms: 17.14 ms per step, over the budget
        assert!(s.summary(16.0).unwrap_or_default().contains("unbounded"));
        assert_eq!(s.capped, 1);
        assert!(StepStats::default().summary(16.0).is_none());
    }

    #[test]
    fn the_new_toggle_words_parse() {
        let t = PassToggles::parse("sky_per_mesh, write_probe no_cell_cull no_strip_cell_cull").unwrap_or_default();
        assert!(t.sky_per_mesh && t.write_probe && t.no_cell_cull && t.no_strip_cell_cull && !t.statics && !t.no_cull);
    }

    #[test]
    fn diff_rgba_counts_and_locates_differences() {
        let a = vec![10u8; 4 * 4 * 2]; // 4x2
        let mut b = a.clone();
        assert_eq!(diff_rgba(&a, &b, 4, 0).map(|d| d.differing), Ok(0));
        b[4 * 5 + 1] = 13; // pixel index 5 = (1, 1), green +3
        let d = diff_rgba(&a, &b, 4, 0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((d.differing, d.max_channel, d.first), (1, 3, Some((1, 1))));
        assert_eq!(diff_rgba(&a, &b, 4, 3).map(|d| d.differing), Ok(0)); // within tolerance
        assert!(d.summary().contains("1 of 8 pixels"));
    }

    #[test]
    fn diff_rgba_rejects_bad_shapes() {
        assert!(diff_rgba(&[0; 8], &[0; 4], 1, 0).is_err());
        assert!(diff_rgba(&[0; 6], &[0; 6], 1, 0).is_err());
        assert!(diff_rgba(&[0; 12], &[0; 12], 2, 0).is_err()); // 3 pixels, width 2
        assert!(diff_rgba(&[0; 4], &[0; 4], 0, 0).is_err());
    }

    #[test]
    fn ab_report_tells_apart_the_three_outcomes() {
        let a = vec![10u8; 4 * 4 * 4]; // 4x4
        let mut moved = a.clone();
        moved[4 * 5] = 99; // pixel (1, 1)
        let same = ab_report(&a, &a, &a, 4, 0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((same.verdict, same.bbox), (AbVerdict::Identical, None));
        let changed = ab_report(&a, &a, &moved, 4, 0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((changed.verdict, changed.bbox), (AbVerdict::BatchingChangesPixels, Some([1, 1, 1, 1])));
        let flaky = ab_report(&a, &moved, &a, 4, 0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(flaky.verdict, AbVerdict::HarnessNotDeterministic);
        assert!(flaky.summary().contains("HarnessNotDeterministic"));
        assert!(ab_report(&a, &a, &a[..8], 4, 0).is_err());
    }

    #[test]
    fn diff_bbox_spans_all_differences() {
        let a = vec![0u8; 4 * 4 * 3]; // 4x3
        let mut b = a.clone();
        b[0] = 5; // (0, 0)
        b[4 * (2 * 4 + 3)] = 5; // (3, 2)
        assert_eq!(diff_bbox(&a, &b, 4, 0), Some([0, 0, 3, 2]));
        assert_eq!(diff_bbox(&a, &b, 4, 5), None);
        assert_eq!(diff_bbox(&a, &b[..4], 4, 0), None);
    }

    #[test]
    fn identical_pixels_with_no_fewer_calls_means_batching_was_not_engaged() {
        let a = vec![1u8; 16]; // 2x2
        let go = |pm, b| ab_report_with_calls(&a, &a, &a, 2, 0, pm, b).map(|r| r.verdict);
        assert_eq!(go(100, 100), Ok(AbVerdict::BatchingNotEngaged));
        assert_eq!(go(100, 7), Ok(AbVerdict::Identical));
        assert_eq!(go(0, 0), Ok(AbVerdict::Identical)); // nothing visible: not a failure of batching
    }

    #[test]
    fn call_breakdown_reports_what_it_did_not_count_as_other() {
        let c = CallBreakdown { main_meshes: 5, strips: 3, ..Default::default() };
        assert_eq!(c.known(), 8);
        assert!(c.summary(10).contains("other 2"));
        assert!(c.summary(4).contains("other 0")); // never underflows
    }

    #[test]
    fn last_cpu_is_field_39_even_with_odd_command_names() {
        let line = |comm: &str| {
            let mut s = format!("4242 ({comm}) S");
            for n in 4..=52 {
                let _ = write!(s, " {}", if n == 39 { 7 } else { n });
            }
            s
        };
        assert_eq!(last_cpu_from_stat(&line("kumite main")), Some(7));
        assert_eq!(last_cpu_from_stat(&line("a) b (c")), Some(7));
        assert_eq!(last_cpu_from_stat("garbage"), None);
        assert_eq!(last_cpu_from_stat("1 (x) S 1 2"), None);
    }

    #[test]
    fn bind_group_create_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.bind_group_create_probe);
        assert!(!default.active_names().contains(&"bind_group_create_probe"));
        let parsed = PassToggles::parse("bind_group_create_probe,timestamp_probe").expect("known toggles");
        assert!(parsed.bind_group_create_probe && parsed.timestamp_probe);
        assert!(PassToggles::parse("bind_group_create_probe_typo").is_err());
        let mut c = BindGroupCreateCounters::default();
        assert!(c.summary(10).is_none());
        c.record(100);
        c.record(300);
        let s = c.summary(10).expect("summary");
        assert!(s.contains("0.20 creates, avg 200.0 us max 300 us, 0.04 ms/frame"), "{s}");
    }

    #[test]
    fn pipeline_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.pipeline_probe);
        assert!(!default.active_names().contains(&"pipeline_probe"));
        let parsed = PassToggles::parse("pipeline_probe,bind_group_create_probe").expect("known toggles");
        assert!(parsed.pipeline_probe && parsed.bind_group_create_probe);
        assert!(PassToggles::parse("pipeline_probe_typo").is_err());
        let mut c = PipelineCounters::default();
        assert!(c.summary(10).is_none());
        c.record(100, "blit");
        c.record(900, "skinned");
        c.record(900, "static");
        assert_eq!((c.attempts, c.total_us, c.max_us, c.max_label), (3, 1900, 900, "skinned"));
        let s = c.summary(10).expect("summary");
        assert!(s.contains("3 attempts, avg 633.3 us max 900 us (skinned), total 1.90 ms, 0.19 ms/frame"), "{s}");
        let mut z = PipelineCounters { attempts: u64::MAX, total_us: u64::MAX, max_us: 0, max_label: "" };
        z.record(5, "reload");
        assert_eq!((z.attempts, z.total_us, z.max_label), (u64::MAX, u64::MAX, "reload"));
    }

    #[test]
    fn shader_module_probe_is_opt_in_and_aggregates() {
        let default = PassToggles::default();
        assert!(!default.shader_module_probe);
        assert!(!default.active_names().contains(&"shader_module_probe"));
        let parsed = PassToggles::parse("shader_module_probe,pipeline_probe").expect("known toggles");
        assert!(parsed.shader_module_probe && parsed.pipeline_probe);
        assert!(PassToggles::parse("shader_module_probe_typo").is_err());
        let mut c = ShaderModuleCounters::default();
        assert!(c.summary(10).is_none());
        c.record(100, "blit", 1024);
        c.record(900, "openkumite", 102_400);
        c.record(900, "blit", 2048);
        assert_eq!((c.creates, c.total_us, c.max_us, c.max_label, c.total_bytes, c.max_bytes), (3, 1900, 900, "openkumite", 105_472, 102_400));
        let s = c.summary(10).expect("summary");
        assert!(s.contains("3 creates (103.0 KB source), avg 633.3 us max 900 us (openkumite 100.0 KB), total 1.90 ms, 0.19 ms/frame"), "{s}");
        let mut z = ShaderModuleCounters { creates: u64::MAX, total_us: u64::MAX, total_bytes: u64::MAX, ..Default::default() };
        z.record(5, "blit", 10);
        assert_eq!((z.creates, z.total_us, z.total_bytes, z.max_label), (u64::MAX, u64::MAX, u64::MAX, "blit"));
    }

    #[test]
    fn write_counters_report_per_frame_averages() {
        let c = WriteCounters {
            direct: 20,
            queued: 100,
            queued_bytes: 20_480,
            texture_rects: 10,
            mip_rebuilds: 5,
            mip_levels: 40,
            spin_skipped: 30,
            bone_skipped: 40,
            bone_queued: 50,
            bone_direct: 10,
            bone_copies: 20,
            bone_probe: BoneProbe { writes: 20, bytes: 20_480, queued: 10, direct: 10, total_us: 400, max_us: 50 },
            texture_probe: TextureUploadCounters { uploads: 10, bytes: 10_240, max_bytes: 4096, max_width: 64, max_height: 64, total_us: 500, max_us: 100 },
            submit_probe: SubmitCounters { submits: 10, command_buffers: 10, empty_submits: 0, total_us: 2000, max_us: 400 },
            finish_probe: FinishCounters { finishes: 10, total_us: 1000, max_us: 200 },
            present_probe: PresentAcquireCounters {
                acquire_calls: 10,
                acquire_total_us: 5000,
                acquire_max_us: 900,
                acquire_min_us: 100,
                present_calls: 10,
                present_total_us: 1000,
                present_max_us: 200,
                present_min_us: 50,
                ..Default::default()
            },
            timestamp_probe: TimestampReadbackCounters { readbacks: 10, passes: 150, encode_total_us: 1000, encode_max_us: 200, map_total_us: 2000, map_max_us: 400 },
            bind_group_create_probe: BindGroupCreateCounters { creates: 10, total_us: 1000, max_us: 200 },
            pipeline_probe: PipelineCounters { attempts: 10, total_us: 5000, max_us: 900, max_label: "skinned" },
            shader_module_probe: ShaderModuleCounters { creates: 2, total_us: 4000, max_us: 3900, max_label: "openkumite", total_bytes: 105_472, max_bytes: 102_400 },
        };
        let s = c.summary(10);
        assert!(
            s.contains("2.0 direct buffer + 10.0 queued (2.0 KB) + 1.0 texture rects, 0.5 mip rebuilds (4.0 levels); 3.0 unchanged spin matrices skipped; bones 4.0 skipped + 5.0 queued + 1.0 direct + 2.0 copies"),
            "{s}"
        );
        assert!(s.contains("bone-write-probe per frame: 2.0 writes (1.0 direct + 1.0 queued)"), "{s}");
        assert!(s.contains("texture-upload-probe per frame: 1.00 uploads"), "{s}");
        assert!(s.contains("submit-probe per frame: 1.00 submits"), "{s}");
        assert!(s.contains("finish-probe per frame: 1.00 finishes"), "{s}");
        assert!(s.contains("present-probe per frame: acquire 1.00 calls"), "{s}");
        assert!(s.contains("timestamp-probe per frame: 1.00 readbacks (15.0 passes)"), "{s}");
        assert!(s.contains("bind-group-create-probe per frame: 1.00 creates"), "{s}");
        assert!(s.contains("pipeline-probe: 10 attempts, avg 500.0 us max 900 us (skinned), total 5.00 ms"), "{s}");
        assert!(s.contains("shader-module-probe: 2 creates (103.0 KB source), avg 2000.0 us max 3900 us (openkumite 100.0 KB), total 4.00 ms"), "{s}");
        assert!(WriteCounters::default().summary(0).contains("0.0 direct"));
    }

    #[test]
    fn the_animation_toggle_words_parse() {
        let t = PassToggles::parse("anim_per_mesh, mips_each no_shadow_cull").unwrap_or_default();
        assert!(t.anim_per_mesh && t.mips_each && t.no_shadow_cull && !t.statics);
        assert_eq!(t.active_names(), ["anim_per_mesh", "mips_each", "no_shadow_cull"]);
        assert!(PassToggles::default().active_names().is_empty());
    }
}
