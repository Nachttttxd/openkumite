//! The public height table doubles as the pack regression fixture. It is test data only.
use super::*;
use std::collections::BTreeMap;

struct Profile {
    title: &'static str,
    other: &'static str,
    source: &'static str,
    low: f32,
    high: f32,
}

fn read_profiles() -> Result<BTreeMap<(&'static str, &'static str), Profile>> {
    let doc = include_str!("../../../../../docs/fighter-heights.md");
    let mut rows = BTreeMap::new();
    for line in doc.lines().filter(|line| line.starts_with("| `")) {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        let [game, name, title, other, pose, source] = cells[..] else { bail!("invalid height row: {line}") };
        let key = (game.trim_matches('`'), name);
        assert!(Title::ALL.iter().any(|g| g.part().kind() == key.0) && !name.is_empty(), "{line}");
        let cm = |s: &str| s.parse::<f32>().ok().filter(|x| x.is_finite() && *x > 0.).with_context(|| format!("invalid cm in {line}"));
        for value in [title, other] {
            if value != "—" {
                cm(value)?;
            }
        }
        // Cite the material checked even when a publisher omits the height.
        assert!(source.contains("]["), "missing source in {line}");
        for link in source.split("][").skip(1) {
            let (id, _) = link.split_once(']').with_context(|| format!("incomplete reference in {line}"))?;
            assert!(doc.contains(&format!("\n[{id}]: https://")), "missing reference for {line}");
        }
        let (low, high) = pose.split_once('–').unwrap_or((pose, pose));
        let profile = Profile { title, other, source, low: cm(low)?, high: cm(high)? };
        assert!(profile.low <= profile.high && rows.insert(key, profile).is_none(), "invalid range or duplicate: {line}");
    }
    Ok(rows)
}

#[test]
fn height_sources_cover_every_title() -> Result<()> {
    let rows = read_profiles()?;
    for game in Title::ALL {
        assert!(rows.keys().any(|(id, _)| *id == game.part().kind()), "missing height checks for {game:?}");
    }
    Ok(())
}

#[test]
#[ignore = "needs all converted packs in OPENKUMITE_ASSETS and a GPU"]
fn crossover_roster_stature() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("OPENKUMITE_ASSETS").context("OPENKUMITE_ASSETS")?);
    let renderer = Renderer::headless(320, 180)?;
    let loader = Loader { root: &root, renderer: &renderer, vf_stage: None, floor: None, floor_y: 0., br3: false, cage: false, audio: false };
    let menu = super::super::menu(&root);
    assert_eq!(menu.games.len(), Title::ALL.len());
    let mut profiles = read_profiles()?;
    for game in &menu.games {
        let dummy = if game.game == Title::Ttt { "vf4:AKI" } else { "ttt:paul" };
        let mut partner = Some(loader.player(&Choice::parse(dummy)?, false)?.0);
        let mut bout: Option<Match> = None;
        for entry in &game.fighters {
            let key = (game.game.part().kind(), entry.label.as_str());
            let profile = profiles.remove(&key).with_context(|| format!("check official height sources for {key:?} and update docs/fighter-heights.md"))?;
            let (mut low, mut high) = (f32::INFINITY, 0.0_f32);
            for id in &entry.choices {
                let (fighter, _body, _) = loader.player(&Choice::parse(id)?, false).with_context(|| id.clone())?;
                if let Fighter::Tekken4(t) = &fighter
                    && t.lists[0].character == 6
                {
                    assert!((t.crossover_scale() - 0.946059).abs() < 0.0001, "{id}");
                }
                let m = match &mut bout {
                    Some(m) => {
                        m.replace(0, fighter);
                        m
                    }
                    None => bout.insert(Match::new([fighter, partner.take().context("missing opponent")?], None, false)),
                };
                let [hip, head, right, left, ..] = m.presentation_joints(0);
                // A head/ankle span in a live stance can be short (Gon, deep
                // crouches). Check the scale and skeleton, not a profile height.
                let span = head.y - (right.y + left.y) * 0.5;
                low = low.min(span * 100.);
                high = high.max(span * 100.);
                assert!((0.4..2.5).contains(&span) && hip.y > left.y.min(right.y) && head.y > hip.y, "{id}: {span} m");
            }
            println!("{} {} | title {} cm | other {} cm | pose {low:.1}–{high:.1} cm | {}", key.0, key.1, profile.title, profile.other, profile.source);
            // The table records both endpoints to 1 mm. Compare like measurements only.
            for (actual, expected) in [(low, profile.low), (high, profile.high)] {
                ensure!((actual - expected).abs() <= 0.1, "{key:?} pose span {actual:.2} cm, expected {expected} cm. Review the rig and profile before updating the baseline.");
            }
        }
    }
    ensure!(profiles.is_empty(), "height rows without a picker entry: {:?}", profiles.keys());
    Ok(())
}
