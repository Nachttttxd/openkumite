//! Read the BR3 pack once. The match reuses the resulting poses and GPU meshes across rounds.
use kumite_game::bloody_roar::{
    self,
    fight::br3::{GameImage, Machine},
};
mod change;

use super::{norm, Context, Path, Renderer, Result, SkinVertex, SkinnedModel};
use anyhow::ensure;
use glam::{Mat4, Vec3};
use kumite_game::bloody_roar::formats::br3_model::{Blend, Br3Model};
use kumite_game::crossover::br3::{Bone, Fighter, Pose};
use std::{collections::BTreeMap, sync::Arc};

mod director;

pub(super) struct Body {
    pub name: String,

    pub(super) change: change::Change,
    pub(super) sounds: Option<Sounds>,
    forms: [Vec<SkinnedModel>; 2],
    pub(super) shots: director::Shots,
    pub(super) height: f32,
}

struct Pack {
    name: String,
    code: String,
    models: [Br3Model; 2],
    fighter: Fighter,
    height: f32,
}

fn load_pack(root: &Path, choice: &str, cage: bool) -> Result<Pack> {
    let (who, costume) = choice.split_once(':').unwrap_or((choice, "1"));
    let n = costume.parse::<u8>().context("br3:NAME[:COSTUME] expects a costume number from 1 to 3")?;
    ensure!((1..=3).contains(&n), "BR3 costume must be 1, 2 or 3");
    #[cfg(not(target_arch = "wasm32"))]
    let (verdict, data) = bloody_roar::assets::br3::check_dir(root);
    #[cfg(target_arch = "wasm32")]
    let (verdict, data) = bloody_roar::assets::br3::quick_check(kumite_fs::read(&root.join("manifest.json")).ok().as_deref(), &|name| kumite_fs::packed_size(&root.join(name)));
    let data = data.with_context(|| verdict.note())?;
    let wanted = norm(who);
    let f = data.fighters.iter().find(|f| norm(&f.code) == wanted || f.name.as_deref().is_some_and(|name| norm(name) == wanted)).with_context(|| format!("no BR3 fighter {who}"))?;
    let name = f.name.as_ref().unwrap_or(&f.code).to_uppercase();
    ensure!(f.code.len() == 3 && f.code.bytes().all(|c| c.is_ascii_uppercase()), "invalid BR3 fighter code");
    let load = |beast| -> Result<Br3Model> {
        let path = root.join(f.model(n - 1, beast).with_context(|| format!("no costume {n} for {name}"))?);
        let model = Br3Model::from_glb(&kumite_fs::read(&path).with_context(|| format!("missing {name} model {}", path.display()))?).map_err(anyhow::Error::msg)?;
        ensure!(model.palette < kumite_render::MAX_BONES && model.skins.len() == 1, "unsupported {name} skeleton");
        Ok(model)
    };
    let models = [load(false)?, load(true)?];
    let program = kumite_fs::read(&root.join(data.program)).context("load BR3 fighter program")?;
    let vm = Machine::new(&program, Box::new(GameImage(root.to_owned()))).map_err(anyhow::Error::msg)?;
    let bones = models.each_ref().map(skeleton);
    let slots = [body_slots(&bones[0])?, body_slots(&bones[1])?];
    let mut top = 0.0f32;
    let fighter = Fighter::load(Box::new(vm), &f.code, n - 1, bones, |beast, id| {
        let i = usize::from(beast);
        let poses = samples(&models[i], &slots[i], beast, id)?;
        if cage && id == 0 {
            top = top.max(height(&models[i], &poses));
        }
        Ok(poses)
    })?;
    Ok(Pack { name, code: f.code.clone(), models, fighter, height: top })
}

fn skeleton(model: &Br3Model) -> Vec<Bone> {
    let skin = &model.skins[0];
    let mut bones = vec![Bone::default(); model.palette];
    for (j, &node) in skin.joints.iter().enumerate() {
        let n = &model.nodes[node];
        let parent = n.parent.and_then(|p| skin.joints.iter().position(|&i| i == p)).map(|p| p + skin.base);
        let slot = n.name.split_once("_slot").and_then(|(_, s)| s.parse().ok());
        bones[j + skin.base] = Bone { parent, slot, inverse_bind: Mat4::from_cols_array(&skin.inverse_bind[j].to_cols_array()) };
    }
    bones
}

fn body_slots(bones: &[Bone]) -> Result<[(usize, Mat4); 21]> {
    let mut joints = [(0, Mat4::IDENTITY); 21];
    for (slot, joint) in joints.iter_mut().enumerate() {
        let (j, bone) = bones.iter().enumerate().find(|(_, b)| b.slot == Some(slot)).with_context(|| format!("BR3 model lacks body slot {slot}"))?;
        *joint = (j, bone.inverse_bind.inverse());
    }
    Ok(joints)
}

fn samples(model: &Br3Model, joints: &[(usize, Mat4); 21], beast: bool, id: u16) -> Result<Vec<Pose>> {
    // Own clips override the common bank. BR3 has distinct beast locomotion.
    let clip = |id: u16| {
        ["mot", "cmn"].iter().find_map(|prefix| {
            let key = format!("{prefix}{id:03}");
            model.clip_names.iter().find(|s| s.starts_with(&key)).and_then(|s| model.clips.get(s))
        })
    };
    let c = if beast && matches!(id, 0..=2 | 16) { clip(id + 200) } else { None }.or_else(|| clip(id)).with_context(|| format!("missing BR3 motion {id}"))?;
    let frames = (c.duration * 60.).round() as usize;
    ensure!((1..=900).contains(&frames), "invalid BR3 motion {id} length");
    Ok((0..frames)
        .map(|i| {
            let pose = model.pose(&[(c, i as f32 / 60.)]);
            let skin: Vec<_> = pose.iter().map(|m| Mat4::from_cols_array(&m.to_cols_array())).collect();
            let slots = joints.map(|(j, bind)| (skin[j] * bind).w_axis.truncate());
            Pose { slots, skin }
        })
        .collect())
}

// Measure the upper silhouette once across both forms so long limbs,
// wings and horns clear the HUD without pumping the camera on every kick.
fn height(model: &Br3Model, poses: &[Pose]) -> f32 {
    let mut top = 0.0f32;
    for pose in poses.iter().step_by(4) {
        for v in &model.vertices {
            let p = glam::Vec3::from(v.pos).extend(1.);
            let mut y = 0.0;
            for (j, w) in v.joints.into_iter().zip(v.weights) {
                if w > 0.0 {
                    y += w * pose.skin[j as usize].row(1).dot(p);
                }
            }
            top = top.max(y);
        }
    }
    top
}

fn upload(r: &Renderer, model: &Br3Model, look: [f32; 4]) -> Result<Vec<SkinnedModel>> {
    let vertices: Vec<_> = model.vertices.iter().map(|v| SkinVertex { pos: v.pos, normal: v.normal, uv: v.uv, joints: v.joints.map(|j| j as u16), weights: v.weights, look }).collect();
    let textures: Vec<_> = model.images.iter().map(|i| r.texture_smooth_clamped(i.width, i.height, &i.rgba)).collect();
    let white = r.texture(1, 1, &[255; 4]);
    let mut parts = vec![];
    let mut shadow = vec![];
    for draw in &model.draws {
        let indices = &model.indices[draw.first as usize..(draw.first + draw.count) as usize];
        let Some(&base) = indices.iter().min() else { continue };
        let last = indices.iter().max().copied().unwrap_or(base);
        let texture = draw.image.and_then(|i| textures.get(i)).unwrap_or(&white);
        let opaque = if matches!(draw.blend, Blend::Opaque | Blend::Mask) {
            shadow.extend_from_slice(indices);
            indices.len()
        } else {
            0
        };
        let local: Vec<_> = indices.iter().map(|&i| i - base).collect();
        parts.push(r.skinned(&vertices[base as usize..=last as usize], &local, opaque, [opaque; 2], texture.clone()));
    }
    let first = parts.first_mut().context("empty BR3 model")?;
    if !shadow.is_empty() {
        r.set_shadow(first, &vertices, &shadow);
    }
    Ok(parts)
}

/// Mix the fighter's own scene cues and form effects through the BR3 driver.
/// The 22-frame interval in move 0xbe is shared by live and recorded play.
pub(super) struct Sounds {
    pub change: Arc<[f32]>,
    pub revert: Arc<[f32]>,
    pub ready: Arc<[f32]>,
    pub release: Arc<[f32]>,
    pub voices: BTreeMap<u32, Arc<[f32]>>,
}

fn load_audio(root: &Path, code: &str, fighter: &Fighter) -> Option<Sounds> {
    use kumite_assets::console::output::br3_sound::{SeParam, SoundCmd};
    use kumite_audio::console::{br3::Br3Sound, Audio};
    let bank = |slot, name: &str| {
        let base = root.join("audio/se").join(name);
        Some(SoundCmd::LoadBank { slot, cfg: kumite_fs::read(&base.with_extension("CFG")).ok()?, wfp: kumite_fs::read(&base.with_extension("WFP")).ok()? })
    };
    let mut mixer = Audio::offline(48000.);
    let mut driver = Br3Sound::new(root.join("audio/music"));
    let cue = |number| SoundCmd::Play { number, bank: 0, param: Some(SeParam { flags: 32, bank: 1, ..Default::default() }) };
    driver.apply(&mut mixer, [bank(0, "CMN/CMN10")?, bank(1, "CMN/GAME10")?, cue(39)]);
    let mut pcm = mixer.render_offline(22 * 800);
    driver.apply(&mut mixer, [cue(18)]);
    pcm.extend(mixer.render_offline(48000));
    let mut effect = |number| {
        driver.apply(&mut mixer, [SoundCmd::StopAll, cue(number)]);
        mixer.render_offline(48000).into()
    };
    // BR3 sound requests 0x12b (revert) and 0x12d (either threshold).
    let mut sounds = Sounds { change: pcm.into(), revert: effect(43), ready: effect(45), release: effect(44), voices: BTreeMap::new() };
    if let Some(voice) = bank(2, &format!("CHR/{code}10")) {
        driver.apply(&mut mixer, [voice]);
        for number in fighter.voice_entries() {
            sounds.voices.entry(number).or_insert_with(|| {
                let line = SoundCmd::Play { number, bank: 0, param: Some(SeParam { flags: 32, bank: 2, ..Default::default() }) };
                driver.apply(&mut mixer, [SoundCmd::StopAll, line]);
                let mut samples = mixer.render_offline(3 * 48000);
                let end = samples.iter().rposition(|s| s.abs() > 0.00001).map_or(0, |i| (i + 2) & !1);
                samples.truncate(end);
                samples.into()
            });
        }
    }
    Some(sounds)
}

impl Body {
    pub fn load(r: &Renderer, root: &Path, choice: &str, cage: bool, sound: bool, look: [f32; 4]) -> Result<(Self, Fighter)> {
        let Pack { name, code, models, fighter, height: top } = load_pack(root, choice, cage)?;
        let shots = director::Shots::new(&fighter, &models);
        let forms = [upload(r, &models[0], look)?, upload(r, &models[1], look)?];
        let sounds = if sound { load_audio(root, &code, &fighter) } else { None };
        Ok((Self { name, forms, shots, height: top, change: change::Change::load(r, root).context("load BR3 transformation effects")?, sounds }, fighter))
    }

    pub fn draw(&self, r: &Renderer, f: &Fighter, paired: Option<&[Mat4]>) -> Vec<&SkinnedModel> {
        let bones = f.skin(paired);
        self.forms[usize::from(f.shown_beast())]
            .iter()
            .inspect(|m| {
                r.update_bones(m, &bones);
            })
            .collect()
    }
}
