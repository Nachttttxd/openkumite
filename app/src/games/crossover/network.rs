//! The game owns simulation and checkpoints. GGRS owns pad order and the
//! prediction window. Only a new display frame may advance audio and effects.
use super::*;
use kumite_game::crossover::Checkpoint;
use kumite_net::driver::{self, NetPlay};
use kumite_net::{
    driver::NetAddr,
    link::{Link, LinkSocket},
    lockstep::webrtc::Room,
    online, LobbyMsg,
};
use std::{cell::RefCell, rc::Rc};

enum State {
    Waiting { link: Rc<RefCell<Link>>, since: Instant, status: String, local: usize },
    Playing(Box<NetPlay<Rc<Checkpoint>>>),
}

pub(super) struct Network {
    state: State,
    seed: u64,
    rewinds: u64,
    pub peer: bool,
}

impl Network {
    pub fn local(&self) -> usize {
        match &self.state {
            State::Waiting { local, .. } => *local,
            State::Playing(s) => s.local[0],
        }
    }
    pub fn load(args: &[String], root: &Path, lineup: &Lineup, game: &Match, ai: [bool; 2]) -> Result<Option<Self>> {
        let direct = args.iter().any(|a| a.starts_with("--net-"));
        let online = args.iter().any(|a| a == "--online");
        ensure!(online || !args.iter().any(|a| matches!(a.as_str(), "--signal" | "--host-room")), "specify --online CODE");
        if !direct && !online {
            return Ok(None);
        }
        ensure!(!ai.contains(&true), "network matches require two human players. Remove --ai");
        let seed = fingerprint(root, lineup, game)?;
        if online {
            ensure!(!direct, "choose WebRTC or direct networking");
            let code = arg(args, "--online").context("--online CODE")?;
            let signal = arg(args, "--signal").unwrap_or_else(|| online::DEFAULT_SIGNAL.into());
            let room = Room::new(&signal, &code).map_err(anyhow::Error::msg)?;
            let host = args.iter().any(|a| a == "--host-room");
            let local = usize::from(!host);
            let mut link = online::room_link(&room.signal, &format!("ok-cross-{}?next=2", room.code), if host { "P1" } else { "P2" }, 1, host);
            link.assets = format!("cross-v1-{seed:016x}");
            let status = format!("Room {}   P{}   Waiting for P{}...", room.code, local + 1, 2 - local);
            let state = State::Waiting { link: Rc::new(RefCell::new(link)), since: Instant::now(), status, local };
            return Ok(Some(Self { state, seed, rewinds: 0, peer: true }));
        }
        let sync = args.iter().any(|a| a == "--net-synctest");
        let udp = args.iter().any(|a| matches!(a.as_str(), "--net-peer" | "--net-local" | "--net-player"));
        ensure!(sync != udp, "choose --net-synctest N or --net-local PORT --net-peer ADDRESS:PORT --net-player 0|1");
        ensure!(sync || arg(args, "--net-player").is_some(), "both peers must specify --net-player 0 or 1");
        let session = NetPlay::from_args(args)?.context("incomplete cross-fight network arguments")?;
        Ok(Some(Self { state: State::Playing(Box::new(session)), seed, rewinds: 0, peer: udp }))
    }

    // Freeze the simulation until the shared link accepts the other build, lineup
    // and pack fingerprints. Only then can GGRS snapshot the room's seat order.
    fn connect(&mut self) -> Result<()> {
        let State::Waiting { link, since, local, .. } = &self.state else { return Ok(()) };
        ensure!(since.elapsed().as_secs() < 60, "Room timed out. Check the server, room code, host and lineup.");
        let mut room = link.borrow_mut();
        for (token, msg) in room.take() {
            match msg {
                LobbyMsg::Refused(reason) => bail!("{reason}. Check the fighters, outfits, stage, rules and packs."),
                LobbyMsg::Hello { host, locals, .. } => {
                    ensure!(host != room.host && locals == 1, "Choose one host and one guest");
                    room.seats = if room.host { vec![room.token, token] } else { vec![token, room.token] };
                    drop(room);
                    let socket = LinkSocket::open(link.clone(), 1);
                    let mut players = [None, None];
                    players[1 - *local] = Some(NetAddr::Seat((1 - *local) as u8));
                    self.state = State::Playing(Box::new(NetPlay::p2p(socket, &players)?));
                    return Ok(());
                }
                _ => {}
            }
        }
        if let Some(e) = &room.failed {
            bail!("Could not join room: {e}");
        }
        Ok(())
    }

    pub fn step(&mut self, game: &mut Match, pads: [Pad; 2]) -> Result<bool> {
        self.connect()?;
        let State::Playing(session) = &mut self.state else { return Ok(false) };
        let local = session.local[0];
        let requests = session.tick(if self.peer { &pads[local..=local] } else { &pads });
        let status = &session.status;
        ensure!(session.gone.is_none(), "peer disconnected, {status}");
        ensure!(!status.starts_with("DESYNC") && !status.starts_with("SYNC TEST FAILED"), "{status}. Check game versions, fighter packs, lineup, stage and rules");
        let seed = self.seed;
        let (n, fresh) = driver::apply_with(
            session,
            game,
            requests,
            |g| (Rc::new(g.checkpoint()), g.checksum(seed)),
            |g, state| {
                g.rewind(&state);
                true
            },
            &mut |g, input| g.step_pads([input[0], input[1]]),
        );
        self.rewinds += n.saturating_sub(usize::from(fresh)) as u64;
        Ok(fresh)
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn report(&self, game: &Match) -> serde_json::Value {
        let State::Playing(session) = &self.state else { return serde_json::json!({"status":"waiting"}) };
        serde_json::json!({"frame":session.frame(),"checksum":format!("{:016x}",game.checksum(self.seed)),"resimulated":self.rewinds,"status":session.status})
    }
    pub fn draw(&self, ctx: &egui::Context) {
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("cross_net")));
        let at = ctx.content_rect().center_bottom() - egui::vec2(0., 6.);
        let status = match &self.state {
            State::Waiting { status, .. } => status,
            State::Playing(session) => &session.status,
        };
        let font = egui::FontId::proportional(15.);
        p.text(at + egui::vec2(1., 1.), egui::Align2::CENTER_BOTTOM, status, font.clone(), egui::Color32::BLACK);
        p.text(at, egui::Align2::CENTER_BOTTOM, status, font, egui::Color32::WHITE);
    }
}

// Exclude local paths, music, HUD, controls, display options and player number.
fn fingerprint(root: &Path, lineup: &Lineup, game: &Match) -> Result<u64> {
    let mut key = format!(
        "cross-v1-rig2|{}|{:?}|{:?}|{:?}|{:?}|{}|{}|{:?}",
        env!("CARGO_PKG_VERSION"),
        lineup.players[0],
        lineup.players[1],
        lineup.stage,
        game.spawn,
        game.rounds,
        game.round_frames,
        game.phase
    );
    // A size mismatch also changes attack volumes, displacement and throw contacts.
    for f in &game.fighters {
        match f {
            Fighter::Tekken4(t) => key.push_str(&format!("|t4-scale={}", t.crossover_scale().to_bits())),
            Fighter::Psx(_) => key.push_str(&format!("|psx-scale={}", kumite_game::crossover::psx::SCENE_SCALE.to_bits())),
            _ => {}
        }
    }
    for part in lineup.packs() {
        if part == kumite_catalog::Part::Br3 {
            // Older guests keep stale guard and impact flags after recovery.
            key.push_str("|br3-contact=2");
        }
        let pack = root.join("packs").join(part.kind());
        let mut path = pack.join("manifest.json");
        if part == kumite_catalog::Part::T3 && !kumite_fs::exists(&path) {
            path = root.join("manifest.json");
        }
        if kumite_fs::exists(&path) {
            let manifest: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&path)?)?;
            let fingerprint = if part == kumite_catalog::Part::Doa2 { serde_json::Value::from(doa2_fingerprint(&pack.join("assets"), lineup)?) } else { manifest["fingerprint"].clone() };
            for value in [&manifest["format"], &manifest["game"], &manifest["source"]["disc"], &manifest["content_id"], &fingerprint] {
                key.push('|');
                key.push_str(&value.to_string());
            }
        }
    }
    Ok(key.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3)))
}

// DOA2's pack fingerprint includes platform-dependent audio and render meshes.
// Compare the actual move, motion and stage data used by this match instead.
fn doa2_fingerprint(root: &Path, lineup: &Lineup) -> Result<u64> {
    let mut hash = 0xcbf29ce484222325u64;
    let mut add = |file: &str| -> Result<Vec<u8>> {
        let bytes = kumite_fs::read(&root.join(file))?;
        for b in file.bytes().chain(bytes.iter().copied()) {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
        }
        Ok(bytes)
    };
    if let Some(choice) = lineup.players.iter().find(|c| c.title == Title::Doa2) {
        let who = choice.name.split(':').next().unwrap_or_default();
        let (fighter, ..) = doa2play::ROSTER.iter().find(|r| norm(r.0) == norm(who) || norm(r.3) == norm(who)).context("unknown DOA2 fighter")?;
        let motions: serde_json::Value = serde_json::from_slice(&add("motion/index.json")?)?;
        for name in ["common", *fighter] {
            add(&format!("gameplay/{name}.json"))?;
            let motion = motions[name].as_str().context("missing DOA2 motion")?;
            ensure!(motion.ends_with(".mot") && !motion.contains(['/', '\\']), "invalid motion file");
            add(&format!("motion/{motion}"))?;
        }
    }
    if lineup.stage.title == Title::Doa2 {
        let stages: serde_json::Value = serde_json::from_slice(&add("stage_data/index.json")?)?;
        let key = format!("stage{}", lineup.stage.name.strip_prefix("stage").unwrap_or(&lineup.stage.name));
        let file = stages[&key]["file"].as_str().context("missing DOA2 arena")?;
        ensure!(file.ends_with(".bin") && !file.contains(['/', '\\']), "invalid stage file");
        add(&format!("stage_data/{file}"))?;
    }
    Ok(hash)
}
