//! Dead or Alive 2 Hardcore's fight (alpha), on DOA2's rules: a VS match from its choices (round::start), then
//! kumite_game::dead_or_alive::doa2::frame every 60th of a second (rounds, K.O., replay, win as the game runs them), drawn from the
//! fight's own bones and camera, 16:9 (the game's vertical field of view kept: Hor+). In a window: the fighter and
//! stage select, the fight with the game's own HUD (crate::doa2hud). Headless (`--frames N` with `--shot F.png`,
//! `--hash-log N` and / or `--video F.mp4`): matches one after another, both sides the CPU.
//! Sound (audio/sound.json): the sounds the move scripts ask for (the queue 0x531870, equal to the game's per frame),
//! the announcer by the messages [64E4F1] / [64E4F3] the round sets, the VS music by the game's rotation.
//! The CPU (kumite_game::dead_or_alive::doa2::cpu, the game's own AI) at the options' NORMAL plays P2 (PLAY) or both sides (WATCH).
//! shortcut: no menus of the game's own, the sounds' pans
//! (0x2B0B18) and stage sounds (stage banks, danger zones) not played; upgrade: the game's AI code, menu.json.

use anyhow::{Context, Result};
use glam::{Mat4, Vec3};
use kumite_assets::{Character, Stage};
use kumite_game::dead_or_alive::doa2;
use kumite_game::dead_or_alive::doa2::chooser::{Common, Fighter};
use kumite_game::dead_or_alive::doa2::commands::Fight;
use kumite_game::dead_or_alive::doa2::ground::Ground;
use kumite_game::tekken::sound::{Sound, Track};
use kumite_render::{Camera, Renderer, SkinnedModel};
use serde_json::Value;
use std::path::Path;

/// The fighters: their fight data's name, costume prefix, character id (the game's, 0x5A5AE0 + 1 a side) and name.
pub(crate) const ROSTER: [(&str, &str, u8, &str); 14] = [
    ("kasumi", "kas", 5, "KASUMI"),
    ("ayane", "aya", 13, "AYANE"),
    ("zack", "zac", 0, "ZACK"),
    ("tina", "tin", 1, "TINA"),
    ("janlee", "jan", 2, "JANN LEE"),
    ("karate", "kte", 3, "EIN"),
    ("ryu", "ryu", 4, "RYU HAYABUSA"),
    ("genfu", "gen", 6, "GEN FU"),
    ("hika", "hik", 7, "HELENA"),
    ("bayman", "bay", 8, "LEON"),
    ("bass", "bas", 9, "BASS"),
    ("leifang", "lei", 12, "LEI FANG"),
    ("tengu", "tng", 17, "TENGU"),
    ("sambo", "sam", 24, "BAYMAN"),
];

/// What the pack offers: each fighter's costumes (the game's numbers) and their folders (`zac01`), the stages (`stageNN`).
pub struct Choices {
    costumes: Vec<Vec<u8>>,
    folders: Vec<Vec<String>>,
    stages: Vec<String>,
}

impl Choices {
    pub fn of(root: &Path) -> Result<Choices> {
        let m = doa2::manifest(root)?;
        let list = |k: &str| -> Vec<String> { m[k].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
        let (fighters, stages) = (list("fighters"), list("stages"));
        // (a costume's folder by 0x2EF710's table, common.json "costumes": the game's rows whose folder is the fighter's own
        // and not an earlier row's (the others fall back on kas00, aya00, bay01); folder NN = costume NN in packs before it)
        let common: Value = serde_json::from_slice(&kumite_fs::read(&root.join("gameplay/common.json"))?).context("gameplay/common.json: not JSON")?;
        let folders: Vec<Vec<String>> = ROSTER
            .iter()
            .map(|r| match common["costumes"][usize::from(r.2)].as_array() {
                Some(rows) => rows.iter().map(|f| f.as_str().unwrap_or_default().to_string()).collect(),
                None => (0..100).map(|n| format!("{}{n:02}", r.1)).collect(),
            })
            .collect();
        let costumes = ROSTER
            .iter()
            .zip(&folders)
            .map(|(r, f)| (0..f.len()).filter(|&c| f[c].starts_with(r.1) && fighters.contains(&f[c]) && !f[..c].contains(&f[c])).filter_map(|c| u8::try_from(c).ok()).collect())
            .collect();
        // (only the stages whose ground reads: stage25's does not yet)
        let index: Value = serde_json::from_slice(&kumite_fs::read(&root.join("stage_data/index.json"))?).context("stage_data/index.json: not JSON")?;
        let reads = |st: &String| -> Option<()> {
            let data = kumite_fs::read(&root.join("stage_data").join(index[st.as_str()]["file"].as_str()?)).ok()?;
            Ground::new(&index[st.as_str()]["ground"][0], &data).map(|_| ())
        };
        // (the arenas of VERSUS's stage list, stage_data's "vs"; all in packs before it: stage 14, a 3 m set, is not one)
        let old = index.as_object().is_some_and(|i| i.values().all(|e| e.get("vs").is_none()));
        let stages: Vec<String> = stages.into_iter().filter(|st| (old || index[st.as_str()]["vs"] == true) && reads(st).is_some()).collect();
        anyhow::ensure!(!stages.is_empty(), "the Dead or Alive 2 pack has no stages");
        Ok(Choices { costumes, folders, stages })
    }
}

/// A match's choices: roster indexes, costume numbers, a stage of [`Choices::stages`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Pick {
    pub fighter: [usize; 2],
    pub costume: [u8; 2],
    pub stage: usize,
}

/// A side's PS2 pad bits (0x5A5AE4 +4: active high) from the app's pad: the directions, and the four buttons by their
/// places on the pad (KEY CONFIGURATION's square / triangle / cross / circle = DOA2's FREE / P / F+P / K).
fn ps2(p: kumite_sim::input::Pad) -> u16 {
    let bit = |on: bool, b: u16| if on { b } else { 0 };
    bit(p.left, 0x8000) | bit(p.down, 0x4000) | bit(p.right, 0x2000) | bit(p.up, 0x1000) | [(1, 0x80), (2, 0x10), (4, 0x40), (8, 0x20)].iter().fold(0, |v, &(b, x)| v | bit(p.buttons & b != 0, x))
}

/// PS2 shoulder bits. Preserve the user's mapped attacks, directions and menu keys.
/// L1/L2 are L and R1/R2 are F+P+K in the PS2 driver's configuration.
fn shoulder(layout: &crate::controls::PadLayout, button: crate::controls::PadButton) -> u16 {
    use crate::controls::{Command, PadButton};
    if !matches!(layout.command(button), Command::None | Command::Buttons(kumite_sim::input::TAG)) {
        return 0;
    }
    match button {
        PadButton::L1 => 4,
        PadButton::L2 => 1,
        PadButton::R1 => 8,
        PadButton::R2 => 2,
        _ => 0,
    }
}

/// The PS2's levels over OpenKumite's volumes (music 0.55, effects 0.9), measured in PCSX2 (doa2core RE.md M3): a
/// bank sample plays at about 0.74 of its split x sample volume, the music at 0.92 of full scale.
const SE_LEVEL: f64 = 0.74 / 0.9;
const MUSIC_LEVEL: f32 = 0.92 / 0.55;
/// Cross-fight mixes this track with voices and impacts from other games.
/// Match the Night Rig recording, 7.7 dB below the standalone DOA2 mix.
const CROSSOVER_MUSIC_LEVEL: f32 = 0.38 / 0.55;

/// What a VS fight plays: the converter's audio/sound.json (FORMATS.md "Sound"); without it the fight is silent.
pub struct Sounds {
    dir: std::path::PathBuf,
    j: Value,
}

impl Sounds {
    pub fn load(root: &Path) -> Option<Sounds> {
        let dir = root.join("audio");
        match kumite_fs::read(&dir.join("sound.json")).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice(&b)?)) {
            Ok(j) => Some(Sounds { dir, j }),
            Err(e) => {
                log::warn!("DOA2 sound: {e:#}");
                None
            }
        }
    }

    fn sound(&self, file: &Value, volume: f64, speed: f64) -> Option<Sound> {
        Some(Sound { file: self.dir.join(file.as_str()?), volume: volume as f32, speed: speed as f32, voice: None, loop_at: None })
    }

    /// A streamed sound by its ROM_00.BIN file index (0x2B23A8 / 0x2B2410).
    fn file(&self, index: u32) -> Option<Sound> {
        self.sound(&self.j["files"][index.to_string()], 1.0, 1.0)
    }

    /// Sound `id` (0x2B0928 / 0x2B0A88) in a fight of characters `chr`: 0x8000 + k the English stream k; below 0x37
    /// fight_se1's note id + 12, below 0x1000 fight_se2's; else the bank whose sound id is id & 0xFF00 (a fighter's
    /// voices; the stage's are not exported), note (id + 12) & 0x7F.
    pub fn of(&self, id: u32, chr: [u8; 2]) -> Vec<Sound> {
        if id >= 0x8000 {
            let index = self.j["streams"][(id & 0x7FFF) as usize].as_u64();
            return index.and_then(|i| self.file(i as u32)).into_iter().collect();
        }
        let bank = match id {
            0..0x37 => Some("fight_se1"),
            0x37..0x1000 => Some("fight_se2"),
            _ => chr.iter().map(|c| &self.j["voices"][c.to_string()]).find(|v| v["id"].as_u64() == Some(u64::from(id & 0xFF00))).and_then(|v| v["bank"].as_str()),
        };
        let Some(bank) = bank else { return Vec::new() };
        let layers = self.j["banks"][bank][((id + 12) & 0x7F).to_string()].as_array().cloned().unwrap_or_default();
        layers.iter().filter_map(|l| self.sound(&l["file"], l["gain"].as_f64()? * SE_LEVEL, l["speed"].as_f64()?)).collect()
    }

    pub(crate) fn crossover_music(&self) -> Option<Track> {
        let mut track = self.music(0)?;
        track.gain = CROSSOVER_MUSIC_LEVEL;
        Some(track)
    }

    /// The music of the `n`th VS match: [64E32A] steps through 0x4F0E28's 12 characters, each one's track 0x4F08C8
    /// (0x276658 with [64E4E0] 1: VS).
    pub fn music(&self, n: u32) -> Option<Track> {
        let chr = self.j["vs_bgm"][(n % 12) as usize].as_u64()?;
        let bgm = self.j["bgm_of_chr"][chr as usize].as_u64()?;
        let stem = self.j["bgm"][bgm as usize].as_str()?;
        Some(Track { gain: MUSIC_LEVEL, ..Track::plain(&self.dir.join(format!("music/{stem}.flac")), true) })
    }
}

/// The announcer's file (ROM_00.BIN index, sound/sys/) when the round shows message [64E4F3] (0x2D52B4.., 0x2D5430:
/// K.O., time over, double K.O., the perfect ones) or [64E4F1] (0x270238: GET READY, FIGHT; 0x269564: WINNER).
fn announced(e4f1: u8, e4f3: u8, was: (u8, u8)) -> Option<u32> {
    let by_e4f3 = match e4f3 {
        5 => Some(0x507),
        7 => Some(0x508),
        0xC => Some(0x500),
        0xE => Some(0x505),
        0xF => Some(0x506),
        _ => None,
    };
    let by_e4f1 = match e4f1 {
        4 => Some(0x50B),
        8 => Some(0x509),
        _ => None,
    };
    by_e4f3.filter(|_| e4f3 != was.1).or(by_e4f1.filter(|_| e4f1 != was.0))
}

/// A match: the fight and what draws it.
pub struct Bout {
    d: [Fighter; 2],
    c: Common,
    /// The stage's grounds by [64E313] (its tiers).
    grounds: Vec<Ground>,
    pub f: Fight,
    before: [u16; 2],
    chars: [Character; 2],
    /// The costumes' chains (cords, ponytails, ...), moved each frame as 0x22B538 does (None until the first).
    chains: [doa2::chains::Chains; 2],
    chains_on: bool,
    /// The costumes' cloths (skirts, coat tails, Tengu's fan), moved with the chains, and the body parts they are in.
    cloths: [(doa2::cloth::Cloths, Vec<usize>); 2],
    bodies: [Vec<(bool, SkinnedModel, Vec<u32>)>; 2],
    /// The costumes' face and hand targets (`<id>.face.json`; none in packs before them), the parts they move and the
    /// weights and hands they were last drawn with.
    faces: [(doa2::face::Targets, Vec<usize>); 2],
    faces_shown: [Option<([[f32; 24]; 2], [doa2::face::Hand; 2], f32)>; 2],
    scenery: crate::doa2front::Scenery,
    lower_hall: Option<crate::doa2front::Scenery>,
    /// stage 9's clock [6530E8] before the frame (kumite_game::dead_or_alive::doa2::stage::Nine::of)
    clock: i32,
    /// stage 9's intro tables (its data file's; None: drawn without the intro)
    intro: Option<doa2::stage::Intro>,
    /// Unpaused game ticks for stage 14's flip-books and stage 5's fans.
    drawn: u32,
    notice_tick: u32,
    /// stage 10's curtain lights 0x682FE0 (1 lit; kumite_game::dead_or_alive::doa2::stage::ten_lights)
    lit: [u8; 9],
    /// stage 37's gates' height (None: before the stage's load)
    // shortcut: kept from the match's first round (the game's load sets it each round, 0 once a round is won: it has sunk by then)
    gate: Option<f32>,
    /// stage 19's fences' fade [gp+0x8E0] and the round it was loaded in (0x335198: each round)
    // shortcut: [gp+0x8FB] taken as [64E4DF] 0 (0x339F38's [64E4DA] case not kept)
    fade19: Option<(u8, u8)>,
    fences: Vec<(u32, doa2::vmath::Mat, f32)>,
    /// stage 38's draw tables (the stage's "storm")
    storm: doa2::stage::StormTables,
    /// stage 38's bolts before the frame (kumite_game::dead_or_alive::doa2::stage::thirty_eight)
    bolts: [(u16, i32); 6],
    /// the fighters' lights' task (kumite_game::dead_or_alive::doa2::light) and the stage's and the fighters' lights after the last frame
    light: doa2::light::Director,
    lights: Option<[doa2::light::Lights; 2]>,
    /// the costumes' shadow chunks, [652D94] (the shadows' level) and the last frame's way and darkness (kumite_game::dead_or_alive::doa2::shadow)
    shadows: [crate::doa2front::Shadows; 2],
    shadow_level: u16,
    shade: Option<([f32; 4], u8)>,
    pub names: [&'static str; 2],
    sounds: Option<Sounds>,
    /// [64E4F1] / [64E4F3] the frame before (the announcer speaks on a change)
    said: (u8, u8),
    /// the HUD task (its last frame's sprites) and their pictures (None: the pack has no hud/)
    hud: doa2::hud::Hud,
    art: Option<crate::doa2hud::Hud>,
}

impl Bout {
    pub fn load(r: &Renderer, root: &Path, ch: &Choices, pick: Pick, seed: u32, cpu: [bool; 2]) -> Result<Bout> {
        let json = |name: &str| -> Result<Value> { serde_json::from_slice(&kumite_fs::read(&root.join(name))?).with_context(|| format!("{name}: not JSON")) };
        let index = json("motion/index.json")?;
        let mot = |name: &str| -> Result<doa2::mot::Mot> {
            let file = index[name].as_str().with_context(|| format!("motion/index.json: no {name}"))?;
            Ok(doa2::mot::Mot(kumite_fs::read(&root.join("motion").join(file))?))
        };
        let who = pick.fighter.map(|k| ROSTER.get(k).copied().unwrap_or(ROSTER[0]));
        let fighter = |k: usize| -> Result<Fighter> {
            let mut d = Fighter::from_json(&json(&format!("gameplay/{}.json", who[k].0))?).with_context(|| format!("gameplay/{}.json: not a fighter's", who[k].0))?;
            d.mot = mot(who[k].0)?;
            Ok(d)
        };
        let mut d = [fighter(0)?, fighter(1)?];
        let mut c = Common::from_json(&json("gameplay/common.json")?).context("gameplay/common.json: not the common tables")?;
        c.mot = mot("common")?;
        c.camera.bytes = kumite_fs::read(&root.join("gameplay/camera.bin"))?;
        let stage = ch.stages.get(pick.stage).context("no such stage")?;
        let index = json("stage_data/index.json")?;
        let st = &index[stage.as_str()];
        let data = kumite_fs::read(&root.join("stage_data").join(st["file"].as_str().with_context(|| format!("stage_data: no {stage}"))?))?;
        let mut grounds: Vec<Ground> = st["ground"].as_array().into_iter().flatten().filter_map(|g| Ground::new(g, &data)).collect();
        anyhow::ensure!(!grounds.is_empty(), "stage_data: {stage} has no ground");
        let number: u8 = stage.trim_start_matches("stage").parse().with_context(|| format!("{stage}: not a stage number"))?;
        let folder = |k: usize| ch.folders.get(pick.fighter[k]).and_then(|f| f.get(usize::from(pick.costume[k]))).cloned().unwrap_or_default();
        let ids = [folder(0), folder(1)];
        let setup = doa2::setup(root, [&ids[0], &ids[1]], stage)?;
        let m = doa2::round::Match { chr: who.map(|w| w.2), costume: pick.costume, stage: number, seed, blink: [54, 120], cpu };
        let f = doa2::round::start(&m, &c, &grounds[0]);
        let chars = [Character::load(&setup.fighters[0])?, Character::load(&setup.fighters[1])?];
        let chains = setup.fighters.each_ref().map(|f| crate::doa2front::chains_of(f));
        let bodies = [crate::doa2front::body(r, &chars[0]), crate::doa2front::body(r, &chars[1])];
        let faces = [0, 1].map(|k| crate::doa2front::face_of(&setup.fighters[k], &bodies[k]));
        let cloths = [0, 1].map(|k| crate::doa2front::cloths_of(&setup.fighters[k], &bodies[k]));
        let shadows = setup.fighters.each_ref().map(|f| crate::doa2front::shadows_of(f));
        (d[0].chest, d[1].chest) = (faces[0].0.chest, faces[1].0.chest);
        let scenery = crate::doa2front::stage(r, &Stage::load(&setup.stage)?, &doa2::stage::walls(&st["walls"]), number);
        // The lower arena isn't a separate VERSUS choice. Older packs
        // without a complete second map still support the upper floor.
        let lower_hall = if number == 12 && grounds.len() == 4 {
            let lower = &index["stage13"];
            let load = || -> Option<_> {
                let map = kumite_fs::read(&root.join("stage_data").join(lower["file"].as_str()?)).ok()?;
                let tiers: Vec<_> = lower["ground"].as_array()?.iter().map(|g| Ground::new(g, &map)).collect::<Option<_>>()?;
                if tiers.len() != 4 {
                    return None;
                }
                let stage = Stage::load(&root.join("models/stage/stage13.glb")).ok()?;
                Some((tiers, crate::doa2front::stage(r, &stage, &doa2::stage::walls(&lower["walls"]), 13)))
            };
            load().map(|(tiers, stage)| {
                grounds.extend(tiers);
                stage
            })
        } else {
            None
        };
        let clock = f.x30e8;
        let storm = doa2::stage::StormTables::from_json(&st["storm"]).unwrap_or_default();
        let art = crate::doa2hud::Hud::load(root, who.map(|w| w.2));
        if art.is_none() {
            log::warn!("hud/index.json: missing or not the HUD's (convert the game again): no HUD");
        }
        Ok(Bout {
            d,
            c,
            grounds,
            f,
            before: [0; 2],
            chars,
            chains,
            chains_on: false,
            cloths,
            shadows,
            shadow_level: 0xFF,
            shade: None,
            bodies,
            faces,
            faces_shown: [None; 2],
            scenery,
            lower_hall,
            clock,
            intro: if number == 9 { doa2::stage::Intro::new(&data) } else { None },
            drawn: 0,
            notice_tick: 0,
            lit: [1; 9],
            gate: None,
            fade19: None,
            fences: Vec::new(),
            storm,
            bolts: Default::default(),
            light: Default::default(),
            lights: None,
            names: who.map(|w| w.3),
            sounds: Sounds::load(root),
            said: (0xFF, 0xFF),
            hud: doa2::hud::Hud { widths: art.as_ref().map(|a| a.widths()).unwrap_or_default(), ..Default::default() },
            art,
        })
    }

    /// One frame from both sides' PS2 pad bits.
    pub fn step(&mut self, held: [u16; 2]) {
        let pads = [0, 1].map(|p| doa2::input::Pad::from_pad(held[p], self.before[p]));
        self.before = held;
        (self.clock, self.bolts) = (self.f.x30e8, self.f.s38.bolts);
        doa2::frame(&mut self.f, [&self.d[0], &self.d[1]], &self.c, &self.grounds, pads, Some(&mut self.hud));
        // A redraw can present the same tick twice or skip one entirely.
        if self.f.e452 == 0 {
            self.drawn = self.drawn.wrapping_add(1);
        }
        match self.f.e2e0 {
            10 => doa2::stage::ten_lights(&mut self.lit, &self.f),
            37 => self.gate = Some(doa2::stage::thirty_seven_gate(self.gate, &self.f)),
            19 => {
                let (f, s) = (&self.f, &self.f.s19);
                let zone = |p: [f32; 3]| doa2::camera::zone19(f.e313, p[0], p[2]);
                let x8e0 = self.fade19.filter(|d| d.0 == f.e4ce).map_or(0, |d| d.1);
                let t = doa2::stage::Nineteen {
                    eye: f.cam.e480,
                    yaw: f.cam.e46c,
                    zone: s.zone[0],
                    zones: [zone(f.sides[0].pos), zone(f.sides[1].pos)],
                    e4e1: f.e4e1,
                    e32d: f.e32d,
                    // ([64E337] is not kept: 0 in a fight)
                    e337: 0,
                    x8e0,
                    x8fb: u8::from(f.e4df == 0),
                    x8fc: s.pieces.x8fc,
                    x8fd: s.pieces.x8fd,
                    obj: s.obj,
                };
                let (draws, fading) = doa2::stage::nineteen(&t);
                // 0x338470: the fences' fade counts to 40 while [gp+0x8E1], else back to 0
                self.fences = draws;
                if f.e452 == 0 {
                    self.fade19 = Some((f.e4ce, if fading { (x8e0 + 1).min(40) } else { x8e0.saturating_sub(1) }));
                }
            }
            _ => {}
        }
        if self.f.e2e0 == 36 && self.f.e452 == 0 {
            self.notice_tick = self.notice_tick.wrapping_add(1);
        }
        self.lights = self.c.light.as_ref().map(|t| [doa2::light::stage(t, &self.f), self.light.frame(t, &self.f)]);
        self.shade = self.c.light.as_ref().and_then(|t| doa2::shadow::light(&self.f, &doa2::light::records(t, &self.f)[1], &mut self.shadow_level));
        // (the ground the fight is on after the frame, as kumite_game::dead_or_alive::doa2::frame takes it)
        let g = &self.grounds[doa2::ground_index(&self.f, &self.grounds)];
        // shortcut: the chains reset once, at the match's first frame; upgrade: where the game resets them (rounds?)
        // (0x234EE0: a side off the stage, +0x53 0 (the other's intro turn, the loser in the win pose), is neither
        // drawn nor its chains stepped)
        for (p, c) in self.chains.iter_mut().enumerate().filter(|(p, _)| self.f.sides[*p].b53 != 0) {
            let bones = &self.f.sides[p].sk.bones;
            let inv: Vec<_> = bones.iter().take(15).map(doa2::vmath::Mat::rigid_inverse).collect();
            if self.chains_on {
                c.step(bones, &inv, g);
            } else {
                c.reset(bones, &inv, g);
            }
            let cl = &mut self.cloths[p].0;
            let body = doa2::cloth::Body { bones, inv: &inv, held: cl.held(bones) };
            cl.frame(!self.chains_on, &body, g, &self.f.sides[p]);
        }
        self.chains_on = true;
    }

    /// What the last frame made heard: both sides' sounds queued (0x29CA40, at most 4 each), the announcer.
    pub fn heard(&mut self) -> Vec<Sound> {
        let Some(s) = &self.sounds else { return Vec::new() };
        let chr = [self.f.sides[0].chr, self.f.sides[1].chr];
        let mut v: Vec<Sound> = self.f.sides.iter().flat_map(|d| d.sc.sounds.iter().take(d.sc.sn as usize).flat_map(|&id| s.of(id, chr))).collect();
        v.extend(announced(self.f.e4f1, self.f.e4f3, self.said).and_then(|i| s.file(i)));
        self.said = (self.f.e4f1, self.f.e4f3);
        v
    }

    /// The music of this match, the `n`th of the session.
    pub fn music(&self, n: u32) -> Option<Track> {
        self.sounds.as_ref()?.music(n)
    }

    /// The match is over: its end's menu (0x26E6B8) is up.
    pub fn over(&self) -> bool {
        matches!(self.f.win.0, 6 | 7)
    }

    /// FNV-1a of the fight's state (its Debug text: every field; the replay ring's is empty).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hash(&self) -> u64 {
        format!("{:?}", self.f).bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3))
    }

    pub fn draw(&mut self, r: &mut Renderer, overlay: Option<&mut dyn kumite_render::Overlay>) -> Result<()> {
        for k in 0..2 {
            // (the game's bone matrices are row vectors: their rows are glam's columns)
            let bones = &self.f.sides[k].sk.bones;
            let mut nodes: Vec<Mat4> = (0..self.chars[k].nodes.len()).map(|b| bones.get(b).map_or(Mat4::IDENTITY, |m| Mat4::from_cols_slice(&m.0.concat()))).collect();
            let inv: Vec<_> = bones.iter().take(15).map(doa2::vmath::Mat::rigid_inverse).collect();
            for (j, m) in self.chains[k].joints(bones, &inv) {
                if let Some(n) = nodes.get_mut(j) {
                    *n = Mat4::from_cols_slice(&m.0.concat());
                }
            }
            let skin = self.chars[k].skin_matrices(&nodes, Mat4::IDENTITY);
            for (_, m, _) in &self.bodies[k] {
                r.update_bones(m, &skin);
            }
            // the face's, hands' and chest's vertices moved by their weights and poses when they change (0x238D70: the
            // channel's +0x130; the hands' +0x44); the cloths' each frame
            let hands = self.f.hands[k].map(|h| h.shown());
            let shown = Some((self.f.faces[k].map(|m| m.weights), hands, self.f.chests[k].out));
            let (cl, parts) = &self.cloths[k];
            if shown != self.faces_shown[k] || !parts.is_empty() {
                self.faces_shown[k] = shown;
                let placed = crate::doa2front::cloth_places(cl, &self.chars[k], &skin);
                crate::doa2front::face(r, &self.chars[k], &self.bodies[k], &self.faces[k], &self.f.faces[k], &hands, self.f.chests[k].out, (&placed, parts));
            }
        }
        let cam = &self.f.cam;
        let mut camera = Camera::new(Vec3::from(cam.e480), Vec3::from(cam.e490), cam.e4a0.to_radians());
        // (the game's frame starts with a black 640x448 sprite: behind the stage is black)
        camera.background = Some([0, 0, 0]);
        // (the GS modulates, fogs and blends the VU1's byte colours: the frame's bytes)
        camera.gamma = true;
        camera.clip = Some(doa2::stage::CLIP);
        camera.strips_depth = true;
        camera.light = self.lights.as_ref().map(|l| crate::doa2front::fighter_light(&l[0]));
        if let Some([stage, own]) = &self.lights {
            for b in &self.bodies {
                crate::doa2front::own_lights(r, b, stage, own);
            }
        }
        if let Some(t) = &self.c.light {
            crate::doa2front::set_fog(&mut camera, t, &self.f);
        }
        match self.f.e2e0 {
            9 => {
                let mut draws = doa2::stage::nine(&doa2::stage::Nine::of(&self.f, self.clock), self.intro.as_ref());
                let mut tints = vec![[1.0; 4]; draws.len()];
                if let Some((c, m, t)) = doa2::stage::flare(self.f.x30e8, &self.f.cam) {
                    draws.push((c, m));
                    tints.push(t);
                }
                self.scenery.place_faded(r, &draws, &tints);
            }
            2 => {
                // shortcut: the flares' random numbers from the frame's last state, not those 0x317758 took mid-frame (the
                // fight keeps no copy: camera::stage_task only takes them); upgrade if their flicker must match
                let mut g = doa2::commands::Fight { rng: self.f.rng, ..Default::default() };
                let rand: [f32; 24] = std::array::from_fn(|_| g.rng_f());
                let draws = doa2::stage::two(&self.f.cam, (self.f.e4df != 0).then_some(&rand));
                let tints: Vec<[f32; 4]> = draws.iter().map(|d| [1.0, 1.0, 1.0, d.2]).collect();
                let draws: Vec<_> = draws.into_iter().map(|(c, m, _)| (c, m)).collect();
                self.scenery.place_faded(r, &draws, &tints);
            }
            14 => self.scenery.place(r, &doa2::stage::fourteen(self.drawn)),
            20 => self.scenery.place(r, &doa2::stage::twenty(&self.f.cam)),
            24 => {
                let draws = doa2::stage::twenty_four(&self.f.cam);
                let tints: Vec<[f32; 4]> = draws.iter().map(|d| [1.0, 1.0, 1.0, d.2]).collect();
                let draws: Vec<_> = draws.into_iter().map(|(c, m, _)| (c, m)).collect();
                self.scenery.place_faded(r, &draws, &tints);
            }
            // shortcut: the flip-book's counter and the blades' turns start at 0 (the stage's load sets them by rand)
            5 => {
                let spin = [(self.drawn << 9) as i32; 5];
                let five = doa2::stage::Five { flip: self.drawn, s5: self.f.s5, spin, yaw: self.f.cam.e46c, eye: cam.e480 };
                self.scenery.place(r, &doa2::stage::five(&five));
            }
            10 => {
                let t = doa2::stage::Ten { eye: cam.e480, yaw: cam.e46c as u16, fighters: [self.f.sides[0].pos, self.f.sides[1].pos], lit: self.lit };
                let (draws, fades) = (doa2::stage::ten(&t), doa2::stage::ten_fades(&t));
                let tints: Vec<[f32; 4]> = draws.iter().map(|d| [1.0, 1.0, 1.0, fades.iter().find(|f| f.0 == d.0).map_or(1.0, |f| f.1)]).collect();
                self.scenery.place_faded(r, &draws, &tints);
            }
            18 => self.scenery.place(r, &doa2::stage::eighteen(self.drawn, self.f.cam.e46c)),
            37 => {
                let gate = self.gate.unwrap_or_else(|| doa2::stage::thirty_seven_gate(None, &self.f));
                let s = &self.f.s37;
                let draws = doa2::stage::thirty_seven(&doa2::stage::ThirtySeven { eye: cam.e480, to: cam.e490, gate, glow: s.glow, flicker: s.flicker });
                // (0x35D908: chunk 51 by 0x2A9BC8 at the flicker's alpha)
                let tints: Vec<[f32; 4]> = draws.iter().map(|d| [1.0, 1.0, 1.0, if d.0 == 51 { s.flicker } else { 1.0 }]).collect();
                self.scenery.place_faded(r, &draws, &tints);
            }
            19 => {
                let draws = &self.fences;
                let tints: Vec<[f32; 4]> = draws.iter().map(|d| [1.0, 1.0, 1.0, d.2]).collect();
                let draws: Vec<_> = draws.iter().map(|&(c, m, _)| (c, m)).collect();
                self.scenery.place_faded(r, &draws, &tints);
            }
            36 => {
                let door = self.f.cage.map_or(0.0, doa2::stage::Cage::pose);
                self.scenery.notice(r, self.names, self.notice_tick);
                self.scenery.place_cage(r, &doa2::stage::ThirtySix { eye: cam.e480, to: cam.e490, yaw: cam.e46c, door });
            }
            38 | 44 => {
                let g = &self.grounds[doa2::ground_index(&self.f, &self.grounds)];
                self.scenery.place_rig(r, &self.storm, &self.f, &self.bolts, g);
            }
            _ => {}
        }
        let (stage, n) = (self.f.e2e0, self.drawn.wrapping_sub(1));
        let scenery = if stage == 13 { self.lower_hall.as_mut().unwrap_or(&mut self.scenery) } else { &mut self.scenery };
        if stage == 13 {
            scenery.place(r, &doa2::stage::thirteen(cam.e480));
        }
        scenery.flip(|c| doa2::stage::flips(stage, n, c));
        let statics = scenery.shown(r, cam.e480);
        // 0x23ECB0: the drawn sides' shadows (shortcut: [64F2C0 + p] / [64F2C8 + 4p], a side faded under 0.1, not ported)
        let g = &self.grounds[doa2::ground_index(&self.f, &self.grounds)];
        let chunks = self.shade.map_or_else(Vec::new, |(way, d)| {
            (0..2)
                .filter(|&p| self.f.sides[p].b53 != 0)
                .flat_map(|p| doa2::shadow::places(&self.f.sides[p].sk.bones, way, g, self.f.e2e0).map(|at| crate::doa2front::shadow_chunks(&self.shadows[p], &at, d)).unwrap_or_default())
                .collect()
        });
        r.set_doa2_shadows(chunks);
        // both fighters' opaque parts before any blended one
        let on = |p: &usize| self.f.sides[*p].b53 != 0;
        let mut models: Vec<&(bool, SkinnedModel, Vec<u32>)> = self.bodies.iter().enumerate().filter(|(p, _)| on(p)).flat_map(|(_, b)| b).collect();
        models.sort_by_key(|m| m.0);
        let models: Vec<&SkinnedModel> = models.into_iter().map(|m| &m.1).collect();
        r.render_simple(&camera, &[], &statics, &models, None, &[], overlay)?;
        Ok(())
    }

    /// The HUD (crate::doa2hud).
    pub fn hud(&mut self, ctx: &egui::Context) {
        if let Some(a) = self.art.as_mut() {
            a.draw(ctx, &self.hud.sprites);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// The PS2's picture: its textures filtered as the GS's TEX1 has them for the 3D (MMAG 1 bilinear; measurement M12's
/// stage 38 frame: all but the HUD's 44 vertices).
pub(crate) fn settings() -> kumite_render::RenderSettings {
    kumite_render::RenderSettings { smooth_textures: true, ..Default::default() }
}

/// Headless: `--frames N` (default 600) of matches with both sides the CPU (`--p1 kas00 --p2 aya00 --stage
/// stage09` the first, `--stage stage09,stage10` the stages in turn; each next one other fighters, costumes and stage), `--size WxH` (1280x720); `--shot F.png`
/// the last frame, `--hash-log N` the fight's hash every N frames, `--video F.mp4` every frame (60 a second, no
/// sound), `--seed S` the first match's random seed, `--pad1 SCRIPT` P1 a human playing that pad script ("f*30,n*5,1";
/// buttons 1 FREE, 2 P, 3 F+P, 4 K; idle past its end).
#[cfg(not(target_arch = "wasm32"))]
pub fn headless(root: &Path, args: &[String]) -> Result<()> {
    let size = arg(args, "--size").and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))).unwrap_or((1280, 720));
    let frames: u64 = arg(args, "--frames").and_then(|f| f.parse().ok()).unwrap_or(600);
    let hash_every: Option<u64> = arg(args, "--hash-log").and_then(|n| n.parse().ok()).filter(|&n| n > 0);
    let seed: u32 = arg(args, "--seed").and_then(|s| s.parse().ok()).unwrap_or(0xE3FB_C9E7);
    let ch = Choices::of(root)?;
    let pad1 = arg(args, "--pad1").map(|s| kumite_game::tekken::parse_script(&s)).transpose()?;
    // (`--p1 zac01`: the costume drawn from that folder)
    let costume = |id: Option<String>| -> Option<(usize, u8)> {
        let id = id?;
        let k = ROSTER.iter().position(|r| id.starts_with(r.1))?;
        Some((k, *ch.costumes[k].iter().find(|&&c| ch.folders[k][usize::from(c)] == id)?))
    };
    let (a, b) = (costume(arg(args, "--p1")).unwrap_or((0, 0)), costume(arg(args, "--p2")).unwrap_or((1, 0)));
    // `--stage stage09,stage10`: the matches' stages in turn
    let stages: Vec<usize> = arg(args, "--stage").map(|s| s.split(',').filter_map(|s| ch.stages.iter().position(|x| x == s)).collect()).unwrap_or_default();
    let stage = stages.first().copied().unwrap_or(0);
    let mut pick = Pick { fighter: [a.0, b.0], costume: [a.1, b.1], stage };
    let mut r = Renderer::headless(size.0, size.1)?;
    r.set_settings(settings());
    let mut egui = crate::debug::EguiLayer::new(r.device(), r.overlay_format(), None);
    let mut video = arg(args, "--video").map(|v| crate::video::Writer::new(Path::new(&v), size.0, size.1)).transpose()?;
    // (a video's sound: what plays noted by step and mixed at the end)
    let mut audio = video.is_some().then(crate::audio::Audio::capture);
    let (mut n, mut step) = (0u32, 0u64);
    while step < frames {
        let mut bout = Bout::load(&r, root, &ch, pick, seed.wrapping_add(n), [pad1.is_none(), true])?;
        log::info!("DOA2 match {}: {} vs {} on {}", n + 1, bout.names[0], bout.names[1], ch.stages[pick.stage]);
        if let Some(a) = audio.as_mut() {
            a.music(bout.music(n).as_ref());
        }
        // (a second after the match's end, the next)
        let mut after = 0;
        while step < frames && after < 60 {
            bout.step([pad1.as_ref().and_then(|p| p.get(step as usize)).map_or(0, |&p| ps2(p)), 0]);
            let heard = bout.heard();
            if let Some(a) = audio.as_mut() {
                if let Some(c) = a.capture.as_mut() {
                    c.step = step;
                }
                heard.iter().for_each(|s| a.sound(s));
            }
            step += 1;
            after += u32::from(bout.over());
            if hash_every.is_some_and(|n| step.is_multiple_of(n)) {
                log::info!("HASH {} {:016x}", step, bout.hash());
            }
            if video.is_some() || step == frames {
                let mut frame = egui.run(None, [size.0, size.1], |ctx| bout.hud(ctx));
                bout.draw(&mut r, Some(&mut frame))?;
                drop(frame);
                if let Some(v) = video.as_mut() {
                    v.frame(r.capture()?.rgba)?;
                }
            }
        }
        if step == frames
            && let Some(out) = arg(args, "--shot")
        {
            crate::write_png(Path::new(&out), &r.capture()?)?;
        }
        // the next match: other fighters, costumes, stage
        n += 1;
        let next = |k: usize, by: usize| (k + by) % ROSTER.len();
        pick.fighter = [next(pick.fighter[0], 3), next(pick.fighter[1], 5)];
        for k in 0..2 {
            let have = &ch.costumes[pick.fighter[k]];
            pick.costume[k] = have.get(n as usize % have.len().max(1)).copied().unwrap_or(0);
        }
        pick.stage = if stages.is_empty() { (pick.stage + 7) % ch.stages.len() } else { stages[n as usize % stages.len()] };
    }
    if let Some(v) = video {
        let a = audio.as_ref().and_then(|a| a.capture.as_ref().map(|c| crate::video::mix(&c.events, step, a.music_volume))).unwrap_or_default();
        v.finish(&a)?;
    }
    Ok(())
}

pub use window::Play;

/// In a window: the select (P1's keys / pad: up / down a row, left / right its choice, START or a button: fight;
/// Escape: the Game data screen), the fight (Escape: back to the select). The MODE row: PLAY (P2 the CPU), VERSUS
/// (P2 the second keyboard layout / pad; `--vs` starts there) or WATCH (both the CPU).
mod window {
    use super::*;
    use crate::menu::Key;
    use std::sync::Arc;
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow};
    use winit::keyboard::{KeyCode, PhysicalKey};
    use winit::window::{Window, WindowId};

    pub struct Play {
        root: std::path::PathBuf,
        pub window: Option<Arc<Window>>,
        pub renderer: Option<Renderer>,
        pub game_data: bool,
        #[cfg(target_os = "android")]
        pub suspended: bool,
        egui: Option<crate::debug::EguiLayer>,
        controls: crate::controls::Controls,
        gamepads: crate::gamepad::Gamepads,
        held: std::collections::HashSet<KeyCode>,
        tapped: std::collections::HashSet<KeyCode>,
        shoulders: [u16; 2],
        choices: Option<Choices>,
        pick: Pick,
        /// The select's row (P1 fighter, P1 costume, P2 fighter, P2 costume, stage, mode).
        row: usize,
        /// 0 PLAY, 1 VERSUS, 2 WATCH
        mode: usize,
        bout: Option<Bout>,
        /// Frames since the start (the match's seed: how long the select took, as the game's is).
        frames: u32,
        clock: web_time::Instant,
        steps: u64,
        pub message: Option<String>,
        #[cfg(not(target_arch = "wasm32"))]
        error: Option<anyhow::Error>,
        #[cfg(target_arch = "wasm32")]
        pending: std::rc::Rc<std::cell::RefCell<Option<Result<Renderer>>>>,
        #[cfg(target_arch = "wasm32")]
        page: [f64; 2],
        audio: Option<crate::audio::Audio>,
        /// The VS matches started (the music's rotation).
        matches: u32,
    }

    impl Play {
        pub fn new(root: &Path, args: &[String]) -> Self {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(message) = crate::save::lock() {
                log::warn!("{message}");
            }
            let choices = Choices::of(root);
            let message = choices.as_ref().err().map(|e| format!("{e:#}"));
            Self {
                root: root.to_path_buf(),
                window: None,
                renderer: None,
                game_data: false,
                #[cfg(target_os = "android")]
                suspended: false,
                egui: None,
                controls: crate::save::Records::load(&[], &[]).controls,
                gamepads: crate::gamepad::Gamepads::new(),
                held: Default::default(),
                tapped: Default::default(),
                shoulders: [0; 2],
                choices: choices.ok(),
                pick: Pick { fighter: [0, 1], costume: [0, 0], stage: 9 },
                row: 0,
                mode: usize::from(args.iter().any(|a| a == "--vs")),
                bout: None,
                frames: 0,
                clock: web_time::Instant::now(),
                steps: 0,
                message,
                #[cfg(not(target_arch = "wasm32"))]
                error: None,
                #[cfg(target_arch = "wasm32")]
                pending: Default::default(),
                #[cfg(target_arch = "wasm32")]
                page: Default::default(),
                audio: crate::audio::Audio::new(),
                matches: 0,
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        pub fn result(&mut self) -> Result<()> {
            self.error.take().map_or(Ok(()), Err)
        }

        /// The window and renderer of the Game data screen (or a new window's).
        pub fn attach(&mut self, window: Arc<Window>, mut renderer: Renderer) {
            window.set_title(&format!("OpenKumite: Dead or Alive 2 Hardcore{}", crate::gamedata::stage_note(crate::gamedata::Part::Doa2)));
            let size = window.inner_size();
            renderer.resize(size.width.max(1), size.height.max(1));
            renderer.set_settings(settings());
            self.egui = Some(crate::debug::EguiLayer::new(renderer.device(), renderer.overlay_format(), Some(&window)));
            self.window = Some(window);
            self.renderer = Some(renderer);
        }

        fn fight(&mut self) {
            let (Some(r), Some(ch)) = (self.renderer.as_ref(), self.choices.as_ref()) else { return };
            let seed = self.frames.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            match Bout::load(r, &self.root, ch, self.pick, seed, [self.mode == 2, self.mode != 1]) {
                Ok(b) => {
                    if let Some(a) = self.audio.as_mut() {
                        a.music(b.music(self.matches).as_ref());
                    }
                    self.clear_taps();
                    self.matches += 1;
                    (self.bout, self.message) = (Some(b), None);
                    (self.clock, self.steps) = (web_time::Instant::now(), 0);
                }
                Err(e) => self.message = Some(format!("The fight did not start: {e:#}")),
            }
        }

        fn clear_taps(&mut self) {
            self.tapped.clear();
            self.shoulders = [0; 2];
            let _ = self.gamepads.frame_pads(&self.controls);
        }

        fn menu(&mut self, key: Key) {
            let Some(ch) = self.choices.as_ref() else { return };
            let turn = |v: usize, n: usize, by: isize| (v as isize + by).rem_euclid(n.max(1) as isize) as usize;
            match key {
                Key::Up => self.row = turn(self.row, 6, -1),
                Key::Down => self.row = turn(self.row, 6, 1),
                Key::Left | Key::Right => {
                    let by = if key == Key::Left { -1 } else { 1 };
                    let side = usize::from(matches!(self.row, 2 | 3));
                    match self.row {
                        0 | 2 => {
                            self.pick.fighter[side] = turn(self.pick.fighter[side], ROSTER.len(), by);
                            self.pick.costume[side] = ch.costumes[self.pick.fighter[side]].first().copied().unwrap_or(0);
                        }
                        1 | 3 => {
                            let have = &ch.costumes[self.pick.fighter[side]];
                            let at = have.iter().position(|&c| c == self.pick.costume[side]).unwrap_or(0);
                            self.pick.costume[side] = have.get(turn(at, have.len(), by)).copied().unwrap_or(0);
                        }
                        4 => self.pick.stage = turn(self.pick.stage, ch.stages.len(), by),
                        _ => self.mode = turn(self.mode, 3, by),
                    }
                }
                Key::Start | Key::Button(_) => self.fight(),
                Key::Back => self.game_data = true,
            }
        }

        fn select_ui(&self, ctx: &egui::Context) {
            let Some(ch) = self.choices.as_ref() else { return };
            let rect = ctx.content_rect();
            let p = ctx.layer_painter(egui::LayerId::background());
            p.rect_filled(rect, 0.0, egui::Color32::from_rgb(12, 10, 16));
            let u = rect.height() / 720.0;
            let font = |s: f32| egui::FontId::proportional(s * u);
            let c = rect.center().x;
            p.text(egui::pos2(c, 70.0 * u), egui::Align2::CENTER_CENTER, "DEAD OR ALIVE 2 HARDCORE (ALPHA)", font(40.0), egui::Color32::from_rgb(242, 193, 78));
            let p2 = if self.mode == 1 { "P2" } else { "P2 (CPU)" };
            let p1 = if self.mode == 2 { "P1 (CPU)" } else { "P1" };
            let rows = [
                (p1, ROSTER[self.pick.fighter[0]].3.to_string()),
                ("P1 COSTUME", (self.pick.costume[0] + 1).to_string()),
                (p2, ROSTER[self.pick.fighter[1]].3.to_string()),
                ("P2 COSTUME", (self.pick.costume[1] + 1).to_string()),
                ("STAGE", ch.stages.get(self.pick.stage).map_or(String::new(), |s| s.to_uppercase())),
                ("MODE", ["PLAY", "VERSUS", "WATCH"][self.mode].to_string()),
            ];
            for (k, (label, value)) in rows.iter().enumerate() {
                let y = (180.0 + 70.0 * k as f32) * u;
                let colour = if k == self.row { egui::Color32::WHITE } else { egui::Color32::from_rgb(150, 146, 140) };
                p.text(egui::pos2(c - 40.0 * u, y), egui::Align2::RIGHT_CENTER, *label, font(30.0), colour);
                let v = if k == self.row { format!("<  {value}  >") } else { value.clone() };
                p.text(egui::pos2(c + 40.0 * u, y), egui::Align2::LEFT_CENTER, v, font(30.0), colour);
            }
            let help = if cfg!(any(target_os = "android", target_arch = "wasm32")) {
                "UP / DOWN   ROW     LEFT / RIGHT   CHANGE     START   FIGHT"
            } else {
                "UP / DOWN: row   LEFT / RIGHT: change   START or a button: FIGHT   ESC: game data"
            };
            p.text(egui::pos2(c, rect.bottom() - 60.0 * u), egui::Align2::CENTER_CENTER, help, font(20.0), egui::Color32::from_rgb(150, 146, 140));
            if let Some(m) = &self.message {
                p.text(egui::pos2(c, rect.bottom() - 110.0 * u), egui::Align2::CENTER_CENTER, m, font(20.0), egui::Color32::from_rgb(255, 107, 107));
            }
        }

        fn redraw(&mut self) {
            self.frames = self.frames.wrapping_add(1);
            // the fight's frames due by the clock (at most 6 at once after a stall)
            let mut due = (self.clock.elapsed().as_secs_f64() * 60.0) as u64;
            if due.saturating_sub(self.steps) > 6 {
                due = self.steps + 6;
                self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(due as f64 / 60.0);
            }
            if self.bout.is_some() {
                while self.steps < due {
                    let keys = self.controls.keyboard_pads(self.mode == 1, |k| self.held.contains(&k) || self.tapped.contains(&k));
                    self.tapped.clear();
                    let held = self.gamepads.held();
                    let taps = std::mem::take(&mut self.shoulders);
                    let pads = self.gamepads.frame_pads(&self.controls);
                    let side = |p: usize| {
                        let bits = held[p].iter().flatten().fold(taps[p], |mask, &b| mask | shoulder(self.controls.pad(p), b));
                        ps2(pads[p].map_or(keys[p], |g| crate::controls::merge(g, keys[p]))) | bits
                    };
                    // (the CPU's side: no pad, as in ee's traces)
                    let p2 = if self.mode == 1 { side(1) } else { 0 };
                    let p1 = if self.mode == 2 { 0 } else { side(0) };
                    if let Some(b) = self.bout.as_mut() {
                        b.step([p1, p2]);
                        let heard = b.heard();
                        if let Some(a) = self.audio.as_mut() {
                            heard.iter().for_each(|s| a.sound(s));
                        }
                    }
                    self.steps += 1;
                }
                if self.bout.as_ref().is_some_and(Bout::over) {
                    self.bout = None;
                }
            }
            // (no fight, by its end or Escape / Back: no music)
            if let Some(a) = self.audio.as_mut().filter(|_| self.bout.is_none()) {
                a.music(None);
            }
            if self.renderer.is_none() || self.egui.is_none() {
                return;
            }
            // (out while the select draws from self)
            let (Some(mut r), Some(mut egui)) = (self.renderer.take(), self.egui.take()) else { return };
            let size = r.size();
            let window = self.window.as_deref();
            let result = match &mut self.bout {
                Some(b) => {
                    let mut frame = egui.run(window, size, |ctx| {
                        b.hud(ctx);
                        #[cfg(target_os = "android")]
                        crate::games::mobile::draw(&self.gamepads, ctx, size);
                    });
                    b.draw(&mut r, Some(&mut frame))
                }
                None => {
                    #[cfg(not(target_os = "android"))]
                    let mut data = false;
                    #[cfg(target_os = "android")]
                    let data = false;
                    let mut frame = egui.run(window, size, |ctx| {
                        self.select_ui(ctx);
                        #[cfg(target_os = "android")]
                        crate::games::mobile::draw(&self.gamepads, ctx, size);
                        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                        {
                            data = crate::datascreen::game_data_button(ctx);
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            data = crate::gamedata::web::open_asked();
                        }
                    });
                    let done = r.render_simple(&Camera::new(Vec3::ZERO, Vec3::Z, 1.0), &[], &[], &[], None, &[], Some(&mut frame)).map(|_| ());
                    drop(frame);
                    self.game_data |= data;
                    done
                }
            };
            if let Err(e) = result {
                log::error!("{e:#}");
            }
            (self.renderer, self.egui) = (Some(r), Some(egui));
        }
    }

    impl ApplicationHandler for Play {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            if let Some(w) = self.window.clone() {
                #[cfg(target_os = "android")]
                if std::mem::take(&mut self.suspended) {
                    let size = w.inner_size();
                    if let Some(r) = &mut self.renderer
                        && let Err(e) = r.set_surface(Some(w.into()), size.width.max(1), size.height.max(1))
                    {
                        self.error = Some(e);
                        el.exit();
                    }
                    self.clock = web_time::Instant::now() - std::time::Duration::from_secs_f64(self.steps as f64 / 60.);
                    if let Some(a) = &self.audio {
                        a.pause(false);
                    }
                }
                #[cfg(not(target_os = "android"))]
                let _ = w;
                return;
            }
            let made = (|| -> Result<()> {
                let attrs = Window::default_attributes().with_title("OpenKumite: Dead or Alive 2 Hardcore").with_inner_size(winit::dpi::LogicalSize::new(1280, 720));
                #[cfg(target_arch = "wasm32")]
                let attrs = winit::platform::web::WindowAttributesExtWebSys::with_append(attrs, true);
                let window = Arc::new(el.create_window(attrs)?);
                let size = window.inner_size();
                #[cfg(not(target_arch = "wasm32"))]
                self.attach(window.clone(), Renderer::new(window, size.width.max(1), size.height.max(1))?);
                #[cfg(target_arch = "wasm32")]
                {
                    self.window = Some(window.clone());
                    let pending = self.pending.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let result = Renderer::new_async(window.clone(), size.width.max(1), size.height.max(1)).await;
                        *pending.borrow_mut() = Some(result);
                        window.request_redraw();
                    });
                }
                Ok(())
            })();
            if let Err(e) = made {
                #[cfg(target_arch = "wasm32")]
                crate::page_error(&format!("DOA2: {e:#}"));
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.error = Some(e);
                }
                el.exit();
            }
        }
        #[cfg(target_os = "android")]
        fn suspended(&mut self, _: &ActiveEventLoop) {
            self.suspended = true;
            self.held.clear();
            self.gamepads.release_all();
            self.clear_taps();
            if let Some(r) = &mut self.renderer {
                let _ = r.set_surface(None, 0, 0);
            }
            if let Some(a) = &self.audio {
                a.pause(true);
            }
        }

        fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            #[cfg(target_os = "android")]
            {
                if self.suspended || crate::games::mobile::input(&mut self.gamepads, self.window.as_deref(), &event) {
                    return;
                }
                if let WindowEvent::KeyboardInput { event, .. } = &event
                    && event.physical_key == crate::android::BACK
                    && event.state == ElementState::Pressed
                    && !event.repeat
                {
                    if self.bout.take().is_none() {
                        self.game_data = true;
                    }
                    return;
                }
            }
            if let (Some(egui), Some(w), None) = (self.egui.as_mut(), self.window.as_deref(), self.bout.as_ref())
                && egui.on_event(w, &event)
            {
                return;
            }
            match event {
                WindowEvent::CloseRequested => el.exit(),
                WindowEvent::Focused(false) => {
                    self.held.clear();
                    #[cfg(target_os = "android")]
                    self.gamepads.release_all();
                    self.clear_taps();
                }
                WindowEvent::Resized(s) => {
                    if let Some(r) = &mut self.renderer {
                        r.resize(s.width.max(1), s.height.max(1));
                    }
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    let PhysicalKey::Code(c) = event.physical_key else { return };
                    if event.state == ElementState::Released {
                        self.held.remove(&c);
                        return;
                    }
                    self.held.insert(c);
                    if !event.repeat && self.bout.is_some() {
                        self.tapped.insert(c);
                    }
                    if event.repeat && self.bout.is_some() {
                        return;
                    }
                    if c == KeyCode::Escape {
                        if self.bout.take().is_none() {
                            self.game_data = true;
                        }
                        return;
                    }
                    if self.bout.is_none()
                        && let Some((_, k)) = self.controls.menu_key(c)
                    {
                        self.menu(k);
                    }
                }
                WindowEvent::RedrawRequested => self.redraw(),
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
                let arrived = self.pending.borrow_mut().take();
                if let Some(result) = arrived {
                    match (result, self.window.clone()) {
                        (Ok(renderer), Some(window)) => self.attach(window, renderer),
                        (Err(e), _) => {
                            crate::page_error(&format!("DOA2: {e:#}"));
                            el.exit();
                            return;
                        }
                        _ => return,
                    }
                }
                if let Some(a) = &mut self.audio {
                    a.resume();
                }
                if self.bout.is_some() && crate::gamedata::web::open_asked() {
                    self.game_data = true;
                }
            }
            for (p, button, key) in self.gamepads.poll(&self.controls) {
                if self.bout.is_some() && p < 2 {
                    self.shoulders[p] |= shoulder(self.controls.pad(p), button);
                }
                if let (Some(k), None) = (key, self.bout.as_ref()) {
                    self.menu(k);
                } else if key == Some(Key::Back) {
                    self.bout = None;
                }
            }
            el.set_control_flow(ControlFlow::Poll);
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossover_changes_only_the_music_gain() {
        let sounds = Sounds { dir: "audio".into(), j: serde_json::json!({"vs_bgm": [0], "bgm_of_chr": [0], "bgm": ["theme"]}) };
        let mut cross = sounds.crossover_music().unwrap();
        let original = sounds.music(0).unwrap();
        assert!((0.55 * cross.gain - 0.38).abs() < 1e-6);
        assert!((0.55 * original.gain - 0.92).abs() < 1e-6);
        cross.gain = original.gain;
        assert_eq!(cross, original);
    }

    #[test]
    fn ps2_shoulders_follow_the_default_game_layout_and_respect_remaps() {
        use crate::controls::{Command, PadButton::*, PadLayout};
        let mut layout = PadLayout::default();
        assert_eq!([L2, R2, L1, R1].map(|b| shoulder(&layout, b)), [1, 2, 4, 8]);
        layout.buttons.iter_mut().find(|(b, _)| *b == R1).unwrap().1 = Command::Buttons(2);
        assert_eq!(shoulder(&layout, R1), 0);
        assert_eq!(ps2(layout.pad(std::iter::once(R1), (0.0, 0.0)).0), 0x10);
    }

    #[test]
    fn the_pad_bits_are_the_ps2_drivers() {
        let p = kumite_sim::input::Pad { left: true, up: true, buttons: 1 | 8, ..Default::default() };
        // left + up, square (FREE) + circle (K)
        assert_eq!(ps2(p), 0x8000 | 0x1000 | 0x80 | 0x20);
    }
}
