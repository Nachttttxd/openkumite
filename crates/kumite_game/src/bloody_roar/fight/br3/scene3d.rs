//! The PS2 game's 3D (engine addition): its models' objects and their pose, its camera and projection, ported from
//! the program's EE and VU0 code (the VU0 macro and micro programs rewritten as plain f32 arithmetic); the frame's
//! models then drawn by the engine from the game's matrices (`Draw3d`).
//!
//! State: in the RAM (the objects in the pool, the camera at `VIEW` / `VIEW_PROJECTION`, the projection's
//! parameters at `PROJECTION`)
//!
//! Matrices are 4 × 4 f32 rows, row vectors (p' = p M). `mul(out, a, b)` is the game's 0x16f2c4: out = b × a.
//!
//! A model object (0x16df58, 0x16e0a0): +0 state, +4 its link in the objects' list, +0x10 the set, +0x14 its parts
//! (0xb0 each: +0 flags, +0x10 its local matrix, +0x50 translation, +0x60 scale, +0x70 rotation (direction + twist),
//! +0x90 its bone's origin, +0xa0 its bone's rotation as a quaternion), +0x18 extra bones (0x70 each), +0x1c its
//! matrices (one per part or bone, then one per skin entry), +0x20 the matrices the drawing uses (a second copy,
//! 0x16e0a0's), +0x24 an extra matrix applied last (root), +0x30 / +0x70 the object's two matrices.

use super::heap;
use super::ram::Ram;
use super::Machine;

/// The camera: its view matrix (0x1f4550), view × projection (0x1f4590), the second camera's (0x1f45d0), the
/// projection matrix (0x1f4480) and its parameters (0x1f4450: screen distance, x / y aspect, centre x / y, z min /
/// max, near / far), the field of view (0x1f41bc, the game's angle), the screen's width.
pub const VIEW: u32 = 0x001f_4550;
pub const VIEW_PROJECTION: u32 = 0x001f_4590;
const SECOND_VIEW_PROJECTION: u32 = 0x001f_45d0;
const PROJECTION_MATRIX: u32 = 0x001f_4480;
const PROJECTION: u32 = 0x001f_4450;
const FIELD_OF_VIEW: u32 = 0x001f_41bc;
const SCREEN_SIZE: u32 = 0x001f_41b0;
const SCREEN_CENTRE: u32 = 0x001f_41b4;
/// The 3D's switch (immediate draws only when set).
const THREE_D_ON: u32 = 0x001f_427c;
/// The models' objects' list: [count, the head (1, next, prev)].
const OBJECTS: u32 = 0x001f_6ce0;
/// The part defaults (translation 0, scale 1, rotation +Y), the quaternion's next-axis table.
const PART_DEFAULTS: u32 = 0x001f_6cf0;
const NEXT_AXIS: [usize; 3] = [1, 2, 0];
/// The degrees → game angle factor, the slerp's limits.
const ANGLE_PER_DEGREE: u32 = 0x0020_c118;
const SLERP_EPS: u32 = 0x0020_c11c;

pub type M4 = [[f32; 4]; 4];
pub const IDENTITY: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

fn m4(ram: &Ram, a: u32) -> M4 {
    std::array::from_fn(|r| std::array::from_fn(|c| ram.rf32(a + 16 * r as u32 + 4 * c as u32)))
}

fn put_m4(ram: &mut Ram, a: u32, m: &M4) {
    for (r, row) in m.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            ram.wf32(a + 16 * r as u32 + 4 * c as u32, *v);
        }
    }
}

fn v4(ram: &Ram, a: u32) -> [f32; 4] {
    std::array::from_fn(|k| ram.rf32(a + 4 * k as u32))
}

fn put_v4(ram: &mut Ram, a: u32, v: [f32; 4]) {
    for (k, x) in v.iter().enumerate() {
        ram.wf32(a + 4 * k as u32, *x);
    }
}

/// a × b (row vectors: the rows of a combine b's rows).
pub fn mat_mul(a: &M4, b: &M4) -> M4 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The VU's reciprocal square root: a division by zero gives the largest float (the VU has no infinity), so a zero
/// vector normalised stays zero.
fn rsqrt(x: f32) -> f32 {
    if x == 0.0 {
        f32::MAX
    } else {
        1.0 / x.sqrt()
    }
}

impl Machine {
    /// The game's sine table at index `i` (65536 a turn, 4 per entry).
    fn sine_at(&self, i: u32) -> f32 {
        let t = self.ram.r32(super::sprite::SINE_TABLE);
        self.ram.rf32(t + 4 * (i & 0x3fff))
    }

    /// The rotation of a part (0x16ea48): +Y swung onto `v`'s direction, then turned by `v.w` degrees about +Y
    /// (0x16e9c4).
    fn rotation(&self, v: [f32; 4]) -> M4 {
        let mut m = IDENTITY;
        let q = rsqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
        let (dx, dy, dz) = (v[0] * q, v[1] * q, v[2] * q);
        m[1] = [dx, dy, dz, 0.0];
        let (zz, xx) = (dz * dz, dx * dx);
        let s = zz + xx;
        if s != 0.0 {
            let k = (1.0 - dy) / s;
            m[0][0] = zz * k + dy;
            m[0][1] = -dx;
            let t = -dz * dx * k;
            m[0][2] = t;
            m[2][0] = t;
            m[2][1] = -dz;
            m[2][2] = xx * k + dy;
        }
        if v[3] != 0.0 {
            let angle = (v[3] * self.ram.rf32(ANGLE_PER_DEGREE)) as i32;
            let i = (angle.wrapping_add(2) >> 2) as u32;
            let (c, s) = (self.sine_at(i.wrapping_add(0x1000)), self.sine_at(i));
            let mut r = IDENTITY;
            r[0][0] = c;
            r[0][2] = -s;
            r[2][0] = s;
            r[2][2] = c;
            m = mat_mul(&r, &m);
        }
        m
    }

    /// A part's local matrix: its rotation, its rows scaled, its translation added (0x16eb68's start for a part).
    fn part_local(&mut self, p: u32) -> M4 {
        let mut l = self.rotation(v4(&self.ram, p + 0x70));
        let s = v4(&self.ram, p + 0x60);
        for (r, k) in s.iter().take(3).enumerate() {
            for c in 0..4 {
                l[r][c] *= k;
            }
        }
        let t = v4(&self.ram, p + 0x50);
        for k in 0..3 {
            l[3][k] += t[k];
        }
        put_m4(&mut self.ram, p + 0x10, &l);
        l
    }

    /// The model object's pose (0x16eb68): its matrices from its parts (and bones, then skin entries).
    pub fn pose(&mut self, o: u32) {
        let set = self.ram.r32(o + 0x10);
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if model == 0 {
            return;
        }
        let parts = self.ram.r32(o + 0x14);
        let mats = self.ram.r32(o + 0x1c);
        let object = mat_mul(&m4(&self.ram, o + 0x70), &m4(&self.ram, o + 0x30));
        let bones = self.ram.r32(model + 0x1c);
        if bones == 0 {
            let tparts = self.ram.r32(model + 8);
            for i in 0..self.ram.r32(model + 0xc) {
                let p = parts + 0xb0 * i;
                let l = self.part_local(p);
                let tmp = mat_mul(&l, &object);
                let out = mat_mul(&tmp, &m4(&self.ram, tparts + 0x80 * i + 0x10));
                put_m4(&mut self.ram, mats + 0x40 * i, &out);
            }
            return;
        }
        let tbones = self.ram.r32(model + 0x18);
        for i in 0..bones {
            let b = tbones + 0x90 * i;
            let index = self.ram.r32(b + 4);
            let parent = self.ram.r32(b + 8);
            let p = parts + 0xb0 * index;
            let out = mats + 0x40 * i;
            let flags = self.ram.r32(p);
            if index.wrapping_add(parent) != 0 {
                if flags & 0x40 != 0 {
                    // the aimed rotation: the local matrix from identity turned to face along +0x70 (0x16e888),
                    // its rows scaled by +0x60 (0x16e968), the translation +0x50 added to row 3's xyz; then as below
                    // (computed whatever the flag 2)
                    let lm = p + 0x10;
                    put_m4(&mut self.ram, lm, &[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
                    self.f_16e888(lm, lm, p + 0x70);
                    self.f_16e968(lm, lm, p + 0x60);
                    let t = v4(&self.ram, p + 0x50);
                    let mut r3 = v4(&self.ram, lm + 0x30);
                    for k in 0..3 {
                        r3[k] += t[k];
                    }
                    put_v4(&mut self.ram, lm + 0x30, r3);
                    let l = m4(&self.ram, lm);
                    let tmp = mat_mul(&l, &m4(&self.ram, b + 0x10));
                    let world = mat_mul(&tmp, &m4(&self.ram, mats + 0x40 * parent));
                    put_m4(&mut self.ram, out, &world);
                } else if flags & 2 == 0 {
                    let l = self.part_local(p);
                    let tmp = mat_mul(&l, &m4(&self.ram, b + 0x10));
                    let world = mat_mul(&tmp, &m4(&self.ram, mats + 0x40 * parent));
                    put_m4(&mut self.ram, out, &world);
                }
                // the bone's origin: its bind translation in the parent's frame
                let pm = m4(&self.ram, mats + 0x40 * parent);
                let t = v4(&self.ram, b + 0x40);
                let o4: [f32; 4] = std::array::from_fn(|c| (0..4).map(|k| t[k] * pm[k][c]).sum());
                put_v4(&mut self.ram, p + 0x90, o4);
                let q = quat_of(&m4(&self.ram, out));
                put_v4(&mut self.ram, p + 0xa0, q);
                self.ram.w32(p, flags & !2);
            } else {
                if flags & 4 == 0 {
                    let l = self.part_local(p);
                    let tmp = mat_mul(&l, &object);
                    let mut world = mat_mul(&tmp, &m4(&self.ram, b + 0x10));
                    let extra = self.ram.r32(o + 0x24);
                    if extra != 0 {
                        world = mat_mul(&world, &m4(&self.ram, extra));
                    }
                    put_m4(&mut self.ram, out, &world);
                }
                let w = m4(&self.ram, out);
                put_v4(&mut self.ram, p + 0x90, w[3]);
                let q = quat_of(&w);
                put_v4(&mut self.ram, p + 0xa0, q);
                self.ram.w32(p, flags & !4);
            }
        }
        // the skin's entries: a rotation slerped from two or three bones, an origin blended from theirs
        let skin = self.ram.r32(model + 0x20);
        for i in 0..self.ram.r32(model + 0x24) {
            let s = skin + 0x20 * i;
            let n = self.ram.r16(s + 4) as i16;
            let mode = self.ram.r16(s + 6) as i16;
            let bone = |m: &Self, k: u32| m.ram.r16(s + 8 + 2 * k) as i16 as u32;
            let w = |m: &Self, k: u32| m.ram.rf32(s + 0x14 + 4 * k);
            let quat = |m: &Self, b: u32| v4(&m.ram, parts + 0xb0 * b + 0xa0);
            let q = match n {
                2 => slerp(quat(self, bone(self, 1)), quat(self, bone(self, 0)), w(self, 0), self.ram.rf32(SLERP_EPS)),
                3 => {
                    let (w0, w1) = (w(self, 0), w(self, 1));
                    let e = self.ram.rf32(SLERP_EPS);
                    let q = slerp(quat(self, bone(self, 1)), quat(self, bone(self, 0)), w0 / (w0 + w1), e);
                    slerp(quat(self, bone(self, 2)), q, w0 + w1, e)
                }
                _ => [0.0, 0.0, 0.0, 1.0],
            };
            let out = mats + 0x40 * (bones + i);
            put_m4(&mut self.ram, out, &mat_of_quat(q));
            let row3 = |m: &Self, b: u32| v4(&m.ram, mats + 0x40 * b + 0x30);
            let origin = |m: &Self, b: u32| v4(&m.ram, parts + 0xb0 * b + 0x90);
            let lerp = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|k| a[k] * t + b[k] * (1.0 - t)) };
            let (b0, b1, b2) = (bone(self, 0), bone(self, 1), bone(self, 2));
            let (w0, w1, w2) = (w(self, 0), w(self, 1), w(self, 2));
            let t = match mode {
                0 | 1 => lerp(row3(self, b0), origin(self, b0), w0),
                2 => lerp(row3(self, b1), origin(self, b1), w1),
                3 => lerp(row3(self, b0), row3(self, b1), w0 / (w0 + w1)),
                4 => lerp(row3(self, b2), origin(self, b2), w2),
                5 => lerp(row3(self, b0), row3(self, b2), w0 / (w0 + w2)),
                6 => lerp(row3(self, b1), row3(self, b2), w1 / (w1 + w2)),
                7 => {
                    let a = lerp(row3(self, b0), row3(self, b1), w0 / (w0 + w1));
                    lerp(a, row3(self, b2), w0 + w1)
                }
                _ => v4(&self.ram, out + 0x30),
            };
            put_v4(&mut self.ram, out + 0x30, t);
        }
    }

    /// A model object for the set `set` (0x16df58; `copy`: 0x16e0a0's with the drawing's own copy of the matrices;
    /// `bones`: room for the model's bones' extra records): its address, 0 when the set has no model or memory is
    /// short.
    pub fn model_object(&mut self, set: u32, bones: bool, copy: bool) -> u32 {
        if set == 0 {
            return 0;
        }
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if model == 0 {
            return 0;
        }
        let extra = if bones { self.ram.r32(model + 0x1c) } else { 0 };
        let mut n = self.ram.r32(model + 0x1c);
        if n == 0 {
            n = self.ram.r32(model + 0xc);
        }
        let all = n + self.ram.r32(model + 0x24);
        let size = n * 0xb0 + all * if copy { 0x80 } else { 0x40 } + 0xc0 + extra * 0x70;
        let o = heap::alloc(&mut self.ram, size);
        if o == 0 {
            return 0;
        }
        log::debug!("br3: model object {o:#x} for {} (bones {bones}, copy {copy})", self.ram.cstr(set + 0x4c));
        self.ram.fill(o, 0, size as usize);
        // linked into the objects' list (0x16e510)
        let at = self.ram.r32(OBJECTS + 8);
        self.ram.w32(OBJECTS, self.ram.r32(OBJECTS).wrapping_add(1));
        let prev = self.ram.r32(at + 8);
        self.ram.w32(prev + 4, o + 4);
        self.ram.w32(o + 4, o);
        self.ram.w32(o + 8, at);
        self.ram.w32(o + 0xc, prev);
        self.ram.w32(at + 8, o + 4);
        // its state and its two matrices (0x16e6fc)
        put_m4(&mut self.ram, o + 0x30, &IDENTITY);
        put_m4(&mut self.ram, o + 0x70, &IDENTITY);
        self.ram.w32(o, 0);
        self.ram.w32(o + 0x10, set);
        let parts = o + 0xc0;
        self.ram.w32(o + 0x14, parts);
        let mats = parts + n * 0xb0;
        self.ram.w32(o + 0x1c, mats);
        let drawn = if copy { mats + all * 0x40 } else { 0 };
        self.ram.w32(o + 0x20, drawn);
        let after = if copy { drawn + all * 0x40 } else { mats + all * 0x40 };
        self.ram.w32(o + 0x18, if extra != 0 { after } else { 0 });
        // the parts at rest (0x1786b0)
        for i in 0..n {
            let p = parts + 0xb0 * i;
            put_m4(&mut self.ram, p + 0x10, &IDENTITY);
            for (k, off) in [(0u32, 0x50u32), (0x10, 0x60), (0x20, 0x70)] {
                let v = v4(&self.ram, PART_DEFAULTS + k);
                put_v4(&mut self.ram, p + off, v);
            }
            put_v4(&mut self.ram, p + 0x80, [0.0, 0.0, 0.0, 1.0]);
            put_v4(&mut self.ram, p + 0xa0, [0.0, 0.0, 0.0, 1.0]);
        }
        // the extra bones' records (0x18a7ec)
        let eb = self.ram.r32(o + 0x18);
        for i in 0..extra {
            let r = eb + 0x70 * i;
            for h in [0x30u32, 0x32, 0x34, 0x36] {
                self.ram.w16(r + h, 0xffff);
            }
            for k in 0..5 {
                self.ram.w16(r + 0x66 + 2 * k, 0xffff);
            }
        }
        o
    }

    /// A model object given back (0x16e24c).
    pub fn model_object_free(&mut self, o: u32) {
        if o == 0 {
            return;
        }
        let (next, prev) = (self.ram.r32(o + 8), self.ram.r32(o + 0xc));
        self.ram.w32(prev + 4, next);
        self.ram.w32(next + 8, prev);
        self.ram.w32(OBJECTS, self.ram.r32(OBJECTS).wrapping_sub(1));
        let extra = self.ram.r32(o + 0xb8);
        if extra != 0 {
            heap::free(&mut self.ram, extra);
        }
        heap::free(&mut self.ram, o);
    }

    /// The objects' list made empty (the screens' starts; the head [1, next, prev] at `OBJECTS` + 4).
    pub fn model_objects_init(&mut self) {
        self.ram.w32(OBJECTS, 0);
        self.ram.w32(OBJECTS + 4, 1);
        self.ram.w32(OBJECTS + 8, OBJECTS + 4);
        self.ram.w32(OBJECTS + 0xc, OBJECTS + 4);
    }

    /// The drawing's copy of the matrices taken (0x16e1f0, op 10.1a).
    pub fn model_object_freeze(&mut self, o: u32) {
        let drawn = self.ram.r32(o + 0x20);
        if o == 0 || drawn == 0 {
            return;
        }
        let set = self.ram.r32(o + 0x10);
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        let mut n = self.ram.r32(model + 0x1c);
        if n == 0 {
            n = self.ram.r32(model + 0xc);
        }
        let len = (n + self.ram.r32(model + 0x24)) * 0x40;
        let src = self.ram.slice(self.ram.r32(o + 0x1c), len as usize).to_vec();
        self.ram.write(drawn, &src);
    }

    /// The motion slot's matrix index (0x16e40c): -1 when the slot is out of the model.
    pub fn model_slot_index(&self, o: u32, slot: u32) -> i32 {
        let set = self.ram.r32(o + 0x10);
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if slot as i32 >= 0 && slot < self.ram.r32(model + 0x2c) {
            return self.ram.r16(self.ram.r32(model + 0x28) + 2 * slot) as i16 as i32;
        }
        -1
    }

    /// The motion slot's part (0x16e44c): the part's index, -1 when the slot is out of the model.
    pub fn model_slot_part(&self, o: u32, slot: u32) -> i32 {
        let set = self.ram.r32(o + 0x10);
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if slot as i32 >= 0 && slot < self.ram.r32(model + 0x2c) {
            let k = self.ram.r16(self.ram.r32(model + 0x28) + 2 * slot) as i16;
            if self.ram.r32(model + 0x1c) == 0 {
                return k as i32;
            }
            return self.ram.r16(self.ram.r32(model + 0x18) + 0x90 * k as u32 + 0xe) as i16 as i32;
        }
        -1
    }

    /// The model of set `set` made part of every frame's drawing with the matrices at `mats` (0x1055a8 / 0x105540 /
    /// 0x1056b0: the game builds its parts' packets once and the GS draws them each frame from the live matrices),
    /// all its parts or one (`part`).
    pub fn model_compile(&mut self, set: u32, mats: u32, part: Option<u32>) {
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if model == 0 || self.ram.r32(set) & 1 == 0 {
            return;
        }
        log::debug!("br3: model {} compiled ({:#x}, matrices {mats:#x}, part {part:?}, draw state {:#x})", self.ram.cstr(set + 0x4c), set, self.model_prim);
        self.live_models.retain(|l| !(l.0 == set && l.1 == mats && (l.2 == part || part.is_none())));
        self.live_models.push((set, mats, part, self.model_prim));
    }

    /// The projection's Z range on the GS (z min, z max: the far and the near ends).
    pub fn z_range(&self) -> (f32, f32) {
        (self.ram.rf32(PROJECTION + 0x14), self.ram.rf32(PROJECTION + 0x18))
    }

    /// The model drawn this frame only (0x170688, op 10.04), when the 3D is on.
    pub fn model_draw_now(&mut self, o: u32) {
        // 0x170688: the 3D on, an object whose set has its model: the model sent to the GS with the object's
        // matrices and the camera's view x projection (0x1038c4 for a set without packets of its own, 0x105774
        // with them: the same picture)
        if self.ram.r32(THREE_D_ON) == 0 || o == 0 {
            return;
        }
        let set = self.ram.r32(o + 0x10);
        if self.ram.r32(set + super::texsets::R_MODEL) == 0 {
            return;
        }
        log::trace!("br3: model {} drawn (object {o:#x})", self.ram.cstr(set + 0x4c));
        self.model_draw_set(set, self.ram.r32(o + 0x1c), VIEW_PROJECTION);
    }

    /// A model sent to the GS (0x105774 / 0x1038c4): the set's model with the matrices at `mats` and the view x
    /// projection at `vp` (the camera's, or 0x170880's shadow one), its parts hidden by their flags 2 / 4 left out.
    pub fn model_draw_set(&mut self, set: u32, mats: u32, vp: u32) {
        if let Some(mut d) = self.model_frame_draw(set, mats, None, self.model_prim) {
            d.view_projection = m4(&self.ram, vp);
            self.draws3d.push(d);
        }
    }

    /// A model's draw for the engine from the RAM as it is now (its matrices, the camera, the parts it hides).
    fn model_frame_draw(&self, set: u32, mats: u32, part: Option<u32>, prim: u32) -> Option<super::draw::Draw3d> {
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if model == 0 {
            return None;
        }
        let mut n = self.ram.r32(model + 0x1c);
        if n == 0 {
            n = self.ram.r32(model + 0xc);
        }
        let all = n + self.ram.r32(model + 0x24);
        let matrices = (0..all).map(|i| m4(&self.ram, mats + 0x40 * i)).collect();
        let parts = self.ram.r32(model + 8);
        let hidden = (0..self.ram.r32(model + 0xc)).map(|i| self.ram.r16(parts + 0x80 * i) & 6 != 0).collect();
        let vp = m4(&self.ram, VIEW_PROJECTION);
        let lights = self.game_lights();
        Some(super::draw::Draw3d { model, set, matrices, view_projection: vp, part, prim, hidden, alpha: self.gs_alpha, lights })
    }

    /// The lights as the model's header packet takes them (0x101150): the normal light matrix 0x1f4760's rows 0..2
    /// (the negated light directions as columns: read back per light) and the light colour matrix 0x1f47a0's rows.
    pub fn game_lights(&self) -> [[f32; 4]; 7] {
        const NORMAL_LIGHT: u32 = 0x001f_4760;
        const LIGHT_COLOUR: u32 = 0x001f_47a0;
        let mut out = [[0.0f32; 4]; 7];
        for (k, o) in out.iter_mut().take(3).enumerate() {
            for (r, v) in o.iter_mut().take(3).enumerate() {
                *v = self.ram.rf32(NORMAL_LIGHT + 0x10 * r as u32 + 4 * k as u32);
            }
        }
        for k in 0..4 {
            for c in 0..4 {
                out[3 + k][c] = self.ram.rf32(LIGHT_COLOUR + 0x10 * k as u32 + 4 * c as u32);
            }
        }
        out
    }

    /// The frame's drawing of the compiled models (after the tasks; models whose set lost its model dropped).
    pub fn models_frame(&mut self) {
        let live = std::mem::take(&mut self.live_models);
        let mut kept = Vec::with_capacity(live.len());
        for l in live {
            if let Some(d) = self.model_frame_draw(l.0, l.1, l.2, l.3) {
                self.draws3d.push(d);
                kept.push(l);
            }
        }
        self.live_models = kept;
    }

    /// The parts' visibility (0x1707bc, op 10.13): modes 0 / 1 the camera's test (0x106dc8 with the object's
    /// matrices and the view x projection; mode 1 also hides what it marks), 2 / 3 the parts' own flags (0x106ce8).
    pub fn model_visibility(&mut self, o: u32, mode: u32) {
        if o == 0 {
            return;
        }
        let set = self.ram.r32(o + 0x10);
        let model = self.ram.r32(set + super::texsets::R_MODEL);
        if model == 0 {
            return;
        }
        if mode < 2 {
            self.f_106dc8(set, self.ram.r32(o + 0x1c), VIEW_PROJECTION, mode);
            return;
        }
        let parts = self.ram.r32(model + 8);
        for i in 0..self.ram.r32(model + 0xc) {
            let p = parts + 0x80 * i;
            let f = self.ram.r16(p);
            if f & 2 != 0 {
                continue;
            }
            let nf = match mode {
                0 | 1 => f & !4,
                2 => {
                    if f & 0x24 == 0x24 {
                        f & !4
                    } else {
                        f | 4
                    }
                }
                3 => {
                    if f & 0x24 == 0 {
                        f & !4
                    } else {
                        f | 4
                    }
                }
                _ => f,
            };
            self.ram.w16(p, nf);
        }
    }

    /// Vertical angle of the current PS2 field, including its pixel aspect.
    pub(crate) fn field_fov(&self) -> f32 {
        let height = f32::from(self.ram.r16(SCREEN_SIZE + 2));
        let focal = self.ram.rf32(PROJECTION) * self.ram.rf32(PROJECTION + 8);
        2.0 * (height * 0.5 / focal).atan()
    }

    /// The projection matrix from its parameters (0x11e1b8; `fov` the field of view when ≥ 0): the screen distance
    /// from the field of view, then the view-screen matrix (0x1d7b48).
    pub fn projection(&mut self, fov: i32) {
        if fov >= 0 {
            self.ram.wi32(FIELD_OF_VIEW, fov);
        }
        let half = (self.ram.ri32(FIELD_OF_VIEW) / 2 + 2) as u32;
        let tan = self.sine_at(half >> 2) / self.sine_at((half >> 2).wrapping_add(0x1000));
        let d = self.ram.r16(SCREEN_SIZE) as i16 as f32 / tan;
        self.ram.wf32(PROJECTION, d);
        let p = |m: &Self, k: u32| m.ram.rf32(PROJECTION + 4 * k);
        let (ax, ay, cx, cy, zmin, zmax, near, far) = (p(self, 1), p(self, 2), p(self, 3), p(self, 4), p(self, 5), p(self, 6), p(self, 7), p(self, 8));
        let az = far * near * (zmax - zmin) / (far - near);
        let cz = (-zmax * near + zmin * far) / (far - near);
        let mut s = IDENTITY;
        s[0][0] = d;
        s[1][1] = d;
        s[2][2] = 0.0;
        s[3][3] = 0.0;
        s[2][3] = 1.0;
        s[3][2] = 1.0;
        let mut t = IDENTITY;
        t[0][0] = ax;
        t[1][1] = ay;
        t[2][2] = az;
        t[3][0] = cx;
        t[3][1] = cy;
        t[3][2] = cz;
        put_m4(&mut self.ram, PROJECTION_MATRIX, &mat_mul(&s, &t));
    }

    /// The projection's parameters as the display's start sets them (0x11dce4): x aspect 1, y the field's, the
    /// centre the screen's, z 1 .. 2^24-1, near 64, far 65536, the field of view 100 degrees.
    pub fn projection_init(&mut self) {
        let (w, h) = (self.ram.r16(SCREEN_SIZE) as i16 as f32, self.ram.r16(SCREEN_SIZE + 2) as i16 as f32);
        let aspect = self.ram.rf32(0x0020_bf10);
        for (k, v) in [(1u32, 1.0f32), (2, h * aspect / w), (5, 1.0), (6, self.ram.rf32(0x0020_bf14)), (7, 64.0), (8, 65536.0)] {
            self.ram.wf32(PROJECTION + 4 * k, v);
        }
        self.ram.wf32(PROJECTION + 0xc, self.ram.r16(SCREEN_CENTRE) as i16 as f32);
        self.ram.wf32(PROJECTION + 0x10, self.ram.r16(SCREEN_CENTRE + 2) as i16 as f32);
        self.projection(0x471c);
    }

    /// The camera (0x17af44 with the VU0 program at 0): the view from the camera record `c` (+0 up, +0x10 the
    /// direction, +0x20 the eye, +0x40 an offset of the view's translation) into `VIEW`, view × projection into
    /// `out`.
    pub fn camera_look(&mut self, c: u32, out: u32) {
        let up = v4(&self.ram, c);
        let dir = v4(&self.ram, c + 0x10);
        let eye = v4(&self.ram, c + 0x20);
        let off = v4(&self.ram, c + 0x40);
        if !(up.iter().chain(dir.iter()).chain(eye.iter()).all(|x| x.is_finite())) {
            log::debug!("br3: camera {c:#x} not finite: up {up:?} dir {dir:?} eye {eye:?}");
        }
        let f3 = [dir[0], dir[1], dir[2]];
        let q = rsqrt(f3[0] * f3[0] + f3[1] * f3[1] + f3[2] * f3[2]);
        let f = f3.map(|x| x * q);
        let r0 = cross([up[0], up[1], up[2]], f3);
        let q = rsqrt(r0[0] * r0[0] + r0[1] * r0[1] + r0[2] * r0[2]);
        let r = r0.map(|x| x * q);
        let u = cross(f, r);
        let mut v = IDENTITY;
        for k in 0..3 {
            v[k] = [r[k], u[k], f[k], 0.0];
        }
        let t: [f32; 3] = std::array::from_fn(|c| -(eye[0] * v[0][c] + eye[1] * v[1][c] + eye[2] * v[2][c]));
        v[3] = [t[0] + off[0], t[1] + off[1], t[2] + off[2], 1.0 + off[3]];
        if !v.iter().flatten().all(|x| x.is_finite()) {
            log::debug!("br3: camera {c:#x} view not finite: up {up:?} dir {dir:?} eye {eye:?}");
        }
        put_m4(&mut self.ram, VIEW, &v);
        let vp = mat_mul(&v, &m4(&self.ram, PROJECTION_MATRIX));
        put_m4(&mut self.ram, out, &vp);
    }

    /// Op 19: the camera record a's fields set from b (1 +0x20, 2 +0x30, 3 +0x10, 4 +0, 5 +0x40), the view made (0 the
    /// first camera, 0xb the second), the field of view (6), the second camera made current (0xc).
    pub(super) fn op_camera(&mut self, ctx: u32, regs: u32, ip: u32, sub: u8) -> Option<u32> {
        Some(match sub {
            0 | 0xb => {
                let (a, next) = self.operand1(ctx, regs, ip);
                let c = self.ram.r32(a);
                let d: [f32; 4] = std::array::from_fn(|k| self.ram.rf32(c + 0x30 + 4 * k as u32) - self.ram.rf32(c + 0x20 + 4 * k as u32));
                put_v4(&mut self.ram, c + 0x10, d);
                self.camera_look(c, if sub == 0 { VIEW_PROJECTION } else { SECOND_VIEW_PROJECTION });
                // 19.0b: the frame's reference depth for the parts' camera test (0x106c28)
                if sub == 0xb {
                    self.f_106c28();
                }
                next
            }
            1..=5 => {
                let (a, b, next) = self.operand2(ctx, regs, ip);
                let c = self.ram.r32(a);
                let off = [0, 0x20, 0x30, 0x10, 0, 0x40][sub as usize];
                // a vector (the game's 128-bit copy)
                let v = v4(&self.ram, b);
                log::trace!("br3: camera {c:#x} 19.{sub:02x} from {b:#x}: {v:?}");
                put_v4(&mut self.ram, c + off, v);
                next
            }
            6 => {
                let (_a, b, next) = self.operand2(ctx, regs, ip);
                let fov = self.ram.ri32(b);
                self.projection(fov);
                next
            }
            0xc => {
                let m = m4(&self.ram, SECOND_VIEW_PROJECTION);
                put_m4(&mut self.ram, VIEW_PROJECTION, &m);
                ip + 4
            }
            // the camera's moves on the program's camera matrix 0x1f4550 with a, b (their addresses) and the record
            // on the stack's top (popped), mode 3: 0x171a48 (7), 0x171eb4 (8); the result each one's
            7 | 8 => {
                let sp = self.ram.r32(regs + super::vm::T_SP);
                let (a, b, next) = self.operand2(ctx, regs, ip);
                let top = self.ram.r32(sp);
                let r = if sub == 7 { self.f_171a48(0x001f_4550, a, b, top, 3) } else { self.f_171eb4(0x001f_4550, a, b, top) };
                self.set_result(regs, r);
                let sp = self.ram.r32(regs + super::vm::T_SP);
                self.ram.w32(regs + super::vm::T_SP, sp.wrapping_add(4));
                next
            }
            // 0x17208c (a, b's address, the stack's second word, its top as a float; both popped)
            9 => {
                let sp = self.ram.r32(regs + super::vm::T_SP);
                let (a, b, next) = self.operand2(ctx, regs, ip);
                self.f_17208c(self.ram.r32(a), b, self.ram.r32(sp + 4), self.ram.rf32(sp));
                let sp = self.ram.r32(regs + super::vm::T_SP);
                self.ram.w32(regs + super::vm::T_SP, sp.wrapping_add(8));
                next
            }
            // 0x172110 (a, b's address, the stack's third and second words, its top as a float; all popped): the
            // result
            0xa => {
                let sp = self.ram.r32(regs + super::vm::T_SP);
                let (a, b, next) = self.operand2(ctx, regs, ip);
                let r = self.f_172110(self.ram.r32(a), b, self.ram.r32(sp + 8), self.ram.r32(sp + 4), self.ram.rf32(sp));
                self.set_result(regs, r);
                let sp = self.ram.r32(regs + super::vm::T_SP);
                self.ram.w32(regs + super::vm::T_SP, sp.wrapping_add(0xc));
                next
            }
            _ => return None,
        })
    }
}

/// The rotation of a matrix as a quaternion (x, y, z, w) (0x16f5e4).
fn quat_of(m: &M4) -> [f32; 4] {
    let tr = m[0][0] + m[1][1] + m[2][2];
    let mut q = [0.0f32; 4];
    if tr > 0.0 {
        let s = (tr + 1.0).sqrt();
        q[3] = s * 0.5;
        let k = 0.5 / s;
        q[0] = (m[1][2] - m[2][1]) * k;
        q[1] = (m[2][0] - m[0][2]) * k;
        q[2] = (m[0][1] - m[1][0]) * k;
    } else {
        let mut i = if m[0][0] < m[1][1] { 1 } else { 0 };
        if m[i][i] < m[2][2] {
            i = 2;
        }
        let j = NEXT_AXIS[i];
        let k = NEXT_AXIS[j];
        let s = (m[i][i] - (m[j][j] + m[k][k]) + 1.0).sqrt();
        q[i] = s * 0.5;
        let f = 0.5 / s;
        q[3] = (m[j][k] - m[k][j]) * f;
        q[j] = (m[i][j] + m[j][i]) * f;
        q[k] = (m[i][k] + m[k][i]) * f;
    }
    q
}

/// A quaternion's rotation matrix (0x16f4d8).
fn mat_of_quat(q: [f32; 4]) -> M4 {
    let [x, y, z, w] = q;
    let mut m = IDENTITY;
    let (xx, yy, zz) = (2.0 * x * x, 2.0 * y * y, 2.0 * z * z);
    let (xy, xz, yz) = (2.0 * x * y, 2.0 * x * z, 2.0 * y * z);
    let (xw, yw, zw) = (2.0 * x * w, 2.0 * y * w, 2.0 * z * w);
    m[0][0] = 1.0 - (yy + zz);
    m[0][1] = xy + zw;
    m[0][2] = xz - yw;
    m[1][0] = xy - zw;
    m[1][1] = 1.0 - (zz + xx);
    m[1][2] = yz + xw;
    m[2][0] = xz + yw;
    m[2][1] = yz - xw;
    m[2][2] = 1.0 - (yy + xx);
    m
}

/// The game's slerp (0x16f33c): result = a·sin((1−t)θ)/sin θ + b·sin(tθ)/sin θ, the shorter way, linear when nearly
/// equal; tiny dot products taken as 0.
fn slerp(a: [f32; 4], b: [f32; 4], t: f32, eps: f32) -> [f32; 4] {
    let mut d: f32 = (0..4).map(|k| a[k] * b[k]).sum();
    if d.abs() < eps {
        d = 0.0;
    }
    let mut a = a;
    if d < 0.0 {
        d = -d;
        a = a.map(|x| -x);
    }
    let (ka, kb) = if 1.0 - d > eps {
        let th = d.min(1.0).acos();
        let s = th.sin();
        (((1.0 - t) * th).sin() / s, (t * th).sin() / s)
    } else {
        (1.0 - t, t)
    };
    std::array::from_fn(|k| a[k] * ka + b[k] * kb)
}
