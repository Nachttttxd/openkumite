//! Experimental crossover-v1 contract. World coordinates are metres, damage is in
//! basis points of full health. The match resolves both attacks from one snapshot.
//! Native command/motion drivers retain ownership of their fighter's animation.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    High,
    Mid,
    Low,
    SpecialLow,
    Ground,
}

#[derive(Clone, Copy, Debug)]
pub struct Sweep {
    pub from: Vec3,
    pub to: Vec3,
    pub radius: f32,
}

impl Sweep {
    /// Follow the same material points along a moving limb on both frames.
    /// Space samples by at most one radius, including the ends.
    pub fn along(self, end: Self) -> impl Iterator<Item = Self> {
        let length = self.from.distance(end.from).max(self.to.distance(end.to));
        let radius = self.radius.min(end.radius).max(0.001);
        let n = ((length / radius).ceil() as u32).clamp(1, 32);
        (0..=n).map(move |k| {
            let t = k as f32 / n as f32;
            Self { from: self.from.lerp(end.from, t), to: self.to.lerp(end.to, t), radius: self.radius + (end.radius - self.radius) * t }
        })
    }
}

/// Horizontal force transferred across engines; vertical launch physics stay native.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Impulse {
    pub speed: f32,
    pub travel: f32,
}
/// A foreign hit's remaining displacement, in the receiving engine's millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Impact {
    speed: f32,
    left: f32,
}
impl Impact {
    pub fn from_hit(hit: &Contact) -> Option<Self> {
        let impulse = hit.attack.impulses?.get(if hit.blocked { 2 } else { usize::from(hit.counter) }).copied()?;
        (impulse.speed.is_finite() && impulse.travel.is_finite()).then_some(Self { speed: impulse.speed.max(0.0) * 1000.0, left: impulse.travel.max(0.0) * 1000.0 })
    }
    pub fn step(&mut self, distance: f32) -> f32 {
        let take = distance.abs().min(self.speed).min(self.left);
        self.left -= take;
        distance.signum() * take
    }
}

#[derive(Clone, Debug)]
pub struct Attack {
    pub name: String,
    pub level: Level,
    pub damage: i32,
    /// Source-game points, for the original impact effects and audio.
    pub native_damage: i32,
    /// Source horizontal impulse limits, in metres: hit, counter hit, guard.
    pub impulses: Option<[Impulse; 3]>,
    /// The source game's push off straight away from the attacker, a turn about +Y (radians): hit, counter hit, guard;
    /// `None` when that game does not say (the victim's own reaction then decides).
    pub turn: Option<[f32; 3]>,
    pub limb: u32,
    /// Whether a hold should match a kick or a hand strike, when the source knows.
    pub kick: Option<bool>,
    pub stun: u32,
    pub knockdown: bool,
    pub counter_knockdown: bool,
    /// A knockdown's own reaction in its game: how far the hips rise over their first height, as a share of it (a
    /// launch high, a blow down to the floor or a crumple near 0); `None` when that game does not say.
    pub rise: Option<f32>,
    pub counter_stun: u32,
    pub guard_stun: u32,
    /// Counter damage in basis points, after rounding in the source game.
    pub counter_damage: i32,
    pub unblockable: bool,
    pub volumes: Vec<Sweep>,
}

#[derive(Clone, Debug, Default)]
pub struct View {
    pub position: Vec3,
    /// Facing vector, independent of the source game's yaw convention.
    pub forward: Vec3,
    pub health: i32,
    pub crouch: bool,
    pub guard: bool,
    pub down: bool,
    pub air: bool,
    pub attacking: bool,
    pub invulnerable: bool,
    pub hurt: Vec<Sweep>,
    pub attack: Option<Attack>,
    /// The head bone's place, where the other fighter's head looks (None: not given by this game's adapter).
    pub head: Option<Vec3>,
    /// A blow begun but not live yet: its attack (no volumes) and the frames until its first live frame (None: none, or
    /// not given by this game's adapter).
    pub windup: Option<(Attack, u32)>,
}

#[derive(Clone, Debug)]
pub struct Contact {
    pub attacker: usize,
    pub blocked: bool,
    pub counter: bool,
    pub point: Vec3,
    pub attack: Attack,
}

/// A native grab window. The source game's paired controller owns the throw
/// after contact; a guarding opponent can be grabbed, a crouching one cannot.
#[derive(Clone, Debug)]
pub struct Grab {
    pub name: String,
    pub volumes: Vec<Sweep>,
}

impl Grab {
    pub fn touches(&self, victim: &View) -> bool {
        victim.health > 0 && !victim.invulnerable && !victim.down && !victim.air && !victim.crouch && self.volumes.iter().any(|s| victim.hurt.iter().any(|h| impact(*s, *h).is_some()))
    }
}

impl View {
    /// The Tekken adapters supply one snapshot per step. Advance matching
    /// hurt spheres from the previous displayed pose, after stage corrections.
    pub fn sweep_from(&mut self, previous: &[Sweep]) {
        if self.hurt.len() == previous.len() {
            for (sphere, old) in self.hurt.iter_mut().zip(previous) {
                sphere.from = old.to;
            }
        }
    }
}

/// First contact of two spheres on the same frame interval. Return the
/// shared surface point, even for a point strike against a large sphere.
fn impact(a: Sweep, b: Sweep) -> Option<(f32, Vec3)> {
    let p = a.from - b.from;
    let d = (a.to - b.to) - p;
    let radius = a.radius + b.radius;
    let c = p.length_squared() - radius * radius;
    let t = if c <= 0. {
        0.
    } else {
        let approach = -p.dot(d);
        if approach <= 0. {
            return None;
        }
        let discriminant = approach * approach - d.length_squared() * c;
        if discriminant < 0. {
            return None;
        }
        // Smaller quadratic root, avoiding cancellation near the surface.
        c / (approach + discriminant.sqrt())
    };
    if !(0.0..=1.0).contains(&t) {
        return None;
    }
    let a_center = a.from.lerp(a.to, t);
    let b_center = b.from.lerp(b.to, t);
    let point = if radius > 0. { a_center.lerp(b_center, a.radius / radius) } else { a_center };
    Some((t, point))
}

fn first_impact(strikes: &[Sweep], hurt: &[Sweep]) -> Option<Vec3> {
    strikes.iter().flat_map(|s| hurt.iter().filter_map(move |h| impact(*s, *h))).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, point)| point)
}

/// Separation along the fighters' horizontal axis for overlapping native body
/// spheres. Limb poses matter even when the two animation roots are far apart.
pub fn body_overlap(a: &[Sweep], b: &[Sweep], axis: Vec3) -> f32 {
    let mut depth = 0.0f32;
    for a in a {
        for b in b {
            let d = b.to - a.to;
            let r = a.radius + b.radius;
            if d.length_squared() >= r * r {
                continue;
            }
            let along = d.dot(axis);
            let perpendicular = (d.length_squared() - along * along).max(0.0);
            depth = depth.max((r * r - perpendicular).max(0.0).sqrt() - along);
        }
    }
    depth
}

pub fn contacts(pair: [&View; 2]) -> Vec<Contact> {
    let mut hits = Vec::new();
    for a in 0..2 {
        let (me, victim) = (pair[a], pair[1 - a]);
        let Some(attack) = &me.attack else { continue };
        if me.health <= 0 {
            continue;
        }
        if victim.health <= 0 || victim.invulnerable || (attack.level == Level::High && victim.crouch) || (attack.level == Level::Low && victim.air) || (victim.down != (attack.level == Level::Ground))
        {
            continue;
        }
        let point = first_impact(&attack.volumes, &victim.hurt);
        let Some(point) = point else { continue };
        let front = victim.forward.dot(me.position - victim.position) > 0.0;
        let level_guard = match attack.level {
            Level::High | Level::Mid => !victim.crouch,
            Level::Low => victim.crouch,
            Level::SpecialLow => true,
            Level::Ground => false,
        };
        let blocked = victim.guard && front && !victim.air && level_guard && !attack.unblockable;
        let counter = !blocked && victim.attacking;
        let mut attack = attack.clone();
        if counter {
            attack.damage = attack.counter_damage;
            attack.knockdown = attack.counter_knockdown;
            attack.stun = attack.counter_stun;
        }
        hits.push(Contact { attacker: a, blocked, counter, point, attack });
    }
    hits
}

fn level(mask: u32) -> Level {
    if mask & posture::STAND_GUARD != 0 && mask & posture::CROUCH_GUARD != 0 {
        Level::SpecialLow
    } else if mask & posture::CROUCH_GUARD != 0 {
        Level::Low
    } else if mask & posture::CROUCHING == 0 {
        Level::High
    } else {
        Level::Mid
    }
}

impl Fight {
    pub fn crossover_grab(&self, body: &BodyVolumes) -> Option<Grab> {
        let f = &self.fighters[0];
        let m = f.current_move(&self.data);
        if m.damage_type != 1 || f.connected {
            return None;
        }
        let mut segments = f.attack_segments(&self.data);
        f.pair_segments_into(&self.data, &body.bones, &mut segments);
        (!segments.is_empty()).then(|| Grab { name: m.anim.clone(), volumes: segments.into_iter().map(|(from, to)| Sweep { from: from / 1000.0, to: to / 1000.0, radius: 0.0 }).collect() })
    }

    pub fn crossover_begin_throw(&mut self, other: &View) {
        let f = &mut self.fighters[1];
        let mut partner = Fighter::new(f.moveset.clone(), f.max_health, other.position.with_y(0.0) * 1000.0, other.forward.x.atan2(other.forward.z), 1);
        partner.floor = other.position.y * 1000.0;
        partner.health = ((i64::from(other.health) * i64::from(partner.max_health) + 9999) / 10000) as i32;
        partner.guard_input = true;
        partner.grabbed = Some(other.position * 1000.0);
        *f = partner;
        self.fighters[0].connected = true;
        self.fighters[0].opponent.unthrowable = false;
    }

    pub fn crossover_pair_recovered(&self) -> bool {
        self.fighters.iter().all(|f| !f.locked && !f.thrown && f.air.is_none() && f.current_move(&self.data).damage_type != 1)
    }

    pub fn crossover_release(&mut self, position: Vec3, facing: Vec3, health: i32, down: bool) {
        let f = &mut self.fighters[0];
        let mut released = Fighter::new(f.moveset.clone(), f.max_health, position.with_y(0.0) * 1000.0, facing.x.atan2(facing.z), f.side);
        released.floor = position.y * 1000.0;
        released.health = ((i64::from(health) * i64::from(released.max_health) + 9999) / 10000) as i32;
        if down {
            if let Some((index, _)) = self
                .data
                .common
                .moves
                .iter()
                .enumerate()
                .find(|(index, m)| m.posture.raw & posture::LYING != 0 && m.damage == 0 && released.resolve(m.next.alias).is_some_and(|c| c.bank == Bank::Common && c.index == *index))
            {
                released.play(Current { bank: Bank::Common, index });
            }
        }
        *f = released;
    }

    /// Advance only seat zero's native controller. The other game's fighter is
    /// observed through a value snapshot, never advanced as a second match.
    pub fn crossover_step(&mut self, pad: Pad, other: &View, anim: &dyn Animations) {
        self.frame += 1;
        self.hits.clear();
        let gd = self.data.clone();
        let f = &mut self.fighters[0];
        let before = f.root();
        // Several views can be requested within a tick (walls, grabs, hit
        // reactions). Only advancing the controller may change the start
        // of a Tag pair whose first bone is the previous-frame endpoint.
        f.last_bones = anim.volumes(f, &gd).map(|body| body.bones).unwrap_or_default();
        f.opponent = Opponent {
            root: other.position * 1000.0,
            position: other.position * 1000.0,
            yaw: other.forward.x.atan2(other.forward.z),
            posture: if other.down {
                posture::LYING
            } else if other.crouch {
                posture::CROUCHING
            } else {
                posture::STANDING
            },
            airborne: other.air,
            unthrowable: other.invulnerable || other.air,
            mask: if other.attacking { 0x17 } else { 0 },
            ..Default::default()
        };
        f.pair_dist = Some(before.distance(f.opponent.root) as i32);
        f.step(&gd, Pad { buttons: pad.buttons & !input::TAG, ..pad }, (other.position * 1000.0 - before).dot(self.screen_right) > 0.0, anim, &mut self.objects);
        f.push_back();
        let basis = f.root_yaw;
        f.track(&gd, Some([before, other.position * 1000.0]), false);
        if f.rebase_root || basis != f.root_yaw {
            f.root_motion(&gd, anim);
        }
        f.struck_last = false;
        (f.struck, f.whiffed, f.pushed, f.grabbed) = (false, false, false, None);
    }

    /// A Tekken 4 arena (TTT fighters in Tekken 4, OpenKumite's own): seat zero's root kept off the walk grid's cells it
    /// moved into from `before`, on the floor under it, and a reaction against a wall played as Tekken 4's wall
    /// reaction (`struck`: the damage of a hit taken this frame), as [`Fight::step_with`] does both.
    /// shortcut: its walls break no breakable object; upgrade with the T4 fight's breaks.
    pub fn crossover_arena(&mut self, before: Vec3, struck: Option<i32>, anim: &dyn Animations) {
        if let Some(w) = self.walls.clone() {
            let f = &mut self.fighters[0];
            let now = f.root();
            if w.crosses_wall(before, now) {
                f.shift_on_stage(Vec3::new(before.x - now.x, 0.0, before.z - now.z));
            }
        }
        if let Some(floor) = self.floor.clone() {
            let f = &mut self.fighters[0];
            f.floor = floor.under(f.position + f.offset, f.floor);
        }
        if let Some(w) = self.walls.clone().filter(|w| !w.segments.is_empty()) {
            let frame = self.frame;
            self.fighters[0].t4_wall(&w, struck.is_some(), struck.unwrap_or(0), &|_| false, frame, &|n, f| anim.root(n, f, false, false));
        }
    }

    pub fn crossover_view(&self, body: &BodyVolumes) -> View {
        self.crossover_view_at(body, 0)
    }

    pub fn crossover_view_at(&self, body: &BodyVolumes, side: usize) -> View {
        let gd = &self.data;
        let f = &self.fighters[side];
        let m = f.current_move(gd).clone();
        let mut segments = f.attack_segments(gd);
        f.pair_segments_into(gd, &body.bones, &mut segments);
        let p = f.posture(gd);
        let crouched = usize::from(f.opponent.posture & posture::CROUCHING != 0);
        let reaction = |slot| gd.reactions.entries.get(m.reaction.index).and_then(|e| e.victims.get(slot)).and_then(|a| f.resolve(*a)).and_then(|c| f.moves(gd, c.bank).moves.get(c.index));
        let falls = |r: Option<&Move>| r.is_some_and(|r| r.bytes_18.jump_start != 0 || r.posture.raw & posture::LYING != 0);
        let lock = |slot| reaction(slot).map_or(12, |r| r.frames.max(1));
        let knockdown = falls(reaction(crouched));
        View {
            position: f.root() / 1000.0,
            forward: Vec3::new(f.yaw.sin(), 0.0, f.yaw.cos()),
            health: ((i64::from(f.health.max(0)) * 10000) / i64::from(f.max_health.max(1))) as i32,
            crouch: p & posture::CROUCHING != 0,
            guard: p & posture::GUARDS != 0,
            down: p & posture::LYING != 0 && f.air.is_none(),
            air: f.air.is_some() || f.airborne_flag(gd),
            attacking: m.damage > 0 && m.active[0] > 0 && f.frame <= m.active[1],
            invulnerable: f.invulnerable > 0,
            hurt: body.hurt.iter().map(|s| Sweep { from: s.centre / 1000.0, to: s.centre / 1000.0, radius: s.radius / 1000.0 }).collect(),
            attack: (!segments.is_empty() && m.damage_type != 1 && m.damage > 0).then(|| Attack {
                name: m.anim.clone(),
                // (the hit mask's low bits against the victim's posture, 0x800442A4: a lying one's too)
                level: if f.opponent.posture & posture::LYING != 0 && m.attack_mask.mask & posture::LYING != 0 { Level::Ground } else { level(m.attack_mask.mask) },
                damage: m.damage * 10000 / (f.max_health / ONE).max(1),
                native_damage: m.damage,
                impulses: None,
                // (its reaction entry's angle turns the push off straight away, as crossover_hit's: -angle about +Y)
                turn: gd.reactions.entries.get(m.reaction.index).map(|e| [-(e.params.first().copied().unwrap_or(0) as f32) * std::f32::consts::TAU / 65536.0; 3]),
                limb: m.attack.as_ref().and_then(|a| a.header_bytes.first()).copied().unwrap_or(0),
                stun: lock(crouched),
                knockdown,
                counter_knockdown: falls(reaction(2 + crouched)),
                rise: None,
                counter_stun: lock(2 + crouched),
                guard_stun: lock(10 + crouched),
                kick: None,
                counter_damage: m.damage * 10000 / (f.max_health / ONE).max(1) * 120 / 100,
                unblockable: m.attack_mask.mask & posture::GUARDS == 0,
                volumes: segments.into_iter().map(|(from, to)| Sweep { from: from / 1000.0, to: to / 1000.0, radius: 0.0 }).collect(),
            }),
            // the first push sphere is the head's
            head: body.push.first().map(|s| s.centre / 1000.0),
            windup: None,
        }
    }

    pub fn crossover_rebound(&mut self) {
        let f = &mut self.fighters[0];
        f.set_pushback(&self.data, None);
        if let Some(air) = &mut f.air {
            air.drift = 0.0;
            air.step = [0; 2];
        }
    }

    pub fn crossover_connected(&mut self, blocked: bool, counter: bool) {
        let f = &mut self.fighters[0];
        f.connected = true;
        f.landed = Some(!blocked);
        f.landed_counter = counter;
    }

    /// Map an external strike to the closest native reaction family. This is an
    /// explicit crossover policy; no VF4 reaction identifier is a Tekken alias.
    pub fn crossover_hit(&mut self, hit: &Contact, attacker: Vec3) {
        let gd = &self.data;
        let f = &mut self.fighters[0];
        let crouch = f.posture(gd) & posture::CROUCHING != 0;
        let slot = if hit.blocked {
            10
        } else if hit.counter {
            2
        } else {
            0
        } + usize::from(crouch);
        let damage = (i64::from(hit.attack.damage) * i64::from(f.max_health) / 10000) as i32;
        if !hit.blocked {
            f.health = f.health.saturating_sub(damage).max(0);
        }
        let native_damage = damage / ONE;
        let candidate = gd
            .common
            .moves
            .iter()
            .filter(|m| m.damage > 0 && m.damage_type != 1 && level(m.attack_mask.mask) == hit.attack.level)
            .filter_map(|m| {
                let alias = *gd.reactions.entries.get(m.reaction.index)?.victims.get(slot)?;
                let to = f.resolve(alias)?;
                let reaction = f.moves(gd, to.bank).moves.get(to.index)?;
                let down = reaction.bytes_18.jump_start != 0 || reaction.posture.raw & posture::LYING != 0;
                Some(((m.damage - native_damage).abs() + if down != hit.attack.knockdown && !hit.blocked { 1000 } else { 0 }, alias, to, m.reaction.index, m.hitstop))
            })
            .min_by_key(|c| c.0);
        let airborne = f.air.is_some() || f.airborne_flag(gd);
        if let Some((_, alias, to, reaction, hitstop)) = candidate {
            f.start_reaction(to, alias);
            f.new_motion = true;
            f.freeze = if f.health == 0 { 1 } else { hitstop.max(1) };
            f.held = f.health != 0 && hitstop > 0;
            let entry = &gd.reactions.entries[reaction];
            let curve = entry
                .params
                .get(if hit.blocked {
                    6
                } else if hit.counter {
                    3
                } else {
                    1
                })
                .copied()
                .unwrap_or(-1);
            // (a foreign blow's own push turn, when its game gives one, not the stand-in move's)
            let own = |t: [f32; 3]| -t.get(if hit.blocked { 2 } else { usize::from(hit.counter) }).copied().unwrap_or(0.0);
            let angle = hit.attack.turn.map_or(entry.params.first().copied().unwrap_or(0) as f32 * std::f32::consts::TAU / 65536.0, own);
            let away = (f.root() - attacker * 1000.0).with_y(0.0).normalize_or_zero();
            let direction = glam::Vec2::from_angle(angle).rotate(glam::Vec2::new(away.x, away.z));
            let push = gd.reactions.pushback_curves.entries.iter().find(|c| c.index as i32 == curve).map(|curve| Pushback { curve: curve.clone(), frame: 0, direction, tag: None });
            f.set_pushback(gd, push);
            if hit.blocked || hit.counter {
                f.mode = 7;
            }
        }
        if f.health == 0 {
            let alias = f.moveset.fixed.ko_collapse;
            if let Some(to) = f.resolve(alias) {
                f.start_reaction(to, alias);
            }
        }
        f.invulnerable = 4;
        f.hit_flash = if hit.blocked { 0 } else { 8 };
        if !hit.blocked {
            f.stun = (native_damage.unsigned_abs() + f.stun / 2).min(0x42);
            f.stun_timer = 0;
        }
        f.struck_in_move = true;
        f.struck_last = true;
        f.reacting = true;
        f.crossover_impact = Impact::from_hit(hit);
        // Air hits use Tekken's own pop/landing controller and gravity.
        if airborne && !hit.blocked && f.health > 0 {
            let gd = self.data.clone();
            let strike_down = hit.attack.volumes.first().map_or(0.0, |s| (s.from.y - s.to.y) * 1000.0);
            self.fighters[1].position = attacker * 1000.0;
            self.fighters[1].floor = 0.0;
            self.fighters[1].offset = Vec3::ZERO;
            self.juggle_hit(&gd, AirHit { victim: 0, attacker: 1, damage: native_damage, quadrant: 0, strike_down, angle: 0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_surface_contact_is_independent_of_volume_order() {
        let jab = Sweep { from: Vec3::NEG_X, to: Vec3::X, radius: 0.05 };
        let arm = Sweep { from: Vec3::NEG_X * 0.35, to: Vec3::NEG_X * 0.35, radius: 0.1 };
        let chest = Sweep { from: Vec3::ZERO, to: Vec3::ZERO, radius: 0.2 };
        let slow = Sweep { to: Vec3::ZERO, ..jab };
        for (strikes, body) in [([jab, slow], [arm, chest]), ([slow, jab], [chest, arm])] {
            let p = first_impact(&strikes, &body);
            assert!(p.is_some_and(|p| p.distance(Vec3::NEG_X * 0.45) < 0.00001));
        }
        let point = Sweep { radius: 0., ..jab };
        assert!(impact(point, chest).is_some_and(|(t, p)| (t - 0.4).abs() < 0.00001 && (p.x + 0.2).abs() < 0.00001));
    }

    #[test]
    fn two_moving_spheres_must_cross_at_the_same_time() {
        let jab = Sweep { from: Vec3::NEG_X, to: Vec3::X, radius: 0.05 };
        let step = Sweep { from: Vec3::NEG_Z, to: Vec3::Z, radius: 0.1 };
        assert!(impact(jab, step).is_some());
        assert!(impact(jab, Sweep { to: Vec3::Z * 3., ..step }).is_none());
        assert!(impact(jab, Sweep { from: Vec3::Y * 0.151, to: Vec3::Y * 0.151, ..step }).is_none());
        assert!(impact(jab, jab).is_some_and(|(time, point)| time == 0. && point == jab.from));
        let mut body = View { hurt: vec![Sweep { from: step.to, ..step }], ..Default::default() };
        body.sweep_from(&[Sweep { to: step.from, ..step }]);
        assert!(impact(jab, body.hurt[0]).is_some());
    }

    #[test]
    fn body_push_uses_limb_positions_and_vertical_clearance() {
        let body = |p| Sweep { from: p, to: p, radius: 0.2 };
        let a = [body(Vec3::new(0.5, 0.7, 0.0))];
        let b = [body(Vec3::new(0.6, 0.7, 0.0))];
        assert!((body_overlap(&a, &b, Vec3::X) - 0.3).abs() < 1e-6);
        let airborne = [body(Vec3::new(0.6, 1.2, 0.0))];
        assert_eq!(body_overlap(&a, &airborne, Vec3::X), 0.0);
    }

    #[test]
    fn standing_grabs_bypass_guard_but_miss_crouch_air_and_invulnerability() {
        let grab = Grab { name: "grab".into(), volumes: vec![Sweep { from: Vec3::new(-1.0, 1.0, 0.0), to: Vec3::new(1.0, 1.0, 0.0), radius: 0.0 }] };
        let standing = View { health: 10000, guard: true, hurt: vec![Sweep { from: Vec3::Y, to: Vec3::Y, radius: 0.2 }], ..Default::default() };
        assert!(grab.touches(&standing));
        for victim in [
            View { crouch: true, ..standing.clone() },
            View { air: true, ..standing.clone() },
            View { down: true, ..standing.clone() },
            View { invulnerable: true, ..standing.clone() },
            View { health: 0, ..standing.clone() },
        ] {
            assert!(!grab.touches(&victim));
        }
    }

    #[test]
    fn swept_contacts_trade_and_respect_guard_height() {
        let attack = Attack {
            name: "jab".into(),
            level: Level::High,
            damage: 500,
            native_damage: 10,
            impulses: None,
            turn: None,
            limb: 0,
            stun: 12,
            knockdown: false,
            counter_knockdown: false,
            rise: None,
            counter_stun: 12,
            guard_stun: 12,
            kick: None,
            counter_damage: 600,
            unblockable: false,
            volumes: vec![Sweep { from: Vec3::new(-1.0, 1.0, 0.0), to: Vec3::new(1.0, 1.0, 0.0), radius: 0.05 }],
        };
        let a = View { position: Vec3::NEG_X, forward: Vec3::X, health: 10000, hurt: vec![Sweep { from: Vec3::Y, to: Vec3::Y, radius: 0.2 }], attack: Some(attack), ..Default::default() };
        let mut b = View { position: Vec3::X, forward: Vec3::NEG_X, ..a.clone() };
        let trade = contacts([&a, &b]);
        assert_eq!(trade.len(), 2);
        assert!(trade[0].point.distance(Vec3::new(-0.2, 1., 0.)) < 1e-5);
        b.guard = true;
        assert!(contacts([&a, &b])[0].blocked);
        b.crouch = true;
        assert!(!contacts([&a, &b]).iter().any(|c| c.attacker == 0));
        b.crouch = false;
        b.forward = Vec3::X;
        assert!(!contacts([&a, &b])[0].blocked);
    }
}
