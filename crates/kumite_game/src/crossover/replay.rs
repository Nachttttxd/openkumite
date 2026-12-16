//! Presentation snapshots belong to the two selected controllers. A KO replay
//! never copies a command interpreter, a CPU task or an inactive game.
use super::*;
/// A DOA2 side as replayed: its fighters and their faces, hands and chests (the voices' mouths play back with them).
type Doa2Shown = ([doa2::commands::Side; 2], [[doa2::face::Morph; 2]; 2], [[doa2::face::Hand; 2]; 2], [doa2::face::Chest; 2]);

fn doa2_shown(f: &doa2::commands::Fight) -> Doa2Shown {
    (f.sides, f.faces, f.hands, f.chests)
}

fn doa2_show(f: &mut doa2::commands::Fight, s: Doa2Shown) {
    (f.sides, f.faces, f.hands, f.chests) = s;
}

#[derive(Clone)]
pub(super) enum Presentation {
    Tekken(Box<[tekken::Snapshot; 2]>),
    Tekken4(Box<tekken::t4::CrossoverSnapshot>),
    Virtua(Box<vf4::fight::Fighter>),
    Doa(Box<Doa2Shown>),
    BloodyRoar(Box<br3::State>),
    Psx(Box<psx::Display>),
}

impl Presentation {
    pub(super) fn capture(f: &Fighter) -> Self {
        match f {
            Fighter::Tekken(_, g) => Self::Tekken(Box::new([g.snapshot(0), g.snapshot(1)])),
            Fighter::Tekken4(t) => Self::Tekken4(Box::new(t.crossover_snapshot())),
            Fighter::Virtua(v) => Self::Virtua(Box::new(v.fight.f[0].clone())),
            Fighter::Doa(d, _) => Self::Doa(Box::new(doa2_shown(&d.f))),
            Fighter::Psx(b) => Self::Psx(Box::new(b.snapshot())),
            Fighter::BloodyRoar(b) => Self::BloodyRoar(Box::new(b.state.clone())),
        }
    }
    fn show(&self, f: &mut Fighter, next: Option<&Self>, position: Vec3) {
        match (self, f) {
            (Self::Tekken(a), Fighter::Tekken(_, g)) => {
                g.display = Some(if let Some(Self::Tekken(b)) = next { std::array::from_fn(|i| tekken::Snapshot { root: (a[i].root + b[i].root) * 0.5, ..a[i] }) } else { **a })
            }
            (Self::Tekken4(a), Fighter::Tekken4(t)) => t.crossover_restore(a),
            (Self::Virtua(a), Fighter::Virtua(v)) => {
                v.fight.f[0].clone_from(a);
                if let Some(Self::Virtua(b)) = next {
                    v.fight.f[0].pos = (a.pos + b.pos) * 0.5;
                }
            }
            (Self::Doa(a), Fighter::Doa(d, _)) => doa2_show(&mut d.f, **a),
            (Self::Psx(a), Fighter::Psx(b)) => b.show(a, position),
            (Self::BloodyRoar(a), Fighter::BloodyRoar(b)) => {
                b.state.clone_from(a);
                b.state.position = position;
            }
            _ => debug_assert!(false, "controller changed during replay"),
        }
    }
}
pub(super) struct ReplayFrame {
    hits: Vec<Contact>,
    seats: [Presentation; 2],
    positions: [Vec3; 2],
    axis: Vec3,
    air_and_down: [(bool, bool); 2],
    fences: Option<[bool; 24]>,
    pose_override: [Option<Vec<glam::Mat4>>; 2],
    camera: Option<ActionCamera>,
    fight_camera: Option<ActionCamera>,
}
impl Match {
    pub const REPLAY_CAPACITY: usize = 300;
    pub(super) fn fences(&self) -> Option<[bool; 24]> {
        self.vf().filter(|_| self.state.vf4_walls).map(|v| v.fight.crossover_fences())
    }
    fn restore_fences(&mut self, fences: Option<[bool; 24]>) {
        if let (Some(fences), Some(v)) = (fences, self.vf_mut()) {
            v.fight.crossover_restore_fences(fences);
        }
    }
    pub(super) fn record(&mut self) {
        if self.state.replay.len() == Self::REPLAY_CAPACITY {
            self.state.replay.pop_front();
        }
        self.state.replay.push_back(Arc::new(ReplayFrame {
            hits: self.state.hits.clone(),
            seats: self.fighters.each_ref().map(Presentation::capture),
            positions: self.state.views.each_ref().map(|v| v.position),
            axis: self.state.screen_right,
            air_and_down: self.state.views.each_ref().map(|v| (v.air, v.down)),
            fences: self.fences(),
            pose_override: self.state.pose_override.clone(),
            camera: self.state.action_camera,
            fight_camera: self.state.fight_camera,
        }));
    }
    pub(super) fn display_frame(&mut self, index: usize) {
        self.restore_fences(self.state.replay[index].fences);
        let (a, b) = (&self.state.replay[index], &self.state.replay[index + 1]);
        let half = self.state.phase_frame % 2 == 1;
        for i in 0..2 {
            let position = if half { a.positions[i].midpoint(b.positions[i]) } else { a.positions[i] };
            self.state.views[i].position = position;
            (self.state.views[i].air, self.state.views[i].down) = a.air_and_down[i];
            a.seats[i].show(&mut self.fighters[i], half.then_some(&b.seats[i]), position);
        }
        self.state.pose_override.clone_from(&a.pose_override);
        self.state.action_camera = a.camera;
        self.state.fight_camera = a.fight_camera;
        self.state.screen_right = a.axis;
    }
    pub(super) fn finish_replay(&mut self) {
        let fences = self.state.after_fences.take();
        self.restore_fences(fences);
        if let Some(last) = self.state.after_replay.take() {
            for (f, s) in self.fighters.iter_mut().zip(last) {
                if let Fighter::Tekken(_, g) = f {
                    g.display = None;
                } else {
                    let position = match &s {
                        Presentation::BloodyRoar(b) => b.position,
                        Presentation::Psx(b) => b.place.position,
                        _ => Vec3::ZERO,
                    };
                    s.show(f, None, position);
                }
            }
        }
    }
    pub(super) fn replay_index(&self) -> usize {
        self.state.replay_start + self.state.phase_frame as usize / 2
    }

    /// Number of recorded fight ticks back from the last live frame.
    /// The transition tick still displays the end of the knockout.
    pub fn replay_age(&self) -> Option<usize> {
        if self.state.phase != Phase::Replay || self.state.phase_frame == 0 {
            return None;
        }
        self.state.replay.len().checked_sub(1 + self.replay_index())
    }

    /// Presentation alone can replay contacts. Live damage, hit counts and
    /// audio use the simulation events exactly once.
    pub fn displayed_hits(&self) -> &[Contact] {
        if self.state.phase == Phase::Replay && self.state.phase_frame > 0 {
            return self.state.replay.get(self.replay_index()).map_or(&[], |f| f.hits.as_slice());
        }
        &self.state.hits
    }
}
