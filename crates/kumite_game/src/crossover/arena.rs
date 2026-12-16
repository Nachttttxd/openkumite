//! Arena constraints are evaluated in world metres, independently of player order.
use super::*;
impl Match {
    pub fn ground_height(&self, p: Vec3, seat: usize) -> f32 {
        if let Some(g) = &self.state.doa2_ground {
            return g.height(p.x, p.z);
        }
        let y = self.state.spawn[seat].y;
        self.state.floor.as_ref().map_or(y, |f| f.under(p * 1000., y * 1000.) / 1000.)
    }

    pub fn cage_position(&self, p: Vec3) -> Vec3 {
        let Some(cage) = &self.state.doa2_cage else { return p };
        let [x, z] = cage.confine(p.x, p.z);
        Vec3::new(x, p.y, z)
    }

    pub(super) fn constrain(&mut self, before: [Vec3; 2]) {
        if self.state.ring_out.is_some() || self.state.pair.is_some() {
            return;
        }
        let mut now = self.fighters.each_ref().map(Fighter::position);
        let d = (now[1] - now[0]).with_y(0.0);
        let dist = d.length();
        let axis = d.normalize_or(self.state.screen_right);
        let [player_body, other_body] = self.fighters.each_ref().map(Fighter::body);
        let overlap = kumite_sim::crossover::body_overlap(&player_body, &other_body, axis);
        // Native T4 push-out resolves half the penetration each frame. Keep a
        // root minimum too, while gradual limb separation avoids a visual snap.
        let distance = (0.72 - dist).max((overlap * 0.5).min(0.2)).max(0.0);
        let down: [bool; 2] = std::array::from_fn(|i| match &self.fighters[i] {
            Fighter::Virtua(v) => matches!(v.fight.f[0].state, vf4::fight::State::Down | vf4::fight::State::Landed | vf4::fight::State::Rising),
            _ => self.state.views[i].down,
        });
        let share = match down {
            [false, true] => 1.,
            [true, false] => 0.,
            _ => 0.5,
        };
        now[0] -= axis * distance * share;
        now[1] += axis * distance * (1.0 - share);
        for k in 0..2 {
            if self.state.enclosed || self.state.doa2_cage.is_some() {
                let corrected = if self.state.enclosed { self.vf().map_or(now[k], |v| v.setup.stage.crossover_wall_position(before[k], now[k], 0.35)) } else { self.cage_position(now[k]) };
                if corrected.distance_squared(now[k]) > 1e-8 {
                    self.state.wall_contacts[k] += 1;
                }
                now[k] = corrected;
            }
            if let Some(w) = &self.state.walls {
                // Sweep the root through the walk grid so a fast lunge cannot tunnel.
                let from = before[k];
                let to = now[k];
                let steps = (from.distance(to) / 0.05).ceil().clamp(1.0, 512.0) as u32;
                let mut safe = from;
                for j in 1..=steps {
                    let p = from.lerp(to, j as f32 / steps as f32);
                    // A millimetre of clearance prevents root-offset rounding from
                    // putting the corrected fighter back across a cell boundary.
                    if [Vec3::ZERO, Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z].iter().any(|d| w.blocked(p * 1000.0 + *d)) {
                        self.state.wall_contacts[k] += 1;
                        break;
                    }
                    safe = p;
                }
                now[k].x = safe.x;
                now[k].z = safe.z;
            }
            let old = self.fighters[k].position();
            self.shift(k, now[k] - old);
            let floor = self.ground_height(now[k], k);
            self.fighters[k].floor(floor, self.state.doa2_ground.is_some());
        }
    }
    pub(super) fn stage_boundaries(&mut self, before: [Vec3; 2]) {
        if self.state.pair.is_some() && self.state.ring_out.is_none() {
            self.grapple_boundaries(before);
            return;
        }
        if !self.state.vf4_walls || self.state.enclosed || self.state.ring_out.is_some() {
            return;
        }
        self.refresh();
        let mut out = [false; 2];
        for k in 0..2 {
            if let Fighter::Virtua(v) = &mut self.fighters[k] {
                let pos = v.fight.f[0].pos;
                out[k] = v.fight.crossover_stage(&v.setup, self.state.phase == Phase::Fight);
                if v.fight.f[0].pos.distance_squared(pos) > 1e-8 {
                    self.state.wall_contacts[k] += 1;
                }
                continue;
            }
            let delta = self.state.views[k].position - before[k];
            let body: Vec<_> = self.state.views[k].hurt.iter().map(|b| kumite_sim::crossover::Sweep { from: b.to - delta, ..*b }).collect();
            let can_break = self.state.fence_break_window[k] > 0;
            let Some(v) = self.vf_mut() else { return };
            let (push, broke) = v.fight.crossover_external_walls(&v.setup, &body, can_break);
            if push.length_squared() > 1e-8 {
                self.state.wall_contacts[k] += 1;
                self.shift(k, push);
            }
            if broke {
                self.state.fence_break_window[k] = 0;
                self.state.fence_rebound[k] = true;
                match &mut self.fighters[k] {
                    Fighter::Tekken4(t) => t.fight.p[0].crossover_rebound(),
                    Fighter::Tekken(_, g) => g.fight.crossover_rebound(),
                    _ => {}
                }
            }
            self.state.views[k] = self.fighters[k].view();
            if self.state.fence_rebound[k] {
                if !broke && !self.state.views[k].down && !self.state.views[k].air {
                    self.state.fence_rebound[k] = false;
                } else if let Some([x0, x1, z0, z1]) = self.vf().and_then(|v| v.setup.stage.ring) {
                    let mut keep = Vec3::ZERO;
                    for b in &self.state.views[k].hurt {
                        let d = b.to.clamp(Vec3::new(x0 + 0.01, f32::NEG_INFINITY, z0 + 0.01), Vec3::new(x1 - 0.01, f32::INFINITY, z1 - 0.01)) - b.to;
                        if d.x.abs() > keep.x.abs() {
                            keep.x = d.x;
                        }
                        if d.z.abs() > keep.z.abs() {
                            keep.z = d.z;
                        }
                    }
                    self.shift(k, keep);
                }
            }
            out[k] = !self.state.fence_rebound[k] && self.vf().is_some_and(|v| v.setup.stage.crossover_ringout(&self.state.views[k].hurt));
        }
        self.refresh();
        if self.state.phase == Phase::Fight
            && let Some(k) = out.iter().position(|&o| o)
        {
            self.award_ringout(k);
        }
    }

    pub(super) fn award_ringout(&mut self, loser: usize) {
        self.state.ring_out = Some(loser);
        self.state.ring_outs[loser] += 1;
        self.state.winner = Some(1 - loser);
        self.state.wins[1 - loser] += 1;
        self.state.phase = Phase::Ko;
        self.state.phase_frame = 0;
        self.state.ko_move_frames = 0;
        if self.fighters[loser].title() != Title::Vf4 {
            // No VF4 animation IDs cross the boundary. Enter this fighter's
            // native knockdown and let the shared arena lower its floor.
            use kumite_sim::crossover::{Attack, Level};
            let hit = Contact {
                attacker: 1 - loser,
                blocked: false,
                counter: false,
                point: self.state.views[loser].position,
                attack: Attack {
                    name: "ring_out".into(),
                    level: Level::Mid,
                    damage: 0,
                    native_damage: 0,
                    impulses: None,
                    turn: None,
                    limb: 0,
                    stun: 0,
                    knockdown: true,
                    counter_knockdown: true,
                    rise: None,
                    counter_stun: 0,
                    guard_stun: 0,
                    kick: None,
                    counter_damage: 0,
                    unblockable: true,
                    volumes: vec![],
                },
            };
            self.fighters[loser].receive(&hit, &self.state.views[1 - loser]);
        }
        log::info!("crossover ring out P{}: winner P{}, score {:?}", loser + 1, 2 - loser, self.state.wins);
    }

    /// A foreign body off the ring floor falls to the floor outside (out_floor_y): the ring-out's loser, and after the
    /// fight's end either foreign seat whose root left the ring (VF4 judges ring-outs in the fight only, 0x11c3b0).
    pub(super) fn step_ringout_drop(&mut self) {
        if !self.state.vf4_walls {
            return;
        }
        let Some((ring, gravity, out_floor)) = self.vf().map(|v| (v.setup.stage.ring, v.setup.common.gravity, v.setup.stage.out_floor_y)) else { return };
        for k in 0..2 {
            // (a native VF4 seat falls by its own fight)
            if self.fighters[k].title() == Title::Vf4 {
                continue;
            }
            // (its root off the ring floor: a limb over a walled edge is not)
            let p = self.state.views[k].position;
            let off = ring.is_some_and(|[x0, x1, z0, z1]| p.x < x0 || p.x > x1 || p.z < z0 || p.z > z1);
            if self.state.ring_out == Some(k) && !off {
                // VF4's ring-out carries the loser over the edge before it falls (0x11c3b0: launched out by its ring-out
                // speed, 0.03 a frame): a body still over the ring floor never drops through it
                let out = if p.x.abs() > p.z.abs() { Vec3::new(p.x.signum(), 0.0, 0.0) } else { Vec3::new(0.0, 0.0, p.z.signum()) };
                self.shift(k, out * 0.03);
                continue;
            }
            if self.state.phase == Phase::Fight || !off {
                continue;
            }
            self.state.out_speed[k] += gravity;
            self.state.out_drop[k] = (self.state.out_drop[k] - self.state.out_speed[k]).max(out_floor - self.state.spawn[k].y);
            let floor = self.state.spawn[k].y + self.state.out_drop[k];
            self.fighters[k].floor(floor, true);
        }
    }
}
