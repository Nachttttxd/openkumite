//! BR3 can turn a confirmed strike into two linked motions. The partner
//! switches to the attacker's motion bank and can outlast the hold flags.
use super::*;
use crate::crossover::retarget::Rig;

pub(super) struct Drive {
    partner_action: u32,
    pub(super) finished: bool,
    view: View,
    pose: Vec<Mat4>,
}

impl Runtime {
    // Until both roles have finished, map each pose through one fixed arena
    // basis. Re-aiming at the partner every frame spins the entire move.
    pub(super) fn drive(&self, prior: Option<&Drive>, other_health: i32, local: Mat4) -> Option<Drive> {
        let [me, target] = self.slots;
        let r = &self.vm.ram;
        if prior.is_none() && !self.vm.guest_holds(self.slots) {
            return None;
        }
        let action = r.r32(target + 0x220);
        let partner_action = prior.map_or(action, |d| d.partner_action);
        let flags = r.r32(target + 0x128);
        let finished = r.r32(me + 0x128) & 0x4000_0000 == 0 && action != partner_action;
        let model = r.r32(target + 0x110);
        let base = r.r32(model + 0x1c);
        let (_, count) = self.vm.guest_skeleton(target);
        let pose: Vec<_> = (0..count.min(512)).map(|j| local * matrix(r, base + 64 * j)).collect();
        let head = pose.get(self.vm.model_slot_index(model, 6) as usize).map(|m| m.w_axis.truncate());
        let position = local.transform_point3(point(r, target + 0x180).with_y(0.));
        let hurt = volumes(r, r.r32(target + 0x154), false, local).0;
        // The opener was already scored by the referee. Consume only the new
        // scripted damage for this native tick, including the landing frame.
        let delta = r.ri32(target + 0x258).clamp(0, 200) * HP_SCALE;
        let health = (other_health - delta).max(0);
        let view = View { position, health, hurt, head, down: flags & 0x800 != 0 || (finished && flags & 0x38000 != 0), air: flags & 0x200 != 0, ..Default::default() };
        Some(Drive { partner_action, finished, view, pose })
    }

    fn partner_rig(&self) -> Rig {
        // Read the stand-in's own skeleton. The attacker's bones, especially
        // in Beast form, need not have the same indices or rest orientations.
        let r = &self.vm.ram;
        let (table, count) = self.vm.guest_skeleton(self.slots[1]);
        let mut bind: Vec<Mat4> = Vec::new();
        let mut bones = Vec::new();
        for i in 0..count.min(512) {
            let bone = table + 0x90 * i;
            let p = r.r32(bone + 8);
            let parent = (p < i).then_some(p as usize);
            let slot = usize::try_from(r.ri16(bone + 0xc)).ok();
            let local = matrix(r, bone + 0x10);
            let world = parent.map_or(local, |p| bind[p] * local);
            bind.push(world);
            bones.push(Bone { slot, parent, inverse_bind: world.inverse() });
        }
        Rig::br3(&bones)
    }
}

impl Fighter {
    /// Op 19 writes the view in the same centimetre space as the two models.
    /// Invert it before placing it in the current arena, including any wall push.
    pub(in crate::crossover) fn paired_camera(&self) -> Option<crate::crossover::ActionCamera> {
        use crate::bloody_roar::fight::br3::scene3d::VIEW;
        let rt = self.runtime.as_ref()?;
        let r = &rt.vm.ram;
        let origin = point(r, rt.slots[0] + 0x180).with_y(0.);
        let f = self.state.forward;
        let basis = Mat4::from_cols(f.extend(0.), Vec3::Y.extend(0.), f.cross(Vec3::Y).extend(0.), self.state.position.extend(1.));
        let world = basis * Mat4::from_translation(-origin) * matrix(r, VIEW).inverse();
        crate::crossover::ActionCamera::from_world(world, rt.vm.field_fov(), self.state.position)
    }

    pub(in crate::crossover) fn driving(&self) -> bool {
        self.state.live.as_ref().and_then(|s| s.drive.as_ref()).is_some_and(|d| !d.finished)
    }

    pub(in crate::crossover) fn drive_rig(&self) -> Option<Rig> {
        self.runtime.as_ref().map(|rt| rt.partner_rig())
    }

    pub(in crate::crossover) fn drive_pose(&self) -> Vec<Mat4> {
        let Some(d) = self.state.live.as_ref().and_then(|s| s.drive.as_ref()) else { return vec![] };
        let world = Mat4::from_translation(self.state.position);
        d.pose.iter().map(|m| world * *m).collect()
    }

    pub(in crate::crossover) fn drive_view(&self) -> Option<View> {
        let mut view = self.state.live.as_ref()?.drive.as_ref()?.view.clone();
        view.forward = (-view.position).with_y(0.).normalize_or(-self.state.forward);
        view.position += self.state.position;
        view.head = view.head.map(|p| p + self.state.position);
        for h in &mut view.hurt {
            h.to += self.state.position;
            h.from = h.to;
        }
        Some(view)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::bloody_roar::fight::br3::GameImage;

    #[test]
    fn linked_motion_outlasts_the_hold_and_applies_the_landing_once() {
        let [a, b] = [0x400000, 0x402000];
        let mut rt = Runtime {
            vm: Box::new(Machine::with_ram(Ram::default(), Box::new(GameImage(Default::default())))),
            slots: [a, b],
            brain: 0,
            initial: Box::default(),
            cpu: false,
            decisions: Default::default(),
            previous_pad: 0,
            clock: Clock::new(50),
        };
        let axis = Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let hp = 8701;
        rt.vm.ram.w32(a + 0x128, 0x4000_0001);
        assert!(rt.drive(None, hp, axis).is_none());
        // Bakuryu's 399 starts the held role in the attacker's motion bank.
        rt.vm.ram.w32(b + 0x128, 0x108000);
        rt.vm.ram.w32(b + 0x220, 4575);
        rt.vm.ram.wv4(b + 0x180, [140., 0., 0., 1.]);
        let grab = rt.drive(None, hp, axis).unwrap();
        assert!(grab.view.position.abs_diff_eq(Vec3::NEG_Z * 1.4, 1e-5));
        assert_eq!(grab.view.health, hp);
        // The partner loses the held bit long before the last blow.
        rt.vm.ram.w32(b + 0x128, 0x8000);
        rt.vm.ram.w32(b + 0x258, 17);
        let blow = rt.drive(Some(&grab), hp, axis).unwrap();
        assert_eq!(blow.view.health, hp - 17 * HP_SCALE);
        assert!(!blow.finished);
        rt.vm.ram.w32(a + 0x128, 1);
        rt.vm.ram.w32(b + 0x258, 0);
        let fall = rt.drive(Some(&blow), blow.view.health, axis).unwrap();
        assert!(!fall.finished);
        assert_eq!(fall.view.health, blow.view.health);
        rt.vm.ram.w32(b + 0x220, 74);
        rt.vm.ram.w32(b + 0x258, 1);
        let land = rt.drive(Some(&fall), fall.view.health, axis).unwrap();
        assert!(land.finished && land.view.down);
        assert_eq!(land.view.health, hp - 18 * HP_SCALE);
        assert!(rt.drive(None, land.view.health, axis).is_none());
    }
}
