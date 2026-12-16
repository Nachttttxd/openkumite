//! Owned-pack integration: OK_CROSSOVER_ROOT holds packs/ttt and packs/vf4.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use glam::Vec3;
use kumite_game::crossover::{Fighter, Match, Phase};
use kumite_game::dead_or_alive::doa2;
use kumite_game::tekken;
use kumite_game::virtua_fighter::vf4;
use kumite_game::virtua_fighter::vf4::fight::Buttons;
use kumite_sim::input::Pad;

trait Fixture {
    fn tag(&self) -> &tekken::Game;
    fn tag_mut(&mut self) -> &mut tekken::Game;
    fn use_t4(&mut self, t: tekken::t4::T4Fight);
    fn t4(&self) -> Option<&tekken::t4::T4Fight>;
    fn t4_mut(&mut self) -> Option<&mut tekken::t4::T4Fight>;
    fn kasumi(&self) -> &doa2::action::crossover::Cross;
}
impl Fixture for Match {
    fn tag(&self) -> &tekken::Game {
        let Fighter::Tekken(_, g) = &self.fighters[0] else { panic!("expected Tag") };
        g
    }
    fn tag_mut(&mut self) -> &mut tekken::Game {
        let Fighter::Tekken(_, g) = &mut self.fighters[0] else { panic!("expected Tag") };
        g
    }
    fn use_t4(&mut self, mut t: tekken::t4::T4Fight) {
        t.crossover_calibrate();
        self.replace(0, Fighter::Tekken4(Box::new(t)));
    }
    fn t4(&self) -> Option<&tekken::t4::T4Fight> {
        if let Fighter::Tekken4(t) = &self.fighters[0] {
            Some(t)
        } else {
            None
        }
    }
    fn t4_mut(&mut self) -> Option<&mut tekken::t4::T4Fight> {
        if let Fighter::Tekken4(t) = &mut self.fighters[0] {
            Some(t)
        } else {
            None
        }
    }
    fn kasumi(&self) -> &doa2::action::crossover::Cross {
        let Fighter::Doa(d, _) = &self.fighters[1] else { panic!("expected DOA2") };
        d
    }
}

fn pair(name: &str, opponent: &str, stage: Option<&str>) -> Match {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").expect("OK_CROSSOVER_ROOT"));
    let a = kumite_assets::Assets::new(root.join("packs/ttt/assets")).unwrap();
    let roster: serde_json::Value = a.gamedata("roster.json").unwrap();
    let model = roster["selections"]["entries"].as_array().unwrap().iter().find(|e| e["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)) && e["costume"] == 0).unwrap()["model_record"]
        .as_u64()
        .unwrap() as usize;
    match stage {
        Some(stage) => Match::load_vf4_stage(&a, model, &root.join("packs/vf4/assets"), opponent, stage).unwrap(),
        None => Match::load(&a, model, &root.join("packs/vf4/assets"), opponent).unwrap(),
    }
}

fn paul_akira() -> Match {
    pair("paul", "AKI", None)
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn original_fighters_exchange_hits_block_and_finish_rounds() {
    let mut m = paul_akira();
    m.spawn = [Vec3::new(-0.4, 0.0, 0.0), Vec3::new(0.4, 0.0, 0.0)];
    for attacker in 0..2 {
        for guarding in [false, true] {
            m.reset_round();
            m.phase = Phase::Fight;
            let before = m.hit_count;
            let blocks = m.blocked_count;
            for frame in 0..240 {
                let close = m.views[0].position.distance(m.views[1].position) > 0.85;
                let p1 = if attacker == 0 {
                    Pad { right: close, buttons: if !close && frame % 30 == 0 { 1 } else { 0 }, ..Default::default() }
                } else {
                    Pad { left: guarding, right: !guarding, ..Default::default() }
                };
                let p2 = if attacker == 1 { Buttons { left: close, p: !close && frame % 30 == 0, ..Default::default() } } else { Buttons { g: guarding, ..Default::default() } };
                m.step((p1, p2));
                assert!(m.views.iter().all(|v| v.position.is_finite()));
            }
            eprintln!("attacker {attacker}, guard {guarding}: hits {:?}, blocks {:?}, health {:?}", m.hit_count, m.blocked_count, m.views.each_ref().map(|v| v.health));
            if guarding {
                assert!(m.blocked_count[attacker] > blocks[attacker], "native guard blocks cross-game strike");
            } else {
                assert!(m.hit_count[attacker] > before[attacker], "native strike hits other rig");
                assert!(m.views[1 - attacker].health < 10000);
            }
        }
    }
    // A jab against Tekken's neutral stance can be auto-guarded, independently
    // of holding back. Walking forward exposes the defender in the test above.
    m.reset_round();
    m.phase = Phase::Fight;
    let blocked = m.blocked_count[1];
    for frame in 0..120 {
        m.step((Pad::default(), Buttons { p: frame % 30 == 0, ..Default::default() }));
    }
    assert!(m.blocked_count[1] > blocked);
    assert_eq!(m.views[0].health, 10000);

    // Real strikes must reach K.O. and stop damaging during the finish phase.
    m.reset_round();
    m.phase = Phase::Fight;
    m.rounds = 1;
    for frame in 0..2400 {
        // Use the same jab approach as the sparring controller. Paul's
        // push spheres can stop Akira's walk with the roots 1.13 m apart.
        let far = m.views[0].position.distance(m.views[1].position) > 1.25;
        m.step((Pad { right: true, ..Default::default() }, Buttons { left: far, p: !far && frame % 30 == 0, ..Default::default() }));
        if m.phase != Phase::Fight {
            break;
        }
    }
    assert_eq!(m.phase, Phase::Ko);
    assert_eq!(m.views[0].health, 0);
    assert_eq!(m.winner, Some(1));
    let hits = m.hit_count;
    for _ in 0..1500 {
        m.step((Pad { buttons: 1, ..Default::default() }, Buttons { p: true, ..Default::default() }));
        if m.phase == Phase::Over {
            break;
        }
    }
    assert_eq!(m.phase, Phase::Over);
    assert_eq!(m.hit_count, hits);

    // Both drivers must respect a small closed walk grid, including knockback.
    m.walls = Some(std::sync::Arc::new(kumite_sim::Walls { origin: [-2.0, -2.0], cell: 0.25, size: [16, 16], rows: vec![vec![0; 2]; 16], segments: vec![] }));
    m.rematch();
    m.phase = Phase::Fight;
    for _ in 0..600 {
        m.step((Pad { left: true, ..Default::default() }, Buttons { right: true, ..Default::default() }));
        assert!(
            m.views.iter().all(|v| !m.walls.as_ref().unwrap().blocked(v.position * 1000.0)),
            "escaped at frame {}: {:?}, contacts {:?}",
            m.frame,
            m.views.each_ref().map(|v| v.position),
            m.wall_contacts
        );
    }
    assert!(m.wall_contacts.iter().all(|&n| n > 0), "both drivers reached a wall: {:?}", m.wall_contacts);
    m.walls = None;
    m.round_frames = 1;
    m.rounds = 1;
    m.rematch();
    m.phase = Phase::Fight;
    m.vf_mut().unwrap().fight.f[0].hp = 100;
    m.step((Pad::default(), Buttons::default()));
    assert_eq!(m.winner, Some(0));
    assert_eq!(m.wins, [1, 0]);
    for _ in 0..1500 {
        m.step((Pad::default(), Buttons::default()));
        if m.phase == Phase::Over {
            break;
        }
    }
    assert_eq!(m.phase, Phase::Over);
    m.rematch();
    assert_eq!(m.wins, [0, 0]);
    assert_eq!(m.views.each_ref().map(|v| v.health), [10000, 10000]);
}

/// Profile heights are anatomical standing heights, not the top of a crouched
/// fighting stance or Paul's alpha hair cards. See docs/crossover.md for sources.
#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn original_heights_share_one_metre_scale() {
    use glam::Mat4;
    let mut m = paul_akira();
    let paul = &m.tag().bodies[0].character;
    let bounds = |ys: Vec<f32>| ys.into_iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| (lo.min(y), hi.max(y)));
    let (sole, crown) = bounds(paul.indices[..paul.blend_from].iter().map(|&i| paul.vertices[i as usize].pos[1]).collect());
    let paul_height = crown - sole;
    let (_, hair) = bounds(paul.vertices.iter().map(|v| v.pos[1]).collect());
    let paul_hair_height = hair - sole;
    let vf = kumite_assets::vf4::Model::from_glb(&std::fs::read(&m.vf().unwrap().setup.fighters[0].model).unwrap()).unwrap();
    let (sole, _) = bounds(vf.parts.iter().flat_map(|p| p.vertices.iter().map(|v| v.pos[1])).collect());
    let (_, crown) = bounds(vf.parts.iter().filter(|p| p.name == "o_face").flat_map(|p| p.vertices.iter().map(|v| v.pos[1])).collect());
    let akira_height = crown - sole;
    assert!((paul_height - 1.87).abs() < 0.005, "Paul standing body: {paul_height} m");
    assert!((akira_height - 1.80).abs() < 0.005, "Akira standing body: {akira_height} m");
    assert!((paul_height / akira_height - 187.0 / 180.0).abs() < 0.003);
    assert!(paul_hair_height > paul_height + 0.08, "do not use Paul's hair silhouette as anatomical height");
    eprintln!("standing body heights: Paul {paul_height:.6} m, Akira {akira_height:.6} m; ratio {:.6}", paul_height / akira_height);

    // The live match must retain the bind model's metre scale through poses,
    // movement and reactions instead of resizing either animation skeleton.
    m.phase = Phase::Fight;
    for frame in 0..180 {
        m.step((Pad { right: true, buttons: u8::from(frame % 30 == 0), ..Default::default() }, Buttons { left: true, p: frame % 29 == 0, ..Default::default() }));
        let c = &m.tag().bodies[0].character;
        let (pose, place) = m.tag().pose(0);
        for name in ["head", "thigh_A", "shin_A", "foot_A"] {
            let j = c.joints.iter().position(|&n| c.nodes[n].name == name).unwrap();
            let skin = place * pose[c.joints[j]] * c.inverse_bind[j];
            // TTT's 4096-unit fixed-point rotation rows accumulate small length
            // errors down the leg chain; allow 0.5%, not a body-size multiplier.
            assert!((skin.to_scale_rotation_translation().0 - Vec3::ONE).abs().max_element() < 0.005, "Paul {name} changed scale at {frame}: {:?}", skin.to_scale_rotation_translation().0);
        }
        let pose = m.vf().unwrap().setup.pose(0, &m.vf().unwrap().fight.f[0]);
        for name in ["j_kubi", "j_momo_l", "j_sune_l", "k_asi_l"] {
            let j = m.vf().unwrap().setup.fighters[0].joints.iter().position(|j| j.name == name).unwrap();
            let skin = pose[j] * Mat4::from_cols_array(&m.vf().unwrap().setup.fighters[0].joints[j].inv_bind);
            assert!((skin.to_scale_rotation_translation().0 - Vec3::ONE).length() < 0.001, "Akira {name} changed scale at {frame}: {:?}", skin.to_scale_rotation_translation().0);
        }
    }
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn special_commands_resolve_on_both_sides() {
    use kumite_game::crossover::sparring::{AKIRA, PAUL};
    let mut m = paul_akira();
    let expected = [
        ["motion_1700", "motion_1294", "motion_1247", "motion_0905", "motion_0678", "motion_0821"],
        ["AKI_TA_PU_KOBOKU", "AKI_TA_PU_JYOUHO", "AKI_SY_KI_FUZIN", "AKI_TA_KN_ZAN", "AKI_PU_FUKKO", "AKI_TA_PU_JAB2HATI"],
    ];
    for swapped in [false, true] {
        let sign = if swapped { -1.0 } else { 1.0 };
        m.spawn = [Vec3::new(-0.45 * sign, 0.0, 0.0), Vec3::new(0.45 * sign, 0.0, 0.0)];
        for (seat, techniques) in [PAUL, AKIRA].iter().enumerate() {
            for (t, expected) in techniques.iter().filter(|t| !matches!(t.command, "1+3" | "2+4" | "P+G")).zip(expected[seat]) {
                m.reset_round();
                m.attacks_seen = Default::default();
                m.phase = Phase::Fight;
                let right = (seat == 0) != swapped;
                for frame in 0..t.frames() + 110 {
                    m.screen_right = Vec3::X;
                    let input = t.input(frame, right);
                    let pads = if seat == 0 { (input.0, Buttons::default()) } else { (Pad { left: swapped, right: !swapped, ..Default::default() }, input.1) };
                    m.step(pads);
                }
                eprintln!("seat {seat} swapped {swapped} {}: {:?}", t.command, m.attacks_seen[seat]);
                assert!(m.attacks_seen[seat].contains(expected), "{} must resolve to {expected}", t.command);
            }
        }
    }
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn exhibition_uses_varied_native_attacks() {
    use kumite_game::crossover::sparring::Sparring;
    let mut m = paul_akira();
    // Start outside striking distance to exercise approaches as well as close attacks.
    m.spawn[0].x = -1.4;
    m.spawn[1].x = 1.4;
    m.reset_round();
    let mut ai = Sparring::default();
    let mut was_down = [false; 2];
    let mut recovered = [false; 2];
    let mut knocked_down = [false; 2];
    for _ in 0..3600 {
        let pads = ai.step(&m);
        m.step(pads);
        for k in 0..2 {
            if m.phase == Phase::Ready {
                was_down[k] = false;
            } else {
                was_down[k] |= m.views[k].down;
                knocked_down[k] |= m.views[k].down && m.views[k].health > 0;
                // A rising animation can briefly be airborne between lying
                // and standing, so retain the observation across those frames.
                recovered[k] |= m.phase == Phase::Fight && was_down[k] && !m.views[k].down && !m.views[k].air && m.views[k].health > 0;
            }
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("exhibition: {:?}, hits {:?}, wins {:?}, attacks {:?}, throws {:?}, knocked {knocked_down:?}, recovered {recovered:?}", m.phase, m.hit_count, m.wins, m.attacks_seen, m.throws);
    assert!(m.attacks_seen.iter().all(|v| v.len() >= 3), "both fighters use varied strikes alongside throws");
    assert!(m.hit_count.iter().all(|&n| n >= 3));
    assert!((0..2).all(|k| !knocked_down[k] || recovered[k]), "a knocked-down CPU gets up while alive");
    assert!(m.wins.iter().sum::<u32>() >= 1, "the varied attacks finish a round");
    assert!(m.attacks_seen[0].contains("motion_1700"));
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn jin_jacky_aquarium() {
    use kumite_game::crossover::sparring::{Sparring, JACKY, JIN};
    let mut m = pair("jin", "JAK", Some("SUI"));
    for v in &m.views {
        assert!((v.position.y - 4.0).abs() < 0.001, "both roots stand on Aquarium's 4 m floor, once: {:?}", v.position);
    }
    let expected = [
        ["motion_1615", "motion_1276", "motion_1243", "motion_0968", "motion_0694", "motion_1553"],
        ["JAC_TA_PU_MCHOP", "JAC_TA_KN_UPPER", "JAC_TA_KI_LOW", "SEK_SKI_02", "JAC_TA_PU_CHOPING", "JAC_KI_HIZA_L_B"],
    ];
    for swapped in [false, true] {
        let sign = if swapped { -1.0 } else { 1.0 };
        for (seat, techniques) in [JIN, JACKY].iter().enumerate() {
            for (t, expected) in techniques.iter().filter(|t| !matches!(t.command, "1+3" | "2+4" | "P+G")).zip(expected[seat]) {
                m.spawn = [Vec3::new(-0.45 * sign, 4.0, 0.0), Vec3::new(0.45 * sign, 4.0, 0.0)];
                m.reset_round();
                m.phase = Phase::Fight;
                m.attacks_seen = Default::default();
                for frame in 0..t.frames() + 110 {
                    m.screen_right = Vec3::X;
                    let input = t.input(frame, (seat == 0) != swapped);
                    m.step(if seat == 0 { (input.0, Buttons::default()) } else { (Pad { left: swapped, right: !swapped, ..Default::default() }, input.1) });
                }
                assert!(m.attacks_seen[seat].contains(expected), "seat {seat}, swapped {swapped}, {} => {:?}; expected {expected}", t.command, m.attacks_seen[seat]);
            }
        }
    }
    m.spawn = [Vec3::new(-0.8, 4.0, 0.0), Vec3::new(0.8, 4.0, 0.0)];
    m.rematch();
    m.phase = Phase::Fight;
    for _ in 0..900 {
        m.step((Pad { left: true, ..Default::default() }, Buttons { right: true, ..Default::default() }));
        for v in &m.views {
            assert!(v.position.x.abs() <= 4.651 && v.position.z.abs() <= 4.651, "escaped Aquarium: {:?}", v.position);
        }
    }
    assert!(m.wall_contacts.iter().all(|&n| n > 0));
    m.rematch();
    m.attacks_seen = Default::default();
    m.hit_count = [0; 2];
    let mut ai = Sparring::default();
    for _ in 0..12000 {
        let pads = ai.step(&m);
        m.step(pads);
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("Jin / Jacky: {:?} {:?}, attacks {:?}", m.wins, m.hit_count, m.attacks_seen);
    assert!(m.hit_count.iter().all(|&n| n >= 3));
    assert!(m.attacks_seen.iter().all(|s| s.len() >= 4));
    assert_eq!(m.phase, Phase::Over);
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn native_launch_lands_and_allows_getup() {
    use kumite_game::crossover::sparring::{JACKY, JIN};
    let mut m = pair("jin", "JAK", Some("SUI"));
    for (seat, profile) in [JIN, JACKY].iter().enumerate() {
        for t in *profile {
            m.spawn = [Vec3::new(-0.4, 4.0, 0.0), Vec3::new(0.4, 4.0, 0.0)];
            m.reset_round();
            m.phase = Phase::Fight;
            let mut seen = std::collections::BTreeSet::new();
            let mut air = [0; 2];
            let mut down = [0; 2];
            for frame in 0..240 {
                let p = t.input(frame, seat == 0);
                m.step(if seat == 0 { (p.0, Buttons::default()) } else { (Pad { right: true, ..Default::default() }, p.1) });
                for i in 0..2 {
                    air[i] += u32::from(m.views[i].air);
                    down[i] += u32::from(m.views[i].down);
                }
                for h in &m.hits {
                    eprintln!("{} CONTACT blocked={} counter={} kd={}", t.command, h.blocked, h.counter, h.attack.knockdown);
                }
                if let Some(a) = &m.views[seat].attack
                    && seen.insert(a.name.clone())
                {
                    eprintln!("{} motion={} kd={} reaction={:?}", t.command, a.name, a.knockdown, m.tag().fight.fighters[0].current_move(&m.tag().fight.data).reaction);
                }
            }
            eprintln!("{} air={air:?} down={down:?}", t.command);
            if seat == 0 && t.command == "f,n,d,d/f+2" {
                assert!(air[1] > 10 && down[1] > 5, "Jacky must launch and land");
                for _ in 0..180 {
                    m.step((Pad::default(), Buttons { g: true, ..Default::default() }));
                }
                assert!(!m.views[1].air && !m.views[1].down, "native VF4 get-up must finish");
            }
            if seat == 1 && t.command == "P,P,K" {
                assert!(air[0] > 10, "native Tekken reaction must launch Jin");
            }
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn t4_hwoarang_goh_native_controllers_and_finish() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    let mut ai = Sparring::default();
    let mut replay = false;
    let mut result = false;
    for _ in 0..14000 {
        let pads = ai.step(&m);
        m.step(pads);
        replay |= m.phase == Phase::Replay;
        result |= m.phase == Phase::Result;
        assert!(m.views.iter().all(|v| v.position.is_finite()));
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("T4 Hwo / Goh: {:?}, hits {:?}, air {:?}, down {:?}, attacks {:?}", m.wins, m.hit_count, m.air_frames, m.down_frames, m.attacks_seen);
    assert!(m.hit_count.iter().all(|&n| n >= 3));
    assert!(m.attacks_seen.iter().all(|s| s.len() >= 3));
    assert_eq!(m.phase, Phase::Over);
    assert!(replay && result);

    // Both native victory paths must actually leave the fighting stance.
    for winner in 0..2 {
        m.reset_round();
        m.rounds = 1;
        m.wins = [0; 2];
        m.wins[winner] = 1;
        m.winner = Some(winner);
        m.phase = Phase::Ko;
        m.clock = 0;
        for _ in 0..900 {
            m.step(Default::default());
            if m.phase == Phase::Result && m.result_focus() == Some(winner) {
                break;
            }
        }
        assert_eq!(m.phase, Phase::Result);
        if winner == 0 {
            let t = m.t4().unwrap();
            assert_ne!(t.fight.p[0].mv, t.lists[0].stance());
            let victory = t.fight.p[0].mv;
            for _ in 0..700 {
                m.step(Default::default());
                if m.phase == Phase::Over {
                    break;
                }
            }
            assert_eq!(m.t4().unwrap().fight.p[0].mv, victory, "hold the native victory's final frame");
        } else {
            assert_eq!(m.vf().unwrap().fight.f[0].state, vf4::fight::State::Win);
            assert!(m.vf().unwrap().fight.f[0].mot.name.contains("SYORI"), "{}", m.vf().unwrap().fight.f[0].mot.name);
        }
    }
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn jin_and_jacky_celebrate_with_their_native_motions() {
    let mut m = pair("jin", "JAK", Some("SUI"));
    for winner in 0..2 {
        m.reset_round();
        m.rounds = 1;
        m.wins = [0; 2];
        m.wins[winner] = 1;
        m.winner = Some(winner);
        m.phase = Phase::Ko;
        m.clock = 0;
        for _ in 0..900 {
            m.step(Default::default());
            if m.phase == Phase::Result && m.result_focus() == Some(winner) {
                break;
            }
        }
        assert_eq!(m.phase, Phase::Result);
        let start = if winner == 0 { m.tag().fight.fighters[0].frame } else { m.vf().unwrap().fight.f[0].mot.f as u32 };
        if winner == 0 {
            let f = &m.tag().fight.fighters[0];
            assert!(m.tag().rounds.as_ref().unwrap().win_poses.contains(&f.alias));
        } else {
            assert_eq!(m.vf().unwrap().fight.f[0].state, vf4::fight::State::Win);
        }
        for _ in 0..20 {
            m.step(Default::default());
        }
        let end = if winner == 0 { m.tag().fight.fighters[0].frame } else { m.vf().unwrap().fight.f[0].mot.f as u32 };
        assert!(end > start, "victory animation must advance");
    }
}

#[test]
#[ignore = "requires converted T4 pack; run with OK_CROSSOVER_ROOT"]
fn t4_crossover_preserves_native_command_timing() {
    use kumite_game::crossover::sparring::HWOARANG;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut game = tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap();
    game.crossover_reset(Vec3::new(-5.0, 0.0, 0.0), 0x4000);
    let h = game.fight.p[1].hips;
    game.fight.p[1].shift([5000.0 - h[0], -h[2]]);
    let l = [&*game.lists[0], &*game.lists[1]];
    for command in HWOARANG {
        let mut original = game.fight.clone();
        let mut mixed = game.fight.clone();
        for frame in 0..180 {
            let other = original.p[1].crossover_view(l[1], 0.0);
            let pad = command.input(frame, true).0;
            mixed.crossover_step(l[0], l[1], pad, &other, Vec3::X);
            original.step(l, [kumite_sim::t4::pad_bits(pad, true), 0]);
            assert_eq!((mixed.p[0].mv, mixed.p[0].frame), (original.p[0].mv, original.p[0].frame), "{} at {frame}", command.command);
            assert!((mixed.p[0].hips[0] - original.p[0].hips[0]).abs() < 1.0, "root drift {} at {frame}", command.command);
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn t4_nina_sarah_on_a_raised_vf4_arena() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("nina", "SAR", Some("ARE"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [5, 5], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    assert_eq!(m.spawn[0].y, 4.0);
    // The calibrated model converts metres to T4 units and back. Allow
    // one representable step at the VF4 floor, including on ARM.
    let floor = m.spawn[0].y;
    let y = m.t4().unwrap().crossover_position().y;
    assert!((floor.next_down()..=floor.next_up()).contains(&y), "T4 model at {y} must stand on the VF4 floor at {floor}");
    let mut ai = Sparring::default();
    let mut poses = std::collections::VecDeque::new();
    let mut replay_checked = 0;
    for _ in 0..16000 {
        let before = m.phase;
        let pads = ai.step(&m);
        m.step(pads);
        assert!(m.views.iter().all(|v| v.position.is_finite()));
        let pose = m.t4().unwrap().crossover_pose(0);
        if before == Phase::Replay && m.phase == Phase::Replay {
            assert!(poses.contains(&(pose.clone(), m.action_camera)), "replay must restore the exact costume attachment pose");
            replay_checked += 1;
        } else if matches!(before, Phase::Fight | Phase::Ko) {
            if poses.len() == 300 {
                poses.pop_front();
            }
            poses.push_back((pose, m.action_camera));
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("Nina / Sarah throws {:?}, CPU {:?}", m.throws, ai.decisions());
    eprintln!("Nina / Sarah frame {} {:?} hits {:?} air {:?} down {:?} attacks {:?}", m.frame, m.wins, m.hit_count, m.air_frames, m.down_frames, m.attacks_seen);
    assert!(m.hit_count.iter().all(|&n| n >= 3));
    assert!(m.attacks_seen.iter().all(|s| s.len() >= 3));
    assert_eq!(m.phase, Phase::Over);
    assert!(replay_checked > 100);
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn goh_nonlaunching_hits_do_not_float_a_grounded_hwoarang() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    let mut ai = Sparring::default();
    let mut check = None;
    let mut checked = 0;
    for _ in 0..14000 {
        let pads = ai.step(&m);
        m.step(pads);
        if let Some(name) = check.take() {
            assert!(!m.views[0].air, "Goh {name} has no native knockdown: must not invoke T4's counter-window float");
            checked += 1;
        }
        if !m.views[0].air && m.views[0].health > 0 {
            check = m.hits.iter().find(|h| h.attacker == 1 && !h.blocked && !h.attack.knockdown).map(|h| h.attack.name.clone());
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    assert!(checked > 2);
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn t4_random_attack_damage_and_ko_voices_reach_capture() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    for (name, id, vf) in [("nina", 5, "SAR"), ("hwoarang", 6, "JDK")] {
        let mut m = pair(name, vf, None);
        m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [id, id], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
        m.reset_round();
        let mut ai = Sparring::default();
        let mut voices = std::collections::BTreeSet::new();
        let mut count = 0;
        for _ in 0..14000 {
            let pads = ai.step(&m);
            m.step(pads);
            if matches!(m.phase, Phase::Fight | Phase::Ko | Phase::Result) {
                for s in &m.t4().unwrap().sounds {
                    if s.voice == Some(41) {
                        assert!(s.file.is_file(), "{}", s.file.display());
                        voices.insert(s.file.clone());
                        count += 1;
                    }
                }
            }
            if m.phase == Phase::Over {
                break;
            }
        }
        eprintln!("{name}: {count} voice events, {} different clips; throws {:?}", voices.len(), m.throws);
        assert!(count >= 3 && voices.len() >= 3, "native random lines must be audible for {name}");
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn vf4_stage_ringouts_work_for_both_games_and_preserve_health() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    for t4 in [false, true] {
        for (stage, x, z, out) in [("NOH", 8.3, 0.0, true), ("NYC", 6.3, 5.2, true), ("NYC", 5.8, 1.0, false), ("ARE", 4.8, 0.0, false)] {
            let mut m = pair("hwoarang", "JDK", Some(stage));
            if t4 {
                m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
            }
            for loser in 0..2 {
                let floor = m.vf().unwrap().setup.stage.floor_y;
                m.spawn[loser] = Vec3::new(x, floor, z);
                m.spawn[1 - loser] = Vec3::new(x - 1.5, floor, z);
                m.reset_round();
                m.phase = Phase::Fight;
                m.wins = [0; 2];
                for _ in 0..10 {
                    m.step((Pad::default(), Buttons::default()));
                }
                assert_eq!(m.ring_out, out.then_some(loser), "T4 {t4} {stage} seat {loser}: {:?}", m.views.each_ref().map(|v| v.position));
                if out {
                    assert_eq!(m.winner, Some(1 - loser));
                    assert_eq!(m.wins[1 - loser], 1);
                    assert_eq!(m.phase, Phase::Ko);
                    assert!(m.views[loser].health > 0, "ring-out must not erase remaining health");
                    for _ in 0..65 {
                        m.step((Pad::default(), Buttons::default()));
                    }
                    let lowest = m.views[loser].hurt.iter().map(|b| b.to.y - b.radius).fold(f32::INFINITY, f32::min);
                    eprintln!(
                        "{stage} T4 {t4} loser {loser}: root {:?}, low {lowest}, VF {} {}/{}",
                        m.views[loser].position,
                        m.vf().unwrap().fight.f[0].mot.name,
                        m.vf().unwrap().fight.f[0].mot.f,
                        m.vf().unwrap().fight.f[0].mot.len
                    );
                    assert!(lowest < floor - 0.1, "T4 {t4} {stage} seat {loser}: loser must fall below the ring, {:?}, phase {:?}", m.views[loser].position, m.phase);
                    m.reset_round();
                    assert_eq!(m.ring_out, None);
                } else {
                    assert_eq!(m.phase, Phase::Fight);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires converted TTT and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn shared_fence_panels_break_locally_and_reset_each_round() {
    use kumite_sim::crossover::Sweep;
    let mut m = pair("hwoarang", "JDK", Some("ROM"));
    let body = [Sweep { from: Vec3::new(5.7, 4.5, 1.0), to: Vec3::new(6.0, 4.5, 1.0), radius: 0.25 }];
    let (push, broken) = {
        let v = m.vf_mut().unwrap();
        v.fight.crossover_external_walls(&v.setup, &body, false)
    };
    assert!(push.length() > 0.0);
    assert!(!broken);
    let (push, broken) = {
        let v = m.vf_mut().unwrap();
        v.fight.crossover_external_walls(&v.setup, &body, true)
    };
    assert!(push.length() > 0.0, "first break rebounds inside");
    assert!(broken);
    assert!(m.vf().unwrap().fight.fence_broken(Vec3::new(6.0, 0.0, 1.0)));
    assert!(!m.vf().unwrap().fight.fence_broken(Vec3::new(6.0, 0.0, -1.0)));
    assert_eq!(
        {
            let v = m.vf_mut().unwrap();
            v.fight.crossover_external_walls(&v.setup, &body, false)
        }
        .0,
        Vec3::ZERO
    );
    m.reset_round();
    assert!(!m.vf().unwrap().fight.fence_broken(Vec3::new(6.0, 0.0, 1.0)));
    // A body passing above a low rail must not hit an infinite invisible wall.
    let high = [Sweep { from: Vec3::new(5.7, 7.0, 1.0), to: Vec3::new(6.1, 7.0, 1.0), radius: 0.25 }];
    assert_eq!(
        {
            let v = m.vf_mut().unwrap();
            v.fight.crossover_external_walls(&v.setup, &high, false)
        }
        .0,
        Vec3::ZERO
    );
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn goh_knockdown_breaks_the_mixed_match_fence() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", Some("ROM"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.spawn = [Vec3::new(5.65, 4.0, 1.0), Vec3::new(4.65, 4.0, 1.0)];
    m.reset_round();
    m.phase = Phase::Fight;
    for t in 0..150 {
        let p = match t {
            0..3 => Buttons { left: true, p: true, k: true, ..Default::default() },
            6..9 => Buttons { p: true, ..Default::default() },
            _ => Buttons::default(),
        };
        m.step((Pad { right: t < 38, ..Default::default() }, p));
        for hit in &m.hits {
            eprintln!("frame {t} {} kd {} blocked {}", hit.attack.name, hit.attack.knockdown, hit.blocked);
        }
    }
    eprintln!("positions {:?}, ring {:?}, attacks {:?}", m.views.each_ref().map(|v| v.position), m.ring_out, m.attacks_seen);
    assert!(m.vf().unwrap().fight.fence_broken(Vec3::new(6.0, 0.0, 1.0)), "Goh's native follow-up must break the rail");
    assert_eq!(m.ring_out, None, "the first fence break rebounds inside");
    for _ in 0..240 {
        m.step((Pad { left: true, ..Default::default() }, Buttons::default()));
        if m.ring_out.is_some() {
            break;
        }
    }
    assert_eq!(m.ring_out, Some(0), "the recovered fighter can walk through the broken panel");
    assert_eq!(m.winner, Some(1));
    assert!(m.views[0].health > 0);
    for _ in 0..1500 {
        m.step((Pad::default(), Buttons::default()));
        if m.phase == Phase::Ready {
            break;
        }
    }
    assert_eq!(m.phase, Phase::Ready);
    assert!(!m.vf().unwrap().fight.fence_broken(Vec3::new(6.0, 0.0, 1.0)));
    assert_eq!(m.ring_out, None);
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn native_grapples_connect_and_recover_across_games() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    for (name, id, vf) in [("hwoarang", Some(6), "JDK"), ("nina", Some(5), "SAR"), ("jin", None, "JAK")] {
        let mut m = pair(name, vf, None);
        if let Some(id) = id {
            m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [id, id], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
        }
        m.spawn = [Vec3::new(-0.45, 0.0, 0.0), Vec3::new(0.45, 0.0, 0.0)];
        for attacker in 0..2 {
            m.reset_round();
            m.phase = Phase::Fight;
            m.throws = [0; 2];
            for t in 0..500 {
                let p = Pad {
                    buttons: if attacker == 0 && t < 3 {
                        if id.is_some() {
                            10
                        } else {
                            5
                        }
                    } else {
                        0
                    },
                    ..Default::default()
                };
                let v = Buttons { p: attacker == 1 && t < 3, g: attacker == 1 && t < 3, ..Default::default() };
                m.step((p, v));
                if let Some(pose) = &m.pose_override[1 - attacker] {
                    assert!(!pose.is_empty());
                    let unit = if attacker == 1 { m.t4().map_or(1.0, |t| 0.001 * t.crossover_scale()) } else { 1.0 };
                    for bone in pose {
                        assert!(bone.is_finite(), "{name}/{vf}: invalid partner palette");
                        let scale = bone.to_scale_rotation_translation().0;
                        assert!((scale - Vec3::splat(unit)).length() < unit * 0.001, "foreign mesh scale changed: {scale:?}");
                    }
                }
                if attacker == 1
                    && m.grappling().is_some()
                    && m.hits.is_empty()
                    && let Some(t4) = m.t4()
                {
                    assert!(t4.sounds.is_empty(), "paused Tekken controller must not replay stale audio");
                }
            }
            assert_eq!(m.throws[attacker], 1, "{name}/{vf} seat {attacker}");
            assert!(m.views[1 - attacker].health < 10000, "throw damage at its native impact");
            assert_eq!(m.grappling(), None, "both fighters recover after the pair");
            let mut rose = false;
            for _ in 0..180 {
                m.step((Pad { up: true, ..Default::default() }, Buttons { g: true, ..Default::default() }));
                rose |= !m.views[1 - attacker].down && !m.views[1 - attacker].air;
            }
            assert!(rose, "{name}/{vf} P{attacker}: victim must accept its own native get-up input");
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn crossover_grabs_whiff_escape_and_respect_arena_edges() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", Some("NOH"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    for attacker in 0..2 {
        // Native standing grabs must miss an out-of-reach opponent.
        m.spawn = [Vec3::new(-2.0, 4.0, 0.0), Vec3::new(2.0, 4.0, 0.0)];
        m.reset_round();
        m.phase = Phase::Fight;
        m.throws = [0; 2];
        for t in 0..180 {
            m.step((Pad { buttons: if attacker == 0 && t < 3 { 10 } else { 0 }, ..Default::default() }, Buttons { p: attacker == 1 && t < 3, g: attacker == 1 && t < 3, ..Default::default() }));
        }
        assert_eq!(m.throws, [0; 2]);
        assert_eq!(m.views.each_ref().map(|v| v.health), [10000; 2]);
    }
    // The foreign player's 1+3 reaches VF4's native neutral P+G escape window.
    m.spawn = [Vec3::new(-0.45, 4.0, 0.0), Vec3::new(0.45, 4.0, 0.0)];
    m.reset_round();
    m.phase = Phase::Fight;
    m.throws = [0; 2];
    for t in 0..300 {
        let escape = m.grappling() == Some(1) && (2.0..4.0).contains(&m.vf().unwrap().fight.f[1].mot.f);
        m.step((Pad { buttons: if escape { 5 } else { 0 }, ..Default::default() }, Buttons { p: t < 3, g: t < 3, ..Default::default() }));
    }
    assert_eq!(m.throws, [0, 1]);
    assert_eq!(m.views[0].health, 10000, "native escape cancels pending throw damage");
    assert_eq!(m.grappling(), None);
    // Both native paired controllers remain live at an open edge. A throw's
    // low body outside the platform must end the round, without waiting forever.
    let mut outs = 0;
    for attacker in 0..2 {
        for z in [-7.2, 7.2] {
            m.spawn = [Vec3::new(-0.45, 4.0, z), Vec3::new(0.45, 4.0, z)];
            m.reset_round();
            m.phase = Phase::Fight;
            m.throws = [0; 2];
            for t in 0..400 {
                m.step((Pad { buttons: if attacker == 0 && t < 3 { 10 } else { 0 }, ..Default::default() }, Buttons { p: attacker == 1 && t < 3, g: attacker == 1 && t < 3, ..Default::default() }));
                if m.ring_out.is_some() {
                    assert!(m.throws[attacker] > 0, "ring-out must follow a connected throw");
                    outs += 1;
                    assert!(m.views.iter().all(|v| v.health > 0));
                    break;
                }
            }
            assert_eq!(m.grappling(), None, "paired edge action must release");
        }
    }
    assert!(outs > 0, "edge throws must allow ring-out");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn time_up_plays_defeat_then_victory_and_keeps_draws_animated() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", Some("ARE"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    for winner in [Some(0), Some(1), None] {
        m.reset_round();
        m.wins = [0; 2];
        m.rounds = 1;
        m.phase = Phase::Fight;
        m.clock = 1;
        if winner == Some(0) {
            m.vf_mut().unwrap().fight.f[0].hp -= 10;
        }
        if winner == Some(1) {
            m.t4_mut().unwrap().fight.p[0].health -= 10;
        }
        m.step(Default::default());
        assert_eq!(m.phase, Phase::Ko);
        assert_eq!(m.winner, winner);
        assert_eq!(m.announcement(), tekken::bout::Announcement::TimeUp);
        let health = m.views.each_ref().map(|v| v.health);
        let mut loser = false;
        let mut victory = false;
        let mut camera = std::collections::BTreeSet::new();
        let mut draw_poses = std::collections::BTreeSet::new();
        for _ in 0..1200 {
            m.step(Default::default());
            assert_ne!(m.phase, Phase::Replay, "time up has no KO replay");
            if m.phase == Phase::Result {
                assert!(m.pose_override.iter().all(Option::is_none));
                assert_eq!(m.grappling(), None);
                assert_eq!(m.views.each_ref().map(|v| v.health), health);
                if let Some(w) = winner {
                    loser |= m.result_focus() == Some(1 - w);
                    victory |= m.result_focus() == Some(w);
                    if let Some(v) = &m.result_camera {
                        let (eye, _, _) = tekken::view_camera(v);
                        assert!(eye.y > 4.25, "time-up camera must stay above the raised floor: {eye:?}");
                        camera.insert((v.eye, v.pitch, v.yaw));
                        if w == 0 {
                            assert!(m.vf().unwrap().fight.f[0].mot.name.ends_with("_MAKE"));
                        }
                    }
                } else {
                    assert_eq!(m.result_focus(), None);
                    assert!(m.result_camera.is_none());
                    draw_poses.insert((m.t4().unwrap().fight.p[0].frame, m.vf().unwrap().fight.f[0].mot.f as u32));
                }
            }
            if matches!(m.phase, Phase::Over | Phase::Ready) {
                break;
            }
        }
        if let Some(w) = winner {
            assert!(loser && victory);
            assert!(camera.len() > 10);
            assert_eq!(m.phase, Phase::Over);
            assert_eq!(m.wins[w], 1);
        } else {
            assert!(draw_poses.len() > 60, "both native idle animations must advance on a draw");
            assert_eq!(m.phase, Phase::Ready);
            assert_eq!(m.wins, [0; 2]);
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs; run with OK_CROSSOVER_ROOT"]
fn goh_throw_partner_tracks_authored_skeleton() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    // Goh's costumes have different joint orders. The old adapter decoded the
    // partner palette as costume 1, reading a thigh helper as the pelvis.
    let slot = |seat: usize, name: &str| m.vf().unwrap().setup.fighters[seat].joints.iter().position(|j| j.name == name).unwrap();
    let hip = slot(1, "k_kosi");
    assert_ne!(slot(0, "k_kosi"), hip);
    let head = slot(1, "j_kubi");
    let target = &m.t4().unwrap().characters[0].nodes;
    let target_hip = target.iter().position(|j| j.name == "bone_012").unwrap();
    let target_head = target.iter().position(|j| j.name == "bone_003").unwrap();
    for side in [-1.0, 1.0] {
        m.spawn = [Vec3::new(side * 0.45, 0.0, 0.0), Vec3::new(-side * 0.45, 0.0, 0.0)];
        m.reset_round();
        m.phase = Phase::Fight;
        let mut checked = 0;
        for t in 0..240 {
            m.step((Pad::default(), Buttons { p: (30..33).contains(&t), g: (30..33).contains(&t), ..Default::default() }));
            if m.grappling() == Some(1) {
                let pose = m.pose_override[0].as_ref().unwrap();
                let source = m.vf().unwrap().setup.pose(1, &m.vf().unwrap().fight.f[1]);
                let a = source[hip].w_axis.truncate();
                let b = pose[target_hip].w_axis.truncate();
                assert!(a.distance(b) < 0.0001, "grip anchor drift at {t}: {a:?} -> {b:?}");
                let up = (source[head].w_axis.truncate() - a).normalize();
                let mapped = (pose[target_head].w_axis.truncate() - b).normalize();
                assert!(up.dot(mapped) > 0.98, "victim torso inverted at {t}: {up:?} -> {mapped:?}");
                checked += 1;
            }
        }
        assert!(checked > 100, "must check the grip, roll, landing and recovery");
        assert_eq!(m.grappling(), None);
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs with entrance cameras"]
fn entrances_animate_before_clock_inputs_and_contacts() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    for (name, id, vf) in [("hwoarang", Some(6), "JDK"), ("nina", Some(5), "SAR"), ("jin", None, "JAK")] {
        let mut m = pair(name, vf, None);
        if let Some(id) = id {
            m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [id, id], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
        }
        m.reset_round();
        let ready = m.views.each_ref().map(|v| v.position);
        m.start_intros();
        let mut counts = [0; 2];
        let mut first = [None; 2];
        let mut camera_motion = [0.0f32; 2];
        for _ in 0..1800 {
            let Some(seat) = m.intro_focus() else { break };
            counts[seat] += 1;
            let eye = if seat == 1 {
                let f = &m.vf().unwrap().fight.f[0];
                assert!(f.mot.name.contains("TOJYO"), "{vf}: {}", f.mot.name);
                let info = m.vf().unwrap().setup.info(0, &f.mot.name).unwrap();
                m.vf()
                    .unwrap()
                    .setup
                    .cameras
                    .intro(m.vf().unwrap().setup.fighters[0].char_id, info.id, f.mot.f, m.vf().unwrap().setup.model_transform(0, f), f.mot.mirror)
                    .expect("authored VF4 entrance camera")
                    .0
            } else if let Some(t) = m.t4() {
                t.crossover_camera().0
            } else {
                assert!(m.tag().fight.fighters[0].yaw.abs() < 0.01, "the entrance must not turn to track the hidden opponent");
                tekken::view_camera(&m.tag().camera.view).0
            };
            assert!(eye.is_finite());
            let start = first[seat].get_or_insert(eye);
            camera_motion[seat] = camera_motion[seat].max(eye.distance(*start));
            m.step((Pad { buttons: 15, right: true, ..Default::default() }, Buttons { p: true, k: true, g: true, left: true, ..Default::default() }));
            assert_eq!(m.clock, m.round_frames, "entrances must not consume fight time");
            assert_eq!(m.views.each_ref().map(|v| v.health), [10000; 2]);
            assert!(m.hits.is_empty());
            assert_eq!(m.throws, [0; 2]);
        }
        eprintln!("{name}/{vf} entrance frames {counts:?}, camera movement {camera_motion:?}");
        assert!(counts.iter().all(|n| (60..900).contains(n)));
        assert!(camera_motion.iter().all(|d| *d > 0.02), "entrance cameras must move");
        assert_eq!(m.phase, Phase::Ready);
        assert!(m.views[0].position.distance(ready[0]) < 0.01);
        assert!(m.views[1].position.distance(ready[1]) < 0.01);
        let native_pose = |m: &Match| m.t4().map_or_else(|| m.tag().pose(0).0, |t| t.pose(0).0);
        let first_tekken = native_pose(&m);
        let first_vf = m.vf().unwrap().setup.pose(0, &m.vf().unwrap().fight.f[0]);
        let mut animated = [false; 2];
        let mut preparation = 0;
        while m.phase == Phase::Ready && preparation < 901 {
            m.step((Pad { buttons: 15, right: true, ..Default::default() }, Buttons { p: true, k: true, g: true, left: true, ..Default::default() }));
            animated[0] |= native_pose(&m) != first_tekken;
            animated[1] |= m.vf().unwrap().setup.pose(0, &m.vf().unwrap().fight.f[0]) != first_vf;
            assert_eq!(m.clock, m.round_frames);
            assert_eq!(m.views.each_ref().map(|v| v.health), [10000; 2]);
            assert!(m.hits.is_empty() && m.throws == [0; 2]);
            preparation += 1;
        }
        eprintln!("{name}/{vf} preparation {preparation} frames, animated {animated:?}");
        assert!((100..901).contains(&preparation));
        if id.is_some() {
            assert_eq!(preparation, 151);
        }
        assert_eq!(animated, [true; 2], "both fighters must prepare while the controls and clock wait");
        assert_eq!(m.phase, Phase::Fight);
        assert_eq!(m.clock, m.round_frames);
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn hwoarang_contacts_goh_from_behind() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    let mut throw_motions = [std::collections::BTreeSet::new(), std::collections::BTreeSet::new()];
    for side in [-1.0, 1.0] {
        for gap in [0.75, 0.9, 1.1] {
            for back in [false, true] {
                for buttons in [1, 10] {
                    m.spawn = [Vec3::new(-side * gap * 0.5, 0.0, 0.0), Vec3::new(side * gap * 0.5, 0.0, 0.0)];
                    m.reset_round();
                    m.phase = Phase::Fight;
                    m.throws = [0; 2];
                    m.hit_count = [0; 2];
                    m.blocked_count = [0; 2];
                    if back {
                        m.vf_mut().unwrap().fight.f[0].yaw += std::f32::consts::PI;
                    }
                    let mut rear_impacts = 0;
                    for frame in 0..210 {
                        let before = m.vf().unwrap().fight.f[0].yaw;
                        m.step((Pad { buttons: if (30..33).contains(&frame) { buttons } else { 0 }, ..Default::default() }, Buttons::default()));
                        if m.grappling() == Some(0) {
                            let t = m.t4().unwrap();
                            throw_motions[usize::from(back)].insert(t.lists[0].motion_of(t.fight.p[0].mv));
                        }
                        if back && buttons == 1 && !m.hits.is_empty() {
                            assert!(m.hits.iter().all(|h| !h.blocked));
                            assert!((m.vf().unwrap().fight.f[0].yaw - before).cos() > 0.98, "rear impact must not spin Goh 180 degrees");
                            rear_impacts += 1;
                        }
                    }
                    assert!(m.views[1].health < 10000, "side={side} gap={gap} back={back} command={buttons}");
                    if buttons == 10 {
                        assert_eq!(m.throws[0], 1);
                    } else {
                        assert!(m.hit_count[0] > 0);
                        if back {
                            assert!(rear_impacts > 0);
                        }
                    }
                }
            }
        }
    }
    eprintln!("front/rear native throw motions: {throw_motions:?}");
    assert_ne!(throw_motions[0], throw_motions[1], "native rear-throw selection must see the victim's actual side");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn crossover_cpu_turns_and_fights_with_deliberate_defense() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    m.phase = Phase::Fight;
    m.vf_mut().unwrap().fight.f[0].yaw += std::f32::consts::PI;
    // Let native pose/facing observations catch up, without auto-facing edits.
    for _ in 0..5 {
        m.step(Default::default());
    }
    assert!(m.vf().unwrap().fight.f[0].back_turned);
    let mut ai = Sparring::default();
    let mut turned = false;
    let mut turn_motion = false;
    for _ in 0..120 {
        let input = ai.step(&m);
        m.step((Pad::default(), input.1));
        turned |= !m.vf().unwrap().fight.f[0].back_turned;
        turn_motion |= m.vf().unwrap().fight.f[0].mot.name == "VFX_TA_DTURN";
    }
    assert!(turned, "CPU must turn through native pad input before fighting");
    assert!(turn_motion, "CPU must use the authored turn-around animation");
    assert!(ai.decisions()[1].turns > 0);
    for _ in 0..14000 {
        let input = ai.step(&m);
        m.step(input);
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("CPU {:?}, hits {:?}, blocks {:?}, throws {:?}, moves {:?}", ai.decisions(), m.hit_count, m.blocked_count, m.throws, m.attacks_seen);
    assert_eq!(m.phase, Phase::Over);
    assert!(m.hit_count.iter().all(|n| *n >= 3));
    assert!(m.attacks_seen.iter().all(|moves| moves.len() >= 3));
    assert!(ai.decisions().iter().all(|d| d.guards > 0 && d.punishes > 0 && d.lows > 0));
    assert!(m.blocked_count.iter().sum::<u32>() > 0);
}

#[test]
#[ignore = "requires converted packs with VF4 throw cameras"]
fn grapples_use_source_cameras_and_release_back_to_the_fight() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    for (name, id, vf, source) in [("hwoarang", Some(6), "JDK", 1), ("hwoarang", Some(6), "JDK", 0), ("nina", Some(5), "SAR", 1), ("nina", Some(5), "SAR", 0), ("jin", None, "JAK", 0)] {
        let mut m = pair(name, vf, Some("ARE"));
        if let Some(id) = id {
            m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [id, id], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
        }
        m.spawn = [Vec3::new(-0.45, 4.0, 0.0), Vec3::new(0.45, 4.0, 0.0)];
        m.reset_round();
        m.phase = Phase::Fight;
        let mut first = None;
        let mut frames = 0;
        let mut travel = 0.0f32;
        for frame in 0..330 {
            let press = (30..33).contains(&frame);
            m.step((
                Pad {
                    buttons: if source == 0 && press {
                        if id.is_some() {
                            10
                        } else {
                            5
                        }
                    } else {
                        0
                    },
                    ..Default::default()
                },
                Buttons { p: source == 1 && press, g: source == 1 && press, ..Default::default() },
            ));
            if let Some(c) = m.action_camera {
                assert!(c.eye.is_finite() && c.target.is_finite());
                if source == 0 && id.is_some() && m.grappling().is_some() {
                    assert!(c.eye.distance(m.t4().unwrap().crossover_camera().0) < 0.001, "the native camera already includes the raised arena floor");
                }
                if source == 0 && id.is_none() && m.grappling().is_some() {
                    let (eye, forward, _) = tekken::view_camera(&m.tag().camera.view);
                    assert!(c.target.distance(eye + forward + Vec3::Y * 4.0) < 0.001, "TTT camera anchors are local to the raised floor");
                }
                assert!(c.eye.y >= 4.2 && c.eye.distance(c.target) > 0.1);
                assert!((0.05..2.5).contains(&c.fov));
                let start = first.get_or_insert(c.eye);
                travel = travel.max(start.distance(c.eye));
                frames += 1;
            }
        }
        eprintln!("{name}/{vf} thrower {source} camera {frames} frames, travel {travel}");
        assert_eq!(m.throws[source], 1);
        assert!(frames > 40 && travel > 0.05);
        assert!(m.action_camera.is_none(), "source camera must release after recovery");
    }
}

#[test]
#[ignore = "requires converted packs with VF4 throw cameras"]
fn authored_vf4_grapple_camera_tracks_the_receiving_role() {
    let mut m = pair("jin", "JDK", Some("ARE"));
    m.spawn = [Vec3::new(-0.45, 4.0, 0.0), Vec3::new(0.45, 4.0, 0.0)];
    m.reset_round();
    m.phase = Phase::Fight;
    for frame in 0..42 {
        m.step((Pad::default(), Buttons { p: (30..33).contains(&frame), g: (30..33).contains(&frame), ..Default::default() }));
    }
    assert_eq!(m.grappling(), Some(1));
    // The same native motion request used for the PS2 camera capture. This
    // exercises event dispatch and the victim anchor, not only curve sampling.
    assert!({
        let v = m.vf_mut().unwrap();
        v.fight.start(&v.setup, 0, "JD_BACK_NA")
    });
    let mut authored = 0;
    let mut picked = None;
    for _ in 0..220 {
        m.step((Pad::default(), Buttons::default()));
        let victim = &m.vf().unwrap().fight.f[1];
        let frame = (victim.mot.f - 1.0).max(0.0);
        if victim.mot.name != "JD_BACK_YA" || !(15.0..130.0).contains(&frame) || m.grappling().is_none() {
            continue;
        }
        let shot = m.action_camera.expect("authored throw shot");
        let index = (54..=55)
            .find(|&index| {
                let (eye, target, roll, fov) = m.vf().unwrap().setup.cameras.grapple(index, frame, m.vf().unwrap().setup.model_transform(1, victim), victim.mot.mirror, 4.0).unwrap();
                shot.eye.distance(eye) < 0.0001 && shot.target.distance(target) < 0.0001 && (shot.roll - roll).abs() < 0.0001 && (shot.fov - fov.to_radians()).abs() < 0.0001
            })
            .expect("must use the native receiving-role curve");
        assert_eq!(*picked.get_or_insert(index), index, "screen-side camera choice must remain fixed while bodies cross");
        authored += 1;
    }
    assert!(authored > 80);
    assert!(m.action_camera.is_none());
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn t4_grapple_camera_follows_a_displaced_pair() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut reference = Vec::new();
    for offset in [Vec3::ZERO, Vec3::new(4.0, 0.0, 3.0)] {
        let mut m = pair("hwoarang", "JDK", None);
        m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
        m.spawn = [Vec3::new(-0.45, 0.0, 0.0), Vec3::new(0.45, 0.0, 0.0)];
        m.reset_round();
        m.phase = Phase::Fight;
        let mut shots = Vec::new();
        for frame in 0..180 {
            if frame == 20 {
                let scale = m.t4().unwrap().crossover_scale();
                m.t4_mut().unwrap().fight.p[0].crossover_shift([offset.x * 1000.0 / scale, offset.z * 1000.0 / scale]);
                m.vf_mut().unwrap().fight.crossover_shift(offset);
            }
            m.step((Pad { buttons: if (30..33).contains(&frame) { 10 } else { 0 }, ..Default::default() }, Buttons::default()));
            if m.grappling().is_some() {
                let shot = m.action_camera.unwrap();
                shots.push((shot.eye - offset, shot.target - offset));
            }
        }
        assert!(shots.len() > 80);
        if offset == Vec3::ZERO {
            reference = shots;
        } else {
            assert_eq!(shots.len(), reference.len());
            for (i, ((eye, target), (e, t))) in shots.iter().zip(&reference).enumerate() {
                assert!(eye.distance(*e) < 0.05 && target.distance(*t) < 0.05, "stale throw camera at frame {i}: {eye:?} / {target:?}, expected {e:?} / {t:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn hwoarang_forearm_skin_follows_his_elbows_during_goh_throws() {
    use kumite_game::crossover::sparring::GOH;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.spawn = [Vec3::new(-0.45, 0.0, 0.0), Vec3::new(0.45, 0.0, 0.0)];
    let nodes = &m.t4().unwrap().characters[0].nodes;
    let bone = |id| nodes.iter().position(|n| n.name == format!("bone_{id:03}")).unwrap();
    let arms = [(bone(37), bone(6)), (bone(43), bone(10))];
    for command in ["P+G", "4P+G", "3P+G"] {
        m.reset_round();
        m.phase = Phase::Fight;
        let technique = GOH.iter().find(|t| t.command == command).unwrap();
        let mut frames = 0;
        let mut worst = 1.0_f32;
        for frame in 0..330 {
            m.step((Pad::default(), technique.input(frame, false).1));
            if m.grappling() != Some(1) {
                continue;
            }
            let pose = m.pose_override[0].as_ref().unwrap();
            for (skin, elbow) in arms {
                // Both forearm skin frames must point along the bent forearm,
                // even though they are siblings of the elbow in T4's rig.
                let alignment = pose[skin].x_axis.truncate().normalize().dot(pose[elbow].x_axis.truncate().normalize());
                worst = worst.min(alignment);
                assert!(pose[skin].w_axis.distance(pose[elbow].w_axis) < 0.001, "forearm skin detached from elbow");
            }
            frames += 1;
        }
        eprintln!("Goh {command}: {frames} paired frames, worst forearm alignment {worst}");
        assert!(frames > 30);
        assert!(worst > 0.999, "T4 forearm skin must follow the animated elbow, not the upper arm's bind pose");
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn hwoarang_kick_strings_and_goh_throws_use_native_commands() {
    use kumite_game::crossover::sparring::{GOH, HWOARANG};
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut t4 = tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap();
    t4.crossover_reset(Vec3::ZERO, 0x4000);
    let other = kumite_sim::crossover::View { position: Vec3::new(5.0, 0.0, 0.0), forward: -Vec3::X, health: 10000, ..Default::default() };
    for (command, expected) in [("3,3,3,3", &[265, 427, 429, 430][..]), ("4,4,4,3", &[266, 469, 473, 440][..]), ("d+3,4", &[302, 478][..])] {
        let technique = HWOARANG.iter().find(|t| t.command == command).unwrap();
        let mut fight = t4.fight.clone();
        let mut moves = std::collections::BTreeSet::new();
        for frame in 0..180 {
            fight.crossover_step(&t4.lists[0], &t4.lists[1], technique.input(frame, true).0, &other, Vec3::X);
            moves.insert(fight.p[0].mv);
        }
        eprintln!("Hwoarang {command}: {moves:?}");
        assert!(expected.iter().all(|m| moves.contains(m)), "{command} must execute the whole native string");
    }
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(t4);
    m.spawn = [Vec3::new(-0.45, 0.0, 0.0), Vec3::new(0.45, 0.0, 0.0)];
    let mut throws = std::collections::BTreeSet::new();
    for command in ["P+G", "4P+G", "3P+G"] {
        let technique = GOH.iter().find(|t| t.command == command).unwrap();
        m.reset_round();
        m.phase = Phase::Fight;
        let before = m.throws[1];
        for frame in 0..330 {
            m.step((Pad::default(), technique.input(frame, false).1));
            if m.grappling() == Some(1) {
                throws.insert(m.vf().unwrap().fight.f[0].mot.name.clone());
            }
        }
        eprintln!("Goh {command}: {:?}", throws);
        assert!(m.throws[1] > before, "{command} must link a real native grapple");
    }
    assert!(throws.len() >= 3, "the commands must produce distinct throws");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn exhibition_goh_grapples_and_hwoarang_chains_kicks() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    // Give Goh room to approach before the first kick string.
    m.spawn[0].x = -1.4;
    m.spawn[1].x = 1.4;
    m.reset_round();
    let mut ai = Sparring::default();
    for _ in 0..14000 {
        let pads = ai.step(&m);
        m.step(pads);
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("Style match: {:?}, throws {:?}, attacks {:?}", ai.decisions(), m.throws, m.attacks_seen);
    assert_eq!(m.phase, Phase::Over);
    assert!(m.throws[1] >= 3, "Goh should land multiple grapples over the match");
    assert!(ai.decisions()[0].kick_strings >= 3, "Hwoarang should favour kick combinations");
    let list = &m.t4().unwrap().lists[0];
    let continuations = [427, 429, 430, 469, 473, 440, 478].iter().filter(|&&id| m.attacks_seen[0].contains(&format!("t4_{:04x}", list.motion_of(id)))).count();
    assert!(continuations >= 2, "follow-up kicks must actually play, not just be requested");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn goh_finishing_punch_collapses_hwoarang_without_lifting_his_hips() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.reset_round();
    m.phase = Phase::Fight;
    let punch = kumite_game::crossover::sparring::GOH.iter().find(|t| t.command == "P,P").unwrap();
    let attack = (0..60)
        .find_map(|frame| {
            m.step((Pad::default(), punch.input(frame, false).1));
            m.views[1].attack.clone().or_else(|| m.hits.iter().find(|h| h.attacker == 1).map(|h| h.attack.clone()))
        })
        .expect("Goh's native punch");
    assert!(!attack.knockdown && !attack.counter_knockdown, "use a grounded punch, not a launcher");
    let t4 = tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap();
    let list = &t4.lists[0];
    let other = kumite_sim::crossover::View { position: Vec3::new(0.8, 0.0, 0.0), forward: -Vec3::X, health: 10000, ..Default::default() };
    for counter in [false, true] {
        let mut fight = t4.fight.clone();
        for _ in 0..12 {
            fight.crossover_step(list, list, Pad::default(), &other, Vec3::X);
        }
        let start = fight.p[0].hips[1];
        fight.p[0].health = 1;
        let mut attack = attack.clone();
        if counter {
            attack.damage = attack.counter_damage;
            attack.knockdown = attack.counter_knockdown;
        }
        let hit = kumite_sim::crossover::Contact { attacker: 1, point: Vec3::ZERO, blocked: false, counter, attack };
        fight.p[0].crossover_hit(list, &hit);
        let (mut highest, mut lowest) = (start, start);
        let mut moves = Vec::new();
        for _ in 0..150 {
            fight.crossover_step(list, list, Pad::default(), &other, Vec3::X);
            highest = highest.max(fight.p[0].hips[1]);
            lowest = lowest.min(fight.p[0].hips[1]);
            if moves.last() != Some(&fight.p[0].mv) {
                moves.push(fight.p[0].mv);
            }
        }
        eprintln!("Goh finishing punch counter={counter}: hips {start} -> peak {highest}, low {lowest}; moves {moves:?}");
        assert_eq!(fight.p[0].health, 0);
        assert!(highest <= start + 80.0, "a horizontal finishing punch must not lift the hips: {highest} vs {start}");
        assert!(lowest < 300.0 && fight.p[0].mv != list.stance(), "native KO collapse must end on the floor");
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn vf4_impulses_limit_tekken_push_without_changing_damage_or_launch_height() {
    use kumite_game::crossover::sparring::GOH;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    let t4 = tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap();
    let list = &t4.lists[0];
    let mut checked = 0;
    let mut reduced = 0;
    for technique in GOH.iter().filter(|t| t.command != "P+G") {
        m.reset_round();
        m.phase = Phase::Fight;
        let mut attack = None;
        for frame in 0..100 {
            m.step((Pad::default(), technique.input(frame, false).1));
            if let Some(a) = m.views[1].attack.clone() {
                attack = Some(a);
                break;
            }
            if let Some(h) = m.hits.iter().find(|h| h.attacker == 1) {
                attack = Some(h.attack.clone());
                break;
            }
        }
        let Some(attack) = attack else { continue };
        for (blocked, counter) in [(false, false), (false, true), (true, false)] {
            let mut attack = attack.clone();
            if counter {
                attack.knockdown = attack.counter_knockdown;
                attack.damage = attack.counter_damage;
            }
            let hit = kumite_sim::crossover::Contact { attacker: 1, point: Vec3::ZERO, blocked, counter, attack };
            let mut old = hit.clone();
            old.attack.impulses = None;
            let mut native = t4.fight.clone();
            let mut balanced = native.clone();
            native.p[0].crossover_hit(list, &old);
            balanced.p[0].crossover_hit(list, &hit);
            let start = balanced.p[0].root;
            let other = kumite_sim::crossover::View { position: Vec3::new(0.8, 0.0, 0.0), forward: -Vec3::X, health: 10000, ..Default::default() };
            let mut distances = [0.0_f32; 2];
            let mut heights = [0.0_f32; 2];
            for _ in 0..120 {
                for (i, fight) in [&mut native, &mut balanced].iter_mut().enumerate() {
                    fight.crossover_step(list, list, Pad::default(), &other, Vec3::X);
                    let p = &fight.p[0];
                    distances[i] = distances[i].max(((p.root[0] - start[0]).powi(2) + (p.root[1] - start[1]).powi(2)).sqrt());
                    heights[i] = heights[i].max(p.hips[1]);
                }
            }
            eprintln!("Goh {} guard={blocked} counter={counter}: push {distances:?} mm, height {heights:?}", technique.command);
            assert_eq!(native.p[0].health, balanced.p[0].health);
            assert!((heights[0] - heights[1]).abs() < 0.01, "horizontal balance must preserve launch height");
            assert!(distances[1] <= distances[0] + 0.5, "never increase the native reaction's force");
            if distances[0] > distances[1] + 100.0 {
                reduced += 1;
            }
            let original = m.tag().fight.clone();
            let mut tag_dist = [0.0_f32; 2];
            let mut tag_height = [0.0_f32; 2];
            for (i, contact) in [&old, &hit].iter().enumerate() {
                m.tag_mut().fight = original.clone();
                let start = m.tag().fight.fighters[0].position;
                m.tag_mut().fight.crossover_hit(contact, other.position);
                for _ in 0..120 {
                    m.tag_mut().crossover_step(Pad::default(), &other);
                    let f = &m.tag().fight.fighters[0];
                    tag_dist[i] = tag_dist[i].max((f.position - start).with_y(0.0).length());
                    tag_height[i] = tag_height[i].max(f.root().y);
                }
            }
            assert!(tag_dist[1] <= tag_dist[0] + 1.0, "TTT must not be pushed further: {tag_dist:?}");
            assert!((tag_height[0] - tag_height[1]).abs() < 0.1, "TTT launch height stays native: {tag_height:?}");
            eprintln!("TTT {} guard={blocked} counter={counter}: push {tag_dist:?} mm", technique.command);
            m.tag_mut().fight = original;
            checked += 1;
        }
    }
    assert!(checked >= 12 && reduced >= 3, "must cover ordinary hits, counters and guards; {checked} cases / {reduced} reduced");
}

/// Standing anatomy defines the scale, not the current stance or hair cards.
#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn t4_crossover_stature_and_collision_share_reference_units() {
    use glam::Mat4;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let stature = |c: &kumite_assets::Character, names: [&str; 3]| {
        let y = |name| {
            let j = c.joints.iter().position(|&n| c.nodes[n].name == name).unwrap();
            c.inverse_bind[j].inverse().w_axis.y
        };
        y(names[0]) - (y(names[1]) + y(names[2])) * 0.5
    };
    for (name, id, vf) in [("hwoarang", 6, "JDK"), ("nina", 5, "SAR")] {
        let mut m = pair(name, vf, None);
        let native = tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [id, id], [1, 1], None, std::sync::Arc::new(vec![])).unwrap();
        assert_eq!(native.crossover_scale(), 1.0, "standalone T4 retains its authored scale");
        let expected = stature(&m.tag().bodies[0].character, ["head", "foot_A", "foot_B"]);
        let source = stature(&native.characters[0], ["bone_003", "bone_015", "bone_019"]) / 1000.0;
        let normal_index = native.characters[0].vertices.iter().position(|v| Vec3::from(v.normal).length() > 100.0).unwrap();
        let normal = Vec3::from(native.characters[0].vertices[normal_index].normal);
        m.use_t4(native);
        m.spawn = [Vec3::new(3.0, 4.0, -2.0), Vec3::new(4.0, 4.0, -2.0)];
        m.reset_round();
        m.phase = Phase::Fight;
        let factor = m.t4().unwrap().crossover_scale();
        assert!(Vec3::from(m.t4().unwrap().characters[0].vertices[normal_index].normal).distance(normal / factor) < 0.001, "size calibration must preserve lighting");
        eprintln!("{name}: standing head-to-ankles {source:.6} -> {expected:.6} m, crossover scale {factor:.6}");
        assert!((source * factor - expected).abs() < 0.0001);
        if id == 6 {
            assert!((factor - 0.946059).abs() < 0.0001);
        }
        for frame in 0..240 {
            m.step((Pad { buttons: if frame % 40 == 0 { 8 } else { 0 }, ..Default::default() }, Buttons::default()));
            let t = m.t4().unwrap();
            assert_eq!(t.crossover_scale(), factor, "animation never changes stature");
            let (pose, place) = t.crossover_pose(0);
            let (native_pose, native_place) = t.pose(0);
            let scale = Mat4::from_scale(Vec3::splat(factor));
            for (a, b) in pose.iter().zip(&native_pose) {
                assert!((place * *a).abs_diff_eq(scale * native_place * *b, 0.00001));
            }
            let raw = t.fight.p[0].crossover_view(&t.lists[0], 4.0 / factor);
            let view = t.crossover_view(0);
            assert!(view.position.distance(raw.position * factor) < 0.0001);
            assert!((view.position.y - 4.0).abs() < 0.00001);
            for (a, b) in view.hurt.iter().zip(&raw.hurt) {
                assert!(a.to.distance(b.to * factor) < 0.00001 && (a.radius - b.radius * factor).abs() < 0.00001);
            }
            if let (Some(a), Some(b)) = (&view.attack, &raw.attack) {
                for (a, b) in a.volumes.iter().zip(&b.volumes) {
                    assert!(a.from.distance(b.from * factor) < 0.00001 && a.to.distance(b.to * factor) < 0.00001);
                }
            }
            let (eye, target, _) = t.crossover_camera();
            let (e, at, _) = t.camera();
            assert!(eye.distance(e * factor) < 0.00001 && target.distance(at * factor) < 0.00001);
        }
    }
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn goh_ko_settles_without_flipping_his_grounded_body() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    m.start_intros();
    let mut ai = Sparring::default();
    let mut previous: Option<(Vec3, Vec3)> = None;
    let mut grounded = 0;
    let mut falls = 0;
    for _ in 0..6000 {
        let pads = ai.step(&m);
        m.step(pads);
        let f = &m.vf().unwrap().fight.f[0];
        if m.phase == Phase::Ko && m.winner == Some(0) {
            if m.phase_frame == 0 {
                falls += 1;
            }
            let pose = m.vf().unwrap().setup.pose(0, f);
            let p = |name| {
                let n = m.vf().unwrap().setup.fighters[0].joints.iter().position(|j| j.name == name).unwrap();
                pose[n].w_axis.truncate()
            };
            let (head, feet) = (p("j_kubi"), p("k_asi_l"));
            if f.state == vf4::fight::State::Down {
                if let Some((a, b)) = previous {
                    assert!(head.distance(a) < 0.10 && feet.distance(b) < 0.10, "grounded KO body jumped at {}: head {} m, foot {} m", m.frame, head.distance(a), feet.distance(b));
                    assert!((head - feet).normalize().dot((a - b).normalize()) > 0.98, "grounded KO reversed its heading");
                }
                previous = Some((head, feet));
                grounded += 1;
            }
        } else {
            previous = None;
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    assert_eq!(falls, 2);
    assert!(grounded > 30);
}

// Exercise the complete paired pose independently of which CPU wins or
// how many voice samples the fight plays before the victory draw. Hwoarang
// has eight native finishes. Enter the normal result flow until it picks
// the two-person celebration, keeping the game's deterministic RNG.
fn hwoarang_paired_result() -> Match {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("hwoarang", "JDK", None);
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [6, 6], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    for _ in 0..32 {
        m.reset_round();
        m.winner = Some(0);
        m.wins = [1, 0];
        m.phase = Phase::Ko;
        m.phase_frame = 89;
        m.step(Default::default());
        if m.result_paired() {
            return m;
        }
    }
    panic!("Hwoarang never selected the paired finish");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn hwoarang_sits_on_an_animated_goh_through_the_complete_victory() {
    let mut m = hwoarang_paired_result();
    let mut frames = 0;
    let mut last_frame = 0;
    let mut hip_height = (f32::MAX, f32::MIN);
    let mut first_camera = None;
    let mut camera_travel = 0.0f32;
    let mut seated = 0;
    for _ in 0..6000 {
        m.step(Default::default());
        if m.result_paired() {
            let t = m.t4().unwrap();
            let [winner, loser] = t.fight.p.each_ref();
            assert_eq!((winner.mv, loser.mv), (1039, 1040));
            assert_eq!(winner.frame, loser.frame, "both authored roles must stay synchronized");
            assert!(t.visible(0) && t.visible(1));
            let pose = m.pose_override[1].as_ref().expect("the foreign opponent must be posed during the celebration");
            assert!(pose.iter().all(|p| p.is_finite()));
            let hip = m.vf().unwrap().setup.fighters[0].joints.iter().position(|j| j.name == "k_kosi").unwrap();
            let at = pose[hip].w_axis.truncate();
            let native = Vec3::from_array(loser.hips) * t.crossover_scale() / 1000.0 + Vec3::Y * t.crossover_floor();
            assert!(at.distance(native) < 0.0001, "the partner's authored anchor must survive retargeting");
            hip_height.0 = hip_height.0.min(at.y);
            hip_height.1 = hip_height.1.max(at.y);
            if winner.frame >= 140 {
                let sit = Vec3::from_array(winner.hips) * t.crossover_scale() / 1000.0 + Vec3::Y * t.crossover_floor();
                assert!((sit - at).with_y(0.0).length() < 0.20, "Hwoarang must sit over Goh");
                assert!((0.20..0.40).contains(&(sit.y - at.y)), "the sitting pose must meet the opponent's torso");
                seated += 1;
            }
            let eye = t.crossover_shot_view().expect("authored victory camera").0;
            let start = *first_camera.get_or_insert(eye);
            camera_travel = camera_travel.max(eye.distance(start));
            last_frame = winner.frame;
            frames += 1;
        }
        if frames > 0 && !m.result_paired() {
            break;
        }
    }
    assert!(frames >= 220 && seated >= 80, "complete sitting victory: {frames} frames, {seated} seated");
    assert_eq!(last_frame, 222);
    assert!(hip_height.1 - hip_height.0 > 0.08, "Goh must animate as Hwoarang sits, not remain a static body");
    assert!(camera_travel > 0.10, "the victory camera must advance");
}

#[test]
#[ignore = "requires converted TTT, T4 and VF4 packs"]
fn paired_victory_legs_clear_the_foreign_mesh_without_snapping() {
    let mut m = hwoarang_paired_result();
    let model = kumite_assets::vf4::Model::from_glb(&std::fs::read(&m.vf().unwrap().setup.fighters[0].model).unwrap()).unwrap();
    let slots: Vec<_> = model.joints.iter().map(|n| m.vf().unwrap().setup.fighters[0].joints.iter().position(|j| &j.name == n).unwrap()).collect();
    let skin_point = |v: &kumite_assets::SkinVertex, skin: &[glam::Mat4]| v.joints.iter().zip(v.weights).map(|(&j, w)| skin[j as usize].transform_point3(Vec3::from(v.pos)) * w).sum::<Vec3>();
    let mut previous: Option<Vec<Vec3>> = None;
    let (mut frames, mut samples) = (0, 0);
    let (mut jump, mut penetration, mut uncorrected) = (0.0f32, 0.0f32, 0.0f32);
    for _ in 0..2700 {
        m.step(Default::default());
        if !m.result_paired() {
            if frames > 0 {
                break;
            }
            continue;
        }
        frames += 1;
        let t = m.t4().unwrap();
        let f = t.fight.p[0].frame;
        let ch = &t.characters[0];
        let contact = m.pose_override[0].as_ref().expect("winner must adapt to the foreign body");
        let points: Vec<_> =
            ["bone_012", "bone_014", "bone_015", "bone_018", "bone_019"].iter().map(|name| contact[ch.nodes.iter().position(|n| &n.name == name).unwrap()].w_axis.truncate()).collect();
        if let Some(old) = previous {
            for (a, b) in points.iter().zip(old) {
                jump = jump.max(a.distance(b));
            }
        }
        previous = Some(points);
        if !f.is_multiple_of(4) && f != 222 {
            continue;
        }
        let skin = ch.skin_matrices(contact, glam::Mat4::IDENTITY);
        let (native, place) = t.crossover_pose(0);
        let raw_skin = ch.skin_matrices(&native, place);
        let target = m.pose_override[1].as_ref().unwrap();
        let vfskin: Vec<_> = slots.iter().zip(&model.inverse_bind).map(|(&s, ib)| target[s] * *ib).collect();
        let triangles: Vec<_> =
            model.parts.iter().filter(|p| p.group.is_none()).flat_map(|p| p.indices.as_chunks::<3>().0.iter().map(|is| is.map(|i| skin_point(&p.vertices[i as usize], &vfskin)))).collect();
        // Independent exact triangle/vertical-ray reference, not the solver's
        // rasterized surface. Check both the actual skin and the unfitted pose.
        let depth = |p: Vec3| {
            triangles
                .iter()
                .filter_map(|&[a, b, c]| {
                    let v0 = glam::Vec2::new(b.x - a.x, b.z - a.z);
                    let v1 = glam::Vec2::new(c.x - a.x, c.z - a.z);
                    let v2 = glam::Vec2::new(p.x - a.x, p.z - a.z);
                    let det = v0.perp_dot(v1);
                    if det.abs() < 1e-8 {
                        return None;
                    }
                    let (u, v) = (v2.perp_dot(v1) / det, v0.perp_dot(v2) / det);
                    (u >= 0.0 && v >= 0.0 && u + v <= 1.0).then_some(a.y + u * (b.y - a.y) + v * (c.y - a.y) - p.y)
                })
                .fold(0.0f32, f32::max)
        };
        for v in ch.vertices.iter().step_by(4) {
            let joint = v.joints.iter().zip(v.weights).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0;
            let name = &ch.nodes[ch.joints[*joint as usize]].name;
            if !["bone_013", "bone_014", "bone_015", "bone_016", "bone_017", "bone_018", "bone_019", "bone_020"].contains(&name.as_str()) {
                continue;
            }
            samples += 1;
            penetration = penetration.max(depth(skin_point(v, &skin)));
            uncorrected = uncorrected.max(depth(skin_point(v, &raw_skin)));
        }
    }
    eprintln!("victory contact: {frames} frames, {samples} skin samples, penetration {penetration}, unfitted {uncorrected}, maximum joint step {jump}");
    assert!(frames >= 220 && samples > 500);
    assert!(uncorrected > 0.03, "the fixture must exercise the original overlap");
    assert!(penetration < 0.012, "a winner's leg still penetrates the opponent by {penetration} m");
    assert!(jump < 0.10, "contact adaptation snapped a leg by {jump} m in one frame");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn t4_jin_and_doa2_kasumi_fight_a_match_on_a_vf4_arena() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    // (VF4's Arena is walled: its rounds end by K.O.s, Jin's of her among them, five to win; ring-outs: NOH below)
    let mut m = pair("jin", "AKI", Some("ARE"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [9, 9], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.replace(
        1,
        Fighter::Doa(
            Box::new(doa2::action::crossover::Cross::load(&root.join("packs/doa2/assets"), "kasumi", 5, 0, m.spawn[1].y, true).unwrap()),
            std::sync::Arc::new(kumite_assets::Character::load(&root.join("packs/doa2/assets/models/char/kas00.glb")).unwrap()),
        ),
    );
    m.rounds = 5;
    m.reset_round();
    // Jin played by Tekken 4's own CPU, as the app's `--ai 1`
    m.t4_mut().unwrap().set_cpu([true, false], kumite_sim::t4::cpu::Level { mode: 2, difficulty: 1, stage: 7 });
    let mut ai = Sparring::default();
    let mut replay = false;
    let (mut facing, mut looks, mut standing) = (0, 0, 0);
    // her strings (an attack action straight into another), holds that took Jin's blow, distinct actions
    let (mut was, mut strings, mut holds, mut actions) = ((0u16, 0u8), 0, 0, std::collections::BTreeSet::new());
    // Jin's K.O.s of her: the K.O. frames, those she attacked in, the result's frames she lay (state 0xC), rose again
    let (mut kos, mut acting, mut ko_down, mut ko_up, mut fell) = (0, 0, 0, 0, false);
    // her mouth's weights as each replay shows them (her voices' faces play back with her), the most in one
    let (mut replay_mouths, mut mouths_moved) = (std::collections::BTreeSet::new(), 0);
    for _ in 0..20000 {
        let pads = ai.step(&m);
        m.t4_mut().unwrap().fight.cpu_control = m.phase == Phase::Fight;
        // (her frame reads Jin's head as the match saw it before this step)
        let jin_head = m.views[0].head.unwrap();
        m.step(pads);
        replay |= m.phase == Phase::Replay;
        if m.phase == Phase::Replay {
            replay_mouths.insert(m.kasumi().f.faces[0][1].weights.map(f32::to_bits));
            mouths_moved = mouths_moved.max(replay_mouths.len());
        } else {
            replay_mouths.clear();
        }
        assert!(m.views.iter().all(|v| v.position.is_finite()));
        // Kasumi's root stays on the arena floor (her ankles: DOA2's crossover test)
        let y = m.views[1].position.y;
        // (or falling knocked, DOA2's state 9: a launch's fall reaches the floor after her pelvis is low; a replay
        // shows the live frames checked here, with the flags of its end)
        let s = &m.kasumi().f.sides[0];
        assert!(m.ring_out.is_some() || m.phase == Phase::Replay || (y - m.spawn[1].y).abs() < 0.01 || m.views[1].air || s.state == 9, "root {y}");
        if m.ring_out.is_none() && m.views[1].health == 0 {
            // DOA2's K.O. scene (0x2C7A8C): she acts no more (no attack), collapses, and lies on through the result
            if m.phase == Phase::Ko {
                kos += 1;
                acting += usize::from(m.phase_frame > 1 && (2..=3).contains(&s.state));
            }
            if m.phase == Phase::Result {
                if s.state == 0xC {
                    (ko_down, fell) = (ko_down + 1, true);
                } else if fell {
                    ko_up += 1;
                }
            }
        }
        if m.phase != Phase::Result {
            fell = false;
        }
        if m.phase == Phase::Fight {
            let now = (s.action, s.state);
            strings += usize::from(now.0 != was.0 && (2..=3).contains(&was.1) && (2..=3).contains(&now.1));
            holds += usize::from(m.kasumi().held);
            if (2..=3).contains(&now.1) {
                actions.insert(now.0);
            }
            was = now;
        }
        // standing free in the fight, she faces Jin and her head looks at 0.1 over his head bone (0x295BB8)
        if m.phase == Phase::Fight && s.state == 0 && !m.views[0].down && !m.views[0].air && m.grappling().is_none() {
            standing += 1;
            let to = (m.views[0].position - m.views[1].position).with_y(0.0).normalize();
            facing += usize::from(m.views[1].forward.dot(to) > 30f32.to_radians().cos());
            // (0x297010 keeps the point at least 1 away from her head, along the same line)
            let hd = Vec3::from_slice(&s.sk.bones[1].0[3][..3]);
            let way = |p: Vec3| (p - hd).normalize();
            looks += usize::from(way(Vec3::from(s.sk.look.target)).dot(way(jin_head + Vec3::Y * 0.1)) > 2f32.to_radians().cos());
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("T4 Jin / DOA2 Kasumi: {:?}, hits {:?}, blocks {:?}, throws {:?}, attacks {:?}", m.wins, m.hit_count, m.blocked_count, m.throws, m.attacks_seen);
    eprintln!("Kasumi standing {standing} frames: facing Jin {facing}, looking at his head {looks}");
    eprintln!("Kasumi: {} distinct attack actions {actions:x?}, {strings} strings, {holds} holds", actions.len());
    eprintln!("Jin's K.O.s of Kasumi: {kos} frames, attacking {acting}, down {ko_down}, up again {ko_up}");
    // a T4 K.O. takes her down by DOA2's own K.O. (0x2D51E0, 0x2C7A8C) and she stays down
    assert!(kos >= 90 && acting == 0 && ko_down >= 60 && ko_up == 0);
    assert!(m.hit_count.iter().all(|&n| n >= 3));
    assert!(m.attacks_seen[1].len() >= 3);
    // T4's CPU picks its own strings and follow-ups (the exhibition's basic Tekken inputs gave three motions)
    assert!(m.attacks_seen[0].len() >= 10, "{:?}", m.attacks_seen[0]);
    // so does DOA2's own CPU for Kasumi (the exhibition's DOA2 inputs gave 7 attacks, 8 strings and no hold)
    assert!(actions.len() >= 15 && strings >= 14 && holds >= 1, "{actions:x?} {strings} {holds}");
    assert!(standing > 300 && facing * 10 >= standing * 9 && looks * 10 >= standing * 9);
    assert_eq!(m.phase, Phase::Over);
    assert!(replay);
    assert!(mouths_moved > 1, "her mouth moves in a replay");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn t4_jin_and_doa2_kasumi_stand_at_their_profile_ratio() {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("jin", "AKI", Some("NOH"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [9, 9], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.reset_round();
    let kasumi = kumite_assets::Character::load(&root.join("packs/doa2/assets/models/char/kas00.glb")).unwrap();
    let t4 = m.t4().unwrap();
    // standing (bind) sole to head joint and to the mesh's top, in the match's metres: T4's at its crossover scale,
    // DOA2's units as they are (its models against the DC manual's profiles average 1.007 m a unit)
    let measure = |c: &kumite_assets::Character, head: &str, unit: f32| {
        let j = c.joints.iter().position(|&n| c.nodes[n].name == head).unwrap();
        let ys = c.vertices.iter().map(|v| v.pos[1]);
        let (sole, top) = (ys.clone().fold(f32::MAX, f32::min), ys.fold(f32::MIN, f32::max));
        ((c.inverse_bind[j].inverse().w_axis.y - sole) * unit, (top - sole) * unit)
    };
    let jin = measure(&t4.characters[0], "bone_003", t4.crossover_scale() / 1000.0);
    let kas = measure(&kasumi, "head", 1.0);
    eprintln!("Jin head joint {:.3} m, top {:.3} m; Kasumi head joint {:.3} m, top {:.3} m", jin.0, jin.1, kas.0, kas.1);
    // Tag lists Jin at 180 cm. DOA2 Hardcore shows Kasumi at 158 cm, rounded to 5'2" in the US Dreamcast
    // manual. Compare the standing head joints with the metric profiles linked in docs/fighter-heights.md.
    assert!((jin.0 / kas.0 / (1.80 / 1.58) - 1.0).abs() < 0.03, "{}", jin.0 / kas.0);
    assert!((1.80..1.87).contains(&jin.1) && (1.60..1.68).contains(&kas.1));
}

/// T4 Jin and DOA2 Kasumi on a VF4 arena; `cpu`: each seat played by its game's own CPU, as the app's `--ai 1,2`
/// (else that seat stands idle).
fn jin_and_kasumi(stage: &str, cpu: [bool; 2]) -> Match {
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = pair("jin", "AKI", Some(stage));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [9, 9], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.replace(
        1,
        Fighter::Doa(
            Box::new(doa2::action::crossover::Cross::load(&root.join("packs/doa2/assets"), "kasumi", 5, 0, m.spawn[1].y, cpu[1]).unwrap()),
            std::sync::Arc::new(kumite_assets::Character::load(&root.join("packs/doa2/assets/models/char/kas00.glb")).unwrap()),
        ),
    );
    m.reset_round();
    m.t4_mut().unwrap().set_cpu([cpu[0], false], kumite_sim::t4::cpu::Level { mode: 2, difficulty: 1, stage: 7 });
    m
}

/// A frame with Kasumi's pad `kasumi`; Jin's CPU acts in the fight.
fn jin_cpu_step(m: &mut Match, kasumi: Buttons) {
    m.t4_mut().unwrap().fight.cpu_control = m.phase == Phase::Fight;
    m.step((Pad::default(), kasumi));
}

/// Kasumi's hold for a coming T4 blow (DOA2's pad: 7 + FREE high, 4 + FREE mid punch, 6 + FREE mid kick, 1 + FREE
/// low), pressed `lead` frames before its first live frame.
fn hold_for(m: &Match, lead: u32) -> Buttons {
    use kumite_sim::crossover::Level;
    let Some((a, _)) = m.views[0].windup.as_ref().filter(|(_, left)| (lead..lead + 2).contains(left)) else { return Buttons::default() };
    // (a T4 blow's volume ends at a hand, bones 5..12, or a foot)
    let kick = a.limb > 12;
    let (back, forward, down, up) = match a.level {
        Level::High => (true, false, false, true),
        Level::Mid | Level::Ground => (!kick, kick, false, false),
        Level::Low | Level::SpecialLow => (true, false, true, false),
    };
    let jin_right = (m.views[0].position - m.views[1].position).dot(m.screen_right) > 0.0;
    let (right, left) = if jin_right { (forward, back) } else { (back, forward) };
    Buttons { left, right, up, down, g: true, ..Default::default() }
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn doa2_kasumis_holds_catch_t4_jins_blows_and_play_out_on_him() {
    // T4's CPU plays Jin; Kasumi's pad holds each of his blows as it comes
    let mut m = jin_and_kasumi("ARE", [true, false]);
    let (mut caught, mut tried, mut was_g) = (0, 0, false);
    for _ in 0..20000 {
        let jin = m.views[0].health;
        let pad = hold_for(&m, 4);
        // (a hold begun: pressed while she stands free)
        tried += usize::from(pad.g && !was_g && m.kasumi().f.sides[0].state == 0);
        was_g = pad.g;
        jin_cpu_step(&mut m, pad);
        if m.kasumi().held {
            caught += 1;
            assert_eq!(m.grappling(), Some(1), "a caught blow pairs Jin with her hold");
            // DOA2's hold action (state 6) plays to its end; Jin's body takes the held stand-in's pose throughout
            let (mut frames, mut holding, mut posed) = (0, 0, 0);
            while m.grappling() == Some(1) && frames < 600 {
                jin_cpu_step(&mut m, Buttons::default());
                frames += 1;
                holding += usize::from(m.kasumi().f.sides[0].state == 6);
                posed += usize::from(m.pose_override[0].is_some());
            }
            eprintln!("hold {caught}: {frames} paired frames, {holding} in the hold action, Jin {jin} -> {}", m.views[0].health);
            assert!(m.grappling().is_none() && holding >= 40 && posed >= holding, "{frames} {holding} {posed}");
            assert!(m.views[0].health < jin, "the hold's damage lands on Jin");
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("{caught} of {tried} held blows caught; score {:?}", m.wins);
    assert!(caught >= 5 && caught * 2 >= tried, "{caught} of {tried}");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn t4_jin_and_doa2_kasumi_ring_each_other_out_on_an_open_vf4_stage() {
    // NOH's ring floor ends at 8.2 m with no wall (VF4's own collision: its edge walls disabled), the Library's (VIP)
    // at 7.2 m over a floor 12 m below; each seat's own CPU against the other standing near the edge
    for (stage, loser) in [("NOH", 0), ("NOH", 1), ("VIP", 1)] {
        let mut m = jin_and_kasumi(stage, [loser == 1, loser == 0]);
        let edge = m.vf().unwrap().setup.stage.ring.unwrap()[1];
        let y = m.spawn[0].y;
        m.spawn[loser] = Vec3::new(edge - 0.9, y, 0.0);
        m.spawn[1 - loser] = Vec3::new(edge - 1.9, y, 0.0);
        m.reset_round();
        // the winner's blows, landed, guarded (their pushback) or lunging into the idle loser
        let mut pushed = false;
        for _ in 0..6000 {
            jin_cpu_step(&mut m, Buttons::default());
            pushed |= m.views[1 - loser].attacking || m.hits.iter().any(|h| h.attacker == 1 - loser);
            if m.ring_out.is_some() || m.phase == Phase::Ko {
                break;
            }
        }
        eprintln!("{stage}: seat {loser} near the edge: ring out {:?}, winner {:?}, health {:?}, root {:?}", m.ring_out, m.winner, m.views.each_ref().map(|v| v.health), m.views[loser].position);
        assert_eq!((m.ring_out, m.winner), (Some(loser), Some(1 - loser)));
        assert!(pushed && m.views[loser].health > 0, "driven out of the ring by blows, not a K.O.");
        // the loser falls below the ring, once carried over its edge: while its root is over the ring floor it stays on it
        for _ in 0..65 {
            jin_cpu_step(&mut m, Buttons::default());
            let p = m.views[loser].position;
            assert!(p.x > edge || p.y > y - 0.01, "seat {loser} sinks through {stage}'s ring floor at {p:?}");
        }
        let low = m.views[loser].hurt.iter().map(|b| b.to.y - b.radius).fold(f32::INFINITY, f32::min);
        assert!(low < y - 0.1, "seat {loser} must fall below the ring: {low}");
    }
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn a_winner_off_the_ring_after_the_fight_falls_to_the_floor_outside() {
    use kumite_game::crossover::sparring::Sparring;
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    // (Castle's ring floor ends at its low railing: in this match Jin, the winner, walks over it after her ring-outs)
    let mut m = pair("jin", "AKI", Some("CAS"));
    m.use_t4(tekken::t4::T4Fight::load(&root.join("packs/t4/assets"), [9, 9], [1, 1], None, std::sync::Arc::new(vec![])).unwrap());
    m.replace(
        1,
        Fighter::Doa(
            Box::new(doa2::action::crossover::Cross::load(&root.join("packs/doa2/assets"), "kasumi", 5, 0, m.spawn[1].y, true).unwrap()),
            std::sync::Arc::new(kumite_assets::Character::load(&root.join("packs/doa2/assets/models/char/kas00.glb")).unwrap()),
        ),
    );
    m.rounds = 5;
    m.reset_round();
    m.t4_mut().unwrap().set_cpu([true, false], kumite_sim::t4::cpu::Level { mode: 2, difficulty: 1, stage: 7 });
    let mut ai = Sparring::default();
    // per seat: frames off the ring after the fight as the winner
    let (mut off, mut fallen) = ([0; 2], 0);
    for _ in 0..30000 {
        let pads = ai.step(&m);
        m.t4_mut().unwrap().fight.cpu_control = m.phase == Phase::Fight;
        m.step(pads);
        for k in 0..2 {
            // After the KO the floor follows the root. A toe beyond the
            // rail while standing on the ring must not start a fall.
            let [x0, x1, z0, z1] = m.vf().unwrap().setup.stage.ring.unwrap();
            let p = m.views[k].position;
            let winner_off = m.phase == Phase::Ko && m.winner == Some(k) && (p.x < x0 || p.x > x1 || p.z < z0 || p.z > z1);
            off[k] = if winner_off { off[k] + 1 } else { 0 };
            if off[k] == 40 {
                let low = m.views[k].hurt.iter().map(|b| b.to.y - b.radius).fold(f32::INFINITY, f32::min);
                eprintln!("seat {k} won and left the ring at {:?}: its lowest sphere {low}", m.views[k].position);
                assert!(low < m.spawn[k].y - 0.5, "the winner stands in the air over the floor outside: {low}");
                fallen += 1;
            }
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    assert!(fallen >= 1, "no winner left the ring");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn doa2_kasumis_combos_on_t4_jin_end_with_him_down() {
    // both games' CPUs on the Arena: a standing T4 fighter guards high and mid by itself, so her combo opens as a DOA2
    // combo does, with a hit while Jin is not guarding (his attack's recovery, or her own string's counter or stagger);
    // her follow-ups read the stand-in's DOA2 reactions
    let mut m = jin_and_kasumi("ARE", [true, true]);
    // her hits landing on Jin since one landed on him unguarded, before he stands free again (back in T4's stance move)
    // or blocks or strikes her, and whether he went down
    let (mut hits, mut fell, mut best) = (0, false, (0, false));
    for _ in 0..30000 {
        let open = !m.views[0].guard;
        jin_cpu_step(&mut m, Buttons::default());
        let landed = m.hits.iter().filter(|h| h.attacker == 1 && !h.blocked).count();
        let broken = m.hits.iter().any(|h| h.attacker == 0 || h.blocked);
        if hits == 0 && !open {
            continue;
        }
        hits += landed;
        fell |= hits > 0 && m.views[0].down;
        let t4 = m.t4().unwrap();
        if hits > 0 && (broken || landed == 0 && t4.fight.p[0].mv == t4.lists[0].stance()) {
            eprintln!("a combo of {hits} hits, Jin down {fell}");
            best = best.max((hits, fell));
            (hits, fell) = (0, false);
        }
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("longest: {best:?}; score {:?}", m.wins);
    assert!(best.0 >= 3 && best.1, "{best:?}");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn a_ring_out_loser_still_over_the_ring_floor_stays_on_it() {
    // both CPUs on the Library (VIP: open, the floor outside 12 m below), as the app's `--ai 1,2 --positions
    // -1.2,0,1.2,0`: a loser judged out by a limb over the edge (lying there) must not sink through the ring floor
    let mut m = jin_and_kasumi("VIP", [true, true]);
    let y = m.spawn[0].y;
    m.spawn = [Vec3::new(-1.2, y, 0.0), Vec3::new(1.2, y, 0.0)];
    m.rounds = 7;
    m.reset_round();
    let [x0, x1, z0, z1] = m.vf().unwrap().setup.stage.ring.unwrap();
    // (`left`: the loser's root has been off the ring floor this round: from there it falls past the edge)
    let (mut outs, mut inside, mut left) = (0, 0, false);
    for _ in 0..30000 {
        jin_cpu_step(&mut m, Buttons::default());
        if let Some(k) = m.ring_out.filter(|_| m.phase == Phase::Ko) {
            let p = m.views[k].position;
            left |= !((x0..=x1).contains(&p.x) && (z0..=z1).contains(&p.z));
            if !left {
                inside += 1;
                assert!(p.y > y - 0.01, "the ring-out's loser sinks through the ring floor at {p:?}");
            }
        }
        left &= m.ring_out.is_some();
        outs = m.ring_outs.iter().sum::<u32>();
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("{outs} ring outs, {inside} K.O. frames with the loser's root over the ring floor, score {:?}", m.wins);
    assert!(outs >= 3 && inside > 0);
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn ring_outs_count_one_round_each_and_two_end_the_match() {
    // Kasumi's CPU against an idle Jin at NOH's edge every round: the match is the default first to two
    let mut m = jin_and_kasumi("NOH", [false, true]);
    assert_eq!(m.rounds, 2);
    let y = m.spawn[0].y;
    m.spawn = [Vec3::new(7.3, y, 0.0), Vec3::new(6.3, y, 0.0)];
    m.reset_round();
    for _ in 0..30000 {
        jin_cpu_step(&mut m, Buttons::default());
        if m.phase == Phase::Over {
            break;
        }
    }
    eprintln!("score {:?}, ring outs {:?}", m.wins, m.ring_outs);
    assert_eq!((m.phase, m.wins, m.ring_outs), (Phase::Over, [0, 2], [2, 0]));
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn doa2_holds_place_t4_jin_where_doa2_places_the_held_side() {
    // the app's rig: Kasumi's own costume nodes (the paired pose is retargeted from them onto Jin)
    let root = std::path::PathBuf::from(std::env::var_os("OK_CROSSOVER_ROOT").unwrap());
    let mut m = jin_and_kasumi("ARE", [true, false]);
    let kasumi = kumite_assets::Character::load(&root.join("packs/doa2/assets/models/char/kas00.glb")).unwrap();
    let node = |c: &kumite_assets::Character, n: &str| c.nodes.iter().position(|x| x.name == n).unwrap();
    let (pelvis, head) = (node(&kasumi, "pelvis"), node(&kasumi, "head"));

    let jin = &m.t4().unwrap().characters[0];
    let (hips, jin_head) = (node(jin, "bone_012"), node(jin, "bone_003"));
    // per hold: its frames, the farthest Jin's hips and head were from the held side's pelvis and head in DOA2's fight
    let (mut holds, mut worst) = (0, [0f32; 2]);
    for _ in 0..20000 {
        let pad = hold_for(&m, 4);
        jin_cpu_step(&mut m, pad);
        if !m.kasumi().held {
            if m.phase == Phase::Over {
                break;
            }
            continue;
        }
        holds += 1;
        let mut frames = 0;
        while m.grappling() == Some(1) && frames < 600 {
            jin_cpu_step(&mut m, Buttons::default());
            frames += 1;
            let Some(pose) = &m.pose_override[0] else { continue };
            let held = &m.kasumi().f.sides[1].sk.bones;
            let at = |b: usize| Vec3::from_slice(&held[b].0[3][..3]);
            worst[0] = worst[0].max(pose[hips].w_axis.truncate().distance(at(pelvis)));
            worst[1] = worst[1].max(pose[jin_head].w_axis.truncate().distance(at(head)));
        }
        eprintln!("hold {holds}: {frames} frames, Jin's hips / head at most {worst:?} m from the held side's");
    }
    assert!(holds >= 3, "{holds} holds");
    // (his hips on hers; his head by his own, longer spine: about 10 cm from hers, never a turned body)
    assert!(worst[0] < 0.02 && worst[1] < 0.12, "{worst:?}");
}

#[test]
#[ignore = "requires converted TTT, T4, VF4 and DOA2 packs; run with OK_CROSSOVER_ROOT"]
fn the_match_result_ends_with_the_win_pose_not_a_still_tail() {
    // both CPUs on the Arena: each match's last result (Jin's T4 win, Kasumi's DOA2 win) ends while the winner still moves
    let mut checked = 0;
    for (x, z) in [(1.0, 0.0), (0.8, 0.0), (1.2, 0.0), (1.0, 1.0), (1.4, 0.0)] {
        let mut m = jin_and_kasumi("ARE", [true, true]);
        let y = m.spawn[0].y;
        m.spawn = [Vec3::new(-x, y, -z), Vec3::new(x, y, z)];
        m.reset_round();
        // the winner's pose the frame before, and the result frames since it last changed
        let (mut was, mut still) = (Vec::new(), 0);
        for _ in 0..30000 {
            jin_cpu_step(&mut m, Buttons::default());
            if matches!(m.phase, Phase::Result | Phase::Over) {
                let pose: Vec<f32> = match m.winner {
                    Some(0) => {
                        let (p, place) = m.t4().unwrap().crossover_pose(0);
                        p.iter().flat_map(|b| (place * *b).to_cols_array()).collect()
                    }
                    _ => m.kasumi().f.sides[0].sk.bones.iter().flat_map(|b| b.0.concat()).collect(),
                };
                still = if pose == was { still + 1 } else { 0 };
                was = pose;
            }
            if m.phase == Phase::Over {
                break;
            }
        }
        // (the measure sees a still pose: Over holds the last frame, as the app's recorder no longer shows)
        let last = still;
        for _ in 0..30 {
            jin_cpu_step(&mut m, Buttons::default());
        }
        let after = match m.winner {
            Some(0) => {
                let (p, place) = m.t4().unwrap().crossover_pose(0);
                p.iter().flat_map(|b| (place * *b).to_cols_array()).collect::<Vec<f32>>()
            }
            _ => m.kasumi().f.sides[0].sk.bones.iter().flat_map(|b| b.0.concat()).collect(),
        };
        assert_eq!(after, was, "Over holds the result's last pose");
        let still = last;
        eprintln!("spawn {x},{z}: winner {:?} score {:?}: the last {still} result frames still", m.winner, m.wins);
        assert_eq!(m.phase, Phase::Over);
        assert!(still < 10, "the winner stood still for the last {still} frames of the result");
        checked |= 1 << m.winner.unwrap();
    }
    assert_eq!(checked, 3, "both seats' wins checked");
}
