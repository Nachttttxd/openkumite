//! Game rules and crossover matches. Each family owns its mechanics and timing.
pub mod bloody_roar;
pub mod crossover;
pub mod dead_or_alive {
    pub mod doa2;
}
mod ik;
#[allow(dead_code)] // sync Dec16: wiring into tekken::shown_pose deferred, force-close first
mod pose_cache;
pub use pose_cache::pose_cache_stats;
pub mod probe;
pub mod tekken;
pub mod virtua_fighter {
    pub mod vf4;
}

/// The session cache of parsed game data, by gamedata path (perf round 29):
/// parsing costs ~1.4 s and never changes during a fight, so later fight
/// loads reuse the same `Arc` instead of re-parsing the pack.
static GAME_DATA_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::sync::Arc<kumite_sim::GameData>>>> = std::sync::OnceLock::new();

/// The game data at `gamedata`, parsed once per session. A failed load is
/// not cached, so a later call retries it.
pub(crate) fn cached_game_data(gamedata: &std::path::Path) -> anyhow::Result<std::sync::Arc<kumite_sim::GameData>> {
    let cache = GAME_DATA_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut cache = cache.lock().map_err(|_| anyhow::anyhow!("GameData cache mutex poisoned"))?;
    if let Some(value) = cache.get(gamedata) {
        return Ok(std::sync::Arc::clone(value));
    }
    let value = std::sync::Arc::new(kumite_sim::GameData::load(gamedata)?);
    cache.insert(gamedata.to_path_buf(), std::sync::Arc::clone(&value));
    Ok(value)
}
