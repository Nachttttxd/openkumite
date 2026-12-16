//! Render-only leg targets on the selected arena. Sample the same world pose
//! for the skin and its accessories without feeding corrections into combat.
use super::{Fighter, Match, Phase};
use crate::tekken::feet;
use glam::{Mat4, Quat, Vec3};
use std::{
    array,
    sync::{Arc, OnceLock},
};

struct Leg {
    joints: [usize; 3],
    branches: [Vec<usize>; 3],
}

impl Leg {
    fn pair(fighter: &Fighter) -> Option<[Self; 2]> {
        let rig = fighter.rig(0)?;
        Some(rig.legs()?.map(|joints| Self { joints, branches: array::from_fn(|i| rig.descendants(&joints[i..])) }))
    }

    fn solve(&self, pose: &mut [Mat4], lift: f32, tilt: Quat, forward: Vec3) {
        crate::ik::solve_leg(pose, self.joints, Mat4::IDENTITY, lift, tilt, forward, |pose, joint, pivot, q| {
            let Some(k) = self.joints.iter().position(|&n| n == joint) else { return };
            let delta = Mat4::from_rotation_translation(q, pivot - q * pivot);
            for &i in &self.branches[k] {
                if let Some(bone) = pose.get_mut(i) {
                    *bone = delta * *bone;
                }
            }
        });
    }
}

/// Cache per lineup, with separate joint indices for human and Beast forms.
#[derive(Default)]
pub struct FootPlacement {
    grid: feet::GroundIndex,
    legs: [[OnceLock<Option<[Leg; 2]>>; 2]; 2],
    poses: [Option<Vec<Mat4>>; 2],
}

impl FootPlacement {
    pub fn update(&mut self, game: &Match, ground: Option<&Arc<Vec<Vec3>>>) {
        let ground = ground.filter(|g| !g.is_empty());
        self.poses = [None, None];
        if ground.is_none() && game.doa2_ground.is_none() && game.floor.is_none() {
            return;
        }
        let surface = ground.map(|g| self.grid.surface(g));
        for (i, f) in game.fighters.iter().enumerate() {
            let v = &game.views[i];
            // Authored partner poses must follow the thrower's hands. A replay
            // preserves these overrides and both fighters' airborne state.
            if v.air || v.down || game.pose_override[i].is_some() {
                continue;
            }
            if let (Fighter::Tekken(_, t), Some(surface)) = (f, surface.as_ref()) {
                // Keep the mesh-specific sole probes and twist bones for PS1 Tekken and Tag.
                let (mut pose, place) = t.pose(0);
                let place = feet::plant_body(&t.bodies[0], &mut pose, place, *surface, t.shown_floor(0));
                self.poses[i] = Some(pose.into_iter().map(|m| place * m).collect());
                continue;
            }
            if !matches!(game.phase, Phase::Ready | Phase::Fight | Phase::Ko | Phase::Replay) {
                continue;
            }
            let Some(legs) = self.legs[i][f.form_index()].get_or_init(|| Leg::pair(f)) else { continue };
            let floor = game.ground_height(v.position, i);
            let sample = |p: Vec3| {
                if let Some(g) = &game.doa2_ground {
                    (g.height(p.x, p.z), Vec3::from(g.normal(p.x, p.z)))
                } else if let Some(surface) = &surface {
                    surface.under(p, floor + 0.6).unwrap_or((floor, Vec3::Y))
                } else {
                    (game.ground_height(p, i), Vec3::Y)
                }
            };
            let mut pose = game.own_world_pose(i);
            if plant(&mut pose, legs, floor, v.forward, sample) {
                f.finish_paired_skin(&mut pose);
                self.poses[i] = Some(pose);
            }
        }
    }

    pub fn joints(&self, game: &Match, seat: usize) -> [Vec3; 6] {
        game.pose_joints(seat, self.pose(game, seat))
    }

    pub fn pose<'a>(&'a self, game: &'a Match, seat: usize) -> Option<&'a [Mat4]> {
        game.pose_override[seat].as_deref().or(self.poses[seat].as_deref())
    }
}

/// Some skeletons place both ankle pivots almost 20 cm above the soles.
/// Use the lower ankle as a reference, then fade out over 15 cm of lift.
fn plant(pose: &mut [Mat4], legs: &[Leg; 2], floor: f32, forward: Vec3, sample: impl Fn(Vec3) -> (f32, Vec3)) -> bool {
    if legs.iter().flat_map(|leg| leg.joints).any(|i| i >= pose.len()) {
        return false;
    }
    let ankles = legs.each_ref().map(|leg| pose[leg.joints[2]].w_axis.truncate());
    if !ankles.iter().all(|p| p.is_finite()) {
        return false;
    }
    let clearance = (ankles[0].y.min(ankles[1].y) - floor + 0.025).clamp(0.15, 0.25);
    let targets = ankles.map(|ankle| {
        let w = (1. - (ankle.y - floor - clearance) / 0.15).clamp(0., 1.);
        if w <= 0. {
            return None;
        }
        let (height, normal) = sample(ankle);
        let normal = normal.normalize_or(Vec3::Y);
        if !height.is_finite() || normal.y < 0.5 || (height - floor).abs() > 0.6 {
            return None;
        }
        let q = Quat::from_rotation_arc(Vec3::Y, normal);
        let tilt = Quat::IDENTITY.slerp(q, w * (0.52 / q.angle_between(Quat::IDENTITY).max(0.52)));
        Some(((height - floor) * w, tilt))
    });
    if targets.iter().flatten().all(|&(dy, q)| dy.abs() < 1e-4 && q.xyz().length_squared() < 1e-8) {
        return false;
    }
    // Lower the pelvis with the lower foot instead of stretching the downhill leg.
    let base = targets.iter().flatten().map(|t| t.0).reduce(f32::min).unwrap_or(0.);
    for bone in pose.iter_mut() {
        bone.w_axis.y += base * bone.w_axis.w;
    }
    for (leg, target) in legs.iter().zip(targets) {
        if let Some((dy, q)) = target {
            leg.solve(pose, dy - base, q, forward);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stance() -> ([Leg; 2], Vec<Mat4>) {
        let legs = [0, 3].map(|i| Leg { joints: [i, i + 1, i + 2], branches: [vec![i, i + 1, i + 2], vec![i + 1, i + 2], vec![i + 2]] });
        let pose = [-0.24, 0.24].into_iter().flat_map(|x| [[1., 0.], [0.55, 0.12], [0.1, 0.]].map(|[y, z]| Mat4::from_translation(Vec3::new(x, y + 4., z)))).collect();
        (legs, pose)
    }

    #[test]
    fn two_heights_keep_leg_lengths_and_sole_slope() {
        let (legs, mut pose) = stance();
        let at = |m: Mat4| m.w_axis.truncate();
        let before = pose.clone();
        let normal = Vec3::new(-0.2, 1., 0.).normalize();
        assert!(plant(&mut pose, &legs, 4., Vec3::Z, |p| (if p.x < 0. { 3.94 } else { 4.12 }, normal)));
        for (i, height) in [(2, 4.04), (5, 4.22)] {
            let ankle = at(pose[i]);
            assert!((ankle.y - height).abs() < 0.001, "{ankle:?}");
            assert!(ankle.with_y(0.).distance(at(before[i]).with_y(0.)) < 0.001);
            assert!(pose[i].y_axis.truncate().distance(normal) < 0.001);
            for k in [i - 2, i - 1] {
                let length = |p: &[Mat4]| at(p[k]).distance(at(p[k + 1]));
                assert!((length(&before) - length(&pose)).abs() < 0.0001);
            }
        }
    }

    #[test]
    fn straight_leg_bends_toward_the_fighter_front() {
        let (legs, mut pose) = stance();
        pose[4].w_axis.z = 0.;
        assert!(plant(&mut pose, &legs, 4., Vec3::Z, |p| (if p.x > 0. { 4.1 } else { 4. }, Vec3::Y)));
        assert!(pose[4].w_axis.z > 0.);
        assert!((pose[5].w_axis.y - 4.2).abs() < 0.001);
        assert!(pose[5].w_axis.z.abs() < 0.001);
    }

    #[test]
    fn high_ankle_pivots_still_plant_both_feet() {
        let (legs, mut pose) = stance();
        for bone in &mut pose {
            bone.w_axis.y += 0.10;
        }
        pose[5].w_axis.y += 0.01;
        assert!(plant(&mut pose, &legs, 4., Vec3::Z, |p| (4. + 0.25 * p.x, Vec3::Y)));
        assert!((pose[2].w_axis.y - 4.14).abs() < 0.001);
        assert!((pose[5].w_axis.y - 4.27).abs() < 0.001);
    }

    #[test]
    fn level_floor_and_airborne_kick_keep_the_motion() {
        let (legs, mut pose) = stance();
        let same = pose.clone();
        assert!(!plant(&mut pose, &legs, 4., Vec3::Z, |_| (4., Vec3::Y)));
        assert_eq!(pose, same);
        pose[5].w_axis.y += 0.8;
        let kick = pose.clone();
        assert!(!plant(&mut pose, &legs, 4., Vec3::Z, |p| (if p.x > 0. { 4.2 } else { 4. }, Vec3::Y)));
        assert_eq!(pose, kick);
    }
}
