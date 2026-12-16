//! Boundary between the BR3 fighter scripts and a crossover seat.
//! The hidden opponent supplies distances, guard and posture to the scripts.
//! Only the common referee tests two real fighters for contact.
mod drive;
use super::*;
use crate::bloody_roar::fight::br3::{menu::button, ram::Ram, Machine};
use anyhow::Context;

pub(super) struct Runtime {
    vm: Box<Machine>,
    slots: [u32; 2],
    brain: u32,
    // Keep one ready snapshot per match. KO replay stores poses only.
    initial: Box<[u8]>,
    pub cpu: bool,
    pub decisions: super::super::sparring::Decisions,
    previous_pad: u16,
    clock: Clock,
}

// PAL updates five times per six match frames. Preserve short presses across
// a repeated frame, including the final press before handing control to CPU.
#[derive(Clone, Copy)]
struct Clock {
    hz: u32,
    phase: u32,
    pending: u16,
}

impl Clock {
    fn new(hz: u32) -> Self {
        Self { hz, phase: 60 - hz, pending: 0 }
    }
    fn sample(&mut self, pad: u16, cpu: bool) -> Option<(u16, bool)> {
        self.phase += self.hz;
        if self.phase < 60 {
            if !cpu {
                self.pending |= pad;
            }
            return None;
        }
        self.phase -= 60;
        let pending = std::mem::take(&mut self.pending);
        Some((pad | pending, cpu && pending == 0))
    }
    fn frames(&self, ticks: u32) -> u32 {
        ticks.saturating_mul(60).div_ceil(self.hz)
    }
}

pub(super) struct Sample {
    drive: Option<drive::Drive>,
    pub pose: Pose,
    pub view: View,
    pub action: u32,
    pub stunned: bool,
    pub free: bool,
    pub form: bool,
}

fn point(r: &Ram, a: u32) -> Vec3 {
    let [x, y, z, _] = r.rv4(a);
    Vec3::new(x, -y, -z) * 0.01
}

fn matrix(r: &Ram, a: u32) -> Mat4 {
    let mut m = Mat4::from_cols_array_2d(&std::array::from_fn(|k| r.rv4(a + 16 * k as u32)));
    let flip = Vec3::new(1., -1., -1.).extend(1.);
    m.x_axis *= flip;
    m.y_axis *= -flip;
    m.z_axis *= -flip;
    m.w_axis = point(r, a + 48).extend(1.);
    m
}

fn palette(r: &Ram, f: u32, bones: &[Bone], axis: Mat4) -> Pose {
    // Same handedness conversion and joint order as the installed GLB.
    let base = r.r32(r.r32(f + 0x110) + 0x1c);
    let mut slots = [Vec3::ZERO; 21];
    let skin = bones
        .iter()
        .enumerate()
        .map(|(i, b)| {
            // Palette zero is reserved by Br3Model for unskinned vertices.
            let Some(joint) = i.checked_sub(1) else {
                return Mat4::IDENTITY;
            };
            let a = base + 64 * joint as u32;
            let m = axis * matrix(r, a);
            if let Some(s) = b.slot.and_then(|i| slots.get_mut(i)) {
                *s = m.w_axis.truncate();
            }
            m * b.inverse_bind
        })
        .collect();
    Pose { skin, slots }
}

fn volumes(r: &Ram, set: u32, strike: bool, axis: Mat4) -> (Vec<Sweep>, u32) {
    let mut limb = 0;
    let mut out = vec![];
    let table = r.r32(set + 0x3c);
    for k in 0..r.r32(set + 0x34).min(if strike { 20 } else { 128 }) {
        let p = table + 64 * k;
        if r.r32(p) & 3 != 0 {
            continue;
        }
        let radius = r.rf32(p + 0x2c) * 0.01;
        let pos = if strike { p + 0x30 } else { r.r32(p + 4).wrapping_add(0x30) };
        if radius <= 0. || !radius.is_finite() || pos == 0x30 {
            continue;
        }
        let to = axis.transform_point3(point(r, pos));
        if out.is_empty() {
            limb = r.r32(p + 8);
        }
        out.push(Sweep { from: to, to, radius });
    }
    (out, limb)
}

// Mirror the actual stance and block tests at 0x13a130 and 0x13aab4.
// 0x100 misses a crouch, 0x40 requires low guard, 0x80 standing guard.
fn height(kind: u32) -> Level {
    if kind & 0xc0 == 0xc0 {
        Level::SpecialLow
    } else if kind & 0x40 != 0 {
        Level::Low
    } else if kind & 0x80 != 0 {
        Level::Mid
    } else {
        Level::High
    }
}

fn command(p: Buttons, right: bool) -> u16 {
    let (forward, back) = if right { (p.right, p.left) } else { (p.left, p.right) };
    let mut bits = 0;
    for (held, key) in [(forward, button::RIGHT), (back, button::LEFT), (p.up, button::UP), (p.down, button::DOWN)] {
        if held {
            bits |= key;
        }
    }
    bits | match (p.p, p.k, p.g) {
        (true, true, true) => button::R1 | button::CIRCLE | button::SQUARE | button::CROSS,
        (true, true, false) => button::CIRCLE,
        (true, false, true) => button::TRIANGLE,
        (p, k, g) => (u16::from(p) * button::SQUARE) | (u16::from(k) * button::CROSS) | (u16::from(g) * button::R1),
    }
}

impl Runtime {
    pub fn tick_rate(&self) -> u32 {
        self.clock.hz
    }

    pub(super) fn load(mut vm: Box<Machine>, code: &str, costume: u8) -> Result<Self> {
        let slots = vm.guest_start(code, costume).with_context(|| format!("BR3 {code} did not reach the first playable frame"))?;
        ensure!(vm.unported.is_empty() && vm.unported_calls.is_empty(), "incomplete BR3 fighter scripts for {code}");
        let brain = vm.ram.r32(slots[0] + 0x28);
        ensure!(brain != 0, "BR3 {code} CPU task unavailable");
        let initial = vm.ram.bytes.clone().into_boxed_slice();
        Ok(Self { clock: Clock::new(vm.frame_rate()), vm, slots, brain, initial, cpu: false, decisions: Default::default(), previous_pad: 0 })
    }
    pub(super) fn reset(&mut self, beast: bool, hyper: bool, charge: i32, resume: bool) {
        // A foreign throw and a new round both restore the ready snapshot.
        // Preserve the native decision stream (0x1399BC) through either
        // interruption. A fresh match always starts at the original seed.
        let seed = (resume && self.cpu).then(|| self.vm.ram.r32(self.brain + 0x10));
        self.vm.ram.bytes.copy_from_slice(&self.initial);
        self.previous_pad = 0;
        self.clock = Clock::new(self.vm.frame_rate());
        let [me, _] = self.slots;
        if beast {
            let pad = if hyper {
                self.vm.ram.wi32(me + 0x264, FULL);
                command(Buttons { p: true, k: true, g: true, ..Default::default() }, true)
            } else {
                button::CIRCLE
            };
            self.tick(pad, false);
            for _ in 0..120 {
                if self.vm.ram.r32(me + 0x220) != 0xbe && self.vm.ram.r16(me + 0x12) & 0xf0 != 0 {
                    break;
                }
                self.tick(0, false);
            }
        }
        self.vm.ram.wi32(me + 0x264, charge);
        if let Some(seed) = seed {
            self.vm.ram.w32(self.brain + 0x10, seed);
        }
    }
    pub fn restore_health(&mut self, health: i32) {
        // Resume after a paired animation without healing all past damage.
        let lost = (10000 - health) / HP_SCALE;
        for offset in [0x240, 0x244, 0x248] {
            self.vm.ram.wi32(self.slots[0] + offset, lost);
        }
    }

    fn tick(&mut self, pad: u16, cpu: bool) {
        let [me, other] = self.slots;
        let m = &mut self.vm;
        m.ram.w32(me, (m.ram.r32(me) & !2) | if cpu { 2 } else { 0 });
        m.ram.w32(me + 0x28, if cpu { self.brain } else { 0 });
        m.ram.w16(me + 0xa, if cpu { 0x10 } else { 0 });
        m.ram.w16(other + 0xa, 0);
        m.pads_update([Some(pad), Some(0), None, None]);
        m.front_frame();
        m.sound_cmds.clear();
        if cpu {
            let p = m.ram.r16(me + 0x36e);
            let edge = p & !self.previous_pad;
            self.decisions.guards += u32::from(edge & 0x10 != 0);
            self.decisions.retreats += u32::from(edge & 0x8000 != 0);
            self.decisions.attacks += u32::from(edge & 0xe0 != 0);
            self.decisions.lows += u32::from(edge & 0xe0 != 0 && p & 0x4000 != 0);
            self.previous_pad = p;
        }
    }

    fn opponent(&mut self, v: &View, distance: f32) {
        let [me, other] = self.slots;
        let m = &mut self.vm;
        let x = m.ram.rf32(me + 0x180);
        let z = m.ram.rf32(me + 0x188);
        m.guest_position(other, x + distance * 100., z);
        let r = &mut m.ram;
        // Let the native command, range and facing tests resolve standing
        // throws. The other role uses the same partner rig as a Beast Drive.
        r.w32(other + 0x2a8, u32::from(v.health <= 0 || v.invulnerable || v.air || v.down || v.crouch));
        let hit = v.attack.as_ref().or_else(|| v.windup.as_ref().map(|w| &w.0));
        let flags = if v.down {
            0x8000
        } else if v.air {
            0x200
        } else if v.crouch {
            0x10
        } else {
            1
        };
        r.w32(other + 0x128, flags | if v.attacking || hit.is_some() { 0x8000_0000 } else { 0 });
        r.w32(
            other + 0x12c,
            if v.guard {
                0x1001_4400
            } else if hit.is_some() {
                0x2_0000
            } else {
                0x1001_4000
            },
        );
        r.w32(
            other + 0x130,
            if v.invulnerable {
                4
            } else if hit.is_some() {
                0x0200_0000
            } else {
                0
            },
        );
        r.w32(
            other + 0x134,
            match hit.map(|a| a.level) {
                Some(Level::Low | Level::SpecialLow | Level::Ground) => 0x450,
                Some(Level::Mid) => 0xc90,
                Some(Level::High) => 0x308,
                None => 0,
            },
        );
        r.w32(other + 0x274, v.windup.as_ref().map_or(0, |w| w.1.saturating_mul(self.clock.hz).div_ceil(60) << 8));
        r.w32(other + 0x270, if hit.is_some() { r.r32(other + 0x274) + 512 } else { 0 });
        r.wi32(other + 0x280, hit.map_or(0, |a| a.damage / HP_SCALE));
        r.wi32(other + 0x244, (10000 - v.health) / HP_SCALE);
    }

    pub fn step(&mut self, s: &mut State, bones: &[Vec<Bone>; 2], pad: Buttons, v: &View, right: Vec3, phase: Phase) {
        let [me, other] = self.slots;
        let live = phase == Phase::Fight && s.health > 0;
        let heading = (v.position - s.position).with_y(0.);
        let previous_drive = s.live.as_ref().and_then(|a| a.drive.as_ref()).filter(|d| !d.finished);
        let forward = if previous_drive.is_some() { s.forward } else { heading.normalize_or(s.forward) };
        let rotation = Mat4::from_cols(forward.extend(0.), Vec3::Y.extend(0.), forward.cross(Vec3::Y).extend(0.), glam::Vec4::W);
        let Some((pad, cpu)) = self.clock.sample(command(pad, forward.dot(right) > 0.), self.cpu && live) else {
            return;
        };
        if previous_drive.is_none() {
            self.opponent(v, heading.length());
        }
        let before = point(&self.vm.ram, me + 0x180).with_y(0.);
        let lost = self.vm.ram.ri32(me + 0x244);
        self.tick(pad, cpu);
        // Native Beast recovery is expressed in whole BR3 points. Keep
        // fractional damage from other games and let only the referee score.
        let damage = self.vm.ram.ri32(me + 0x244);
        if live && (0..lost).contains(&damage) {
            s.health = (s.health + (lost - damage) * HP_SCALE).min(10000);
        }
        self.vm.ram.wi32(me + 0x244, (10000 - s.health) / HP_SCALE);
        let r = &self.vm.ram;
        let pos = point(r, me + 0x180).with_y(0.);
        s.position += rotation.transform_vector3(pos - before);
        let local = rotation * Mat4::from_translation(-pos);
        let form = r.r16(me + 0x12);
        let action = r.r32(me + 0x220);
        let tick = r.r32(me + 0x26c).saturating_sub(0x100) >> 8;
        let beast = form & 0xf0 != 0;
        let flags = r.r32(me + 0x128);
        let state = r.r32(me + 0x12c);
        let kind = r.r32(me + 0x134);
        // The low nibble selects the visible rig, including the alternating
        // frames during change. The high nibble controls gameplay and energy.
        let shown = form & 0xf != 0;
        if s.live.as_ref().is_some_and(|l| l.form != shown) {
            s.last_hurt.clear();
        }
        let drive = self.drive(previous_drive, v.health, local);
        let pose = palette(r, me, &bones[usize::from(shown)], local);
        let hurt = volumes(r, r.r32(me + 0x154), false, local).0;
        let mut view = View {
            crouch: flags & 0x10 != 0,
            down: flags & 0x800 != 0,
            guard: state & 1 != 0 || matches!(action, 0x39 | 0x3a),
            air: flags & 0x200 != 0,
            invulnerable: r.ri32(me + 0x148) == -1 || r.r32(me + 0x130) & 4 != 0,
            attacking: flags & 0x8000_0000 != 0 && r.ri32(me + 0x270) > 0,
            hurt,
            ..Default::default()
        };
        let stun = r.ri32(me + 0x288);
        let damage = r.ri32(me + 0x280);
        let until = r.ri32(me + 0x274).max(0) as u32;
        if stun > 0 && damage > 0 && !(form >> 4 == 3 && flags & 0x0100_0000 != 0) && (until > 0 || r.ri32(me + 0x144) != -1) {
            let (volumes, limb) = volumes(r, r.r32(me + 0x150), true, local);
            let level = height(kind);
            let knockdown = kind & 0x0578_0000 != 0;
            let attack = Attack {
                name: format!("br3_{}{:03}", if beast { "beast_" } else { "" }, action),
                level,
                damage: damage * HP_SCALE,
                native_damage: damage,
                impulses: None,
                turn: None,
                limb,
                stun: self.clock.frames((stun + 6).max(16) as u32),
                counter_stun: self.clock.frames((stun * 0x99 / 0x80 + 6).max(16) as u32),
                guard_stun: self.clock.frames((stun / 2 + 5) as u32),
                counter_damage: (damage * 0x99 / 0x80) * HP_SCALE,
                kick: (7..=20).contains(&limb).then_some(limb >= 15),
                knockdown,
                counter_knockdown: knockdown,
                rise: None,
                unblockable: kind & 0x4000 != 0,
                volumes,
            };
            if until > 0 {
                view.windup = Some((attack, self.clock.frames(until.div_ceil(r.r32(me + 0x21c).max(1)))));
            } else if !attack.volumes.is_empty() {
                view.attack = Some(attack);
            }
        }
        let turning = action == 0xbe;
        let old = s.live.as_deref();
        if (turning && old.is_none_or(|a| a.action != 0xbe)) || (s.beast && !beast && !turning) {
            s.change = Some(0);
        } else {
            s.advance_change(beast || turning);
        }
        if live || drive.is_some() {
            let next = r.ri32(me + 0x264);
            s.gauge_frame = if (s.gauge < READY && next >= READY) || (s.gauge < FULL && next >= FULL) { 0 } else { s.gauge_frame.wrapping_add(1) };
            s.gauge = next;
            s.beast = beast;
            s.hyper = form & 0xf0 == 0x30;
        }
        s.motion = match action {
            0xbe => 26,
            1 => 0,
            _ => action as u16,
        };
        s.frame = tick;
        s.forward = forward;
        s.connected = false;
        s.transition = None;
        let linked = drive.as_ref().is_some_and(|d| !d.finished);
        s.live = Some(Arc::new(Sample { drive, pose, view, action, stunned: flags & 0x38000 != 0, free: state & 0x10000 != 0 && flags & 0x8000_0000 == 0, form: shown }));
        // Keep the internal arena centred without changing world displacement.
        // Translating just the attacker would break a paired motion.
        if linked {
            return;
        }
        if pos.length_squared() > 16. {
            self.vm.guest_position(me, 0., 0.);
        }
        self.vm.ram.w32(other + 0x258, 0);
    }
    pub fn partner_damage(&mut self, damage: i32) -> i32 {
        let me = self.slots[0];
        let d = (damage / HP_SCALE).max(0);
        let delta = if self.vm.ram.r16(me + 0x12) & 0xf0 != 0 { -120 * d } else { (d / 3) * 60 };
        if delta < 0 {
            self.vm.f_13d820(me, delta as u32);
        } else if delta > 0 {
            self.vm.f_13d6c0(me, delta as u32);
        }
        self.vm.ram.ri32(me + 0x264)
    }
    pub fn connected(&mut self, hit: &mut Contact) {
        let [me, target] = self.slots;
        // The proxy represents a foreign fighter with neutral BR3 defence.
        // Let the source apply its own power, form and counter modifiers once.
        self.vm.ram.w32(target + 0x828, 256);
        self.vm.guest_impact(me, target, hit.counter, hit.blocked, hit.attack.level == Level::Low);
        let r = &mut self.vm.ram;
        if !hit.blocked {
            hit.attack.native_damage = r.ri32(target + 0x258);
            hit.attack.damage = hit.attack.native_damage * HP_SCALE;
            hit.attack.knockdown = r.r32(target + 0x138) & 0x400 != 0;
            hit.attack.stun = self.clock.frames((r.r32(target + 0x2a0) >> 8) + 5);
        } else {
            hit.attack.guard_stun = self.clock.frames(r.r32(target + 0x294));
        }
        r.w32(target + 0x258, 0);
    }
    pub fn hit(&mut self, hit: &Contact) {
        let [me, other] = self.slots;
        let a = &hit.attack;
        let r = &mut self.vm.ram;
        let level = match a.level {
            Level::High => 0x100,
            Level::Mid => 0x80,
            _ => 0x40,
        };
        r.w32(other + 0x134, level | if a.knockdown { 0x0100_0000 } else { 0 });
        r.wi32(other + 0x280, (a.damage / HP_SCALE).max(1));
        r.w32(other + 0x288, (a.stun * self.clock.hz / 60).saturating_sub(6).max(1));
        r.w32(other + 0x284, 0x4000);
        // The referee already scaled incoming counter damage.
        self.vm.guest_impact(other, me, false, hit.blocked, level == 0x40);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

// The guest program runs against an immutable, post-boot memory image.
// Capture only modified pages, including changes made by bulk writes.
const PAGE: usize = 4096;
pub(in crate::crossover) struct Checkpoint {
    pages: Vec<(usize, Box<[u8]>)>,
    clock: Clock,
    previous_pad: u16,
    cpu: bool,
    decisions: super::super::sparring::Decisions,
    entropy: u64,
    event: Option<u32>,
}
impl Runtime {
    pub(super) fn checkpoint(&self) -> Checkpoint {
        let pages = self.vm.ram.bytes.chunks(PAGE).zip(self.initial.chunks(PAGE)).enumerate().filter(|(_, (page, base))| page != base).map(|(i, (page, _))| (i * PAGE, page.into())).collect();
        Checkpoint { pages, clock: self.clock, previous_pad: self.previous_pad, cpu: self.cpu, decisions: self.decisions, entropy: self.vm.cpu_entropy, event: self.vm.flow_event }
    }
    pub(super) fn rewind(&mut self, s: &Checkpoint) {
        let ram = &mut self.vm.ram.bytes;
        ram.copy_from_slice(&self.initial);
        for (offset, page) in &s.pages {
            ram[*offset..*offset + page.len()].copy_from_slice(page);
        }
        self.vm.cpu_entropy = s.entropy;
        self.vm.flow_event = s.event;
        self.vm.sound_cmds.clear();
        self.clock = s.clock;
        self.previous_pad = s.previous_pad;
        self.cpu = s.cpu;
        self.decisions = s.decisions;
    }
}
