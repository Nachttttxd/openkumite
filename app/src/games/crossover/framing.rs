//! Fit the shared Cross-fight camera to the displayed poses, including KO replays.
use super::{Camera, Vec3};

/// Fit the displayed bodies to the four sides of the shot, preserving
/// the original lens, angle and roll when possible. The roots can be
/// far outside the frame in a throw. Solve for the smallest pullback
/// that admits a horizontal and vertical translation in the view plane.
pub(super) fn frame_action(cam: &mut Camera, aspect: f32, bodies: [[Vec3; 6]; 2], floor: f32) {
    let view = cam.view();
    let tan = (cam.fov_y * 0.5).tan();
    let side = 0.94 * aspect;
    let (up, down) = (0.60, 0.87);
    let (mut left, mut right, mut top, mut bottom) = (f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for p in bodies.into_iter().flatten() {
        let v = view.transform_point3(p);
        left = left.max(-v.x + 0.12 + side * tan * v.z);
        right = right.max(v.x + 0.12 + side * tan * v.z);
        top = top.max(v.y + 0.15 + up * tan * v.z);
        bottom = bottom.max(-v.y + 0.11 + down * tan * v.z);
    }
    let extra = ((left + right) / (2. * side)).max((top + bottom) / (up + down)).max(0.);
    let x = (right - side * extra).max(0.) - (left - side * extra).max(0.);
    let y = (top - up * extra).max(0.) - (bottom - down * extra).max(0.);
    let offset = view.row(0).truncate() * x + view.row(1).truncate() * y + view.row(2).truncate() * (extra / tan);
    cam.eye += offset;
    cam.target += offset;
    // A low-angle shot may now be under a raised platform. Keep the
    // pivot at the actors' depth, then recheck the lens after lifting.
    if cam.eye.y < floor + 0.35 {
        let focus = bodies[0][0].midpoint(bodies[1][0]);
        let axis = -view.row(2).truncate();
        cam.target = cam.eye + axis * (focus - cam.eye).dot(axis).max(1.);
        cam.eye.y = floor + 0.35;
        let view = cam.view();
        let mut half = tan;
        for p in bodies.into_iter().flatten() {
            let v = view.transform_point3(p);
            let limit = ((v.x.abs() + 0.12) / side).max((v.y + 0.15) / up).max((-v.y + 0.11) / down);
            half = half.max(limit / (-v.z).max(0.1));
        }
        cam.fov_y = 2. * half.atan();
    }
}

/// A spinning attacker can circle a stationary root. Fit the entire path
/// of the hips plus room for the limbs so each turn keeps a steady zoom.
/// Pull back along the view axis without changing the camera pitch.
pub(super) fn frame_bodies(cam: &mut Camera, aspect: f32, pair: [Vec3; 2], bodies: [([Vec3; 6], Option<Vec3>); 2]) {
    let view = cam.view();
    let tangent = (cam.fov_y * 0.5).tan() * aspect * 0.92;
    let normal = (1.0 + tangent * tangent).sqrt();
    let mut back = 0f32;
    let toward_eye = view.row(2).truncate().with_y(0.).normalize_or_zero();
    let mut bounds = [None; 2];
    for ((root, (joints, _)), bound) in pair.into_iter().zip(&bodies).zip(&mut bounds) {
        let hips = joints[0];
        let radius = (hips - root).with_y(0.).length();
        if radius > 0.7 {
            // Include the near and far extents in the vertical fit too.
            // Otherwise the camera bobs as the feet approach the lens.
            let near = toward_eye * (radius + 0.35);
            let high = joints.iter().map(|p| p.y).fold(root.y, f32::max);
            let low = joints.iter().map(|p| p.y).fold(root.y, f32::min);
            *bound = Some([root.with_y(high) + near, root.with_y(low) + near, root.with_y(high) - near, root.with_y(low) - near]);
            let centre = view.transform_point3(root.with_y(hips.y));
            back = back.max((centre.x.abs() + (radius + 0.65) * normal) / tangent + centre.z);
        }
    }
    let offset = view.row(2).truncate() * back;
    cam.eye += offset;
    cam.target += offset;
    let points = bodies.into_iter().flat_map(|(joints, top)| joints.into_iter().chain(top));
    frame_duel(cam, aspect, pair, points.chain(bounds.into_iter().flatten().flatten()));
}

/// Roots can stay on the deck while a lift carries the victim several metres
/// overhead. Project both players together so a high throw keeps the thrower
/// visible, including on narrow screens and at opposite walls.
fn frame_duel(cam: &mut Camera, aspect: f32, pair: [Vec3; 2], points: impl Iterator<Item = Vec3>) {
    let view = cam.view();
    let mut half = (cam.fov_y * 0.5).tan();
    for p in pair {
        let v = view.transform_point3(p);
        half = half.max((v.x.abs() + 0.7) / (-v.z * aspect * 0.92).max(0.1));
    }
    cam.fov_y = 2.0 * half.atan();
    fit_vertical(cam, points.chain(pair), 0.62, 0.85, 0.19, 0.12);
}

/// The Tag root stays close to the ground through some somersaults.
/// Use the actual joints, also during replay, and allow extra space at
/// the bottom for the winner banner when the fighter kneels.
pub(super) fn frame_fighter(cam: &mut Camera, points: impl Iterator<Item = Vec3>, winner: bool) {
    let (upper, lower) = if winner { (0.88, 0.51) } else { (0.66, 0.88) };
    fit_vertical(cam, points, upper, lower, 0.14, 0.09);
}

fn fit_vertical(cam: &mut Camera, points: impl Iterator<Item = Vec3>, upper: f32, lower: f32, headroom: f32, footroom: f32) {
    let view = cam.view();
    let half = (cam.fov_y * 0.5).tan();
    let (mut top, mut bottom) = (0f32, 0f32);
    for p in points {
        let v = view.transform_point3(p);
        top = top.max(v.y + headroom + upper * v.z * half);
        bottom = bottom.max(-v.y + footroom + lower * v.z * half);
    }
    // At the new depth both projected limits must be satisfied at once.
    let extra = (top + bottom) / (upper + lower);
    let offset = view.row(1).truncate() * (top - upper * extra) + view.row(2).truncate() * (extra / half);
    cam.eye += offset;
    cam.target += offset;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_angle_throw_cannot_dolly_below_a_raised_stage() {
        for aspect in [4. / 3., 16. / 9.] {
            let floor = 1.07;
            let mut cam = Camera::new(Vec3::new(0., floor + 0.2, 2.), Vec3::new(0., floor + 1.13, 0.), 0.6);
            let feet = Vec3::Y * floor;
            let high = feet + Vec3::Y * 3.3;
            frame_action(&mut cam, aspect, [[feet; 6], [high; 6]], floor);
            assert!(cam.eye.y >= floor + 0.2);
            let vp = cam.projection(aspect) * cam.view();
            assert!(vp.project_point3(high).y < 0.60);
            assert!(vp.project_point3(feet).y > -0.88);
        }
    }

    #[test]
    fn fast_orbit_fits_both_edges_without_zooming_on_each_turn() {
        for aspect in [4. / 3., 16. / 9.] {
            for seat in 0..2 {
                let mut distance = None;
                for step in 0..64 {
                    let angle = step as f32 * std::f32::consts::TAU / 64.;
                    let radial = Vec3::new(angle.sin(), 0., angle.cos());
                    let mut cam = Camera::new(Vec3::new(0., 1.55, 4.2), Vec3::Y * 0.9, 40f32.to_radians());
                    let mut bodies = [([Vec3::Y; 6], None); 2];
                    let hips = Vec3::Y + radial * 2.01;
                    let hand = hips + radial * 0.64;
                    bodies[seat] = ([hips, hips + Vec3::Y * 0.55, hips - Vec3::Y, hips - Vec3::Y, hand, hand], None);
                    frame_bodies(&mut cam, aspect, [Vec3::ZERO; 2], bodies);
                    let vp = cam.projection(aspect) * cam.view();
                    assert!(vp.project_point3(hand).x.abs() < 0.92);
                    let z = *distance.get_or_insert(cam.eye.z);
                    assert!((cam.eye.z - z).abs() < 0.001);
                }
            }
        }
    }

    #[test]
    fn overhead_hold_and_beast_jump_fit_in_both_seat_orders() {
        for aspect in [4. / 3., 16. / 9., 21. / 9.] {
            for h in [3.5, 6.9] {
                let floor = 4.;
                let pair = [Vec3::new(-0.8, floor, 0.), Vec3::new(0.8, floor, 0.)];
                for seat in 0..2 {
                    let mut cam = Camera::new(Vec3::new(0., floor + 1.55, 4.2), Vec3::Y * (floor + 0.9), 40f32.to_radians());
                    let top = pair[seat] + Vec3::Y * h + Vec3::Z * 0.45;
                    let feet = pair[1 - seat] + Vec3::Z * 0.3;
                    frame_duel(&mut cam, aspect, pair, [top, feet].into_iter());
                    let vp = cam.projection(aspect) * cam.view();
                    assert!(vp.project_point3(top).y < 0.62);
                    assert!(vp.project_point3(feet).y > -0.85);
                }
            }
        }
    }

    #[test]
    fn aerial_attack_and_crouched_winner_clear_the_hud() {
        for winner in [false, true] {
            let mut cam = Camera::new(Vec3::new(0., 1.65, 3.2), Vec3::Y * 1.3, 40f32.to_radians());
            let top = Vec3::Y * if winner { 1.1 } else { 3.4 };
            frame_fighter(&mut cam, [Vec3::ZERO, top].into_iter(), winner);
            let vp = cam.projection(16. / 9.) * cam.view();
            assert!(vp.project_point3(top).y < if winner { 0.88 } else { 0.66 });
            assert!(vp.project_point3(Vec3::ZERO).y > if winner { -0.51 } else { -0.88 });
        }
    }

    #[test]
    fn tall_beast_stays_below_health_bar() {
        let mut cam = Camera::new(Vec3::new(0., 1.55, 4.2), Vec3::Y * 0.9, 40f32.to_radians());
        let pair = [Vec3::NEG_X * 0.8, Vec3::X * 0.8];
        frame_duel(&mut cam, 4. / 3., pair, [pair[1] + Vec3::Y * 3.].into_iter());
        let vp = cam.projection(4. / 3.) * cam.view();
        assert!(vp.project_point3(pair[1] + Vec3::Y * 3.).y < 0.601);
        assert!(vp.project_point3(pair[0]).y > -1.);
    }

    #[test]
    fn both_walls_and_lifted_partner_fit_below_the_hud() {
        let pair = [Vec3::NEG_X * 6.37, Vec3::X * 6.37];
        for aspect in [1.0, 4.0 / 3.0, 16.0 / 9.0] {
            let mut cam = Camera::new(Vec3::new(0., 1.55, 12.), Vec3::Y * 0.9, 40f32.to_radians());
            frame_duel(&mut cam, aspect, pair, std::iter::empty());
            let vp = cam.projection(aspect) * cam.view();
            for p in pair {
                assert!(vp.project_point3(p).x.abs() < 0.92);
            }
            let mut cam = Camera::new(Vec3::new(0., 1., 4.), Vec3::Y, 40f32.to_radians());
            let lift = Vec3::Y * 3.4;
            frame_duel(&mut cam, aspect, [Vec3::ZERO, Vec3::X * 0.5], [lift].into_iter());
            let vp = cam.projection(aspect) * cam.view();
            assert!(vp.project_point3(lift).y < 0.6);
            assert!(vp.project_point3(Vec3::ZERO).y > -1.0);

            let mut cam = Camera::new(Vec3::new(0., 1., 4.), Vec3::Y * 1.65, 40f32.to_radians());
            let landing = Vec3::Z;
            frame_duel(&mut cam, aspect, [Vec3::ZERO, Vec3::X * 0.5], [landing].into_iter());
            let vp = cam.projection(aspect) * cam.view();
            assert!(vp.project_point3(landing).y > -0.85);
        }
    }
}
