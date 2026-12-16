//! Virtua Fighter 4 Evolution as the main game: a fight (Training FREE: P2 a standing dummy unless a pad or a
//! script drives it) of two of its fighters on one of its stages, by VF4's rules, drawn from the pack's
//! models; in a window, or headless (`--shot FILE.png --frames N`). Options: `--player DIR`, `--opponent DIR`
//! (AKI, LAU, ...), `--stage CODE` (ARE, NYC, ...), `--p1 SCRIPT`, `--p2 SCRIPT` (`r*30,p,n*40`: l r u d g p k n
//! held for so many frames), `--vs` (P2 on the second set of keys), `--clip DIR` (headless: every frame's picture).

use anyhow::{Context, Result};
use glam::{Mat4, Vec3};
use kumite_assets::vf4::{Blend, Model};
use kumite_game::tekken;
use kumite_game::virtua_fighter::vf4;
use kumite_game::virtua_fighter::vf4::fight::{Buttons, Fight, Setup};
use kumite_render::{Camera, Renderer, SkinVertex, SkinnedModel, StaticMesh, StaticVertex};
use std::path::Path;
use std::sync::Arc;

mod cloth;
mod destruction;
mod dural;
mod lighting;
mod reflections;
mod thunder;

/// One drawn part of a fighter: its mesh on the fighter's bones, its hand-shape group (`hand_l_3`...).
struct Piece {
    model: SkinnedModel,
    group: Option<String>,
    expression: bool,
    cloth: Option<cloth::Cloth>,
    shadow_offset: Option<usize>,
    cloth_parent: Option<(usize, Vec<usize>)>,
}

/// A fighter's model: its parts, and for each skin joint the rig joint posing it and its inverse bind.
struct Body {
    pieces: Vec<Piece>,
    joints: Vec<(usize, Mat4)>,
    faces: Vec<Body>,
    talking: Option<TalkingFace>,
    shadow_piece: Option<usize>,
}

struct TalkingFace {
    body: Box<Body>,
    slots: Vec<usize>,
}

struct StageAnimation {
    clock: vf4::stage::TextureClock,
    frames: Vec<Arc<kumite_render::Texture>>,
    targets: Vec<usize>,
}

struct FencePiece {
    mesh: StaticMesh,
    panels: [Vec3; 2],
    /// Bitset of visible combinations: current broken + 2 * previous broken.
    states: u8,
}

fn stage_fences(r: &Renderer, root: &Path, code: &str, floor: f32, light: Option<&kumite_render::StageLight>) -> Result<Vec<FencePiece>> {
    let path = root.join("gameplay/fences.json");
    if !kumite_fs::exists(&path) {
        return Ok(Vec::new());
    }
    let table: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&path)?)?;
    let stage = &table["stages"][code];
    let Some(file) = stage["file"].as_str() else { return Ok(Vec::new()) };
    let model = Model::from_glb(&kumite_fs::read(&root.join(file))?)?;
    let panels = stage["panels"].as_array().context("fence panels missing")?;
    let posts = stage["posts"].as_array().context("fence posts missing")?;
    anyhow::ensure!(panels.len() == 24 && posts.len() == 24, "invalid fence layout");
    let pos = |v: &serde_json::Value| -> Result<Vec3> {
        let p = v["position"].as_array().context("fence position missing")?;
        anyhow::ensure!(p.len() == 3, "invalid fence position");
        let mut xyz = [0.0; 3];
        for (i, c) in p.iter().enumerate() {
            xyz[i] = c.as_f64().context("invalid fence coordinate")? as f32;
            anyhow::ensure!(xyz[i].is_finite(), "nonfinite fence coordinate");
        }
        Ok(Vec3::from(xyz) + Vec3::Y * floor)
    };
    let mut out = Vec::new();
    for i in 0..24 {
        let neighbours = [pos(&panels[i])?, pos(&panels[(i + 23) % 24])?];
        // efc_fence_def_disp: a post survives until both adjoining panels
        // break. Its two remaining rail ends follow those panels separately.
        for (entry, object, states, mirrored, extra) in
            [(&panels[i], "object", 0b0101, false, false), (&posts[i], "object", 0b0111, false, false), (&posts[i], "remnant", 0b0100, false, true), (&posts[i], "remnant", 0b0010, true, false)]
        {
            let Some(group) = entry[object].as_u64().and_then(|v| u32::try_from(v).ok()) else { continue };
            let yaw = entry["yaw"].as_i64().context("fence yaw missing")? + if extra { entry["remnant_yaw"].as_i64().unwrap_or(0) } else { 0 };
            let rotation = glam::Quat::from_rotation_y(yaw as f32 * std::f32::consts::TAU / 65536.0);
            let transform = Mat4::from_scale_rotation_translation(Vec3::new(if mirrored { -1.0 } else { 1.0 }, 1.0, 1.0), rotation, pos(entry)?);
            for part in model.parts.iter().filter(|p| p.display == Some(group)) {
                let vertices: Vec<_> = part
                    .vertices
                    .iter()
                    .zip(&part.colors)
                    .map(|(v, c)| StaticVertex {
                        pos: transform.transform_point3(Vec3::from(v.pos)).to_array(),
                        uv: v.uv,
                        color: lit_stage_color(*c, transform.transform_vector3(Vec3::from(v.normal)), part, light),
                        // These are eobj_alphalight_put objects (0x2670a0),
                        // drawn in disp_effect_fence after the fighters.
                        cell: [0.0; 4],
                        normal: [0.0, 0.0, 0.0, (32 | if part.display_flags & 0x200_0000 == 0 { 16 } else { 0 }) as f32],
                    })
                    .collect();
                let mesh = r.static_mesh(&vertices, &part.indices, texture(r, part));
                let mesh = mesh.blended(14);
                out.push(FencePiece { mesh, panels: neighbours, states });
            }
        }
    }
    Ok(out)
}

fn stage_animations(r: &Renderer, root: &Path, record: &serde_json::Value, parts: &[&kumite_assets::vf4::Part]) -> Result<Vec<StageAnimation>> {
    let Some(file) = record["animation"].as_str() else { return Ok(Vec::new()) };
    let table: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join(file))?)?;
    anyhow::ensure!(table["format"] == "vf4evo_stage_textures", "unknown stage texture animation format");
    let mut out = Vec::new();
    for track in table["tracks"].as_array().context("stage animation tracks missing")? {
        let materials: Vec<u64> = track["materials"].as_array().context("stage animation materials missing")?.iter().filter_map(|v| v.as_u64()).collect();
        let files = track["frames"].as_array().context("stage animation frames missing")?;
        let speed = track["speed"].as_f64().context("stage animation speed missing")? as f32;
        // Share frames between materials with the same sampler, tint and alpha
        // behavior, just as for their static textures.
        let mut bound = vec![false; parts.len()];
        for (i, part) in parts.iter().enumerate() {
            if bound[i] || !part.material.is_some_and(|m| materials.contains(&u64::from(m))) {
                continue;
            }
            let targets: Vec<usize> = parts
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    (p.tiled == part.tiled && p.color == part.color && (p.blend == Blend::Opaque) == (part.blend == Blend::Opaque) && p.material.is_some_and(|m| materials.contains(&u64::from(m))))
                        .then_some(i)
                })
                .collect();
            for &target in &targets {
                bound[target] = true;
            }
            let clock = vf4::stage::TextureClock::new(files.len(), speed).context("invalid stage animation timing")?;
            let mut frames = Vec::with_capacity(files.len());
            for file in files {
                let file = file.as_str().context("stage animation frame path missing")?;
                let mut decoder = png::Decoder::new(std::io::Cursor::new(kumite_fs::read(&root.join(file))?));
                decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
                let mut reader = decoder.read_info()?;
                let mut bytes = vec![0; reader.output_buffer_size().context("stage animation image too large")?];
                let info = reader.next_frame(&mut bytes)?;
                anyhow::ensure!(info.color_type == png::ColorType::Rgba, "stage animation frame must be RGBA");
                bytes.truncate(info.buffer_size());
                frames.push(image_texture(r, part, &kumite_assets::Image { width: info.width, height: info.height, rgba: bytes }));
            }
            log::debug!("stage texture {}: {} frames on {} parts", track["name"], frames.len(), targets.len());
            out.push(StageAnimation { clock, frames, targets });
        }
    }
    Ok(out)
}

pub struct Scene {
    setup: Setup,
    pub fight: Fight,
    bodies: [Body; 2],
    stage: Vec<StaticMesh>,
    fences: Vec<FencePiece>,
    stage_animations: Vec<StageAnimation>,
    lighting: Option<lighting::Lighting>,
    water: Option<reflections::WaterSurface>,
    tunnel: Option<dural::Tunnel>,
    search_lights: Option<vf4::lighting::SearchLights>,
    camera: Camera,
    vf4cam: Option<vf4::camera::Camera>,
    motion_camera: vf4::camera::MotionCamera,
    /// the way the fighters' shadows fall on this stage (its record's +0x3c, `set_shadow_vec` 0x2b4200)
    shadow_vec: Vec3,
    /// `--cpu`: P2 the CPU (kumite_game::virtua_fighter::vf4::cpu)
    cpu: Option<vf4::cpu::Cpu>,
    training: Option<vf4::training::Training>,
    command: Option<vf4::command::Training>,
    command_front: Option<crate::vf4menu::Front>,
    /// the stage's music (stages.json's bgm; Training's by P1's character), looped from its loop point
    pub music: Option<tekken::sound::Track>,
    /// the sound effects this step asked for (Scene::sounds; the caller plays them)
    pub sounds: Vec<tekken::sound::Sound>,
    /// gameplay/sounds.json and audio/se.json, and the pack's root
    sound_ids: serde_json::Value,
    se: serde_json::Value,
    root: std::path::PathBuf,
    /// the fight's HUD (crate::vf4hud) and the egui layer it is drawn on
    hud: Option<(crate::vf4hud::Hud, crate::debug::EguiLayer)>,
}

/// Stage `code`'s music: its stages.json bgm (`current_stgsnd` +2), the training rooms' by P1's character
/// (`chara_to_stage_bgm`; Goh's and Brad's none: the PS2 picks one of the first 13 at random, here the first), as
/// audio/music.json converted it.
pub(crate) fn music(root: &Path, code: &str, char_id: usize) -> Option<tekken::sound::Track> {
    let json = |f: &str| kumite_fs::read(&root.join(f)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let (stages, tracks) = (json("gameplay/stages.json")?, json("audio/music.json")?);
    let stage = stages["stages"].as_array()?.iter().find(|s| s["code"] == code)?;
    let training = &stages["training_bgm_by_character"];
    let bgm = if stage["bgm"].is_null() && code.starts_with("TRA") { training.get(char_id).filter(|b| !b.is_null()).or(training.get(0))? } else { &stage["bgm"] };
    let t = &tracks["tracks"][bgm["disc"].as_str()?];
    let mut track = tekken::sound::Track::plain(&root.join(t["file"].as_str()?), true);
    track.loop_at = t["loop_seconds"].as_f64().unwrap_or(0.0);
    Some(track)
}

fn stream_music(root: &Path, sounds: &serde_json::Value, id: usize, looping: bool) -> Option<tekken::sound::Track> {
    let sound = &sounds["ids"][id];
    if sound[0].as_u64()? != 32766 {
        return None;
    }
    stream_track(root, sounds, sound[1].as_u64()? as usize, looping)
}

fn stream_track(root: &Path, sounds: &serde_json::Value, index: usize, looping: bool) -> Option<tekken::sound::Track> {
    let stream = sounds["streams"][index][0].as_str()?;
    let tracks: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("audio/music.json")).ok()?).ok()?;
    let t = &tracks["tracks"][format!("VF4STRMS/{}", stream.to_uppercase())];
    let mut track = tekken::sound::Track::plain(&root.join(t["file"].as_str()?), looping);
    track.loop_at = t["loop_seconds"].as_f64().unwrap_or(0.0);
    Some(track)
}

/// MOTHEAD type 2 is pp_cv: category in the high byte, index in the low
/// byte (cv_req 0x2cca20). Voices use each character's bank, not SE_FD.
pub(crate) fn character_voice(root: &Path, ids: &serde_json::Value, se: &serde_json::Value, character: usize, side: usize, code: i32) -> Option<tekken::sound::Sound> {
    let code = usize::try_from(code).ok()?;
    let category = ["attack", "throw", "win", "special", "damage", "lose", "victory", "fall", "enter", "continue"].get(code >> 8)?;
    let ch = &ids["characters"][character];
    let id = ch[if side == 0 { "voice_1p" } else { "voice_2p" }][*category][code & 255].as_u64()? as usize;
    let entry = if id < 3201 { &ids["ids"][id] } else { &ids["added"][id - 3201] };
    let (set, seq) = (entry[0].as_i64()?, entry[1].as_u64()?);
    let file = if set == 0x7ffd {
        let stream = ids["streams"][seq as usize][0].as_str()?;
        let tracks: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("audio/music.json")).ok()?).ok()?;
        root.join(tracks["tracks"][format!("VF4STRMS/{}", stream.to_uppercase())]["file"].as_str()?)
    } else if (0..0x7ffd).contains(&set) {
        let bank = ids["sound_file"][ch["voice_bank"].as_u64()? as usize][0].as_str()?;
        let bank = Path::new(bank).file_stem()?.to_str()?.to_uppercase();
        root.join(se["banks"][bank]["sequences"][format!("{set}_{seq}")].as_str()?)
    } else {
        return None;
    };
    Some(tekken::sound::Sound { file, volume: 1.0, speed: 1.0, voice: Some(48 + side as u8), loop_at: None })
}

/// The `arg` value of a command line option.
fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn texture(r: &Renderer, p: &kumite_assets::vf4::Part) -> Arc<kumite_render::Texture> {
    match &p.texture {
        Some(t) => image_texture(r, p, t),
        None => r.texture(1, 1, &p.color.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8)),
    }
}

fn image_texture(r: &Renderer, p: &kumite_assets::vf4::Part, t: &kumite_assets::Image) -> Arc<kumite_render::Texture> {
    // (an opaque material's alpha is a gloss factor for an added pass, not see-through: vf4conv's gltf.rs; the
    // material's diffuse tints its texture, bind_texture_mater_list2: Lion's vest, Akira's belt)
    let opaque = |t: &kumite_assets::Image| -> Vec<u8> {
        let mut rgba = t.rgba.clone();
        if p.color != [1.0; 4] {
            for px in rgba.as_chunks_mut::<4>().0 {
                for (v, c) in px.iter_mut().zip(p.color) {
                    *v = (*v as f32 * c.clamp(0.0, 1.0)).round() as u8;
                }
            }
        }
        if p.blend == Blend::Opaque {
            rgba.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
        rgba
    };
    r.texture_addressed(t.width, t.height, &opaque(t), [p.tiled, p.tiled_v])
}

fn body(r: &Renderer, model: &Model, rig: &[vf4::data::Joint], shadow: bool) -> Body {
    let joints = model.joints.iter().zip(&model.inverse_bind).map(|(name, ib)| (rig.iter().position(|j| &j.name == name).unwrap_or(0), *ib)).collect();
    let mut pieces = model
        .parts
        .iter()
        .filter(|p| !p.indices.is_empty())
        .map(|p| {
            // (lit as VF4's GL-like El3D does: kumite_render's lighting 5, the ambient by the material's own share)
            // (a two-layer cloth, object flag 0x4000: Lau's apron, Pai's cloth, each layer and its `_u` underside on one
            // plane, wound the other way; the PS2 shows each from its own side) shortcut: each layer 2 mm out to the side
            // its triangles face, not culled (kumite_render draws both sides)
            let mut out = vec![Vec3::ZERO; p.vertices.len()];
            if p.display_flags & 0x4000 != 0 {
                for t in p.indices.as_chunks::<3>().0 {
                    let [a, b, c] = t.map(|i| p.vertices.get(i as usize).map_or(Vec3::ZERO, |v| Vec3::from(v.pos)));
                    let n = (b - a).cross(c - a);
                    t.iter().for_each(|&i| out.get_mut(i as usize).into_iter().for_each(|o| *o += n));
                }
            }
            let v: Vec<SkinVertex> = p
                .vertices
                .iter()
                .zip(&out)
                .map(|(v, o)| SkinVertex {
                    pos: (Vec3::from(v.pos) + o.normalize_or_zero() * 0.002).to_array(),
                    uv: v.uv,
                    joints: v.joints,
                    weights: v.weights,
                    normal: v.normal,
                    // set_rob_alpha_mode (0x2bbe90), TEST 0x5140B:
                    // alpha >= 64/128 writes depth; lower alpha blends only.
                    look: [if p.display_flags & 0x4000 != 0 { -1.0 } else { 0.0 }, if p.mapping_flags & 0x0c != 0 { 6.0 } else { 5.0 }, p.ambient, 128.0 / 255.0],
                })
                .collect();
            // (the blended parts drawn after the others)
            let from = if matches!(p.blend, Blend::Blend | Blend::Add) { 0 } else { p.indices.len() };
            Piece {
                model: r.skinned(&v, &p.indices, from, [from, from], texture(r, p)),
                group: p.group.clone(),
                expression: (p.name.starts_with("t_kao_") || p.name.starts_with("t_matuge_")),
                cloth: cloth::Cloth::new(p, &v),
                shadow_offset: None,
                cloth_parent: None,
            }
        })
        .collect::<Vec<_>>();
    let parts: Vec<_> = model.parts.iter().filter(|p| !p.indices.is_empty()).collect();
    for i in 0..pieces.len() {
        let Some(name) = parts[i].name.strip_suffix("_u") else { continue };
        if let Some(front) = parts.iter().position(|p| p.name == name) {
            let mapping = pieces[i].cloth.as_ref().zip(pieces[front].cloth.as_ref()).and_then(|(back, front)| back.mapping_from(front));
            pieces[i].cloth_parent = mapping.map(|mapping| (front, mapping));
        }
    }
    // the drop shadow (make_shadow_mesh 0x2b4d20): the body's own triangles flattened on the floor, one mesh a fighter
    // on its first piece (the renderer's shadow picture takes four models)
    let (mut sv, mut si) = (Vec::new(), Vec::new());
    for (piece, p) in pieces.iter_mut().zip(model.parts.iter().filter(|p| !p.indices.is_empty())) {
        if p.group.as_deref().is_some_and(|g| !g.ends_with("_0")) {
            continue;
        }
        let base = sv.len() as u32;
        piece.shadow_offset = Some(sv.len());
        sv.extend(p.vertices.iter().map(|v| SkinVertex { pos: v.pos, uv: v.uv, joints: v.joints, weights: v.weights, normal: v.normal, look: [0.0; 4] }));
        si.extend(p.indices.iter().map(|i| i + base));
    }
    let shadow_piece = pieces.iter().position(|p| shadow && p.group.is_none());
    if let Some(i) = shadow_piece {
        r.set_shadow(&mut pieces[i].model, &sv, &si);
    }
    Body { pieces, joints, faces: Vec::new(), talking: None, shadow_piece }
}

impl Body {
    fn step_cloth(&mut self, setup: &Setup, fight: &Fight, i: usize, override_pose: Option<&[Mat4]>) {
        if !self.pieces.iter().any(|p| p.cloth.is_some()) {
            return;
        }
        let pose = override_pose.map_or_else(|| setup.pose(i, fight.displayed(i)), |p| p.to_vec());
        let bones: Vec<_> = self.joints.iter().map(|(j, ib)| pose.get(*j).copied().unwrap_or(Mat4::IDENTITY) * *ib).collect();
        let data = &setup.fighters[i];
        let spheres: Vec<_> = data
            .spheres
            .iter()
            .filter_map(|s| {
                let j = data.joints.iter().position(|j| j.name == s.joint)?;
                Some((pose.get(j)?.transform_point3(s.offset.into()), s.radius))
            })
            .collect();
        for piece in self.pieces.iter_mut().filter(|p| p.cloth_parent.is_none()) {
            if let Some(cloth) = &mut piece.cloth {
                cloth.step(&bones, &spheres, setup.stage.floor_y, fight.frame);
            }
        }
        for i in 0..self.pieces.len() {
            if let Some((parent, mapping)) = self.pieces[i].cloth_parent.clone() {
                let positions = self.pieces[parent].cloth.as_ref().map(|c| c.positions().to_vec());
                if let (Some(positions), Some(cloth)) = (positions, self.pieces[i].cloth.as_mut()) {
                    cloth.follow(&positions, &mapping);
                }
            }
        }
    }
}

/// Stage resources shared by standalone VF4 and the mixed-fighter renderer.
pub(crate) struct Arena {
    stage: Vec<StaticMesh>,
    fences: Vec<FencePiece>,
    stage_animations: Vec<StageAnimation>,
    lighting: Option<lighting::Lighting>,
    water: Option<reflections::WaterSurface>,
    tunnel: Option<dural::Tunnel>,
    camera: Camera,
    shadow_vec: Vec3,
}

fn read_model(path: &Path) -> Result<Model> {
    Model::from_glb(&kumite_fs::read(path).with_context(|| format!("reading {}", path.display()))?)
}

struct StageModel {
    record: serde_json::Value,
    model: Model,
}

impl StageModel {
    fn read(root: &Path, code: &str) -> Result<Self> {
        let m = vf4::manifest(root)?;
        let record = m["stages"].as_array().into_iter().flatten().find(|s| s["code"].as_str() == Some(code)).context("no such stage")?;
        let file = record["file"].as_str().context("stage model missing")?;
        Ok(Self { record: record.clone(), model: read_model(&root.join(file))? })
    }
}

impl Arena {
    pub(crate) fn load(r: &Renderer, root: &Path, stage_code: &str, setup: &Setup, training: bool) -> Result<Self> {
        Self::upload(r, root, stage_code, setup, training, StageModel::read(root, stage_code)?)
    }

    fn upload(r: &Renderer, root: &Path, stage_code: &str, setup: &Setup, training: bool, stage_model: StageModel) -> Result<Self> {
        let StageModel { record, model: st } = stage_model;
        let stage_data: serde_json::Value = kumite_fs::read(&root.join("gameplay/stages.json")).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        let stage_rules = stage_data["stages"].as_array().and_then(|stages| stages.iter().find(|stage| stage["code"].as_str() == Some(stage_code)));
        let mode = if training { "free_training" } else { "normal" };
        let display_groups = stage_rules.and_then(|stage| stage["display_groups"][mode].as_array());
        let stage_parts: Vec<_> = st
            .parts
            .iter()
            .filter(|p| {
                !p.indices.is_empty()
                    && p.display.is_none_or(|g| display_groups.map_or_else(|| vf4::stage_draws(stage_code, g), |groups| groups.iter().any(|value| value.as_u64() == Some(u64::from(g)))))
            })
            // NYC group 2 is the Free Training overlay (disp_stage 0x2917b0).
            .filter(|p| stage_code != "NYC" || p.display != Some(2) || training)
            // El3D_mirmap_calc_mat maps planar glass from its live scene.
            // Curved ornaments still need their original mapping path.
            .filter(|p| !(p.display_flags & 8 != 0 && p.blend == Blend::Blend) || reflections::glass_plane(p).is_some())
            // (an alpha-list object of flag 0x800 with an opaque picture, TRA1's windows and wall band: PCSX2 shows the
            // control room and the beige panels behind them, not their dark room pictures) shortcut: not drawn; find
            // the pass that gives them their run-time picture
            .filter(|p| !(p.display_flags & 8 == 0 && p.display_flags & 0x80_0800 == 0x80_0800 && p.texture.as_ref().is_some_and(|t| t.rgba.iter().skip(3).step_by(4).all(|&a| a == 255))))
            .collect();
        let light: Option<serde_json::Value> = kumite_fs::read(&root.join("gameplay/stage_light.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let scenery_light = light.as_ref().and_then(|v| stage_light(v, stage_code, "STAGE_LIGHT"));
        let fences = stage_fences(r, root, stage_code, setup.stage.floor_y, scenery_light.as_ref())?;
        let stage_animations = stage_animations(r, root, &record, &stage_parts)?;
        let fence_group = stage_rules.and_then(|stage| stage["fence_groups"][mode].as_u64()).or_else(|| (stage_code == "NYC").then_some(0));
        let lighting = lighting::Lighting::load(r, root, stage_code, &stage_parts, scenery_light, fence_group)?;
        let mut stage: Vec<_> = stage_parts
            .iter()
            .map(|p| {
                if let Some(plane) = reflections::glass_plane(p) {
                    return reflections::glass(r, p, plane);
                }
                // disp_stage_fence's camera-position alpha light applies
                // to the exported stage group, including training-room
                // posts. Material alphaMode alone cannot identify this pass.
                let fence = fence_group.is_some_and(|group| p.display.map(u64::from) == Some(group));
                let v: Vec<StaticVertex> = p
                    .vertices
                    .iter()
                    .zip(&p.colors)
                    .map(|(v, c)| StaticVertex {
                        pos: v.pos,
                        uv: v.uv,
                        color: lit_stage_color(*c, Vec3::from(v.normal), p, scenery_light.as_ref()),
                        cell: [0.0; 4],
                        normal: [0.0, 0.0, 0.0, (if p.display_flags & 0x200_0000 == 0 { 16 } else { 0 } | if fence { 32 } else { 0 }) as f32],
                    })
                    .collect();
                let mesh = if lighting.is_some() && p.has_normals && !p.has_colors && p.display_flags & 0x200_0000 == 0 {
                    r.dynamic_mesh(&v, &p.indices, texture(r, p))
                } else {
                    r.static_mesh(&v, &p.indices, texture(r, p))
                };
                if fence {
                    return mesh.blended(14);
                }
                match p.blend {
                    Blend::Add => mesh.blended(1),
                    Blend::Blend => mesh.blended(3),
                    Blend::Opaque | Blend::Cut => mesh,
                }
            })
            .collect();
        let tunnel = dural::Tunnel::load(r, root, stage_code)?;
        let reflection = reflections::receivers(r, stage_code, &stage_parts, setup.stage.floor_y);
        let water = reflections::WaterSurface::load(r, root, stage_code, setup.stage.floor_y)?;
        let reflection_height = water.as_ref().map(|w| w.height()).or_else(|| reflection.is_some().then_some(setup.stage.floor_y));
        stage.extend(reflection);
        for animation in &stage_animations {
            for &target in &animation.targets {
                stage[target].set_texture(animation.frames[0].clone());
            }
        }
        let mut camera = Camera::new(Vec3::ZERO, Vec3::Z, 34f32.to_radians());
        // El3D supplies byte colours to GS texture modulation and blending;
        // they are not linear-light intensities.
        camera.gamma = true;
        camera.reflection = reflection_height;
        camera.refraction = water.is_some();
        // (init_cam_etc 0x2178a0's nlPerspective: near 0.1, far 1000, PCSX2's 0x736374; NYC's sky stands 750 m away)
        camera.clip = Some((0.1, 1000.0));
        camera.light = light.as_ref().and_then(|v| rob_light(v, stage_code));
        camera.fog = light.as_ref().and_then(|v| stage_fog(v, stage_code));
        if camera.light.is_none() {
            log::warn!("no ROB_LIGHT for stage {stage_code} in gameplay/stage_light.json");
        }
        // (collision.json's stage records name the stage "TRA1 STAGE", the pack's code TRA1)
        let shadow_vec = setup.common.collision["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["name"].as_str().and_then(|n| n.split(' ').next()) == Some(stage_code))
            .and_then(|s| s["shadow_vec"].as_array().map(|v| Vec3::from_slice(&v.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).chain([0.0; 3]).take(3).collect::<Vec<_>>())))
            .unwrap_or(Vec3::new(1.0, -1.0, 0.2));
        Ok(Self { stage, fences, stage_animations, lighting, water, tunnel, camera, shadow_vec })
    }

    pub(crate) fn step(&mut self, setup: &Setup, fight: &Fight, hp: [i32; 2], phase: vf4::fight::Phase) {
        if let Some(tunnel) = &mut self.tunnel {
            tunnel.step(hp, phase);
        }
        if let Some(water) = &mut self.water {
            water.step(setup, fight);
        }
        if let Some(lighting) = &mut self.lighting {
            lighting.step(fight, &self.camera);
        }
        for animation in &mut self.stage_animations {
            let before = animation.clock.frame();
            animation.clock.step();
            let frame = animation.clock.frame();
            if frame != before {
                for &target in &animation.targets {
                    self.stage[target].set_texture(animation.frames[frame].clone());
                }
            }
        }
    }

    pub(crate) fn camera(&self, cam: &mut Camera, pair: [Vec3; 2], floor: f32) {
        cam.gamma = self.camera.gamma;
        cam.reflection = self.camera.reflection;
        cam.refraction = self.camera.refraction;
        cam.clip = self.camera.clip;
        cam.light = self.camera.light;
        cam.fog = self.camera.fog;
        // The mixed match can face the foreground scaffolding from outside the
        // native camera paths. Keep geometry above the floor out of its view.
        cam.cutaway = Some((pair.map(|p| p.with_y(floor)), 0.35));
        cam.cutaway_all = true;
        cam.shadow = Some(kumite_render::Shadow { toward: -self.shadow_vec.normalize_or(Vec3::NEG_Y), floor, colour: Vec3::ZERO, alpha: Some(0.2), around: Some(pair.map(|p| p.with_y(floor))) });
    }

    pub(crate) fn meshes(&mut self, r: &Renderer, setup: &Setup, fight: &Fight) -> Vec<&StaticMesh> {
        if let Some(water) = &mut self.water {
            water.update(r);
        }
        if let Some(lighting) = &mut self.lighting {
            lighting.update(r, &mut self.stage, [0, 1].map(|i| setup.hips(i, &fight.f[i])), self.camera.eye);
        }
        self.stage
            .iter()
            .chain(self.tunnel.iter_mut().flat_map(|tunnel| tunnel.meshes(r)))
            .chain(self.lighting.iter().flat_map(|l| l.meshes()))
            .chain(self.water.iter().flat_map(|w| [&w.refraction, &w.mesh]))
            .chain(
                self.fences
                    .iter()
                    .filter(|p| {
                        let state = usize::from(fight.fence_broken(p.panels[0])) + 2 * usize::from(fight.fence_broken(p.panels[1]));
                        p.states & (1 << state) != 0
                    })
                    .map(|p| &p.mesh),
            )
            .collect()
    }
}

struct FighterModels {
    main: Model,
    faces: Vec<Model>,
    talking: Option<(Model, Vec<usize>)>,
}

impl FighterModels {
    fn read(f: &vf4::data::Fighter) -> Result<Self> {
        let main = read_model(&f.model)?;
        let mut faces = Vec::with_capacity(f.faces.len());
        for path in &f.faces {
            faces.push(path.as_deref().map(read_model).transpose()?.unwrap_or_default());
        }
        let talking = if let Some((path, rig)) = &f.talking_face {
            let face = read_model(path)?;
            let slots = face.joints.iter().map(|name| rig.slot(name).with_context(|| format!("unmapped facial joint {name}"))).collect::<Result<Vec<_>>>()?;
            Some((face, slots))
        } else {
            None
        };
        Ok(Self { main, faces, talking })
    }

    fn upload(self, r: &Renderer, f: &vf4::data::Fighter) -> Body {
        let mut b = body(r, &self.main, &f.joints, true);
        b.faces = self.faces.iter().map(|face| body(r, face, &f.joints, false)).collect();
        b.talking = self.talking.map(|(face, slots)| TalkingFace { body: Box::new(body(r, &face, &[], false)), slots });
        b
    }
}

// Keep pack reads and model decoding independent of the window and GPU.
// Android runs these on a worker so the input queue can drain during a load.
struct FightData {
    setup: Setup,
    models: [FighterModels; 2],
    stage: StageModel,
    stage_code: String,
    command_demo: Option<u16>,
    command_mode: bool,
}

impl FightData {
    fn read(root: &Path, args: &[String]) -> Result<Self> {
        let p1 = arg(args, "--player").unwrap_or_else(|| "AKI".into()).to_uppercase();
        let command_demo = arg(args, "--command-demo").map(|id| id.parse::<u16>()).transpose().context("--command-demo needs a CMTR move number")?;
        let command_mode = args.iter().any(|a| a == "--command-training") || command_demo.is_some();
        let p2 = arg(args, "--opponent").unwrap_or_else(|| if command_mode { "DUR" } else { "LAU" }.into()).to_uppercase();
        let stage_code = arg(args, "--stage").unwrap_or_else(|| if command_mode { "TRA1" } else { "ARE" }.into()).to_uppercase();
        let setup = vf4::setup(root, [&p1, &p2], &stage_code)?;
        let models = [FighterModels::read(&setup.fighters[0])?, FighterModels::read(&setup.fighters[1])?];
        let stage = StageModel::read(root, &stage_code)?;
        Ok(Self { setup, models, stage, stage_code, command_demo, command_mode })
    }
}

impl Scene {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(r: &Renderer, root: &Path, args: &[String]) -> Result<Self> {
        Self::from_data(r, root, args, FightData::read(root, args)?)
    }

    fn from_data(r: &Renderer, root: &Path, args: &[String], data: FightData) -> Result<Self> {
        let FightData { setup, models: [a, b], stage, stage_code, command_demo, command_mode } = data;
        let bodies = [a.upload(r, &setup.fighters[0]), b.upload(r, &setup.fighters[1])];
        let training = command_mode || args.iter().any(|a| a == "--training");
        let Arena { stage, fences, stage_animations, lighting, water, tunnel, camera, shadow_vec } = Arena::upload(r, root, &stage_code, &setup, training, stage)?;
        let mut fight = if training { Fight::training(&setup) } else { Fight::new(&setup) };
        if let Some(seconds) = arg(args, "--round-time") {
            fight.set_round_seconds(seconds.parse()?)?;
        }
        // Diagnostic starting positions; all subsequent movement is simulated normally.
        if let Some(positions) = arg(args, "--positions") {
            let v: Vec<f32> = positions.split(',').map(str::parse).collect::<std::result::Result<_, _>>()?;
            anyhow::ensure!(v.len() == 4 && v.iter().all(|v| v.is_finite()), "--positions expects x1,z1,x2,z2");
            for i in 0..2 {
                fight.f[i].pos.x = v[i * 2];
                fight.f[i].pos.z = v[i * 2 + 1];
            }
        }
        let cpu = if !command_mode && (training || args.iter().any(|a| a == "--cpu")) {
            let ai: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("gameplay/cpu_ai.json")).context("reading gameplay/cpu_ai.json")?).context("cpu_ai.json: not JSON")?;
            let mut cpu = vf4::cpu::Cpu::new(&ai, setup.fighters[1].char_id, 1).context("no CPU table for P2 in cpu_ai.json")?;
            if let Some(rank) = arg(args, "--cpu-rank") {
                let chapter = arg(args, "--cpu-chapter").map(|v| v.parse::<i32>()).transpose()?.unwrap_or(0);
                cpu.set_rank(&ai, rank.parse()?, chapter)?;
            }
            Some(cpu)
        } else {
            None
        };
        let mut music = music(root, &stage_code, setup.fighters[0].char_id);
        // (the HUD wide unless SCREEN 4:3, the save's or --hud's)
        let graphics = crate::save::Records::load(&[], &[]).graphics;
        let wide = graphics.with_args(|n| arg(args, n), |n| args.iter().any(|a| a == n)).map_or(true, |g| g.enhance.wide_hud);
        let hud = crate::vf4hud::Hud::load(root, [0, 1].map(|i| setup.fighters[i].char_id), training).map(|mut h| {
            h.wide = wide;
            (h, crate::debug::EguiLayer::new(r.device(), r.overlay_format(), None))
        });
        let json = |f: &str| kumite_fs::read(&root.join(f)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).unwrap_or_default();
        let (sound_ids, se) = (json("gameplay/sounds.json"), json("audio/se.json"));
        if stage_code == "DUR" && args.iter().any(|s| s == "--slow-dural") {
            music = stream_music(root, &sound_ids, 57, true).or(music);
        }
        if se.is_null() {
            log::warn!("no audio/se.json in the pack: no sound effects");
        }
        let training = (training && !command_mode)
            .then(|| -> Result<_> {
                let mut t = vf4::training::Training::load(&json("gameplay/cpu_ai.json"))?;
                t.load_counters(&json("gameplay/cpu_ai.json"), setup.fighters[1].char_id)?;
                t.load_positions(&json("gameplay/modes.json"))?;
                t.input_display_available = json("gameplay/command_training.json")["input_display"].is_object();
                t.recording_available = json("gameplay/modes.json")["free_training"]["windows"]["record"].is_object();
                t.opponent = setup.fighters[1].char_id;
                t.files.set_keyboard(&json("gameplay/modes.json")["free_training"]["action_files"]);
                t.files.default_name = setup.fighters[1].name.to_uppercase();
                t.files.load(crate::save::Records::load(&[], &[]).vf4_actions);
                t.ring = stage_code.strip_prefix("TRA").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).saturating_sub(1).min(3);
                Ok(t)
            })
            .transpose()?;
        let command = command_mode
            .then(|| -> Result<_> {
                let commands = vf4::command::Commands::load(root, setup.fighters[0].char_id)?;
                anyhow::ensure!(commands.layout.is_some(), "Command Training needs a newly converted VF4 pack (command_training.json is missing)");
                anyhow::ensure!(setup.common.throws.is_some(), "Command Training needs a newly converted VF4 pack (throws.json is missing)");
                let mut training = vf4::command::Training::new(commands, setup.fighters[0].char_id);
                if let Some(bank) = vf4::command::bank(training.character)
                    && let Some(record) = crate::save::Records::load(&[], &[]).vf4_command.remove(bank)
                {
                    training.restore_record(record);
                }
                if let Some(id) = command_demo {
                    training.exercise = training.commands.entries.iter().position(|e| e.id == id).context("no such Command Training move for this fighter")?;
                    training.page = vf4::command::Page::List;
                    training.input(vf4::training::Input::Confirm);
                }
                Ok(training)
            })
            .transpose()?;
        let command_front = command_mode.then(|| crate::vf4menu::Front::load(root)).transpose()?;
        let mut scene = Self {
            search_lights: vf4::lighting::SearchLights::load(root, &stage_code)?,
            setup,
            fight,
            bodies,
            stage,
            fences,
            stage_animations,
            lighting,
            water,
            tunnel,
            camera,
            vf4cam: None,
            motion_camera: Default::default(),
            shadow_vec,
            cpu,
            training,
            command,
            command_front,
            music,
            sounds: Vec::new(),
            sound_ids,
            se,
            root: root.to_path_buf(),
            hud,
        };
        scene.aim(true);
        Ok(scene)
    }

    pub fn step(&mut self, mut pads: [Buttons; 2]) {
        self.sounds.clear();
        if let Some(command) = &mut self.command {
            command.clock_tick();
        }
        if self.command.as_ref().is_some_and(|t| t.paused()) || self.training.as_mut().is_some_and(|t| !t.advance(&self.fight)) {
            return;
        }
        if let Some(tunnel) = &mut self.tunnel {
            tunnel.step(self.fight.f.each_ref().map(|f| f.hp), self.fight.phase);
        }
        if let Some(water) = &mut self.water {
            water.step(&self.setup, &self.fight);
        }
        if let Some(lighting) = &mut self.lighting {
            lighting.step(&self.fight, &self.camera);
        }
        for animation in &mut self.stage_animations {
            let before = animation.clock.frame();
            animation.clock.step();
            let frame = animation.clock.frame();
            if frame != before {
                for &target in &animation.targets {
                    self.stage[target].set_texture(animation.frames[frame].clone());
                }
            }
        }
        let recording = self.training.as_ref().is_some_and(|t| t.recorder.mode == vf4::training_record::Mode::Recording);
        let recorded = self.training.as_mut().and_then(|t| t.recorder.pads(&self.setup, &self.fight, pads[0]));
        if let Some(recorded) = recorded {
            pads = recorded;
        } else if let Some(cpu) = self.cpu.as_mut().filter(|_| self.training.as_ref().is_none_or(|t| t.state == 3)) {
            use kumite_game::virtua_fighter::vf4::cpu::{FWD, G};
            let p = cpu.pad(&vf4::cpu::Cpu::seen(&self.setup, &self.fight, 1));
            let (fw, bk) = (p & FWD != 0, p & 0x20 != 0);
            let right = self.fight.toward_right(1);
            pads[1] = Buttons { left: if right { bk } else { fw }, right: if right { fw } else { bk }, up: p & 0x80 != 0, down: p & 0x40 != 0, g: p & G != 0, p: p & 2 != 0, k: p & 4 != 0 };
        } else if let Some(training) = &mut self.training {
            // An explicit second-player script/pad still drives the dummy.
            if pads[1] == Buttons::default() {
                pads[1] = training.dummy(&self.setup, &self.fight);
            }
        }
        if let Some(command) = &mut self.command {
            pads = command.before(&self.setup, &mut self.fight, pads[0]);
        }
        let round = self.fight.round;
        let (phase, pt) = (self.fight.phase, self.fight.pt);
        let before = [0, 1].map(|i| (self.fight.f[i].mot.name.clone(), self.fight.f[i].mot.f));
        self.fight.step(&self.setup, pads);
        for i in 0..2 {
            self.bodies[i].step_cloth(&self.setup, &self.fight, i, None);
        }
        if let Some(command) = &mut self.command {
            command.input_history.tick(pads[0], command.input_display, 7);
        }
        if let Some(training) = &mut self.training {
            training.input_history.tick(pads[usize::from(recording)], training.input_display, 11);
        }
        self.sounds.clear();
        self.sound_requests(phase, pt, &before);
        if self.command.as_mut().is_some_and(|c| c.after(&self.fight.f[0].move_memory)) {
            if let Some(command) = &mut self.command
                && let (Some(bank), Some(record)) = (vf4::command::bank(command.character), command.take_record_change())
            {
                let mut save = crate::save::Records::load(&[], &[]);
                save.vf4_command.insert(bank.to_owned(), record);
                save.save();
            }
            // cmtrWazaCheckDisp requests 0x904. Port 9 holds Training's
            // unique bank here, not the character selector's bank.
            if let Some(path) = self.se_file("SE_PS2_UNQ_TRAINING", 1, 4) {
                self.sounds.push(tekken::sound::Sound { file: path, volume: 1.0, speed: 1.0, voice: None, loop_at: None });
            }
        }
        if let Some((h, _)) = &mut self.hud {
            h.step(&self.fight);
        }
        // (a new round: the camera set again)
        self.aim(self.fight.round != round || self.fight.pt == 0 && self.fight.phase == vf4::fight::Phase::Ready);
    }

    /// The sound file of bank `bank`'s Sesq set / sequence (audio/se.json).
    fn se_file(&self, bank: &str, set: i64, seq: i64) -> Option<std::path::PathBuf> {
        self.se["banks"][bank]["sequences"][format!("{set}_{seq}")].as_str().map(|f| self.root.join(f))
    }

    /// This step's sounds (gameplay/sounds.json, PCSX2-measured by vf4conv12): the announcer on se_system (port 0) at
    /// the round's intro (set 1 sequences 1, 1 + the round, 11, 12) and the K.O. (sequence 16, the second K.O. 15); each
    /// motion's timeline `sound` events (snd_req_rob_act's port 1, se_fd: sounds.json `ids`) as its frame passes them.
    /// Hit, guard and deflection cues use the contact result and authored
    /// overrides. Intro timing and wall/landing sound coverage remain open.
    fn sound_requests(&mut self, phase: vf4::fight::Phase, pt: i32, before: &[(String, f32); 2]) {
        use kumite_game::virtua_fighter::vf4::fight::Phase;
        let f = &self.fight;
        let mut want: Vec<(String, i64, i64)> = Vec::new();
        let sys = |seq: i64| ("SE_SYSTEM".to_string(), 1, seq);
        if f.phase == Phase::Ready {
            for (at, seq) in [(1, 1), (30, 1 + i64::from(f.round)), (60, 11)] {
                if pt < at && f.pt >= at {
                    want.push(sys(seq));
                }
            }
        }
        if phase == Phase::Ready && f.phase == Phase::Fight {
            want.push(sys(12));
        }
        if phase == Phase::Fight && f.phase == Phase::Ko {
            // game_judge_init 0x22a224: table 0x54b7e0, sound IDs
            // 950, 955, 951, 960, 948 -> SE_SYSTEM 1:13..17.
            want.push(sys(13 + f.judge() as i64));
        }
        let mut voices = vec![];
        let mut voice_stops = vec![];
        let ids = &self.sound_ids;
        let resolve = |id: i64| -> Option<(i64, i64)> {
            let e = if id < 3201 { &ids["ids"][id as usize] } else { &ids["added"][(id - 3201) as usize] };
            let (a, b) = (e[0].as_i64()?, e[1].as_i64()?);
            (0..0x7ffd).contains(&a).then_some((a, b))
        };
        for i in 0..2 {
            let m = &f.f[i].mot;
            let from = if m.name == before[i].0 { before[i].1 } else { -1.0 };
            let Some(info) = self.setup.info(i, &m.name) else { continue };
            for e in info.timeline.iter().filter(|e| e.kind == "sound2" && (e.frame as f32) > from && e.frame as f32 <= m.f) {
                if let Some(voice) = character_voice(&self.root, ids, &self.se, self.setup.fighters[i].char_id, i, e.id) {
                    voices.push(voice);
                }
            }
            for e in info.timeline.iter().filter(|e| e.kind == "sound" && e.id >= 0 && (e.frame as f32) > from && e.frame as f32 <= m.f) {
                if let Some((set, seq)) = resolve(i64::from(e.id)) {
                    want.push(("SE_FD".into(), set, seq));
                }
            }
        }
        let characters = [0, 1].map(|i| self.setup.fighters[i].char_id);
        for event in &f.contacts {
            let Some(motion) = self.setup.info(event.actor, &event.motion) else { continue };
            for cue in vf4::sound::contact_cues(event, motion, characters, ids) {
                use kumite_game::virtua_fighter::vf4::sound::Source;
                if let Source::Voice(side) = cue.source {
                    if let Some(voice) = character_voice(&self.root, ids, &self.se, characters[side], side, cue.id) {
                        voices.push(voice);
                    }
                    continue;
                }
                if let Source::VoiceStop(side) = cue.source {
                    voice_stops.push(tekken::sound::Sound { file: Default::default(), volume: 1.0, speed: 1.0, voice: Some(48 + side as u8), loop_at: None });
                    continue;
                }
                let bank = match cue.source {
                    Source::Shared => Some("SE_FD".to_string()),
                    Source::Character(side) => ids["characters"][characters[side]]["se_bank"]
                        .as_u64()
                        .and_then(|b| ids["sound_file"][b as usize][0].as_str())
                        .and_then(|p| Path::new(p).file_stem())
                        .and_then(|p| p.to_str())
                        .map(str::to_uppercase),
                    Source::Voice(_) | Source::VoiceStop(_) => None,
                };
                if let (Some(bank), Some((set, seq))) = (bank, resolve(i64::from(cue.id))) {
                    want.push((bank, set, seq));
                }
            }
        }
        self.sounds = want.into_iter().filter_map(|(b, set, seq)| self.se_file(&b, set, seq)).map(|file| tekken::sound::Sound { file, volume: 1.0, speed: 1.0, voice: None, loop_at: None }).collect();
        // A catch stops the previous attack voice before the new paired
        // motion's frame-zero voice can start on the same mixer channel.
        self.sounds.extend(voice_stops);
        self.sounds.extend(voices);
    }

    /// The fight camera (kumite_game::virtua_fighter::vf4::camera, calc_rob_camera's normal case) onto the renderer's.
    fn aim(&mut self, snap: bool) {
        let snap = snap || (self.command.is_some() && self.fight.frame == 1);
        let [a, b] = [self.fight.f[0].pos, self.fight.f[1].pos];
        let floor = self.setup.stage.floor_y;
        let hips = [0, 1].map(|i| self.setup.hips(i, &self.fight.f[i]).y);
        match &mut self.vf4cam {
            Some(c) if !snap => {
                if matches!(self.fight.phase, vf4::fight::Phase::Ko | vf4::fight::Phase::Over) {
                    c.finish(Vec3::new((a.x + b.x) * 0.5, (hips[0] + hips[1]) * 0.5, (a.z + b.z) * 0.5));
                } else {
                    c.step_fight(&self.setup, &self.fight, 0.1);
                }
            }
            c => {
                let mut camera = vf4::camera::Camera::new(a, b, hips, floor);
                if let Some((eye, target)) = self.command.as_ref().and_then(|t| t.camera()) {
                    camera.reset_view(eye, target);
                }
                *c = Some(camera);
            }
        }
        self.camera.roll = 0.0;
        if snap {
            self.motion_camera = Default::default();
        }
        if let Some(c) = &mut self.vf4cam {
            let mut shot = self.motion_camera.step(&self.setup, &self.fight, c).unwrap_or((c.eye, c.target, 0.0, c.fov));
            if let Some(w) = self.fight.winner.filter(|&w| self.fight.f[w].state == vf4::fight::State::Win) {
                let f = &self.fight.f[w];
                if let Some((eye, target, roll, fov)) = self
                    .setup
                    .info(w, &f.mot.name)
                    .and_then(|m| self.setup.cameras.winner(self.setup.fighters[w].char_id, m.id, (f.mot.f - 1.0).max(0.0), self.setup.model_transform(w, f), f.mot.mirror))
                {
                    shot = (eye, target, roll, fov);
                }
            }
            // nlPerspective (0x1c74f0) at 45 degrees: 534.64 pixels a unit across, 579.41 (= 240 / tan 22.5) up (PCSX2
            // state 16's matrix 0x64a180), its middle at XYOFFSET's (256, 240) (the GS packets: 1792, 1808), so 16
            // lines more above it than below; the display (DISPLAY1 0x923ad0: DW 2560, MAGH 4, DH 448) shows the 512 x
            // 448 frame 4:3 (PCSX2's picture)
            self.camera.roll = shot.2;
            let t = 1.0 / (shot.3.to_radians() / 2.0).tan();
            let (across, up) = (534.64 / 579.41 * t * 240.0 / 256.0 / 0.75, t * 240.0 / 224.0);
            (self.camera.eye, self.camera.target) = (shot.0, shot.1);
            // (the shadows' darkening read off PCSX2's TRA1, the floor 0.8 of its lit colour under them) shortcut: the
            // colour disp_shadow_mesh 0x2b4b60 draws with is not read; take it from El3D's packets
            let around = [a, b].map(|p| Vec3::new(p.x, floor, p.z));
            self.camera.shadow = Some(kumite_render::Shadow { toward: -self.shadow_vec.normalize_or(Vec3::NEG_Y), floor, colour: Vec3::ZERO, alpha: Some(0.2), around: Some(around) });
            (self.camera.fov_y, self.camera.y_stretch, self.camera.y_shift) = (2.0 * (1.0 / across).atan(), up / across, -16.0 / 224.0);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn draw(&mut self, r: &mut Renderer) -> Result<()> {
        self.draw_with(r, true, |_| {})
    }

    fn face_motion(&self, i: usize) -> Option<&vf4::data::Motion> {
        let id = self.setup.info(i, &self.fight.displayed(i).mot.name)?.face_motion?;
        self.setup.motion(i, self.setup.name_of(i, id)?).map(|(m, _)| m)
    }

    fn draw_with(&mut self, r: &mut Renderer, show_hud: bool, mut overlay: impl FnMut(&egui::Context)) -> Result<()> {
        let mut shown = Vec::new();
        // Free Training's original settings show the stage without fighters
        // or their shadows. Keep their frozen gameplay state for resuming.
        let hide_fighters = self.training.as_ref().is_some_and(|t| t.active());
        let mut count_plate = None;
        for i in 0..if hide_fighters { 0 } else { 2 } {
            let f = self.fight.displayed(i);
            let lighting = self.search_lights.as_ref().zip(self.camera.light).map(|(lights, mut base)| {
                let (centre, tilt) = self.setup.light_anchor(i, f);
                let view = self.camera.eye - self.camera.target;
                let light = lights.fighter(i, centre, vf4::lighting::angle(view.x, view.z), tilt);
                base.ambient *= light.ambient_scale;
                base.key = light.color;
                base.toward = light.toward;
                (base, Vec3::from(lights.positions[i]) - centre)
            });
            let mut worlds = self.setup.pose(i, f);
            let data = &self.setup.fighters[i];
            if i == 1
                && let Some(count) = self.command.as_ref().and_then(|c| c.opponent_countdown())
            {
                // lttsDispCountOnHead (0x31ffe0) projects the neck plus
                // half a metre into the 640 x 480 training viewport.
                if let Some(head) = data.joints.iter().position(|j| j.name == "j_kubi").and_then(|j| worlds.get(j)) {
                    let point = head.w_axis.truncate() + Vec3::Y * 0.5;
                    let clip = self.camera.projection(4.0 / 3.0) * self.camera.view() * point.extend(1.0);
                    if clip.w > 0.0 {
                        let x = 320.0 * (1.0 + clip.x / clip.w) - 64.0;
                        // The gameplay matrix already includes the 16-line
                        // vertical crop, so map Y into its 448 display lines.
                        let y = 224.0 * (1.0 - clip.y / clip.w);
                        count_plate = Some((count, [x.trunc(), y.trunc()]));
                    }
                }
            }
            if let Some(motion) = self.face_motion(i)
                && let Some(head) = data.joints.iter().position(|j| j.name == "j_kubi")
            {
                let skin = worlds[head] * Mat4::from_cols_array(&data.joints[head].inv_bind);
                let rotation = vf4::face::Rig::eye_rotation(&motion.ch, f.mot.f, f.mot.mirror, data.char_id, data.costume);
                for side in ["l", "r"] {
                    let eye = data.joints.iter().position(|j| j.name == format!("j_eye_{side}"));
                    let pivot = data.joints.iter().position(|j| j.name == format!("c_eye_{side}"));
                    if let (Some(eye), Some(pivot)) = (eye, pivot) {
                        let ib = Mat4::from_cols_array(&data.joints[pivot].inv_bind);
                        worlds[eye] = skin * ib.inverse() * rotation * ib * Mat4::from_cols_array(&data.joints[eye].inv_bind).inverse();
                    }
                }
            }
            let body = &self.bodies[i];
            let bones: Vec<Mat4> = body.joints.iter().map(|(j, ib)| worlds.get(*j).copied().unwrap_or(Mat4::IDENTITY) * *ib).collect();
            for p in &body.pieces {
                r.update_bones(&p.model, &bones);
                if let Some(cloth) = &p.cloth {
                    cloth.upload(r, &p.model, &bones, body.shadow_piece.zip(p.shadow_offset).map(|(i, offset)| (&body.pieces[i].model, offset)));
                }
                if let Some((light, shadow)) = lighting {
                    r.set_model_light(&p.model, Some(light));
                    r.set_model_shadow(&p.model, Some(shadow));
                }
            }
            if let (Some(talking), Some((_, rig)), Some(motion)) = (&body.talking, &self.setup.fighters[i].talking_face, self.face_motion(i)) {
                let deltas = rig.deltas(&motion.ch, f.mot.f);
                let head = self.setup.fighters[i].joints.iter().position(|j| j.name == "j_kubi").context("fighter has no head joint")?;
                let skin = worlds[head] * Mat4::from_cols_array(&self.setup.fighters[i].joints[head].inv_bind);
                let bones: Vec<_> = talking.slots.iter().map(|&slot| skin * Mat4::from_translation(deltas[slot])).collect();
                for p in &talking.body.pieces {
                    r.update_bones(&p.model, &bones);
                    if let Some((light, shadow)) = lighting {
                        r.set_model_light(&p.model, Some(light));
                        r.set_model_shadow(&p.model, Some(shadow));
                    }
                }
            }
            let expression = f.face.expression();
            if let Some(face) = expression.checked_sub(1).and_then(|n| body.faces.get(n)) {
                let bones: Vec<_> = face.joints.iter().map(|(j, ib)| worlds.get(*j).copied().unwrap_or(Mat4::IDENTITY) * *ib).collect();
                for p in &face.pieces {
                    r.update_bones(&p.model, &bones);
                    if let Some((light, shadow)) = lighting {
                        r.set_model_light(&p.model, Some(light));
                        r.set_model_shadow(&p.model, Some(shadow));
                    }
                }
            }
            // the hand shapes the motion holds (nodes 13, 21: 0.2 a fist .. 0 open; vf4conv's bake; swapped in the other
            // stance, rig::mirror)
            let s = self.setup.motion(i, &f.mot.name).map_or([0, 0], |(m, _)| {
                (if f.mot.mirror { [21usize, 13] } else { [13, 21] }).map(|n| {
                    let v = m.ch.nodes.get(n).and_then(|c| c[0].as_deref()).map_or(0.2, |k| ok_vf4_converter::rig::eval_keys(k, f.mot.f));
                    ((0.2 - v) / 0.2 * 7.0).round().clamp(0.0, 7.0) as usize
                })
            });
            shown.push([format!("hand_l_{}", s[0]), format!("hand_r_{}", s[1])]);
        }
        let celebrating = self.fight.winner.filter(|&w| self.fight.f[w].state == vf4::fight::State::Win);
        let models: Vec<&SkinnedModel> = self
            .bodies
            .iter()
            .zip(&shown)
            .enumerate()
            .filter(|(i, _)| celebrating.is_none_or(|w| *i == w))
            .flat_map(|(i, (b, s))| {
                let face = b
                    .talking
                    .as_ref()
                    .filter(|_| self.face_motion(i).is_some())
                    .map(|t| t.body.as_ref())
                    .or_else(|| self.fight.displayed(i).face.expression().checked_sub(1).and_then(|n| b.faces.get(n)).filter(|f| !f.pieces.is_empty()));
                b.pieces.iter().filter(move |p| (!p.expression || face.is_none()) && p.group.as_ref().is_none_or(|g| s.contains(g))).chain(face.into_iter().flat_map(|f| &f.pieces)).map(|p| &p.model)
            })
            .collect();
        if let Some(water) = &mut self.water {
            water.update(r);
        }
        if let Some(lighting) = &mut self.lighting {
            lighting.update(r, &mut self.stage, [0, 1].map(|i| self.setup.hips(i, &self.fight.f[i])), self.camera.eye);
        }
        let stage: Vec<&StaticMesh> = self
            .stage
            .iter()
            .chain(self.tunnel.iter_mut().flat_map(|tunnel| tunnel.meshes(r)))
            .chain(self.lighting.iter().flat_map(|l| l.meshes()))
            .chain(self.water.iter().flat_map(|w| [&w.refraction, &w.mesh]))
            .chain(self.fences.iter().filter_map(|p| {
                let state = usize::from(self.fight.fence_broken(p.panels[0])) + 2 * usize::from(self.fight.fence_broken(p.panels[1]));
                (p.states & (1 << state) != 0).then_some(&p.mesh)
            }))
            .collect();
        let size = r.size();
        let fight = &self.fight;
        let command = &self.command;
        let command_front = &mut self.command_front;
        let mut frame = self.hud.as_mut().map(|(h, egui)| {
            egui.run(None, size, |ctx| {
                if show_hud && celebrating.is_none() && command.is_none() {
                    h.draw(ctx, fight);
                }
                if let (Some(command), Some(front)) = (command, command_front.as_mut()) {
                    front.draw_command(ctx, command, count_plate);
                    if matches!(command.page, vf4::command::Page::Practice | vf4::command::Page::Demo) {
                        h.draw_drinks(ctx, fight, true);
                    }
                }
                overlay(ctx);
            })
        });
        r.render_simple(&self.camera, &[], &stage, &models, None, &[], frame.as_mut().map(|f| f as &mut dyn kumite_render::Overlay))?;
        Ok(())
    }
}

/// The fighters' lights on stage `code` (`stage_light.def`'s `ROB_LIGHT: SN_<code>` block, as set_stage_light 0x28ea90
/// copies it to 0x78c4b8; PCSX2's TRA1 there equal): its ambient and its first two infinite lights, each
/// `LIGHT_INFINITE: lx ly lz r g b ...` the way it shines. el_set_light_info 0x28d770 halves the lights' colours for
/// the VU1's 128 = 1, not the ambient (PCSX2 state 16: El3D's ambient 0x924bd0 0.6, light 0 at 0x924c10 0.45): here
/// 1 = the texture's own colour, so the ambient counts double.
fn rob_light(v: &serde_json::Value, code: &str) -> Option<kumite_render::StageLight> {
    stage_light(v, code, "ROB_LIGHT")
}

fn lit_stage_color(mut color: [f32; 4], normal: Vec3, part: &kumite_assets::vf4::Part, light: Option<&kumite_render::StageLight>) -> [f32; 4] {
    if !part.has_normals || part.display_flags & 0x200_0000 != 0 {
        return color;
    }
    if let Some(light) = light {
        let n = normal.normalize_or_zero();
        let diffuse = light.key * n.dot(light.toward).max(0.0) + light.more.map_or(Vec3::ZERO, |lights| lights.into_iter().map(|(color, toward)| color * n.dot(toward).max(0.0)).sum());
        // El3D_dc_vmac_apply_normal_light (0x3ac3e0) multiplies the
        // original vertex RGB by min(ambient + diffuse/2, 1), ignoring
        // material. The material-light path instead emits 255-scaled RGB.
        // PCSX2 CAS color matrix 0x924220: .7/.7/.7, .3/.45/.6,
        // ambient 0/.05/.05. StageLight stores twice those values.
        let intensity = stage_intensity(light.ambient, diffuse, part.ambient, part.has_colors);
        for k in 0..3 {
            color[k] *= intensity[k];
        }
    }
    color
}

fn stage_intensity(ambient: Vec3, diffuse: Vec3, material_ambient: f32, vertex_colors: bool) -> Vec3 {
    if vertex_colors {
        ((ambient + diffuse) * 0.5).clamp(Vec3::ZERO, Vec3::ONE)
    } else {
        (ambient * material_ambient + diffuse).clamp(Vec3::ZERO, Vec3::splat(255.0 / 128.0))
    }
}

fn stage_light(v: &serde_json::Value, code: &str, kind: &str) -> Option<kumite_render::StageLight> {
    let name = format!("SN_{}", code.replace("VF1_", "VF"));
    let block = v["items"].as_array()?.iter().find(|b| b["block"] == kind && b["args"][0] == name.as_str())?;
    let rows = block["rows"].as_array()?;
    let vals = |key: &'static str| {
        rows.iter().filter(move |r| r["key"] == key).map(|r| r["values"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect::<Vec<_>>()).unwrap_or_default())
    };
    let ambient = vals("GLOBAL_AMBIENT").next().filter(|a| a.len() >= 3).map(|a| 2.0 * Vec3::new(a[0], a[1], a[2]))?;
    let lights: Vec<(Vec3, Vec3)> = vals("LIGHT_INFINITE").filter(|l| l.len() >= 6).map(|l| (Vec3::new(l[3], l[4], l[5]), -Vec3::new(l[0], l[1], l[2]).normalize_or_zero())).collect();
    // (NYC's block has its ambient alone: no light)
    let (key, toward) = lights.first().copied().unwrap_or((Vec3::ZERO, Vec3::Y));
    let second = lights.get(1).copied().unwrap_or((Vec3::ZERO, Vec3::Y));
    let third = lights.get(2).copied().unwrap_or((Vec3::ZERO, Vec3::Y));
    Some(kumite_render::StageLight { ambient, key, toward, material: Vec3::ONE, fill: Vec3::ZERO, pulse: None, more: Some([second, third]) })
}

/// The stage's fog (STAGE_FOG: colour, start, end, density) as the VU1 microcode fogs the stage (PCSX2 state 16,
/// TRA1's 0.8 0.8 0.6 / 0 / 80 / 0.3: VU1 qwords 630..631 = 255 - 0.9563 x depth, clamped to 178.5..255 for the GS's
/// FOG; FOGCOL the colour).
fn stage_fog(v: &serde_json::Value, code: &str) -> Option<([f32; 3], [f32; 3])> {
    let name = format!("SN_{}", code.replace("VF1_", "VF"));
    let block = v["items"].as_array()?.iter().find(|b| b["block"] == "STAGE_FOG" && b["args"][0] == name.as_str())?;
    let f: Vec<f32> = block["rows"][0]["values"].as_array()?.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
    let [r, g, b, start, end, density] = f[..] else { return None };
    let slope = 255.0 * density / (end - start).max(0.001);
    (density > 0.0).then_some(([r, g, b], [255.0 + slope * start, -slope / 1000.0, 255.0 * (1.0 - density)]))
}

/// The title screen: the pack's ui/title.png (DSP_LOGO's title layout on its 640 x 448 screen) 4:3 on black, the
/// release stage's mark ("ALPHA") at its lower right as Tekken 4's title has its mark; never in a fight.
fn draw_title(ctx: &egui::Context, pic: &mut Option<egui::TextureHandle>, root: &Path) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(ctx.content_rect(), 0.0, egui::Color32::BLACK);
    let v = crate::art::Screen::fit(ctx.content_rect()).rect;
    if pic.is_none() {
        match crate::art::load_png(&root.join("ui/title.png")) {
            Ok(img) => *pic = Some(ctx.load_texture("vf4_title", img, egui::TextureOptions::LINEAR)),
            Err(e) => log::warn!("ui/title.png: {e:#}"),
        }
    }
    if let Some(t) = pic {
        painter.image(t.id(), v, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
    if let Some(mark) = crate::gamedata::release_stage(crate::gamedata::Part::Vf4) {
        let at = egui::pos2(v.left() + v.width() * 598.0 / 640.0, v.top() + v.height() * 436.0 / 448.0);
        painter.text(at, egui::Align2::RIGHT_BOTTOM, mark, egui::FontId::proportional(v.height() * 18.0 / 448.0), egui::Color32::from_rgb(222, 214, 96));
    }
}

/// The PS2's picture: its textures filtered (the GS's bilinear).
fn settings() -> kumite_render::RenderSettings {
    // Smooth silhouettes at desktop resolutions. The renderer falls back
    // to the highest supported sample count for the adapter.
    let msaa = if cfg!(any(target_arch = "wasm32", target_os = "android")) { 1 } else { 4 };
    kumite_render::RenderSettings { smooth_textures: true, msaa, ..Default::default() }
}

/// 48 kHz stereo float samples as a 16-bit WAV.
#[cfg(not(target_arch = "wasm32"))]
fn wav(samples: &[f32]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data as usize);
    for (tag, v) in [(&b"RIFF"[..], 36 + data), (b"WAVEfmt ", 16)] {
        w.extend_from_slice(tag);
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(&[1, 0, 2, 0]);
    w.extend_from_slice(&48_000u32.to_le_bytes());
    w.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    w.extend_from_slice(&[4, 0, 16, 0]);
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    w
}

/// `r*30,p,n*40`: per token the buttons held (l r u d g p k; n none) for so many frames.
fn script(s: &str) -> Vec<Buttons> {
    let mut out = Vec::new();
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let (keys, n) = tok.split_once('*').map_or((tok, 1), |(k, n)| (k, n.parse().unwrap_or(1)));
        let has = |c: char| keys.contains(c);
        let b = Buttons { left: has('l'), right: has('r'), up: has('u'), down: has('d'), g: has('g'), p: has('p'), k: has('k') };
        out.extend(std::iter::repeat_n(b, n));
    }
    out
}

/// Headless: `frames` steps by the scripts, then the picture into `out`.
#[cfg(not(target_arch = "wasm32"))]
pub fn shot(root: &Path, args: &[String], out: &Path) -> Result<()> {
    let size = arg(args, "--size").and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))).unwrap_or((960, 720));
    let mut r = Renderer::headless(size.0, size.1)?;
    r.set_settings(settings());
    if let Some(path) = arg(args, "--menu") {
        let mut menu = crate::vf4menu::Front::load(root)?;
        if path != "main" {
            menu.select_path(&path)?;
        }
        let mut egui = crate::debug::EguiLayer::new(r.device(), r.overlay_format(), None);
        let mut frame = egui.run(None, [size.0, size.1], |ctx| menu.draw(ctx));
        r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame))?;
        return crate::write_png(out, &r.capture()?);
    }
    if args.iter().any(|a| a == "--title") {
        let mut egui = crate::debug::EguiLayer::new(r.device(), r.overlay_format(), None);
        let mut pic = None;
        let mut frame = egui.run(None, [size.0, size.1], |ctx| draw_title(ctx, &mut pic, root));
        r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame))?;
        return crate::write_png(out, &r.capture()?);
    }
    let mut scene = Scene::load(&r, root, args)?;
    // Headless presentation fixtures: exercise a collision segment's break
    // event without modifying combat rules or exposing a gameplay cheat.
    let break_segment = arg(args, "--inspect-break-fence").map(|n| n.parse::<usize>()).transpose().context("invalid fence inspection segment")?;
    anyhow::ensure!(break_segment.is_none_or(|n| n < 24), "fence inspection segment must be 0..23");
    let fixed_eye = arg(args, "--inspect-stage-eye").map(|v| v.split(',').map(str::parse::<f32>).collect::<std::result::Result<Vec<_>, _>>()).transpose()?;
    let fixed_target = arg(args, "--look").map(|v| v.split(',').map(str::parse::<f32>).collect::<std::result::Result<Vec<_>, _>>()).transpose()?;
    let fix_camera = |camera: &mut Camera| {
        if let (Some(eye), Some(target)) = (&fixed_eye, &fixed_target)
            && eye.len() == 3
            && target.len() == 3
        {
            camera.eye = Vec3::from_slice(eye);
            camera.target = Vec3::from_slice(target);
            camera.roll = 0.0;
        }
    };
    // Headless diagnostic posing, separate from live gameplay and input.
    if let Some(name) = arg(args, "--inspect-motion") {
        let (motion, _) = scene.setup.motion(0, &name).context("unknown inspection motion")?;
        let f = &mut scene.fight.f[0];
        f.mot.name = name;
        f.mot.len = motion.frames as i32;
        f.mot.f = arg(args, "--inspect-frame").and_then(|v| v.parse().ok()).unwrap_or(1.0);
        f.state = vf4::fight::State::Win;
        f.pos = Vec3::new(0.0, scene.setup.stage.floor_y, 0.0);
        f.yaw = 0.0;
        scene.fight.winner = Some(0);
        scene.aim(true);
    }
    let frames: usize = arg(args, "--frames").and_then(|f| f.parse().ok()).unwrap_or(1);
    let scripts = [arg(args, "--p1"), arg(args, "--p2")].map(|s| s.map(|s| script(&s)).unwrap_or_default());
    // (`--clip DIR`: every frame's picture there too, NNNN.png; `--training`: the fight on from the first frame, as
    // Training FREE; `--trace FILE`: every frame's motions, places and camera, as JSON lines)
    let clip = arg(args, "--clip").map(std::path::PathBuf::from);
    let mut trace = String::new();
    // (`--audio FILE.wav`: what the fight plays, mixed as a video's sound: 48 kHz stereo)
    let mut audio = crate::audio::Audio::capture();
    audio.music(scene.music.as_ref());
    for t in 0..frames {
        if let Some(c) = audio.capture.as_mut() {
            c.step = t as u64;
        }
        let pads = [0, 1].map(|i| scripts[i].get(t).copied().unwrap_or_default());
        if t == 30
            && let Some(segment) = break_segment
        {
            let mut broken = scene.fight.crossover_fences();
            broken[segment] = true;
            broken[(segment + 1) % 24] = true;
            scene.fight.crossover_restore_fences(broken);
        }
        fix_camera(&mut scene.camera);
        scene.step(pads);
        fix_camera(&mut scene.camera);
        for p in &scene.sounds {
            audio.sound(p);
        }
        // (each rig joint's world place too, by name: the PS2's joint matrices beside them)
        let f = |i: usize| {
            let displayed = scene.fight.displayed(i);
            let joints: serde_json::Map<String, serde_json::Value> =
                scene.setup.fighters[i].joints.iter().zip(scene.setup.pose(i, displayed)).map(|(j, m)| (j.name.clone(), serde_json::json!(m.w_axis.truncate().to_array()))).collect();
            serde_json::json!({"motion": displayed.mot.name, "frame": displayed.mot.f, "hp": scene.fight.f[i].hp, "damage_taken": scene.fight.f[i].damage_taken, "combo": scene.fight.f[i].combo, "combo_damage": scene.fight.f[i].combo_damage, "pos": displayed.pos.to_array(), "yaw": displayed.yaw, "state": format!("{:?}", scene.fight.f[i].state), "stance": scene.fight.f[i].stance, "mirror": displayed.mot.mirror, "joints": joints})
        };
        let cam = (scene.camera.eye.to_array(), scene.camera.target.to_array());
        let sounds: Vec<_> = scene.sounds.iter().map(|s| serde_json::json!({"file":s.file.strip_prefix(&scene.root).unwrap_or(&s.file),"volume":s.volume,"voice":s.voice})).collect();
        trace += &format!(
            "{}\n",
            serde_json::json!({"t": t, "phase": format!("{:?}", scene.fight.phase), "pt": scene.fight.pt, "round": scene.fight.round, "wins": [scene.fight.f[0].wins, scene.fight.f[1].wins], "f": [f(0), f(1)], "eye": cam.0, "target": cam.1, "roll": scene.camera.roll, "fov": scene.camera.fov_y, "sounds":sounds, "stage_effects":scene.lighting.as_ref().map(|l|l.status())})
        );
        if let Some(dir) = &clip {
            scene.draw(&mut r)?;
            std::fs::create_dir_all(dir)?;
            crate::write_png(&dir.join(format!("{t:04}.png")), &r.capture()?)?;
        }
    }
    for f in &scene.fight.f {
        log::info!("{} frame {} hp {} at {}", f.mot.name, f.mot.f, f.hp, f.pos);
    }
    for l in &scene.fight.log {
        log::info!("{l}");
    }
    if let (Some(path), Some(c)) = (arg(args, "--audio"), audio.capture.as_ref()) {
        let mixed = crate::video::mix(&c.events, frames as u64, audio.music_volume);
        std::fs::write(&path, wav(&mixed)).with_context(|| format!("writing {path}"))?;
    }
    if let Some(path) = arg(args, "--trace") {
        std::fs::write(&path, trace).with_context(|| format!("writing {path}"))?;
    }
    // (`--eye x,y,z` with `--look x,y,z`: the last picture from there, as a PCSX2 still with the camera written)
    let v3 = |n: &str| arg(args, n).map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect::<Vec<f32>>()).filter(|v| v.len() == 3).map(|v| Vec3::new(v[0], v[1], v[2]));
    if args.iter().any(|a| a == "--inspect-face") {
        let data = &scene.setup.fighters[0];
        let head = data.joints.iter().position(|j| j.name == "j_kubi").context("fighter has no head")?;
        let bind = Mat4::from_cols_array(&data.joints[head].inv_bind).inverse();
        let skin = scene.setup.pose(0, &scene.fight.f[0])[head] * bind.inverse();
        let centre = bind.w_axis.truncate() + Vec3::new(0.0, 0.1, -0.05);
        scene.camera.target = skin.transform_point3(centre);
        scene.camera.eye = scene.camera.target + skin.transform_vector3(Vec3::new(0.0, 0.03, -0.7));
        scene.camera.roll = 0.0;
    }
    if let (Some(eye), Some(look)) = (v3("--eye"), v3("--look")) {
        (scene.camera.eye, scene.camera.target) = (eye, look);
    }
    scene.draw(&mut r)?;
    crate::write_png(out, &r.capture()?)
}

/// In a window: P1 on the arrows and J (guard), K (punch), L (kick); with `--vs`, P2 on F H T G and Z X C (else the
/// training dummy, or `--p2`'s script). `--p1` replays a diagnostic input sequence before returning to the keyboard.
/// Escape returns to the menu; on the title it quits.
mod window {
    use super::*;
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow};
    use winit::keyboard::{KeyCode, PhysicalKey};
    use winit::window::{Window, WindowId};

    use crate::controls::PadButton as B;

    fn combine(a: Buttons, b: Buttons) -> Buttons {
        Buttons { left: a.left || b.left, right: a.right || b.right, up: a.up || b.up, down: a.down || b.down, g: a.g || b.g, p: a.p || b.p, k: a.k || b.k }
    }

    // SLUS-20616, loGetKeyMapOnce (0x193b20). The fight bindings are
    // different from the physical buttons checked in Console_MainSel_Update.
    fn vf4_buttons(has: impl Fn(B) -> bool) -> Buttons {
        Buttons {
            g: has(B::West) || has(B::L1) || has(B::L2) || has(B::R2),
            p: has(B::South) || has(B::North) || has(B::L1) || has(B::L2) || has(B::R1),
            k: has(B::East) || has(B::L2) || has(B::R1) || has(B::R2),
            ..Default::default()
        }
    }

    // The profile menu belongs to the pad that opened it. Keep P2's
    // selection, confirmation and cancel keys separate even for Select.
    fn pad_key(side: usize, b: B, selection: Option<&crate::vf4menu::Selection>, demo: bool) -> Option<KeyCode> {
        use KeyCode::*;
        if side > 1 {
            return None;
        }
        let versus = selection.is_some_and(|s| s.action == 6);
        let key = |first, second| if versus && side == 1 { second } else { first };
        let choosing = selection.is_some_and(|s| s.menus[side].is_none());
        Some(match b {
            B::Up => key(ArrowUp, KeyT),
            B::Down => key(ArrowDown, KeyG),
            B::Left => key(ArrowLeft, KeyF),
            B::Right => key(ArrowRight, KeyH),
            B::Select if versus => key(Backspace, KeyV),
            B::Select => Escape,
            B::Start => key(Enter, KeyX),
            // cmtrCpudemoDisp (0x328958): L2/R2 cycle the demonstrations.
            B::L2 if demo => ArrowLeft,
            B::R2 if demo => ArrowRight,
            // Any mapped P/K/G confirms a character, including the shoulders.
            B::West | B::North if !choosing => key(KeyJ, KeyZ),
            B::South | B::East | B::North | B::West => key(KeyK, KeyX),
            B::L1 | B::R1 | B::L2 | B::R2 if choosing => key(KeyK, KeyX),
            _ => return None,
        })
    }

    // A touch or key can be pressed and released between two simulation
    // ticks. Keep that first press until a tick actually samples the input.
    #[derive(Default)]
    struct FightKeys {
        down: std::collections::HashSet<KeyCode>,
        tapped: std::collections::HashSet<KeyCode>,
    }

    impl FightKeys {
        fn clear(&mut self) {
            self.down.clear();
            self.tapped.clear();
        }

        fn event(&mut self, c: KeyCode, state: ElementState) {
            if state == ElementState::Pressed {
                if self.down.insert(c) {
                    self.tapped.insert(c);
                }
            } else {
                self.down.remove(&c);
            }
        }

        fn take(&mut self) -> [Buttons; 2] {
            use KeyCode::*;
            let k = |c| self.down.contains(&c) || self.tapped.contains(&c);
            let keys = [
                Buttons { left: k(ArrowLeft), right: k(ArrowRight), up: k(ArrowUp), down: k(ArrowDown), g: k(KeyJ), p: k(KeyK), k: k(KeyL) },
                Buttons { left: k(KeyF), right: k(KeyH), up: k(KeyT), down: k(KeyG), g: k(KeyZ), p: k(KeyX), k: k(KeyC) },
            ];
            self.tapped.clear();
            keys
        }
    }

    // A window can poll several times between two fight ticks. Remember
    // short taps until the next tick and keep held buttons across ticks.
    #[derive(Default)]
    struct FightPads {
        held: [Buttons; 2],
        taps: [Buttons; 2],
        // Keep the physical buttons separate. A fresh Triangle can punch
        // even if Cross is still held from character selection.
        menu_held: [Vec<B>; 2],
    }

    impl FightPads {
        fn start_fight(&mut self) {
            self.held = Default::default();
            self.taps = Default::default();
        }

        fn update(&mut self, side: usize, d: kumite_sim::input::Pad, held: &[B], playing: bool, presses: &mut Vec<(usize, B)>) {
            let old = self.held[side];
            let blocked = &mut self.menu_held[side];
            if playing {
                // Native input can deliver release and re-press in one poll.
                blocked.retain(|&b| held.contains(&b) && !presses.contains(&(side, b)));
            } else {
                blocked.clear();
                blocked.extend_from_slice(held);
            }
            let now = Buttons { left: d.left, right: d.right, up: d.up, down: d.down, ..vf4_buttons(|b| held.contains(&b) && !blocked.contains(&b)) };
            self.held[side] = now;
            if playing {
                let tap = |b| presses.contains(&(side, b));
                let buttons = Buttons {
                    left: tap(B::Left) || (now.left && !old.left),
                    right: tap(B::Right) || (now.right && !old.right),
                    up: tap(B::Up) || (now.up && !old.up),
                    down: tap(B::Down) || (now.down && !old.down),
                    ..vf4_buttons(tap)
                };
                self.taps[side] = combine(self.taps[side], buttons);
            } else {
                self.taps[side] = Buttons::default();
                // D-pad presses already have events. A stick has only axes.
                for (button, active, previous) in [(B::Left, now.left, old.left), (B::Right, now.right, old.right), (B::Up, now.up, old.up), (B::Down, now.down, old.down)] {
                    if active && !previous && !presses.contains(&(side, button)) {
                        presses.push((side, button));
                    }
                }
            }
        }

        fn take(&mut self, keys: [Buttons; 2], versus: bool) -> [Buttons; 2] {
            let taps = std::mem::take(&mut self.taps);
            std::array::from_fn(|i| if i == 0 || versus { combine(keys[i], combine(self.held[i], taps[i])) } else { keys[i] })
        }
    }

    #[cfg(target_os = "android")]
    struct PendingFight {
        worker: std::thread::JoinHandle<Result<FightData>>,
        training: Option<vf4::training::Training>,
    }

    pub(crate) struct Play {
        #[cfg(target_os = "android")]
        loading: Option<PendingFight>,
        root: std::path::PathBuf,
        args: Vec<String>,
        pub(crate) window: Option<Arc<Window>>,
        occluded: bool,
        #[cfg(target_os = "android")]
        pub(crate) suspended: bool,
        #[cfg(target_os = "android")]
        touch: crate::vf4touch::Pad,
        pub(crate) renderer: Option<Renderer>,
        #[cfg(target_arch = "wasm32")]
        pending: std::rc::Rc<std::cell::RefCell<Option<Result<Renderer>>>>,
        pub(crate) game_data: bool,
        scene: Option<Scene>,
        fight_args: Vec<String>,
        held: FightKeys,
        script: Vec<Buttons>,
        p1_script: Vec<Buttons>,
        pub(crate) gamepads: crate::gamepad::Gamepads,
        controls: crate::controls::Controls,
        pads: FightPads,
        #[cfg(target_arch = "wasm32")]
        page_size: [f64; 2],
        clock: web_time::Instant,
        steps: u64,
        audio: Option<crate::audio::Audio>,
        /// the title screen until a button: its egui layer and picture
        title: Option<(crate::debug::EguiLayer, Option<egui::TextureHandle>)>,
        menu: Option<(crate::vf4menu::Front, crate::debug::EguiLayer)>,
        menu_active: bool,
        title_transition: Option<web_time::Instant>,
        versus: bool,
        vs_session: vf4::versus::Versus,
        vs_profiles: [usize; 2],
        arcade: Option<vf4::arcade::Arcade>,
        pause: vf4::pause::Pause,
        error: Option<anyhow::Error>,
    }

    impl Play {
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) fn result(&mut self) -> Result<()> {
            self.error.take().map_or(Ok(()), Err)
        }

        /// Keep the existing event loop and surface when Game data starts VF4.
        pub(crate) fn attach(&mut self, window: Arc<Window>, mut renderer: Renderer) -> Result<()> {
            window.set_title(&format!("OpenKumite: Virtua Fighter 4 Evolution{}", crate::gamedata::stage_note(crate::gamedata::Part::Vf4)));
            let size = window.inner_size();
            renderer.resize(size.width.max(1), size.height.max(1));
            self.window = Some(window);
            self.renderer = Some(renderer);
            let r = self.renderer.as_mut().context("VF4 renderer missing")?;
            r.set_settings(settings());
            self.menu = Some((crate::vf4menu::Front::load(&self.root)?, crate::debug::EguiLayer::new(r.device(), r.overlay_format(), self.window.as_deref())));
            self.title = Some((crate::debug::EguiLayer::new(r.device(), r.overlay_format(), self.window.as_deref()), None));
            Ok(())
        }

        fn start_arcade(&mut self, player: &str, action: u8) -> Result<()> {
            let json = |file: &str| -> Result<serde_json::Value> { Ok(serde_json::from_slice(&kumite_fs::read(&self.root.join(file))?)?) };
            let course = if action == 0 {
                arg(&self.args, "--arcade-course")
                    .map(|s| s.parse())
                    .transpose()?
                    .unwrap_or_else(|| (web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default().subsec_nanos() & 3) as usize)
            } else {
                usize::from(action - 1)
            };
            let difficulty = arg(&self.args, "--difficulty").map(|s| s.parse()).transpose()?.unwrap_or(2);
            self.arcade = Some(vf4::arcade::Arcade::new(&json("gameplay/arcade.json")?, &vf4::manifest(&self.root)?, &json("gameplay/stages.json")?, player, course, difficulty)?);
            self.start_arcade_bout()
        }

        fn start_arcade_bout(&mut self) -> Result<()> {
            let a = self.arcade.as_ref().context("Arcade not started")?;
            let b = a.bout().context("Arcade has no next fight")?;
            let mut args = vec![
                "--cpu".into(),
                "--round-time".into(),
                arg(&self.args, "--round-time").unwrap_or_else(|| "30".into()),
                "--player".into(),
                a.player.clone(),
                "--opponent".into(),
                b.opponent.clone(),
                "--stage".into(),
                b.stage.clone(),
                "--cpu-rank".into(),
                b.rank.to_string(),
                "--cpu-chapter".into(),
                a.chapter().to_string(),
            ];
            if a.slow_dural_music() {
                args.push("--slow-dural".into());
            }
            log::info!("Arcade course {} fight {}: {} vs {} on {}, CPU rank {}", a.course, a.chapter() + 1, a.player, b.opponent, b.stage, b.rank);
            self.start_fight(&args)?;
            if let Some(a) = self.arcade.as_mut() {
                a.begin_bout();
            }
            Ok(())
        }

        fn leave_fight(&mut self) {
            self.pause = Default::default();
            self.vs_session = Default::default();
            self.scene = None;
            self.arcade = None;
            self.held.clear();
            self.menu_active = true;
            self.menu_music();
        }

        fn reselect(&mut self) {
            let action = self.scene.as_ref().map_or(6, |s| {
                if s.command.is_some() {
                    7
                } else if s.training.is_some() {
                    8
                } else {
                    6
                }
            });
            self.leave_fight();
            let mut selection = crate::vf4menu::Selection::new(action);
            for (i, key) in ["--player", "--opponent"].into_iter().enumerate() {
                if let Some(code) = arg(&self.fight_args, key)
                    && let Some(slot) = vf4::menu::ROSTER.iter().position(|&s| s == code)
                {
                    selection.slots[i] = slot;
                }
            }
            if let Some((front, _)) = self.menu.as_mut() {
                front.selection = Some(selection);
            }
        }

        fn command_demo(&self) -> bool {
            self.scene.as_ref().and_then(|s| s.command.as_ref()).is_some_and(|c| c.page == vf4::command::Page::Demo)
        }

        fn pad_menu_active(&self) -> bool {
            self.title.is_some()
                || self.menu_active
                || self.pause.active()
                || self.training_active()
                || self.vs_session.showing_result
                || self.arcade.as_ref().is_some_and(|a| a.state() != vf4::arcade::State::Fighting)
                || self.command_demo()
        }

        fn training_active(&self) -> bool {
            self.scene.as_ref().is_some_and(|s| s.training.as_ref().is_some_and(|t| t.active()) || s.command.as_ref().is_some_and(|c| c.paused()))
        }

        fn training_key(&mut self, c: KeyCode) -> Result<()> {
            use kumite_game::virtua_fighter::vf4::training::{Action, Input};
            let input = match c {
                KeyCode::Enter | KeyCode::Backspace => Input::Start,
                KeyCode::Escape | KeyCode::KeyJ => Input::Back,
                KeyCode::Space | KeyCode::KeyK | KeyCode::KeyL => Input::Confirm,
                KeyCode::ArrowUp => Input::Vertical(-1),
                KeyCode::ArrowDown => Input::Vertical(1),
                KeyCode::ArrowLeft => Input::Horizontal(-1),
                KeyCode::ArrowRight => Input::Horizontal(1),
                _ => return Ok(()),
            };
            if let Some(command) = self.scene.as_mut().and_then(|s| s.command.as_mut()) {
                let action = command.input(input);
                match action {
                    Some(vf4::command::Action::CharacterSelect) => self.reselect(),
                    Some(vf4::command::Action::MainMenu) => self.leave_fight(),
                    None => {}
                }
                self.held.clear();
                self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.0);
                return Ok(());
            }
            let mut cue = None;
            let action = self.scene.as_mut().and_then(|s| {
                let t = s.training.as_mut()?;
                t.refresh_position_state(&s.fight);
                let before = (t.page, t.selected, t.state, t.reaction, t.input_display, t.files.page, t.files.selected, t.files.key, t.files.comment.clone());
                let action = t.input(input);
                if before != (t.page, t.selected, t.state, t.reaction, t.input_display, t.files.page, t.files.selected, t.files.key, t.files.comment.clone()) || action.is_some() {
                    cue = Some(match input {
                        Input::Start | Input::Back => "back",
                        Input::Confirm => "confirm",
                        Input::Vertical(_) | Input::Horizontal(_) => "move",
                    });
                }
                action
            });
            if let (Some(audio), Some(file)) = (self.audio.as_mut(), cue.and_then(|cue| self.menu.as_ref()?.0.training_sound(cue))) {
                audio.sfx(&file, 1.0, 1.0);
            }
            match action {
                Some(Action::SaveFiles) => {
                    if let Some(t) = self.scene.as_ref().and_then(|s| s.training.as_ref()) {
                        let mut save = crate::save::Records::load(&[], &[]);
                        save.vf4_actions.clone_from(&t.files.saved);
                        save.save();
                    }
                }
                Some(Action::CharacterSelect) => self.reselect(),
                Some(Action::MainMenu) => self.leave_fight(),
                Some(action @ (Action::Record(_) | Action::Playback(_, _))) => {
                    if let Some(s) = self.scene.as_mut() {
                        if let Some(t) = s.training.as_mut() {
                            match action {
                                Action::Record(slot) => {
                                    t.slot_comments[slot].clear();
                                    t.recorder.stop();
                                    t.recorder.selected = slot;
                                    t.recorder.start_record(&s.setup, &mut s.fight, &mut s.vf4cam, t.ring);
                                }
                                Action::Playback(slot, continuous) => {
                                    t.recorder.stop();
                                    t.recorder.selected = slot;
                                    t.recorder.start_play(&s.setup, &mut s.fight, &mut s.vf4cam, t.ring, continuous);
                                }
                                _ => unreachable!(),
                            }
                            t.input_history = Default::default();
                        }
                        if let Some(c) = &s.vf4cam {
                            (s.camera.eye, s.camera.target) = (c.eye, c.target);
                        }
                    }
                }
                Some(Action::Position(command)) => {
                    if let Some(s) = self.scene.as_mut() {
                        if let Some(t) = s.training.as_mut() {
                            t.position(command, &s.setup, &mut s.fight, &mut s.vf4cam);
                        }
                        if s.vf4cam.is_none() {
                            s.aim(true);
                        } else if let Some(c) = &s.vf4cam {
                            (s.camera.eye, s.camera.target) = (c.eye, c.target);
                        }
                    }
                }
                Some(Action::Ring(ring)) => {
                    let mut settings = self.scene.as_ref().and_then(|s| s.training.clone());
                    if let Some(t) = settings.as_mut() {
                        t.changed_ring();
                    }
                    let mut args = self.fight_args.clone();
                    let code = format!("TRA{}", ring + 1);
                    if let Some(at) = args.iter().position(|s| s == "--stage").filter(|&i| i + 1 < args.len()) {
                        args[at + 1] = code;
                    } else {
                        args.extend(["--stage".into(), code]);
                    }
                    self.load_fight(&args, settings)?;
                }
                None => {}
            }
            if !self.training_active() {
                self.held.clear();
                self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.0);
            }
            Ok(())
        }

        fn start_fight(&mut self, args: &[String]) -> Result<()> {
            self.load_fight(args, None)
        }

        fn load_fight(&mut self, args: &[String], training: Option<vf4::training::Training>) -> Result<()> {
            self.pause = Default::default();
            self.vs_session.rematch();
            // Drop the previous fight before loading another pair/stage, so
            // character selection cannot retain two sets of GPU/CPU assets.
            self.scene = None;
            self.fight_args = args.to_vec();
            #[cfg(target_os = "android")]
            {
                let root = self.root.clone();
                let args = self.fight_args.clone();
                let worker = std::thread::Builder::new().name("vf4-load".into()).spawn(move || FightData::read(&root, &args))?;
                self.loading = Some(PendingFight { worker, training });
                self.touch.clear();
                Ok(())
            }
            #[cfg(not(target_os = "android"))]
            self.install_fight(FightData::read(&self.root, args)?, training)
        }

        fn install_fight(&mut self, data: FightData, training: Option<vf4::training::Training>) -> Result<()> {
            let r = self.renderer.as_ref().context("renderer not ready")?;
            let mut scene = Scene::from_data(r, &self.root, &self.fight_args, data)?;
            if training.is_some() {
                scene.training = training;
            }
            if let Some(a) = self.audio.as_mut() {
                a.music(scene.music.as_ref());
            }
            self.scene = Some(scene);
            self.versus = self.fight_args.iter().any(|a| a == "--vs");
            self.pads.start_fight();
            self.held.clear();
            self.menu_active = false;
            (self.clock, self.steps) = (web_time::Instant::now(), 0);
            Ok(())
        }

        fn menu_music(&mut self) {
            let sounds = kumite_fs::read(&self.root.join("gameplay/sounds.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let index = self.menu.as_ref().and_then(|(front, _)| front.main_config["music_stream"].as_u64()).unwrap_or(41) as usize;
            if let Some(audio) = self.audio.as_mut() {
                audio.music(stream_track(&self.root, &sounds, index, true).as_ref());
            }
        }

        fn open_main_menu(&mut self) {
            self.menu_active = true;
            if let Some((front, _)) = self.menu.as_mut() {
                front.enter_main();
                if let (Some(audio), Some(file)) = (self.audio.as_mut(), front.menu_sound("open")) {
                    audio.sfx(&file, 1.0, 1.0);
                }
            }
            self.menu_music();
        }

        fn menu_key(&mut self, c: KeyCode) -> Result<()> {
            use kumite_game::virtua_fighter::vf4::menu::{select_move, Action, ROSTER};
            let Some((front, _)) = self.menu.as_mut() else { return Ok(()) };
            let confirm = matches!(c, KeyCode::Enter | KeyCode::Space | KeyCode::KeyK | KeyCode::KeyL);
            let back = matches!(c, KeyCode::Escape | KeyCode::KeyJ);
            let (x, y) = match c {
                KeyCode::ArrowLeft => (-1, 0),
                KeyCode::ArrowRight => (1, 0),
                KeyCode::ArrowUp => (0, -1),
                KeyCode::ArrowDown => (0, 1),
                _ => (0, 0),
            };
            let selector_move = front.menu_sound("selector_move");
            let selector_confirm = front.menu_sound("selector_confirm");
            if let Some(s) = front.selection.as_mut() {
                if s.action == 6 {
                    let side = usize::from(matches!(c, KeyCode::KeyF | KeyCode::KeyH | KeyCode::KeyT | KeyCode::KeyG | KeyCode::KeyZ | KeyCode::KeyX | KeyCode::KeyC | KeyCode::KeyV));
                    let (dx, dy) = match c {
                        KeyCode::KeyF => (-1, 0),
                        KeyCode::KeyH => (1, 0),
                        KeyCode::KeyT => (0, -1),
                        KeyCode::KeyG => (0, 1),
                        _ => (x, y),
                    };
                    let select = matches!(c, KeyCode::Backspace | KeyCode::KeyV);
                    if let Some(row) = s.menus[side] {
                        if select || matches!(c, KeyCode::Escape | KeyCode::KeyJ | KeyCode::KeyZ) {
                            s.close_menu(side);
                        } else if dy != 0 {
                            s.menus[side] = Some((row as i32 + dy).clamp(0, 1) as usize);
                        } else if confirm || matches!(c, KeyCode::KeyX | KeyCode::KeyC) {
                            if row == 0 {
                                front.profiles.switch(side, s.slots);
                            } else {
                                front.selection = None;
                            }
                        }
                        return Ok(());
                    }
                    if select {
                        s.select_button(side);
                        return Ok(());
                    }
                    if c == KeyCode::Escape {
                        if s.ready[side] {
                            s.ready[side] = false;
                        } else {
                            front.selection = None;
                        }
                        return Ok(());
                    }
                    if !s.ready[side] {
                        let slot = select_move(s.slots[side], dx, dy);
                        if slot != s.slots[side] {
                            s.slots[side] = slot;
                            if let (Some(audio), Some(file)) = (self.audio.as_mut(), selector_move.as_ref()) {
                                audio.sfx(file, 1.0, 1.0);
                            }
                            front.profiles.moved(side, s.slots);
                        }
                        // All three attack/guard buttons decide in the retail
                        // character selector, including Square/Guard.
                        if confirm || matches!(c, KeyCode::KeyJ | KeyCode::KeyZ | KeyCode::KeyX | KeyCode::KeyC) {
                            s.ready[side] = true;
                            if let (Some(audio), Some(file)) = (self.audio.as_mut(), selector_confirm.as_ref()) {
                                audio.sfx(file, 1.0, 1.0);
                            }
                        }
                    }
                    if s.remaining_frames() == Some(0) {
                        s.ready = [true; 2];
                    }
                    if s.ready == [true; 2] {
                        self.vs_profiles = std::array::from_fn(|side| front.profiles.selected(side, s.slots[side]));
                        let args = ["--player", ROSTER[s.slots[0]], "--opponent", ROSTER[s.slots[1]], "--stage", "ARE", "--vs"].map(String::from);
                        front.selection = None;
                        self.start_fight(&args)?;
                    }
                    return Ok(());
                }
                if back {
                    if s.side == 1 {
                        s.side = 0;
                    } else {
                        front.selection = None;
                        front.enter_main();
                        if let (Some(audio), Some(file)) = (self.audio.as_mut(), front.menu_sound("submenu")) {
                            audio.sfx(&file, 1.0, 1.0);
                        }
                    }
                } else if x != 0 || y != 0 {
                    let slot = select_move(s.slots[s.side], x, y);
                    if slot != s.slots[s.side] {
                        s.slots[s.side] = slot;
                        if let (Some(audio), Some(file)) = (self.audio.as_mut(), selector_move.as_ref()) {
                            audio.sfx(file, 1.0, 1.0);
                        }
                    }
                } else if confirm {
                    if let (Some(audio), Some(file)) = (self.audio.as_mut(), selector_confirm.as_ref()) {
                        audio.sfx(file, 1.0, 1.0);
                    }
                    if s.action <= 4 {
                        let (player, action) = (ROSTER[s.slots[0]], s.action);
                        front.selection = None;
                        self.start_arcade(player, action)?;
                    } else if s.action == 7 {
                        let args = ["--player", ROSTER[s.slots[0]], "--command-training"].map(String::from);
                        front.selection = None;
                        self.start_fight(&args)?;
                    } else if s.side == 0 {
                        s.side = 1;
                    } else {
                        let args: Vec<String> = [
                            "--player",
                            ROSTER[s.slots[0]],
                            "--opponent",
                            ROSTER[s.slots[1]],
                            "--stage",
                            if s.action == 8 { "TRA1" } else { "ARE" },
                            if s.action == 8 { "--training" } else { "--vs" },
                        ]
                        .into_iter()
                        .map(String::from)
                        .collect();
                        front.selection = None;
                        self.start_fight(&args)?;
                    }
                }
                return Ok(());
            }
            if !front.main_ready(y != 0) {
                return Ok(());
            }
            let before = (front.menu.current().name.clone(), front.menu.current().title);
            front.notice = None;
            let action = if back {
                front.menu.back()
            } else if confirm {
                front.menu.confirm()
            } else {
                if y != 0 {
                    front.menu.move_cursor(y);
                }
                Action::None
            };
            let cue = match action {
                Action::Title => Some("submenu"),
                Action::Launch(_) => Some("confirm"),
                Action::None if before.1 != front.menu.current().title => Some("submenu"),
                Action::None if before.0 != front.menu.current().name => Some("move"),
                _ => None,
            };
            if let (Some(audio), Some(file)) = (self.audio.as_mut(), cue.and_then(|cue| front.menu_sound(cue))) {
                audio.sfx(&file, 1.0, 1.0);
                log::debug!(target: "vf4_menu", "sound {}", file.display());
            }
            front.sync_main();
            match action {
                Action::Launch(7) if !kumite_fs::exists(&self.root.join("gameplay/command_training.json")) => {
                    front.notice = Some("Convert your VF4 disc again to use Command Training.".to_owned());
                }
                Action::Title | Action::Launch(0..=4 | 6..=8) => front.hide_main(action),
                Action::Launch(_) => front.notice = Some("This mode is still being implemented.".to_owned()),
                Action::None => {}
            }
            Ok(())
        }

        fn key(&mut self, el: &ActiveEventLoop, c: KeyCode, state: ElementState, repeat: bool) {
            #[cfg(target_os = "android")]
            if self.loading.is_some() {
                return;
            }
            if c == KeyCode::F10 && state == ElementState::Pressed && (self.title.is_some() || self.menu_active) {
                self.game_data = true;
                return;
            }
            let start = matches!(c, KeyCode::Enter | KeyCode::Space | KeyCode::KeyJ | KeyCode::KeyK | KeyCode::KeyL);
            if self.title.is_some() {
                if state == ElementState::Pressed && !repeat {
                    if c == KeyCode::Escape {
                        el.exit();
                    }
                    if start && self.title_transition.is_none() {
                        let direct = self.args.iter().any(|a| matches!(a.as_str(), "--direct" | "--training" | "--command-training" | "--command-demo" | "--cpu" | "--vs" | "--player"));
                        if direct {
                            self.title = None;
                            if let Err(e) = self.start_fight(&self.args.clone()) {
                                self.error = Some(e);
                                el.exit();
                            }
                        } else {
                            self.title_transition = Some(web_time::Instant::now());
                            if let (Some(audio), Some((front, _))) = (self.audio.as_mut(), self.menu.as_ref())
                                && let Some(file) = front.menu_sound("mask")
                            {
                                audio.sfx(&file, 1.0, 1.0);
                            }
                        }
                    }
                }
                return;
            }
            if self.menu_active {
                if state == ElementState::Pressed
                    && !repeat
                    && let Err(e) = self.menu_key(c)
                {
                    log::error!("{e:#}");
                    self.arcade = None;
                    if let Some((front, _)) = self.menu.as_mut() {
                        front.notice = Some(format!("Could not load the fight: {e}"));
                    }
                }
                return;
            }
            if self.vs_session.showing_result {
                if state == ElementState::Pressed && !repeat {
                    match c {
                        KeyCode::ArrowUp | KeyCode::KeyT => self.vs_session.move_cursor(-1),
                        KeyCode::ArrowDown | KeyCode::KeyG => self.vs_session.move_cursor(1),
                        KeyCode::Enter | KeyCode::Space | KeyCode::KeyK | KeyCode::KeyL | KeyCode::KeyX | KeyCode::KeyC => {
                            use kumite_game::virtua_fighter::vf4::versus::Action;
                            match self.vs_session.action() {
                                Action::Rematch => {
                                    if let Err(e) = self.start_fight(&self.fight_args.clone()) {
                                        self.error = Some(e);
                                        el.exit();
                                    }
                                }
                                Action::CharacterSelect => self.reselect(),
                                Action::MainMenu => self.leave_fight(),
                            }
                        }
                        _ => {}
                    }
                }
                return;
            }
            if self.training_active() || self.command_demo() {
                if state == ElementState::Pressed
                    && !repeat
                    && let Err(e) = self.training_key(c)
                {
                    self.error = Some(e);
                    el.exit();
                }
                return;
            }
            if self.pause.active() {
                if state == ElementState::Pressed && !repeat {
                    use kumite_game::virtua_fighter::vf4::pause::Input;
                    let input = match c {
                        KeyCode::Enter => Some(Input::Start),
                        KeyCode::Escape | KeyCode::KeyJ => Some(Input::Back),
                        KeyCode::Space | KeyCode::KeyK | KeyCode::KeyL => Some(Input::Confirm),
                        KeyCode::ArrowUp => Some(Input::Vertical(-1)),
                        KeyCode::ArrowDown => Some(Input::Vertical(1)),
                        _ => None,
                    };
                    if let Some(input) = input {
                        if let Some(destination) = self.pause.input(input) {
                            if destination == vf4::pause::Destination::CharacterSelect {
                                self.reselect();
                            } else {
                                self.leave_fight();
                            }
                        }
                        if !self.pause.active() {
                            self.held.clear();
                            self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.0);
                        }
                    }
                }
                return;
            }
            if state == ElementState::Pressed && !repeat && start {
                use kumite_game::virtua_fighter::vf4::arcade::State;
                match self.arcade.as_ref().map(|a| a.state()) {
                    Some(State::Continue { .. }) => {
                        if let Some(a) = self.arcade.as_mut() {
                            a.retry();
                        }
                        if let Err(e) = self.start_arcade_bout() {
                            self.error = Some(e);
                            el.exit();
                        }
                        return;
                    }
                    Some(State::Cleared | State::GameOver) => {
                        self.leave_fight();
                        return;
                    }
                    _ => {}
                }
            }
            if matches!(c, KeyCode::Enter | KeyCode::Escape | KeyCode::Backspace) && state == ElementState::Pressed && !repeat {
                if self.arcade.as_ref().is_none_or(|a| a.state() == vf4::arcade::State::Fighting) {
                    if let Some(c) = self.scene.as_mut().and_then(|s| s.command.as_mut()) {
                        c.open();
                    } else if let Some(t) = self.scene.as_mut().and_then(|s| s.training.as_mut()) {
                        t.open();
                    } else {
                        self.pause.open(self.versus);
                    }
                    self.held.clear();
                }
                return;
            }
            if !repeat {
                self.held.event(c, state);
            }
        }

        fn pads(&mut self) -> [Buttons; 2] {
            let [first, second] = self.held.take();
            let p1 = self.p1_script.get(self.steps as usize).copied().unwrap_or(first);
            let p2 = if self.versus { second } else { self.script.get(self.steps as usize).copied().unwrap_or_default() };
            self.pads.take([p1, p2], self.versus)
        }
    }

    impl ApplicationHandler for Play {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            if self.window.is_some() {
                #[cfg(target_os = "android")]
                if let (true, Some(w)) = (std::mem::take(&mut self.suspended), self.window.clone()) {
                    let size = w.inner_size();
                    if let Some(r) = self.renderer.as_mut()
                        && let Err(e) = r.set_surface(Some(w.into()), size.width.max(1), size.height.max(1))
                    {
                        self.error = Some(e);
                        el.exit();
                    }
                    self.occluded = false;
                    self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.0);
                    if let Some(a) = &self.audio {
                        a.pause(false);
                    }
                }
                return;
            }
            let made = (|| -> Result<()> {
                let attrs = Window::default_attributes().with_title("OpenKumite: Virtua Fighter 4 Evolution").with_inner_size(winit::dpi::LogicalSize::new(1280, 720));
                #[cfg(target_arch = "wasm32")]
                let attrs = winit::platform::web::WindowAttributesExtWebSys::with_append(attrs, true);
                let window = Arc::new(el.create_window(attrs)?);
                let size = window.inner_size();
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let r = Renderer::new(window.clone(), size.width.max(1), size.height.max(1))?;
                    self.attach(window, r)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    self.window = Some(window.clone());
                    let pending = self.pending.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let result = Renderer::new_async(window.clone(), size.width.max(1), size.height.max(1)).await;
                        *pending.borrow_mut() = Some(result);
                        window.request_redraw();
                    });
                    Ok(())
                }
            })();
            if let Err(e) = made {
                self.error = Some(e);
                el.exit();
            }
        }

        #[cfg(target_os = "android")]
        fn suspended(&mut self, _: &ActiveEventLoop) {
            self.suspended = true;
            self.occluded = true;
            self.held.clear();
            self.touch.clear();
            self.pads = Default::default();
            self.gamepads.release_all();
            if let Some(a) = &self.audio {
                a.pause(true);
            }
            if let Some(r) = self.renderer.as_mut() {
                let _ = r.set_surface(None, 0, 0);
            }
        }

        fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            #[cfg(target_os = "android")]
            {
                if self.suspended {
                    return;
                }
                if let WindowEvent::Touch(t) = &event {
                    if self.loading.is_some() {
                        return;
                    }
                    self.gamepads.touch.shown = true;
                    if let Some(w) = &self.window {
                        let size = w.inner_size();
                        let changes =
                            self.touch.finger(t.id, t.phase, egui::pos2(t.location.x as f32, t.location.y as f32), [size.width as f32, size.height as f32], self.title.is_some() || self.menu_active);
                        for (key, pressed) in changes {
                            self.key(el, key, if pressed { ElementState::Pressed } else { ElementState::Released }, false);
                        }
                    }
                    return;
                }
                if let WindowEvent::KeyboardInput { device_id, event, .. } = &event {
                    if self.gamepads.key(*device_id, event.physical_key, event.state == ElementState::Pressed, event.repeat) {
                        return;
                    }
                    if event.physical_key == PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Android(4)) {
                        self.key(el, KeyCode::Escape, event.state, event.repeat);
                        return;
                    }
                }
                if matches!(event, WindowEvent::Focused(false) | WindowEvent::Occluded(true)) {
                    self.touch.clear();
                    self.gamepads.release_all();
                }
            }
            let layer = if let Some((layer, _)) = self.title.as_mut() {
                Some(layer)
            } else if self.menu_active {
                self.menu.as_mut().map(|(_, layer)| layer)
            } else {
                None
            };
            if let (Some(layer), Some(window)) = (layer, self.window.as_deref())
                && layer.on_event(window, &event)
            {
                return;
            }
            match event {
                WindowEvent::CloseRequested => el.exit(),
                WindowEvent::Focused(false) => {
                    self.held.clear();
                    self.pads = Default::default();
                }
                WindowEvent::Occluded(hidden) => {
                    self.occluded = hidden;
                    self.held.clear();
                    self.pads = Default::default();
                    if !hidden {
                        // Resume at the same simulation frame, with no hidden
                        // time or stale held input replayed into the fight.
                        self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.0);
                        if let Some(w) = &self.window {
                            w.request_redraw();
                        }
                    }
                }
                WindowEvent::Resized(s) => {
                    if let Some(r) = &mut self.renderer {
                        r.resize(s.width.max(1), s.height.max(1));
                    }
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    if let PhysicalKey::Code(c) = event.physical_key {
                        self.key(el, c, event.state, event.repeat);
                    }
                }
                WindowEvent::RedrawRequested if self.occluded => {}
                #[cfg(target_os = "android")]
                WindowEvent::RedrawRequested if self.loading.is_some() => {
                    if let (Some((_, layer)), Some(r)) = (&mut self.menu, &mut self.renderer) {
                        let mut frame = layer.run(self.window.as_deref(), r.size(), |ctx| {
                            let screen = ctx.content_rect();
                            let p = ctx.layer_painter(egui::LayerId::background());
                            p.rect_filled(screen, 0.0, egui::Color32::from_rgb(10, 14, 24));
                            p.text(screen.center(), egui::Align2::CENTER_CENTER, "Loading fight…", egui::FontId::proportional(screen.height() * 0.04), egui::Color32::WHITE);
                        });
                        if let Err(e) = r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame)) {
                            log::error!("{e:#}");
                        }
                    }
                }
                WindowEvent::RedrawRequested if self.title.is_some() => {
                    // mainsel_mode_mask: a 30-frame fade, then MainSel's own
                    // entrance and sound. Repeated input cannot restart it.
                    let fade = self.title_transition.map_or(0.0, |t| (t.elapsed().as_secs_f32() * 2.0).min(1.0));
                    if fade >= 1.0 {
                        self.title_transition = None;
                        self.title = None;
                        self.open_main_menu();
                        return;
                    }
                    if let (Some((egui, pic)), Some(r), Some(w)) = (self.title.as_mut(), self.renderer.as_mut(), self.window.as_deref()) {
                        let size = r.size();
                        let mut frame = egui.run(Some(w), size, |ctx| {
                            draw_title(ctx, pic, &self.root);
                            #[cfg(target_os = "android")]
                            if self.gamepads.touch.shown {
                                crate::vf4touch::Pad::draw(ctx, true);
                            }
                            ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.content_rect(), 0.0, egui::Color32::from_black_alpha((fade * 255.0) as u8));
                            #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
                            {
                                self.game_data |= crate::datascreen::game_data_button(ctx);
                            }
                        });
                        if let Err(e) = r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame)) {
                            log::error!("{e:#}");
                        }
                    }
                }
                WindowEvent::RedrawRequested if self.menu_active => {
                    if let Some((front, _)) = self.menu.as_mut() {
                        let (sounds, action) = front.main_events();
                        if let Some(audio) = self.audio.as_mut() {
                            for file in sounds {
                                audio.sfx(&file, 1.0, 1.0);
                            }
                        }
                        match action {
                            Some(vf4::menu::Action::Title) => {
                                if let Some(audio) = self.audio.as_mut() {
                                    audio.music(None);
                                }
                                if let Some(r) = self.renderer.as_ref() {
                                    self.title = Some((crate::debug::EguiLayer::new(r.device(), r.overlay_format(), self.window.as_deref()), None));
                                }
                                return;
                            }
                            Some(vf4::menu::Action::Launch(action)) => front.selection = Some(crate::vf4menu::Selection::new(action)),
                            _ => {}
                        }
                    }
                    if self.menu.as_ref().and_then(|(m, _)| m.selection.as_ref()).and_then(|s| s.remaining_frames()) == Some(0) {
                        if let Err(e) = self.menu_key(KeyCode::Enter) {
                            log::error!("{e:#}");
                            self.arcade = None;
                            if let Some((front, _)) = self.menu.as_mut() {
                                front.notice = Some(format!("Could not load the fight: {e}"));
                            }
                        }
                        return;
                    }
                    if let (Some((menu, egui)), Some(r), Some(w)) = (self.menu.as_mut(), self.renderer.as_mut(), self.window.as_deref()) {
                        let size = r.size();
                        let mut frame = egui.run(Some(w), size, |ctx| {
                            menu.draw(ctx);
                            #[cfg(target_os = "android")]
                            if self.gamepads.touch.shown {
                                crate::vf4touch::Pad::draw(ctx, true);
                            }
                            #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
                            {
                                self.game_data |= crate::datascreen::game_data_button(ctx);
                            }
                        });
                        if let Err(e) = r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame)) {
                            log::error!("{e:#}");
                        }
                    }
                }
                WindowEvent::RedrawRequested => {
                    // 60 steps a second of the clock
                    let mut due = (self.clock.elapsed().as_secs_f64() * 60.0) as u64;
                    // A suspended window or a slow asset/GPU operation must
                    // not replay seconds of the last held input in one redraw.
                    if due.saturating_sub(self.steps) > 6 {
                        due = self.steps + 6;
                        self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(due as f64 / 60.0);
                    }
                    while !self.pause.active() && (!self.training_active() || self.scene.as_ref().is_some_and(|s| s.command.is_some())) && !self.vs_session.showing_result && self.steps < due {
                        let pads = self.pads();
                        use kumite_game::virtua_fighter::vf4::arcade::State;
                        if let Some(a) = self.arcade.as_mut() {
                            if a.state() != State::Fighting {
                                let previous = a.state();
                                a.continue_frame();
                                if previous != State::GameOver
                                    && a.state() == State::GameOver
                                    && let (Some(s), Some(audio)) = (self.scene.as_ref(), self.audio.as_mut())
                                {
                                    audio.music(stream_music(&self.root, &s.sound_ids, 0x35c, false).as_ref());
                                    // gameover_init_wait requests sound 0x3b9,
                                    // SE_SYSTEM set 1 sequence 18 (announcer).
                                    if let Some(file) = s.se_file("SE_SYSTEM", 1, 18) {
                                        audio.sfx(&file, 1.0, 1.0);
                                    }
                                }
                                if a.return_to_menu() {
                                    self.leave_fight();
                                    break;
                                }
                                if let Some((h, _)) = self.scene.as_mut().and_then(|s| s.hud.as_mut()) {
                                    h.arcade = Some(a.state());
                                }
                                self.steps += 1;
                                continue;
                            }
                            if self.scene.as_ref().is_some_and(|s| s.fight.phase == vf4::fight::Phase::Fight) {
                                a.fight_frame();
                            }
                        }
                        if let Some(s) = &mut self.scene {
                            s.step(pads);
                            if let Some(a) = self.audio.as_mut() {
                                for p in &s.sounds {
                                    a.sound(p);
                                }
                            }
                            if s.fight.phase == vf4::fight::Phase::Over {
                                if self.versus {
                                    if !self.vs_session.showing_result
                                        && let Some((front, _)) = self.menu.as_mut()
                                    {
                                        let player = arg(&self.fight_args, "--player").unwrap_or_else(|| "AKI".into()).to_uppercase();
                                        let opponent = arg(&self.fight_args, "--opponent").unwrap_or_else(|| "LAU".into()).to_uppercase();
                                        front.record_vs([&player, &opponent], self.vs_profiles, s.fight.winner);
                                    }
                                    self.vs_session.finish(s.fight.winner);
                                    self.held.clear();
                                }
                                if let Some(a) = self.arcade.as_mut() {
                                    a.finish_match(s.fight.winner == Some(0));
                                    if matches!(a.state(), State::Continue { .. })
                                        && let Some(audio) = self.audio.as_mut()
                                    {
                                        audio.music(stream_music(&self.root, &s.sound_ids, 0x359, false).as_ref());
                                    }
                                    if let Some((h, _)) = s.hud.as_mut() {
                                        h.arcade = Some(a.state());
                                    }
                                }
                            }
                        }
                        self.steps += 1;
                        if self.arcade.as_ref().is_some_and(|a| a.state() == State::NextBout) {
                            if let Err(e) = self.start_arcade_bout() {
                                self.error = Some(e);
                                el.exit();
                            }
                            break;
                        }
                    }
                    if let (Some(s), Some(r)) = (&mut self.scene, &mut self.renderer) {
                        let pause = self.pause;
                        let menu = &mut self.menu;
                        let result = &self.vs_session;
                        let training = s.training.clone();
                        if let Err(e) = s.draw_with(r, !result.showing_result && !training.as_ref().is_some_and(|t| t.active()), |ctx| {
                            #[cfg(target_os = "android")]
                            if self.gamepads.touch.shown {
                                crate::vf4touch::Pad::draw(ctx, false);
                            }
                            if let Some((front, _)) = menu {
                                if result.showing_result {
                                    front.draw_vs_result(ctx, result);
                                } else if let Some(training) = &training {
                                    front.draw_training(ctx, training);
                                } else {
                                    front.draw_pause(ctx, pause);
                                }
                            }
                        }) {
                            log::error!("{e:#}");
                        }
                    }
                }
                _ => {}
            }
        }

        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            #[cfg(target_os = "android")]
            if let Some(load) = &self.loading {
                // Consume the selection button and other taps during the load.
                // Retain actual button releases so guard cannot get stuck.
                self.gamepads.poll(&self.controls);
                self.gamepads.frame_pads(&self.controls);
                if self.occluded || self.suspended {
                    el.set_control_flow(ControlFlow::Wait);
                    return;
                }
                if !load.worker.is_finished() {
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                    el.set_control_flow(ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(33)));
                    return;
                }
                let Some(load) = self.loading.take() else { return };
                let result = load.worker.join().unwrap_or_else(|_| Err(anyhow::anyhow!("VF4 loading thread stopped")));
                if let Err(e) = result.and_then(|data| self.install_fight(data, load.training)) {
                    log::error!("{e:#}");
                    self.arcade = None;
                    self.open_main_menu();
                    if let Some((front, _)) = &mut self.menu {
                        front.notice = Some(format!("Could not load the fight: {e}"));
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                if (self.title.is_some() || self.menu_active) && crate::gamedata::web::open_asked() {
                    self.game_data = true;
                }
            }
            {
                let mut presses: Vec<_> = self.gamepads.poll(&self.controls).into_iter().map(|(p, b, _)| (p, b)).collect();
                let directions = self.gamepads.frame_pads(&self.controls);
                let held = self.gamepads.held();
                let menu = self.pad_menu_active();
                let demo = self.command_demo();
                for i in 0..2 {
                    self.pads.update(i, directions[i].unwrap_or_default(), held[i].as_deref().unwrap_or_default(), !menu, &mut presses);
                }
                for (side, button) in presses {
                    let selection = self.menu.as_ref().and_then(|(f, _)| f.selection.as_ref());
                    let Some(c) = pad_key(side, button, selection, demo) else { continue };
                    if menu || matches!(c, KeyCode::Enter | KeyCode::Escape) {
                        self.key(el, c, ElementState::Pressed, false);
                        // Menu presses are one-shot keys without key-up events.
                        // Never deliver the rest of a chord to a new fight.
                        if self.pad_menu_active() != menu || self.command_demo() != demo {
                            break;
                        }
                    }
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                if let (Some(w), Some(page)) = (&self.window, web_sys::window())
                    && let (Some(cw), Some(ch)) = (page.inner_width().ok().and_then(|v| v.as_f64()), page.inner_height().ok().and_then(|v| v.as_f64()))
                    && self.page_size != [cw, ch]
                    && cw > 0.0
                    && ch > 0.0
                {
                    self.page_size = [cw, ch];
                    let _ = w.request_inner_size(winit::dpi::LogicalSize::new(cw, ch));
                }
                let arrived = self.pending.borrow_mut().take();
                if let Some(result) = arrived
                    && let Err(e) = result.and_then(|r| self.attach(self.window.clone().context("VF4 window missing")?, r))
                {
                    crate::page_error(&format!("VF4: {e:#}"));
                    self.error = Some(e);
                    el.exit();
                }
                if let Some(audio) = self.audio.as_mut() {
                    audio.resume();
                }
            }
            if self.occluded {
                el.set_control_flow(ControlFlow::Wait);
                return;
            }
            // Web redraws already schedule requestAnimationFrame. Busy polling
            // here reads every gamepad thousands of times between frames.
            if let Some(w) = &self.window {
                w.request_redraw();
                #[cfg(target_arch = "wasm32")]
                {
                    el.set_control_flow(ControlFlow::Wait);
                    return;
                }
            }
            el.set_control_flow(ControlFlow::Poll);
        }
    }

    impl Play {
        pub(crate) fn new(root: &Path, args: &[String]) -> Self {
            Self::with_gamepads(root, args, crate::gamepad::Gamepads::new())
        }

        pub(crate) fn with_gamepads(root: &Path, args: &[String], gamepads: crate::gamepad::Gamepads) -> Self {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(message) = crate::save::lock() {
                log::warn!("{message}");
            }
            let script = arg(args, "--p2").map(|s| script(&s)).unwrap_or_default();
            let p1_script = arg(args, "--p1").map(|s| super::script(&s)).unwrap_or_default();
            Self {
                root: root.to_path_buf(),
                args: args.to_vec(),
                window: None,
                occluded: false,
                #[cfg(target_os = "android")]
                suspended: false,
                #[cfg(target_os = "android")]
                loading: None,
                #[cfg(target_os = "android")]
                touch: Default::default(),
                renderer: None,
                #[cfg(target_arch = "wasm32")]
                pending: Default::default(),
                game_data: false,
                scene: None,
                fight_args: Vec::new(),
                held: Default::default(),
                script,
                p1_script,
                gamepads,
                controls: Default::default(),
                pads: Default::default(),
                #[cfg(target_arch = "wasm32")]
                page_size: [0.0; 2],
                clock: web_time::Instant::now(),
                steps: 0,
                audio: crate::audio::Audio::new().map(|mut audio| {
                    audio.muted = args.iter().any(|a| a == "--mute");
                    audio
                }),
                title: None,
                menu: None,
                menu_active: false,
                title_transition: None,
                versus: false,
                vs_session: Default::default(),
                vs_profiles: [0, 1],
                arcade: None,
                pause: Default::default(),
                error: None,
            }
        }
    }

    #[cfg(test)]
    mod controller_tests {
        use super::*;

        #[test]
        fn taps_survive_polls_once_and_second_pad_plays_only_in_versus() {
            let mut pads = FightPads::default();
            let keys = [Buttons::default(); 2];
            pads.update(0, Default::default(), &[], true, &mut vec![(0, B::R1)]);
            pads.update(0, Default::default(), &[], true, &mut vec![]);
            pads.update(1, kumite_sim::input::Pad { right: true, ..Default::default() }, &[B::West], true, &mut vec![]);
            assert_eq!(pads.take(keys, false), [Buttons { p: true, k: true, ..Default::default() }, keys[1]]);
            assert_eq!(pads.take(keys, true), [keys[0], Buttons { g: true, right: true, ..Default::default() }]);
            pads.update(1, Default::default(), &[], true, &mut vec![]);
            assert_eq!(pads.take(keys, true), keys);
        }

        #[test]
        fn selecting_a_character_does_not_complete_the_first_punch_exercise() {
            let mut pads = FightPads::default();
            let keys = [Buttons::default(); 2];
            for side in 0..2 {
                pads.update(side, Default::default(), &[B::South], false, &mut vec![(side, B::South)]);
            }
            pads.start_fight();
            for side in 0..2 {
                pads.update(side, Default::default(), &[B::South], true, &mut vec![]);
            }
            assert_eq!(pads.take(keys, true), keys);
            // A different physical punch should work immediately, as should
            // the same button after release (even within one native poll).
            pads.update(0, Default::default(), &[B::South, B::North], true, &mut vec![(0, B::North)]);
            pads.update(1, Default::default(), &[B::South], true, &mut vec![(1, B::South)]);
            assert_eq!(pads.take(keys, true), [Buttons { p: true, ..Default::default() }; 2]);
            pads.update(0, Default::default(), &[B::South], true, &mut vec![]);
            pads.update(1, Default::default(), &[], true, &mut vec![]);
            assert_eq!(pads.take(keys, true), keys);
            pads.update(0, Default::default(), &[], true, &mut vec![]);
            pads.update(0, Default::default(), &[B::South], true, &mut vec![(0, B::South)]);
            assert!(pads.take(keys, false)[0].p);
        }

        #[test]
        fn evolution_default_bindings_match_the_ps2_on_both_sides() {
            // P, K and G in the translated pad at 0x74cc40, SLUS-20616 (C9DEF513).
            let map = [(B::North, 0x10), (B::South, 0x10), (B::West, 0x80), (B::East, 0x20), (B::L1, 0x90), (B::L2, 0xb0), (B::R1, 0x30), (B::R2, 0xa0)];
            for side in 0..2 {
                for (button, mask) in map {
                    let mut pads = FightPads::default();
                    let expected = Buttons { g: mask & 0x80 != 0, p: mask & 0x10 != 0, k: mask & 0x20 != 0, ..Default::default() };
                    pads.update(side, Default::default(), &[button], true, &mut vec![(side, button)]);
                    for _ in 0..2 {
                        let sampled = pads.take(Default::default(), true);
                        assert_eq!(sampled[side], expected, "{button:?}");
                        assert_eq!(sampled[1 - side], Buttons::default());
                    }
                    pads.update(side, Default::default(), &[], true, &mut vec![(side, button)]);
                    assert_eq!(pads.take(Default::default(), true)[side], expected);
                    assert_eq!(pads.take(Default::default(), true), [Buttons::default(); 2]);
                }
            }
        }

        #[test]
        fn short_keyboard_and_touch_inputs_survive_until_exactly_one_tick() {
            let mut keys = FightKeys::default();
            for key in [KeyCode::KeyJ, KeyCode::KeyK, KeyCode::KeyC, KeyCode::ArrowRight] {
                keys.event(key, ElementState::Pressed);
                keys.event(key, ElementState::Released);
            }
            assert_eq!(keys.take(), [Buttons { g: true, p: true, right: true, ..Default::default() }, Buttons { k: true, ..Default::default() }]);
            assert_eq!(keys.take(), [Buttons::default(); 2]);
            keys.event(KeyCode::KeyL, ElementState::Pressed);
            keys.clear();
            assert_eq!(keys.take(), [Buttons::default(); 2]);
        }

        #[test]
        fn menu_cancel_buttons_decide_characters_and_profiles_belong_to_the_correct_side() {
            use KeyCode::*;
            for (button, key) in [(B::L2, ArrowLeft), (B::R2, ArrowRight)] {
                assert_eq!(pad_key(0, button, None, true), Some(key));
                assert_eq!(pad_key(0, button, None, false), None);
            }
            let mut select = crate::vf4menu::Selection::new(6);
            for button in [B::North, B::West] {
                assert_eq!(pad_key(0, button, None, false), Some(KeyJ));
                assert_eq!(pad_key(1, button, None, false), Some(KeyJ));
                assert_eq!(pad_key(0, button, Some(&select), false), Some(KeyK));
                assert_eq!(pad_key(1, button, Some(&select), false), Some(KeyX));
            }
            assert_eq!(pad_key(0, B::Select, Some(&select), false), Some(Backspace));
            assert_eq!(pad_key(1, B::Select, Some(&select), false), Some(KeyV));
            select.ready[1] = true;
            select.select_button(1);
            assert_eq!(select.ready, [false; 2]);
            assert_eq!(select.menus, [None; 2]);
            select.select_button(1);
            assert_eq!(select.menus, [None, Some(0)]);
            assert_eq!(pad_key(1, B::North, Some(&select), false), Some(KeyZ));
            assert_eq!(pad_key(0, B::North, Some(&select), false), Some(KeyK));
            assert_eq!(pad_key(1, B::East, Some(&select), false), Some(KeyX));
            assert_eq!(pad_key(1, B::Up, Some(&select), false), Some(KeyT));
            assert_eq!(pad_key(2, B::Start, Some(&select), false), None);
        }

        #[test]
        fn stick_moves_menu_once_without_doubling_a_dpad_press() {
            let mut pads = FightPads::default();
            let down = kumite_sim::input::Pad { down: true, ..Default::default() };
            let mut events = vec![(0, B::Down)];
            pads.update(0, down, &[], false, &mut events);
            pads.update(1, down, &[], false, &mut events);
            assert_eq!(events, [(0, B::Down), (1, B::Down)]);
            events.clear();
            pads.update(1, down, &[], false, &mut events);
            assert!(events.is_empty());
        }
    }
}

pub(crate) use window::Play;

/// One VF4 model for a mixed scene, using the same materials, hands and face rig.
pub(crate) struct SoloBody(Body);
impl SoloBody {
    pub(crate) fn step(&mut self, setup: &Setup, fight: &Fight, pose: Option<&[Mat4]>) {
        self.0.step_cloth(setup, fight, 0, pose);
    }
    pub(crate) fn load(r: &Renderer, setup: &Setup) -> Result<Self> {
        let data = &setup.fighters[0];
        let load = |p: &Path| Model::from_glb(&kumite_fs::read(p)?);
        let mut b = body(r, &load(&data.model)?, &data.joints, true);
        for p in &data.faces {
            let face = p.as_ref().map(|p| load(p)).transpose()?.unwrap_or_default();
            b.faces.push(body(r, &face, &data.joints, false));
        }
        if let Some((path, rig)) = &data.talking_face {
            let m = load(path)?;
            let slots = m.joints.iter().map(|n| rig.slot(n).with_context(|| format!("unmapped facial joint {n}"))).collect::<Result<Vec<_>>>()?;
            b.talking = Some(TalkingFace { body: Box::new(body(r, &m, &[], false)), slots });
        }
        Ok(Self(b))
    }
    pub(crate) fn draw<'a>(&'a self, r: &Renderer, setup: &Setup, fight: &Fight, pose: Option<&[Mat4]>) -> Result<Vec<&'a SkinnedModel>> {
        let i = 0;
        let face_motion = setup.info(0, &fight.f[0].mot.name).and_then(|m| m.face_motion).and_then(|id| setup.name_of(0, id)).and_then(|n| setup.motion(0, n)).map(|(m, _)| m);
        let f = &fight.f[0];
        let mut worlds = pose.map_or_else(|| setup.pose(i, f), |p| p.to_vec());
        let data = &setup.fighters[i];
        if let Some(motion) = face_motion
            && let Some(head) = data.joints.iter().position(|j| j.name == "j_kubi")
        {
            let skin = worlds[head] * Mat4::from_cols_array(&data.joints[head].inv_bind);
            let rotation = vf4::face::Rig::eye_rotation(&motion.ch, f.mot.f, f.mot.mirror, data.char_id, data.costume);
            for side in ["l", "r"] {
                let eye = data.joints.iter().position(|j| j.name == format!("j_eye_{side}"));
                let pivot = data.joints.iter().position(|j| j.name == format!("c_eye_{side}"));
                if let (Some(eye), Some(pivot)) = (eye, pivot) {
                    let ib = Mat4::from_cols_array(&data.joints[pivot].inv_bind);
                    worlds[eye] = skin * ib.inverse() * rotation * ib * Mat4::from_cols_array(&data.joints[eye].inv_bind).inverse();
                }
            }
        }
        let body = &self.0;
        let bones: Vec<Mat4> = body.joints.iter().map(|(j, ib)| worlds.get(*j).copied().unwrap_or(Mat4::IDENTITY) * *ib).collect();
        for p in &body.pieces {
            r.update_bones(&p.model, &bones);
            if let Some(cloth) = &p.cloth {
                cloth.upload(r, &p.model, &bones, body.shadow_piece.zip(p.shadow_offset).map(|(i, offset)| (&body.pieces[i].model, offset)));
            }
        }
        if let (Some(talking), Some((_, rig)), Some(motion)) = (&body.talking, &setup.fighters[i].talking_face, face_motion) {
            let deltas = rig.deltas(&motion.ch, f.mot.f);
            let head = setup.fighters[i].joints.iter().position(|j| j.name == "j_kubi").context("fighter has no head joint")?;
            let skin = worlds[head] * Mat4::from_cols_array(&setup.fighters[i].joints[head].inv_bind);
            let bones: Vec<_> = talking.slots.iter().map(|&slot| skin * Mat4::from_translation(deltas[slot])).collect();
            for p in &talking.body.pieces {
                r.update_bones(&p.model, &bones);
            }
        }
        let expression = f.face.expression();
        if let Some(face) = expression.checked_sub(1).and_then(|n| body.faces.get(n)) {
            let bones: Vec<_> = face.joints.iter().map(|(j, ib)| worlds.get(*j).copied().unwrap_or(Mat4::IDENTITY) * *ib).collect();
            for p in &face.pieces {
                r.update_bones(&p.model, &bones);
            }
        }
        // the hand shapes the motion holds (nodes 13, 21: 0.2 a fist .. 0 open; vf4conv's bake; swapped in the other
        // stance, rig::mirror)
        let s = setup.motion(i, &f.mot.name).map_or([0, 0], |(m, _)| {
            (if f.mot.mirror { [21usize, 13] } else { [13, 21] }).map(|n| {
                let v = m.ch.nodes.get(n).and_then(|c| c[0].as_deref()).map_or(0.2, |k| ok_vf4_converter::rig::eval_keys(k, f.mot.f));
                ((0.2 - v) / 0.2 * 7.0).round().clamp(0.0, 7.0) as usize
            })
        });
        let shown = [format!("hand_l_{}", s[0]), format!("hand_r_{}", s[1])];
        let b = &self.0;
        let face = b
            .talking
            .as_ref()
            .filter(|_| face_motion.is_some())
            .map(|t| t.body.as_ref())
            .or_else(|| fight.f[0].face.expression().checked_sub(1).and_then(|n| b.faces.get(n)).filter(|f| !f.pieces.is_empty()));
        Ok(b.pieces
            .iter()
            .filter(|p| (!p.expression || face.is_none()) && p.group.as_ref().is_none_or(|g| shown.contains(g)))
            .chain(face.into_iter().flat_map(|f| &f.pieces))
            .map(|p| &p.model)
            .collect())
    }
}

/// Specular RGB occupies the last three LIGHT_INFINITE values. El3D's
/// material path uses a squared reflected-eye lobe (0x39d5b8..0x39d610),
/// irrespective of the authored power field used by other material paths.
fn scenery_specular(root: &Path, code: &str) -> Result<Vec<(Vec3, Vec3)>> {
    let v: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("gameplay/stage_light.json"))?)?;
    let name = format!("SN_{}", code.replace("VF1_", "VF"));
    let rows = v["items"].as_array().into_iter().flatten().find(|b| b["block"] == "STAGE_LIGHT" && b["args"][0] == name).and_then(|b| b["rows"].as_array());
    Ok(rows
        .into_iter()
        .flatten()
        .filter(|r| r["key"] == "LIGHT_INFINITE")
        .filter_map(|r| {
            let values: Vec<_> = r["values"].as_array()?.iter().filter_map(|v| v.as_f64().map(|f| f as f32)).collect();
            (values.len() >= 9).then(|| (Vec3::from_slice(&values[6..9]), -Vec3::from_slice(&values[..3]).normalize_or_zero()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn character_voice_uses_own_bank_seat_and_stream_table() {
        use serde_json::json;
        let root = std::env::temp_dir().join(format!("openkumite-voice-routing-{}", std::process::id()));
        std::fs::create_dir_all(root.join("audio")).unwrap();
        std::fs::write(root.join("audio/music.json"), json!({"tracks":{"VF4STRMS/VOICE/WIN.ADX":{"file":"audio/win.flac"}}}).to_string()).unwrap();
        let ids = json!({
            "characters":[{"voice_bank":0,"voice_1p":{"attack":[0],"win":[3201]},"voice_2p":{"attack":[1],"win":[-1]}}],
            "sound_file":[["other/vo_jdk.sp2",null]], "ids":[[0,3],[0,4]],
            "added":[[32765,0]],"streams":[["voice/win.adx"]]
        });
        let se = json!({"banks":{"VO_JDK":{"sequences":{"0_3":"audio/goh_1p.flac","0_4":"audio/goh_2p.flac"}},"SE_FD":{"sequences":{"0_3":"wrong-bank.flac"}}}});
        let voice = super::character_voice(&root, &ids, &se, 0, 0, 0).unwrap();
        assert_eq!(voice.file, root.join("audio/goh_1p.flac"));
        assert_eq!(voice.voice, Some(48));
        let voice = super::character_voice(&root, &ids, &se, 0, 1, 0).unwrap();
        assert_eq!(voice.file, root.join("audio/goh_2p.flac"));
        assert_eq!(voice.voice, Some(49));
        assert_eq!(super::character_voice(&root, &ids, &se, 0, 0, 0x200).unwrap().file, root.join("audio/win.flac"));
        assert!(super::character_voice(&root, &ids, &se, 0, 1, 0x200).is_none());
        assert!(super::character_voice(&root, &ids, &se, 0, 0, -1).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_vertex_color_uses_original_normal_light_scale() {
        use glam::Vec3;
        // CAS STAGE_LIGHT, facing each of its opposite infinite lights.
        // Original color matrix captured at 0x924220 in PCSX2 state 7.
        let ambient = Vec3::new(0.0, 0.1, 0.1);
        assert!((super::stage_intensity(ambient, Vec3::splat(1.4), 0.2, true) - Vec3::new(0.7, 0.75, 0.75)).length() < 1e-6);
        assert!((super::stage_intensity(ambient, Vec3::new(0.6, 0.9, 1.2), 0.2, true) - Vec3::new(0.3, 0.5, 0.65)).length() < 1e-6);
        assert_eq!(super::stage_intensity(Vec3::ONE, Vec3::splat(4.0), 0.2, true), Vec3::ONE);
        // The material path has a separate RGB range and ambient coefficient.
        assert!((super::stage_intensity(ambient, Vec3::splat(1.4), 0.2, false) - Vec3::new(1.4, 1.42, 1.42)).length() < 1e-6);
    }

    /// TRA1's ROB_LIGHT as ok_vf4_converter writes stage_light.def: the ambient doubled, the first light's colour and
    /// the way to it, the second's; another stage's block not taken.
    #[test]
    fn a_stages_fighter_light() {
        let row = |k: &str, v: &[f64]| serde_json::json!({"key": k, "values": v});
        let v = serde_json::json!({"items": [
            {"block": "STAGE_LIGHT", "args": ["SN_TRA1"], "rows": [row("GLOBAL_AMBIENT", &[0.1, 0.1, 0.1])]},
            {"block": "ROB_LIGHT", "args": ["SN_TRA1"], "rows": [
                row("GLOBAL_AMBIENT", &[0.6, 0.6, 0.6]),
                row("LIGHT_INFINITE", &[0.5, -1.0, -0.5, 0.9, 0.9, 0.9, 0.8, 0.8, 0.8, 1.0]),
                row("LIGHT_INFINITE", &[-0.5, 1.0, 0.5, 0.58, 0.85, 1.0, 0.15, 0.25, 0.25, 1.0])]},
            {"block": "ROB_LIGHT", "args": ["SN_NYC"], "rows": [row("GLOBAL_AMBIENT", &[0.4, 0.5, 0.45])]}]});
        let l = super::rob_light(&v, "TRA1").unwrap();
        assert_eq!((l.ambient, l.key), (glam::Vec3::splat(1.2), glam::Vec3::splat(0.9)));
        assert!((l.toward - glam::Vec3::new(-0.5, 1.0, 0.5).normalize()).length() < 1e-6);
        assert_eq!(l.more.unwrap()[0].0, glam::Vec3::new(0.58, 0.85, 1.0));
        assert!(super::rob_light(&v, "ARE").is_none());
        // (an ambient alone: no light)
        assert_eq!(super::rob_light(&v, "NYC").unwrap().key, glam::Vec3::ZERO);
    }
}
