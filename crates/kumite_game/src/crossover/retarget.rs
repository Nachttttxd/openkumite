//! Bind-space retargeting of a throw's authored partner onto the foreign rig.
//! Limb lengths and mesh scale remain those of the receiving fighter.
use glam::{Mat3, Mat4, Quat, Vec3};
use kumite_assets::Character;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Joint {
    Hips,
    Waist,
    Chest,
    Head,
    CollarL,
    ArmL,
    ElbowL,
    HandL,
    CollarR,
    ArmR,
    ElbowR,
    HandR,
    ThighL,
    KneeL,
    FootL,
    ToeL,
    ThighR,
    KneeR,
    FootR,
    ToeR,
}

fn tekken(name: &str, t4: bool) -> Option<Joint> {
    use Joint::*;
    Some(if t4 {
        match name {
            "bone_012" => Hips,
            "bone_000" => Waist,
            "bone_001" => Chest,
            "bone_003" => Head,
            "bone_004" => CollarL,
            "bone_005" => ArmL,
            "bone_006" => ElbowL,
            "bone_007" => HandL,
            "bone_008" => CollarR,
            "bone_009" => ArmR,
            "bone_010" => ElbowR,
            "bone_011" => HandR,
            "bone_013" => ThighL,
            "bone_014" => KneeL,
            "bone_015" => FootL,
            "bone_016" => ToeL,
            "bone_017" => ThighR,
            "bone_018" => KneeR,
            "bone_019" => FootR,
            "bone_020" => ToeR,
            _ => return None,
        }
    } else {
        match name {
            "pelvis" => Hips,
            "root" => Waist,
            "chest" => Chest,
            "head" => Head,
            "clavicle_A" => CollarL,
            "upperarm_A" => ArmL,
            "forearm_A" => ElbowL,
            "hand_A" => HandL,
            "clavicle_B" => CollarR,
            "upperarm_B" => ArmR,
            "forearm_B" => ElbowR,
            "hand_B" => HandR,
            "thigh_A" => ThighL,
            "shin_A" => KneeL,
            "foot_A" => FootL,
            "thigh_B" => ThighR,
            "shin_B" => KneeR,
            "foot_B" => FootR,
            _ => return None,
        }
    })
}

fn virtua(name: &str) -> Option<Joint> {
    use Joint::*;
    // The VF4 bind faces -Z; Tekken's faces +Z. Its named l/r sides
    // consequently exchange sides when the bind frames are aligned.
    Some(match name {
        "k_kosi" => Hips,
        "STN_MUNE" => Waist,
        "k_mune" => Chest,
        "j_kubi" => Head,
        "k_waki_r" => CollarL,
        "j_kata_r" => ArmL,
        "j_ude_r" => ElbowL,
        "k_te_r" => HandL,
        "k_waki_l" => CollarR,
        "j_kata_l" => ArmR,
        "j_ude_l" => ElbowR,
        "k_te_l" => HandR,
        "j_momo_r" => ThighL,
        "j_sune_r" => KneeL,
        "k_asi_r" => FootL,
        "k_toe_r" => ToeL,
        "j_momo_l" => ThighR,
        "j_sune_l" => KneeR,
        "k_asi_l" => FootR,
        "k_toe_l" => ToeR,
        _ => return None,
    })
}

/// Dead or Alive 2's costume nodes: `_R` is the fighter's right, as VF4's `_r` (no collars, waist or toes).
fn doa2(name: &str) -> Option<Joint> {
    use Joint::*;
    Some(match name {
        "pelvis" => Hips,
        "chest" => Chest,
        "head" => Head,
        "upperarm_R" => ArmL,
        "forearm_R" => ElbowL,
        "hand_R" => HandL,
        "upperarm_L" => ArmR,
        "forearm_L" => ElbowR,
        "hand_L" => HandR,
        "thigh_R" => ThighL,
        "shin_R" => KneeL,
        "foot_R" => FootL,
        "thigh_L" => ThighR,
        "shin_L" => KneeR,
        "foot_L" => FootR,
        _ => return None,
    })
}

fn br3_joint(b: &super::br3::Bone) -> Option<Joint> {
    use Joint::*;
    Some(match b.slot? {
        1 => Hips,
        4 => Waist,
        5 => Chest,
        6 => Head,
        7 => CollarL,
        8 => ArmL,
        9 => ElbowL,
        10 => HandL,
        11 => CollarR,
        12 => ArmR,
        13 => ElbowR,
        14 => HandR,
        15 => ThighL,
        16 => KneeL,
        17 => FootL,
        18 => ThighR,
        19 => KneeR,
        20 => FootR,
        _ => return None,
    })
}

impl Joint {
    fn distal(self) -> Option<Self> {
        use Joint::*;
        Some(match self {
            ArmL => ElbowL,
            ElbowL => HandL,
            ArmR => ElbowR,
            ElbowR => HandR,
            ThighL => KneeL,
            KneeL => FootL,
            ThighR => KneeR,
            KneeR => FootR,
            _ => return None,
        })
    }
}

impl super::Match {
    /// Camera and water track the pelvis, head, feet and hands. Read the displayed
    /// skeleton so lifted partners, form changes and replay use the same pose.
    pub fn presentation_joints(&self, seat: usize) -> [Vec3; 6] {
        self.pose_joints(seat, self.pose_override[seat].as_deref())
    }
    pub(super) fn pose_joints(&self, seat: usize, shown: Option<&[Mat4]>) -> [Vec3; 6] {
        use Joint::*;
        let own;
        let pose = if let Some(paired) = shown {
            paired
        } else {
            own = self.own_world_pose(seat);
            &own
        };
        let player = &self.fighters[seat];
        let form = player.form_index();
        let slots = self.presentation_slots[seat][form].get_or_init(|| {
            let rig = player.rig(0);
            [Hips, Head, FootR, FootL, HandR, HandL].map(|joint| rig.as_ref().and_then(|r| r.slot(joint)))
        });
        slots.map(|i| i.and_then(|i| pose.get(i)).map_or(self.views[seat].position, |m| m.w_axis.truncate()))
    }
}

pub(super) type PresentationSlots = std::sync::OnceLock<[Option<usize>; 6]>;

#[derive(Clone)]
pub(crate) struct Rig {
    slots: std::sync::OnceLock<[Option<usize>; Joint::ToeR as usize + 1]>,
    bind: Vec<Mat4>,
    parent: Vec<Option<usize>>,
    kind: Vec<Option<Joint>>,
    order: Vec<usize>,
    units: f32,
    torso_driver: Option<usize>,
}

fn order(parents: &[Option<usize>]) -> Vec<usize> {
    fn visit(i: usize, parents: &[Option<usize>], seen: &mut [bool], out: &mut Vec<usize>) {
        if seen[i] {
            return;
        }
        seen[i] = true;
        if let Some(p) = parents[i] {
            visit(p, parents, seen, out);
        }
        out.push(i);
    }
    let mut out = Vec::new();
    let mut seen = vec![false; parents.len()];
    for i in 0..parents.len() {
        visit(i, parents, &mut seen, &mut out);
    }
    out
}

fn rotation(m: Mat4) -> Quat {
    m.to_scale_rotation_translation().1.normalize()
}

impl Rig {
    pub fn character(c: &Character, t4_scale: Option<f32>) -> Self {
        let parent: Vec<_> = c.nodes.iter().map(|n| n.parent).collect();
        let order = order(&parent);
        let units = t4_scale.map_or(1.0, |s| 0.001 * s);
        let mut bind = vec![Mat4::IDENTITY; parent.len()];
        for &i in &order {
            let n = &c.nodes[i];
            let local = Mat4::from_rotation_translation(n.rotation, n.translation * units);
            bind[i] = parent[i].map_or(local, |p| bind[p] * local);
        }
        Self { slots: Default::default(), bind, parent, order, units, kind: c.nodes.iter().map(|n| tekken(&n.name, t4_scale.is_some())).collect(), torso_driver: None }
    }
    pub fn doa2(c: &Character) -> Self {
        Self { kind: c.nodes.iter().map(|n| doa2(&n.name)).collect(), ..Self::character(c, None) }
    }
    pub fn psx(m: &crate::bloody_roar::formats::gltf_model::ModelData, title: super::Title) -> Self {
        use Joint::*;
        let parent: Vec<_> = m.joints.iter().map(|&i| m.nodes[i].parent.and_then(|p| m.joints.iter().position(|&n| n == p))).collect();
        let slots = [
            None,
            None,
            Some(Head),
            Some(Chest),
            Some(Hips),
            Some(ThighL),
            Some(KneeL),
            Some(FootL),
            Some(ThighR),
            Some(KneeR),
            Some(FootR),
            Some(ArmL),
            Some(ElbowL),
            Some(HandL),
            Some(ArmR),
            Some(ElbowR),
            Some(HandR),
        ];
        // Only the bind offsets and local vertices need conversion. The
        // thrower's world-space hip anchor is already in arena metres.
        let units = super::psx::model_scale(title);
        let bind = m
            .inverse_bind
            .iter()
            .map(|b| {
                let mut joint = b.inverse();
                joint.w_axis = (joint.w_axis.truncate() * units).extend(1.);
                joint
            })
            .collect();
        Self { slots: Default::default(), order: order(&parent), parent, units, bind, kind: (0..m.joints.len()).map(|i| slots.get(i).copied().flatten()).collect(), torso_driver: None }
    }
    pub fn br3(bones: &[super::br3::Bone]) -> Self {
        // The arm and leg chains are adjacent slots in the original BR3 rig.
        let parent: Vec<_> = bones.iter().map(|b| b.parent).collect();
        let kind = bones.iter().map(br3_joint).collect();
        Self { slots: Default::default(), order: order(&parent), parent, units: 1., bind: bones.iter().map(|b| b.inverse_bind.inverse()).collect(), kind, torso_driver: None }
    }
    pub fn vf4(joints: &[crate::virtua_fighter::vf4::data::Joint]) -> Self {
        let mut parent: Vec<_> = joints.iter().map(|j| j.parent).collect();
        // The exported skin hierarchy puts k_mune under the hips, but VF4's
        // procedural pose carries it through STN_MUNE and the torso-length
        // node (rig nodes 3 -> 44 -> 7). A foreign pose must retain that bend:
        // otherwise the neck follows the pelvis and the prone torso arches
        // into the other fighter's legs during paired celebrations.
        let spine = joints.iter().position(|j| j.name == "STN_MUNE");
        if let (Some(spine), Some(chest)) = (spine, joints.iter().position(|j| j.name == "k_mune")) {
            parent[chest] = Some(spine);
        }
        Self {
            slots: Default::default(),
            order: order(&parent),
            parent,
            units: 1.0,
            bind: joints.iter().map(|j| Mat4::from_cols_array(&j.inv_bind).inverse()).collect(),
            kind: joints.iter().map(|j| virtua(&j.name)).collect(),
            torso_driver: spine,
        }
    }
    /// Joint indices of both legs and their attached costume parts. Some
    /// exports list separate skin roots, so include the named chain itself.
    pub(super) fn legs(&self) -> Option<[[usize; 3]; 2]> {
        use Joint::*;
        Some([[self.slot(ThighL)?, self.slot(KneeL)?, self.slot(FootL)?], [self.slot(ThighR)?, self.slot(KneeR)?, self.slot(FootR)?]])
    }

    pub(super) fn descendants(&self, roots: &[usize]) -> Vec<usize> {
        let mut follow = vec![false; self.parent.len()];
        for &i in &self.order {
            follow[i] = roots.contains(&i) || self.parent[i].is_some_and(|p| follow[p]);
        }
        (0..follow.len()).filter(|&i| follow[i]).collect()
    }

    fn slot(&self, j: Joint) -> Option<usize> {
        self.slots.get_or_init(|| {
            let mut result = [None; Joint::ToeR as usize + 1];
            for (i, j) in self.kind.iter().enumerate() {
                if let Some(j) = j {
                    result[*j as usize].get_or_insert(i);
                }
            }
            result
        })[j as usize]
    }
    fn basis(&self) -> Quat {
        let point = |j| self.slot(j).map_or(Vec3::ZERO, |i| self.bind[i].w_axis.truncate());
        let up = (point(Joint::Head) - point(Joint::Hips)).normalize_or(Vec3::Y);
        let right = (point(Joint::ThighR) - point(Joint::ThighL)).normalize_or(Vec3::X);
        let forward = right.cross(up).normalize_or(Vec3::Z);
        Quat::from_mat3(&Mat3::from_cols(up.cross(forward), up, forward)).normalize()
    }
    fn thigh_center(&self, pose: &[Mat4]) -> Option<Vec3> {
        let point = |j| Some(pose.get(self.slot(j)?)?.w_axis.truncate());
        Some(point(Joint::ThighL)?.midpoint(point(Joint::ThighR)?))
    }

    /// BR3 pivots between the legs, while Tag's pelvis is at the waist.
    /// Keep the grip at the authored hip sockets as the partner turns over.
    pub(super) fn map_drive(&self, source: &Self, pose: &[Mat4]) -> Vec<Mat4> {
        let mut world = self.map_limbs(source, pose);
        if let (Some(from), Some(to)) = (source.thigh_center(pose), self.thigh_center(&world)) {
            let shift = (from - to).extend(0.);
            for joint in &mut world {
                joint.w_axis += shift;
            }
        }
        world
    }

    pub fn map(&self, source: &Self, pose: &[Mat4]) -> Vec<Mat4> {
        self.retarget(source, pose, false)
    }

    pub(super) fn map_limbs(&self, source: &Self, pose: &[Mat4]) -> Vec<Mat4> {
        self.retarget(source, pose, true)
    }

    fn retarget(&self, source: &Self, pose: &[Mat4], limbs: bool) -> Vec<Mat4> {
        let Some(hip) = source.slot(Joint::Hips).filter(|i| *i < pose.len()) else { return Vec::new() };
        let Some(target_hip) = self.slot(Joint::Hips) else { return Vec::new() };
        let align = source.basis() * self.basis().inverse();
        let turn = rotation(pose[hip]) * rotation(source.bind[hip]).inverse() * align;
        let anchor = pose[hip].w_axis.truncate();
        let target_origin = self.bind[target_hip].w_axis.truncate();
        let mut world = vec![Mat4::IDENTITY; self.bind.len()];
        for &i in &self.order {
            let local = self.parent[i].map_or(self.bind[i], |p| self.bind[p].inverse() * self.bind[i]);
            let (mut rot, mut at) = if let Some(p) = self.parent[i] {
                (rotation(world[p]) * rotation(local), world[p].transform_point3(local.w_axis.truncate()))
            } else {
                (turn * rotation(self.bind[i]), anchor + turn * (self.bind[i].w_axis.truncate() - target_origin))
            };
            let joint = if self.torso_driver == Some(i) { Some(Joint::Chest) } else { self.kind[i] };
            if let Some(k) = joint.and_then(|j| source.slot(j)).filter(|k| *k < pose.len()) {
                rot = rotation(pose[k]) * rotation(source.bind[k]).inverse() * align * rotation(self.bind[i]);
                // Rest poses differ (arms down in BR2, extended in VF4).
                // Keep the original twist, then swing the receiving bone
                // towards the authored endpoint without stretching it.
                if limbs
                    && let Some(end) = joint.and_then(Joint::distal)
                    && let Some(tip) = self.slot(end)
                    && let Some(src) = source.slot(end).and_then(|n| pose.get(n))
                {
                    let rest = self.bind[tip].w_axis.truncate() - self.bind[i].w_axis.truncate();
                    let directed = rot * rotation(self.bind[i]).inverse() * rest;
                    let authored = src.w_axis.truncate() - pose[k].w_axis.truncate();
                    if let (Some(a), Some(b)) = (directed.try_normalize(), authored.try_normalize()) {
                        rot = Quat::from_rotation_arc(a, b) * rot;
                    }
                }
            }
            if i == target_hip {
                at = anchor;
            }
            world[i] = Mat4::from_rotation_translation(rot.normalize(), at);
        }
        // The model's inverse binds and vertices remain in their own units.
        world.into_iter().map(|m| m * Mat4::from_scale(Vec3::splat(self.units))).collect()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
#[ignore = "uses the three converted Bloody Roar packs in OPENKUMITE_ASSETS"]
fn ps1_standing_hips_share_the_arena_metre_with_br3() {
    use super::Title;
    use crate::bloody_roar::formats::{br3_model::Br3Model, gltf_model::ModelData};
    let packs = std::path::PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").unwrap()).join("packs");
    let hip = |file: &str, title| {
        let model = ModelData::from_glb(&std::fs::read(packs.join(file)).unwrap()).unwrap();
        let rig = Rig::psx(&model, title);
        rig.bind[rig.slot(Joint::Hips).unwrap()].w_axis.y
    };
    for (code, raw) in [("FOX", 271.), ("GRE", 243.), ("MIT", 271.), ("URI", 271.)] {
        let y = hip(&format!("br1/models/{code}_human.glb"), Title::Br1);
        assert!((y - raw / 256.).abs() < 1e-5, "{code} hip {y}");
    }
    for code in ["ALI", "BAK", "BUS", "GAD", "JEN", "LON", "MAR", "RON", "STU", "ULI", "YUG"] {
        let y = hip(&format!("br2/characters/{code}_1P_human.glb"), Title::Br2);
        let file = packs.join(format!("br3/models/CHR/{code}/0000.glb"));
        let model = Br3Model::from_glb(&std::fs::read(file).unwrap()).unwrap();
        let skin = &model.skins[0];
        let index = skin.joints.iter().position(|&i| model.nodes[i].name.ends_with("_slot1")).unwrap();
        let reference = skin.inverse_bind[index].inverse().w_axis.y;
        // Stun's PS1 pelvis is three units lower than the other large rigs.
        let tolerance = if code == "STU" { 0.014 } else { 0.002 };
        assert!((y - reference).abs() < tolerance, "{code} BR2 {y}, BR3 {reference}");
    }
}

#[test]
fn paired_ps1_rigs_keep_their_native_scale_about_the_hips() {
    use super::Title;
    use crate::bloody_roar::formats::gltf_model::{ModelData, Node};
    let mut model = ModelData::empty();
    // Real PS1 slot indices: hips 4, thigh 5, knee 6. Nonzero hip
    // coordinates catch accidentally scaling the source's world position.
    for i in 0usize..=6 {
        model.nodes.push(Node { name: format!("bone_{i:02}"), parent: i.checked_sub(1), t: Vec3::ZERO, r: Quat::IDENTITY, s: Vec3::ONE });
        model.joints.push(i);
        model.inverse_bind.push(Mat4::from_translation(Vec3::Y * i as f32 * 0.5));
    }
    let source = Rig::psx(&model, Title::Br2);
    let origin = Vec3::new(3., 5., -4.);
    let pose = [Mat4::from_rotation_translation(Quat::from_rotation_z(0.7), origin); 7];
    for (title, scale) in [(Title::Br1, 1.), (Title::Br2, 300. / 256.)] {
        let mapped = Rig::psx(&model, title).map(&source, &pose);
        assert!(mapped[4].w_axis.truncate().abs_diff_eq(origin, 0.00001));
        let leg = mapped[5].w_axis.distance(mapped[6].w_axis);
        assert!((leg - 0.5 * scale).abs() < 0.00001);
        assert!((mapped[6].x_axis.length() - scale).abs() < 0.00001);
    }
}

#[test]
fn a_drive_keeps_the_hip_sockets_together_through_a_flip() {
    use Joint::*;
    let rig = |drop: f32| Rig {
        slots: Default::default(),
        bind: [Vec3::ZERO, Vec3::Y, Vec3::new(-0.1, -drop, 0.), Vec3::new(0.1, -drop, 0.)].map(Mat4::from_translation).to_vec(),
        parent: vec![None, Some(0), Some(0), Some(0)],
        kind: vec![Some(Hips), Some(Head), Some(ThighL), Some(ThighR)],
        order: vec![0, 1, 2, 3],
        units: 1.,
        torso_driver: None,
    };
    let source = rig(0.014);
    let tag = rig(0.156);
    for angle in [0., 1.3, std::f32::consts::PI] {
        let turn = Mat4::from_rotation_translation(Quat::from_rotation_x(angle), Vec3::new(2., 1., -3.));
        let pose = source.bind.iter().map(|&joint| turn * joint).collect::<Vec<_>>();
        let mapped = tag.map_drive(&source, &pose);
        for leg in [2, 3] {
            assert!(mapped[leg].abs_diff_eq(pose[leg], 1e-5));
        }
        assert!((mapped[0].w_axis.distance(mapped[1].w_axis) - 1.).abs() < 1e-5);
    }
}
