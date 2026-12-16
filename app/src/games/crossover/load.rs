//! Resolve assets for a fighter or stage once. No hidden Tag or VF controller.
use super::*;

struct Loader<'a> {
    root: &'a Path,
    renderer: &'a Renderer,
    vf_stage: Option<&'a str>,
    floor: Option<Arc<kumite_sim::Floor>>,
    floor_y: f32,
    br3: bool,
    cage: bool,
    audio: bool,
}
impl Loader<'_> {
    fn player(&self, choice: &Choice, ai: bool) -> Result<(Fighter, Body, String)> {
        let renderer = self.renderer;
        let root = self.root;
        let title = choice.title;
        let dir = assets(root, title);
        let name = &choice.name;
        match title {
            Title::T3 | Title::Ttt => {
                let roster = Roster::load(&dir.join("gamedata"));
                let (i, c) = launch::fighter(&roster, name)?;
                let ch = roster.characters.get(i).context("fighter missing from roster")?;
                let model = *ch.costumes.get(c).context("fighter has no costume")?;
                let controller = Fighter::tekken(title, &kumite_assets::Assets::new(dir)?, model)?;
                let Fighter::Tekken(_, g) = &controller else { bail!("missing Tekken controller") };
                let body = skinned_character(renderer, &g.bodies[0].character, model, false);
                Ok((controller, Body::Tekken(Box::new(body)), ch.name.to_uppercase()))
            }
            Title::T4 => {
                let m: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("packs/t4/manifest.json"))?)?;
                let fighters: Vec<(usize, String)> = m["fighters"].as_array().into_iter().flatten().filter_map(|f| Some((f["id"].as_u64()? as usize, f["name"].as_str()?.to_string()))).collect();
                let (who, costume) = name.split_once(':').unwrap_or((name, "1"));
                let button: u8 = costume.parse().context("T4 costume button")?;
                ensure!((1..=4).contains(&button), "T4 costume button must be 1..4");
                let (id, full) = t4_named(&fighters, who).with_context(|| format!("no Tekken 4 fighter {who:?}"))?;
                let mut t = tekken::t4::T4Fight::load(&dir, [*id; 2], [button; 2], self.floor.clone(), Arc::new(vec![]))?;
                // Apply the same metre conversion to the controller and uploaded normals.
                t.crossover_calibrate();
                if ai {
                    t.set_cpu([true, false], kumite_sim::t4::cpu::Level { mode: 2, difficulty: 1, stage: 7 });
                }
                let body = skinned_character(renderer, &t.characters[0], usize::MAX, true);
                Ok((Fighter::Tekken4(Box::new(t)), Body::Tekken(Box::new(body)), full.to_uppercase()))
            }
            Title::Vf4 => {
                let m: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("packs/vf4/manifest.json"))?)?;
                let (name, costume) = name.split_once(':').unwrap_or((name, "1"));
                let costume = costume.parse::<usize>().context("VF4 costume number")?;
                let record =
                    m["fighters"].as_array().into_iter().flatten().find(|f| ["dir", "name"].iter().any(|k| f[*k].as_str().is_some_and(|s| norm(s) == norm(name)))).context("no such VF4 fighter")?;
                let code = record["dir"].as_str().context("missing VF4 fighter code")?;
                ensure!(costume > 0 && record["costumes"].get(costume - 1).is_some(), "no VF4 costume {costume} for {code}");
                let v = Virtua::load_costume(&dir, code, self.vf_stage, costume - 1)?;
                let body = vf4front::SoloBody::load(renderer, &v.setup)?;
                Ok((Fighter::Virtua(Box::new(v)), Body::Virtua(Box::new(body)), record["name"].as_str().unwrap_or(code).to_uppercase()))
            }
            Title::Br3 => {
                // VF4's arena light expects a material ambient share. Taking the full
                // ambient as a Tag model clips highlights on both BR3 forms.
                let look = if self.vf_stage.is_some() { [0., 5., AMBIENT_SHARE, 0.] } else { [0.; 4] };
                let (body, f) = br3::Body::load(renderer, &dir, name, self.cage, self.audio, look)?;
                let display = body.name.clone();
                Ok((Fighter::BloodyRoar(Box::new(f)), Body::Beast(Box::new(body)), display))
            }
            Title::Doa2 => {
                let doa2_root = dir;
                let (who, nn) = name.split_once(':').unwrap_or((name, "00"));
                let (fighter, prefix, chr, display) = *doa2play::ROSTER.iter().find(|r| norm(r.0) == norm(who) || norm(r.3) == norm(who)).with_context(|| format!("no DOA2 fighter {who}"))?;
                let nn: u8 = nn.parse().context("DOA2 costume number")?;
                let folder = format!("{prefix}{nn:02}");
                let setup = doa2::setup(&doa2_root, [&folder, &folder], "stage05").or_else(|_| -> Result<_> {
                    // (any stage: only the costume is read)
                    let m = doa2::manifest(&doa2_root)?;
                    let st = m["stages"][0].as_str().context("DOA2 pack has no stages")?.to_string();
                    doa2::setup(&doa2_root, [&folder, &folder], &st)
                })?;
                use kumite_game::dead_or_alive::doa2::action::crossover::Cross;
                let load = if self.br3 { Cross::load_for_br3 } else { Cross::load };
                let cross = load(&doa2_root, fighter, chr, nn, self.floor_y, ai)?;
                let ch = Arc::new(kumite_assets::Character::load(&setup.fighters[0])?);
                let mut bodies = doa2front::body(renderer, &ch);
                // her drop shadow as the VF4 fighters' (make_shadow_mesh 0x2b4d20): her opaque triangles on the floor,
                // on her first part (all her parts share one skin)
                if let (Some((_, m, _)), Some(opaque)) = (bodies.first_mut(), ch.indices.get(..ch.blend_from)) {
                    let v: Vec<_> = ch.vertices.iter().map(|v| SkinVertex { pos: v.pos, uv: v.uv, joints: v.joints, weights: v.weights, normal: v.normal, look: [0.0; 4] }).collect();
                    renderer.set_shadow(m, &v, opaque);
                }
                // her parts take the arena's ambient by VF4's share, not whole (DOA2's colour x (ambient + lights)):
                // the colour scale and highlight by the share, her own lights' colours divided by it (draw)
                for ((_, m, _), l) in bodies.iter().zip(&ch.part_lights) {
                    if l[10] != 6.0 {
                        let mut l = *l;
                        // (2..5 the colour scale, 5 its alpha, 6..9 the highlight's colour)
                        for i in [2, 3, 4, 6, 7, 8] {
                            l[i] *= AMBIENT_SHARE;
                        }
                        renderer.set_model_doa2(m, l);
                    }
                }
                let faces = doa2front::face_of(&setup.fighters[0], &bodies);
                let cloths = doa2front::cloths_of(&setup.fighters[0], &bodies);
                let chains = doa2front::chains_of(&setup.fighters[0]);

                let sounds = if self.audio { doa2play::Sounds::load(&doa2_root) } else { None };
                let controller = Fighter::Doa(Box::new(cross), ch.clone());
                let body = Doa2Body { ch, bodies, faces, cloths, chains, chains_on: false, sounds };
                Ok((controller, Body::Doa(Box::new(body)), display.into()))
            }
            Title::Br1 | Title::Br2 => {
                let (body, controller, name) = psx::Body::load(renderer, root, title, name)?;
                Ok((Fighter::Psx(Box::new(controller)), Body::Psx(Box::new(body)), name))
            }
        }
    }
}
pub(super) fn assets(root: &Path, title: Title) -> PathBuf {
    let p = root.join("packs").join(title.part().kind());
    if !cfg!(target_arch = "wasm32") && title == Title::T3 && !kumite_fs::exists(&p.join("assets/gamedata/roster.json")) && kumite_fs::exists(&root.join("gamedata/roster.json")) {
        return root.to_owned();
    }
    if matches!(title, Title::Br1 | Title::Br2 | Title::Br3) {
        p
    } else {
        p.join("assets")
    }
}
pub(super) fn installed(root: &Path, title: Title) -> bool {
    let dir = assets(root, title);
    match title {
        Title::T3 | Title::Ttt => kumite_fs::exists(&dir.join("gamedata/roster.json")),
        _ => kumite_fs::exists(&root.join("packs").join(title.part().kind()).join("manifest.json")),
    }
}
impl Runtime {
    pub(super) fn load(root: &Path, args: &[String], mut renderer: Renderer, window: Option<&Window>) -> Result<Self> {
        ensure!(arg(args, "--rules").is_none_or(|s| s == "crossover-v1"), "only --rules crossover-v1 is supported");
        ensure!(!args.iter().any(|s| ["--host", "--join"].contains(&s.as_str())), "use --online CODE or --net-local PORT --net-peer ADDRESS:PORT --net-player 0|1");
        let player = arg(args, "--player").unwrap_or_else(|| "ttt:paul".into());
        let opponent = arg(args, "--opponent").unwrap_or_else(|| "vf4:AKI".into());
        let br3 = [&player, &opponent].iter().any(|s| s.starts_with("br3:"));
        let doa_root = assets(root, Title::Doa2);
        let ttt_root = assets(root, Title::Ttt);
        let vf4_root = assets(root, Title::Vf4);
        let t4_root = assets(root, Title::T4);
        let requested = arg(args, "--stage").unwrap_or_else(|| {
            if !br3 && installed(root, Title::T4) {
                "t4:statue".into()
            } else if cage::night_rig_available(&doa_root) {
                "doa2:stage44".into()
            } else if kumite_fs::exists(&doa_root.join("models/stage/stage36.glb")) {
                "doa2:stage36".into()
            } else if installed(root, Title::Ttt) {
                "ttt:yoshimitsu-a".into()
            } else {
                "vf4:ARE".into()
            }
        });
        let lineup = Lineup::new(&player, &opponent, &requested)?;
        for part in lineup.packs() {
            let title = Title::from_part(part).context("missing game")?;
            ensure!(installed(root, title), "missing {} converted pack", part.kind());
        }
        let has = |title| lineup.players.iter().any(|p| p.title == title);
        let mut ai = [false; 2];
        if let Some(list) = arg(args, "--ai") {
            for s in list.split(',') {
                match s {
                    "1" => ai[0] = true,
                    "2" => ai[1] = true,
                    _ => bail!("--ai expects 1, 2, or 1,2"),
                }
            }
        }

        let title_id = lineup.stage.title;
        let stage_name = lineup.stage.name.as_str();
        let tag = kumite_assets::Assets { root: ttt_root.clone() };
        let sound = if has(Title::Ttt) || title_id == Title::Ttt { tekken::sound::SoundData::load(&tag).ok() } else { None };
        renderer.set_settings(kumite_render::RenderSettings { smooth_textures: true, ..Default::default() });
        let load_scene = |base: &Path, id: usize| {
            let gd = base.join("gamedata");
            SceneSource { assets: &kumite_assets::Assets { root: base.to_owned() }, tag: true, arcade_stages: false, stage_lights: &stage_lights(&gd), scene_lights: &scene_lights(&gd) }
                .stage_scene(&renderer, id)
        };

        let mut vf_code = None;
        let mut vf_arena = None;
        let mut spawn = None;
        let mut cage_number = None;
        let (scene, mut track, title) = match title_id {
            Title::Doa2 => {
                let number = match stage_name {
                    "36" | "stage36" => 36,
                    "38" | "stage38" => 38,
                    "44" | "stage44" => 44,
                    _ => bail!("DOA2 crossover stages are doa2:stage36, doa2:stage38 and doa2:stage44"),
                };
                cage_number = Some(number);
                (None, doa2play::Sounds::load(&doa_root).and_then(|s| s.crossover_music()), format!("DOA2 Stage {number}"))
            }
            Title::Vf4 => {
                let manifest: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&root.join("packs/vf4/manifest.json"))?)?;
                let name = stage_name;
                let record = manifest["stages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| s["code"].as_str().is_some_and(|c| norm(c) == norm(name)) || s["name"].as_str().is_some_and(|n| norm(n) == norm(name)))
                    .context("no such VF4 arena in the converted pack")?;
                let code = record["code"].as_str().context("VF4 stage code missing")?;

                vf_code = Some(code.to_owned());
                if !has(Title::Vf4) {
                    let stage_actor = manifest["fighters"][0]["dir"].as_str().context("missing VF4 arena data")?;
                    vf_arena = Some(Box::new(Virtua::load(&vf4_root, stage_actor, Some(code))?));
                }
                (None, None, record["name"].as_str().unwrap_or(code).to_owned())
            }
            Title::Ttt => {
                let stages: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&ttt_root.join("stages/index.json"))?)?;
                let stage = stages
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| s["name"].as_str().is_some_and(|n| norm(n) == norm(stage_name)) || s["id"].as_u64().is_some_and(|id| stage_name.parse::<u64>().ok() == Some(id)))
                    .context("no such TTT arena")?;
                let id = stage["id"].as_u64().context("TTT arena id missing")? as usize;
                let scene = load_scene(&ttt_root, id);
                ensure!(!scene.sky.is_empty() || !scene.statics.is_empty(), "TTT arena did not load");

                let track = sound.as_ref().and_then(|s| s.arena_music(id)).cloned();
                (Some(scene), track, stage["name"].as_str().unwrap_or(stage_name).to_string())
            }
            Title::T4 => {
                let arenas = ttt::t4_arenas(&t4_root);
                let (stage, title) = arenas
                    .iter()
                    .find(|(id, n)| norm(n) == norm(stage_name) || stage_name.parse::<usize>().ok().is_some_and(|k| k == *id || k + 200 == *id))
                    .cloned()
                    .context("no such Tekken 4 arena in the converted pack")?;
                let scene = load_scene(&t4_root, stage);
                ensure!(!scene.sky.is_empty() || !scene.statics.is_empty(), "Tekken 4 arena did not load");
                let entry = ttt::t4_entry(&t4_root, stage).context("missing arena metadata")?;
                if let Some(p) = ttt::t4_area(&t4_root, stage, entry["start"].as_u64().unwrap_or(0) as usize) {
                    spawn = Some([Vec3::new(p[0], 0.0, p[1]) / 1000.0, Vec3::new(p[2], 0.0, p[3]) / 1000.0]);
                }
                let track = ttt::t4_music(&t4_root, stage).map(|p| tekken::sound::Track::plain(&t4_root.join(p), true));

                (Some(scene), track, title)
            }
            _ => bail!("unsupported stage"),
        };
        let loader = Loader {
            root,
            renderer: &renderer,
            vf_stage: vf_code.as_deref(),
            floor: scene.as_ref().and_then(|s| s.floor.clone()),
            floor_y: vf_arena.as_ref().map_or(0., |v| v.setup.stage.floor_y),
            br3,
            cage: cage_number.is_some(),
            audio: !args.iter().any(|a| a == "--mute"),
        };
        let (f0, b0, n0) = loader.player(&lineup.players[0], ai[0]).context("loading player one")?;
        let (f1, b1, n1) = loader.player(&lineup.players[1], ai[1]).context("loading player two")?;
        let names = [n0, n1];
        let bodies = [b0, b1];
        let mut game = Match::new([f0, f1], vf_arena, vf_code.is_some());
        game.floor = loader.floor;
        game.walls = scene.as_ref().and_then(|s| s.walls.clone());
        if let Some(p) = spawn {
            game.spawn = p;
        }
        let doa_stage = cage_number.map(|n| cage::Arena::load(&renderer, &doa_root, &mut game, n)).transpose()?;
        let vf_stage = if let (Some(code), Some(v)) = (&vf_code, game.vf()) {
            track = vf4front::music(&vf4_root, code, v.setup.fighters[0].char_id);
            Some(vf4front::Arena::load(&renderer, &vf4_root, code, &v.setup, false)?)
        } else {
            None
        };
        game.round_frames = number(args, "--round-time", 60)?.clamp(1, 600) * 60;
        game.rounds = number(args, "--rounds", 2)?.clamp(1, 9);
        if let Some(s) = arg(args, "--positions") {
            let p = s.split(',').map(str::parse::<f32>).collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(p.len() == 4 && p.iter().all(|n| n.is_finite()), "--positions x1,z1,x2,z2 (metres)");
            game.spawn = [Vec3::new(p[0], game.spawn[0].y, p[1]), Vec3::new(p[2], game.spawn[1].y, p[3])];
        }
        let vf = game.vf().map(|v| &v.setup.stage);
        let mut positions = game.spawn;
        for p in &mut positions {
            if let Some(g) = &game.doa2_ground {
                p.y = g.height(p.x, p.z);
                ensure!(p.y.is_finite(), "invalid DOA2 ground");
            }
            if let Some(f) = &game.floor {
                p.y = f.under(*p * 1000.0, 0.0) / 1000.0;
            }
            if game.vf4_walls {
                ensure!(vf.context("VF4 stage missing")?.crossover_wall_position(Vec3::Y * p.y, *p, 0.35).distance(*p) < 0.001, "spawn lies outside the VF4 walls: {p:?}");
            }
            ensure!(game.walls.as_ref().is_none_or(|w| !w.blocked(*p * 1000.0)), "spawn lies outside the T4 walk grid: {p:?}");
        }
        game.spawn = positions;
        ensure!(game.spawn.iter().all(|&p| p.distance_squared(game.cage_position(p)) < 1e-8), "spawn lies outside the DOA2 boundary");
        game.reset_round();
        if !args.iter().any(|a| a == "--no-intros") {
            game.start_intros();
        }

        let ui = debug::EguiLayer::new(renderer.device(), renderer.overlay_format(), window);
        let (overlay, announcer) = overlay::Overlay::load(&ui.ctx, root, args, &names, br3)?;
        if let Some(music) = arg(args, "--music") {
            ensure!(music == "t3:jin", "currently supported music override: t3:jin");
            track = announcer.as_ref().and_then(|a| a.music(16)).cloned();
            ensure!(track.is_some(), "T3 Jin Arena music missing from HUD asset pack");
        }
        let vfx = tekken::vfx::Vfx::new(&kumite_assets::Assets { root: ttt_root.clone() });
        let effect_texture = effect_atlas(&renderer, &ttt_root.join("pictures/effects/atlas.png"), true).unwrap_or_else(|| renderer.texture(1, 1, &[0; 4]));
        let mut sparring = kumite_game::crossover::sparring::Sparring::default();
        if let Some(i) = game.seat(Title::Ttt)
            && ai[i]
            && br3
            && let Fighter::Tekken(_, t) = &game.fighters[i]
        {
            sparring.enable_tag_followups(tekken::ai_data(&tag)?, t.copy_seed);
        }
        let script = |i: usize| -> Result<Vec<Pad>> {
            let value = arg(args, if i == 0 { "--p1" } else { "--p2" }).unwrap_or_default();
            if value.is_empty() {
                return Ok(vec![]);
            }
            if game.fighters[i].tekken_buttons() {
                tekken::parse_script(&value)
            } else {
                action_script(&value, game.fighters[i].title())
            }
        };
        let scripts = [script(0)?, script(1)?];
        let mut audio = if args.iter().any(|a| a == "--mute") {
            None
        } else if args.iter().any(|a| a == "--shot" || a == "--video") {
            #[cfg(not(target_arch = "wasm32"))]
            {
                Some(audio::Audio::capture())
            }
            #[cfg(target_arch = "wasm32")]
            {
                None
            }
        } else {
            audio::Audio::new()
        };
        if let Some(a) = &mut audio {
            a.music(track.as_ref());
        }

        log::info!("crossover-v1: {} vs {} on {title}; spawn {:?}", names[0], names[1], game.spawn);
        let (se, sound_ids) = if !has(Title::Vf4) && vf_stage.is_none() {
            (Default::default(), Default::default())
        } else {
            let table = |name: &str| kumite_fs::read(&vf4_root.join(name)).with_context(|| format!("missing VF4 {name}, reconvert the VF4 pack"));
            (serde_json::from_slice(&table("audio/se.json")?)?, serde_json::from_slice(&table("gameplay/sounds.json")?)?)
        };
        let net = network::Network::load(args, root, &lineup, &game, ai)?;
        Ok(Self {
            net,
            scene,
            tag_sound: sound,
            effect_sheets: HashMap::new(),
            effect_root: ttt_root,
            game,
            bodies,
            doa_stage,
            vf_stage,

            renderer,
            ui,
            names,
            stage_name: title,
            ai,
            sparring,
            scripts,
            input_frame: 0,
            replay_start: None,
            audio,
            paused: false,
            sound_state: Default::default(),
            announcer,
            vf_root: vf4_root,
            se,
            sound_ids,
            overlay,
            vfx,
            effect_texture,
            eye: Vec3::new(0.0, 1.5, 4.5),
            effect_frames: 0,
            feet: Default::default(),
            grapple_camera_frames: [0; 2],
            preparation_frames: 0,
            sound_count: 0,
            voice_count: [0; 2],
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod stature;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
#[ignore = "needs European BR3, Tag, DOA2 and HUD packs in OPENKUMITE_ASSETS and a GPU"]
fn yoshimitsu_skin_follows_both_bakuryu_drives_and_replay() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").context("OPENKUMITE_ASSETS")?);
    // Keep the Tag inputs from the original reproduction. Changes to the
    // exhibition CPU should not decide which Beast Drives we exercise.
    let pad = include_str!("../../../tests/inputs/yoshimitsu-night-rig.txt");
    let args = ["--player", "br3:bakuryu", "--opponent", "ttt:yoshimitsu", "--stage", "doa2:stage44", "--ai", "1", "--p2", pad, "--rounds", "2"].map(String::from);
    let mut run = Runtime::load(&root, &args, Renderer::headless(320, 180)?, None)?;
    let mut drives = std::collections::BTreeSet::new();
    let mut replay_frames = 0;
    for frame in 0..8000 {
        run.step([Pad::default(); 2])?;
        let game = &run.game;
        if game.phase == CrossPhase::Over {
            break;
        }
        if game.grappling() == Some(0) {
            ensure!(game.pose_override[1].is_some(), "missing partner pose on frame {frame}");
            let (_, b) = game.beast().context("missing BR3 attacker")?;
            drives.insert(b.motion());
        }
        let Some(pose) = game.pose_override[1].as_deref() else { continue };
        replay_frames += usize::from(game.phase == CrossPhase::Replay);
        let Fighter::Tekken(_, g) = &game.fighters[1] else { bail!("missing Tag fighter") };
        let body = &g.bodies[0];
        assert!(pose.iter().all(|m| m.is_finite()), "invalid pose on frame {frame}");
        // On this costume the weighted sleeves and trousers have the same
        // parents and offsets as the arm and leg slots they must follow.
        assert!(!body.twins.is_empty());
        for &(copy, joint) in &body.twins {
            assert!(pose[copy].abs_diff_eq(pose[joint], 1e-4), "{} detached on frame {frame}", body.character.nodes[copy].name);
        }
    }
    assert!(drives.contains(&399) && drives.contains(&391), "observed motions {drives:?}");
    assert!(replay_frames > 0);
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
#[ignore = "needs all eight converted packs in OPENKUMITE_ASSETS and a GPU"]
fn all_games_throw_and_receive_in_both_seats() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").context("OPENKUMITE_ASSETS")?);
    let renderer = Renderer::headless(320, 180)?;
    let roster = [("t3:paul", 5), ("ttt:jin", 5), ("t4:hwoarang", 10), ("vf4:JDK", 3), ("doa2:kasumi", 3), ("br1:fox", 6), ("br2:yugo", 6), ("br3:jenny", 3)];
    let mut errors = vec![];
    for (n, &(a, pa)) in roster.iter().enumerate() {
        for &(b, pb) in &roster[n + 1..] {
            let loader = Loader { root: &root, renderer: &renderer, vf_stage: None, floor: None, floor_y: 0., br3: b.starts_with("br3"), cage: false, audio: false };
            let load = |id| -> Result<_> { Ok(loader.player(&Choice::parse(id)?, false)?.0) };
            let mut m = Match::new([load(a)?, load(b)?], None, false);
            m.spawn = [Vec3::new(-0.39, 0., 0.), Vec3::new(0.39, 0., 0.)];
            for attacker in 0..2 {
                let target = 1 - attacker;
                m.reset_round();
                m.phase = CrossPhase::Fight;
                m.throws = [0; 2];
                let mut first = None;
                let (mut frames, mut eyes, mut movement, mut turn) = (0, 0, 0f32, 0f32);
                let mut correction = None;
                for t in 0..440 {
                    let mut pads = [Pad::default(); 2];
                    if (6..9).contains(&t) {
                        pads[attacker].buttons = [pa, pb][attacker];
                    }
                    m.step_pads(pads);
                    if m.grappling() == Some(attacker) {
                        frames += 1;
                        let pose = m.pose_override[target].as_deref().context("missing partner skin")?;
                        ensure!(!pose.is_empty() && pose.iter().all(|p| p.is_finite()), "{a}/{b} corrupted pose");
                        let joints = m.presentation_joints(target);
                        if let Some(cam) = m.action_camera {
                            ensure!(cam.eye.is_finite() && cam.target.is_finite() && cam.eye.y > 0., "{a}/{b} camera");
                            let (p, eye) = *first.get_or_insert((joints, cam.eye));
                            movement = movement.max(joints[1].distance(p[1])).max(joints[2].distance(p[2]));
                            turn = turn.max(cam.eye.distance(eye));
                            eyes += 1;
                        }
                        if frames == 15 {
                            correction = Some(m.checkpoint());
                        }
                        if frames == 18
                            && let Some(s) = correction.take()
                        {
                            let expected = (m.action_camera, m.presentation_joints(target), m.views[target].health);
                            m.rewind(&s);
                            for _ in 0..3 {
                                m.step_pads([Pad::default(); 2]);
                            }
                            assert_eq!((m.action_camera, m.presentation_joints(target), m.views[target].health), expected, "rollback {a}/{b}");
                        }
                    }
                }
                let ok = m.throws[attacker] == 1
                    && m.views[target].health < 10000
                    && frames > 15
                    && eyes == frames
                    && movement > 0.1
                    && turn > 0.01
                    && m.grappling().is_none()
                    && m.action_camera.is_none()
                    && m.pose_override[target].is_none();
                if !ok {
                    errors.push(format!(
                        "{a}/{b} attacker {attacker} grabs {:?} health {} frames {frames} eyes {eyes} movement {movement} camera {turn} grip {:?}",
                        m.throws,
                        m.views[target].health,
                        m.grappling()
                    ));
                }
            }
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
#[ignore = "needs all eight converted packs in OPENKUMITE_ASSETS and a GPU"]
fn all_guest_legs_follow_a_ramp_without_changing_contacts() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").context("OPENKUMITE_ASSETS")?);
    let renderer = Renderer::headless(320, 180)?;
    let loader = Loader { root: &root, renderer: &renderer, vf_stage: None, floor: None, floor_y: 0., br3: false, cage: false, audio: false };
    let load = |id| -> Result<_> { Ok(loader.player(&Choice::parse(id)?, false)?.0) };
    let ramp = Arc::new(vec![Vec3::new(-4., -0.4, -4.), Vec3::new(4., 0.4, -4.), Vec3::new(0., 0., 4.)]);
    for (a, b) in [("t3:paul", "ttt:jin"), ("t4:hwoarang", "vf4:JDK"), ("doa2:kasumi", "br3:jenny"), ("br1:fox", "br2:yugo")] {
        let mut game = Match::new([load(a)?, load(b)?], None, false);
        if a == "t3:paul" {
            game.spawn = [Vec3::X * 1.26, Vec3::X * 2.74];
            game.reset_round();
            game.step_pads([Pad::default(); 2]);
            ensure!(game.views[0].forward.x > 0.9 && game.views[1].forward.x < -0.9, "off-centre round start facing");
            game.spawn = [Vec3::NEG_X * 0.8, Vec3::X * 0.8];
            game.reset_round();
        }
        game.phase = CrossPhase::Fight;
        for _ in 0..20 {
            game.step_pads([Pad::default(); 2]);
        }
        let mut feet = kumite_game::crossover::FootPlacement::default();
        let before = game.checksum(0);
        feet.update(&game, Some(&ramp));
        for (i, name) in [a, b].into_iter().enumerate() {
            let old = game.presentation_joints(i);
            let corrected = feet.joints(&game, i);
            ensure!(corrected.iter().all(|p| p.is_finite()), "{name} invalid ramp pose");
            let mut checked = 0;
            for j in [2, 3] {
                if old[j].y <= 0.25 && old[j].y <= old[2].y.min(old[3].y) + 0.025 {
                    let delta = corrected[j] - old[j];
                    ensure!((delta.y - 0.1 * old[j].x).abs() < 0.035, "{name} did not plant {j} {:?} -> {:?}", old[j], corrected[j]);
                    checked += 1;
                }
            }
            ensure!(checked > 0, "{name} no grounded feet at {:?}", &old[2..4]);
        }
        assert_eq!(game.checksum(0), before);
    }
    Ok(())
}
