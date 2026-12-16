//! Two-bone foot placement. The caller supplies its own joint hierarchy,
//! including any helper bones and the world-to-pose transform.
use glam::{Mat3, Mat4, Quat, Vec3};

pub(crate) fn solve_leg(pose: &mut [Mat4], [thigh, shin, foot]: [usize; 3], inv: Mat4, lift: f32, tilt: Quat, pole: Vec3, mut rotate: impl FnMut(&mut [Mat4], usize, Vec3, Quat)) {
    let was = turn_of(pose[foot]);
    let (h, k, a) = (pose[thigh].w_axis.truncate(), pose[shin].w_axis.truncate(), pose[foot].w_axis.truncate());
    let target = a + inv.transform_vector3(Vec3::Y * lift);
    let (ta, tb) = ((k - h).length(), (a - k).length());
    if ta.min(tb) <= 0.0002 || !ta.is_finite() || !tb.is_finite() || (target - h).length_squared() < 1e-10 {
        return;
    }
    let reach = (target - h).length().clamp((ta - tb).abs() + 1e-4, ta + tb - 1e-4);
    // Preserve the animated knee plane. A straight leg uses the requested
    // bend direction as its pole, as the original pose has no plane.
    let axis = (k - h).cross(a - h).try_normalize().unwrap_or_else(|| pole.cross(a - h).normalize_or_zero());
    if axis != Vec3::ZERO {
        let angle = |x: Vec3, y: Vec3| x.normalize_or_zero().dot(y.normalize_or_zero()).clamp(-1.0, 1.0).acos();
        let want = ((ta * ta + tb * tb - reach * reach) / (2.0 * ta * tb)).clamp(-1.0, 1.0).acos();
        let turn = angle(h - k, a - k) - want;
        rotate(pose, shin, k, Quat::from_axis_angle(axis, turn));
    }
    let a = pose[foot].w_axis.truncate();
    rotate(pose, thigh, h, Quat::from_rotation_arc((a - h).normalize_or_zero(), (target - h).normalize_or_zero()));
    // Restore the animated foot orientation before applying the slope.
    let (up, n) = (inv.transform_vector3(Vec3::Y).normalize_or_zero(), inv.transform_vector3(tilt * Vec3::Y).normalize_or_zero());
    let back = was * turn_of(pose[foot]).inverse();
    rotate(pose, foot, pose[foot].w_axis.truncate(), Quat::from_rotation_arc(up, n) * back);
}

/// A matrix's turn (its scale left out).
fn turn_of(m: Mat4) -> Quat {
    Quat::from_mat3(&Mat3::from_cols(m.x_axis.truncate().normalize_or_zero(), m.y_axis.truncate().normalize_or_zero(), m.z_axis.truncate().normalize_or_zero())).normalize()
}
