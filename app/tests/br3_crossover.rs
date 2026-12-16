//! End-to-end check with original-disc exports and a GPU. Run with OPENKUMITE_ASSETS set to the pack root.
use anyhow::{ensure, Result};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn capture(name: &str, opponent: &str, args: &[&str]) -> Result<Value> {
    capture_checked(name, opponent, args, |_| Ok(()))
}

fn capture_checked(name: &str, opponent: &str, args: &[&str], check: impl FnOnce(&Path) -> Result<()>) -> Result<Value> {
    capture_pair(name, "ttt:yoshimitsu", opponent, args, check)
}

fn capture_pair(name: &str, player: &str, opponent: &str, args: &[&str], check: impl FnOnce(&Path) -> Result<()>) -> Result<Value> {
    let root = PathBuf::from(std::env::var("OPENKUMITE_ASSETS")?);
    let work = std::env::temp_dir().join(format!("openkumite_br3_cross_{}_{name}", std::process::id()));
    fs::create_dir_all(&work)?;

    let report = work.join("result.json");
    let shot = work.join("frame.png");
    let output = Command::new(env!("CARGO_BIN_EXE_openkumite"))
        .env("OPENKUMITE_SAVE_DIR", &work)
        .arg("--assets")
        .arg(&root)
        .args(["--mode", "crossover", "--player", player, "--opponent", opponent, "--mute"])
        .args(args)
        .arg("--shot")
        .arg(&shot)
        .arg("--report")
        .arg(&report)
        .output()?;
    ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let result = serde_json::from_slice(&fs::read(&report)?)?;
    assert!(fs::metadata(&shot)?.len() > 0);
    check(&shot)?;
    fs::remove_file(shot)?;
    fs::remove_file(report)?;
    fs::remove_dir_all(work)?;
    Ok(result)
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn beast_gauge_matches_native_tiers_and_flash_at_360p() -> Result<()> {
    let info = capture("timing", "br3:BAK", &["--no-intros", "--frames", "101"])?;
    let rate = info["br3"]["tick_rate"].as_u64().unwrap();
    assert!(matches!(rate, 50 | 60));
    // Count the visible yellow, white and blue pixels across the lower bevel.
    // Allow for filtering and the clipped ends of the strip.
    let measure = |frame: &str, input: &str| -> Result<[i32; 3]> {
        let mut widths = [0; 3];
        let args = ["--stage", "doa2:stage36", "--size", "640x360", "--no-intros", "--frames", frame, "--p2", input];
        capture_checked("gauge", "br3:bakuryu", &args, |shot| {
            let mut reader = png::Decoder::new(std::io::BufReader::new(fs::File::open(shot)?)).read_info()?;
            let mut buf = vec![0; reader.output_buffer_size().ok_or_else(|| anyhow::anyhow!("invalid screenshot size"))?];
            let info = reader.next_frame(&mut buf)?;
            let channels = info.color_type.samples();
            ensure!(info.width == 640 && info.height == 360 && channels >= 3);
            let row = &buf[338 * info.line_size..339 * info.line_size];
            for p in row.chunks_exact(channels).skip(458).take(128) {
                let (r, g, b) = (p[0], p[1], p[2]);
                if r > 95 && g > 95 && r.abs_diff(g) < 8 {
                    widths[usize::from(b > r / 2)] += 1;
                } else if b > 90 && r < 8 && g < b - b / 4 {
                    widths[2] += 1;
                }
            }
            Ok(())
        })?;
        Ok(widths)
    };
    // First charge already complete. The second fills one pixel per
    // 60 active ticks. At the burst the two charges share one strip.
    for (frame, input, expected) in
        [("142", "n", [0, 0, 0]), ("2020", "n", [32, 0, 0]), ("122", "p+k,n", [0, 0, 0]), ("149", "p+k,n", [64, 0, 0]), ("151", "p+k,n", [0, 64, 0]), ("1349", "p+k,n", [64, 0, 0])]
    {
        let ticks = frame.parse::<u64>()? - 100;
        let frame = 101 + ((ticks - 1) * 60).div_ceil(rate);
        let actual = measure(&frame.to_string(), input)?;
        assert!(actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 5), "frame {frame}: expected {expected:?}, got {actual:?}");
    }
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn hyper_beast_reaches_full_charge_in_play_and_expires_once() -> Result<()> {
    // A held button starts only one native kick. Walk in and tap low
    // kick for each hit, then wait for recovery before the Hyper chord.
    let input = format!("{}n*980,p+k+g,n", "l*28,d+k,n*51,".repeat(19));
    let sample = |frames: &str| capture("hyper", "br3:BAK", &["--stage", "doa2:stage36", "--no-intros", "--size", "640x360", "--positions", "-0.5,0,0.5,0", "--frames", frames, "--p2", &input]);
    let full = sample("2600")?;
    assert_eq!(full["br3"]["energy"], 15359);
    assert_eq!(full["br3"]["ready"], true);
    let active = sample("2670")?;
    assert_eq!(active["br3"]["hyper"], true);
    let rate = active["br3"]["tick_rate"].as_i64().unwrap();
    let ticks = (60 - rate + 2570 * rate) / 60 - (60 - rate + 2500 * rate) / 60;
    assert_eq!(active["br3"]["energy"], 15359 - (ticks - 50) * 21);
    let spent = sample("3590")?;
    assert_eq!(spent["br3"]["spent"], true);
    assert_eq!(spent["br3"]["beast"], false);
    assert_eq!(spent["br3"]["ready"], false);
    Ok(())
}

#[test]
#[ignore = "needs TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn yoshimitsu_vs_bakuryu() -> Result<()> {
    let run = |opponent, args: &[&str]| capture("tag", opponent, &[&["--stage", "ttt:yoshimitsu-a"], args].concat());
    let duel = run("br3:bakuryu", &["--ai", "1,2", "--rounds", "1", "--frames", "5350"])?;
    assert_eq!(duel["fighters"], serde_json::json!(["YOSHIMITSU", "BAKURYU"]));
    assert_eq!(duel["phase"], "Over");
    for i in 0..2 {
        assert!(duel["hits"][i].as_u64().is_some_and(|n| n > 0));
    }
    let changing = run("br3:BAK:2", &["--no-intros", "--frames", "122", "--p2", "p+k,n*50"])?;
    assert_eq!(changing["motions"][1], "br3_026");
    assert_eq!(changing["br3"]["action"], 190);
    assert_eq!(changing["br3"]["beast"], false);
    assert_eq!(changing["effect_frames"], 22);
    let transformed = run("br3:BAK:2", &["--no-intros", "--frames", "170", "--p2", "p+k,n*50"])?;
    assert_eq!(transformed["motions"][1], "br3_beast_000");
    assert_eq!(transformed["br3"]["native_cpu"], false);
    assert_eq!(transformed["br3"]["energy"], 7680 + 25);
    let grab = run("br3:BAK", &["--no-intros", "--positions", "-0.42,0,0.42,0", "--frames", "143", "--p1", "n*3,1+3*3,n*220"])?;
    assert_eq!(grab["throws"][0], 1);
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn storm_rigs_follow_the_deck_and_splash_on_contact() -> Result<()> {
    let wade = capture("water", "br3:yugo", &["--no-intros", "--size", "640x360", "--frames", "124", "--p1", "f*90", "--p2", "p+k,n*64,l*10,k,n*30"])?;
    assert_eq!(wade["stage"], "DOA2 Stage 44");
    assert_eq!(wade["br3"]["beast"], true);
    for key in ["spin", "rings", "splashes"] {
        assert!(wade["doa2_stage"][key].as_u64().is_some_and(|n| n > 0), "{key}");
    }
    // With both actors facing one another at READY, the partner reaches
    // the recessed panel first. Half a metre along the deck it is the
    // thrower who reaches the rail. Each root has its own deck height.
    let data = PathBuf::from(std::env::var("OPENKUMITE_ASSETS")?).join("packs/doa2/assets/stage_data");
    let stages: Value = serde_json::from_slice(&fs::read(data.join("index.json"))?)?;
    let ground = kumite_game::dead_or_alive::doa2::ground::Ground::new(&stages["stage38"]["ground"][0], &fs::read(data.join("s38_dat.bin"))?).expect("stage 38 floor");
    let rig = ground.rig(0.45).expect("stage 38 walls");
    for (positions, contact) in [("8.62,0,9.46,0", 1), ("8.62,-0.5,9.46,-0.5", 0)] {
        let grab = capture("deck", "br3:yugo", &["--stage", "doa2:stage38", "--no-intros", "--size", "640x360", "--positions", positions, "--frames", "215", "--p1", "n*3,1+3*3,n*220"])?;
        assert_eq!(grab["stage"], "DOA2 Stage 38");
        assert_eq!(grab["throws"][0], 1);
        assert!(grab["walls"][contact].as_u64().is_some_and(|n| n > 0), "{positions} walls {}", grab["walls"]);
        for i in 0..2 {
            let [x, y, z]: [f32; 3] = serde_json::from_value(grab["positions"][i].clone())?;
            let [u, v] = rig.confine(x, z);
            assert!((u - x).abs() < 0.001 && (v - z).abs() < 0.001, "P{i} outside the rig at {x},{z}");
            assert!((y - ground.height(x, z)).abs() < 0.001, "P{i} off the deck at {x},{y},{z}");
        }
        assert_eq!(grab["doa2_stage"]["rings"], 0);
        assert_eq!(grab["doa2_stage"]["splashes"], 0);
    }
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn knockout_replays_the_recorded_rig_at_half_speed() -> Result<()> {
    let at = |frame: &str| capture("replay_rig", "br3:bakuryu", &["--stage", "doa2:stage44", "--size", "640x360", "--rounds", "1", "--ai", "1,2", "--frames", frame]);
    // Native CPU decisions can change the KO frame. Locate the replay
    // and compare its first complete pair of frames to the actual live tick.
    let duel = at("5500")?;
    let start = duel["replay_start"].as_u64().unwrap();
    let first = at(&(start + 2).to_string())?;
    let second = at(&(start + 3).to_string())?;
    let tick = first["doa2_stage"]["tick"].as_u64().unwrap();
    assert!(tick > 0 && tick < start);
    let live = at(&tick.to_string())?;
    assert_eq!(live["phase"], "Fight");
    for replay in [first, second] {
        assert_eq!(replay["phase"], "Replay");
        assert_eq!(replay["doa2_stage"], live["doa2_stage"]);
        assert_eq!(replay["br3"], live["br3"]);
    }
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn bakuryu_in_the_doa2_cage() -> Result<()> {
    let run = |args: &[&str]| capture("cage", "br3:bakuryu", &[&["--stage", "doa2:stage36"], args].concat());
    let entrance = run(&["--frames", "120", "--p2", "p+k,n*50"])?;
    assert_eq!(entrance["phase"], "Intro");
    assert_eq!(entrance["motions"][1], "br3_240");
    assert_eq!(entrance["br3"]["motion_frame"], 30);
    assert_eq!(entrance["preparation_frames"], 0);
    assert_eq!(entrance["br3"]["energy"], 7680);
    let hit = run(&["--no-intros", "--frames", "190", "--p1", "f*90", "--p2", "p+k,n*64,l*10,k,n*30"])?;
    assert_eq!(hit["stage"], "DOA2 Stage 36");
    assert_eq!(hit["motions"][1], "br3_beast_160");
    assert!(hit["attacks_observed"][1].as_array().unwrap().iter().any(|m| m == "br3_beast_160"));
    // The transformation itself can score, unlike a cosmetic cut-in.
    assert!(hit["attacks_observed"][1].as_array().unwrap().iter().any(|m| m == "br3_190"));
    assert!(hit["hits"][1].as_u64().unwrap() > 0);
    let grab = run(&["--no-intros", "--positions", "5.46,0,6.30,0", "--frames", "143", "--p1", "n*3,1+3*3,n*220"])?;
    assert_eq!(grab["throws"][0], 1);
    assert!(grab["walls"][1].as_u64().is_some_and(|n| n > 0));
    assert!(grab["positions"][1][0].as_f64().is_some_and(|x| x <= 6.374));
    // Force the opening change, then hand the pad back to the native
    // CPU. Its unscripted opening may end the round entirely in human form.
    let duel = run(&["--ai", "1,2", "--rounds", "1", "--frames", "5350", "--p2", "p+k,n*70"])?;
    assert_eq!(duel["phase"], "Over");
    assert_eq!(duel["ring_outs"], serde_json::json!([0, 0]));
    // The actual winner depends on the native CPU and regional tick rate.
    if duel["wins"][1] == 1 {
        assert!(matches!(duel["motions"][1].as_str(), Some("br3_242" | "br3_beast_244")));
        assert!(duel["br3"]["motion_frame"].as_u64().unwrap() > 0);
    } else {
        assert_eq!(duel["wins"][0], 1);
        assert_eq!(duel["health"][1], 0);
        assert!(matches!(duel["motions"][1].as_str(), Some("br3_108" | "br3_beast_108")));
    }
    assert_eq!(duel["br3"]["native_cpu"], true);
    assert!(duel["cpu_decisions"][0]["tag_inputs"].as_u64().is_some_and(|n| n > 0));
    assert!(duel["cpu_decisions"][1]["guards"].as_u64().is_some_and(|n| n > 0));
    assert!(duel["attacks_observed"][1].as_array().is_some_and(|a| a.iter().any(|m| m.as_str().is_some_and(|id| id.starts_with("br3_beast_")))));
    for i in 0..2 {
        assert!(duel["hits"][i].as_u64().is_some_and(|n| n > 0));
        assert!(duel["positions"][i][1].as_f64().is_some_and(|y| (y - 1.07).abs() < 0.001));
    }
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn yoshimitsu_cpu_responds_to_spacing_and_guard() -> Result<()> {
    let run = |args: &[&str]| capture("tactics", "br3:bakuryu", &[&["--stage", "doa2:stage36", "--no-intros", "--ai", "1"], args].concat());
    for positions in ["-1.6,0,1.6,0", "1.6,0,-1.6,0"] {
        let far = run(&["--positions", positions, "--frames", "320"])?;
        assert!(far["attacks_observed"][0].as_array().is_some_and(|a| a.iter().any(|m| m == "motion_2350")));
        assert!(far["hits"][0].as_u64().is_some_and(|n| n > 0));
    }
    let blocking = run(&["--p2", "g", "--frames", "800"])?;
    assert!(blocking["throws"][0].as_u64().is_some_and(|n| n > 0));
    assert_eq!(blocking["cpu_decisions"][1]["attacks"], 0);
    let crouching = run(&["--p2", "d+g", "--frames", "430"])?;
    assert!(crouching["hits"][0].as_u64().is_some_and(|n| n > 0));
    assert_eq!(crouching["cpu_decisions"][0]["throws"], 0);
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn advancing_punch_waits_for_the_arm_and_respects_distance() -> Result<()> {
    let run = |positions, frames| capture("reach", "br3:ALI", &["--stage", "doa2:stage36", "--no-intros", "--frames", frames, "--positions", positions, "--p2", "n*6,l+p,n*90"]);
    // Alice's forward punch is action 145. Yoshimitsu's standing guard
    // should take the contact only after the script opens its live window.
    let close = "-0.42,0,0.42,0";
    let early = run(close, "114")?;
    assert_eq!(early["motions"][1], "br3_145");
    assert_eq!(early["blocks"][1], 0);
    assert_eq!(early["hits"][1], 0);
    let contact = run(close, "152")?;
    assert_eq!(contact["blocks"][1], 1);
    assert_eq!(contact["hits"][1], 0);
    let far = run("-2.25,0,2.25,0", "190")?;
    assert_eq!(far["attacks_observed"][1], serde_json::json!(["br3_145"]));
    assert_eq!(far["blocks"][1], 0);
    assert_eq!(far["hits"][1], 0);
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and all BR3 characters plus a GPU"]
fn br3_disc_cpus_obey_scripted_seats_and_fight_from_either_side() -> Result<()> {
    let run = |code: &str, positions: &str, frames: &str| {
        capture("cpu", &format!("br3:{code}"), &["--stage", "doa2:stage36", "--no-intros", "--size", "640x360", "--positions", positions, "--ai", "2", "--p2", "n*60", "--frames", frames])
    };
    // A scripted seat hands off after 60 fight frames. The VM must not
    // buffer inputs during the script or the preceding preparation.
    let quiet = run("BAK", "1.6,0,-1.6,0", "160")?;
    assert_eq!(quiet["br3"]["energy"], 7680 + quiet["br3"]["tick_rate"].as_u64().unwrap());
    assert_eq!(quiet["cpu_decisions"][1]["attacks"], 0);
    for (i, code) in ["ALI", "BAK", "BUS", "GAD", "JEN", "LON", "MAR", "RON", "SHU", "STU", "ULI", "YUG", "MBA", "URA"].iter().enumerate() {
        let positions = if i % 2 == 0 { "-1.6,0,1.6,0" } else { "1.6,0,-1.6,0" };
        let result = run(code, positions, "1550")?;
        assert_eq!(result["br3"]["native_cpu"], true, "{code}");
        assert!(result["cpu_decisions"][1]["attacks"].as_u64().is_some_and(|n| n > 0), "{code}");
        let hits = result["hits"][1].as_u64().unwrap();
        let blocks = result["blocks"][1].as_u64().unwrap();
        assert!(hits + blocks > 0, "no contact for {code}");
    }
    Ok(())
}

fn kasumi_jenny(name: &str, args: &[&str]) -> Result<Value> {
    let mut options = vec!["--stage", "doa2:stage38", "--size", "640x360"];
    options.extend_from_slice(args);
    capture_pair(name, "doa2:kasumi", "br3:jenny", &options, |_| Ok(()))
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn kasumi_and_jenny_play_to_a_result_with_both_cpus() -> Result<()> {
    let r = kasumi_jenny("kasumi_jenny", &["--ai", "1,2", "--rounds", "1", "--frames", "5500"])?;
    assert_eq!(r["fighters"], serde_json::json!(["KASUMI", "JENNY"]));
    assert_eq!(r["doa2"]["seat"], 1);
    assert_eq!(r["doa2"]["native_cpu"], true);
    assert_eq!(r["br3"]["native_cpu"], true);
    assert_eq!(r["phase"], "Over");
    assert!(r["wins"][0] == 1 || r["wins"][1] == 1);
    for i in 0..2 {
        assert!(r["hits"][i].as_u64().is_some_and(|n| n > 0));
        for axis in 0..3 {
            assert!(r["positions"][i][axis].as_f64().is_some_and(f64::is_finite));
        }
    }
    let moves = &r["attacks_observed"];
    assert!(moves[0].as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|m| m.as_str().is_some_and(|s| s.starts_with("doa2_")))));
    assert!(moves[1].as_array().is_some_and(|a| a.iter().any(|m| m.as_str().is_some_and(|s| s.starts_with("br3_beast_")))));
    Ok(())
}

#[test]
#[ignore = "needs DOA2 Hardcore, TTT, VF4, T3 HUD and BR3 exports plus a GPU"]
fn kasumi_can_strike_and_throw_from_the_first_seat() -> Result<()> {
    let play = |name, frames, p1, p2| kasumi_jenny(name, &["--no-intros", "--positions", "-0.4,0,0.4,0", "--frames", frames, "--p1", p1, "--p2", p2]);
    // First jab lands at frame 114. Three frames later Jenny must still be
    // in the hit or guard reaction, even if she keeps holding her guard.
    // BR3 automatically guards a standing jab in neutral. Walk toward
    // Kasumi to commit to movement and expose the unguarded reaction.
    let hit = play("kasumi_hit", "117", "n*3,p,n*50", "l")?;
    assert_eq!(hit["hits"], serde_json::json!([1, 0]));
    assert_eq!(hit["motions"][1], "br3_064");
    let block = play("kasumi_block", "117", "n*3,p,n*50", "g")?;
    assert_eq!(block["blocks"], serde_json::json!([1, 0]));
    assert_eq!(block["health"], serde_json::json!([10000, 10000]));
    assert_eq!(block["motions"][1], "br3_048");
    let neutral = play("kasumi_standing", "117", "n*3,p,n*50", "n")?;
    assert_eq!(neutral["blocks"], block["blocks"]);
    let grab = play("kasumi_throw", "270", "n*3,g+p,n*170", "n")?;
    assert_eq!(grab["throws"], serde_json::json!([1, 0]));
    assert_eq!(grab["hits"], serde_json::json!([1, 0]));
    assert_eq!(grab["health"][0], 10000);
    assert!(grab["health"][1].as_i64().is_some_and(|h| (1..10000).contains(&h)));
    assert_eq!(grab["motions"], serde_json::json!(["doa2_000", "br3_000"]));
    Ok(())
}

/// Run locally with the full converted library. One CPU may win without being hit.
/// A stage with damage disabled is used so a wall or trap cannot satisfy this test.
#[test]
#[ignore = "requires original converted packs and a GPU"]
fn every_mixed_match_accepts_both_orders() -> Result<()> {
    let roster = ["ttt:yoshimitsu", "t4:hwoarang", "vf4:JDK", "doa2:kasumi", "br3:jenny", "t3:paul", "br1:fox", "br2:yugo"];
    for first in roster {
        for second in roster {
            if first == second {
                continue;
            }
            let args = ["--no-intros", "--ai", "1,2", "--stage", "doa2:stage36", "--positions", "-0.68,0,0.68,0", "--rounds", "1", "--round-time", "40", "--frames", "1600", "--size", "640x360"];
            let report = capture_pair("matrix", first, second, &args, |_| Ok(()))?;
            let games = [first, second].map(|s| s.split(':').next().unwrap_or_default());
            assert_eq!(report["games"], serde_json::json!(games));
            ensure!((0..2).any(|i| report["hits"][i].as_u64().unwrap_or_default() > 0), "{first} vs {second} had no contact");
            for i in 0..2 {
                ensure!(report["positions"][i].as_array().is_some_and(|v| v.len() == 3 && v.iter().all(Value::is_number)), "bad placement for {first} vs {second}");
                ensure!(report["motions"][i].as_str().is_some_and(|v| !v.is_empty()), "missing motion for {first} vs {second}");
            }
        }
    }
    Ok(())
}

/// Each pairing spans a different arena. Both native roles need to produce
/// the same state after a rewind, including the form-change button chord.
#[test]
#[ignore = "requires eight converted packs and a GPU"]
fn all_guest_controllers_resimulate_inputs() -> Result<()> {
    for (first, second, stage, p1, p2) in [
        ("br2:yugo", "br1:fox", "doa2:stage36", "n*4,b,n*60,k,n*60", "n*8,p,n*10,k,n*40"),
        ("t4:hwoarang", "vf4:JDK", "vf4:ARE", "n*4,1,n*12,2,n*60", "n*8,p,n*10,k,n*40"),
        ("ttt:yoshimitsu", "t3:paul", "ttt:yoshimitsu-a", "n*3,1+3*3,n*220", "n*8,2,n*60"),
        ("doa2:kasumi", "br3:jenny", "t4:statue", "n*8,p,n*10,k,n*40", "p+k,n*60,p,n*60"),
    ] {
        let args = ["--net-synctest", "3", "--p1", p1, "--p2", p2, "--no-intros", "--stage", stage, "--positions", "-0.46,0,0.46,0", "--frames", "223", "--size", "640x360"];
        let result = capture_pair("rollback", first, second, &args, |_| Ok(()))?;
        let net = &result["network"];
        assert_eq!(net["frame"], 223);
        ensure!(net["resimulated"].as_u64().unwrap_or_default() > 223, "missing rollback {first} vs {second}");
        assert!(net["checksum"].as_str().is_some_and(|s| s.len() == 16));
    }
    Ok(())
}
