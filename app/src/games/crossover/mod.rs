//! Mixed matches share the launcher window and leave the main game and records unchanged.
use kumite_game::dead_or_alive::doa2;
use kumite_game::tekken;
mod br3;
mod cage;
mod framing;
mod load;
mod network;
mod psx;
mod selector;
pub(crate) use selector::menu;
mod overlay;
use crate::*;
use anyhow::{bail, ensure};
use glam::Vec3;
use kumite_game::crossover::{
    action_pad,
    registry::{Choice, Lineup},
    Fighter, Title, Virtua,
};
use kumite_game::crossover::{Match, Phase as CrossPhase};
use kumite_game::virtua_fighter::vf4::fight::Buttons;
use std::{collections::HashSet, path::PathBuf};
use web_time::Instant;
use winit::{
    application::ApplicationHandler,
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow},
    keyboard::{KeyCode, PhysicalKey},
    window::WindowId,
};

fn arg(args: &[String], n: &str) -> Option<String> {
    args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned()
}
fn number(args: &[String], n: &str, default: u32) -> Result<u32> {
    arg(args, n).map(|s| s.parse().with_context(|| format!("{n}: expected a nonnegative integer"))).unwrap_or(Ok(default))
}
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The Tekken 4 fighter (id, name) `name` names: his whole name, else its first or last word ("law": Marshall Law).
fn t4_named<'a>(fighters: &'a [(usize, String)], name: &str) -> Option<&'a (usize, String)> {
    let want = norm(name);
    let end = |f: &&(usize, String)| [f.1.split_whitespace().next(), f.1.split_whitespace().last()].into_iter().flatten().any(|w| norm(w) == want);
    fighters.iter().find(|f| norm(&f.1) == want).or_else(|| fighters.iter().find(end))
}

/// Ambient share for guest materials on VF4 stages and DOA2 parts on guest stages.
const AMBIENT_SHARE: f32 = 0.5;

/// The second seat's Dead or Alive 2 costume as drawn (doa2play's Bout parts): its chains, cloths and face.
struct Doa2Body {
    ch: Arc<kumite_assets::Character>,
    bodies: Vec<(bool, SkinnedModel, Vec<u32>)>,
    faces: (doa2::face::Targets, Vec<usize>),
    cloths: (doa2::cloth::Cloths, Vec<usize>),
    chains: doa2::chains::Chains,
    chains_on: bool,
    sounds: Option<doa2play::Sounds>,
}

impl Doa2Body {
    /// Paired poses replace the fighter's world bones. Hair, ribbons and cloth must
    /// be attached to those same bones during throws and their replay.
    fn bones(x: &doa2::action::crossover::Cross, pose: Option<&[glam::Mat4]>) -> [doa2::vmath::Mat; 23] {
        let mut bones = x.f.sides[0].sk.bones;
        if let Some(pose) = pose {
            for (bone, node) in bones.iter_mut().zip(pose) {
                *bone = doa2::vmath::Mat(node.to_cols_array_2d());
            }
        }
        bones
    }

    fn step(&mut self, x: &doa2::action::crossover::Cross, pose: Option<&[glam::Mat4]>, cut: bool) {
        let bones = Self::bones(x, pose);
        let inv = std::array::from_fn::<_, 15, _>(|i| bones[i].rigid_inverse());
        let reset = cut || !self.chains_on;
        if reset {
            self.chains.reset(&bones, &inv, x.ground());
        } else {
            self.chains.step(&bones, &inv, x.ground());
        }
        let body = doa2::cloth::Body { bones: &bones, inv: &inv, held: self.cloths.0.held(&bones) };
        self.cloths.0.frame(reset, &body, x.ground(), &x.f.sides[0]);
        self.chains_on = true;
    }

    /// The way side 0's hips face: across its thighs (`_L` the fighter's left; +x left, +z front at rest).
    fn facing(&self, x: &doa2::action::crossover::Cross) -> Option<Vec3> {
        let at = |name: &str| self.ch.nodes.iter().position(|n| n.name == name).and_then(|i| x.f.sides[0].sk.bones.get(i)).map(|m| Vec3::from_slice(&m.0[3][..3]));
        let left = (at("thigh_L")? - at("thigh_R")?).with_y(0.0);
        left.cross(Vec3::Y).try_normalize()
    }

    /// Its parts posed by side 0's bones (or the match's world pose for a paired action), face and cloths placed.
    fn draw(&self, r: &Renderer, x: &doa2::action::crossover::Cross, pose: Option<&[glam::Mat4]>, light: Option<&kumite_render::StageLight>) -> Vec<&SkinnedModel> {
        let bones = Self::bones(x, pose);
        let inv = std::array::from_fn::<_, 15, _>(|i| bones[i].rigid_inverse());
        let mut nodes: Vec<_> =
            (0..self.ch.nodes.len()).map(|i| bones.get(i).map(|m| glam::Mat4::from_cols_array_2d(&m.0)).or_else(|| pose?.get(i).copied()).unwrap_or(glam::Mat4::IDENTITY)).collect();
        for (j, m) in self.chains.joints(&bones, &inv) {
            if let Some(n) = nodes.get_mut(j) {
                *n = glam::Mat4::from_cols_array_2d(&m.0);
            }
        }
        let skin = self.ch.skin_matrices(&nodes, glam::Mat4::IDENTITY);
        // the arena's key and first other light as the fighter's own lights 0 and 1 (the arena is not a DOA2 stage)
        let own = light.map(|l| [(l.toward, l.key / AMBIENT_SHARE), l.more.map_or((l.toward, Vec3::ZERO), |m| (m[0].1, m[0].0 / AMBIENT_SHARE))]);
        for (_, m, _) in &self.bodies {
            r.update_bones(m, &skin);
            r.set_model_doa2_lights(m, own);
        }
        let hands = x.f.hands[0].map(|h| h.shown());
        let placed = doa2front::cloth_places(&self.cloths.0, &self.ch, &skin);
        doa2front::face(r, &self.ch, &self.bodies, &self.faces, &x.f.faces[0], &hands, x.f.chests[0].out, (&placed, &self.cloths.1));
        // opaque parts first
        let mut parts: Vec<&(bool, SkinnedModel, Vec<u32>)> = self.bodies.iter().collect();
        parts.sort_by_key(|m| m.0);
        parts.into_iter().map(|m| &m.1).collect()
    }
}

enum Body {
    Tekken(Box<SkinnedModel>),
    Virtua(Box<vf4front::SoloBody>),
    Doa(Box<Doa2Body>),
    Beast(Box<br3::Body>),
    Psx(Box<psx::Body>),
}

struct Runtime {
    net: Option<network::Network>,
    scene: Option<Scene>,
    tag_sound: Option<tekken::sound::SoundData>,
    effect_sheets: HashMap<String, Option<Arc<kumite_render::Texture>>>,
    effect_root: PathBuf,
    game: Match,
    feet: kumite_game::crossover::FootPlacement,
    bodies: [Body; 2],
    doa_stage: Option<cage::Arena>,
    vf_stage: Option<vf4front::Arena>,

    renderer: Renderer,
    ui: debug::EguiLayer,
    names: [String; 2],
    stage_name: String,
    ai: [bool; 2],
    sparring: kumite_game::crossover::sparring::Sparring,
    scripts: [Vec<Pad>; 2],
    input_frame: usize,
    replay_start: Option<u64>,
    audio: Option<audio::Audio>,
    paused: bool,
    sound_state: tekken::sound::SoundState,
    announcer: Option<tekken::sound::SoundData>,
    vf_root: PathBuf,
    se: serde_json::Value,
    sound_ids: serde_json::Value,
    overlay: overlay::Overlay,
    vfx: tekken::vfx::Vfx,
    effect_texture: Arc<kumite_render::Texture>,
    eye: Vec3,
    effect_frames: u64,
    grapple_camera_frames: [u64; 2],
    preparation_frames: u64,
    sound_count: u64,
    voice_count: [u64; 2],
}

impl Runtime {
    fn pause(&mut self, paused: bool) {
        if self.net.is_some() {
            return;
        }
        self.paused = paused;
        if let Some(a) = &mut self.audio {
            #[cfg(not(target_arch = "wasm32"))]
            a.pause(paused);
            #[cfg(target_arch = "wasm32")]
            a.duck(paused);
        }
    }

    fn step(&mut self, mut pads: [Pad; 2]) -> Result<bool> {
        if self.paused {
            return Ok(false);
        }
        let frame = self.input_frame;
        let active = self.game.phase == CrossPhase::Fight;

        let mut assisted = [false; 2];
        for (i, f) in self.game.fighters.iter_mut().enumerate() {
            let cpu = self.ai[i] && self.scripts[i].get(frame).is_none();
            match f {
                Fighter::Tekken4(t) => t.fight.cpu_control = cpu && active,
                Fighter::Doa(d, _) => d.f.sides[0].b0 = u8::from(!cpu || !active),
                Fighter::BloodyRoar(b) => b.set_cpu(cpu),
                Fighter::Psx(b) => b.set_cpu(cpu),
                _ => assisted[i] = cpu,
            }
        }
        let automated = self.sparring.pads(&self.game, assisted);
        for i in 0..2 {
            if self.ai[i] {
                pads[i] = automated[i];
            }
            if let Some(p) = self.scripts[i].get(frame).or_else(|| if self.ai[i] { None } else { self.scripts[i].last() }) {
                pads[i] = *p;
            }
        }
        let before = self
            .game
            .vf()
            .map(|v| {
                let m = &v.fight.f[0].mot;
                (m.name.clone(), m.f)
            })
            .unwrap_or_default();
        let phase = self.game.phase;

        let vf = self.game.seat(Title::Vf4);
        let vf_was = vf.map(|i| (i, self.game.views[i].air, self.game.views[i].down));
        let gauge = self.game.beast().map(|(_, b)| (b.energy(), b.change_frame()));
        if let Some(net) = &mut self.net {
            if !net.step(&mut self.game, pads)? {
                return Ok(false);
            }
        } else {
            self.game.step_pads(pads);
        }
        self.input_frame += usize::from(active);
        self.preparation_frames += u64::from(phase == CrossPhase::Ready);
        if phase != CrossPhase::Replay && self.game.phase == CrossPhase::Replay {
            self.replay_start = Some(self.game.frame);
        }
        self.feet.update(&self.game, self.scene.as_ref().map(|s| &s.ground));
        for (i, (body, f)) in self.bodies.iter_mut().zip(&self.game.fighters).enumerate() {
            match (body, f) {
                (Body::Doa(b), Fighter::Doa(d, _)) => {
                    let cut = phase != self.game.phase && matches!(self.game.phase, CrossPhase::Ready | CrossPhase::Replay | CrossPhase::Result);
                    b.step(d, self.feet.pose(&self.game, i), cut);
                }
                (Body::Virtua(b), Fighter::Virtua(v)) => b.step(&v.setup, &v.fight, self.feet.pose(&self.game, i)),
                _ => {}
            }
        }
        let landed = vf_was.is_some_and(|(i, air, down)| (air && !self.game.views[i].air) || (!down && self.game.views[i].down));
        self.overlay.step(&self.game);
        self.effects(landed);
        self.sounds(phase, before, gauge);
        if let (Some(stage), Some(v)) = (&mut self.vf_stage, self.game.vf()) {
            // A guest stage may have no VF4 fighter. Supply the real life
            // difference to its effects in VF4 units, independent of the host.
            use kumite_game::virtua_fighter::vf4::fight::{Phase, MAX_HP};
            let hp = self.game.views.each_ref().map(|v| (v.health.clamp(0, 10000) * MAX_HP + 9999) / 10000);
            let phase = match self.game.phase {
                CrossPhase::Intro | CrossPhase::Ready => Phase::Ready,
                CrossPhase::Fight => Phase::Fight,
                _ => Phase::Ko,
            };
            stage.step(&v.setup, &v.fight, hp, phase);
        } else if let Some(stage) = &mut self.doa_stage {
            stage.step(&self.game, &self.feet);
        } else if let Some(scene) = &mut self.scene {
            scene.frame += 1;
            let positions = self.game.views.each_ref().map(|v| v.position);
            scene.step_actors(true, &positions, &[]);
        }
        Ok(true)
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    fn capture_step(&mut self) -> Result<()> {
        let peer = self.net.as_ref().is_some_and(|n| n.peer);
        let start = Instant::now();
        loop {
            let now = Instant::now();
            let advanced = self.step([Pad::default(); 2])?;
            if peer {
                std::thread::sleep(std::time::Duration::from_secs_f64(1. / 60.).saturating_sub(now.elapsed()));
            }
            if advanced {
                return Ok(());
            }
            ensure!(start.elapsed().as_secs() < 45, "timed out waiting for peer input");
        }
    }

    fn sounds(&mut self, phase: CrossPhase, before: (String, f32), gauge: Option<(i32, Option<u32>)>) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(c) = &mut audio.capture {
            c.step = self.game.frame.saturating_sub(1);
        }
        let g = &self.game;
        if g.phase == CrossPhase::Replay {
            return;
        }
        if let Some((seat, b)) = g.beast()
            && let Body::Beast(body) = &self.bodies[seat]
        {
            if matches!(g.phase, CrossPhase::Intro | CrossPhase::Result)
                && let (Some(b), Some(sounds)) = (b.presenting().then_some(b), body.sounds.as_ref())
            {
                if let Some(line) = b.voice().and_then(|entry| sounds.voices.get(&entry)).filter(|line| !line.is_empty()) {
                    audio.pcm(line);
                    self.voice_count[seat] += 1;
                    self.sound_count += 1;
                }
                if b.change_frame() == Some(0) {
                    audio.pcm(&sounds.release);
                    self.sound_count += 1;
                }
            }
            if phase == CrossPhase::Fight
                && g.phase == CrossPhase::Fight
                && let (Some((previous, change)), Some(b), Some(sounds)) = (gauge, Some(b), body.sounds.as_ref())
            {
                use kumite_game::crossover::br3::{FULL, READY};
                if b.change_frame() == Some(0) && change != Some(0) {
                    audio.pcm(if b.changing() { &sounds.change } else { &sounds.revert });
                    self.sound_count += 1;
                }
                if [READY, FULL].iter().any(|&mark| previous < mark && b.energy() >= mark) {
                    audio.pcm(&sounds.ready);
                    self.sound_count += 1;
                }
            }
        }
        if g.phase != CrossPhase::Over {
            let mut events = Self::hit_events(g);
            for (i, f) in g.fighters.iter().enumerate() {
                match f {
                    Fighter::Tekken4(t) => {
                        for sound in &t.sounds {
                            audio.sound(sound);
                            self.voice_count[i] += u64::from(sound.voice == Some(41));
                            self.sound_count += 1;
                        }
                    }
                    Fighter::Tekken(Title::Ttt, t) => {
                        if let Some(data) = self.tag_sound.as_ref() {
                            if i == 1 {
                                for h in &mut events {
                                    h.attacker ^= 1;
                                    h.victim ^= 1;
                                }
                            }
                            for sound in data.crossover(t, &events, &mut self.sound_state) {
                                audio.sound(&sound);
                                self.sound_count += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !g.fighters.iter().any(Fighter::tekken_buttons)
                && let Some(data) = &self.announcer
            {
                for (h, c) in events.iter().zip(g.displayed_hits()) {
                    if let Some(sound) = data.crossover_impact(h, c.attack.kick.unwrap_or(false), self.sound_state.arena) {
                        audio.sound(&sound);
                        self.sound_count += 1;
                    }
                }
            }
        }
        let mut wanted = vec![];
        if phase != CrossPhase::Result
            && g.phase == CrossPhase::Result
            && g.winner.is_none()
            && let Some(announcer) = &self.announcer
            && let Some(sound) = announcer.announce(tekken::bout::Announcement::Draw, [true; 2])
        {
            audio.sound(&sound);
            self.sound_count += 1;
        }

        if phase == CrossPhase::Ready
            && g.phase == CrossPhase::Fight
            && let Some(announcer) = &self.announcer
            && let Some(sound) = announcer.announce(tekken::bout::Announcement::Fight, [true; 2])
        {
            audio.sound(&sound);
            self.sound_count += 1;
        }
        if phase == CrossPhase::Fight && g.phase == CrossPhase::Ko && g.ring_out.is_some() {
            wanted.push(("SE_SYSTEM", 1, 17));
        }
        if phase == CrossPhase::Fight
            && g.phase == CrossPhase::Ko
            && g.ring_out.is_none()
            && let Some(announcer) = &self.announcer
            && let Some(sound) = announcer.announce(g.announcement(), [true; 2])
        {
            audio.sound(&sound);
            self.sound_count += 1;
        }
        let focus = g.intro_focus().or_else(|| g.result_focus());
        if let Some(i) = g.doa2_seat().filter(|&i| focus.is_none_or(|f| f == i))
            && let (Fighter::Doa(x, _), Body::Doa(body)) = (&g.fighters[i], &self.bodies[i])
            && let Some(s) = &body.sounds
        {
            // the sounds the DOA2 side's move scripts asked for this frame (0x29CA40, at most 4)
            let d = &x.f.sides[0];
            for sound in d.sc.sounds.iter().take(d.sc.sn as usize).flat_map(|&id| s.of(id, [d.chr; 2])) {
                audio.sound(&sound);
                self.voice_count[i] += 1;
                self.sound_count += 1;
            }
        }
        if let Some(seat) = g.seat(Title::Vf4)
            && let Some(v) = g.vf()
        {
            let m = &v.fight.f[0].mot;
            let from = if m.name == before.0 { before.1 } else { -1.0 };
            if let Some(info) = v.setup.info(0, &m.name) {
                for e in info.timeline.iter().filter(|e| e.kind == "sound2" && e.frame as f32 > from && e.frame as f32 <= m.f) {
                    if let Some(voice) = vf4front::character_voice(&self.vf_root, &self.sound_ids, &self.se, v.setup.fighters[0].char_id, seat, e.id) {
                        audio.sound(&voice);
                        self.voice_count[seat] += 1;
                        self.sound_count += 1;
                    }
                }
                for e in info.timeline.iter().filter(|e| e.kind == "sound" && e.id >= 0 && e.frame as f32 > from && e.frame as f32 <= m.f) {
                    let id = e.id as usize;
                    let entry = if id < 3201 { &self.sound_ids["ids"][id] } else { &self.sound_ids["added"][id - 3201] };
                    if let (Some(set), Some(seq)) = (entry[0].as_i64(), entry[1].as_i64())
                        && (0..0x7ffd).contains(&set)
                    {
                        wanted.push(("SE_FD", set, seq));
                    }
                }
            }
        }
        for (bank, set, seq) in wanted {
            if let Some(path) = self.se["banks"][bank]["sequences"][format!("{set}_{seq}")].as_str() {
                audio.sfx(&self.vf_root.join(path), 1.0, 1.0);
                self.sound_count += 1;
            }
        }
    }

    fn hit_events(g: &Match) -> Vec<kumite_sim::HitEvent> {
        g.displayed_hits()
            .iter()
            .map(|h| {
                let delta = h.attack.volumes.iter().map(|s| s.to - s.from).max_by(|a, b| a.length_squared().total_cmp(&b.length_squared())).unwrap_or(Vec3::ZERO);
                let strike = if delta.length_squared() > 0.000001 { delta } else { g.views[h.attacker].forward * 0.1 };
                kumite_sim::HitEvent {
                    attacker: h.attacker,
                    victim: 1 - h.attacker,
                    anim: h.attack.name.clone(),
                    zone: 0,
                    damage: if h.counter { h.attack.native_damage * 120 / 100 } else { h.attack.native_damage },
                    base_damage: h.attack.native_damage,
                    mask: 0,
                    blocked: h.blocked,
                    counter: h.counter,
                    clean: false,
                    strike: strike * 1000.0,
                    limb: h.attack.limb,
                    ki: false,
                    point: h.point * 1000.0,
                    health: g.views[1 - h.attacker].health,
                    throw: false,
                }
            })
            .collect()
    }

    fn effects(&mut self, vf_landed: bool) {
        let g = &self.game;
        if (g.phase == CrossPhase::Ready && g.phase_frame <= 1) || (matches!(g.phase, CrossPhase::Intro | CrossPhase::Replay | CrossPhase::Result) && g.phase_frame == 0) {
            self.vfx.clear();
        }
        // The KO replay displays two ticks per recorded sample. Keep the
        // burst on the in-between frame without spawning or advancing it twice.
        if g.phase == CrossPhase::Replay && g.phase_frame > 1 && g.phase_frame % 2 == 1 {
            return;
        }
        let events = Self::hit_events(g);
        let actors: Vec<_> = g
            .fighters
            .iter()
            .enumerate()
            .filter_map(|(i, f)| match f {
                Fighter::Tekken(_, t) if matches!(g.phase, CrossPhase::Fight | CrossPhase::Ko) => Some((&t.fight.fighters[0], i, 1 - i)),
                _ => None,
            })
            .collect();
        let poses = g.fighters.each_ref().map(|f| if let Fighter::Tekken(_, t) = f { Some(t.pose(0)) } else { None });
        let models = g.fighters.each_ref().map(|f| if let Fighter::Tekken(_, t) = f { t.bodies[0].model_record } else { usize::MAX });
        self.vfx.step_actors(
            &events,
            &models,
            &actors,
            self.eye,
            &|i, n| poses.get(i)?.as_ref().and_then(|(pose, place)| pose.get(n).map(|p| place.transform_point3(p.w_axis.truncate()))),
            &|i, name| if let Fighter::Tekken(_, g) = g.fighters.get(i)? { g.bodies[0].character.nodes.iter().position(|n| n.name == name) } else { None },
            false,
        );
        if vf_landed && let Some(i) = g.seat(Title::Vf4) {
            self.vfx.burst_at(3, g.views[i].position, None, false, 0.0);
        }
        if !self.vfx.sprites().is_empty() || g.beast().and_then(|(_, b)| b.change_frame()).is_some() {
            self.effect_frames += 1;
        }
    }

    fn draw(&mut self, window: Option<&Window>, #[cfg(target_os = "android")] controls: Option<&crate::gamepad::Gamepads>) -> Result<()> {
        if let Some(seat) = self.game.grappling().filter(|_| self.game.action_camera.is_some() && self.game.phase == CrossPhase::Fight) {
            self.grapple_camera_frames[seat] += 1;
        }
        let r = &mut self.renderer;
        let game = &self.game;
        let mut scene = self.scene.as_mut();
        let pair = game.views.each_ref().map(|v| v.position);
        let mid = (pair[0] + pair[1]) * 0.5;
        let distance = pair[0].distance(pair[1]);
        let target = mid + Vec3::Y * 0.9;
        let mut cam = if let Some(shot) = game.fight_camera {
            Camera::new(shot.eye, shot.target, shot.fov)
        } else {
            Camera::new(target + Vec3::Y * 0.65 + game.screen_right.cross(Vec3::Y) * (4.2 + (distance - 1.6).max(0.0) * 0.85).min(12.0), target, 40f32.to_radians())
        };
        if let Some(scene) = scene.as_deref_mut() {
            stage_view(&mut cam, scene, pair, false);
            // The mixed controller can circle into views outside T4's native camera
            // paths. Keep foreground architecture out of both fighters' sightlines;
            // the renderer retains the floor and scenery behind the fighters.
            cam.cutaway = Some((pair, 0.35));
            cam.cutaway_all = true;
            scene_lighting(&mut cam, scene);
        } else if let (Some(stage), Some(v)) = (&self.vf_stage, game.vf()) {
            stage.camera(&mut cam, pair, v.setup.stage.floor_y);
        }
        if let Some(shot) = &game.action_camera {
            let shot = shot.blend_from(cam.eye, cam.target, cam.fov_y);
            cam.eye = shot.eye;
            cam.target = shot.target;
            cam.roll = shot.roll;
            cam.fov_y = shot.fov;
        }
        let intro = game.intro_focus();
        let celebrating = intro.or_else(|| game.result_focus());
        if let Some(view) = &game.result_camera {
            let (eye, forward, fov) = tekken::view_camera(view);
            cam.eye = eye;
            cam.target = eye + forward;
            cam.fov_y = fov;
        } else if let Some(winner) = celebrating {
            if let (Fighter::Doa(x, _), Body::Doa(body)) = (&game.fighters[winner], &self.bodies[winner]) {
                if intro.is_some() {
                    let at = pair[winner] + Vec3::Y * 0.9;
                    let front = body.facing(x).unwrap_or(game.views[winner].forward);
                    cam.eye = at + front * 3.3 + Vec3::Y * 0.2 + front.cross(Vec3::Y) * 0.5;
                    cam.target = at;
                } else {
                    (cam.eye, cam.target, cam.fov_y) = x.camera();
                }
            } else if let Fighter::Tekken4(t4) = &game.fighters[winner] {
                let (eye, target, fov) = t4.crossover_shot_view().map_or_else(|| t4.crossover_camera(), |(e, t, f)| (e, t, Some(f)));
                cam.eye = eye;
                cam.target = target;
                if let Some(f) = fov {
                    cam.fov_y = f;
                }
            } else if matches!(game.fighters[winner], Fighter::Tekken(..)) && intro.is_some() && game.doa2_cage.is_some() {
                // The Tag team shot looks back at the fighter. In the cage
                // orbit on the facing side and leave room for the landing.
                let u = (game.phase_frame as f32 / 90.).clamp(0., 1.);
                let t = u * u * (3. - 2. * u);
                let (x, z) = (1.18 - t).sin_cos();
                let base = game.solo_origin();
                cam.target = base + Vec3::Y * (0.96 + 0.56 * (1. - u * 3.).max(0.));
                cam.eye = cam.target + Vec3::new(x, 0., z) * (5.5 - 2.15 * t) + Vec3::Y * 0.18;
            } else if let Fighter::Tekken(_, t) = &game.fighters[winner] {
                let (eye, forward, fov) = tekken::view_camera(&t.camera.view);
                cam.eye = eye;
                cam.target = eye + forward;
                cam.fov_y = fov;
            } else if let (Fighter::BloodyRoar(f), Body::Beast(body)) = (&game.fighters[winner], &self.bodies[winner]) {
                body.shots.frame(&mut cam, f, pair[winner], game.views[winner].forward, r.aspect());
            } else if let Fighter::Virtua(v) = &game.fighters[winner] {
                let f = &v.fight.f[0];
                if let Some((eye, target, roll, fov)) = v.setup.info(0, &f.mot.name).and_then(|m| {
                    let cameras = &v.setup.cameras;
                    let args = (v.setup.fighters[0].char_id, m.id, (f.mot.f - 1.0).max(0.0), v.setup.model_transform(0, f), f.mot.mirror);
                    if intro.is_some() {
                        cameras.intro(args.0, args.1, args.2, args.3, args.4)
                    } else {
                        cameras.winner(args.0, args.1, args.2, args.3, args.4)
                    }
                }) {
                    cam.eye = eye;
                    cam.target = target;
                    cam.roll = roll;
                    cam.fov_y = fov.to_radians();
                }
            }
        }
        if let Some(winner) = celebrating {
            // The source director assumes its own floor. Raised foreign arenas
            // must not put a Tekken winner shot below the platform.
            let floor = game.doa2_ground.as_ref().map_or(game.spawn[winner].y, |g| g.height(pair[winner].x, pair[winner].z));
            if cam.eye.y < floor + 0.25 {
                cam.eye.y = floor + 0.6;
                cam.target = pair[winner] + Vec3::Y;
            }
        }
        let pitch = self.vfx.shake_pitch() as f32 * std::f32::consts::TAU / 4096.0;
        cam.target = cam.eye + glam::Quat::from_axis_angle(game.screen_right, pitch) * (cam.target - cam.eye);
        cam.hit_light = self.vfx.hit_light().map(|(c, k, p)| (c.map(|v| v * k), p));
        if celebrating.is_none() && game.result_camera.is_none() {
            let points = std::array::from_fn(|i| {
                let mut joints = self.feet.joints(game, i);
                // Allow for hair, horns and ears above the head joint.
                joints[1].y += 0.12;
                let top = match &self.bodies[i] {
                    Body::Beast(b) if b.height > 0. && game.pose_override[i].is_none() => Some(pair[i] + Vec3::Y * b.height),
                    _ => None,
                };
                (joints, top)
            });
            if game.action_camera.is_some() {
                let floor = game.ground_height(mid, 0);
                framing::frame_action(&mut cam, r.aspect(), points.map(|p| p.0), floor);
            } else {
                framing::frame_bodies(&mut cam, r.aspect(), pair, points);
            }
        }
        let mut models = vec![];
        for (i, (body, f)) in self.bodies.iter().zip(&game.fighters).enumerate() {
            if celebrating.is_some_and(|seat| seat != i) && !game.result_paired() {
                continue;
            }
            let paired = self.feet.pose(game, i);
            match (body, f) {
                (Body::Doa(b), Fighter::Doa(d, _)) => models.extend(b.draw(r, d, paired, cam.light.as_ref())),
                (Body::Psx(b), Fighter::Psx(f)) => models.extend(b.draw(r, f, paired)),
                (Body::Beast(b), Fighter::BloodyRoar(f)) => models.extend(b.draw(r, f, paired)),
                (Body::Virtua(b), Fighter::Virtua(v)) => models.extend(b.draw(r, &v.setup, &v.fight, paired)?),
                (Body::Tekken(model), f) => {
                    let (mut pose, mut place, character) = match f {
                        Fighter::Tekken(_, t) => {
                            let (p, m) = t.pose(0);
                            (p, m, &t.bodies[0].character)
                        }
                        Fighter::Tekken4(t) => {
                            let (p, m) = t.crossover_pose(0);
                            (p, m, &*t.characters[0])
                        }
                        _ => bail!("missing Tekken controller"),
                    };
                    if let Some(world) = paired {
                        pose = world.to_vec();
                        place = glam::Mat4::IDENTITY;
                    }
                    let skin = character.skin_matrices(&pose, place);
                    r.update_bones(model, &skin);
                    if self.doa_stage.is_some() && game.beast().is_some() && intro.is_none() && game.pose_override[1 - i].is_none() {
                        if celebrating == Some(i) {
                            let points =
                                character.vertices.iter().map(|v| v.joints.iter().zip(v.weights).filter(|(_, w)| *w > 0.).map(|(&j, w)| skin[usize::from(j)].transform_point3(v.pos.into()) * w).sum());
                            framing::frame_fighter(&mut cam, points, true);
                        } else {
                            framing::frame_fighter(&mut cam, pose.iter().map(|m| place.transform_point3(m.w_axis.truncate())), false);
                        }
                    }
                    models.push(&**model);
                }
                _ => bail!("body does not match active controller"),
            }
        }
        if let Some(arena) = &self.doa_stage {
            arena.camera(&mut cam, pair, celebrating.map_or(mid, |i| pair[i]) + Vec3::Y);
        }
        self.eye = cam.eye;
        if let Some(scene) = scene.as_deref_mut() {
            scene.eye = cam.eye;
            scene.view_proj = cam.projection(r.aspect()) * cam.view();
            scene.fighters = pair.map(|p| p + Vec3::Y).to_vec();
            scene.update_ghosts(&pair);
            scene.place_people(r, Vec3::ZERO, None, None);
            scene.animate(r);
        }
        if let Some(scene) = &scene {
            models.extend(scene.people.iter().filter(|p| p.walker.now().is_some() && !p.hidden.get()).filter_map(|p| p.body().map(|b| &b.2)));
        }
        let size = r.size();
        let mut ui = self.ui.run(window, size, |ctx| {
            self.overlay.draw(ctx, game, &self.names, self.paused);
            #[cfg(target_os = "android")]
            if let Some(pads) = controls {
                crate::games::mobile::draw(pads, ctx, size);
            }
            if let Some(net) = &self.net {
                net.draw(ctx);
            }
        });
        let (mut alpha, mut add, mut soft, mut sheets) = (vec![], vec![], vec![], vec![]);
        let sprites = self.vfx.sprites();
        let atlas = sprites.iter().filter(|s| s.sheet == 0).copied().collect::<Vec<_>>();
        effect_quads(&atlas, self.vfx.atlas(), &cam, &mut alpha, &mut add, &mut soft);
        if let Some(data) = &self.vfx.data {
            let (effect_sheets, effect_root) = (&mut self.effect_sheets, &self.effect_root);
            for (i, (file, cols, rows)) in data.sheets.iter().enumerate() {
                let group = sprites.iter().filter(|s| s.sheet == i + 1).copied().collect::<Vec<_>>();
                if group.is_empty() {
                    continue;
                }
                let texture = effect_sheets.entry(file.clone()).or_insert_with(|| effect_atlas(r, &effect_root.join("pictures/effects").join(file), true));
                if let Some(texture) = texture {
                    let (mut a, mut b, mut half) = (vec![], vec![], vec![]);
                    effect_quads(&group, (*cols, *rows), &cam, &mut half, &mut b, &mut a);
                    a.extend(half);
                    sheets.push((texture.clone(), a, b, vec![]));
                }
            }
        }
        if let Some((i, f)) = game.beast()
            && let Body::Beast(body) = &self.bodies[i]
            && game.pose_override[i].is_none()
            && (matches!(game.phase, CrossPhase::Fight | CrossPhase::Ko | CrossPhase::Replay) || game.result_focus() == Some(i))
        {
            body.change.draw(f, game.views[i].position, &mut cam, &mut sheets);
        }
        let particles =
            kumite_render::Particles { texture: &self.effect_texture, alpha: &alpha, additive: &add, flat_alpha: &[], flat_add: &[], soft_alpha: &soft, soft_add: &[], sheets: &sheets, under: &[] };
        let (sky, statics) = if let Some(stage) = &mut self.doa_stage {
            (vec![], stage.meshes(r, &cam, self.names.each_ref().map(String::as_str), game.replay_age()))
        } else if let Some(stage) = &mut self.vf_stage {
            {
                let v = game.vf().context("VF4 arena missing")?;
                (vec![], stage.meshes(r, &v.setup, &v.fight))
            }
        } else {
            let scene = scene.as_ref().context("crossover stage missing")?;
            (scene.sky.iter().collect::<Vec<_>>(), scene.statics.iter().collect::<Vec<_>>())
        };
        r.render_simple(&cam, &sky, &statics, &models, Some(&particles), &[], Some(&mut ui))?;
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn report(&self, args: &[String]) -> Result<()> {
        let g = &self.game;
        let mut decisions = self.sparring.decisions();
        if let Some((i, b)) = g.beast() {
            decisions[i] = b.decisions();
        }
        let mut report = serde_json::json!({
            "rules":"crossover-v1",
            "games":g.fighters.each_ref().map(|f|f.title().part().kind()),
            "psx_scene_scale":g.fighters.each_ref().map(|f|matches!(f, Fighter::Psx(_)).then_some(kumite_game::crossover::psx::SCENE_SCALE)),
            "t4_body_scale":g.fighters.iter().find_map(|f|if let Fighter::Tekken4(t)=f{Some(t.crossover_scale())}else{None}),
            "cpu_decisions":decisions,"fighters":self.names,"stage":self.stage_name,
            "frame":g.frame,"phase":format!("{:?}",g.phase),"health":g.views.each_ref().map(|v|v.health),
            "wins":g.wins,"hits":g.hit_count,"attacks_observed":g.attacks_seen,
            "air_frames":g.air_frames,"down_frames":g.down_frames,"blocks":g.blocked_count,
            "walls":g.wall_contacts,"sounds":self.sound_count,"voice_events":self.voice_count,
            "ring_outs":g.ring_outs,"throws":g.throws,"effect_frames":self.effect_frames,
            "grapple_camera_frames":self.grapple_camera_frames,"preparation_frames":self.preparation_frames,
            "hud":self.overlay.name(),"camera_eye":self.eye.to_array(),
            "positions":g.views.each_ref().map(|v|v.position.to_array()),
            "motions":g.fighters.each_ref().map(Fighter::motion)
        });
        if let Some(net) = &self.net {
            report["network"] = net.report(g);
        }
        if let Some(i) = g.doa2_seat() {
            report["doa2"] = serde_json::json!({"seat":i+1,"native_cpu":self.ai[i]});
        }
        if let Some(stage) = &self.doa_stage {
            report["doa2_stage"] = stage.report();
        }
        if let Some(frame) = self.replay_start {
            report["replay_start"] = serde_json::json!(frame);
        }
        if let Some((i, b)) = g.beast() {
            report["br3"] = serde_json::json!({
                "seat":i+1,"native_cpu": self.ai[i], "tick_rate": b.tick_rate(), "action":b.action(), "motion_frame": b.motion_frame(), "energy": b.energy(), "ready": b.can_transform(),
                "beast": b.beast(), "hyper": b.hyper(), "spent": b.spent()
            });
        }
        log::info!("crossover result: {report}");
        if let Some(p) = arg(args, "--report") {
            std::fs::write(p, serde_json::to_vec_pretty(&report)?)?;
        }
        Ok(())
    }
}

fn action_script(s: &str, game: Title) -> Result<Vec<Pad>> {
    let mut out = vec![];
    for token in s.split(',').filter(|s| !s.is_empty()) {
        let (keys, n) = token.split_once('*').unwrap_or((token, "1"));
        let n = n.parse::<usize>()?;
        ensure!(n <= 36000 && out.len() + n <= 216000, "fighter script too long");
        let mut p = Buttons::default();
        let mut beast = 0;
        for key in keys.split('+') {
            match key {
                "n" => {}
                "l" => p.left = true,
                "r" => p.right = true,
                "u" => p.up = true,
                "d" => p.down = true,
                "g" => p.g = true,
                "p" => p.p = true,
                "k" => p.k = true,
                "b" if matches!(game, Title::Br1 | Title::Br2) => beast = 8,
                "b" if game == Title::Br3 => beast = 6,
                _ => bail!("unknown fighter script input {key}"),
            }
        }
        let mut pad = action_pad(p);
        pad.buttons |= beast;
        out.extend(std::iter::repeat_n(pad, n));
    }
    Ok(out)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn run(root: PathBuf, args: Vec<String>) -> Result<()> {
    let size = arg(&args, "--size").or_else(|| arg(&args, "--resolution")).unwrap_or_else(|| "960x720".into());
    let (w, h) = size.split_once('x').context("--size WIDTHxHEIGHT")?;
    let (w, h) = (w.parse::<u32>()?, h.parse::<u32>()?);
    ensure!((160..=7680).contains(&w) && (120..=4320).contains(&h), "invalid render size");
    if let Some(path) = arg(&args, "--video") {
        let mut run = Runtime::load(&root, &args, Renderer::headless(w, h)?, None)?;
        let mut writer = video::Writer::new(Path::new(&path), w, h)?;
        // `--frames` at most: the recording ends with the match (no still tail after its result)
        let (most, mut frames) = (number(&args, "--frames", 1800)?, 0);
        while frames < most && run.game.phase != CrossPhase::Over {
            run.capture_step()?;
            run.draw(None)?;
            writer.frame(run.renderer.capture()?.rgba)?;
            frames += 1;
        }
        let samples = run.audio.as_ref().and_then(|a| a.capture.as_ref().map(|c| video::mix(&c.events, u64::from(frames), a.music_volume))).unwrap_or_default();
        writer.finish(&samples)?;
        if let Some(shot) = arg(&args, "--shot") {
            write_png(Path::new(&shot), &run.renderer.capture()?)?;
        }
        run.report(&args)?;
        return Ok(());
    }
    if let Some(shot) = arg(&args, "--shot") {
        let mut run = Runtime::load(&root, &args, Renderer::headless(w, h)?, None)?;
        for _ in 0..number(&args, "--frames", 300)? {
            run.capture_step()?;
        }
        run.draw(None)?;
        write_png(Path::new(&shot), &run.renderer.capture()?)?;
        run.report(&args)?;
        return Ok(());
    }
    let mut play = Play {
        embedded: false,
        back: false,
        root,
        args,
        size: (w, h),
        run: None,
        window: None,
        keys: HashSet::new(),
        controls: crate::save::Records::load(&[], &[]).controls,
        pads: crate::gamepad::Gamepads::new(),
        #[cfg(target_os = "android")]
        suspended: false,
        #[cfg(target_arch = "wasm32")]
        page: [0.; 2],
        last: Instant::now(),
        lag: 0.0,
        error: None,
    };
    winit::event_loop::EventLoop::new()?.run_app(&mut play)?;
    if let Some(e) = play.error {
        return Err(e);
    }
    Ok(())
}

pub(crate) struct Play {
    embedded: bool,
    back: bool,
    #[cfg(not(target_arch = "wasm32"))]
    root: PathBuf,
    #[cfg(not(target_arch = "wasm32"))]
    args: Vec<String>,
    #[cfg(not(target_arch = "wasm32"))]
    size: (u32, u32),
    run: Option<Runtime>,
    window: Option<Arc<Window>>,
    keys: HashSet<KeyCode>,
    controls: crate::controls::Controls,
    pads: crate::gamepad::Gamepads,
    #[cfg(target_os = "android")]
    pub(crate) suspended: bool,
    #[cfg(target_arch = "wasm32")]
    page: [f64; 2],
    last: Instant,
    lag: f64,
    error: Option<anyhow::Error>,
}
impl Play {
    pub(crate) fn launch(root: PathBuf, args: Vec<String>, window: Arc<Window>, renderer: Renderer) -> Result<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        let size = renderer.size().into();
        let run = Runtime::load(&root, &args, renderer, Some(&window))?;
        window.set_title(&format!("OpenKumite · {} vs {} · {}", run.names[0], run.names[1], run.stage_name));
        Ok(Self {
            embedded: true,
            back: false,
            #[cfg(not(target_arch = "wasm32"))]
            root,
            #[cfg(not(target_arch = "wasm32"))]
            args,
            #[cfg(not(target_arch = "wasm32"))]
            size,
            run: Some(run),
            window: Some(window),
            keys: HashSet::new(),
            controls: crate::save::Records::load(&[], &[]).controls,
            pads: crate::gamepad::Gamepads::new(),
            #[cfg(target_os = "android")]
            suspended: false,
            #[cfg(target_arch = "wasm32")]
            page: [0.; 2],
            last: Instant::now(),
            lag: 0.,
            error: None,
        })
    }
    pub(crate) fn leaving(&self) -> bool {
        self.back
    }
    pub(crate) fn leave(&mut self) -> (Option<Arc<Window>>, Option<Renderer>, Option<String>) {
        if let Some(w) = &self.window {
            w.set_title("OpenKumite · Game data");
        }
        (self.window.take(), self.run.take().map(|r| r.renderer), self.error.take().map(|e| format!("{e:#}")))
    }

    fn fail(&mut self, el: &ActiveEventLoop, e: anyhow::Error) {
        log::error!("crossover: {e:#}");
        self.error = Some(e);
        if self.embedded {
            self.back = true;
        } else {
            el.exit();
        }
    }
}
impl ApplicationHandler for Play {
    // The browser Game data screen already owns the canvas and renderer.
    #[cfg(target_arch = "wasm32")]
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    #[cfg(not(target_arch = "wasm32"))]
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            #[cfg(target_os = "android")]
            if std::mem::take(&mut self.suspended)
                && let Some(r) = self.run.as_mut()
            {
                let size = w.inner_size();
                if let Err(e) = r.renderer.set_surface(Some(w.clone().into()), size.width.max(1), size.height.max(1)) {
                    self.fail(el, e);
                    return;
                }
                self.last = Instant::now();
                r.pause(false);
            }
            #[cfg(not(target_os = "android"))]
            let _ = w;
            return;
        }
        let start = (|| -> Result<_> {
            let w = Arc::new(el.create_window(Window::default_attributes().with_title("OpenKumite · Crossover").with_inner_size(winit::dpi::PhysicalSize::new(self.size.0, self.size.1)))?);
            let r = Renderer::new(w.clone(), self.size.0, self.size.1)?;
            let run = Runtime::load(&self.root, &self.args, r, Some(&w))?;
            w.set_title(&format!("OpenKumite · {} vs {} · {}", run.names[0], run.names[1], run.stage_name));
            Ok((w, run))
        })();
        match start {
            Ok((w, r)) => {
                self.window = Some(w);
                self.run = Some(r);
                self.last = Instant::now();
            }
            Err(e) => self.fail(el, e),
        }
    }
    #[cfg(target_os = "android")]
    fn suspended(&mut self, _: &ActiveEventLoop) {
        self.suspended = true;
        self.keys.clear();
        self.pads.release_all();
        if let Some(r) = self.run.as_mut() {
            r.pause(true);
            let _ = r.renderer.set_surface(None, 0, 0);
        }
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        #[cfg(target_os = "android")]
        {
            if self.suspended || crate::games::mobile::input(&mut self.pads, self.window.as_deref(), &event) {
                return;
            }
            if let WindowEvent::KeyboardInput { event, .. } = &event
                && event.physical_key == crate::android::BACK
                && event.state == ElementState::Pressed
                && !event.repeat
            {
                self.back = true;
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Focused(false) => {
                self.keys.clear();
                #[cfg(target_os = "android")]
                self.pads.release_all();
                if let Some(r) = &mut self.run {
                    r.pause(true);
                }
            }
            WindowEvent::Resized(s) => {
                if let Some(r) = &mut self.run {
                    r.renderer.resize(s.width.max(1), s.height.max(1));
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    if event.state == ElementState::Pressed {
                        self.keys.insert(k);
                        if !event.repeat {
                            match k {
                                KeyCode::Escape if self.embedded => self.back = true,
                                KeyCode::Escape => el.exit(),
                                KeyCode::Space => {
                                    if let Some(r) = &mut self.run {
                                        r.pause(!r.paused);
                                    }
                                }
                                KeyCode::Enter => {
                                    if let Some(r) = &mut self.run
                                        && r.net.is_none()
                                    {
                                        r.pause(false);
                                        r.game.rematch();
                                        if let Some(stage) = &mut r.doa_stage {
                                            stage.restart();
                                        }
                                        r.game.start_intros();
                                        r.input_frame = 0;
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else {
                        self.keys.remove(&k);
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let elapsed = self.last.elapsed().as_secs_f64().min(0.25);
                self.last = Instant::now();
                self.lag += elapsed;
                let on = |k| self.keys.contains(&k);
                let Some(run) = &mut self.run else {
                    return;
                };
                let keys: [Pad; 2] = std::array::from_fn(|i| {
                    use KeyCode::*;
                    let [up, down, left, right, b1, b2, b3, b4] =
                        if i == 0 { [KeyW, KeyS, KeyA, KeyD, KeyU, KeyI, KeyO, KeyP] } else { [ArrowUp, ArrowDown, ArrowLeft, ArrowRight, KeyJ, KeyK, KeyL, KeyH] };
                    let fourth = if run.game.fighters[i].title() == Title::Br3 { 6 } else { 8 };
                    Pad {
                        up: on(up),
                        down: on(down),
                        left: on(left),
                        right: on(right),
                        buttons: u8::from(on(b1)) | u8::from(on(b2)) << 1 | u8::from(on(b3)) << 2 | if on(b4) { fourth } else { 0 },
                        ..Default::default()
                    }
                });
                while self.lag >= 1.0 / 60.0 {
                    let controllers = self.pads.frame_pads(&self.controls);
                    let first = run.net.as_ref().filter(|net| net.peer).map_or(usize::from(run.ai[0] && !run.ai[1]), network::Network::local);
                    let pads = std::array::from_fn(|i| {
                        let mut pad = controllers[i ^ first].unwrap_or_default();
                        if run.game.fighters[i].title() == Title::Br3 && pad.buttons & 8 != 0 {
                            pad.buttons = pad.buttons & !8 | 6;
                        }
                        crate::controls::merge(keys[i], pad)
                    });
                    if let Err(e) = run.step(pads) {
                        self.fail(el, e);
                        return;
                    }
                    self.lag -= 1.0 / 60.0;
                }
                if let Err(e) = run.draw(
                    self.window.as_deref(),
                    #[cfg(target_os = "android")]
                    Some(&self.pads),
                ) {
                    self.fail(el, e);
                    #[cfg(not(target_arch = "wasm32"))]
                    return;
                }
                #[cfg(not(target_arch = "wasm32"))]
                let quit = number(&self.args, "--quit-after", 0).unwrap_or(0);
                #[cfg(not(target_arch = "wasm32"))]
                if quit > 0 && run.game.frame >= u64::from(quit) {
                    if let Err(e) = run.report(&self.args) {
                        self.fail(el, e);
                    }
                    el.exit();
                }
            }
            _ => {}
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        if self.suspended {
            el.set_control_flow(ControlFlow::Wait);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            crate::games::mobile::page(self.window.as_deref(), &mut self.page);
            if crate::gamedata::web::open_asked() {
                self.back = true;
            }
            if let Some(a) = self.run.as_mut().and_then(|r| r.audio.as_mut()) {
                a.resume();
            }
        }
        for (_, _, key) in self.pads.poll(&self.controls) {
            if key == Some(crate::menu::Key::Back) {
                if self.embedded {
                    self.back = true;
                } else {
                    el.exit();
                }
            }
            if key == Some(crate::menu::Key::Start)
                && let Some(r) = self.run.as_mut()
                && r.net.is_none()
            {
                if r.game.phase == CrossPhase::Over {
                    r.game.rematch();
                    if let Some(stage) = &mut r.doa_stage {
                        stage.restart();
                    }
                    r.game.start_intros();
                    r.input_frame = 0;
                    r.pause(false);
                } else {
                    r.pause(!r.paused);
                }
            }
        }
        el.set_control_flow(ControlFlow::Poll);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    /// #594: a Tekken 4 fighter by his whole name, first or last word; the whole name first; none for another game's.
    #[test]
    fn action_scripts_keep_native_beast_bindings() {
        use super::{action_script, Title};
        for title in [Title::Br1, Title::Br2] {
            let pads = action_script("r+b*2,p+k", title).unwrap();
            assert!(pads[0].right);
            assert_eq!(pads.iter().map(|p| p.buttons).collect::<Vec<_>>(), [8, 8, 6]);
        }
        assert_eq!(action_script("b", Title::Br3).unwrap()[0].buttons, 6);
        assert!(action_script("b", Title::Vf4).is_err());
    }

    #[test]
    fn t4_fighters_by_name() {
        let fighters: Vec<(usize, String)> =
            ["Paul Phoenix", "Marshall Law", "Heihachi Mishima", "Kazuya Mishima", "Craig Marduk", "Combot"].iter().enumerate().map(|(i, n)| (i, n.to_string())).collect();
        let id = |name| super::t4_named(&fighters, name).map(|f| f.0);
        assert_eq!([id("law"), id("Marshall"), id("marshall law"), id("marduk"), id("craig"), id("combot"), id("mishima")], [Some(1), Some(1), Some(1), Some(4), Some(4), Some(5), Some(2)]);
        assert_eq!([id("akira"), id(""), id("ph")], [None, None, None]);
    }
}
