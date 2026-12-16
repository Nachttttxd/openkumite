//! Guest mode for the two PlayStation controllers. In local coordinates the
//! native fighter faces +X. Only the arena moves the origin and turns the pair.
use super::{Contact, Pad, Phase, Title, Vec3, View};
use crate::bloody_roar::{
    fight::{self, br1::bridge, fight_data::Loaded, fighter::*, sim::Match},
    formats::gltf_model::{self, ModelData},
};
use glam::Mat4;
use kumite_sim::crossover::{Attack, Level, Sweep};

// The PS1 renderer divides native positions by 300 for its own scene.
// The BR1 meshes and the shared BR2/BR3 standing hip landmarks put
// 256 native units in a Cross-fight metre.
const SCENE_UNITS: f32 = 300.;
const UNITS_PER_METRE: f32 = 256.;
/// Metres per standalone PS1 scene unit, shared by BR1 and BR2.
pub const SCENE_SCALE: f32 = SCENE_UNITS / UNITS_PER_METRE;

/// Conversion for the vertices and inverse bind matrices of a given pack.
/// BR1's native renderer already applies 256/300 before entering the scene.
pub(super) fn model_scale(title: Title) -> f32 {
    if title == Title::Br1 {
        fight::br1::pose::MODEL_SCALE * SCENE_SCALE
    } else {
        SCENE_SCALE
    }
}

pub struct Guest {
    pub title: Title,
    pub data: Loaded,
    pub sim: Box<Match>,
    pub place: Place,
    cpu: bool,
}
#[derive(Clone, Copy)]
pub struct Place {
    pub position: Vec3,
    forward: Vec3,
    health: i32,
    age: u32,
    partner_health: i32,
}
#[derive(Clone)]
pub(super) struct Display {
    face: Fighter,
    frame: u64,
    core: Option<Box<fight::br1::object::Br1Fighter>>,
    pub(super) place: Place,
}
fn scene_point(p: [i32; 3]) -> Vec3 {
    Vec3::new(p[0] as f32, -p[1] as f32, -p[2] as f32) / SCENE_UNITS
}
impl Guest {
    pub fn new(title: Title, data: Loaded) -> anyhow::Result<Self> {
        let sim = Box::new(Match::new(&data));
        anyhow::ensure!(sim.is_br1(0) == (title == Title::Br1) && !sim.is_br1(1), "invalid PlayStation fighter data");
        let mut guest = Self { title, data, sim, place: Place { position: Vec3::ZERO, forward: Vec3::X, health: 10000, age: 0, partner_health: 10000 }, cpu: false };
        guest.prepare();
        anyhow::ensure!(guest.sim.round.state == 4, "native controller did not enter the fight");
        Ok(guest)
    }
    fn prepare(&mut self) {
        for _ in 0..600 {
            if self.sim.round.state == 4 {
                break;
            }
            self.sim.tick(&self.data);
        }
        self.sim.events.clear();
    }
    pub(super) fn reset(&mut self, spawn: Vec3, other: Vec3) {
        if self.place.age != 0 {
            *self.sim = Match::new(&self.data);
            self.prepare();
        }
        self.place = Place { position: spawn, forward: (other - spawn).with_y(0.).normalize_or(Vec3::X), health: 10000, age: 0, partner_health: 10000 };
    }
    /// The entrance and result requests of Round::step and Round::win_tail.
    pub(super) fn pose(&mut self, origin: Vec3, forward: Vec3, victory: bool) -> u32 {
        self.place.position = origin;
        self.place.forward = forward;
        self.sim.force_move = Some((0, if victory { 0x2c } else { 0x29 }));
        if victory {
            180
        } else {
            100
        }
    }
    pub fn set_cpu(&mut self, on: bool) {
        self.cpu = on;
    }
    pub fn form(&self) -> usize {
        self.sim.br1.as_ref().map_or_else(|| usize::from(self.sim.fighters[0].beast()), |b| b.fs[0].cur as usize & 1)
    }
    pub fn gauge(&self) -> i16 {
        let f = &self.sim.fighters[0];
        if self.title == Title::Br1 {
            bridge::hud_gauge(f.gauge, f.form)
        } else {
            f.gauge
        }
    }
    pub fn model(&self) -> &ModelData {
        &self.data.fighters[0].models[self.form()]
    }
    fn turn(&self) -> glam::Quat {
        glam::Quat::from_rotation_y((-self.place.forward.z).atan2(self.place.forward.x))
    }
    pub fn transform(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(Vec3::splat(SCENE_SCALE), self.turn(), self.place.position) * Mat4::from_translation(-self.sim.world_pos(0).with_y(0.))
    }
    pub(super) fn snapshot(&self) -> Display {
        Display { frame: self.sim.frame, face: self.sim.fighters[0].clone(), core: self.sim.br1.as_ref().map(|b| Box::new(b.fs[0].clone())), place: self.place }
    }
    pub(super) fn show(&mut self, d: &Display, pos: Vec3) {
        self.place = d.place;
        self.sim.frame = d.frame;
        self.place.position = pos;
        self.sim.fighters[0].clone_from(&d.face);
        if let (Some(b), Some(c)) = (&mut self.sim.br1, &d.core) {
            b.fs[0].clone_from(c);
        }
    }
    pub(super) fn step(&mut self, pad: Pad, other: &View, right: Vec3, phase: Phase) {
        use fight::input::pad::*;
        let delta = (other.position - self.place.position).with_y(0.);
        if !self.sim.guest_holds() && !matches!(phase, Phase::Intro | Phase::Result) {
            self.place.forward = delta.normalize_or(self.place.forward);
        }
        let faces_right = self.place.forward.dot(right) >= 0.;
        let mut buttons = 0;
        for (on, bit) in [
            (pad.left, if faces_right { LEFT } else { RIGHT }),
            (pad.right, if faces_right { RIGHT } else { LEFT }),
            (pad.up, UP),
            (pad.down, DOWN),
            (pad.buttons & 1 != 0, R1),
            (pad.buttons & 2 != 0, SQUARE),
            (pad.buttons & 4 != 0, CROSS),
            (pad.buttons & 8 != 0, CIRCLE),
        ] {
            if on {
                buttons |= bit;
            }
        }
        let cpu = self.cpu && phase == Phase::Fight;
        if self.sim.cpu[0] != cpu {
            self.sim.set_cpu(0, cpu);
            if let Some(b) = self.sim.br1.as_mut() {
                b.fs[0].f.cpu = u8::from(cpu);
            }
            if cpu && self.sim.is_br1(0) {
                self.sim.br1_ai_init(&self.data, 0);
            }
        }
        let held = self.sim.guest_holds();
        if !held {
            self.place.partner_health = other.health;
            // The stand-in can receive several different throws in a round.
            self.sim.fighters[1].o_ac = 0;
            self.sim.fighters[1].o_c8 = 0;
            self.sim.pads[1] = 0;
        }
        self.sim.pads[0] = if phase == Phase::Fight { buttons } else { 0 };
        let taken = |f: &Fighter| i32::from(f.o_ac) + i32::from(f.o_c8);
        let before = taken(&self.sim.fighters[1]);
        let motion = self.sim.fighters[0].move_cur;
        let allow = phase == Phase::Fight && other.health > 0 && !other.invulnerable && !other.down && !other.crouch && !other.air && !other.attacking;
        let movement = self.sim.guest_step(&self.data, (delta.length() * UNITS_PER_METRE).round().clamp(1., 16000.) as i32, allow);
        if held || self.sim.guest_holds() {
            let partner = &self.sim.fighters[1];
            let damage = (taken(partner) - before).max(0);
            self.place.partner_health = (self.place.partner_health - damage * 10000 / i32::from(partner.o_b0.max(1))).max(0);
        }
        self.sim.events.clear();
        self.place.position += self.turn() * (movement * SCENE_SCALE);
        self.place.age = if self.sim.fighters[0].move_cur == motion { self.place.age.saturating_add(1) } else { 1 };
    }
    pub(super) fn paired_camera(&self) -> Option<super::ActionCamera> {
        let cam = &self.sim.cam;
        let axes = Mat4::from_scale(Vec3::new(1., -1., -1.));
        let world = self.transform() * Mat4::from_scale(Vec3::splat(1. / SCENE_UNITS)) * axes * cam.view(&self.data.trig).inverse() * axes;
        super::ActionCamera::from_world(world, 2. * (120. / f32::from(cam.h)).atan(), self.place.position)
    }

    pub(super) fn escape(&mut self, pressed: bool) {
        use fight::input::pad::{CROSS, SQUARE};
        self.sim.pads[1] = if pressed { SQUARE | CROSS } else { 0 };
    }
    pub(super) fn partner_view(&self) -> View {
        let f = &self.sim.fighters[1];
        let xf = self.transform();
        let position = xf.transform_point3(self.sim.world_pos(1).with_y(0.));
        let hurt = self.data.fighters[1]
            .ani
            .spheres(2)
            .iter()
            .filter(|s| s.radius > 1)
            .filter_map(|s| {
                let to = xf.transform_point3(scene_point(*f.parts.get(s.node as usize)?));
                Some(Sweep { from: to, to, radius: s.radius as f32 / UNITS_PER_METRE })
            })
            .collect();
        View {
            position,
            forward: (self.place.position - position).with_y(0.).normalize_or(-self.place.forward),
            health: self.place.partner_health,
            air: f.flags[F5C] & 0x80 != 0,
            down: f.flags[F58] & 0x7_0000 != 0 && f.flags[F5C] & 0x80 == 0,
            head: Some(xf.transform_point3(scene_point(f.head))),
            hurt,
            ..Default::default()
        }
    }

    pub(super) fn release(&mut self, v: &View) {
        self.partner(v);
        let state = if v.down { 0x67 } else { 1 };
        let f = &mut self.sim.fighters[0];
        f.o_c0 = if v.down { 30 } else { 0 };
        if let (Some(b), Some(res)) = (&mut self.sim.br1, self.data.br1_res(0)) {
            fight::duel::br1::release(&mut b.fs[0], res, state);
            b.fs[0].f.down_timer = f.o_c0;
            bridge::publish(&b.fs[0], f);
        } else {
            fight::duel::release(f, &self.data.fighters[0].ani, state);
        }
    }

    pub fn motion(&self) -> String {
        format!("{}_{}{}", self.title.part().kind(), if self.form() != 0 { "beast_" } else { "" }, self.sim.fighters[0].move_cur)
    }
    pub(super) fn frame(&self) -> u32 {
        self.place.age
    }
    fn volume(&self, node: u8, radius: i32) -> Option<Sweep> {
        let p = *self.sim.fighters[0].parts.get(node as usize)?;
        let to = self.transform().transform_point3(scene_point(p));
        (radius > 1).then_some(Sweep { from: to, to, radius: radius as f32 / UNITS_PER_METRE })
    }
    fn spheres(&self, hurt: bool) -> Vec<Sweep> {
        let n = self.form() + 2 * usize::from(hurt);
        let convert = |s: &crate::bloody_roar::formats::act_ani::Sphere| self.volume(s.node, s.radius as i32);
        if let Some(r) = self.data.br1_res(0) {
            r.anm.spheres[n].iter().filter_map(convert).collect()
        } else {
            self.data.fighters[0].ani.spheres(n).iter().filter_map(convert).collect()
        }
    }
    pub(super) fn body(&self) -> Vec<Sweep> {
        self.spheres(false)
    }
    fn attack(&self) -> Option<Attack> {
        let f = &self.sim.fighters[0];
        if f.o_26 != 0 || f.o_da == 0 {
            return None;
        }
        let volumes: Vec<_> = if let Some(b) = &self.sim.br1 {
            b.fs[0].spheres.iter().take_while(|h| h.flag != -1).filter(|h| h.flag != -2).filter_map(|h| self.volume(h.node, h.radius as i32)).collect()
        } else {
            if f.o_dc == 0 {
                return None;
            }
            f.hit_spheres.iter().filter_map(|h| self.volume(h.node, h.radius as i32)).collect()
        };
        if volumes.is_empty() {
            return None;
        }
        let bits = f.flags[F64];
        let level = if bits & 0x40 != 0 {
            Level::Low
        } else if bits & 0x80 != 0 {
            Level::High
        } else {
            Level::Mid
        };
        let native_damage = i32::from(f.o_da);
        let points = self.sim.br1.as_ref().map_or(native_damage, |b| i32::from(bridge::scale_damage(i16::from(f.o_da), b.fs[0].f.max_hp)));
        let damage = (points * 10000 / i32::from(f.o_b0.max(1))).max(1);
        let stun = u32::from(f.o_dc.max(1));
        let knockdown = bits & 0x19_0000 != 0;
        Some(Attack {
            name: self.motion(),
            level,
            damage,
            native_damage,
            impulses: None,
            turn: None,
            limb: 0,
            kick: None,
            stun,
            knockdown,
            counter_knockdown: knockdown,
            rise: None,
            counter_stun: stun,
            guard_stun: f.o_be.max(0) as u32,
            counter_damage: damage,
            unblockable: bits & 0x4000 != 0,
            volumes,
        })
    }
    pub(super) fn view(&self) -> View {
        let f = &self.sim.fighters[0];
        let attack = self.attack();
        View {
            position: self.place.position,
            forward: self.place.forward,
            health: self.place.health,
            guard: f.flags[F5C] & 1 != 0,
            crouch: f.flags[F58] & 0x10 != 0,
            air: f.flags[F5C] & 0x80 != 0,
            down: f.flags[F58] & 0x7_0000 != 0 && f.flags[F5C] & 0x80 == 0,
            attacking: attack.is_some() || f.o_26 > 0,
            invulnerable: f.o_27 == -1 || f.flags[F60] & 4 != 0 || f.flags[F5C] & 0x8008_0000 != 0,
            hurt: self.spheres(true),
            head: Some(self.transform().transform_point3(scene_point(f.head))),
            attack,
            windup: None,
        }
    }
    pub(super) fn connected(&mut self, h: &Contact) {
        let f = &mut self.sim.fighters[0];
        f.o_26 = -1;
        f.flags[F5C] |= if h.blocked { 0x10 } else { 4 };
        if let Some(b) = &mut self.sim.br1 {
            b.fs[0].f.attack = -1;
            bridge::absorb(&mut b.fs[0], f);
        }
    }
    pub(super) fn hit(&mut self, h: &Contact) {
        let [f, source] = &mut self.sim.fighters;
        // Feed the native reaction selector the external strike level and
        // damage. Health itself stays in the shared match's basis points.
        let a = &h.attack;
        let impact = source;
        impact.flags[F64] = match a.level {
            Level::Low | Level::Ground => 0x40,
            Level::High => 0x80,
            _ => 0x100,
        };
        if !h.blocked {
            impact.flags[F64] |= 0x4000;
        }
        if a.knockdown {
            impact.flags[F64] |= 0x1_0000;
        }
        impact.o_da = ((a.damage * i32::from(f.o_b0) + 5000) / 10000).clamp(1, 255) as u8;
        impact.o_dc = a.stun.clamp(1, 255) as u8;
        let r = fight::hit::apply(impact, f, 128, 1);
        if let Some(kind) = r.launch {
            fight::hit::launch(impact, f, kind, &self.data.trig);
        }
        if !h.blocked {
            self.place.health = (self.place.health - a.damage).max(0);
        }
        if let Some(b) = &mut self.sim.br1 {
            bridge::take_hit(&mut b.fs[0], f);
        }
    }
    pub(super) fn partner(&mut self, v: &View) {
        self.place.position = v.position;
        self.place.forward = v.forward;
        self.place.health = v.health;
    }
    pub fn world_pose(&self) -> Vec<Mat4> {
        self.role_pose(0)
    }
    pub(super) fn role_pose(&self, role: usize) -> Vec<Mat4> {
        let form = if role == 0 { self.form() } else { 0 };
        let m = &self.data.fighters[role].models[form];
        let xf = self.transform();
        if role == 0
            && let Some(b) = &self.sim.br1
        {
            let md = &b.fs[0].form().md;
            return m
                .joints
                .iter()
                .map(|&i| {
                    let n = m.nodes[i].name.strip_prefix("bone_").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                    md.get(n).map_or(xf, |d| xf * fight::br1::pose::to_gltf(&d.wm, d.wt))
                })
                .collect();
        }
        let f = &self.sim.fighters[role];
        let rsqrt = self.data.tables.rsqrt_fn();
        let locals = fight::anim::pose::locals(f, &self.data.fighters[role].skels[form], &self.data.trig, &rsqrt);
        let globals = gltf_model::pose_locals_globals(m, &locals, &f.shape_render());
        let o = f.draw_off;
        let place = xf * Mat4::from_translation(Vec3::new(o[0], -o[1], -o[2]) / SCENE_UNITS) * self.sim.transform(role);
        m.joints.iter().map(|&i| place * globals[i]).collect()
    }
}

#[test]
#[ignore = "requires both PlayStation Bloody Roar conversions"]
fn psx_guest_moves() {
    use crate::bloody_roar::assets::Assets;
    let root = std::path::PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").unwrap()).join("packs");
    for (title, name) in [(Title::Br2, "YUG"), (Title::Br1, "FOX")] {
        let data = pollster::block_on(fight::fight_data::load_match_with(
            &Assets::new(root.join("br2")),
            Some(&Assets::new(root.join("br1"))),
            [name, "ALI"],
            [0, 1],
            "ST0",
            false,
            fight::version::SIM_VERSION,
        ))
        .unwrap();
        let mut g = Guest::new(title, data).unwrap();
        let mut v = View { position: Vec3::X * 0.96, health: 10000, ..Default::default() };
        assert!(!g.view().hurt.is_empty() && !g.body().is_empty());
        // Translate and rotate the arena. The scale must affect local lengths,
        // never the spawn or floor. A 256-unit displacement is exactly 1 m.
        let spawn = Vec3::new(-3., 4., 2.);
        g.reset(spawn, spawn + Vec3::Z);
        let base = g.sim.world_pos(0).with_y(0.);
        let world = g.transform();
        assert!(world.transform_point3(base).abs_diff_eq(spawn, 1e-5));
        assert!(world.transform_point3(base + Vec3::X * (256. / 300.)).abs_diff_eq(spawn + Vec3::Z, 1e-5));
        let sphere = g.volume(4, 32).unwrap();
        assert_eq!(sphere.radius, 0.125);
        let root = g.sim.fighters[0].m_t;
        let [x, y, z] = g.sim.fighters[0].parts[4];
        let wanted = spawn + Vec3::new((z - root[2]) as f32, -y as f32, (x - root[0]) as f32) / 256.;
        assert!(sphere.to.abs_diff_eq(wanted, 1e-5), "{name} {sphere:?} vs {wanted:?}");
        g.reset(Vec3::ZERO, Vec3::X);
        // A side swap must leave the attacker able to throw again.
        for n in 1..=2 {
            let mut held = false;
            for t in 0..360 {
                v.position = g.place.position + Vec3::X * 0.78;
                g.step(Pad { buttons: if (6..9).contains(&t) { 6 } else { 0 }, ..Default::default() }, &v, Vec3::X, Phase::Fight);
                held |= g.sim.guest_holds();
            }
            let f = &g.sim.fighters[0];
            assert!(held && !g.sim.guest_holds(), "{name} throw {n}");
            assert!(f.o_74.unsigned_abs() <= 0x22, "{name} throw {n} ended at angle {} in move {}", f.o_74, f.move_cur);
        }
        for action in [2, 4, 8, 0] {
            let mut attacks = 0;
            let mut transformed = false;
            g.reset(Vec3::ZERO, Vec3::X);
            g.set_cpu(action == 0);
            for t in 0..240 {
                v.position = g.place.position + Vec3::X * 0.96;
                g.step(Pad { buttons: if t % 30 < 2 { action } else { 0 }, ..Default::default() }, &v, Vec3::X, Phase::Fight);
                attacks += usize::from(g.view().attack.is_some());
                transformed |= g.form() == 1;
            }
            if action == 8 {
                assert!(transformed, "{name} transformation");
            } else {
                assert!(attacks > 0, "{name} action {action}");
            }
        }
        g.set_cpu(false);
        g.reset(Vec3::ZERO, Vec3::X);
        for _ in 0..1600 {
            v.position = g.place.position + Vec3::X * 1.3;
            g.step(Pad { right: true, ..Default::default() }, &v, Vec3::X, Phase::Fight);
            assert!(g.view().head.unwrap().y > 0., "{name} fell through the floor");
        }
        assert!(g.place.position.x > 5., "{name} did not move");
    }
}
