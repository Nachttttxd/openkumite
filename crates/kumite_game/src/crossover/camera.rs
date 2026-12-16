//! Source-game cameras during paired actions; saved with the replay poses.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActionCamera {
    pub eye: Vec3,
    pub target: Vec3,
    pub roll: f32,
    /// Vertical field of view in radians.
    pub fov: f32,
    pub weight: f32,
}

impl ActionCamera {
    /// World transform of a right-handed camera looking along -Z.
    pub(super) fn from_world(world: glam::Mat4, fov: f32, subject: Vec3) -> Option<Self> {
        let eye = world.w_axis.truncate();
        let forward = -world.z_axis.truncate().try_normalize()?;
        let right = forward.cross(Vec3::Y).try_normalize()?;
        let up = world.y_axis.truncate().try_normalize()?;
        let roll = up.dot(right).atan2(up.dot(right.cross(forward)));
        // Place the orbit pivot near the actors so the return travels around them.
        let target = eye + forward * (subject - eye).dot(forward).max(1.);
        Some(Self { eye, target, roll, fov, weight: 1. })
    }

    fn valid(self) -> bool {
        self.eye.is_finite() && self.target.is_finite() && self.roll.is_finite() && (0.05..3.).contains(&self.fov) && (self.eye - self.target).with_y(0.).length_squared() > 1e-6
    }

    /// Return around the subjects, never through them when two directors are
    /// on opposite sides of the ring. Preserve each endpoint's framing.
    pub fn blend_from(self, eye: Vec3, target: Vec3, fov: f32) -> Self {
        if self.weight >= 1.0 {
            return self;
        }
        let w = self.weight.clamp(0.0, 1.0);
        let w = w * w * (3.0 - 2.0 * w);
        let (a, b) = (eye - target, self.eye - self.target);
        let yaw = a.x.atan2(a.z);
        let turn = (b.x.atan2(b.z) - yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        let yaw = yaw + turn * w;
        let radius = a.with_y(0.0).length() * (1.0 - w) + b.with_y(0.0).length() * w;
        let target = target.lerp(self.target, w);
        Self { eye: target + Vec3::new(yaw.sin() * radius, a.y + (b.y - a.y) * w, yaw.cos() * radius), target, roll: self.roll * w, fov: fov + (self.fov - fov) * w, weight: 1.0 }
    }
}

pub(super) fn vf_subjects(setup: &Setup, fight: &Fight) -> [Vec3; 2] {
    std::array::from_fn(|i| {
        let pose = setup.pose(i, &fight.f[i]);
        setup.fighters[i].joints.iter().position(|j| j.name == "k_kosi").and_then(|n| pose.get(n)).map_or(fight.f[i].pos + Vec3::Y, |m| m.w_axis.truncate())
    })
}

impl Match {
    /// Use Evolution's delayed two-subject camera between authored shots.
    /// The history belongs to the simulation so skipped draws and rewinds
    /// yield the same tracking. A replay stores just the sampled view.
    pub(super) fn step_fight_camera(&mut self) {
        if self.state.pair.is_some() {
            self.state.director = None;
            return;
        }
        let [a, b] = self.state.views.each_ref().map(|v| v.position);
        let floor = self.ground_height(a, 0);
        let hips = [0, 1].map(|i| self.presentation_joints(i)[0].y);
        let camera = self.state.director.get_or_insert_with(|| {
            if (b - a).dot(self.state.screen_right) >= 0. {
                vf4::camera::Camera::new(a, b, hips, floor)
            } else {
                vf4::camera::Camera::new(b, a, [hips[1], hips[0]], floor)
            }
        });
        camera.step(a, b, hips, floor, 0.1);
        let shot = ActionCamera { eye: camera.eye, target: camera.target, fov: camera.fov.to_radians(), roll: 0., weight: 1. };
        self.state.fight_camera = shot.valid().then_some(shot);
    }

    pub(super) fn new_grapple_camera(&self, i: usize) -> Option<crate::virtua_fighter::vf4::camera::Camera> {
        let Fighter::Virtua(v) = &self.fighters[i] else { return None };
        let [a, b] = vf_subjects(&v.setup, &v.fight);
        let [a, b] = if (b - a).dot(self.state.screen_right) >= 0.0 { [a, b] } else { [b, a] };
        Some(crate::virtua_fighter::vf4::camera::Camera::new(a, b, [a.y, b.y], v.setup.stage.floor_y))
    }

    pub(super) fn step_grapple_camera(&mut self) {
        let Some(pair) = self.state.pair.as_ref() else {
            // The source directors return to different normal fight views. Ease
            // the crossover's return, keeping the captured pose/camera in sync.
            if let Some(camera) = &mut self.state.action_camera {
                camera.weight -= 1.0 / 12.0;
                if camera.weight <= 0.0 {
                    self.state.action_camera = None;
                }
            }
            return;
        };
        let pos = self.state.views[pair.attacker].position;
        let floor = self.ground_height(pos, pair.attacker);
        let mut shot = match &self.fighters[pair.attacker] {
            Fighter::Doa(d, _) => {
                let (eye, target, fov) = d.camera();
                let roll = d.f.cam.e470 as i16 as f32 * std::f32::consts::TAU / 65536.;
                ActionCamera { eye, target, fov, roll, weight: 1. }
            }
            Fighter::Psx(b) => {
                let Some(shot) = b.paired_camera() else {
                    self.state.action_camera = None;
                    return;
                };
                shot
            }
            Fighter::BloodyRoar(b) => {
                let Some(shot) = b.paired_camera() else {
                    self.state.action_camera = None;
                    return;
                };
                shot
            }
            Fighter::Tekken4(t) => {
                let (eye, target, fov) = t.crossover_camera();
                ActionCamera { eye, target, fov: fov.unwrap_or(40f32.to_radians()), roll: 0., weight: 1. }
            }
            Fighter::Tekken(_, g) => {
                let (eye, forward, fov) = crate::tekken::view_camera(&g.camera.view);
                let eye = eye + Vec3::Y * floor;
                ActionCamera { eye, target: eye + forward, fov, roll: 0., weight: 1. }
            }
            Fighter::Virtua(v) => {
                let subjects = vf_subjects(&v.setup, &v.fight);
                let Some(pair) = &mut self.state.pair else { return };
                let Some(native) = &mut pair.camera else { return };
                native.step(subjects[0], subjects[1], subjects.map(|p| p.y), v.setup.stage.floor_y, 0.1);
                let mut shot = ActionCamera { eye: native.eye, target: native.target, fov: native.fov.to_radians(), roll: 0.0, weight: 1.0 };
                for i in 0..2 {
                    let f = &v.fight.f[i];
                    let Some(info) = v.setup.info(i, &f.mot.name) else { continue };
                    let frame = (f.mot.f - 1.0).max(0.0);
                    let Some(event) = info.cameras.iter().rev().find(|e| e.frame as f32 <= frame) else { continue };
                    if event.camera < 0 || event.bank != 1 {
                        continue;
                    }
                    // pp_si_camera chooses the left/right curve with playback
                    // mirror, the actor's flags and the partner's preceding
                    // frame flags (rob_mk_old, F+0x570+0x24).
                    let partner_turn = pair.previous_flags[1 - i] & 0x400000 != 0;
                    let parity = f.mot.mirror ^ (info.flags & 0x400000 != 0 && partner_turn);
                    let right = (subjects[i] - subjects[1 - i]).dot((native.target - native.eye).cross(Vec3::Y)) > 0.0;
                    let key = (i, info.id, event.frame);
                    let index = match pair.camera_request {
                        Some((actor, motion, frame, index)) if (actor, motion, frame) == key => index,
                        _ => {
                            let index = event.camera as usize * 2 + usize::from(right == parity);
                            pair.camera_request = Some((i, info.id, event.frame, index));
                            index
                        }
                    };
                    if let Some((eye, target, roll, fov)) = v.setup.cameras.grapple(index, frame, v.setup.model_transform(i, f), f.mot.mirror, v.setup.stage.floor_y) {
                        shot = ActionCamera { eye, target, roll, fov: fov.to_radians(), weight: 1.0 };
                    }
                }
                shot
            }
        };
        if !shot.valid() {
            self.state.action_camera = None;
            return;
        }
        // A foreign floor must not put the source camera beneath the arena.
        shot.eye.y = shot.eye.y.max(floor + 0.2);
        self.state.screen_right = (shot.target - shot.eye).cross(Vec3::Y).normalize_or(self.state.screen_right);
        self.state.action_camera = Some(shot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn return_from_opposite_side_keeps_camera_outside_the_fighters() {
        let target = Vec3::Y;
        for frame in 0..=12 {
            let shot = ActionCamera { eye: target - Vec3::Z * 4.0, target, fov: 0.7, roll: 0.0, weight: frame as f32 / 12.0 };
            let blended = shot.blend_from(target + Vec3::Z * 4.0, target, 0.8);
            assert!((blended.eye.distance(target) - 4.0).abs() < 0.0001);
            assert!(blended.eye.is_finite());
        }
    }
}
